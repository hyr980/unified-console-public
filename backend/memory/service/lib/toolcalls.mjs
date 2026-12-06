// 工具调用留痕（功能清单第 15 条，2026-11-01 加）
//
// 为什么要有它：我调了什么工具、成没成、多久 —— 这些事现在只活在当时那一轮的
// 上下文里，会话一换就没了。留痕之后才能回答「这个工具最近老是失败」「哪类操作最费时间」，
// 也是第 16 条「同工具 7 天内失败 ≥3 次 ⇒ 候选经验」的地基。
//
// ⚠️ 边界：这里只**记录事实**，不做判断、不产生经验。经验要 Lead 审（用户定）。


/** 本地时间字符串（⚠️ 别用 toISOString —— 那是 UTC，界面上会差 8 小时） */
function localTime(ts) {
  const d = new Date(Number(ts))
  const p = (n) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`
}

/** 建表（幂等） */
export function ensureToolCallTables(db) {
  db.exec(`
    CREATE TABLE IF NOT EXISTS tool_calls (
      id          INTEGER PRIMARY KEY AUTOINCREMENT,
      ts          INTEGER NOT NULL,
      tool        TEXT    NOT NULL,
      ok          INTEGER NOT NULL,
      error_code  TEXT,
      args_head   TEXT,
      result_head TEXT,
      duration_ms INTEGER,
      session     TEXT,
      agent       TEXT
    );
    CREATE INDEX IF NOT EXISTS idx_tool_calls_ts   ON tool_calls(ts);
    CREATE INDEX IF NOT EXISTS idx_tool_calls_tool ON tool_calls(tool, ts);
  `)
}

/**
 * 只接受字符串 id（2026-11-02 加）：对象一律当没传，字符串截 128 字。
 * 为什么：传会话对象进来会让请求体膨胀到后端 512KB 上限，整条留痕被丢弃。
 */
function idText(v) {
  if (typeof v !== 'string') return null
  const t = v.trim()
  if (!t) return null
  return t.length > 128 ? t.slice(0, 128) + '…' : t
}

const clip200 = (s) => {
  if (s === undefined || s === null) return null
  const t = typeof s === 'string' ? s : JSON.stringify(s)
  if (t === undefined) return null
  return t.length > 200 ? t.slice(0, 200) + '…' : t
}

/** 记一笔 */
export function recordToolCall(db, opts = {}) {
  ensureToolCallTables(db)
  const tool = String(opts.tool || '').trim()
  if (!tool) throw new Error('tool 必填')
  const ok = opts.ok === true ? 1 : 0
  const info = {
    ts: Number(opts.ts) || Date.now(),
    tool,
    ok,
    error_code: opts.errorCode ? String(opts.errorCode) : null,
    args_head: clip200(opts.argsHead),
    result_head: clip200(opts.resultHead),
    duration_ms: Number.isFinite(Number(opts.durationMs)) ? Math.round(Number(opts.durationMs)) : null,
    // ⚠️ 2026-11-02 血案：以前写 `String(opts.session)` —— 传对象进来会得到字符串
    //    "[object Object]"（05:03 那批记录就是这么脏的），而传整个会话对象进来更惨：
    //    JSON.stringify 后请求体破 512KB，后端 readBody 直接拒，插件侧还被 .catch 吞掉。
    //    ⇒ 这里只接受**字符串 id**：对象一律当没传；再截 128 字兜底。
    session: idText(opts.session),
    agent: idText(opts.agent),
  }
  db.prepare(`
    INSERT INTO tool_calls (ts, tool, ok, error_code, args_head, result_head, duration_ms, session, agent)
    VALUES (?,?,?,?,?,?,?,?,?)
  `).run(info.ts, info.tool, info.ok, info.error_code, info.args_head, info.result_head, info.duration_ms, info.session, info.agent)
  return { ok: true, id: Number(db.prepare('SELECT last_insert_rowid() AS id').get().id) }
}

/** 查：按工具／成败／时间过滤 */
export function listToolCalls(db, { limit = 50, tool = null, ok = null, days = null } = {}) {
  ensureToolCallTables(db)
  const where = []
  const args = []
  if (tool) { where.push('tool = ?'); args.push(String(tool)) }
  if (ok === true || ok === false) { where.push('ok = ?'); args.push(ok ? 1 : 0) }
  if (days != null && Number.isFinite(Number(days))) {
    where.push('ts >= ?')
    args.push(Date.now() - Number(days) * 86400000)
  }
  const sql = `SELECT * FROM tool_calls ${where.length ? 'WHERE ' + where.join(' AND ') : ''} ORDER BY ts DESC LIMIT ?`
  const rows = db.prepare(sql).all(...args, Math.min(Number(limit) || 50, 500))
  return rows.map((r) => ({
    id: r.id,
    time: localTime(r.ts),
    ts: r.ts,
    tool: r.tool,
    ok: r.ok === 1,
    errorCode: r.error_code,
    argsHead: r.args_head,
    resultHead: r.result_head,
    durationMs: r.duration_ms,
    session: r.session,
  }))
}

/** 按工具汇总：调了几次、失败几次、中位耗时 */
export function toolCallStats(db, { days = 7 } = {}) {
  ensureToolCallTables(db)
  const since = Date.now() - Number(days) * 86400000
  const rows = db.prepare(`
    SELECT tool,
           COUNT(*) AS calls,
           SUM(CASE WHEN ok = 0 THEN 1 ELSE 0 END) AS fails,
           AVG(duration_ms) AS avgMs,
           MAX(ts) AS lastTs
    FROM tool_calls WHERE ts >= ?
    GROUP BY tool ORDER BY calls DESC
  `).all(since)
  return {
    days: Number(days),
    tools: rows.map((r) => ({
      tool: r.tool,
      calls: r.calls,
      fails: r.fails,
      failRate: r.calls ? +(r.fails / r.calls).toFixed(3) : 0,
      avgMs: r.avgMs == null ? null : Math.round(r.avgMs),
      lastAt: r.lastTs ? localTime(r.lastTs) : null,
    })),
    total: rows.reduce((n, r) => n + r.calls, 0),
    totalFails: rows.reduce((n, r) => n + r.fails, 0),
  }
}

/** 清掉老记录（防表无限膨胀）；返回删了多少 */
export function pruneToolCalls(db, { keepDays = 30 } = {}) {
  ensureToolCallTables(db)
  const cut = Date.now() - Number(keepDays) * 86400000
  const n = db.prepare('DELETE FROM tool_calls WHERE ts < ?').run(cut).changes
  return { deleted: Number(n), keepDays: Number(keepDays) }
}
