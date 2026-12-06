use chrono::{NaiveDate, Utc};
use console_shared::store::{read_json_value, write_json_atomic};
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeenItem {
    pub bvid: String,
    #[serde(default)]
    pub title: String,
    pub at: i64,
    #[serde(default)]
    pub score: f64,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub duration: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProfile {
    #[serde(default)]
    pub keywords: BTreeMap<String, f64>,
    pub updated_at: Option<i64>,
    #[serde(default)]
    pub note: String,
}

pub fn agent_dir(data_dir: &Path, agent_id: &str) -> Result<PathBuf, String> {
    let id = agent_id.trim();
    if id.is_empty() {
        return Err("agentId 不能为空（三个人的记录必须分开，不能共用一个目录）".into());
    }
    if id.len() > 32
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(format!(
            "agentId 不合法：{id}（只允许字母数字下划线连字符，最多 32 字）"
        ));
    }
    let d = data_dir.join("agents").join(id);
    fs::create_dir_all(&d).map_err(|e| e.to_string())?;
    Ok(d)
}

pub fn load_seen(data_dir: &Path, agent_id: &str) -> Result<Vec<SeenItem>, String> {
    let d = agent_dir(data_dir, agent_id)?;
    let Some(v) = read_json_value(&d.join("seen.json")) else {
        return Ok(Vec::new());
    };
    Ok(v.get("items")
        .and_then(|x| serde_json::from_value::<Vec<SeenItem>>(x.clone()).ok())
        .unwrap_or_default())
}

pub fn mark_seen(data_dir: &Path, agent_id: &str, entry: &Value) -> Result<Value, String> {
    let bvid = entry.get("bvid").and_then(|v| v.as_str()).unwrap_or("").trim();
    if bvid.is_empty() {
        return Err("记看片记录必须给 bvid".into());
    }
    let mut items = load_seen(data_dir, agent_id)?;
    let rec = SeenItem {
        bvid: bvid.to_string(),
        title: entry.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        at: entry
            .get("at")
            .and_then(|v| v.as_i64())
            .unwrap_or_else(|| Utc::now().timestamp_millis()),
        score: entry.get("score").and_then(|v| v.as_f64()).unwrap_or(0.0),
        note: entry.get("note").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        tags: entry
            .get("tags")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default(),
        duration: entry.get("duration").and_then(|v| v.as_i64()).unwrap_or(0),
    };
    let replaced = if let Some(pos) = items.iter().position(|x| x.bvid == bvid) {
        items[pos] = rec;
        true
    } else {
        items.push(rec);
        false
    };
    if items.len() > 2000 {
        let drop = items.len() - 2000;
        items.drain(0..drop);
    }
    let d = agent_dir(data_dir, agent_id)?;
    write_json_atomic(&d.join("seen.json"), &json!({ "items": items })).map_err(|e| e.to_string())?;
    Ok(json!({ "ok": true, "bvid": bvid, "total": items.len(), "replaced": replaced }))
}

pub fn has_seen(data_dir: &Path, agent_id: &str, bvid: &str) -> Result<bool, String> {
    Ok(load_seen(data_dir, agent_id)?.iter().any(|x| x.bvid == bvid))
}

pub fn list_seen(data_dir: &Path, agent_id: &str, limit: usize) -> Result<Value, String> {
    let mut items = load_seen(data_dir, agent_id)?;
    items.sort_by(|a, b| b.at.cmp(&a.at));
    let count = items.len();
    items.truncate(limit.max(1));
    Ok(json!({ "ok": true, "agentId": agent_id, "count": count, "items": items }))
}

pub fn load_profile(data_dir: &Path, agent_id: &str) -> Result<AgentProfile, String> {
    let d = agent_dir(data_dir, agent_id)?;
    let Some(v) = read_json_value(&d.join("profile.json")) else {
        return Ok(AgentProfile::default());
    };
    Ok(serde_json::from_value(v).unwrap_or_default())
}

pub fn update_profile(
    data_dir: &Path,
    agent_id: &str,
    keywords: Option<&Value>,
    note: Option<&str>,
) -> Result<Value, String> {
    let mut cur = load_profile(data_dir, agent_id)?;
    if let Some(obj) = keywords.and_then(|v| v.as_object()) {
        for (k, v) in obj {
            if let Some(delta) = v.as_f64() {
                if !k.is_empty() && delta.is_finite() {
                    let prev = cur.keywords.get(k).copied().unwrap_or(0.0);
                    let next = ((prev + delta) * 100.0).round() / 100.0;
                    if next == 0.0 {
                        cur.keywords.remove(k);
                    } else {
                        cur.keywords.insert(k.clone(), next);
                    }
                }
            }
        }
    }
    if let Some(n) = note {
        cur.note = n.to_string();
    }
    cur.updated_at = Some(Utc::now().timestamp_millis());
    let d = agent_dir(data_dir, agent_id)?;
    write_json_atomic(&d.join("profile.json"), &cur).map_err(|e| e.to_string())?;
    Ok(json!({ "ok": true, "agentId": agent_id, "profile": cur }))
}

/// Strict calendar date validation (rejects path traversal like `../../evil` and fake dates like `2026-13-45`).
pub fn normalize_digest_date(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.len() != 10 {
        return None;
    }
    let parsed = NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()?;
    let formatted = parsed.format("%Y-%m-%d").to_string();
    if formatted == s {
        Some(formatted)
    } else {
        None
    }
}

pub fn write_digest(
    data_dir: &Path,
    agent_id: &str,
    date: Option<&str>,
    items: Option<&[Value]>,
    header: Option<&str>,
) -> Result<Value, String> {
    let base = agent_dir(data_dir, agent_id)?;
    let raw_date = match date.map(str::trim).filter(|s| !s.is_empty()) {
        Some(d) => d.to_string(),
        None => Utc::now().format("%Y-%m-%d").to_string(),
    };
    let Some(day) = normalize_digest_date(&raw_date) else {
        return Ok(json!({
            "ok": false,
            "agentId": agent_id,
            "error": format!("日报日期不合法：{raw_date:?}（只接受真实存在的 YYYY-MM-DD，如 2026-12-05）")
        }));
    };

    let dir = base.join("digest");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let file = dir.join(format!("{day}.md"));

    let list = items.unwrap_or(&[]);
    let mut lines = vec![
        header
            .map(String::from)
            .unwrap_or_else(|| format!("# {agent_id} 的 {day} B站日报")),
        String::new(),
        format!("共 {} 条", list.len()),
        String::new(),
    ];
    for it in list {
        let bvid = it.get("bvid").and_then(|v| v.as_str()).unwrap_or("(无 BV 号)");
        lines.push(format!("### {bvid}"));
        if let Some(t) = it.get("title").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            lines.push(format!("- 标题：{t}"));
        }
        if let Some(sc) = it.get("score").and_then(|v| v.as_f64()) {
            lines.push(format!("- 评分：{sc}/5"));
        }
        if let Some(w) = it.get("why").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            lines.push(format!("- 为什么值得：{w}"));
        }
        if let Some(n) = it.get("note").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            lines.push(format!("- 我的一句话：{n}"));
        }
        lines.push(String::new());
    }
    let rnd: u32 = rand::thread_rng().gen();
    let tmp = dir.join(format!("{day}.md.tmp-{}-{rnd:08x}", std::process::id()));
    {
        let mut f = File::create(&tmp).map_err(|e| e.to_string())?;
        f.write_all(lines.join("\n").as_bytes()).map_err(|e| e.to_string())?;
        let _ = f.sync_all();
    }
    if let Err(e) = fs::rename(&tmp, &file) {
        let _ = fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    Ok(json!({
        "ok": true,
        "agentId": agent_id,
        "date": day,
        "path": file.to_string_lossy(),
        "count": list.len(),
    }))
}

pub fn list_digests(data_dir: &Path, agent_id: &str) -> Result<Value, String> {
    let base = agent_dir(data_dir, agent_id)?;
    let dir = base.join("digest");
    if !dir.exists() {
        return Ok(json!({ "ok": true, "agentId": agent_id, "days": [] }));
    }
    let mut days = Vec::new();
    if let Ok(entries) = fs::read_dir(&dir) {
        for e in entries.flatten() {
            if let Some(name) = e.file_name().to_str() {
                if let Some(stem) = name.strip_suffix(".md") {
                    if normalize_digest_date(stem).as_deref() == Some(stem) {
                        days.push(stem.to_string());
                    }
                }
            }
        }
    }
    days.sort();
    days.reverse();
    Ok(json!({ "ok": true, "agentId": agent_id, "days": days }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn digest_rejects_traversal_and_invalid_dates() {
        let tmp = TempDir::new().unwrap();
        let r1 = write_digest(tmp.path(), "fish", Some("../../evil"), None, None).unwrap();
        assert_eq!(r1["ok"], false);
        let r2 = write_digest(tmp.path(), "fish", Some("2026-02-30"), None, None).unwrap();
        assert_eq!(r2["ok"], false);
        let r3 = write_digest(tmp.path(), "fish", Some("2026-12-05"), None, None).unwrap();
        assert_eq!(r3["ok"], true);
    }
}
