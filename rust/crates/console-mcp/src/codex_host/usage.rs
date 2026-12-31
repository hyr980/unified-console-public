//! Codex offline token usage & live context snapshot reporter
//! (mirrors `host/codex/lib/usage-reporter.mjs` & `shared/usage-client.mjs`).

use super::config::CodexConfig;
use chrono::{DateTime, Datelike, Local, TimeZone, Utc};
use console_shared::store::write_json_atomic;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

const CACHE_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct UsageCache {
    version: u32,
    files: HashMap<String, CachedRollout>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedRollout {
    sig: String,
    #[serde(rename = "sessionId")]
    session_id: String,
    #[serde(rename = "maxTotal")]
    max_total: i64,
    #[serde(rename = "dayPoints")]
    day_points: Vec<(String, i64)>,
}

#[derive(Debug, Clone)]
pub struct ContextUsage {
    pub used_tokens: i64,
    pub context_window: i64,
}

pub fn read_context_usage(path: &Path) -> Option<ContextUsage> {
    let mut file = File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    let length = size.min(1024 * 1024);
    file.seek(SeekFrom::Start(size - length)).ok()?;
    let mut bytes = Vec::with_capacity(length as usize);
    file.take(length).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    for line in text.split('\n').rev() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if event.get("type").and_then(Value::as_str) == Some("compacted")
            || event
                .get("payload")
                .and_then(|p| p.get("type"))
                .and_then(Value::as_str)
                == Some("context_compacted")
        {
            return None;
        }
        if event
            .get("payload")
            .and_then(|p| p.get("type"))
            .and_then(Value::as_str)
            != Some("token_count")
        {
            continue;
        }
        let Some(info) = event.get("payload").and_then(|p| p.get("info")) else {
            continue;
        };
        let input = info
            .get("last_token_usage")
            .and_then(|u| u.get("input_tokens"))
            .and_then(Value::as_i64)?;
        let output = info
            .get("last_token_usage")
            .and_then(|u| u.get("output_tokens"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let window = info.get("model_context_window").and_then(Value::as_i64)?;
        if window <= 0 {
            return None;
        }
        return Some(ContextUsage {
            used_tokens: input.saturating_add(output),
            context_window: window,
        });
    }
    None
}

fn parse_timestamp_ms(val: Option<&Value>) -> Option<i64> {
    let v = val?;
    if let Some(n) = v.as_f64() {
        if n.is_finite() && n > 0.0 {
            return Some(if n < 1e12 {
                (n * 1000.0).round() as i64
            } else {
                n.round() as i64
            });
        }
    }
    if let Some(s) = v.as_str() {
        let t = s.trim();
        if t.is_empty() {
            return None;
        }
        if let Ok(n) = t.parse::<f64>() {
            if n.is_finite() && n > 0.0 {
                return Some(if n < 1e12 {
                    (n * 1000.0).round() as i64
                } else {
                    n.round() as i64
                });
            }
        }
        if let Ok(dt) = DateTime::parse_from_rfc3339(t) {
            let ms = dt.timestamp_millis();
            return (ms > 0).then_some(ms);
        }
    }
    None
}

fn to_local_iso_date(ms: i64) -> Option<String> {
    if ms <= 0 {
        return None;
    }
    let dt_utc = Utc.timestamp_millis_opt(ms).single()?;
    let local = dt_utc.with_timezone(&Local);
    let y = local.year();
    if !(2000..=2100).contains(&y) {
        return None;
    }
    Some(local.format("%Y-%m-%d").to_string())
}

fn list_rollout_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file() {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default();
                if name.ends_with(".jsonl")
                    || name.ends_with(".jsonl.zst")
                    || name.ends_with(".jsonl.zstd")
                {
                    out.push(path);
                }
            }
        }
    }
    out
}

fn read_rollout_text(path: &Path) -> Option<String> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if name.ends_with(".zst") || name.ends_with(".zstd") {
        let bytes = fs::read(path).ok()?;
        let mut cursor = std::io::Cursor::new(&bytes);
        let mut out = String::new();
        while (cursor.position() as usize) < bytes.len() {
            let mut decoder = match zstd::stream::Decoder::new(&mut cursor) {
                Ok(d) => d,
                Err(_) => break,
            };
            let mut chunk = Vec::new();
            if decoder.read_to_end(&mut chunk).is_err() {
                // Skip truncated trailing frame while preserving complete earlier frames.
                break;
            }
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&String::from_utf8_lossy(&chunk));
            drop(decoder);
        }
        return (!out.is_empty()).then_some(out);
    }
    fs::read_to_string(path).ok()
}

fn parse_rollout_file(path: &Path, rel_key: &str, fallback_mtime_ms: i64) -> Option<(String, i64, Vec<(String, i64)>)> {
    let raw = read_rollout_text(path)?;
    let mut session_id = String::new();
    let mut max_total = 0i64;
    let mut day_max: BTreeMap<String, i64> = BTreeMap::new();
    for line in raw.lines() {
        let t = line.trim_start();
        if !t.starts_with('{') {
            continue;
        }
        let Ok(ev) = serde_json::from_str::<Value>(t) else {
            continue;
        };
        if session_id.is_empty() && ev.get("type").and_then(Value::as_str) == Some("session_meta") {
            let id = ev
                .get("payload")
                .and_then(|p| p.get("id"))
                .or_else(|| ev.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if !id.is_empty() {
                session_id = id.to_string();
            }
        }
        let payload = ev.get("payload");
        if payload.and_then(|p| p.get("type")).and_then(Value::as_str) != Some("token_count") {
            continue;
        }
        let Some(total) = payload
            .and_then(|p| p.get("info"))
            .and_then(|i| i.get("total_token_usage"))
            .and_then(|u| u.get("total_tokens"))
            .and_then(Value::as_i64)
        else {
            continue;
        };
        if total <= 0 {
            continue;
        }
        if total > max_total {
            max_total = total;
        }
        let ts_ms = parse_timestamp_ms(ev.get("timestamp"))
            .or_else(|| parse_timestamp_ms(payload.and_then(|p| p.get("timestamp"))))
            .or_else(|| parse_timestamp_ms(ev.get("time")))
            .unwrap_or(fallback_mtime_ms);
        if let Some(date) = to_local_iso_date(ts_ms) {
            let entry = day_max.entry(date).or_insert(0);
            if total > *entry {
                *entry = total;
            }
        }
    }
    let sid = if session_id.is_empty() {
        rel_key.to_string()
    } else {
        session_id
    };
    Some((sid, max_total, day_max.into_iter().collect()))
}

fn load_cache(path: &Path) -> UsageCache {
    if let Ok(raw) = fs::read_to_string(path) {
        if let Ok(parsed) = serde_json::from_str::<UsageCache>(&raw) {
            if parsed.version == CACHE_VERSION {
                return parsed;
            }
        }
    }
    UsageCache {
        version: CACHE_VERSION,
        files: HashMap::new(),
    }
}

pub fn collect_codex_usage(codex_home: &Path, agent_id: &str, cache_file: Option<&Path>) -> Value {
    let cache = cache_file
        .map(load_cache)
        .unwrap_or(UsageCache {
            version: CACHE_VERSION,
            files: HashMap::new(),
        });
    let mut next_files: HashMap<String, CachedRollout> = HashMap::new();

    for root in [
        codex_home.join("sessions"),
        codex_home.join("archived_sessions"),
    ] {
        for full in list_rollout_files(&root) {
            let rel = full
                .strip_prefix(codex_home)
                .unwrap_or(&full)
                .to_string_lossy()
                .replace('\\', "/");
            let Ok(meta) = fs::metadata(&full) else {
                continue;
            };
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let sig = format!("{mtime_ms}:{}", meta.len());
            if let Some(prev) = cache.files.get(&rel) {
                if prev.sig == sig {
                    next_files.insert(rel, prev.clone());
                    continue;
                }
            }
            if let Some((session_id, max_total, day_points)) = parse_rollout_file(&full, &rel, mtime_ms) {
                next_files.insert(
                    rel,
                    CachedRollout {
                        sig,
                        session_id,
                        max_total,
                        day_points,
                    },
                );
            } else if let Some(prev) = cache.files.get(&rel) {
                next_files.insert(rel, prev.clone());
            }
        }
    }

    if let Some(cf) = cache_file {
        let next_cache = UsageCache {
            version: CACHE_VERSION,
            files: next_files.clone(),
        };
        if let Ok(val) = serde_json::to_value(next_cache) {
            let _ = write_json_atomic(cf, &val);
        }
    }

    // Merge across resumed files by session_id.
    let mut by_session: HashMap<String, (i64, BTreeMap<String, i64>)> = HashMap::new();
    for entry in next_files.into_values() {
        let s = by_session
            .entry(entry.session_id)
            .or_insert_with(|| (0, BTreeMap::new()));
        if entry.max_total > s.0 {
            s.0 = entry.max_total;
        }
        for (date, val) in entry.day_points {
            let e = s.1.entry(date).or_insert(0);
            if val > *e {
                *e = val;
            }
        }
    }

    let mut total_tokens = 0i64;
    let mut day_totals: BTreeMap<String, i64> = BTreeMap::new();
    for (max_total, day_map) in by_session.into_values() {
        total_tokens = total_tokens.saturating_add(max_total);
        let mut prev_cum = 0i64;
        for (date, cum) in day_map {
            if cum > prev_cum {
                *day_totals.entry(date).or_insert(0) += cum - prev_cum;
                prev_cum = cum;
            }
        }
    }

    let per_day: Vec<Value> = day_totals
        .into_iter()
        .filter(|(d, t)| *t > 0 && d.len() == 10)
        .map(|(date, tokens)| json!({"date": date, "tokens": tokens}))
        .collect();

    json!({
        "agentId": agent_id,
        "totalTokens": total_tokens,
        "perDay": per_day,
        "updatedAtMs": Utc::now().timestamp_millis(),
    })
}

fn read_internal_token(cfg: &CodexConfig) -> Option<String> {
    if let Ok(tok) = std::env::var("CONSOLE_INTERNAL_TOKEN") {
        let t = tok.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    for rel in ["control/internal.token", "internal-token"] {
        if let Ok(raw) = fs::read_to_string(cfg.data_root.join(rel)) {
            let t = raw.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

pub async fn report_codex_usage(cfg: &CodexConfig) -> bool {
    let cache_path = cfg.state_dir.join("codex-usage-cache.json");
    let payload = collect_codex_usage(&cfg.codex_home, &cfg.agent_id, Some(&cache_path));
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
    else {
        return false;
    };
    let mut req = client
        .post(format!("{}/api/usage", cfg.office_url()))
        .json(&payload);
    if let Some(tok) = read_internal_token(cfg) {
        req = req.header("x-console-internal", tok);
    }
    req.send().await.is_ok_and(|r| r.status().is_success())
}

pub async fn report_codex_context(
    cfg: &CodexConfig,
    session_id: &str,
    transcript_path: &Path,
) -> bool {
    let Some(usage) = read_context_usage(transcript_path) else {
        return false;
    };
    if usage.context_window <= 0 {
        return false;
    }
    let ratio = (usage.used_tokens as f64 / usage.context_window as f64).clamp(0.0, 1.0);
    let payload = json!({
        "sessionId": session_id.trim(),
        "agentId": cfg.agent_id,
        "used": usage.used_tokens,
        "window": usage.context_window,
        "ratio": ratio,
        "timestampMs": Utc::now().timestamp_millis(),
    });
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(800))
        .build()
    else {
        return false;
    };
    let mut req = client
        .post(format!("{}/api/context", cfg.office_url()))
        .json(&payload);
    if let Some(tok) = read_internal_token(cfg) {
        req = req.header("x-console-internal", tok);
    }
    req.send().await.is_ok_and(|r| r.status().is_success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_and_deduplicates_rollout_usage() {
        let tmp = tempfile::tempdir().unwrap();
        let sess = tmp.path().join("sessions");
        fs::create_dir_all(&sess).unwrap();
        let lines = [
            json!({"type":"session_meta","payload":{"id":"s1"}}).to_string(),
            json!({"timestamp":"2026-12-30T01:00:00Z","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":100},"last_token_usage":{"input_tokens":80,"output_tokens":20},"model_context_window":1000}}}).to_string(),
            json!({"timestamp":"2026-12-30T02:00:00Z","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":250},"last_token_usage":{"input_tokens":120,"output_tokens":30},"model_context_window":1000}}}).to_string(),
        ]
        .join("\n");
        let f1 = sess.join("r1.jsonl");
        let f2 = sess.join("r2.jsonl");
        fs::write(&f1, &lines).unwrap();
        fs::write(&f2, &lines).unwrap();

        let report = collect_codex_usage(tmp.path(), "codex", None);
        assert_eq!(report["totalTokens"], 250);
        let ctx = read_context_usage(&f1).unwrap();
        assert_eq!(ctx.used_tokens, 150);
        assert_eq!(ctx.context_window, 1000);
    }

    #[test]
    fn reads_zst_archived_rollout_usage() {
        let tmp = tempfile::tempdir().unwrap();
        let archived = tmp.path().join("archived_sessions");
        fs::create_dir_all(&archived).unwrap();
        let lines = [
            json!({"type":"session_meta","payload":{"id":"sz1"}}).to_string(),
            json!({"timestamp":"2026-12-30T03:00:00Z","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":420}}}}).to_string(),
        ]
        .join("\n");
        let compressed = zstd::stream::encode_all(lines.as_bytes(), 0).unwrap();
        fs::write(archived.join("old.jsonl.zst"), compressed).unwrap();
        let report = collect_codex_usage(tmp.path(), "codex", None);
        assert_eq!(report["totalTokens"], 420);
    }
}
