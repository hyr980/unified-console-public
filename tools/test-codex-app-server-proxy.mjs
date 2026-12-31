#!/usr/bin/env node
// Historical Node host regression reference; not a v2 runtime acceptance test.
/**
 * 2026-12-18（#1534/#1535）：Codex app-server 透明 stdio 转发器（`host/legacy-node-codex/app-server-proxy.mjs`）
 * + 本机授权控制口的自动化验证（**模拟，不是真机**）。
 *
 * ## 测什么
 *   1. 透明转发：客户端发起的 JSON-RPC 请求/通知、服务端主动发给客户端的请求/通知，
 *      原样通过；字节顺序不变；UTF-8 中文内容与拆包（一次写半个 JSON 行）也照常透传。
 *   2. 本机授权：无 / 错 `x-uc-proxy-token` 一律 401；`/status` 不回传 token。
 *   3. 忙闲状态：转发的 `turn/start` 请求 → `turn/started` → `turn/completed` 后，`/status` 的
 *      activeTurns 随生命周期变化；`thread/status/changed` 作补充。
 *   4. 忙时同轮 steer：校验 threadId + expectedTurnId；成功 200 并返回 turnId，客户端能看到
 *      app-server 因 steer 产生的 item 通知，但看不到 proxy 自己那条 request/response；
 *      错轮 409 turn-mismatch；错 thread 409 no-active-turn；已结束 409 no-active-turn；
 *      活跃轮刚启动尚未拿到 id 时 409 active-turn-unknown；app-server 拒绝 409 steer-rejected；
 *      app-server 不回 504 steer-timeout；空 text / 缺字段 400。
 *   5. 转发异常：真 app-server 子进程不存在/启动失败 → 启动抛错且不残留控制口；
 *      子进程中途退出 → 状态文件被清理、后续请求连不上；客户端关闭 stdin → 子进程跟着退出。
 *   6. 幂等/去重：clientUserMessageId 原样带给 app-server；同参数重复 steer 由调用方（插件）去重，
 *      转发器只负责把每次经校验的请求发出去（这里验证它不做隐式排队/缓存）。
 *
 * ## 怎么做到"不碰真桌面"
 *   子进程是一个**假的 app-server**（本文件内嵌的小脚本），用 `node` 跑，行为通过环境变量控制。
 *   完全不读写正式 `%CODEX_HOME%`、不连控制面、不动现有 Codex 桌面进程。
 *
 * 用法：node tools/test-codex-app-server-proxy.mjs
 */
import { spawn } from 'node:child_process'
import { mkdtempSync, existsSync, readFileSync, writeFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, dirname } from 'node:path'
import { createInterface } from 'node:readline'
import { PassThrough } from 'node:stream'
import { fileURLToPath } from 'node:url'
import { startAppServerProxy, PROXY_SERVICE } from '../host/legacy-node-codex/app-server-proxy.mjs'

const HERE = dirname(fileURLToPath(import.meta.url))
const REPO = join(HERE, '..')

let pass = 0, fail = 0
const failures = []
function ok(name, cond, detail) {
  if (cond) { pass++; console.log('  PASS  ' + name) }
  else { fail++; failures.push(name); console.log('  FAIL  ' + name + (detail !== undefined ? '\n        ' + (typeof detail === 'string' ? detail : JSON.stringify(detail)) : '')) }
}

// ───────────────────────────────────────────────────────────────
// 假 app-server 源码（写成独立文件到临时目录里，被转发器真正 spawn）
// ───────────────────────────────────────────────────────────────
const FAKE_APP_SERVER_SRC = String.raw`
import { createInterface } from 'node:readline'
const mode = process.env.FAKE_APP_SERVER_MODE || 'normal'
if (mode === 'no-spawn') process.exit(3)
const rl = createInterface({ input: process.stdin })
const send = (o) => process.stdout.write(JSON.stringify(o) + '\n')
let nextTurn = 0
const turns = new Map()
let serverReqSeq = 0
// 示例：服务端主动请求客户端（为了验证 server→client 请求/响应原样透传）
rl.on('line', (line) => {
  let msg
  try { msg = JSON.parse(line) } catch { return }
  // 测试控制指令（非 JSON-RPC 方法，仅假端认识）
  if (msg.__fake === 'finish') { const tid = turns.get(msg.threadId); if (tid) { turns.delete(msg.threadId); send({ method: 'turn/completed', params: { threadId: msg.threadId, turn: { id: tid, items: [], status: 'completed' } } }) } return }
  if (msg.__fake === 'echo-raw') { send({ method: 'fake/echo', params: { got: msg.payload } }); return }
  if (msg.__fake === 'ask-client') { send({ id: 'srv-' + (++serverReqSeq), method: 'item/tool/requestUserInput', params: { prompt: 'huh' } }); return }
  if (msg.method === 'initialize' && msg.id !== undefined) { send({ id: msg.id, result: { userAgent: 'fake-app-server/0.0.1', codexHome: '/fake', platformFamily: 'win', platformOs: 'windows' } }); return }
  if (msg.method === 'initialized') return
  if (msg.method === 'thread/start' && msg.id !== undefined) {
    const threadId = msg.params?.threadId || ('thread-' + Math.random().toString(36).slice(2, 8))
    send({ method: 'thread/started', params: { thread: { id: threadId, status: { type: 'idle' }, turns: [] } } })
    send({ id: msg.id, result: { thread: { id: threadId, status: { type: 'idle' }, turns: [] } } })
    return
  }
  if (msg.method === 'turn/start' && msg.id !== undefined) {
    const threadId = msg.params.threadId
    const text = (msg.params.input && msg.params.input[0] && msg.params.input[0].text) || ''
    const turnId = 'turn-' + (++nextTurn)
    turns.set(threadId, turnId)
    send({ id: msg.id, result: { turn: { id: turnId, items: [], status: 'inProgress' } } })
    setTimeout(() => send({ method: 'turn/started', params: { threadId, turn: { id: turnId, items: [], status: 'inProgress' } } }), 10)
    const m = /\[complete-after-ms=(\d+)\]/.exec(text)
    if (m) setTimeout(() => { if (turns.get(threadId) === turnId) { turns.delete(threadId); send({ method: 'turn/completed', params: { threadId, turn: { id: turnId, items: [], status: 'completed' } } }) } }, Number(m[1]))
    return
  }
  if (msg.method === 'turn/steer') {
    const p = msg.params || {}
    const cur = turns.get(p.threadId)
    if (mode === 'hang-steer') return
    if (mode === 'reject-steer') { send({ id: msg.id, error: { code: -32600, message: 'activeTurnNotSteerable' } }); return }
    if (!cur) { send({ id: msg.id, error: { code: -32600, message: 'no active turn to steer' } }); return }
    if (cur !== p.expectedTurnId) { send({ id: msg.id, error: { code: -32600, message: 'expected active turn id ' + cur } }); return }
    send({ id: msg.id, result: { turnId: cur } })
    send({ method: 'item/started', params: { threadId: p.threadId, turnId: cur, item: { type: 'userMessage', id: 'steer-' + msg.id, content: [{ type: 'text', text: p.input[0].text }] } } })
    send({ method: 'fake/steerAccepted', params: { threadId: p.threadId, turnId: cur, clientUserMessageId: p.clientUserMessageId || null, text: p.input[0].text } })
    return
  }
  if (msg.id !== undefined && typeof msg.method === 'string') send({ id: msg.id, result: { ok: true, echo: msg.method } })
})
rl.on('close', () => { process.exit(0) })
`

const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const tmpBase = mkdtempSync(join(tmpdir(), 'uc-codex-proxy-test-'))
const fakePath = join(tmpBase, 'fake-app-server.mjs')
writeFileSync(fakePath, FAKE_APP_SERVER_SRC, 'utf8')

/** 真正从「外部客户端」角度起转发器子进程（走 CLI stdio 路径）。 */
async function startRealStdio(mode = 'normal', sharedDir) {
  const dir = sharedDir || mkdtempSync(join(tmpBase, 'stdio-'))
  const child = spawn(process.execPath, [join(REPO, 'host', 'legacy-node-codex', 'app-server-proxy.mjs'), '--real', process.execPath, '--state-dir', dir, '--', fakePath], {
    stdio: ['pipe', 'pipe', 'pipe'],
    env: { ...process.env, FAKE_APP_SERVER_MODE: mode, NO_PROXY: '127.0.0.1,localhost', NO_PROXY_LIST: '' },
    windowsHide: true,
  })
  let stderr = ''
  child.stderr.on('data', (c) => { stderr += String(c) })
  const inbox = []
  const rl = createInterface({ input: child.stdout })
  rl.on('line', (l) => inbox.push(l))
  const runtimeFile = join(dir, 'app-server-proxy.json')
  let runtime = null
  for (let i = 0; i < 200; i++) { if (existsSync(runtimeFile)) break; await sleep(25) }
  try { runtime = JSON.parse(readFileSync(runtimeFile, 'utf8')) } catch { runtime = null }
  let id = 0
  const request = (method, params) => { const i = ++id; child.stdin.write(JSON.stringify({ id: i, method, params }) + '\n'); return i }
  const note = (method, params) => child.stdin.write(JSON.stringify({ method, params }) + '\n')
  const rawWrite = (s) => child.stdin.write(s)
  const waitFor = async (pred, ms = 3000) => { const t = Date.now(); while (Date.now() - t < ms) { const f = inbox.find(pred); if (f) return JSON.parse(f); await sleep(15) } return null }
  return {
    dir, child, runtimeFile, get runtime() { return runtime }, inbox, request, note, rawWrite, waitFor,
    get stderr() { return stderr },
    exited: new Promise((r) => child.once('exit', (code, signal) => r({ code, signal }))),
  }
}

async function callControl(runtime, method, pathname, body, tokenOverride) {
  const token = tokenOverride !== undefined ? tokenOverride : runtime.token
  const headers = { 'content-type': 'application/json' }
  if (token) headers['x-uc-proxy-token'] = token
  const r = await fetch(runtime.controlUrl + pathname, { method, headers, body: body !== undefined ? JSON.stringify(body) : undefined, signal: AbortSignal.timeout(8000) })
  let json = null
  try { json = await r.json() } catch { /* ignore */ }
  return { status: r.status, json }
}

// ═══════════════════════════════════════════════════════════════
// 一、透明 stdio 转发（从真实外部客户端进程角度）
// ═══════════════════════════════════════════════════════════════
async function testTransparentStdio() {
  console.log('\n[1] 透明转发 + 本机授权 + 忙时同轮 steer（外部客户端 ↔ 转发器子进程 ↔ 假 app-server）')
  const h = await startRealStdio('normal')
  ok('转发器启动并写出运行状态（含随机 token 与控制口端口）', Boolean(h.runtime && h.runtime.service === PROXY_SERVICE && h.runtime.token && h.runtime.port > 0), h.runtime && { port: h.runtime.port, svc: h.runtime.service })

  // ① 授权闸门
  ok('无 token 访问 /status → 401', (await callControl(h.runtime, 'GET', '/status', undefined, '')).status === 401)
  ok('错 token 访问 /status → 401', (await callControl(h.runtime, 'GET', '/status', undefined, 'wrong-token')).status === 401)
  ok('无 token 访问 /steer → 401', (await callControl(h.runtime, 'POST', '/steer', { threadId: 't', expectedTurnId: 'x', text: 'y' }, '')).status === 401)
  ok('正确 token 访问 /status → 200 且不回传 token', await (async () => { const r = await callControl(h.runtime, 'GET', '/status'); return r.status === 200 && r.json.ok === true && !JSON.stringify(r.json).includes(h.runtime.token) })())

  // ② 请求/响应透传
  const initId = h.request('initialize', { clientInfo: { name: 'transparent-test', version: '1' } })
  const initResp = await h.waitFor((l) => { try { const j = JSON.parse(l); return j.id === initId } catch { return false } })
  ok('initialize 响应原样返回（id 与 result 未被改写）', Boolean(initResp && initResp.result && initResp.result.userAgent === 'fake-app-server/0.0.1'), initResp)
  h.note('initialized')

  h.request('thread/start', {})
  const threadStarted = await h.waitFor((l) => l.includes('"thread/started"'))
  const threadId = threadStarted && threadStarted.params && threadStarted.params.thread && threadStarted.params.thread.id
  ok('thread/started 通知透传，拿到 threadId', Boolean(threadId), threadStarted)

  // 服务端主动请求客户端 → 透传到客户端；客户端对它回响应 → 透传回服务端（不当作客户端请求响应）
  h.rawWrite(JSON.stringify({ __fake: 'ask-client' }) + '\n')
  const serverReq = await h.waitFor((l) => l.includes('"item/tool/requestUserInput"'))
  ok('server→client 请求透传', Boolean(serverReq && serverReq.id === 'srv-1'), serverReq)
  h.rawWrite(JSON.stringify({ id: 'srv-1', result: { answers: ['yes'] } }) + '\n')

  // 任意普通 RPC 透传
  const echoId = h.request('thread/read', { threadId })
  const echoResp = await h.waitFor((l) => { try { const j = JSON.parse(l); return j.id === echoId && j.result && j.result.echo === 'thread/read' } catch { return false } })
  ok('普通 RPC（thread/read）响应原样透传', Boolean(echoResp), echoResp)

  // 拆包 + UTF-8 中文：一次写入半个 JSON 行，proxy 不能丢字节
  const splitPayload = '中文内容-拆包测试 🐟'
  const whole = JSON.stringify({ __fake: 'echo-raw', payload: splitPayload }) + '\n'
  const cut = Math.floor(Buffer.byteLength(whole, 'utf8') / 2)
  const buf = Buffer.from(whole, 'utf8')
  h.rawWrite(buf.subarray(0, cut))
  await sleep(60)
  h.rawWrite(buf.subarray(cut))
  const echo = await h.waitFor((l) => l.includes('"fake/echo"'))
  ok('一次写半个 JSON 行（含多字节 UTF-8）仍原样透传', Boolean(echo && echo.params && echo.params.got === splitPayload), echo)

  // ③ 忙闲状态：空闲 → turn/start → busy → turn/completed → idle
  let st = await callControl(h.runtime, 'GET', '/status')
  ok('空闲时 activeTurns 为空', st.json && st.json.activeTurns && Object.keys(st.json.activeTurns).length === 0, st.json && st.json.activeTurns)

  h.request('turn/start', { threadId, input: [{ type: 'text', text: '长任务 [complete-after-ms=900]' }] })
  const turnStarted = await h.waitFor((l) => l.includes('"turn/started"'))
  ok('turn/started 透传到客户端', Boolean(turnStarted && turnStarted.params && turnStarted.params.turn && turnStarted.params.turn.id), turnStarted)
  const turnId = turnStarted && turnStarted.params.turn.id
  await sleep(30)
  st = await callControl(h.runtime, 'GET', '/status')
  ok('/status 显示该 thread 活跃且 turnId 正确', Boolean(st.json && st.json.activeTurns && st.json.activeTurns[threadId] && st.json.activeTurns[threadId].turnId === turnId && st.json.activeTurns[threadId].state === 'active'), st.json && st.json.activeTurns)

  // ④ steer 的各种拒绝
  let r = await callControl(h.runtime, 'POST', '/steer', { threadId, expectedTurnId: 'turn-WRONG', text: 'x' })
  ok('错 expectedTurnId → 409 turn-mismatch', r.status === 409 && r.json && r.json.code === 'turn-mismatch', r)
  r = await callControl(h.runtime, 'POST', '/steer', { threadId: 'thread-NOT-ACTIVE', expectedTurnId: turnId, text: 'x' })
  ok('错 threadId → 409 no-active-turn', r.status === 409 && r.json && r.json.code === 'no-active-turn', r)
  r = await callControl(h.runtime, 'POST', '/steer', { threadId, expectedTurnId: turnId, text: '   ' })
  ok('空 text → 400 empty-text', r.status === 400 && r.json && r.json.code === 'empty-text', r)
  r = await callControl(h.runtime, 'POST', '/steer', { threadId, text: 'x' })
  ok('缺 expectedTurnId → 400 invalid-params', r.status === 400 && r.json && r.json.code === 'invalid-params', r)

  // ⑤ 正常 steer 成功
  const beforeLines = h.inbox.length
  r = await callControl(h.runtime, 'POST', '/steer', { threadId, expectedTurnId: turnId, text: '插话：先别做了', clientUserMessageId: 'client-msg-1' })
  ok('合法同轮 steer → 200 ok + turnId + deliveryMode=steer', r.status === 200 && r.json && r.json.ok === true && r.json.turnId === turnId && r.json.deliveryMode === 'steer', r)
  await sleep(120)
  const newLines = h.inbox.slice(beforeLines)
  ok('app-server 因 steer 产生的 item 通知客户端能看到', newLines.some((l) => l.includes('"steer-') && l.includes('插话：先别做了')), newLines.map((l) => l.slice(0, 120)))
  ok('客户端看不到转发器自己那条 turn/steer 的请求或响应 id（不泄漏 uc-proxy-）', !h.inbox.some((l) => l.includes('"uc-proxy-')), 'leaked own id')
  const acc = await h.waitFor((l) => l.includes('"fake/steerAccepted"'))
  ok('clientUserMessageId 与正文原样到达 app-server', Boolean(acc && acc.params && acc.params.clientUserMessageId === 'client-msg-1' && acc.params.text === '插话：先别做了'), acc && acc.params)

  // ⑥ 等到轮结束 → 再 steer → 409 no-active-turn
  await sleep(1100)
  st = await callControl(h.runtime, 'GET', '/status')
  ok('turn/completed 后该 thread 回到空闲（activeTurns 清空）', Boolean(st.json && st.json.activeTurns && !st.json.activeTurns[threadId]), st.json && st.json.activeTurns)
  r = await callControl(h.runtime, 'POST', '/steer', { threadId, expectedTurnId: turnId, text: '迟到的插话' })
  ok('已结束的轮再 steer → 409 no-active-turn（不排队不跨轮）', r.status === 409 && r.json && r.json.code === 'no-active-turn', r)
  ok('已结束轮之后没有产生任何 steer item（不补发）', !h.inbox.some((l) => l.includes('迟到的插话')), 'late steer leaked')

  // ⑦ 客户端关闭 stdin → 子进程与转发器一起退出；运行状态文件被清理
  h.child.stdin.end()
  const ex = await Promise.race([h.exited, sleep(4000).then(() => null)])
  ok('客户端关 stdin 后转发器退出（不留孤儿）', Boolean(ex), 'timeout')
  ok('退出后运行状态文件已清理', !existsSync(h.runtimeFile), 'runtime file still exists')
  try { rmSync(h.dir, { recursive: true, force: true }) } catch { /* ignore */ }
}

// ═══════════════════════════════════════════════════════════════
// 二、特殊状态：starting（turn.id 还没拿到）/ app-server 拒绝 / 超时 / 中途退出 / 启动失败
// ═══════════════════════════════════════════════════════════════
async function testEdgeStates() {
  console.log('\n[2] 边界状态与异常')

  // ②-1 app-server 拒绝 steer → 409 steer-rejected
  {
    const h = await startRealStdio('reject-steer')
    h.request('initialize', { clientInfo: { name: 'edge', version: '1' } }); h.note('initialized')
    h.request('thread/start', {})
    const ts = await h.waitFor((l) => l.includes('"thread/started"'))
    const tid = ts.params.thread.id
    h.request('turn/start', { threadId: tid, input: [{ type: 'text', text: 'hold' }] })
    await h.waitFor((l) => l.includes('"turn/started"'))
    await sleep(40)
    const r = await callControl(h.runtime, 'POST', '/steer', { threadId: tid, expectedTurnId: 'turn-1', text: 'x' })
    ok('app-server 回错误（activeTurnNotSteerable）→ 409 steer-rejected 且带原因', r.status === 409 && r.json && r.json.code === 'steer-rejected' && /activeTurnNotSteerable/.test(String(r.json.error)), r)
    h.child.stdin.end(); await Promise.race([h.exited, sleep(3000)])
  }
  // ②-2 app-server 不回 steer → 504 steer-timeout
  {
    const h = await startRealStdio('hang-steer')
    h.request('initialize', { clientInfo: { name: 'edge', version: '1' } }); h.note('initialized')
    h.request('thread/start', {})
    const ts = await h.waitFor((l) => l.includes('"thread/started"'))
    const tid = ts.params.thread.id
    h.request('turn/start', { threadId: tid, input: [{ type: 'text', text: 'hold' }] })
    await h.waitFor((l) => l.includes('"turn/started"'))
    await sleep(40)
    const t0 = Date.now()
    const r = await callControl(h.runtime, 'POST', '/steer', { threadId: tid, expectedTurnId: 'turn-1', text: '超时测试' })
    const cost = Date.now() - t0
    ok('app-server 不回 steer → 504 steer-timeout（约 5s 上限内）', r.status === 504 && r.json && r.json.code === 'steer-timeout', r)
    ok('超时等待在配置上限附近结束（>=3s 且 <8s）', cost >= 3000 && cost < 8000, { cost })
    h.child.stdin.end(); await Promise.race([h.exited, sleep(3000)])
  }
  // ②-3 活跃轮刚发出 turn/start、响应还没回 → active-turn-unknown（不猜空闲也不乱发 steer）
  {
    const dir = mkdtempSync(join(tmpBase, 'starting-'))
    // 用一个极慢的假 app-server：收到 turn/start 后 400ms 才回响应。
    const slowPath = join(dir, 'slow-app-server.mjs')
    writeFileSync(slowPath, String.raw`
import { createInterface } from 'node:readline'
const rl = createInterface({ input: process.stdin })
const send = (o) => process.stdout.write(JSON.stringify(o) + '\n')
rl.on('line', (l) => { let m; try { m = JSON.parse(l) } catch { return }
  if (m.method === 'turn/start' && m.id !== undefined) { setTimeout(() => { send({ id: m.id, result: { turn: { id: 'turn-slow-1', items: [], status: 'inProgress' } } }) }, 400) }
  if (m.method === 'turn/steer') { send({ id: m.id, result: { turnId: 'turn-slow-1' } }) }
  if (m.method === 'initialize' && m.id !== undefined) send({ id: m.id, result: { userAgent: 'slow/0' } })
})
`, 'utf8')
    const input = new PassThrough()
    const output = new PassThrough()
    const api = await startAppServerProxy({ real: process.execPath, forward: [slowPath], stateDir: dir, input, output })
    // 站在客户端位置写 turn/start（响应 400ms 后才回来）
    input.write(JSON.stringify({ id: 1, method: 'turn/start', params: { threadId: 'thread-slow', input: [{ type: 'text', text: 'x' }] } }) + '\n')
    await sleep(80)
    const r = await callControl(api.runtime, 'POST', '/steer', { threadId: 'thread-slow', expectedTurnId: 'turn-slow-1', text: '抢跑' })
    ok('turn/start 已发出但 turn.id 未回 → 409 active-turn-unknown（不把它当空闲）', r.status === 409 && r.json && r.json.code === 'active-turn-unknown', r)
    await sleep(500)
    const r2 = await callControl(api.runtime, 'POST', '/steer', { threadId: 'thread-slow', expectedTurnId: 'turn-slow-1', text: '拿到 id 后' })
    ok('拿到 turn.id 后同一 turnId 可 steer', r2.status === 200 && r2.json && r2.json.ok === true, r2)
    await api.close()
    try { rmSync(dir, { recursive: true, force: true }) } catch { /* ignore */ }
  }
  // ②-4 子进程中途退出 → 状态文件清理，/status 不可达，/steer 失败
  {
    const dir = mkdtempSync(join(tmpBase, 'crash-'))
    const api = await startAppServerProxy({ real: process.execPath, forward: [fakePath], stateDir: dir, input: new PassThrough(), output: new PassThrough() })
    const rt = api.runtime
    api.child.kill()
    await api.exits
    await sleep(60)
    ok('app-server 子进程中途退出后运行状态文件被清理', !existsSync(api.runtimeFile), api.runtimeFile)
    let reachable = true
    let json = null
    try { const r = await callControl(rt, 'GET', '/status'); json = r.json } catch { reachable = false }
    // server.close 之后通常连不上；若端口还能连到（极短竞态）也必须报 alive:false 或不含 activeTurns
    ok('子进程退出后控制口不再声称 alive（连不上或 alive:false）', !reachable || !(json && json.alive === true), { reachable, json })
    try { rmSync(dir, { recursive: true, force: true }) } catch { /* ignore */ }
  }
  // ②-5 真 app-server 不存在 / 启动失败 → 抛错、不残留控制口与状态文件
  {
    const dir = mkdtempSync(join(tmpBase, 'nospawn-'))
    let threw = null
    try { await startAppServerProxy({ real: join(dir, 'definitely-not-exist.exe'), forward: [], stateDir: dir, input: new PassThrough(), output: new PassThrough() }) } catch (e) { threw = e }
    ok('真 app-server 不存在 → startAppServerProxy 抛错', Boolean(threw), threw && String(threw.message))
    ok('启动失败不留运行状态文件', !existsSync(join(dir, 'app-server-proxy.json')), 'runtime file left')
    // 存在但一启动就退出（exit code 3）
    const prev = process.env.FAKE_APP_SERVER_MODE
    process.env.FAKE_APP_SERVER_MODE = 'no-spawn'
    let api2 = null
    try { api2 = await startAppServerProxy({ real: process.execPath, forward: [fakePath], stateDir: dir, input: new PassThrough(), output: new PassThrough() }) } catch (e) { /* spawn 成功但马上退出也走 exits */ }
    if (prev === undefined) delete process.env.FAKE_APP_SERVER_MODE
    else process.env.FAKE_APP_SERVER_MODE = prev
    if (api2) { const ex = await Promise.race([api2.exits, sleep(2000).then(() => null)]); ok('假 app-server 立即退出（no-spawn）时转发器感知到并清理状态文件', Boolean(ex) && ex.code === 3 && !existsSync(api2.runtimeFile), ex) }
    else ok('假 app-server 立即退出时启动即失败（可接受）', true)
    await sleep(50)
    try { rmSync(dir, { recursive: true, force: true }) } catch { /* ignore */ }
  }
}

// ═══════════════════════════════════════════════════════════════
// 三、与插件客户端（app-server-proxy-client.mjs）的对接
// ═══════════════════════════════════════════════════════════════
async function testMultipleOwners() {
  const first = await startRealStdio()
  const second = await startRealStdio('normal', first.dir)
  const owner = () => {
    try { return JSON.parse(readFileSync(first.runtimeFile, 'utf8')).pid } catch { return null }
  }
  try {
    second.request('initialize', {})
    await second.waitFor(line => line.includes('result'))
    ok('第二个 app-server 不覆盖活动登记', owner() === first.child.pid)
    first.child.kill('SIGKILL')
    await first.exited
    for (let i = 0; i < 60 && owner() !== second.child.pid; i++) await sleep(100)
    ok('主实例异常退出后存活实例接管', owner() === second.child.pid)
    const client = await import('../host/legacy-node-codex/lib/app-server-proxy-client.mjs')
    const st = await client.proxyStatus({ proxyRuntimeFile: first.runtimeFile })
    ok('接管后控制口可用', st.available && st.runtime.pid === second.child.pid)
    const helper = await startRealStdio('normal', first.dir)
    helper.child.stdin.end()
    await Promise.race([helper.exited, sleep(3000)])
    ok('短时实例退出不清除主登记', owner() === second.child.pid)
  } finally {
    first.child.kill()
    second.child.stdin.end()
    await Promise.race([second.exited, sleep(3000)])
  }
}

async function testClientModule() {
  console.log('\n[3] 插件侧客户端模块 app-server-proxy-client.mjs')
  const client = await import(new URL('../host/legacy-node-codex/lib/app-server-proxy-client.mjs', import.meta.url).href)
  const h = await startRealStdio('normal')
  h.request('initialize', { clientInfo: { name: 'client-test', version: '1' } }); h.note('initialized')
  h.request('thread/start', {})
  const ts = await h.waitFor((l) => l.includes('"thread/started"'))
  const tid = ts.params.thread.id
  const cfg = { proxyRuntimeFile: h.runtimeFile, steerTimeoutMs: 2500 }

  const other = JSON.stringify({ pid: 1, service: 'other' })
  writeFileSync(h.runtimeFile, other)
  await sleep(2200)
  ok('不抢占其他实例的登记', readFileSync(h.runtimeFile, 'utf8') === other)
  rmSync(h.runtimeFile)
  for (let i = 0; i < 60 && !existsSync(h.runtimeFile); i++) await sleep(100)
  ok('登记丢失后恢复原转发器', existsSync(h.runtimeFile) && JSON.parse(readFileSync(h.runtimeFile, 'utf8')).pid === h.runtime.pid)
  let st = await client.proxyStatus(cfg)
  ok('proxyStatus 读状态文件并返回 available + 空 activeTurns', st.available === true && st.activeTurns && Object.keys(st.activeTurns).length === 0, st)

  h.request('turn/start', { threadId: tid, input: [{ type: 'text', text: '任务 [complete-after-ms=700]' }] })
  await h.waitFor((l) => l.includes('"turn/started"'))
  await sleep(30)
  st = await client.proxyStatus(cfg)
  ok('proxyStatus 看到该 thread 活跃与 turnId', st.available === true && st.activeTurns[tid] && st.activeTurns[tid].turnId === 'turn-1', st.activeTurns)

  let sr = await client.proxySteer(cfg, { threadId: tid, expectedTurnId: 'turn-1', text: '客户端插话', clientUserMessageId: 'uc-evt-1' })
  ok('proxySteer 合法 → ok + deliveryMode=steer', sr.ok === true && sr.deliveryMode === 'steer' && sr.turnId === 'turn-1', sr)
  sr = await client.proxySteer(cfg, { threadId: tid, expectedTurnId: 'turn-OTHER', text: 'x' })
  ok('proxySteer 错轮 → ok:false code=turn-mismatch', sr.ok === false && sr.code === 'turn-mismatch', sr)
  await sleep(800)
  sr = await client.proxySteer(cfg, { threadId: tid, expectedTurnId: 'turn-1', text: '结束后' })
  ok('proxySteer 已结束 → ok:false code=no-active-turn', sr.ok === false && sr.code === 'no-active-turn', sr)

  // 状态文件不存在 → 结构化 not available（不抛）
  const stNone = await client.proxyStatus({ proxyRuntimeFile: join(tmpBase, 'no-such.json') })
  ok('没有转发器 → proxyStatus available:false no-proxy', stNone.available === false && stNone.code === 'no-proxy', stNone)
  const srNone = await client.proxySteer({ proxyRuntimeFile: join(tmpBase, 'no-such.json') }, { threadId: tid, expectedTurnId: 'turn-1', text: 'x' })
  ok('没有转发器 → proxySteer ok:false no-proxy', srNone.ok === false && srNone.code === 'no-proxy', srNone)

  // 伪造 service 名 / 无 token 的状态文件不被接受
  const badFile = join(tmpBase, 'bad-rt.json')
  writeFileSync(badFile, JSON.stringify({ service: 'other', port: 1, token: 'x', host: '127.0.0.1' }), 'utf8')
  ok('service 名对不上的状态文件不被当作转发器', (await client.proxyStatus({ proxyRuntimeFile: badFile })).code === 'no-proxy')

  h.child.stdin.end(); await Promise.race([h.exited, sleep(3000)])
}

async function main() {
  try { await testTransparentStdio() } catch (e) { ok('透明转发测试未抛异常', false, String(e && e.stack || e)) }
  try { await testEdgeStates() } catch (e) { ok('边界状态测试未抛异常', false, String(e && e.stack || e)) }
  try { await testMultipleOwners() } catch (e) { ok('多实例接管', false, String(e)) }
  try { await testClientModule() } catch (e) { ok('客户端模块测试未抛异常', false, String(e && e.stack || e)) }
  try { rmSync(tmpBase, { recursive: true, force: true }) } catch { /* ignore */ }
  console.log(`\n──── 汇总：PASS ${pass} / FAIL ${fail} ────`)
  if (fail) { console.log('失败项：'); for (const f of failures) console.log('  · ' + f); process.exitCode = 1 }
}

main()
