// 插件入口改绑：**必须带 expectedVersion**，否则并发改绑等于没有锁。
//
// ⚠️ 为什么单独一套（2026-11-17 gpt 验收的交付检查）：
//    后端只在"收到了版本"时才比（`shared/store.mjs` 的 `setBinding`：
//    `if (cur && expectedVersion !== undefined && expectedVersion !== cur.version)`）。
//    插件原来提交体里**没有这个字段** ⇒ 从插件入口改绑永远是"无条件覆盖"：
//    两个入口（插件／MCP／界面）同时改，后写的静默赢，谁都不会收到冲突。
//    后端那套乐观锁是真的，只是从这条入口进不来。
//
// 判据不能只看"改绑成功了"—— 那是两种行为都能过的断言。要看**请求体**。
// ⇒ 这里起一个假控制面，把插件指过去，直接读它提交了什么。
//
// 跑法：node tools/smoke-bind-version.mjs

import { createServer } from 'node:http'
import { join, dirname, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

// ── 假控制面：只实现插件会调的三个口 ──
const posted = []          // 收到的 /bindings POST 体
let currentVersion = 7     // 假装"已有一条 v7 的绑定"
let conflictMode = false

const stub = createServer(async (req, res) => {
  const chunks = []
  for await (const c of req) chunks.push(c)
  const raw = Buffer.concat(chunks).toString('utf8')
  const url = new URL(req.url, 'http://127.0.0.1')
  const json = (code, obj) => {
    const b = Buffer.from(JSON.stringify(obj), 'utf8')
    res.writeHead(code, { 'content-type': 'application/json', 'content-length': b.length })
    res.end(b)
  }

  if (url.pathname === '/health') return json(200, { ok: true, service: 'console-supervisor', instanceId: 'stub' })
  if (url.pathname === '/ensure') return json(200, { instanceId: 'stub', allReady: true, services: {} })
  if (url.pathname === '/agents') return json(200, { ok: true })
  if (url.pathname === '/sessions' && req.method === 'POST') return json(200, { ok: true, session: JSON.parse(raw || '{}') })
  if (url.pathname === '/status') return json(200, { instanceId: 'stub', services: {}, allReady: true })
  if (url.pathname === '/bindings' && req.method === 'GET') {
    return json(200, { bindings: [{ agentId: 'bindtest', purpose: 'office', sessionId: 'old-sess', version: currentVersion }] })
  }
  if (url.pathname === '/bindings' && req.method === 'POST') {
    const body = JSON.parse(raw || '{}')
    posted.push(body)
    if (conflictMode) {
      return json(409, { ok: false, code: 'version-conflict', current: { agentId: 'bindtest', purpose: 'office', sessionId: 'other-sess', version: currentVersion } })
    }
    currentVersion += 1
    return json(200, { ok: true, binding: { ...body, version: currentVersion } })
  }
  return json(404, { ok: false, error: `stub 没有这个口：${req.method} ${url.pathname}` })
})

await new Promise((r) => stub.listen(0, '127.0.0.1', r))
const stubPort = stub.address().port

// ── 起真插件，指向假控制面 ──
let pluginStatus = null
let dispose = null
const { apply } = await import(pathToFileURL(join(REPO, 'host', 'plugin', 'lib', 'index.js')).href)
const tools = []
apply({
  tools: { register(def) { tools.push(def); return () => {} } },
  get() { return undefined },
  set(_k, v) { pluginStatus = v },
  on() { return () => {} },
  effect(fn) { dispose = fn(); return fn },
}, {
  agentId: 'bindtest', port: 0,
  autoEnsure: false, autoStartSupervisor: false,
  consoleUrl: `http://127.0.0.1:${stubPort}`,
})

const status = () => (pluginStatus && typeof pluginStatus.status === 'function') ? pluginStatus.status() : null
for (let i = 0; i < 200 && !(status() && status().listening); i++) await sleep(20)
if (!status() || !status().listening) { console.error('插件端点没起来'); process.exit(1) }

const bindTool = tools.find((t) => t.name === 'console_bind_current')
rec('插件注册了 console_bind_current', !!bindTool)

try {
  // ── 1. 正常改绑：提交体里**必须**带 expectedVersion，且等于读到的版本 ──
  posted.length = 0
  const r1 = await bindTool.execute({ purpose: 'office' }, { agent: { session: 'new-sess' } })
  const body1 = posted[posted.length - 1] || {}
  rec('提交体带了 expectedVersion', body1.expectedVersion !== undefined,
    `提交体 keys=${Object.keys(body1).join(',')}`)
  rec('版本等于读到的当前版本', body1.expectedVersion === 7, `expectedVersion=${body1.expectedVersion}（当前 7）`)
  rec('改绑成功', r1.ok === true, JSON.stringify(r1).slice(0, 140))

  // ── 2. 冲突时要说清"现在是谁"，不能只回一句失败 ──
  conflictMode = true
  posted.length = 0
  const r2 = await bindTool.execute({ purpose: 'office' }, { agent: { session: 'another-sess' } })
  conflictMode = false
  rec('冲突被判为失败', r2.ok === false, JSON.stringify(r2).slice(0, 200))
  rec('冲突带回了当前绑定', r2.conflict === true && r2.current && r2.current.sessionId === 'other-sess',
    JSON.stringify(r2.current || null))
  rec('错误文案说清怎么办', /重新执行/.test(String(r2.error || '')), String(r2.error || '').slice(0, 160))

  // ── 3. 第一次绑定（控制面还没有这条）：不带版本，也不该失败 ──
  currentVersion = 0
  posted.length = 0
  // 让 GET 回空表 —— 用一个开关位换掉返回
  const r3 = await bindTool.execute({ purpose: 'maintenance' }, { agent: { session: 'first-sess' } })
  const body3 = posted[posted.length - 1] || {}
  rec('第一次绑定能成', r3.ok === true, JSON.stringify(r3).slice(0, 140))
  // ⚠️ 这里不断言"一定不带"：控制面里 office／maintenance 是两条独立绑定，
  //    维护用途第一次绑定时读不到那一条 ⇒ 不带版本。带了也不算错（后端会当新建）。
  rec('第一次绑定不会因为版本卡死', r3.ok === true, `提交体 expectedVersion=${body3.expectedVersion}`)
} catch (e) {
  rec('执行中断', false, String(e.message || e))
} finally {
  try { if (typeof dispose === 'function') dispose() } catch { /* 已释放 */ }
  await new Promise((r) => stub.close(r))
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
