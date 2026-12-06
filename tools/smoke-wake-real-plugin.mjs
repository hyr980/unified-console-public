// 端到端：真办公室 bridge（进程内、隔离数据根）+ 真插件（host/plugin）→ 假宿主。
// 判据是**插件真的把唤醒投进了宿主会话**（`sessionController.prompt` 收到的 sessionId），
// 不是"办公室说它推了"。
//
// ⚠️ 为什么不用 `node tools/dev.mjs` 那套：起常驻实例要抢控制面单实例锁（生产实例正在跑），
//    那是需要老大点头的高危动作。这里全程进程内，不监听生产端口、不碰生产数据。
//
// 跑法：node tools/smoke-wake-real-plugin.mjs

import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { dirname, resolve, join } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { createServer } from 'node:http'
import { createRequire } from 'node:module'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const require = createRequire(import.meta.url)

const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
/** 每次运行的唯一后缀：账本是 M2 模块级实例，不跟注入的数据根走，固定 id 会跨运行撞车 */
const RUN_ID = `r${Date.now().toString(36)}`

// ─────────── 假控制面：插件叫醒前会向它问"当前绑定" ───────────
//
// ⚠️ 真插件**故意不从"最后上报的会话"回落**（架构 §7：绑定是唯一正本）。
//    所以要让它肯叫，就得有一个能答 `/bindings` 的控制面。这里起一个极小的替身，
//    只答这一个端点，把绑定指向假宿主的会话。
const MEMBER = 'wake-split-e2e'
const SESSION = 'sess-e2e-1'
/** 假控制面当前给哪些绑定（清空它 ⇒ 插件叫不醒，用来验"叫不醒不谎报"） */
const consoleStubBindings = [{ agentId: MEMBER, purpose: 'office', sessionId: SESSION, host: '', version: 1 }]
const consoleStub = createServer(async (req, res) => {
  const chunks = []
  for await (const c of req) chunks.push(c)
  res.writeHead(200, { 'content-type': 'application/json' })
  if (String(req.url).startsWith('/bindings')) {
    // ⚠️ 形状照**真控制面**：顶层直接是 `{bindings:[…]}`，**没有** `data` 包一层。
    //    （我第一版多包了一层 `data`，插件读 `r.data.bindings` 拿到空数组 ⇒ 一直说"没有有效绑定"。）
    res.end(JSON.stringify({ ok: true, bindings: consoleStubBindings }))
    return
  }
  res.end(JSON.stringify({ ok: true }))
})
await new Promise((r) => consoleStub.listen(0, '127.0.0.1', r))
const CONSOLE_URL = `http://127.0.0.1:${consoleStub.address().port}`
// 假宿主只做一件事：记下 `prompt()` 收到的 sessionId 与正文。这就是"叫醒了谁"的判据。
const prompts = []
let pluginStatus = null
const { apply } = await import(pathToFileURL(join(REPO, 'host', 'plugin', 'lib', 'index.js')).href)

apply({
  tools: { register() { return () => {} } },
  get(name) {
    if (name !== 'sessionController') return undefined
    return {
      async prompt(req, signal) {
        if (!signal) throw new Error('契约要求位置参数 signal')
        prompts.push({ sessionId: req.sessionId, text: (req.content || []).map((c) => c.text).join('') })
        return { ok: true }
      },
    }
  },
  set(_k, v) { pluginStatus = v },
  on() { return () => {} },
  effect(fn) { fn(); return fn },
}, { agentId: MEMBER, port: 0, autoEnsure: false, autoStartSupervisor: false, consoleUrl: CONSOLE_URL })

for (let i = 0; i < 200 && !(pluginStatus && pluginStatus.status().listening); i++) await sleep(20)
if (!pluginStatus || !pluginStatus.status().listening) {
  console.error('插件反向端点没起来')
  process.exit(1)
}
const pluginHost = pluginStatus.status().hostPort

// ─────────── 隔离数据根 ───────────
const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'wakesmoke-'))
const dataDir = join(tmpRoot, 'office')
const controlDir = join(tmpRoot, 'control')
fs.mkdirSync(dataDir, { recursive: true })
fs.mkdirSync(controlDir, { recursive: true })

// 成员门牌号指到真插件；绑定给一个会话 id（唤醒要它做寻址）
// ⚠️ `MEMBER` **必须等于插件自己的 agentId**：插件收到 wake 会校验
//    「推来的 agent 与本插件不符」并拒掉（这是它的防串台保护，别绕过它）。
//    —— 这两个常量在上面「假控制面」那段就定义了（那边答 /bindings 要用）。
fs.writeFileSync(join(controlDir, 'bindings.json'), JSON.stringify({
  bindings: [{ agentId: MEMBER, purpose: 'office', host: pluginHost, sessionId: SESSION, boundAt: new Date().toISOString() }],
}), 'utf8')
// ⚠️ 信封会拦"收件人不存在"（`01` §5 第 2 条），而成员的正本在控制面 `agents.json`：
//    bridge 发信前会从这里补最小成员卡。所以要让它认识 MEMBER。
fs.writeFileSync(join(controlDir, 'agents.json'), JSON.stringify({
  agents: { [MEMBER]: { id: MEMBER, nick: MEMBER, hosts: { [pluginHost]: { lastSeenAt: new Date().toISOString() } } } },
}), 'utf8')

// ⚠️ 成员卡必须打桩：本机成员册里可能带着真实登记的门牌号，碰不得。
const membersModule = require('../backend/office/members.js')
membersModule.getMember = () => null
membersModule.listAll = () => []

const { createBridge } = require('../backend/office/bridge.js')
const dataLayer = require('../backend/office/data-layer.js')
const bridge = createBridge({
  stateFile: join(dataDir, 'bridge-state.json'),
  dotWakeDataDir: join(dataDir, 'dotwake'),
  dl: { ...dataLayer, DATA_DIR: dataDir },
  config: { pushTimeoutMs: 4000 },
})

/** 让 `@all` 只展开到这一个成员（不打桩的话会去读生产成员册） */
membersModule.listAll = () => [{ id: MEMBER, nick: MEMBER, host: pluginHost, presence: 'online' }]

async function deliver(msg) {
  // 走完整大门：补成员卡 → 入账 → 投递，跟真实调用链一致。
  // ⚠️ `specversion` / `time` 是信封必填（缺了会被拒：`信封缺必填字段: specversion`）。
  // ⚠️⚠️ id 必须**每次运行都唯一**：`envelope` 是 M2 的模块级默认实例，
  //    它的账本不跟 `dl.DATA_DIR` 走；固定 id 会在第二次运行时撞上"source+id 撞已有记录"。
  return bridge.receiveAndDeliver({
    specversion: '1.0',
    time: new Date().toISOString(),
    ...msg,
    id: `${msg.id}-${RUN_ID}`,
  })
}

// 信封会校验收件人／字段齐全，被拒时回 `{ok:false, reason, notify}`。
// （数据根每次都是新的临时目录，所以不会撞上一次运行的记录。）
{ // 保留一句说明即可，探针不再发消息，避免"上一次运行的 id"污染判断
}

try {
  // ─────────── ① 定向：真插件真的把唤醒投进了会话 ───────────
  {
    prompts.length = 0
    const r = await deliver({
      id: 'e2e-direct-1', source: 'boss', type: 'chat.message', to: [MEMBER],
      data: { text: '定向测试' },
    })
    rec('①-a 定向 ⇒ 办公室判 delivered',
      r.ok === true && (r.delivered || []).length === 1,
      JSON.stringify({ ok: r.ok, reason: r.reason, notify: r.notify, delivered: (r.delivered || []).length, silent: r.silent }))
    rec('⭐⭐ ①-b 真插件把唤醒投进了**那个会话**（prompt 收到的 sessionId 对得上）',
      prompts.length === 1 && prompts[0].sessionId === SESSION,
      JSON.stringify({ n: prompts.length, sessionId: prompts[0] && prompts[0].sessionId }))
    rec('①-c 唤醒正文里带来源与 msgId（读的人能分清谁发的、是哪条）',
      prompts.length === 1 && /e2e-direct-1/.test(prompts[0].text) && /办公室自动提醒/.test(prompts[0].text))
  }

  // ─────────── ② @all 端到端 ───────────
  {
    prompts.length = 0
    const r = await deliver({
      id: 'e2e-all-1', source: 'boss', type: 'chat.message', to: ['@all'],
      data: { text: '@all 测试' },
    })
    rec('②-a @all ⇒ 也被叫到（只是成员就一个，展开后仍是一条）',
      r.ok === true && prompts.length === 1, JSON.stringify({ prompts: prompts.length }))
  }

  // ─────────── ③ 确认类不叫：一个 prompt 都不该发生 ───────────
  {
    prompts.length = 0
    const r = await deliver({
      id: 'e2e-ack-1', source: 'boss', type: 'task.ack', to: [MEMBER],
      data: { task: 't-1' },
    })
    rec('⭐⭐ ③-a 收条 ⇒ **真插件一个 prompt 都没收到**（只进账本）',
      (r.skipped || []).length === 1 && prompts.length === 0,
      JSON.stringify({ skipped: (r.skipped || []).length, prompts: prompts.length }))
  }

  // ─────────── ④ 回声：自己发的不叫自己 ───────────
  {
    prompts.length = 0
    const r = await deliver({
      id: 'e2e-echo-1', source: MEMBER, type: 'chat.message', to: [MEMBER],
      data: { text: '自己发自己' },
    })
    rec('④-a 回声 ⇒ 不叫（prompt 零次）',
      (r.skipped || []).length === 1 && prompts.length === 0,
      JSON.stringify({ skipped: (r.skipped || []).length, prompts: prompts.length }))
  }

  // ─────────── ⑤ 重复不多叫 ───────────
  {
    prompts.length = 0
    const msg = { id: 'e2e-dup-1', source: 'boss', type: 'chat.message', to: [MEMBER], data: { text: '重发' } }
    await deliver(msg)
    const n1 = prompts.length
    const r2 = await deliver(msg)
    rec('⭐⭐ ⑤-a 重发同一信封 ⇒ 插件只被叫**一次**',
      n1 === 1 && prompts.length === 1 && (r2.delivered || []).length === 0,
      JSON.stringify({ first: n1, afterRetry: prompts.length, delivered2: (r2.delivered || []).length }))
  }

  // ─────────── ⑥ 无人：to 为空 ───────────
  {
    prompts.length = 0
    const r = await deliver({ id: 'e2e-none-1', source: 'boss', type: 'chat.message', to: [], data: { text: '无人' } })
    rec('⑥-a to 为空 ⇒ 不叫、也不报错（三张表全空）',
      prompts.length === 0 && (r.delivered || []).length === 0
        && (r.silent || []).length === 0 && (r.skipped || []).length === 0)
  }

  // ─────────── ⑦ 叫不醒：门牌号不在 ⇒ silent 而不是 delivered ───────────
  {
    prompts.length = 0
    // 两样都要撤：办公室拿门牌号的绑定、以及插件问控制面的绑定。
    // ⚠️ 只撤前者不够 —— 插件会再问一次控制面，假控制面还在答 ⇒ 照样叫得醒（我第一版就漏了这层）。
    fs.writeFileSync(join(controlDir, 'bindings.json'), JSON.stringify({ bindings: [] }), 'utf8')
    consoleStubBindings.length = 0              // 假控制面也不再给绑定
    const r = await deliver({ id: 'e2e-silent-1', source: 'boss', type: 'chat.message', to: [MEMBER], data: { text: '叫不到' } })
    rec('⭐⭐ ⑦-a 没门牌号 ⇒ 回执是 silent、不是 delivered（不谎报叫醒）',
      (r.silent || []).length === 1 && (r.delivered || []).length === 0 && prompts.length === 0,
      JSON.stringify({ silent: (r.silent || []).length, delivered: (r.delivered || []).length, prompts: prompts.length }))
  }
} finally {
  try { bridge.stop() } catch (_) { /* ignore */ }
  try { fs.rmSync(tmpRoot, { recursive: true, force: true }) } catch (_) { /* ignore */ }
}

const pass = out.filter((x) => x.ok).length
const fail = out.length - pass
console.log(`\n===== ${pass} 通过 / ${fail} 失败 / 共 ${out.length} =====`)
process.exit(fail ? 1 : 0)
