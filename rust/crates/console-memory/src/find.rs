//! `/find` —— 融合检索（与 `/recall` 是**两个东西**）。
//!
//! ⚠️⚠️ 2026-12-06 新增。原来 `/find` 路由**直接指向 `handle_recall`** ——
//!    于是两者的文案、字段、排序全混在一起。而正本里它们是两套：
//!
//!    · `/recall`：给"注入"用的（简短、带 `<memory-recall>` 块）
//!    · `/find`  ：给"人搜东西"用的（带 tier 加权、双路加成 ★、一跳扩展、
//!                 沉底嫌疑、耗时统计）
//!
//! 正本＝`index.mjs` 的 `/find` 段。核心规则（说明书 6.1）：
//!   **分层只影响排序加权，不决定能不能被搜到** —— cold 排在后面，但仍在候选里。
//!
//! 加权：`score = base × BOOST[tier] × (两路都命中 ? 1.15 : 1)`
//!   `BOOST = { dynamic: 1.0, buffer: 0.95, hot: 0.9, cold: 0.8 }`
//!
//! ⚠️ 一跳扩展（说明书 6.4）：只扩**直接邻居**、上限 5 条、**绝不递归**。

use rusqlite::{params, Connection};
use serde_json::{json, Value};

/// 分层加权（正本 `BOOST`）
pub fn tier_boost(tier: &str) -> f64 {
    match tier {
        "dynamic" => 1.0,
        "buffer" => 0.95,
        "hot" => 0.9,
        "cold" => 0.8,
        // ⚠️ 认不出的 tier 按 0.8（正本的 `?? 0.8`）
        _ => 0.8,
    }
}

/// 给一批命中做分层加权 + 双路加成，并按分数重排。
///
/// 输入每项需要 `id` 与 `score`；会补上 `tier` / `roads` / `both` / `baseScore`。
pub fn apply_tier_boost(db: &Connection, hits: &mut [Value]) {
    if hits.is_empty() {
        return;
    }
    // 取 tier：分层只做排序加权
    let ids: Vec<i64> = hits
        .iter()
        .filter_map(|h| h.get("id").and_then(|v| v.as_i64()))
        .collect();
    let mut tiers: std::collections::HashMap<i64, String> = std::collections::HashMap::new();
    if !ids.is_empty() {
        let placeholders = vec!["?"; ids.len()].join(",");
        let sql = format!("SELECT id, COALESCE(tier,'dynamic') FROM items WHERE id IN ({placeholders})");
        if let Ok(mut stmt) = db.prepare(&sql) {
            if let Ok(it) = stmt.query_map(rusqlite::params_from_iter(ids.iter()), |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1).unwrap_or_else(|_| "dynamic".into())))
            }) {
                for (id, tier) in it.flatten() {
                    tiers.insert(id, tier);
                }
            }
        }
    }

    for h in hits.iter_mut() {
        let id = h.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
        let tier = tiers.get(&id).cloned().unwrap_or_else(|| "dynamic".to_string());
        // `roads` = 命中几路；两路都命中 = ★
        let roads = h
            .get("sources")
            .and_then(|v| v.as_array())
            .map(|a| a.len())
            .unwrap_or(1);
        let both = roads >= 2;
        let base = h.get("score").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let boosted = base * tier_boost(&tier) * if both { 1.15 } else { 1.0 };
        if let Some(o) = h.as_object_mut() {
            o.insert("tier".into(), json!(tier));
            o.insert("roads".into(), json!(roads));
            o.insert("both".into(), json!(both));
            o.insert("baseScore".into(), json!((base * 1000.0).round() / 1000.0));
            o.insert("score".into(), json!((boosted * 1000.0).round() / 1000.0));
        }
    }
    // 按分数降序
    hits.sort_by(|a, b| {
        b.get("score")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0)
            .partial_cmp(&a.get("score").and_then(|v| v.as_f64()).unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
}

/// 一跳扩展：只扩**直接邻居**、上限 5 条、**绝不递归**。
///
/// 返回 `[{id,title,category,categorySeq,head,tier,via,kind}]`。
///
/// ⚠️ 没有 `links` 表就返回空（正本是 try/catch 跳过，不影响主检索）。
pub fn expand_one_hop(db: &Connection, seed_ids: &[i64], limit: usize) -> Vec<Value> {
    if seed_ids.is_empty() {
        return Vec::new();
    }
    let seeds: Vec<i64> = seed_ids.iter().take(10).copied().collect();
    let placeholders = vec!["?"; seeds.len()].join(",");
    // 只在 links 表存在时才查
    let has_links: bool = db
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='links'",
            [],
            |_| Ok(true),
        )
        .unwrap_or(false);
    if !has_links {
        return Vec::new();
    }

    // 邻居 = 以 seed 为 src 的 dst，以及以 seed 为 dst 的 src（双向）
    let sql = format!(
        "SELECT DISTINCT nbr, kind FROM (
            SELECT dst AS nbr, kind FROM links WHERE src IN ({placeholders})
            UNION
            SELECT src AS nbr, kind FROM links WHERE dst IN ({placeholders})
         ) WHERE nbr NOT IN ({placeholders}) LIMIT ?",
        placeholders = placeholders
    );
    let mut args: Vec<i64> = Vec::new();
    args.extend(&seeds);
    args.extend(&seeds);
    args.extend(&seeds);
    args.push(limit as i64);

    let Ok(mut stmt) = db.prepare(&sql) else {
        return Vec::new();
    };
    let rows: Vec<(i64, String)> = stmt
        .query_map(rusqlite::params_from_iter(args.iter()), |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1).unwrap_or_default()))
        })
        .map(|it| it.flatten().collect())
        .unwrap_or_default();

    let mut out = Vec::new();
    for (id, kind) in rows {
        let info: Option<(String, String, String, String, Option<i64>)> = db
            .query_row(
                "SELECT COALESCE(title,''), COALESCE(category,''), COALESCE(summary_head,''),
                        COALESCE(tier,'dynamic'), (SELECT seq FROM categories WHERE name = items.category)
                 FROM items WHERE id = ?1 AND status != 'archived'",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .ok();
        let Some((title, category, head, tier, seq)) = info else {
            continue;
        };
        out.push(json!({
            "id": id,
            "title": title,
            "category": category,
            "categorySeq": seq,
            "head": head,
            "tier": tier,
            "via": "links",
            "kind": kind,
        }));
    }
    out
}

/// 沉底嫌疑：两路都空时，把"最久没被看见的"几条给出来。
///
/// ⭐ 说明书 6.3 的「应急入口」——**只在空结果时给**：
///    查询命中时，"最久没被看见的条目"跟这次要找的东西没关系，硬塞只会干扰。
///    空结果才说明「要么真没有，要么被冤沉了」。
///
/// ⚠️ 正本注释里写明另一条触发（top-1 分过低）**没做**：
///    RRF 分数没有可靠的绝对阈值，拍一个数出来只会天天误报。
pub fn suspect_sunk(db: &Connection, top: usize, now: i64) -> Vec<Value> {
    let days = |ts: Option<i64>| -> i64 { ts.map(|t| (now - t) / 86_400_000).unwrap_or(i64::MAX) };
    let Ok(mut stmt) = db.prepare(
        "SELECT i.id, COALESCE(i.title,''), COALESCE(i.importance,3), i.indexed_at, h.last_review
         FROM items i LEFT JOIN heat h ON h.item_id = i.id
         WHERE i.status = 'active'
           AND COALESCE(i.tier,'dynamic') IN ('hot','cold')
           AND COALESCE(i.domain,'memory') = 'memory'
         ORDER BY COALESCE(h.last_review, i.indexed_at, 0) ASC, i.id ASC
         LIMIT ?1",
    ) else {
        return Vec::new();
    };
    stmt.query_map(params![top as i64], |r| {
        let last: Option<i64> = r.get(4)?;
        let indexed: Option<i64> = r.get(3)?;
        Ok(json!({
            "id": r.get::<_, i64>(0)?,
            "title": r.get::<_, String>(1).unwrap_or_default(),
            "importance": r.get::<_, Option<i64>>(2)?.unwrap_or(3),
            // ⚠️ 只给"最后被看见距今多少天"这个**能算的事实**，不给"冤枉度"那种编出来的分
            "daysSinceSeen": days(last.or(indexed)),
        }))
    })
    .map(|it| it.flatten().collect())
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memdb() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE items (
                id INTEGER PRIMARY KEY, title TEXT, category TEXT DEFAULT '通用',
                summary_head TEXT, tier TEXT DEFAULT 'dynamic', status TEXT DEFAULT 'active',
                importance INTEGER DEFAULT 3, domain TEXT DEFAULT 'memory', indexed_at INTEGER
            );
            CREATE TABLE heat (item_id INTEGER PRIMARY KEY, heat_pct REAL, last_review INTEGER);
            CREATE TABLE categories (seq INTEGER PRIMARY KEY, name TEXT UNIQUE);
            CREATE TABLE links (src INTEGER, dst INTEGER, kind TEXT, created_at INTEGER,
                                PRIMARY KEY (src, dst, kind));",
        )
        .unwrap();
        c
    }

    #[test]
    fn 分层加权按正本的系数() {
        assert_eq!(tier_boost("dynamic"), 1.0);
        assert_eq!(tier_boost("buffer"), 0.95);
        assert_eq!(tier_boost("hot"), 0.9);
        assert_eq!(tier_boost("cold"), 0.8);
        // 认不出的按 0.8（正本的 `?? 0.8`）
        assert_eq!(tier_boost("unknown"), 0.8);
    }

    #[test]
    fn cold排在后面但仍在候选里() {
        // ⚠️ 这是说明书 6.1 的核心：**分层只影响排序，不决定能不能被搜到**
        let db = memdb();
        db.execute("INSERT INTO items (id,title,tier) VALUES (1,'冷门的','cold')", []).unwrap();
        db.execute("INSERT INTO items (id,title,tier) VALUES (2,'热门的','dynamic')", []).unwrap();

        let mut hits = vec![
            json!({ "id": 1, "score": 1.0 }),
            json!({ "id": 2, "score": 1.0 }),
        ];
        apply_tier_boost(&db, &mut hits);

        assert_eq!(hits.len(), 2, "cold 的**不该被剔除**");
        // 同分时，dynamic 应当排前面
        assert_eq!(hits[0]["id"], 2, "dynamic 应当排在 cold 前面：{hits:?}");
        assert_eq!(hits[0]["tier"], "dynamic");
        assert_eq!(hits[1]["tier"], "cold");
        // 系数确实生效
        assert!((hits[1]["score"].as_f64().unwrap() - 0.8).abs() < 1e-6, "cold 应当是 0.8");
    }

    #[test]
    fn 两路命中有加成() {
        let db = memdb();
        db.execute("INSERT INTO items (id,title,tier) VALUES (1,'两路都中','dynamic')", []).unwrap();
        db.execute("INSERT INTO items (id,title,tier) VALUES (2,'只有一路','dynamic')", []).unwrap();

        let mut hits = vec![
            json!({ "id": 1, "score": 1.0, "sources": ["bm25", "vector"] }),
            json!({ "id": 2, "score": 1.0, "sources": ["bm25"] }),
        ];
        apply_tier_boost(&db, &mut hits);

        assert_eq!(hits[0]["id"], 1, "两路都中的应当排前面");
        assert_eq!(hits[0]["both"], true);
        assert_eq!(hits[0]["roads"], 2);
        assert!(
            (hits[0]["score"].as_f64().unwrap() - 1.15).abs() < 1e-6,
            "两路加成应当是 1.15 倍：{}",
            hits[0]["score"]
        );
        assert_eq!(hits[1]["both"], false);
    }

    #[test]
    fn baseScore保留原始分() {
        let db = memdb();
        db.execute("INSERT INTO items (id,title,tier) VALUES (1,'t','cold')", []).unwrap();
        let mut hits = vec![json!({ "id": 1, "score": 2.0 })];
        apply_tier_boost(&db, &mut hits);
        assert_eq!(hits[0]["baseScore"], 2.0, "原始分要留着，好对账");
        assert!((hits[0]["score"].as_f64().unwrap() - 1.6).abs() < 1e-6, "2.0 × 0.8 = 1.6");
    }

    #[test]
    fn 一跳扩展只扩邻居不递归() {
        let db = memdb();
        for id in 1..=5 {
            db.execute(
                "INSERT INTO items (id,title,category,status) VALUES (?1,?2,'通用','active')",
                params![id, format!("第{id}条")],
            )
            .unwrap();
        }
        // 1 ↔ 2（直接邻居）；2 ↔ 3（**二级**，不该被扩进来）
        db.execute("INSERT INTO links (src,dst,kind) VALUES (1,2,'same_incident')", []).unwrap();
        db.execute("INSERT INTO links (src,dst,kind) VALUES (2,3,'same_incident')", []).unwrap();

        let r = expand_one_hop(&db, &[1], 5);
        let ids: Vec<i64> = r.iter().filter_map(|x| x["id"].as_i64()).collect();
        assert!(ids.contains(&2), "直接邻居应当被扩进来：{ids:?}");
        assert!(!ids.contains(&3), "**不许递归**扩二级邻居：{ids:?}");
        assert!(!ids.contains(&1), "种子自己不该出现在扩展里：{ids:?}");
    }

    #[test]
    fn 一跳扩展有上限() {
        let db = memdb();
        for id in 1..=20 {
            db.execute(
                "INSERT INTO items (id,title,status) VALUES (?1,?2,'active')",
                params![id, format!("第{id}条")],
            )
            .unwrap();
            if id > 1 {
                db.execute(
                    "INSERT INTO links (src,dst,kind) VALUES (1,?1,'same_incident')",
                    params![id],
                )
                .unwrap();
            }
        }
        let r = expand_one_hop(&db, &[1], 5);
        assert_eq!(r.len(), 5, "上限 5 条：{}", r.len());
    }

    #[test]
    fn 没有links表时静默跳过() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE items (id INTEGER PRIMARY KEY, title TEXT);")
            .unwrap();
        // 不该 panic
        let r = expand_one_hop(&c, &[1], 5);
        assert!(r.is_empty());
    }

    #[test]
    fn 沉底嫌疑只挑静态层() {
        let db = memdb();
        let now = 1_800_000_000_000i64;
        // 动态层的不算（它还没沉）
        db.execute("INSERT INTO items (id,title,tier,indexed_at) VALUES (1,'动态的','dynamic',?1)", params![now]).unwrap();
        // 静态热、很久没看
        db.execute("INSERT INTO items (id,title,tier,indexed_at) VALUES (2,'老的静态热','hot',?1)", params![now - 400 * 86_400_000]).unwrap();
        // 静态冷
        db.execute("INSERT INTO items (id,title,tier,indexed_at) VALUES (3,'更老的静态冷','cold',?1)", params![now - 900 * 86_400_000]).unwrap();

        let r = suspect_sunk(&db, 5, now);
        let ids: Vec<i64> = r.iter().filter_map(|x| x["id"].as_i64()).collect();
        assert!(!ids.contains(&1), "动态层不该算沉底：{ids:?}");
        assert!(ids.contains(&2) && ids.contains(&3), "静态层该在：{ids:?}");
        // 最久没看的排前面
        assert_eq!(ids[0], 3, "最老的应当排第一：{ids:?}");
    }

    #[test]
    fn 归档的不算沉底嫌疑() {
        let db = memdb();
        let now = 1_800_000_000_000i64;
        db.execute("INSERT INTO items (id,title,tier,status,indexed_at) VALUES (1,'归档的','cold','archived',?1)", params![now]).unwrap();
        let r = suspect_sunk(&db, 5, now);
        assert!(r.is_empty(), "归档的不该出现：{r:?}");
    }
}
