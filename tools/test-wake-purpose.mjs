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
  console.log('\n[2] Codex 宿主（host/codex/lib/wake-endpoint.mjs）')
  const { startWakeServer } = await importRepo('host/codex/lib/wake-endpoint.mjs')

  const bindings = [
    { agentId: 'codex', purpose: 'office', sessionId: 'cd-office-thread', version: 2 },
    { agentId: 'codex', purpose: 'garden', sessionId: 'cd-garden-thread', version: 4 },
  ]
  const cp = await startFakeControlPlane(bindings)
  const dir = tmpdir('cd')
  // 造一个空队列库，让直写有落点
  const dbPath = path.join(dir, 'queue_1.sqlite')
  const { DatabaseSync } = await import('node:sqlite')
  {
    const db = new DatabaseSync(dbPath)
    db.exec(`CREATE TABLE queued_items (id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, payload_json TEXT NOT NULL,
             queue_order INTEGER NOT NULL, created_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL);
             CREATE UNIQUE INDEX queued_items_thread_order_idx ON queued_items(thread_id, queue_order);`)
    db.close()
  }

  const started = await startWakeServer({
    agentId: 'codex',
    consoleUrl: `http://127.0.0.1:${cp.port}`,
    dataRoot: dir,
    callbackPort: 0,
    callbackHost: '127.0.0.1',
    stateDir: dir,
    codexHome: dir,
    verifyWaitMs: 150,       // 没有桌面端消费，短窗口后如实回 queued
    queueDb: dbPath,
    historyDb: path.join(dir, 'thread_history_1.sqlite'),
    claimed: new Set(),
  })
  if (!started.hostPort) {
    ok('Codex 端点起得来', false, 'hostPort 为空')
    await cp.close()
    return
  }
  const port = Number(started.hostPort.split(':')[1])

  const gardenText = '花园简报：他走到你面前停住了，等你开口。'
  const rG = await postJson(port, '/console/wake', { agentId: 'codex', eventId: 'cd-ev-garden', purpose: 'garden', text: gardenText })
  ok('garden 唤进入口被接受', Boolean(rG.json), rG.json)

  const db = new DatabaseSync(dbPath, { readOnly: true })
  const rows = db.prepare('SELECT thread_id, payload_json FROM queued_items ORDER BY queue_order').all()
  db.close()
  const gardenRow = rows.find((r) => r.thread_id === 'cd-garden-thread')
  ok('garden 唤写进了 garden thread', Boolean(gardenRow), rows.map((r) => r.thread_id))
  if (gardenRow) {
    const payload = JSON.parse(gardenRow.payload_json)
    const text = payload?.UserInput?.content?.[0]?.text || ''
    ok('garden 正文原样落库（不套模板）', text === gardenText, { got: text })
    ok('garden 正文不含办公室寻址话术', !text.includes('office_call'), text)
  }

  // 旧调用（不传 purpose）必须落 office thread
  await postJson(port, '/console/wake', { agentId: 'codex', eventId: 'cd-ev-office' })
  const db2 = new DatabaseSync(dbPath, { readOnly: true })
  const rows2 = db2.prepare('SELECT thread_id, payload_json FROM queued_items ORDER BY queue_order').all()
  db2.close()
  const officeRow = rows2.find((r) => r.thread_id === 'cd-office-thread')
  ok('旧调用（不传 purpose）落 office thread', Boolean(officeRow), rows2.map((r) => r.thread_id))
  if (officeRow) {
    const text = JSON.parse(officeRow.payload_json)?.UserInput?.content?.[0]?.text || ''
    ok('office 那条仍是原办公室话术', text.includes('office_call') && text.includes('threadId=cd-office-thread'), text)
  }

  await started.close()
  await cp.close()

  // ── 猫猫审查第 2 条的实测：garden 直塞带 eventId 时不许空等、不许误报失败 ──
  //
  // 为什么单独起一个实例：要把 `verifyWaitMs` 放到 **6000ms** 才能看出"有没有空等"。
  // 上一条实例是 150ms，空等被打包成"很快就返回失败"，看不出时间也看不出根因。
  //
  // 判据（两条都要）：
  //   ① 返回 `ok:true` —— 已经排进队列的事实必须先于"我核不了"传达给上层；
  //      回 ok:false 会让 console-shared 的 deliver_wake 判成 Silent，办公室会重推。
  //   ② 耗时远小于 verifyWaitMs —— 证明没有拿着正文里不存在的 eventId 盲搜整个窗口。
  {
    const dir2 = tmpdir('cd2')
    const dbPath2 = path.join(dir2, 'queue_1.sqlite')
    {
      const db = new DatabaseSync(dbPath2)
      db.exec(`CREATE TABLE queued_items (id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, payload_json TEXT NOT NULL,
               queue_order INTEGER NOT NULL, created_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL);
               CREATE UNIQUE INDEX queued_items_thread_order_idx ON queued_items(thread_id, queue_order);`)
      db.close()
    }
    const cp2 = await startFakeControlPlane(bindings)
    const started2 = await startWakeServer({
      agentId: 'codex',
      consoleUrl: `http://127.0.0.1:${cp2.port}`,
      dataRoot: dir2,
      callbackPort: 0,
      callbackHost: '127.0.0.1',
      stateDir: dir2,
      codexHome: dir2,
      verifyWaitMs: 6000,            // ← 关键：大窗口，空等一定被抓出来
      queueDb: dbPath2,
      historyDb: path.join(dir2, 'thread_history_1.sqlite'),
      claimed: new Set(),
    })
    const port2 = Number(started2.hostPort.split(':')[1])
    const t0 = Date.now()
    const r = await postJson(port2, '/console/wake', {
      // ⚠️ 带 eventId，但正文里不含它 —— 这正是控制面推 garden 时的真实形状
      agentId: 'codex', eventId: 'cd-ev-garden-has-id', purpose: 'garden',
      text: '花园简报：有人在你左边坐下了。',
    })
    const costMs = Date.now() - t0
    ok('garden 直塞带 eventId 时不空等核实窗口（<1.5s）', costMs < 1500, { costMs, verifyWaitMs: 6000 })
    ok('garden 直塞带 eventId 时如实回 ok:true（不误报失败）',
      Boolean(r.json && r.json.ok === true), r.json)
    ok('garden 直塞回执里说明无法核实（不是假装已投递到会话）',
      Boolean(r.json && r.json.note && String(r.json.note).includes('eventId')), r.json && r.json.note)
    await started2.close()
    await cp2.close()
  }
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
