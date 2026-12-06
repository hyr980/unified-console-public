// 自动收尾提醒（4.0 移植版，2026-11-19）。
//
// ⚠️ 这一套压的是**判据本身**，不是"接口回了 200"：
//    ① 纯函数层：门槛三关（every / cooldown / minTools）各拆一次，三种结果必须不同
//    ② 纯函数层：写交接无条件提醒、但同轮也记过就闭嘴（3.0 那个逻辑矛盾的回归）
//    ③ 认工具：MCP 前缀（`mcp__xxx__memory_write`）要认出来；写交接必须显式 domain=handover
//    ④ 接线层：真 emit `tools/result` → `agent/turn-stopping` → 上下文里出提醒
//    ⑤ 接线层：提醒**按会话隔离**（A 攒的轮数不能算到 B 头上、A 的提醒不能进 B 的上下文）
//    ⑥ 接线层：一轮只结算一次（同一轮再 emit 一次 turn-stopping 不该重复提醒）
//    ⑦ 接线层：关掉开关就一个字都不出，且不影响工具
//    ⑧ 判据落在**文本是否出现**，不是"pending 是哪个代号"（后者是内部实现）
//
// 跑法：node tools/test-reminder.mjs（不需要后端在跑）

import {
  REMINDER_DEFAULTS, classifyMemoryTool, newRoundState, sessionKeyOf, settleRound, reminderText,
} from '../host/plugin/lib/reminder.js'
import { apply } from '../host/plugin/lib/index.js'
// 称呼是运行时可配的（默认「用户」），断言必须跟着当前配置走，不能写死
import { addressLabel } from '../shared/address.mjs'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

// ─────────── ① 门槛三关：三种原因必须互不相同 ───────────

{
  const policy = { enabled: true, every: 3, cooldownMin: 0, minTools: 3, forceOnHandover: false }
  const mk = (toolCalls) => ({ ...newRoundState('k', null), toolCalls })

  // 关①：累计轮数不够（第 1 轮）
  const r1 = settleRound(mk(10), { workedSinceRemind: 0, lastRemindAt: 0 }, policy, 1000)
  rec('①-a 第 1 个干活轮不提醒（every=3）', r1.remind === false, r1.reason)
  rec('①-b 但它把计数 +1 了（下一轮接着算）', r1.nextGate.workedSinceRemind === 1, JSON.stringify(r1.nextGate))

  const r2 = settleRound(mk(10), r1.nextGate, policy, 2000)
  rec('①-c 第 2 个干活轮仍不提醒', r2.remind === false && r2.nextGate.workedSinceRemind === 2, r2.reason)

  const r3 = settleRound(mk(10), r2.nextGate, policy, 3000)
  rec('①-d 第 3 个干活轮提醒，代号 rounds', r3.remind === true && r3.code === 'rounds', r3.reason)
  rec('①-e 提醒后计数归零（不是清零后还留着 3）', r3.nextGate.workedSinceRemind === 0, JSON.stringify(r3.nextGate))

  // 关②：冷却
  const cool = { ...policy, cooldownMin: 5 }
  const r4 = settleRound(mk(10), { workedSinceRemind: 5, lastRemindAt: 3000 }, cool, 3000 + 60 * 1000)
  rec('①-f 冷却没过 ⇒ 不提醒（哪怕轮数和工具数都够）', r4.remind === false && /冷却/.test(r4.reason), r4.reason)
  const r5 = settleRound(mk(10), { workedSinceRemind: 5, lastRemindAt: 3000 }, cool, 3000 + 6 * 60 * 1000)
  rec('①-g 冷却过了 ⇒ 提醒', r5.remind === true, r5.reason)

  // 关③：本轮工具太少
  const r6 = settleRound(mk(2), { workedSinceRemind: 5, lastRemindAt: 0 }, policy, 9000)
  rec('①-h 本轮工具数 < minTools ⇒ 不提醒', r6.remind === false && /次工具调用/.test(r6.reason), r6.reason)

  // 没干活不算一个轮
  const r7 = settleRound(mk(0), { workedSinceRemind: 2, lastRemindAt: 0 }, policy, 9000)
  rec('①-i 本轮没调工具 ⇒ 不提醒、也不占轮数', r7.remind === false && r7.nextGate.workedSinceRemind === 2, r7.reason)

  // 开关关掉
  const r8 = settleRound(mk(10), { workedSinceRemind: 9, lastRemindAt: 0 }, { ...policy, enabled: false }, 9000)
  rec('①-j enabled=false ⇒ 不提醒', r8.remind === false && r8.nextGate.workedSinceRemind === 9, r8.reason)
}

// ─────────── ② 交接那条：无条件提醒，但同轮记过就闭嘴 ───────────

{
  const policy = { enabled: true, every: 99, cooldownMin: 999, minTools: 99, forceOnHandover: true }
  const base = { ...newRoundState('k', null), toolCalls: 1 }

  const a = settleRound({ ...base, wroteHandover: true }, { workedSinceRemind: 0, lastRemindAt: Date.now() }, policy, Date.now())
  rec('②-a 写了交接 ⇒ 跳过 every/cooldown 无条件提醒', a.remind === true && a.code === 'handover', a.reason)

  const b = settleRound({ ...base, wroteHandover: true, wroteMemory: true }, { workedSinceRemind: 0, lastRemindAt: 0 }, policy, Date.now())
  rec('②-b 同轮也记了 memory ⇒ 不再提醒（3.0 那个逻辑矛盾的回归）', b.remind === false && /已记过/.test(b.reason), b.reason)

  const c = settleRound({ ...base, wroteHandover: true }, { workedSinceRemind: 0, lastRemindAt: 0 }, { ...policy, forceOnHandover: false }, Date.now())
  rec('②-c forceOnHandover=false ⇒ 交接不再强制', c.remind === false, c.reason)
}

// ─────────── ③ 认工具：MCP 前缀 + 交接按严 ───────────

{
  const c1 = classifyMemoryTool('mcp__unified-console-v4__memory_write', { text: 'x' })
  rec('③-a 认得带 MCP 前缀的 memory_write', c1.wrote === true && c1.handover === false, JSON.stringify(c1))

  const c2 = classifyMemoryTool('memory_write', { text: 'x', domain: 'handover' })
  rec('③-b 显式 domain=handover ⇒ 算写交接', c2.wrote === true && c2.handover === true, JSON.stringify(c2))

  const c3 = classifyMemoryTool('memory_write', { text: 'x' })
  rec('③-c 不带 domain ⇒ 只算"记过"（不冒充交接，按宽判）', c3.wrote === true && c3.handover === false, JSON.stringify(c3))

  const c4 = classifyMemoryTool('mcp__unified-console-v4__memory_search', {})
  rec('③-d memory_search 不算写', c4.wrote === false, JSON.stringify(c4))

  const c5 = classifyMemoryTool('pwsh', { command: 'node mem3.mjs remember "x"' })
  rec('③-e 4.0 不认命令行那套（那条老判据已失效，别假装还在）', c5.wrote === false, JSON.stringify(c5))

  // ⭐ 2026-11-19 补：**pool_write 也算记过**（用户让我"看一眼"时抓到的真缺陷）。
  //    收尾提醒催的原话是「看有没有值得**记进竞争层**的」，那动作正是 pool_write；
  //    只认 memory_write ⇒ 照做了还被催，比不提醒更糟（会把人训练成忽略提醒）。
  //    诊断日志实证：turn 12 里 wroteMemory:false，而那一轮我确实调了 pool_write。
  const c6 = classifyMemoryTool('mcp__unified_console_v4__pool_write', { workspace: 'd:/x', kind: 'rule', body: 'y' })
  rec('③-f pool_write 算"记过"（它写的正是竞争档，也就是提醒催的那件事）',
    c6.wrote === true && c6.handover === false, JSON.stringify(c6))

  const c7 = classifyMemoryTool('mcp__unified-console-v4__pool_write', { workspace: 'd:/x', kind: 'fact', body: 'y' })
  rec('③-g 连字符形态的 MCP 前缀也认（两种前缀都出现过）', c7.wrote === true, JSON.stringify(c7))

  const c8 = classifyMemoryTool('mcp__unified_console_v4__pool_search', { workspace: 'd:/x' })
  rec('③-h pool_search 不算写（只读）', c8.wrote === false, JSON.stringify(c8))
}

// ─────────── ④ 接线：真 emit 一轮，上下文里要出提醒 ───────────

/** 假 ctx：能取 systemPrompt 服务、能 emit 事件（形状照 tools/smoke-plugin-inject-emotion.mjs） */
function fakeCtx() {
  const contexts = []
  const handlers = new Map()
  const disposers = []
  const ctx = {
    tools: { register: () => () => {} },
    on: (evt, fn) => {
      if (!handlers.has(evt)) handlers.set(evt, [])
      handlers.get(evt).push(fn)
      const d = () => {}
      disposers.push(d)
      return d
    },
    get: (name) => {
      if (name === 'systemPrompt') {
        return {
          section: (spec) => { const d = () => {}; disposers.push(d); return d },
          context: (spec) => { contexts.push(spec); const d = () => {}; disposers.push(d); return d },
        }
      }
      return undefined
    },
    set: () => {},
    effect: (fn) => { const d = fn(); if (typeof d === 'function') disposers.push(d) },
  }
  return {
    ctx, contexts,
    emit: async (evt, ...args) => {
      for (const fn of (handlers.get(evt) || [])) await fn(...args)
    },
  }
}

const execOf = (sid, name = 'pwsh', args = { command: 'ls' }) =>
  ({ agent: { session: { id: sid } }, name, arguments: args })

function contextTextFor(contexts, sid) {
  const spec = contexts.find((c) => c.name === 'console-reminder')
  if (!spec) return null
  return spec.text({ agent: { session: { id: sid } } })
}

{
  const box = fakeCtx()
  apply(box.ctx, {
    agentId: 'fish', consoleUrl: 'http://127.0.0.1:1', port: 0,
    autoEnsure: false, autoStartSupervisor: false, maintenancePollMs: 0,
    // 门槛压到最小，好让 1 轮就能触发（否则要攒 3 轮、等 5 分钟，测试没法跑）
    reminderEvery: 1, reminderCooldownMin: 0, reminderMinTools: 1,
    reminderDiagFile: '',
  })
  await sleep(150)

  const spec = box.contexts.find((c) => c.name === 'console-reminder')
  rec('④-a 注册了运行时上下文 console-reminder', !!spec, `contexts=${box.contexts.map((c) => c.name).join(',')}`)
  rec('④-b 段名不与注入段撞车（注入是 console-memory）', spec && spec.name !== 'console-memory', spec && spec.name)
  rec('④-c interpolate=false（内容原样，不插值）', spec && spec.interpolate === false)

  const before = contextTextFor(box.contexts, 'sess-A')
  rec('④-d 还没干活时上下文是空串（不打扰）', before === '', JSON.stringify(before))

  await box.emit('tools/result', execOf('sess-A'), { isError: false })
  const afterTool = contextTextFor(box.contexts, 'sess-A')
  rec('④-e 只干了活、还没到轮次边界 ⇒ 还不提醒（结算等真边界）', afterTool === '', JSON.stringify(afterTool))

  await box.emit('agent/turn-stopping', { agent: { session: { id: 'sess-A' } }, turn: 1 })
  const afterStop = contextTextFor(box.contexts, 'sess-A')
  rec('④-f 轮次结束 ⇒ 上下文里出现提醒', typeof afterStop === 'string' && afterStop.length > 0, JSON.stringify(afterStop))
  rec('④-g 提醒文本是收尾那句话（不是别的东西漏进来）', /收尾提醒/.test(afterStop || ''), JSON.stringify(afterStop))

  // ⑤ 会话隔离：B 没干过活
  const forB = contextTextFor(box.contexts, 'sess-B')
  rec('⑤-a 另一个会话看不到 A 的提醒（按会话分桶）', forB === '', JSON.stringify(forB))

  // ⑥ 一轮只结算一次：再 emit 一次 turn-stopping（新的一轮，没工具调用）
  await box.emit('agent/turn-stopping', { agent: { session: { id: 'sess-A' } }, turn: 2 })
  const afterStop2 = contextTextFor(box.contexts, 'sess-A')
  rec('⑥-a 上一轮的提醒已被清掉（露过脸就不再挂着）', afterStop2 === '', JSON.stringify(afterStop2))
}

// ─────────── ⑦ 记过就不提醒；⑧ 关掉开关一个字都不出 ───────────

{
  const box = fakeCtx()
  apply(box.ctx, {
    agentId: 'fish', consoleUrl: 'http://127.0.0.1:1', port: 0,
    autoEnsure: false, autoStartSupervisor: false, maintenancePollMs: 0,
    reminderEvery: 1, reminderCooldownMin: 0, reminderMinTools: 1,
    reminderDiagFile: '',
  })
  await sleep(150)

  // 这一轮先用 MCP 记了一条 —— 那就已经"补过了"，不该再提醒
  await box.emit('tools/result', execOf('sess-M', 'mcp__unified-console-v4__memory_write', { text: '记一条' }), { isError: false })
  await box.emit('agent/turn-stopping', { agent: { session: { id: 'sess-M' } }, turn: 1 })
  const t = contextTextFor(box.contexts, 'sess-M')
  rec('⑦-a 本轮已经 memory_write 过 ⇒ 不提醒（别催已经记过的）', t === '', JSON.stringify(t))
}

// ⚠️ ⑦-b：用 pool_write 交的答案同样算数（2026-11-19 补）。
//    这一条要单独起一个上下文，否则会被 ⑦-a 的桶状态干扰。
{
  const box = fakeCtx()
  apply(box.ctx, {
    agentId: 'fish', consoleUrl: 'http://127.0.0.1:1', port: 0,
    autoEnsure: false, autoStartSupervisor: false, maintenancePollMs: 0,
    reminderEvery: 1, reminderCooldownMin: 0, reminderMinTools: 1,
    reminderDiagFile: '',
  })
  await sleep(150)

  await box.emit('tools/result', execOf('sess-P', 'mcp__unified_console_v4__pool_write',
    { workspace: 'd:/test-workspace', kind: 'rule', body: '记一条进竞争档' }), { isError: false })
  await box.emit('agent/turn-stopping', { agent: { session: { id: 'sess-P' } }, turn: 1 })
  const t = contextTextFor(box.contexts, 'sess-P')
  rec('⑦-b 本轮用 pool_write 记了竞争档 ⇒ 也不该再催（它催的就是这件事）', t === '', JSON.stringify(t))
}

{
  const box = fakeCtx()
  apply(box.ctx, {
    agentId: 'fish', consoleUrl: 'http://127.0.0.1:1', port: 0,
    autoEnsure: false, autoStartSupervisor: false, maintenancePollMs: 0,
    reminderEnabled: false,
    reminderEvery: 1, reminderCooldownMin: 0, reminderMinTools: 1,
    reminderDiagFile: '',
  })
  await sleep(150)

  await box.emit('tools/result', execOf('sess-Off'), { isError: false })
  await box.emit('agent/turn-stopping', { agent: { session: { id: 'sess-Off' } }, turn: 1 })
  const t = box.contexts.length ? contextTextFor(box.contexts, 'sess-Off') : ''
  rec('⑧-a 关掉开关 ⇒ 不注册上下文、也不出文本', t === '' || t === null, JSON.stringify(t))

  // ⚠️ 关掉提醒不影响工具：pre-execute 仍要给合法 decision（那套在 test-plugin-hook-contract 里，这里只确认不抛）
  let threw = null
  try { await box.emit('tools/result', execOf('sess-Off'), { isError: false }) } catch (e) { threw = e }
  rec('⑧-b 关掉提醒时工具结果回调不抛', threw === null, threw ? String(threw.message) : '')
}

// ─────────── ⑨ 会话身份归一化：三种形状都要认（3.0 实撞过） ───────────

{
  rec('⑨-a 裸字符串认得出', sessionKeyOf('sess-x') === 'sess-x')
  rec('⑨-b `.session` 是字符串认得出', sessionKeyOf({ session: 'sess-y' }) === 'sess-y')
  rec('⑨-c `.session.id` 认得出', sessionKeyOf({ session: { id: 'sess-z' } }) === 'sess-z')
  rec('⑨-d `.id` 认得出', sessionKeyOf({ id: 'sess-w' }) === 'sess-w')
  rec('⑨-e 认不出就返回 null（宁可不提醒，也不认错会话）', sessionKeyOf({}) === null)
}

// ─────────── ⑩ 文案只按代号给，不带会变的数字（缓存安全） ───────────

{
  const a = reminderText('rounds')
  const b = reminderText('rounds')
  rec('⑩-a 同一代号永远同一句（前缀缓存安全）', a === b && a.length > 0, a)
  rec('⑩-b 没有代号就是空串（空段不占字符）', reminderText(null) === '' && reminderText(undefined) === '')
  rec('⑩-c 交接那句与轮数那句不同', reminderText('handover') !== reminderText('rounds'))
  rec('⑩-d 4.0 文案不指向 mem3 命令行（那条路 agent 手里没有）', !/mem3/.test(reminderText('handover')), reminderText('handover'))

  // ⭐ 2026-11-19 用户报的：这句话跟用户自己的人话混在上下文里，
  //    看不出是办公室发的还是他说的。⇒ 两句都带同一枚显式前缀。
  //    判据要能区分正反：去掉前缀这里必须变红，光有"收尾提醒"四个字不算标识
  //    （②本来就随上下文一起进来，跟"谁发的"无关）。
  const PREFIX = `【办公室自动提醒｜不是${addressLabel()}发的】`
  rec('⑩-e 两句都带来源前缀（分得清是谁发的）',
    reminderText('handover').startsWith(PREFIX) && reminderText('rounds').startsWith(PREFIX),
    reminderText('rounds').slice(0, 40))
  rec('⑩-f 前缀里明说不是用户发的（只写"提醒"仍会被误认成他说的话）',
    new RegExp(`不是${addressLabel()}发的`).test(reminderText('rounds')), reminderText('rounds').slice(0, 30))
}

// ─────────── 汇总 ───────────

const okN = out.filter((r) => r.ok).length
console.log(`\n${okN}/${out.length} 通过`)
if (okN !== out.length) {
  console.log('失败项：')
  for (const r of out.filter((x) => !x.ok)) console.log('  - ' + r.name)
}
// ⚠️ 必须显式退出：插件会起反向端点（http server），它自己不会让事件循环空下来。
//    同 tools/test-plugin-hook-contract.mjs 的做法。
process.exit(okN === out.length ? 0 : 1)
