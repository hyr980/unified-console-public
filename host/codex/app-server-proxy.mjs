#!/usr/bin/env node
/**
 * Codex App Server 透明 stdio 转发器（UC 本机 turn/steer 原型）。
 *
 * ## 它坐在哪
 *
 *   Codex 桌面/客户端 ──stdio(JSON-RPC 行)──> 本转发器 ──stdio──> 真正的 codex.exe app-server
 *
 *   客户端发出的每个字节原样交给子进程；子进程 stdout 的每一行原样交还客户端。
 *   **唯一被吞掉的行**：本转发器自己注入的 `turn/steer` 请求的响应（id 带本进程随机前缀）。
 *   客户端请求、客户端响应、服务端请求、服务端通知全部透传，不改写、不重排。
 *
 * ## 为什么需要它
 *
 *   Codex 桌面（Windows）把 `codex app-server` 当 stdio 子进程拉起，没有任何本地可连接端点；
 *   UC 办公室/花园只能直写 `queue_1.sqlite`（排队，忙时进不了当前轮）。
 *   桌面支持用环境变量 `CODEX_CLI_PATH` 覆盖 codex 可执行文件（受支持入口，见
 *   `.vite__build__app-server-host.js` 的 `es()`/`h()`：`source:"override"`）。
 *   把 `CODEX_CLI_PATH` 指向一个转发器启动器，转发器再拉起真正的 codex.exe，
 *   就能在保持原 stdio 协议不变的前提下，旁路观察 turn 生命周期并注入原生 `turn/steer`。
 *
 * ## 本机授权控制口
 *
 *   只监听 127.0.0.1 的临时端口；每个请求必须带 `x-uc-proxy-token`（启动时随机生成、
 *   写进 stateDir 的 `app-server-proxy.json`，仅运行账号可读）。无 token / 错 token → 401。
 *   - `GET /status`：返回 `activeTurns`（threadId → {turnId, state}）
 *   - `POST /steer`：{threadId, expectedTurnId, text, [clientUserMessageId]}
 *       忙时（该 thread 有活跃 turn）校验 threadId 存在、活跃 turnId === expectedTurnId，
 *       通过才向 app-server 注入原生 `turn/steer`；错轮/无活跃轮直接拒绝（409），
 *       **绝不写队列、绝不改投别的轮**。
 *
 * ## 边界（原型）
 *
 *   - 只在 stdio 模式下有意义；`--listen ws://` 的原生监听不走这里。
 *   - 忙闲状态靠观察本进程内客户端的 `turn/start` 请求/响应与 `turn/started`/`turn/completed`
 *     等通知维护；`thread/status/changed` 只作补充。刚发出 turn/start 还没拿到 turn.id 时
 *     状态是 `starting`（turnId=null）：此时既不能插话也不能断定空闲。
 *   - 不知道的 thread 请求 status 时报 `idle`（本进程没见过它有活跃轮）。
 */
import http from 'node:http'
import { spawn } from 'node:child_process'
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs'
import { randomBytes, timingSafeEqual } from 'node:crypto'
import { homedir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

export const PROXY_SERVICE = 'uc-codex-app-server-proxy'
export const RUNTIME_FILE_NAME = 'app-server-proxy.json'
const OWN_ID_PREFIX = 'uc-proxy-'
const MAX_BODY = 128 * 1024
const MAX_LINE_BUF = 64 * 1024 * 1024

function usage() {
  return [
    '用法: node app-server-proxy.mjs --real <真正的codex可执行文件> [--state-dir <目录>] [--control-port <端口>] -- [传给 codex 的参数...]',
    '或设置环境变量 UC_CODEX_REAL_EXE（必填）、UC_CODEX_PROXY_STATE_DIR 或 CONSOLE_CODEX_STATE_DIR（状态目录）。',
  ].join('\n')
}

export function parseProxyArgs(argv) {
  const out = { real: '', stateDir: '', controlPort: 0, forward: [] }
  let i = 0
  let sawDash = false
  for (; i < argv.length; i++) {
    const a = argv[i]
    if (a === '--') { sawDash = true; i++; break }
    if (a === '--real') { out.real = String(argv[++i] || ''); continue }
    if (a === '--state-dir') { out.stateDir = String(argv[++i] || ''); continue }
    if (a === '--control-port') { out.controlPort = Number(argv[++i]) || 0; continue }
    if (a === '--help' || a === '-h') { out.help = true; continue }
    // 其余参数原样转给真正的 codex（兼容不写 `--` 的调用）
    out.forward = argv.slice(i)
    return out
  }
  if (sawDash) out.forward = argv.slice(i)
  return out
}

function writeJsonAtomic(file, obj) {
  mkdirSync(dirname(file), { recursive: true })
  const tmp = `${file}.${process.pid}.${Date.now()}.tmp`
  writeFileSync(tmp, JSON.stringify(obj, null, 2) + '\n', 'utf8')
  renameSync(tmp, file)
}

function defaultStateDir() {
  const env = process.env
  if (env.UC_CODEX_PROXY_STATE_DIR) return env.UC_CODEX_PROXY_STATE_DIR
  if (env.CONSOLE_CODEX_STATE_DIR) return env.CONSOLE_CODEX_STATE_DIR
  const codexHome = env.CODEX_HOME || join(homedir(), '.codex')
  return join(codexHome, 'unified-console-state')
}

function tokenOk(provided, want) {
  if (typeof provided !== 'string' || !provided || !want) return false
  const a = Buffer.from(provided, 'utf8')
  const b = Buffer.from(want, 'utf8')
  if (a.length !== b.length) return false
  try { return timingSafeEqual(a, b) } catch { return false }
}

function jsonRes(res, code, obj) {
  const b = Buffer.from(JSON.stringify(obj), 'utf8')
  res.writeHead(code, { 'content-type': 'application/json; charset=utf-8', 'content-length': b.length, 'cache-control': 'no-store' })
  res.end(b)
}

/**
 * 启动转发器（也是 CLI 入口调用的函数）。
 * @param {object} o
 * @param {string} o.real             真正的 codex 可执行文件
 * @param {string[]} [o.forward]      传给它的参数
 * @param {string} [o.stateDir]       写运行状态的目录
 * @param {string} [o.host]           控制口监听地址，固定 127.0.0.1
 * @param {number} [o.controlPort]    控制口端口，0=临时端口
 * @param {number} [o.steerTimeoutMs] 等 app-server 回 turn/steer 的上限
 * @param {NodeJS.ReadableStream} [o.input]   客户端 stdin（默认 process.stdin；测试注入用）
 * @param {NodeJS.WritableStream} [o.output]  客户端 stdout（默认 process.stdout；测试注入用）
 * @param {boolean} [o.manageProcess=false]   true=作为 CLI 入口：子进程退出时结束本进程并从 stdin 收尾
 */
export async function startAppServerProxy(o = {}) {
  const real = String(o.real || '').trim()
  if (!real) throw new Error('缺少真正的 codex 可执行文件路径（--real 或 UC_CODEX_REAL_EXE）')
  const forward = Array.isArray(o.forward) ? o.forward.map(String) : []
  const stateDir = o.stateDir || defaultStateDir()
  const host = '127.0.0.1'
  const controlPort = Number(o.controlPort) || 0
  const steerTimeoutMs = Number(o.steerTimeoutMs) || 5000
  const input = o.input || process.stdin
  const output = o.output || process.stdout
  const manageProcess = o.manageProcess === true
  const token = randomBytes(24).toString('hex')
  const nonce = randomBytes(4).toString('hex')
  const idPrefix = `${OWN_ID_PREFIX}${nonce}-`
  const startedAt = new Date().toISOString()
  const runtimeFile = join(stateDir, RUNTIME_FILE_NAME)

  // 子进程环境：去掉会让真 codex 误认“自己就是转发器/启动器”的变量，并把运行时路径指回真 exe。
  const childEnv = { ...process.env }
  delete childEnv.CODEX_CLI_PATH
  delete childEnv.UC_CODEX_PROXY_STATE_DIR
  delete childEnv.UC_CODEX_REAL_EXE
  childEnv.CODEX_APP_RUNTIME_CLI_PATH = real

  const child = spawn(real, forward, {
    stdio: ['pipe', 'pipe', 'inherit'],
    env: childEnv,
    windowsHide: true,
  })

  let childAlive = false
  let spawnError = null
  /** @type {Map<string, {turnId: string|null, source: string, updatedAt: number}>} */
  const threads = new Map()
  /** 本转发器注入请求的等待者 id → {resolve,reject,timer} */
  const ownPending = new Map()
  /** 客户端发出的请求 id → {method, threadId}（用于跟上 turn/start 的请求-响应时序） */
  const clientPending = new Map()
  /** app-server 发给客户端的请求 id（客户端对它们的响应不是客户端请求的响应） */
  const serverRequestIds = new Set()
  let ownSeq = 0
  let closing = false
  let server = null
  let port = 0

  child.on('spawn', () => {
    childAlive = true
    threads.clear()
  })
  child.on('error', (e) => {
    spawnError = e
    childAlive = false
  })

  function ownRequest(method, params) {
    return new Promise((resolveP, rejectP) => {
      if (!childAlive) { rejectP(Object.assign(new Error('app-server-unavailable'), { code: 'app-server-unavailable' })); return }
      const id = `${idPrefix}${++ownSeq}`
      const timer = setTimeout(() => {
        ownPending.delete(id)
        rejectP(Object.assign(new Error(`${method} 超时（${steerTimeoutMs}ms）`), { code: 'steer-timeout' }))
      }, steerTimeoutMs)
      if (typeof timer.unref === 'function') timer.unref()
      ownPending.set(id, { resolve: resolveP, reject: rejectP, timer })
      const line = JSON.stringify({ id, method, params }) + '\n'
      try { child.stdin.write(line) } catch (e) {
        clearTimeout(timer)
        ownPending.delete(id)
        rejectP(Object.assign(new Error(String(e?.message || e)), { code: 'app-server-unavailable' }))
      }
    })
  }

  function rejectOwnPending(code, message) {
    for (const [id, w] of ownPending) {
      clearTimeout(w.timer)
      ownPending.delete(id)
      w.reject(Object.assign(new Error(message), { code }))
    }
  }

  function observeServerMessage(msg) {
    const method = msg && typeof msg.method === 'string' ? msg.method : ''
    const params = msg && typeof msg.params === 'object' && msg.params ? msg.params : {}
    if (method === 'turn/started') {
      const tid = typeof params.threadId === 'string' ? params.threadId : ''
      const turnId = params.turn && typeof params.turn.id === 'string' ? params.turn.id : ''
      if (tid && turnId) threads.set(tid, { turnId, source: 'turn/started', updatedAt: Date.now() })
      return
    }
    if (method === 'turn/completed') {
      const tid = typeof params.threadId === 'string' ? params.threadId : ''
      const turnId = params.turn && typeof params.turn.id === 'string' ? params.turn.id : ''
      if (!tid) return
      const cur = threads.get(tid)
      // 只有完成的是当前观察到的活跃轮（或当前轮 id 未知时）才清掉；旧轮完成不影响新轮。
      if (cur && (!turnId || cur.turnId === null || cur.turnId === turnId)) threads.delete(tid)
      return
    }
    if (method === 'thread/status/changed') {
      const tid = typeof params.threadId === 'string' ? params.threadId : ''
      const type = params.status && typeof params.status.type === 'string' ? params.status.type : ''
      if (!tid) return
      if (type === 'idle' || type === 'notLoaded' || type === 'systemError') {
        threads.delete(tid)
      } else if (type === 'active' && !threads.has(tid)) {
        threads.set(tid, { turnId: null, source: 'thread/status/changed', updatedAt: Date.now() })
      }
      return
    }
    if (method === 'thread/closed') {
      const tid = typeof params.threadId === 'string' ? params.threadId : ''
      if (tid) threads.delete(tid)
      return
    }
  }

  /** 处理来自 app-server stdout 的一行；返回 true 表示这行属于本转发器、应吞掉。 */
  function handleServerLine(rawLine) {
    let msg = null
    try { msg = JSON.parse(rawLine) } catch { return false }
    if (!msg || typeof msg !== 'object') return false
    if (typeof msg.method === 'string') {
      if (msg.id !== undefined && msg.id !== null) serverRequestIds.add(String(msg.id))
      observeServerMessage(msg)
      return false
    }
    if (msg.id === undefined || msg.id === null) return false
    const sid = String(msg.id)
    // 本转发器自己注入请求的响应：交给等待者并吞掉，绝不能漏给客户端。
    if (sid.startsWith(idPrefix)) {
      const w = ownPending.get(sid)
      if (w) {
        ownPending.delete(sid)
        clearTimeout(w.timer)
        if (msg.error) {
          const err = Object.assign(new Error(String(msg.error.message || 'steer-rejected')), { code: 'steer-rejected', data: msg.error.data })
          w.reject(err)
        } else {
          w.resolve(msg.result || {})
        }
      }
      return true
    }
    // 客户端请求的响应（服务端 → 客户端）。只关心 turn/start 的响应：拿到 turn.id 后立刻标记活跃，
    // 这样在 turn/started 通知到达之前也能正确校验 expectedTurnId。
    const pending = clientPending.get(sid)
    if (pending) {
      clientPending.delete(sid)
      if (pending.method === 'turn/start') {
        const tid = pending.threadId
        if (!tid) return false
        if (msg.error) {
          const cur = threads.get(tid)
          if (cur && cur.turnId === null && cur.source === 'turn/start-request') threads.delete(tid)
          return false
        }
        const turnId = msg.result && msg.result.turn && typeof msg.result.turn.id === 'string' ? msg.result.turn.id : ''
        if (turnId) threads.set(tid, { turnId, source: 'turn/start-response', updatedAt: Date.now() })
      }
    }
    return false
  }

  function handleClientLine(rawLine) {
    let msg = null
    try { msg = JSON.parse(rawLine) } catch { return }
    if (!msg || typeof msg !== 'object' || msg.id === undefined || msg.id === null) return
    const sid = String(msg.id)
    if (typeof msg.method !== 'string') return // 客户端发回来的响应（对服务端请求）：无需观察
    if (msg.method === 'turn/start') {
      const tid = msg.params && typeof msg.params.threadId === 'string' ? msg.params.threadId : ''
      clientPending.set(sid, { method: 'turn/start', threadId: tid })
      if (tid && !threads.has(tid)) {
        // 客户端已发出 turn/start、还没拿到响应：会话即将/正在忙，但活跃 turnId 尚不可知。
        threads.set(tid, { turnId: null, source: 'turn/start-request', updatedAt: Date.now() })
      }
    }
  }

  // ── 客户端 stdin → 子进程 stdin：逐字节原样转发，同时旁路观察（只读不改） ──
  let inBuf = Buffer.alloc(0)
  let stdinEnded = false
  input.on('data', (chunk) => {
    try { if (child.stdin.writable) child.stdin.write(chunk) } catch { /* 子进程退出时由 exit 统一收尾 */ }
    inBuf = inBuf.length ? Buffer.concat([inBuf, chunk]) : chunk
    let idx
    while ((idx = inBuf.indexOf(0x0a)) >= 0) {
      const line = inBuf.subarray(0, idx).toString('utf8').replace(/\r$/, '').trim()
      inBuf = inBuf.subarray(idx + 1)
      if (line) handleClientLine(line)
    }
    if (inBuf.length > MAX_LINE_BUF) inBuf = Buffer.alloc(0)
  })
  input.on('end', () => {
    stdinEnded = true
    try { child.stdin.end() } catch { /* ignore */ }
  })
  input.on('error', () => { /* 客户端先断开时不让转发器崩 */ })
  child.stdin.on('error', () => { /* EPIPE：子进程先退，由 exit 收尾 */ })

  // ── 子进程 stdout → 客户端 stdout：逐行检查，只吞掉本转发器的响应 ──
  let outBuf = Buffer.alloc(0)
  child.stdout.on('data', (chunk) => {
    outBuf = outBuf.length ? Buffer.concat([outBuf, chunk]) : chunk
    let idx
    let pendingOut = []
    while ((idx = outBuf.indexOf(0x0a)) >= 0) {
      const raw = outBuf.subarray(0, idx + 1)
      outBuf = outBuf.subarray(idx + 1)
      const line = raw.toString('utf8').replace(/\r?\n$/, '').trim()
      if (line && handleServerLine(line)) continue
      pendingOut.push(Buffer.from(raw))
    }
    if (pendingOut.length) {
      try { output.write(Buffer.concat(pendingOut)) } catch { /* 客户端已关 */ }
    }
    if (outBuf.length > MAX_LINE_BUF) {
      try { output.write(outBuf) } catch { /* ignore */ }
      outBuf = Buffer.alloc(0)
    }
  })
  child.stdout.on('end', () => {
    if (outBuf.length) { try { output.write(outBuf) } catch { /* ignore */ } outBuf = Buffer.alloc(0) }
  })

  // ── 本机授权控制口 ──
  async function readBody(req) {
    const chunks = []
    let n = 0
    for await (const c of req) {
      n += c.length
      if (n > MAX_BODY) throw Object.assign(new Error('body too large'), { status: 413 })
      chunks.push(c)
    }
    if (!chunks.length) return {}
    return JSON.parse(Buffer.concat(chunks).toString('utf8'))
  }

  function activeTurnsJson() {
    const out = {}
    for (const [tid, e] of threads) out[tid] = { turnId: e.turnId, state: e.turnId ? 'active' : 'starting' }
    return out
  }

  async function handleSteer(body) {
    const threadId = typeof body.threadId === 'string' ? body.threadId.trim() : ''
    const expectedTurnId = typeof body.expectedTurnId === 'string' ? body.expectedTurnId.trim() : ''
    const text = typeof body.text === 'string' ? body.text : ''
    if (!threadId || !expectedTurnId) {
      return [400, { ok: false, code: 'invalid-params', error: 'threadId 与 expectedTurnId 必填' }]
    }
    if (!text.trim()) return [400, { ok: false, code: 'empty-text', error: '插话正文不能为空' }]
    if (!childAlive) return [503, { ok: false, code: 'app-server-unavailable', error: 'app-server 子进程不在运行' }]
    const cur = threads.get(threadId)
    if (!cur) {
      return [409, { ok: false, code: 'no-active-turn', error: `会话 ${threadId} 当前没有活跃轮，不能插话（不排队）` }]
    }
    if (cur.turnId === null) {
      return [409, { ok: false, code: 'active-turn-unknown', error: `会话 ${threadId} 正在启动/状态变化中，活跃 turnId 尚未确认` }]
    }
    if (cur.turnId !== expectedTurnId) {
      return [409, { ok: false, code: 'turn-mismatch', error: `expectedTurnId 与活跃轮不一致（实际 ${cur.turnId}）`, activeTurnId: cur.turnId }]
    }
    const clientUserMessageId = typeof body.clientUserMessageId === 'string' && body.clientUserMessageId.trim()
      ? body.clientUserMessageId.trim().slice(0, 200) : undefined
    const params = {
      threadId,
      expectedTurnId,
      input: [{ type: 'text', text }],
      ...(clientUserMessageId ? { clientUserMessageId } : {}),
    }
    try {
      const result = await ownRequest('turn/steer', params)
      const turnId = result && typeof result.turnId === 'string' ? result.turnId : expectedTurnId
      return [200, { ok: true, accepted: true, threadId, turnId, expectedTurnId, deliveryMode: 'steer' }]
    } catch (e) {
      const code = e && e.code ? e.code : 'steer-failed'
      const status = code === 'steer-timeout' ? 504 : (code === 'steer-rejected' ? 409 : 502)
      return [status, { ok: false, code, error: String(e?.message || e) }]
    }
  }

  server = http.createServer(async (req, res) => {
    try {
      const provided = req.headers['x-uc-proxy-token']
      if (!tokenOk(Array.isArray(provided) ? provided[0] : provided, token)) {
        return jsonRes(res, 401, { ok: false, code: 'unauthorized', error: '缺少或错误的 x-uc-proxy-token' })
      }
      const url = new URL(req.url || '/', 'http://127.0.0.1')
      if (req.method === 'GET' && url.pathname === '/status') {
        const q = url.searchParams.get('threadId')
        const activeTurns = activeTurnsJson()
        return jsonRes(res, 200, {
          ok: true,
          service: PROXY_SERVICE,
          startedAt,
          childPid: child.pid ?? null,
          alive: childAlive,
          supportsSteer: true,
          ...(q ? { activeTurns: activeTurns[q] ? { [q]: activeTurns[q] } : {} } : { activeTurns }),
        })
      }
      if (req.method === 'POST' && url.pathname === '/steer') {
        let body = {}
        try { body = await readBody(req) } catch (e) { return jsonRes(res, e.status || 400, { ok: false, code: 'bad-request', error: String(e?.message || e) }) }
        const [code, out] = await handleSteer(body && typeof body === 'object' ? body : {})
        return jsonRes(res, code, out)
      }
      return jsonRes(res, 404, { ok: false, code: 'not-found', error: `没有这个端点：${req.method} ${url.pathname}` })
    } catch (e) {
      return jsonRes(res, 500, { ok: false, code: 'internal-error', error: String(e?.message || e) })
    }
  })

  await new Promise((resolveP, rejectP) => {
    server.once('error', rejectP)
    server.listen(controlPort, host, () => { port = server.address().port; resolveP() })
  })

  if (!child.pid) {
    // spawn 同步失败（很少见，多数错误走 error 事件）—— 等一小会儿让 error 事件到达
    await new Promise((r) => setTimeout(r, 100))
  }
  if (spawnError || !child.pid) {
    try { server.close() } catch { /* ignore */ }
    throw new Error(`无法启动真正的 app-server：${String(spawnError?.message || 'spawn 失败')}`)
  }

  const runtime = {
    service: PROXY_SERVICE,
    pid: process.pid,
    host,
    port,
    token,
    controlUrl: `http://${host}:${port}`,
    realExe: real,
    childPid: child.pid,
    startedAt,
  }
  writeJsonAtomic(runtimeFile, runtime)

  let cleaned = false
  function cleanupRuntime() {
    if (cleaned) return
    cleaned = true
    try { server.close() } catch { /* ignore */ }
    try {
      // 只有文件还是本进程写的才删
      const cur = existsSync(runtimeFile) ? JSON.parse(readFileSync(runtimeFile, 'utf8')) : null
      if (cur && cur.pid === process.pid && cur.token === token) rmSync(runtimeFile, { force: true })
    } catch { /* ignore */ }
  }

  const exited = new Promise((resolveP) => {
    child.once('exit', (code, signal) => {
      childAlive = false
      rejectOwnPending('app-server-exited', `app-server 已退出（code=${code} signal=${signal ?? ''}）`)
      cleanupRuntime()
      resolveP({ code: code ?? 1, signal: signal ?? null })
    })
  })
  // 子进程退出：清理状态与等待者；CLI 模式下交还退出码（稍等 stdout 冲刷）。
  exited.then(({ code }) => {
    if (closing) return
    closing = true
    if (manageProcess) {
      setTimeout(() => { process.exit(code || 0) }, 30).unref?.()
      // 不强行立刻退出以免截断已写出的 stdout；stdin 可能仍被客户端占着，主动释放
      try { process.stdin.pause() } catch { /* ignore */ }
    }
  })

  // 父进程退出时把子进程也带走，不留孤儿 app-server 占着会话库。
  let childGone = false
  child.once('exit', () => { childGone = true })
  const killChildOnExit = () => {
    if (childGone) return
    try { child.kill() } catch { /* ignore */ }
  }
  if (manageProcess) {
    process.once('exit', killChildOnExit)
    // 客户端 stdin 被关闭（桌面退出了）：把子进程也带走，否则它会成为孤儿继续占着会话库。
    input.once('end', () => { if (!childGone) { try { child.kill() } catch { /* ignore */ } } })
  }

  const api = {
    port,
    runtimeFile,
    runtime,
    child,
    threads,
    controlUrl: runtime.controlUrl,
    token,
    exits: exited,
    async close() {
      if (closing) { await exited; return }
      closing = true
      rejectOwnPending('proxy-closed', '转发器关闭')
      cleanupRuntime()
      try { child.stdin.end() } catch { /* ignore */ }
      try { child.kill() } catch { /* ignore */ }
      await exited
    },
  }
  return api
}

const isMain = (() => {
  try { return process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url) } catch { return false }
})()

if (isMain) {
  const a = parseProxyArgs(process.argv.slice(2))
  if (a.help) { process.stdout.write(usage() + '\n'); process.exit(0) }
  const real = a.real || process.env.UC_CODEX_REAL_EXE || ''
  if (!real) { process.stderr.write(usage() + '\n'); process.exit(2) }
  if (!existsSync(real)) { process.stderr.write(`[uc-codex-proxy] 找不到真正的 codex 可执行文件：${real}\n`); process.exit(2) }
  startAppServerProxy({
    real,
    forward: a.forward,
    stateDir: a.stateDir || undefined,
    controlPort: a.controlPort || undefined,
    manageProcess: true,
  }).catch((e) => {
    process.stderr.write(`[uc-codex-proxy] 启动失败：${String(e?.message || e)}\n`)
    process.exit(1)
  })
}
