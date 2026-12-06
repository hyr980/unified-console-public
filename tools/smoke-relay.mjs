// 第二轮验收的四条：出站推送不再要 SSE、失败目标能补投、并发同事件只叫一次、凭条按当前控制面取。
//
// ⚠️ 为什么单开一套（2026-11-17 gpt 第二轮）：这四条有个共同点 ——
//    **单独看都像能用，串起来才露**。旧套件里：
//      · office-e2e 每次都先挂 SSE ⇒ 出站那道 `isConnected` 判据永远为真，测不到"不挂流就推不出去"；
//      · smoke-wake 只测插件侧重试 ⇒ 测不到办公室那条"整条消息进防重表"；
//      · smoke-wake 的顺序推送 ⇒ 测不到并发；
//      · 只有一个数据根 ⇒ 测不到"默认根有别的凭条"。
//    ⇒ 这一套专门把**四个前提各拆一个**。
//
// 跑法：node tools/smoke-relay.mjs（需要开发实例已在跑）

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { createServer } from 'node:http'
import { mkdirSync, writeFileSync, rmSync, readFileSync } from 'node:fs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const OFFICE = 'http://127.0.0.1:27887'
const CONTROL = 'http://127.0.0.1:29395'
const PORT_A = 27891          // 收件方 A 的门牌号（**不挂 SSE**）
const PORT_B = 27892          // 收件方 B 的门牌号（故意做成不可达：起完就关）

/**
 * 内部凭条：调办公室要它（不挂 SSE 的正路）。
 * ⚠️ 从**控制面自报的 dataRoot** 读，不猜默认根 —— 这条规矩跟 `control/mcp.mjs` 一致。
 */
async function loadToken() {
  try {
    const st = await fetch(`${CONTROL}/status`, { signal: AbortSignal.timeout(4000) }).then((r) => r.json())
    return readFileSync(join(st.dataRoot, 'control', 'internal.token'), 'utf8').trim()
  } catch { return '' }
}
const TOKEN = await loadToken()
const INTERNAL = TOKEN ? { 'x-console-internal': TOKEN } : {}

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

// ── 收件方 A：一个会失败的插件端点 ──
const hitsA = []
let failNext = 0
const pluginA = createServer(async (req, res) => {
  const chunks = []
  for await (const c of req) chunks.push(c)
  const body = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}')
  hitsA.push({ path: req.url, body })
  if (failNext > 0) {
    failNext -= 1
    res.writeHead(200, { 'content-type': 'application/json' })
    return res.end(JSON.stringify({ ok: false, error: '模拟：宿主叫不醒' }))
  }
  res.writeHead(200, { 'content-type': 'application/json' })
  res.end(JSON.stringify({ ok: true, sessionId: body.sessionId }))
})
await new Promise((r) => pluginA.listen(PORT_A, '127.0.0.1', r))

const post = async (url, body, headers) => {
  const r = await fetch(url, {
    method: 'POST', headers: { 'content-type': 'application/json', ...(headers || {}) },
    body: JSON.stringify(body), signal: AbortSignal.timeout(15000),
  })
  return { status: r.status, body: await r.json().catch(() => null) }
}
/** 调办公室工具（带凭条） */
const officeCall = (memberId, tool, args) =>
  post(`${OFFICE}/api/call`, { memberId, tool, args }, INTERNAL)
/** 用 API 发一条消息（带凭条） */
const officeSend = (memberId, envelope) =>
  post(`${OFFICE}/api/message`, { memberId, envelope }, INTERNAL)

const A = 'relay-a'
const B = 'relay-b'
let seq = 0
const envelope = (to, text) => ({
  id: `relay-${Date.now()}-${++seq}`, source: 'boss', specversion: '1.0', type: 'chat.message',
  to, time: new Date().toISOString().replace(/[-:T.Z]/g, '').slice(0, 14), data: { text },
})

try {
  // ── 0. 两个成员报到，**都不挂 SSE** ──
  //    ⚠️ 报到必须用自己的身份（后端只允许"给自己报到"），并且**带凭条**
  //       —— 不带的话连报到这一关都过不去，那正是要证明"不挂流也能用"的那件事。
  for (const id of [A, B]) {
    const r = await officeCall(id, 'register', {
      memberId: id, sessionId: `sess-${id}`, name: id, nick: id, model: 'x', host: `127.0.0.1:${PORT_A}`,
    })
    if (r.body && r.body.ok === false) console.log(`  （报到 ${id} 返回：${JSON.stringify(r.body).slice(0, 120)}）`)
  }
  {
    const st = await fetch(`${OFFICE}/api/state`).then((r) => r.json())
    rec('两个成员都**没挂 SSE**', st.state.aliveConns === 0, `aliveConns=${st.state.aliveConns}`)
    const cards = await officeCall('boss', 'get_members', {})
    const list = (cards.body?.data?.members) || []
    const ok = [A, B].every((id) => list.some((m) => m.id === id && m.host === `127.0.0.1:${PORT_A}`))
    rec('两个成员卡都登记了门牌号', ok, list.filter((m) => [A, B].includes(m.id)).map((m) => `${m.id}@${m.host}`).join(' '))
  }

  // ── 1. 不挂 SSE 也要能推到他（第 1 条）──
  hitsA.length = 0
  const m1 = await officeSend('boss', envelope([A], '第一条：不挂流'))
  await sleep(600)
  const d1 = m1.body?.data?.delivered || []
  const s1 = m1.body?.data?.silent || []
  rec('不挂 SSE 时仍然推到了插件', d1.some((x) => x.targetId === A),
    `delivered=${JSON.stringify(d1)} silent=${JSON.stringify(s1)}`)
  rec('插件真收到了 HTTP 唤醒', hitsA.some((h) => h.path === '/dsh-office/wake'),
    hitsA.map((h) => `${h.path} eventId=${h.body.eventId || '(无)'}`).join(',') || '一次都没有')

  // ── 2. 唤醒事件带稳定 eventId（第 3 条后半）──
  rec('推送带了稳定 eventId（插件才能去重）',
    hitsA.length > 0 && !!hitsA[hitsA.length - 1].body.eventId,
    hitsA.length ? `eventId=${hitsA[hitsA.length - 1].body.eventId}` : '（没收到推送）')

  // ── 3. 失败目标能重发补投（第 2 条）──
  //    做法：让插件回 ok:false（模拟叫不醒）⇒ 消息进 silent；
  //    然后**重发同一个信封** ⇒ 必须真的再推一次，而不是"这条最近已经叫过"。
  {
    const env = envelope([A], '第二条：失败后补投')
    failNext = 1
    hitsA.length = 0
    const r1 = await officeSend('boss', env)
    await sleep(500)
    const failedFirst = (r1.body?.data?.silent || []).some((x) => x.targetId === A)
    rec('第一次推送失败如实进 silent', failedFirst, JSON.stringify(r1.body?.data?.silent || []).slice(0, 160))

    const beforeRetry = hitsA.length
    const r2 = await officeSend('boss', env)
    await sleep(600)
    const wokeAgain = (r2.body?.data?.delivered || []).some((x) => x.targetId === A)
    rec('重发同一信封能补投（不被"这条最近已经叫过"挡掉）', wokeAgain,
      `重发结果 delivered=${JSON.stringify(r2.body?.data?.delivered || [])} silent=${JSON.stringify(r2.body?.data?.silent || [])}`)
    rec('补投时插件真的又收到一次', hitsA.length > beforeRetry,
      `插件收到 ${beforeRetry} → ${hitsA.length} 次`)

    // 已经叫成的目标，第三次重发不该再叫
    const before3 = hitsA.length
    const r3 = await officeSend('boss', env)
    await sleep(500)
    rec('叫成之后的重发不再叫第二次（按目标防重）',
      hitsA.length === before3,
      `插件 ${before3} → ${hitsA.length} 次；silent=${JSON.stringify((r3.body?.data?.silent || []).map((x) => x.reason)).slice(0, 120)}`)
  }

  // ── 4. 并发同一事件只叫一次（第 3 条前半）──
  //    ⚠️ 直接打插件端点：办公室那条路的 eventId 由消息定，并发发"同一个信封"
  //       会被 M2 的幂等挡住（那是另一层），压不到插件自己的并发去重。
  {
    const { apply } = await import(pathToFileURL(join(REPO, 'host', 'plugin', 'lib', 'index.js')).href)
    const prompts = []
    let status = null
    let preExec = null
    let dispose = null
    apply({
      tools: { register() { return () => {} } },
      get() {
        return {
          async prompt(req) {
            await sleep(150)          // ⚠️ 这条延迟是关键：没有它，两次都会串行通过
            prompts.push(req.sessionId)
            return { ok: true }
          },
        }
      },
      set(_k, v) { status = v },
      on(n, fn) { if (n === 'tools/pre-execute') preExec = fn; return () => {} },
      effect(fn) { dispose = fn(); return fn },
    }, { agentId: 'relay-conc', port: 0, autoEnsure: false, autoStartSupervisor: false, consoleUrl: CONTROL })

    for (let i = 0; i < 200 && !(status && status.status().listening); i++) await sleep(20)
    if (!status || !status.status().listening) throw new Error('插件没起来')
    const hostPort = status.status().hostPort

    // 插件按**控制面里这个 agent 的 office 绑定**寻址 ⇒ 先建 agent / 会话 / 绑定
    await post(`${CONTROL}/agents`, { id: 'relay-conc', nick: 'relay-conc', model: 'x', host: hostPort })
    await post(`${CONTROL}/sessions`, { agentId: 'relay-conc', sessionId: 'sess-conc', host: hostPort })
    await post(`${CONTROL}/bindings`, { agentId: 'relay-conc', purpose: 'office', sessionId: 'sess-conc', host: hostPort })

    const url = `http://${hostPort}/console/wake`
    const payload = { memberId: 'relay-conc', eventId: `conc-${Date.now()}`, text: '并发去重' }
    const before = prompts.length
    const [ra, rb] = await Promise.all([post(url, payload), post(url, payload)])
    await sleep(400)
    rec('并发同一 eventId 只叫一次', prompts.length === before + 1,
      `两个回执 ${JSON.stringify(ra.body)} / ${JSON.stringify(rb.body)}；prompt ${before} → ${prompts.length}`)
    // ⚠️ 判据在第三轮改过（不是"松了"，是**行为定义变了**）：
    //    原来要求"第二个回 `duplicate:true`"，那把它当成一次成功 —— 可它并**不知道**
    //    在途那一次成没成。实测第一个失败时，办公室凭这个回执把目标记成"已叫醒"，
    //    宿主恢复后重发被挡，这条唤醒彻底丢（gpt 第三轮第 2 条）。
    //    ⇒ 现在正确行为：在途的第二个回 `{ok:false, error:'inflight'}`（＝这次没替你叫，
    //      可以重试）。两个回执**都不许**出现 `ok:true` 之外的真成功假象。
    const inflightOne = [ra, rb].find((x) => x.body?.error === 'inflight')
    const okOne = [ra, rb].find((x) => x.body?.ok === true)
    rec('在途的那个回 ok:false（不假装成功）', !!inflightOne && !!okOne,
      `${JSON.stringify(ra.body)} / ${JSON.stringify(rb.body)}`)
    rec('在途回执里没有 duplicate:true 的"假成功"',
      !inflightOne || inflightOne.body?.duplicate !== true,
      inflightOne ? JSON.stringify(inflightOne.body) : '（没找到在途那个）')

    try { if (typeof dispose === 'function') dispose() } catch { /* 已释放 */ }
  }

  // ── 5. 默认数据根有别的凭条时，MCP 仍用当前控制面的（第 4 条）──
  //    在**副本**默认根造一张假凭条，然后用"只配端口"的 MCP 调一次。
  {
    const { spawn } = await import('node:child_process')
    const fakeRoot = join(REPO, 'data')     // 默认根（不是 .dev/data）
    const fakeDir = join(fakeRoot, 'control')
    const fakeFile = join(fakeDir, 'internal.token')
    const existed = await import('node:fs').then((fs) => fs.existsSync(fakeFile))
    let backup = null
    if (existed) backup = await import('node:fs').then((fs) => fs.readFileSync(fakeFile, 'utf8'))
    mkdirSync(fakeDir, { recursive: true })
    writeFileSync(fakeFile, 'f'.repeat(64) + '\n', 'utf8')   // 一张**肯定不对**的凭条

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
    try {
      await rpc('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'r', version: '0' } })
      child.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n')
      const r = await rpc('tools/call', { name: 'office_members', arguments: {} })
      const txt = (r.content && r.content[0] && r.content[0].text) || ''
      let parsed = null; try { parsed = JSON.parse(txt) } catch { parsed = null }
      rec('默认根有别的凭条时，MCP 仍用当前控制面的凭条', parsed && parsed.ok !== false,
        String(txt).slice(0, 200))
    } finally {
      child.stdin.end(); setTimeout(() => child.kill(), 200)
      // 还原默认根
      if (backup === null) { try { rmSync(fakeFile) } catch { /* 没写过 */ } }
      else writeFileSync(fakeFile, backup, 'utf8')
    }
  }
} catch (e) {
  rec('执行中断', false, String(e.message || e))
} finally {
  await new Promise((r) => pluginA.close(r))
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
