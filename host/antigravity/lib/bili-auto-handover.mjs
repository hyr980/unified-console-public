// B 站私信自动交接 —— 判据层（Antigravity 版，2026-11-22）
//
// 依据：`docs/B站私信自动交接/README.md`（用户确认的实现与验收要求）。
//
// ⚠️ 本文件**只放判据**（纯函数、不碰网络、不碰文件），接线在 `hook.mjs`。
//    这份是照 DSH 那份（`host/plugin/lib/bili-auto-handover.mjs`）移过来的，
//    **判据一字不改** —— 同一套语义在三个宿主上必须同一个意思，否则三家行为会漂。
//    只换了文件的落点，以及下面几处"这里为什么和 DSH 不一样"的说明。
//
// 这份要回答四个问题：
//   ① 这条唤醒是不是 B 站私信来的（只有它才检查阈值）
//   ② 上下文用量到没到阈值
//   ③ 这次自动交接的交接要不要打标签
//   ④ 到阈值时该往旧会话里注入哪句话

// 称呼正本：与办公室后端读同一个 address.json（见 shared/address.mjs）
import { addressTemplate } from '../../../shared/address.mjs'

/** 默认值（都能在配置里改） */
export const BILI_AUTO_DEFAULTS = {
  enabled: true,
  /** 按已用百分比算。README 定的试跑起点是 70，实测各宿主压缩提醒时点后再定死 */
  thresholdPercent: 70,
  /** 标签文字（README §3 写死这一串，别改） */
  label: 'B站自动交接',
}

/**
 * 判定一条唤醒是不是 B 站私信来的。
 *
 * ⚠️ 判据是**事件 id 的格式**，不是正文里找关键词：
 *    `backend/office/bridge.js` 拼的是 `${msg.source}:${msg.id}`，
 *    而 B 站私信通知的 id 由 `backend/bili/lib/im.mjs` 生成，固定前缀 `sys-im-`
 *    ⇒ 事件 id 形如 `system:sys-im-20261121232538-225`。
 *    正文会被人改（话术改过好几次），id 的生成规则是两处代码约定，更稳。
 *
 * ⚠️ **不能**用「source === 'system'」判：办公室的系统通知不止私信一种
 *    （上线提醒、维护任务都用 system），那样会把它们也拉进自动交接。
 *
 * ⚠️ Antigravity 侧的数据来源和 DSH 不同，但判据相同：
 *    DSH 是唤醒推送时就能拿到 eventId；
 *    这边要从**唤醒队列**里领（`claimQueuedWakesForSession`），
 *    领到的 item 就带 `eventId`（`core.mjs` 里 `eventId: body.eventId`）。
 *
 * @param {unknown} eventId 事件 id（`source:id` 形态）
 * @returns {boolean}
 */
export function isBiliImWake(eventId) {
  const s = String(eventId || '')
  if (!s) return false
  // 允许裸 id（没有 source: 前缀）—— 上游哪天真改了拼法也别整条断掉
  return s.includes('sys-im-')
}

/**
 * 从一批领到的唤醒里挑出"有 B 站私信"的那几条。
 *
 * ⚠️ 为什么单独一个函数：这边的唤醒是**批量**领的（一次可能几条），
 *    DSH 那边是单条推。判据还是 `isBiliImWake` 那一条，这里只是套一层筛。
 *
 * @param {Array<{eventId?: string}>} wakes
 * @returns {Array} 命中 B 站私信的那些（原样返回，调用方要它们的 eventId 做诊断）
 */
export function pickBiliImWakes(wakes) {
  const list = Array.isArray(wakes) ? wakes : []
  return list.filter((w) => w && isBiliImWake(w.eventId))
}

/**
 * 判上下文用量到没到阈值。
 *
 * ⚠️ 取数口径与 DSH 一致：`usedTokens / contextWindow`。
 *    但**数据来源不同**（这是两宿主的真差别，别照抄错了）：
 *      · DSH：`ctx.get('tokenMeter').contextPressure(session)`
 *      · Antigravity：钩子 payload 里**没有任何 token 字段**。
 *        只能读会话库 `~/.gemini/antigravity/conversations/<id>.db` 的
 *        `gen_metadata` 表，手解 protobuf 拿 `uncachedIn + cachedIn` 和窗口大小。
 *        （解析实现在 `lib/ctx-usage.mjs`，2026-11-22 实测跑通：真实会话算出 28.2%）
 *
 * ⚠️ 两个数任何一个拿不到 ⇒ **不判**（不猜、不提醒）。这条与 DSH 逐字一致：
 *    宁可不提醒，也不能凭猜报一个假百分比去触发换会话。
 *
 * @param {{usedTokens?: number, contextWindow?: number}|null} usage
 * @param {number} thresholdPercent 阈值百分比
 * @returns {{ known: boolean, reached: boolean, percent: number|null }}
 */
export function judgeThreshold(usage, thresholdPercent) {
  const pct = Number(thresholdPercent)
  const threshold = Number.isFinite(pct) && pct > 0 ? pct : BILI_AUTO_DEFAULTS.thresholdPercent
  if (!usage) return { known: false, reached: false, percent: null }

  const used = Number(usage.usedTokens)
  const win = Number(usage.contextWindow)
  // ⚠️ 窗口 <= 0 也算拿不到：除零会得 Infinity，那会被当成"早超了"⇒ 立刻换会话
  if (!Number.isFinite(used) || used < 0 || !Number.isFinite(win) || win <= 0) {
    return { known: false, reached: false, percent: null }
  }
  const percent = +((used / win) * 100).toFixed(2)
  return { known: true, reached: percent >= threshold, percent }
}

/**
 * 这一份交接要不要打标签（README §3）。
 *
 * 规则：当前工作区的**连续自动交接**计数为 0 ⇒ 这次是"第 1 次"，不打；
 *      >= 1（即之前已经连过）⇒ 从第 2 次起，打。
 *
 * @param {{done: number}} state
 * @returns {string} 标签文字，或空串（不打）
 */
export function handoverLabelFor(state) {
  const done = Number((state && state.done) || 0) || 0
  return done >= 1 ? BILI_AUTO_DEFAULTS.label : ''
}

/**
 * 到阈值时注入旧会话的那句话。
 *
 * ⚠️ 与 DSH 那份**逐字一致** —— 三家说过的话必须同一句，否则用户看到的提示不同，
 *    排查时还得先分辨"这句是哪家说的"。
 *
 * ⚠️ 内容照 README §1 的原意：先把手头这条私信处理完，**本轮结束时**才写交接换会话。
 *    不能写成"立刻换"—— 会让人把没回完的私信丢了。
 *
 * ⚠️⚠️ **顺序要写死成"写交接 → 换会话，且换会话必须是这一轮最后一个动作"**
 *    （用户 2026-11-22 明确要求：「调用工具一定要在触发了写交接的那一轮的最后一步」）。
 *    为什么：换会话一执行，当前会话就交棒了（开场已排队投给新会话），
 *    旧会话再做什么都落空，还可能跟新会话抢同一个办公室绑定 —— 而外面看着一切正常。
 *
 * @param {{labeled: boolean, switch?: boolean}} opts
 * @returns {string}
 */
export function biliAutoReminderText(opts = {}) {
  // 称呼走 {user} 占位（见 shared/address.mjs）；同一进程内读到的值稳定，句子仍是固定串
  const base = addressTemplate('【自动交接｜不是{user}发的】上下文快满了：先把这条 B 站私信处理完并回复。')
  const spec = '用 memory_write(domain="handover", workspace="<绝对路径>") 写精炼交接（只写当前进度、未完待办、关键路径/编号与下一步入口，不塞原始长日志）'
  if (opts.switch === false) {
    return `${base}本轮结束时${spec}。（本轮**不换会话**，写完交接继续用当前会话。）`
  }
  if (!opts.labeled) {
    return `${base}本轮结束时${spec}；**写完交接并顺手补竞争档后，这一轮的最后一个动作**是调用 console_switch_session 换会话 —— 换完这一轮就结束，后面不要再做别的事。`
  }
  return `${base}本轮结束时${spec}，标题带上「${BILI_AUTO_DEFAULTS.label}」；**写完交接并顺手补竞争档后，这一轮的最后一个动作**是调用 console_switch_session 换会话 —— 换完这一轮就结束，后面不要再做别的事。`
}

/**
 * 判一次工具调用是不是「往记忆库里写交接」。
 *
 * ⚠️ 与 DSH 侧 `host/plugin/lib/reminder.js` 的 `classifyMemoryTool` **同一个判据**，
 *    但这里只关心"是不是交接"，不关心"是不是记了别的"（本宿主没接收尾提醒那条）。
 *
 * ⚠️ 写交接按**严**判：必须显式 domain=handover。
 *    不带 domain 时后端会自己归类（流水词命中 ≥2 算 handover），
 *    插件从参数里看不出来后端的判断 ⇒ 那一路**不认**。
 *    认错的后果是把"手动记了句别的"当成"写了交接"，于是计数 +1、标签打错。
 *
 * @param {string} name 工具名（可能是 `mcp__unified-console-v4__memory_write` 这种带前缀的）
 * @param {unknown} args 已解析的参数
 * @returns {boolean}
 */
export function isHandoverWrite(name, args) {
  let raw = String(name || '')
  if (!raw) return false
  let obj = args
  if (typeof obj === 'string') {
    try { obj = JSON.parse(obj) } catch { obj = null }
  }
  // Antigravity 懒加载 MCP 工具走 call_mcp_tool({ ServerName, ToolName, Arguments }) 包装
  if (raw === 'call_mcp_tool' && obj && typeof obj === 'object') {
    raw = String(obj.ToolName || obj.toolName || '')
    let inner = obj.Arguments ?? obj.arguments ?? null
    if (typeof inner === 'string') {
      try { inner = JSON.parse(inner) } catch { inner = null }
    }
    obj = inner && typeof inner === 'object' ? inner : {}
  }
  if (!raw) return false
  // 末段：`mcp__server__memory_write` ⇒ `memory_write`
  const tail = raw.includes('__') ? raw.slice(raw.lastIndexOf('__') + 2) : raw
  if (tail !== 'memory_write') return false
  const dom = obj && typeof obj === 'object' ? String(obj.domain || '').trim().toLowerCase() : ''
  return dom === 'handover'
}

/**
 * 换会话之后投给新会话的开场文本。
 *
 * ⚠️ **一个字都不能改**（README §2.3）。这里不带任何路径、编号、时间 ——
 *    带了就是插件在替 Agent 决定读哪份。
 */
export const BILI_AUTO_OPEN_PROMPT = '看交接（自动）'

/**
 * 连续计数的状态迁移。两种事件，各自一行，方便逐条验。
 *
 * @param {{done: number, workspace?: string}} state 当前状态
 * @param {{type: 'auto-done'|'manual-handover', workspace?: string}} evt
 * @returns {{done: number, workspace: string}}
 */
export function advanceChain(state, evt) {
  const cur = {
    done: Number(state && state.done) || 0,
    workspace: String((state && state.workspace) || ''),
  }
  const type = String((evt && evt.type) || '')
  const ws = String((evt && evt.workspace) || '')

  if (type === 'manual-handover') {
    // 手动写交接就是断点（README §3 最后一行）
    return { done: 0, workspace: cur.workspace || ws }
  }
  if (type === 'auto-done') {
    // 工作区都给了且不一致 ⇒ 先归零再算这一次
    // （README：「以各 Agent 在当前工作区的连续自动交接为范围」）
    const base = (ws && cur.workspace && ws !== cur.workspace) ? 0 : cur.done
    return { done: base + 1, workspace: ws || cur.workspace }
  }
  return cur
}
