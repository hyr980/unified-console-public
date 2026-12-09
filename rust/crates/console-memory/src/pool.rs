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
    half_life_hours: f64,
) -> Value {
    let ws = workspace.map(norm_workspace).filter(|s| !s.is_empty());
    let k = kind.and_then(norm_kind);
    let q_low = q.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
    // ⚠️ 2026-12-09 放开：原先 clamp(1,200) 把竞争档截到 200 条，而库里实测有 447 条
    //    ⇒ 有 247 条前端根本拿不到、页面上看不到。老大要求「后端有多少前端就显示多少，
    //    不要假数据或没显示全」，所以这里不再截断：limit 只作为「至少 1 条」的下限，
    //    上限交给调用方（前端不传就全给）。
    let lim = limit.max(1);

    // ⚠️ 2026-12-09 改：原先的 SQL 硬写 `COALESCE(h.heat_pct,60.0) >= 30.0` ——
    //    ① 阈值写死 30，老大在设置里调「沉降红线」对 /pool 完全无效；
    //    ② 用的是静态 heat_pct，而「凉没凉」要看实时衰减值（lifecycle.rs 的 SunkRow
    //       注释：直接写 heat_pct < sinkPct 恒回 0 条，实测全库 heat_pct 最小 40）。
    //    结果就是前端「红线警示区」一条都列不出来。
    //    现在改用 pool_rows_realtime：全量返回 + 实时热度，阈值切分交给前端
    //    （前端本来就按 runtimeMetrics.sinkPct 自己分 highHeatPool / lowHeatPool）。
    let now = Utc::now().timestamp_millis();
    let rows = crate::lifecycle::pool_rows_realtime(db, now, half_life_hours);

    let mut out = Vec::new();
    for (id, r_ws, r_kind, event_at, body, mtime, aid, aname, heat) in rows {
        if let Some(ref want_ws) = ws {
            if &r_ws != want_ws && r_ws != WS_ANY {
                continue;
            }
        }
        if let Some(want_k) = k {
            if r_kind != want_k {
                continue;
            }
        }
        if let Some(ref needle) = q_low {
            if !body.to_lowercase().contains(needle) {
                continue;
            }
        }
        let _ = db.execute(
            "UPDATE heat SET heat_pct = MIN(100.0, COALESCE(heat_pct, 60.0) + ?) WHERE item_id = ?",
            params![POOL_HEAL_DELTA, id],
        );
        out.push(json!({
            "id": id,
            "workspace": r_ws,
            "kind": r_kind,
            "eventAt": event_at,
            "body": body,
            "mtime": mtime,
            "authorId": aid,
            "authorName": aname,
            "heatPct": heat,
        }));
        if out.len() >= lim {
            break;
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
