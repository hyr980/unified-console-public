//! In-database item version history snapshots (`item_history`) for static memory
//! merges, edits, and one-click transactional rollback (optionally reviving merged
//! source items as well).

use crate::sha256::sha256_hex;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};

const MAX_HISTORY_PER_ITEM: i64 = 50;

pub struct HistorySnapshot<'a> {
    pub item_id: i64,
    pub version: i64,
    pub action: &'a str,
    pub actor: &'a str,
    pub reason: &'a str,
    pub title: &'a str,
    pub summary: &'a str,
    pub body: &'a str,
    pub category: &'a str,
    pub status: &'a str,
    pub aliases: &'a str,
    pub keywords: &'a str,
    pub tier: &'a str,
    pub related_ids_json: &'a str,
    pub archived_at: i64,
}

pub fn ensure_item_history_table(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS item_history (
          id               INTEGER PRIMARY KEY AUTOINCREMENT,
          item_id          INTEGER NOT NULL,
          version          INTEGER NOT NULL,
          action           TEXT NOT NULL,
          actor            TEXT NOT NULL DEFAULT '',
          reason           TEXT NOT NULL DEFAULT '',
          title            TEXT NOT NULL,
          summary          TEXT NOT NULL DEFAULT '',
          body             TEXT NOT NULL DEFAULT '',
          category         TEXT NOT NULL DEFAULT '',
          status           TEXT NOT NULL DEFAULT 'active',
          aliases          TEXT NOT NULL DEFAULT '[]',
          keywords         TEXT NOT NULL DEFAULT '[]',
          tier             TEXT NOT NULL DEFAULT 'dynamic',
          related_ids_json TEXT NOT NULL DEFAULT '[]',
          body_sha256      TEXT NOT NULL DEFAULT '',
          archived_at      INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_item_history_item ON item_history(item_id, archived_at DESC, id DESC);
        CREATE INDEX IF NOT EXISTS idx_item_history_recent ON item_history(archived_at DESC, id DESC);",
    )
}

/// Record a pre-mutation full-body snapshot inside the caller's transaction.
pub fn record_snapshot(db: &Connection, snap: &HistorySnapshot<'_>) -> rusqlite::Result<i64> {
    let body_hash: String = sha256_hex(snap.body).chars().take(16).collect();
    let reason_cut: String = snap.reason.chars().take(400).collect();
    db.execute(
        "INSERT INTO item_history (
            item_id, version, action, actor, reason,
            title, summary, body, category, status,
            aliases, keywords, tier, related_ids_json, body_sha256, archived_at
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
        params![
            snap.item_id,
            snap.version,
            snap.action,
            snap.actor,
            reason_cut,
            snap.title,
            snap.summary,
            snap.body,
            snap.category,
            snap.status,
            snap.aliases,
            snap.keywords,
            snap.tier,
            snap.related_ids_json,
            body_hash,
            snap.archived_at,
        ],
    )?;
    let row_id = db.last_insert_rowid();

    // Keep at most MAX_HISTORY_PER_ITEM newest snapshots per item.
    let _ = db.execute(
        "DELETE FROM item_history
          WHERE item_id = ?1
            AND id NOT IN (
                SELECT id FROM item_history
                 WHERE item_id = ?1
                 ORDER BY archived_at DESC, id DESC
                 LIMIT ?2
            )",
        params![snap.item_id, MAX_HISTORY_PER_ITEM],
    );

    Ok(row_id)
}

fn parse_related_ids(raw: &str) -> Value {
    serde_json::from_str::<Value>(raw).unwrap_or_else(|_| json!([]))
}

pub fn list_item_history(db: &Connection, item_id: i64, limit: i64) -> rusqlite::Result<Value> {
    let lim = limit.clamp(1, 100);
    let current = db
        .query_row(
            "SELECT id, version, title, COALESCE(summary,''), COALESCE(body,''), category, status, tier
               FROM items WHERE id = ?1",
            params![item_id],
            |r| {
                Ok(json!({
                    "id": r.get::<_, i64>(0)?,
                    "version": r.get::<_, i64>(1)?,
                    "title": r.get::<_, String>(2)?,
                    "summary": r.get::<_, String>(3)?,
                    "body": r.get::<_, String>(4)?,
                    "category": r.get::<_, String>(5)?,
                    "status": r.get::<_, String>(6)?,
                    "tier": r.get::<_, String>(7)?,
                }))
            },
        )
        .optional()?;

    let mut stmt = db.prepare(
        "SELECT id, item_id, version, action, actor, reason,
                title, summary, body, category, status, aliases, keywords,
                tier, related_ids_json, body_sha256, archived_at
           FROM item_history
          WHERE item_id = ?1
          ORDER BY archived_at DESC, id DESC
          LIMIT ?2",
    )?;
    let versions: Vec<Value> = stmt
        .query_map(params![item_id, lim], |r| {
            let related_raw: String = r.get(14)?;
            Ok(json!({
                "historyId": r.get::<_, i64>(0)?,
                "itemId": r.get::<_, i64>(1)?,
                "version": r.get::<_, i64>(2)?,
                "action": r.get::<_, String>(3)?,
                "actor": r.get::<_, String>(4)?,
                "reason": r.get::<_, String>(5)?,
                "title": r.get::<_, String>(6)?,
                "summary": r.get::<_, String>(7)?,
                "body": r.get::<_, String>(8)?,
                "category": r.get::<_, String>(9)?,
                "status": r.get::<_, String>(10)?,
                "aliases": r.get::<_, String>(11)?,
                "keywords": r.get::<_, String>(12)?,
                "tier": r.get::<_, String>(13)?,
                "relatedIds": parse_related_ids(&related_raw),
                "bodySha256": r.get::<_, String>(15)?,
                "archivedAt": r.get::<_, i64>(16)?,
            }))
        })?
        .filter_map(Result::ok)
        .collect();

    Ok(json!({
        "ok": true,
        "itemId": item_id,
        "current": current,
        "count": versions.len(),
        "versions": versions,
    }))
}

pub fn list_recent_history(
    db: &Connection,
    limit: i64,
    action_filter: Option<&str>,
) -> rusqlite::Result<Value> {
    let lim = limit.clamp(1, 200);
    let mut out = Vec::new();
    let sql = if action_filter.is_some() {
        "SELECT h.id, h.item_id, h.version, h.action, h.actor, h.reason,
                h.title, h.summary, h.body, h.category, h.status, h.tier,
                h.related_ids_json, h.body_sha256, h.archived_at,
                i.version AS cur_version, i.title AS cur_title, i.status AS cur_status
           FROM item_history h
           LEFT JOIN items i ON i.id = h.item_id
          WHERE h.action = ?1
          ORDER BY h.archived_at DESC, h.id DESC
          LIMIT ?2"
    } else {
        "SELECT h.id, h.item_id, h.version, h.action, h.actor, h.reason,
                h.title, h.summary, h.body, h.category, h.status, h.tier,
                h.related_ids_json, h.body_sha256, h.archived_at,
                i.version AS cur_version, i.title AS cur_title, i.status AS cur_status
           FROM item_history h
           LEFT JOIN items i ON i.id = h.item_id
          ORDER BY h.archived_at DESC, h.id DESC
          LIMIT ?1"
    };
    let mut stmt = db.prepare(sql)?;
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
        let related_raw: String = r.get(12)?;
        Ok(json!({
            "historyId": r.get::<_, i64>(0)?,
            "itemId": r.get::<_, i64>(1)?,
            "version": r.get::<_, i64>(2)?,
            "action": r.get::<_, String>(3)?,
            "actor": r.get::<_, String>(4)?,
            "reason": r.get::<_, String>(5)?,
            "title": r.get::<_, String>(6)?,
            "summary": r.get::<_, String>(7)?,
            "body": r.get::<_, String>(8)?,
            "category": r.get::<_, String>(9)?,
            "status": r.get::<_, String>(10)?,
            "tier": r.get::<_, String>(11)?,
            "relatedIds": parse_related_ids(&related_raw),
            "bodySha256": r.get::<_, String>(13)?,
            "archivedAt": r.get::<_, i64>(14)?,
            "currentVersion": r.get::<_, Option<i64>>(15)?,
            "currentTitle": r.get::<_, Option<String>>(16)?,
            "currentStatus": r.get::<_, Option<String>>(17)?,
        }))
    };

    if let Some(act) = action_filter {
        for r in stmt.query_map(params![act, lim], map_row)? {
            if let Ok(v) = r {
                out.push(v);
            }
        }
    } else {
        for r in stmt.query_map(params![lim], map_row)? {
            if let Ok(v) = r {
                out.push(v);
            }
        }
    }

    Ok(json!({
        "ok": true,
        "count": out.len(),
        "items": out,
    }))
}

#[derive(Debug)]
pub struct RestoreError {
    pub code: &'static str,
    pub message: String,
}

/// Transactional restore of a historical snapshot for `item_id`.
/// Archives the current row first so the restore itself is reversible, and can
/// optionally revive merged source items retired during a `static-merge`.
pub fn restore_item_history(
    db: &mut Connection,
    item_id: i64,
    history_id: i64,
    expected_version: Option<i64>,
    restore_merged_sources: bool,
    actor: &str,
    reason: &str,
    now_ms: i64,
) -> Result<Value, RestoreError> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| RestoreError {
            code: "store-error",
            message: format!("开启回滚事务失败: {e}"),
        })?;

    let snap = tx
        .query_row(
            "SELECT version, action, title, summary, body, category, status, aliases, keywords, tier, related_ids_json
               FROM item_history
              WHERE id = ?1 AND item_id = ?2",
            params![history_id, item_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, String>(10)?,
                ))
            },
        )
        .optional()
        .map_err(|e| RestoreError {
            code: "store-error",
            message: e.to_string(),
        })?
        .ok_or_else(|| RestoreError {
            code: "not-found",
            message: format!("未找到条目 #{item_id} 的历史快照 #{history_id}"),
        })?;

    let (
        snap_ver,
        snap_action,
        snap_title,
        snap_summary,
        snap_body,
        snap_cat,
        snap_status,
        snap_aliases,
        snap_keywords,
        snap_tier,
        snap_related_raw,
    ) = snap;

    let cur = tx
        .query_row(
            "SELECT version, title, COALESCE(summary,''), COALESCE(body,''), category, status,
                    COALESCE(aliases,'[]'), COALESCE(keywords,'[]'), COALESCE(tier,'dynamic')
               FROM items WHERE id = ?1",
            params![item_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                ))
            },
        )
        .optional()
        .map_err(|e| RestoreError {
            code: "store-error",
            message: e.to_string(),
        })?
        .ok_or_else(|| RestoreError {
            code: "not-found",
            message: format!("条目 #{item_id} 不存在"),
        })?;

    let (
        cur_ver,
        cur_title,
        cur_summary,
        cur_body,
        cur_cat,
        cur_status,
        cur_aliases,
        cur_keywords,
        cur_tier,
    ) = cur;

    if let Some(exp) = expected_version {
        if exp != cur_ver {
            return Err(RestoreError {
                code: "version-conflict",
                message: format!("版本冲突：期望 v{exp}，当前已为 v{cur_ver}"),
            });
        }
    }

    // Archive current live version before restoring so rollback itself is undoable.
    let note = if reason.trim().is_empty() {
        format!("回滚到历史快照 #{history_id}（原 v{snap_ver}）前自动留存")
    } else {
        reason.trim().to_string()
    };
    record_snapshot(
        &tx,
        &HistorySnapshot {
            item_id,
            version: cur_ver,
            action: "restore",
            actor,
            reason: &note,
            title: &cur_title,
            summary: &cur_summary,
            body: &cur_body,
            category: &cur_cat,
            status: &cur_status,
            aliases: &cur_aliases,
            keywords: &cur_keywords,
            tier: &cur_tier,
            related_ids_json: "[]",
            archived_at: now_ms,
        },
    )
    .map_err(|e| RestoreError {
        code: "store-error",
        message: format!("归档当前版本失败: {e}"),
    })?;

    let head: String = snap_body.chars().take(60).collect();
    let updated = tx
        .execute(
            "UPDATE items
                SET title = ?1, summary = ?2, summary_head = ?3, body = ?4,
                    category = ?5, status = ?6, aliases = ?7, keywords = ?8,
                    tier = ?9, version = version + 1
              WHERE id = ?10 AND version = ?11",
            params![
                snap_title,
                snap_summary,
                head,
                snap_body,
                snap_cat,
                snap_status,
                snap_aliases,
                snap_keywords,
                snap_tier,
                item_id,
                cur_ver,
            ],
        )
        .map_err(|e| RestoreError {
            code: "store-error",
            message: format!("写回历史版本失败: {e}"),
        })?;
    if updated != 1 {
        return Err(RestoreError {
            code: "version-conflict",
            message: "条目并发变化，回滚未提交".to_string(),
        });
    }

    tx.execute("DELETE FROM vectors WHERE item_id = ?1", params![item_id])
        .map_err(|e| RestoreError {
            code: "store-error",
            message: format!("清理旧向量失败: {e}"),
        })?;

    let hash_short = |s: &str| -> String { sha256_hex(s).chars().take(16).collect() };
    let cut = |s: &str, n: usize| -> String { s.chars().take(n).collect() };
    tx.execute(
        "INSERT INTO audit(ts,actor,item_id,action,fields,before_hash,after_hash,before_len,after_len,
                           summary_before,summary_after,version,note)
         VALUES (?1,?2,?3,'history-restore',?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![
            now_ms,
            actor,
            item_id,
            json!(["title", "summary", "body", "category", "status", "aliases", "keywords", "tier", "version"]).to_string(),
            hash_short(&cur_body),
            hash_short(&snap_body),
            cur_body.chars().count() as i64,
            snap_body.chars().count() as i64,
            cut(&cur_summary, 200),
            cut(&snap_summary, 200),
            cur_ver + 1,
            cut(&note, 300),
        ],
    )
    .map_err(|e| RestoreError {
        code: "store-error",
        message: format!("写入回滚审计失败: {e}"),
    })?;

    // Optionally revive merged sources that are still superseded.
    let mut revived_sources: Vec<i64> = Vec::new();
    if restore_merged_sources && snap_action == "static-merge" {
        if let Some(arr) = parse_related_ids(&snap_related_raw).as_array() {
            for entry in arr {
                let Some(src_id) = entry.get("id").and_then(|v| v.as_i64()) else {
                    continue;
                };
                if src_id <= 0 || src_id == item_id {
                    continue;
                }
                let src_row = tx
                    .query_row(
                        "SELECT version, title, COALESCE(summary,''), COALESCE(body,''), category, status,
                                COALESCE(aliases,'[]'), COALESCE(keywords,'[]'), COALESCE(tier,'dynamic')
                           FROM items WHERE id = ?1",
                        params![src_id],
                        |r| {
                            Ok((
                                r.get::<_, i64>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, String>(3)?,
                                r.get::<_, String>(4)?,
                                r.get::<_, String>(5)?,
                                r.get::<_, String>(6)?,
                                r.get::<_, String>(7)?,
                                r.get::<_, String>(8)?,
                            ))
                        },
                    )
                    .optional()
                    .ok()
                    .flatten();
                if let Some((sv, stitle, ssum, sbody, scat, sstat, saliases, skeys, stier)) = src_row {
                    if sstat == "superseded" {
                        record_snapshot(
                            &tx,
                            &HistorySnapshot {
                                item_id: src_id,
                                version: sv,
                                action: "restore",
                                actor,
                                reason: &format!("随目标 #{item_id} 撤销静态合并而恢复 active"),
                                title: &stitle,
                                summary: &ssum,
                                body: &sbody,
                                category: &scat,
                                status: &sstat,
                                aliases: &saliases,
                                keywords: &skeys,
                                tier: &stier,
                                related_ids_json: &json!([{ "id": item_id }]).to_string(),
                                archived_at: now_ms,
                            },
                        )
                        .map_err(|e| RestoreError {
                            code: "store-error",
                            message: format!("归档源条目 #{src_id} 快照失败: {e}"),
                        })?;
                        let changed = tx
                            .execute(
                                "UPDATE items SET status = 'active', version = version + 1
                                  WHERE id = ?1 AND version = ?2 AND status = 'superseded'",
                                params![src_id, sv],
                            )
                            .map_err(|e| RestoreError {
                                code: "store-error",
                                message: format!("恢复源条目 #{src_id} 状态失败: {e}"),
                            })?;
                        if changed == 1 {
                            tx.execute(
                                "DELETE FROM links WHERE src = ?1 AND dst = ?2 AND kind = 'merged_into'",
                                params![item_id, src_id],
                            )
                            .map_err(|e| RestoreError {
                                code: "store-error",
                                message: format!("清理合并链接 #{item_id}->#{src_id} 失败: {e}"),
                            })?;
                            tx.execute(
                                "INSERT INTO audit(ts,actor,item_id,action,fields,before_hash,after_hash,before_len,after_len,
                                                   summary_before,summary_after,version,note)
                                 VALUES (?1,?2,?3,'history-restore-source',?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                                params![
                                    now_ms,
                                    actor,
                                    src_id,
                                    json!(["status", "version"]).to_string(),
                                    hash_short(&sbody),
                                    hash_short(&sbody),
                                    sbody.chars().count() as i64,
                                    sbody.chars().count() as i64,
                                    cut(&ssum, 200),
                                    cut(&ssum, 200),
                                    sv + 1,
                                    format!("随 #{item_id} 回滚恢复 active"),
                                ],
                            )
                            .map_err(|e| RestoreError {
                                code: "store-error",
                                message: format!("写入源条目 #{src_id} 审计失败: {e}"),
                            })?;
                            revived_sources.push(src_id);
                        }
                    }
                }
            }
        }
    }

    tx.commit().map_err(|e| RestoreError {
        code: "store-error",
        message: format!("提交回滚事务失败: {e}"),
    })?;

    Ok(json!({
        "ok": true,
        "itemId": item_id,
        "restoredFromHistoryId": history_id,
        "restoredFromVersion": snap_ver,
        "newVersion": cur_ver + 1,
        "revivedSources": revived_sources,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(crate::db::SCHEMA).unwrap();
        crate::transcript::ensure_transcript_refs_table(&db).unwrap();
        db.execute_batch(
            "INSERT INTO categories(seq,name) VALUES (1,'Demo');
             INSERT INTO items(id,rel,title,category,body,summary,aliases,keywords,indexed_at,scope,workspace_key,
                               source_space,track,tier,inject_kind,pinned)
             VALUES(101,'t','old target','Demo','target original','target summary','[\"a\"]','[\"k1\"]',1,
                    'workspace','d:/same','','agent','hot','none',0),
                   (102,'s','old source','Demo','source original','source summary','[\"b\"]','[\"k2\"]',1,
                    'workspace','d:/same','','agent','hot','none',0);",
        )
        .unwrap();
        db
    }

    #[test]
    fn static_merge_records_history_and_restores_with_sources() {
        let mut db = setup();
        let req = json!({
            "target": { "id": 101, "version": 1 },
            "sources": [{ "id": 102, "version": 1 }],
            "title": "merged title",
            "body": "merged body content",
            "summary": "merged summary",
            "reason": "dedupe test",
            "dryRun": false
        });
        let merged = crate::static_merge::execute(&mut db, "dot", &req, 1000).unwrap();
        assert_eq!(merged["ok"], true);

        let hist = list_item_history(&db, 101, 20).unwrap();
        assert_eq!(hist["count"], 1);
        let h0 = &hist["versions"][0];
        assert_eq!(h0["action"], "static-merge");
        assert_eq!(h0["version"], 1);
        assert_eq!(h0["body"], "target original");
        let hid = h0["historyId"].as_i64().unwrap();

        let restored = restore_item_history(&mut db, 101, hid, Some(2), true, "owner", "undo merge", 2000).unwrap();
        assert_eq!(restored["ok"], true);
        assert_eq!(restored["newVersion"], 3);
        assert_eq!(restored["revivedSources"], json!([102]));

        let (t_body, t_ver): (String, i64) = db
            .query_row("SELECT body, version FROM items WHERE id = 101", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((t_body.as_str(), t_ver), ("target original", 3));

        let (s_status, s_ver): (String, i64) = db
            .query_row("SELECT status, version FROM items WHERE id = 102", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((s_status.as_str(), s_ver), ("active", 3));

        // History now also includes the pre-restore v2 snapshot so undo is reversible.
        let hist2 = list_item_history(&db, 101, 20).unwrap();
        assert_eq!(hist2["count"], 2);
        assert_eq!(hist2["versions"][0]["action"], "restore");
        assert_eq!(hist2["versions"][0]["body"], "merged body content");
    }
}
