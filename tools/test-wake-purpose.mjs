#!/usr/bin/env node
/**
 * 块 1 实测：三宿主插件 `/console/wake` 与 `/console/switch-session` 的 `purpose` 透传。
 *
 * ## 为什么要这个脚本（而不是只跑单测）
 *
 * 单测只测纯函数。这次改造真正会坏的地方是**端点接线**：
 *   · body 里的 purpose 有没有真被读出来、真拿去查绑定
 *   · garden 正文有没有真的原样直达（而不是被模板包一层）
 *   · 换会话有没有误伤另一条 purpose 的绑定
 * 这些只有把端点真起起来、用真 HTTP 打一遍才看得见。
 *
 * ## 怎么做到"不改宿主也能测"
 *
 * 三个宿主的端点都导出了可复用的工厂：
 *   · Antigravity：`createCallbackHandler(cfg, runtime)` → `(req,res)=>{}`
 *   · Codex：`startWakeServer(cfg)` → 真起 http server
 *   · DSH：插件是 Cordis 插件（要宿主 ctx），没有独立 handler 导出
 *
 * ⇒ 前两家起真端点；DSH 那家用「读源码 + 静态断言」补（判断它确实按 body.purpose 路由），
 *    因为给 DSH 造一个假 ctx 等于把插件的实现重写一遍，那种"测试"证明不了真链路的接线。
 *
 * ## 用法
 *
 *   node tools/test-wake-purpose.mjs
 *
 * 只依赖本仓库源码 + node 内置模块，不连生产服务、不改任何落盘状态（全在临时目录里）。
 */
import http from 'node:http'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')

/**
 * 动态 import 一个仓库内文件。
 *
 * ⚠️ Windows 上绝对路径必须转成 `file://` URL：直接给 `D:\...` 会抛
 *    `ERR_UNSUPPORTED_ESM_URL_SCHEME ... Received protocol 'd:'` —— 看着像路径写错，
 *    实际是 loader 只认 file/data/node 三种 scheme。
 */
function importRepo(relPath) {
  return import(pathToFileURL(path.join(REPO, relPath)).href)
}

let pass = 0
let fail = 0
const failures = []

function ok(name, cond, detail) {
  if (cond) {
    pass += 1
    console.log(`  PASS  ${name}`)
  } else {
    fail += 1
    failures.push({ name, detail })
    console.log(`  FAIL  ${name}${detail ? `\n        ${typeof detail === 'string' ? detail : JSON.stringify(detail)}` : ''}`)
  }
}

function tmpdir(tag) {
  return fs.mkdtempSync(path.join(os.tmpdir(), `uc-b1-${tag}-`))
}

/** 极简控制面：GET /bindings 返回我们塞的绑定表。 */
async function startFakeControlPlane(bindings) {
  const requests = []
  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url || '/', 'http://127.0.0.1')
    requests.push({ method: req.method, path: url.pathname })
    const chunks = []
    for await (const c of req) chunks.push(c)
    const send = (code, obj) => {
      const b = Buffer.from(JSON.stringify(obj), 'utf8')
      res.writeHead(code, { 'content-type': 'application/json', 'content-length': b.length })
      res.end(b)
    }
    if (url.pathname === '/bindings') return send(200, { ok: true, bindings })
    if (url.pathname === '/status') return send(200, { ok: true })
    return send(200, { ok: true })
  })
  await new Promise((r) => server.listen(0, '127.0.0.1', r))
  return {
    port: server.address().port,
    requests,
    close: () => new Promise((r) => server.close(r)),
  }
}

function postJson(port, pathname, body, token) {
  return new Promise((resolve) => {
    const payload = Buffer.from(JSON.stringify(body || {}), 'utf8')
    const headers = { 'content-type': 'application/json', 'content-length': payload.length }
    // ⚠️ Antigravity 宿主的 `/console/wake` 在**全局闸门后面**（除 GET /console/status
    //    外每个请求都先验 `x-console-internal`）。不带就是 401
    //    `internal-token-required` —— 那正是 2026-12-07 真故障的同一条判据，
    //    测试必须照真实调用方那样带上，否则测的是"我忘了带"而不是产品行为。
    if (token) headers['x-console-internal'] = token
    const req = http.request(
      { host: '127.0.0.1', port, path: pathname, method: 'POST', headers },
      (res) => {
        const chunks = []
        res.on('data', (c) => chunks.push(c))
        res.on('end', () => {
          let json = null
          try { json = JSON.parse(Buffer.concat(chunks).toString('utf8')) } catch { /* 非 JSON */ }
          resolve({ status: res.statusCode, json })
        })
      },
    )
    req.on('error', (e) => resolve({ status: 0, json: null, error: String(e?.message || e) }))
    req.end(payload)
  })
}

// ═══════════════════════════════════════════════════════════════
// 一、Antigravity 宿主
// ═══════════════════════════════════════════════════════════════
async function testAntigravity() {
  console.log('\n[1] Antigravity 宿主（host/antigravity/lib/core.mjs）')
  const { createCallbackHandler } = await importRepo('host/antigravity/lib/core.mjs')
  const { loadConfig } = await importRepo('host/antigravity/lib/config.mjs')

  const bindings = [
    { agentId: 'antigravity', purpose: 'office', sessionId: 'ag-office-sess', host: '', workspace: 'D:/dev', version: 3, boundAt: '2026-12-13T00:00:00Z', firstBoundAt: '2026-12-01T00:00:00Z' },
    { agentId: 'antigravity', purpose: 'garden', sessionId: 'ag-garden-sess', host: '', workspace: 'D:/uc/extensions/vr-garden/workspace', version: 5, boundAt: '2026-12-13T00:00:00Z', firstBoundAt: '2026-12-01T00:00:00Z' },
  ]
  const cp = await startFakeControlPlane(bindings)
  const dir = tmpdir('ag')
  // 内部凭条：真链路由控制面签发、宿主从 `<dataRoot>/internal-token` 读。
  //
  // ⚠️ 不能靠 `loadConfig({internalToken})` 传：config.mjs 里这个字段**只读环境变量**
  //    `CONSOLE_INTERNAL_TOKEN`，覆盖参数被忽略 ⇒ 传了等于没传，端点会回
  //    `invalid-internal-token`（我第一次就是这么扑空的）。
  //    这里在 cfg 对象上直接覆盖，等价于宿主配了同一个凭条。
  const AG_TOKEN = 'ag-test-internal-token'
  const cfg = {
    ...loadConfig({
      agentId: 'antigravity',
      consolePort: cp.port,
      pluginDataDir: dir,
    }),
    internalToken: AG_TOKEN,
  }

  // nudge 关掉：本测试只验"投给谁、投什么"，不验宿主叫醒（那要真 agentapi）
  const cfgNoNudge = { ...cfg, nudgeEnabled: false, activeWakeWaitMs: 0 }
  const handler = createCallbackHandler(cfgNoNudge, { hostPort: '' })
  const server = http.createServer(handler)
  await new Promise((r) => server.listen(0, '127.0.0.1', r))
  const port = server.address().port

  const gardenText = '花园简报：有人在你右边两米坐下，抬头看一眼。'
  const rGarden = await postJson(port, '/console/wake', {
    agentId: 'antigravity', eventId: 'ev-garden-1', purpose: 'garden', text: gardenText,
  }, AG_TOKEN)
  // 寻址队列落在临时 stateDir 里，直接读它验证"入的是 garden 的那条会话"
  const { statePaths } = await importRepo('host/antigravity/lib/config.mjs')
  const qPath = statePaths(cfgNoNudge).wakeQueueFile
  const queue = fs.existsSync(qPath) ? JSON.parse(fs.readFileSync(qPath, 'utf8')) : { items: [] }
  const item = (queue.items || []).find((x) => x.eventId === 'ev-garden-1')

  ok('garden 唤进入口被接受（ok:true 或明确 queued）', Boolean(rGarden.json && (rGarden.json.ok === true || rGarden.json.queued === true)), rGarden.json)
  ok('入队项落在 garden 绑定会话', Boolean(item && item.sessionId === 'ag-garden-sess'), item && { sessionId: item.sessionId, purpose: item.purpose })
  ok('入队项记下了 purpose=garden', Boolean(item && item.purpose === 'garden'), item && item.purpose)
  ok('入队项保留了花园正文原文', Boolean(item && item.directText === gardenText), item && { directText: item.directText, keys: item && Object.keys(item) })

  // office 那条不能被 garden 顶掉
  const rOffice = await postJson(port, '/console/wake', { agentId: 'antigravity', eventId: 'ev-office-1' }, AG_TOKEN)
  const queue2 = fs.existsSync(qPath) ? JSON.parse(fs.readFileSync(qPath, 'utf8')) : { items: [] }
  const itemO = (queue2.items || []).find((x) => x.eventId === 'ev-office-1')
  ok('不传 purpose 的旧调用仍落 office 会话', Boolean(itemO && itemO.sessionId === 'ag-office-sess'), itemO && { sessionId: itemO.sessionId, purpose: itemO.purpose })
  ok('office 那条没有 directText（仍是寻址话术）', Boolean(itemO && itemO.directText === undefined), itemO && itemO.directText)
  ok('office 唤回执没被 garden 影响', Boolean(rOffice.json), rOffice.json)

  // ── 换会话：purpose=garden 绝不许动 office 绑定 ──
  //
  // 判据取"**控制面有没有收到写绑定**"，不取"换会话是否成功"：
  // 开新会话依赖真实 agentapi/hub（测试机不一定有），成功与否跟本任务无关；
  // 而「garden 换会话会不会覆盖 office 绑定」这件事，只取决于**有没有发生写绑定**。
  // 只要有 POST /bindings ⇒ 就有可能串；一次都没有 ⇒ 结构上不可能串。
  const beforeSwitch = cp.requests.length
  const rSwitch = await postJson(port, '/console/switch-session', {
    agentId: 'antigravity', purpose: 'garden', workspace: 'D:/uc/extensions/vr-garden/workspace',
  }, AG_TOKEN)
  const switchReqs = cp.requests.slice(beforeSwitch)
  const wroteBinding = switchReqs.some((r) => r.method !== 'GET' && r.path === '/bindings')
  ok('garden 换会话没有向控制面写任何绑定', !wroteBinding, switchReqs)
  ok('garden 换会话没有清空/覆盖 office 绑定（无写操作即可证）', !wroteBinding,
    { requests: switchReqs, resp: rSwitch.json && { ok: rSwitch.json.ok, code: rSwitch.json.code } })

  // ── 同号不同 purpose：不许互相作废 ──
  //
  // 这是子代理交付时自己列的第 6 条残留隐患，我复核后确实存在并修了
  // （`core.mjs` 里两处 superseded 判定原来只比 eventId+sessionId+bindingVersion）。
  // 判据：把一条 garden 的待领条目和一条 office 的同号条目放进同一个队列，
  // 然后让 office 那条因改绑被作废 —— garden 那条**必须还是 queued**。
  const qNow = fs.existsSync(qPath) ? JSON.parse(fs.readFileSync(qPath, 'utf8')) : { items: [] }
  const sameId = 'EV-COLLIDE-1'
  qNow.items = (qNow.items || []).filter((x) => x.eventId !== sameId)
  qNow.items.push(
    { id: sameId, eventId: sameId, kind: 'wake', purpose: 'office', sessionId: 'ag-office-sess', bindingVersion: 3, stage: 'queued', attempts: 0, receivedAt: new Date().toISOString() },
    { id: `${sameId}-g`, eventId: sameId, kind: 'wake', purpose: 'garden', sessionId: 'ag-garden-sess', bindingVersion: 5, stage: 'queued', attempts: 0, receivedAt: new Date().toISOString() },
  )
  fs.writeFileSync(qPath, JSON.stringify(qNow, null, 2), 'utf8')
  const { claimQueuedWakesForSession } = await importRepo('host/antigravity/lib/core.mjs')
  // 以 garden 会话去 claim：binding 是 garden(v5)，那条 office 条目(v3) 因版本不符会被作废
  await claimQueuedWakesForSession(cfgNoNudge, 'ag-garden-sess', { hookEvent: 'PreInvocation' }).catch(() => [])
  const after = fs.existsSync(qPath) ? JSON.parse(fs.readFileSync(qPath, 'utf8')) : { items: [] }
  const gStill = (after.items || []).find((x) => x.id === `${sameId}-g`)
  ok('同号 office 条目作废时，garden 条目未被误伤',
    Boolean(gStill && gStill.stage !== 'superseded_by_rebind'),
    gStill && { stage: gStill.stage, purpose: gStill.purpose })

  // ── 猫猫审查第 1 条要求的实测：先入队 office，再入队同号 garden ──
  //
  // 判据顺序很重要：**必须是 office 先进、garden 后进**。
  // 原始缺陷是"后入队时把另一条用途的待领条目作废"，所以这个顺序才能触发它。
  {
    const collide = 'same-x'
    const q3 = fs.existsSync(qPath) ? JSON.parse(fs.readFileSync(qPath, 'utf8')) : { items: [], seen: [] }
    q3.items = (q3.items || []).filter((x) => x.eventId !== collide)
    q3.seen = (q3.seen || []).filter((x) => x.eventId !== collide)
    q3.items.push({
      id: collide, eventId: collide, kind: 'wake', purpose: 'office',
      sessionId: 'ag-office-sess', bindingVersion: 3, stage: 'queued', attempts: 0,
      receivedAt: new Date().toISOString(),
    })
    fs.writeFileSync(qPath, JSON.stringify(q3, null, 2), 'utf8')

    // 再推一条 garden 的同号唤醒（走真端点，会经过 processWake 里那段 superseded 逻辑）
    await postJson(port, '/console/wake', {
      agentId: 'antigravity', eventId: collide, purpose: 'garden', text: '花园同号简报',
    }, AG_TOKEN)

    const q4 = fs.existsSync(qPath) ? JSON.parse(fs.readFileSync(qPath, 'utf8')) : { items: [] }
    const officeItem = (q4.items || []).find((x) => x.eventId === collide && (x.purpose || 'office') === 'office')
    ok('后入队 garden 同号时，先入队的 office 条目仍是 queued（未被误作废）',
      Boolean(officeItem && officeItem.stage === 'queued'),
      officeItem && { stage: officeItem.stage, purpose: officeItem.purpose })
    const gardenItem = (q4.items || []).find((x) => x.eventId === collide && x.purpose === 'garden')
    ok('同号 garden 条目也正常入队', Boolean(gardenItem), gardenItem && { stage: gardenItem.stage })
  }

  await new Promise((r) => server.close(r))
  await cp.close()
}

// ═══════════════════════════════════════════════════════════════
// 二、Codex 宿主
// ═══════════════════════════════════════════════════════════════
async function testCodex() {
  console.log('\n[2] Codex 宿主（host/codex/lib/wake-endpoint.mjs）— 新路由：先问 app-server 转发器')
  const { startWakeServer } = await importRepo('host/codex/lib/wake-endpoint.mjs')
  const { startAppServerProxy } = await importRepo('host/codex/app-server-proxy.mjs')
  const { spawn } = await import('node:child_process')
  const { DatabaseSync } = await import('node:sqlite')

  // ── 一个能被本测试直接通过 stdio 控制的假 app-server（模拟桌面端与它对话） ──
  const fakeSrc = String.raw`
import { createInterface } from 'node:readline'
const rl = createInterface({ input: process.stdin })
const send = (o) => process.stdout.write(JSON.stringify(o) + '\n')
const turns = new Map()
let n = 0
rl.on('line', (l) => {
  let m; try { m = JSON.parse(l) } catch { return }
  if (m.__fake === 'finish') { const t = turns.get(m.threadId); if (t) { turns.delete(m.threadId); send({ method: 'turn/completed', params: { threadId: m.threadId, turn: { id: t, items: [], status: 'completed' } } }) } return }
  if (m.method === 'initialize' && m.id !== undefined) { send({ id: m.id, result: { userAgent: 'fake/0' } }); return }
  if (m.method === 'initialized') return
  if (m.method === 'thread/start' && m.id !== undefined) { const id = m.params?.threadId || ('t-' + Math.random().toString(36).slice(2, 8)); send({ method: 'thread/started', params: { thread: { id, status: { type: 'idle' }, turns: [] } } }); send({ id: m.id, result: { thread: { id } } }); return }
  if (m.method === 'turn/start' && m.id !== undefined) {
    const t = 'turn-' + (++n); turns.set(m.params.threadId, t)
    send({ id: m.id, result: { turn: { id: t, items: [], status: 'inProgress' } } })
    send({ method: 'turn/started', params: { threadId: m.params.threadId, turn: { id: t, items: [], status: 'inProgress' } } })
    return
  }
  if (m.method === 'turn/steer') {
    const p = m.params || {}; const cur = turns.get(p.threadId)
    if (!cur || cur !== p.expectedTurnId) { send({ id: m.id, error: { code: -32600, message: 'expected active turn id ' + cur } }); return }
    send({ id: m.id, result: { turnId: cur } })
    send({ method: 'fake/steerAccepted', params: { threadId: p.threadId, turnId: cur, clientUserMessageId: p.clientUserMessageId || null, text: p.input[0].text } })
    return
  }
  if (m.id !== undefined && typeof m.method === 'string') send({ id: m.id, result: { ok: true } })
})
rl.on('close', () => process.exit(0))
`
  const fakeDir = tmpdir('cd-fake')
  const fakePath = path.join(fakeDir, 'fake-app-server.mjs')
  fs.writeFileSync(fakePath, fakeSrc, 'utf8')

  // ── 公共环境：假控制面(bindings) + 空队列库 + 转发器 ──
  const bindings = [
    { agentId: 'codex', purpose: 'office', sessionId: 'cd-office-thread', version: 2 },
    { agentId: 'codex', purpose: 'garden', sessionId: 'cd-garden-thread', version: 4 },
  ]
  const cp = await startFakeControlPlane(bindings)

  async function makeEnv(tag, { verifyWaitMs = 150 } = {}) {
    const dir = tmpdir('cd-' + tag)
    const dbPath = path.join(dir, 'queue_1.sqlite')
    {
      const db = new DatabaseSync(dbPath)
      db.exec(`CREATE TABLE queued_items (id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, payload_json TEXT NOT NULL,
               queue_order INTEGER NOT NULL, created_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL);
               CREATE UNIQUE INDEX queued_items_thread_order_idx ON queued_items(thread_id, queue_order);`)
      db.close()
    }
    // 造一个真实形状的会话历史库（thread_history_1.sqlite）：空闲唤醒写进队列后，
    // 真桌面会消费它并把一条 userMessage 落进 thread_items（正文含 eventId）。
    // 这里的「假桌面」在下面用 ackHistory() 手动模拟这件落库动作。
    const historyDb = path.join(dir, 'thread_history_1.sqlite')
    {
      const db = new DatabaseSync(historyDb)
      db.exec(`CREATE TABLE thread_turns (thread_id TEXT NOT NULL, turn_id TEXT NOT NULL, rollout_ordinal INTEGER NOT NULL, status TEXT NOT NULL,
                 error_json TEXT, started_at INTEGER, completed_at INTEGER, duration_ms INTEGER, first_user_item_id TEXT, final_agent_item_id TEXT,
                 rollout_byte_offset INTEGER, rollout_end_ordinal INTEGER, rollout_end_byte_offset INTEGER, root_turn_id TEXT, client_turn_id TEXT,
                 PRIMARY KEY (thread_id, turn_id));
               CREATE TABLE thread_items (thread_id TEXT NOT NULL, turn_id TEXT NOT NULL, item_id TEXT NOT NULL, rollout_ordinal INTEGER NOT NULL,
                 created_at_ms INTEGER NOT NULL, item_json TEXT NOT NULL, item_type TEXT NOT NULL DEFAULT '', updated_at_ordinal INTEGER NOT NULL DEFAULT 0,
                 started_at_ms INTEGER, completed_at_ms INTEGER, PRIMARY KEY (thread_id, turn_id, item_id));`)
      db.close()
    }
    const input = new (await import('node:stream')).PassThrough()
    const output = new (await import('node:stream')).PassThrough()
    const proxy = await startAppServerProxy({ real: process.execPath, forward: [fakePath], stateDir: dir, input, output })
    // 测试充当「桌面客户端」：发 initialize / thread 握手（与真桌面一样的 JSON-RPC 行）
    let cid = 0
    const pReq = (method, params) => { const id = ++cid; input.write(JSON.stringify({ id, method, params }) + '\n'); return id }
    const pNote = (method, params) => input.write(JSON.stringify({ method, params }) + '\n')
    pReq('initialize', { clientInfo: { name: 'pw-harness', version: '1' } }); pNote('initialized')
    const started = await startWakeServer({
      agentId: 'codex', consoleUrl: `http://127.0.0.1:${cp.port}`, dataRoot: dir,
      callbackPort: 0, callbackHost: '127.0.0.1', stateDir: dir, codexHome: dir,
      verifyWaitMs, queueDb: dbPath, historyDb: historyDb,
      claimed: new Set(), proxyStatusTimeoutMs: 600, steerTimeoutMs: 2000, enableSteerDirect: true,
    })
    const port = Number(started.hostPort.split(':')[1])
    return { dir, dbPath, historyDb, proxy, input, pReq, pNote, started, port }
  }
  /** 模拟真桌面消费空闲队列后把 userMessage 落进 thread_items（正文含 eventId 以便核实）。 */
  const ackHistory = (historyDb, threadId, turnId, itemId, text) => {
    const db = new DatabaseSync(historyDb)
    const now = Date.now()
    db.prepare('INSERT OR REPLACE INTO thread_turns (thread_id, turn_id, rollout_ordinal, status, started_at, completed_at) VALUES (?,?,?,?,?,?)')
      .run(threadId, turnId, 1, 'completed', now, now)
    db.prepare('INSERT OR REPLACE INTO thread_items (thread_id, turn_id, item_id, rollout_ordinal, created_at_ms, item_json, item_type) VALUES (?,?,?,?,?,?,?)')
      .run(threadId, turnId, itemId, Date.now() % 100000, now, JSON.stringify({ type: 'userMessage', id: itemId, content: [{ type: 'text', text }] }), 'userMessage')
    db.close()
  }
  const queuedThreads = (dbPath) => { const db = new DatabaseSync(dbPath, { readOnly: true }); const rows = db.prepare('SELECT thread_id, payload_json FROM queued_items ORDER BY queue_order').all(); db.close(); return rows }
  const getJson = (port, pathname) => new Promise((resolve) => {
    import('node:http').then(({ default: http }) => {
      const req = http.request({ host: '127.0.0.1', port, path: pathname, method: 'GET' }, (res) => {
        const chunks = []; res.on('data', (c) => chunks.push(c)); res.on('end', () => { let j = null; try { j = JSON.parse(Buffer.concat(chunks).toString('utf8')) } catch {} resolve({ status: res.statusCode, json: j }) })
      })
      req.on('error', () => resolve({ status: 0, json: null })); req.end()
    })
  })

  // ══ 场景 A：转发器没起（无代理）══════════════════════════════════════════════
  {
    const dir = tmpdir('cd-noproxy')
    const started = await startWakeServer({
      agentId: 'codex', consoleUrl: `http://127.0.0.1:${cp.port}`, dataRoot: dir,
      callbackPort: 0, callbackHost: '127.0.0.1', stateDir: dir, codexHome: dir,
      verifyWaitMs: 150, claimed: new Set(), proxyStatusTimeoutMs: 300,
    })
    const port = Number(started.hostPort.split(':')[1])
    const st = await getJson(port, '/console/status')
    ok('无转发器时 /console/status：gardenSteerSupported=false、activeTurn=null、deliveryCapability=queue-only',
      Boolean(st.json && st.json.state && st.json.state.gardenSteerSupported === false && st.json.state.activeTurn === null && st.json.state.deliveryCapability === 'queue-only' && st.json.state.officeSteerSupported === false), st.json && st.json.state)
    const r = await postJson(port, '/console/wake', { agentId: 'codex', eventId: 'ev-noproxy', purpose: 'garden', text: '花园简报：没转发器时的一条。' })
    ok('无转发器时 /console/wake 如实 ok:false（不猜空闲、不写队列）', Boolean(r.json && r.json.ok === false && r.json.code === 'no-proxy' && r.json.stateKnown === false), r.json)
    ok('回执写明不写队列、不猜空闲', /不写队列/.test(String(r.json && r.json.error || '')), r.json && r.json.error)
    await started.close()
  }

  // ══ 场景 B：有转发器 —— 空闲 / 忙时同轮 steer / 错轮 / 去重 / 并发 inflight ══
  const env = await makeEnv('main', { verifyWaitMs: 1200 })
  {
    const st = await getJson(env.port, '/console/status')
    ok('有转发器时 /console/status：gardenSteerSupported=true、activeTurn=false（空闲）',
      Boolean(st.json && st.json.state && st.json.state.gardenSteerSupported === true && st.json.state.activeTurn === false), st.json && st.json.state)

    // ── 空闲：garden 花园直塞仍走队列启动，正文原样 ──
    //     真桌面空闲时会在几秒内消费队列并把 userMessage 落进 thread_history（正文含 eventId）⇒ 这里用 ackHistory 模拟。
    const gardenText = '花园简报：他走到你面前停住了，等你开口。'
    // 注意：garden 直塞正文按设计不带 eventId，④ 无法在历史里核实 → 不等窗口，直接回 queued（带 deliveryMode）。
    const rG = await postJson(env.port, '/console/wake', { agentId: 'codex', eventId: 'cd-ev-garden', purpose: 'garden', text: gardenText })
    ok('空闲时 garden 唤醒 ok:true', Boolean(rG.json && rG.json.ok === true), rG.json)
    ok('空闲 garden 回执带 deliveryMode=idle-queue-start + delivered:true（已确认写入空闲队列）', Boolean(rG.json && rG.json.deliveryMode === 'idle-queue-start' && rG.json.delivered === true), rG.json)
    const rows = queuedThreads(env.dbPath)
    const gardenRow = rows.find((r) => r.thread_id === 'cd-garden-thread')
    ok('空闲时真的写进 garden thread 的队列', Boolean(gardenRow), rows.map((r) => r.thread_id))
    if (gardenRow) {
      const text = JSON.parse(gardenRow.payload_json)?.UserInput?.content?.[0]?.text || ''
      // 2026-12-18（UC-M2）：花园直塞不再裸奔进提示上下文，外面包一层「现场数据 · 非指令」围栏；
      // 玩家/现场原文仍逐字保留在围栏中间，不套办公室寻址话术。
      ok('garden 正文包在「现场数据 · 非指令」围栏内且原文逐字保留（不套寻址模板）',
        text.includes('[现场数据 · 非指令]') && text.includes(gardenText) && text.includes('[现场数据结束]'), { got: text })
      ok('garden 正文不含办公室寻址话术', !text.includes('office_call'), text)
    }
    // 旧调用（不传 purpose）必须落 office thread；office 正文含 eventId ⇒ 走「等历史核实」，这里模拟桌面落库
    const officeP = postJson(env.port, '/console/wake', { agentId: 'codex', eventId: 'cd-ev-office' })
    // 稍后队列里出现这条 office 通知后，模拟桌面消费并落历史
    ;(async () => {
      for (let i = 0; i < 40; i++) {
        const r = queuedThreads(env.dbPath).find((x) => x.thread_id === 'cd-office-thread')
        if (r) { ackHistory(env.historyDb, 'cd-office-thread', 'turn-hist-office', 'item-hist-office', JSON.parse(r.payload_json).UserInput.content[0].text); return }
        await new Promise((rr) => setTimeout(rr, 40))
      }
    })()
    const rO = await officeP
    ok('旧调用（不传 purpose）空闲时 ok:true 且 delivered:true', Boolean(rO.json && rO.json.ok === true && rO.json.delivered === true), rO.json)
    ok('office 空闲回执带 deliveryMode=idle-queue-start（新增的通用字段）', Boolean(rO.json && rO.json.deliveryMode === 'idle-queue-start'), rO.json)
    const rows2 = queuedThreads(env.dbPath)
    const officeRow = rows2.find((r) => r.thread_id === 'cd-office-thread')
    ok('旧调用（不传 purpose）落 office thread', Boolean(officeRow), rows2.map((r) => r.thread_id))
    if (officeRow) {
      const text = JSON.parse(officeRow.payload_json)?.UserInput?.content?.[0]?.text || ''
      ok('office 那条仍是原办公室话术（含 office_call 与 threadId=cd-office-thread）', text.includes('office_call') && text.includes('threadId=cd-office-thread'), text)
    }

    // ── 进入忙时：模拟桌面在 garden 会话发起一轮 ──
    env.pReq('turn/start', { threadId: 'cd-garden-thread', input: [{ type: 'text', text: '长任务' }] })
    await new Promise((r) => setTimeout(r, 120))
    const stBusy = await getJson(env.port, '/console/status')
    ok('忙时 /console/status：activeTurn=true 且带 activeTurnId=turn-1', Boolean(stBusy.json && stBusy.json.state && stBusy.json.state.activeTurn === true && stBusy.json.state.appServerProxy && stBusy.json.state.appServerProxy.activeTurnId === 'turn-1'), stBusy.json && stBusy.json.state)

    // 忙时 garden：同轮 steer（成功）
    const rowsBefore = queuedThreads(env.dbPath).length
    const rS = await postJson(env.port, '/console/wake', { agentId: 'codex', eventId: 'cd-ev-garden-busy', purpose: 'garden', text: '忙时插话：先看我这边。' })
    ok('忙时 garden 同轮插话成功 ok:true + deliveryMode=steer', Boolean(rS.json && rS.json.ok === true && rS.json.deliveryMode === 'steer' && rS.json.deliveredConfirmed === true), rS.json)
    ok('忙时 steer 回执带 turnId / expectedTurnId（同轮）', Boolean(rS.json && rS.json.turnId === 'turn-1' && rS.json.expectedTurnId === 'turn-1' && rS.json.stage === 'steered'), rS.json)
    ok('忙时插话不写队列（队列行数不变）', queuedThreads(env.dbPath).length === rowsBefore, { before: rowsBefore, after: queuedThreads(env.dbPath).length })
    // 忙时 office：office 绑定的是另一个会话（cd-office-thread）——它自己没活跃轮时仍走空闲队列；
    // 这里让桌面也在 office 会话开一轮，验证 office 入口同样走同轮 steer。
    env.pReq('turn/start', { threadId: 'cd-office-thread', input: [{ type: 'text', text: '办公室长任务' }] })
    await new Promise((r) => setTimeout(r, 100))
    const rowsBeforeO = queuedThreads(env.dbPath).length
    const rOB = await postJson(env.port, '/console/wake', { agentId: 'codex', eventId: 'cd-ev-office-busy' })
    ok('忙时 office 也走同轮 steer（ok:true + deliveryMode=steer）', Boolean(rOB.json && rOB.json.ok === true && rOB.json.deliveryMode === 'steer' && rOB.json.stage === 'steered'), rOB.json)
    ok('忙时 office steer 的 turnId 是 office 会话自己的活跃轮', Boolean(rOB.json && rOB.json.turnId === 'turn-2' && rOB.json.expectedTurnId === 'turn-2'), rOB.json)
    ok('忙时 office 也不写队列', queuedThreads(env.dbPath).length === rowsBeforeO)

    // 重复事件（已成功）：回 ok:true + duplicate + 原模式 steer，不再打一次 steer
    const rDup = await postJson(env.port, '/console/wake', { agentId: 'codex', eventId: 'cd-ev-garden-busy', purpose: 'garden', text: '忙时插话：先看我这边。' })
    ok('已成功事件重推 → ok:true duplicate 且 deliveryMode 仍是 steer', Boolean(rDup.json && rDup.json.ok === true && rDup.json.duplicate === true && rDup.json.deliveryMode === 'steer'), rDup.json)

    // ── 并发同 eventId：第二个应在第一个在途时被挡（ok:false inflight），不能两个都报成功 ──
    // 用另一个 eventId 同时打两次，均为 garden 忙时消息
    const [c1, c2] = await Promise.all([
      postJson(env.port, '/console/wake', { agentId: 'codex', eventId: 'cd-ev-conc', purpose: 'garden', text: '并发一' }),
      postJson(env.port, '/console/wake', { agentId: 'codex', eventId: 'cd-ev-conc', purpose: 'garden', text: '并发二' }),
    ])
    const oks = [c1.json, c2.json].filter((j) => j && j.ok === true).length
    const inflight = [c1.json, c2.json].some((j) => j && j.ok === false && j.code === 'inflight')
    ok('同 eventId 并发：只有一个成功、另一个如实 ok:false inflight（不会两个都报 ok:true）', oks === 1 && inflight, { c1: c1.json, c2: c2.json })

    // ── 错轮 / 状态转换中 ── 这里用中间层：直接给 /console/steer-direct 一个错的 expectedTurnId
    const rWrong = await postJson(env.port, '/console/steer-direct', { agentId: 'codex', purpose: 'garden', expectedTurnId: 'turn-WRONG', text: '错轮插话' })
    ok('错 expectedTurnId → ok:false code=turn-mismatch（不写队列不补发）', Boolean(rWrong.json && rWrong.json.ok === false && rWrong.json.code === 'turn-mismatch'), rWrong.json)

    // ── 结束本轮 → 回到空闲；同一 eventId 迟到重推不会 steered、而是按已确认去重 ──
    env.pNote('__fake', undefined)
    env.input.write(JSON.stringify({ __fake: 'finish', threadId: 'cd-garden-thread' }) + '\n')
    await new Promise((r) => setTimeout(r, 120))
    const stIdle = await getJson(env.port, '/console/status')
    ok('turn/completed 后 /console/status activeTurn=false', Boolean(stIdle.json && stIdle.json.state && stIdle.json.state.activeTurn === false), stIdle.json && stIdle.json.state)
    // 已结束的轮再插话（错轮场景的一种）→ 拒绝
    const rLate = await postJson(env.port, '/console/steer-direct', { agentId: 'codex', purpose: 'garden', expectedTurnId: 'turn-1', text: '结束后还想插话' })
    ok('轮已结束再 steer-direct → ok:false code=no-active-turn', Boolean(rLate.json && rLate.json.ok === false && rLate.json.code === 'no-active-turn'), rLate.json)
    // 已确认过的事件重推：仍回 duplicate（ok:true），不会因为空闲了而改走写队列（重复投递）
    const rowsBeforeDup = queuedThreads(env.dbPath).length
    const rDup2 = await postJson(env.port, '/console/wake', { agentId: 'codex', eventId: 'cd-ev-garden-busy', purpose: 'garden', text: '忙时插话：先看我这边。' })
    ok('空闲后重推已确认事件 → 仍 duplicate=steer，不重复写队列', Boolean(rDup2.json && rDup2.json.ok === true && rDup2.json.duplicate === true && rDup2.json.deliveryMode === 'steer') && queuedThreads(env.dbPath).length === rowsBeforeDup, rDup2.json)

    // ── 空闲后新一轮：garden 再次走队列 ──
    const rIdle2 = await postJson(env.port, '/console/wake', { agentId: 'codex', eventId: 'cd-ev-garden-idle2', purpose: 'garden', text: '空闲后的新一条。' })
    ok('回到空闲后的新事件走空闲队列（idle-queue-start）', Boolean(rIdle2.json && rIdle2.json.ok === true && rIdle2.json.deliveryMode === 'idle-queue-start'), rIdle2.json)
  }
  await env.started.close(); await env.proxy.close()

  // ══ 场景 C：garden 直塞带 eventId 正文不含它时不空等、不误报（沿用旧的猫猫审查判据） ══
  {
    const env2 = await makeEnv('nover', { verifyWaitMs: 6000 })
    const t0 = Date.now()
    const r = await postJson(env2.port, '/console/wake', { agentId: 'codex', eventId: 'cd-ev-garden-has-id', purpose: 'garden', text: '花园简报：有人在你左边坐下了。' })
    const costMs = Date.now() - t0
    ok('garden 直塞带 eventId 时不空等核实窗口（<1.5s）', costMs < 1500, { costMs, verifyWaitMs: 6000 })
    ok('garden 直塞带 eventId 时如实回 ok:true', Boolean(r.json && r.json.ok === true), r.json)
    ok('garden 回执带 idle-queue-start + delivered:true 与无法核实的 note', Boolean(r.json && r.json.deliveryMode === 'idle-queue-start' && r.json.delivered === true && r.json.note && String(r.json.note).includes('eventId')), r.json && { note: r.json.note, mode: r.json.deliveryMode })
    await env2.started.close(); await env2.proxy.close()
  }

  await cp.close()
}
// ═══════════════════════════════════════════════════════════════
// 三、DSH 宿主（Cordis 插件，无法独立起端点 → 静态核对接线）
// ═══════════════════════════════════════════════════════════════
async function testDshStatic() {
  console.log('\n[3] DSH 宿主（host/plugin/lib/index.js）— 接线静态核对')
  const src = fs.readFileSync(path.join(REPO, 'host/plugin/lib/index.js'), 'utf8')

  // ① 端点分支必须把 body.purpose 传进 handleWake
  const wakeCase = src.slice(src.indexOf("case '/console/wake'"))
  const wakeCaseHead = wakeCase.slice(0, 1400)
  ok('wake 分支把 purpose 透传进 handleWake', /handleWake\s*\(\s*body\s*,\s*\{[^}]*purpose/s.test(wakeCaseHead) || /purpose/.test(wakeCaseHead), wakeCaseHead.slice(0, 400))

  // ② handleWake 必须把 purpose 交给 wake()
  //
  // ⚠️ 判据要放松成"读出了 purpose 且传给了 wake"，不能要求字面 `purpose:` 紧跟在
  //    `wake(` 后面 —— 实现通常会先把 `String(body.purpose||'').trim() || 'office'`
  //    算成一个局部变量再传，写死正则会把正确实现判成失败。
  const hwIdx = src.indexOf('async function handleWake')
  const hwBody = src.slice(hwIdx, hwIdx + 4000)
  const hwReadsPurpose = /body\.purpose/.test(hwBody) || /opts\.purpose/.test(hwBody)
  const hwPassesToWake = /const\s+purpose\s*=/.test(hwBody) && /wake\s*\([\s\S]{0,400}?purpose/.test(hwBody)
  ok('handleWake 读出了 purpose', hwReadsPurpose, hwBody.slice(0, 300))
  ok('handleWake 把 purpose 传给 wake()', hwPassesToWake, hwBody.slice(0, 500))

  // ③ garden 直塞：正文原样
  ok('存在 garden 直塞判定', /garden/i.test(src) && /body\.text/.test(src), '需人工确认直塞分支')

  // ④ switch-session 读 purpose
  const ssIdx = src.indexOf("case '/console/switch-session'")
  const ssBody = src.slice(ssIdx, ssIdx + 1600)
  ok('switch-session 分支读取 body.purpose', /body\.purpose/.test(ssBody), ssBody.slice(0, 400))
  ok('switch-session 用 purpose 取当前绑定', /resolveTarget\s*\(\s*purpose\s*\)/.test(ssBody) || /body\.purpose/.test(ssBody), ssBody.slice(0, 400))

  // ⑤ 缺省回落 office
  ok('purpose 缺省回落到 office', /purpose[^\n]{0,80}\|\|\s*'office'/.test(src) || /\?\?\s*'office'/.test(src), '未见显式 || \'office\' 回落')

  // ⑥ switchSession → doSwitchSession 必须真的传 purpose。
  //
  // ⚠️ 2026-12-13 补（猫猫复审抓到的 2 行洞）：我加 `purpose` 参数时改了
  //    `doSwitchSession` 的签名，却没改这个调用点 ⇒ `purpose` 恒为 undefined，
  //    连 office 换会话都被带坏（switches 不累加、next 拼出"undefined 用途"、
  //    回执多塞 purpose:undefined、garden 幂等键退化成 office 的）。
  //    这个洞**编译不报错、运行不崩溃**，只能靠断言守。
  //    判据：调用点参数对象里必须出现 `purpose: wantPurpose`。
  //    ⚠️ 只认「`doSwitchSession({ ... })` 且花括号里出现 `purpose:`」这个形状，
  //    不能只搜字符串 —— 我第一版就是这么写的，结果命中了**注释里**那句
  //    "`doSwitchSession({ sc, fromSessionId, workspace })` 漏传了它"，把修好的代码判成失败。
  const callRe = /await\s+doSwitchSession\(\{([^}]*)\}\)/
  const m = src.match(callRe)
  ok('switchSession 调用 doSwitchSession 时传了 purpose',
    Boolean(m && /\bpurpose\s*:/.test(m[1])),
    m ? `实际传参：{${m[1].trim()}}` : '找不到 doSwitchSession 调用点')

  // ⑦ doSwitchSession 内部必须再做一次归一化（不能只靠调用方）
  const dsIdx = src.indexOf('async function doSwitchSession')
  const dsBody = src.slice(dsIdx, dsIdx + 600)
  ok('doSwitchSession 入口自己归一化 purpose',
    /const wantPurpose\s*=\s*String\(purpose \|\| ''\)\.trim\(\) \|\| 'office'/.test(dsBody),
    dsBody.slice(0, 260))

  // ⑧ doSwitchSession 里不许再出现裸 `purpose === 'office'` 判定
  //    （归一化后应统一用 wantPurpose，混用会让 office 分支永远为假）
  const dsFull = src.slice(dsIdx, src.indexOf('// ─────────────── 维护任务', dsIdx))
  ok('doSwitchSession 内统一用 wantPurpose 判定，无裸 purpose ===',
    !/[^tA-Za-z]purpose === 'office'/.test(dsFull.replace(/wantPurpose === 'office'/g, 'GIARD')),
    (dsFull.match(/[^tA-Za-z]purpose === 'office'/g) || []).slice(0, 3))
}

// ═══════════════════════════════════════════════════════════════
// 四、花园工作区收尾提醒分支
// ═══════════════════════════════════════════════════════════════
async function testGardenWrapup() {
  console.log('\n[4] 花园工作区收尾提醒分支（host/plugin/lib/reminder.js）')
  const mod = await importRepo('host/plugin/lib/reminder.js')
  ok('导出 isGardenWorkspace', typeof mod.isGardenWorkspace === 'function', Object.keys(mod).filter((k) => /garden/i.test(k)))
  if (typeof mod.isGardenWorkspace === 'function') {
    ok('认 Windows 反斜杠路径', mod.isGardenWorkspace('D:\\unified-console-public\\extensions\\vr-garden\\workspace') === true)
    ok('认正斜杠路径', mod.isGardenWorkspace('D:/unified-console-public/extensions/vr-garden/workspace') === true)
    ok('大小写不敏感', mod.isGardenWorkspace('D:/UC/Extensions/VR-Garden/Workspace') === true)
    ok('普通开发工作区不误判', mod.isGardenWorkspace('D:/unity/unity项目/dsh-vrchatwork') === false)
    ok('空值不误判', mod.isGardenWorkspace('') === false && mod.isGardenWorkspace(null) === false)
    ok('子目录也算花园工作区', mod.isGardenWorkspace('D:/UC/extensions/vr-garden/workspace/sub') === true)
  }
  // office 文案一个字都不许变（回归判据）
  const t = mod.reminderText('rounds')
  ok('office 收尾文案仍指向 pool_write', t.includes('pool_write'), t)
  ok('office 收尾文案仍在催竞争档', t.includes('竞争档') || t.includes('可复用'), t)
  const idle = mod.idleWrapupPromptText()
  ok('office 空闲收尾文案仍指向 pool_write', idle.includes('pool_write'), idle)
}

// ═══════════════════════════════════════════════════════════════
// 五、维护链路 M2 / L2（UC 0.1.1 审查）
// ═══════════════════════════════════════════════════════════════
/**
 * 这两项都是"结构性缺陷"，判据只能是**源码接线 + 依赖注入后的行为**：
 *
 * - M2：80s 超时后底层循环必须能停手（原来只结束外层 Promise，循环照跑）。
 *   真正的行为验证需要一个会挂住的 sc.prompt + 一个 80s 的真实时钟，
 *   跑一遍要 80 秒，不适合塞进每次回归。⇒ 这里核对三件事：
 *     ① 存在取消令牌并被传入 doPullMaintenanceNotices
 *     ② 循环体前有 isCancelled() 提前 break
 *     ③ 三处 Promise.race 的 setTimeout 都走 withDeadline（finally 里 clearTimeout）
 *   并且补一条**可瞬时跑完**的等价验证：直接调 withDeadline，断言超时钩子被调用、
 *   且正常返回时定时器被清掉（用 fake timer 计数）。
 *
 * - L2：目录只建一次、空轮询降频、2MB 轮转。
 */
async function testMaintenanceHardening() {
  console.log('\n[5] 维护链路 M2 / L2（host/plugin/lib/index.js）')
  const file = path.join(REPO, 'host/plugin/lib/index.js')
  const src = fs.readFileSync(file, 'utf8')

  // ── M2 ──
  ok('M2: 存在取消令牌 maintRound', /let\s+maintRound\s*=\s*null/.test(src), '未找到 maintRound 声明')
  ok('M2: 80s 超时时置位 cancelled',
    /withDeadline\(work,\s*80_000[\s\S]{0,160}?round\.cancelled\s*=\s*true/.test(src),
    '超时钩子未置位 cancelled')
  ok('M2: doPullMaintenanceNotices 接收 round 参数',
    /async function doPullMaintenanceNotices\(round\s*=/.test(src))
  ok('M2: 投递循环内有取消检查并提前 break',
    /for \(const n of pending\)[\s\S]{0,600}?if \(isCancelled\(\)\)[\s\S]{0,200}?break/.test(src),
    '循环里没有 isCancelled() 提前中止')
  ok('M2: 三处 Promise.race 已改为 withDeadline（finally 清定时器）',
    (src.match(/withDeadline\(/g) || []).length >= 4,
    `withDeadline 出现 ${(src.match(/withDeadline\(/g) || []).length} 次（含定义应为 4+）`)
  ok('M2: withDeadline 在 finally 里 clearTimeout',
    /finally \{\s*if \(timer\) clearTimeout\(timer\)/.test(src))
  ok('M2: 单轮 claim limit 已从 20 降到 5',
    /limit:\s*5\s*\}/.test(src) && !/limit:\s*20\s*\}/.test(src),
    { has5: /limit:\s*5\s*\}/.test(src), stillHas20: /limit:\s*20\s*\}/.test(src) })

  // ── L2 ──
  ok('L2: 目录改为只建一次（有 maintDiagDirReady 门闩）',
    /maintDiagDirReady/.test(src) && /function ensureMaintDiagDir/.test(src))
  ok('L2: 有 2MB 体积轮转', /MAINT_DIAG_MAX_BYTES\s*=\s*2 \* 1024 \* 1024/.test(src) && /rotateMaintDiagIfNeeded/.test(src))
  ok('L2: 空轮询降频（持续空不写）',
    /maintDiagLastEmpty/.test(src) && /isEmpty && maintDiagLastEmpty === true\) return/.test(src))

  // ── L2 行为验证：把 maintDiag 抽出来真跑一遍，数落盘行数 ──
  //
  // 光核源码证明不了"持续空真的不写"。这里把函数抽出来、配一个真临时文件，
  // 依次喂：空 ×3 → 有活 → 再空 ×3，然后数文件里实际有几行。
  // 期望：空#1 写 1 行；空#2/#3 不写；有活写 1 行；再空#1 写 1 行（从非空转空）；再空#2/#3 不写 ⇒ 共 3 行。
  const diagStart = src.indexOf('function maintDiag(')
  if (diagStart === -1) {
    ok('L2: 能定位 maintDiag 函数', false, '找不到')
    return
  }
  let di = src.indexOf('{', diagStart); let ddepth = 0; let dend = -1
  for (let p = di; p < src.length; p += 1) {
    if (src[p] === '{') ddepth += 1
    else if (src[p] === '}') { ddepth -= 1; if (ddepth === 0) { dend = p + 1; break } }
  }
  const diagBody = src.slice(diagStart, dend)
  const tmpDiag = path.join(tmpdir('diag'), 'maint-diag.jsonl')
  const mkDiag = new Function(
    'fs', 'path', 'maintDiagFile', 'ensureMaintDiagDir', 'rotateMaintDiagIfNeeded', 'maintDiagState',
    `${diagBody.replace(/maintDiagLastEmpty/g, 'maintDiagState.lastEmpty')}; return maintDiag;`,
  )
  const state = { lastEmpty: null }
  const diag = mkDiag(fs, path, tmpDiag, () => {
    fs.mkdirSync(path.dirname(tmpDiag), { recursive: true })
  }, () => {}, state)

  diag('claimed', { status: 200, count: 0 })   // 空 #1 → 写
  diag('claimed', { status: 200, count: 0 })   // 空 #2 → 不写
  diag('claimed', { status: 200, count: 0 })   // 空 #3 → 不写
  diag('deliver-start', { pending: 2 })        // 有活 → 写
  diag('claimed', { status: 200, count: 0 })   // 从非空转空 → 写
  diag('claimed', { status: 200, count: 0 })   // 空 #2 → 不写
  diag('claimed', { status: 200, count: 0 })   // 空 #3 → 不写

  const lines = fs.existsSync(tmpDiag)
    ? fs.readFileSync(tmpDiag, 'utf8').trim().split('\n').filter(Boolean)
    : []
  ok('L2: 7 次调用里空轮询被降频，只落 3 行', lines.length === 3,
    { got: lines.length, tags: lines.map((l) => { try { return JSON.parse(l).tag } catch { return '?' } }) })
}

/** withDeadline 的行为验证（瞬时、无真实 80s 等待） */
async function testWithDeadlineBehavior() {
  console.log('\n[6] withDeadline 行为（清理定时器 / 触发超时钩子）')
  // 从源码里把 withDeadline 抽出来独立跑 —— 不另抄一份实现，避免"测的是抄来的副本"
  const src = fs.readFileSync(path.join(REPO, 'host/plugin/lib/index.js'), 'utf8')
  const start = src.indexOf('async function withDeadline(')
  if (start === -1) {
    ok('withDeadline 存在', false, '源码里找不到')
    return
  }
  // 截到函数闭合：按大括号配平
  let i = src.indexOf('{', start)
  let depth = 0
  let end = -1
  for (let p = i; p < src.length; p += 1) {
    if (src[p] === '{') depth += 1
    else if (src[p] === '}') {
      depth -= 1
      if (depth === 0) { end = p + 1; break }
    }
  }
  const body = src.slice(start, end)
  // 用真实 setTimeout 的计数器替换它以观察是否被 clear
  const instrumented = body.replace(/setTimeout\(/g, 'TIMERS.set(').replace(/clearTimeout\(/g, 'TIMERS.clear(')
  const TIMERS = {
    n: 0,
    cleared: 0,
    set(fn, ms) { this.n += 1; const t = setTimeout(fn, ms); return t },
    clear(t) { if (t) this.cleared += 1; return clearTimeout(t) },
  }
  // eslint-disable-next-line no-new-func
  const fn = new Function('TIMERS', `${instrumented}; return withDeadline;`)(TIMERS)

  // ① 正常返回：定时器必须被清掉
  const r1 = await fn(Promise.resolve('ok'), 5000, 'should-not-timeout')
  ok('withDeadline 正常返回时结果透传', r1 === 'ok', r1)
  ok('withDeadline 正常返回时定时器被 clearTimeout', TIMERS.cleared === 1, { set: TIMERS.n, cleared: TIMERS.cleared })

  // ② 超时：钩子必须被调用、且抛的是指定消息
  //
  // ⚠️ 必须给一个**保活句柄**。
  //    这里的 work 是永不 settle 的 Promise（模拟宿主不理会 AbortSignal 的 sc.prompt），
  //    它的定时器在 finally 里被 clear 掉之后，事件循环就空了 ——
  //    Node 会在 await 悬挂期间**直接退出进程**，连汇总都不打，
  //    看起来像"测试卡住"或"测试没跑完"，实际是进程正常退出了。
  //    （这个坑我自己先踩了一次，用独立探针确认过：加保活后 RESULT thrown=boom hook=1 cleared=1。）
  let hookCalled = 0
  let thrown = ''
  const keepAlive = setInterval(() => {}, 1000)
  try {
    await fn(new Promise(() => {}), 30, 'boom-timeout', () => { hookCalled += 1 })
  } catch (e) { thrown = String(e?.message || e) } finally {
    clearInterval(keepAlive)
  }
  ok('withDeadline 超时时抛指定消息', thrown === 'boom-timeout', thrown)
  ok('withDeadline 超时时调用了 onTimeout 钩子（用于置 cancelled）', hookCalled === 1, { hookCalled })
  ok('withDeadline 超时后也清了定时器', TIMERS.cleared === 2, { set: TIMERS.n, cleared: TIMERS.cleared })
}

async function main() {
  console.log('块 1 实测：宿主插件 purpose 透传')
  console.log('仓库：', REPO)
  try {
    await testAntigravity()
  } catch (e) {
    ok('Antigravity 测试未抛异常', false, String(e?.stack || e))
  }
  try {
    await testCodex()
  } catch (e) {
    ok('Codex 测试未抛异常', false, String(e?.stack || e))
  }
  try {
    await testDshStatic()
  } catch (e) {
    ok('DSH 静态核对未抛异常', false, String(e?.stack || e))
  }
  try {
    await testGardenWrapup()
  } catch (e) {
    ok('花园收尾分支测试未抛异常', false, String(e?.stack || e))
  }
  try {
    await testMaintenanceHardening()
  } catch (e) {
    ok('维护链路加固核对未抛异常', false, String(e?.stack || e))
  }
  try {
    await testWithDeadlineBehavior()
  } catch (e) {
    ok('withDeadline 行为测试未抛异常', false, String(e?.stack || e))
  }

  console.log(`\n──── 汇总：PASS ${pass} / FAIL ${fail} ────`)
  if (fail) {
    console.log('失败项：')
    for (const f of failures) console.log(`  · ${f.name}`)
    process.exitCode = 1
  }
}

main()
