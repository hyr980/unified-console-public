//! 缓冲区：给子代理**取料**、收它**交回的消化结果**。
//!
//! ⚠️⚠️ 2026-12-06 新增。正本＝旧 Node `index.mjs` 里 `/buffer` 与 `/buffer/digested` 两段。
//!
//! 这块是**记忆分层的出口**，不是普通查询接口。设计意图：
//!   ① `/buffer` 把"凉了但还没消化"的条目按 `workspace + kind` 分桶，让子代理
//!      先看总览、挑一桶、再带 `?ws=&kind=` 拿正文；
//!   ② `/buffer/digested` 是**唯一**能让条目离开缓冲区的口。三种处置：
//!        · `keep=rule`    → 抽规律：新条目进永久层（`inject_kind='always'`），原料置 `superseded`；
//!        · `keep=event`   → 拼事件：新条目进静态层（`tier='hot'`），原料置 `superseded`；
//!        · `keep=garbage` → 垃圾：原料直接 `archived`（用户原话「消化不了就当拉屎拉掉」）。
//!      **源条目都不真删**（只改 status），audit 留痕，随时可回。
//!
//! ⚠️ 一个必须保留的门禁（用户 2026-11-03 纠正过）：
//!    **"放进哪个类目"是 Lead 的决定，不是子代理的**。子代理只负责把料嚼碎、
//!    给出草稿；落哪一层 / 哪个类目 / 什么标题，由 Lead 验收时拍板。
//!    ⇒ `keep != garbage` 时**必须显式给 `category`**，不给就 400 ——
//!      不许默认成 `event_kind`（那会 400），也不许默认成「方法论」
//!      （那变成"系统替 Lead 决定"）。两样都不对。

use rusqlite::{params, Connection};
use serde_json::{json, Value};

use crate::lifecycle::{self, LifecycleCfg};

/// `/buffer` 的总览与明细。
///
/// 判据一律走 `lifecycle::realtime_sunk`（**实时**热度，不是 `heat_pct` 那个静态值）。
/// ⚠️ 直接写 `heat_pct < sinkPct` 会恒回 0 条 —— 旧 Node 踩过，实测全库
///    `heat_pct` 最小 40，而同一时刻实时值 <30 的有 291 条。
pub fn buffer_view(
    db: &Connection,
    ws: &str,
    kind: &str,
    limit: usize,
    all: bool,
    now: i64,
) -> Value {
    buffer_view_with_cfg(db, ws, kind, limit, all, now, &LifecycleCfg::default())
}

pub fn buffer_view_with_cfg(
    db: &Connection,
    ws: &str,
    kind: &str,
    limit: usize,
    all: bool,
    now: i64,
    cfg: &LifecycleCfg,
) -> Value {
    let sink_pct = cfg.sink_pct;
    let sunk = lifecycle::realtime_sunk(db, now, sink_pct, cfg.half_life_hours, true, true);

    // 总览：分组计数（子代理先看这个，决定一次消化哪一桶）
    if ws.is_empty() && kind.is_empty() && !all {
        let mut map: std::collections::BTreeMap<(String, String), (usize, Option<i64>, Option<i64>)> =
            std::collections::BTreeMap::new();
        for it in &sunk {
            let key = (it.workspace.clone(), it.kind.clone());
            let e = map.entry(key).or_insert((0, None, None));
            e.0 += 1;
            if let Some(at) = it.event_at {
                if e.1.map(|x| at < x).unwrap_or(true) {
                    e.1 = Some(at);
                }
                if e.2.map(|x| at > x).unwrap_or(true) {
                    e.2 = Some(at);
                }
            }
        }
        let mut groups: Vec<Value> = map
            .into_iter()
            .map(|((w, k), (n, first, last))| {
                json!({
                    "workspace": if w.is_empty() { "(空)" } else { w.as_str() },
                    "kind": if k.is_empty() { "(空)" } else { k.as_str() },
                    "n": n,
                    "first_at": first,
                    "last_at": last,
                })
            })
            .collect();
        // n 大的在前（子代理先挑最大那桶）
        groups.sort_by(|a, b| {
            b.get("n")
                .and_then(|x| x.as_u64())
                .unwrap_or(0)
                .cmp(&a.get("n").and_then(|x| x.as_u64()).unwrap_or(0))
        });
        let total: usize = sunk.len();
        return json!({
            "ok": true,
            "total": total,
            "sinkPct": sink_pct,
            "full": total >= cfg.refine_note_count,
            "need": cfg.refine_note_count,
            "groups": groups,
            "howto": "先挑一组（n 最大的那组）→ 带 ?ws=&kind= 再请求一次拿正文 → 交给子代理消化。",
        });
    }

    // 明细：某一桶的全部正文。
    //
    // ⚠️ 按 `event_at` **正序**（早的在前）—— 消化要看"事情怎么一步步发生的"。
    //    倒序是"最近在干什么"用的，这里不能照抄 pool 的排法。
    let mut list: Vec<_> = sunk
        .into_iter()
        .filter(|it| (ws.is_empty() || it.workspace == ws) && (kind.is_empty() || it.kind == kind))
        .collect();
    list.sort_by(|a, b| {
        a.event_at
            .unwrap_or(0)
            .cmp(&b.event_at.unwrap_or(0))
            .then_with(|| a.id.cmp(&b.id))
    });
    let items: Vec<Value> = list
        .into_iter()
        .take(limit)
        .map(|it| {
            json!({
                "id": it.id,
                "workspace": it.workspace,
                "kind": it.kind,
                "body": it.body,
                "event_at": it.event_at,
                "heat": it.heat,
            })
        })
        .collect();

    json!({
        "ok": true,
        "count": items.len(),
        "workspace": if ws.is_empty() { Value::Null } else { json!(ws) },
        "kind": if kind.is_empty() { Value::Null } else { json!(kind) },
        "sinkPct": sink_pct,
        "items": items,
        "ask": "这一桶是同一件事的一串记录。请判断：能抽出规律 → 给一条≤40字祈使句；只是具体事件 → 合并成一段按时间叙述。输出 JSON：{kind:\"rule\"|\"event\", title, body, covers:[ids], drop:[ids], why}",
    })
}

/// `/buffer/digested` 的干跑预览（`dryRun` 不为 false 时）
pub fn digest_preview(ids: &[i64], keep: &str, body: &Value) -> Value {
    let body_chars = body
        .get("body")
        .and_then(|v| v.as_str())
        .map(|s| s.chars().count())
        .unwrap_or(0);
    json!({
        "dryRun": true,
        "keep": keep,
        "ids": ids,
        "wouldWrite": if keep == "garbage" {
            Value::Null
        } else {
            json!({
                "title": body.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                "category": body
                    .get("category")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("(缺，真做会 400)"),
                "bodyChars": body_chars,
            })
        },
        "wouldMark": {
            "source": if keep == "garbage" { "archived" } else { "superseded" },
            "ids": ids,
        },
        "note": "预览。要真做请再发一次并带 dryRun:false",
    })
}

/// 校验下载能不能真做。返回 `Err((状态码, 回执))` 表示该拒。
///
/// ⚠️⚠️ `dry` 是**必须传**的，不是可选：
///    旧 Node 的门禁分两段 —— `ids`/`keep`/条数这三样**预览时也查**
///    （因为查的是"你给的东西本身对不对"），而**类目门禁只在真做时查**
///    （预览的 `wouldWrite.category` 里就明写着 `(缺，真做会 400)`）。
///
///    第一版我把类目校验也放进了预览，结果 `keep=rule` 不给 category 时
///    我回 400、Node 回 200 —— 两版行为不一致，前端按 Node 写的会踩空。
pub fn validate_digest(
    db: &Connection,
    ids: &[i64],
    keep: &str,
    body: &Value,
    dry: bool,
) -> Result<(), (u16, Value)> {
    if ids.is_empty() {
        return Err((400, json!({ "ok": false, "error": "ids 不能为空" })));
    }
    if !["rule", "event", "garbage"].contains(&keep) {
        return Err((
            400,
            json!({ "ok": false, "error": "keep 只能是 rule / event / garbage" }),
        ));
    }
    // 按 id 查，条数必须对得上（少了说明 id 给错了）——这条预览时也查
    let found: usize = {
        let placeholders = vec!["?"; ids.len()].join(",");
        let sql = format!("SELECT COUNT(*) FROM items WHERE id IN ({placeholders})");
        db.query_row(&sql, rusqlite::params_from_iter(ids.iter()), |r| r.get::<_, i64>(0))
            .unwrap_or(0) as usize
    };
    if found != ids.len() {
        return Err((
            400,
            json!({ "ok": false, "error": format!("按 id 只找到 {found} 条（给了 {} 个）", ids.len()) }),
        ));
    }

    // ⚠️ 预览就到此为止 —— 类目门禁留给真做那一步（见函数头）
    if dry {
        return Ok(());
    }

    if keep != "garbage" {
        // ⚠️ 这道门禁是用户定的：类目由 Lead 拍板，不许子代理自己定、也不许系统给默认值。
        let cat = body
            .get("category")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .unwrap_or("");
        if cat.is_empty() {
            let existing: Vec<String> = db
                .prepare("SELECT name FROM categories ORDER BY name")
                .ok()
                .and_then(|mut s| {
                    s.query_map([], |r| r.get::<_, String>(0))
                        .ok()
                        .map(|it| it.flatten().collect())
                })
                .unwrap_or_default();
            return Err((
                400,
                json!({
                    "ok": false,
                    "error": "缺 category —— 「放进哪个类目」必须由 Lead 显式决定，不许子代理自己定。",
                    "hint": "先跑 mem3.mjs list categories 看现有类目；类目不存在要显式传 createCategory:true 并说明为什么新建。",
                    "existingCategories": existing,
                }),
            ));
        }
        let exists: bool = db
            .query_row("SELECT 1 FROM categories WHERE name=?", params![cat], |_| Ok(true))
            .unwrap_or(false);
        if !exists && body.get("createCategory").and_then(|v| v.as_bool()) != Some(true) {
            return Err((
                400,
                json!({
                    "ok": false,
                    "error": format!("类目「{cat}」不存在。要新建请显式传 createCategory: true。"),
                }),
            ));
        }
    }
    Ok(())
}

/// 真做：写新条目 + 把源条目改状态 + 连链。
///
/// 返回 `(新条目 id, 已处置的源 id 列表)`。
///
/// ⚠️ 源条目**都不真删**，只改 status。
/// ⚠️ 单条失败不影响其它（旧 Node 也是每条各自 try）。
pub fn apply_digest(
    db: &Connection,
    ids: &[i64],
    keep: &str,
    body: &Value,
    now: i64,
) -> Result<(Option<i64>, Vec<i64>), String> {
    db.execute_batch("BEGIN IMMEDIATE")
        .map_err(|e| format!("开启消化事务失败：{e}"))?;
    let res = apply_digest_in_tx(db, ids, keep, body, now);
    match res {
        Ok(val) => {
            if let Err(e) = db.execute_batch("COMMIT") {
                let _ = db.execute_batch("ROLLBACK");
                return Err(format!("提交消化事务失败：{e}"));
            }
            Ok(val)
        }
        Err(err) => {
            let _ = db.execute_batch("ROLLBACK");
            Err(err)
        }
    }
}

fn apply_digest_in_tx(
    db: &Connection,
    ids: &[i64],
    keep: &str,
    body: &Value,
    now: i64,
) -> Result<(Option<i64>, Vec<i64>), String> {
    let mut new_id: Option<i64> = None;

    if keep != "garbage" {
        let cat = body
            .get("category")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let title: String = body
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .chars()
            .take(120)
            .collect();
        let text = body.get("body").and_then(|v| v.as_str()).unwrap_or("");
        let by = body.get("by").and_then(|v| v.as_str()).unwrap_or("lead");
        let note = format!(
            "消化 {} 条：{}",
            ids.len(),
            ids.iter().map(|i| format!("#{i}")).collect::<Vec<_>>().join(", ")
        );

        // rule → 永久层（每轮注入）；event → 静态层（hot）
        let inject_kind = if keep == "rule" { "always" } else { "none" };
        let tier = if keep == "rule" { "dynamic" } else { "hot" };
        let rel = format!("digest-{}-{}", by, now);

        db.execute(
            "INSERT INTO items (rel, title, category, tag, mtime, summary, summary_head, body,
                                status, version, source, domain, workspace_key, indexed_at,
                                author_id, author_name, inject_kind, importance, pinned, tier,
                                track, scope, agent_key)
             VALUES (?1,?2,?3,'常规',?4,?2,?2,?5,'active',1,?6,'memory','',?7,?8,NULL,?9,3,0,?10,'agent','user-global','')",
            params![
                rel,
                title,
                cat,
                chrono::Utc::now().format("%Y-%m-%d").to_string(),
                text,
                "digest",
                now,
                by,
                inject_kind,
                tier
            ],
        )
        .map_err(|e| format!("写新条目失败：{e}"))?;
        let new_id_val = db.last_insert_rowid();
        new_id = Some(new_id_val);
        // 变更审计 create（旧 Node buffer/digested 走 saveItem ⇒ auditWrite(create)）
        crate::audit::audit_write(
            db,
            by,
            new_id_val,
            "create",
            &["create".to_string()],
            None,
            Some(&crate::audit::snapshot_row(Some(text), Some(&title))),
            Some(1),
            Some(&note),
        );

        // ⚠️ 类目不存在且显式要求新建 ⇒ **写成功之后**才补 categories 行。
        //    先写条目再补行 ⇒ 条目写失败时不会留下空类目。
        //    seq 取 MAX+1（编号一旦定了不许重排）。
        let exists: bool = db
            .query_row("SELECT 1 FROM categories WHERE name=?", params![cat], |_| Ok(true))
            .unwrap_or(false);
        if !exists && body.get("createCategory").and_then(|v| v.as_bool()) == Some(true) {
            let next_seq: i64 = db
                .query_row("SELECT COALESCE(MAX(seq),0) FROM categories", [], |r| r.get(0))
                .unwrap_or(0)
                + 1;
            let cat_note = body
                .get("categoryNote")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| {
                    format!(
                        "（{} 消化落库时新建）",
                        chrono::Local::now().format("%Y/%m/%d")
                    )
                });
            db.execute(
                "INSERT INTO categories (seq, name, description, created_at) VALUES (?1,?2,?3,?4)",
                params![next_seq, cat, cat_note, now],
            )
            .map_err(|e| format!("新建类目失败：{e}"))?;
            // 事件流水（表结构 `events(ts, type, payload)`，生产库实测）
            db.execute(
                "INSERT INTO events (ts, type, payload) VALUES (?1,'category',?2)",
                params![
                    now,
                    json!({ "name": cat, "seq": next_seq, "why": "buffer/digested createCategory" })
                        .to_string()
                ],
            )
            .map_err(|e| format!("写类目事件失败：{e}"))?;
        }
        let _ = note;
    }

    // 改源条目状态（都不真删）
    let mut done = Vec::new();
    for &id in ids {
        let sql = if keep == "garbage" {
            "UPDATE items SET status = 'archived' WHERE id = ?"
        } else {
            "UPDATE items SET status = 'superseded' WHERE id = ?"
        };
        db.execute(sql, params![id])
            .map_err(|e| format!("更新源条目 #{id} 状态失败：{e}"))?;
        // 源条目状态变更的审计（旧 Node buffer/digested 走 editItem(status) ⇒ audit 'status'）
        let row = db
            .query_row(
                "SELECT COALESCE(body,''), COALESCE(summary,''), version FROM items WHERE id = ?",
                params![id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)),
            )
            .ok();
        let (body_s, summary_s, ver) = row.unwrap_or((String::new(), String::new(), 1));
        let target_status = if keep == "garbage" { "archived" } else { "superseded" };
        crate::audit::audit_write(
            db,
            body.get("by").and_then(|v| v.as_str()).unwrap_or("lead"),
            id,
            "status",
            &[format!("status→{target_status}")],
            Some(&crate::audit::snapshot_row(Some(&body_s), Some(&summary_s))),
            Some(&crate::audit::snapshot_row(Some(&body_s), Some(&summary_s))),
            Some(ver),
            new_id.map(|n| format!("并入 #{n}")).as_deref(),
        );
        done.push(id);
    }

    // 连链：新条目 ↔ 各源条目
    //
    // ⚠️ `links` 的真实列名是 `(src, dst, kind, created_at)`，
    //    **不是** `(from_id, to_id, ...)` —— 生产库 `sqlite_master` 实测。
    if let Some(nid) = new_id {
        let kind = if keep == "rule" { "abstract_of" } else { "same_incident" };
        for &src in &done {
            db.execute(
                "INSERT OR IGNORE INTO links (src, dst, kind, created_at) VALUES (?1,?2,?3,?4)",
                params![nid, src, kind, now],
            )
            .map_err(|e| format!("写关联链失败：{e}"))?;
        }
    }

    // 活动流水 digest（旧 Node：`logEventAs(db,'digest',{keep,ids,target:newId})`）
    // 2026-12-14 补回：旧版消化完成会写这条 events；它是「有效小时」来源之一。
    db.execute(
        "INSERT INTO events (ts, type, payload) VALUES (?1, 'digest', ?2)",
        params![
            now,
            json!({
                "keep": keep,
                "ids": done,
                "target": new_id,
                "who": body.get("by").and_then(|v| v.as_str()).unwrap_or("lead"),
            })
            .to_string()
        ],
    )
    .map_err(|e| format!("写消化事件失败：{e}"))?;

    Ok((new_id, done))
}

#[cfg(test)]
mod digest_tx_tests {
    use super::*;
    use crate::db::open_sqlite;
    use tempfile::TempDir;

    #[test]
    fn apply_digest_rolls_back_all_writes_on_events_failure() {
        let tmp = TempDir::new().unwrap();
        let db = open_sqlite(&tmp.path().join("mem.db")).unwrap();
        db.execute(
            "INSERT INTO items (id, rel, title, category, body, summary, status, version, indexed_at)
             VALUES (10, 'pool-10', '源条目', '池', '正文', '摘要', 'active', 1, 100)",
            [],
        )
        .unwrap();
        db.execute(
            "CREATE TRIGGER fail_digest_event BEFORE INSERT ON events
             WHEN NEW.type = 'digest'
             BEGIN SELECT RAISE(ABORT, 'injected_digest_event_fail'); END;",
            [],
        )
        .unwrap();

        let body = json!({
            "category": "规则",
            "title": "新规则",
            "body": "正文",
            "by": "qa",
            "createCategory": true
        });
        let err = apply_digest(&db, &[10], "rule", &body, 200).unwrap_err();
        assert!(err.contains("写消化事件失败"), "unexpected err: {err}");

        let total_items: i64 = db.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0)).unwrap();
        let src_status: String = db
            .query_row("SELECT status FROM items WHERE id=10", [], |r| r.get(0))
            .unwrap();
        let cat_cnt: i64 = db
            .query_row("SELECT COUNT(*) FROM categories WHERE name='规则'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(total_items, 1, "失败回滚后不应残留新条目");
        assert_eq!(src_status, "active", "失败回滚后源条目状态必须保持 active");
        assert_eq!(cat_cnt, 0, "失败回滚后不应残留新建类目");
    }
}
