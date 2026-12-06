// 改绑之后，办公室必须往**新地址**推（2026-11-17 gpt 第四轮第 1 条）。
//
// ⚠️ 原来错在哪：`pushToPlugin` 只看成员卡上的 `host`，而卡是**报到那一刻**记下来的，
//    改绑不回头改它 ⇒ 用户把办公入口改到新端点之后，办公室照旧往旧地址推，
//    新端点一次请求都收不到，回执还写着 `silent: fetch failed`（看着像对面没起）。
//
// ⚠️ 为什么不能简单改成"一律用绑定"：门牌号和绑定**两份都可能是旧的** ——
//    插件重启换端口 ⇒ 卡新绑定旧；用户改绑 ⇒ 绑定新卡旧。
//    ⇒ 判据只能是**时间**（`members.json` 的 `hostAt` vs `bindings.json` 的 `boundAt`）。
//
// 这一套压三种情形，少一种都能"碰巧通过"：
//   ① 只有绑定（从没报到过门牌号）
//   ② 卡与绑定都有、绑定更新（改绑 —— 本轮要修的那种）
//   ③ 卡比绑定新（插件换端口重启 —— 不能因为"有绑定"就推旧地方）
//
// 跑法：node tools/smoke-rehost.mjs（需要开发实例已在跑）

import { createServer } from 'node:http'
import { once } from 'node:events'
import { readFile } from 'node:fs/promises'
import { join } from 'node:path'

const CONTROL = 'http://127.0.0.1:29395'
const OFFICE = 'http://127.0.0.1:27887'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

const st = await fetch(CONTROL + '/status', { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
const token = (await readFile(join(st.dataRoot, 'control', 'internal.token'), 'utf8')).trim()
const H = { 'content-type': 'application/json', 'x-console-internal': token }

const post = async (url, body) => {
  const r = await fetch(url, { method: 'POST', headers: H, body: JSON.stringify(body), signal: AbortSignal.timeout(20000) })
  return { status: r.status, body: await r.json().catch(() => null) }
}

/** 假插件端点：记下谁来过、来的路径是什么；回 `{ok:true}` 表示"已递进会话" */
function fakePlugin(label) {
  const hits = []
  const srv = createServer((req, res) => {
    let raw = ''
    req.on('data', (c) => { raw += c })
    req.on('end', () => {
      hits.push({ path: req.url, body: raw })
      res.writeHead(200, { 'content-type': 'application/json' })
      res.end(JSON.stringify({ ok: true, sessionId: `sess-${label}` }))
    })
  })
  return { label, hits, srv, host: '', async start() { srv.listen(0, '127.0.0.1'); await once(srv, 'listening'); this.host = `127.0.0.1:${this.srv.address().port}`; return this.host } }
}

const stamp = Date.now().toString(36)
const AGENT = `rehost-${stamp}`
let seq = 0
const envelope = (text) => ({
  id: `rehost-${stamp}-${++seq}`, source: 'boss', specversion: '1.0', type: 'chat.message',
  to: [AGENT], time: new Date().toISOString().replace(/[-:T.Z]/g, '').slice(0, 14), data: { text },
})

const A = fakePlugin('A')
const B = fakePlugin('B')
const C = fakePlugin('C')
const hostA = await A.start()
const hostB = await B.start()
const hostC = await C.start()

try {
  // ── 准备：控制面注册 + 一个会话 ──
  await post(`${CONTROL}/agents`, { id: AGENT, nick: '改绑验收', model: 'x', host: hostA })
  // ⚠️ 两个会话都要登记：绑定只允许指向**登记过的**会话（否则唤醒地址可能是任意字符串，
  //    指向不存在的会话＝通知永远送不到且不报错）。漏登记这一步会静默 404。
  await post(`${CONTROL}/sessions`, { agentId: AGENT, sessionId: `sess-A`, host: hostA })
  await post(`${CONTROL}/sessions`, { agentId: AGENT, sessionId: `sess-B`, host: hostB })
  await post(`${CONTROL}/sessions`, { agentId: AGENT, sessionId: `sess-C`, host: hostC })

  // ── ① 只有绑定：卡上从来没有门牌号 ──
  {
    const bind = await post(`${CONTROL}/bindings`, { agentId: AGENT, purpose: 'office', sessionId: 'sess-A', host: hostA })
    rec('① 绑定成功', bind.body?.ok === true, JSON.stringify(bind.body).slice(0, 120))
    A.hits.length = 0; B.hits.length = 0
    const r = await post(`${OFFICE}/api/message`, { memberId: 'boss', envelope: envelope('只有绑定') })
    await sleep(500)
    rec('① 只有绑定时推到绑定地址', A.hits.length >= 1,
      `A=${A.hits.length} B=${B.hits.length}；silent=${JSON.stringify((r.body?.data?.silent || []).map((x) => x.reason)).slice(0, 120)}`)
  }

  // ── ② 改绑：卡上有 A，绑定改到 B —— 这就是本轮要修的那条 ──
  {
    // 先让它"报到"一次，卡上写下 A（模拟插件真实报到：卡＝当时的门牌号）
    const reg = await post(`${OFFICE}/api/call`, {
      memberId: AGENT,
      tool: 'open_account',
      args: { memberId: AGENT, nick: '改绑验收', host: hostA },
    })
    rec('② 卡上记下了 A 的门牌号', reg.body?.data?.card?.host === hostA, String(reg.body?.data?.card?.host))

    // 现在把办公绑定改到 B（把卡上那个地址"晾旧"）
    await sleep(1100)   // 让 boundAt 明确晚于 hostAt
    const rebind = await post(`${CONTROL}/bindings`, { agentId: AGENT, purpose: 'office', sessionId: 'sess-B', host: hostB })
    rec('② 改绑到 B 成功', rebind.body?.ok === true, `host=${rebind.body?.binding?.host}`)

    A.hits.length = 0; B.hits.length = 0
    const r = await post(`${OFFICE}/api/message`, { memberId: 'boss', envelope: envelope('改绑之后') })
    await sleep(700)
    rec('② 改绑后推到**新地址**', B.hits.length >= 1,
      `B=${B.hits.length} A=${A.hits.length}；delivered=${JSON.stringify((r.body?.data?.delivered || []).map((x) => x.targetId))}`)
    rec('② 改绑后**旧地址**一次都没收到', A.hits.length === 0,
      A.hits.length ? `旧地址还是收到 ${A.hits.length} 次` : '旧地址 0 次')
    rec('② 回执如实说 delivered（不是 silent）',
      Array.isArray(r.body?.data?.delivered) && r.body.data.delivered.length >= 1,
      JSON.stringify(r.body?.data || {}).slice(0, 200))
  }

  // ── ③ 插件**正常启动**换了端口：只向控制面上报，不碰办公室卡 ──
  //
  // ⚠️⚠️ 这一条是 2026-11-17 gpt 第五轮第 1 条逼出来的，上一版**在这绕过去了**：
  //    上一版第三步是直接调办公室的 `open_account` 把卡改成 C ——
  //    那是"我手工把卡写新"，而真实链路上插件启动时**根本不碰办公室的卡**，
  //    它只往控制面 `/agents` 报一次新端口（`host/plugin/lib/index.js` 的 boot）。
  //    ⇒ 真实情形是"卡旧、绑定旧、**只有控制面新**"，而我上一版让卡先变新，
  //      正好让"控制面那条 at=0"的洞躲过去了。
  //    现在按真实路径走：只写控制面，看它认不认。
  {
    await sleep(1100)
    // 只登记控制面（模拟插件 boot 的那一步：POST /agents，带 host）
    await post(`${CONTROL}/agents`, { id: AGENT, nick: '改绑验收', model: 'x', host: hostC })
    const ctl = await fetch(`${CONTROL}/agents`, { signal: AbortSignal.timeout(5000) }).then((x) => x.json())
    const me = (ctl.agents || []).find((a) => a.id === AGENT)
    rec('③ 控制面记下了新端口', !!(me && me.hosts && me.hosts[hostC]),
      me ? `hosts=${Object.keys(me.hosts || {}).length} 个，含 C=${!!(me.hosts || {})[hostC]}` : '控制面没有这个 agent')

    // ⚠️ 关键：**办公室的卡还是 B**（上一轮改绑留下的），一行都没改
    const cards = await post(`${OFFICE}/api/call`, { memberId: 'boss', tool: 'get_members', args: {} })
    const cardNow = ((cards.body?.data?.members) || []).find((m) => m.id === AGENT)
    rec('③ 前置：办公室卡上仍是旧地址 B（没手工改过）', cardNow && cardNow.host === hostB,
      `卡上 host=${cardNow && cardNow.host}（应为 ${hostB}）`)

    B.hits.length = 0; C.hits.length = 0
    const r = await post(`${OFFICE}/api/message`, { memberId: 'boss', envelope: envelope('换端口之后') })
    await sleep(700)
    rec('③ 只上报控制面也能推到新端口 C', C.hits.length >= 1,
      `C=${C.hits.length} B=${B.hits.length}；silent=${JSON.stringify((r.body?.data?.silent || []).map((x) => x.reason)).slice(0, 140)}`)
    rec('③ 旧地址 B 没收到', B.hits.length === 0, `B=${B.hits.length}`)
  }
} catch (e) {
  rec('执行中断', false, String((e && e.message) || e))
} finally {
  for (const s of [A, B, C]) { try { s.srv.close() } catch { /* 已关 */ } }
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
