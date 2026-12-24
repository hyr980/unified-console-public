#!/usr/bin/env node
/**
 * 统一记忆被动召回接线回归（DSH 0.3）。
 *
 * 背景：旧实现在 `system-prompt/assemble` 里取用户输入，但 DSH 0.3 的
 * assemble context 只有 {agent, session, scope, signal}，没有 messages，
 * session 上也没有 .messages ⇒ 每轮都取不到输入，被动召回从未真正发出过请求。
 *
 * 新实现：在 `agent/pre-step` 的 payload.messages 里取真实用户输入触发召回，
 * 由已注册的 sp.context 在宿主 refreshContext 时带出；看到
 * runtime-context 用户消息里真的出现 memory-recall-append 才确认注入。
 *
 * 跑法：node tools/test-unified-recall-dsh.mjs
 * 只依赖仓库源码 + node 内置模块；起本地假控制面/假记忆服务，全在临时目录里。
 */
import http from 'node:http'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

let pass = 0
let fail = 0
function ok(name, cond, detail) {
  if (cond) { pass += 1; console.log(`  PASS  ${name}`) }
  else {
    fail += 1
    console.log(`  FAIL  ${name}${detail !== undefined ? '\n        ' + (typeof detail === 'string' ? detail : JSON.stringify(detail)) : ''}`)
  }
}

// ── 假控制面 + 假记忆服务（一张小路由表）──────────────────────────────
const requests = []
const state = { recallBody: null, confirmBody: null, recallCalls: 0 }
let recallHandler = null
const server = http.createServer(async (req, res) => {
  const chunks = []
  for await (const c of req) chunks.push(c)
  let body = null
  try { body = chunks.length ? JSON.parse(Buffer.concat(chunks).toString('utf8')) : null } catch { body = null }
  const url = new URL(req.url || '/', 'http://127.0.0.1')
  requests.push({ method: req.method, path: url.pathname, body, headers: req.headers })
  const send = (code, obj) => {
    const b = Buffer.from(JSON.stringify(obj), 'utf8')
    res.writeHead(code, { 'content-type': 'application/json', 'content-length': b.length })
    res.end(b)
  }
  if (url.pathname === '/ensure') {
    return send(200, { ok: true, service: 'console-supervisor', instanceId: 'test', allReady: true,
      dataRoot: fakeDataRoot,
      services: { memory: { port: server.address().port } }, bindings: [], agents: [] })
  }
  if (url.pathname === '/status') {
    return send(200, { ok: true, dataRoot: fakeDataRoot, services: {} })
  }
  if (url.pathname === '/recall/unified') {
    state.recallCalls += 1
    state.recallBody = body
    if (recallHandler) return recallHandler(send)
    return send(200, {
      ok: true, mode: 'passive', touch: false,
      items: [{ key: 'k1' }, { key: 'k2' }],
      formattedInjection: '<memory-recall-append mode="read-only">\n以下为系统自动召回的参考记忆\n- [层:static|id=1] 测试标题\n</memory-recall-append>',
    })
  }
  if (url.pathname === '/recall/unified/confirm') {
    state.confirmBody = body
    return send(200, { ok: true, committedCount: 2 })
  }
  return send(200, { ok: true, services: {}, bindings: [], agents: [] })
})
await new Promise((r) => server.listen(0, '127.0.0.1', r))
const port = server.address().port
const fakeDataRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'uc-unified-recall-'))
const fakeHome = fs.mkdtempSync(path.join(os.tmpdir(), 'uc-unified-recall-home-'))
// 成员级运行开关：fish 开
fs.mkdirSync(path.join(fakeDataRoot, 'memory'), { recursive: true })
fs.writeFileSync(path.join(fakeDataRoot, 'memory', 'recall-host-settings.json'),
  JSON.stringify({ version: 1, members: { fish: true } }), 'utf8')

const { apply } = await import(pathToFileURL(path.join(REPO, 'host/plugin/lib/index.js')).href)

const origDshHome = process.env.DSH_HOME
process.env.DSH_HOME = fakeHome

const listeners = new Map()
const contexts = []
const ctx = {
  tools: { register: () => () => {} },
  get(name) {
    if (name === 'systemPrompt') return { section: () => () => {}, context: (def) => { contexts.push(def); return () => {} } }
    if (name === 'tools') return { register: () => () => {} }
    if (name === 'sessionController') return { prompt: async () => ({ accepted: true }) }
    return undefined
  },
  on(name, fn) {
    if (!listeners.has(name)) listeners.set(name, [])
    listeners.get(name).push(fn)
    return () => {
      const arr = listeners.get(name) || []
      const i = arr.indexOf(fn)
      if (i >= 0) arr.splice(i, 1)
    }
  },
  effect(fn) { let d; try { d = fn() } catch { d = undefined } return () => { try { if (typeof d === 'function') d() } catch {} } },
  set() {},
}

let dispose = null
try {
  dispose = apply(ctx, {
    autoStartSupervisor: false, ensureRetries: 1,
    agentId: 'fish',
    consoleUrl: `http://127.0.0.1:${port}`, port: 0, workspaceSnapshotPollMs: 0,
    injectSection: false, injectMood: false, emotionReport: false,
    biliAutoHandover: false, biliAutoDiagFile: '',
    unifiedRecallTimeoutMs: 2000,
    verbose: false,
  })
  await sleep(150)
  console.log('\n[1] 注册与开关')
  ok('注册了 console-unified-recall 这个 sp.context', contexts.some((c) => c.name === 'console-unified-recall'), contexts.map((c) => c.name))
  ok('注册了 agent/pre-step 监听（触发点）', (listeners.get('agent/pre-step') || []).length >= 1, [...listeners.keys()])
  ok('不再依赖 system-prompt/assemble 取输入', !(listeners.get('system-prompt/assemble') || []).some((f) => /extractLatestUserTurn/.test(String(f))))

  console.log('\n[2] agent/pre-step 抓取真实用户输入并触发被动召回')
  const preStep = (listeners.get('agent/pre-step') || [])[0]
  ok('拿到 agent/pre-step 监听器', typeof preStep === 'function')
  const agentFixture = { id: 'sess-test-1', session: { id: 'sess-test-1' } }
  const payload = {
    agent: agentFixture,
    turn: 3,
    step: 1,
    signal: new AbortController().signal,
    messages: [
      { role: 'user', source: { kind: 'runtime-context' }, content: [{ type: 'text', text: '<system-reminder>时间</system-reminder>' }] },
      { role: 'user', source: { kind: 'time-context' }, content: [{ type: 'text', text: '<system-reminder>2026-12-24</system-reminder>' }] },
      { role: 'user', id: 'msg-abc', source: { kind: 'user' }, content: [{ type: 'text', text: '我的自召回有没有在正常工作' }] },
    ],
  }
  await preStep(payload, async () => undefined)
  await sleep(100)
  ok('发起了 POST /recall/unified（passive）', state.recallCalls === 1, { calls: state.recallCalls })
  ok('请求是 mode=passive / touch=false', state.recallBody && state.recallBody.mode === 'passive' && state.recallBody.touch === false, state.recallBody)
  ok('查询词是真实用户输入（不是时间提醒）', state.recallBody && state.recallBody.text === '我的自召回有没有在正常工作', state.recallBody && state.recallBody.text)
  ok('带了 sessionId 与 agentId', state.recallBody && state.recallBody.sessionId === 'sess-test-1' && Boolean(state.recallBody.agentId), state.recallBody)

  console.log('\n[3] sp.context 在宿主 refreshContext 时读出注入块')
  const contextDef = contexts.find((c) => c.name === 'console-unified-recall')
  const text = contextDef ? contextDef.text({ agent: agentFixture }) : ''
  ok('context 返回了召回块', typeof text === 'string' && text.includes('memory-recall-append'), text)
  ok('interpolate:false（字面量，不做变量替换）', contextDef && contextDef.interpolate === false)

  console.log('\n[4] 同一条用户消息重复到达不重复召回')
  await preStep(payload, async () => undefined)
  await sleep(100)
  ok('同一个 messageId 不重复打 /recall/unified', state.recallCalls === 1, { calls: state.recallCalls })

  console.log('\n[5] 看到 runtime-context 里真的出现召回块才确认注入')
  const onEvent = (listeners.get('session/event') || [])[0]
  ok('注册了 session/event 监听（确认注入）', typeof onEvent === 'function')
  onEvent({ id: 'sess-test-1' }, {
    type: 'user/message',
    data: {
      source: { kind: 'runtime-context' },
      content: [{ type: 'text', text: 'The following information describes your current session:\n<system-reminder>\n<memory-recall-append mode="read-only">\n以下为系统自动召回的参考记忆\n- [层:static|id=1] 测试标题\n</memory-recall-append>\n</system-reminder>' }],
    },
  })
  await sleep(150)
  ok('确认请求已发出', state.confirmBody !== null, state.confirmBody)
  ok('确认里带 sessionId/turnId/messageId/itemKeys', state.confirmBody && state.confirmBody.sessionId === 'sess-test-1' && state.confirmBody.messageId === 'msg-abc' && Array.isArray(state.confirmBody.itemKeys) && state.confirmBody.itemKeys.length === 2, state.confirmBody)

  console.log('\n[6] 非用户来源的消息不触发召回（纯 runtime-context 步）')
  const before = state.recallCalls
  await preStep({
    agent: { id: 'sess-test-2', session: { id: 'sess-test-2' } },
    turn: 1, step: 2,
    signal: new AbortController().signal,
    messages: [{ role: 'user', source: { kind: 'runtime-context' }, content: [{ type: 'text', text: '<system-reminder>只是提醒</system-reminder>' }] }],
  }, async () => undefined)
  await sleep(80)
  ok('没有真实用户输入 → 不发请求', state.recallCalls === before, { before, after: state.recallCalls })

  console.log('\n[7] 后端失败时 fail-open：不附加、不崩')
  recallHandler = (send) => send(500, { ok: false, error: 'boom' })
  await preStep({
    agent: { id: 'sess-test-3', session: { id: 'sess-test-3' } },
    turn: 1, step: 1,
    signal: new AbortController().signal,
    messages: [{ role: 'user', id: 'm-3', source: { kind: 'user' }, content: [{ type: 'text', text: '触发一次会失败的召回' }] }],
  }, async () => undefined)
  await sleep(120)
  const ctx3 = contextDef.text({ agent: { id: 'sess-test-3', session: { id: 'sess-test-3' } } })
  ok('后端 500 → context 返回空串（不注入脏块）', ctx3 === '', ctx3)
} finally {
  try { if (typeof dispose === 'function') dispose() } catch { /* ignore */ }
  if (origDshHome === undefined) delete process.env.DSH_HOME
  else process.env.DSH_HOME = origDshHome
  try { fs.rmSync(fakeDataRoot, { recursive: true, force: true }) } catch { /* ignore */ }
  try { fs.rmSync(fakeHome, { recursive: true, force: true }) } catch { /* ignore */ }
  // fetch 的 keep-alive 连接会让 server.close() 一直等，先断开再关。
  try { server.closeAllConnections?.() } catch { /* ignore */ }
  await new Promise((r) => server.close(r))
}

console.log(`\n结果：通过 ${pass}，失败 ${fail}`)
// 插件里有工作区快照等常驻定时器（生产必需），测试断言跑完直接退出即可。
process.exit(fail ? 1 : 0)
