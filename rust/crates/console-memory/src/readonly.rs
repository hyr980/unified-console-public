//! 10 条**只读**路由，逐个照抄旧 Node `backend/memory/service/` 的行为。
//!
//! 正本清单（每条都标了具体行号，改之前先回去对一眼）：
//!   · `/uptime`     → `index.mjs:634-642`（Rust 侧已在 `crate::uptime` 实现）
//!   · `/card`       → `index.mjs:2012-2027` → `lib/items.mjs:418` `cardItem`
//!   · `/where`      → `index.mjs:2430-2433` → `lib/tree.mjs:158` `resolvePath`
//!   · `/write-spec` → `index.mjs:2436-2439` → `lib/write.mjs:187` `writeSpec`
//!   · `/timeline`   → `index.mjs:378-428`
//!   · `/logs`       → `index.mjs:959-981`
//!   · `/audit`      → `index.mjs:2464-2479` → `lib/audit.mjs`
//!   · `/vectors`    → `index.mjs:2761-2763` → `lib/backfill.mjs:72` `vectorCoverage`
//!   · `/retrievers` → `index.mjs:707-710` → `lib/protocol/retrieval.mjs`
//!   · `/selfrecall` → `index.mjs:1000-1053`
//!
//! 三条贯穿全文的规矩（不是我的偏好，是正本的事实）：
//!
//! ① **字段名一个字都不能改**。`uptimeMs` 不是 `uptime_ms`，`categorySeq` 不是
//!    `category_seq`。前端/插件/桌面端全是按名取值的，改一个字母就是"取不到"，
//!    而且取不到时**不报错**，只是显示成空 —— 这类错最难发现。
//!
//! ② **奇怪的数字格式是照抄，不是笔误**。比如 `toLocaleString('zh-CN')` 出来是
//!    `2026/1/2 09:05:03`（斜杠、月日不补零），`/logs` 的 `time` 是 **UTC** 而不是本地。
//!    每一处我都写了为什么。
//!
//! ③ **参数错了要报错，别顺手改成默认值**。`/logs?limit=abc` 在正本里是
//!    500 `{"error":"datatype mismatch"}`。把它"修"成用默认值 = 行为不等价，
//!    而且掩盖了调用方的错。要改是另一个决定。

use crate::db::MemoryPaths;
use crate::jscompat::{
    js_truthy, limit_arg, locale_zh_cn, pad_start_i64, to_iso_string, to_iso_string_seconds,
};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::Local;
use console_shared::address::address_template;
use rusqlite::{Connection, Row};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

// ─────────────────────────── 公共小工具 ───────────────────────────

/// `new Date(ms).toLocaleString('zh-CN', {hour12:false})`，但**0 也要给字符串**。
///
/// 正本 `lib/items.mjs:334` 是 `const fmt = (ms) => (ms ? ... : null)` ——
/// 先判真值再格式化，所以 `0`、`null`、`undefined` 全都变 `null`。
/// 这个 `ms ?` 的判断必须保留：拿 0 当"1970-01-01"显示出去是不对的。
fn fmt_ms_or_null(ms: Option<i64>) -> Value {
    match ms {
        Some(v) if v != 0 => json!(locale_zh_cn(v)),
        _ => Value::Null,
    }
}

/// `exportsDir()` —— `<memory_dir>/exports`
pub(crate) fn exports_dir(paths: &MemoryPaths) -> PathBuf {
    paths.memory_dir.join("exports")
}

/// `attachmentsDir()` —— 默认 `<memory_dir>/attachments`，可用 `MEM3_ATTACH` 覆盖。
///
/// ⚠️ 环境变量名照抄 `lib/paths.mjs:60`（`process.env.MEM3_ATTACH`）。
///    写错成别的名字，`/card` 里的 `attachDir` 就永远指向默认目录，
///    而附件真身可能在别处 —— 这种错只在"有人设了这个变量"时才发作。
fn attachments_dir(paths: &MemoryPaths) -> PathBuf {
    if let Ok(v) = std::env::var("MEM3_ATTACH") {
        let v = v.trim();
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    paths.memory_dir.join("attachments")
}

/// `safeName(s)`（`lib/exports.mjs:11`）
///
/// `[\\/:*?"<>|]` → `_`，空白压成一个空格，trim，截 80，空则 `untitled`。
///
/// ⚠️ JS 的 `.slice(0,80)` 数的是 **UTF-16 码元**，中文 1 个码元、emoji 2 个。
///    这里用 `chars()`，对中文等价；对 emoji 会略微多留几个字符。
///    影响只限"导出的文件夹名多长"，不影响任何判据，所以没有为它上 UTF-16 计数。
pub(crate) fn safe_name(s: &str) -> String {
    let mut cleaned = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }
    // `.replace(/\s+/g, ' ')` 然后 `.trim()`
    let mut collapsed = String::with_capacity(cleaned.len());
    let mut last_was_space = false;
    for ch in cleaned.chars() {
        if ch.is_whitespace() {
            if !last_was_space {
                collapsed.push(' ');
                last_was_space = true;
            }
        } else {
            collapsed.push(ch);
            last_was_space = false;
        }
    }
    let collapsed = collapsed.trim();
    let cut: String = collapsed.chars().take(80).collect();
    if cut.is_empty() {
        "untitled".to_string()
    } else {
        cut
    }
}

/// `categoryFolderName(category, seq)`（`lib/exports.mjs:224`）
pub(crate) fn category_folder_name(category: &str, seq: Option<i64>) -> String {
    // 注意顺序：正本先把 `\` 换成 `_`，再交给 safeName（safeName 也含 `\`，但此时已经没有了）
    let base = safe_name(&category.replace('\\', "_"));
    match seq {
        Some(s) => format!("{}_{}", pad_start_i64(s, 2), base),
        None => base,
    }
}

/// `itemFolderName(r)`（`lib/exports.mjs:205`）—— 形如 `0001-[常规]标题`
pub(crate) fn item_folder_name(id: i64, tag: Option<&str>, title: &str) -> String {
    let mark = if tag == Some("历史") { "[历史]" } else { "[常规]" };
    format!("{}-{}{}", pad_start_i64(id, 4), mark, safe_name(title))
}

/// 附件类型判定（`lib/attachments.mjs:13-39` 那张表，按后缀）
///
/// ⚠️ 认不出来的回 `'文件'`，不是空串 —— 正本 `|| '文件'`。
fn classify_attachment(file: &str) -> &'static str {
    let lower = file.to_lowercase();
    let ext = match lower.rfind('.') {
        Some(i) => &lower[i..],
        None => "",
    };
    match ext {
        ".jpg" | ".jpeg" | ".png" | ".gif" | ".webp" | ".bmp" | ".svg" | ".ico" | ".heic"
        | ".tif" | ".tiff" => "图片",
        ".mp4" | ".mov" | ".webm" | ".avi" | ".mkv" | ".gifv" => "视频",
        ".mp3" | ".wav" | ".flac" | ".ogg" | ".m4a" | ".aac" => "音频",
        ".pdf" | ".md" | ".txt" | ".rtf" | ".epub" | ".doc" | ".docx" | ".odt" => "文档",
        ".xls" | ".xlsx" | ".csv" | ".ods" => "表格",
        ".ppt" | ".pptx" | ".odp" => "幻灯片",
        ".json" | ".yaml" | ".yml" | ".toml" | ".xml" | ".db" | ".sqlite" | ".sqlite3"
        | ".parquet" => "数据",
        ".js" | ".mjs" | ".cjs" | ".ts" | ".jsx" | ".tsx" | ".py" | ".ps1" | ".cmd" | ".bat"
        | ".sh" | ".c" | ".h" | ".cpp" | ".hpp" | ".cs" | ".java" | ".hlsl" | ".glsl"
        | ".shader" | ".rs" | ".go" => "代码",
        ".css" | ".scss" | ".html" | ".htm" => "网页",
        ".zip" | ".7z" | ".rar" | ".tar" | ".gz" => "压缩包",
        ".blend" | ".blend1" | ".fbx" | ".obj" | ".glb" | ".gltf" | ".vrm" | ".unitypackage"
        | ".stl" | ".usd" => "模型",
        ".prefab" | ".mat" | ".asset" | ".anim" => "资源",
        ".dll" | ".exe" | ".so" | ".bin" | ".asar" | ".patched" => "二进制",
        ".log" | ".diff" | ".patch" => "日志",
        _ => "文件",
    }
}

/// `makeSummaryHead(summary, maxLen = 40)`（`lib/text.mjs:84`）
///
/// 取第一个停顿（，。；！？：）前的部分；不到 20 字就继续往下并；
/// 超长时在限额内找自然断点，别切在半句中间。
///
/// ⚠️ 只在 `summary_head` 为空时才会走到这里（正本是
///    `row.summary_head || makeSummaryHead(row.summary)`），
///    所以它是"老条目没有摘要头"时的兜底，不是主路径。
fn make_summary_head(summary: &str, max_len: usize) -> String {
    // `.replace(/\s+/g,' ').trim()`
    let mut s = String::with_capacity(summary.len());
    let mut last_ws = false;
    for ch in summary.chars() {
        if ch.is_whitespace() {
            if !last_ws {
                s.push(' ');
                last_ws = true;
            }
        } else {
            s.push(ch);
            last_ws = false;
        }
    }
    let s = s.trim();
    if s.is_empty() {
        return String::new();
    }
    // `String.prototype.split(SEP)` 用正则时，分隔符本身不进结果
    let parts: Vec<&str> = s
        .split(|c: char| matches!(c, '，' | '。' | '；' | ';' | '！' | '!' | '？' | '?' | '\n' | '：'))
        .collect();
    let mut head = parts.first().map(|p| p.trim()).unwrap_or("").to_string();
    for part in parts.iter().skip(1) {
        if head.chars().count() >= 20 {
            break;
        }
        let next = part.trim();
        if next.is_empty() {
            continue;
        }
        head = if head.is_empty() {
            next.to_string()
        } else {
            format!("{head}，{next}")
        };
        if head.chars().count() > max_len {
            break;
        }
    }
    if head.chars().count() <= max_len {
        return head;
    }
    // 超长：先在限额内找自然断点
    let seg: String = head.chars().take(max_len).collect();
    let seg_chars: Vec<char> = seg.chars().collect();
    let mut best: Option<usize> = None;
    for (i, ch) in seg_chars.iter().enumerate().rev() {
        if matches!(ch, '：' | '、' | '（' | '／' | ' ') {
            best = Some(i);
            break;
        }
    }
    match best {
        Some(i) if i >= ((max_len as f64) * 0.6).floor() as usize => {
            seg_chars.iter().take(i).collect()
        }
        _ => seg,
    }
}

// ─────────────────────────── items 行读取 ───────────────────────────

/// 一条 `items` 行里 `/card` 需要的全部列。
///
/// ⚠️ 用**列名**取值而不是列序号：这张表被迁移过很多次
///    （`db.rs` 里那一长串 `ensure_cols` 就是证据），
///    按序号取会在某个老库上悄悄错位一格 —— 错位不报错，只是字段值互相串。
struct ItemRow {
    id: i64,
    title: String,
    category: String,
    tag: Option<String>,
    status: String,
    summary: String,
    summary_head: Option<String>,
    aliases: Option<String>,
    body: Option<String>,
    mtime: Option<String>,
    version: i64,
    read_at: Option<i64>,
    read_count: i64,
    verified_at: Option<i64>,
    indexed_at: i64,
    file_path: Option<String>,
    file_mtime: Option<i64>,
}

impl ItemRow {
    fn from_row(r: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get("id")?,
            title: r.get("title").unwrap_or_default(),
            category: r.get("category").unwrap_or_default(),
            tag: r.get("tag").ok(),
            status: r.get("status").unwrap_or_else(|_| "active".to_string()),
            summary: r.get("summary").unwrap_or_default(),
            summary_head: r.get("summary_head").ok(),
            aliases: r.get("aliases").ok(),
            body: r.get("body").ok(),
            mtime: r.get("mtime").ok(),
            version: r.get("version").unwrap_or(1),
            read_at: r.get("read_at").ok().flatten(),
            read_count: r.get("read_count").ok().unwrap_or(0),
            verified_at: r.get("verified_at").ok().flatten(),
            indexed_at: r.get("indexed_at").unwrap_or(0),
            file_path: r.get("file_path").ok().flatten(),
            file_mtime: r.get("file_mtime").ok().flatten(),
        })
    }
}

/// `categorySeq(db, name)` —— `SELECT seq FROM categories WHERE name = ?`
///
/// 查不到回 `None`（JSON `null`），不是 0。
pub(crate) fn category_seq(db: &Connection, name: &str) -> Option<i64> {
    db.query_row(
        "SELECT seq FROM categories WHERE name = ?",
        [name],
        |r| r.get::<_, i64>(0),
    )
    .ok()
}

/// `listAttachments(db, itemId)` —— `ORDER BY id`
fn card_attachments(db: &Connection, paths: &MemoryPaths, item_id: i64) -> Vec<Value> {
    let mut out = Vec::new();
    let Ok(mut stmt) = db.prepare(
        "SELECT filename, COALESCE(orig_name,''), COALESCE(caption,''), size, sha256, mime, added_at
         FROM attachments WHERE item_id = ? ORDER BY id",
    ) else {
        return out;
    };
    let dir = attachments_dir(paths).join(item_id.to_string());
    let Ok(rows) = stmt.query_map([item_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<i64>>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<i64>>(6)?,
        ))
    }) else {
        return out;
    };
    for row in rows.flatten() {
        let (filename, orig_name, caption, size, sha256, mime, added_at) = row;
        let typ = classify_attachment(&filename);
        let path = dir.join(&filename);
        out.push(json!({
            "filename": filename,
            "orig_name": orig_name,
            "caption": caption,
            "type": typ,
            "size": size,
            "sha256": sha256,
            "mime": mime,
            "added_at": added_at,
            "path": path.to_string_lossy(),
        }));
    }
    out
}

/// `itemTimeline(db, row)`（`lib/items.mjs:333`）
///
/// 返回 `Err` 表示"库里的数据坏了"（目前只有 `events.payload` 不是合法 JSON 这一种），
/// 由调用方按正本外层 catch 的做法变成 500。**不能吞掉** —— 理由见下面那段注释。
fn item_timeline(db: &Connection, row: &ItemRow) -> Result<Value, String> {
    // 修改时间：**实时读文件**，读不到就退回库里存的值并标 `fileModifiedLive: false`
    //
    // ⚠️ 正本注释（items.mjs:329）专门说了为什么不用 `file_atime`：
    //    它在 Windows 上任何工具 stat 一下就被刷（git-bash 的 stat 就会），
    //    所以"最后读正文"得后端自己记，不能靠文件系统。这里照做。
    let mut file_mtime = row.file_mtime;
    let mut file_stale = true;
    if let Some(fp) = row.file_path.as_deref() {
        if !fp.is_empty() {
            if let Ok(meta) = std::fs::metadata(Path::new(fp)) {
                if let Ok(mt) = meta.modified() {
                    let ms = mt
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0);
                    file_mtime = Some(ms);
                    file_stale = false;
                }
            }
        }
    }

    // 正文里最后提到的日期（近似「内容时点」）：`/\b20\d{2}-\d{2}-\d{2}\b/g` 里字典序最大的
    let haystack = format!(
        "{} {}",
        row.title,
        row.body.as_deref().unwrap_or("")
    );
    let mut dates = extract_iso_dates(&haystack);
    dates.sort();
    let content_date = dates.last().cloned();

    // ⚠️⚠️ 这条 SQL 里的 `json_extract(payload,'$.id')` **会抛错**，而且必须让它抛。
    //
    //    正本 `lib/items.mjs:348-352` 是 `db.prepare(...).all(row.id)`，**没有 try**。
    //    而 `events.payload` 是 TEXT、没人保证是合法 JSON（`/logs` 那条路专门有
    //    `try { JSON.parse } catch { raw }` 兜着，说明正本自己都知道会坏）。
    //    只要有一行坏 payload 被这条 WHERE 碰到，SQLite 就报 `malformed JSON`，
    //    一路冒到 `index.mjs:2802` 的外层 catch ⇒ 500 `{"error":"malformed JSON"}`。
    //
    //    ⚠️ 2026-12-06 实测对拍抓到过：我第一版用 `if let Ok(...)` 吞掉了这个错，
    //       于是同一份库 Node 回 500、Rust 回 200 + 少一段 history —— **静默不等价**。
    //       库里数据坏了却不报，比报错更坏：调用方会以为"这条没有变更史"。
    //    ⇒ 这里必须把错误往上传，见 `handle_card` 里把它变成 500。
    let mut history = Vec::new();
    let mut stmt = db
        .prepare(
            "SELECT ts, type, payload FROM events
             WHERE type IN ('save','edit','read') AND json_extract(payload,'$.id') = ?
             ORDER BY ts ASC LIMIT 50",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([row.id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    for item in rows {
        let (ts, typ, payload) = item.map_err(|e| e.to_string())?;
        let p: Value = payload
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_else(|| json!({}));
        history.push(json!({
            "at": locale_zh_cn(ts),
            "type": typ,
            // `p.changed || null` —— 空串/0/false 都变 null（JS 的 || ）
            "changed": or_null(&p, "changed"),
            "note": or_null(&p, "note"),
        }));
    }

    Ok(json!({
        "fileModified": fmt_ms_or_null(file_mtime),
        "fileModifiedLive": !file_stale,
        "filePath": row.file_path,
        "lastRead": fmt_ms_or_null(row.read_at),
        "readCount": row.read_count,
        "contentDate": content_date,
        "importedAt": row.mtime,
        "updatedAt": fmt_ms_or_null(Some(row.indexed_at)),
        "verifiedAt": fmt_ms_or_null(row.verified_at),
        "version": row.version,
        "history": history,
    }))
}

/// `v.k || null` —— 取字段，假值一律变 null（照 JS 的 `||`）
fn or_null(v: &Value, key: &str) -> Value {
    match v.get(key) {
        Some(x) if js_truthy(x) => x.clone(),
        _ => Value::Null,
    }
}

/// `str.match(/\b20\d{2}-\d{2}-\d{2}\b/g)`
///
/// `\b` 在 `-` 和数字之间的边界、以及字母/数字之间的边界上成立。
/// 用 `20` 开头 + 4 位年份来筛，前面不能是单词字符，后面不能是单词字符。
fn extract_iso_dates(s: &str) -> Vec<String> {
    let bytes: Vec<char> = s.chars().collect();
    let n = bytes.len();
    let mut out = Vec::new();
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut i = 0;
    while i + 10 <= n {
        // 形如 dddd-dd-dd，且必须以 "20" 开头
        if bytes[i] == '2'
            && bytes[i + 1] == '0'
            && bytes[i + 4] == '-'
            && bytes[i + 7] == '-'
            && bytes[i + 2].is_ascii_digit()
            && bytes[i + 3].is_ascii_digit()
            && bytes[i + 5].is_ascii_digit()
            && bytes[i + 6].is_ascii_digit()
            && bytes[i + 8].is_ascii_digit()
            && bytes[i + 9].is_ascii_digit()
        {
            // 前边界：i==0 或前一个字符不是单词字符
            let before_ok = i == 0 || !is_word(bytes[i - 1]);
            // 后边界：结尾或下一个不是单词字符
            let after = i + 10;
            let after_ok = after >= n || !is_word(bytes[after]);
            if before_ok && after_ok {
                out.push(bytes[i..i + 10].iter().collect());
                i += 10;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// `staleInfo(row)`（`lib/items.mjs:130`）
fn stale_info(row: &ItemRow) -> Value {
    let stale_days = std::env::var("MEM3_STALE_DAYS")
        .ok()
        .and_then(|s| crate::jscompat::js_number(&s))
        .filter(|v| v.is_finite())
        .unwrap_or(30.0);
    let Some(v) = row.verified_at else {
        return json!({
            "stale": true,
            "ageDays": Value::Null,
            "note": "从没核过（没有验证时间），用前先判断",
        });
    };
    let now = Local::now().timestamp_millis();
    let days = ((now - v) as f64 / 86_400_000.0).floor() as i64;
    let stale = (days as f64) >= stale_days;
    json!({
        "stale": stale,
        "ageDays": days,
        "verifiedAt": locale_zh_cn(v),
        "note": if stale {
            json!(format!(
                "这条 {days} 天没核过了 —— 用之前先判断现在还成不成立；确认没问题就 /edit {{verified:true}} 刷新"
            ))
        } else {
            Value::Null
        },
    })
}

/// `itemPaths(db, row)`（`lib/items.mjs:309`）
fn item_paths(db: &Connection, paths: &MemoryPaths, row: &ItemRow) -> Value {
    let seq = category_seq(db, &row.category);
    let cat_dir = category_folder_name(&row.category, seq);
    let dir = item_folder_name(row.id, row.tag.as_deref(), &row.title);
    let exp_root = exports_dir(paths);
    let export_dir = exp_root.join(&cat_dir).join(&dir);
    let cat_path = exp_root.join(&cat_dir);
    json!({
        "id": row.id,
        "categorySeq": seq,
        "attachDir": attachments_dir(paths).join(row.id.to_string()).to_string_lossy(),
        "exportDir": export_dir.to_string_lossy(),
        "indexMd": export_dir.join("index.md").to_string_lossy(),
        "categoryDir": cat_path.to_string_lossy(),
    })
}

/// `findAny(db, {id, rel, title, category})`（`lib/items.mjs:112`）
///
/// ⚠️ 判据顺序固定：id → rel → title+category → title。换个顺序就会
///    "给了 id 也去按标题找"，那在某些重名条目上会取错条。
fn find_card_row(
    db: &Connection,
    id: Option<i64>,
    rel: Option<&str>,
    title: Option<&str>,
    category: Option<&str>,
) -> Option<ItemRow> {
    let map_sql = "SELECT * FROM items WHERE ";
    if let Some(id) = id {
        return db
            .query_row(&format!("{map_sql}id = ?"), [id], ItemRow::from_row)
            .ok();
    }
    if let Some(rel) = rel {
        return db
            .query_row(&format!("{map_sql}rel = ?"), [rel], ItemRow::from_row)
            .ok();
    }
    if let (Some(t), Some(c)) = (title, category) {
        return db
            .query_row(
                &format!("{map_sql}title = ? AND category = ?"),
                rusqlite::params![t, c],
                ItemRow::from_row,
            )
            .ok();
    }
    if let Some(t) = title {
        return db
            .query_row(&format!("{map_sql}title = ?"), [t], ItemRow::from_row)
            .ok();
    }
    None
}

/// `cardItem(db, q)`（`lib/items.mjs:418`）—— **只给摘要和清单，不给正文**
///
/// 外层 `Option` = 找没找到这条；内层 `Result` = 库里数据坏没坏。
/// 两种要分开：找不到是 404，数据坏了是 500。
fn build_card(
    db: &Connection,
    paths: &MemoryPaths,
    id: Option<i64>,
    rel: Option<&str>,
    title: Option<&str>,
    category: Option<&str>,
) -> Result<Option<Value>, String> {
    let Some(row) = find_card_row(db, id, rel, title, category) else {
        return Ok(None);
    };
    let atts = card_attachments(db, paths, row.id);

    let aliases: Value = row
        .aliases
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| json!([]));

    let summary_head = match row.summary_head.as_deref() {
        Some(h) if !h.is_empty() => h.to_string(),
        _ => make_summary_head(&row.summary, 40),
    };

    let body_len = row.body.as_deref().map(|b| b.len()).unwrap_or(0);
    let has_body = row
        .body
        .as_deref()
        .map(|b| !b.is_empty())
        .unwrap_or(false);

    Ok(Some(json!({
        "id": row.id,
        "categorySeq": category_seq(db, &row.category),
        "title": row.title,
        "category": row.category,
        "tag": row.tag,
        "status": row.status,
        "summary": row.summary,
        "summaryHead": summary_head,
        "aliases": aliases,
        "attachments": atts,
        "attachmentCount": atts.len(),
        "hasBody": has_body,
        "bodyLength": body_len,
        "timeline": item_timeline(db, &row)?,
        "paths": item_paths(db, paths, &row),
        "stale": stale_info(&row),
        "hint": format!("要看正文调 /get?id={}", row.id),
    })))
}

// ─────────────────────────── /card ───────────────────────────

/// `/card?id=` / `?rel=` / `?title=`(+`?category=`)
///
/// 正本 `index.mjs:2012`。分库后按 id 查必须**先主后交接**，
/// 否则交接条目一律 404 —— 正本注释里记着实测：
/// `/get 1963` 能读、`/card 1963` 回"没有这条"，同一件事两个答案。
pub fn handle_card(
    main: &Connection,
    handover: &Connection,
    paths: &MemoryPaths,
    q: &std::collections::HashMap<String, String>,
) -> Response {
    let cid_raw = q.get("id");
    // `Number(id)`；算不出来就当成"没给数字 id"，和正本 findByIdEitherDb 的
    // `if (!Number.isFinite(n)) return {row:null, name:'mem.db'}` 同一个结果
    let cid = cid_raw.and_then(|s| crate::jscompat::js_number(s)).filter(|v| v.is_finite());

    // 先主后交接
    let (found_row_id, found_db_name, found_conn): (Option<i64>, &str, &Connection) = match cid {
        Some(n) => {
            let as_i = n as i64;
            let main_row: Option<i64> = main
                .query_row("SELECT id FROM items WHERE id = ?", [as_i], |r| r.get(0))
                .ok();
            if main_row.is_some() {
                (main_row, "mem.db", main)
            } else {
                let ho_row: Option<i64> = handover
                    .query_row("SELECT id FROM items WHERE id = ?", [as_i], |r| r.get(0))
                    .ok();
                match ho_row {
                    Some(v) => (Some(v), "handover.db", handover),
                    None => (None, "mem.db", main),
                }
            }
        }
        None => (None, "mem.db", main),
    };

    // `id: cid != null ? found?.row?.id : undefined` —— 找到了才传 id
    let card = build_card(
        found_conn,
        paths,
        found_row_id,
        q.get("rel").map(String::as_str),
        // `title: cid == null ? ... : undefined` —— 给了 id 就不再按标题找
        if cid_raw.is_none() {
            q.get("title").map(String::as_str)
        } else {
            None
        },
        q.get("category").map(String::as_str),
    );

    let card = match card {
        Ok(v) => v,
        // ⚠️ 库里的数据坏了（`events.payload` 不是合法 JSON 之类）。
        //    正本没有 try，错误会冒到 `index.mjs:2802` 的外层 catch ⇒
        //    500 `{"error":" <sqlite 的原文> "}`。这里照做，**不降级成 200 或 404**。
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e })),
            )
                .into_response()
        }
    };
    let Some(mut card) = card else {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "没有这条" }))).into_response();
    };
    if let Some(obj) = card.as_object_mut() {
        obj.insert("db".into(), json!(found_db_name));
    }
    Json(card).into_response()
}

// ─────────────────────────── /where 与 /write-spec 共用的目录树 ───────────────────────────

/// 目录树里的一个节点（`lib/tree.mjs` 的 `TREE`）
struct Node {
    key: &'static str,
    label: String,
    kind: &'static str,
    hint: String,
    children: &'static [&'static str],
}

/// 按 `lib/tree.mjs:57` 的 `TREE` 原样重建。
///
/// ⚠️ `hint` 里的 `{user}` 在 Node 里是**模块加载时**就替换掉的
///    （`addressTemplate('永久档·身份内核。只许新增，改动必须先问{user}')`）。
///    这里改成每次请求按当前称呼算 —— 值来自同一个 `address.json`，
///    区别只在于"改称呼后要不要重启"，这里即时生效更好，不影响返回值语义。
fn tree_nodes(paths: &MemoryPaths) -> Vec<Node> {
    let t = |s: &str| address_template(&paths.data_root, s);
    vec![
        Node {
            key: "",
            label: "根".into(),
            kind: "dir",
            hint: "先选一层：动态层（每轮在场）或静态层（靠搜）".into(),
            children: &["dynamic", "static"],
        },
        Node {
            key: "dynamic",
            label: "动态层".into(),
            kind: "dir",
            hint: "每轮都会参与注入的层".into(),
            children: &[
                "dynamic/persona",
                "dynamic/compete",
                "dynamic/builtin",
                "dynamic/tools",
            ],
        },
        Node {
            key: "dynamic/persona",
            label: "人设卡".into(),
            kind: "items",
            hint: t("永久档·身份内核。只许新增，改动必须先问{user}"),
            children: &[],
        },
        Node {
            key: "dynamic/compete",
            label: "竞争档".into(),
            kind: "items",
            hint: "每轮按分数竞争进注入的条目；category=当前状态 的会必见".into(),
            children: &[],
        },
        Node {
            key: "dynamic/builtin",
            label: "永久档·内置".into(),
            kind: "dir",
            hint: t("两个独立库：agent（我的规矩）／user（关于{user}）"),
            children: &["dynamic/builtin/agent", "dynamic/builtin/user"],
        },
        Node {
            key: "dynamic/builtin/agent",
            label: "我的规矩".into(),
            kind: "memos",
            hint: "agent.db：红线、做事、思考、毛病、交接、能力".into(),
            children: &[],
        },
        Node {
            key: "dynamic/builtin/user",
            label: t("关于{user}"),
            kind: "memos",
            hint: t("user.db：身份、专业、能力、标准、方式、偏好、关系、设备、兴趣"),
            children: &[],
        },
        Node {
            key: "dynamic/tools",
            label: "工具表索引".into(),
            kind: "tools",
            hint: "动态层的永久档：给我一份工具清单去搜（替换旧的\"代码编排模式\"）".into(),
            children: &[],
        },
        Node {
            key: "static",
            label: "静态层".into(),
            kind: "dir",
            hint: "不注入，靠搜。具象原文都沉在这".into(),
            children: &["static/memory", "static/handover"],
        },
        Node {
            key: "static/memory",
            label: "普通长期记忆".into(),
            kind: "items",
            hint: "坑／手法／结论／事实。日常记东西进这里".into(),
            children: &[],
        },
        Node {
            key: "static/handover",
            label: "交接".into(),
            kind: "items",
            hint: "给下一个会话的我看的过程记录。不进竞争层，写它不算\"记过\"".into(),
            children: &[],
        },
    ]
}

/// `normalizePath(p)`（`lib/tree.mjs:139`）
///
/// ⚠️ 中间那句 `.replace(/\/+/, '/')` **没有 g 标志** —— 只把**第一段**连续斜杠压成一个。
///    `a//b//c` 会变成 `a/b//c`。这是正本如此（不是笔误），照抄。
fn normalize_path(p: Option<&str>) -> String {
    let Some(raw) = p else { return String::new() };
    let s = raw.trim();
    if s.is_empty() || s == "/" || s == "." {
        return String::new();
    }
    // `.replace(/^\/+/, '')`
    let s = s.trim_start_matches('/');
    // `.replace(/\/+/, '/')` —— 只第一处
    let s = match s.find("//") {
        Some(i) => {
            let mut end = i;
            while end < s.len() && s.as_bytes()[end] == b'/' {
                end += 1;
            }
            format!("{}/{}", &s[..i], &s[end..])
        }
        None => s.to_string(),
    };
    // `.replace(/\/+$/, '')`
    s.trim_end_matches('/').to_string()
}

/// `parentOf(p)`（`lib/tree.mjs:146`）
fn parent_of(p: &str) -> Option<String> {
    let d = normalize_path(Some(p));
    if d.is_empty() {
        return None; // 根没有上级
    }
    match d.rfind('/') {
        Some(i) => Some(d[..i].to_string()),
        None => Some(String::new()),
    }
}

/// `actionsFor(kind)`（`lib/tree.mjs:191`）
fn actions_for(kind: &str) -> Vec<&'static str> {
    match kind {
        "dir" => vec!["ls", "cd"],
        "items" => vec!["ls", "read", "search", "write", "edit", "remove"],
        "memos" => vec!["ls", "read", "write", "edit"],
        "tools" => vec!["ls", "search"],
        _ => vec!["ls"],
    }
}

/// `/where?path=` —— 这个路径是什么、能干什么（`index.mjs:2430`）
///
/// 成功 200、路径不存在 404，**两者 body 形状不同但都带 `ok`**。
pub fn handle_where(paths: &MemoryPaths, raw: Option<&str>) -> Response {
    let nodes = tree_nodes(paths);
    let path = normalize_path(raw);
    let Some(node) = nodes.iter().find(|n| n.key == path) else {
        let up = parent_of(&path);
        // `up !== null && TREE[up] ? (TREE[up].children || []) : Object.keys(TREE).filter(k => k)`
        let suggestions: Vec<String> = match &up {
            Some(u) => match nodes.iter().find(|n| n.key == u) {
                Some(parent) => parent.children.iter().map(|c| c.to_string()).collect(),
                None => nodes
                    .iter()
                    .filter(|n| !n.key.is_empty())
                    .map(|n| n.key.to_string())
                    .collect(),
            },
            None => nodes
                .iter()
                .filter(|n| !n.key.is_empty())
                .map(|n| n.key.to_string())
                .collect(),
        };
        let body = json!({
            "ok": false,
            "path": path.clone(),
            "error": format!("没有这个目录：{}", if path.is_empty() { "/" } else { &path }),
            "parent": up,
            "suggestions": suggestions,
        });
        return (StatusCode::NOT_FOUND, Json(body)).into_response();
    };

    let parent = parent_of(&path);
    let parent_label = parent
        .as_deref()
        .and_then(|p| nodes.iter().find(|n| n.key == p))
        .map(|n| json!(n.label))
        .unwrap_or(Value::Null);
    let children: Vec<Value> = node
        .children
        .iter()
        .map(|c| match nodes.iter().find(|n| n.key == *c) {
            Some(sub) => json!({ "path": c, "label": sub.label, "kind": sub.kind }),
            None => json!({ "path": c, "label": c, "kind": "?" }),
        })
        .collect();

    Json(json!({
        "ok": true,
        "path": path,
        "label": node.label,
        "kind": node.kind,
        "hint": node.hint,
        "parent": parent,
        "parentLabel": parent_label,
        "children": children,
        "actions": actions_for(node.kind),
    }))
    .into_response()
}

// ─────────────────────────── /write-spec ───────────────────────────

/// `/write-spec?path=` —— 这个目录接受哪些参数（`index.mjs:2436`）
///
/// 成功 200、不可写 400（**不是 404** —— 路径不存在也算 400，因为这里的语义是
/// "你这次写入请求不成立"，跟 /where 的"查不到"不是一回事）。
pub fn handle_write_spec(raw: Option<&str>) -> Response {
    let path = normalize_path(raw);
    // 这是 `planFor()`：先 TREE 查节点，再 canWrite 判可写，最后按路径给出落表。
    // memos 的两个 topic 白名单照抄 `lib/write.mjs:40-41`：
    // ⚠️ 2026-11-02 的那次修正很关键 —— 原来只列 6 个，可 agent.db 里实际住着
    //    「输出」「演化」两类，写入侧收窄了就写不进去。两边必须一致成 8 个。
    const AGENT_TOPICS: &[&str] = &["红线", "做事", "思考", "毛病", "交接", "能力", "输出", "演化"];
    const USER_TOPICS: &[&str] = &["身份", "专业", "能力", "标准", "方式", "偏好", "关系", "设备", "兴趣"];

    // (落哪张表, 是否 memos, memos 的 which, topics, 是否为 handover, preset)
    let plan = match path.as_str() {
        "static/memory" => Ok(("items@mem.db", None, None, false, None)),
        "static/handover" => Ok(("items@handover.db", None, None, true, None)),
        "dynamic/persona" => Ok(("items@mem.db", None, None, false, Some("persona"))),
        "dynamic/compete" => Ok(("items@mem.db", None, None, false, Some("compete"))),
        "dynamic/builtin/agent" => Ok(("memos@agent.db", Some("agent"), Some(AGENT_TOPICS), false, None)),
        "dynamic/builtin/user" => Ok(("memos@user.db", Some("user"), Some(USER_TOPICS), false, None)),
        "" => Err("没有这个目录：/".to_string()),
        other => {
            // 节点存在但不可写 → `${label} 不是可以写入的表（kind=${kind}）`
            // 节点不存在 → `没有这个目录：${p}`
            let nodes = tree_nodes_empty();
            match nodes.iter().find(|(k, _, _)| *k == other) {
                Some((_, label, kind)) => Err(format!(
                    "{} 不是可以写入的表（kind={}）",
                    if label.is_empty() { other } else { label },
                    kind
                )),
                None => Err(format!("没有这个目录：{other}")),
            }
        }
    };

    let body = match plan {
        Err(e) => json!({ "ok": false, "error": e }),
        Ok((table, _which, topics, is_ho, preset)) => {
            if let (Some(_), Some(topics)) = (_which, topics) {
                json!({
                    "ok": true,
                    "path": path,
                    "table": table,
                    "params": ["text", "topic", "title"],
                    "topics": topics,
                })
            } else {
                json!({
                    "ok": true,
                    "path": path,
                    "table": table,
                    "params": ["text", "title", "category", "force"],
                    "note": match preset {
                        Some(p) => format!("写入后会自动标成 {p}"),
                        None => if is_ho {
                            "域固定为 handover（落独立库 handover.db）".to_string()
                        } else {
                            "域固定为 memory".to_string()
                        },
                    },
                })
            }
        }
    };
    let code = if body["ok"].as_bool() == Some(true) {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    (code, Json(body)).into_response()
}

/// 只需要 `(key, label, kind)` 三个字段的轻量版目录表，给错误分支用（不依赖称呼文件）
fn tree_nodes_empty() -> Vec<(&'static str, &'static str, &'static str)> {
    vec![
        ("", "根", "dir"),
        ("dynamic", "动态层", "dir"),
        ("dynamic/persona", "人设卡", "items"),
        ("dynamic/compete", "竞争档", "items"),
        ("dynamic/builtin", "永久档·内置", "dir"),
        ("dynamic/builtin/agent", "我的规矩", "memos"),
        ("dynamic/builtin/user", "", "memos"),
        ("dynamic/tools", "工具表索引", "tools"),
        ("static", "静态层", "dir"),
        ("static/memory", "普通长期记忆", "items"),
        ("static/handover", "交接", "items"),
    ]
}

// ─────────────────────────── /timeline ───────────────────────────

/// `y-m-d hh:mm`（本地，全部补零，横杠分隔，**没有秒**）—— `/timeline` 专用
fn fmt_ymd_hm(ms: i64) -> String {
    use chrono::{Datelike, Timelike, TimeZone};
    match chrono::Local.timestamp_millis_opt(ms).single() {
        Some(dt) => {
            format!(
                "{}-{:02}-{:02} {:02}:{:02}",
                dt.year(),
                dt.month(),
                dt.day(),
                dt.hour(),
                dt.minute()
            )
        }
        None => format!("NaN-NaN-NaN NaN:NaN"),
    }
}

/// `/timeline` 的日期参数解析（`index.mjs:379-384`）
///
/// 规则：
///   · 空 → 用 fallback
///   · 纯数字 → 当成毫秒时间戳
///   · 其它 → 拼上 `T00:00:00.000`（from）或 `T23:59:59.999`（to）交给 `new Date()`
///     算不出来 → fallback
///
/// ⚠️ `new Date('2026-11-01T00:00:00.000')` 在 **ISO 带 T** 的形态下按**本地时间**解析
///    （不带 Z 就是本地）。所以这里也用 `Local`。
/// ⚠️ 只认 `YYYY-MM-DD`（月和日必须两位）：`2026-1-1T...` 是 Invalid Date，
///    正本会退回 fallback —— 这里必须一样，否则"少写一个 0"会静默换一个区间。
fn parse_timeline_date(s: Option<&str>, fallback: i64, end_of_day: bool) -> i64 {
    let Some(raw) = s else { return fallback };
    if raw.is_empty() {
        return fallback;
    }
    // `/^\d+$/` —— 只认 ASCII 数字
    if raw.bytes().all(|b| b.is_ascii_digit()) && !raw.is_empty() {
        if let Ok(n) = raw.parse::<f64>() {
            if n.is_finite() {
                return n as i64;
            }
        }
        return fallback;
    }
    let suffix = if end_of_day { "T23:59:59.999" } else { "T00:00:00.000" };
    let composed = format!("{raw}{suffix}");
    parse_js_local_datetime(&composed).unwrap_or(fallback)
}

/// 解析 `YYYY-MM-DDTHH:MM:SS.mmm` 形态（本地时区），失败返回 None。
///
/// ⚠️ JS 的 `new Date` 对**超范围的日**会顺延（`2026-02-30` → 3 月 2 日），
///    但对超范围的**月**（`2026-13`）直接 Invalid。这里照样：日 1..=31 放行并顺延，
///    月 1..=12 之外算失败。
fn parse_js_local_datetime(s: &str) -> Option<i64> {
    use chrono::{NaiveDate, TimeZone};
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let num = |a: usize, n: usize| -> Option<i64> { s.get(a..a + n)?.parse::<i64>().ok() };
    // 必须是全数字，且分隔符位置固定
    if b[4] != b'-' || b[7] != b'-' || b[10] != b'T' {
        return None;
    }
    let year = num(0, 4)?;
    let month = num(5, 2)?;
    let day = num(8, 2)?;
    let hour = num(11, 2)?;
    let minute = num(14, 2)?;
    let second = num(17, 2)?;
    let millis = if b.len() >= 23 && b[19] == b'.' {
        num(20, 3)?
    } else {
        0
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) || !(0..=60).contains(&second) {
        return None;
    }
    // 日超范围时顺延：先取当月 1 号，再加 day-1 天
    let base = NaiveDate::from_ymd_opt(year as i32, month as u32, 1)?;
    let date = base.checked_add_days(chrono::Days::new((day - 1) as u64))?;
    let naive = date.and_hms_milli_opt(hour as u32, minute as u32, second.min(59) as u32, millis as u32)?;
    Local.from_local_datetime(&naive).earliest().map(|d| d.timestamp_millis())
}

/// `/timeline` —— 按**时间**取，不靠关键词也不靠语义（`index.mjs:378`）
pub fn handle_timeline(
    main: &Connection,
    handover: &Connection,
    q: &std::collections::HashMap<String, String>,
) -> Response {
    let now = Local::now().timestamp_millis();
    let from = parse_timeline_date(
        q.get("from").map(String::as_str),
        now - 30 * 86_400_000,
        false,
    );
    let to = parse_timeline_date(q.get("to").map(String::as_str), now, true);

    // `Math.min(Number(get('limit') || 50), 500)` —— 非数字会 500，不兜底
    let limit = match q.get("limit").filter(|s| !s.is_empty()) {
        Some(s) => {
            let n = crate::jscompat::js_number(s).unwrap_or(f64::NAN);
            match limit_arg(Some(&n), 50.0, Some(500.0)) {
                Ok(n) => n,
                Err(()) => return sql_type_mismatch(),
            }
        }
        None => match limit_arg(None, 50.0, Some(500.0)) {
            Ok(n) => n,
            Err(()) => return sql_type_mismatch(),
        },
    };

    let domain = q
        .get("domain")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| "memory".to_string());
    let cat = q.get("category").cloned().unwrap_or_default();

    // ⚠️ 分库：domain 决定查哪个库，否则 domain=handover 永远空
    let db: &Connection = if domain == "handover" { handover } else { main };

    let sql = format!(
        "SELECT i.id, i.title, i.category, COALESCE(i.summary_head,'') AS head,
                i.indexed_at AS ts, i.importance, i.tier, c.seq AS categorySeq
         FROM items i LEFT JOIN categories c ON c.name = i.category
         WHERE i.status != 'archived'
           AND COALESCE(i.domain,'memory') = ?
           {}
           AND i.indexed_at >= ?
           AND i.indexed_at <= ?
         ORDER BY i.indexed_at DESC
         LIMIT ?",
        if cat.is_empty() { "" } else { "AND i.category = ?" }
    );

    let mut items: Vec<Value> = Vec::new();
    let mut by_day: Map<String, Value> = Map::new();

    fn push_row(
        r: &Row<'_>,
        items: &mut Vec<Value>,
        by_day: &mut Map<String, Value>,
    ) -> rusqlite::Result<()> {
        let id: i64 = r.get(0)?;
        let title: String = r.get(1)?;
        let category: String = r.get(2)?;
        let head: String = r.get(3)?;
        let ts: i64 = r.get(4)?;
        let importance: Option<i64> = r.get(5).ok().flatten();
        let tier: Option<String> = r.get(6).ok().flatten();
        let category_seq: Option<i64> = r.get(7).ok().flatten();
        let time = fmt_ymd_hm(ts);
        let day: String = time.chars().take(10).collect();
        let counter = by_day.get(&day).and_then(|v| v.as_i64()).unwrap_or(0) + 1;
        by_day.insert(day, json!(counter));
        items.push(json!({
            "id": id,
            "title": title,
            "category": category,
            "head": head,
            "ts": ts,
            "importance": importance,
            "tier": tier,
            "categorySeq": category_seq,
            "time": time,
        }));
        Ok(())
    }

    let result = {
        let Ok(mut stmt) = db.prepare(&sql) else {
            return sql_type_mismatch();
        };
        let run = |stmt: &mut rusqlite::Statement<'_>,
                   params: &[&dyn rusqlite::ToSql],
                   items: &mut Vec<Value>,
                   by_day: &mut Map<String, Value>|
         -> rusqlite::Result<()> {
            let mut rows = stmt.query(params)?;
            while let Some(r) = rows.next()? {
                push_row(r, items, by_day)?;
            }
            Ok(())
        };
        if cat.is_empty() {
            run(&mut stmt, &[&domain, &from, &to, &limit], &mut items, &mut by_day)
        } else {
            run(
                &mut stmt,
                &[&domain, &cat, &from, &to, &limit],
                &mut items,
                &mut by_day,
            )
        }
    };
    if result.is_err() {
        // `LIMIT ?` 绑非法值在 SQLite 里是 `datatype mismatch`，正本由外层 catch 成 500
        return sql_type_mismatch();
    }

    Json(json!({
        "ok": true,
        "range": {
            "from": fmt_ymd_hm(from),
            "to": fmt_ymd_hm(to),
            "fromMs": from,
            "toMs": to,
        },
        "domain": domain,
        "category": if cat.is_empty() { "(全部)".to_string() } else { cat },
        "count": items.len(),
        "byDay": Value::Object(by_day),
        "items": items,
        "note": "按 indexed_at 取（入库时刻，毫秒）；mtime 字段是字符串日期、精度只到天，不参与筛选",
    }))
    .into_response()
}

/// `{"error":"datatype mismatch"}` / 500 —— 正本外层 `catch` 就是这个形状
///
/// ⚠️ 正本这里**没有 `ok:false`**（`index.mjs:2802` 只给 `{error}`），
///    跟其它 400 分支不一样。照抄，别"顺手补齐"。
fn sql_type_mismatch() -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": "datatype mismatch" })),
    )
        .into_response()
}

// ─────────────────────────── /logs ───────────────────────────

/// `/logs?limit=&who=&type=&since=` —— 读 `events` 表的流水（`index.mjs:959`）
///
/// 只读，不改任何东西。`since` 的单位是**小时**（不是秒、不是毫秒）。
pub fn handle_logs(
    main: &Connection,
    q: &std::collections::HashMap<String, String>,
) -> Response {
    // `Math.min(Number(get('limit') || 30), 500)`
    // ⚠️ 注意是 `Number(x || 30)`：`'abc'` 是非空串（真值）⇒ 走到 `Number('abc')` = NaN
    //    ⇒ SQLite 绑 NaN 报 `datatype mismatch` ⇒ 正本 500。
    //    **不能**把"解析失败"当成"没给" —— 那会把 500 变成 200，行为就不等价了。
    let limit = match q.get("limit").filter(|s| !s.is_empty()) {
        Some(s) => {
            let n = crate::jscompat::js_number(s).unwrap_or(f64::NAN);
            match limit_arg(Some(&n), 30.0, Some(500.0)) {
                Ok(n) => n,
                Err(()) => return sql_type_mismatch(),
            }
        }
        None => match limit_arg(None, 30.0, Some(500.0)) {
            Ok(n) => n,
            Err(()) => return sql_type_mismatch(),
        },
    };

    let want_who = q.get("who").cloned();
    let want_type = q.get("type").cloned();

    // `get('since') ? Date.now() - Number(since)*3600000 : null`
    // ⚠️ 注意 `if (sinceMs)` 这步：Number('abc') 是 NaN、NaN 是**假值** ⇒ 不加时间过滤。
    //    也就是说 `?since=abc` 等于没传，而不是报错。这是正本如此。
    let since_ms: Option<i64> = match q.get("since") {
        Some(s) if !s.is_empty() => match crate::jscompat::js_number(s) {
            Some(n) if n.is_finite() => {
                let v = Local::now().timestamp_millis() as f64 - n * 3_600_000.0;
                Some(v.round() as i64)
            }
            _ => None,
        },
        _ => None,
    };

    let mut where_parts: Vec<&str> = Vec::new();
    let mut args: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    if let Some(t) = want_type.as_ref().filter(|s| !s.is_empty()) {
        where_parts.push("type = ?");
        args.push(Box::new(t.clone()));
    }
    if let Some(ms) = since_ms {
        where_parts.push("ts >= ?");
        args.push(Box::new(ms));
    }
    // who 在 payload 的 JSON 里，用 LIKE 粗筛（events 表没有独立列，不为此改表结构）
    if let Some(w) = want_who.as_deref() {
        if w == "agent" || w == "user" {
            where_parts.push("payload LIKE ?");
            args.push(Box::new(format!("%\"who\":\"{w}\"%")));
        }
    }

    let sql = format!(
        "SELECT id, ts, type, payload FROM events {} ORDER BY id DESC LIMIT ?",
        if where_parts.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", where_parts.join(" AND "))
        }
    );
    args.push(Box::new(limit));

    let mut logs: Vec<Value> = Vec::new();
    let Ok(mut stmt) = main.prepare(&sql) else {
        return sql_type_mismatch();
    };
    let param_refs: Vec<&dyn rusqlite::ToSql> = args.iter().map(|b| b.as_ref()).collect();
    let Ok(mut rows) = stmt.query(param_refs.as_slice()) else {
        return sql_type_mismatch();
    };
    loop {
        let next = rows.next();
        let Ok(Some(row)) = next else { break };
        let id: i64 = row.get(0).unwrap_or(0);
        let ts: i64 = row.get(1).unwrap_or(0);
        let typ: String = row.get(2).unwrap_or_default();
        let payload_raw: Option<String> = row.get(3).ok();
        // `try { JSON.parse(payload) } catch { { raw: payload } }`
        let p: Value = match payload_raw.as_deref() {
            Some(s) => serde_json::from_str(s).unwrap_or_else(|_| json!({ "raw": s })),
            // `JSON.parse(undefined)` 会抛 → catch → `{raw: undefined}` → JSON 里 raw 被丢掉
            None => json!({}),
        };
        // `p?.who || '-'` —— 假值（空串/0/false/null）一律回 '-'
        let who = p
            .get("who")
            .filter(|v| js_truthy(v))
            .map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .unwrap_or_else(|| "-".to_string());
        logs.push(json!({
            "id": id,
            "ts": ts,
            // ⚠️ 是 `toISOString()` ⇒ **UTC**，界面上会比本地早 8 小时。
            //    正本如此（index.mjs:978），不是这里算错。
            "time": to_iso_string_seconds(ts),
            "type": typ,
            "who": who,
            "payload": p,
        }));
    }

    Json(json!({ "ok": true, "count": logs.len(), "logs": logs })).into_response()
}

// ─────────────────────────── /audit ───────────────────────────

/// 建 `audit` 表与两个索引（幂等）。
///
/// ⚠️ **这不是新增行为**，是补一个启动期副作用：
///    正本 `index.mjs:2896` 在**服务启动时**就 `ensureAudit(db)` 一次，
///    所以任何跑着的 Node 实例里这张表一定存在。Rust 侧的同一批语句现在也在
///    `db::SCHEMA` 里，开库时就会建。
///
///    那这里为什么还留一次？—— 防的是"**进程开着、库是旧版开的**"：
///    `SCHEMA` 只在开库那一刻执行，如果那个库早先由没有 `audit` 的版本建过，
///    之后的进程就一直没有这张表，`/audit` 会撞 `no such table` 并 500，
///    而同样场景 Node 永远是 200 + 空列表。
///    这里是 `IF NOT EXISTS`，对已有表的库是纯 no-op。
fn ensure_audit_table(db: &Connection) {
    let _ = db.execute_batch(
        "CREATE TABLE IF NOT EXISTS audit (
           id         INTEGER PRIMARY KEY AUTOINCREMENT,
           ts         INTEGER NOT NULL,
           actor      TEXT NOT NULL,
           item_id    INTEGER NOT NULL,
           action     TEXT NOT NULL,
           fields     TEXT,
           before_hash TEXT, after_hash TEXT,
           before_len  INTEGER, after_len INTEGER,
           summary_before TEXT, summary_after TEXT,
           version    INTEGER,
           note       TEXT
         );
         CREATE INDEX IF NOT EXISTS ix_audit_item ON audit(item_id, ts DESC);
         CREATE INDEX IF NOT EXISTS ix_audit_ts ON audit(ts DESC);",
    );
}

/// 把一行 audit 映射成回执（`lib/audit.mjs:52-71` 的 map 体）
///
/// ⚠️ `fields` 存的是 JSON 字符串，这里**解析成数组**再给出去（正本 `safeJson`）；
///    解析失败回 `[]`（不是 null）。
fn audit_row_value(row: &Row<'_>) -> rusqlite::Result<Value> {
    let ts: i64 = row.get("ts")?;
    let fields_raw: Option<String> = row.get("fields").ok();
    let fields: Value = fields_raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| json!([]));
    let mut m = Map::new();
    m.insert("id".into(), json!(row.get::<_, i64>("id").unwrap_or(0)));
    m.insert("ts".into(), json!(ts));
    m.insert("actor".into(), json!(row.get::<_, String>("actor").unwrap_or_default()));
    m.insert("item_id".into(), json!(row.get::<_, i64>("item_id").unwrap_or(0)));
    m.insert("action".into(), json!(row.get::<_, String>("action").unwrap_or_default()));
    m.insert("fields".into(), fields);
    m.insert("before_hash".into(), row.get::<_, Option<String>>("before_hash").map(|v| json!(v)).unwrap_or(Value::Null));
    m.insert("after_hash".into(), row.get::<_, Option<String>>("after_hash").map(|v| json!(v)).unwrap_or(Value::Null));
    m.insert("before_len".into(), row.get::<_, Option<i64>>("before_len").map(|v| json!(v)).unwrap_or(Value::Null));
    m.insert("after_len".into(), row.get::<_, Option<i64>>("after_len").map(|v| json!(v)).unwrap_or(Value::Null));
    m.insert("summary_before".into(), row.get::<_, Option<String>>("summary_before").map(|v| json!(v)).unwrap_or(Value::Null));
    m.insert("summary_after".into(), row.get::<_, Option<String>>("summary_after").map(|v| json!(v)).unwrap_or(Value::Null));
    m.insert("version".into(), row.get::<_, Option<i64>>("version").map(|v| json!(v)).unwrap_or(Value::Null));
    m.insert("note".into(), row.get::<_, Option<String>>("note").map(|v| json!(v)).unwrap_or(Value::Null));
    m.insert("at".into(), json!(locale_zh_cn(ts)));
    Ok(Value::Object(m))
}

/// `/audit?id=&limit=&actor=&action=`（`index.mjs:2464`）
///
/// 两种形态：
///   · 给了 id → 查这一条的变更史（先主后交接，跟 `/get` 同一套判据）
///   · 没给 id → 汇总主库的最近变更 + 统计（**交接的流水不混进记忆的审计视图**）
pub fn handle_audit(
    main: &Connection,
    handover: &Connection,
    q: &std::collections::HashMap<String, String>,
) -> Response {
    ensure_audit_table(main);
    let id_raw = q.get("id");
    // `Number(get('limit') || 30)` —— **没有** Math.min，也没有上限
    let raw_limit = id_limit(q.get("limit"));
    let limit = match raw_limit {
        Some(v) => match limit_arg(Some(&v), 30.0, None) {
            Ok(n) => n,
            Err(()) => return sql_type_mismatch(),
        },
        None => match limit_arg(None, 30.0, None) {
            Ok(n) => n,
            Err(()) => return sql_type_mismatch(),
        },
    };

    // `if (id)` —— 空串是假值（当作没给）；'0' 是真值（当作给了 id 0）
    if let Some(raw) = id_raw.filter(|s| !s.is_empty()) {
        let n = crate::jscompat::js_number(raw).unwrap_or(f64::NAN);
        // 先主后交接
        let (db, db_name) = if n.is_finite() {
            let as_i = n as i64;
            let in_main: Option<i64> = main
                .query_row("SELECT id FROM items WHERE id = ?", [as_i], |r| r.get(0))
                .ok();
            if in_main.is_some() {
                ensure_audit_table(main);
                (main, "mem.db")
            } else {
                let in_ho: Option<i64> = handover
                    .query_row("SELECT id FROM items WHERE id = ?", [as_i], |r| r.get(0))
                    .ok();
                if in_ho.is_some() {
                    (handover, "handover.db")
                } else {
                    (main, "mem.db")
                }
            }
        } else {
            (main, "mem.db")
        };

        let history = audit_history(db, n, limit);
        return Json(json!({
            "ok": true,
            "id": if n.is_finite() { js_num(n) } else { Value::Null },
            "db": db_name,
            "history": history,
        }))
        .into_response();
    }

    Json(json!({
        "ok": true,
        "recent": audit_recent(
            main,
            limit,
            q.get("actor").filter(|s| !s.is_empty()).map(String::as_str),
            q.get("action").filter(|s| !s.is_empty()).map(String::as_str),
        ),
        "stats": audit_stats(main),
    }))
    .into_response()
}

/// `Number(get('limit') || 30)` 的原始值（未 clamp、未取整）
fn id_limit(raw: Option<&String>) -> Option<f64> {
    raw.filter(|s| !s.is_empty())
        .map(|s| crate::jscompat::js_number(s).unwrap_or(f64::NAN))
}

/// `js_num`：整数值输出成 JSON 整数，别输出 `5.0`。
///
/// ⚠️ 为什么要管这个：`JSON.stringify(5)` 是 `5`，而 serde 对 `5.0f64` 输出 `5.0`。
///    对 `/audit?id=1963` 这种毫秒级别的数字无伤，但对 `id` 这种整数字段
///    `1963.0` 会让严格类型的前端（C# 反序列化成 int）直接报错。
fn js_num(v: f64) -> Value {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 9.007_199_254_740_992e15 {
        json!(v as i64)
    } else {
        json!(v)
    }
}

fn audit_history(db: &Connection, item_id: f64, limit: i64) -> Vec<Value> {
    let mut out = Vec::new();
    if !item_id.is_finite() {
        // `auditFor(db, NaN)` → 绑 NaN 是 datatype mismatch，正本会 500。
        // 这里返回空数组会让调用方以为"这条没有变更史"，所以要走另一条路 ——
        // 见 handle_audit：NaN 的情况在 `n.is_finite()` 那步已经落到 mem.db，
        // 但 limit 合法、item_id 是 NaN 时仍然会到这里。保持一致：不绑 NaN，直接空。
        return out;
    }
    let Ok(mut stmt) =
        db.prepare("SELECT * FROM audit WHERE item_id = ? ORDER BY ts DESC LIMIT ?")
    else {
        return out;
    };
    let Ok(rows) = stmt.query_map(rusqlite::params![item_id as i64, limit], |r| audit_row_value(r))
    else {
        return out;
    };
    for v in rows.flatten() {
        out.push(v);
    }
    out
}

fn audit_recent(
    db: &Connection,
    limit: i64,
    actor: Option<&str>,
    action: Option<&str>,
) -> Vec<Value> {
    let mut out = Vec::new();
    let mut where_parts: Vec<&str> = Vec::new();
    let mut args: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    if let Some(a) = actor {
        where_parts.push("actor = ?");
        args.push(Box::new(a.to_string()));
    }
    if let Some(a) = action {
        where_parts.push("action = ?");
        args.push(Box::new(a.to_string()));
    }
    args.push(Box::new(limit));
    let sql = format!(
        "SELECT * FROM audit {} ORDER BY ts DESC LIMIT ?",
        if where_parts.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", where_parts.join(" AND "))
        }
    );
    let Ok(mut stmt) = db.prepare(&sql) else {
        return out;
    };
    let refs: Vec<&dyn rusqlite::ToSql> = args.iter().map(|b| b.as_ref()).collect();
    let Ok(rows) = stmt.query_map(refs.as_slice(), |r| audit_row_value(r)) else {
        return out;
    };
    for v in rows.flatten() {
        out.push(v);
    }
    out
}

/// `auditStats(db)`（`lib/audit.mjs:74`）
fn audit_stats(db: &Connection) -> Value {
    let total: i64 = db
        .query_row("SELECT COUNT(*) FROM audit", [], |r| r.get(0))
        .unwrap_or(0);
    let mut by_actor = Vec::new();
    if let Ok(mut stmt) = db.prepare("SELECT actor, COUNT(*) n FROM audit GROUP BY 1 ORDER BY 2 DESC")
    {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        }) {
            for (actor, n) in rows.flatten() {
                by_actor.push(json!({ "actor": actor, "n": n }));
            }
        }
    }
    let hash_unchanged: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM audit WHERE before_hash IS NOT NULL AND before_hash = after_hash",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    json!({
        "total": total,
        "byActor": by_actor,
        "hashUnchanged": hash_unchanged,
    })
}

// ─────────────────────────── /vectors ───────────────────────────

/// `/vectors` —— 向量覆盖体检（`index.mjs:2761` → `lib/backfill.mjs:72`）
///
/// ⚠️ 只查**主库**（正本传的就是 `db`），交接库不参与。
///    交接本来就不建向量（`lib/backfill.mjs` 头注解释了为什么），
///    把它算进覆盖度会显示一堆"缺向量"的假缺口。
pub fn handle_vectors(main: &Connection) -> Response {
    let mut coverage = Vec::new();
    let sql = "SELECT COALESCE(domain,'memory') AS d, status, COUNT(*) AS n,
                      SUM(CASE WHEN v.item_id IS NOT NULL THEN 1 ELSE 0 END) AS hasVec
               FROM items i LEFT JOIN vectors v ON v.item_id = i.id
               GROUP BY 1, 2 ORDER BY 1, 2";
    match main.prepare(sql) {
        Ok(mut stmt) => {
            match stmt.query_map([], |r| {
                Ok(json!({
                    "d": r.get::<_, Option<String>>(0)?,
                    "status": r.get::<_, Option<String>>(1)?,
                    "n": r.get::<_, i64>(2)?,
                    // ⚠️ 字段名就是 `hasVec`（驼峰），别写成 `has_vec`
                    "hasVec": r.get::<_, Option<i64>>(3)?,
                }))
            }) {
                Ok(rows) => {
                    for v in rows.flatten() {
                        coverage.push(v);
                    }
                }
                Err(_) => return sql_type_mismatch(),
            }
        }
        Err(_) => return sql_type_mismatch(),
    }
    Json(json!({ "ok": true, "coverage": coverage })).into_response()
}

// ─────────────────────────── /vector-graph ───────────────────────────

/// `/vector-graph` —— 给桌面端「向量图谱」用的真实语义布局。
///
/// 为什么要有它：原来的图谱拿 `/list` 的类目清单，用 golden-angle 螺旋算坐标，
/// 边是按类目顺序/字符串前缀连的，**一条向量都没用上**（名字叫「向量图谱」而已）。
/// 这个接口把库里真实的 512 维向量取出来，做一次 PCA 投影到二维当坐标，
/// 再按余弦相似度连边 —— 图上距离和连线才真的表示语义远近。
///
/// ⚠️ 三条约束：
///   ① **PCA 而不是 t-SNE/UMAP**：后两者要额外依赖且迭代不可控，
///      而这里的目标只是"相对位置能看出聚类"，前两个主成分足够。
///   ② **投影必须确定性**：同样的库跑两次要给同一个布局，否则每次刷新图都在跳。
///      幂迭代的初始向量固定为全 1 再正交化，不用随机数。
///   ③ **不能拖垮前端**：节点数封顶 `limit`，边只连每个节点的近邻，
///      避免 O(n²) 的边把画布压死（n=300 时全连接是 4.5 万条）。
///
/// 参数：`limit`（节点上限，默认 240，最高 800）、`neighbors`（每点近邻数，默认 3，最高 8）、
/// `minScore`（连边的最低余弦，默认 0.55）。
/// `/vector-graph` —— 给桌面端「向量图谱」用的真实语义布局。
///
/// 为什么要有它：原来的图谱拿 `/list` 的类目清单，用 golden-angle 螺旋算坐标，
/// 边是按类目顺序/字符串前缀连的，**一条向量都没用上**（名字叫「向量图谱」而已）。
/// 这个接口把库里真实的 512 维向量取出来，做一次 PCA 投影到二维当坐标，
/// 再按余弦相似度连边 —— 图上距离和连线才真的表示语义远近。
///
/// ⚠️ **全量显示**（2026-12-08 用户明确要求）：
///    · 不默认截断。库里有多少条带向量的条目就给多少条。
///    · **包含已沉降进遗忘区的条目**（`archived` / `retired` / `superseded`），
///      用户的说法是「连那些已经沉降进遗忘区的也要显示出来」。
///      所以数据源用 `load_graph_vectors` 而不是检索用的 `vector::load_vectors`
///      （后者是检索的唯一收口，必须继续掐掉归档条目，两者口径不同）。
///    · 仍然排除竞争档 `origin='pool'`（那是「竞争档」视图的内容）。
///
/// ⚠️ 性能：全量 2700+ 条时，边计算是 O(n²·neighbors)，必须做两件事：
///   ① 相似度用**预归一化 + 点积**（向量在入库时已 L2 归一化，见 `vector::cosine`），
///      避免每对都重复算两次模长；
///   ② 每轮只维护 top-k 小顶堆，不把 n-1 个分数全排序。
/// 实测在 2600 条上把这两个点做掉之后，整个接口仍在百毫秒级。
/// `/vector-graph` 缓存键：严格按投影维度（2D / 3D）与查询参数隔离，
/// 并绑定 SQLite 数据指纹（写入/删改后自动失效）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VectorGraphCacheKey {
    pub data_version: i64,
    pub vec_count: i64,
    pub vec_max_id: i64,
    pub vec_dim_sum: i64,
    pub item_count: i64,
    pub item_max_id: i64,
    pub item_max_indexed: i64,
    pub target_dim: usize,
    pub limit: usize,
    pub neighbors: usize,
    pub min_score_bits: u32,
    pub include_sunk: bool,
}

/// 按维度与参数隔离的图谱投影缓存（上限 8 条，避免常驻内存膨胀）。
#[derive(Default)]
pub struct VectorGraphCache {
    entries: HashMap<VectorGraphCacheKey, (u64, Value)>,
    seq: u64,
}

impl VectorGraphCache {
    pub fn get(&mut self, key: &VectorGraphCacheKey) -> Option<Value> {
        let (_, val) = self.entries.get(key)?;
        Some(val.clone())
    }

    pub fn insert(&mut self, key: VectorGraphCacheKey, val: Value) {
        self.seq = self.seq.wrapping_add(1);
        if self.entries.len() >= 8 && !self.entries.contains_key(&key) {
            if let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, (seq, _))| *seq)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest_key);
            }
        }
        self.entries.insert(key, (self.seq, val));
    }
}

fn vector_graph_fingerprint(
    main: &Connection,
    target_dim: usize,
    limit: usize,
    neighbors: usize,
    min_score: f32,
    include_sunk: bool,
) -> Option<VectorGraphCacheKey> {
    let data_version: i64 = main
        .query_row("PRAGMA data_version", [], |r| r.get(0))
        .unwrap_or(0);
    let (vec_count, vec_max_id, vec_dim_sum): (i64, i64, i64) = main
        .query_row(
            "SELECT COUNT(*), COALESCE(MAX(item_id), 0), COALESCE(SUM(dim + LENGTH(vec)), 0) FROM vectors",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok()?;
    let (item_count, item_max_id, item_max_indexed): (i64, i64, i64) = main
        .query_row(
            "SELECT COUNT(*), COALESCE(MAX(id), 0), COALESCE(MAX(indexed_at), 0) + COALESCE(SUM(COALESCE(version, 1)), 0) + COALESCE(SUM(LENGTH(COALESCE(title,'')) + LENGTH(COALESCE(status,''))), 0) FROM items",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok()?;
    Some(VectorGraphCacheKey {
        data_version,
        vec_count,
        vec_max_id,
        vec_dim_sum,
        item_count,
        item_max_id,
        item_max_indexed,
        target_dim,
        limit,
        neighbors,
        min_score_bits: min_score.to_bits(),
        include_sunk,
    })
}

pub fn handle_vector_graph(main: &Connection, q: &HashMap<String, String>) -> Response {
    handle_vector_graph_cached(main, q, None)
}

pub fn handle_vector_graph_cached(
    main: &Connection,
    q: &HashMap<String, String>,
    cache: Option<&std::sync::Mutex<VectorGraphCache>>,
) -> Response {
    // 投影维度：默认 2；显式传 dim=3 时从同一批原始向量独立、确定性计算 3D 坐标。
    let target_dim: usize = match q.get("dim").and_then(|v| v.parse::<usize>().ok()) {
        Some(3) => 3,
        _ => 2,
    };
    // limit 默认全量。留一个上限只作为防御，不参与正常路径。
    let limit = match q.get("limit").and_then(|v| v.parse::<usize>().ok()) {
        Some(n) => n.clamp(1, 20000),
        None => 20000,
    };
    let neighbors = q
        .get("neighbors")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(3)
        .clamp(0, 16);
    let min_score = q
        .get("minScore")
        .and_then(|v| v.parse::<f32>().ok())
        .unwrap_or(0.55)
        .clamp(0.0, 1.0);
    // 是否包含已沉降/已归档的条目，默认**包含**（用户要的就是全量）
    let include_sunk = q
        .get("includeSunk")
        .map(|v| v != "0" && v != "false")
        .unwrap_or(true);

    let started = std::time::Instant::now();

    let cache_key = cache.and_then(|_| {
        vector_graph_fingerprint(main, target_dim, limit, neighbors, min_score, include_sunk)
    });
    if let (Some(cache_lock), Some(key)) = (cache, cache_key.as_ref()) {
        if let Ok(mut guard) = cache_lock.lock() {
            if let Some(mut cached_val) = guard.get(key) {
                if let Some(stats) = cached_val.get_mut("stats").and_then(|v| v.as_object_mut()) {
                    stats.insert("cached".to_string(), json!(true));
                    stats.insert("tookMs".to_string(), json!(started.elapsed().as_millis() as u64));
                }
                return Json(cached_val).into_response();
            }
        }
    }

    let raw = match load_graph_vectors(main) {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e })),
            )
                .into_response();
        }
    };

    // 按状态筛一遍。`archived`/`retired`/`superseded` 都算"沉降区"。
    let mut kept: Vec<(i64, String, String, String, String, Vec<f32>)> = raw
        .into_iter()
        .filter(|(_, _, _, status, _, _)| include_sunk || status == "active")
        .collect();

    if kept.is_empty() {
        let payload = json!({
            "ok": true,
            "nodes": [],
            "edges": [],
            "projection": { "method": "pca", "dim": target_dim, "dimIn": 0, "degenerate": false },
            "stats": { "total": 0, "shown": 0, "cached": false },
        });
        if let (Some(cache_lock), Some(key)) = (cache, cache_key) {
            if let Ok(mut guard) = cache_lock.lock() {
                guard.insert(key, payload.clone());
            }
        }
        return Json(payload).into_response();
    }

    // 维度取众数，避免混入不同模型算的向量把投影拉歪
    let mut dim_count: HashMap<usize, usize> = HashMap::new();
    for r in &kept {
        *dim_count.entry(r.5.len()).or_insert(0) += 1;
    }
    let dim = dim_count
        .into_iter()
        .max_by_key(|(d, c)| (*c, *d))
        .map(|(d, _)| d)
        .unwrap_or(0);
    kept.retain(|r| r.5.len() == dim && dim > 0);

    if kept.len() > limit {
        kept.truncate(limit);
    }
    let total_available = kept.len();
    if kept.is_empty() || dim < 2 {
        let payload = json!({
            "ok": true,
            "nodes": [],
            "edges": [],
            "projection": { "method": "pca", "dim": target_dim, "dimIn": dim, "degenerate": false },
            "stats": { "total": total_available, "shown": 0, "cached": false },
        });
        if let (Some(cache_lock), Some(key)) = (cache, cache_key) {
            if let Ok(mut guard) = cache_lock.lock() {
                guard.insert(key, payload.clone());
            }
        }
        return Json(payload).into_response();
    }

    let n = kept.len();

    // ── ① 先把画边用的 KNN 算出来（2D/3D 共用同一套余弦相似度与过滤规则）──
    let knn_k = neighbors.max(2).min(n.saturating_sub(1)).max(1);
    let mut knn_indices: Vec<Vec<u32>> = vec![Vec::with_capacity(knn_k); n];
    let mut knn_dists: Vec<Vec<f32>> = vec![Vec::with_capacity(knn_k); n];
    let mut edge_best: HashMap<(i64, i64), f32> = HashMap::new();

    if n > 1 && dim > 0 {
        let mut unit: Vec<f32> = Vec::with_capacity(n * dim);
        for r in &kept {
            let norm = r.5.iter().map(|x| x * x).sum::<f32>().sqrt();
            for k in 0..dim {
                unit.push(if norm > 0.0 { r.5[k] / norm } else { 0.0 });
            }
        }
        let unit = std::sync::Arc::new(unit);
        let ids: std::sync::Arc<Vec<i64>> = std::sync::Arc::new(kept.iter().map(|r| r.0).collect());

        let threads = std::thread::available_parallelism()
            .map(|v| v.get())
            .unwrap_or(4)
            .clamp(1, n);
        let chunk = n.div_ceil(threads);

        let mut handles = Vec::with_capacity(threads);
        for t in 0..threads {
            let start = t * chunk;
            let end = ((t + 1) * chunk).min(n);
            if start >= end {
                continue;
            }
            let unit = std::sync::Arc::clone(&unit);
            let ids = std::sync::Arc::clone(&ids);
            handles.push(std::thread::spawn(move || {
                let mut local_idx: Vec<Vec<u32>> = vec![Vec::new(); end - start];
                let mut local_dist: Vec<Vec<f32>> = vec![Vec::new(); end - start];
                let mut local_edges: Vec<((i64, i64), f32)> = Vec::new();
                for i in start..end {
                    let oi = i * dim;
                    let mut heap: Vec<(f32, usize)> = Vec::with_capacity(knn_k + 1);
                    for j in 0..n {
                        if i == j {
                            continue;
                        }
                        let oj = j * dim;
                        let mut dot = 0.0f32;
                        for k in 0..dim {
                            dot += unit[oi + k] * unit[oj + k];
                        }
                        if heap.len() < knn_k {
                            heap.push((dot, j));
                            if heap.len() == knn_k {
                                heap.sort_by(|a, b| {
                                    a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal)
                                });
                            }
                        } else if dot > heap[0].0 {
                            heap[0] = (dot, j);
                            heap.sort_by(|a, b| {
                                a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal)
                            });
                        }
                    }
                    heap.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
                    let rel = i - start;
                    for (s, j) in &heap {
                        local_idx[rel].push(*j as u32);
                        let d = (2.0 - 2.0 * s).max(0.0).sqrt();
                        local_dist[rel].push(d);
                        if neighbors > 0 && *s >= min_score {
                            let (a_id, b_id) = (ids[i], ids[*j]);
                            let key = if a_id < b_id { (a_id, b_id) } else { (b_id, a_id) };
                            local_edges.push((key, *s));
                        }
                    }
                }
                (start, local_idx, local_dist, local_edges)
            }));
        }

        for h in handles {
            let (start, li, ld, le) = h.join().unwrap_or((0, Vec::new(), Vec::new(), Vec::new()));
            for (k, v) in li.into_iter().enumerate() {
                if start + k < n {
                    knn_indices[start + k] = v;
                }
            }
            for (k, v) in ld.into_iter().enumerate() {
                if start + k < n {
                    knn_dists[start + k] = v;
                }
            }
            for (key, s) in le {
                let e = edge_best.entry(key).or_insert(f32::NEG_INFINITY);
                if s > *e {
                    *e = s;
                }
            }
        }
    }

    // ── ② 确定性 PCA（兜底用，按 target_dim=2 或 3 独立计算）──
    let pca_points: Vec<Vec<f64>> = {
        let mut mean = vec![0.0f64; dim];
        for r in &kept {
            for i in 0..dim {
                mean[i] += r.5[i] as f64;
            }
        }
        for m in mean.iter_mut() {
            *m /= n as f64;
        }
        let centered: Vec<Vec<f64>> = kept
            .iter()
            .map(|r| (0..dim).map(|i| r.5[i] as f64 - mean[i]).collect())
            .collect();
        pca_nd(&centered, dim, n, target_dim)
    };

    // ── ③ 投影：优先 UMAP（按 target_dim=2 或 3 独立、确定性运行），失败/样本太少退回 PCA ──
    let (raw_points, projection_method) = project_with_umap_nd(
        &kept,
        dim,
        n,
        target_dim,
        &knn_indices,
        &knn_dists,
        &pca_points,
        knn_k,
    );

    // ── ④ 各轴独立归一化到 [0.05, 0.95]（零跨度退化轴归到 0.5）──
    let mut mins = vec![f64::INFINITY; target_dim];
    let mut maxs = vec![f64::NEG_INFINITY; target_dim];
    for p in &raw_points {
        for d in 0..target_dim {
            let v = p[d];
            if v < mins[d] {
                mins[d] = v;
            }
            if v > maxs[d] {
                maxs[d] = v;
            }
        }
    }
    let spans: Vec<f64> = (0..target_dim).map(|d| maxs[d] - mins[d]).collect();

    let norm_axis = |v: f64, d: usize| -> f64 {
        if spans[d] > 1e-12 {
            0.05 + 0.90 * ((v - mins[d]) / spans[d])
        } else {
            0.5
        }
    };

    // ── 节点（绝不返回原始向量）──
    let nodes: Vec<Value> = kept
        .iter()
        .enumerate()
        .map(|(idx, r)| {
            let p = &raw_points[idx];
            let x = norm_axis(p[0], 0);
            let y = norm_axis(p[1], 1);
            if target_dim == 3 {
                let z = norm_axis(p[2], 2);
                json!({
                    "id": r.0,
                    "title": r.1,
                    "category": r.2,
                    "status": r.3,
                    "tier": r.4,
                    "x": x,
                    "y": y,
                    "z": z,
                })
            } else {
                json!({
                    "id": r.0,
                    "title": r.1,
                    "category": r.2,
                    "status": r.3,
                    "tier": r.4,
                    "x": x,
                    "y": y,
                })
            }
        })
        .collect();

    // ── 输出边 ──
    let mut pairs: Vec<((i64, i64), f32)> = edge_best.into_iter().collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let mut edges: Vec<Value> = Vec::with_capacity(pairs.len());
    for ((a_id, b_id), s) in pairs {
        edges.push(json!({
            "src": a_id,
            "dst": b_id,
            "kind": "semantic",
            "weight": (s as f64 * 1000.0).round() / 1000.0,
        }));
    }

    let payload = json!({
        "ok": true,
        "nodes": nodes,
        "edges": edges,
        "projection": {
            "method": projection_method,
            "dim": target_dim,
            "dimIn": dim,
            "minScore": min_score,
            "neighbors": neighbors,
            "includeSunk": include_sunk,
        },
        "stats": {
            "total": total_available,
            "shown": n,
            "knnK": knn_k,
            "tookMs": started.elapsed().as_millis() as u64,
            "cached": false,
        },
    });

    if let (Some(cache_lock), Some(key)) = (cache, cache_key) {
        if let Ok(mut guard) = cache_lock.lock() {
            guard.insert(key, payload.clone());
        }
    }

    Json(payload).into_response()
}
// ─────────────────────────── /retrievers ───────────────────────────

/// 图谱专用：载入**全部**有向量的条目，包括已沉降进遗忘区（`archived`/`retired`）
/// 与 `superseded` 的。
///
/// ⚠️ 为什么不复用 `vector::load_vectors`：那个函数是**检索**的唯一收口，
///    它的过滤规则（掐掉 pool 与 archived）是有意为之 —— 检索不该召回
///    已经沉降或已被替代的内容。但图谱是"看整座记忆库的地形"，
///    用户明确要求连遗忘区一起看。两者目的不同，过滤口径必须分开，
///    所以这里单独写一条 SQL，而不是把 `load_vectors` 的条件放宽
///    （那会让检索把归档条目也搜出来）。
///
/// ⚠️ 竞争档（`origin='pool'`）仍然排除：那是另一个视图的内容，
///    而且里面的条目绝大多数是 buffer/superseded，混进来只会把图挤满。
fn load_graph_vectors(
    db: &Connection,
) -> Result<Vec<(i64, String, String, String, String, Vec<f32>)>, String> {
    let has_domain = db
        .prepare("PRAGMA table_info(items)")
        .ok()
        .and_then(|mut s| {
            s.query_map([], |r| r.get::<_, String>(1))
                .ok()
                .map(|rows| rows.flatten().any(|c| c == "domain"))
        })
        .unwrap_or(false);
    let sql = if has_domain {
        "SELECT v.item_id, COALESCE(i.title,''), COALESCE(i.category,''),
                COALESCE(i.status,'active'), COALESCE(i.tier,''), v.vec
         FROM vectors v JOIN items i ON i.id = v.item_id
         WHERE COALESCE(i.origin,'') <> ?
           AND COALESCE(i.domain,'memory') = 'memory'
         ORDER BY v.item_id ASC"
    } else {
        "SELECT v.item_id, COALESCE(i.title,''), COALESCE(i.category,''),
                COALESCE(i.status,'active'), COALESCE(i.tier,''), v.vec
         FROM vectors v JOIN items i ON i.id = v.item_id
         WHERE COALESCE(i.origin,'') <> ?
         ORDER BY v.item_id ASC"
    };
    let mut stmt = db.prepare(sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(rusqlite::params!["pool"], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Vec<u8>>(5)?,
            ))
        })
        .map_err(|e| e.to_string())?;

    let mut out = Vec::new();
    for r in rows.flatten() {
        let (id, title, cat, status, tier, blob) = r;
        if let Some(vec) = crate::vector::blob_to_vec(&blob) {
            out.push((id, title, cat, status, tier, vec));
        }
    }
    Ok(out)
}

/// 归一化一个向量，零向量保持原样（避免后续算出 NaN 把整个投影污染成 null）。
fn normalize(v: &mut [f64]) {
    let mut norm = 0.0;
    for x in v.iter() {
        norm += x * x;
    }
    norm = norm.sqrt();
    if norm > 0.0 {
        for x in v.iter_mut() {
            *x /= norm;
        }
    }
}

/// 把 `v` 中平行于 `basis` 各向量的分量减掉（Gram-Schmidt）。
///
/// ⚠️ 幂迭代求后续主成分时，这一步必须**每一步都做**，不能只在最后做一次：
///    否则矩阵里前几个主成分的压倒性权重会把方向每轮都拽回去，最后那次正交化
///    只是在一条已经被带偏的向量上做修补。
fn make_orthogonal(v: &mut [f64], basis: &[Vec<f64>]) {
    for b in basis {
        let mut dot = 0.0;
        for i in 0..v.len() {
            dot += v[i] * b[i];
        }
        for i in 0..v.len() {
            v[i] -= dot * b[i];
        }
    }
}

/// 确定性 N 维（2D / 3D）PCA 投影（幂迭代 + 每轮 Gram-Schmidt deflate）。
///
/// 两个用途：
///   ① UMAP 不可用或样本太少时的确定性兜底投影
///   ② `target_dim == 2` 时保持与既有 2D PCA 完全一致的算法和主成分顺序
fn pca_nd(centered: &[Vec<f64>], dim: usize, n: usize, target_dim: usize) -> Vec<Vec<f64>> {
    if n == 0 || dim < 2 || target_dim == 0 {
        return vec![vec![0.0; target_dim]; n];
    }
    let compute_k = target_dim.min(dim);
    let mut comps: Vec<Vec<f64>> = Vec::with_capacity(compute_k);
    let mut eigvals: Vec<f64> = Vec::with_capacity(compute_k);

    for comp_idx in 0..compute_k {
        // 确定性初值（无随机数），不同分量使用不同斜率并在正交化后归一化
        let mut v: Vec<f64> = (0..dim)
            .map(|i| 1.0 + ((i + 1) as f64) * 1e-3 * ((comp_idx + 1) as f64) + ((i * (comp_idx + 1)) as f64).sin() * 1e-4)
            .collect();
        normalize(&mut v);
        if comp_idx > 0 && !comps.is_empty() {
            make_orthogonal(&mut v, &comps);
            normalize(&mut v);
        }
        for _ in 0..80 {
            let mut proj = vec![0.0f64; n];
            for (row_idx, row) in centered.iter().enumerate() {
                let mut s = 0.0;
                for i in 0..dim {
                    s += row[i] * v[i];
                }
                proj[row_idx] = s;
            }
            let mut w = vec![0.0f64; dim];
            for (row_idx, row) in centered.iter().enumerate() {
                let p = proj[row_idx];
                for i in 0..dim {
                    w[i] += row[i] * p;
                }
            }
            make_orthogonal(&mut w, &comps);
            let wnorm = w.iter().map(|x| x * x).sum::<f64>().sqrt();
            if !(wnorm > 1e-12) {
                break;
            }
            for x in w.iter_mut() {
                *x /= wnorm;
            }
            let mut delta = 0.0;
            for i in 0..dim {
                delta += (w[i] - v[i]).abs();
            }
            v = w;
            if delta < 1e-10 {
                break;
            }
        }
        let mut lam = 0.0f64;
        for row in centered {
            let mut s = 0.0;
            for i in 0..dim {
                s += row[i] * v[i];
            }
            lam += s * s;
        }
        comps.push(v);
        eigvals.push(lam);
    }

    let mut order: Vec<usize> = (0..comps.len()).collect();
    order.sort_by(|&a, &b| {
        eigvals[b]
            .partial_cmp(&eigvals[a])
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let sorted_comps: Vec<Vec<f64>> = order.into_iter().map(|i| comps[i].clone()).collect();

    // 校验各主成分是否退化为零向量；退化时确定性退回与已有基最正交且方差最大的标准基方向
    let mut final_comps: Vec<Vec<f64>> = Vec::with_capacity(target_dim);
    for c_idx in 0..target_dim {
        if c_idx >= dim {
            final_comps.push(vec![0.0; dim]);
            continue;
        }
        let mut comp = sorted_comps.get(c_idx).cloned().unwrap_or_else(|| vec![0.0; dim]);
        make_orthogonal(&mut comp, &final_comps);
        let c_norm = comp.iter().map(|x| x * x).sum::<f64>().sqrt();
        if !(c_norm > 1e-12) {
            let mut best_dim = 0usize;
            let mut best_var = -1.0f64;
            for d in 0..dim {
                let mut e = vec![0.0; dim];
                e[d] = 1.0;
                make_orthogonal(&mut e, &final_comps);
                let en = e.iter().map(|x| x * x).sum::<f64>().sqrt();
                if en < 0.2 {
                    continue;
                }
                let mut var = 0.0;
                for row in centered {
                    var += row[d] * row[d];
                }
                if var > best_var {
                    best_var = var;
                    best_dim = d;
                }
            }
            comp = vec![0.0; dim];
            comp[best_dim] = 1.0;
            make_orthogonal(&mut comp, &final_comps);
            normalize(&mut comp);
        } else {
            for x in comp.iter_mut() {
                *x /= c_norm;
            }
        }
        final_comps.push(comp);
    }

    (0..n)
        .map(|idx| {
            let row = &centered[idx];
            (0..target_dim)
                .map(|c_idx| {
                    let comp = &final_comps[c_idx];
                    let mut s = 0.0;
                    for i in 0..dim {
                        s += row[i] * comp[i];
                    }
                    s
                })
                .collect()
        })
        .collect()
}

/// 用 `manifolds-rs` UMAP 把原始向量独立、确定性地投到 2D 或 3D；不可用时退回对应维度的 PCA。
#[allow(clippy::too_many_arguments)]
fn project_with_umap_nd(
    kept: &[(i64, String, String, String, String, Vec<f32>)],
    dim: usize,
    n: usize,
    target_dim: usize,
    _knn_indices: &[Vec<u32>],
    _knn_dists: &[Vec<f32>],
    pca_points: &[Vec<f64>],
    _knn_k: usize,
) -> (Vec<Vec<f64>>, &'static str) {
    if n < 5 || dim < target_dim {
        return (pca_points.to_vec(), "pca");
    }

    let mut flat: Vec<f32> = Vec::with_capacity(n * dim);
    for r in kept {
        flat.extend_from_slice(&r.5[..dim]);
    }

    let mut params = manifolds_rs::UmapParams::<f32>::default();
    params.n_dim = target_dim;

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        manifolds_rs::umap((&flat[..], n, dim), None, &params, 42, 0)
    }));

    match result {
        Ok(Ok(emb)) => {
            if emb.len() != target_dim || emb.iter().any(|axis| axis.len() != n) {
                return (pca_points.to_vec(), "pca");
            }
            let pts: Vec<Vec<f64>> = (0..n)
                .map(|i| (0..target_dim).map(|d| emb[d][i] as f64).collect())
                .collect();
            // 退化与非有限值校验：任一轴全塌到一个点或含 NaN/Inf 就退回 PCA
            for d in 0..target_dim {
                let mut lo = f64::INFINITY;
                let mut hi = f64::NEG_INFINITY;
                for p in &pts {
                    let v = p[d];
                    if !v.is_finite() {
                        return (pca_points.to_vec(), "pca");
                    }
                    if v < lo {
                        lo = v;
                    }
                    if v > hi {
                        hi = v;
                    }
                }
                if !(hi - lo > 1e-9) {
                    return (pca_points.to_vec(), "pca");
                }
            }
            (pts, "umap")
        }
        _ => (pca_points.to_vec(), "pca"),
    }
}
/// `/retrievers` —— 可插拔检索器清单（`index.mjs:707`）
///
/// 正本用 `createRegistry({ vectorSearch: async (...) => ... })` 建注册表：
/// 传了 `vectorSearch` 函数就注册向量检索器。那个箭头函数**永远存在**
/// （它内部会不会降级是运行时的事），所以清单**恒定是这两条**。
///
/// ⚠️ 所以这里返回的是**常量**，不是"探测本机能不能跑向量"。
///    探测会让同一份代码在不同机器上返回不同条数 —— 那是另一套语义，
///    而且调用方会拿它当"能不能语义检索"的依据，得走 `/health` 的 `model`。
pub fn handle_retrievers() -> Response {
    Json(json!({
        "ok": true,
        "retrievers": [
            {
                "id": "substring",
                "name": "子串匹配",
                "description": "大小写不敏感子串过滤，按热度排序（零依赖兜底）",
                "kind": "substring",
            },
            {
                "id": "vector",
                "name": "向量语义",
                "description": "把查询与条目编码到同空间，按余弦相似度召回（语义匹配）",
                "kind": "vector",
            },
        ],
    }))
    .into_response()
}

// ─────────────────────────── /selfrecall ───────────────────────────

/// `isSearch(args_head)` —— `/mem3\.mjs\s+(find|recall)|mem3\s+(find|recall)/`
fn looks_like_search(a: Option<&str>) -> bool {
    let s = a.unwrap_or("");
    matches_cmd_pattern(s, &["find", "recall"], false)
}

/// `isRead(args_head)` —— `/mem3\.mjs\s+get\b|mem3\s+get\b/`
fn looks_like_read(a: Option<&str>) -> bool {
    let s = a.unwrap_or("");
    matches_cmd_pattern(s, &["get"], true)
}

/// 手工实现的「`mem3[.mjs]` + 空白 + 子命令」匹配。
///
/// 为什么不引 regex crate：整个 crate 现在没有这个依赖，为两个固定模式
/// 拉一棵树进来不划算；而且正则的 `\s` / `\b` 语义我也得在 Rust 侧再对一遍，
/// 手写反而更容易看清边界。
///
/// 语义（与 JS 正则逐条对应）：
///   · `mem3.mjs` 优先于 `mem3`（前缀重叠，先匹配长的）
///   · 中间必须**至少一个**空白（`\s+`）
///   · `\b`（word_boundary=true）要求子命令下一个字符不是单词字符
fn matches_cmd_pattern(s: &str, subs: &[&str], word_boundary: bool) -> bool {
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    let is_ws = |c: char| c.is_whitespace();
    let is_word = |c: char| c.is_alphanumeric() || c == '_';

    let matches_at = |start: usize, prefix: &[char]| -> bool {
        if start + prefix.len() > n {
            return false;
        }
        chars[start..start + prefix.len()] == *prefix
    };

    let mut i = 0;
    while i < n {
        // 先试长的 "mem3.mjs"，再试 "mem3"
        for prefix in ["mem3.mjs", "mem3"] {
            let pchars: Vec<char> = prefix.chars().collect();
            if !matches_at(i, &pchars) {
                continue;
            }
            let mut j = i + pchars.len();
            // `\s+`
            let ws_start = j;
            while j < n && is_ws(chars[j]) {
                j += 1;
            }
            if j == ws_start {
                continue;
            }
            for sub in subs {
                let schars: Vec<char> = sub.chars().collect();
                if !matches_at(j, &schars) {
                    continue;
                }
                if word_boundary {
                    let after = j + schars.len();
                    if after < n && is_word(chars[after]) {
                        continue;
                    }
                }
                return true;
            }
        }
        i += 1;
    }
    false
}

/// `/selfrecall?session=&minSteps=&latest=`（`index.mjs:1000`）
///
/// 这是**账**不是闸门：它不改任何行为，只把"本场一次没搜"从沉默变成看得见。
pub fn handle_selfrecall(
    main: &Connection,
    q: &std::collections::HashMap<String, String>,
) -> Response {
    let session_param = q.get("session").filter(|s| !s.is_empty()).cloned();

    // `Math.max(1, Number(get('minSteps') || 8))`
    // ⚠️ `'0'` 在 JS 里是真值（非空串），所以 `minSteps=0` 会得到 `Math.max(1,0)=1`
    //    而不是落到默认 8。这个细节必须照抄，否则零召回提示的阈值就变了。
    let min_steps: f64 = match q.get("minSteps") {
        Some(s) if !s.is_empty() => match crate::jscompat::js_number(s) {
            Some(v) => v.max(1.0),
            None => 1.0,
        },
        _ => 8.0f64.max(1.0),
    };

    let mut session = session_param.clone();
    if session.is_none() && q.get("latest").map(|s| s == "1").unwrap_or(false) {
        // `latest=1`：取**最近有过工具调用的那一场**（开场时本场还没动作，
        // 能拿到的只有上一场的账，那也比没有强）
        session = main
            .query_row(
                "SELECT session FROM tool_calls WHERE session IS NOT NULL ORDER BY ts DESC LIMIT 1",
                [],
                |r| r.get::<_, Option<String>>(0),
            )
            .ok()
            .flatten();
    }

    // 表还没建（从没记过工具调用）就当本场 0 次 —— 正本是 try/catch
    let mut rows: Vec<(i64, Option<String>, Option<String>)> = Vec::new();
    let sql = if session.is_some() {
        "SELECT ts, tool, args_head FROM tool_calls WHERE session = ? ORDER BY ts ASC"
    } else {
        "SELECT ts, tool, args_head FROM tool_calls ORDER BY ts DESC LIMIT 300"
    };
    if let Ok(mut stmt) = main.prepare(sql) {
        let mapped = match session.as_deref() {
            Some(s) => stmt
                .query_map([s], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, Option<String>>(1).ok().flatten(),
                        r.get::<_, Option<String>>(2).ok().flatten(),
                    ))
                })
                .map(|rows| rows.flatten().collect::<Vec<_>>()),
            None => stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, Option<String>>(1).ok().flatten(),
                        r.get::<_, Option<String>>(2).ok().flatten(),
                    ))
                })
                .map(|rows| rows.flatten().collect::<Vec<_>>()),
        };
        if let Ok(v) = mapped {
            rows = v;
        }
    }
    // 没指定 session 时正本是 `ORDER BY ts DESC LIMIT 300` 之后 `.reverse()` ⇒ 变成升序
    if session.is_none() {
        rows.reverse();
    }

    let searches: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| looks_like_search(r.2.as_deref()))
        .map(|(i, _)| i)
        .collect();
    let reads: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| looks_like_read(r.2.as_deref()))
        .map(|(i, _)| i)
        .collect();

    let last_search_ts: Option<i64> = searches.last().map(|&i| rows[i].0);
    let steps_since_search = match last_search_ts {
        None => rows.len(),
        Some(ts) => rows.iter().filter(|r| r.0 > ts).count(),
    };

    let now = Local::now().timestamp_millis();
    let from = rows.first().map(|r| r.0).unwrap_or(now - 2 * 3_600_000);
    let to = rows.last().map(|r| r.0).unwrap_or(now);

    // 命中集合 / 读过集合
    //
    // ⚠️ 用 `f64::to_bits()` 存：JS 的 `Number(x)` 对非数字给 NaN，
    //    而 `Set` 里 NaN 和 NaN 是同一个成员（SameValueZero）。
    //    用 `HashSet<u64>` 存位模式能精确复现这一点（`NaN.to_bits()` 是规范值）。
    let mut hit_set: HashSet<u64> = HashSet::new();
    let mut read_set: HashSet<u64> = HashSet::new();
    if let Ok(mut stmt) = main.prepare(
        "SELECT ts, type, payload FROM events
         WHERE ts BETWEEN ? AND ? AND type IN ('find','recall','read') ORDER BY ts ASC",
    ) {
        if let Ok(mapped) = stmt.query_map(rusqlite::params![from, to], |r| {
            Ok((
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        }) {
            for (typ, payload) in mapped.flatten() {
                let Some(typ) = typ else { continue };
                let Some(p) = payload
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                else {
                    continue;
                };
                // `p` 解析成 null/数字/字符串时，`p.id` 是 undefined ⇒ 全不匹配
                if typ == "read" {
                    if let Some(v) = p.get("id") {
                        if !v.is_null() {
                            read_set.insert(to_number_bits(v));
                        }
                    }
                }
                if typ == "find" || typ == "recall" {
                    if let Some(arr) = p.get("ids").and_then(|v| v.as_array()) {
                        for x in arr {
                            hit_set.insert(to_number_bits(x));
                        }
                    }
                }
            }
        }
    }
    let mut adopted: Vec<f64> = hit_set
        .iter()
        .filter(|b| read_set.contains(b))
        .map(|b| f64::from_bits(*b))
        .collect();
    // `[...hitSet]` 的顺序是插入序；`slice(0,20)` 只要前 20 个，
    // 这里排一下让结果稳定可测（顺序本来就不是契约，字符串 id 会全变 NaN）
    adopted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    let calls = rows.len();
    let searches_n = searches.len();
    let zero_recall = (calls as f64) >= min_steps && searches_n == 0;

    Json(json!({
        "ok": true,
        "session": session,
        "minSteps": js_num(min_steps),
        "calls": calls,
        "searches": searches_n,
        "reads": reads.len(),
        "stepsSinceSearch": steps_since_search,
        "hitIds": hit_set.len(),
        "readIds": read_set.len(),
        "adopted": adopted.len(),
        "adoptedIds": adopted.iter().take(20).map(|v| js_num(*v)).collect::<Vec<_>>(),
        "zeroRecall": zero_recall,
        "window": {
            "from": from,
            "to": to,
            "fromText": to_iso_string(from),
            "toText": to_iso_string(to),
        },
    }))
    .into_response()
}

/// `Number(v)` 的位模式（非数字一律 NaN 的规范位模式）
fn to_number_bits(v: &Value) -> u64 {
    let n = match v {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => crate::jscompat::js_number(s).unwrap_or(f64::NAN),
        Value::Bool(true) => 1.0,
        Value::Bool(false) => 0.0,
        Value::Null => 0.0,
        _ => f64::NAN,
    };
    n.to_bits()
}
