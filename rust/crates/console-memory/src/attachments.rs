//! 附件：一个条目可以挂文件（截图 / 脚本 / 代码 / 模型 / 文档…）。
//!
//! ⚠️ 2026-12-06 新增。正本＝旧 Node `lib/attachments.mjs`（235 行）。
//!
//! 定位（旧 Node 注释原文）：附件本身是**内容的一部分**，但**不写进 body** ——
//! body 保持纯净，附件表在 `/get` 与 `/export` 时动态渲染。
//! 这样改附件不用重算向量，手改正文也不会跟自动区打架。
//!
//! ⚠️ 目录用 `<附件根>/<itemId>/`，**用 id 不用标题** —— 条目改名/换类目都不丢。

use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// 单个附件大小上限（30MB）—— 记忆库不是网盘，大视频请放别处
pub const MAX_ATTACHMENT_BYTES: u64 = 30 * 1024 * 1024;

/// 按后缀判类型。
///
/// ⚠️ 后缀本身就是标记，不需要类型映射表之外的魔法（旧 Node 原话）。
pub fn classify(file: &str) -> &'static str {
    let ext = Path::new(file)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "svg" | "ico" | "heic" | "tif"
        | "tiff" => "图片",
        "mp4" | "mov" | "webm" | "avi" | "mkv" | "gifv" => "视频",
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" => "音频",
        "pdf" | "md" | "txt" | "rtf" | "epub" | "doc" | "docx" | "odt" => "文档",
        "xls" | "xlsx" | "csv" | "ods" => "表格",
        "ppt" | "pptx" | "odp" => "幻灯片",
        "json" | "yaml" | "yml" | "toml" | "xml" | "db" | "sqlite" | "sqlite3" | "parquet" => "数据",
        "js" | "mjs" | "cjs" | "ts" | "jsx" | "tsx" | "py" | "ps1" | "cmd" | "bat" | "sh"
        | "c" | "h" | "cpp" | "hpp" | "cs" | "java" | "hlsl" | "glsl" | "shader" | "rs"
        | "go" => "代码",
        "css" | "scss" | "html" | "htm" => "网页",
        "zip" | "7z" | "rar" | "tar" | "gz" => "压缩包",
        "blend" | "blend1" | "fbx" | "obj" | "glb" | "gltf" | "vrm" | "unitypackage" | "stl"
        | "usd" => "模型",
        "prefab" | "mat" | "asset" | "anim" => "资源",
        "dll" | "exe" | "so" | "bin" | "asar" | "patched" => "二进制",
        "log" | "diff" | "patch" => "日志",
        _ => "文件",
    }
}

/// Windows 文件名安全化：去掉 `\ / : * ? " < > |` 和控制字符，压缩空格，限量长。
///
/// ⚠️ **保留后缀、中间截断**：直接 `chars().take(80)` 会把 `.png` 一起切掉，
///    之后就判不出类型了。旧 Node 的做法是"截 stem、后缀另算"。
pub fn safe_file_name(name: &str) -> String {
    // 先统一分隔符再取最后一段（`basename` 的语义）
    let unified = name.replace('\\', "/");
    let base = unified.rsplit('/').next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    // 压缩连续空格
    let mut squeezed = String::with_capacity(cleaned.len());
    let mut last_space = false;
    for c in cleaned.chars() {
        if c.is_whitespace() {
            if !last_space {
                squeezed.push(' ');
            }
            last_space = true;
        } else {
            squeezed.push(c);
            last_space = false;
        }
    }
    let trimmed = squeezed.trim().to_string();
    if trimmed.is_empty() {
        return "file".to_string();
    }
    // 保留后缀，中间截断
    let p = Path::new(&trimmed);
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_string())
        .unwrap_or_default();
    let stem_len = trimmed.chars().count() - ext.chars().count() - if ext.is_empty() { 0 } else { 1 };
    let stem: String = trimmed.chars().take(stem_len.min(80)).collect();
    let ext_short: String = ext.chars().take(12).collect();
    let out = if ext_short.is_empty() {
        stem
    } else {
        format!("{stem}.{ext_short}")
    };
    if out.is_empty() {
        "file".to_string()
    } else {
        out
    }
}

/// 条目的附件目录
pub fn item_dir(attachments_root: &Path, item_id: i64) -> PathBuf {
    attachments_root.join(item_id.to_string())
}

/// 登记进库（文件已复制好之后调）
fn insert_row(
    db: &Connection,
    item_id: i64,
    filename: &str,
    orig_name: Option<&str>,
    caption: Option<&str>,
    size: u64,
    sha256: &str,
) -> Result<i64, String> {
    let now = chrono::Utc::now().timestamp_millis();
    let mime = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_lowercase())
        .unwrap_or_default();

    let existing: Option<i64> = db
        .query_row(
            "SELECT id FROM attachments WHERE item_id=? AND filename=?",
            params![item_id, filename],
            |r| r.get(0),
        )
        .ok();
    if let Some(id) = existing {
        db.execute(
            "UPDATE attachments SET orig_name=COALESCE(?1,orig_name), caption=COALESCE(?2,caption),
                    size=?3, sha256=?4, mime=?5, added_at=?6 WHERE id=?7",
            params![orig_name, caption, size as i64, sha256, mime, now, id],
        )
        .map_err(|e| e.to_string())?;
        return Ok(id);
    }
    db.execute(
        "INSERT INTO attachments (item_id,filename,orig_name,caption,size,sha256,mime,added_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![item_id, filename, orig_name, caption, size as i64, sha256, mime, now],
    )
    .map_err(|e| e.to_string())?;
    Ok(db.last_insert_rowid())
}

/// 把一批文件挂到一个条目上。
///
/// `replace`：true ⇒ 先清掉该条目已有附件（默认 false，只追加）。
///
/// 返回 `(目录, 成功列表, 跳过列表)`。
pub fn attach_many(
    db: &Connection,
    attachments_root: &Path,
    item_id: i64,
    list: &[Value],
    replace: bool,
) -> Value {
    let dir = item_dir(attachments_root, item_id);
    let _ = std::fs::create_dir_all(&dir);

    if replace {
        if let Err(e) = db.execute("DELETE FROM attachments WHERE item_id=?", params![item_id]) {
            return json!({
                "ok": false,
                "error": format!("清理旧附件记录失败：{e}"),
                "dir": dir.to_string_lossy(),
                "done": [],
                "skipped": [],
            });
        }
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    let mut done: Vec<Value> = Vec::new();
    let mut skipped: Vec<Value> = Vec::new();

    for a in list {
        let raw_path = a.get("path").and_then(|v| v.as_str()).unwrap_or("");
        let caption = a.get("caption").and_then(|v| v.as_str()).unwrap_or("");
        let src = PathBuf::from(raw_path);
        // ⚠️ 不存在就跳过而不是报错 —— 一批里有一个坏的，不该整批失败
        if raw_path.is_empty() || !src.exists() {
            skipped.push(json!({ "path": raw_path, "why": "源文件不存在" }));
            continue;
        }
        let meta = match std::fs::metadata(&src) {
            Ok(m) => m,
            Err(e) => {
                skipped.push(json!({ "path": raw_path, "why": format!("读不了：{e}") }));
                continue;
            }
        };
        if !meta.is_file() {
            skipped.push(json!({ "path": raw_path, "why": "不是文件" }));
            continue;
        }
        if meta.len() > MAX_ATTACHMENT_BYTES {
            skipped.push(json!({
                "path": raw_path,
                "why": format!(
                    "超过 {}MB 上限（{:.1}MB）",
                    MAX_ATTACHMENT_BYTES / 1048576,
                    meta.len() as f64 / 1048576.0
                ),
            }));
            continue;
        }
        // 源文件已经在附件目录里 ⇒ 跳过（自己拷自己）
        if let (Ok(a), Ok(b)) = (dir.canonicalize(), src.canonicalize()) {
            if a == b {
                skipped.push(json!({ "path": raw_path, "why": "源文件已经在附件目录里" }));
                continue;
            }
        }

        // 同名冲突：大小一样就当同一份跳过；不一样就加序号
        let base_name = src
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("file");
        let mut name = safe_file_name(base_name);
        let target0 = dir.join(&name);
        if target0.exists() {
            let same_size = std::fs::metadata(&target0).map(|m| m.len()).unwrap_or(u64::MAX) == meta.len();
            if same_size {
                skipped.push(json!({ "path": raw_path, "why": "同名同大小，视为已有" }));
                continue;
            }
            let p = Path::new(&name);
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_string();
            let stem_len = name.chars().count() - ext.chars().count() - if ext.is_empty() { 0 } else { 1 };
            let stem: String = name.chars().take(stem_len).collect();
            let mut n = 2;
            loop {
                let cand = if ext.is_empty() {
                    format!("{stem}_{n}")
                } else {
                    format!("{stem}_{n}.{ext}")
                };
                if !dir.join(&cand).exists() {
                    name = cand;
                    break;
                }
                n += 1;
            }
        }

        let target = dir.join(&name);
        if let Err(e) = std::fs::copy(&src, &target) {
            skipped.push(json!({ "path": raw_path, "why": format!("复制失败：{e}") }));
            continue;
        }
        let sha = crate::sha256::file_sha256_hex(&target).unwrap_or_default();
        let orig = src.file_name().and_then(|s| s.to_str()).unwrap_or("");
        match insert_row(db, item_id, &name, Some(orig), Some(caption), meta.len(), &sha) {
            Ok(id) => done.push(json!({
                "id": id,
                "filename": name,
                "type": classify(&name),
                "size": meta.len(),
                "caption": caption,
            })),
            Err(e) => skipped.push(json!({ "path": raw_path, "why": format!("登记失败：{e}") })),
        }
    }

    json!({
        "dir": dir.to_string_lossy(),
        "done": done,
        "skipped": skipped,
    })
}

/// 列附件
pub fn list_attachments(db: &Connection, attachments_root: &Path, item_id: i64) -> Vec<Value> {
    let Ok(mut stmt) =
        db.prepare("SELECT filename, orig_name, caption, size, sha256, mime, added_at FROM attachments WHERE item_id=? ORDER BY id")
    else {
        return Vec::new();
    };
    stmt.query_map(params![item_id], |r| {
        let filename: String = r.get(0).unwrap_or_default();
        Ok(json!({
            // ⚠️ 字段名保持 snake_case（`orig_name`），与旧 Node 一致 —— 前端按名取值
            "filename": filename,
            "orig_name": r.get::<_, Option<String>>(1)?,
            "caption": r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            "type": classify(&filename),
            "size": r.get::<_, Option<i64>>(3)?,
            "sha256": r.get::<_, Option<String>>(4)?,
            "mime": r.get::<_, Option<String>>(5)?,
            "added_at": r.get::<_, Option<i64>>(6)?,
            // 调用方要取文件时直接用，不用自己拼
            "path": item_dir(attachments_root, item_id).join(&filename).to_string_lossy(),
        }))
    })
    .map(|it| it.flatten().collect())
    .unwrap_or_default()
}

/// 删一个附件（文件 + 库里的行）。找不到返回 false。
pub fn remove_attachment(
    db: &Connection,
    attachments_root: &Path,
    item_id: i64,
    filename: &str,
) -> bool {
    let id: Option<i64> = db
        .query_row(
            "SELECT id FROM attachments WHERE item_id=? AND filename=?",
            params![item_id, filename],
            |r| r.get(0),
        )
        .ok();
    let Some(id) = id else { return false };
    if filename.is_empty()
        || filename == "."
        || filename == ".."
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains(':')
        || filename.contains('\0')
    {
        return false;
    }
    let dir = item_dir(attachments_root, item_id);
    let p = dir.join(filename);
    if let (Ok(base_c), Ok(p_c)) = (std::fs::canonicalize(&dir), std::fs::canonicalize(&p)) {
        if !p_c.starts_with(&base_c) {
            return false;
        }
    }
    // ⚠️ 文件删失败也继续删库里的行 —— 否则会留下"登记着但永远删不掉"的僵尸
    let _ = std::fs::remove_file(&p);
    db.execute("DELETE FROM attachments WHERE id=?", params![id]).is_ok()
}

/// 清理附件：找出"没用的"三样东西。
///
///   ① `orphanFiles`  目录里有文件，但库里没登记（多半是手工丢进去的、或登记被删了）
///   ② `deadRecords`  库里登记了，但文件已经不在了
///   ③ `orphanDirs`   条目已经不在了（或不是合法 id），目录还留着
///
/// ⭐ 默认 `dry_run=true` 只报告不动手；要真删必须显式传 false。
pub fn gc_attachments(db: &Connection, attachments_root: &Path, dry_run: bool) -> Value {
    let base = attachments_root;
    let mut orphan_files: Vec<Value> = Vec::new();
    let mut dead_records: Vec<Value> = Vec::new();
    let mut orphan_dirs: Vec<Value> = Vec::new();
    let mut total_files = 0usize;
    let mut total_bytes = 0u64;
    let mut removed_files = 0usize;
    let mut removed_dirs = 0usize;
    let mut removed_records = 0usize;

    if !base.exists() {
        return json!({
            "base": base.to_string_lossy(),
            "dryRun": dry_run,
            "orphanFiles": [], "deadRecords": [], "orphanDirs": [],
            "totalFiles": 0, "totalBytes": 0, "totalMB": 0.0,
            "removedFiles": 0, "removedDirs": 0, "removedRecords": 0,
        });
    }

    // 库里登记了什么
    let mut by_item: std::collections::HashMap<i64, std::collections::HashSet<String>> =
        std::collections::HashMap::new();
    let mut rows: Vec<(i64, i64, String)> = Vec::new();
    if let Ok(mut stmt) = db.prepare("SELECT id, item_id, filename FROM attachments") {
        if let Ok(it) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2).unwrap_or_default(),
            ))
        }) {
            for (id, item_id, filename) in it.flatten() {
                by_item.entry(item_id).or_default().insert(filename.clone());
                rows.push((id, item_id, filename));
            }
        }
    }

    // 条目还在不在
    let live_items: std::collections::HashSet<i64> = db
        .prepare("SELECT id FROM items")
        .ok()
        .and_then(|mut s| {
            s.query_map([], |r| r.get::<_, i64>(0))
                .ok()
                .map(|it| it.flatten().collect())
        })
        .unwrap_or_default();

    if let Ok(rd) = std::fs::read_dir(base) {
        for e in rd.flatten() {
            if !e.path().is_dir() {
                continue;
            }
            let name = e.file_name().to_string_lossy().to_string();
            let dir = e.path();
            let parsed = name.parse::<i64>().ok();
            match parsed {
                Some(item_id) if live_items.contains(&item_id) => {
                    let registered = by_item.get(&item_id).cloned().unwrap_or_default();
                    if let Ok(files) = std::fs::read_dir(&dir) {
                        for f in files.flatten() {
                            let fname = f.file_name().to_string_lossy().to_string();
                            let size = std::fs::metadata(f.path()).map(|m| m.len()).unwrap_or(0);
                            total_files += 1;
                            total_bytes += size;
                            if !registered.contains(&fname) {
                                orphan_files.push(json!({
                                    "itemId": item_id,
                                    "filename": fname,
                                    "size": size,
                                    "path": f.path().to_string_lossy(),
                                }));
                            }
                        }
                    }
                }
                _ => {
                    let files = std::fs::read_dir(&dir).map(|r| r.count()).unwrap_or(0);
                    orphan_dirs.push(json!({
                        "dir": dir.to_string_lossy(),
                        "files": files,
                        "reason": if parsed.is_some() { "条目已不存在" } else { "目录名不是条目 id" },
                    }));
                }
            }
        }
    }

    // 登记了但文件没了
    for (id, item_id, filename) in &rows {
        if !item_dir(base, *item_id).join(filename).exists() {
            dead_records.push(json!({ "id": id, "itemId": item_id, "filename": filename }));
        }
    }

    if !dry_run {
        for o in &orphan_files {
            if let Some(p) = o.get("path").and_then(|v| v.as_str()) {
                if std::fs::remove_file(p).is_ok() {
                    removed_files += 1;
                }
            }
        }
        for d in &orphan_dirs {
            if let Some(p) = d.get("dir").and_then(|v| v.as_str()) {
                if std::fs::remove_dir_all(p).is_ok() {
                    removed_dirs += 1;
                }
            }
        }
        for r in &dead_records {
            if let Some(id) = r.get("id").and_then(|v| v.as_i64()) {
                if db.execute("DELETE FROM attachments WHERE id=?", params![id]).is_ok() {
                    removed_records += 1;
                }
            }
        }
    }

    json!({
        "base": base.to_string_lossy(),
        "dryRun": dry_run,
        "orphanFiles": orphan_files,
        "deadRecords": dead_records,
        "orphanDirs": orphan_dirs,
        "totalFiles": total_files,
        "totalBytes": total_bytes,
        "totalMB": ((total_bytes as f64 / 1048576.0) * 100.0).round() / 100.0,
        "removedFiles": removed_files,
        "removedDirs": removed_dirs,
        "removedRecords": removed_records,
    })
}

/// 附件表 → Markdown（导出时拼在正文后面；库里的 body 保持干净）
pub fn render_attachments_md(list: &[Value]) -> String {
    if list.is_empty() {
        return String::new();
    }
    let mut lines: Vec<String> = vec![
        String::new(),
        "## 附件".to_string(),
        String::new(),
        "| 文件 | 类型 | 大小 | 说明 |".to_string(),
        "|---|---|---|---|".to_string(),
    ];
    for a in list {
        let size = a.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
        let kb = if size >= 1048576 {
            format!("{:.1} MB", size as f64 / 1048576.0)
        } else {
            format!("{} KB", (size as f64 / 1024.0).round().max(1.0) as u64)
        };
        let filename = a.get("filename").and_then(|v| v.as_str()).unwrap_or("");
        let ty = a.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let cap = a
            .get("caption")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .replace('|', "／")
            .replace('\n', " ");
        lines.push(format!(
            "| `{filename}` | {ty} | {kb} | {} |",
            if cap.is_empty() { "—" } else { cap.as_str() }
        ));
    }
    lines.push(String::new());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memdb() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE items (id INTEGER PRIMARY KEY, title TEXT);
             CREATE TABLE attachments (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                item_id INTEGER NOT NULL,
                filename TEXT NOT NULL,
                orig_name TEXT, caption TEXT, mime TEXT, size INTEGER, sha256 TEXT,
                added_at INTEGER,
                UNIQUE(item_id, filename)
             );",
        )
        .unwrap();
        c
    }

    #[test]
    fn 类型按后缀判() {
        assert_eq!(classify("a.png"), "图片");
        assert_eq!(classify("a.PNG"), "图片", "大写后缀也要认");
        assert_eq!(classify("a.rs"), "代码");
        assert_eq!(classify("a.vrm"), "模型");
        assert_eq!(classify("a.unknown"), "文件");
        assert_eq!(classify("没有后缀"), "文件");
    }

    #[test]
    fn 文件名安全化保留后缀() {
        // ⚠️ 关键：长名字要**中间截断但保住后缀**，
        //    否则截完判不出类型（这是旧 Node 专门处理的）
        let long = format!("{}.png", "很长的名字".repeat(30));
        let safe = safe_file_name(&long);
        assert!(safe.ends_with(".png"), "后缀丢了：{safe}");
        assert!(safe.chars().count() <= 84, "没截短：{}", safe.chars().count());
    }

    #[test]
    fn 危险字符被替换() {
        let s = safe_file_name("a<b>c:d\"e/f\\g|h?i*j.txt");
        assert!(!s.contains('<'), "尖括号没处理：{s}");
        assert!(!s.contains(':'), "冒号没处理：{s}");
        assert!(!s.contains('*'), "星号没处理：{s}");
        assert!(s.ends_with(".txt"), "后缀丢了：{s}");
    }

    #[test]
    fn 空名字给默认值() {
        assert_eq!(safe_file_name(""), "file");
        assert_eq!(safe_file_name("   "), "file");
        assert_eq!(safe_file_name("///"), "file");
    }

    #[test]
    fn 挂附件会复制并登记() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("attachments");
        let db = memdb();
        db.execute("INSERT INTO items (id,title) VALUES (1,'t')", []).unwrap();

        // 造一个源文件
        let src = tmp.path().join("源图.png");
        std::fs::write(&src, "fake png bytes".as_bytes()).unwrap();

        let r = attach_many(
            &db,
            &root,
            1,
            &[json!({ "path": src.to_string_lossy(), "caption": "一张图" })],
            false,
        );
        let done = r.get("done").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        assert_eq!(done.len(), 1, "没挂上：{r}");

        // 文件真的复制过去了
        let target = item_dir(&root, 1).join("源图.png");
        assert!(target.exists(), "文件没复制到 {}", target.display());

        // 库里登记了
        let n: i64 = db
            .query_row("SELECT COUNT(*) FROM attachments WHERE item_id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn 源文件不存在要跳过而不是整批失败() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("attachments");
        let db = memdb();
        db.execute("INSERT INTO items (id,title) VALUES (1,'t')", []).unwrap();

        let good = tmp.path().join("好的.png");
        std::fs::write(&good, "x".as_bytes()).unwrap();

        let r = attach_many(
            &db,
            &root,
            1,
            &[
                json!({ "path": "D:/绝对不存在的文件.png" }),
                json!({ "path": good.to_string_lossy() }),
            ],
            false,
        );
        let done = r.get("done").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let skipped = r.get("skipped").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        assert_eq!(done.len(), 1, "好的那个应当成功：{r}");
        assert_eq!(skipped.len(), 1, "坏的应当被跳过：{r}");
    }

    #[test]
    fn 超大文件要拒() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("attachments");
        let db = memdb();
        db.execute("INSERT INTO items (id,title) VALUES (1,'t')", []).unwrap();

        // 造一个超过上限的文件（用 set_len 免得真写 30MB）
        let big = tmp.path().join("大文件.bin");
        let f = std::fs::File::create(&big).unwrap();
        f.set_len(MAX_ATTACHMENT_BYTES + 1).unwrap();
        drop(f);

        let r = attach_many(&db, &root, 1, &[json!({ "path": big.to_string_lossy() })], false);
        let done = r.get("done").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let skipped = r.get("skipped").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        assert!(done.is_empty(), "超大文件不该成功");
        assert!(
            skipped[0].get("why").and_then(|v| v.as_str()).unwrap_or("").contains("上限"),
            "拒绝理由不对：{r}"
        );
    }

    #[test]
    fn 同名不同大小加序号() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("attachments");
        let db = memdb();
        db.execute("INSERT INTO items (id,title) VALUES (1,'t')", []).unwrap();

        let src = tmp.path().join("同名.png");
        std::fs::write(&src, "第一版".as_bytes()).unwrap();
        attach_many(&db, &root, 1, &[json!({ "path": src.to_string_lossy() })], false);

        // 改内容（大小不同）再挂一次
        std::fs::write(&src, "第二版更长一些的内容".as_bytes()).unwrap();
        let r = attach_many(&db, &root, 1, &[json!({ "path": src.to_string_lossy() })], false);
        let done = r.get("done").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        assert_eq!(done.len(), 1, "第二个应当成功：{r}");
        let name = done[0].get("filename").and_then(|v| v.as_str()).unwrap_or("");
        assert!(name.contains("_2"), "没加序号：{name}");
    }

    #[test]
    fn 同名同大小视为已有() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("attachments");
        let db = memdb();
        db.execute("INSERT INTO items (id,title) VALUES (1,'t')", []).unwrap();

        let src = tmp.path().join("同一个.png");
        std::fs::write(&src, "一样的".as_bytes()).unwrap();
        attach_many(&db, &root, 1, &[json!({ "path": src.to_string_lossy() })], false);

        let r = attach_many(&db, &root, 1, &[json!({ "path": src.to_string_lossy() })], false);
        let skipped = r.get("skipped").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        assert_eq!(skipped.len(), 1, "第二次应当被跳过：{r}");
        assert!(
            skipped[0].get("why").and_then(|v| v.as_str()).unwrap_or("").contains("同名同大小"),
            "理由不对：{r}"
        );
    }

    #[test]
    fn 删附件连文件一起删() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("attachments");
        let db = memdb();
        db.execute("INSERT INTO items (id,title) VALUES (1,'t')", []).unwrap();
        let src = tmp.path().join("删我.png");
        std::fs::write(&src, "x".as_bytes()).unwrap();
        attach_many(&db, &root, 1, &[json!({ "path": src.to_string_lossy() })], false);

        assert!(remove_attachment(&db, &root, 1, "删我.png"), "删除应当成功");
        assert!(!item_dir(&root, 1).join("删我.png").exists(), "文件还在");
        let n: i64 = db
            .query_row("SELECT COUNT(*) FROM attachments", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "库里的行还在");

        // 再删一次应当返回 false
        assert!(!remove_attachment(&db, &root, 1, "删我.png"), "不存在的应当返回 false");
    }

    #[test]
    fn gc默认只报告不动手() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("attachments");
        let db = memdb();
        db.execute("INSERT INTO items (id,title) VALUES (1,'t')", []).unwrap();

        // 造一个孤儿文件（目录里有、库里没登记）
        let d = item_dir(&root, 1);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("孤儿.png"), "x".as_bytes()).unwrap();

        let r = gc_attachments(&db, &root, true);
        let orphans = r.get("orphanFiles").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        assert_eq!(orphans.len(), 1, "应当找出孤儿文件：{r}");
        assert_eq!(r.get("removedFiles").and_then(|v| v.as_u64()), Some(0), "默认不该真删");
        assert!(d.join("孤儿.png").exists(), "默认模式下文件不该被删");

        // 真删
        let r2 = gc_attachments(&db, &root, false);
        assert_eq!(r2.get("removedFiles").and_then(|v| v.as_u64()), Some(1), "没删掉：{r2}");
        assert!(!d.join("孤儿.png").exists(), "文件应当已删");
    }

    #[test]
    fn 导出成markdown表格() {
        let list = vec![json!({
            "filename": "图.png", "type": "图片", "size": 2048, "caption": "说明文字"
        })];
        let md = render_attachments_md(&list);
        assert!(md.contains("## 附件"), "缺标题：{md}");
        assert!(md.contains("`图.png`"), "缺文件名：{md}");
        assert!(md.contains("2 KB"), "大小不对：{md}");
        assert!(md.contains("说明文字"));
    }

    #[test]
    fn 空列表不渲染() {
        assert_eq!(render_attachments_md(&[]), "");
    }
}
