// 回升窗口：做梦把静态层条目「捞回近期工作」的那一层状态（架构 §5「回升」）。
//
// ⚠️ 为什么要有这张表（2026-11-19 补，B2）：
//    架构 §5 要求做梦「值得回来的静态条目进入动态召回窗口，继续保留静态事件身份和原文」。
//    而在补这张表之前，代码里 grep `revive|回升|召回窗口` **0 命中** ——
//    做梦任务走完，`items` 一个字节没变，界面还显示「已完成」。
//
// ⚠️ 为什么是「窗口」而不是「改 tier / 搬回竞争档」：
//    架构原文：「窗口到期回归静态排序，条目不进入竞争档缓冲区」。
//    ⇒ 回升**不是搬家**，是给召回打一段时间的标记：
//      · 条目仍然是静态层（tier 不动、event_kind 不动、inject_kind 不动）
//      · 只在**检索排序**上给一点加成
//      · 命中后照常积累实际使用（走的是正常 recordSightings，不是这里）
//      · 到期自然失效，不需要谁来清理（判据是 `until > now`，不是删行）
//    删除要人点头（数据删除是另一码事），所以这里**只写过期时间，不删行**。

const DAY = 86400_000

/** 默认回升窗口多久：架构说「期限在测试数据上调优」，先给 7 天 */
export const DEFAULT_REVIVE_DAYS = 7

/** 召回加成系数：乘在分数上（1.2 ＝ 同样的相似度下，回升条目排前面约 20% 的位次） */
export const REVIVE_BOOST = 1.2

const SCHEMA = `
CREATE TABLE IF NOT EXISTS revive_window (
  item_id     INTEGER PRIMARY KEY,   -- 一条只留一个窗口：再捞一次就是刷新到期时间
  until       INTEGER NOT NULL,      -- 到这一刻失效（**不删行**，判据是 until > now）
  task_id     TEXT,                  -- 哪件做梦任务判的（可追溯）
  verdict     TEXT,                  -- revive / keep …（沿用做梦结果里那个判定词）
  reason      TEXT,                  -- 为什么值得捞回来（人写的，别丢）
  reviewer    TEXT,                  -- 实际复核者（架构要求记录）
  created_at  INTEGER NOT NULL,
  refreshed_at INTEGER              -- 上次刷新时间（同一条被反复判 revive 时看得出来）
);
CREATE INDEX IF NOT EXISTS idx_revive_until ON revive_window(until);
`

export function ensureRevive(db) {
  db.exec(SCHEMA)
}

/**
 * 给一条开／续一个回升窗口。
 * ⚠️ 用 UPSERT：同一条被两次做梦都判「值得回来」时不叠加成两条，
 *    只把 `until` 往后推、记一笔 `refreshed_at`。叠加没有意义（加成是固定倍数）。
 */
export function setRevive(db, { itemId, days = DEFAULT_REVIVE_DAYS, taskId = null, verdict = 'revive', reason = '', reviewer = null, now = Date.now() } = {}) {
  ensureRevive(db)
  const id = Number(itemId)
  if (!Number.isFinite(id) || id <= 0) throw new Error(`回升窗口要有条目 id：${JSON.stringify(itemId)}`)
  const d = Number(days) > 0 ? Number(days) : DEFAULT_REVIVE_DAYS
  const until = now + d * DAY
  db.prepare(`
    INSERT INTO revive_window (item_id, until, task_id, verdict, reason, reviewer, created_at, refreshed_at)
    VALUES (?,?,?,?,?,?,?,NULL)
    ON CONFLICT(item_id) DO UPDATE SET
      until = excluded.until,
      task_id = COALESCE(excluded.task_id, revive_window.task_id),
      verdict = excluded.verdict,
      reason = CASE WHEN excluded.reason <> '' THEN excluded.reason ELSE revive_window.reason END,
      reviewer = COALESCE(excluded.reviewer, revive_window.reviewer),
      refreshed_at = ?
  `).run(id, until, taskId ? String(taskId) : null, String(verdict || 'revive'),
    String(reason || '').slice(0, 500), reviewer ? String(reviewer) : null, now, now)
  invalidateRevive()
  return { itemId: id, until, days: d }
}

/** 撤掉一条的窗口（人说不该捞回来时用；**不是删除记录**，是把 until 拨到过去） */
export function clearRevive(db, { itemId, now = Date.now() } = {}) {
  ensureRevive(db)
  const r = db.prepare('UPDATE revive_window SET until = ? WHERE item_id = ?').run(now, Number(itemId))
  invalidateRevive()
  return { ok: Number(r.changes || 0) === 1 }
}

/**
 * 现在还有效的回升条目集合。
 *
 * ⚠️ 召回层每轮都要这份名单，所以做成一次查询直接返回 Set —— 别在召回路里逐条判。
 * ⚠️ 已归档的**不算**（归档就是"别再用它"，跟"值得捞回来"直接冲突，归档优先）。
 *
 * ⚠️ 缓存 10 秒：查一次是一次 JOIN，而检索引擎每次召回都问一遍。
 *    窗口本身按天算，10 秒的延迟在语义上无感；写入时 `invalidateRevive()` 立刻作废，
 *    所以"刚 apply 完的当场搜索"也能看到 —— 不靠 TTL 兜。
 */
let _cache = null
const CACHE_MS = 10_000

export function invalidateRevive() { _cache = null }

export function activeReviveIds(db, { now = Date.now() } = {}) {
  ensureRevive(db)
  if (_cache && now - _cache.at < CACHE_MS) return _cache.set
  try {
    const rows = db.prepare(`
      SELECT r.item_id AS id FROM revive_window r
      JOIN items i ON i.id = r.item_id
      WHERE r.until > ? AND i.status != 'archived'
    `).all(now)
    const set = new Set(rows.map((r) => Number(r.id)))
    _cache = { at: now, set }
    return set
  } catch {
    // ⚠️ 读不到就当没有（旧库没建表时不能把检索带崩 —— 回升是加成，不是主路）
    return new Set()
  }
}

/** 列窗口（界面／排障用）：默认只看还有效的 */
export function listRevive(db, { activeOnly = true, limit = 100, now = Date.now() } = {}) {
  ensureRevive(db)
  const where = activeOnly ? 'WHERE r.until > ?' : ''
  const args = activeOnly ? [now] : []
  const rows = db.prepare(`
    SELECT r.*, i.title, i.category, i.tier, i.status
    FROM revive_window r LEFT JOIN items i ON i.id = r.item_id
    ${where}
    ORDER BY r.until DESC LIMIT ?
  `).all(...args, Math.min(Number(limit) || 100, 500))
  return rows.map((r) => ({
    itemId: Number(r.item_id),
    until: Number(r.until),
    daysLeft: Math.round((Number(r.until) - now) / DAY * 10) / 10,
    taskId: r.task_id || null,
    verdict: r.verdict || null,
    reason: r.reason || '',
    reviewer: r.reviewer || null,
    title: r.title || '',
    category: r.category || '',
    tier: r.tier || null,
    status: r.status || null,
    createdAt: Number(r.created_at),
    refreshedAt: r.refreshed_at == null ? null : Number(r.refreshed_at),
  }))
}

export default { ensureRevive, setRevive, clearRevive, activeReviveIds, listRevive, DEFAULT_REVIVE_DAYS, REVIVE_BOOST }
