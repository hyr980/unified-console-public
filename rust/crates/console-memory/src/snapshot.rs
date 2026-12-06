//! `/snapshot` —— 冻结快照（旧接口：全量渲染，仅调试用）。
//!
//! 正本＝`index.mjs:347-363`（路由）＋ `lib/protocol/snapshot.mjs`（渲染）
//!        ＋ `lib/protocol/visibility.mjs`（可见性）。
//!
//! ⚠️ 为什么叫"冻结"：注入内容在 request/header.system 里，会话内改它 ＝ 改前缀
//!    ⇒ 每一轮都要重算整个前缀，钱全烧在这上面。冻结 ＝ 前缀稳定 ＝ 便宜。
//!
//! ⚠️ 渲染方式**不照搬** memento：那边条目是一句话短事实、按 (track,scope) 四桶
//!    各有 2000/4000 硬上限；3.0 的条目带长正文，按桶算会得出 68 万字符这种没意义的数字。
//!    ⇒ 这里只报**实际字符数**，不加假限额。
//!
//! ⚠️⚠️ 两个"长度"口径在这一条接口里同时出现，别搞混：
//!    · `chars`（回执最外层）＝ `text.length` ＝ **UTF-16 码元数**（emoji 算 2）；
//!    · 每条的 `maxItemChars=160` 截断与 `- #id 摘要` 的计费，也都按 UTF-16 算。
//!    正本用的是 `String.prototype.length`，所以这里必须走 `jscompat::js_len`。
//!    （`/budget` 那边反过来是按码点算的 —— 见 budget.rs 文件头。）

use crate::jscompat::{js_len, js_slice_lossy};
use console_shared::address::address_template;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::Path;

/// 分组标题（`snapshot.mjs:17`）
///
/// ⚠️ **顺序就是输出顺序**，而且这四组是"白名单"：`track/scope` 组合不在这四个里的条目
///    一律不出现在快照里（`groups.get(key)` 拿不到就 `continue`）。
/// ⚠️ 两个 `{user}` 由 `address_template` 换成真实称呼（称呼正本在 `office/address.json`），
///    但左边的存储键（`user/user-global`）一个字都不能动。
fn group_titles(data_root: &Path) -> [(&'static str, String); 4] {
    [
        (
            "user/user-global",
            address_template(data_root, "{user}的偏好（跨项目通用）"),
        ),
        (
            "user/workspace",
            address_template(data_root, "{user}的偏好（本项目）"),
        ),
        ("agent/user-global", "环境与知识（跨项目通用）".to_string()),
        ("agent/workspace", "环境与知识（本项目）".to_string()),
    ]
}

const HEADER: &str =
    r#"<memory-snapshot note="会话启动时的冻结快照；会话内变更不刷新（保前缀缓存稳定）">"#;

/// `workspaceKey(cwd)`（`visibility.mjs:14`）—— Windows 大小写不敏感
fn workspace_key(cwd: &str) -> String {
    let mut s = cwd.replace('\\', "/");
    while s.ends_with('/') {
        s.pop();
    }
    s.to_lowercase()
}

/// 一条快照条目（只取渲染要用的列）
///
/// ⚠️ 声明成 `pub`：`render_snapshot` / `snapshot_usage` 是对外接口，
///    而它们的签名里带着这个类型 —— 私有类型出现在公开签名上会告警。
pub struct Entry {
    id: Option<i64>,
    title: String,
    summary: Option<String>,
    track: String,
    scope: String,
    workspace_key: Option<String>,
    agent_key: String,
    verified_at: Option<i64>,
    indexed_at: Option<i64>,
}

/// `isVisible(entry, ctx)`（`visibility.mjs:29`）
///
/// 照 memento 的语义，两个条件都要满足：
///   ① `agentKey` 是 ''（共享层）或等于本会话的 agentKey；
///   ② `scope` 是 user-global（全局）或 `scope=workspace` 且 workspaceKey 等于本会话的。
/// ⚠️ **空＝共享**，这个语义别搞反（2.0 那次就是被默认值坑了）。
fn is_visible(e: &Entry, ctx_ws: &str, ctx_agent: &str) -> bool {
    let a_key = e.agent_key.as_str();
    if !(a_key.is_empty() || a_key == ctx_agent) {
        return false;
    }
    if e.scope == "user-global" {
        return true;
    }
    if e.scope == "workspace" {
        let ew = e.workspace_key.as_deref().unwrap_or("");
        return workspace_key(ew) == workspace_key(ctx_ws);
    }
    false
}

/// `String(e.summary || e.title || '')` 再压空白
fn entry_text(e: &Entry) -> String {
    let raw = e
        .summary
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(e.title.as_str());
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.trim().to_string()
}

/// `itemChars(e, maxItem)`（`snapshot.mjs:27`）＋ 截断后的正文
///
/// ⚠️ 顺序照抄：**先算 sm、再截断、再计费**，而且计费时用的是截断后的 sm。
///    先截断再计费与先计费再截断在"是否超上限"这一步会分岔 —— 这里只做正本那一种。
fn item_line(e: &Entry, max_item: usize) -> (String, i64) {
    let mut sm = entry_text(e);
    if js_len(&sm) > max_item {
        sm = format!("{}…", js_slice_lossy(&sm, max_item));
    }
    let id_tag = match e.id {
        Some(id) => format!("#{}{} ", crate::jscompat::pad_start_i64(id, 4), ""),
        None => String::new(),
    };
    let line = format!("- {id_tag}{sm}");
    let cost = js_len(&line) as i64 + 1;
    (line, cost)
}

/// 从库里取全量条目（`status != 'archived'`），**顺序就是 SELECT 的返回顺序**。
fn load_entries(db: &Connection) -> Vec<Entry> {
    let Ok(mut stmt) = db.prepare(
        "SELECT id, COALESCE(title,''), summary, COALESCE(track,'agent'),
                COALESCE(scope,'user-global'), workspace_key, COALESCE(agent_key,''),
                verified_at, indexed_at
         FROM items WHERE status != 'archived'",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |r| {
        Ok(Entry {
            id: r.get::<_, Option<i64>>(0).unwrap_or(None),
            title: r.get::<_, String>(1).unwrap_or_default(),
            summary: r.get::<_, Option<String>>(2).unwrap_or(None),
            track: r.get::<_, String>(3).unwrap_or_else(|_| "agent".into()),
            scope: r.get::<_, String>(4).unwrap_or_else(|_| "user-global".into()),
            workspace_key: r.get::<_, Option<String>>(5).unwrap_or(None),
            agent_key: r.get::<_, String>(6).unwrap_or_default(),
            verified_at: r.get::<_, Option<i64>>(7).unwrap_or(None),
            indexed_at: r.get::<_, Option<i64>>(8).unwrap_or(None),
        })
    }) else {
        return Vec::new();
    };
    rows.flatten().collect()
}

/// 按 `track/scope` 归堆，组内按 `verified_at || indexed_at` **升序**
///
/// ⚠️ 必须是**稳定排序**：JS 的 `Array.prototype.sort` 在 V8 里是稳定的，
///    时间戳相等的那些条目要保持 SELECT 的原序。Rust 的 `sort_by_key` 也是稳定的。
fn group_entries<'a>(entries: &'a [Entry], ctx_ws: &str, ctx_agent: &str) -> Vec<(&'static str, Vec<&'a Entry>)> {
    let titles = ["user/user-global", "user/workspace", "agent/user-global", "agent/workspace"];
    let mut out: Vec<(&'static str, Vec<&Entry>)> = Vec::new();
    for key in titles {
        let mut list: Vec<&Entry> = entries
            .iter()
            .filter(|e| is_visible(e, ctx_ws, ctx_agent))
            .filter(|e| format!("{}/{}", e.track, e.scope) == key)
            .collect();
        list.sort_by_key(|e| e.verified_at.or(e.indexed_at).unwrap_or(0));
        out.push((key, list));
    }
    out
}

/// 渲染冻结快照（`snapshot.mjs:40`）
pub fn render_snapshot(entries: &[Entry], ctx_ws: &str, ctx_agent: &str, data_root: &Path) -> String {
    // 正本默认 `maxItemChars = 160`、`maxTotalChars = 0`（0 = 不限）
    const MAX_ITEM: usize = 160;
    let titles = group_titles(data_root);
    let groups = group_entries(entries, ctx_ws, ctx_agent);

    let visible_count: usize = groups.iter().map(|(_, l)| l.len()).sum();
    if visible_count == 0 {
        return String::new();
    }

    let mut sections: Vec<String> = Vec::new();
    for (key, list) in groups.iter() {
        if list.is_empty() {
            continue;
        }
        let title = titles
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, t)| t.clone())
            .unwrap_or_else(|| key.to_string());
        let mut lines: Vec<String> = Vec::new();
        let mut used: i64 = 0;
        for e in list.iter() {
            let (line, cost) = item_line(e, MAX_ITEM);
            lines.push(line);
            used += cost;
        }
        if !lines.is_empty() {
            sections.push(format!("## {title} — {used} 字符\n{}", lines.join("\n")));
        }
    }
    if sections.is_empty() {
        return String::new();
    }
    // `maxTotalChars` 是 0（不限）⇒ 永远不会有 omitted 尾巴。保留结构只为对齐正本。
    let mut parts: Vec<String> = vec![HEADER.to_string()];
    parts.extend(sections);
    parts.join("\n\n")
}

/// 各组实际字符数（`snapshot.mjs:75`）—— **不加假限额**，就是报数
pub fn snapshot_usage(entries: &[Entry], ctx_ws: &str, ctx_agent: &str, data_root: &Path) -> Value {
    const MAX_ITEM: usize = 160;
    let titles = group_titles(data_root);
    let groups = group_entries(entries, ctx_ws, ctx_agent);

    let mut rows: Vec<Value> = Vec::new();
    let mut total: i64 = 0;
    let mut visible_count: usize = 0;
    for (key, list) in groups.iter() {
        let (track, scope) = key.split_once('/').unwrap_or((key, ""));
        let title = titles
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, t)| t.clone())
            .unwrap_or_else(|| key.to_string());
        let chars: i64 = list.iter().map(|e| item_line(e, MAX_ITEM).1).sum();
        total += chars;
        visible_count += list.len();
        rows.push(json!({
            "track": track,
            "scope": scope,
            "title": title,
            "count": list.len() as i64,
            "chars": chars,
        }));
    }
    json!({
        "rows": rows,
        "totalChars": total,
        "visibleCount": visible_count as i64,
    })
}

/// `/snapshot` 的完整回执（`index.mjs:355-362`）
pub fn snapshot_payload(db: &Connection, data_root: &Path, ws: &str, ag: &str) -> Value {
    let entries = load_entries(db);
    let text = render_snapshot(&entries, ws, ag, data_root);
    json!({
        "ok": true,
        "workspaceKey": ws,
        "agentKey": ag,
        // ⚠️ 是 UTF-16 码元数（`text.length`），不是字符数
        "chars": js_len(&text) as i64,
        "text": text,
        "usage": snapshot_usage(&entries, ws, ag, data_root),
        "note": "这是\"会话启动时\"的快照；会话内变更不刷新（保前缀缓存稳定）",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_sqlite;
    use rusqlite::params;
    use tempfile::TempDir;

    fn seed(db: &Connection) {
        // 一条 user-global（谁都看得见）
        //
        // ⚠️ `summary_head` 是**派生列**：正本 `items.mjs:518` 在写入时
        //    `if (!summaryHead && summary != null) summaryHead = makeSummaryHead(summary)`，
        //    库里存的就是从 summary 切出来的那几个字。而 `/snapshot` 读的正是 `summary`
        //    （`snapshot.mjs` 的 `e.summary || e.title`），所以这里 summary 给了什么，
        //    快照里就显示什么 —— 与 summary_head 无关。
        db.execute(
            "INSERT INTO items (id, rel, title, category, summary, track, scope, agent_key, indexed_at, status)
             VALUES (1,'r1','跨项目偏好','偏好','全局那条','user','user-global','',100,'active')",
            [],
        )
        .unwrap();
        // 一条 workspace（只对这个工作区可见）
        db.execute(
            "INSERT INTO items (id, rel, title, category, summary, track, scope, workspace_key, agent_key, indexed_at, status)
             VALUES (2,'r2','本项目偏好','偏好','本项目那条','user','workspace',?1,'',200,'active')",
            params!["D:\\work\\demo"],
        )
        .unwrap();
        // 一条绑了别的 agent 的（不该被空 agent 看见）
        db.execute(
            "INSERT INTO items (id, rel, title, category, summary, track, scope, agent_key, indexed_at, status)
             VALUES (3,'r3','别人的私有','偏好','私有','agent','user-global','someone',300,'active')",
            [],
        )
        .unwrap();
        // 一条 archived（永不进快照）
        db.execute(
            "INSERT INTO items (id, rel, title, category, summary, track, scope, agent_key, indexed_at, status)
             VALUES (4,'r4','归档的','偏好','归档','agent','user-global','',400,'archived')",
            [],
        )
        .unwrap();
    }

    fn fresh() -> (TempDir, Connection) {
        let tmp = TempDir::new().unwrap();
        let db = open_sqlite(&tmp.path().join("mem.db")).unwrap();
        seed(&db);
        (tmp, db)
    }

    #[test]
    fn 空_agent_只看得见共享层() {
        let (tmp, db) = fresh();
        let p = snapshot_payload(&db, tmp.path(), "d:/work/demo", "");
        let text = p["text"].as_str().unwrap();
        // ⚠️ 快照显示的是 `summary || title`（正本 `snapshot.mjs` 的 `e.summary || e.title`），
        //    不是 title —— 所以断言要用摘要里的字。
        assert!(text.contains("全局那条"), "user-global 必须可见：{text}");
        assert!(text.contains("本项目那条"), "同工作区的 workspace 条目必须可见：{text}");
        assert!(!text.contains("别人的私有"), "绑了别的 agent 的条目不许出现：{text}");
        assert!(!text.contains("归档的"), "archived 不许出现：{text}");
    }

    #[test]
    fn 工作区不匹配时看不到_workspace_条目() {
        let (tmp, db) = fresh();
        let p = snapshot_payload(&db, tmp.path(), "d:/work/other", "");
        let text = p["text"].as_str().unwrap();
        assert!(!text.contains("本项目那条"), "别的工作区条目不许出现：{text}");
        assert!(text.contains("全局那条"));
    }

    #[test]
    fn 没有摘要时退回标题() {
        let tmp = TempDir::new().unwrap();
        let db = open_sqlite(&tmp.path().join("mem.db")).unwrap();
        db.execute(
            "INSERT INTO items (id, rel, title, category, summary, track, scope, agent_key, indexed_at, status)
             VALUES (7,'r7','只有标题没摘要','偏好',NULL,'agent','user-global','',1,'active')",
            [],
        )
        .unwrap();
        let p = snapshot_payload(&db, tmp.path(), "", "");
        let text = p["text"].as_str().unwrap();
        // 正本 `String(e.summary || e.title || '')` —— summary 是 null 时落到 title
        assert!(text.contains("只有标题没摘要"), "{text}");
    }

    #[test]
    fn chars_是_utf16_码元数不是字符数() {
        // ⚠️⚠️ 这条是给 M5 那类改法设的护栏：正本 `chars: text.length` 数的是
        //    **UTF-16 码元**，emoji 算 **2**。用 `chars().count()`（码点）会算成 1。
        //    ⚠️ 必须用 emoji 做样本 —— 纯中文下两个口径相等，测不出区别
        //    （第一版就是这么写的，反向验证时改成码点也照样绿）。
        let tmp = TempDir::new().unwrap();
        let db = open_sqlite(&tmp.path().join("mem.db")).unwrap();
        db.execute(
            "INSERT INTO items (id, rel, title, category, summary, track, scope, agent_key, indexed_at, status)
             VALUES (11,'r11','带表情','偏好',?1,'agent','user-global','',1,'active')",
            params!["😀😀😀"],
        )
        .unwrap();
        let p = snapshot_payload(&db, tmp.path(), "", "");
        let text = p["text"].as_str().unwrap();
        let reported = p["chars"].as_i64().unwrap() as usize;
        // 码点数（Rust chars）与 UTF-16 码元数在含 emoji 时必然不同
        assert_ne!(
            text.chars().count(),
            crate::jscompat::js_len(text),
            "样本里必须真有 emoji，否则这条测不出区别"
        );
        assert_eq!(
            reported,
            crate::jscompat::js_len(text),
            "chars 必须是 UTF-16 码元数（正本 text.length）"
        );
    }

    #[test]
    fn 分组标题与字符计费按正本() {
        let (tmp, db) = fresh();
        let p = snapshot_payload(&db, tmp.path(), "d:/work/demo", "");
        let text = p["text"].as_str().unwrap();
        // 分组标题来自 GROUP_TITLES（{user} 被称呼替换）
        assert!(text.contains("## "), "必须有分组小节：{text}");
        assert!(text.contains("字符"), "分组标题要带「— N 字符」：{text}");
        // usage 四行固定，顺序＝GROUP_TITLES 顺序
        let rows = p["usage"]["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0]["track"], "user");
        assert_eq!(rows[0]["scope"], "user-global");
        assert_eq!(rows[2]["track"], "agent");
        // 本场景可见 2 条
        assert_eq!(p["usage"]["visibleCount"], 2, "可见条数不对：{p}");
        // chars 是渲染文本的 UTF-16 长度
        assert_eq!(p["chars"].as_i64().unwrap() as usize, crate::jscompat::js_len(text));
    }

    #[test]
    fn 没有可见条目时快照是空串而不是报错() {
        let tmp = TempDir::new().unwrap();
        let db = open_sqlite(&tmp.path().join("mem.db")).unwrap();
        let p = snapshot_payload(&db, tmp.path(), "d:/x", "");
        assert_eq!(p["text"], "");
        assert_eq!(p["chars"], 0);
        assert_eq!(p["ok"], true);
        assert_eq!(p["usage"]["visibleCount"], 0);
    }

    #[test]
    fn 超过_160_码元要截断并计入码元不是字节() {
        let tmp = TempDir::new().unwrap();
        let db = open_sqlite(&tmp.path().join("mem.db")).unwrap();
        let long: String = "字".repeat(200); // 200 个汉字 = 200 码元 = 600 字节
        db.execute(
            "INSERT INTO items (id, rel, title, category, summary, track, scope, agent_key, indexed_at, status)
             VALUES (9,'r9','长条目','偏好',?1,'agent','user-global','',1,'active')",
            params![long],
        )
        .unwrap();
        let p = snapshot_payload(&db, tmp.path(), "", "");
        let text = p["text"].as_str().unwrap();
        assert!(!text.contains(&"字".repeat(161)), "超过 160 必须截断：{}", text.len());
        assert!(text.contains('…'), "截断要带省略号");
    }
}

