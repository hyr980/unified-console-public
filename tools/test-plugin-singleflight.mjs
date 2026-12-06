// 压两条单飞判据：注入预热、维护通知拉取。
//
// ⚠️ 为什么必须单独压（2026-11-18 GPT 评审第 2、3、4 条）：
//   这两处都是"同一个动作有多个入口，彼此不知道对方存在"：
//     · 注入预热：开机预热（无会话 id）＋ 首次工具调用预热（有会话 id），可能撞在一起
//     · 维护通知：开机、定时器、HTTP 端点 三个入口，可能同时触发
//   撞在一起的后果不是报错，是**悄悄多发一次请求 / 多投一遍通知**——
//   前者会让"后回来的覆盖先写的"，后者是维护工作区里同一件事出现两条。
//   这类 bug 只在真实并发下出现，手工点点不出来 ⇒ 必须用**计数型假后端**钉住。
//
// 跑法：node tools/test-plugin-singleflight.mjs（不需要真后端）

import http from 'node:http'
import net from 'node:net'
import { mkdtemp, readdir, unlink, rmdir } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { apply } from '../host/plugin/lib/index.js'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

// ─────────── 计数型假后端 ───────────
// 故意延迟回复：让"并发"真的重叠起来，否则单飞和不单飞看不出差别。
let injectHits = 0
let notifyHits = 0
let inflightPeak = 0
let inflightNow = 0
let injectDelay = 300
let injectText = '## 注入段\n- 一条测试规则'
let binding

const server = http.createServer(async (req, res) => {
  const u = new URL(req.url, 'http://x')
  const json = (o) => { res.writeHead(200, { 'content-type': 'application/json' }); res.end(JSON.stringify(o)) }

  if (u.pathname === '/ensure') {
    return json({ ok: true, services: { memory: { port: PORT } } })
  }

  if (u.pathname === '/inject') {
    injectHits += 1
    inflightNow += 1
    inflightPeak = Math.max(inflightPeak, inflightNow)
    await new Promise((r) => setTimeout(r, injectDelay))
    inflightNow -= 1
    return json({ ok: true, text: injectText })
  }

  // ⚠️ 插件现在打的是 **claim**（POST，原子领取），不是 pending（GET，纯读）。
  //    这里两条都答，但只在 claim 上计数 —— 那才是"投递动作"的次数。
  if (u.pathname === '/tasks/notify/claim') {
    notifyHits += 1
    await new Promise((r) => setTimeout(r, 300))
    // 只给一条：单飞正确时它只会被投一次
    return json({ ok: true, claimed: [{ id: 1, task_id: 't-1', kind: 'ingest', total: 2, notify_token: 'nt-1' }] })
  }

  if (u.pathname === '/tasks/notify/pending') {
    return json({ ok: true, pending: [{ id: 1, task_id: 't-1', kind: 'ingest', total: 2 }] })
  }

  if (u.pathname.startsWith('/tasks/notify/')) return json({ ok: true })
  if (u.pathname === '/bindings' && req.method === 'POST') {
    let body = ''
    for await (const chunk of req) body += chunk
    binding = { ...JSON.parse(body), version: 1 }
    return json({ ok: true, binding })
  }
  if (u.pathname === '/bindings') return json({ bindings: binding ? [binding] : [] })
  if (u.pathname === '/sessions') return json({ ok: true, session: {} })
  if (u.pathname === '/agents') return json({ ok: true })

  res.writeHead(404); res.end('{}')
})

const PORT = await new Promise((r) => server.listen(0, '127.0.0.1', () => r(server.address().port)))

/** 先抢一个空闲端口再让出来给插件用（它不接受 port:0 之后让我们查端口，只能这么办） */
const pluginPort = await new Promise((r) => {
  const s = net.createServer().listen(0, '127.0.0.1', () => {
    const p = s.address().port
    s.close(() => r(p))
  })
})

// ─────────── 假 ctx ───────────
const handlers = new Map()
const tools = []
const snapshotDir = await mkdtemp(join(tmpdir(), 'console-inject-test-'))
let dispose
const ctx = {
  get: (name) => {
    if (name === 'systemPrompt') {
      return {
        section: (def) => { handlers.set('__section', def); return () => {} },
        context: () => () => {},
      }
    }
    if (name === 'sessionController') {
      return { create: async () => ({ sessionId: 'maint-sess' }), prompt: async () => {} }
    }
    return undefined
  },
  tools: { register: (d) => { tools.push(d); return () => {} } },
  on: (evt, fn) => {
    if (!handlers.has(evt)) handlers.set(evt, [])
    handlers.get(evt).push(fn)
    return () => {}
  },
  set: () => {},
  effect: (fn) => { dispose = fn() },
}

const pluginConfig = {
  agentId: 'fish',
  consoleUrl: `http://127.0.0.1:${PORT}`,
  port: pluginPort,
  autoEnsure: false,
  autoStartSupervisor: false,
  injectWaitMs: 500,
  injectSnapshotDir: snapshotDir,
  maintenancePollMs: 0,                     // 别让定时器掺进来，只测手动并发
  maintenanceWorkspace: 'D:\\test-maint-area',
}
apply(ctx, pluginConfig)

// 等开机预热（它会自己发一次 /inject）
await new Promise((r) => setTimeout(r, 1000))
const afterBoot = injectHits

// ─────────── ① 注入预热单飞 ───────────
{
  const fn = (handlers.get('tools/pre-execute') || [])[0]
  rec('①-0 挂上了 tools/pre-execute', typeof fn === 'function', '')

  const before = injectHits
  const exec = { agent: { session: { id: 'sess-A' } } }
  // 同一会话连打三次（模拟"一边组提示词一边跑工具"）
  await Promise.all([
    fn(exec, async () => ({ kind: 'allow' })),
    fn(exec, async () => ({ kind: 'allow' })),
    fn(exec, async () => ({ kind: 'allow' })),
  ])
  await new Promise((r) => setTimeout(r, 1000))

  const delta = injectHits - before
  rec('①-a 同一会话并发预热只发一次 /inject（单飞生效）', delta === 1, `实际 ${delta} 次`)
  rec('①-b 开机那份还在（boot 与 frozen 不互相覆盖）', afterBoot >= 1, `开机阶段 ${afterBoot} 次`)

  // 已冻结的会话再来一次：不该再发
  const b2 = injectHits
  await fn(exec, async () => ({ kind: 'allow' }))
  await new Promise((r) => setTimeout(r, 400))
  rec('①-c 已冻结的会话不再发请求（会话内不重算）', injectHits === b2, `又发了 ${injectHits - b2} 次`)

  // 不同会话：该发（各冻各的）
  const b3 = injectHits
  await fn({ agent: { session: { id: 'sess-B' } } }, async () => ({ kind: 'allow' }))
  await new Promise((r) => setTimeout(r, 1000))
  rec('①-d 新会话各冻各的（会再发一次）', injectHits === b3 + 1, `发了 ${injectHits - b3} 次`)
}

{
  const assemble = handlers.get('system-prompt/assemble')[0]
  const section = handlers.get('__section')
  const run = async (id) => {
    const context = { scope: { session: { id } } }
    const presentation = { sections: [{ name: section.name, text: section.text(context) }], contexts: [], variables: {} }
    return (await assemble(presentation, context, async () => presentation)).sections[0].text
  }
  rec('第一轮组装等到注入后再返回', (await run('first-assembly')).includes('一条测试规则'))
  injectDelay = 850
  rec('超时放行并冻结空快照', (await run('slow-assembly')) === '')
  await new Promise((resolve) => setTimeout(resolve, 450))
  rec('迟到的响应不覆盖同会话的空快照', (await run('slow-assembly')) === '')
  injectDelay = 300
}

// ─────────── ② 维护通知单飞：HTTP 端点并发四次 ───────────
{
  const before = notifyHits
  // ⚠️ 这个端点**只收 POST**（GET 回 405，那是打错靶，不是功能坏了）
  const hit = () => fetch(`http://127.0.0.1:${pluginPort}/console/maintenance`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ agentId: 'fish' }),
  }).then((r) => r.json()).catch(() => null)
  const rs = await Promise.all([hit(), hit(), hit(), hit()])
  await new Promise((r) => setTimeout(r, 1000))

  const delta = notifyHits - before
  rec('②-a 四个入口同时触发时 pending 只拉一次（单飞生效）', delta === 1, `实际 ${delta} 次`)
  rec('②-b 四个调用都拿到了结果（后来者共用同一个 Promise，不是空转）',
    rs.every((x) => x?.ok === true && x.delivered === 1), JSON.stringify(rs.map((x) => x && x.ok)))
}

// ─────────── ③ 并发峰值 ───────────
{
  rec('③-a /inject 的最大并发在途数不超过 1（真单飞）', inflightPeak <= 1, `峰值 ${inflightPeak}`)
}

dispose()
handlers.clear()
injectText = 'Updated policy for a new session'
apply(ctx, { ...pluginConfig, port: 0 })
const assemble = handlers.get('system-prompt/assemble')[0]
const section = handlers.get('__section')
async function afterReload(id) {
  const context = { scope: { session: { id } } }
  const presentation = { sections: [{ name: section.name, text: section.text(context) }] }
  return (await assemble(presentation, context, async () => presentation)).sections[0].text
}
rec('重新加载后续接会话仍用原快照', (await afterReload('first-assembly')).includes('一条测试规则'))
rec('重新加载后保留原来的空快照', (await afterReload('slow-assembly')) === '')
rec('重新加载后的新会话读到新规则', (await afterReload('new-session')) === injectText)
await new Promise((resolve) => setTimeout(resolve, 600))
dispose()
for (const file of await readdir(snapshotDir)) await unlink(join(snapshotDir, file))
await rmdir(snapshotDir)

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
server.close()
process.exit(pass === out.length ? 0 : 1)
