// 2026-12-18 UC-P-H1 回归：默认配置（agentId 留空）下宿主身份凭据必须生效。
//
// 为什么这么测：
//   resolveHostIdentity 是纯函数，正反都能打红；apply() 的真实行为则用
//   「改 process.execPath 模拟真宿主 exe + 假 ctx + 本地假控制面」实跑一遍，
//   直接看它发给后端的 /agents、/sessions 里的 hostName 是不是真的非空，
//   以及 /console/status 对外报的 hasHostProof 是不是 true。
//
// 跑：node tools/test-host-identity-proof.mjs

import http from 'node:http'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { apply, resolveHostIdentity } from '../host/plugin/lib/index.js'

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
void REPO
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

let pass = 0
let fail = 0
function ok(name, cond, detail) {
  if (cond) { pass += 1; console.log(`  PASS  ${name}`) } else {
    fail += 1
    console.log(`  FAIL  ${name}${detail !== undefined ? '\n        ' + (typeof detail === 'string' ? detail : JSON.stringify(detail)) : ''}`)
  }
}

// ── 一、纯函数：各种口径 ─────────────────────────────────────────────
console.log('\n[1] resolveHostIdentity 口径')
{
  // 默认配置：agentId 留空 ⇒ 推导值补进来，凭据成立
  const a = resolveHostIdentity('', 'the coding assistant')
  ok('agentId 留空 ⇒ 用宿主推导值 the-coding-assistant', a.agentId === 'the-coding-assistant' && a.derivedId === 'the-coding-assistant', a)
  ok('agentId 留空 ⇒ hostName 非空且 hasHostProof=true', a.hostName === 'the coding assistant' && a.hasHostProof === true, a)

  const b = resolveHostIdentity(undefined, 'the coding assistant')
  ok('agentId=undefined 与留空同判', b.agentId === 'the-coding-assistant' && b.hasHostProof === true, b)

  const c = resolveHostIdentity('the-coding-assistant', 'the coding assistant')
  ok('显式 agentId 与宿主一致 ⇒ 报 hostName', c.agentId === 'the-coding-assistant' && c.hostName === 'the coding assistant' && c.hasHostProof === true, c)

  const d = resolveHostIdentity('fish', 'the coding assistant')
  ok('显式 agentId 与宿主不一致 ⇒ 照用但 hostName 空、hasHostProof=false', d.agentId === 'fish' && d.hostName === '' && d.hasHostProof === false, d)

  const e = resolveHostIdentity('', '')
  ok('宿主名为空 ⇒ agentId 保持空、无凭据', e.agentId === '' && e.hostName === '' && e.hasHostProof === false, e)
  const f = resolveHostIdentity('fish', '')
  ok('宿主名为空但显式给 id ⇒ 不报凭据', f.agentId === 'fish' && f.hostName === '' && f.hasHostProof === false, f)

  const g = resolveHostIdentity('the-coding-assistant', 'The Coding Assistant.exe')
  ok('宿主名带 .exe 与大小写混合也归一化后匹配', g.hostName === 'The Coding Assistant.exe' && g.hasHostProof === true, g)
}

// ── 二、apply() 实跑：假宿主 exe 名 + 假 ctx + 本地假控制面 ──────────
console.log('\n[2] apply() 实跑（process.execPath 改成宿主 exe 名，连本地假控制面）')
{
  const seen = []
  const server = http.createServer(async (req, res) => {
    const chunks = []
    for await (const c of req) chunks.push(c)
    let body = null
    try { body = chunks.length ? JSON.parse(Buffer.concat(chunks).toString('utf8')) : null } catch { body = null }
    seen.push({ method: req.method, url: req.url, headers: req.headers, body })
    const b = Buffer.from(JSON.stringify({ ok: true, service: 'console-supervisor', instanceId: 'test', allReady: true, services: {}, bindings: [], agents: [] }), 'utf8')
    res.writeHead(200, { 'content-type': 'application/json', 'content-length': b.length })
    res.end(b)
  })
  await new Promise((r) => server.listen(0, '127.0.0.1', r))
  const port = server.address().port

  const origExecPath = process.execPath
  const origDshHome = process.env.DSH_HOME
  const fakeHome = fs.mkdtempSync(path.join(os.tmpdir(), 'uc-host-ident-'))
  let dispose = null
  try {
    // 模拟真宿主 exe 名：the coding assistant.exe ⇒ the-coding-assistant
    process.execPath = 'C:\\fake\\the coding assistant.exe'
    process.env.DSH_HOME = fakeHome
    const registered = new Map()
    const toolsService = { register: (def) => { registered.set(def.name, def); return () => {} } }
    const ctx = {
      // registerTools 直接点 ctx.tools.register；服务缺失时抛错被内部 catch（实测过）。
      tools: toolsService,
      get(name) {
        if (name === 'systemPrompt') return { section: () => () => {}, context: () => () => {} }
        if (name === 'tools') return toolsService
        if (name === 'sessionController') return { prompt: async () => ({ accepted: true }) }
        return undefined
      },
      on() { return () => {} },
      effect(fn) { dispose = fn(); return dispose },
      set() {},
    }
    // 默认配置：agentId 留空；autoEnsure 保持默认开（否则不会上报），autoStartSupervisor 关掉避免拉起真托管。
    apply(ctx, {
      autoStartSupervisor: false, ensureRetries: 1,
      consoleUrl: `http://127.0.0.1:${port}`, port: 0, workspaceSnapshotPollMs: 0,
      // Explicit legacy ON settings must not revive removed maintenance paths.
      maintenancePollMs: 1, reminderEnabled: true, idleWrapupEnabled: true,
      injectSection: false, injectMood: false, emotionReport: false,
      biliAutoHandover: false, biliAutoDiagFile: '',
      verbose: false,
    })
    for (let i = 0; i < 100 && !seen.some((x) => x.url === '/agents'); i++) await sleep(50)
    const agents = seen.find((x) => x.url === '/agents')
    ok('apply 默认配置后经 /ensure 上报 POST /agents', Boolean(agents), seen.map((x) => `${x.method} ${x.url}`))
    if (agents) {
      ok('/agents 报的 id 是推导值 the-coding-assistant', agents.body.id === 'the-coding-assistant', agents.body)
      ok('/agents 报的 hostName 非空（= the coding assistant）', agents.body.hostName === 'the coding assistant', agents.body)
    }
    ok('工具照常注册（console_status 等）', registered.has('console_status'), [...registered.keys()])

    // 调一次 console_status 的工具 execute ⇒ reportSession 应带上 hostName 去 POST /sessions
    const def = registered.get('console_status')
    if (def) {
      await def.execute({}, { agent: { session: { id: 'sess-identity-proof' } } })
      const sess = seen.find((x) => x.url === '/sessions')
      ok('工具调用触发 POST /sessions', Boolean(sess), seen.map((x) => `${x.method} ${x.url}`))
      if (sess) {
        ok('/sessions 里 agentId 正确且 hostName 非空', sess.body.agentId === 'the-coding-assistant' && sess.body.hostName === 'the coding assistant', sess.body)
      }
    }

    // 反向端点的状态：/console/status 应报出 hostName 与 hasHostProof=true
    if (agents && agents.body && agents.body.host) {
      const r = await fetch(`http://${agents.body.host}/console/status`)
      const j = await r.json()
      const s = j && j.state
      ok('/console/status 报 hostName 非空且 hasHostProof=true', Boolean(s && s.hostName === 'the coding assistant' && s.hasHostProof === true && s.agentId === 'the-coding-assistant'), s && { agentId: s.agentId, hostName: s.hostName, hasHostProof: s.hasHostProof })
      for (const route of ['/console/maintenance', '/dsh-maintenance/notify']) {
        const retired = await fetch(`http://${agents.body.host}${route}`, {method:'POST', headers:{'content-type':'application/json'}, body:'{}'})
        ok(`旧维护通知端点 ${route} 已移除`, retired.status === 404, retired.status)
      }
      ok('旧配置不能触发维护任务请求', !seen.some(x => x.url.startsWith('/tasks/notify')), seen.map(x => x.url))
      ok('工作区快照独立启动', seen.some(x => x.url === '/agents/the-coding-assistant/workspaces'), seen.map(x => x.url))
    } else {
      ok('/console/status 报 hostName 非空且 hasHostProof=true', false, '/agents 没带 host')
    }
  } finally {
    try { if (typeof dispose === 'function') dispose() } catch { /* ignore */ }
    process.execPath = origExecPath
    if (origDshHome === undefined) delete process.env.DSH_HOME
    else process.env.DSH_HOME = origDshHome
    try { fs.rmSync(fakeHome, { recursive: true, force: true }) } catch { /* ignore */ }
    await new Promise((r) => server.close(r))
  }
}

console.log(`\n结果：通过 ${pass}，失败 ${fail}`)
if (fail) process.exit(1)
