//! `/remember`、`/save`、`/write` 的补齐逻辑（正本：旧 Node `lib/remember.mjs` + `lib/write.mjs`）。
//!
//! ⚠️ 2026-12-14 补：Rust 重写把旧版 `/remember` 的「向量判重 → 自动并回」「近邻提示」
//!    「类目跟随最近邻」这三层整个丢了，`/save` 也退化成纯 INSERT（旧版是 upsert-by-rel +
//!    dryRun + 自动摘要/关键词），`/write` 按路径填表整套没迁。这里按旧实现逐条搬回。
//!
//! 阈值与旧版一致（`lib/remember.mjs` 顶部）：
//!   - `MERGE_AT = 0.86`：余弦 ≥ 此值 ⇒ 不新建，把正文追加并回已有条目（memory 域且未显式给
//!     category、未带 force 时才并）。
//!   - `NEAR_WARN_AT = 0.72`：余弦 ≥ 此值 ⇒ 可作为「跟随类目」的近邻，并在回执里提示近邻。
//!
//! ⚠️ 判重检索必须按本条自己的域过滤（旧版 2026-11-02 修的真漏洞），交接域一律不并
//!    （旧版 2026-11-19 修：两场交接越像越该是两条）。

use crate::domain::{domain_of_category, handover_category, handover_workspace_label};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::Path;

pub const MERGE_AT: f64 = 0.86;
pub const NEAR_WARN_AT: f64 = 0.72;
pub const HO_MARK: &str = "给下一个我：开机后先按这份交接";

/// 候选近邻（与旧 `searchVector` 返回字段对齐的最小集）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct Near {
    pub id: i64,
    pub title: String,
    pub category: String,
    pub domain: String,
    pub score: f64,
}

fn round3(s: f64) -> f64 {
    (s * 1000.0).round() / 1000.0
}

/// 同域向量近邻（top_k）。编码器不可用时返回空（旧版 `searchVector` 的 `try{embed}catch{return []}`）。
///
/// 排序照旧版：先按分数降序，再 `applySupersededRank` —— active 在前、superseded 在后
/// （两者各自按分数降序）；archived 与 pool 不进候选。
pub fn near_neighbors(
    db: &Connection,
    data_root: &Path,
    models_root: &Path,
    text: &str,
    domain: &str,
    top_k: usize,
) -> Vec<Near> {
    let Ok(qv) = crate::encoder::encode(data_root, models_root, text) else {
        return Vec::new();
    };
    near_neighbors_with_vec(db, &qv, domain, top_k)
}

pub fn near_neighbors_with_vec(
    db: &Connection,
    qv: &[f32],
    domain: &str,
    top_k: usize,
) -> Vec<Near> {
    let Ok(mut stmt) = db.prepare(
        "SELECT v.item_id, COALESCE(i.title,''), COALESCE(i.category,''), COALESCE(i.status,'active'), v.vec
         FROM vectors v JOIN items i ON i.id = v.item_id
         WHERE i.status != 'archived' AND COALESCE(i.origin,'') <> 'pool'
           AND COALESCE(i.domain,'memory') = ?1",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(params![domain], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Vec<u8>>(4)?,
        ))
    }) else {
        return Vec::new();
    };
    let mut active: Vec<Near> = Vec::new();
    let mut old: Vec<Near> = Vec::new();
    for r in rows.flatten() {
        let (id, title, category, status, blob) = r;
        let Some(vec) = crate::vector::blob_to_vec(&blob) else { continue };
        if vec.len() != qv.len() {
            continue;
        }
        let s = crate::vector::cosine(&qv, &vec) as f64;
        let n = Near { id, title, category, domain: domain.to_string(), score: round3(s) };
        if status == "superseded" {
            old.push(n);
        } else {
            active.push(n);
        }
    }
    active.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    old.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    let mut out = active;
    out.append(&mut old);
    out.truncate(top_k);
    out
}

pub fn near_to_json(near: &[Near]) -> Value {
    Value::Array(
        near.iter()
            .map(|n| {
                json!({
                    "id": n.id,
                    "title": n.title,
                    "category": n.category,
                    "domain": n.domain,
                    "score": n.score,
                })
            })
            .collect(),
    )
}

/// 依据旧 `remember.mjs` ② 的规则决定类目。
///
/// 返回 `(category, decidedBy)`。`explicit` 已由调用方做过域一致性校验。
///   - 显式给了 category ⇒ 直接用（decidedBy = "explicit"）
///   - 近邻够近（≥ NEAR_WARN_AT）且同域、且类目存在：
///       · memory 域 ⇒ 跟近邻类目
///       · handover 域 ⇒ 仅当「本条带了工作区且与近邻工作区同类」才跟，否则按本条工作区定
///   - 其它 ⇒ 本域兜底（memory → 方法论；handover → 交接\<workspace|未分类>）
pub fn choose_category(
    explicit: Option<&str>,
    domain: &str,
    workspace: Option<&str>,
    top: Option<&Near>,
    cat_exists: &dyn Fn(&str) -> bool,
) -> (String, String) {
    if let Some(c) = explicit.filter(|s| !s.trim().is_empty()) {
        return (c.to_string(), "explicit".to_string());
    }
    let fallback = || {
        if domain == "handover" {
            handover_category(workspace)
        } else {
            "方法论".to_string()
        }
    };
    if let Some(t) = top {
        if t.score >= NEAR_WARN_AT {
            let top_domain = domain_of_category(&t.category);
            if top_domain == domain && cat_exists(&t.category) {
                if domain == "handover" {
                    let near_ws = handover_workspace_from_category(&t.category);
                    let want_ws = workspace.unwrap_or("").trim();
                    let same = !want_ws.is_empty()
                        && handover_workspace_label(&near_ws) == handover_workspace_label(want_ws);
                    if same {
                        return (t.category.clone(), format!("near id={} @{}", t.id, t.score));
                    }
                    return (
                        handover_category(Some(want_ws)),
                        format!(
                            "近邻 id={} @{} 在别的工作区（{}），按本条工作区定",
                            t.id, t.score, near_ws
                        ),
                    );
                }
                return (t.category.clone(), format!("near id={} @{}", t.id, t.score));
            }
            // 近邻属于另一个域：不跟它的类目，走本域兜底
            return (
                fallback(),
                format!(
                    "跨域不跟（近邻 id={} 是 {} 域的 {}），按本域兜底",
                    t.id, top_domain, t.category
                ),
            );
        }
        return (
            fallback(),
            format!("fallback（最高近邻 {} < {}）", t.score, NEAR_WARN_AT),
        );
    }
    (fallback(), "fallback（无近邻）".to_string())
}

/// `handoverWorkspace({category})` 的简化：从 `交接\<工作区>` 类目里取工作区名。
pub fn handover_workspace_from_category(category: &str) -> String {
    for sep in ['\\', '/'] {
        let prefix = format!("交接{sep}");
        if let Some(rest) = category.strip_prefix(&prefix) {
            if !rest.trim().is_empty() {
                return rest.trim().to_string();
            }
        }
    }
    "未分类".to_string()
}

/// `catExists(db, name)`：类目是否已经在库里出现过（旧版按 items.category 计数判断）。
pub fn category_exists(db: &Connection, name: &str) -> bool {
    db.query_row(
        "SELECT COUNT(*) FROM categories WHERE name = ?",
        params![name],
        |r| r.get::<_, i64>(0),
    )
    .unwrap_or(0)
        > 0
        || db
            .query_row(
                "SELECT COUNT(*) FROM items WHERE category = ?",
                params![name],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            > 0
}

/// 旧 `extractFields` + `makeSummaryHead` 的轻量等价：没传 summary 时从正文挑第一句作摘要，
/// 用反引号里的短词作为关键词候选；没传 summaryHead 时从摘要裁 40 字左右。
pub fn derive_fields(text: &str, summary: Option<&str>) -> (String, Vec<String>, String) {
    let lead = if let Some(s) = summary.filter(|s| !s.trim().is_empty()) {
        s.trim().to_string()
    } else {
        let mut lead = String::new();
        for raw in text.lines() {
            let l = raw.trim();
            if l.is_empty() || l.starts_with('#') || l.starts_with('>') || l.starts_with("[[") {
                continue;
            }
            if l.starts_with('-') || l.starts_with('*') || l.starts_with('|') {
                continue;
            }
            if l.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) && l.contains('.') {
                continue;
            }
            lead = l.replace("**", "");
            break;
        }
        if lead.is_empty() {
            for raw in text.lines() {
                let l = raw.trim();
                if l.is_empty() || l.starts_with('#') || l.starts_with('>') || l.starts_with("[[") {
                    continue;
                }
                lead = l.trim_start_matches(['-', '*']).trim().replace("**", "");
                break;
            }
        }
        lead
    };
    let mut kws: Vec<String> = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            if let Some(rel_end) = text[i + 1..].find('`') {
                let inner = &text[i + 1..i + 1 + rel_end];
                if inner.len() >= 2 && inner.len() <= 24 && !inner.starts_with("http") && !inner.contains('\n') {
                    if !kws.contains(&inner.to_string()) {
                        kws.push(inner.to_string());
                    }
                }
                i = i + 1 + rel_end + 1;
                continue;
            }
        }
        i += 1;
    }
    kws.truncate(12);
    let head = make_summary_head(&lead, 40);
    (lead.chars().take(160).collect(), kws, head)
}

pub fn make_summary_head(summary: &str, max_len: usize) -> String {
    let s: String = summary.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.is_empty() {
        return String::new();
    }
    let seps = ['，', '。', '；', ';', '！', '!', '？', '?', '\n', '：'];
    let parts: Vec<&str> = s.split(&seps[..]).collect();
    let mut head = parts.first().map(|p| p.trim()).unwrap_or("").to_string();
    for k in 1..parts.len() {
        if head.chars().count() >= 20 {
            break;
        }
        let next = parts[k].trim();
        if next.is_empty() {
            continue;
        }
        head = if head.is_empty() { next.to_string() } else { format!("{head}，{next}") };
        if head.chars().count() > max_len {
            break;
        }
    }
    if head.chars().count() <= max_len {
        return head;
    }
    let seg: String = head.chars().take(max_len).collect();
    let p = ['：', '、', '（', '／', ' ']
        .iter()
        .filter_map(|ch| seg.rfind(*ch))
        .max()
        .unwrap_or(0);
    if p >= (max_len as f64 * 0.6).floor() as usize {
        seg[..p].to_string()
    } else {
        seg
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn category_follows_close_neighbor_in_same_domain() {
        let top = Near { id: 9, title: "t".into(), category: "外部工具\\Blender".into(), domain: "memory".into(), score: 0.8 };
        let (c, by) = choose_category(None, "memory", None, Some(&top), &|_| true);
        assert_eq!(c, "外部工具\\Blender");
        assert!(by.starts_with("near id=9"));
    }

    #[test]
    fn category_fallback_when_no_close_neighbor() {
        let top = Near { id: 9, title: "t".into(), category: "外部工具\\Blender".into(), domain: "memory".into(), score: 0.5 };
        let (c, _) = choose_category(None, "memory", None, Some(&top), &|_| true);
        assert_eq!(c, "方法论");
    }

    #[test]
    fn category_does_not_follow_cross_domain_neighbor() {
        let top = Near { id: 9, title: "t".into(), category: "交接\\proj".into(), domain: "memory".into(), score: 0.9 };
        let (c, by) = choose_category(None, "memory", None, Some(&top), &|_| true);
        assert_eq!(c, "方法论");
        assert!(by.contains("跨域不跟"));
    }

    #[test]
    fn handover_category_requires_same_workspace() {
        let top = Near { id: 9, title: "t".into(), category: "交接\\projA".into(), domain: "handover".into(), score: 0.9 };
        let (c, _) = choose_category(None, "handover", Some(r"D:\work\projB"), Some(&top), &|_| true);
        assert_eq!(c, "交接\\projB");
        let (c2, _) = choose_category(None, "handover", Some(r"D:\work\projA"), Some(&top), &|_| true);
        assert_eq!(c2, "交接\\projA");
        let (c3, _) = choose_category(None, "handover", None, Some(&top), &|_| true);
        assert_eq!(c3, "交接\\未分类");
    }

    #[test]
    fn explicit_category_wins() {
        let top = Near { id: 9, title: "t".into(), category: "A".into(), domain: "memory".into(), score: 0.99 };
        let (c, by) = choose_category(Some("B"), "memory", None, Some(&top), &|_| true);
        assert_eq!((c.as_str(), by.as_str()), ("B", "explicit"));
    }

    #[test]
    fn derive_fields_extracts_backtick_keywords() {
        let (sum, kws, head) = derive_fields("这是一句摘要。还有更多内容。\n用 `abc` 和 `def` 测试", Some("这是一句摘要。还有更多内容。"));
        assert!(sum.starts_with("这是一句摘要"));
        assert_eq!(kws, vec!["abc".to_string(), "def".to_string()]);
        assert!(!head.is_empty());
        let (lead, _, _) = derive_fields("## 标题\n第一行正文内容，后面还有。", None);
        assert_eq!(lead, "第一行正文内容，后面还有。");
    }
}
