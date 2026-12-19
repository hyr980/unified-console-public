//! Permanent layer buckets: `user.db` (shared/owned user facts) and `agents/<id>.db` (private per-agent).
//! Implements:
//!   - Strict identity visibility in `user.db` (`shared=1` OR `owner_agent==me`; empty owner visible to nobody)
//!   - Transactional additive column migration for legacy Node.js `user.db` / `agents/<id>.db`
//!   - 3-version history rule (`memos_history`: current + 2 previous versions; restore bumps version +1)
//!   - Per-agent inject budget (`settings` table: default 8000, range 500..=200_000)
//!   - Unified bucket cap = `min(bucket_own_cap, agent_total_budget)`

use crate::db::MemoryPaths;
use chrono::Utc;
use console_shared::address::address_template;
use console_shared::identity::normalize_agent_id;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::time::Duration;

pub const DEFAULT_AGENT: &str = "unclaimed";
pub const DEFAULT_INJECT_BUDGET: usize = 8000;
pub const MIN_INJECT_BUDGET: usize = 500;
pub const MAX_INJECT_BUDGET: usize = 200_000;
pub const KEEP_VERSIONS: i64 = 2;

const BUCKET_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS memos (
  id             INTEGER PRIMARY KEY AUTOINCREMENT,
  topic          TEXT NOT NULL,
  content        TEXT NOT NULL,
  detail         TEXT,
  keywords       TEXT,
  source_item_id INTEGER,
  created_at     INTEGER NOT NULL,
  updated_at     INTEGER,
  status         TEXT NOT NULL DEFAULT 'active',
  version        INTEGER NOT NULL DEFAULT 1,
  owner_agent    TEXT NOT NULL DEFAULT '',
  shared         INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_memos_topic ON memos(topic, status);
CREATE TABLE IF NOT EXISTS memos_history (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  memo_id     INTEGER NOT NULL,
  version     INTEGER NOT NULL,
  topic       TEXT NOT NULL,
  content     TEXT NOT NULL,
  detail      TEXT,
  keywords    TEXT,
  status      TEXT NOT NULL,
  archived_at INTEGER NOT NULL,
  reason      TEXT
);
CREATE INDEX IF NOT EXISTS idx_memos_hist ON memos_history(memo_id, version DESC);
CREATE TABLE IF NOT EXISTS settings (
  key        TEXT PRIMARY KEY,
  value      TEXT NOT NULL,
  updated_at INTEGER
);
"#;

pub fn canonical_agent(raw: Option<&str>) -> String {
    let n = normalize_agent_id(raw.unwrap_or(""));
    if n.is_empty() {
        DEFAULT_AGENT.to_string()
    } else {
        n
    }
}

fn migrate_bucket_transactional(conn: &mut Connection) -> Result<(), String> {
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let existing: HashSet<String> = {
        let mut stmt = tx
            .prepare("PRAGMA table_info(memos)")
            .map_err(|e| e.to_string())?;
        let cols: HashSet<String> = stmt
            .query_map([], |r| r.get::<_, String>(1))
            .map_err(|e| e.to_string())?
            .filter_map(|r| r.ok())
            .collect();
        cols
    };
    let adds: &[(&str, &str)] = &[
        ("detail", "TEXT"),
        ("keywords", "TEXT"),
        ("source_item_id", "INTEGER"),
        ("updated_at", "INTEGER"),
        ("status", "TEXT NOT NULL DEFAULT 'active'"),
        ("version", "INTEGER NOT NULL DEFAULT 1"),
        ("owner_agent", "TEXT NOT NULL DEFAULT ''"),
        ("shared", "INTEGER NOT NULL DEFAULT 0"),
    ];
    for (col, ty) in adds {
        if !existing.contains(*col) {
            tx.execute(&format!("ALTER TABLE memos ADD COLUMN {col} {ty}"), [])
                .map_err(|e| e.to_string())?;
        }
    }

    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

pub fn open_bucket(paths: &MemoryPaths, which: &str, agent_id: &str) -> Result<Connection, String> {
    let file = match which {
        "user" => paths.user_db(),
        "agent" => {
            let aid = canonical_agent(Some(agent_id));
            let _ = fs::create_dir_all(paths.agents_dir());
            paths.agent_db(&aid)
        }
        _ => return Err(format!("不认识这个桶：{which}（只允许 user / agent）")),
    };
    if let Some(p) = file.parent() {
        let _ = fs::create_dir_all(p);
    }
    let mut conn = Connection::open(&file).map_err(|e| e.to_string())?;
    let _ = conn.busy_timeout(Duration::from_millis(5000));
    conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = 2;")
        .map_err(|e| e.to_string())?;
    conn.execute_batch(BUCKET_SCHEMA).map_err(|e| e.to_string())?;
    migrate_bucket_transactional(&mut conn)?;

    // ⚠️⚠️ 2026-12-06 补（复审发现，阻断 A2 —— 本次复审最严重的一条）。
    //
    //    旧 Node 的 `migrate()`（`backend/memory/service/lib/buckets.mjs:123-128`）有一条
    //    **存量回填**，注释里写明为什么必须有：
    //        UPDATE memos SET owner_agent = 'fish' WHERE owner_agent = ''
    //    把老 `user.db` 里那批没有 owner 的条目一律标成 `fish`。
    //
    //    Rust 只做了 ALTER 补列，**没有这条回填**；而 `visible_in_user_bucket`
    //    对「空 owner + 不共享」的判据是「谁都不给」。两个各自正确的实现叠在一起的结果是：
    //    **存量条目对所有人静默消失，包括写它的那个人**。
    //
    //    两个子代理各自独立做了 A/B 对照，同一份旧库：
    //        Node 读到 2–4 条 / Rust 读到 0 条；注入字符 47 → 0。
    //    丢的是：学生身份、专业、「不要过程报账」、「我们是平等的独立个体」。
    //    而且不报错、`/health` 照报正常、`bucket/user` 的 stats.total 还是 2、
    //    只有 count 变成 0 —— 「数据在、就是看不见」，最难查的那种。
    //
    //    ⚠️ **只对 user 桶做**：agent 桶按 agent_id 分文件，一条条目不该凭空多出 owner。
    //       旧 Node 也是 `if (which === 'user')` 这个条件。
    //    ⚠️ 只在**确有空的 user 条目**时才动，平时这条 UPDATE 影响 0 行。
    if which == "user" {
        let blanks: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM memos WHERE owner_agent = '' OR owner_agent IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if blanks > 0 {
            let _ = conn.execute(
                "UPDATE memos SET owner_agent = ?1 WHERE owner_agent = '' OR owner_agent IS NULL",
                params![LEGACY_USER_OWNER],
            );
        }
    }

    Ok(conn)
}

/// 老 `user.db` 里「无主条目」的归属（与旧 Node 的 `LEGACY_USER_OWNER` 同值）。
///
/// ⚠️ 这不是"猜一个主人"，而是**保持旧版行为**：线上那份 user 桶本来就是这一位在用，
///    旧 Node 早就把它们标成这个值了；不回填等于把已有数据全藏起来。
const LEGACY_USER_OWNER: &str = "fish";

pub fn open_account(paths: &MemoryPaths, agent_id: &str) -> Result<Value, String> {
    let aid = canonical_agent(Some(agent_id));
    let db_path = paths.agent_db(&aid);
    let existed = db_path.exists();
    let _ = open_bucket(paths, "agent", &aid)?;
    Ok(json!({
        "ok": true,
        "agentId": aid,
        "db": db_path.to_string_lossy(),
        "created": !existed,
    }))
}

pub fn get_inject_budget(paths: &MemoryPaths, agent_id: &str) -> Value {
    let aid = canonical_agent(Some(agent_id));
    let db_path = paths.agent_db(&aid);
    if !db_path.exists() {
        return json!({
            "ok": true,
            "agentId": aid,
            "chars": DEFAULT_INJECT_BUDGET,
            "source": "default",
            "defaultChars": DEFAULT_INJECT_BUDGET,
            "updatedAt": null,
            "range": { "min": MIN_INJECT_BUDGET, "max": MAX_INJECT_BUDGET, "default": DEFAULT_INJECT_BUDGET }
        });
    }
    if let Ok(conn) = open_bucket(paths, "agent", &aid) {
        let row: Option<(String, Option<i64>)> = conn
            .query_row(
                "SELECT value, updated_at FROM settings WHERE key = 'inject_budget_chars'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok();
        if let Some((s, updated_at)) = row {
            if let Ok(n) = s.parse::<usize>() {
                return json!({
                    "ok": true,
                    "agentId": aid,
                    "chars": n,
                    "source": "custom",
                    "defaultChars": DEFAULT_INJECT_BUDGET,
                    "updatedAt": updated_at,
                    "range": { "min": MIN_INJECT_BUDGET, "max": MAX_INJECT_BUDGET, "default": DEFAULT_INJECT_BUDGET }
                });
            }
            return json!({
                "ok": true,
                "agentId": aid,
                "chars": DEFAULT_INJECT_BUDGET,
                "source": "default",
                "defaultChars": DEFAULT_INJECT_BUDGET,
                "updatedAt": updated_at,
                "range": { "min": MIN_INJECT_BUDGET, "max": MAX_INJECT_BUDGET, "default": DEFAULT_INJECT_BUDGET }
            });
        }
    }
    json!({
        "ok": true,
        "agentId": aid,
        "chars": DEFAULT_INJECT_BUDGET,
        "source": "default",
        "defaultChars": DEFAULT_INJECT_BUDGET,
        "updatedAt": null,
        "range": { "min": MIN_INJECT_BUDGET, "max": MAX_INJECT_BUDGET, "default": DEFAULT_INJECT_BUDGET }
    })
}

pub fn set_inject_budget(
    paths: &MemoryPaths,
    agent_id: &str,
    chars: Option<i64>,
    reset: bool,
) -> Result<Value, Value> {
    let aid = canonical_agent(Some(agent_id));
    let prev = get_inject_budget(paths, &aid)
        .get("chars")
        .and_then(|v| v.as_u64())
        .unwrap_or(DEFAULT_INJECT_BUDGET as u64);
    let conn = open_bucket(paths, "agent", &aid)
        .map_err(|e| json!({ "ok": false, "error": e }))?;
    if reset {
        let _ = conn.execute("DELETE FROM settings WHERE key = 'inject_budget_chars'", []);
        let mut out = get_inject_budget(paths, &aid);
        if let Some(obj) = out.as_object_mut() {
            obj.insert("reset".into(), json!(true));
            obj.insert("previous".into(), json!(prev));
        }
        return Ok(out);
    }
    let Some(n) = chars else {
        return Err(json!({
            "ok": false,
            "code": "bad-budget",
            "error": "chars 必填（500–200000）",
            "range": { "min": MIN_INJECT_BUDGET, "max": MAX_INJECT_BUDGET, "default": DEFAULT_INJECT_BUDGET }
        }));
    };
    if n < MIN_INJECT_BUDGET as i64 || n > MAX_INJECT_BUDGET as i64 {
        return Err(json!({
            "ok": false,
            "code": "bad-budget",
            "error": format!("预算 {n} 越界，允许范围 {MIN_INJECT_BUDGET}–{MAX_INJECT_BUDGET}"),
            "range": { "min": MIN_INJECT_BUDGET, "max": MAX_INJECT_BUDGET, "default": DEFAULT_INJECT_BUDGET }
        }));
    }
    let now = Utc::now().timestamp_millis();
    let _ = conn.execute(
        "INSERT INTO settings (key, value, updated_at) VALUES ('inject_budget_chars', ?, ?)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value, updated_at=excluded.updated_at",
        params![n.to_string(), now],
    );
    let mut out = get_inject_budget(paths, &aid);
    if let Some(obj) = out.as_object_mut() {
        obj.insert("previous".into(), json!(prev));
    }
    Ok(out)
}

pub fn bucket_cap(paths: &MemoryPaths, which: &str, agent_id: &str) -> usize {
    let own = if which == "user" { 1500 } else { 2000 };
    let total = get_inject_budget(paths, agent_id)
        .get("chars")
        .and_then(|v| v.as_u64())
        .unwrap_or(DEFAULT_INJECT_BUDGET as u64) as usize;
    own.min(total)
}

pub fn visible_in_user_bucket(shared: i64, owner_agent: &str, agent_id: &str) -> bool {
    if shared == 1 {
        return true;
    }
    let me = canonical_agent(Some(agent_id));
    if !owner_agent.is_empty() {
        return owner_agent == me;
    }
    false
}

pub fn stats_memo(paths: &MemoryPaths, which: &str, agent_id: &str) -> Value {
    let aid = canonical_agent(Some(agent_id));
    let db_path = if which == "user" {
        paths.user_db()
    } else {
        paths.agent_db(&aid)
    };
    if !db_path.exists() {
        return json!({ "total": 0, "active": 0, "superseded": 0 });
    }
    let Ok(conn) = open_bucket(paths, which, &aid) else {
        return json!({ "total": 0, "active": 0, "superseded": 0 });
    };
    let total: i64 = conn
        .query_row("SELECT COUNT(*) FROM memos", [], |r| r.get(0))
        .unwrap_or(0);
    let active: i64 = conn
        .query_row("SELECT COUNT(*) FROM memos WHERE status='active'", [], |r| r.get(0))
        .unwrap_or(0);
    json!({ "total": total, "active": active, "superseded": (total - active).max(0) })
}

pub fn save_memo(
    paths: &MemoryPaths,
    which: &str,
    agent_id: &str,
    topic: &str,
    content: &str,
    detail: Option<&str>,
    keywords: Option<&str>,
    source_item_id: Option<i64>,
    shared: bool,
) -> Result<Value, String> {
    let t = topic.trim();
    let c = content.trim();
    if t.is_empty() {
        return Err("topic 必填".into());
    }
    if c.is_empty() {
        return Err("content 必填".into());
    }
    let aid = canonical_agent(Some(agent_id));
    let conn = open_bucket(paths, which, &aid)?;
    if let Ok(dup_id) = conn.query_row::<i64, _, _>(
        "SELECT id FROM memos WHERE status='active' AND topic=? AND content=?",
        params![t, c],
        |r| r.get(0),
    ) {
        return Ok(json!({
            "ok": true,
            "id": dup_id,
            "version": 1,
            "idempotent": true,
            "budget": budget_report(paths, which, &aid, Some(dup_id)),
        }));
    }
    let now = Utc::now().timestamp_millis();
    let owner = if which == "user" { aid.as_str() } else { "" };
    let is_shared = if which == "user" && shared { 1 } else { 0 };
    conn.execute(
        "INSERT INTO memos (topic, content, detail, keywords, source_item_id, created_at, updated_at, version, owner_agent, shared)
         VALUES (?,?,?,?,?,?,?,1,?,?)",
        params![t, c, detail, keywords, source_item_id, now, now, owner, is_shared],
    )
    .map_err(|e| e.to_string())?;
    let id = conn.last_insert_rowid();
    Ok(json!({
        "ok": true,
        "id": id,
        "version": 1,
        "idempotent": false,
        "shared": is_shared == 1,
        "ownerAgent": owner,
        "budget": budget_report(paths, which, &aid, Some(id)),
    }))
}

fn archive_history(conn: &Connection, memo_id: i64, reason: &str) -> Result<(), String> {
    let now = Utc::now().timestamp_millis();
    conn.execute(
        "INSERT INTO memos_history (memo_id, version, topic, content, detail, keywords, status, archived_at, reason)
         SELECT id, version, topic, content, detail, keywords, status, ?, ? FROM memos WHERE id = ?",
        params![now, reason, memo_id],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM memos_history WHERE memo_id = ? AND id NOT IN (
            SELECT id FROM memos_history WHERE memo_id = ? ORDER BY version DESC, id DESC LIMIT ?
        )",
        params![memo_id, memo_id, KEEP_VERSIONS],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn edit_memo(
    paths: &MemoryPaths,
    which: &str,
    agent_id: &str,
    id: i64,
    topic: Option<&str>,
    content: Option<&str>,
    detail: Option<&str>,
    keywords: Option<&str>,
    shared: Option<bool>,
) -> Result<Value, (String, String)> {
    let aid = canonical_agent(Some(agent_id));
    let conn = open_bucket(paths, which, &aid).map_err(|e| ("db-error".to_string(), e))?;
    let cur: (String, String, Option<String>, Option<String>, i64, i64, String) = conn
        .query_row(
            "SELECT topic, content, detail, keywords, version, shared, owner_agent FROM memos WHERE id = ?",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        )
        .map_err(|_| ("no-memo".to_string(), format!("条目不存在：{id}")))?;
    if which == "user" && cur.6 != aid {
        return Err(("no-memo".to_string(), format!("条目不存在：{id}")));
    }

    archive_history(&conn, id, "edit").map_err(|e| ("db-error".to_string(), e))?;

    let new_topic = topic.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&cur.0);
    let new_content = content.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&cur.1);
    let new_detail = detail.map(String::from).or(cur.2);
    let new_keywords = keywords.map(String::from).or(cur.3);
    let new_shared = shared.map(|b| if b { 1 } else { 0 }).unwrap_or(cur.5);
    let new_ver = cur.4 + 1;
    let now = Utc::now().timestamp_millis();

    conn.execute(
        "UPDATE memos SET topic=?, content=?, detail=?, keywords=?, shared=?, version=?, updated_at=? WHERE id=?",
        params![new_topic, new_content, new_detail, new_keywords, new_shared, new_ver, now, id],
    )
    .map_err(|e| ("db-error".to_string(), e.to_string()))?;

    Ok(json!({
        "ok": true,
        "id": id,
        "version": new_ver,
        "budget": budget_report(paths, which, &aid, Some(id)),
    }))
}

pub fn supersede_memo(
    paths: &MemoryPaths,
    which: &str,
    agent_id: &str,
    old_id: i64,
    new_id: Option<i64>,
) -> Result<Value, String> {
    let aid = canonical_agent(Some(agent_id));
    let conn = open_bucket(paths, which, &aid)?;
    if which == "user" {
        let owner: Option<String> = conn
            .query_row("SELECT owner_agent FROM memos WHERE id = ?", params![old_id], |r| r.get(0))
            .ok();
        if owner.as_deref() != Some(aid.as_str()) {
            return Ok(json!({
                "ok": true,
                "superseded": 0,
                "byId": new_id,
            }));
        }
    }
    let _ = archive_history(&conn, old_id, "supersede");
    let now = Utc::now().timestamp_millis();
    let changed = if which == "user" {
        conn.execute(
            "UPDATE memos SET status='superseded', updated_at=? WHERE id=? AND owner_agent=? AND status='active'",
            params![now, old_id, aid],
        )
        .map_err(|e| e.to_string())?
    } else {
        conn.execute(
            "UPDATE memos SET status='superseded', updated_at=? WHERE id=? AND status='active'",
            params![now, old_id],
        )
        .map_err(|e| e.to_string())?
    };
    Ok(json!({
        "ok": true,
        "superseded": changed,
        "byId": new_id,
    }))
}

pub fn list_versions(paths: &MemoryPaths, which: &str, agent_id: &str, id: i64) -> Result<Value, (String, String)> {
    let aid = canonical_agent(Some(agent_id));
    let conn = open_bucket(paths, which, &aid).map_err(|e| ("db-error".to_string(), e))?;
    let (cur, owner_agent, shared): (Value, String, i64) = conn
        .query_row(
            "SELECT id, version, topic, content, detail, status, updated_at, owner_agent, shared FROM memos WHERE id = ?",
            params![id],
            |r| {
                Ok((
                    json!({
                        "id": r.get::<_, i64>(0)?,
                        "version": r.get::<_, i64>(1)?,
                        "topic": r.get::<_, String>(2)?,
                        "content": r.get::<_, String>(3)?,
                        "detail": r.get::<_, Option<String>>(4)?,
                        "status": r.get::<_, String>(5)?,
                        "updatedAt": r.get::<_, Option<i64>>(6)?,
                    }),
                    r.get::<_, String>(7)?,
                    r.get::<_, i64>(8)?,
                ))
            },
        )
        .map_err(|_| ("no-memo".to_string(), format!("条目不存在：{id}")))?;
    if which == "user" && !visible_in_user_bucket(shared, &owner_agent, &aid) {
        return Err(("no-memo".to_string(), format!("条目不存在：{id}")));
    }

    let mut stmt = conn
        .prepare(
            "SELECT version, topic, content, detail, status, archived_at, reason
             FROM memos_history WHERE memo_id = ? ORDER BY version DESC, id DESC",
        )
        .map_err(|e| ("db-error".to_string(), e.to_string()))?;
    let history: Vec<Value> = stmt
        .query_map(params![id], |r| {
            Ok(json!({
                "version": r.get::<_, i64>(0)?,
                "topic": r.get::<_, String>(1)?,
                "content": r.get::<_, String>(2)?,
                "detail": r.get::<_, Option<String>>(3)?,
                "status": r.get::<_, String>(4)?,
                "archivedAt": r.get::<_, i64>(5)?,
                "reason": r.get::<_, Option<String>>(6)?,
            }))
        })
        .map_err(|e| ("db-error".to_string(), e.to_string()))?
        .filter_map(|r| r.ok())
        .collect();

    Ok(json!({ "ok": true, "current": cur, "history": history }))
}

pub fn restore_version(
    paths: &MemoryPaths,
    which: &str,
    agent_id: &str,
    id: i64,
    target_version: i64,
) -> Result<Value, (String, String)> {
    let aid = canonical_agent(Some(agent_id));
    let conn = open_bucket(paths, which, &aid).map_err(|e| ("db-error".to_string(), e))?;
    let (cur_ver, owner_agent): (i64, String) = conn
        .query_row("SELECT version, owner_agent FROM memos WHERE id = ?", params![id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .map_err(|_| ("no-memo".to_string(), format!("条目不存在：{id}")))?;
    if which == "user" && owner_agent != aid {
        return Err(("no-memo".to_string(), format!("条目不存在：{id}")));
    }
    let hist: (String, String, Option<String>, Option<String>, String) = conn
        .query_row(
            "SELECT topic, content, detail, keywords, status FROM memos_history
             WHERE memo_id = ? AND version = ? ORDER BY id DESC LIMIT 1",
            params![id, target_version],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .map_err(|_| ("no-such-version".to_string(), format!("找不到版本 v{target_version}")))?;

    archive_history(&conn, id, "restore").map_err(|e| ("db-error".to_string(), e))?;
    let new_ver = cur_ver + 1;
    let now = Utc::now().timestamp_millis();
    conn.execute(
        "UPDATE memos SET topic=?, content=?, detail=?, keywords=?, status=?, version=?, updated_at=? WHERE id=?",
        params![hist.0, hist.1, hist.2, hist.3, hist.4, new_ver, now, id],
    )
    .map_err(|e| ("db-error".to_string(), e.to_string()))?;

    Ok(json!({
        "ok": true,
        "id": id,
        "restoredFrom": target_version,
        "version": new_ver,
    }))
}

pub fn list_memos(paths: &MemoryPaths, which: &str, agent_id: &str, include_all: bool) -> Result<Vec<Value>, String> {
    let aid = canonical_agent(Some(agent_id));
    let db_path = if which == "user" {
        paths.user_db()
    } else {
        paths.agent_db(&aid)
    };
    if !db_path.exists() {
        return Ok(Vec::new());
    }
    let conn = open_bucket(paths, which, &aid)?;
    let sql = if include_all {
        "SELECT id, topic, content, detail, keywords, status, version, owner_agent, shared, created_at, updated_at FROM memos ORDER BY id ASC"
    } else {
        "SELECT id, topic, content, detail, keywords, status, version, owner_agent, shared, created_at, updated_at FROM memos WHERE status='active' ORDER BY id ASC"
    };
    let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, i64>(8)?,
                r.get::<_, i64>(9)?,
                r.get::<_, Option<i64>>(10)?,
            ))
        })
        .map_err(|e| e.to_string())?;

    let mut out = Vec::new();
    for r in rows.flatten() {
        if which == "user" && !visible_in_user_bucket(r.8, &r.7, &aid) {
            continue;
        }
        out.push(json!({
            "id": r.0,
            "topic": r.1,
            "content": r.2,
            "detail": r.3,
            "keywords": r.4,
            "status": r.5,
            "version": r.6,
            "ownerAgent": r.7,
            "shared": r.8 == 1,
            "createdAt": r.9,
            "updatedAt": r.10,
        }));
    }
    Ok(out)
}

pub fn find_memos(
    paths: &MemoryPaths,
    which: &str,
    agent_id: &str,
    q: &str,
    limit: usize,
) -> Result<Vec<Value>, String> {
    let needle = q.trim().to_lowercase();
    let all = list_memos(paths, which, agent_id, false)?;
    // ⚠️ 2026-12-09 放开：原先 clamp(1,200)，永久层搜索最多只给 200 条。
    //    老大要求「后端有多少前端就显示多少」—— 不截断，只保留至少 1 条的下限。
    //    注意 list_memos 本身已全量返回（/bucket/:which/list 不走 limit），
    //    所以这里放开后搜索结果也不会比列表少。
    let lim = limit.max(1);
    if needle.is_empty() {
        return Ok(all.into_iter().take(lim).collect());
    }
    let matched: Vec<Value> = all
        .into_iter()
        .filter(|it| {
            let t = it.get("topic").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
            let c = it.get("content").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
            let k = it.get("keywords").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
            t.contains(&needle) || c.contains(&needle) || k.contains(&needle)
        })
        .take(lim)
        .collect();
    Ok(matched)
}

#[derive(Debug, Clone)]
pub struct RenderedBucket {
    pub text: String,
    pub chars: usize,
    pub included_ids: Vec<i64>,
    pub skipped_ids: Vec<i64>,
}

pub fn render_inject(paths: &MemoryPaths, which: &str, agent_id: &str, max_chars: Option<usize>) -> RenderedBucket {
    let aid = canonical_agent(Some(agent_id));
    let cap = max_chars.unwrap_or_else(|| bucket_cap(paths, which, &aid));
    let items = list_memos(paths, which, &aid, false).unwrap_or_default();
    if items.is_empty() {
        return RenderedBucket {
            text: String::new(),
            chars: 0,
            included_ids: Vec::new(),
            skipped_ids: Vec::new(),
        };
    }

    let heading = if which == "user" {
        address_template(&paths.data_root, "## 关于{user}")
    } else {
        "## 我该怎么做".to_string()
    };
    let mut lines = vec![heading.clone()];
    let mut used = heading.chars().count() + 1;
    let mut included_ids = Vec::new();
    let mut skipped_ids = Vec::new();

    for it in &items {
        let id = it.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
        let topic = it.get("topic").and_then(|v| v.as_str()).unwrap_or("");
        let content = it.get("content").and_then(|v| v.as_str()).unwrap_or("");
        let line = format!("- [{topic}] {content}");
        let cost = line.chars().count() + 1;
        if used + cost > cap {
            skipped_ids.push(id);
            continue;
        }
        lines.push(line);
        used += cost;
        included_ids.push(id);
    }

    if included_ids.is_empty() {
        return RenderedBucket {
            text: String::new(),
            chars: 0,
            included_ids,
            skipped_ids,
        };
    }
    let text = lines.join("\n");
    let chars = text.chars().count();
    RenderedBucket {
        text,
        chars,
        included_ids,
        skipped_ids,
    }
}

pub fn budget_report(paths: &MemoryPaths, which: &str, agent_id: &str, check_id: Option<i64>) -> Value {
    let aid = canonical_agent(Some(agent_id));
    let total_budget = get_inject_budget(paths, &aid)
        .get("chars")
        .and_then(|v| v.as_u64())
        .unwrap_or(DEFAULT_INJECT_BUDGET as u64) as usize;
    let cap = bucket_cap(paths, which, &aid);
    let r = render_inject(paths, which, &aid, Some(cap));
    let mut out = json!({
        "chars": r.chars,
        "cap": cap,
        "budget": total_budget,
        "remaining": cap.saturating_sub(r.chars),
        "included": r.included_ids.len(),
        "skipped": r.skipped_ids.len(),
        "skippedIds": r.skipped_ids,
        "over": !r.skipped_ids.is_empty(),
    });
    if let Some(cid) = check_id {
        if let Some(obj) = out.as_object_mut() {
            obj.insert("thisIncluded".to_string(), json!(r.included_ids.contains(&cid)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn user_bucket_isolates_private_vs_shared_and_keeps_three_versions() {
        let tmp = TempDir::new().unwrap();
        let paths = MemoryPaths::new(tmp.path().join("memory"), tmp.path().to_path_buf());

        let r1 = save_memo(&paths, "user", "fish", "关系", "fish 私有备注", None, None, None, false).unwrap();
        let r2 = save_memo(&paths, "user", "fish", "偏好", "通用偏好：喜欢直接给结论", None, None, None, true).unwrap();
        assert!(r1["ok"].as_bool().unwrap());
        assert!(r2["ok"].as_bool().unwrap());

        let fish_view = list_memos(&paths, "user", "fish", false).unwrap();
        let codex_view = list_memos(&paths, "user", "codex", false).unwrap();
        assert_eq!(fish_view.len(), 2);
        assert_eq!(codex_view.len(), 1);
        assert_eq!(codex_view[0]["content"], "通用偏好：喜欢直接给结论");

        let id = r1["id"].as_i64().unwrap();
        edit_memo(&paths, "user", "fish", id, None, Some("v2 内容"), None, None, None).unwrap();
        edit_memo(&paths, "user", "fish", id, None, Some("v3 内容"), None, None, None).unwrap();
        edit_memo(&paths, "user", "fish", id, None, Some("v4 内容"), None, None, None).unwrap();
        let vers = list_versions(&paths, "user", "fish", id).unwrap();
        assert_eq!(vers["current"]["version"], 4);
        assert_eq!(vers["history"].as_array().unwrap().len(), 2);

        let rest = restore_version(&paths, "user", "fish", id, 2).unwrap();
        assert_eq!(rest["version"], 5);

        // 另一成员不能编辑/覆盖/回滚/偷看别人的私有 user 桶条目
        assert!(edit_memo(&paths, "user", "codex", id, None, Some("越权改"), None, None, None).is_err());
        assert!(list_versions(&paths, "user", "codex", id).is_err());
        assert!(restore_version(&paths, "user", "codex", id, 2).is_err());
        let sup = supersede_memo(&paths, "user", "codex", id, None).unwrap();
        assert_eq!(sup["superseded"], 0);

        // 共享条目别人能查版本，但不能越权修改或回滚
        let shared_id = r2["id"].as_i64().unwrap();
        assert!(list_versions(&paths, "user", "codex", shared_id).is_ok());
        assert!(edit_memo(&paths, "user", "codex", shared_id, None, Some("越权改共享"), None, None, None).is_err());
    }
}
