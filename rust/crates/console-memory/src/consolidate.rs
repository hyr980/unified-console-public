//! `/consolidate` —— 把几条并成一条。
//!
//! ⚠️ 2026-12-06 新增。正本＝旧 Node `lib/items.mjs` 的 `consolidateItems`。
//!
//! 语义：
//!   · 新建一条（正文默认由各源按 `### 标题` 拼起来）；
//!   · 源条目改成 `superseded`（默认）或 `archived`（`mode=archive`）—— **都不真删**，
//!     可以 `/edit` 改回；
//!   · 默认 `dryRun`（预览），要真做必须显式 `dryRun: false`。
//!
//! ⚠️ 三条必须保留的校验，每条都防一类误操作：
//!   ① **至少 2 条**（合并单条没有意义）；
//!   ② 组里有 `archived` 时必须显式 `includeArchived:true`
//!      ——否则"顺手把一个已归档的东西复活成新条目的来源"；
//!   ③ 跨类目时必须显式给 `category` ——否则不知道该落到哪个类目。

use rusqlite::{params, Connection};
use serde_json::{json, Value};

/// 预览
pub fn preview(rows: &[Value], opts: &Value) -> Value {
    let title = opts
        .get("title")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            rows.first()
                .and_then(|r| r.get("title"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        });
    let category = effective_category(rows, opts);
    let body = effective_body(rows, opts);
    let summary = match opts.get("summary").and_then(|v| v.as_str()) {
        Some(s) => json!(s),
        None => rows
            .first()
            .and_then(|r| r.get("summary"))
            .cloned()
            .unwrap_or(Value::Null),
    };
    let mode = opts.get("mode").and_then(|v| v.as_str()).unwrap_or("supersede");

    json!({
        "dryRun": true,
        "wouldCreate": {
            "title": title,
            "category": category,
            // ⚠️ 长度按**字符**算（与旧 Node `[...body].length` 同义）
            "bodyChars": body.chars().count(),
            "summary": summary,
        },
        "wouldMark": {
            "mode": mode,
            "ids": rows.iter().filter_map(|r| r.get("id").and_then(|v| v.as_i64())).collect::<Vec<_>>(),
            // ⚠️ 标题截到 40 字符（旧 Node `slice(0, 40)`）
            "titles": rows.iter().map(|r| {
                r.get("title").and_then(|v| v.as_str()).unwrap_or("").chars().take(40).collect::<String>()
            }).collect::<Vec<_>>(),
        },
        "note": "这是预览，没写也没改。要真合并请再发一次并带 dryRun:false",
    })
}

/// 目标类目：显式给了就用；否则所有源同类目时才用它；跨类目且没给 ⇒ 空（调用方要 400）
fn effective_category(rows: &[Value], opts: &Value) -> String {
    if let Some(c) = opts.get("category").and_then(|v| v.as_str()) {
        if !c.is_empty() {
            return c.to_string();
        }
    }
    let cats: std::collections::BTreeSet<String> = rows
        .iter()
        .filter_map(|r| r.get("category").and_then(|v| v.as_str()).map(|s| s.to_string()))
        .collect();
    if cats.len() == 1 {
        cats.into_iter().next().unwrap_or_default()
    } else {
        String::new()
    }
}

/// 对外暴露的版本（路由层回报执要用）
pub fn effective_category_pub(rows: &[Value], opts: &Value) -> String {
    effective_category(rows, opts)
}

/// 新正文：显式给了就用；否则按 `### 标题\n\n正文` 拼，中间 `\n\n---\n\n`
fn effective_body(rows: &[Value], opts: &Value) -> String {
    if let Some(b) = opts.get("body").and_then(|v| v.as_str()) {
        if !b.is_empty() {
            return b.to_string();
        }
    }
    rows.iter()
        .map(|r| {
            let t = r.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let b = r.get("body").and_then(|v| v.as_str()).unwrap_or("").trim();
            format!("### {t}\n\n{b}")
        })
        .collect::<Vec<_>>()
        .join("\n\n---\n\n")
}

/// 校验。返回 `Err(错误文案)` 表示该拒（旧 Node 是 throw，路由层转 500；
/// 这里让调用方决定状态码，文案保持一致）。
pub fn validate(db: &Connection, ids: &[i64], opts: &Value) -> Result<Vec<Value>, String> {
    // ① 去重后至少 2 条（拒绝 [1, 1] 这类自合并）
    let mut unique_ids: Vec<i64> = Vec::with_capacity(ids.len());
    for &id in ids {
        if !unique_ids.contains(&id) {
            unique_ids.push(id);
        }
    }
    if unique_ids.len() < 2 {
        return Err("ids 至少要 2 条不同的条目（合并单条没有意义）".to_string());
    }

    // 查出来（按去重后的 id 查得到的才算）
    let mut rows: Vec<Value> = Vec::new();
    for &id in &unique_ids {
        let r = db
            .query_row(
                "SELECT id, title, category, COALESCE(body,'') AS body, COALESCE(summary,'') AS summary,
                        COALESCE(status,'active') AS status, COALESCE(domain,'memory') AS domain,
                        COALESCE(track,'agent') AS track, COALESCE(scope,'user-global') AS scope
                 FROM items WHERE id = ?1",
                params![id],
                |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "title": r.get::<_, String>(1).unwrap_or_default(),
                        "category": r.get::<_, String>(2).unwrap_or_default(),
                        "body": r.get::<_, String>(3).unwrap_or_default(),
                        "summary": r.get::<_, String>(4).unwrap_or_default(),
                        "status": r.get::<_, String>(5).unwrap_or_default(),
                        "domain": r.get::<_, String>(6).unwrap_or_default(),
                        "track": r.get::<_, String>(7).unwrap_or_default(),
                        "scope": r.get::<_, String>(8).unwrap_or_default(),
                    }))
                },
            )
            .ok();
        if let Some(v) = r {
            rows.push(v);
        }
    }
    if rows.len() < 2 {
        return Err(format!("按 id 只找到 {} 条（给了 {} 个）", rows.len(), ids.len()));
    }

    // ② 归档条目要显式同意
    let has_archived = rows
        .iter()
        .any(|r| r.get("status").and_then(|v| v.as_str()) == Some("archived"));
    let include_archived = opts
        .get("includeArchived")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if has_archived && !include_archived {
        return Err(
            "这组里有 archived 条目；要连它们一起合并请显式传 includeArchived:true".to_string(),
        );
    }

    // ③ 跨类目要给 category
    let cats: std::collections::BTreeSet<String> = rows
        .iter()
        .filter_map(|r| r.get("category").and_then(|v| v.as_str()).map(|s| s.to_string()))
        .collect();
    let cat = effective_category(&rows, opts);
    if cat.is_empty() {
        let list: Vec<&str> = cats.iter().map(|s| s.as_str()).collect();
        return Err(format!(
            "这 {} 条分属 {} 个类目（{}），合并必须显式给 category",
            rows.len(),
            cats.len(),
            list.join("、")
        ));
    }

    // ④ mode 只许两值
    let mode = opts.get("mode").and_then(|v| v.as_str()).unwrap_or("supersede");
    if !["supersede", "archive"].contains(&mode) {
        return Err("mode 只能是 supersede（置为被取代）或 archive（置为归档）".to_string());
    }

    Ok(rows)
}

/// 真做。返回 `(新 id, 被标记的 id 列表)`。
///
/// ⚠️ 源条目**都不真删**，只改 status。可以 `/edit` 改回。
pub fn apply(db: &Connection, rows: &[Value], opts: &Value, now: i64) -> Result<(i64, Vec<i64>), String> {
    let title = opts
        .get("title")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            rows.first()
                .and_then(|r| r.get("title"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        });
    let category = effective_category(rows, opts);
    let body = effective_body(rows, opts);
    let summary = opts
        .get("summary")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| {
            rows.first()
                .and_then(|r| r.get("summary"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        })
        .unwrap_or_default();
    let mode = opts.get("mode").and_then(|v| v.as_str()).unwrap_or("supersede");
    let by = opts
        .get("by")
        .or_else(|| opts.get("actor"))
        .and_then(|v| v.as_str())
        .unwrap_or("api");
    let domain = opts
        .get("domain")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| rows.first().and_then(|r| r.get("domain")).and_then(|v| v.as_str()).map(|s| s.to_string()))
        .unwrap_or_else(|| "memory".to_string());

    let rel = format!("consolidate-{by}-{now}");
    db.execute_batch("BEGIN IMMEDIATE")
        .map_err(|e| format!("开启合并事务失败：{e}"))?;
    let tx_res: Result<(i64, Vec<i64>), String> = (|| {
        db.execute(
            "INSERT INTO items (rel, title, category, tag, mtime, summary, summary_head, body,
                                status, version, source, domain, workspace_key, indexed_at,
                                author_id, author_name, inject_kind, importance, pinned, tier,
                                track, scope, agent_key)
             VALUES (?1,?2,?3,'常规',?4,?5,?5,?6,'active',1,'consolidate',?7,'',?8,?9,NULL,'none',3,0,'dynamic','agent','user-global','')",
            params![
                rel,
                title,
                category,
                chrono::Utc::now().format("%Y-%m-%d").to_string(),
                summary,
                body,
                domain,
                now,
                by
            ],
        )
        .map_err(|e| format!("写新条目失败：{e}"))?;
        let nid = db.last_insert_rowid();
        // 变更审计：新条目 create、源条目 status（旧 consolidateItems 新建走 saveItem、源条目走 editItem）
        crate::audit::audit_write(
            db,
            by,
            nid,
            "create",
            &["create".to_string()],
            None,
            Some(&crate::audit::snapshot_row(Some(&body), Some(&summary))),
            Some(1),
            Some(&format!("合并自 {} 条", rows.len())),
        );

        let mut marked: Vec<i64> = Vec::new();
        for r in rows {
            let Some(id) = r.get("id").and_then(|v| v.as_i64()) else {
                continue;
            };
            if id == nid {
                // 目标自己那条不再改状态
                continue;
            }
            let st = if mode == "supersede" { "superseded" } else { "archived" };
            let src_body = r.get("body").and_then(|v| v.as_str()).unwrap_or("");
            let src_summary = r.get("summary").and_then(|v| v.as_str()).unwrap_or("");
            db.execute(
                "UPDATE items SET status = ?1, version = COALESCE(version,1) + 1 WHERE id = ?2",
                params![st, id],
            )
            .map_err(|e| format!("更新源条目 #{id} 状态失败：{e}"))?;
            let new_ver: Option<i64> = db
                .query_row(
                    "SELECT COALESCE(version, 1) FROM items WHERE id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .ok();
            crate::audit::audit_write(
                db,
                by,
                id,
                "status",
                &[format!("status→{st}")],
                Some(&crate::audit::snapshot_row(Some(src_body), Some(src_summary))),
                Some(&crate::audit::snapshot_row(Some(src_body), Some(src_summary))),
                new_ver,
                Some(&format!("并入 #{nid}")),
            );
            marked.push(id);
        }

        // 事件流水
        db.execute(
            "INSERT INTO events (ts, type, payload) VALUES (?1,'consolidate',?2)",
            params![
                now,
                json!({
                    "target": nid,
                    "sources": rows.iter().filter_map(|r| r.get("id").and_then(|v| v.as_i64())).collect::<Vec<_>>(),
                    "mode": mode,
                    "category": category,
                })
                .to_string()
            ],
        )
        .map_err(|e| format!("写合并事件失败：{e}"))?;

        Ok((nid, marked))
    })();

    match tx_res {
        Ok(val) => {
            if let Err(e) = db.execute_batch("COMMIT") {
                let _ = db.execute_batch("ROLLBACK");
                return Err(format!("提交合并事务失败：{e}"));
            }
            Ok(val)
        }
        Err(err) => {
            let _ = db.execute_batch("ROLLBACK");
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memdb() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE items (
                id INTEGER PRIMARY KEY, rel TEXT UNIQUE, title TEXT, category TEXT DEFAULT '通用',
                tag TEXT, mtime TEXT, summary TEXT, summary_head TEXT, body TEXT,
                status TEXT DEFAULT 'active', version INTEGER DEFAULT 1, source TEXT,
                domain TEXT DEFAULT 'memory', workspace_key TEXT, indexed_at INTEGER,
                author_id TEXT, author_name TEXT, inject_kind TEXT DEFAULT 'none',
                importance INTEGER DEFAULT 3, pinned INTEGER DEFAULT 0, tier TEXT DEFAULT 'dynamic',
                track TEXT DEFAULT 'agent', scope TEXT DEFAULT 'user-global',
                agent_key TEXT DEFAULT ''
            );
            CREATE TABLE events (id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER, type TEXT, payload TEXT);",
        )
        .unwrap();
        c
    }

    fn add(db: &Connection, id: i64, title: &str, body: &str, status: &str, cat: &str) {
        db.execute(
            "INSERT INTO items (id,rel,title,body,status,category) VALUES (?1,?2,?3,?4,?5,?6)",
            rusqlite::params![id, format!("r{id}"), title, body, status, cat],
        )
        .unwrap();
    }

    #[test]
    fn 少于两条要拒() {
        let db = memdb();
        add(&db, 1, "一条", "正文", "active", "通用");
        let e = validate(&db, &[1], &json!({})).unwrap_err();
        assert!(e.contains("至少要 2 条"), "文案不对：{e}");
    }

    #[test]
    fn 归档条目要显式同意() {
        let db = memdb();
        add(&db, 1, "甲", "正文", "active", "通用");
        add(&db, 2, "乙", "正文", "archived", "通用");

        let e = validate(&db, &[1, 2], &json!({})).unwrap_err();
        assert!(e.contains("includeArchived"), "文案不对：{e}");

        // 显式同意就能过
        let ok = validate(&db, &[1, 2], &json!({ "includeArchived": true }));
        assert!(ok.is_ok(), "显式同意后应当放行：{ok:?}");
    }

    #[test]
    fn 跨类目必须给category() {
        let db = memdb();
        add(&db, 1, "甲", "正文", "active", "类目A");
        add(&db, 2, "乙", "正文", "active", "类目B");

        let e = validate(&db, &[1, 2], &json!({})).unwrap_err();
        assert!(e.contains("必须显式给 category"), "文案不对：{e}");
        assert!(e.contains("类目A"), "应当列出类目名：{e}");

        let ok = validate(&db, &[1, 2], &json!({ "category": "类目A" }));
        assert!(ok.is_ok(), "给了 category 应当放行：{ok:?}");
    }

    #[test]
    fn 同类目可以自动推定() {
        let db = memdb();
        add(&db, 1, "甲", "正文", "active", "同一个");
        add(&db, 2, "乙", "正文", "active", "同一个");
        let rows = validate(&db, &[1, 2], &json!({})).expect("同类目不该要求显式给");
        assert_eq!(effective_category(&rows, &json!({})), "同一个");
    }

    #[test]
    fn mode只许两值() {
        let db = memdb();
        add(&db, 1, "甲", "正文", "active", "通用");
        add(&db, 2, "乙", "正文", "active", "通用");
        let e = validate(&db, &[1, 2], &json!({ "mode": "乱七八糟" })).unwrap_err();
        assert!(e.contains("supersede"), "文案不对：{e}");
    }

    #[test]
    fn 默认预览不写库() {
        let db = memdb();
        add(&db, 1, "甲", "正文一", "active", "通用");
        add(&db, 2, "乙", "正文二", "active", "通用");
        let rows = validate(&db, &[1, 2], &json!({})).unwrap();
        let p = preview(&rows, &json!({}));
        assert_eq!(p["dryRun"], true);
        // 正文是把两条拼起来
        let body = effective_body(&rows, &json!({}));
        assert!(body.contains("### 甲"), "拼法不对：{body}");
        assert!(body.contains("---"), "分隔符不对：{body}");
        // 库里应当还是 2 条，没多出新条目
        let n: i64 = db.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 2, "预览却写库了");
    }

    #[test]
    fn 真做会新建一条并把源置superseded() {
        let db = memdb();
        add(&db, 1, "甲", "正文一", "active", "通用");
        add(&db, 2, "乙", "正文二", "active", "通用");
        let rows = validate(&db, &[1, 2], &json!({})).unwrap();
        let (nid, marked) = apply(&db, &rows, &json!({}), 1_800_000_000_000).unwrap();

        assert!(nid > 0, "没建出新条目");
        assert_eq!(marked.len(), 2, "应当标记 2 条源");

        let n: i64 = db.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 3, "应当多出一条");

        // 源条目状态是 superseded
        for id in [1, 2] {
            let st: String = db
                .query_row("SELECT status FROM items WHERE id=?", params![id], |r| r.get(0))
                .unwrap();
            assert_eq!(st, "superseded", "#{id} 状态不对（旧 Node：不真删，只标 superseded）");
        }
    }

    #[test]
    fn mode_archive时源置归档() {
        let db = memdb();
        add(&db, 1, "甲", "正文一", "active", "通用");
        add(&db, 2, "乙", "正文二", "active", "通用");
        let rows = validate(&db, &[1, 2], &json!({})).unwrap();
        let (_nid, marked) = apply(&db, &rows, &json!({ "mode": "archive" }), 1_800_000_000_000).unwrap();
        assert_eq!(marked.len(), 2);
        for id in [1, 2] {
            let st: String = db
                .query_row("SELECT status FROM items WHERE id=?", params![id], |r| r.get(0))
                .unwrap();
            assert_eq!(st, "archived", "#{id} 应当是 archived");
        }
    }

    #[test]
    fn 正文长度按字符算() {
        // ⚠️ 按字节算的话中文会被算成 3 倍
        let rows = vec![json!({ "id": 1, "title": "中文标题", "body": "中文正文内容", "category": "通用" })];
        let p = preview(&rows, &json!({}));
        let n = p["wouldCreate"]["bodyChars"].as_u64().unwrap_or(0);
        // "### 中文标题\n\n中文正文内容" = 3+1+4+2+6 = 16 字符
        assert_eq!(n, 16, "字符数算错了：{n}");
    }

    #[test]
    fn 显式正文优先() {
        let rows = vec![
            json!({ "id": 1, "title": "甲", "body": "原正文", "category": "通用" }),
        ];
        let body = effective_body(&rows, &json!({ "body": "我自己写的合并稿" }));
        assert_eq!(body, "我自己写的合并稿", "显式正文没优先：{body}");
    }
}
