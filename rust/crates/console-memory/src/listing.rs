//! `/list` 的三种选择及其分域合并逻辑。
//!
//! ⚠️ 2026-12-06 重写（结构比对发现的真差异）。正本＝`index.mjs:2543-2596`。
//!
//! 三处原来不对：
//!   ① **缺"三选一"校验**：正本要求 `categories=1` / `category=名字` / `q=关键词`
//!      **必须给一个**，一个都不给就 400。我原来没给时**把整库列出来**
//!      ——调用方少传一个参数就灌了 2941 条进上下文。
//!   ② **返回形状不对**：正本按分支返回不同形状
//!      （`{domain, categories}` / `{category, domain, items}` / `{q, items}`），
//!      我原来一律回 `{ok, domain, count, items}` ⇒ 前端按 `categories` 取值会拿到 undefined。
//!   ③ **`q` 分支没有**（按标题找）。
//!
//! ⚠️ `domain=all` 时两库分别 `GROUP BY` 出来的**同名类目要合并求和** ——
//!    实测「交接\DSH-data」在两边各有一条（3 和 25），不合并前端会看到两行同名不同数。
//!    这一段是正本专门注释过的坑。

use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// 一条列表项（正本的 `listByCategory` / `findByTitle` 返回的形状）
///
/// ⚠️ 2026-12-09 加 `summary`：items 表**本来就有** `summary` / `summary_head` 两列且有值
///    （实测交接样本 summary = 标题文本），但原先 SQL 没查、item_json 没返回
///    ⇒ 前端读 `it.summary` 恒为 undefined ⇒ 交接页每条的摘要块永远不显示。
fn item_json(
    id: i64,
    title: &str,
    category: &str,
    mtime: &str,
    status: &str,
    version: i64,
    author_id: Option<String>,
    author_name: Option<String>,
    summary: &str,
    source_space: Option<String>,
) -> Value {
    let mut v = json!({
        "id": id,
        "title": title,
        "category": category,
        "mtime": mtime,
        "status": status,
        "version": version,
        "authorId": author_id,
        "authorName": author_name,
        "summary": summary,
    });
    // ⚠️ 2026-12-13 加：`memory_list` 走的就是 `/list`，来源标记（VR 花园等）
    //    在这里也得看得见，否则"列表里认不出哪些条目来自 VR"。
    //    照旧只在真有标记时才插字段 —— 老条目返回的键集合不变。
    let space = crate::pool::space_of_row(source_space);
    crate::pool::attach_space(&mut v, space.as_deref());
    v
}

/// `source_space` 这一列的可用性判据，直接拼进 SELECT。
///
/// ⚠️ 为什么要判断而不是写死：`open_sqlite` 的迁移一定会补这一列，
///    但本仓库的单元测试（以及任何"极简 items 表"的库）没有它，
///    写死会让 `/list` 整条接口报 `no such column: source_space`。
///    缺列时退化成 `NULL`，语义正好就是"没有来源标记"。
///    判据放在 `pool::space_col` 一处，四条读路径共用。
fn space_col(db: &Connection) -> &'static str {
    crate::pool::space_col(db)
}

/// 某库的类目计数（`listCategories`）
pub fn list_categories(db: &Connection) -> Vec<(String, i64)> {
    let Ok(mut stmt) = db.prepare(
        "SELECT category, COUNT(*) FROM items WHERE status='active' GROUP BY category ORDER BY COUNT(*) DESC",
    ) else {
        return Vec::new();
    };
    stmt.query_map([], |r| Ok((r.get::<_, String>(0).unwrap_or_default(), r.get::<_, i64>(1)?)))
        .map(|it| it.flatten().collect())
        .unwrap_or_default()
}

/// 某类目下的条目（`listByCategory`）
pub fn list_by_category(db: &Connection, category: &str, limit: usize) -> Vec<Value> {
    let sql = format!(
        "SELECT id, title, category, COALESCE(mtime,''), status, version, author_id, author_name,
                COALESCE(summary, summary_head, ''), {}
         FROM items WHERE status='active' AND category = ?1
         ORDER BY mtime DESC, indexed_at DESC, id DESC LIMIT ?2",
        space_col(db)
    );
    let Ok(mut stmt) = db.prepare(&sql) else {
        return Vec::new();
    };
    stmt.query_map(rusqlite::params![category, limit as i64], |r| {
        Ok(item_json(
            r.get(0)?,
            &r.get::<_, String>(1).unwrap_or_default(),
            &r.get::<_, String>(2).unwrap_or_default(),
            &r.get::<_, String>(3).unwrap_or_default(),
            &r.get::<_, String>(4).unwrap_or_default(),
            r.get(5)?,
            r.get(6)?,
            r.get(7)?,
            &r.get::<_, String>(8).unwrap_or_default(),
            r.get::<_, Option<String>>(9).unwrap_or(None),
        ))
    })
    .map(|it| it.flatten().collect())
    .unwrap_or_default()
}

/// 按署名和完整工作区找交接，先筛选再取 limit。旧记录若没有工作区，不自动猜所属路径。
pub fn list_own_handover(db: &Connection, author: &str, workspace: &str, limit: usize) -> rusqlite::Result<Vec<Value>> {
    fn workspace_key(raw: &str) -> String {
        let joined = raw.trim().replace('\\', "/");
        let path = if joined == "/" { "/" } else { joined.trim_end_matches('/') };
        if path.as_bytes().get(1) == Some(&b':') || path.starts_with("//") {
            path.to_lowercase()
        } else {
            path.to_string()
        }
    }
    let expected = workspace_key(workspace);
    let sql = format!(
        "SELECT id, title, category, COALESCE(mtime,''), status, version, author_id, author_name, COALESCE(workspace_key,''),
                COALESCE(summary, summary_head, ''), {}
         FROM items WHERE status='active' AND author_id = ?1
         ORDER BY mtime DESC, indexed_at DESC, id DESC",
        space_col(db)
    );
    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt.query([author])?;
    let mut items = Vec::new();
    while items.len() < limit {
        let Some(row) = rows.next()? else { break };
        let raw: String = row.get(8)?;
        if raw.trim().is_empty() || workspace_key(&raw) != expected {
            continue;
        }
        let mut item = item_json(
            row.get(0)?, &row.get::<_, String>(1)?, &row.get::<_, String>(2)?,
            &row.get::<_, String>(3)?, &row.get::<_, String>(4)?, row.get(5)?,
            row.get(6)?, row.get(7)?,
            &row.get::<_, String>(9).unwrap_or_default(),
            row.get::<_, Option<String>>(10).unwrap_or(None),
        );
        item["workspaceKey"] = json!(raw);
        items.push(item);
    }
    Ok(items)
}

/// 按标题找（`findByTitle`）
pub fn find_by_title(db: &Connection, q: &str, limit: usize) -> Vec<Value> {
    let like = format!("%{q}%");
    let sql = format!(
        "SELECT id, title, category, COALESCE(mtime,''), status, version, author_id, author_name,
                COALESCE(summary, summary_head, ''), {}
         FROM items WHERE status='active' AND title LIKE ?1
         ORDER BY mtime DESC, indexed_at DESC, id DESC LIMIT ?2",
        space_col(db)
    );
    let Ok(mut stmt) = db.prepare(&sql) else {
        return Vec::new();
    };
    stmt.query_map(rusqlite::params![like, limit as i64], |r| {
        Ok(item_json(
            r.get(0)?,
            &r.get::<_, String>(1).unwrap_or_default(),
            &r.get::<_, String>(2).unwrap_or_default(),
            &r.get::<_, String>(3).unwrap_or_default(),
            &r.get::<_, String>(4).unwrap_or_default(),
            r.get(5)?,
            r.get(6)?,
            r.get(7)?,
            &r.get::<_, String>(8).unwrap_or_default(),
            r.get::<_, Option<String>>(9).unwrap_or(None),
        ))
    })
    .map(|it| it.flatten().collect())
    .unwrap_or_default()
}

/// 合并两库的类目计数（同名相加，按条数降序）
pub fn merge_categories(a: &[(String, i64)], b: &[(String, i64)]) -> Vec<Value> {
    let mut map: BTreeMap<String, i64> = BTreeMap::new();
    for (k, v) in a.iter().chain(b.iter()) {
        *map.entry(k.clone()).or_insert(0) += *v;
    }
    let mut list: Vec<(String, i64)> = map.into_iter().collect();
    list.sort_by(|x, y| y.1.cmp(&x.1));
    list.into_iter()
        .map(|(name, n)| json!({ "category": name, "n": n }))
        .collect()
}

/// `/list` 的主分派。
///
/// 返回 `(状态码, 回执)`，让调用方决定怎么落地。
pub fn handle(
    main_db: &Connection,
    handover_db: &Connection,
    handover_missing: bool,
    domain: &str,
    categories_only: bool,
    category: Option<&str>,
    q: Option<&str>,
    limit: usize,
) -> (u16, Value) {
    if domain == "all" {
        let mem_cats = list_categories(main_db);
        let ho_cats = if handover_missing {
            Vec::new()
        } else {
            list_categories(handover_db)
        };
        if categories_only {
            // ⚠️ 同名类目要**合并求和**（见文件头）
            return (
                200,
                json!({ "domain": domain, "categories": merge_categories(&mem_cats, &ho_cats) }),
            );
        }
        if let Some(cat) = category {
            let mut items = list_by_category(main_db, cat, limit);
            if !handover_missing {
                items.extend(list_by_category(handover_db, cat, limit));
            }
            items.truncate(limit);
            return (200, json!({ "category": cat, "domain": domain, "items": items }));
        }
        if let Some(query) = q {
            let mut items = find_by_title(main_db, query, limit);
            if !handover_missing {
                items.extend(find_by_title(handover_db, query, limit));
            }
            items.truncate(limit);
            return (200, json!({ "q": query, "domain": domain, "items": items }));
        }
        // ⚠️ 三样一个都不给 ⇒ 400（正本行为）
        return (400, json!({ "error": "给 categories=1 / category=名字 / q=关键词 之一" }));
    }

    // 单库
    let db = if domain == "handover" && !handover_missing {
        handover_db
    } else {
        main_db
    };
    if categories_only {
        let cats: Vec<Value> = list_categories(db)
            .into_iter()
            .map(|(name, n)| json!({ "category": name, "n": n }))
            .collect();
        return (200, json!({ "domain": domain, "categories": cats }));
    }
    if let Some(cat) = category {
        return (
            200,
            json!({ "category": cat, "domain": domain, "items": list_by_category(db, cat, limit) }),
        );
    }
    if let Some(query) = q {
        return (200, json!({ "q": query, "items": find_by_title(db, query, limit) }));
    }
    (400, json!({ "error": "给 categories=1 / category=名字 / q=关键词 之一" }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memdb() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE items (
                id INTEGER PRIMARY KEY, title TEXT, category TEXT DEFAULT '通用',
                mtime TEXT, status TEXT DEFAULT 'active', version INTEGER DEFAULT 1,
                author_id TEXT, author_name TEXT, indexed_at INTEGER DEFAULT 1,
                summary TEXT, summary_head TEXT
            );",
        )
        .unwrap();
        c
    }

    #[test]
    fn 三样都不给要400() {
        // ⚠️ 这条防的是"少传一个参数就把整库灌进上下文"
        let db = memdb();
        let h = memdb();
        db.execute("INSERT INTO items (id,title) VALUES (1,'a')", []).unwrap();
        let (code, body) = handle(&db, &h, true, "memory", false, None, None, 10);
        assert_eq!(code, 400, "应当 400：{body}");
        assert!(
            body.get("error").and_then(|v| v.as_str()).unwrap_or("").contains("之一"),
            "文案不对：{body}"
        );
    }

    #[test]
    fn 按类目列() {
        let db = memdb();
        let h = memdb();
        db.execute("INSERT INTO items (id,title,category) VALUES (1,'甲','A')", []).unwrap();
        db.execute("INSERT INTO items (id,title,category) VALUES (2,'乙','A')", []).unwrap();
        db.execute("INSERT INTO items (id,title,category) VALUES (3,'丙','B')", []).unwrap();

        let (code, body) = handle(&db, &h, true, "memory", false, Some("A"), None, 10);
        assert_eq!(code, 200);
        assert_eq!(body["category"], "A");
        assert_eq!(body["items"].as_array().unwrap().len(), 2, "应当只列 A 的 2 条");
        assert_eq!(body["domain"], "memory");
    }

    #[test]
    fn 按标题找() {
        let db = memdb();
        let h = memdb();
        db.execute("INSERT INTO items (id,title) VALUES (1,'沙箱权限被拒')", []).unwrap();
        db.execute("INSERT INTO items (id,title) VALUES (2,'别的事')", []).unwrap();

        let (code, body) = handle(&db, &h, true, "memory", false, None, Some("沙箱"), 10);
        assert_eq!(code, 200);
        assert_eq!(body["q"], "沙箱");
        assert_eq!(body["items"].as_array().unwrap().len(), 1, "应当只找到 1 条");
    }

    #[test]
    fn 类目计数按条数降序() {
        let db = memdb();
        let h = memdb();
        for (id, cat) in [(1, "小"), (2, "大"), (3, "大"), (4, "大")] {
            db.execute(
                "INSERT INTO items (id,title,category) VALUES (?1,'t',?2)",
                rusqlite::params![id, cat],
            )
            .unwrap();
        }
        let (code, body) = handle(&db, &h, true, "memory", true, None, None, 10);
        assert_eq!(code, 200);
        let cats = body["categories"].as_array().unwrap();
        assert_eq!(cats[0]["category"], "大", "条数多的应当在前");
        assert_eq!(cats[0]["n"], 3);
    }

    #[test]
    fn all域同名类目要合并求和() {
        // ⚠️ 正本专门注释过的坑：两库各 GROUP BY 会出现同名两条
        let m = memdb();
        let h = memdb();
        m.execute("INSERT INTO items (id,title,category) VALUES (1,'a','交接\\\\DSH-data')", []).unwrap();
        h.execute("INSERT INTO items (id,title,category) VALUES (2,'b','交接\\\\DSH-data')", []).unwrap();
        h.execute("INSERT INTO items (id,title,category) VALUES (3,'c','交接\\\\DSH-data')", []).unwrap();

        let (code, body) = handle(&m, &h, false, "all", true, None, None, 10);
        assert_eq!(code, 200);
        let cats = body["categories"].as_array().unwrap();
        assert_eq!(cats.len(), 1, "同名类目应当合并成一条：{cats:?}");
        assert_eq!(cats[0]["n"], 3, "1 + 2 应当等于 3");
    }

    #[test]
    fn all域按类目要两库都查() {
        let m = memdb();
        let h = memdb();
        m.execute("INSERT INTO items (id,title,category) VALUES (1,'甲的','X')", []).unwrap();
        h.execute("INSERT INTO items (id,title,category) VALUES (2,'乙的','X')", []).unwrap();

        let (code, body) = handle(&m, &h, false, "all", false, Some("X"), None, 10);
        assert_eq!(code, 200);
        assert_eq!(body["items"].as_array().unwrap().len(), 2, "两库的都该在");
    }

    #[test]
    fn 归档条目不列出来() {
        let db = memdb();
        let h = memdb();
        db.execute("INSERT INTO items (id,title,category,status) VALUES (1,'活的','A','active')", []).unwrap();
        db.execute("INSERT INTO items (id,title,category,status) VALUES (2,'归档','A','archived')", []).unwrap();

        let (_, body) = handle(&db, &h, true, "memory", false, Some("A"), None, 10);
        assert_eq!(body["items"].as_array().unwrap().len(), 1, "归档的不该列出来");
    }
}
