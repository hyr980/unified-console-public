// 做梦的「待人工」账：rewrite / merge / archive 被判了但还没人处理时，把这条挂起来。
//
// ⚠️ 为什么要有这张表（2026-11-19 实测抓到的死循环）：
//    `applyDreamResult` 对 rewrite/merge/archive 一律回 `deferred`（这是对的 ——
//    改正文、做合并、归档都该人点头，apply 不许替人决定）。
//    但**没人记下"这条还等着人处理"** ⇒ 下一轮做梦照样把它抽进候选、照样判同一个结论。
//
//    实测（2026-11-19，8 件做梦任务）：#19 被判 3 次、#519 判 3 次、
//    #257/#1935/#227/#20/#503 各判 2 次 —— 判定重复、结论一字不变，
//    纯粹是把复核额度耗在同一批"等人动手"的条目上。
//
// ⚠️ 这张表**不替人做决定**：它只把"已经判过了、等人处理"这件事记下来，
//    让抽样避开它们。正文一个字都不改、状态一个字都不动。
//
// ⚠️ 什么时候自动消账：
//    · **条目版本变了** ⇒ 有人真去改了（/edit 会 version+1）⇒ 这条不再"等着"，
//      从待办里清掉，允许下一轮重新复核（复核的是新内容，不是旧结论）。
//    · **条目归档/作废了** ⇒ 也不必再等。
//    · 每轮 apply 时把已不在办的本清一遍，所以它不会无限膨胀。

const SCHEMA = `
CREATE TABLE IF NOT EXISTS dream_pending (
  item_id     INTEGER PRIMARY KEY,   -- 一条只留一条待办：再判一次就是刷新它
  verdict     TEXT NOT NULL,         -- rewrite / merge / archive
  task_id     TEXT,                  -- 哪件做梦任务判的（可追溯）
  version_at  INTEGER,               -- 判它时的版本号：版本变了＝有人改过，待办自动失效
  reason      TEXT,                  -- 为什么判成这样（人处理时要看）
  reviewer    TEXT,
  created_at  INTEGER NOT NULL,
  refreshed_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_dream_pending_verdict ON dream_pending(verdict);
`

export function ensureDreamPending(db) {
  db.exec(SCHEMA)
}

/** 记一条「等着人处理」。同一条重复判只刷新，不叠行。 */
export function markPending(db, { itemId, verdict, taskId, versionAt, reason, reviewer, now = Date.now() }) {
  ensureDreamPending(db)
  const cur = db.prepare('SELECT version_at, created_at FROM dream_pending WHERE item_id = ?').get(Number(itemId))
  db.prepare(`
    INSERT INTO dream_pending (item_id, verdict, task_id, version_at, reason, reviewer, created_at, refreshed_at)
    VALUES (?,?,?,?,?,?,?,?)
    ON CONFLICT(item_id) DO UPDATE SET
      verdict = excluded.verdict,
      task_id = excluded.task_id,
      version_at = excluded.version_at,
      reason = excluded.reason,
      reviewer = excluded.reviewer,
      refreshed_at = excluded.refreshed_at
  `).run(
    Number(itemId), String(verdict), taskId ? String(taskId) : null,
    versionAt == null ? null : Number(versionAt),
    reason ? String(reason).slice(0, 500) : null,
    reviewer ? String(reviewer) : null,
    cur ? Number(cur.created_at) : now, now,
  )
}

/** 处理完了 / 不再需要等：清掉一条。 */
export function clearPending(db, itemId) {
  ensureDreamPending(db)
  return Number(db.prepare('DELETE FROM dream_pending WHERE item_id = ?').run(Number(itemId)).changes || 0)
}

/**
 * 把「已经不用再等」的清掉，返回清了几条。
 *
 * 两种自动失效（见文件头）：
 *   ① 条目版本变了 ⇒ 有人真改过
 *   ② 条目已归档／作废 ⇒ 不用等了
 * 另外：条目本身没了（真的被删）也清掉，否则会留一条指向空 id 的待办。
 */
export function sweepPending(db) {
  ensureDreamPending(db)
  const rows = db.prepare(`
    SELECT p.item_id, p.version_at, i.version, i.status
    FROM dream_pending p LEFT JOIN items i ON i.id = p.item_id
  `).all()
  let cleared = 0
  const del = db.prepare('DELETE FROM dream_pending WHERE item_id = ?')
  for (const r of rows) {
    const gone = r.version == null                   // items 里没有这条了
    const dormant = r.status === 'archived' || r.status === 'superseded'
    const edited = r.version_at != null && r.version != null && Number(r.version) !== Number(r.version_at)
    if (gone || dormant || edited) cleared += Number(del.run(r.item_id).changes || 0)
  }
  return cleared
}

/** 还在等人处理的条目 id 集合（抽样时排除用）。 */
export function pendingIds(db) {
  try {
    ensureDreamPending(db)
    return new Set(db.prepare('SELECT item_id FROM dream_pending').all().map((r) => Number(r.item_id)))
  } catch { return new Set() }   // 表还没建 / 库只读：当成没有待办，别挡住抽样
}

/** 待办清单（给人看：哪些条目判了还没处理） */
export function listPending(db, { limit = 100 } = {}) {
  ensureDreamPending(db)
  return db.prepare(`
    SELECT p.*, i.title, i.category, i.status AS itemStatus, i.version AS currentVersion
    FROM dream_pending p LEFT JOIN items i ON i.id = p.item_id
    ORDER BY p.refreshed_at DESC LIMIT ?
  `).all(Math.min(Number(limit) || 100, 500))
}

export default { ensureDreamPending, markPending, clearPending, sweepPending, pendingIds, listPending }
