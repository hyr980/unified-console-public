// 注入版本号与「该不该重注」的判定（2026-11-01 加，2026-11-18 按身份重算）
//
// 为什么需要：注入是「会话开头一次、之后冻结」，但有两种情况必须重注——
//   ① 记忆内容变了（人设卡改了、agent/user 桶多了东西）
//   ② 上下文被压缩过（早期那段注入已经被挤掉）
//
// ⚠️ 设计铁律（用户 2026-11-01 定）：
//   · 判断只在后端做，插件只负责带 `since` 和 `ctxTokens` 上来
//   · 版本号**只哈希内容**，绝不算热度、时间戳、检索次数 ——
//     否则每轮都"变了"，前缀缓存永远命中不了
//
// ⚠️⚠️ 2026-11-18 按身份重算（生产串注修复的第 3 条）：
//   原来只哈希主库的常驻项，于是有两种**都不报错**的错：
//     ① **该重注的不重注**：我改了自己私有永久层里的红线 ⇒ 主库没动 ⇒ 别人的 `since`
//        对得上 ⇒ 他继续用旧内容，而且永远发现不了。
//     ② **不该重注的乱重注**：我改一条 ⇒ 所有人的版本号一起变 ⇒ 别人的会话被无谓重注，
//        前缀缓存白废一次（每一轮全价重付）。
//   ⇒ 指纹只哈希「**这个身份实际读得到并会进导入的内容**」：
//      主库可见常驻项（按 `visibleToAgent` 过滤）＋ 他自己的私有桶 ＋ 他读得到的 user 条目。

import { createHash } from 'node:crypto'
import { visibleToAgent } from './protocol/inject.mjs'
import * as buckets from './buckets.mjs'
import { DEFAULT_AGENT } from './agents.mjs'

/**
 * 当前注入版本的指纹（按身份）。
 *
 * @param db 主库
 * @param {object} opts {agentId} 这次注入是谁 —— **必须给**。
 *        ⚠️ 给空就按 `unclaimed` 算，那是"没人带身份"的显式标记，不是"给所有人看"。
 *        这一条是刻意的：宁可版本号算在一个人头上，也不要回退出一个"默认信任"的身份。
 * @returns {string} 12 位十六进制
 */
export function injectVersion(db, { agentId = DEFAULT_AGENT } = {}) {
  const who = String(agentId || DEFAULT_AGENT)
  const h = createHash('sha1')

  // ── ① 主库：只看这个身份**看得见**的常驻项 ──
  //   ⚠️ 必须与 `selectInjections` 用同一个判据（`visibleToAgent`），
  //      两处各写一份过滤条件就是这个项目反复出现的腐烂点。
  const rows = db.prepare(`
    SELECT id, summary_head, body, importance, inject_kind, pinned, agent_key, COALESCE(author_id,'') AS author
    FROM items
    WHERE status = 'active' AND (pinned = 1 OR inject_kind = 'always')
    ORDER BY id
  `).all()
  for (const r of rows) {
    if (!visibleToAgent({ agentKey: r.agent_key, authorKey: r.author }, who)) continue
    h.update(`${r.id}|${r.importance}|${r.pinned}|${r.inject_kind}|`)
    h.update(String(r.summary_head || ''))
    h.update('|')
    h.update(String(r.body || ''))
    h.update('\n')
  }

  // ── ② 私有永久层（这个 agent 自己的红线／人设）──
  //   ⚠️ 这里读的是**渲染后的文本**而不是原始行：桶满时某些条目会被跳过，
  //      那部分不影响注入内容，不该让版本号变（否则"加了一条但装不下"会变成无谓重注）。
  //      反过来，一条被跳过 ⇒ 它也不在注入里 ⇒ 它改了确实不该重注。
  try {
    const own = buckets.renderInject('agent', { agentId: who })
    h.update(`agent|${own.chars}|${own.text}`)
  } catch { h.update('agent|<unreadable>') }

  // ── ③ 共享／可见的 user 条目（「关于用户」）──
  try {
    const usr = buckets.renderInject('user', { agentId: who })
    h.update(`user|${usr.chars}|${usr.text}`)
  } catch { h.update('user|<unreadable>') }

  return h.digest('hex').slice(0, 12)
}

/**
 * 三个重注条件（任一成立就重注）：
 *   ① 首次          —— since 为空
 *   ② 版本变了      —— since ≠ 当前版本
 *   ③ 上下文缩水了  —— ctxTokens 比 prevCtxTokens 小于 shrinkRatio
 *
 * ⚠️ 两个信号一起看才不会误伤新会话：版本对得上、上下文变小 ⇒ 一定压缩过；
 *    版本对不上 ⇒ 灵魂状态变了，直接重注。
 */
export function decide({ since = '', version = '', ctxTokens = 0, prevCtxTokens = 0, shrinkRatio = 0.8 } = {}) {
  if (!since) return { needInject: true, reason: 'first', version }
  if (since !== version) return { needInject: true, reason: 'version-changed', version }

  const cur = Number(ctxTokens) || 0
  const prev = Number(prevCtxTokens) || 0
  if (prev > 0 && cur > 0 && cur < prev * shrinkRatio) {
    return {
      needInject: true,
      reason: 'compressed',
      version,
      shrink: +(cur / prev).toFixed(3),
    }
  }
  return { needInject: false, reason: 'unchanged', version }
}

export default { injectVersion, decide }
