use chrono::{Local, Utc};
use rand::Rng;
use rusqlite::{params, Connection};
use serde_json::{json, Value};

pub const POOL_CATEGORY: &str = "竞争档";
pub const WS_ANY: &str = "通用";
pub const POOL_HEAL_DELTA: f64 = 3.0;
pub const POOL_INIT_ANY: f64 = 70.0;
pub const POOL_INIT_FALLBACK: f64 = 60.0;

pub fn norm_workspace(raw: &str) -> String {
    let v = raw.trim();
    if v.is_empty() {
        return String::new();
    }
    if matches!(v, "通用" | "全球" | "global" | "*") {
        return WS_ANY.to_string();
    }
    let mut s = v.replace('\\', "/");
    while s.ends_with('/') && s.len() > 1 {
        s.pop();
    }
    s.to_lowercase()
}

pub fn norm_kind(raw: &str) -> Option<&'static str> {
    match raw.trim().to_lowercase().as_str() {
        "rule" | "规则" => Some("rule"),
        "pitfall" | "坑" => Some("pitfall"),
        "fact" | "事实" => Some("fact"),
        "todo" | "待办" => Some("todo"),
        "work" | "干活" => Some("work"),
        "said" | "他说过的话" => Some("said"),
        _ => None,
    }
}

pub fn pool_init_pct(ws: &str) -> f64 {
    if ws == WS_ANY {
        POOL_INIT_ANY
    } else {
        POOL_INIT_FALLBACK
    }
}

fn ensure_pool_category(db: &Connection) {
    let has: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM categories WHERE name = ?",
            params![POOL_CATEGORY],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if has == 0 {
        let _ = db.execute(
            "INSERT INTO categories (name, description, created_at) VALUES (?,?,?)",
            params![
                POOL_CATEGORY,
                "竞争档：短期记忆池（工作区＋事件类别＋正文，无标题）",
                Utc::now().timestamp_millis()
            ],
        );
    }
}

/// Write a short-term competing pool entry.
/// CRITICAL: `author_id` and `author_name` MUST come ONLY from HTTP identity headers, NEVER from body!
pub fn pool_write(
    db: &Connection,
    workspace: &str,
    kind: &str,
    body: &str,
    by: &str,
    dry_run: bool,
    author_id: Option<&str>,
    author_name: Option<&str>,
) -> Value {
    let ws = norm_workspace(workspace);
    let Some(k) = norm_kind(kind) else {
        return json!({
            "ok": false,
            "error": "事件类别必填且必须是六种之一。可选：rule=规则、pitfall=坑、fact=事实、todo=待办、work=干活、said=他说过的话"
        });
    };
    if ws.is_empty() {
        return json!({ "ok": false, "error": "工作区来源必填（跨工作区通用的写「通用」）" });
    }
    let text = body.trim();
    if text.is_empty() {
        return json!({ "ok": false, "error": "正文必填：竞争档没有标题，正文就是这条记忆的全部内容" });
    }

    let now_ms = Utc::now().timestamp_millis();
    let today = Local::now().format("%Y-%m-%d").to_string();
    let rnd: u32 = rand::thread_rng().gen();
    let rel = format!("pool://{ws}/{k}/{now_ms}-{rnd:08x}");
    let summary_head: String = text.chars().take(60).collect();
    let scope = if ws == WS_ANY { "user-global" } else { "workspace" };
    let aid = author_id.filter(|s| !s.is_empty());
    let aname = author_name.filter(|s| !s.is_empty());

    if dry_run {
        return json!({
            "ok": true,
            "dryRun": true,
            "workspace": ws,
            "kind": k,
            "body": text,
            "authorId": aid,
            "authorName": aname,
        });
    }

    ensure_pool_category(db);
    let res = db.execute(
        "INSERT INTO items (rel, title, category, tag, mtime, body, indexed_at, summary_head, status, version, source, track, scope, workspace_key, domain, importance, tier, inject_kind, origin, event_kind, event_at, author_id, author_name)
         VALUES (?,'',?,'常规',?,?,?,?,'active',1,?,'agent',?,?,'memory',3,'dynamic','none','pool',?,?,?,?)",
        params![
            rel, POOL_CATEGORY, today, text, now_ms, summary_head, by, scope, ws, k, now_ms, aid, aname
        ],
    );
    match res {
        Ok(_) => {
            let id = db.last_insert_rowid();
            let init_heat = pool_init_pct(&ws);
            let _ = db.execute(
                "INSERT OR REPLACE INTO heat (item_id, stability, difficulty, heat_pct, last_review, review_cnt, hits)
                 VALUES (?, 1.0, 5.0, ?, ?, 0, 0)",
                params![id, init_heat, now_ms],
            );
            json!({
                "ok": true,
                "id": id,
                "workspace": ws,
                "kind": k,
                "heatPct": init_heat,
                "authorId": aid,
                "authorName": aname,
            })
        }
        Err(e) => json!({ "ok": false, "error": e.to_string() }),
    }
}

pub fn pool_search(
    db: &Connection,
    workspace: Option<&str>,
    kind: Option<&str>,
    q: Option<&str>,
    limit: usize,
) -> Value {
    let ws = workspace.map(norm_workspace).filter(|s| !s.is_empty());
    let k = kind.and_then(norm_kind);
    let q_low = q.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
    let lim = limit.clamp(1, 200);

    let sql = r#"
        SELECT i.id, COALESCE(i.workspace_key,''), COALESCE(i.event_kind,''), COALESCE(i.event_at, i.indexed_at),
               COALESCE(i.body,''), COALESCE(i.mtime,''), i.author_id, i.author_name, COALESCE(h.heat_pct, 0.0)
        FROM items i
        LEFT JOIN heat h ON h.item_id = i.id
        WHERE i.status = 'active' AND i.event_kind IS NOT NULL AND COALESCE(h.heat_pct, 60.0) >= 30.0
        ORDER BY COALESCE(i.event_at, i.indexed_at) DESC, i.id DESC
    "#;
    let Ok(mut stmt) = db.prepare(sql) else {
        return json!({ "ok": true, "count": 0, "items": [] });
    };
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, f64>(8)?,
            ))
        })
        .ok();

    let mut out = Vec::new();
    if let Some(iter) = rows {
        for r in iter.flatten() {
            if let Some(ref want_ws) = ws {
                if &r.1 != want_ws && r.1 != WS_ANY {
                    continue;
                }
            }
            if let Some(want_k) = k {
                if r.2 != want_k {
                    continue;
                }
            }
            if let Some(ref needle) = q_low {
                if !r.4.to_lowercase().contains(needle) {
                    continue;
                }
            }
            let _ = db.execute(
                "UPDATE heat SET heat_pct = MIN(100.0, COALESCE(heat_pct, 60.0) + ?) WHERE item_id = ?",
                params![POOL_HEAL_DELTA, r.0],
            );
            out.push(json!({
                "id": r.0,
                "workspace": r.1,
                "kind": r.2,
                "eventAt": r.3,
                "body": r.4,
                "mtime": r.5,
                "authorId": r.6,
                "authorName": r.7,
                "heatPct": r.8,
            }));
            if out.len() >= lim {
                break;
            }
        }
    }
    json!({ "ok": true, "count": out.len(), "items": out })
}

pub fn pool_stats(db: &Connection) -> Value {
    let total: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM items WHERE status='active' AND event_kind IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    json!({ "ok": true, "total": total })
}
