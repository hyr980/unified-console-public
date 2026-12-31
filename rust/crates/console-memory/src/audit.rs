//! 变更审计（正本：旧 Node `lib/audit.mjs` 的 `auditWrite`）。
//!
//! 与 `events` 的分工（照抄旧文件头）：
//!   - `events` 是**行为流水**（recall/save/read/export…，用于热度与统计）；
//!   - `audit` 是**变更审计**（before/after 指纹，用于「这条怎么变成这样的」回溯）。
//!
//! 正文不整份存（库会爆）：只存 sha256 前 16 位＋长度；要回滚走 VACUUM 快照。
//!
//! ⚠️ 2026-12-14 补：Rust 重写后只有 `removal.rs` 写 audit（remove），
//!    `/remember`、`/save`、`/edit`、`/consolidate` 都不写 ⇒ `audit` 表停在 2026-12-06。
//!    这里把旧 `auditWrite` 搬回来，由 `remember.rs` / `http_api.rs` 的写入路径调用。
//!    审计写失败**绝不影响主流程**（旧版也是 try/catch 吞掉）。

use rusqlite::{params, Connection};
use serde_json::{json, Value};

fn body_hash(s: Option<&str>) -> Option<String> {
    match s {
        None => None,
        Some("") => None,
        Some(v) => Some(crate::sha256::sha256_hex(v).chars().take(16).collect()),
    }
}

/// 一条审计。`before` / `after` 是形如 `{"body": "...", "summary": "..."}` 的 JSON（可为 null）。
#[allow(clippy::too_many_arguments)]
pub fn audit_write(
    db: &Connection,
    actor: &str,
    item_id: i64,
    action: &str,
    fields: &[String],
    before: Option<&Value>,
    after: Option<&Value>,
    version: Option<i64>,
    note: Option<&str>,
) {
    let pick = |v: Option<&Value>, k: &str| -> Option<String> {
        v.and_then(|x| x.get(k)).and_then(|y| y.as_str()).map(|s| s.to_string())
    };
    let before_body = pick(before, "body");
    let after_body = pick(after, "body");
    let summary_cut = |s: Option<String>| -> Option<String> { s.map(|v| v.chars().take(200).collect()) };
    let body_len = |s: Option<&str>| -> Option<i64> { s.map(|v| v.chars().count() as i64) };
    let note_cut = note.map(|v| v.chars().take(300).collect::<String>());
    let ts = chrono::Utc::now().timestamp_millis();
    let fields_json = serde_json::to_string(fields).unwrap_or_else(|_| "[]".to_string());
    if let Err(e) = db.execute(
        "INSERT INTO audit (ts, actor, item_id, action, fields,
                            before_hash, after_hash, before_len, after_len,
                            summary_before, summary_after, version, note)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
        params![
            ts,
            actor,
            item_id,
            action,
            fields_json,
            body_hash(before_body.as_deref()),
            body_hash(after_body.as_deref()),
            body_len(before_body.as_deref()),
            body_len(after_body.as_deref()),
            summary_cut(pick(before, "summary")),
            summary_cut(pick(after, "summary")),
            version,
            note_cut,
        ],
    ) {
        eprintln!("[audit] 写入审计失败 (item_id={item_id}, action={action}): {e}");
    }
}

/// 便捷包装：把 `body` / `summary` 两个字段包成 before/after 视图。
pub fn snapshot_row(body: Option<&str>, summary: Option<&str>) -> Value {
    json!({ "body": body, "summary": summary })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_write_records_hashes_and_fields() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE audit (
                id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL, actor TEXT NOT NULL,
                item_id INTEGER NOT NULL, action TEXT NOT NULL, fields TEXT,
                before_hash TEXT, after_hash TEXT, before_len INTEGER, after_len INTEGER,
                summary_before TEXT, summary_after TEXT, version INTEGER, note TEXT);",
        )
        .unwrap();
        let b = snapshot_row(Some("old body"), Some("old sum"));
        let a = snapshot_row(Some("new body"), Some("new sum"));
        audit_write(&c, "tester", 7, "update", &["body".to_string()], Some(&b), Some(&a), Some(3), Some("note"));
        let (actor, action, fields, bh, ah, bl, al, v, note): (String, String, String, String, String, i64, i64, i64, String) = c
            .query_row(
                "SELECT actor, action, fields, before_hash, after_hash, before_len, after_len, version, note FROM audit WHERE item_id=7",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
            )
            .unwrap();
        assert_eq!(actor, "tester");
        assert_eq!(action, "update");
        assert_eq!(fields, "[\"body\"]");
        assert_ne!(bh, ah);
        assert_eq!(bh.len(), 16);
        assert_eq!((bl, al, v), (8, 8, 3));
        assert_eq!(note, "note");
    }

    #[test]
    fn create_has_no_before_hash() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE audit (
                id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL, actor TEXT NOT NULL,
                item_id INTEGER NOT NULL, action TEXT NOT NULL, fields TEXT,
                before_hash TEXT, after_hash TEXT, before_len INTEGER, after_len INTEGER,
                summary_before TEXT, summary_after TEXT, version INTEGER, note TEXT);",
        )
        .unwrap();
        let a = snapshot_row(Some("hello"), Some("s"));
        audit_write(&c, "api", 1, "create", &["create".to_string()], None, Some(&a), Some(1), None);
        let (bh, ah): (Option<String>, Option<String>) = c
            .query_row("SELECT before_hash, after_hash FROM audit WHERE item_id=1", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert!(bh.is_none());
        assert!(ah.is_some());
    }
}
