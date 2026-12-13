// 自动收尾提醒 —— 4.0 版（移植自 3.0 `记忆库3.0/plugin/lib/reminder.js`，2026-11-19）
//
// 背景（3.0 那份的原话，口径照抄不改）：3.0 没有「每轮自动往里写」的通道，
//   唯一进竞争层的路是人手动 remembers ⇒ 竞争层会一直只有旧东西上上下下。
//   2.0 的 dsh-memoir 有自动收尾，但它**插一条消息让模型再跑一整回合**去提炼，
//   实测占全部调用 15%（3.0 库 #297）—— 那是那套方案的代价。
//
// 本模块**不调模型、不插消息**：只用纯规则判断「这一轮攒够值得记的材料没有」，
//   够了就在上下文里加一行极短提醒，由 Agent 自己决定记什么、记不记。
//   ⚠️ 「提醒」不是「代写」—— 4.0 架构 §4 第 4 条明写：
//       Agent 读到提醒后自行决定是否提炼成条目，并通过统一 MCP 明确提交。
//
// 门槛参照 dsh-memoir（Qinling-Melon-Farmers/dsh-memoir，Apache-2.0）的口径，
//   按用户 2026-11-02 定的「条件参照 2.0 那一套」落地：
//   · every        ：累计 N 个干活轮最多提醒一次（memoir 默认 1，我们默认 3）
//   · cooldownMin  ：两次提醒至少隔 M 分钟（memoir 默认 0，我们默认 5）
//   · minTools     ：触发轮至少要 K 次工具调用（memoir 默认 1，我们默认 3）
// 外加 memoir 的两条去重（这两条比门槛更重要，缺了会重复提醒）：
//   · recorded     ：这一轮已经记过 ⇒ 不再提醒
//   · reminded     ：这一轮已经提醒过 ⇒ 不再提醒同一轮
//
// 用户额外加的一条（memoir 没有）：
//   · 写了交接（handover）⇒ **跳过 every / cooldown，无条件提醒一次**
//     理由（用户原话）：「交接是给下一个会话的你看的，东西并不会进到竞争层里，
//     因为交接里面都是一些很具体的总结之类的，进竞争层的不可能弄得那么大不然很快会爆掉的」
//     ⇒ 交接写完了，具体事有了归宿，但**归纳出来的那句话还没有归宿**，那才是要补的。
//     但如果这一轮**同时也记了 memory**，说明已经补过了，不再提醒。
//
// ⚠️⚠️ 4.0 与 3.0 的**唯一判据差异**在 `classifyMemoryTool`：
//   3.0 的 agent 用 `mem3` 命令行写记忆，插件只看得见 `ops_bash` 的 command 字符串，
//   所以那份只能靠正则认命令行。4.0 起 agent 走统一 MCP，**工具名和参数都是结构的**
//   ⇒ 判据从"读命令行"换成"读工具名 + arguments"，比正则那条准得多：
//      · name 形如 `mcp__unified-console-v4__memory_write`（MCP 名前缀随宿主变），
//        所以按 `__` 之后的末段比，不写死整串；
//      · 显式 `domain: 'handover'` 才算写交接（同 3.0 的「按严判」口径）。
//   ⚠️ 保留「记过按宽、交接按严」这条不对称，理由同 3.0：宁可少提醒，不要误提醒。

// 称呼正本：与办公室后端读同一个 address.json（见 shared/address.mjs）
import { addressTemplate } from '../../../shared/address.mjs'

/** 默认门槛（都能在插件配置里改） */
export const REMINDER_DEFAULTS = {
  enabled: true,
  every: 3,              // 累计干活轮数
  cooldownMin: 5,        // 两次提醒最小间隔（分钟）
  minTools: 3,           // 触发轮最少工具调用数
  forceOnHandover: true, // 写了交接就无条件提醒
}

/**
 * 从宿主上下文里归一化出一个会话身份串。
 *
 * ⚠️ 为什么不直接复用 index.js 的 `sessionIdOf`：那个吃的是**工具执行对象**（`exec.agent.session`），
 *   而 `agent/turn-stopping` 的 payload 是 `{ agent, turn, signal }`、`systemPrompt.context`
 *   的 context 是 `{ agent, scope, signal }` —— 三种形状的 `agent` 都可能**是字符串**。
 *   3.0 实撞过这一条：只处理对象形态时真实会话里 `s.id` 恒为 undefined ⇒ 一条记录都进不去
 *   （诊断日志 204 条 `key=None`，而情绪那边拿得好好的）。
 *   ⇒ 这里把四种形态全吃：裸字符串 / `.session` 字符串 / `.session.id` / `.sessionId` / `.id`。
 */
export function sessionKeyOf(agentLike) {
  try {
    let a = agentLike
    if (a && typeof a === 'object' && a.agent) a = a.agent
    if (!a) return null
    if (typeof a === 'string') return a || null
    const s = a.session
    if (typeof s === 'string' && s) return s
    if (s && typeof s.id === 'string' && s.id) return s.id
    if (typeof a.sessionId === 'string' && a.sessionId) return a.sessionId
    if (typeof a.id === 'string' && a.id) return a.id
    return null
  } catch { return null }
}

/** 新建一份「本轮累计」。一轮 = 一个 turn 内的所有工具调用。 */
export function newRoundState(sessionId, turn) {
  return {
    sessionId: String(sessionId || ''),
    turn: Number.isFinite(turn) ? turn : null,
    toolCalls: 0,
    toolFails: 0,
    wroteMemory: false,    // 记过共享记忆（不论层）
    wroteHandover: false,  // 明确写了交接
    reminded: false,       // 这一轮已经提醒过
  }
}

/**
 * 4.0 里「往记忆里写」的工具名（末段匹配，忽略 MCP 前缀）。
 *
 * ⚠️⚠️ **两个都要认**（2026-11-19 用户让我看一眼时抓到的真缺陷）：
 *    `memory_write` 走 `/remember` → 静态层；`pool_write` 走 `/pool` → **竞争档**。
 *    而收尾提醒催的那句话原文就是「看有没有值得**记进竞争层**的」——
 *    也就是说它催的动作恰恰是 `pool_write`。
 *    原来只认 `memory_write` ⇒ 我用 `pool_write` 交了答案，插件**不认账**，
 *    下一轮照样催（诊断日志实证：turn 12 里 `wroteMemory:false`，而那一轮我确实
 *    调了 `pool_write` 记了一条）。这种"照做了还被催"比不提醒更糟 ——
 *    会把人训练成忽略提醒。
 *
 * ⚠️ 另外两个宿主早就是认两个的（`host/antigravity/lib/core.mjs` 的
 *    `isPoolWrite || isMemWrite`、`host/codex/wrapup-hook.mjs` 的
 *    `memory_write|pool_write`）。只有 DSH 这份漏了 —— 三家口径不一致本身
 *    就是 bug 的来源，别让它们再漂一次。
 */
const WRITE_TOOLS = new Set(['memory_write', 'pool_write'])

/**
 * 判一次工具调用是不是「往记忆库里写东西」。
 *
 * @param {string} name 工具名（可能是 `mcp__unified-console-v4__memory_write` 这种带前缀的）
 * @param {unknown} args 已解析的参数（宿主在 `tools/result` 里给的是深冻结对象）
 * @returns {{ wrote: boolean, handover: boolean }}
 */
export function classifyMemoryTool(name, args) {
  const raw = String(name || '')
  if (!raw) return { wrote: false, handover: false }
  // 末段：`mcp__server__memory_write` ⇒ `memory_write`；`memory_write` ⇒ 自己
  const tail = raw.includes('__') ? raw.slice(raw.lastIndexOf('__') + 2) : raw
  if (!WRITE_TOOLS.has(tail)) return { wrote: false, handover: false }
  // ⚠️ 竞争档没有"交接"这个概念（它只收工作区＋事件类别＋正文）⇒ 一律不算写交接
  if (tail === 'pool_write') return { wrote: true, handover: false }
  // ⚠️ 写交接按**严**判：必须显式声明 domain=handover。
  //    不带 domain 时后端会自己判（流水词命中 ≥2 算 handover，见 lib/remember.mjs），
  //    插件从参数里看不出来后端的判断，所以那一路只按"记过"宽处理。
  const dom = args && typeof args === 'object' ? String(args.domain || '').trim().toLowerCase() : ''
  if (dom === 'handover') return { wrote: true, handover: true }
  return { wrote: true, handover: false }
}

/**
 * 结算一轮：算出「这一轮值不值得提醒」。
 *
 * @param {object} round     本轮累计（newRoundState 的产物）
 * @param {object} gate      { workedSinceRemind, lastRemindAt }
 * @param {object} policy    { enabled, every, cooldownMin, minTools, forceOnHandover }
 * @param {number} now       当前时刻（毫秒）
 * @returns {{ remind: boolean, code: string|null, reason: string, nextGate: object }}
 */
export function settleRound(round, gate, policy, now = Date.now()) {
  const p = { ...REMINDER_DEFAULTS, ...(policy || {}) }
  const g = {
    workedSinceRemind: Number(gate?.workedSinceRemind) || 0,
    lastRemindAt: Number(gate?.lastRemindAt) || 0,
  }

  if (!p.enabled) return { remind: false, code: null, reason: '已关闭', nextGate: g }
  if (!round) return { remind: false, code: null, reason: '无本轮数据', nextGate: g }

  // 这一轮没干过活（没工具调用）⇒ 不占工作轮名额，也不提醒
  if (!(round.toolCalls > 0)) return { remind: false, code: null, reason: '本轮无工具调用', nextGate: g }

  // 已经提醒过这一轮 ⇒ 不重复
  if (round.reminded) return { remind: false, code: null, reason: '本轮已提醒过', nextGate: g }

  // ⭐ 写交接 ⇒ 无条件提醒（跳过 every 与 cooldown）
  //    但如果同一轮也记了 memory，说明那句话已经补过了 ⇒ 不再提醒
  if (p.forceOnHandover && round.wroteHandover && !round.wroteMemory) {
    const nextGate = { workedSinceRemind: 0, lastRemindAt: now }
    return { remind: true, code: 'handover', reason: '写了交接，该补一句结论', nextGate }
  }

  // 这一轮已经记过（调过 memory_write）⇒ 不占名额、不提醒
  if (round.wroteMemory) {
    return { remind: false, code: null, reason: '本轮已记过', nextGate: g }
  }

  // 干活轮计数 +1（这一轮确实干了活且没记过）
  const worked = g.workedSinceRemind + 1

  // 门槛①：累计工作轮数够了吗
  if (worked < p.every) {
    return { remind: false, code: null, reason: `累计 ${worked}/${p.every} 个干活轮`, nextGate: { ...g, workedSinceRemind: worked } }
  }

  // 门槛②：冷却时间够了吗
  const cooldownMs = Math.max(0, Number(p.cooldownMin) || 0) * 60000
  if (g.lastRemindAt && now - g.lastRemindAt < cooldownMs) {
    const leftMin = Math.ceil((cooldownMs - (now - g.lastRemindAt)) / 60000)
    return { remind: false, code: null, reason: `冷却中，还要 ${leftMin} 分钟`, nextGate: { ...g, workedSinceRemind: worked } }
  }

  // 门槛③：这一轮的工具调用次数够吗
  if (round.toolCalls < p.minTools) {
    return { remind: false, code: null, reason: `本轮 ${round.toolCalls} 次工具调用 < ${p.minTools}`, nextGate: { ...g, workedSinceRemind: worked } }
  }

  return {
    remind: true,
    code: 'rounds',
    reason: `累计 ${worked} 个干活轮、本轮 ${round.toolCalls} 次工具调用，该收了`,
    nextGate: { workedSinceRemind: 0, lastRemindAt: now },
  }
}

/**
 * 提醒文案。
 *
 * ⚠️ 入参是**代号**不是句子 —— 句子（`reason`）里带「还剩 3 轮」「4 分钟」这类
 *   会变的东西，那种文本每轮都不一样，会把前缀缓存从那个位置往后全部打散。
 *   代号只有两个取值，同一代号永远是同一句话，缓存不受影响。
 *   `reason` 只进日志与诊断输出，不进上下文。
 *
 * 不提醒时返回空串（空段会被宿主丢掉，不占字符）。
 *
 * ⚠️ 4.0 的文案与 3.0 有一处必须不同：3.0 让人「用 mem3 顺手记一句」，
 *   而 4.0 的 agent 手里只有统一 MCP —— 所以这里只说要"记进竞争层"，
 *   不指具体的命令，免得指到一条它没有的路。
 *
 * @param {'handover'|'rounds'|null} code
 */
export function reminderText(code) {
  // ⚠️ 称呼走 {user} 占位（见 shared/address.mjs）：同一进程内读到的称呼是稳定的，
  //    只有用户真去改了 address.json 才会变 ⇒ 不影响上面那条"同一代号同一句话"的前提。
  if (code === 'handover') {
    return addressTemplate('【办公室自动提醒｜不是{user}发的】收尾提醒（必须自觉执行，不要问{user}）：交接已写完，手头事结束后请自行判断并用 pool_write（填 workspace、kind: rule|pitfall|fact|todo|work|said、简短 body）补一句可复用结论进竞争档；确实没有才跳过。')
  }
  if (code === 'rounds') {
    return addressTemplate('【办公室自动提醒｜不是{user}发的】收尾提醒（必须自觉执行，不要问{user}）：本段干了不少活，处理完当前事后请自行判断并用 pool_write（填 workspace、kind: rule|pitfall|fact|todo|work|said、简短 body）记入可复用结论/踩坑/待办，不记流水账；确实没有才跳过。')
  }
  return ''
}

/** 空闲自动收尾默认排除的工作区关键词（上学区、维护区等不打扰） */
export const DEFAULT_IDLE_WRAPUP_EXCLUDES = ['schoolforbots', 'maintenance', '维护区']

/**
 * ⭐ 花园（VR 花园模块）专用工作区的路径特征片段（2026-12-13 加）。
 *
 * ⚠️ 为什么用**路径子串**而不是配置项：花园那条绑定（`purpose="garden"`）指向的是
 *    一个约定好的专用工作区，路径里必然带这一段；而收尾提醒的调用点手里只有 workspace
 *    字符串（见 index.js 里那两处注释），没有任何 purpose 信息可传 ——
 *    要区分"这句话该催 office 的口径还是花园的口径"，唯一**同步可得**的判据就是路径。
 *
 * 规范化口径与 `isIdleWrapupExcluded` 完全一致：统一正斜杠 + 小写，按子串匹配
 * （Windows 路径不区分大小写，也别指望调用方一定用 `\` 还是 `/`）。
 */
export const GARDEN_WORKSPACE_MARKER = 'extensions/vr-garden/workspace'

/**
 * 判断某工作区是不是花园专用工作区。
 *
 * @param {string} workspace 工作区绝对路径（随便哪种斜杠、任意大小写）
 * @returns {boolean}
 */
export function isGardenWorkspace(workspace) {
  const ws = String(workspace || '').replace(/\\/g, '/').toLowerCase().trim()
  if (!ws) return false
  return ws.includes(GARDEN_WORKSPACE_MARKER)
}

/**
 * 判断某工作区是否应跳过「5 分钟空闲自动收尾」。
 * 大小写不敏感、统一斜杠后按子串匹配，支持用户配置自定义追加。
 */
export function isIdleWrapupExcluded(workspace, excludes = DEFAULT_IDLE_WRAPUP_EXCLUDES) {
  const ws = String(workspace || '').replace(/\\/g, '/').toLowerCase().trim()
  if (!ws) return false
  const list = Array.isArray(excludes) ? excludes : DEFAULT_IDLE_WRAPUP_EXCLUDES
  return list.some((pat) => {
    const p = String(pat || '').replace(/\\/g, '/').toLowerCase().trim()
    return Boolean(p) && ws.includes(p)
  })
}

/** 5 分钟静默空闲自动收尾的唤醒提示词（固定串 + 自定义 {user} 称呼） */
export function idleWrapupPromptText() {
  return addressTemplate(
    '【办公室自动提醒｜不是{user}发的】空闲自动收尾（必须自觉执行，不要问{user}）：'
    + '本会话已静默超过 5 分钟且尚未收尾。请自行复盘本段对话，若有可复用的结论、踩坑或待办，'
    + '用 pool_write（填当前工作区绝对路径 workspace、kind: rule|pitfall|fact|todo|work|said、简短 body）记入竞争档；'
    + '跳过过程流水账，确实没有值得记的就直接回复「无新增可复用记忆，已收尾」。'
  )
}

/**
 * 花园（VR 花园模块）工作区的收尾提醒文案。
 *
 * ⚠️ 工具名已定（2026-12-13，块 3 落地）：`garden_pool_write`。
 *    原先这里故意留白（"当前加载的花园专用收尾工具"），因为那时工具还没落地，
 *    写死一个名字会指向不存在的东西 —— 那比不提醒更糟（会把人训练成忽略提醒）。
 *    现在它已经真的存在于 `console-mcp` 的 `tools/list` 里（只在「已装 vr-garden +
 *    当前工作区是花园工作区」时加载），所以在这里点名，让模型一轮就知道该调什么。
 *
 * ⚠️ **这个名字是跨仓契约**：`console-mcp/src/tools.rs` 的 `GARDEN_POOL_WRITE`
 *    常量是同一件事。改名字必须两处一起改，否则提醒会指向一个不存在的工具
 *    （而模型不知道，它会照着调然后撞 unknown tool，那一轮就白烧了）。
 *
 * ⚠️ 与 office 文案的关系：**office 那几句一个字都没动**（见上面的 `reminderText` /
 *    `idleWrapupPromptText`）。花园是另一条绑定、另一个工作区，它要催的是"花园的收尾"，
 *    不能把 `pool_write` 那套办公室口径塞过去 —— 否则花园会话会照着记到办公室的
 *    竞争档里，那就是串档。而且花园工作区里 `pool_write` 本身**已被 console-mcp 屏蔽**
 *    （调用会回「请改用 garden_pool_write」），所以这里更不能提它。
 *
 * @param {'handover'|'rounds'|'idle'|null} code
 *   handover=写过交接要补一句结论；rounds=干了几轮该收了；idle=静默 5 分钟的空闲收尾。
 *   "该不该提醒"的判据完全复用 `settleRound`，这里只换文案。
 */
export function gardenWrapupPromptText(code) {
  if (code !== 'handover' && code !== 'rounds' && code !== 'idle') return ''
  const why = code === 'handover'
    ? '交接已写完'
    : (code === 'idle' ? '本会话已静默超过 5 分钟且尚未收尾' : '本段干了不少活')
  return addressTemplate(
    `【花园自动提醒｜不是{user}发的】收尾提醒（必须自觉执行，不要问{user}）：${why}，`
    + '处理完当前事后请自行判断，并用 garden_pool_write（填工作区绝对路径 workspace、'
    + 'kind: rule|pitfall|fact|todo|work|said、简短 body）把这句可复用的结论/踩坑/待办收进花园工作区；'
    + '它和 pool_write 参数一致，只是会自动带上「来自 VR 空间」的标记。'
    + '确实没有才跳过。'
  )
}

/**
 * 按工作区选提醒文案：花园工作区走花园文案，其余**原样**走 office 文案。
 *
 * ⚠️ 为什么把分支收在这里而不是散在两个调用点：文案的正本只有这一个文件
 *    （`index.js` 只是调用方）。判断散出去迟早会漂 —— 比如某天只改了空闲那一条。
 * ⚠️ 未传/传空工作区 ⇒ 走 office，保证旧调用方行为与改动前完全一致。
 *
 * @param {string} workspace 工作区绝对路径（拿不到就给空串）
 * @param {'handover'|'rounds'|null} code
 */
export function reminderTextFor(workspace, code) {
  if (isGardenWorkspace(workspace)) return gardenWrapupPromptText(code)
  return reminderText(code)
}

/**
 * 5 分钟空闲自动收尾的提示词 —— 花园工作区走花园口径，否则原样走 office 那条。
 *
 * @param {string} workspace 工作区绝对路径（拿不到就给空串）
 */
export function idleWrapupPromptTextFor(workspace) {
  return isGardenWorkspace(workspace) ? gardenWrapupPromptText('idle') : idleWrapupPromptText()
}
