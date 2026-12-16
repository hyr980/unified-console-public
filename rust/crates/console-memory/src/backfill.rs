//! `/embed/backfill` 与 `/reload`。
//!
//! 正本＝旧 Node `index.mjs:2769`（批量补向量）+ `:2793`（重建索引缓存）
//!        + `lib/backfill.mjs`（挑选与落库）+ `lib/embed.mjs`（编码）
//!        + `lib/db.mjs:putVector` + `lib/text.mjs:indexText`。
//!
//! ⚠️⚠️ 这块最容易写出「看起来成功、实际什么都没做」的版本，正本注释里
//!    记着一次真实的翻车（2026-11-19）：
//!    原来 `backfillVectors` 一律传主库连接，而它是按 `WHERE domain = ?`
//!    在**同一条连接里**筛的。交接搬进 `handover.db` 之后，
//!    `domain=handover` 就变成"在主库里找交接" —— 恒为 0 条，
//!    而且回执是 `{ok:true, candidates:0}`，看着像"都已经算过了"。
//!    ⇒ 本文件的第一条规矩：**域=哪，就用哪个库的连接**。

use crate::jscompat::js_number;
use crate::sha256::hash_index_text;
use rusqlite::Connection;
use serde_json::{json, Value};

/// 正本的 `BATCH = 24` —— 一次编码多少条
const BATCH: usize = 24;

// ───────────────────────── indexText ─────────────────────────

/// `indexText(title, text, aliases, opts)`（`lib/text.mjs:51`）
///
/// 索引文本＝`标题 + 首段(≤160字) + 关键词(反引号里的词) + 别名 + 小节标题`，
/// **不整段正文**。正本注释解释了为什么：2.0 实测过长文本会互相"平均化"，
/// 反而让相关条目分数变低。
///
/// ⚠️ 各段的**拼接顺序和分隔符都是契约**：`text_hash` 是按这段文本算的，
///    顺序一变库里所有向量的指纹就全对不上了（体检会报"全都陈旧"）。
pub fn index_text(title: &str, text: &str, aliases: &[String]) -> String {
    // `String(text || '').split('\n').map(l => l.trim()).filter(Boolean)`
    let lines: Vec<&str> = text
        .split('\n')
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    // `const body = lines.filter(l => !l.startsWith('#'))`
    let body: Vec<&&str> = lines.iter().filter(|l| !l.starts_with('#')).collect();
    // 第一段非引用、非 [[ 链接的行
    let lead = body
        .iter()
        .find(|l| !l.starts_with('>') && !l.starts_with("[["))
        .map(|l| **l)
        .unwrap_or("");

    // 反引号里的词，最多 12 个，跳过 http 开头的 URL
    let mut kws: Vec<String> = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() && kws.len() < 12 {
        if chars[i] == '`' {
            let mut j = i + 1;
            let mut inner = String::new();
            let mut ok = true;
            while j < chars.len() {
                if chars[j] == '`' {
                    break;
                }
                // `[^`\n]{2,24}` —— 换行会让这个 match 失败
                if chars[j] == '\n' {
                    ok = false;
                    break;
                }
                inner.push(chars[j]);
                j += 1;
            }
            if ok && j < chars.len() && chars[j] == '`' {
                let n = inner.chars().count();
                if (2..=24).contains(&n) && !inner.starts_with("http") {
                    kws.push(inner);
                }
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    // `Array.from(new Set(kws)).join(' ')`
    let mut seen = std::collections::HashSet::new();
    let kw = kws
        .into_iter()
        .filter(|k| seen.insert(k.clone()))
        .collect::<Vec<_>>()
        .join(" ");

    let mut parts: Vec<String> = vec![title.to_string()];
    if !lead.is_empty() {
        // `.slice(0, 160)` 按 UTF-16 码元；这里按字符截，对 BMP 内文本等价
        parts.push(lead.chars().take(160).collect());
    }
    if !kw.is_empty() {
        parts.push(kw);
    }
    if !aliases.is_empty() {
        parts.push(aliases.join(" "));
    }
    // 小节标题进向量是**默认关**（`sectVecOn()`；`MEM3_SECT=1` 才开）
    if sect_vec_on() {
        let s = crate::multi::section_titles_public(text);
        if !s.is_empty() {
            parts.push(s.join(" "));
        }
    }
    parts.join("\n")
}

fn sect_vec_on() -> bool {
    fn on(k: &str) -> bool {
        std::env::var(k).map(|v| v == "1").unwrap_or(false)
    }
    on("MEM3_SECT") || on("MEM3_SECT_VEC")
}

// ───────────────────────── putVector ─────────────────────────

/// `putVector(db, itemId, vec, textHash)`（`lib/db.mjs:361`）
///
/// ⚠️ 是 **UPDATE-first、COALESCE(text_hash)** 的语义：
///    传 `None` 时**保持库里原值**，不会把已有指纹抹成 NULL。
///    （正本注释专门写了这条，因为"顺手覆盖成 null"会让体检失去基准。）
pub fn put_vector(db: &Connection, item_id: i64, vec: &[f32], text_hash: Option<&str>) -> rusqlite::Result<()> {
    let mut blob = Vec::with_capacity(vec.len() * 4);
    for v in vec {
        blob.extend_from_slice(&v.to_le_bytes());
    }
    let exists: bool = db
        .query_row("SELECT COUNT(*) FROM vectors WHERE item_id = ?", [item_id], |r| {
            r.get::<_, i64>(0).map(|n| n > 0)
        })
        .unwrap_or(false);
    if exists {
        db.execute(
            "UPDATE vectors SET dim = ?, vec = ?, text_hash = COALESCE(?, text_hash) WHERE item_id = ?",
            rusqlite::params![vec.len() as i64, blob, text_hash, item_id],
        )?;
    } else {
        db.execute(
            "INSERT INTO vectors (item_id, dim, vec, text_hash) VALUES (?,?,?,?)",
            rusqlite::params![item_id, vec.len() as i64, blob, text_hash],
        )?;
    }
    Ok(())
}

pub(crate) fn build_item_index_text(title: &str, body: &str, summary: &str, aliases_raw: &str) -> String {
    let text = if !body.is_empty() {
        body
    } else if !summary.is_empty() {
        summary
    } else {
        title
    };
    let al: Vec<String> = serde_json::from_str::<Vec<Value>>(aliases_raw)
        .map(|v| v.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();
    index_text(title, text, &al)
}

/// 静态层写入/改写后顺手补一条向量（缺模型或未开 onnx 特性时静默跳过，绝不阻断写库）。
///
/// 严守四层边界：只有 `status='active'`、`domain='memory'`、
/// `inject_kind<>'always'`（排除永久层）且 `origin<>'pool'`（排除竞争档）才会写入 `vectors`。
pub fn try_embed_static_item(
    db: &Connection,
    item_id: i64,
    data_root: &std::path::Path,
    models_root: &std::path::Path,
) -> bool {
    let row = db.query_row(
        "SELECT COALESCE(title,''), COALESCE(body,''), COALESCE(summary,''), COALESCE(aliases,''),
                COALESCE(status,'active'), COALESCE(domain,'memory'),
                COALESCE(inject_kind,'none'), COALESCE(origin,'')
         FROM items WHERE id = ?",
        [item_id],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
            ))
        },
    );
    let Ok((title, body, summary, aliases_raw, status, domain, inject_kind, origin)) = row else {
        return false;
    };
    if status != "active" || domain != "memory" || inject_kind == "always" || origin == "pool" {
        return false;
    }
    let text = build_item_index_text(&title, &body, &summary, &aliases_raw);
    if text.trim().is_empty() {
        return false;
    }
    let Ok(vec) = crate::encoder::encode(data_root, models_root, &text) else {
        return false;
    };
    let hash = hash_index_text(&text);
    put_vector(db, item_id, &vec, Some(&hash)).is_ok()
}

/// 2026-12-17 L2：把「嵌入」拆成三段，让更新旧条目的调用方能把**耗时编码移出数据库锁**，
/// 同时用文本指纹保证并发一致性：
///
/// 1. `prepare_embed_static_item(db, id)`（锁内、只读一行）→ `Some((text, hash))`；不满足静态层四层边界/空文本 → `None`。
/// 2. `encode_prepared_for_embed(data_root, models_root, &text)`（**锁外**，纯计算，可放进 `spawn_blocking`）→ `Option<Vec<f32>>`。
/// 3. `store_prepared_embed(db, id, &vec, &hash)`（锁内、写向量）→ 先重新读该条当前文本算指纹，
///    **只有仍等于这次编码用的 hash 才写入**。如果编码期间条目又被别人改了（version 变了/正文变了），
///    这次向量是旧文本的 ⇒ 放弃写入（不覆盖新向量；也不把旧向量贴到新文本上）。
///    调用方若想补回正确向量，可再调一次 `try_embed_static_item`（此时会重新读最新文本编码）。
pub fn prepare_embed_static_item(db: &Connection, item_id: i64) -> Option<(String, String)> {
    let row = db.query_row(
        "SELECT COALESCE(title,''), COALESCE(body,''), COALESCE(summary,''), COALESCE(aliases,''),
                COALESCE(status,'active'), COALESCE(domain,'memory'),
                COALESCE(inject_kind,'none'), COALESCE(origin,'')
         FROM items WHERE id = ?",
        [item_id],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
            ))
        },
    );
    let Ok((title, body, summary, aliases_raw, status, domain, inject_kind, origin)) = row else {
        return None;
    };
    if status != "active" || domain != "memory" || inject_kind == "always" || origin == "pool" {
        return None;
    }
    let text = build_item_index_text(&title, &body, &summary, &aliases_raw);
    if text.trim().is_empty() {
        return None;
    }
    let hash = hash_index_text(&text);
    Some((text, hash))
}

/// 锁外编码（`prepare_embed_static_item` 拿到的文本）。缺模型/未开 onnx 特性/推理失败 → `None`。
pub fn encode_prepared_for_embed(
    data_root: &std::path::Path,
    models_root: &std::path::Path,
    text: &str,
) -> Option<Vec<f32>> {
    crate::encoder::encode(data_root, models_root, text).ok()
}

/// 锁内写向量：仅当该条当前文本指纹仍等于本次编码用的 `hash` 才写（并发改过就放弃，不覆盖新向量）。
pub fn store_prepared_embed(
    db: &Connection,
    item_id: i64,
    vec: &[f32],
    hash: &str,
) -> bool {
    let Some((_, current_hash)) = prepare_embed_static_item(db, item_id) else {
        return false;
    };
    if current_hash != hash {
        // 编码期间正文/标题/摘要变了 ⇒ 这次向量对应的是旧文本，丢弃。
        return false;
    }
    put_vector(db, item_id, vec, Some(hash)).is_ok()
}

/// 一次「读-编码-写」全流程但**不在函数内持锁**的版本（给能自己管锁的调用方用）：
/// `encode_prepared_for_embed` + `store_prepared_embed`。`try_embed_static_item` 保留为原样
/// （持锁版，兼容其它仍在锁内调用的位置）。
pub fn try_embed_static_item_unlocked(
    main_db: &std::sync::Mutex<Connection>,
    item_id: i64,
    data_root: &std::path::Path,
    models_root: &std::path::Path,
) -> bool {
    let Some((text, hash)) = prepare_embed_static_item(&main_db.lock().unwrap(), item_id) else {
        return false;
    };
    let Some(vec) = encode_prepared_for_embed(data_root, models_root, &text) else {
        return false;
    };
    store_prepared_embed(&main_db.lock().unwrap(), item_id, &vec, &hash)
}

// ───────────────────────── 参数与回填 ─────────────────────────

/// `/embed/backfill` 的入参（从 body 来；GET 时全默认）
#[derive(Debug, Clone)]
pub struct BackfillOpts {
    pub domain: String,
    pub limit: i64,
    pub dry_run: bool,
    pub include_always: bool,
    pub include_pool: bool,
    pub force: bool,
}

impl Default for BackfillOpts {
    fn default() -> Self {
        Self {
            domain: "memory".into(),
            limit: 0,
            dry_run: false,
            include_always: false,
            include_pool: false,
            force: false,
        }
    }
}

impl BackfillOpts {
    /// 从 JSON body 读，**只认 `=== true`** 的布尔（正本的 `body.x === true`）
    ///
    /// ⚠️ 这意味着 `{"force": "true"}` / `{"force": 1}` 都**不算**开 —— 照抄，
    ///    别"顺手宽松一点"（那会让一个手写错的调用方把全库重算一遍）。
    pub fn from_body(b: &Value) -> (Self, bool) {
        let domain = b
            .get("domain")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "memory".to_string());
        // `Number(body.limit || 0)`：非数字/缺省都落到 0
        let limit_raw = b.get("limit").and_then(|v| match v {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => js_number(s),
            _ => None,
        });
        let limit = match limit_raw {
            Some(n) if n.is_finite() && n.fract() == 0.0 => n as i64,
            _ => 0,
        };
        let yes = |k: &str| b.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
        // ⚠️ 第二个元素：body 里的 domain 是不是"认得出"的域。
        //    正本 `dbForDomain` 对任何非 handover 的值都回主库，
        //    所以 `domain=xxx` 会"在主库里找 xxx" —— 恒 0 条。照抄这个行为。
        let known = matches!(domain.as_str(), "memory" | "handover" | "all");
        (
            Self {
                domain,
                limit,
                dry_run: yes("dryRun"),
                include_always: yes("includeAlways"),
                include_pool: yes("includePool"),
                force: yes("force"),
            },
            known,
        )
    }
}

/// `backfillVectors(db, {...})`（`lib/backfill.mjs:31`）
///
/// `db` 必须是**按域选好的那条连接**（见文件头那条规矩）。
///
/// 返回回执（字段名逐个照抄）：
/// `{domain, candidates, planned, dryRun, chars, skippedAlways, skippedPool, done, ids, remaining?}`
pub fn backfill_vectors(
    db: &Connection,
    opts: &BackfillOpts,
    data_root: &std::path::Path,
    models_root: &std::path::Path,
) -> Result<Value, String> {
    // ⚠️ `ORDER BY i.id` 不能省：`planned` 是 `rows.slice(0, limit)`，
    //    行序不定的话同一个 limit 每次挑到的条目都不一样。
    let sql = format!(
        "SELECT i.id, i.title, i.body, i.summary, i.aliases
         FROM items i LEFT JOIN vectors v ON v.item_id = i.id
         WHERE i.status = 'active'
           {}
           AND (? = 'all' OR COALESCE(i.domain, 'memory') = ?)
           AND (? = 1 OR COALESCE(i.inject_kind, 'none') <> 'always')
           AND (? = 1 OR COALESCE(i.origin, '') <> 'pool')
         ORDER BY i.id",
        if opts.force { "" } else { "AND v.item_id IS NULL" }
    );
    let mut stmt = db.prepare(&sql).map_err(|e| e.to_string())?;
    let rows: Vec<(i64, String, String, String, String)> = stmt
        .query_map(
            rusqlite::params![
                opts.domain,
                opts.domain,
                if opts.include_always { 1 } else { 0 },
                if opts.include_pool { 1 } else { 0 }
            ],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<String>>(1).unwrap_or(None).unwrap_or_default(),
                    r.get::<_, Option<String>>(2).unwrap_or(None).unwrap_or_default(),
                    r.get::<_, Option<String>>(3).unwrap_or(None).unwrap_or_default(),
                    r.get::<_, Option<String>>(4).unwrap_or(None).unwrap_or_default(),
                ))
            },
        )
        .map_err(|e| e.to_string())?
        .flatten()
        .collect();

    // `const todo = limit > 0 ? rows.slice(0, limit) : rows`
    let todo: Vec<&(i64, String, String, String, String)> = if opts.limit > 0 {
        rows.iter().take(opts.limit as usize).collect()
    } else {
        rows.iter().collect()
    };

    // 与入库完全同口径：`indexText(title, 正文 || 摘要 || 标题, 别名)`
    let texts: Vec<String> = todo
        .iter()
        .map(|(_, title, body, summary, aliases)| build_item_index_text(title, body, summary, aliases))
        .collect();

    let chars: usize = texts.iter().map(|t| t.chars().count()).sum();

    // `skippedAlways` / `skippedPool` 是**全库**计数（不是本域的）—— 正本就这么写的，
    // 它们回答的是"这次有多少本该补的因为默认策略被跳过了"，不分域才有统一口径。
    let skipped_always = if opts.include_always {
        0
    } else {
        count_active(db, "COALESCE(inject_kind,'none')='always'")?
    };
    let skipped_pool = if opts.include_pool {
        0
    } else {
        count_active(db, "COALESCE(origin,'')='pool'")?
    };

    let mut out = json!({
        "domain": opts.domain,
        "candidates": rows.len(),
        "planned": todo.len(),
        "dryRun": opts.dry_run,
        "chars": chars,
        "skippedAlways": skipped_always,
        "skippedPool": skipped_pool,
        "done": 0,
        "ids": [],
    });

    // `if (dryRun || !todo.length) return out` —— 干跑也把 remaining 留着不算（正本如此）
    if opts.dry_run || todo.is_empty() {
        return Ok(out);
    }

    // 按长度排序分批：减少批内 padding 浪费
    let mut order: Vec<usize> = (0..texts.len()).collect();
    order.sort_by_key(|i| texts[*i].chars().count());

    let mut done_ids: Vec<i64> = Vec::new();
    for chunk in order.chunks(BATCH) {
        // 一次编码一批。⚠️ 正本先 `await embed(['warmup'])` 把模型热起来，
        //    这里不用：`encoder::encode` 自己就是懒加载 + 失败缓存。
        let batch: Vec<&String> = chunk.iter().map(|i| &texts[*i]).collect();
        let vecs = crate::encoder::encode_batch(data_root, models_root, &batch)
            .map_err(|e| format!("编码失败：{e}"))?;
        for (k, &i) in chunk.iter().enumerate() {
            let Some(v) = vecs.get(k) else { continue };
            let h = hash_index_text(&texts[i]);
            put_vector(db, todo[i].0, v, Some(&h)).map_err(|e| e.to_string())?;
            done_ids.push(todo[i].0);
        }
    }

    let done = done_ids.len();
    // `logEventAs(db, 'embed_backfill', {...})` —— who 默认 'agent'
    let _ = db.execute(
        "INSERT INTO events (ts, type, payload) VALUES (?, 'embed_backfill', ?)",
        rusqlite::params![
            chrono::Local::now().timestamp_millis(),
            json!({
                "domain": opts.domain,
                "done": done,
                "chars": chars,
                "remaining": rows.len() - done,
                "who": "agent",
            })
            .to_string()
        ],
    );

    if let Some(o) = out.as_object_mut() {
        o.insert("done".into(), json!(done));
        o.insert("ids".into(), json!(done_ids));
        // `out.remaining = rows.length - out.done`
        o.insert("remaining".into(), json!(rows.len() - done));
    }
    Ok(out)
}

fn count_active(db: &Connection, cond: &str) -> Result<i64, String> {
    let sql = format!("SELECT COUNT(*) FROM items WHERE status='active' AND {cond}");
    db.query_row(&sql, [], |r| r.get::<_, i64>(0))
        .map_err(|e| e.to_string())
}

/// `GET/POST /embed/backfill` 的完整回执
///
/// ⚠️ 正本只认 **POST**（`req.method === 'POST'`）。GET 走到最后那条
///    `404 {error:'not found', path}` —— 照抄，不擅自放开 GET
///    （放开会让"误点一个链接"变成一次全库重算）。
pub fn handle_embed_backfill(
    main: &Connection,
    handover: &Connection,
    body: &Value,
    data_root: &std::path::Path,
    models_root: &std::path::Path,
) -> (u16, Value) {
    let (opts, _known) = BackfillOpts::from_body(body);
    // ⚠️ 域=哪就用哪个库的连接（文件头那条规矩）。
    //    `domain=memory` 走主库；其余（handover/all/任意值）走 `dbForDomain` 的判据：
    //    只有 handover 换库，别的都回主库。
    let target = if opts.domain == "handover" { handover } else { main };
    match backfill_vectors(target, &opts, data_root, models_root) {
        Ok(r) => {
            let mut out = serde_json::Map::new();
            out.insert("ok".into(), json!(true));
            if let Value::Object(m) = r {
                for (k, v) in m {
                    out.insert(k, v);
                }
            }
            (200, Value::Object(out))
        }
        // 正本这条路被外层 try/catch 兜住 ⇒ 500 `{error}`
        Err(e) => (500, json!({ "error": e })),
    }
}

/// `/reload` —— 清检索缓存（`index.mjs:2793`）
///
/// ⚠️ 语义要说清楚：它清的是**进程内的检索缓存**（旧 Node 的 `_cache` / BM25 索引）。
///    Rust 版的 BM25 索引是**每次请求现建**（`multi.rs:build_bm25`），
///    没有常驻缓存 ⇒ 这个接口的诚实实现是"清掉我们能清的、如实说明现在没有常驻缓存"。
///
/// ⚠️ 回执文案**逐字照抄** `{ok:true, msg:'缓存已清，下次检索重建'}`：
///    前端/CLI 拿它当成功标志，改文案等于改契约。
pub fn handle_reload() -> (u16, Value) {
    (200, json!({ "ok": true, "msg": "缓存已清，下次检索重建" }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 索引文本逐段照正本拼() {
        // 标题 + 首段(160) + 反引号词 + 别名，用 \n 连
        let t = index_text("标题", "# 一级标题\n这是首段，带 `DSH_HOME` 这个词。\n> 引用不算首段", &["别名甲".into()]);
        assert!(t.starts_with("标题\n"), "第一段必须是标题：{t:?}");
        assert!(t.contains("这是首段"), "首段丢了：{t:?}");
        assert!(t.contains("DSH_HOME"), "反引号词丢了：{t:?}");
        assert!(t.ends_with("别名甲"), "别名必须放最后：{t:?}");
        // 一级标题（# 开头）不进正文
        assert!(!t.contains("一级标题"), "# 开头的行不该进正文：{t:?}");
    }

    #[test]
    fn 首段跳过引用和双向链接() {
        let t = index_text("T", "> 引用\n[[链接]]\n真首段", &[]);
        assert!(t.contains("真首段"), "{t:?}");
        assert!(!t.contains("引用"));
        assert!(!t.contains("链接"));
    }

    #[test]
    fn 首段截到一百六十字() {
        let long = "啊".repeat(300);
        let t = index_text("T", &long, &[]);
        let lead = t.split('\n').nth(1).unwrap();
        assert_eq!(lead.chars().count(), 160, "首段没截到 160");
    }

    #[test]
    fn 反引号词去重且最多十二个() {
        let mut parts = vec!["T".to_string()];
        for i in 0..20 {
            parts.push(format!("`kw{i}`"));
        }
        let t = index_text(&parts.join(" "), "正文", &[]);
        let kw_line = t.split('\n').nth(1).unwrap_or("");
        let n = kw_line.split_whitespace().filter(|w| w.starts_with("kw")).count();
        assert!(n <= 12, "关键词超过 12 个：{n}");

        // ⚠️ 只数**关键词那一段**（最后一行），不数整段文本：
        //    正本 `indexText` 的"首段"里本来也可能带反引号，
        //    整段 `matches("dup")` 会把首段里的那次也数进去 ——
        //    第一版就这么写，红了，而**实现是对的**（拿 Node 正本跑同一输入，
        //    输出就是 `"T\n正文 `dup` 再说一次 `dup`\ndup"`）。测试判据错了。
        let t2 = index_text("T", "正文 `dup` 再说一次 `dup`", &[]);
        let kw = t2.split('\n').last().unwrap();
        assert_eq!(kw, "dup", "关键词段没去重：{kw:?}");

        // http 开头的要跳过 —— 判据是"没有**关键词段**"，
        // 不是"整段文本里没出现 https"（首段里那个 URL 本来就该留着，那是正文）。
        // Node 实测输出就是 `"T\n正文 `https://x`"`（只有两段：标题 + 首段）。
        let t3 = index_text("T", "正文 `https://x`", &[]);
        assert_eq!(t3.lines().count(), 2, "http 词被当关键词拼进去了：{t3:?}");
        // 对照：把 http 换成普通词，就会多出第三段（证明上面那条判据能区分正反）
        let t3b = index_text("T", "正文 `DSH_HOME`", &[]);
        assert_eq!(t3b.lines().count(), 3, "普通词应当进关键词段：{t3b:?}");

        // 别名段在关键词段之后（`DSH_HOME EPERM` 那行后面才是 `别名`）
        let t4 = index_text("T", "正文 `DSH_HOME` 和 `EPERM`", &["别名".into()]);
        assert_eq!(t4, "T\n正文 `DSH_HOME` 和 `EPERM`\nDSH_HOME EPERM\n别名");
    }

    #[test]
    fn 索引文本一变指纹就变() {
        // ⚠️ 这条是 backfill 的核心判据：文本口径改了、指纹没改，体检就失效
        let a = index_text("T", "正文", &["x".into()]);
        let b = index_text("T", "正文", &["y".into()]);
        assert_ne!(hash_index_text(&a), hash_index_text(&b));
        assert_eq!(hash_index_text(&a), hash_index_text(&index_text("T", "正文", &["x".into()])));
    }

    #[test]
    fn body_只认严格等于_true() {
        // `body.x === true` —— 字符串 "true" / 数字 1 都不算
        let (o, _) = BackfillOpts::from_body(&json!({}));
        assert!(!o.force && !o.dry_run && !o.include_always && !o.include_pool);
        assert_eq!(o.domain, "memory");
        assert_eq!(o.limit, 0);
        let (o2, _) = BackfillOpts::from_body(&json!({"force": "true", "dryRun": 1}));
        assert!(!o2.force, "字符串 \"true\" 不该当成开了 force");
        assert!(!o2.dry_run, "数字 1 不该当成开了 dryRun");
        let (o3, _) = BackfillOpts::from_body(&json!({"force": true, "domain": "handover", "limit": 5}));
        assert!(o3.force);
        assert_eq!(o3.domain, "handover");
        assert_eq!(o3.limit, 5);
    }

    fn memdb() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE items (id INTEGER PRIMARY KEY, title TEXT, body TEXT, summary TEXT,
                aliases TEXT, status TEXT DEFAULT 'active', domain TEXT DEFAULT 'memory',
                inject_kind TEXT DEFAULT 'none', origin TEXT);
             CREATE TABLE vectors (item_id INTEGER PRIMARY KEY, dim INTEGER, vec BLOB, text_hash TEXT);
             CREATE TABLE events (id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER, type TEXT, payload TEXT);",
        )
        .unwrap();
        c
    }

    #[test]
    fn 默认不碰竞争档和人设卡() {
        // ⚠️ 池子建向量＝给检索池灌过期快照；人设卡每轮注入，进检索就是噪音
        let db = memdb();
        db.execute(
            "INSERT INTO items (id,title,body,aliases) VALUES (1,'普通','正文','[]')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO items (id,title,body,aliases,inject_kind) VALUES (2,'人设','正文','[]','always')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO items (id,title,body,aliases,origin) VALUES (3,'池子','正文','[]','pool')",
            [],
        )
        .unwrap();
        let opts = BackfillOpts {
            dry_run: true, // 只看候选，不真算（不碰 ONNX）
            ..Default::default()
        };
        let r = backfill_vectors(&db, &opts, std::path::Path::new("."), std::path::Path::new(".")).unwrap();
        assert_eq!(r["candidates"], 1, "候选里混进了人设卡/池子：{r}");
        assert_eq!(r["skippedAlways"], 1);
        assert_eq!(r["skippedPool"], 1);
        // 打开开关就带上
        let opts2 = BackfillOpts {
            dry_run: true,
            include_always: true,
            include_pool: true,
            ..Default::default()
        };
        let r2 = backfill_vectors(&db, &opts2, std::path::Path::new("."), std::path::Path::new(".")).unwrap();
        assert_eq!(r2["candidates"], 3);
        assert_eq!(r2["skippedAlways"], 0, "打开后不该再报跳过数");
    }

    #[test]
    fn force_会重算已有向量的条目() {
        let db = memdb();
        db.execute("INSERT INTO items (id,title,body,aliases) VALUES (1,'有向量','正文','[]')", []).unwrap();
        db.execute("INSERT INTO items (id,title,body,aliases) VALUES (2,'没向量','正文','[]')", []).unwrap();
        db.execute("INSERT INTO vectors (item_id,dim,vec) VALUES (1,1,x'00000000')", []).unwrap();
        let base = BackfillOpts { dry_run: true, ..Default::default() };
        let r = backfill_vectors(&db, &base, std::path::Path::new("."), std::path::Path::new(".")).unwrap();
        assert_eq!(r["candidates"], 1, "默认只补缺的");
        let forced = BackfillOpts { dry_run: true, force: true, ..Default::default() };
        let r2 = backfill_vectors(&db, &forced, std::path::Path::new("."), std::path::Path::new(".")).unwrap();
        assert_eq!(r2["candidates"], 2, "force 应当连已有向量的一起算");
    }

    #[test]
    fn 按域筛且归档不算() {
        let db = memdb();
        db.execute("INSERT INTO items (id,title,body,aliases,domain) VALUES (1,'记忆','正文','[]','memory')", []).unwrap();
        db.execute("INSERT INTO items (id,title,body,aliases,status) VALUES (2,'归档','正文','[]','archived')", []).unwrap();
        let opts = BackfillOpts { dry_run: true, ..Default::default() };
        let r = backfill_vectors(&db, &opts, std::path::Path::new("."), std::path::Path::new(".")).unwrap();
        assert_eq!(r["candidates"], 1, "归档条目不该进候选：{r}");
        // domain=all 走同一条连接，全部都要（除归档）
        let all = BackfillOpts { dry_run: true, domain: "all".into(), ..Default::default() };
        let r2 = backfill_vectors(&db, &all, std::path::Path::new("."), std::path::Path::new(".")).unwrap();
        assert_eq!(r2["candidates"], 1);
    }

    #[test]
    fn 干跑一条都不写() {
        let db = memdb();
        db.execute("INSERT INTO items (id,title,body,aliases) VALUES (1,'T','正文','[]')", []).unwrap();
        let opts = BackfillOpts { dry_run: true, ..Default::default() };
        let r = backfill_vectors(&db, &opts, std::path::Path::new("."), std::path::Path::new(".")).unwrap();
        let n: i64 = db.query_row("SELECT COUNT(*) FROM vectors", [], |x| x.get(0)).unwrap();
        assert_eq!(n, 0, "dryRun 写了库");
        assert_eq!(r["done"], 0);
        assert_eq!(r["dryRun"], true);
        assert!(r.get("remaining").is_none(), "干跑时不该有 remaining（正本提前 return）");
    }

    #[test]
    fn put_vector_是_update_first且不抹掉指纹() {
        let db = memdb();
        db.execute("INSERT INTO vectors (item_id,dim,vec,text_hash) VALUES (7,2,x'0000000000000000','abc')", []).unwrap();
        // 传 None ⇒ 保持原指纹（COALESCE 语义）
        put_vector(&db, 7, &[1.0, 0.0], None).unwrap();
        let h: Option<String> = db
            .query_row("SELECT text_hash FROM vectors WHERE item_id=7", [], |r| r.get(0))
            .unwrap();
        assert_eq!(h.as_deref(), Some("abc"), "传 None 把指纹抹掉了");
        let dim: i64 = db.query_row("SELECT dim FROM vectors WHERE item_id=7", [], |r| r.get(0)).unwrap();
        assert_eq!(dim, 2);
        // 传新值就换掉
        put_vector(&db, 7, &[1.0, 0.0], Some("def")).unwrap();
        let h2: Option<String> = db
            .query_row("SELECT text_hash FROM vectors WHERE item_id=7", [], |r| r.get(0))
            .unwrap();
        assert_eq!(h2.as_deref(), Some("def"));
        // 不存在就插
        put_vector(&db, 8, &[0.5], Some("x")).unwrap();
        let n: i64 = db.query_row("SELECT COUNT(*) FROM vectors", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 2);
    }

    #[test]
    fn backfill_的库选错就是零条() {
        // ⚠️ 把这条钉死：正本 2026-11-19 那次翻车正是"在主库里找交接"，
        //    回执 `candidates:0` 看着像"都算过了"。这里验证判据真能区分。
        let main = memdb();
        let ho = memdb();
        main.execute("INSERT INTO items (id,title,body,aliases,domain) VALUES (1,'记忆','正文','[]','memory')", []).unwrap();
        ho.execute("INSERT INTO items (id,title,body,aliases,domain) VALUES (2,'交接','正文','[]','handover')", []).unwrap();
        let opts = BackfillOpts { dry_run: true, domain: "handover".into(), ..Default::default() };
        // 正确：用交接库的连接 ⇒ 有候选
        let ok = backfill_vectors(&ho, &opts, std::path::Path::new("."), std::path::Path::new(".")).unwrap();
        assert_eq!(ok["candidates"], 1, "交接库里应当找到 1 条");
        // 错误：用主库的连接 ⇒ 0 条（正是正本那次被骗的情形）
        let bad = backfill_vectors(&main, &opts, std::path::Path::new("."), std::path::Path::new(".")).unwrap();
        assert_eq!(bad["candidates"], 0, "这条测试要证明「选错库会静默得 0」确实存在");
    }

    #[test]
    fn reload_文案逐字照抄() {
        let (code, body) = handle_reload();
        assert_eq!(code, 200);
        assert_eq!(body["ok"], true);
        assert_eq!(body["msg"], "缓存已清，下次检索重建", "文案改了前端就认不出来");
    }

    #[test]
    fn try_embed_跳过竞争档与永久层并支持静态层即时补向量() {
        let db = memdb();
        db.execute("INSERT INTO items (id,title,body,aliases,domain,origin) VALUES (1,'池子','正文','[]','memory','pool')", []).unwrap();
        db.execute("INSERT INTO items (id,title,body,aliases,domain,inject_kind) VALUES (2,'永久','正文','[]','memory','always')", []).unwrap();
        db.execute("INSERT INTO items (id,title,body,aliases,domain) VALUES (3,'交接','正文','[]','handover')", []).unwrap();
        db.execute("INSERT INTO items (id,title,body,aliases,domain,status) VALUES (4,'归档','正文','[]','memory','archived')", []).unwrap();
        db.execute("INSERT INTO items (id,title,body,aliases,domain) VALUES (5,'静态记忆','实时写入顺手补向量','[]','memory')", []).unwrap();

        let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
        let models_root = repo_root.join("local").join("models");

        assert!(!try_embed_static_item(&db, 1, repo_root, &models_root), "竞争档绝不进向量");
        assert!(!try_embed_static_item(&db, 2, repo_root, &models_root), "永久层绝不进向量");
        assert!(!try_embed_static_item(&db, 3, repo_root, &models_root), "交接绝不进向量");
        assert!(!try_embed_static_item(&db, 4, repo_root, &models_root), "归档绝不进向量");

        if cfg!(feature = "onnx") && models_root.join("bge-small-zh-v1.5/onnx/model_quantized.onnx").exists() && models_root.join("onnxruntime.dll").exists() {
            assert!(try_embed_static_item(&db, 5, repo_root, &models_root), "静态层应实时落库向量");
            let dim: i64 = db.query_row("SELECT dim FROM vectors WHERE item_id=5", [], |r| r.get(0)).unwrap();
            assert_eq!(dim, 512);
        } else {
            // 未开 onnx 或无模型时，安全静默跳过且不报错
            assert!(!try_embed_static_item(&db, 5, repo_root, &models_root));
        }
        let pool_cnt: i64 = db.query_row("SELECT COUNT(*) FROM vectors WHERE item_id IN (1,2,3,4)", [], |r| r.get(0)).unwrap();
        assert_eq!(pool_cnt, 0);
    }

    /// 2026-12-17 L2：拆分后的「锁外编码 + 指纹核对写回」三段。
    /// 关键断言：编码用的是旧文本 ⇒ 期间条目被改了 ⇒ store_prepared_embed 必须拒绝写回，
    /// 不能把旧文本的向量贴到新文本上，也不覆盖别人写入的新向量。
    #[test]
    fn prepared_embed_discards_stale_vector_when_text_changed_meanwhile() {
        let db = memdb();
        db.execute("INSERT INTO items (id,title,body,aliases,domain) VALUES (9,'旧标题','旧正文内容足够长','[]','memory')", []).unwrap();
        // ① 锁内准备（旧文本指纹）
        let (text, stale_hash) = prepare_embed_static_item(&db, 9).expect("应能准备静态层向量");
        assert!(text.contains("旧正文"));
        // ② 模拟编码期间别人改了这条（新版本）
        db.execute("UPDATE items SET body='新正文内容足够长' WHERE id=9", []).unwrap();
        // ③ 旧编码回来写：指纹不一致 ⇒ 拒绝
        let wrote = store_prepared_embed(&db, 9, &[0.25f32, 0.75f32], &stale_hash);
        assert!(!wrote, "旧文本指纹必须被拒绝，不能把旧向量贴到新正文上");
        let n: i64 = db.query_row("SELECT COUNT(*) FROM vectors WHERE item_id=9", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "拒绝写回时 vectors 不该出现这条");
        // ④ 重新准备（新文本）后用新指纹写 ⇒ 成功
        let (_, fresh_hash) = prepare_embed_static_item(&db, 9).expect("新文本仍可准备");
        assert_ne!(fresh_hash, stale_hash, "正文变了指纹必须变");
        assert!(store_prepared_embed(&db, 9, &[0.25f32, 0.75f32], &fresh_hash), "新指纹应能写回");
        let n2: i64 = db.query_row("SELECT COUNT(*) FROM vectors WHERE item_id=9", [], |r| r.get(0)).unwrap();
        assert_eq!(n2, 1);
    }

    /// 2026-12-17 L2：handover / 池子 / 永久层 / 归档 在 prepare 阶段就被四层边界挡掉（不进向量，也不编码）。
    #[test]
    fn prepared_embed_respects_layer_boundaries() {
        let db = memdb();
        db.execute("INSERT INTO items (id,title,body,aliases,domain,origin) VALUES (11,'池子','正文','[]','memory','pool')", []).unwrap();
        db.execute("INSERT INTO items (id,title,body,aliases,domain,inject_kind) VALUES (12,'永久','正文','[]','memory','always')", []).unwrap();
        db.execute("INSERT INTO items (id,title,body,aliases,domain) VALUES (13,'交接','正文','[]','handover')", []).unwrap();
        db.execute("INSERT INTO items (id,title,body,aliases,domain,status) VALUES (14,'归档','正文','[]','memory','archived')", []).unwrap();
        db.execute("INSERT INTO items (id,title,body,aliases,domain) VALUES (15,'静态记忆','正文','[]','memory')", []).unwrap();
        for id in [11, 12, 13, 14] {
            assert!(prepare_embed_static_item(&db, id).is_none(), "id={id} 不该进向量（四层边界）");
        }
        assert!(prepare_embed_static_item(&db, 15).is_some(), "静态层应可准备向量");
    }
}
