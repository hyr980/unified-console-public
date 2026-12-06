/**
 * Codex 宿主的回调端点：办公室把「有人找你」推到这里，这里去 `codex queue` 叫醒会话。
 *
 * 为什么需要它（2026-11-18 实测结论）：
 *   办公室推送走的是 `http://<门牌号>/dsh-office/wake`（`backend/office/bridge.js` 的
 *   `PLUGIN_WAKE_PATH`），而 Codex 桌面端自己**不监听任何端口**（app-server 走 stdio）
 *   ⇒ 没有这层，办公室只能把 codex 记进 `silent`。
 *
 * 结构照搬 Antigravity 那套（`host/antigravity/lib/core.mjs` 的 `startCallbackServer`）：
 *   端口被占时先探是不是"同一个实例"（`/console/status` 答得出且 agentId/dataRoot 对得上），
 *   是就复用、不是就换随机端口并把实际端口记进 runtime.json —— 这样多开一次也不会互相踩。
 *
 * ⚠️ 回执必须诚实：`codex queue` 成功只代表"排进去了"，必须再去会话历史里确认那条
 *   eventId 真的落成了 userMessage，才算 `delivered`。没确认就回 `ok:false` + `queued:true`，
 *   办公室据此记 `silent`、下次还会补推 —— 不然就是"报成功但根本没叫醒"。
 */
import http from 'node:http'
import { existsSync, readFileSync, unlinkSync, writeFileSync, mkdirSync } from 'node:fs'
import { dirname, join } from 'node:path'
import {
  buildNudgeMessage,
  findDeliveredEvent,
  historyDbPath,
  queueDbPath,
  queueMessage,
} from './codex-queue.mjs'
import { collectCodexWorkspaces } from './workspaces.mjs'

function readJson(file, fallback) {
  try {
    if (!existsSync(file)) return fallback
    const raw = readFileSync(file, 'utf8')
    if (!raw.trim()) return fallback
    return JSON.parse(raw)
  } catch {
    return fallback
  }
}

function writeJson(file, obj) {
  mkdirSync(dirname(file), { recursive: true })
  writeFileSync(file, JSON.stringify(obj, null, 2) + '\n', 'utf8')
}

function jsonRes(res, code, obj) {
  const b = Buffer.from(JSON.stringify(obj), 'utf8')
  res.writeHead(code, { 'content-type': 'application/json; charset=utf-8', 'content-length': b.length })
  res.end(b)
}

async function readBody(req, limit = 64 * 1024) {
  const chunks = []
  let n = 0
  for await (const c of req) {
    n += c.length
    if (n > limit) throw new Error('body too large')
    chunks.push(c)
  }
  return chunks.length ? JSON.parse(Buffer.concat(chunks).toString('utf8')) : {}
}

function postJson(url, body, timeoutMs = 3000) {
  return fetch(url, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(body || {}),
    signal: AbortSignal.timeout(timeoutMs),
  }).then(async (r) => ({ ok: r.ok, status: r.status, data: await r.json().catch(() => null) }))
    .catch((e) => ({ ok: false, status: 0, data: null, error: String(e?.message || e) }))
}

/**
 * 起回调端点。
 *
 * @param {object} cfg
 * @param {string} cfg.agentId          身份（codex）
 * @param {string} cfg.consoleUrl       控制面
 * @param {string} cfg.dataRoot         数据根（判"同一实例"用）
 * @param {number} cfg.callbackPort     期望端口
 * @param {string} cfg.callbackHost     监听地址（127.0.0.1）
 * @param {string} cfg.stateDir         放 runtime.json 的目录
 * @param {(ev:string, f?:object)=>void} [cfg.log]
 * @returns {Promise<{server:object|null, hostPort:string, reused:boolean, close:()=>Promise<void>}>}
 */
export async function startWakeServer(cfg) {
  const { agentId, consoleUrl, dataRoot, callbackPort, callbackHost = '127.0.0.1' } = cfg
  const log = cfg.log || (() => {})
  const runtimeFile = join(cfg.stateDir, 'wake-runtime.json')
  const runtime = { hostPort: '' }

  const sameInstance = (state) => Boolean(
    state
    && state.agentId === agentId
    && consoleUrl
    && String(consoleUrl).replace(/\/+$/, '') === String(state.consoleUrl || '').replace(/\/+$/, '')
    && String(dataRoot || '').toLowerCase() === String(state.dataRoot || '').toLowerCase(),
  )

  async function probe(hostPort) {
    try {
      const r = await fetch(`http://${hostPort}/console/status`, { signal: AbortSignal.timeout(700) })
      const j = await r.json()
      return Boolean(j && j.ok && j.service === 'codex-console-host' && sameInstance(j.state))
    } catch {
      return false
    }
  }

  function saveRuntime(hostPort) {
    writeJson(runtimeFile, {
      pid: process.pid,
      hostPort,
      agentId,
      consoleUrl,
      dataRoot: String(dataRoot || '').toLowerCase(),
      updatedAt: new Date().toISOString(),
    })
  }

  function clearRuntimeIfOwned() {
    try {
      const cur = readJson(runtimeFile, null)
      if (cur && cur.pid === process.pid) unlinkSync(runtimeFile)
    } catch { /* ignore */ }
  }

  /**
   * 拿"该叫哪个会话"：
   *   ① 优先用**控制面的最新绑定**（`GET /bindings`，找 agentId=我 且 purpose=office 那条）
   *   ② 拿不到才退回请求体里的 `sessionId`（办公室也会带，但它可能没带——实测第一次推送
   *      回执里 `sessionId` 是空的，因为它从自己的会话表取、而那张表只认"挂着 SSE"的接入方）
   *
   * ⚠️ 顺序不能反：绑定的正本在控制面（`bindings.json`），办公室那张会话表是运行时视图；
   *    拿旧视图去叫，会把消息排进用户早就不看的会话里。
   */
  async function resolveThreadId(bodySessionId) {
    // 用户的明确改绑要能立刻生效 ⇒ 每次都问，不缓存
    try {
      const r = await fetch(`${String(consoleUrl).replace(/\/+$/, '')}/bindings`, { signal: AbortSignal.timeout(2000) })
      const j = await r.json()
      const list = Array.isArray(j && j.bindings) ? j.bindings : []
      const mine = list.find((b) => b && b.agentId === agentId && b.purpose === 'office')
      if (mine && mine.sessionId) return { threadId: String(mine.sessionId), from: 'binding', version: mine.version }
    } catch { /* 控制面没答：往下退 */ }
    const fb = String(bodySessionId || cfg.threadId || '').trim()
    return { threadId: fb, from: fb ? 'request' : 'none', version: null }
  }

  /** 真正干活的：收到 wake → 排队 → 核实 */
  async function handleWake(body) {
    const resolved = await resolveThreadId(body.sessionId)
    const threadId = resolved.threadId
    const eventId = String(body.eventId || '').trim()

    if (!threadId) {
      return {
        ok: false, code: 'no-binding', recoverable: true,
        wakeSupported: false, deliveryCapability: 'queue-only',
        error: '没有目标 Codex 会话：控制面没有 codex 的 office 绑定，请求里也没带 sessionId',
      }
    }

    // ① 已确认过的不重复排（办公室重推时靠它去重）
    if (eventId && cfg.claimed && cfg.claimed.has(eventId)) {
      return { ok: true, duplicate: true, stage: 'session_received', threadId }
    }

    // ② 先查历史：也许它已经到过了（上次排过但回执丢了）
    if (eventId) {
      const db = historyDbPath(cfg)
      const already = findDeliveredEvent(db, threadId, eventId)
      if (already && already.found) {
        if (cfg.claimed) cfg.claimed.add(eventId)
        log('wake-already-delivered', { eventId, threadId, atMs: already.atMs })
        return { ok: true, delivered: true, stage: 'session_received', threadId, deliveryCapability: 'queue-and-verify' }
      }
    }

    // ③ 排队
    //
    // ⭐ 2026-11-19：默认走**直写队列库**（`queueMessage` 的 mode='auto'，先 direct、
    //    坏了退回 cli）。实测直写 3.6 秒、走 cli 7.6 秒 —— 省掉的是
    //    「起一个 369MB 的 codex.exe，它再走一遍 RPC 写同一个库」。
    //    ⚠️ 但直写依赖 Codex 的内部格式，所以下面 ④ 的核实一步都不能省。
    const text = buildNudgeMessage(threadId, { eventId, msgId: body.msgId, seq: body.seq })
    const q = await queueMessage(cfg, threadId, text, { timeoutMs: cfg.queueTimeoutMs || 20000 })
    log(q.ok ? 'wake-queued' : 'wake-queue-failed', {
      eventId, threadId, threadFrom: resolved.from, queueId: q.queueId || null, code: q.code || null,
      // ⭐ 记下这次走的是哪条路：事后"为什么这次慢/快"只看这一格
      queueMode: q.mode || null,
      ...(q.fellBackFrom ? { fellBackFrom: String(q.fellBackFrom).slice(0, 160) } : {}),
      ...(q.directError ? { directError: String(q.directError).slice(0, 160) } : {}),
      error: q.ok ? undefined : String(q.error || '').slice(0, 300),
    })
    if (!q.ok) {
      return {
        ok: false, code: q.code || 'queue-failed', recoverable: true,
        wakeSupported: false, deliveryCapability: 'queue-only',
        error: `排队失败：${String(q.error || '').slice(0, 400)}`,
      }
    }

    // ④ 核实：去会话历史里找那条 eventId 真的落成了 userMessage
    //    ⚠️ 桌面端消费队列通常 1-3 秒；给它 cfg.verifyWaitMs 的时间，超时就如实说"排了但没确认"
    const db = historyDbPath(cfg)
    const deadline = Date.now() + (cfg.verifyWaitMs || 8000)
    while (Date.now() < deadline) {
      const r = findDeliveredEvent(db, threadId, eventId)
      if (r === null) break                       // 库打不开：查不了，别假装查了
      if (r.found) {
        if (cfg.claimed) cfg.claimed.add(eventId)
        log('wake-delivered', { eventId, threadId, queueId: q.queueId, atMs: r.atMs, turnId: r.turnId })
        return {
          ok: true, delivered: true, stage: 'session_received',
          threadId, queueId: q.queueId, deliveryCapability: 'queue-and-verify',
        }
      }
      await new Promise((r2) => setTimeout(r2, 250))
    }

    const canVerify = findDeliveredEvent(db, threadId, eventId) !== null
    log('wake-queued-unverified', { eventId, threadId, queueId: q.queueId, canVerify })
    return {
      ok: false, accepted: true, queued: true, recoverable: true,
      wakeSupported: false, deliveryCapability: 'queue-only',
      threadId, queueId: q.queueId,
      error: canVerify
        ? '已排进 Codex 队列，但在等待窗口内没在会话历史里看到它落地（桌面端可能没在跑这个会话）'
        : '已排进 Codex 队列；会话历史库不可读，无法确认落地',
    }
  }

  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url || '/', 'http://127.0.0.1')
    const p = url.pathname

    if (req.method === 'GET' && p === '/console/workspaces') {
      try {
        const workspaces = collectCodexWorkspaces(cfg.codexHome)
        return jsonRes(res, 200, { ok: true, agentId, updatedAt: Date.now(), workspaces })
      } catch (e) {
        return jsonRes(res, 500, { ok: false, error: String(e?.message || e), workspaces: [] })
      }
    }

    if (req.method === 'GET' && p === '/console/status') {
      return jsonRes(res, 200, {
        ok: true,
        service: 'codex-console-host',
        startedAt,
        state: {
          agentId,
          consoleUrl,
          dataRoot: String(dataRoot || '').toLowerCase(),
          hostPort: runtime.hostPort,
          wakeSupported: false,
          deliveryCapability: 'queue-only',
          threadId: cfg.threadId || '',
        },
      })
    }

    if (req.method !== 'POST') return jsonRes(res, 405, { ok: false, error: '只收 POST' })

    let body = {}
    try { body = await readBody(req) } catch (e) { return jsonRes(res, 400, { ok: false, error: String(e.message || e) }) }

    const who = String(body.agentId || body.memberId || '')
    if (who && who !== agentId) {
      return jsonRes(res, 200, { ok: false, code: 'agent-mismatch', error: `推来的 agent 与本进程不符（${who} !== ${agentId}）` })
    }

    if (p === '/console/wake' || p === '/dsh-office/wake' || p === '/dsh-office/online') {
      const r = await handleWake(body)
      return jsonRes(res, 200, r)
    }
    if (p === '/dsh-office/challenge') {
      const { createHash } = await import('node:crypto')
      const answer = createHash('sha256').update(`${agentId}/${String(body.nonce || '')}`, 'utf8').digest('hex')
      return jsonRes(res, 200, { ok: true, answer })
    }
    if (p === '/dsh-office/connect') {
      // 不维护常驻连接：如实说不支持，别假装成功（假装成功会让界面显示"已连接"而实际没有）
      return jsonRes(res, 200, { ok: false, error: '本端点不维护常驻连接：连／断请走控制面' })
    }
    if (p === '/dsh-office/interrupt' || p === '/console/steer') {
      return jsonRes(res, 200, { ok: false, code: 'unsupported', error: 'Codex 宿主没有"插话打断"通道' })
    }
    return jsonRes(res, 404, { ok: false, error: `没有这个端点：${p}` })
  })

  const startedAt = new Date().toISOString()

  return new Promise((resolve) => {
    const requested = Number(callbackPort) || 0
    const finish = (o) => resolve(o)

    server.once('error', async (e) => {
      if (e && e.code === 'EADDRINUSE' && requested > 0) {
        const wanted = `${callbackHost}:${requested}`
        if (await probe(wanted)) {
          runtime.hostPort = wanted
          log('wake-server-reuse-existing', { hostPort: wanted })
          return finish({ server: null, hostPort: wanted, reused: true, close: async () => {} })
        }
        // 被别的程序占着 ⇒ 换随机端口，并把实际端口记下来（别让钩子/注册去覆盖它）
        const fb = http.createServer(server.listeners('request')[0])
        fb.once('error', (e2) => {
          log('wake-server-listen-failed', { error: String(e2?.message || e2) })
          finish({ server: null, hostPort: '', reused: false, close: async () => {} })
        })
        fb.listen(0, callbackHost, () => {
          runtime.hostPort = `${callbackHost}:${fb.address().port}`
          saveRuntime(runtime.hostPort)
          log('wake-server-listening-fallback', { requested, hostPort: runtime.hostPort })
          finish({
            server: fb, hostPort: runtime.hostPort, reused: false,
            close: () => new Promise((done) => { clearRuntimeIfOwned(); fb.close(() => done()) }),
          })
        })
        return
      }
      log('wake-server-listen-failed', { error: String(e?.message || e) })
      finish({ server: null, hostPort: '', reused: false, close: async () => {} })
    })

    server.listen(requested, callbackHost, () => {
      runtime.hostPort = `${callbackHost}:${server.address().port}`
      saveRuntime(runtime.hostPort)
      log('wake-server-listening', { hostPort: runtime.hostPort })
      finish({
        server, hostPort: runtime.hostPort, reused: false,
        close: () => new Promise((done) => { clearRuntimeIfOwned(); server.close(() => done()) }),
      })
    })
  })
}

/** 把"我是谁、门牌号多少"报给控制面（办公室靠它主动推送） */
export async function registerWithConsole(cfg, hostPort) {
  const body = {
    id: cfg.agentId,
    nick: cfg.nick || cfg.agentId,
    model: cfg.model || '',
    ...(hostPort ? { host: hostPort } : {}),
    // ⭐⭐ 2026-11-19 加：把「我的排队库在哪」报到控制面。
    //
    //    为什么：用户定「不要中间有一个进程」—— 现在唤醒是
    //      办公室 → HTTP 19393（守护）→ 直写 queue_1.sqlite
    //    而守护一停整条就断（06:44 那两次 `fetch failed` 就是这么来的）。
    //    ⇒ 改成办公室**自己写库**，但办公室不可能猜出 Codex 装在哪
    //      （`queue_1.sqlite` 在 `CODEX_HOME` 下）⇒ 由这边报到控制面，它从那读。
    //
    //    ⚠️ 报的是**队列库**不是历史库：唤醒只写队列（`queue_1`），
    //       历史库（`thread_history_1`）只是用来核实"到没到"，办公室不写它。
    ...(queueDbPath(cfg) ? { wakeQueueDb: queueDbPath(cfg) } : {}),
  }
  const r = await postJson(`${String(cfg.consoleUrl).replace(/\/+$/, '')}/agents`, body, 3000)
  return { ok: r.ok && r.data?.ok !== false, status: r.status, data: r.data, error: r.error }
}

/** 登记会话（绑定只能指向登记过的会话） */
export async function registerSessionWithConsole(cfg, sessionId, workspace = '') {
  if (!sessionId) return { ok: false, error: '没有 sessionId' }
  const body = {
    agentId: cfg.agentId,
    sessionId,
    workspace: workspace || '',
    ...(cfg.hostPort ? { host: cfg.hostPort } : {}),
    nick: cfg.nick || cfg.agentId,
    model: cfg.model || '',
  }
  const r = await postJson(`${String(cfg.consoleUrl).replace(/\/+$/, '')}/sessions`, body, 3000)
  return { ok: r.ok && r.data?.ok !== false, status: r.status, data: r.data, error: r.error }
}
