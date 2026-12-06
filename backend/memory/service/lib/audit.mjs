// 审计层 —— 谁在什么时候改了哪条、改动了哪些字段、正文前后哈希与长度
// ⚠️ 与 events 的分工：events 是**行为流水**（recall/save/read/export…，用于热度与统计）；
//    audit 是**变更审计**（before/after 的指纹，用于「这条怎么变成这样的」回溯）。
//    正文不整份存（库会爆）：只存 sha256 前 16 位＋长度；要回滚走 备份\记忆库3.0\ 的 VACUUM 快照。
import { createHash } from 'node:crypto'

const hash = (s) => (s == null || s === '' ? null : createHash('sha256').update(String(s), 'utf8').digest('hex').slice(0, 16))

/** 建表（幂等，启动时调一次） */
export function ensureAudit(db) {
  db.exec(`
    CREATE TABLE IF NOT EXISTS audit (
      id         INTEGER PRIMARY KEY AUTOINCREMENT,
      ts         INTEGER NOT NULL,
      actor      TEXT NOT NULL,            -- 谁改的：api / merge / xdedupe / manual ...
      item_id    INTEGER NOT NULL,
      action     TEXT NOT NULL,            -- create / update / status / append / replace / body
      fields     TEXT,                     -- JSON 数组：这次动了哪些字段
      before_hash TEXT, after_hash TEXT,   -- 正文指纹
      before_len  INTEGER, after_len  INTEGER,
      summary_before TEXT, summary_after TEXT,
      version    INTEGER,                  -- 改后的 items.version
      note       TEXT
    )
  `)
  db.exec('CREATE INDEX IF NOT EXISTS ix_audit_item ON audit(item_id, ts DESC)')
  db.exec('CREATE INDEX IF NOT EXISTS ix_audit_ts ON audit(ts DESC)')
}

/** 记一条变更（before/after 传整行或 {body,summary} 即可） */
export function auditWrite(db, {
  actor = 'api', itemId, action, fields = [], before = null, after = null, version = null, note = null,
}) {
  db.prepare(`
    INSERT INTO audit (ts, actor, item_id, action, fields,
                       before_hash, after_hash, before_len, after_len,
                       summary_before, summary_after, version, note)
    VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)
  `).run(
    Date.now(), String(actor), Number(itemId), String(action), JSON.stringify(fields),
    hash(before?.body), hash(after?.body),
    before?.body == null ? null : String(before.body).length,
    after?.body == null ? null : String(after.body).length,
    before?.summary == null ? null : String(before.summary).slice(0, 200),
    after?.summary == null ? null : String(after.summary).slice(0, 200),
    version, note == null ? null : String(note).slice(0, 300),
  )
}

/** 某条的变更史 */
export function auditFor(db, itemId, limit = 50) {
  return db.prepare('SELECT * FROM audit WHERE item_id = ? ORDER BY ts DESC LIMIT ?')
    .all(Number(itemId), Number(limit)).map(r => ({
      ...r, fields: safeJson(r.fields),
      at: new Date(r.ts).toLocaleString('zh-CN', { hour12: false }),
    }))
}

/** 全局最近变更（按 actor／动作过滤） */
export function auditRecent(db, { limit = 30, actor = null, action = null } = {}) {
  const where = []
  const args = []
  if (actor) { where.push('actor = ?'); args.push(actor) }
  if (action) { where.push('action = ?'); args.push(action) }
  args.push(Number(limit))
  return db.prepare(`SELECT * FROM audit ${where.length ? 'WHERE ' + where.join(' AND ') : ''}
    ORDER BY ts DESC LIMIT ?`).all(...args).map(r => ({
    ...r, fields: safeJson(r.fields),
    at: new Date(r.ts).toLocaleString('zh-CN', { hour12: false }),
  }))
}

/** 体检用：有没有正文没变却记了变更（虚记），以及各 actor 改了多少 */
export function auditStats(db) {
  const byActor = db.prepare('SELECT actor, COUNT(*) n FROM audit GROUP BY 1 ORDER BY 2 DESC').all()
  const noChange = db.prepare(
    "SELECT COUNT(*) n FROM audit WHERE before_hash IS NOT NULL AND before_hash = after_hash").get().n
  return { total: db.prepare('SELECT COUNT(*) n FROM audit').get().n, byActor, hashUnchanged: noChange }
}

const safeJson = (s) => { try { return JSON.parse(s || '[]') } catch { return [] } }
