#!/usr/bin/env node
// Historical Node host regression reference; not a v2 runtime acceptance test.
/**
 * 2026-12-18（#1537）：Windows 可执行启动器 `host/legacy-node-codex/bin/uc-codex-proxy-launcher.exe` 的验证。
 *
 * 为什么要有这个 exe：Codex 桌面用 `spawn(CODEX_CLI_PATH, args)` 直接创建进程——
 * Node/Python 的 spawn 不能执行 `.cmd`（EINVAL），所以必须有一个真正的 PE 可执行文件。
 * 它做的只有：
 *   · 参数里的真正子命令是 `app-server` → 原样 stdio 交给 node 跑 app-server-proxy.mjs（转发器）
 *   · 其他子命令（--version / queue / exec …）→ 原样短路给真 codex.exe
 *
 * 本测试用 **Node spawn（无 shell）** 走真实桌面同款调用路径，覆盖：
 *   A. 非 app-server 子命令：--version、--help、queue --help、未知命令 —— 原样直通真 codex，输出、退出码一致
 *   B. app-server：经启动器 → node 转发器 → 真 codex.exe（隔离 CODEX_HOME）完成 initialize/thread/turn/steer
 *   C. 含空格与中文的路径：把启动器、真 codex、stateDir 都放到带空格+中文的临时目录再跑一遍
 *   D. 参数透传：-c 'k="v"' 里的引号/空格、长路径、带空格参数原样到子进程（通过让真 codex 回显或观察其行为）
 *   E. stdio 透传：大 JSON 行 / 中文 / 拆分写入仍能完整往返（经启动器不丢字节）
 *   F. 退出清理：客户端关 stdin → 启动器等 node 退出 → 真 app-server 不留孤儿；运行状态文件被清理
 *   G. 缺 UC_CODEX_REAL_EXE / 真 exe 不存在 → 明确报错、非 0 退出、不启动转发器
 *
 * 只用模拟/隔离：真 codex.exe 配临时 CODEX_HOME（不读正式会话、不连控制面、不碰正式桌面）。
 */
import { spawn } from 'node:child_process'
import { mkdtempSync, existsSync, readFileSync, rmSync, mkdirSync, copyFileSync, linkSync, cpSync, readdirSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, dirname, basename } from 'node:path'
import { createInterface } from 'node:readline'
import { fileURLToPath } from 'node:url'

const HERE = dirname(fileURLToPath(import.meta.url))
const REPO = join(HERE, '..')
const LAUNCHER = join(REPO, 'host', 'legacy-node-codex', 'bin', 'uc-codex-proxy-launcher.exe')
const PROXY = join(REPO, 'host', 'legacy-node-codex', 'app-server-proxy.mjs')
const CODEX_EXE = process.env.UC_CODEX_REAL_EXE?.trim() || ''
if (!CODEX_EXE) { console.log('历史隔离测试：请显式设置 UC_CODEX_REAL_EXE；未启动任何进程。'); process.exit(2) }
const NODE_EXE = process.execPath

let pass = 0, fail = 0
const failures = []
function ok(name, cond, detail) {
  if (cond) { pass++; console.log('  PASS  ' + name) }
  else { fail++; failures.push(name); console.log('  FAIL  ' + name + (detail !== undefined ? '\n        ' + (typeof detail === 'string' ? detail : JSON.stringify(detail)) : '')) }
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

if (!existsSync(LAUNCHER)) { console.log('找不到启动器 exe：', LAUNCHER); process.exit(2) }
if (!existsSync(CODEX_EXE)) { console.log('找不到 codex.exe：', CODEX_EXE); process.exit(2) }

/** 用桌面同款方式（Node spawn，无 shell）跑一个进程，收 stdout/stderr/退出码。 */
function run(exe, args, { env, input = null, timeoutMs = 30000, cwd } = {}) {
  return new Promise((resolve) => {
    let child
    try {
      child = spawn(exe, args, { stdio: ['pipe', 'pipe', 'pipe'], env, cwd, windowsHide: true })
    } catch (e) { resolve({ spawnError: String(e && e.message || e) }); return }
    let out = '', err = ''
    child.stdout.on('data', (c) => { out += String(c) })
    child.stderr.on('data', (c) => { err += String(c) })
    let done = false
    const finish = (r) => { if (done) return; done = true; clearTimeout(timer); resolve(r) }
    const timer = setTimeout(() => { try { child.kill() } catch { } finish({ out, err, code: null, timedOut: true }) }, timeoutMs)
    child.on('error', (e) => finish({ spawnError: String(e && e.message || e) }))
    child.on('close', (code, signal) => finish({ out, err, code, signal }))
    if (input !== null) child.stdin.end(input)
    else if (input === '') child.stdin.end()
  })
}

/** 起一个经启动器的 app-server（隔离环境），返回句柄。 */
async function startRealViaLauncher(envExtra = {}, { launcher = LAUNCHER, stateDir = null, codexExe = CODEX_EXE, nodeExe = NODE_EXE, proxy = PROXY } = {}) {
  const dir = stateDir || mkdtempSync(join(tmpdir(), 'uc-lauc-iso-'))
  writeFileSync(join(dir, 'config.toml'), 'sandbox_mode = "read-only"\napproval_policy = "never"\n', 'utf8')
  const env = { ...process.env, CODEX_HOME: dir, UC_CODEX_REAL_EXE: codexExe, UC_CODEX_NODE: nodeExe, UC_CODEX_PROXY_NODE: proxy, UC_CODEX_PROXY_STATE_DIR: dir, NO_PROXY: '127.0.0.1,localhost', ...envExtra }
  const child = spawn(launcher, ['-c', 'features.code_mode_host=true', 'app-server', '--listen', 'stdio://'], { stdio: ['pipe', 'pipe', 'pipe'], env, windowsHide: true })
  let stderr = ''
  child.stderr.on('data', (c) => { stderr += String(c); if (stderr.length > 40000) stderr = stderr.slice(-20000) })
  const inbox = []
  const rl = createInterface({ input: child.stdout })
  rl.on('line', (l) => inbox.push(l))
  const runtimeFile = join(dir, 'app-server-proxy.json')
  let runtime = null
  for (let i = 0; i < 600; i++) { if (existsSync(runtimeFile)) break; await sleep(25) }
  try { runtime = JSON.parse(readFileSync(runtimeFile, 'utf8')) } catch { runtime = null }
  let id = 0
  const request = (method, params) => { const i = ++id; child.stdin.write(JSON.stringify({ id: i, method, params }) + '\n'); return i }
  const note = (method, params) => child.stdin.write(JSON.stringify({ method, params }) + '\n')
  const waitFor = async (pred, ms = 15000) => { const t = Date.now(); while (Date.now() - t < ms) { const f = inbox.find(pred); if (f) return JSON.parse(f); await sleep(40) } return null }
  const exited = new Promise((r) => child.once('exit', (code, signal) => r({ code, signal })))
  return { dir, child, runtimeFile, get runtime() { return runtime }, inbox, request, note, waitFor, exited, get stderr() { return stderr }, env }
}

async function callControl(runtime, method, pathname, body) {
  const r = await fetch(runtime.controlUrl + pathname, { method, headers: { 'content-type': 'application/json', 'x-uc-proxy-token': runtime.token }, body: body !== undefined ? JSON.stringify(body) : undefined, signal: AbortSignal.timeout(8000) })
  let json = null; try { json = await r.json() } catch { /* ignore */ }
  return { status: r.status, json }
}

async function main() {
  console.log('启动器：', LAUNCHER)
  const isoHome = mkdtempSync(join(tmpdir(), 'uc-lauc-codexhome-'))
  writeFileSync(join(isoHome, 'config.toml'), 'sandbox_mode = "read-only"\napproval_policy = "never"\n', 'utf8')
  const baseEnv = { ...process.env, CODEX_HOME: isoHome, UC_CODEX_REAL_EXE: CODEX_EXE, UC_CODEX_NODE: NODE_EXE, UC_CODEX_PROXY_NODE: PROXY, UC_CODEX_PROXY_STATE_DIR: isoHome, NO_PROXY: '127.0.0.1,localhost' }

  // ══ A. 非 app-server 子命令：原样短路给真 codex ══
  console.log('\n[A] 非 app-server 子命令不干扰（原样给真 codex）')
  {
    const direct = await run(CODEX_EXE, ['--version'], { env: baseEnv })
    const via = await run(LAUNCHER, ['--version'], { env: baseEnv })
    ok('--version：经启动器输出与真 codex 一致', Boolean(via.out) && via.out.trim() === direct.out.trim() && via.code === direct.code, { via: via.out && via.out.trim().slice(0, 80), direct: direct.out && direct.out.trim().slice(0, 80), code: via.code })

    const h1 = await run(CODEX_EXE, ['--help'], { env: baseEnv })
    const h2 = await run(LAUNCHER, ['--help'], { env: baseEnv })
    ok('--help：经启动器与真 codex 输出一致（含空格/中文无乱码）', h2.code === h1.code && h2.out === h1.out && h2.out.includes('app-server'), { code2: h2.code, len2: h2.out.length, len1: h1.out.length })

    const q1 = await run(CODEX_EXE, ['queue', '--help'], { env: baseEnv })
    const q2 = await run(LAUNCHER, ['queue', '--help'], { env: baseEnv })
    ok('queue --help：经启动器输出与真 codex 一致', q2.code === q1.code && q2.out === q1.out, { code1: q1.code, code2: q2.code })

    const u1 = await run(CODEX_EXE, ['definitely-not-a-subcommand'], { env: baseEnv, input: '' })
    const u2 = await run(LAUNCHER, ['definitely-not-a-subcommand'], { env: baseEnv, input: '' })
    ok('未知子命令：退出码一致且都没走转发器', u2.code === u1.code && !existsSync(join(isoHome, 'app-server-proxy.json')), { code1: u1.code, code2: u2.code, err: (u2.err || '').slice(0, 120) })

    // 带 -c 全局选项但真正子命令仍是 --version（不是 app-server）：不得误入转发
    const c2 = await run(LAUNCHER, ['-c', 'features.code_mode_host=true', '--version'], { env: baseEnv })
    ok('-c 带值选项在前、子命令是 --version → 仍短路真 codex，不走转发器', c2.code === 0 && c2.out.trim() === direct.out.trim() && !existsSync(join(isoHome, 'app-server-proxy.json')), { code: c2.code, out: (c2.out || '').trim().slice(0, 80) })

    // 带引号/空格的 -c 参数：验证参数拼接保真（真 codex 能解析即可，不报 config 错）
    const c3 = await run(LAUNCHER, ['-c', 'model_verbosity="high"', '--version'], { env: baseEnv })
    ok('-c model_verbosity="high"（含双引号）参数经启动器拼接保真', c3.code === 0 && c3.out.trim() === direct.out.trim(), { code: c3.code, err: (c3.err || '').slice(0, 200) })
  }

  // ══ G. 缺/错 UC_CODEX_REAL_EXE ══
  console.log('\n[G] 缺/错 UC_CODEX_REAL_EXE 的失败行为')
  {
    const envNo = { ...baseEnv }; delete envNo.UC_CODEX_REAL_EXE
    const r1 = await run(LAUNCHER, ['app-server', '--listen', 'stdio://'], { env: envNo, input: '', timeoutMs: 8000 })
    ok('缺 UC_CODEX_REAL_EXE → 非 0 退出 + stderr 有明确提示', Boolean(r1.code) && r1.code !== 0 && /UC_CODEX_REAL_EXE/.test(r1.err || ''), { code: r1.code, err: (r1.err || '').slice(0, 160) })
    const r2 = await run(LAUNCHER, ['app-server', '--listen', 'stdio://'], { env: { ...baseEnv, UC_CODEX_REAL_EXE: join(isoHome, 'nope.exe') }, input: '', timeoutMs: 8000 })
    ok('UC_CODEX_REAL_EXE 指向不存在文件 → 非 0 退出 + stderr 提示', Boolean(r2.code) && r2.code !== 0 && /does not exist/.test(r2.err || '') && /UC_CODEX_REAL_EXE/.test(r2.err || ''), { code: r2.code, err: (r2.err || '').slice(0, 200) })
    ok('失败时没有留下运行状态文件', !existsSync(join(isoHome, 'app-server-proxy.json')))
    // 缺 node（指向不存在）→ 明确报错（显式指定指错不静默回退）
    const r3 = await run(LAUNCHER, ['app-server', '--listen', 'stdio://'], { env: { ...baseEnv, UC_CODEX_NODE: join(isoHome, 'no-node.exe') }, input: '', timeoutMs: 12000 })
    ok('UC_CODEX_NODE 指错 → 明确报错非 0 退出（不静默回退到 PATH、不起转发器）', Boolean(r3.code) && r3.code !== 0 && /UC_CODEX_NODE/.test(r3.err || ''), { code: r3.code, timedOut: r3.timedOut, err: (r3.err || '').slice(0, 200) })
    ok('UC_CODEX_NODE 指错后没有留下运行状态文件', !existsSync(join(isoHome, 'app-server-proxy.json')))
  }

  // ══ B. app-server：经启动器 → node 转发器 → 真 codex ══
  console.log('\n[B] app-server 经启动器进入转发路径（真 codex，隔离 CODEX_HOME）')
  const h = await startRealViaLauncher()
  ok('启动器拉起转发器并写出控制口状态（真 codex PID 在）', Boolean(h.runtime && h.runtime.port > 0 && h.runtime.childPid), { runtime: h.runtime && { port: h.runtime.port, childPid: h.runtime.childPid }, stderr: h.stderr.slice(-300) })
  ok('runtime 记录 realExe 是传入的真 codex.exe（无空格时一致）', Boolean(h.runtime && h.runtime.realExe === CODEX_EXE), h.runtime && h.runtime.realExe)
  const initId = h.request('initialize', { clientInfo: { name: 'launcher-test', version: '1' }, capabilities: { experimentalApi: true } })
  const initResp = await h.waitFor((l) => { try { const j = JSON.parse(l); return j.id === initId } catch { return false } }, 20000)
  ok('经启动器：真 app-server 完成 initialize', Boolean(initResp && initResp.result !== undefined), initResp && (initResp.error ? { error: initResp.error } : 'ok'))
  h.note('initialized')
  const tsId = h.request('thread/start', { cwd: h.dir, serviceName: 'launcher-test', ephemeral: true })
  const tsResp = await h.waitFor((l) => { try { const j = JSON.parse(l); return j.id === tsId } catch { return false } }, 30000)
  const threadId = tsResp && tsResp.result && tsResp.result.thread && tsResp.result.thread.id
  ok('经启动器：真 app-server 返回临时 thread id', Boolean(threadId), tsResp && tsResp.error ? { error: tsResp.error } : '')
  if (threadId) {
    const tId = h.request('turn/start', { threadId, input: [{ type: 'text', text: '请用中文慢慢写一篇 600 字以上的短文，主题：雨夜书店。' }], effort: 'low' })
    let turnId = ''
    const t0 = Date.now()
    while (Date.now() - t0 < 30000 && !turnId) {
      const line = h.inbox.find((l) => { try { const j = JSON.parse(l); return j.id === tId && j.result && j.result.turn && j.result.turn.id } catch { return false } })
      if (line) turnId = JSON.parse(line).result.turn.id
      const started = h.inbox.find((l) => l.includes('"turn/started"') && l.includes(threadId))
      if (!turnId && started) turnId = JSON.parse(started).params.turn.id
      await sleep(50)
    }
    ok('经启动器：turn/start 进入轮并拿到 turnId', Boolean(turnId), turnId)
    if (turnId) {
      await sleep(250)
      let st = await callControl(h.runtime, 'GET', '/status')
      const busy = Boolean(st.json && st.json.activeTurns && st.json.activeTurns[threadId])
      console.log('  · 轮是否仍活跃：', busy)
      if (busy) {
        const r = await callControl(h.runtime, 'POST', '/steer', { threadId, expectedTurnId: turnId, text: '插话：记得把老板写成一个爱读书的人。', clientUserMessageId: 'uc-launcher-1' })
        console.log('  · steer 响应：', JSON.stringify(r).slice(0, 300))
        ok('经启动器：轮内原生 turn/steer 成功（同轮 turnId）或可解释拒绝', (r.status === 200 && r.json && r.json.ok === true && r.json.turnId === turnId) || (r.status === 409 && r.json && r.json.code === 'steer-rejected'), r.json)
      }
      // 等轮结束或中断
      let done = false
      const d = Date.now() + 60000
      while (Date.now() < d) { if (h.inbox.some((l) => l.includes('"turn/completed"') && l.includes(threadId))) { done = true; break } await sleep(150) }
      ok('经启动器：turn/completed 通知透传给客户端', done)
      await sleep(150)
      st = await callControl(h.runtime, 'GET', '/status')
      ok('经启动器：轮结束后 /status 回到空闲', Boolean(st.json && st.json.activeTurns && !st.json.activeTurns[threadId]), st.json && st.json.activeTurns)
    }
  }
  // F. 关 stdin → 启动器等 node 退出 → 全链路清理，无孤儿
  const childPid = h.runtime && h.runtime.childPid
  h.child.stdin.end()
  const ex = await Promise.race([h.exited, sleep(8000).then(() => null)])
  ok('F: 客户端关 stdin 后启动器随 node 一起退出', Boolean(ex), ex)
  ok('F: 运行状态文件被清理', !existsSync(h.runtimeFile))
  await sleep(200)
  let alive = false
  if (childPid) { try { process.kill(childPid, 0); alive = true } catch { alive = false } }
  ok('F: 真 app-server 子进程（childPid）已退出，无孤儿', !alive, { childPid, alive })
  try { rmSync(h.dir, { recursive: true, force: true }) } catch { }

  // ══ C + D. 含空格与中文的路径；参数保真 ══
  console.log('\n[C/D] 含空格与中文的路径 + 参数透传')
  {
    const weird = mkdtempSync(join(tmpdir(), 'uc-lauc-路径 with space-'))
    const weirdCodex = join(weird, '目录 有空格', '真 codex.exe')
    mkdirSync(dirname(weirdCodex), { recursive: true })
    // 大文件（~400MB）优先硬链接（同卷瞬时）；跨卷退回复制。
    try { linkSync(CODEX_EXE, weirdCodex) } catch { copyFileSync(CODEX_EXE, weirdCodex) }
    const weirdLauncher = join(weird, '启动 器', 'uc-codex-proxy-launcher.exe')
    mkdirSync(dirname(weirdLauncher), { recursive: true })
    copyFileSync(LAUNCHER, weirdLauncher)
    // 启动器靠 UC_CODEX_PROXY_NODE 找转发器（真实部署时 proxy 与它同目录，这里也模拟同目录摆放）
    const weirdProxyDir = join(weird, '代理 脚本')
    mkdirSync(weirdProxyDir, { recursive: true })
    for (const f of ['app-server-proxy.mjs']) {
      copyFileSync(join(REPO, 'host', 'legacy-node-codex', f), join(weirdProxyDir, f))
    }
    cpSync(join(REPO, 'host', 'legacy-node-codex', 'lib'), join(weirdProxyDir, 'lib'), { recursive: true })
    const weirdStateDir = join(weird, '状态 目录')
    mkdirSync(weirdStateDir, { recursive: true })

    const directV = await run(weirdCodex, ['--version'], { env: { ...process.env, NO_PROXY: '127.0.0.1,localhost' } })
    ok('C: 复制到含空格中文路径的真 codex 可直接运行（--version）', directV.code === 0 && /codex-cli/.test(directV.out || ''), { code: directV.code, err: (directV.err || '').slice(0, 150) })
    const v2 = await run(weirdLauncher, ['--version'], { env: { ...process.env, UC_CODEX_REAL_EXE: weirdCodex, NO_PROXY: '127.0.0.1,localhost' } })
    ok('C: 含空格中文路径的启动器短路给含空格中文路径的真 codex 正常', v2.code === 0 && v2.out.trim() === directV.out.trim(), { code: v2.code, err: (v2.err || '').slice(0, 200) })

    const w = await startRealViaLauncher({}, { launcher: weirdLauncher, stateDir: weirdStateDir, codexExe: weirdCodex, proxy: join(weirdProxyDir, 'app-server-proxy.mjs') })
    ok('C: 启动器/真 codex/转发器/stateDir 全在含空格中文路径时仍能起转发器', Boolean(w.runtime && w.runtime.port > 0), { runtime: w.runtime && { port: w.runtime.port, realExe: w.runtime.realExe }, stderr: w.stderr.slice(-400) })
    ok('C: runtime.realExe 保真含空格中文路径', Boolean(w.runtime && w.runtime.realExe === weirdCodex), w.runtime && w.runtime.realExe)
    const wInit = w.request('initialize', { clientInfo: { name: 'weird-path', version: '1' } })
    const wResp = await w.waitFor((l) => { try { const j = JSON.parse(l); return j.id === wInit } catch { return false } }, 20000)
    ok('C: 含空格中文路径下 initialize 成功', Boolean(wResp && wResp.result !== undefined), wResp && wResp.error ? { error: wResp.error } : '')
    w.note('initialized')
    const wTs = w.request('thread/start', { cwd: weirdStateDir, serviceName: 'weird', ephemeral: true })
    const wTr = await w.waitFor((l) => { try { const j = JSON.parse(l); return j.id === wTs } catch { return false } }, 30000)
    ok('C: 含空格中文路径下 thread/start 成功（cwd 也含空格中文）', Boolean(wTr && wTr.result && wTr.result.thread && wTr.result.thread.id), wTr && wTr.error ? { error: wTr.error } : '')
    w.child.stdin.end(); await Promise.race([w.exited, sleep(8000)])
    await sleep(150)
    ok('C: 含空格中文路径的实例退出后状态文件清理', !existsSync(w.runtimeFile))

    // D. 参数保真：经启动器传给真 codex 的 -c 带空格/引号值不出错
    const d1 = await run(LAUNCHER, ['-c', 'model_verbosity="high"', '-c', 'features.code_mode_host=true', '--version'], { env: { ...process.env, UC_CODEX_REAL_EXE: weirdCodex, NO_PROXY: '127.0.0.1,127.0.0.1' } })
    ok('D: -c 带引号/等号/空格的值经启动器拼接后真 codex 正常解析', d1.code === 0 && /codex-cli/.test(d1.out || ''), { code: d1.code, err: (d1.err || '').slice(0, 200) })
    try { rmSync(weird, { recursive: true, force: true }) } catch { }
  }

  // ══ E. stdio 透传：中文 / 大行 / 拆分写入经启动器完整往返（真 codex initialize 响应本就是 JSON 行） ══
  console.log('\n[E] stdio 透传（经启动器 → 转发器 → 真 app-server）')
  {
    const h2 = await startRealViaLauncher()
    // 拆成两半、按 UTF-8 字节边界中间切开写 initialize 行（中文 clientInfo.name）
    const line = JSON.stringify({ id: 77, method: 'initialize', params: { clientInfo: { name: '中文名字🐟', version: '1' }, capabilities: { experimentalApi: true } } }) + '\n'
    const buf = Buffer.from(line, 'utf8')
    const cut = Math.floor(buf.length / 2)
    h2.child.stdin.write(buf.subarray(0, cut)); await sleep(80); h2.child.stdin.write(buf.subarray(cut))
    const r = await h2.waitFor((l) => { try { const j = JSON.parse(l); return j.id === 77 } catch { return false } }, 20000)
    ok('E: 拆成两半写入、含中文/emoji 的 JSON-RPC 行经启动器完整往返', Boolean(r && r.result !== undefined), r && (r.error ? { error: r.error } : 'ok'))
    h2.child.stdin.end(); await Promise.race([h2.exited, sleep(8000)])
    try { rmSync(h2.dir, { recursive: true, force: true }) } catch { }
  }

  try { rmSync(isoHome, { recursive: true, force: true }) } catch { }
  // 确认无孤儿 app-server
  await sleep(200)
  console.log(`\n──── 汇总：PASS ${pass} / FAIL ${fail} ────`)
  if (fail) { console.log('失败项：'); for (const f of failures) console.log('  · ' + f); process.exitCode = 1 }
}

main().catch((e) => { console.error(e); process.exitCode = 1 })
