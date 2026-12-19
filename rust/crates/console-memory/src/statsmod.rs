//! 统计与清单：`/stats`、`/agents`、`/pool/stats`。
//!
//! ⚠️ 2026-12-06 新增。这三个原来要么回的是别的东西（`/stats` 回成了 health），
//!    要么只有一个 `total`（`/pool/stats`），要么是空的（`/agents` 回 `[]`）。
//!    正本分别是 `lib/db.mjs:412`、`index.mjs` 的 `/agents`、`lib/pool.mjs`。

use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::Path;

/// `/stats` 的统计部分（正本 `db.mjs:412-429`）。
///
/// ⭐ 为什么要分这么细（正本原话）：「补充状态分档：导出/检索都只算非归档的，
///    报总数不给归档数会让人对不上账」。
///    `memoryActive` 是"导出 memory 域时的对账数"——测试与外部核对都用这个。
pub fn db_stats(db: &Connection) -> Value {
    let count = |sql: &str| -> i64 { db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap_or(0) };
    let items = count("SELECT COUNT(*) FROM items");
    let vectors = count("SELECT COUNT(*) FROM vectors");
    let categories = count("SELECT COUNT(DISTINCT category) FROM items");
    let archived = count("SELECT COUNT(*) FROM items WHERE status = 'archived'");
    let superseded = count("SELECT COUNT(*) FROM items WHERE status = 'superseded'");
    let handover = count("SELECT COUNT(*) FROM items WHERE COALESCE(domain,'memory')='handover'");
    let mem_archived = count(
        "SELECT COUNT(*) FROM items WHERE status='archived' AND COALESCE(domain,'memory')='memory'",
    );

    json!({
        "items": items,
        "vectors": vectors,
        "categories": categories,
        "archived": archived,
        "superseded": superseded,
        // ⚠️ `active` = 总数 − 归档（**不是**直接数 `status='active'`）——
        //    因为还有 `superseded` 那些也算"在用"，正本就是这么算的
        "active": items - archived,
        "handover": handover,
        "memory": items - handover,
        "memoryActive": items - handover - mem_archived,
    })
}

/// 库文件大小（MB，保留 1 位小数）
pub fn db_size_mb(path: &Path) -> f64 {
    std::fs::metadata(path)
        .map(|m| ((m.len() as f64 / 1048576.0) * 10.0).round() / 10.0)
        .unwrap_or(0.0)
}

/// `/agents` —— 列出所有 agent 桶。
///
/// 正本的形状：`{ ok, default, agents: [{id, db, existed, injectBudget, injectBudgetSource}] }`
///
/// ⚠️ `injectBudgetSource` 有两个值：`'default'`（没设过，用 8000）／`'settings'`（设过）。
///    界面上要能区分"我没设过"和"我设成了 8000"。
pub fn list_agents(memory_dir: &Path, default_agent: &str) -> Value {
    let mut agents: Vec<Value> = Vec::new();

    // ① 默认 agent 的库在 `<memory>/agent.db`（老位置，单文件）
    let default_db = memory_dir.join("agent.db");
    agents.push(json!({
        "id": default_agent,
        "db": default_db.to_string_lossy(),
        "existed": default_db.exists(),
        "injectBudget": read_budget(&default_db, default_agent).0,
        "injectBudgetSource": read_budget(&default_db, default_agent).1,
    }));

    // ② 其余 agent 在 `<memory>/agents/<id>.db`
    if let Ok(rd) = std::fs::read_dir(memory_dir.join("agents")) {
        let mut others: Vec<(String, std::path::PathBuf)> = rd
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if p.extension().and_then(|s| s.to_str()) != Some("db") {
                    return None;
                }
                let id = p.file_stem()?.to_str()?.to_string();
                Some((id, p))
            })
            .collect();
        others.sort_by(|a, b| a.0.cmp(&b.0));
        for (id, p) in others {
            if id == default_agent {
                continue;
            }
            let (budget, source) = read_budget(&p, &id);
            agents.push(json!({
                "id": id,
                "db": p.to_string_lossy(),
                "existed": true,
                "injectBudget": budget,
                "injectBudgetSource": source,
            }));
        }
    }

    json!({
        "ok": true,
        "default": default_agent,
        "agents": agents,
    })
}

/// 读某个 agent 的注入预算（`settings` 表里的 `inject_budget`）。
///
/// 返回 `(预算, 来源)`；来源 `'default'` 表示没设过（用 8000）。
fn read_budget(db_path: &Path, _agent: &str) -> (i64, &'static str) {
    const DEFAULT_BUDGET: i64 = 8000;
    if !db_path.exists() {
        return (DEFAULT_BUDGET, "default");
    }
    let Ok(c) = Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    else {
        return (DEFAULT_BUDGET, "default");
    };
    // 表可能不存在（老库），查不到就当默认；优先读新键 `inject_budget_chars`，兼容老键 `inject_budget`
    let v: Option<i64> = c
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM settings WHERE key = 'inject_budget_chars'",
            [],
            |r| r.get(0),
        )
        .ok()
        .or_else(|| {
            c.query_row(
                "SELECT CAST(value AS INTEGER) FROM settings WHERE key = 'inject_budget'",
                [],
                |r| r.get(0),
            )
            .ok()
        });
    match v {
        Some(n) if n > 0 => (n, "settings"),
        _ => (DEFAULT_BUDGET, "default"),
    }
}

/// `/pool/stats` —— 竞争档的分布统计。
///
/// 正本形状：`{ ok, total, formatted, legacy, byKind: [{code,label,n}], byWorkspace:
///             [{workspace,n}], kinds: {...} }`
///
/// ⚠️ `formatted` vs `legacy` 是把池子条目分成"格式规整的"和"老格式的"——
///    判据是 `event_kind` 非空（规整）与为空（老格式）。
pub fn pool_stats(db: &Connection) -> Value {
    // 池子 = `origin='pool'` 的条目
    let total: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM items WHERE COALESCE(origin,'')='pool' AND status != 'archived'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);

    // 规整：event_kind 非空
    let formatted: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM items
             WHERE COALESCE(origin,'')='pool' AND status != 'archived'
               AND event_kind IS NOT NULL AND event_kind != ''",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let legacy = total - formatted;

    // byKind：按 event_kind 分组计数（label 用中文，与正本的表一致）
    let label_of = |code: &str| -> &'static str {
        match code {
            "pitfall" => "坑",
            "fact" => "事实",
            "work" => "干活",
            "todo" => "待办",
            "rule" => "规则",
            "said" => "他说过的话",
            _ => "其他",
        }
    };
    let mut by_kind: Vec<(String, i64)> = db
        .prepare(
            "SELECT COALESCE(event_kind,''), COUNT(*) FROM items
             WHERE COALESCE(origin,'')='pool' AND status != 'archived'
             GROUP BY COALESCE(event_kind,'')",
        )
        .ok()
        .and_then(|mut s| {
            s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
                .ok()
                .map(|it| it.flatten().collect())
        })
        .unwrap_or_default();
    by_kind.sort_by(|a, b| b.1.cmp(&a.1));
    let by_kind_json: Vec<Value> = by_kind
        .iter()
        .filter(|(k, _)| !k.is_empty())
        .map(|(k, n)| json!({ "code": k, "label": label_of(k), "n": n }))
        .collect();

    // byWorkspace：按工作区分组
    let mut by_ws: Vec<(String, i64)> = db
        .prepare(
            "SELECT COALESCE(NULLIF(workspace_key,''),'通用'), COUNT(*) FROM items
             WHERE COALESCE(origin,'')='pool' AND status != 'archived'
             GROUP BY COALESCE(NULLIF(workspace_key,''),'通用')",
        )
        .ok()
        .and_then(|mut s| {
            s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
                .ok()
                .map(|it| it.flatten().collect())
        })
        .unwrap_or_default();
    by_ws.sort_by(|a, b| b.1.cmp(&a.1));
    let by_ws_json: Vec<Value> = by_ws
        .iter()
        .map(|(w, n)| json!({ "workspace": w, "n": n }))
        .collect();

    // `kinds`：可用 kind 的清单（给前端做筛选下拉用）
    let kinds: Value = {
        let mut m = serde_json::Map::new();
        for code in ["pitfall", "fact", "work", "todo", "rule", "said"] {
            m.insert(code.to_string(), json!(label_of(code)));
        }
        Value::Object(m)
    };

    json!({
        "ok": true,
        "total": total,
        "formatted": formatted,
        "legacy": legacy,
        "byKind": by_kind_json,
        "byWorkspace": by_ws_json,
        "kinds": kinds,
    })
}

/// `/emotion2/state` 的身份守卫。
///
/// ⚠️ 正本要求：**情绪要有主人** —— 要么带 `x-mem3-agent`（自己的），
///    要么用 `?agent=` 加内部凭条（看/管别人的）。
///    我的实现原来没有这道 ⇒ 没身份时用默认 agent 回了一堆零值，
///    看起来像"情绪状态正常"，其实根本没读到谁的。
pub fn require_emotion_identity(
    header_agent: Option<&str>,
    query_agent: Option<&str>,
    internal_ok: bool,
) -> Result<String, (u16, Value)> {
    if let Some(a) = header_agent.filter(|s| !s.trim().is_empty()) {
        return Ok(a.trim().to_string());
    }
    if let Some(a) = query_agent.filter(|s| !s.trim().is_empty()) {
        if internal_ok {
            return Ok(a.trim().to_string());
        }
        return Err((
            403,
            json!({
                "ok": false,
                "code": "internal-required",
                "error": "用 ?agent= 看别人的情绪要带内部凭条（x-console-internal）",
            }),
        ));
    }
    Err((
        400,
        json!({
            "ok": false,
            "code": "no-identity",
            "error": "情绪要有主人：要么带 x-mem3-agent（自己的），要么用 ?agent= 加内部凭条（看/管别人的）",
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memdb() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE items (
                id INTEGER PRIMARY KEY, category TEXT DEFAULT '通用',
                status TEXT DEFAULT 'active', domain TEXT DEFAULT 'memory',
                origin TEXT, event_kind TEXT, workspace_key TEXT
            );
            CREATE TABLE vectors (item_id INTEGER PRIMARY KEY, dim INTEGER, vec BLOB);
            CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);",
        )
        .unwrap();
        c
    }

    #[test]
    fn stats的账要对得上() {
        let db = memdb();
        // 4 条：2 活跃记忆、1 归档记忆、1 交接
        db.execute("INSERT INTO items (id,category,status,domain) VALUES (1,'A','active','memory')", []).unwrap();
        db.execute("INSERT INTO items (id,category,status,domain) VALUES (2,'A','active','memory')", []).unwrap();
        db.execute("INSERT INTO items (id,category,status,domain) VALUES (3,'A','archived','memory')", []).unwrap();
        db.execute("INSERT INTO items (id,category,status,domain) VALUES (4,'B','active','handover')", []).unwrap();

        let s = db_stats(&db);
        assert_eq!(s["items"], 4);
        assert_eq!(s["archived"], 1);
        // ⚠️ active = 总数 − 归档 = 3（不是直接数 status='active'，那只有 3 也对，
        //    但语义不同：superseded 也算 active）
        assert_eq!(s["active"], 3);
        assert_eq!(s["handover"], 1);
        assert_eq!(s["memory"], 3);
        // memoryActive = 总数 − 交接 − 归档的记忆 = 4 - 1 - 1 = 2
        assert_eq!(s["memoryActive"], 2, "对账数不对：{s}");
    }

    #[test]
    fn superseded也算active() {
        // ⚠️ 这条钉住 `active = items - archived` 这个口径
        let db = memdb();
        db.execute("INSERT INTO items (id,status) VALUES (1,'active')", []).unwrap();
        db.execute("INSERT INTO items (id,status) VALUES (2,'superseded')", []).unwrap();
        db.execute("INSERT INTO items (id,status) VALUES (3,'archived')", []).unwrap();

        let s = db_stats(&db);
        assert_eq!(s["active"], 2, "superseded 应当也算 active：{s}");
        assert_eq!(s["superseded"], 1);
    }

    #[test]
    fn 池子统计分规整与老格式() {
        let db = memdb();
        // 2 条规整（event_kind 有值）
        db.execute("INSERT INTO items (id,origin,event_kind,workspace_key) VALUES (1,'pool','pitfall','ws-a')", []).unwrap();
        db.execute("INSERT INTO items (id,origin,event_kind,workspace_key) VALUES (2,'pool','fact','ws-a')", []).unwrap();
        // 1 条老格式（event_kind 空）
        db.execute("INSERT INTO items (id,origin,event_kind) VALUES (3,'pool',NULL)", []).unwrap();
        // 1 条不是池子
        db.execute("INSERT INTO items (id,origin) VALUES (4,NULL)", []).unwrap();

        let s = pool_stats(&db);
        assert_eq!(s["total"], 3, "只数池子：{s}");
        assert_eq!(s["formatted"], 2);
        assert_eq!(s["legacy"], 1, "event_kind 空的算老格式");
        let by_kind = s["byKind"].as_array().unwrap();
        assert_eq!(by_kind.len(), 2, "应当有两个 kind：{by_kind:?}");
        // label 要是中文
        assert!(
            by_kind.iter().any(|k| k["label"] == "坑"),
            "label 应当是中文：{by_kind:?}"
        );
        let by_ws = s["byWorkspace"].as_array().unwrap();
        assert!(
            by_ws.iter().any(|w| w["workspace"] == "通用"),
            "空工作区应当归到「通用」：{by_ws:?}"
        );
    }

    #[test]
    fn agent列表带默认那个() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mem = tmp.path();
        std::fs::create_dir_all(mem.join("agents")).unwrap();
        // 默认 agent 的库
        Connection::open(mem.join("agent.db")).unwrap();
        // 两个具名 agent
        for id in ["codex", "dot"] {
            Connection::open(mem.join("agents").join(format!("{id}.db"))).unwrap();
        }

        let r = list_agents(mem, "unclaimed");
        assert_eq!(r["ok"], true);
        assert_eq!(r["default"], "unclaimed");
        let agents = r["agents"].as_array().unwrap();
        assert_eq!(agents.len(), 3, "应当是默认 + 2 个：{agents:?}");
        assert_eq!(agents[0]["id"], "unclaimed");
        // 没设过预算 ⇒ default + 8000
        assert_eq!(agents[0]["injectBudget"], 8000);
        assert_eq!(agents[0]["injectBudgetSource"], "default");
    }

    #[test]
    fn 身份守卫三种情况() {
        // 带请求头 ⇒ 过
        assert_eq!(
            require_emotion_identity(Some("fish"), None, false).unwrap(),
            "fish"
        );
        // ?agent= 但没内部凭条 ⇒ 403
        let e = require_emotion_identity(None, Some("codex"), false).unwrap_err();
        assert_eq!(e.0, 403, "应当 403");
        assert_eq!(e.1["code"], "internal-required");
        // ?agent= 有内部凭条 ⇒ 过
        assert_eq!(
            require_emotion_identity(None, Some("codex"), true).unwrap(),
            "codex"
        );
        // 什么都没有 ⇒ 400
        let e = require_emotion_identity(None, None, false).unwrap_err();
        assert_eq!(e.0, 400);
        assert_eq!(e.1["code"], "no-identity");
        assert!(
            e.1["error"].as_str().unwrap().contains("情绪要有主人"),
            "文案不对：{e:?}"
        );
    }
}
