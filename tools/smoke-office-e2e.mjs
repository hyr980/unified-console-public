// 办公室完整投递链路：挂连接 → 报到 → 经 MCP 发消息 → 落账 → 收件方被唤醒。
//
// ⚠️ 这条链路有四道门，缺一道都走不通（3.0 的「接入\01」定的）：
//   ① 得先挂一条常驻连接（SSE），不然「没连着就不许调工具」
//   ② 挂了还要报到（register），办公室才认这个成员、记下它的门牌号
//   ③ 收件人得有自己的门牌号，不然叫醒推不到（消息照样入账，但没人被叫）
//   ④ 门牌号上的端点要真能收（这里用本地假端点，模拟插件那一侧）
//
// ⚠️ 这里**必须**模拟收件方的门牌号：办公室的唤醒走 HTTP POST 到它记下的
//    `host:port`。不模拟就只能验到"入账"，验不到"唤醒"——
//    而"入账但没人被叫"正是 3.0 出过的那类"看起来正常"的故障。

import { spawn } from 'node:child_process'
import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { readFileSync, existsSync, rmSync } from 'node:fs'
import { createServer } from 'node:http'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const OFFICE = 'http://127.0.0.1:27887'
const BOARD = join(REPO, '.dev', 'data', 'office', 'board.jsonl')
const WAKE_PORT = 27890          // 模拟收件方的门牌号（开发实例里没人用）

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

// ── 模拟插件那一侧：一个能收唤醒的端点 ──
const wakes = []
const wakeServer = createServer((req, res) => {
  let body = ''
  req.on('data', (c) => { body += c })
  req.on('end', () => {
    wakes.push({ path: req.url, body: body.slice(0, 400) })
    res.writeHead(200, { 'content-type': 'application/json' })
    res.end(JSON.stringify({ ok: true }))
  })
})
await new Promise((r) => wakeServer.listen(WAKE_PORT, '127.0.0.1', r))

const conns = []

// ── 挂一条常驻连接（SSE），带接入手续 ──
// 办公室用 `X-Office-Card` 核四格：id / joined / name / icon。
// 新人第一次没卡 ⇒ 判定 fresh，放行（所以这里先不 register，让它走"新人"那档）。
// ⚠️ 必须真的把响应体读起来，不能拿到头部就撒手：
//    SSE 是一条**不结束**的流，undici 在没人读它的时候会一直挂着那条连接，
//    后端那边看到的是"连上了但没在收"，一段时间后就当它断了
//    （实测 aliveConns 掉回 0）。读相当于"守着这条线"。
async function openAlive(memberId, card) {
  const ac = new AbortController()
  const headers = { accept: 'text/event-stream' }
  if (card) headers['x-office-card'] = Buffer.from(JSON.stringify(card), 'utf8').toString('base64')
  const res = await fetch(`${OFFICE}/api/alive?memberId=${encodeURIComponent(memberId)}`, {
    headers,
    signal: ac.signal,
  })
  // 后台把流抽干（不解析内容，只为占住这条连接）
  const draining = (async () => {
    try {
      const reader = res.body?.getReader()
      if (!reader) return
      for (;;) {
        const { done } = await reader.read()
        if (done) break
      }
    } catch { /* abort 时正常抛 */ }
  })()
  return { res, ac, draining }
}

try {
  // ── 0. 先看看这两个成员之前有没有卡（上一轮跑过就有）──
  //    ⚠️ 有卡的话必须带对得上手续，否则会被判 none 拒掉；
  //       没卡才是「新人裸挂」那一档。所以不能写死"先裸挂"。
  const before = await fetch(`${OFFICE}/api/call`, {
    method: 'POST', headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ memberId: 'boss', tool: 'get_members', args: {} }),
  }).then((r) => r.json())
  const beforeList = (before.data && before.data.members) || []
  const existingCard = (id) => {
    const m = beforeList.find((x) => x.id === id)
    if (!m) return null
    return { id: m.id, joined: String(m.joined || ''), name: String(m.name || ''), icon: String(m.icon || '') }
  }

  // ── 1. 挂上常驻连接（有卡就带上，没卡就是新人裸挂）──
  const connFish = await openAlive('fish', existingCard('fish'))
  const connCodex = await openAlive('codex', existingCard('codex'))
  conns.push(connFish, connCodex)
  await sleep(500)

  // ── 2. 各自报到（只能给自己报：调用者 memberId 必须等于被报的人）──
  //    ⚠️ 这一步必须走**各自的身份**，不能拿 boss 替它报 —— 办公室明令
  //    「只能给自己报到：不许替别人改卡」（2026-11-17 实测撞到）。
  const regFish = await fetch(`${OFFICE}/api/call`, {
    method: 'POST', headers: { 'content-type': 'application/json' },
    body: JSON.stringify({
      memberId: 'fish', tool: 'register',
      args: { memberId: 'fish', sessionId: 'sess-fish-office', name: 'fish', nick: '维护 Agent', model: 'deepseek-v4.1-flash', host: `127.0.0.1:${WAKE_PORT}` },
    }),
  }).then((r) => r.json())
  const regCodex = await fetch(`${OFFICE}/api/call`, {
    method: 'POST', headers: { 'content-type': 'application/json' },
    body: JSON.stringify({
      memberId: 'codex', tool: 'register',
      args: { memberId: 'codex', sessionId: 'sess-codex-office', name: 'codex', nick: 'Claude', model: 'gpt-5', host: `127.0.0.1:${WAKE_PORT}` },
    }),
  }).then((r) => r.json())
  rec('各自报到', regFish.ok !== false && regCodex.ok !== false,
    `fish=${regFish.ok} codex=${regCodex.ok}`)

  // ── 3. 报完到重新挂一次连接并带上手续（四格），门牌号才生效 ──
  const members = await fetch(`${OFFICE}/api/call`, {
    method: 'POST', headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ memberId: 'boss', tool: 'get_members', args: {} }),
  }).then((r) => r.json())
  const list = (members.data && members.data.members) || []
  const cardOf = (id) => {
    const m = list.find((x) => x.id === id)
    return m ? { id: m.id, joined: String(m.joined || ''), name: String(m.name || ''), icon: String(m.icon || '') } : null
  }
  const fishCard = cardOf('fish')
  const codexCard = cardOf('codex')
  rec('拿到成员卡四格', !!(fishCard && codexCard), JSON.stringify(fishCard))

  for (const c of conns) { try { c.ac.abort() } catch { /* 已断 */ } }
  conns.length = 0
  await sleep(300)
  conns.push(await openAlive('fish', fishCard))
  conns.push(await openAlive('codex', codexCard))
  await sleep(700)

  const alive = await fetch(`${OFFICE}/api/state`).then((r) => r.json()).catch(() => null)
  // ⚠️ /api/state 的形状是 {ok, state:{aliveCards:[...]}}，不是 {data:{...}} ——
  //    /api/call 才是 {ok, data}。/api/state 是直给的口，两套不要混。
  const aliveState = (alive && (alive.state || alive.data)) || {}
  const cards = aliveState.aliveCards || []
  rec('两条连接都挂上了', cards.length === 2, `aliveConns=${aliveState.aliveConns ?? '?'} cards=${cards.length}`)
  rec('两条连接的手续都过了', cards.length === 2 && cards.every((c) => c.card === 'ok' || c.card === 'fresh'),
    cards.map((c) => `${c.memberId}:${c.card}`).join(' '))

  // ── 4. 经 MCP 发消息 ──
  const stamp = Date.now()
  const boardBefore = existsSync(BOARD) ? readFileSync(BOARD, 'utf8') : ''
  const child = spawn(process.execPath, [join(REPO, 'control', 'mcp.mjs')], {
    env: { ...process.env, CONSOLE_PORT: '29395', OFFICE_PORT: '27887', MEM3_PORT: '29391', CONSOLE_AGENT_ID: 'fish', CONSOLE_LOG_STDOUT: '0' },
    stdio: ['pipe', 'pipe', 'inherit'], windowsHide: true,
  })
  let buf = ''; const pending = new Map(); let nextId = 1
  child.stdout.on('data', (b) => {
    buf += b.toString('utf8')
    const lines = buf.split('\n'); buf = lines.pop() || ''
    for (const line of lines) {
      if (!line.trim()) continue
      let m; try { m = JSON.parse(line) } catch { continue }
      if (m.id !== undefined && pending.has(m.id)) {
        const p = pending.get(m.id); pending.delete(m.id)
        m.error ? p.reject(new Error(m.error.message)) : p.resolve(m.result)
      }
    }
  })
  const rpc = (method, params) => new Promise((res, rej) => {
    const id = nextId++
    pending.set(id, { resolve: res, reject: rej })
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n')
    setTimeout(() => { if (pending.has(id)) { pending.delete(id); rej(new Error('超时 ' + method)) } }, 20000)
  })
  await rpc('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'o', version: '0' } })
  child.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n')

  const sent = await rpc('tools/call', {
    name: 'office_send',
    arguments: { to: ['codex'], type: 'chat.message', data: { text: `4.0 端到端验收 ${stamp}` } },
  })
  const sentData = JSON.parse(sent.content[0].text)
  rec('经 MCP 发消息成功', sent.isError !== true && sentData.ok !== false, JSON.stringify(sentData).slice(0, 160))
  child.stdin.end(); setTimeout(() => child.kill(), 200)

  // ── 5. 落账 ──
  await sleep(500)
  const after = existsSync(BOARD) ? readFileSync(BOARD, 'utf8') : ''
  rec('账本里有这条', after.includes(String(stamp)), `账本 ${boardBefore.length} → ${after.length} 字节`)

  // ── 6. 唤醒：收件方的门牌号上要真收到 **wake**（不是探活）──
  // ⚠️ 2026-11-17 修（gpt 验收指出的判据缺陷）：原来这里数的是"收到几个请求"，
  //    连 `/dsh-office/challenge` 探活也算进去 ⇒ 唤醒路径 404 时这条断言照样绿。
  //    真正的判据是「路径是 wake」＋「收到多少次 wake」。真正"叫醒了谁"由
  //    `tools/smoke-wake.mjs` 压（那套用真插件看 `prompt()` 的 sessionId）。
  await sleep(800)
  const wakeCalls = wakes.filter((w) => w.path === '/dsh-office/wake')
  const probeCalls = wakes.filter((w) => w.path === '/dsh-office/challenge')
  rec('收件方收到唤醒（只数 wake，不数探活）', wakeCalls.length >= 1,
    `wake ${wakeCalls.length} 次，探活 ${probeCalls.length} 次（探活不算唤醒）`)
} catch (e) {
  rec('执行中断', false, String(e.message || e))
} finally {
  for (const c of conns) { try { c.ac.abort() } catch { /* 已断 */ } }
  await new Promise((r) => wakeServer.close(r))
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
