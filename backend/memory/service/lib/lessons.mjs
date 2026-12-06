// 工具经验候选（功能清单第 16 条，2026-11-01 加）
//
// 规矩（设计文档 8.3）：**同一个工具 7 天内失败 ≥3 次 ⇒ 产出候选经验，须 Lead 审**。
//
// ⚠️ 这一层只做三件事：找模式、摆证据、标成「候选」。
//    **绝不自动写进记忆** —— 记不记、怎么写，要审过（用户 2026-11-01：本条的「须 Lead 审」）。
// ⚠️ 它是留痕的下游：没有 tool_calls 就没有候选。留痕不记参数/错误码，这里就分析不出东西。

/** 建表（幂等） */
export function ensureLessonTables(db) {
  db.exec(`
    CREATE TABLE IF NOT EXISTS tool_lessons (
      id          INTEGER PRIMARY KEY AUTOINCREMENT,
      tool        TEXT    NOT NULL,
      kind        TEXT    NOT NULL,
      window_days INTEGER NOT NULL,
      fails       INTEGER NOT NULL,
      calls       INTEGER NOT NULL,
      evidence    TEXT,
      status      TEXT    NOT NULL DEFAULT 'candidate',
      created_at  INTEGER NOT NULL,
      reviewed_at INTEGER,
      note        TEXT,
      item_id     INTEGER,
      UNIQUE(tool, kind, window_days)
    );
    CREATE INDEX IF NOT EXISTS idx_lessons_status ON tool_lessons(status, created_at);
  `)
}

/**
 * 扫一遍留痕，把「同工具 N 天内失败 ≥minFails 次」标成候选。
 * 幂等：同一 (tool, kind, window) 只留一条，重复跑只更新证据与计数。
 */
export function analyzeLessons(db, { days = 7, minFails = 3 } = {}) {
  ensureLessonTables(db)
  const since = Date.now() - Number(days) * 86400000
  const rows = db.prepare(`
    SELECT tool,
           COUNT(*) AS calls,
           SUM(CASE WHEN ok = 0 THEN 1 ELSE 0 END) AS fails
    FROM tool_calls WHERE ts >= ?
    GROUP BY tool
    HAVING fails >= ?
    ORDER BY fails DESC
  `).all(since, Number(minFails))

  const out = []
  const up = db.prepare(`
    INSERT INTO tool_lessons (tool, kind, window_days, fails, calls, evidence, status, created_at)
    VALUES (?,?,?,?,?,?,'candidate',?)
    ON CONFLICT(tool, kind, window_days) DO UPDATE SET
      fails = excluded.fails,
      calls = excluded.calls,
      evidence = excluded.evidence
  `)

  for (const r of rows) {
    // 证据：错误码分布 + 最近几条失败的参数头（给人看的，别整段塞）
    const codes = db.prepare(`
      SELECT COALESCE(error_code,'(无错误码)') AS code, COUNT(*) AS n
      FROM tool_calls WHERE ts >= ? AND tool = ? AND ok = 0
      GROUP BY code ORDER BY n DESC
    `).all(since, r.tool)
    const recent = db.prepare(`
      SELECT ts, error_code, args_head FROM tool_calls
      WHERE ts >= ? AND tool = ? AND ok = 0 ORDER BY ts DESC LIMIT 3
    `).all(since, r.tool)
    const evidence = {
      codes,
      recentFails: recent.map((x) => ({ at: x.ts, code: x.error_code, args: x.args_head })),
    }
    up.run(r.tool, 'repeat_fail', Number(days), r.fails, r.calls, JSON.stringify(evidence), Date.now())
    out.push({ tool: r.tool, fails: r.fails, calls: r.calls, codes })
  }
  return { windowDays: Number(days), minFails: Number(minFails), candidates: out.length, found: out }
}

/** 列候选／已审的 */
export function listLessons(db, { status = 'candidate', limit = 50 } = {}) {
  ensureLessonTables(db)
  const rows = status
    ? db.prepare('SELECT * FROM tool_lessons WHERE status = ? ORDER BY created_at DESC LIMIT ?').all(status, Math.min(Number(limit) || 50, 200))
    : db.prepare('SELECT * FROM tool_lessons ORDER BY created_at DESC LIMIT ?').all(Math.min(Number(limit) || 50, 200))
  return rows.map((r) => ({
    id: r.id,
    tool: r.tool,
    kind: r.kind,
    windowDays: r.window_days,
    fails: r.fails,
    calls: r.calls,
    failRate: r.calls ? +(r.fails / r.calls).toFixed(3) : 0,
    status: r.status,
    createdAt: r.created_at,
    reviewedAt: r.reviewed_at,
    note: r.note,
    itemId: r.item_id,
    evidence: (() => { try { return JSON.parse(r.evidence || '{}') } catch { return {} } })(),
  }))
}

/**
 * 审：accepted / rejected。
 * ⚠️ accepted **不自动写记忆** —— 只把状态标成 accepted，
 *    真正写进记忆由 Lead 显式调用 remember（这样每一句都经过人手）。
 */
export function reviewLesson(db, { id, status, note = null } = {}) {
  ensureLessonTables(db)
  if (!['accepted', 'rejected'].includes(status)) throw new Error('status 只能是 accepted / rejected')
  const cur = db.prepare('SELECT * FROM tool_lessons WHERE id = ?').get(Number(id))
  if (!cur) throw new Error('没有这条候选（id ' + id + '）')
  db.prepare('UPDATE tool_lessons SET status = ?, reviewed_at = ?, note = COALESCE(?, note) WHERE id = ?')
    .run(status, Date.now(), note, Number(id))
  return { ok: true, id: Number(id), status }
}

/** 候选被写成记忆条目后，把 item_id 回填，方便以后从记忆反查来源 */
export function linkLessonItem(db, { id, itemId }) {
  ensureLessonTables(db)
  db.prepare('UPDATE tool_lessons SET item_id = ? WHERE id = ?').run(Number(itemId), Number(id))
  return { ok: true, id: Number(id), itemId: Number(itemId) }
}
