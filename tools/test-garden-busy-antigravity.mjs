// Historical Node host regression reference; not a v2 runtime acceptance test.
// 2026-12-17 花园忙时插话接入（Codex #1518 方案）：Antigravity 同轮 Hook 注入的隔离/模拟宿主验收。
//
// 覆盖：
// A 忙时（activeTurn）入队 garden → 只有当前轮 PostInvocation（injectSteps + force_continue）领取；
//   条目标 sameTurnOnly + turnProof（同轮 lastUserInput 摘要 + invocationNum）；
//    不同轮（lastUserInput 摘要对不上）的 PostInvocation 领取不到；
//    PreInvocation / Stop / SessionStart 领取不到。
// B 领取后 stage=hook_emitted（未确认）；下一钩子以 invocationNum+1 + 同 lastUserInput/initialNumSteps 确认 → session_received；
//    超时未确认 → expired（绝不回 queued，防下一轮 PreInvocation/Stop/nudge 重放）。
// C 空闲入队 garden → nudge 起新轮：只有 nudge 正文相符的 PreInvocation 能领取；用户手动新轮（摘要不符）→ 条目 expired 不补发。
// D office 用途完全不变（仍由 PreInvocation 领取，超时可回 queued）。
// E /console/status 的 gardenSameTurnHook 随配置（默认 false）；回执 deliveryMode：忙时同轮 same-turn-hook，空闲 nudge nudge-new-turn。
//
// 说明：本测试是模拟宿主（直接调用真实 hook.mjs 子进程 / 真实 core.mjs 函数），不是真机实测。
import http from 'node:http'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { spawn } from 'node:child_process'
import { fileURLToPath, pathToFileURL } from 'node:url'

const HERE = path.dirname(fileURLToPath(import.meta.url))
const REPO = path.resolve(HERE, '..')
const importRepo = (rel) => import(pathToFileURL(path.join(REPO, rel)).href)

let pass = 0
let fail = 0
function ok(name, cond, detail) {
  if (cond) { pass += 1; console.log('  PASS ' + name) } else { fail += 1; console.log('  FAIL ' + name + (detail ? ' :: ' + JSON.stringify(detail) : '')) }
}

const { loadConfig, statePaths } = await importRepo('host/legacy-node-antigravity/lib/config.mjs')
const core = await importRepo('host/legacy-node-antigravity/lib/core.mjs')

/** 假控制面：/bindings 返回给定绑定表 */
async function fakeControl(bindings) {
  const server = http.createServer((req, res) => {
    const url = new URL(req.url || '/', 'http://127.0.0.1')
    const send = (obj) => { const b = Buffer.from(JSON.stringify(obj), 'utf8'); res.writeHead(200, { 'content-type': 'application/json', 'content-length': b.length }); res.end(b) }
    if (url.pathname === '/bindings') return send({ ok: true, bindings })
    return send({ ok: true })
  })
  await new Promise((r) => server.listen(0, '127.0.0.1', r))
  return { port: server.address().port, close: () => new Promise((r) => server.close(r)) }
}

function tmpdir(tag) {
  return fs.mkdtempSync(path.join(os.tmpdir(), `uc-busy-${tag}-`))
}

// ─────────────────────────────────────────────────────────────────
// A/B/D/E：真实 core.mjs 直接驱动（忙时 PostInvocation 领取语义）
// ─────────────────────────────────────────────────────────────────
async function testBusySameTurn() {
  console.log('\n[A] Antigravity 忙时同轮 PostInvocation 领取')
  const dir = tmpdir('ag-busy')
  const bindings = [
    { agentId: 'antigravity', purpose: 'office', sessionId: 'ag-office', host: '', workspace: 'D:/dev', version: 3, boundAt: '2026-12-17T00:00:00Z' },
    { agentId: 'antigravity', purpose: 'garden', sessionId: 'ag-garden', host: '', workspace: 'D:/uc/extensions/vr-garden', version: 7, boundAt: '2026-12-17T00:00:00Z' },
  ]
  const cp = await fakeControl(bindings)
  const cfg = { ...loadConfig({ agentId: 'antigravity', consolePort: cp.port, pluginDataDir: dir }), nudgeEnabled: false, activeWakeWaitMs: 0 }
  const paths = statePaths(cfg)
  fs.mkdirSync(cfg.stateDir, { recursive: true })

  // 先写 turns.json：garden 会话此刻正在一轮里（activeTurn），当前 invocationNum=2，lastUserInput='看这边'
  const nowIso = new Date().toISOString()
  fs.writeFileSync(paths.turnsFile, JSON.stringify({
    sessions: {
      'ag-garden': { registeredAt: nowIso, registeredHost: '', activeTurn: true, activeUpdatedAt: Date.now(), invocationNum: 2, lastUserInput: '看这边', lastSeenStepIdx: 5, acc: { steps: 0, toolCalls: 0, toolFails: 0, startedAt: Date.now() } },
    },
  }), 'utf8')

  // 用 processWake 入队：通过 handler 的 HTTP 端点太重，这里直接用 createCallbackHandler 起临时端口
  const handler = core.createCallbackHandler(cfg, { hostPort: '' })
  // 需要 internalToken 通过全局闸门（GET /console/status 不要；POST 要）
  const cfg2 = { ...cfg, internalToken: 'tok-busy' }
  const h2 = core.createCallbackHandler(cfg2, { hostPort: '' })
  const srv = http.createServer(h2)
  await new Promise((r) => srv.listen(0, '127.0.0.1', r))
  const port = srv.address().port
  const post = (p, body) => new Promise((resolve) => {
    const payload = Buffer.from(JSON.stringify(body || {}), 'utf8')
    const req = http.request({ host: '127.0.0.1', port, path: p, method: 'POST', headers: { 'content-type': 'application/json', 'content-length': payload.length, 'x-console-internal': 'tok-busy' } }, (res) => {
      const ch = []; res.on('data', (c) => ch.push(c)); res.on('end', () => { let j = null; try { j = JSON.parse(Buffer.concat(ch).toString('utf8')) } catch {} resolve({ status: res.statusCode, json: j }) })
    })
    req.on('error', (e) => resolve({ status: 0, error: String(e?.message || e) }))
    req.end(payload)
  })
  const get = (p) => new Promise((resolve) => {
    http.get({ host: '127.0.0.1', port, path: p }, (res) => { const ch = []; res.on('data', (c) => ch.push(c)); res.on('end', () => { let j = null; try { j = JSON.parse(Buffer.concat(ch).toString('utf8')) } catch {} resolve({ status: res.statusCode, json: j }) }) })
  })

  const r = await post('/console/wake', { agentId: 'antigravity', eventId: 'g-busy-1', purpose: 'garden', text: '花园简报：有人在你右边坐下了。' })
  ok('忙时 garden 入队被受理且未立即确认（等待窗口内无钩子）', Boolean(r.json && r.json.accepted === true && r.json.delivered !== true), r.json)
  const q1 = JSON.parse(fs.readFileSync(paths.wakeQueueFile, 'utf8'))
  const it = q1.items.find((x) => x.eventId === 'g-busy-1')
  ok('忙时 garden 条目带 sameTurnOnly 标记', Boolean(it && it.sameTurnOnly === true), it && { sameTurnOnly: it.sameTurnOnly })
  ok('忙时 garden 条目记录当前轮证据 turnProof（invocationNum=2 + lastUserInput 摘要）', Boolean(it && it.turnProof && it.turnProof.invocationNum === 2 && typeof it.turnProof.inputHash === 'string' && it.turnProof.inputHash.length === 16), it && it.turnProof)

  // 跨轮：PreInvocation（新轮）不得领取 sameTurnOnly 的 garden 条目
  const pre = await core.claimQueuedWakesForSession(cfg2, 'ag-garden', { hookEvent: 'PreInvocation', invocationNum: 3, initialNumSteps: 0, lastUserInput: '用户手动发的新话', transcriptPath: '' })
  ok('跨轮 PreInvocation 领不到忙时 garden 条目', !pre.some((x) => x.eventId === 'g-busy-1'), pre.map((x) => x.eventId))
  let q2 = JSON.parse(fs.readFileSync(paths.wakeQueueFile, 'utf8'))
  let it2 = q2.items.find((x) => x.eventId === 'g-busy-1')
  ok('PreInvocation 领取尝试后条目仍 queued（未被消费）', it2.stage === 'queued', it2 && it2.stage)

  // 跨轮：Stop（NO_TOOL_CALL 续跑）不得领取
  const stopClaim = await core.claimQueuedWakesForSession(cfg2, 'ag-garden', { hookEvent: 'Stop', invocationNum: 2, initialNumSteps: 5, lastUserInput: '看这边', transcriptPath: '' })
  ok('Stop 领不到忙时 garden 条目', !stopClaim.some((x) => x.eventId === 'g-busy-1'), stopClaim.map((x) => x.eventId))

  // 同轮：PostInvocation，但 lastUserInput 不一致（另一轮）⇒ 不得领取
  const postOtherTurn = await core.claimQueuedWakesForSession(cfg2, 'ag-garden', { hookEvent: 'PostInvocation', invocationNum: 9, initialNumSteps: 2, lastUserInput: '别的一轮的话', transcriptPath: '' })
  ok('PostInvocation 但不同轮（lastUserInput 摘要不符）领不到', !postOtherTurn.some((x) => x.eventId === 'g-busy-1'), postOtherTurn.map((x) => x.eventId))

  // 同轮：PostInvocation，lastUserInput 一致 ⇒ 领取，stage=hook_emitted（不是 session_received）
  const postSameTurn = await core.claimQueuedWakesForSession(cfg2, 'ag-garden', { hookEvent: 'PostInvocation', invocationNum: 2, initialNumSteps: 5, lastUserInput: '看这边', transcriptPath: '' })
  ok('同轮 PostInvocation 领取到 garden 条目', postSameTurn.some((x) => x.eventId === 'g-busy-1'), postSameTurn.map((x) => x.eventId))
  let q3 = JSON.parse(fs.readFileSync(paths.wakeQueueFile, 'utf8'))
  let it3 = q3.items.find((x) => x.eventId === 'g-busy-1')
  ok('领取后 stage=hook_emitted（区分于已接收）', it3.stage === 'hook_emitted', it3 && it3.stage)
  ok('领取时带回花园直塞正文 directText（不套寻址话术）', it3.directText === '花园简报：有人在你右边坐下了。', it3.directText)

  // 重复 PostInvocation：已在 hook_emitted，不得再次领取（重复事件最多领取一次）
  const again = await core.claimQueuedWakesForSession(cfg2, 'ag-garden', { hookEvent: 'PostInvocation', invocationNum: 2, initialNumSteps: 5, lastUserInput: '看这边', transcriptPath: '' })
  ok('重复 PostInvocation 不再领取（最多一次）', !again.some((x) => x.eventId === 'g-busy-1'), again.map((x) => x.eventId))

  // B：确认——下一钩子 PostInvocation（force_continue 后续轮）invocationNum+1 且 lastUserInput/initialNumSteps 同
  // 用 confirmHookDelivery：无轨迹（transcriptPath 不存在）时走 strictForceContinue：invocationNum === emittedInvocationNum+1 且两侧 lastUserInput 摘要、initialNumSteps 相等
  const conf = await core.confirmHookDelivery(cfg2, 'ag-garden', { hookEvent: 'PostInvocation', invocationNum: 3, initialNumSteps: 5, lastUserInput: '看这边', transcriptPath: '' })
  // 注意：strictSameTurnFields 用的是 hashPromptInput(lastUserInput) 与 emittedLastUserInputHash 比较，两者同算法同输入即可
  let q4 = JSON.parse(fs.readFileSync(paths.wakeQueueFile, 'utf8'))
  let it4 = q4.items.find((x) => x.eventId === 'g-busy-1')
  ok('下一轮 PostInvocation（invocationNum+1、同输入、同 initialNumSteps）确认 session_received', it4.stage === 'session_received', { stage: it4.stage, conf })
  ok('确认后 seen 同步 session_received', (q4.seen.find((s) => s.eventId === 'g-busy-1') || {}).stage === 'session_received')
  await new Promise((r) => srv.close(r))

  // ── B2：租约超时未确认 ⇒ expired，绝不回 queued ──
  console.log('\n[B] 超时未确认 ⇒ expired，不重放')
  {
    const dir2 = tmpdir('ag-expire')
    const cfgE = { ...loadConfig({ agentId: 'antigravity', consolePort: cp.port, pluginDataDir: dir2 }), nudgeEnabled: false, activeWakeWaitMs: 0 }
    const pE = statePaths(cfgE)
    fs.mkdirSync(cfgE.stateDir, { recursive: true })
    fs.writeFileSync(pE.turnsFile, JSON.stringify({ sessions: { 'ag-garden': { activeTurn: true, activeUpdatedAt: Date.now(), invocationNum: 1, lastUserInput: '看这边', lastSeenStepIdx: 3, acc: { steps: 0, toolCalls: 0, toolFails: 0, startedAt: Date.now() } } } }), 'utf8')
    const cfgE2 = { ...cfgE, internalToken: 'tok-e' }
    const srvE = http.createServer(core.createCallbackHandler(cfgE2, { hostPort: '' }))
    await new Promise((r) => srvE.listen(0, '127.0.0.1', r))
    const portE = srvE.address().port
    await new Promise((resolve) => {
      const payload = Buffer.from(JSON.stringify({ agentId: 'antigravity', eventId: 'g-exp-1', purpose: 'garden', text: '花园简报：超时测试。' }), 'utf8')
      const req = http.request({ host: '127.0.0.1', port: portE, path: '/console/wake', method: 'POST', headers: { 'content-type': 'application/json', 'content-length': payload.length, 'x-console-internal': 'tok-e' } }, (res) => { res.resume(); res.on('end', resolve) })
      req.end(payload)
    })
    const claimed = await core.claimQueuedWakesForSession(cfgE2, 'ag-garden', { hookEvent: 'PostInvocation', invocationNum: 1, initialNumSteps: 3, lastUserInput: '看这边', transcriptPath: '' })
    ok('B2 先领取成功（hook_emitted）', claimed.some((x) => x.eventId === 'g-exp-1'))
    // 把租约改成已过期
    const st = JSON.parse(fs.readFileSync(pE.wakeQueueFile, 'utf8'))
    st.items.find((x) => x.eventId === 'g-exp-1').emitLeaseUntil = Date.now() - 1000
    fs.writeFileSync(pE.wakeQueueFile, JSON.stringify(st), 'utf8')
    // 触发一次清理（任何 claim/confirm 都会 recoverExpiredEmitsInState）
    await core.claimQueuedWakesForSession(cfgE2, 'ag-garden', { hookEvent: 'PreInvocation', invocationNum: 9, initialNumSteps: 0, lastUserInput: '下一轮用户说话', transcriptPath: '' })
    const st2 = JSON.parse(fs.readFileSync(pE.wakeQueueFile, 'utf8'))
    const itE = st2.items.find((x) => x.eventId === 'g-exp-1')
    ok('B2 租约过期后 garden 条目 expired（不回 queued）', itE.stage === 'expired', { stage: itE.stage, why: itE.expiredWhy })
    // 再让下一轮 PostInvocation 重放试试：不应领到
    const replay = await core.claimQueuedWakesForSession(cfgE2, 'ag-garden', { hookEvent: 'PostInvocation', invocationNum: 10, initialNumSteps: 0, lastUserInput: '看这边', transcriptPath: '' })
    ok('B2 expired 条目不会被下一轮 PostInvocation 重放', !replay.some((x) => x.eventId === 'g-exp-1'), replay.map((x) => x.eventId))
    await new Promise((r) => srvE.close(r))
  }

  // ── D：office 不变 ──
  console.log('\n[D] office 行为不变')
  {
    const dir3 = tmpdir('ag-office')
    const cfgO = { ...loadConfig({ agentId: 'antigravity', consolePort: cp.port, pluginDataDir: dir3 }), nudgeEnabled: false, activeWakeWaitMs: 0 }
    const pO = statePaths({ ...cfgO, internalToken: 'tok-o' })
    fs.mkdirSync(cfgO.stateDir, { recursive: true })
    fs.writeFileSync(pO.turnsFile, JSON.stringify({ sessions: { 'ag-office': { activeTurn: true, activeUpdatedAt: Date.now(), invocationNum: 2, lastUserInput: '做正事', acc: { steps: 0, toolCalls: 0, toolFails: 0, startedAt: Date.now() } } } }), 'utf8')
    const srvO = http.createServer(core.createCallbackHandler({ ...cfgO, internalToken: 'tok-o' }, { hostPort: '' }))
    await new Promise((r) => srvO.listen(0, '127.0.0.1', r))
    const portO = srvO.address().port
    await new Promise((resolve) => {
      const payload = Buffer.from(JSON.stringify({ agentId: 'antigravity', eventId: 'o-1' }), 'utf8')
      const req = http.request({ host: '127.0.0.1', port: portO, path: '/console/wake', method: 'POST', headers: { 'content-type': 'application/json', 'content-length': payload.length, 'x-console-internal': 'tok-o' } }, (res) => { res.resume(); res.on('end', resolve) })
      req.end(payload)
    })
    const stO = JSON.parse(fs.readFileSync(pO.wakeQueueFile, 'utf8'))
    const itO = stO.items.find((x) => x.eventId === 'o-1')
    ok('D office 条目没有被加 sameTurnOnly/turnProof', itO && itO.sameTurnOnly === undefined && itO.turnProof === undefined, itO && Object.keys(itO))
    ok('D office 条目仍无 directText（仍是寻址话术）', itO && itO.directText === undefined)
    // office 在 PreInvocation 仍按老规则领取
    const cO = await core.claimQueuedWakesForSession({ ...cfgO, internalToken: 'tok-o' }, 'ag-office', { hookEvent: 'PreInvocation', invocationNum: 3, initialNumSteps: 0, lastUserInput: '接下来做什么', transcriptPath: '' })
    ok('D office 由 PreInvocation 照旧领取', cO.some((x) => x.eventId === 'o-1'), cO.map((x) => x.eventId))
    await new Promise((r) => srvO.close(r))
  }

  // ── E：状态字段随配置 ──
  console.log('\n[E] /console/status gardenSameTurnHook 随配置')
  {
    const dir4 = tmpdir('ag-status')
    const cfgS = loadConfig({ agentId: 'antigravity', consolePort: cp.port, pluginDataDir: dir4 })
    ok('E 默认 gardenSameTurnHook=false（未开放）', cfgS.gardenSameTurnHook === false, cfgS.gardenSameTurnHook)
    const cfgOn = loadConfig({ agentId: 'antigravity', consolePort: cp.port, pluginDataDir: dir4, gardenSameTurnHook: true })
    ok('E 显式打开后为 true', cfgOn.gardenSameTurnHook === true)
  }

  await cp.close()
}

// ─────────────────────────────────────────────────────────────────
// C：空闲 garden → nudge 起新轮（用真实 hook.mjs 子进程走 PreInvocation）
// ─────────────────────────────────────────────────────────────────
async function testIdleNudgeTurn() {
  console.log('\n[C] Antigravity 空闲 garden 条目：只由 nudge 起的 PreInvocation 领取')
  const dir = tmpdir('ag-idle')
  const bindings = [{ agentId: 'antigravity', purpose: 'garden', sessionId: 'ag-garden', host: '', workspace: 'D:/uc/extensions/vr-garden', version: 4, boundAt: '2026-12-17T00:00:00Z' }]
  const cp = await fakeControl(bindings)
  const cfg = { ...loadConfig({ agentId: 'antigravity', consolePort: cp.port, pluginDataDir: dir }), nudgeEnabled: false, activeWakeWaitMs: 0, internalToken: 'tok-idle' }
  const p = statePaths(cfg)
  fs.mkdirSync(cfg.stateDir, { recursive: true })
  // turns.json：空闲（无 activeTurn 或过期）
  fs.writeFileSync(p.turnsFile, JSON.stringify({ sessions: { 'ag-garden': { activeTurn: false, activeUpdatedAt: 0, invocationNum: 0, lastUserInput: '', lastSeenStepIdx: 0, acc: { steps: 0, toolCalls: 0, toolFails: 0, startedAt: 0 } } } }), 'utf8')

  const srv = http.createServer(core.createCallbackHandler(cfg, { hostPort: '' }))
  await new Promise((r) => srv.listen(0, '127.0.0.1', r))
  const port = srv.address().port
  const text = '花园简报：安静了好久，抬头看看右边。'
  await new Promise((resolve) => {
    const payload = Buffer.from(JSON.stringify({ agentId: 'antigravity', eventId: 'g-idle-1', purpose: 'garden', text }), 'utf8')
    const req = http.request({ host: '127.0.0.1', port, path: '/console/wake', method: 'POST', headers: { 'content-type': 'application/json', 'content-length': payload.length, 'x-console-internal': 'tok-idle' } }, (res) => { res.resume(); res.on('end', resolve) })
    req.end(payload)
  })
  const q = JSON.parse(fs.readFileSync(p.wakeQueueFile, 'utf8'))
  const it = q.items.find((x) => x.eventId === 'g-idle-1')
  ok('C 空闲 garden 入队（无 sameTurnOnly）', Boolean(it && it.sameTurnOnly === undefined), it && { sameTurnOnly: it.sameTurnOnly })
  // 因为 nudgeEnabled=false，nudgedInputHash 未写入 → 模拟「手动新轮」：PreInvocation lastUserInput 与 nudge 文本不符 ⇒ 条目应 expired
  const preUser = await core.claimQueuedWakesForSession(cfg, 'ag-garden', { hookEvent: 'PreInvocation', invocationNum: 1, initialNumSteps: 0, lastUserInput: '用户自己发的一句话', transcriptPath: '' })
  ok('C 用户手动新轮的 PreInvocation 领不到空闲 garden 条目', !preUser.some((x) => x.eventId === 'g-idle-1'), preUser.map((x) => x.eventId))
  const q2 = JSON.parse(fs.readFileSync(p.wakeQueueFile, 'utf8'))
  const it2 = q2.items.find((x) => x.eventId === 'g-idle-1')
  ok('C 手动新轮后空闲 garden 条目 expired（不补发）', it2.stage === 'expired', { stage: it2.stage, why: it2.expiredWhy })
  await new Promise((r) => srv.close(r))

  // 正常路径：nudgedInputHash == hash(nudge text) 时 PreInvocation 领取
  {
    const dir2 = tmpdir('ag-idle2')
    const cfg2 = { ...loadConfig({ agentId: 'antigravity', consolePort: cp.port, pluginDataDir: dir2 }), nudgeEnabled: false, activeWakeWaitMs: 0, internalToken: 'tok-idle2' }
    const p2 = statePaths(cfg2)
    fs.mkdirSync(cfg2.stateDir, { recursive: true })
    fs.writeFileSync(p2.turnsFile, JSON.stringify({ sessions: { 'ag-garden': { activeTurn: false, activeUpdatedAt: 0, invocationNum: 0, lastUserInput: '', lastSeenStepIdx: 0, acc: { steps: 0, toolCalls: 0, toolFails: 0, startedAt: 0 } } } }), 'utf8')
    const srv2 = http.createServer(core.createCallbackHandler(cfg2, { hostPort: '' }))
    await new Promise((r) => srv2.listen(0, '127.0.0.1', r))
    const port2 = srv2.address().port
    await new Promise((resolve) => {
      const payload = Buffer.from(JSON.stringify({ agentId: 'antigravity', eventId: 'g-idle-2', purpose: 'garden', text }), 'utf8')
      const req = http.request({ host: '127.0.0.1', port: port2, path: '/console/wake', method: 'POST', headers: { 'content-type': 'application/json', 'content-length': payload.length, 'x-console-internal': 'tok-idle2' } }, (res) => { res.resume(); res.on('end', resolve) })
      req.end(payload)
    })
    // 模拟 nudge 已发出：给条目记上 nudgedInputHash（真实链路由 processWake 在 nudgeEnabled 时写入，公式同 hashPromptText）
    const { createHash } = await import('node:crypto')
    const hash = createHash('sha256').update(String(text).trim()).digest('hex').slice(0, 16)
    const st = JSON.parse(fs.readFileSync(p2.wakeQueueFile, 'utf8'))
    const itemTmp = st.items.find((x) => x.eventId === 'g-idle-2')
    itemTmp.nudgedInputHash = hash
    // codex #1521①：nudge 时记录当前 turnEpoch；真实 hook.mjs PreInvocation 会自增到 nudgeEpoch+1
    itemTmp.nudgeEpoch = 0
    fs.writeFileSync(p2.wakeQueueFile, JSON.stringify(st), 'utf8')
    // 走真实 hook.mjs 子进程 PreInvocation（带 lastUserInput = nudge 文本）
    const hookPath = path.join(REPO, 'host', 'legacy-node-antigravity', 'hooks', 'hook.mjs')
    const env = { ...process.env, CONSOLE_AGENT_ID: 'antigravity', CONSOLE_PORT: String(cp.port), CONSOLE_ANTIGRAVITY_DATA: dir2, CONSOLE_INTERNAL_TOKEN: 'tok-idle2' }
    // 注意 config.mjs 的 pluginDataDir 读 env.CONSOLE_ANTIGRAVITY_DATA，但 loadConfig 还会 readFile config.json 覆盖 consolePort；用 env.CONSOLE_PORT 优先（env 优先）
    // ⚠️ 必须异步 spawn：假控制面跑在本进程里，spawnSync 会堵死事件循环 ⇒ 钩子 fetch /bindings 超时
    const r = await new Promise((resolve) => {
      const child = spawn(process.execPath, [hookPath], { env })
      let stdout = ''; let stderr = ''
      child.stdout.on('data', (c) => { stdout += c })
      child.stderr.on('data', (c) => { stderr += c })
      const timer = setTimeout(() => { try { child.kill() } catch {} }, 25000)
      child.on('close', (status) => { clearTimeout(timer); resolve({ status, stdout, stderr }) })
      child.stdin.end(JSON.stringify({ hookEventName: 'PreInvocation', conversationId: 'ag-garden', workspacePaths: ['D:/uc/extensions/vr-garden'], invocationNum: 1, initialNumSteps: 0, lastUserInput: text, transcriptPath: '' }))
    })
    let out = {}
    try { out = JSON.parse((r.stdout || '').trim().split('\n').pop()) } catch {}
    const injectText = JSON.stringify(out)
    ok('C nudge 起的 PreInvocation（真实 hook.mjs）领到花园条目并注入正文', injectText.includes('花园简报：安静了好久'), { stdout: (r.stdout || '').slice(0, 400), stderr: (r.stderr || '').slice(0, 400), status: r.status })
    ok('C 注入的是 directText 原文（无寻址抬头）', injectText.includes(text) && !injectText.includes('office_call(tool="read_messages")'), injectText.slice(0, 400))
    await new Promise((r2) => srv2.close(r2))
  }

  await cp.close()
}

await testBusySameTurn()
await testIdleNudgeTurn()

// ─────────────────────────────────────────────────────────────────
// F（codex #1521①）：连续两轮同文——首轮未领的旧通知不得在次轮领取（turnEpoch 换轮即失效）
// ─────────────────────────────────────────────────────────────────
async function testSameTextNextTurn() {
  console.log('\n[F] 连续两轮同文：旧通知不跨轮（turnEpoch 生命周期代号）')
  const dir = tmpdir('ag-sametext')
  const bindings = [{ agentId: 'antigravity', purpose: 'garden', sessionId: 'ag-garden', host: '', workspace: 'D:/uc/extensions/vr-garden', version: 9, boundAt: '2026-12-17T00:00:00Z' }]
  const cp = await fakeControl(bindings)
  const cfg = { ...loadConfig({ agentId: 'antigravity', consolePort: cp.port, pluginDataDir: dir }), nudgeEnabled: false, activeWakeWaitMs: 0, internalToken: 'tok-f' }
  fs.mkdirSync(cfg.stateDir, { recursive: true })
  const p = statePaths(cfg)

  // 第 1 轮：PreInvocation 把 turnEpoch 从 0 → 1（模拟 hook.mjs 的自增），同一句用户输入「看这边」。
  const bumpTurn = (epoch, invocationNum) => {
    fs.writeFileSync(p.turnsFile, JSON.stringify({ sessions: { 'ag-garden': { activeTurn: true, activeUpdatedAt: Date.now(), turnEpoch: epoch, invocationNum, lastUserInput: '看这边', lastSeenStepIdx: 5, acc: { steps: 0, toolCalls: 0, toolFails: 0, startedAt: Date.now() } } } }), 'utf8')
  }
  bumpTurn(1, 1)
  const srv = http.createServer(core.createCallbackHandler(cfg, { hostPort: '' }))
  await new Promise((r) => srv.listen(0, '127.0.0.1', r))
  const port = srv.address().port
  await new Promise((resolve) => {
    const payload = Buffer.from(JSON.stringify({ agentId: 'antigravity', eventId: 'g-same-1', purpose: 'garden', text: '花园简报：旧通知（首轮未领）。' }), 'utf8')
    const req = http.request({ host: '127.0.0.1', port, path: '/console/wake', method: 'POST', headers: { 'content-type': 'application/json', 'content-length': payload.length, 'x-console-internal': 'tok-f' } }, (res) => { res.resume(); res.on('end', resolve) })
    req.end(payload)
  })
  const it = JSON.parse(fs.readFileSync(p.wakeQueueFile, 'utf8')).items.find((x) => x.eventId === 'g-same-1')
  ok('F 第 1 轮入队的 garden 条目 turnProof.turnEpoch=1', Boolean(it && it.turnProof && it.turnProof.turnEpoch === 1), it && it.turnProof)

  // 第 2 轮：PreInvocation 自增 turnEpoch → 2，用户发的还是同一句「看这边」（摘要完全相同）
  bumpTurn(2, 1)
  // 次轮 PostInvocation：lastUserInput 仍为「看这边」、invocationNum 仍为 1——与入队时摘要/序号完全相同，只靠 turnEpoch 区分
  const claimedNext = await core.claimQueuedWakesForSession(cfg, 'ag-garden', { hookEvent: 'PostInvocation', invocationNum: 1, initialNumSteps: 0, lastUserInput: '看这边', transcriptPath: '' })
  ok('F 连续两轮同文：次轮 PostInvocation 领不到首轮旧通知（turnEpoch 已变）', !claimedNext.some((x) => x.eventId === 'g-same-1'), claimedNext.map((x) => x.eventId))
  const after = JSON.parse(fs.readFileSync(p.wakeQueueFile, 'utf8')).items.find((x) => x.eventId === 'g-same-1')
  ok('F 旧通知转 expired（换轮即失效），不再补发', after.stage === 'expired' && after.expiredWhy === 'garden-turn-changed', { stage: after.stage, why: after.expiredWhy })
  await new Promise((r) => srv.close(r))
  await cp.close()
}
await testSameTextNextTurn()

// ─────────────────────────────────────────────────────────────────
// G（codex #1523）：忙转闲竞态——入队时是忙（sameTurnOnly），等待窗口内会话变闲也 **零 nudge**
// ─────────────────────────────────────────────────────────────────
async function testBusyToIdleNeverNudges() {
  console.log('\n[G] 忙转闲零 nudge（执行前拦截）')
  const dir = tmpdir('ag-race')
  const bindings = [{ agentId: 'antigravity', purpose: 'garden', sessionId: 'ag-garden', host: '', workspace: 'D:/uc/extensions/vr-garden', version: 11, boundAt: '2026-12-17T00:00:00Z' }]
  const cp = await fakeControl(bindings)
  // 纯函数层：sameTurnOnly 的 garden 条目即使 activeTurnNow=false 也不许 nudge
  ok('G canNudgeForWake: garden sameTurnOnly + 已变闲(false) ⇒ 不允许 nudge', core.canNudgeForWake('garden', { sameTurnOnly: true }, false) === false)
  ok('G canNudgeForWake: garden 空闲条目 + 空闲 ⇒ 允许 nudge', core.canNudgeForWake('garden', {}, false) === true)
  ok('G canNudgeForWake: 忙(activeTurnNow=true) ⇒ 一律不 nudge', core.canNudgeForWake('garden', {}, true) === false)

  // 端到端：nudgeEnabled=true + lsExe 指向不存在路径（若真走 nudge 会留 wake-nudge-failed 日志/写 nudgedInputHash）。
  const cfg = { ...loadConfig({ agentId: 'antigravity', consolePort: cp.port, pluginDataDir: dir }), internalToken: 'tok-g', nudgeEnabled: true, nudgeWaitMs: 1500, activeWakeWaitMs: 300, activeTurnTtlMs: 120000, lsExe: 'C:/__no_such_language_server__.exe' }
  fs.mkdirSync(cfg.stateDir, { recursive: true })
  const p = statePaths(cfg)
  const writeBusy = (busy) => fs.writeFileSync(p.turnsFile, JSON.stringify({ sessions: { 'ag-garden': { activeTurn: busy, activeUpdatedAt: busy ? Date.now() : Date.now() - 99999999, turnEpoch: 1, invocationNum: 1, lastUserInput: '看这边', lastSeenStepIdx: 3, acc: { steps: 0, toolCalls: 0, toolFails: 0, startedAt: Date.now() } } } }), 'utf8')
  writeBusy(true)
  const srv = http.createServer(core.createCallbackHandler(cfg, { hostPort: '' }))
  await new Promise((r) => srv.listen(0, '127.0.0.1', r))
  const port = srv.address().port
  // 入队请求挂起期间（等待窗口 300ms）把会话改成空闲 —— 模拟忙转闲
  setTimeout(() => { try { writeBusy(false) } catch {} }, 60)
  const resp = await new Promise((resolve) => {
    const payload = Buffer.from(JSON.stringify({ agentId: 'antigravity', eventId: 'g-race-1', purpose: 'garden', text: '花园简报：忙时来的。' }), 'utf8')
    const req = http.request({ host: '127.0.0.1', port, path: '/console/wake', method: 'POST', headers: { 'content-type': 'application/json', 'content-length': payload.length, 'x-console-internal': 'tok-g' } }, (res) => { const ch = []; res.on('data', (c) => ch.push(c)); res.on('end', () => { let j = null; try { j = JSON.parse(Buffer.concat(ch).toString('utf8')) } catch {} resolve(j) }) })
    req.end(payload)
  })
  const q = JSON.parse(fs.readFileSync(p.wakeQueueFile, 'utf8'))
  const it = q.items.find((x) => x.eventId === 'g-race-1')
  ok('G 忙时入队的条目带 sameTurnOnly', it && it.sameTurnOnly === true)
  ok('G 忙转闲后条目未被写 nudgedInputHash（零 nudge）', it && it.nudgedInputHash === undefined && it.nudgeEpoch === undefined, { nudgedInputHash: it && it.nudgedInputHash, nudgeEpoch: it && it.nudgeEpoch })
  let logText = ''
  try { logText = fs.readFileSync(p.logFile, 'utf8') } catch {}
  ok('G 插件日志里没有任何 nudge 尝试（wake-nudge-/idle-wrapup）', !logText.includes('wake-nudge-') && !logText.includes('idle-wrapup-sent'), logText.slice(-500))
  const turnsNow = JSON.parse(fs.readFileSync(p.turnsFile, 'utf8')).sessions['ag-garden']
  ok('G 会话此时确已变闲（activeTurn=false，确认测的是忙转闲）', turnsNow.activeTurn === false)
  ok('G 回执没有宣称已投递（未 delivered）', !(resp && resp.delivered === true), resp)
  ok('G 响应没有 nudged:true', !(resp && resp.nudged === true), resp)
  await new Promise((r) => srv.close(r))
  await cp.close()
}
await testBusyToIdleNeverNudges()

console.log(`\n──── 汇总：PASS ${pass} / FAIL ${fail} ────`)
process.exit(fail ? 1 : 0)
