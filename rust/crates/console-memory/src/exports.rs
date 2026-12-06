//! `/export` 与 `/describe` —— 把整库导出成 md 文件夹、给类目写说明。
//!
//! ⚠️ 2026-12-06 新增。正本＝旧 Node `lib/exports.mjs`（280 行）。
//!
//! 定位（旧 Node 注释原文）：这些产物是**给人看的、给向量图谱显示的**；
//! 读内容一律走 `/get`，不直接读文件。
//!
//! 目录结构（用户 2026-10-31 定的两条规矩）：
//!   ① **有没有附件都要有文件夹**：`exports/<NN_类目>/<0001-[常规]标题>/index.md`
//!   ② **交接单独成套**：`exports/交接/<工作区>/<条目>`，不进类目编号序列，
//!      索引也各出一份（`_总索引.md` vs `交接\_交后索引.md`）
//!
//! ⚠️ 文件夹名规则**必须与 `/card` 等处共用同一个函数**（`readonly::item_folder_name`），
//!    否则 `_说明.md` 里的链接点不进去 —— 旧 Node 为此专门写了一句注释。

use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::Path;

use crate::readonly::{
    category_folder_name, category_seq, exports_dir, item_folder_name, safe_name,
};

/// 解析 JSON 数组字段（`aliases` / `keywords`），坏了就当空
fn parse_arr(s: Option<&str>) -> Vec<String> {
    s.and_then(|x| serde_json::from_str::<Vec<String>>(x).ok())
        .unwrap_or_default()
}

/// 交接条目属于哪个工作区（正本 `domain.mjs` 的 `handoverWorkspace` + `handoverWorkspaceLabel`）
fn handover_ws_label(category: &str, workspace_key: &str) -> String {
    // ⚠️ 交接的工作区优先看 `workspace_key`；没有就从类目名里抠
    //    （类目形如 `交接\dsh-vrchatwork`）
    if !workspace_key.trim().is_empty() {
        let w = workspace_key.replace('\\', "/");
        return w.rsplit('/').next().unwrap_or(&w).to_string();
    }
    let c = category.replace('\\', "/");
    match c.split_once('/') {
        Some((_, rest)) => rest.to_string(),
        None => c,
    }
}

/// 一条准备导出的行
struct ExportRow {
    id: i64,
    title: String,
    category: String,
    tag: Option<String>,
    mtime: Option<String>,
    summary: Option<String>,
    summary_head: Option<String>,
    body: Option<String>,
    aliases: Option<String>,
    keywords: Option<String>,
    version: Option<i64>,
    source: Option<String>,
    status: Option<String>,
    domain: String,
    workspace_key: String,
}

/// 把整库导出成 md 文件夹。
///
/// `domain`：`memory`（默认）／`handover`／`all`
pub fn export_all(
    db: &Connection,
    attachments_root: &Path,
    out_dir: &Path,
    domain: &str,
) -> Result<Value, String> {
    std::fs::create_dir_all(out_dir).map_err(|e| format!("建导出目录失败：{e}"))?;

    let sql = if domain == "all" {
        "SELECT id, title, category, tag, mtime, summary, summary_head, body, aliases, keywords,
                version, source, status, COALESCE(domain,'memory'), COALESCE(workspace_key,'')
         FROM items WHERE status != 'archived'
         ORDER BY category, id"
            .to_string()
    } else {
        "SELECT id, title, category, tag, mtime, summary, summary_head, body, aliases, keywords,
                version, source, status, COALESCE(domain,'memory'), COALESCE(workspace_key,'')
         FROM items WHERE status != 'archived' AND COALESCE(domain,'memory') = ?1
         ORDER BY category, id"
            .to_string()
    };

    let mut stmt = db.prepare(&sql).map_err(|e| e.to_string())?;
    let map_row = |r: &rusqlite::Row| -> rusqlite::Result<ExportRow> {
        Ok(ExportRow {
            id: r.get(0)?,
            title: r.get::<_, String>(1).unwrap_or_default(),
            category: r.get::<_, String>(2).unwrap_or_default(),
            tag: r.get(3)?,
            mtime: r.get(4)?,
            summary: r.get(5)?,
            summary_head: r.get(6)?,
            body: r.get(7)?,
            aliases: r.get(8)?,
            keywords: r.get(9)?,
            version: r.get(10)?,
            source: r.get(11)?,
            status: r.get(12)?,
            domain: r.get::<_, String>(13).unwrap_or_else(|_| "memory".into()),
            workspace_key: r.get::<_, String>(14).unwrap_or_default(),
        })
    };
    let rows: Vec<ExportRow> = if domain == "all" {
        stmt.query_map([], map_row)
            .map_err(|e| e.to_string())?
            .flatten()
            .collect()
    } else {
        stmt.query_map(params![domain], map_row)
            .map_err(|e| e.to_string())?
            .flatten()
            .collect()
    };

    // 类目编号表：`name -> seq`
    let seq_map: std::collections::HashMap<String, i64> = db
        .prepare("SELECT name, seq FROM categories")
        .ok()
        .and_then(|mut s| {
            s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
                .ok()
                .map(|it| it.flatten().collect())
        })
        .unwrap_or_default();

    let mut written = 0usize;
    let mut copied = 0usize;
    let mut with_attach = 0usize;
    let mut used_dirs: std::collections::HashSet<String> = std::collections::HashSet::new();
    let now_label = chrono::Local::now()
        .format("%Y/%-m/%-d %H:%M:%S")
        .to_string();

    for r in &rows {
        // ⭐ 交接走另一套目录：`exports/交接/<工作区>/<条目>`
        //    记忆走原来的：`exports/<NN_类目>/<条目>`
        let is_handover = r.domain == "handover";
        let cat_dir = if is_handover {
            out_dir
                .join("交接")
                .join(safe_name(&handover_ws_label(&r.category, &r.workspace_key)))
        } else {
            let seq = seq_map.get(&r.category).copied();
            out_dir.join(category_folder_name(&r.category, seq))
        };
        std::fs::create_dir_all(&cat_dir).map_err(|e| format!("建类目目录失败：{e}"))?;

        // 条目文件夹：带编号 id；同名再加序号避免互相覆盖
        let base = item_folder_name(r.id, r.tag.as_deref(), &r.title);
        let mut dir_name = base.clone();
        let mut n = 2;
        let key_of = |d: &str| format!("{}\u{0}{d}", cat_dir.display());
        while used_dirs.contains(&key_of(&dir_name)) {
            dir_name = format!("{base}_{n}");
            n += 1;
        }
        used_dirs.insert(key_of(&dir_name));
        let item_dir = cat_dir.join(&dir_name);
        std::fs::create_dir_all(&item_dir).map_err(|e| format!("建条目目录失败：{e}"))?;

        let aliases = parse_arr(r.aliases.as_deref());
        let keywords = parse_arr(r.keywords.as_deref());
        let mut meta: Vec<String> = vec![
            // ⭐ 编号写在正文里 —— 万一文件夹被改名也找得回来
            format!("- **编号**：{}", r.id),
            format!("- **类目**：{}", r.category),
            format!("- **日期**：{}", r.mtime.as_deref().unwrap_or("-")),
            format!(
                "- **状态**：{}　**版本**：{}　**来源**：{}",
                r.status.as_deref().unwrap_or("active"),
                r.version.unwrap_or(1),
                r.source.as_deref().unwrap_or("-")
            ),
        ];
        if let Some(h) = r.summary_head.as_deref().filter(|s| !s.is_empty()) {
            meta.push(format!("- **摘要头**：{}", squeeze(h)));
        }
        if let Some(s) = r.summary.as_deref().filter(|s| !s.is_empty()) {
            meta.push(format!("- **摘要**：{}", squeeze(s)));
        }
        if !aliases.is_empty() {
            meta.push(format!("- **现象别名**：{}", aliases.join(" / ")));
        }
        if !keywords.is_empty() {
            meta.push(format!("- **关键词**：{}", keywords.join(" / ")));
        }

        // 附件：库里的清单 → 拷真身进条目文件夹
        let atts = crate::attachments::list_attachments(db, attachments_root, r.id);
        if !atts.is_empty() {
            with_attach += 1;
        }
        for a in &atts {
            let src = a.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let name = a.get("filename").and_then(|v| v.as_str()).unwrap_or("");
            if src.is_empty() || name.is_empty() {
                continue;
            }
            if Path::new(src).exists() && std::fs::copy(src, item_dir.join(name)).is_ok() {
                copied += 1;
            }
        }

        let tag_prefix = if r.tag.as_deref() == Some("历史") {
            "[历史]"
        } else {
            "[常规]"
        };
        let mut md: Vec<String> = vec![
            format!("# {tag_prefix}{}", r.title),
            String::new(),
        ];
        md.extend(meta);
        md.push(String::new());
        md.push("---".to_string());
        md.push(String::new());
        md.push(r.body.clone().unwrap_or_default());
        if !atts.is_empty() {
            md.push(String::new());
            md.push(crate::attachments::render_attachments_md(&atts));
        }
        md.push(String::new());
        md.push("---".to_string());
        md.push(format!("> 由记忆库 3.0 导出 · id={} · 生成于 {now_label}", r.id));
        md.push("> ⚠️ 这是**导出的视图**，真相在库里；要改内容请走接口，别直接改本文件。".to_string());
        md.push(String::new());

        std::fs::write(item_dir.join("index.md"), md.join("\n"))
            .map_err(|e| format!("写 index.md 失败：{e}"))?;
        written += 1;
    }

    Ok(json!({
        "written": written,
        "copied": copied,
        "withAttach": with_attach,
        "outDir": out_dir.to_string_lossy(),
    }))
}

/// 空白压缩（正本 `.replace(/\s+/g, ' ')`）
fn squeeze(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_ws = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !last_ws {
                out.push(' ');
            }
            last_ws = true;
        } else {
            out.push(c);
            last_ws = false;
        }
    }
    out
}

/// 生成总索引文本（正本 `buildCatalog`）。
///
/// ⭐ 用户 2026-10-31 定：「所有交接单独建索引，不要跟记忆的混一起」
///    ⇒ 这个函数**只出记忆**的索引；交接走 [`build_handover_catalog`] 单独一份。
pub fn build_catalog(db: &Connection, domain: &str) -> (String, usize, usize) {
    let mut stmt = db
        .prepare(
            "SELECT id, title, category, COALESCE(summary,''), COALESCE(mtime,'')
             FROM items WHERE status != 'archived' AND COALESCE(domain,'memory') = ?1
             ORDER BY category, mtime DESC, id DESC",
        )
        .expect("prepare catalog");
    let rows: Vec<(i64, String, String, String, String)> = stmt
        .query_map(params![domain], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1).unwrap_or_default(),
                r.get::<_, String>(2).unwrap_or_default(),
                r.get::<_, String>(3).unwrap_or_default(),
                r.get::<_, String>(4).unwrap_or_default(),
            ))
        })
        .map(|it| it.flatten().collect())
        .unwrap_or_default();

    // 按类目分组（保持 SQL 里的顺序）
    let mut by_cat: Vec<(String, Vec<&(i64, String, String, String, String)>)> = Vec::new();
    for r in &rows {
        match by_cat.iter_mut().find(|(c, _)| c == &r.2) {
            Some((_, list)) => list.push(r),
            None => by_cat.push((r.2.clone(), vec![r])),
        }
    }
    // 按条数降序
    by_cat.sort_by(|a, b| b.1.len().cmp(&a.1.len()));

    let now_label = chrono::Local::now().format("%Y/%-m/%-d %H:%M:%S").to_string();
    let mut lines: Vec<String> = vec![
        "# 记忆库 3.0 · 总索引".to_string(),
        String::new(),
        format!("> 自动生成，别手改。生成时间：{now_label}"),
        format!("> 共 **{}** 条 / **{}** 个类目", rows.len(), by_cat.len()),
        "> ⚠️ 这里只有**记忆**；交接在 `交接/_交接索引.md`，两套分开。".to_string(),
        String::new(),
        "## 类目一览".to_string(),
        String::new(),
        "| 类目 | 条数 |".to_string(),
        "|---|---|".to_string(),
    ];
    for (cat, list) in &by_cat {
        lines.push(format!("| {cat} | {} |", list.len()));
    }
    lines.push(String::new());

    for (cat, list) in &by_cat {
        lines.push(format!("## {cat}（{}）", list.len()));
        lines.push(String::new());
        for (_, title, _, summary, _) in list.iter() {
            let sm = if summary.is_empty() {
                String::new()
            } else {
                format!("：{}", squeeze(summary).chars().take(60).collect::<String>())
            };
            lines.push(format!("- **{title}**{sm}"));
        }
        lines.push(String::new());
    }

    (lines.join("\n"), rows.len(), by_cat.len())
}

/// 交接的独立索引 —— **按工作区分组**（用户要「里面照工作区分类」）。
///
/// 结构：先一张工作区总表，再按工作区分节、节内按日期倒序。
pub fn build_handover_catalog(db: &Connection) -> (String, usize, usize) {
    let mut stmt = db
        .prepare(
            "SELECT id, title, category, COALESCE(summary,''), COALESCE(mtime,''), COALESCE(workspace_key,'')
             FROM items WHERE status != 'archived' AND COALESCE(domain,'memory') = 'handover'
             ORDER BY mtime DESC, id DESC",
        )
        .expect("prepare handover catalog");
    let rows: Vec<(i64, String, String, String, String, String)> = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1).unwrap_or_default(),
                r.get::<_, String>(2).unwrap_or_default(),
                r.get::<_, String>(3).unwrap_or_default(),
                r.get::<_, String>(4).unwrap_or_default(),
                r.get::<_, String>(5).unwrap_or_default(),
            ))
        })
        .map(|it| it.flatten().collect())
        .unwrap_or_default();

    let mut by_ws: Vec<(String, Vec<&(i64, String, String, String, String, String)>)> = Vec::new();
    for r in &rows {
        let ws = handover_ws_label(&r.2, &r.5);
        match by_ws.iter_mut().find(|(w, _)| w == &ws) {
            Some((_, list)) => list.push(r),
            None => by_ws.push((ws, vec![r])),
        }
    }
    by_ws.sort_by(|a, b| b.1.len().cmp(&a.1.len()));

    let now_label = chrono::Local::now().format("%Y/%-m/%-d %H:%M:%S").to_string();
    let mut lines: Vec<String> = vec![
        "# 记忆库 3.0 · 交接索引".to_string(),
        String::new(),
        format!("> 自动生成，别手改。生成时间：{now_label}"),
        format!("> 共 **{}** 条 / **{}** 个工作区", rows.len(), by_ws.len()),
        "> ⚠️ 交接是**流水账**，2.0 池子那边还在写，随时会追加。记忆在 `_总索引.md`，两套分开。".to_string(),
        String::new(),
        "## 工作区一览".to_string(),
        String::new(),
        "| 工作区 | 条数 | 最新日期 |".to_string(),
        "|---|---|---|".to_string(),
    ];
    for (ws, list) in &by_ws {
        let newest = list.first().map(|r| r.4.as_str()).filter(|s| !s.is_empty()).unwrap_or("-");
        lines.push(format!("| {ws} | {} | {newest} |", list.len()));
    }
    lines.push(String::new());

    for (ws, list) in &by_ws {
        lines.push(format!("## {ws}（{}）", list.len()));
        lines.push(String::new());
        for (_, title, _, summary, mtime, _) in list.iter() {
            let sm = if summary.is_empty() {
                String::new()
            } else {
                format!("：{}", squeeze(summary).chars().take(60).collect::<String>())
            };
            let d = if mtime.is_empty() { "-" } else { mtime.as_str() };
            lines.push(format!("- **{d}** —— **{title}**{sm}"));
        }
        lines.push(String::new());
    }

    (lines.join("\n"), rows.len(), by_ws.len())
}

/// 默认导出目录：`<memory_dir>/exports`
pub fn default_out_dir(paths: &crate::db::MemoryPaths) -> std::path::PathBuf {
    exports_dir(paths)
}

/// 给某个类目写 `_说明.md`。
///
/// ⚠️ 手写正文优先用调用方给的 `existing_text`；没给才读现成文件。
///    （从旧文件读会因文件名不同而读空 ⇒ 手写正文丢失 —— 旧 Node 踩过）
pub fn describe_category(
    db: &Connection,
    category: &str,
    existing_text: &str,
    write: bool,
    out_dir: &Path,
) -> Result<Value, String> {
    let count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM items WHERE category = ?1 AND status != 'archived'",
            params![category],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if count == 0 {
        return Err("该类目下没有条目".to_string());
    }

    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let seq = category_seq(db, category);
    let prefix = match seq {
        Some(s) => format!("{s:02}_"),
        None => String::new(),
    };
    // 文件名里不允许路径分隔符
    let safe_cat = category.replace(['\\', '/'], "_");
    let file = out_dir.join("_说明").join(format!("{prefix}{safe_cat}.md"));

    // 现有正文：调用方给的优先
    let existing = if !existing_text.is_empty() {
        existing_text.to_string()
    } else {
        std::fs::read_to_string(&file).unwrap_or_default()
    };

    let text = render_describe(db, category, &existing);
    if write {
        if let Some(p) = file.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        std::fs::write(&file, &text).map_err(|e| format!("写说明失败：{e}"))?;
    }

    Ok(json!({
        "ok": true,
        "category": category,
        "count": count,
        "file": if write { json!(file.to_string_lossy()) } else { Value::Null },
        "hasExisting": !existing.is_empty(),
        // ⚠️ 只回前 800 个**字符**（旧 Node `text.slice(0, 800)` 是切片，不是字节）
        "text": text.chars().take(800).collect::<String>(),
    }))
}

/// 生成说明正文（正本 `exports.mjs:229-262` 的 `describeCategory`）。
///
/// ⚠️ 三处必须照抄，每处都对应旧 Node 踩过的坑：
///    ① **旧正文自带 h1 时不再顶一个**（2.0 的 `_说明.md` 有 `# 判据`），
///       否则渲染出两个 h1，很难看；
///    ② 保留原有正文时**去掉旧的链接区**（那些 `- [[...]]` 行），只重写条目列表；
///    ③ 条目链接必须带**路径**（`类目/文件夹/index`），
///       否则 Obsidian 里几十个 `index` 分不清。
fn render_describe(db: &Connection, category: &str, existing: &str) -> String {
    let mut rows: Vec<(i64, String, Option<String>, Option<String>)> = Vec::new();
    if let Ok(mut stmt) = db.prepare(
        "SELECT id, title, summary, tag FROM items
         WHERE category = ?1 AND status != 'archived'
         ORDER BY mtime DESC, id DESC",
    ) {
        if let Ok(it) = stmt.query_map(params![category], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1).unwrap_or_default(),
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        }) {
            rows = it.flatten().collect();
        }
    }

    let mut lines: Vec<String> = Vec::new();

    // ① 旧正文自带 h1 时不再顶一个
    let has_h1 = existing.lines().any(|l| {
        let t = l.trim_start();
        t.starts_with('#') && {
            let after = t.trim_start_matches('#');
            after.starts_with(char::is_whitespace) && !after.trim().is_empty()
        }
    });
    if !has_h1 {
        lines.push(format!("# {category}"));
        lines.push(String::new());
    }

    // ② 保留原有正文（去掉旧的链接区），只重写条目列表
    if !existing.is_empty() {
        let cleaned: Vec<&str> = existing
            .lines()
            .filter(|l| {
                // 过滤 `- [[...]]...` 那种旧链接行
                let t = l.trim_start();
                !(t.starts_with("- [[") && t.contains("]]"))
            })
            .collect();
        let mut joined = cleaned.join("\n");
        // `\n{3,}` → `\n\n`
        while joined.contains("\n\n\n") {
            joined = joined.replace("\n\n\n", "\n\n");
        }
        let joined = joined.trim();
        if !joined.is_empty() {
            lines.push(joined.to_string());
            lines.push(String::new());
        }
    }

    let now_label = chrono::Local::now()
        .format("%Y/%-m/%-d %H:%M:%S")
        .to_string();
    lines.push(format!("> 共 **{}** 条 · 自动生成于 {now_label}", rows.len()));
    lines.push(String::new());

    let cat_dir = category_folder_name(category, category_seq(db, category));
    for (id, title, summary, tag) in &rows {
        let sm = match summary.as_deref().filter(|s| !s.is_empty()) {
            // ⚠️ 摘要截到 70 **字符**（正本 `.slice(0, 70)`）
            Some(s) => format!("：{}", squeeze(s).chars().take(70).collect::<String>()),
            None => String::new(),
        };
        let folder = item_folder_name(*id, tag.as_deref(), title);
        lines.push(format!("- [[{cat_dir}/{folder}/index|{title}]]{sm}"));
    }
    lines.push(String::new());
    lines.join("\n")
}

/// 清空导出目录（重导出前用，避免残留旧文件）。
///
/// ⚠️ 正本的实现会**递归清空**并顺手删掉变空的子目录。
///    目录要用 `remove_dir` 而不是 `remove_file`（unlink 删不掉目录）。
pub fn clear_dir(dir: &Path) -> usize {
    let mut n = 0usize;
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            n += clear_dir(&p);
            // 目录空了就删掉
            if std::fs::read_dir(&p).map(|r| r.count()).unwrap_or(1) == 0 {
                let _ = std::fs::remove_dir(&p);
            }
        } else if std::fs::remove_file(&p).is_ok() {
            n += 1;
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memdb() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE items (
                id INTEGER PRIMARY KEY, title TEXT, category TEXT DEFAULT '通用',
                tag TEXT, mtime TEXT, summary TEXT, summary_head TEXT, body TEXT,
                aliases TEXT, keywords TEXT, version INTEGER DEFAULT 1, source TEXT,
                status TEXT DEFAULT 'active', domain TEXT DEFAULT 'memory',
                workspace_key TEXT
            );
            CREATE TABLE categories (seq INTEGER PRIMARY KEY, name TEXT UNIQUE, description TEXT, created_at INTEGER);
            CREATE TABLE attachments (
                id INTEGER PRIMARY KEY AUTOINCREMENT, item_id INTEGER, filename TEXT,
                orig_name TEXT, caption TEXT, mime TEXT, size INTEGER, sha256 TEXT, added_at INTEGER
            );",
        )
        .unwrap();
        c
    }

    #[test]
    fn 导出会建出条目文件夹和index() {
        let tmp = tempfile::TempDir::new().unwrap();
        let db = memdb();
        db.execute(
            "INSERT INTO items (id,title,category,body,tag) VALUES (1,'一条记忆','通用','正文内容','常规')",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO categories (seq,name) VALUES (7,'通用')", []).unwrap();

        let out = tmp.path().join("exports");
        let att_root = tmp.path().join("attachments");
        let r = export_all(&db, &att_root, &out, "memory").unwrap();
        assert_eq!(r["written"], 1, "应当写 1 条：{r}");

        // 类目目录带编号前缀
        let cat_dir = out.join("07_通用");
        assert!(cat_dir.exists(), "类目目录不在：{}", cat_dir.display());

        // 条目文件夹带四位编号
        let item_dir = cat_dir.join("0001-[常规]一条记忆");
        assert!(item_dir.exists(), "条目目录不在：{}", item_dir.display());

        let md = std::fs::read_to_string(item_dir.join("index.md")).unwrap();
        assert!(md.contains("# [常规]一条记忆"), "标题不对：{md}");
        assert!(md.contains("正文内容"), "正文没写进去：{md}");
        assert!(md.contains("- **编号**：1"), "编号没写在正文里：{md}");
    }

    #[test]
    fn 同名条目不互相覆盖() {
        let tmp = tempfile::TempDir::new().unwrap();
        let db = memdb();
        // 两条同标题同 tag（id 不同，所以文件夹名其实不同 —— 但把 id 规则弄成一样来验序号）
        db.execute("INSERT INTO items (id,title,category,tag) VALUES (1,'同名','通用','常规')", []).unwrap();
        db.execute("INSERT INTO items (id,title,category,tag) VALUES (2,'同名','通用','常规')", []).unwrap();

        let out = tmp.path().join("exports");
        let att_root = tmp.path().join("attachments");
        export_all(&db, &att_root, &out, "memory").unwrap();

        // 两个目录都存在（0001 和 0002 开头）
        let cat_dir = out.join("通用");
        let entries: Vec<String> = std::fs::read_dir(&cat_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(entries.len(), 2, "应当有 2 个条目目录：{entries:?}");
    }

    #[test]
    fn 交接走单独一套目录() {
        let tmp = tempfile::TempDir::new().unwrap();
        let db = memdb();
        db.execute(
            "INSERT INTO items (id,title,category,domain,workspace_key) VALUES (1,'交接条','交接\\dsh-vrchatwork','handover','d:/dsh-data')",
            [],
        )
        .unwrap();

        let out = tmp.path().join("exports");
        let att_root = tmp.path().join("attachments");
        let r = export_all(&db, &att_root, &out, "all").unwrap();
        assert_eq!(r["written"], 1);

        // 交接目录在 `exports/交接/` 下，不进类目编号序列
        let h_dir = out.join("交接");
        assert!(h_dir.exists(), "交接目录不在：{}", h_dir.display());
    }

    #[test]
    fn 归档的不导出() {
        let tmp = tempfile::TempDir::new().unwrap();
        let db = memdb();
        db.execute("INSERT INTO items (id,title,status) VALUES (1,'活的','active')", []).unwrap();
        db.execute("INSERT INTO items (id,title,status) VALUES (2,'归档的','archived')", []).unwrap();

        let out = tmp.path().join("exports");
        let att_root = tmp.path().join("attachments");
        let r = export_all(&db, &att_root, &out, "memory").unwrap();
        assert_eq!(r["written"], 1, "归档的不该导出：{r}");
    }

    #[test]
    fn 域过滤生效() {
        let tmp = tempfile::TempDir::new().unwrap();
        let db = memdb();
        db.execute("INSERT INTO items (id,title,domain) VALUES (1,'记忆','memory')", []).unwrap();
        db.execute("INSERT INTO items (id,title,domain) VALUES (2,'交接','handover')", []).unwrap();

        let out = tmp.path().join("exports");
        let att_root = tmp.path().join("attachments");
        let m = export_all(&db, &att_root, &out, "memory").unwrap();
        assert_eq!(m["written"], 1, "memory 域只该导 1 条：{m}");

        let out2 = tmp.path().join("exports2");
        let a = export_all(&db, &att_root, &out2, "all").unwrap();
        assert_eq!(a["written"], 2, "all 域该导 2 条：{a}");
    }

    #[test]
    fn 类目没编号也能导出() {
        // ⚠️ 类目没登记进 categories 表时，目录名不带编号前缀（而不是报错）
        let tmp = tempfile::TempDir::new().unwrap();
        let db = memdb();
        db.execute("INSERT INTO items (id,title,category) VALUES (1,'t','没登记的类目')", []).unwrap();

        let out = tmp.path().join("exports");
        let att_root = tmp.path().join("attachments");
        export_all(&db, &att_root, &out, "memory").unwrap();
        assert!(
            out.join("没登记的类目").exists(),
            "没编号的类目目录没建出来"
        );
    }

    #[test]
    fn 说明会带上条目链接() {
        let tmp = tempfile::TempDir::new().unwrap();
        let db = memdb();
        db.execute("INSERT INTO items (id,title,category,tag,summary,mtime) VALUES (1,'第一条','通用','常规','一条摘要','2026-01-01')", []).unwrap();
        db.execute("INSERT INTO categories (seq,name) VALUES (3,'通用')", []).unwrap();

        let out = tmp.path().join("exports");
        let r = describe_category(&db, "通用", "这类装通用的事", true, &out).unwrap();
        assert_eq!(r["count"], 1);
        let text = r["text"].as_str().unwrap_or("");
        assert!(text.contains("这类装通用的事"), "手写正文丢了：{text}");
        // ⚠️ 链接格式照正本：`- [[类目/文件夹/index|标题]]：摘要`
        //    必须带**路径**，否则 Obsidian 里几十个 index 分不清
        assert!(
            text.contains("[[03_通用/0001-[常规]第一条/index|第一条]]"),
            "链接格式不对：{text}"
        );
        assert!(text.contains("：一条摘要"), "摘要没带上：{text}");

        // 文件真的写了
        let file = r["file"].as_str().unwrap_or("");
        assert!(Path::new(file).exists(), "文件没写：{file}");
    }

    #[test]
    fn 旧正文自带h1就不再顶一个() {
        // ⚠️ 2.0 的 `_说明.md` 自带 `# 判据` 这种 h1；
        //    再顶一个 `# 类目` 会变成**两个 h1**，渲染出来很难看（旧 Node 踩过）。
        let tmp = tempfile::TempDir::new().unwrap();
        let db = memdb();
        db.execute("INSERT INTO items (id,title,category,tag) VALUES (1,'t','通用','常规')", []).unwrap();

        let out = tmp.path().join("exports");
        let r = describe_category(&db, "通用", "# 判据\n\n这是我手写的说明", true, &out).unwrap();
        let text = r["text"].as_str().unwrap_or("");
        // 只该有一个 h1（就是手写那个），不该再顶 `# 通用`
        assert!(!text.starts_with("# 通用"), "又顶了一个 h1：{text}");
        assert!(text.starts_with("# 判据"), "手写的 h1 丢了：{text}");
    }

    #[test]
    fn 旧链接行会被清掉() {
        // ⚠️ 重跑说明时，旧的 `- [[...]]` 链接行要被清掉再重写，
        //    否则每跑一次就多一堆重复链接
        let tmp = tempfile::TempDir::new().unwrap();
        let db = memdb();
        db.execute("INSERT INTO items (id,title,category,tag) VALUES (1,'新的','通用','常规')", []).unwrap();

        let out = tmp.path().join("exports");
        let existing = "# 通用\n\n手写的内容\n\n- [[01_通用/0009-[常规]旧的/index|旧的]]：旧摘要\n";
        let r = describe_category(&db, "通用", existing, false, &out).unwrap();
        let text = r["text"].as_str().unwrap_or("");
        assert!(text.contains("手写的内容"), "手写内容丢了：{text}");
        assert!(!text.contains("旧的/index"), "旧链接没清掉：{text}");
        assert!(text.contains("新的"), "新条目没写上：{text}");
    }

    #[test]
    fn 空类目要报错() {
        let tmp = tempfile::TempDir::new().unwrap();
        let db = memdb();
        let out = tmp.path().join("exports");
        let e = describe_category(&db, "空类目", "", true, &out).unwrap_err();
        assert!(e.contains("没有条目"), "文案不对：{e}");
    }

    #[test]
    fn 说明文本截到800字符() {
        let tmp = tempfile::TempDir::new().unwrap();
        let db = memdb();
        for id in 1..=100 {
            db.execute(
                "INSERT INTO items (id,title,category,tag) VALUES (?1,?2,'通用','常规')",
                params![id, format!("第{id}条相当长的标题用来把输出撑长")],
            )
            .unwrap();
        }
        let out = tmp.path().join("exports");
        let r = describe_category(&db, "通用", "", true, &out).unwrap();
        let n = r["text"].as_str().unwrap_or("").chars().count();
        assert_eq!(n, 800, "应当截到 800 字符，实际 {n}");
    }
}
