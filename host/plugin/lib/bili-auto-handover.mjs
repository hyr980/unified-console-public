// B 站私信自动交接 —— 判据层（2026-11-22）
//
// 依据：`docs/B站私信自动交接/README.md`（用户确认的实现与验收要求）。
//
// ⚠️ 本文件**只放判据**（纯函数、不碰 ctx、不碰网络），接线在 `index.js`。
//    理由与 `reminder.js` 同一条：纯函数才能被验收脚本直接喂假数据，
//    否则只能靠"起个假宿主、等真链路"，那种测试一出错就分不清是判据错了还是接线错了。
//
// 这份要回答四个问题：
//   ① 这条唤醒是不是 B 站私信来的（只有它才检查阈值）
//   ② 上下文用量到没到阈值
//   ③ 这次自动交接的交接要不要打标签
//   ④ 到阈值时该往旧会话里注入哪句话

// 称呼正本：与办公室后端读同一个 address.json（见 shared/address.mjs）
import { addressTemplate } from '../../../shared/address.mjs'

/** 默认值（都能在插件配置里改） */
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
 * 判上下文用量到没到阈值。
 *
 * ⚠️ 取数顺序照 `dsh-client-ui-conversation/context-occupancy.ts`：
 *    `projectedTokens ?? pressureTokens`。前者是"下一个请求会花多少"（含估算），
 *    后者是"上次 provider 真实报的"。两个都没有 ⇒ **不判**（不猜、不提醒）。
 *
 * @param {{pressureTokens?: number, projectedTokens?: number, contextWindow?: number}} pressure
 * @param {number} thresholdPercent 阈值百分比
 * @returns {{ known: boolean, reached: boolean, percent: number|null, usedTokens?: number, contextWindow?: number }}
 */
export function judgeThreshold(pressure, thresholdPercent) {
  const p = pressure || {}
  const used = p.projectedTokens ?? p.pressureTokens
  const win = p.contextWindow
  if (!Number.isFinite(used) || !Number.isFinite(win) || win <= 0 || used < 0) {
    return { known: false, reached: false, percent: null }
  }
  const percent = Math.min(100, Math.round((used / win) * 100))
  const t = Number(thresholdPercent)
  const limit = Number.isFinite(t) ? t : BILI_AUTO_DEFAULTS.thresholdPercent
  return { known: true, reached: percent >= limit, percent, usedTokens: used, contextWindow: win }
}

/**
 * 这次自动交接的交接，标题要不要带标签。
 *
 * README §3 的表（连续次数以"各 Agent 在当前工作区的连续自动交接"为范围）：
 *   · 第 1 次 ⇒ 不打（第一份可能同时记着正事和 B 站聊天）
 *   · 第 2 次起 ⇒ 打
 *   · 用户手动要求写交接 ⇒ 不打，并**打断连续计数**，之后的首次自动交接重新从第 1 次算
 *
 * ⚠️ 入参是**已完成过的次数**（不含这一次）：`done === 0` 就是本次是第 1 次。
 *    第一次不打这条最容易写错 —— 写成 `done >= 1` 就变成"从第一次就打了"。
 *
 * @param {{done: number}} state
 * @returns {string} 要打的标签，空串＝不打
 */
export function handoverLabelFor(state) {
  const done = Number(state && state.done)
  if (!Number.isFinite(done) || done < 1) return ''
  return BILI_AUTO_DEFAULTS.label
}

/**
 * 到阈值时注入旧会话的那句话。
 *
 * ⚠️ 与 `reminderText` 同一条规矩：入参只有**代号**，句子固定，
 *    不许把百分比、剩余轮数这类会变的数字拼进去（那会让同一句话每次都不一样）。
 *
 * ⚠️ 内容照 README §1 的原意：先把手头这条私信处理完，**本轮结束时**才写交接换会话。
 *    不能写成"立刻换"—— 那会让人把没回完的私信丢了。
 *
 * ⚠️⚠️ **顺序要写死成"写交接 → 换会话，且换会话必须是这一轮最后一个动作"**
 *    （用户 2026-11-22 明确要求：「调用工具一定要在触发了写交接的那一轮的最后一步」）。
 *
 *    为什么必须点名"最后一步"，而不只是"写完之后"：
 *      · 换会话一执行，**当前会话就交棒了** —— `sessionController.prompt()` 已经把
 *        「看交接（自动）」排队投给新会话，新会话立刻开始读交接、绑办公室。
 *      · 如果这一轮里换完之后还有别的事要做（再回一句、再查一遍、再补一份记录），
 *        那些动作要么落在**已经交棒的空壳**上、要么和新会话抢同一个办公室绑定。
 *        实测过的后果：旧会话上挂的自动交接提醒已经被清掉，计数也记上了，
 *        可实际什么都没干完 —— 而且从外面看一切正常。
 *    ⇒ 所以文案里有两处硬话：**同一轮**（不许拖到下一轮）、**最后一个动作**（后面别再干别的）。
 *
 * ⚠️ **两种文案是两个固定句子，不是一个句子加参数**（2026-11-22 自查补）：
 *    `switch: false` 是"最小可验版"——只提醒、不开会话。
 *    这时**绝不能**还叫人去调 `console_switch_session`：
 *    那个工具照常可用，真调了就会换会话，等于开关没关住。
 *
 * @param {{labeled: boolean, switch?: boolean}} opts
 *   labeled＝这一份交接要不要带标签；switch＝要不要真换会话（默认 true）
 * @returns {string}
 */
export function biliAutoReminderText(opts = {}) {
  // 称呼走 {user} 占位（见 shared/address.mjs）；同一进程内读到的值稳定，句子仍是固定串
  const base = addressTemplate('【自动交接｜不是{user}发的】上下文快满了：先把这条 B 站私信处理完并回复。')
  const spec = '用 memory_write(domain="handover", workspace="<绝对路径>") 写精炼交接（只写当前进度、未完待办、关键路径/编号与下一步入口，不塞原始长日志）'
  if (opts.switch === false) {
    // 只提醒不换。说清"这次不换"，否则 Agent 会自己找工具去换
    return `${base}本轮结束时${spec}。（本轮**不换会话**，写完交接继续用当前会话。）`
  }
  if (!opts.labeled) {
    return `${base}本轮结束时${spec}；**写完交接并顺手补竞争档后，这一轮的最后一个动作**是调用 console_switch_session 换会话 —— 换完这一轮就结束，后面不要再做别的事。`
  }
  return `${base}本轮结束时${spec}，标题带上「${BILI_AUTO_DEFAULTS.label}」；**写完交接并顺手补竞争档后，这一轮的最后一个动作**是调用 console_switch_session 换会话 —— 换完这一轮就结束，后面不要再做别的事。`
}

/**
 * 换会话之后投给新会话的开场文本。
 *
 * ⚠️ **一个字都不能改**（README §2.3：「自动开场由插件发送固定文本「看交接（自动）」，
 *    这句正文保持原样，交接正文由 Agent 从记忆库读取」）。
 *    ⇒ 这里不带任何路径、编号、时间 —— 带了就是插件在替 Agent 决定读哪份。
 */
export const BILI_AUTO_OPEN_PROMPT = '看交接（自动）'

/**
 * 连续计数的状态迁移。两种事件，各自一行，方便逐条验。
 *
 * ⚠️ **没有 `workspace-changed` 这一档**（2026-11-22 自查删）：原来写过一档"换工作区就把计数清零"，
 *    但没有任何调用方 —— 而且它本来也不需要：
 *    `auto-done` 分支内部已经判了"这次的工作区和上次不一样就先归零"，等价行为已经在了。
 *    留着它只是多一条没人走的路（死代码），删掉之后判据只剩一处。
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
