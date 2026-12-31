#!/usr/bin/env node
// Historical Node host regression reference; not a v2 runtime acceptance test.
/**
 * 2026-12-18（#1534）：**隔离真机**验证 —— 真 codex.exe app-server（隔离 CODEX_HOME）经转发器。
 *
 * 与 tools/test-codex-app-server-proxy.mjs 的区别：那边子进程是假的 app-server；
 * 这里是**真的 codex.exe**，但用全新的临时 CODEX_HOME（不读正式 D:\agent\codex 的会话与队列，
 * 不连控制面，不动正式桌面进程与安装）。
 *
 * 覆盖：
 *   A. 转发器能驱动真 app-server 完成 initialize / thread/start
 *   B. 发一条会持续一段时间的 turn/start（让模型写一段长文或跑几轮），期间：
 *       - /status 看到活跃轮与 turnId
 *       - 错 expectedTurnId → 409 turn-mismatch
 *       - 对另一 thread → 409 no-active-turn
 *       - 真正 turn/steer 进去（若模型/轮次条件允许），看返回值与是否同轮
 *       - 等 turn/completed → /status 回到空闲，再 steer → 409 no-active-turn
 *   C. 若真机当前环境无法让轮长时间活跃（如模型响应极快/无法登录等），如实记录受限原因，不伪造通过。
 *
 * ⚠️ 需要正式账号的 auth：只传 CODEX_HOME 指向临时目录时，auth 需要通过环境变量或复制只读的 auth.json
 *    （本脚本**不读取也不复制**凭据内容；改用 `CODEX_HOME` 隔离时若 app-server 需要登录会直接失败 ——
 *     那就如实记为「隔离真机受登录限制」，只验证到 initialize/thread 阶段）。
 */
import { spawn } from 'node:child_process'
import { mkdtempSync, existsSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, dirname } from 'node:path'
import { createInterface } from 'node:readline'
import { fileURLToPath } from 'node:url'

const HERE = dirname(fileURLToPath(import.meta.url))
const REPO = join(HERE, '..')
const CODEX_EXE = process.env.UC_CODEX_REAL_EXE?.trim() || ''
if (!CODEX_EXE) { console.log('历史隔离测试：请显式设置 UC_CODEX_REAL_EXE；未启动任何进程。'); process.exit(2) }
const PROXY = join(REPO, 'host', 'legacy-node-codex', 'app-server-proxy.mjs')

let pass = 0, fail = 0
const failures = []
function ok(name, cond, detail) {
  if (cond) { pass++; console.log('  PASS  ' + name) }
  else { fail++; failures.push(name); console.log('  FAIL  ' + name + (detail !== undefined ? '\n        ' + (typeof detail === 'string' ? detail : JSON.stringify(detail)) : '')) }
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

async function callControl(runtime, method, pathname, body) {
  const headers = { 'content-type': 'application/json', 'x-uc-proxy-token': runtime.token }
  const r = await fetch(runtime.controlUrl + pathname, { method, headers, body: body !== undefined ? JSON.stringify(body) : undefined, signal: AbortSignal.timeout(8000) })
  let json = null; try { json = await r.json() } catch { /* ignore */ }
  return { status: r.status, json }
}

async function main() {
  if (!existsSync(CODEX_EXE)) { console.log('找不到 codex.exe，跳过隔离真机：', CODEX_EXE); process.exit(2) }
  const dir = mkdtempSync(join(tmpdir(), 'uc-codex-real-iso-'))
  console.log('隔离 CODEX_HOME =', dir)
  // 隔离 CODEX_HOME 默认为空（没有 auth.json）。**不复制、不读取任何凭据文件**（红线）。
  // 先试无登录状态下能走多远：initialize / thread/start 等协议层通常仍可用；
  // 若某一步需要登录，如实记录为「隔离真机受登录限制」，不伪造通过。
  // 用最小 config.toml 避免交互式审批。
  writeFileSync(join(dir, 'config.toml'), 'sandbox_mode = "read-only"\napproval_policy = "never"\n', 'utf8')

  // 直接 spawn 转发器 CLI（真 codex.exe 作为 --real），走真正的 stdio
  const child = spawn(process.execPath, [PROXY, '--real', CODEX_EXE, '--state-dir', dir, '--', 'app-server', '--listen', 'stdio://'], {
    stdio: ['pipe', 'pipe', 'pipe'],
    env: { ...process.env, CODEX_HOME: dir, NO_PROXY: '127.0.0.1,localhost' },
    windowsHide: true,
  })
  let stderr = ''
  child.stderr.on('data', (c) => { stderr += String(c); if (stderr.length > 20000) stderr = stderr.slice(-10000) })
  const inbox = []
  const rl = createInterface({ input: child.stdout })
  rl.on('line', (l) => inbox.push(l))
  const runtimeFile = join(dir, 'app-server-proxy.json')
  let runtime = null
  for (let i = 0; i < 400; i++) { if (existsSync(runtimeFile)) break; await sleep(25) }
  try { runtime = JSON.parse(readFileSync(runtimeFile, 'utf8')) } catch { runtime = null }
  ok('转发器已启动并写出控制口状态（真 codex.exe 为子进程）', Boolean(runtime && runtime.port > 0 && runtime.childPid), { runtime: runtime && { port: runtime.port, childPid: runtime.childPid } })
  if (!runtime) { child.kill(); rmSync(dir, { recursive: true, force: true }); console.log(stderr.slice(-2000)); process.exitCode = 1; return }

  let id = 0
  const request = (method, params) => { const i = ++id; child.stdin.write(JSON.stringify({ id: i, method, params }) + '\n'); return i }
  const note = (method, params) => child.stdin.write(JSON.stringify({ method, params }) + '\n')
  const waitFor = async (pred, ms = 15000) => { const t = Date.now(); while (Date.now() - t < ms) { const f = inbox.find(pred); if (f) return JSON.parse(f); await sleep(40) } return null }

  // A. initialize
  const initId = request('initialize', { clientInfo: { name: 'uc-iso-test', version: '1' }, capabilities: { experimentalApi: true } })
  const initResp = await waitFor((l) => { try { const j = JSON.parse(l); return j.id === initId } catch { return false } }, 20000)
  ok('真 app-server 完成 initialize（拿到 userAgent/result）', Boolean(initResp && (initResp.result !== undefined)), initResp && (initResp.error ? { error: initResp.error } : 'ok'))
  if (!initResp || initResp.error) {
    console.log('  · initialize 失败：', JSON.stringify(initResp && initResp.error).slice(0, 500))
    console.log('  · stderr 尾部：', stderr.slice(-1200))
    child.stdin.end(); await Promise.race([new Promise((r) => child.once('exit', r)), sleep(3000)])
    rmSync(dir, { recursive: true, force: true }); return finish()
  }
  note('initialized')

  // A2. thread/start（只新建一个隔离空会话，不读正式会话）
  const tsId = request('thread/start', { cwd: dir, serviceName: 'uc-iso-test', ephemeral: true })
  const tsResp = await waitFor((l) => { try { const j = JSON.parse(l); return j.id === tsId } catch { return false } }, 30000)
  const threadId = tsResp && tsResp.result && tsResp.result.thread && tsResp.result.thread.id
  ok('真 app-server 返回 thread id（隔离新会话）', Boolean(threadId), tsResp && (tsResp.error ? { error: tsResp.error } : tsResp.result && tsResp.result.thread && tsResp.result.thread.id))
  if (!threadId) {
    console.log('  · thread/start 失败：', JSON.stringify(tsResp && tsResp.error).slice(0, 500))
    console.log('  · stderr 尾部：', stderr.slice(-1200))
    child.stdin.end(); await Promise.race([new Promise((r) => child.once('exit', r)), sleep(3000)])
    rmSync(dir, { recursive: true, force: true }); return finish()
  }

  // B. turn/start —— 给一个会跑很久的提示（让模型写长文）
  const turnPrompt = '请用中文写一篇不少于 800 字的短文，主题：海边小镇的清晨。逐句慢慢写，不要压缩。'
  const turnIdReq = request('turn/start', { threadId, input: [{ type: 'text', text: turnPrompt }], effort: 'low' })
  // 等 turn/started（或 turn/start 响应）
  let started = null
  const t0 = Date.now()
  while (Date.now() - t0 < 30000) {
    const line = inbox.find((l) => l.includes('"turn/started"') && l.includes(threadId))
    if (line) { started = JSON.parse(line); break }
    const respLine = inbox.find((l) => { try { const j = JSON.parse(l); return j.id === turnIdReq && j.result && j.result.turn } catch { return false } })
    if (respLine) { started = { params: { threadId, turn: JSON.parse(respLine).result.turn } }; break }
    await sleep(60)
  }
  ok('真 app-server 接受 turn/start 并进入了轮（turn/started 或 turn/start 响应含 turn.id）', Boolean(started), started && started.params && started.params.turn && started.params.turn.id)
  const turnId = started && started.params.turn.id
  if (!turnId) {
    console.log('  · inbox 末尾：', inbox.slice(-5).map((l) => l.slice(0, 200)))
    console.log('  · stderr 尾部：', stderr.slice(-1500))
    child.stdin.end(); await Promise.race([new Promise((r) => child.once('exit', r)), sleep(3000)])
    rmSync(dir, { recursive: true, force: true }); return finish()
  }

  // 立刻看 /status（轮应处于活跃）
  let st = await callControl(runtime, 'GET', '/status')
  ok('/status 在真机轮进行中显示该 thread 活跃且 turnId 一致', Boolean(st.json && st.json.activeTurns && st.json.activeTurns[threadId] && st.json.activeTurns[threadId].turnId === turnId), st.json && st.json.activeTurns)

  // 错 expectedTurnId
  let r = await callControl(runtime, 'POST', '/steer', { threadId, expectedTurnId: 'turn-DOES-NOT-EXIST', text: '错轮测试' })
  ok('真机：错 expectedTurnId → 409 turn-mismatch', r.status === 409 && r.json && r.json.code === 'turn-mismatch', r.json)
  // 错 thread
  r = await callControl(runtime, 'POST', '/steer', { threadId: 'thread-does-not-exist', expectedTurnId: turnId, text: '错 thread' })
  ok('真机：错 threadId → 409 no-active-turn', r.status === 409 && r.json && r.json.code === 'no-active-turn', r.json)

  // 真正的 turn/steer（若该轮仍活跃且允许）
  await sleep(300)
  st = await callControl(runtime, 'GET', '/status')
  const stillBusy = Boolean(st.json && st.json.activeTurns && st.json.activeTurns[threadId])
  console.log('  · steer 前轮是否仍活跃：', stillBusy)
  if (stillBusy) {
    const steerText = '插话：请在这篇短文里把“灯塔”写进来。'
    r = await callControl(runtime, 'POST', '/steer', { threadId, expectedTurnId: turnId, text: steerText, clientUserMessageId: 'uc-iso-1' })
    console.log('  · 真机 turn/steer 响应：', JSON.stringify(r).slice(0, 500))
    if (r.status === 200 && r.json && r.json.ok === true) {
      ok('真机：合法同轮 steer → 200 ok + turnId 同轮 + deliveryMode=steer', r.json.turnId === turnId && r.json.deliveryMode === 'steer', r.json)
    } else if (r.status === 409 && r.json && r.json.code === 'steer-rejected') {
      ok('真机：app-server 明确拒绝 steer → 409 steer-rejected（原因如实返回，不静默成功）', true, r.json)
    } else if (r.status === 409 && r.json && r.json.code === 'no-active-turn') {
      // 轮已太快结束 → 说明 steer 窗口没赶上，不算失败但如实记录
      ok('真机：轮在 steer 前已结束 → 409 no-active-turn（不跨轮、不排队）', true, r.json)
    } else {
      ok('真机 steer 结果可解释（200 或 409 之一）', false, r)
    }
  } else {
    console.log('  · 轮在 300ms 内已结束，跳过实时 steer（模型响应太快）')
  }

  // 等轮或多次完成（让本轮自然结束，或中途中断）
  const deadline = Date.now() + 60000
  let completed = inbox.some((l) => l.includes('"turn/completed"') && l.includes(threadId))
  while (!completed && Date.now() < deadline) {
    const line = inbox.find((l) => l.includes('"turn/completed"') && l.includes(threadId))
    if (line) { completed = true; break }
    await sleep(200)
  }
  if (!completed) {
    // 中断这一轮：turn/interrupt
    request('turn/interrupt', { threadId, turnId })
    const d2 = Date.now() + 15000
    while (Date.now() < d2) { if (inbox.some((l) => l.includes('"turn/completed"') && l.includes(threadId))) { completed = true; break } await sleep(200) }
  }
  ok('真机：turn/completed 通知经转发器透传到客户端', completed)
  await sleep(150)
  st = await callControl(runtime, 'GET', '/status')
  ok('真机：轮结束后 /status 回到空闲（该 thread 不在 activeTurns）', Boolean(st.json && st.json.activeTurns && !st.json.activeTurns[threadId]), st.json && st.json.activeTurns)
  r = await callControl(runtime, 'POST', '/steer', { threadId, expectedTurnId: turnId, text: '轮结束后迟到插话' })
  ok('真机：轮已结束后 steer → 409 no-active-turn（不排队不跨轮）', r.status === 409 && r.json && r.json.code === 'no-active-turn', r.json)

  // C. 客户端关 stdin → 转发器与真 app-server 一起退出，状态文件清理
  child.stdin.end()
  const ex = await Promise.race([new Promise((r) => child.once('exit', (code) => r({ code }))), sleep(8000).then(() => null)])
  ok('真机：客户端关 stdin 后转发器退出并清理运行状态文件', Boolean(ex) && !existsSync(runtimeFile), ex)
  if (ex === null) try { child.kill() } catch { /* ignore */ }
  try { rmSync(dir, { recursive: true, force: true }) } catch { /* ignore */ }
  finish()
}

function finish() {
  console.log(`\n──── 隔离真机汇总：PASS ${pass} / FAIL ${fail} ────`)
  if (fail) { console.log('失败项：'); for (const f of failures) console.log('  · ' + f); process.exitCode = 1 }
}

main().catch((e) => { console.error(e); process.exitCode = 1 })
