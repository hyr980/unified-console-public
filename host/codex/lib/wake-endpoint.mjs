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
   * 唤醒用的 purpose 归一化：从请求体读，缺省回落 office。
   *
   * ⭐ 2026-12-13（花园接入）：同一个 agent 现在会同时有 office 与 garden 两条绑定，
   *    唤起时必须按 purpose 各找各的，绝不能串线。
   *    统一规则（三个宿主一致）：`String(body.purpose || '').trim() || 'office'`。
   *    ⚠️ 不传 purpose 的老调用方 ⇒ 恒为 'office' ⇒ 查的绑定、拼的正文与改动前一致。
   */
  function purposeOf(body) {
    return String((body && body.purpose) || '').trim() || 'office'
  }

  /** 在途/已确认去重键：office 用裸 eventId，其余 purpose 加前缀（理由见 `handleWake`） */
  function dedupeKeyOf(purpose, eventId) {
    const id = String(eventId || '')
    if (!id) return ''
    return purpose === 'office' ? id : `${purpose}:${id}`
  }

  /**
   * 拿"该叫哪个会话"：
   *   ① 优先用**控制面的最新绑定**（`GET /bindings`，找 agentId=我 且 purpose=**该 purpose** 那条）
   *   ② 拿不到才退回请求体里的 `sessionId`（办公室也会带，但它可能没带——实测第一次推送
   *      回执里 `sessionId` 是空的，因为它从自己的会话表取、而那张表只认"挂着 SSE"的接入方）
   *
   * ⚠️ 顺序不能反：绑定的正本在控制面（`bindings.json`），办公室那张会话表是运行时视图；
   *    拿旧视图去叫，会把消息排进用户早就不看的会话里。
   *
   * ⚠️⚠️ purpose 必须透到这一层（2026-12-13）：原来写死 `purpose === 'office'`，
   *    garden 绑定存在时**永远查不到**它 ⇒ 要么回退到请求体里的 sessionId（可能是错的），
   *    要么直接报 no-binding。现在按传入的 purpose 找；缺省 office 时与原来等价。
   */
  async function resolveThreadId(bodySessionId, purpose = 'office') {
    // 用户的明确改绑要能立刻生效 ⇒ 每次都问，不缓存
    try {
      const r = await fetch(`${String(consoleUrl).replace(/\/+$/, '')}/bindings`, { signal: AbortSignal.timeout(2000) })
      const j = await r.json()
      const list = Array.isArray(j && j.bindings) ? j.bindings : []
      const mine = list.find((b) => b && b.agentId === agentId && b.purpose === purpose)
      if (mine && mine.sessionId) return { threadId: String(mine.sessionId), from: 'binding', version: mine.version }
    } catch { /* 控制面没答：往下退 */ }
    const fb = String(bodySessionId || cfg.threadId || '').trim()
    return { threadId: fb, from: fb ? 'request' : 'none', version: null }
  }

  /** 真正干活的：收到 wake → 排队 → 核实 */
  async function handleWake(body) {
    // ⭐ 2026-12-13：purpose 从请求体读（缺省 office），下面查绑定、拼正文、去重全用它。
    const purpose = purposeOf(body)
    const resolved = await resolveThreadId(body.sessionId, purpose)
    const threadId = resolved.threadId
    const eventId = String(body.eventId || '').trim()
    // ⚠️ 去重键带 purpose：office 与 garden 的 eventId 来自不同生产方、不保证不撞；
    //    共用一个键的话，后到的那条会被当成"重复"直接回 ok:true、**消息丢掉**。
    //    office 仍然用裸 eventId ⇒ 旧调用方的去重口径与改动前一致。
    const dedupeKey = dedupeKeyOf(purpose, eventId)

    if (!threadId) {
      return {
        ok: false, code: 'no-binding', recoverable: true,
        wakeSupported: false, deliveryCapability: 'queue-only',
        // 话术里带上 purpose：多绑定之后"没有 office 绑定"这句话本身就不够用了
        error: `没有目标 Codex 会话：控制面没有 codex 的 ${purpose} 绑定，请求里也没带 sessionId`,
      }
    }

    // ① 已确认过的不重复排（办公室重推时靠它去重）
    if (dedupeKey && cfg.claimed && cfg.claimed.has(dedupeKey)) {
      return { ok: true, duplicate: true, stage: 'session_received', threadId }
    }

    // ② 先查历史：也许它已经到过了（上次排过但回执丢了）
    if (eventId) {
      const db = historyDbPath(cfg)
      const already = findDeliveredEvent(db, threadId, eventId)
      if (already && already.found) {
        if (cfg.claimed && dedupeKey) cfg.claimed.add(dedupeKey)
        log('wake-already-delivered', { eventId, purpose, threadId, atMs: already.atMs })
        return { ok: true, delivered: true, stage: 'session_received', threadId, deliveryCapability: 'queue-and-verify' }
      }
    }

    // ③ 排队
    //
    // ⭐ 2026-11-19：默认走**直写队列库**（`queueMessage` 的 mode='auto'，先 direct、
    //    坏了退回 cli）。实测直写 3.6 秒、走 cli 7.6 秒 —— 省掉的是
    //    「起一个 369MB 的 codex.exe，它再走一遍 RPC 写同一个库」。
    //    ⚠️ 但直写依赖 Codex 的内部格式，所以下面 ④ 的核实一步都不能省。
    //
    // ⭐⭐ 2026-12-13 花园直塞：`purpose === 'garden'` 且 `body.text` 非空时，
    //    排进队列的正文**直接用 `String(body.text)`**，一个字的寻址模板都不套
    //    （不用 `buildNudgeMessage`，所以也不带 eventId / msgId / seq 那串）。
    //    为什么：花园简报本身就是写给会话看的正文（VR 花园模块生成的），它不是办公室消息，
    //    套上"调用 office_call(read_messages) 读取正文"只会让花园会话读错地方。
    //    其余情况（非 garden / text 为空）**整条走原来的 buildNudgeMessage**，逐字节不变。
    const gardenDirect = purpose === 'garden' && String(body.text || '').trim() !== ''
    const text = gardenDirect
      ? String(body.text)
      : buildNudgeMessage(threadId, { eventId, msgId: body.msgId, seq: body.seq })
    // ⚠️ 排队正文里如果没有 eventId，④ 的核实就查不到东西（history LIKE 搜的是 eventId）。
    //    花园直塞是故意不套模板的，所以这条路径可能核实不了 —— 明确记一笔，
    //    让排障时能一眼分清"没落地"和"落地了但没法确认"。
    //
    // ⚠️⚠️ 2026-12-13 修（猫猫审查实锤）：`verifiable` 不能只看 `Boolean(eventId)`。
    //    控制面（`console-shared/src/wake.rs` 的 `deliver_wake`）推 `/console/wake` 时
    //    **一定会带 eventId**；而花园直塞的 `text` 是原样简报、**不含** eventId。
    //    于是 ④ 会拿一个正文里根本不会出现的 eventId 去 history 里盲搜整整
    //    `verifyWaitMs`（默认 8000ms，实测就是这个窗口），必然搜不到 → 回
    //    `ok:false, queued:true` → 上层 `deliver_wake` 把**已经排进队列的唤醒**
    //    判成 `Silent`（办公室那条路会记成"没叫醒"，还会重推）。
    //    真正的判据是「正文里到底有没有把 eventId 写进去」—— 没有就无从核实，
    //    这跟"核了但没到"是两件事，必须分开。
    const verifiable = Boolean(eventId) && (!gardenDirect || String(text).includes(eventId))
    log('wake-queueing', { eventId, purpose, threadId, threadFrom: resolved.from, gardenDirect, verifiable })
    const q = await queueMessage(cfg, threadId, text, { timeoutMs: cfg.queueTimeoutMs || 20000 })
    log(q.ok ? 'wake-queued' : 'wake-queue-failed', {
      eventId, purpose, threadId, threadFrom: resolved.from, queueId: q.queueId || null, code: q.code || null,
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
    //    ⚠️ `!verifiable` 时**整段跳过**（判据见上面 `verifiable` 那段注释）：
    //       · 没有 eventId ⇒ `findDeliveredEvent(db, threadId, '')` 会退化成 `LIKE '%%'`
    //         命中任意历史 userMessage 报"已投递" ⇒ **假成功**
    //       · garden 直塞带 eventId 但正文里没有 ⇒ 白等满窗口再判失败 ⇒ **假失败**
    //      两种都是判据不成立。没有可核实的抓手时，正确答复是"已入队但无法核实"。
    if (!verifiable) {
      log('wake-queued-unverifiable', { eventId, purpose, threadId, queueId: q.queueId, gardenDirect })
      return {
        ok: true, accepted: true, queued: true, stage: 'queued',
        threadId, queueId: q.queueId, deliveryCapability: 'queue-only',
        ...(purpose === 'office' ? {} : { purpose }),
        note: '已排进 Codex 队列；这条正文不含 eventId，无法在会话历史里核实落地（按设计：花园直塞不套寻址模板）',
      }
    }

    const db = historyDbPath(cfg)
    const deadline = Date.now() + (cfg.verifyWaitMs || 8000)
    while (Date.now() < deadline) {
      const r = findDeliveredEvent(db, threadId, eventId)
      if (r === null) break                       // 库打不开：查不了，别假装查了
      if (r.found) {
        if (cfg.claimed && dedupeKey) cfg.claimed.add(dedupeKey)
        log('wake-delivered', { eventId, purpose, threadId, queueId: q.queueId, atMs: r.atMs, turnId: r.turnId })
        return {
          ok: true, delivered: true, stage: 'session_received',
          threadId, queueId: q.queueId, deliveryCapability: 'queue-and-verify',
          ...(purpose === 'office' ? {} : { purpose }),
        }
      }
      await new Promise((r2) => setTimeout(r2, 250))
    }

    const canVerify = findDeliveredEvent(db, threadId, eventId) !== null
    log('wake-queued-unverified', { eventId, purpose, threadId, queueId: q.queueId, canVerify, gardenDirect })
    return {
      ok: false, accepted: true, queued: true, recoverable: true,
      wakeSupported: false, deliveryCapability: 'queue-only',
      threadId, queueId: q.queueId,
      ...(purpose === 'office' ? {} : { purpose }),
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
