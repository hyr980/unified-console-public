//! `/remove` `/remember/classify` `/domain/sync` —— 三条小接口。
//!
//! 正本：
//!   · `/remove`            → `index.mjs:2084-2091` ＋ `lib/items.mjs:678` 的 `removeItem`
//!   · `/remember/classify` → `index.mjs:2458-2461` ＋ `lib/remember.mjs:19` 的 `classifyDomain`
//!   · `/domain/sync`       → `index.mjs:2656-2660` ＋ `lib/domain.mjs:62` 的 `syncDomain`
//!
//! ⚠️⚠️ `/remove` 是**真删、不可逆**，所以正本每一道都宁可啰嗦：
//!   ① **默认 dryRun**：不带 `confirm:true` 时只回报"会删掉什么"，一个字节都不动；
//!   ② 删之前把「会删什么」逐项列出来（items / vectors / attachments / heat 各几条）；
//!   ③ **audit 记录不删** —— 删了正文也要留得住"谁在什么时候删了什么"，否则回溯断链；
//!   ④ 只按 id / rel / title+category 定位，找不到就抛错，绝不"模糊匹配顺手删"。
//!
//! ⚠️ 分库（2026-11-02）：删交接条目要用**交接库**连接。判据是"先主后交接"试查。

use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::Path;

/// `findAny(db, {id, rel, title, category})`（`items.mjs:112`）
///
/// ⚠️ 优先级严格是 id > rel > title+category > title。
///    `title` 单独给时**不管类目**（正本 `WHERE title = ?`）—— 两个类目下同名会命中先出现的那条，
///    这是正本此刻的行为，照抄（改成"报错说有歧义"就不等价了）。
fn find_any(db: &Connection, id: Option<i64>, rel: &str, title: &str, category: &str) -> Option<(i64, String, String, String, Option<i64>)> {
    // 返回 (id, title, category, status, version)
    let map = |r: &rusqlite::Row<'_>| -> rusqlite::Result<(i64, String, String, String, Option<i64>)> {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, Option<String>>(1).unwrap_or(None).unwrap_or_default(),
            r.get::<_, Option<String>>(2).unwrap_or(None).unwrap_or_default(),
            r.get::<_, Option<String>>(3).unwrap_or(None).unwrap_or_else(|| "active".to_string()),
            r.get::<_, Option<i64>>(4).unwrap_or(None),
        ))
    };
    const COLS: &str = "SELECT id, title, category, status, version FROM items";
    if let Some(n) = id {
        return db.query_row(&format!("{COLS} WHERE id = ?"), [n], |r| map(r)).ok();
    }
    if !rel.is_empty() {
        return db
            .query_row(&format!("{COLS} WHERE rel = ?"), [rel], |r| map(r))
            .ok();
    }
    if !title.is_empty() && !category.is_empty() {
        return db
            .query_row(
                &format!("{COLS} WHERE title = ? AND category = ?"),
                [title, category],
                |r| map(r),
            )
            .ok();
    }
    if !title.is_empty() {
        return db
            .query_row(&format!("{COLS} WHERE title = ?"), [title], |r| map(r))
            .ok();
    }
    None
}

/// `itemDir(itemId)` —— `<attachments>/<itemId>`
fn item_dir(attachments_root: &Path, item_id: i64) -> std::path::PathBuf {
    attachments_root.join(item_id.to_string())
}

/// `auditWrite(db, {...})`（`lib/audit.mjs:31`）—— 只写这一种动作，字段口径照抄
///
/// ⚠️ `before_hash` / `after_hash` 是 **正文 sha256 的前 16 位**，不是整串。
/// ⚠️ 删除时 `after = null` ⇒ `after_hash` 与 `after_len` 都是 NULL。
fn audit_write_remove(
    db: &Connection,
    actor: &str,
    item_id: i64,
    before_body: Option<&str>,
    before_summary: Option<&str>,
    version: Option<i64>,
    note: Option<&str>,
) -> rusqlite::Result<()> {
    let hash = |s: Option<&str>| -> Option<String> {
        match s {
            None => None,
            Some("") => None,
            Some(v) => Some(crate::sha256::sha256_hex(v).chars().take(16).collect()),
        }
    };
    let summary_cut = |s: Option<&str>| -> Option<String> {
        s.map(|v| v.chars().take(200).collect())
    };
    let body_len = |s: Option<&str>| -> Option<i64> { s.map(|v| v.chars().count() as i64) };
    let note_cut = note.map(|v| v.chars().take(300).collect::<String>());
    db.execute(
        "INSERT INTO audit (ts, actor, item_id, action, fields,
                            before_hash, after_hash, before_len, after_len,
                            summary_before, summary_after, version, note)
         VALUES (?1,?2,?3,'remove','[\"remove\"]',?4,NULL,?5,NULL,?6,NULL,?7,?8)",
        rusqlite::params![
            chrono::Utc::now().timestamp_millis(),
            actor,
            item_id,
            hash(before_body),
            body_len(before_body),
            summary_cut(before_summary),
            version,
            note_cut,
        ],
    )?;
    Ok(())
}

/// `removeItem(db, opts)`（`items.mjs:678`）
///
/// 返回 `(状态码, 回执)`。正本抛错时路由层走 500（`index.mjs` 那个大 try 的 catch），
/// 所以"条目不存在"是 **500 + `{ok:false, error}`**，不是 404 ——照抄。
pub fn remove_item(
    db: &Connection,
    attachments_root: &Path,
    body: &Value,
) -> (u16, Value) {
    let id = body.get("id").and_then(|v| v.as_i64());
    let rel = body.get("rel").and_then(|v| v.as_str()).unwrap_or("");
    let title = body.get("title").and_then(|v| v.as_str()).unwrap_or("");
    let category = body.get("category").and_then(|v| v.as_str()).unwrap_or("");

    let Some((cur_id, cur_title, cur_category, cur_status, cur_version)) =
        find_any(db, id, rel, title, category)
    else {
        return (
            500,
            json!({ "ok": false, "error": "条目不存在（给 id / rel / title+category 之一）" }),
        );
    };

    let vec_n: i64 = db
        .query_row("SELECT COUNT(*) FROM vectors WHERE item_id=?", [cur_id], |r| r.get(0))
        .unwrap_or(0);
    let att_rows: Vec<String> = db
        .prepare("SELECT filename FROM attachments WHERE item_id=?")
        .ok()
        .and_then(|mut s| {
            s.query_map([cur_id], |r| r.get::<_, String>(0))
                .ok()
                .map(|it| it.flatten().collect())
        })
        .unwrap_or_default();
    let heat_present = db
        .query_row("SELECT item_id FROM heat WHERE item_id=?", [cur_id], |_| Ok(()))
        .is_ok();
    // 正本 `try { auditN = ... } catch {}` —— 没有 audit 表时是 `null`（不是 0）
    let audit_n: Option<i64> = db
        .query_row("SELECT COUNT(*) FROM audit WHERE item_id=?", [cur_id], |r| r.get(0))
        .ok();

    let would_delete = json!({
        "items": 1,
        "vectors": vec_n,
        "attachments": att_rows.len() as i64,
        "heat": if heat_present { 1 } else { 0 },
    });
    let dir = item_dir(attachments_root, cur_id);

    // `if (!opts.confirm)` —— ⚠️ 注意是**假值判断**：`confirm:0` / `''` / `false` 都算没确认
    let confirm = body.get("confirm").map(crate::jscompat::js_truthy).unwrap_or(false);
    if !confirm {
        return (
            200,
            json!({
                "dryRun": true,
                "id": cur_id,
                "title": cur_title,
                "category": cur_category,
                "status": cur_status,
                "wouldDelete": would_delete,
                "keeps": {
                    "audit": match audit_n {
                        None => "未统计".to_string(),
                        Some(n) => format!("{n} 条（审计留痕，不删）"),
                    },
                    "attachmentDir": if dir.exists() {
                        format!("{}（会一起删）", dir.display())
                    } else {
                        "（无目录）".to_string()
                    },
                },
                "note": "这是预览，什么都没删。确认真删请再发一次并带 confirm:true",
            }),
        );
    }

    // 真删：先将附件目录可逆移至同级临时备份，再在显式 SQLite 事务内删关联表、主表并写审计；
    // 任一步 DB 失败立即 ROLLBACK 并恢复附件目录，绝不静默丢文件或留半删状态。
    let mut backup_dir: Option<std::path::PathBuf> = None;
    if dir.exists() {
        let staging = dir.with_file_name(format!(
            ".removing-{cur_id}-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        if let Err(e) = std::fs::rename(&dir, &staging) {
            return (
                500,
                json!({
                    "ok": false,
                    "error": format!("暂存附件目录失败，未改动数据库：{e}"),
                }),
            );
        }
        backup_dir = Some(staging);
    }

    // ⚠️ 删之前把正文/摘要取出来，audit 才能记指纹（正本传的是整行 cur）
    let (before_body, before_summary): (Option<String>, Option<String>) = db
        .query_row("SELECT body, summary FROM items WHERE id=?", [cur_id], |r| {
            Ok((
                r.get::<_, Option<String>>(0).unwrap_or(None),
                r.get::<_, Option<String>>(1).unwrap_or(None),
            ))
        })
        .unwrap_or((None, None));

    // ⚠️ audit 表**有意不删**：删掉正文之后，这条审计记录是唯一还能证明"它存在过、被谁删了"的东西
    let actor = body
        .get("by")
        .or_else(|| body.get("actor"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("api");
    let note = body.get("note").and_then(|v| v.as_str());

    struct RemoveTxErr {
        error: String,
        rolled_back: bool,
        rollback_error: Option<String>,
    }

    let db_result: Result<(), RemoveTxErr> = (|| {
        // 仅当本次调用成功开启了事务且连接仍处于事务中时，才执行 ROLLBACK，避免误动外层事务或遗留悬挂事务。
        let tx_started = match db.execute_batch("BEGIN IMMEDIATE") {
            Ok(()) => true,
            Err(e) => {
                return Err(RemoveTxErr {
                    error: format!("开启事务失败：{e}"),
                    rolled_back: false,
                    rollback_error: None,
                });
            }
        };

        let finish_rollback = |db: &Connection, err_msg: String| -> RemoveTxErr {
            if !tx_started {
                return RemoveTxErr {
                    error: err_msg,
                    rolled_back: false,
                    rollback_error: None,
                };
            }
            if db.is_autocommit() {
                // SQLite 已在语句/提交报错时自动回滚并退出事务
                return RemoveTxErr {
                    error: err_msg,
                    rolled_back: true,
                    rollback_error: None,
                };
            }
            match db.execute_batch("ROLLBACK") {
                Ok(()) => RemoveTxErr {
                    error: err_msg,
                    rolled_back: db.is_autocommit(),
                    rollback_error: None,
                },
                Err(rb_err) => RemoveTxErr {
                    error: err_msg,
                    rolled_back: db.is_autocommit(),
                    rollback_error: Some(rb_err.to_string()),
                },
            }
        };

        let step = (|| -> rusqlite::Result<()> {
            db.execute("DELETE FROM attachments WHERE item_id=?", [cur_id])?;
            db.execute("DELETE FROM vectors WHERE item_id=?", [cur_id])?;
            db.execute("DELETE FROM heat WHERE item_id=?", [cur_id])?;
            db.execute("DELETE FROM items WHERE id=?", [cur_id])?;
            audit_write_remove(
                db,
                actor,
                cur_id,
                before_body.as_deref(),
                before_summary.as_deref(),
                cur_version,
                note,
            )?;
            Ok(())
        })();
        match step {
            Ok(()) => match db.execute_batch("COMMIT") {
                Ok(()) => Ok(()),
                Err(e) => Err(finish_rollback(db, format!("提交事务失败：{e}"))),
            },
            Err(e) => Err(finish_rollback(db, format!("删除记录失败：{e}"))),
        }
    })();

    if let Err(tx_err) = db_result {
        let mut restored = true;
        let mut restore_error: Option<String> = None;
        if let Some(staging) = backup_dir.as_ref() {
            if let Err(e) = std::fs::rename(staging, &dir) {
                restored = false;
                restore_error = Some(e.to_string());
            }
        }
        let mut payload = json!({
            "ok": false,
            "error": tx_err.error,
            "rolledBack": tx_err.rolled_back,
            "attachmentsRestored": restored,
        });
        if let Some(rb_err) = tx_err.rollback_error {
            payload["rollbackError"] = json!(rb_err);
        }
        if let Some(re_err) = restore_error {
            payload["restoreError"] = json!(re_err);
        }
        return (500, payload);
    }

    let mut files_removed = false;
    if let Some(staging) = backup_dir.as_ref() {
        if std::fs::remove_dir_all(staging).is_ok() {
            files_removed = true;
        }
    }

    (
        200,
        json!({
            "ok": true,
            "dryRun": false,
            "id": cur_id,
            "title": cur_title,
            "category": cur_category,
            "removed": {
                "items": 1,
                "vectors": vec_n,
                "attachments": att_rows.len() as i64,
                "heat": if heat_present { 1 } else { 0 },
                "attachmentFiles": files_removed,
            },
            "note": "已真删。audit 里留了痕，正文若要找回只能靠 备份\\记忆库3.0\\ 的库快照",
        }),
    )
}

/// `/remember/classify` 的回执（`index.mjs:2458`）
///
/// ⚠️ `text` 字段是 `t.slice(0, 60)` —— **UTF-16 码元**截断，不是字符数。
/// ⚠️ 两个键：先 `ok`、再 `text`、然后 `...classifyDomain(t)` 展开的
///    `domain` 与 `flowWords`。`flowWords` 是**命中的词表顺序**（按 FLOW 数组顺序），
///    不是文本里出现的顺序 —— `FLOW.filter(w => text.includes(w))` 就是这么写的。
pub fn classify_payload(raw_query: Option<&str>) -> Value {
    // `String(url.searchParams.get('text') || '')`
    let t = raw_query.unwrap_or("");
    let (domain, words) = crate::domain::classify_domain(t);
    json!({
        "ok": true,
        "text": crate::jscompat::js_slice_lossy(t, 60),
        "domain": domain,
        "flowWords": words,
    })
}

/// `syncDomain(db, {write})`（`domain.mjs:62`）—— 给库里所有条目重算 domain
///
/// ⚠️ 幂等：跑几次结果一样。
/// ⚠️ `handover` 数的是**重算后**属于交接的条数，`memory` 是 `total - handover`
///    （不是"原本就是 memory 的条数"）。
/// ⚠️ `wrote` 直接回显 `write` 参数，即使 `changed` 为 0。
pub fn sync_domain(db: &Connection, write: bool) -> Value {
    let rows: Vec<(i64, String, String)> = db
        .prepare("SELECT id, COALESCE(category,''), COALESCE(domain,'') FROM items")
        .ok()
        .and_then(|mut s| {
            s.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .ok()
            .map(|it| it.flatten().collect())
        })
        .unwrap_or_default();

    let total = rows.len() as i64;
    let mut changed = 0i64;
    let mut handover = 0i64;
    let mut pending_updates: Vec<(i64, &'static str)> = Vec::new();
    for (id, category, domain) in rows.iter() {
        let d = crate::domain::domain_of_category(category);
        if d == "handover" {
            handover += 1;
        }
        if domain != d {
            changed += 1;
            if write {
                pending_updates.push((*id, d));
            }
        }
    }
    if write && !pending_updates.is_empty() {
        let mut tx_started = false;
        let tx_res: Result<(), rusqlite::Error> = (|| {
            db.execute_batch("BEGIN IMMEDIATE")?;
            tx_started = true;
            for (id, d) in &pending_updates {
                db.execute("UPDATE items SET domain = ? WHERE id = ?", rusqlite::params![d, id])?;
            }
            db.execute_batch("COMMIT")
        })();
        if let Err(e) = tx_res {
            let mut rolled_back = false;
            if tx_started {
                if db.is_autocommit() {
                    rolled_back = true;
                } else {
                    let _ = db.execute_batch("ROLLBACK");
                    rolled_back = db.is_autocommit();
                }
            }
            return json!({
                "ok": false,
                "error": format!("同步 domain 失败：{e}"),
                "rolledBack": rolled_back,
                "total": total,
                "changed": 0,
                "handover": handover,
                "memory": total - handover,
                "wrote": false,
            });
        }
    }
    json!({
        "total": total,
        "changed": changed,
        "handover": handover,
        "memory": total - handover,
        "wrote": write,
    })
}

/// `/domain/sync` 的写闸 —— 正本 `url.searchParams.get('dry') !== '1' && req.method !== 'GET'`
///
/// ⚠️ **两个条件同时成立才写**：`?dry=1` 或 `GET` 任一命中都只算不改。
///    ⇒ `GET /domain/sync` 永远只读（哪怕没带 dry=1）。
///    这个"或"很容易写漏一半（比如只判 dry），所以抽出来钉住。
pub fn domain_sync_write(dry: bool, is_get: bool) -> bool {
    !dry && !is_get
}

/// `/marvis/result` 缺 batch 时的状态码与回执（正本 `send(res, 400, {ok:false, error:'batch 必填'})`）
pub const MARVIS_RESULT_MISSING: (u16, &str) = (400, "batch 必填");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_sqlite;
    use rusqlite::params;
    use tempfile::TempDir;

    fn fresh() -> (TempDir, Connection) {
        let tmp = TempDir::new().unwrap();
        let db = open_sqlite(&tmp.path().join("mem.db")).unwrap();
        db.execute(
            "INSERT INTO items (id, rel, title, category, body, summary, status, version, indexed_at)
             VALUES (1,'mem://坑/沙箱','沙箱报错','坑','正文','摘要','active',3,1)",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO vectors (item_id, dim, vec) VALUES (1, 4, x'00')", []).unwrap();
        db.execute("INSERT INTO heat (item_id) VALUES (1)", []).unwrap();
        db.execute(
            "INSERT INTO attachments (item_id, filename) VALUES (1,'a.png')",
            [],
        )
        .unwrap();
        (tmp, db)
    }

    #[test]
    fn 默认只预览一个字节都不改() {
        let (tmp, db) = fresh();
        let att_root = tmp.path().join("attachments");
        std::fs::create_dir_all(item_dir(&att_root, 1)).unwrap();
        std::fs::write(item_dir(&att_root, 1).join("a.png"), "x").unwrap();

        let (code, r) = remove_item(&db, &att_root, &json!({ "id": 1 }));
        assert_eq!(code, 200);
        assert_eq!(r["dryRun"], true, "默认必须预览：{r}");
        // 逐项列出会删什么
        assert_eq!(r["wouldDelete"]["items"], 1);
        assert_eq!(r["wouldDelete"]["vectors"], 1);
        assert_eq!(r["wouldDelete"]["attachments"], 1);
        assert_eq!(r["wouldDelete"]["heat"], 1);
        assert_eq!(r["keeps"]["audit"], "0 条（审计留痕，不删）");
        // 库和文件都没动
        let n: i64 = db.query_row("SELECT COUNT(*) FROM items WHERE id=1", [], |x| x.get(0)).unwrap();
        assert_eq!(n, 1, "预览不许删条目");
        assert!(item_dir(&att_root, 1).join("a.png").exists(), "预览不许删文件");
    }

    #[test]
    fn 真删不能连既有审计史一起抹掉() {
        // ⚠️ 这条是给 M11 那类改法设的护栏：**只断言"删完还剩一条 remove"是不够的** ——
        //    先 DELETE FROM audit 再写 remove 的实现照样能剩一条。
        //    真正要守的是「删正文不删历史」：之前那些 create/update 记录必须还在。
        let (tmp, db) = fresh();
        let att_root = tmp.path().join("attachments");
        // 造两条**历史**审计（模拟这条以前被改过两次）
        for (i, act) in ["create", "update", "append"].iter().enumerate() {
            db.execute(
                "INSERT INTO audit (ts, actor, item_id, action, fields, version)
                 VALUES (?1, 'api', 1, ?2, '[]', ?3)",
                rusqlite::params![1000 + i as i64, act, i as i64],
            )
            .unwrap();
        }
        let before: i64 = db
            .query_row("SELECT COUNT(*) FROM audit WHERE item_id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(before, 3);

        let (code, _r) = remove_item(&db, &att_root, &json!({ "id": 1, "confirm": true }));
        assert_eq!(code, 200);

        // 三条历史一条都不能少，再加上新的那条 remove ⇒ 4
        let after: i64 = db
            .query_row("SELECT COUNT(*) FROM audit WHERE item_id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(after, 4, "删正文不许抹掉历史审计（正本：audit 有意不删）");
        for act in ["create", "update", "append"] {
            let n: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM audit WHERE item_id=1 AND action=?",
                    [act],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "历史审计 {act} 被删掉了");
        }
    }

    #[test]
    fn 确认后真删但_audit_留痕() {
        let (tmp, db) = fresh();
        let att_root = tmp.path().join("attachments");
        std::fs::create_dir_all(item_dir(&att_root, 1)).unwrap();
        std::fs::write(item_dir(&att_root, 1).join("a.png"), "x").unwrap();

        let (code, r) = remove_item(&db, &att_root, &json!({ "id": 1, "confirm": true }));
        assert_eq!(code, 200);
        assert_eq!(r["dryRun"], false, "{r}");
        assert_eq!(r["removed"]["attachmentFiles"], true);
        assert_eq!(r["id"], 1);
        assert_eq!(r["title"], "沙箱报错");
        // 条目、向量、heat、附件记录都清掉
        for (t, w) in [("items", "id=1"), ("vectors", "item_id=1"), ("heat", "item_id=1"), ("attachments", "item_id=1")] {
            let n: i64 = db
                .query_row(&format!("SELECT COUNT(*) FROM {t} WHERE {w}"), [], |x| x.get(0))
                .unwrap();
            assert_eq!(n, 0, "{t} 没删干净");
        }
        assert!(!item_dir(&att_root, 1).exists(), "附件目录要一起删");
        // ⚠️ audit 必须留着
        let n: i64 = db
            .query_row("SELECT COUNT(*) FROM audit WHERE item_id=1 AND action='remove'", [], |x| x.get(0))
            .unwrap();
        assert_eq!(n, 1, "audit 必须留一条 remove 痕迹");
        let (hash, before_len): (Option<String>, Option<i64>) = db
            .query_row(
                "SELECT before_hash, before_len FROM audit WHERE item_id=1 AND action='remove'",
                [],
                |x| Ok((x.get(0).ok(), x.get(1).ok())),
            )
            .unwrap();
        // 正文指纹是 sha256 前 16 位；长度 2 个字符（"正文"）
        assert_eq!(hash.as_deref().map(|s| s.len()), Some(16));
        assert_eq!(before_len, Some(2));
    }

    #[test]
    fn confirm_是假值时仍然只预览() {
        let (tmp, db) = fresh();
        let att_root = tmp.path().join("attachments");
        // 正本 `if (!opts.confirm)` —— 0 / '' / false 都是假
        for c in [json!(0), json!(""), json!(false), json!(null)] {
            let (_, r) = remove_item(&db, &att_root, &json!({ "id": 1, "confirm": c }));
            assert_eq!(r["dryRun"], true, "confirm={c} 不该真删");
        }
        let n: i64 = db.query_row("SELECT COUNT(*) FROM items WHERE id=1", [], |x| x.get(0)).unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn 找不到就报错不模糊匹配() {
        let (tmp, db) = fresh();
        let att_root = tmp.path().join("attachments");
        let (code, r) = remove_item(&db, &att_root, &json!({ "id": 999 }));
        assert_eq!(code, 500, "正本是 throw ⇒ 路由层 500");
        assert_eq!(r["ok"], false);
        assert_eq!(r["error"], "条目不存在（给 id / rel / title+category 之一）");
        // 只给类目不许删
        let (code2, _) = remove_item(&db, &att_root, &json!({ "category": "坑", "confirm": true }));
        assert_eq!(code2, 500);
        let n: i64 = db.query_row("SELECT COUNT(*) FROM items", [], |x| x.get(0)).unwrap();
        assert_eq!(n, 1, "不许顺手删");
    }

    #[test]
    fn 按_rel_与标题定位() {
        let (tmp, db) = fresh();
        let att_root = tmp.path().join("attachments");
        let (_, r1) = remove_item(&db, &att_root, &json!({ "rel": "mem://坑/沙箱" }));
        assert_eq!(r1["dryRun"], true);
        assert_eq!(r1["id"], 1);
        let (_, r2) = remove_item(&db, &att_root, &json!({ "title": "沙箱报错", "category": "坑" }));
        assert_eq!(r2["id"], 1);
    }

    #[test]
    fn 分类试算的截断与词表顺序() {
        // 命中 2 个流水词 ⇒ handover
        let r = classify_payload(Some("今天完成了部署，下一步是验收"));
        assert_eq!(r["ok"], true);
        assert_eq!(r["domain"], "handover");
        // ⚠️ flowWords 按 FLOW 数组顺序（"今天" 在 "下一步" 前面）
        assert_eq!(r["flowWords"], json!(["今天", "下一步"]));
        // 只命中 1 个 ⇒ memory
        let r2 = classify_payload(Some("今天天气不错"));
        assert_eq!(r2["domain"], "memory");
        assert_eq!(r2["flowWords"], json!(["今天"]));
        // 不传 text ⇒ 空串
        let r3 = classify_payload(None);
        assert_eq!(r3["text"], "");
        assert_eq!(r3["domain"], "memory");
        assert_eq!(r3["flowWords"], json!([]));
        // 60 截断
        let long: String = "字".repeat(100);
        let r4 = classify_payload(Some(&long));
        assert_eq!(r4["text"].as_str().unwrap().chars().count(), 60);
    }

    #[test]
    fn 域同步幂等且改对了域() {
        let tmp = TempDir::new().unwrap();
        let db = open_sqlite(&tmp.path().join("mem.db")).unwrap();
        db.execute(
            "INSERT INTO items (id, rel, title, category, domain, indexed_at)
             VALUES (1,'r1','t','交接\\demo','memory',1)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO items (id, rel, title, category, domain, indexed_at)
             VALUES (2,'r2','t','方法论','memory',2)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO items (id, rel, title, category, domain, indexed_at)
             VALUES (3,'r3','t','交接','memory',3)",
            [],
        )
        .unwrap();

        // 干跑：只算不改
        let dry = sync_domain(&db, false);
        assert_eq!(dry["total"], 3);
        assert_eq!(dry["changed"], 2, "1 和 3 要改成 handover：{dry}");
        assert_eq!(dry["handover"], 2, "裸「交接」也算 handover：{dry}");
        assert_eq!(dry["memory"], 1);
        assert_eq!(dry["wrote"], false);
        let still: String = db.query_row("SELECT domain FROM items WHERE id=1", [], |r| r.get(0)).unwrap();
        assert_eq!(still, "memory", "干跑不许改库");

        // 真跑
        let w = sync_domain(&db, true);
        assert_eq!(w["changed"], 2);
        assert_eq!(w["wrote"], true);
        let now: String = db.query_row("SELECT domain FROM items WHERE id=1", [], |r| r.get(0)).unwrap();
        assert_eq!(now, "handover");

        // 再跑一次：changed 归零（幂等）
        let again = sync_domain(&db, true);
        assert_eq!(again["changed"], 0, "幂等：{again}");
        assert_eq!(again["handover"], 2);
    }

    #[test]
    fn 域同步的写闸是两个条件相与() {
        // 正本：`dry !== '1' && method !== 'GET'`
        assert_eq!(domain_sync_write(false, false), true, "POST 且不带 dry ⇒ 写");
        assert_eq!(domain_sync_write(true, false), false, "dry=1 ⇒ 不写");
        assert_eq!(domain_sync_write(false, true), false, "GET ⇒ 不写（哪怕没带 dry）");
        assert_eq!(domain_sync_write(true, true), false);
    }

    #[test]
    fn 裸交接与交接下划线都算交接() {
        // domainOfCategory 的口径（与正本 domain.mjs:34 一致）
        assert_eq!(crate::domain::domain_of_category("交接"), "handover");
        assert_eq!(crate::domain::domain_of_category("交接\\demo"), "handover");
        assert_eq!(crate::domain::domain_of_category("交接/demo"), "handover");
        assert_eq!(crate::domain::domain_of_category("方法论"), "memory");
        // ⚠️ 前缀像但没分隔符的不算（"交接DSH-data" 是历史脏数据，正本判 memory）
        assert_eq!(crate::domain::domain_of_category("交接DSH-data"), "memory");
    }

    #[test]
    fn 附件目录名用_id_不用标题() {
        let p = item_dir(Path::new("D:/data/attachments"), 42);
        assert!(p.ends_with("42"));
        let _ = params![1];
    }

    #[test]
    fn remove_item_rolls_back_db_and_restores_attachments_on_delete_failure() {
        let (tmp, db) = fresh();
        let att_root = tmp.path().join("attachments");
        let dir = item_dir(&att_root, 1);
        std::fs::create_dir_all(&dir).unwrap();
        let att_file = dir.join("proof.txt");
        std::fs::write(&att_file, "keep-me-intact").unwrap();

        db.execute(
            "INSERT INTO attachments (item_id, filename, orig_name, caption, size, sha256, mime, added_at)
             VALUES (1, 'proof.txt', 'proof.txt', 'cap', 14, 'abc', 'text/plain', 1)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT OR REPLACE INTO heat (item_id, stability, difficulty, heat_pct, last_review, review_cnt, hits)
             VALUES (1, 1.0, 5.0, 80.0, 1, 0, 0)",
            [],
        )
        .unwrap();
        db.execute(
            "CREATE TRIGGER fail_delete_items BEFORE DELETE ON items
             BEGIN SELECT RAISE(ABORT, 'injected_delete_fail'); END;",
            [],
        )
        .unwrap();

        let att_cnt_before: i64 = db.query_row("SELECT COUNT(*) FROM attachments WHERE item_id=1", [], |r| r.get(0)).unwrap();
        assert!(att_cnt_before >= 1);

        let (code, resp) = remove_item(&db, &att_root, &json!({ "id": 1, "confirm": true, "by": "qa" }));
        assert_eq!(code, 500, "DB 失败应返回 500：{resp}");
        assert_eq!(resp["ok"], false);
        assert_eq!(resp["rolledBack"], true);
        assert_eq!(resp["attachmentsRestored"], true);

        let item_cnt: i64 = db.query_row("SELECT COUNT(*) FROM items WHERE id=1", [], |r| r.get(0)).unwrap();
        let att_cnt: i64 = db.query_row("SELECT COUNT(*) FROM attachments WHERE item_id=1", [], |r| r.get(0)).unwrap();
        let heat_cnt: i64 = db.query_row("SELECT COUNT(*) FROM heat WHERE item_id=1", [], |r| r.get(0)).unwrap();
        assert_eq!(item_cnt, 1, "items 必须回滚保留");
        assert_eq!(att_cnt, att_cnt_before, "attachments 必须回滚保留");
        assert_eq!(heat_cnt, 1, "heat 必须回滚保留");
        assert!(att_file.exists(), "附件文件必须完整恢复");
        assert_eq!(std::fs::read_to_string(&att_file).unwrap(), "keep-me-intact");
        assert!(db.is_autocommit(), "失败后连接必须退出事务");
    }

    #[test]
    fn remove_item_rolls_back_and_keeps_connection_writable_on_commit_failure() {
        let (tmp, db) = fresh();
        let att_root = tmp.path().join("attachments");
        let dir = item_dir(&att_root, 1);
        std::fs::create_dir_all(&dir).unwrap();
        let att_file = dir.join("commit_fail.txt");
        std::fs::write(&att_file, "intact-after-commit-fail").unwrap();

        // 开启外键约束并建延迟外键子表，使 4 条 DELETE + audit 全部执行成功，直到 COMMIT 时才报错
        db.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE deferred_ref (
                 id INTEGER PRIMARY KEY,
                 item_id INTEGER NOT NULL REFERENCES items(id) DEFERRABLE INITIALLY DEFERRED
             );
             INSERT INTO deferred_ref (id, item_id) VALUES (1, 1);",
        )
        .unwrap();

        let (code, resp) = remove_item(&db, &att_root, &json!({ "id": 1, "confirm": true, "by": "qa" }));
        assert_eq!(code, 500, "COMMIT 失败应返回 500：{resp}");
        assert_eq!(resp["ok"], false);
        assert!(
            resp["error"].as_str().unwrap_or("").contains("提交事务失败"),
            "错误应指向 COMMIT 阶段：{resp}"
        );
        assert_eq!(resp["rolledBack"], true, "应显式回滚活动事务：{resp}");
        assert_eq!(resp["attachmentsRestored"], true, "附件目录应已恢复：{resp}");
        assert!(db.is_autocommit(), "COMMIT 失败回滚后连接不得遗留活动事务");

        // 数据与附件完全一致，且未残留 remove 审计
        let item_cnt: i64 = db.query_row("SELECT COUNT(*) FROM items WHERE id=1", [], |r| r.get(0)).unwrap();
        let vec_cnt: i64 = db.query_row("SELECT COUNT(*) FROM vectors WHERE item_id=1", [], |r| r.get(0)).unwrap();
        let heat_cnt: i64 = db.query_row("SELECT COUNT(*) FROM heat WHERE item_id=1", [], |r| r.get(0)).unwrap();
        let att_cnt: i64 = db.query_row("SELECT COUNT(*) FROM attachments WHERE item_id=1", [], |r| r.get(0)).unwrap();
        let audit_rm_cnt: i64 = db
            .query_row("SELECT COUNT(*) FROM audit WHERE item_id=1 AND action='remove'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(item_cnt, 1);
        assert_eq!(vec_cnt, 1);
        assert_eq!(heat_cnt, 1);
        assert_eq!(att_cnt, 1);
        assert_eq!(audit_rm_cnt, 0, "COMMIT 失败后不得残留 remove 审计");
        assert!(att_file.exists(), "附件必须恢复到原路径");
        assert_eq!(std::fs::read_to_string(&att_file).unwrap(), "intact-after-commit-fail");

        // 验证同一连接可以立即重新开启事务并正常写入
        db.execute_batch("BEGIN IMMEDIATE; UPDATE items SET summary = 'post-commit-fail-writable' WHERE id = 1; COMMIT;")
            .expect("回滚后同一连接必须可再次开启事务并写入");
        let updated: String = db
            .query_row("SELECT summary FROM items WHERE id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(updated, "post-commit-fail-writable");
    }
}
