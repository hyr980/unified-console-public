//! `/tree` —— 把记忆库当文件系统逛。
//!
//! ⚠️ 2026-12-06 新增。正本＝旧 Node `lib/tree.mjs`（324 行）。
//!
//! 为什么要有这一层（用户 2026-11-02 原话）：
//!   「就好像我使用文件夹一样，在资源管理上面也会有一个当前目录路径给我看一样，
//!     你读写之类的也是一样的，想看什么就进去对应的地方去填表看表填表之类的」
//!
//! 三条设计要点：
//!   ① **无状态**：每次请求都带完整路径。用户要的是"像资源管理器，关掉重开就从首页开始"，
//!      不是"记住我在哪"。好处是多会话并发天然安全。
//!   ② **路径决定表**：路径就是"我要填哪张表"，不再靠 `--domain` 猜。
//!   ③ **`cd ..` 就是返回上一级**：每个节点都带 `parent`，退路是显式的。
//!
//! ⚠️ 判据（层与目录的映射）**只许在这里写一份**，别处不许再各写一套 ——
//!    正本注释原话：「层与目录的映射（判据写死在这里，别处不许再各写一份）」。

use console_shared::address::address_template;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::Path;

fn render_label(data_root: Option<&Path>, raw: &str) -> String {
    if !raw.contains("{user}") {
        return raw.to_string();
    }
    address_template(data_root.unwrap_or_else(|| Path::new("")), raw)
}

/// 一个树节点
struct TreeNode {
    label: &'static str,
    /// `dir` 目录／`items` 条目表／`memos` 外部库／`tools` 工具表
    kind: &'static str,
    children: &'static [&'static str],
    /// `items` 节点的 SQL 条件（只写 WHERE 之后的片段）
    where_sql: Option<&'static str>,
    /// 走哪个库：`None` = 主库，`Some("handover")` = 交接库
    db: Option<&'static str>,
    /// `memos` 节点的库：`agent` / `user`
    memo_db: Option<&'static str>,
}

/// 树定义（**判据只此一份**）。
///
/// ⚠️ 与正本 `TREE` 逐条对齐。特别记两条注释里点过名的坑：
///    · `dynamic/compete` 的判据是 `event_kind IS NOT NULL`，
///      **不是** `inject_kind='index'` —— 后者会把 2459 条塞进常量注入；
///    · `static/memory` 必须带 `event_kind IS NULL`，
///      否则池子条目会一次性涌进"普通长期记忆"，把静态层淹掉。
/// 取一个节点的定义
fn node_of(path: &str) -> Option<TreeNode> {
    Some(match path {
        "" => TreeNode {
            label: "根",
            kind: "dir",
            children: &["dynamic", "static"],
            where_sql: None,
            db: None,
            memo_db: None,
        },
        "dynamic" => TreeNode {
            label: "动态层",
            kind: "dir",
            children: &[
                "dynamic/persona",
                "dynamic/compete",
                "dynamic/builtin",
                "dynamic/tools",
            ],
            where_sql: None,
            db: None,
            memo_db: None,
        },
        "dynamic/persona" => TreeNode {
            label: "人设卡",
            kind: "items",
            children: &[],
            where_sql: Some("pinned = 1"),
            db: None,
            memo_db: None,
        },
        "dynamic/compete" => TreeNode {
            label: "竞争档",
            kind: "items",
            children: &[],
            where_sql: Some("event_kind IS NOT NULL"),
            db: None,
            memo_db: None,
        },
        "dynamic/builtin" => TreeNode {
            label: "永久档·内置",
            kind: "dir",
            children: &["dynamic/builtin/agent", "dynamic/builtin/user"],
            where_sql: None,
            db: None,
            memo_db: None,
        },
        "dynamic/builtin/agent" => TreeNode {
            label: "我的规矩",
            kind: "memos",
            children: &[],
            where_sql: None,
            db: None,
            memo_db: Some("agent"),
        },
        "dynamic/builtin/user" => TreeNode {
            label: "关于{user}",
            kind: "memos",
            children: &[],
            where_sql: None,
            db: None,
            memo_db: Some("user"),
        },
        "dynamic/tools" => TreeNode {
            label: "工具表索引",
            kind: "tools",
            children: &[],
            where_sql: None,
            db: None,
            memo_db: None,
        },
        "static" => TreeNode {
            label: "静态层",
            kind: "dir",
            children: &["static/memory", "static/handover"],
            where_sql: None,
            db: None,
            memo_db: None,
        },
        "static/memory" => TreeNode {
            label: "普通长期记忆",
            kind: "items",
            children: &[],
            where_sql: Some(
                "COALESCE(domain,'memory') = 'memory' AND COALESCE(pinned,0) <> 1 \
                 AND COALESCE(inject_kind,'none') <> 'index' AND event_kind IS NULL",
            ),
            db: None,
            memo_db: None,
        },
        "static/handover" => TreeNode {
            label: "交接",
            kind: "items",
            children: &[],
            where_sql: Some("COALESCE(domain,'memory') = 'handover'"),
            db: Some("handover"),
            memo_db: None,
        },
        _ => return None,
    })
}

/// 路径归一：`a/b//c/` → `a/b/c`；`/` → ``
fn normalize_path(p: &str) -> String {
    let s = p.trim();
    if s.is_empty() || s == "/" || s == "." {
        return String::new();
    }
    let t = s.trim_start_matches('/');
    // 连续斜杠压成一个
    let mut out = String::with_capacity(t.len());
    let mut last_slash = false;
    for c in t.chars() {
        if c == '/' {
            if !last_slash {
                out.push('/');
            }
            last_slash = true;
        } else {
            out.push(c);
            last_slash = false;
        }
    }
    out.trim_end_matches('/').to_string()
}

/// 父路径：`a/b` → `a`；`a` → `""`；根 → None
fn parent_of(p: &str) -> Option<String> {
    let d = normalize_path(p);
    if d.is_empty() {
        return None;
    }
    match d.rfind('/') {
        Some(i) => Some(d[..i].to_string()),
        None => Some(String::new()),
    }
}

/// 这种节点允许哪些动作
fn actions_for(kind: &str) -> Vec<&'static str> {
    match kind {
        "dir" => vec!["ls", "cd"],
        "items" => vec!["ls", "read", "search", "write", "edit", "remove"],
        "memos" => vec!["ls", "read", "write", "edit"],
        "tools" => vec!["ls", "search"],
        _ => vec!["ls"],
    }
}

/// 目录里有多少条（只算数，不取正文）
fn count_in(
    node: &TreeNode,
    main_db: &Connection,
    handover_db: &Connection,
    agent_db: Option<&Connection>,
    user_db: Option<&Connection>,
) -> Option<i64> {
    match node.kind {
        "items" => {
            let db = if node.db == Some("handover") {
                handover_db
            } else {
                main_db
            };
            let w = node.where_sql?;
            let sql = format!("SELECT COUNT(*) FROM items WHERE status='active' AND ({w})");
            db.query_row(&sql, [], |r| r.get::<_, i64>(0)).ok()
        }
        "memos" => {
            let db = match node.memo_db {
                Some("agent") => agent_db?,
                Some("user") => user_db?,
                _ => return None,
            };
            db.query_row("SELECT COUNT(*) FROM memos WHERE status='active'", [], |r| {
                r.get::<_, i64>(0)
            })
            .ok()
        }
        // 目录/工具表不算条数（正本 `count: null`）
        _ => None,
    }
}

/// 列的上下文（把几个库一起传进来，避免每层重复开）
pub struct TreeCtx<'a> {
    pub main_db: &'a Connection,
    pub handover_db: &'a Connection,
    pub agent_db: Option<&'a Connection>,
    pub user_db: Option<&'a Connection>,
    pub data_root: Option<&'a Path>,
}

/// `ls`：列目录内容。
///
/// 返回 `(状态码, 回执)`。`404` 表示路径不存在（正本 `r.ok ? 200 : 404`）。
pub fn ls(ctx: &TreeCtx, path: &str, limit: usize, offset: usize) -> (u16, Value) {
    let p = normalize_path(path);
    let Some(node) = node_of(&p) else {
        return (
            404,
            json!({ "ok": false, "error": format!("没有这个目录：{}", if p.is_empty() { "/" } else { &p }) }),
        );
    };
    // ⚠️ 2026-12-09 放开：原先 clamp(1,200)。老大要求「后端有多少前端就显示多少」，
    //    不截断，只保留至少 1 条的下限（offset 分页照旧可用）。
    let limit = limit.max(1);
    let parent = parent_of(&p);

    // ── 目录：列子目录 ──
    if node.kind == "dir" {
        let children: Vec<Value> = node
            .children
            .iter()
            .map(|c| {
                let sub = node_of(c);
                let cnt = sub
                    .as_ref()
                    .and_then(|s| count_in(s, ctx.main_db, ctx.handover_db, ctx.agent_db, ctx.user_db));
                json!({
                    "path": c,
                    "label": sub.as_ref().map(|s| render_label(ctx.data_root, s.label)).unwrap_or_else(|| (*c).to_string()),
                    "kind": sub.as_ref().map(|s| s.kind).unwrap_or("?"),
                    "count": cnt,
                })
            })
            .collect();
        return (
            200,
            json!({
                "ok": true,
                "path": p,
                "label": render_label(ctx.data_root, node.label),
                "kind": "dir",
                "parent": parent,
                "children": children,
            }),
        );
    }

    // ── items：列条目 ──
    if node.kind == "items" {
        let db = if node.db == Some("handover") {
            ctx.handover_db
        } else {
            ctx.main_db
        };
        let Some(w) = node.where_sql else {
            return (500, json!({ "ok": false, "error": "节点缺 where 条件" }));
        };
        let total: i64 = db
            .query_row(
                &format!("SELECT COUNT(*) FROM items WHERE status='active' AND ({w})"),
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let sql = format!(
            "SELECT id, title, category, COALESCE(domain,'memory'), importance,
                    COALESCE(tier,'dynamic'), pinned, mtime, COALESCE(summary_head,'')
             FROM items WHERE status='active' AND ({w})
             ORDER BY id DESC LIMIT ?1 OFFSET ?2"
        );
        let items: Vec<Value> = db
            .prepare(&sql)
            .ok()
            .and_then(|mut stmt| {
                stmt.query_map(params![limit as i64, offset as i64], |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "title": r.get::<_, String>(1).unwrap_or_default(),
                        "category": r.get::<_, String>(2).unwrap_or_default(),
                        "domain": r.get::<_, String>(3).unwrap_or_else(|_| "memory".into()),
                        "importance": r.get::<_, Option<i64>>(4)?.unwrap_or(3),
                        "tier": r.get::<_, String>(5).unwrap_or_else(|_| "dynamic".into()),
                        // ⚠️ 布尔，不是 0/1 —— 正本 `pinned: r.pinned === 1`
                        "pinned": r.get::<_, Option<i64>>(6)?.unwrap_or(0) == 1,
                        "mtime": r.get::<_, Option<String>>(7)?,
                        "summary": r.get::<_, String>(8).unwrap_or_default(),
                    }))
                })
                .ok()
                .map(|it| it.flatten().collect())
            })
            .unwrap_or_default();
        // ⚠️ `hasMore` 要等拿到这一页的条数才能算（正本 `offset + rows.length < total`）
        let has_more = ((offset + items.len()) as i64) < total;
        return (
            200,
            json!({
                "ok": true,
                "path": p,
                "label": render_label(ctx.data_root, node.label),
                "kind": "items",
                "parent": parent,
                "total": total,
                "offset": offset,
                "limit": limit,
                "hasMore": has_more,
                "items": items,
            }),
        );
    }

    // ── memos：列两个外部库 ──
    if node.kind == "memos" {
        let db = match node.memo_db {
            Some("agent") => match ctx.agent_db {
                Some(d) => d,
                None => return (200, json!({ "ok": false, "error": "库不存在" })),
            },
            Some("user") => match ctx.user_db {
                Some(d) => d,
                None => return (200, json!({ "ok": false, "error": "库不存在" })),
            },
            _ => return (200, json!({ "ok": false, "error": "库不存在" })),
        };
        let total: i64 = db
            .query_row("SELECT COUNT(*) FROM memos WHERE status='active'", [], |r| r.get(0))
            .unwrap_or(0);
        let items: Vec<Value> = db
            .prepare(
                "SELECT id, topic, content, detail, created_at, updated_at
                 FROM memos WHERE status='active' ORDER BY topic, id LIMIT ?1 OFFSET ?2",
            )
            .ok()
            .and_then(|mut stmt| {
                stmt.query_map(params![limit as i64, offset as i64], |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "topic": r.get::<_, String>(1).unwrap_or_default(),
                        "content": r.get::<_, String>(2).unwrap_or_default(),
                        "detail": r.get::<_, Option<String>>(3)?,
                        "createdAt": r.get::<_, Option<i64>>(4)?,
                        "updatedAt": r.get::<_, Option<i64>>(5)?,
                    }))
                })
                .ok()
                .map(|it| it.flatten().collect())
            })
            .unwrap_or_default();
        let has_more = ((offset + items.len()) as i64) < total;
        return (
            200,
            json!({
                "ok": true,
                "path": p,
                "label": render_label(ctx.data_root, node.label),
                "kind": "memos",
                "parent": parent,
                "total": total,
                "offset": offset,
                "limit": limit,
                "hasMore": has_more,
                "items": items,
            }),
        );
    }

    // ── tools：工具表（这里只回一个空清单 + 说明，真正的工具清单走 MCP 目录）──
    (
        200,
        json!({
            "ok": true,
            "path": p,
            "label": render_label(ctx.data_root, node.label),
            "kind": "tools",
            "parent": parent,
            "note": "工具表索引：工具清单由 DSH 宿主注册表给出，记忆库这边只标位置",
            "items": [],
        }),
    )
}

/// `resolvePath` —— 这个路径是什么、能干什么（不列内容）
pub fn resolve_path(path: &str) -> (u16, Value) {
    let p = normalize_path(path);
    let Some(node) = node_of(&p) else {
        let up = parent_of(&p);
        // 最近的合法上级（帮调用方纠正）
        let suggestions: Vec<String> = match up.as_deref().and_then(node_of) {
            Some(n) => n.children.iter().map(|s| s.to_string()).collect(),
            None => Vec::new(),
        };
        return (
            404,
            json!({
                "ok": false,
                "path": p,
                "error": format!("没有这个目录：{}", if p.is_empty() { "/" } else { &p }),
                "parent": up,
                "suggestions": suggestions,
            }),
        );
    };
    let parent = parent_of(&p);
    let parent_label = parent
        .as_deref()
        .and_then(node_of)
        .map(|n| render_label(None, n.label));
    let children: Vec<Value> = node
        .children
        .iter()
        .map(|c| {
            let sub = node_of(c);
            json!({
                "path": c,
                "label": sub.as_ref().map(|s| render_label(None, s.label)).unwrap_or_else(|| (*c).to_string()),
                "kind": sub.as_ref().map(|s| s.kind).unwrap_or("?"),
            })
        })
        .collect();
    (
        200,
        json!({
            "ok": true,
            "path": p,
            "label": render_label(None, node.label),
            "kind": node.kind,
            "parent": parent,
            "parentLabel": parent_label,
            "children": children,
            "actions": actions_for(node.kind),
        }),
    )
}

/// 打开只读库（不存在返回 None，绝不因为缺库把调用方炸掉）
pub fn open_read(path: &Path) -> Option<Connection> {
    if !path.exists() {
        return None;
    }
    Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memdb() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE items (
                id INTEGER PRIMARY KEY, title TEXT, category TEXT DEFAULT '通用',
                domain TEXT DEFAULT 'memory', importance INTEGER DEFAULT 3,
                tier TEXT DEFAULT 'dynamic', pinned INTEGER DEFAULT 0, mtime TEXT,
                summary_head TEXT, status TEXT DEFAULT 'active',
                inject_kind TEXT DEFAULT 'none', event_kind TEXT
            );",
        )
        .unwrap();
        c
    }

    fn ctx_of<'a>(m: &'a Connection, h: &'a Connection) -> TreeCtx<'a> {
        TreeCtx {
            main_db: m,
            handover_db: h,
            agent_db: None,
            user_db: None,
            data_root: None,
        }
    }

    #[test]
    fn 路径归一与父路径() {
        assert_eq!(normalize_path("a/b//c/"), "a/b/c");
        assert_eq!(normalize_path("/"), "");
        assert_eq!(normalize_path(""), "");
        assert_eq!(normalize_path("."), "");
        // 父路径
        assert_eq!(parent_of(""), None, "根没有上级");
        assert_eq!(parent_of("a"), Some("".to_string()));
        assert_eq!(parent_of("a/b"), Some("a".to_string()));
    }

    #[test]
    fn 根目录列两层() {
        let m = memdb();
        let h = memdb();
        let (code, r) = ls(&ctx_of(&m, &h), "", 30, 0);
        assert_eq!(code, 200);
        assert_eq!(r["label"], "根");
        assert_eq!(r["kind"], "dir");
        assert!(r["parent"].is_null(), "根没有上级");
        let kids: Vec<&str> = r["children"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["path"].as_str().unwrap())
            .collect();
        assert_eq!(kids, vec!["dynamic", "static"]);
    }

    #[test]
    fn 人设卡节点按pinned筛() {
        // ⚠️ 这条钉住 `dynamic/persona` 的判据是 `pinned = 1`
        let m = memdb();
        let h = memdb();
        m.execute("INSERT INTO items (id,title,pinned) VALUES (1,'钉死的',1)", []).unwrap();
        m.execute("INSERT INTO items (id,title,pinned) VALUES (2,'普通的',0)", []).unwrap();

        let (code, r) = ls(&ctx_of(&m, &h), "dynamic/persona", 30, 0);
        assert_eq!(code, 200);
        assert_eq!(r["total"], 1, "只该有 pinned 那条：{r}");
        assert_eq!(r["items"][0]["id"], 1);
        assert_eq!(r["items"][0]["pinned"], true, "pinned 应当是布尔");
    }

    #[test]
    fn 竞争档按event_kind筛() {
        // ⚠️ 判据是 `event_kind IS NOT NULL`，**不是** inject_kind='index'
        let m = memdb();
        let h = memdb();
        m.execute("INSERT INTO items (id,title,event_kind) VALUES (1,'池子里的','pitfall')", []).unwrap();
        m.execute("INSERT INTO items (id,title,event_kind) VALUES (2,'静态的',NULL)", []).unwrap();
        // 故意给静态那条设 inject_kind='index' —— 不该因此进竞争档
        m.execute("UPDATE items SET inject_kind='index' WHERE id=2", []).unwrap();

        let (_, r) = ls(&ctx_of(&m, &h), "dynamic/compete", 30, 0);
        assert_eq!(r["total"], 1, "只该有 event_kind 非空那条：{r}");
        assert_eq!(r["items"][0]["id"], 1);
    }

    #[test]
    fn 普通记忆排除池子() {
        // ⚠️ `static/memory` 必须带 `event_kind IS NULL`，
        //    否则池子条目会一次性涌进"普通长期记忆"，把静态层淹掉
        let m = memdb();
        let h = memdb();
        m.execute("INSERT INTO items (id,title,event_kind) VALUES (1,'普通记忆',NULL)", []).unwrap();
        m.execute("INSERT INTO items (id,title,event_kind) VALUES (2,'池子条目','work')", []).unwrap();

        let (_, r) = ls(&ctx_of(&m, &h), "static/memory", 30, 0);
        assert_eq!(r["total"], 1, "池子那条不该出现：{r}");
        assert_eq!(r["items"][0]["id"], 1);
    }

    #[test]
    fn 交接走独立库() {
        let m = memdb();
        let h = memdb();
        // 主库放一条交接域的（不该被读）
        m.execute("INSERT INTO items (id,title,domain) VALUES (1,'主库里的','handover')", []).unwrap();
        // 交接库放一条
        h.execute("INSERT INTO items (id,title,domain) VALUES (1,'交接库里的','handover')", []).unwrap();

        let (_, r) = ls(&ctx_of(&m, &h), "static/handover", 30, 0);
        assert_eq!(r["total"], 1);
        assert_eq!(r["items"][0]["title"], "交接库里的", "应当读交接库：{r}");
    }

    #[test]
    fn 不存在的路径要404() {
        let m = memdb();
        let h = memdb();
        let (code, r) = ls(&ctx_of(&m, &h), "不存在的/目录", 30, 0);
        assert_eq!(code, 404, "该 404：{r}");
        assert!(r["error"].as_str().unwrap().contains("没有这个目录"));
    }

    #[test]
    fn 分页与hasMore() {
        let m = memdb();
        let h = memdb();
        for id in 1..=10 {
            m.execute(
                "INSERT INTO items (id,title,event_kind) VALUES (?1,?2,'pitfall')",
                params![id, format!("第{id}条")],
            )
            .unwrap();
        }
        let (_, r) = ls(&ctx_of(&m, &h), "dynamic/compete", 3, 0);
        assert_eq!(r["total"], 10);
        assert_eq!(r["items"].as_array().unwrap().len(), 3);
        assert_eq!(r["hasMore"], true);

        let (_, r2) = ls(&ctx_of(&m, &h), "dynamic/compete", 3, 9);
        assert_eq!(r2["hasMore"], false, "最后一页 hasMore 应当是 false");
    }

    #[test]
    fn resolve给动作清单() {
        let (code, r) = resolve_path("static/memory");
        assert_eq!(code, 200);
        assert_eq!(r["kind"], "items");
        let acts: Vec<&str> = r["actions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap())
            .collect();
        // items 节点允许读、写、改、删
        for a in ["ls", "read", "search", "write", "edit", "remove"] {
            assert!(acts.contains(&a), "缺动作 {a}：{acts:?}");
        }
        // 退路显式
        assert_eq!(r["parent"], "static");
        assert_eq!(r["parentLabel"], "静态层");
    }

    #[test]
    fn resolve不存在的给建议() {
        let (code, r) = resolve_path("dynamic/不存在");
        assert_eq!(code, 404);
        assert_eq!(r["parent"], "dynamic");
        let sug: Vec<&str> = r["suggestions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap())
            .collect();
        assert!(sug.contains(&"dynamic/persona"), "应当给同级建议：{sug:?}");
    }
}
