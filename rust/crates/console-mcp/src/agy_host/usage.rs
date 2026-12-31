//! Antigravity offline usage & live context snapshot reporter
//! (mirrors `host/antigravity/lib/usage-reporter.mjs` & `ctx-usage.mjs`).

use super::config::AgyConfig;
use chrono::{Datelike, Local, TimeZone, Utc};
use console_shared::store::write_json_atomic;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

const CACHE_VERSION: u32 = 1;

fn read_varint(buf: &[u8], i: &mut usize) -> Option<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    while *i < buf.len() {
        let b = buf[*i];
        *i += 1;
        val |= ((b & 0x7f) as u64) << shift;
        if (b & 0x80) == 0 {
            return Some(val);
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
    None
}

fn parse_pb_map(buf: &[u8]) -> HashMap<u64, Vec<PbVal<'_>>> {
    let mut fields: HashMap<u64, Vec<PbVal<'_>>> = HashMap::new();
    let mut i = 0usize;
    while i < buf.len() {
        let Some(key) = read_varint(buf, &mut i) else {
            break;
        };
        let fn_num = key >> 3;
        let wt = key & 7;
        if fn_num == 0 {
            break;
        }
        match wt {
            0 => {
                let Some(v) = read_varint(buf, &mut i) else {
                    break;
                };
                fields.entry(fn_num).or_default().push(PbVal::Varint(v));
            }
            2 => {
                let Some(len) = read_varint(buf, &mut i) else {
                    break;
                };
                let len = len as usize;
                if i.checked_add(len).is_none_or(|end| end > buf.len()) {
                    break;
                }
                fields
                    .entry(fn_num)
                    .or_default()
                    .push(PbVal::Bytes(&buf[i..i + len]));
                i += len;
            }
            5 => {
                if i + 4 > buf.len() {
                    break;
                }
                i += 4;
            }
            1 => {
                if i + 8 > buf.len() {
                    break;
                }
                i += 8;
            }
            _ => break,
        }
    }
    fields
}

enum PbVal<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
}

impl<'a> PbVal<'a> {
    fn as_varint(&self) -> Option<u64> {
        match self {
            PbVal::Varint(v) => Some(*v),
            PbVal::Bytes(_) => None,
        }
    }
    fn as_bytes(&self) -> Option<&'a [u8]> {
        match self {
            PbVal::Bytes(b) => Some(b),
            PbVal::Varint(_) => None,
        }
    }
}

pub fn parse_gen_total_tokens(data: &[u8]) -> u64 {
    let top = parse_pb_map(data);
    let Some(m1_bytes) = top.get(&1).and_then(|v| v.first()).and_then(|v| v.as_bytes()) else {
        return 0;
    };
    let m1 = parse_pb_map(m1_bytes);
    let Some(u_bytes) = m1.get(&4).and_then(|v| v.first()).and_then(|v| v.as_bytes()) else {
        return 0;
    };
    let usage = parse_pb_map(u_bytes);
    let input = usage.get(&2).and_then(|v| v.first()).and_then(|v| v.as_varint()).unwrap_or(0);
    let output = usage.get(&3).and_then(|v| v.first()).and_then(|v| v.as_varint()).unwrap_or(0);
    let cache_read = usage.get(&5).and_then(|v| v.first()).and_then(|v| v.as_varint()).unwrap_or(0);
    input.saturating_add(cache_read).saturating_add(output)
}

pub fn parse_gen_context_usage(data: &[u8]) -> Option<(u64, u64)> {
    let top = parse_pb_map(data);
    let m1_bytes = top.get(&1)?.first()?.as_bytes()?;
    let m1 = parse_pb_map(m1_bytes);
    let u_bytes = m1.get(&4)?.first()?.as_bytes()?;
    let usage = parse_pb_map(u_bytes);
    if !usage.contains_key(&2) && !usage.contains_key(&5) {
        return None;
    }
    let uncached = usage.get(&2).and_then(|v| v.first()).and_then(|v| v.as_varint()).unwrap_or(0);
    let cached = usage.get(&5).and_then(|v| v.first()).and_then(|v| v.as_varint()).unwrap_or(0);
    let used = uncached.saturating_add(cached);
    if used == 0 {
        return None;
    }
    let m9_bytes = m1.get(&9)?.first()?.as_bytes()?;
    let m9 = parse_pb_map(m9_bytes);
    let m10_bytes = m9.get(&10)?.first()?.as_bytes()?;
    let m10 = parse_pb_map(m10_bytes);
    let window = m10.get(&4)?.first()?.as_varint()?;
    if window == 0 {
        return None;
    }
    Some((used, window))
}

pub fn parse_step_metadata_time_ms(metadata: &[u8]) -> Option<i64> {
    let top = parse_pb_map(metadata);
    let ts_bytes = top.get(&1)?.first()?.as_bytes()?;
    let ts = parse_pb_map(ts_bytes);
    let seconds = ts.get(&1)?.first()?.as_varint()? as i64;
    if seconds <= 0 {
        return None;
    }
    let nanos = ts.get(&2).and_then(|v| v.first()).and_then(|v| v.as_varint()).unwrap_or(0) as i64;
    Some(seconds.saturating_mul(1000).saturating_add(nanos / 1_000_000))
}

fn to_local_iso_date(ms: i64) -> Option<String> {
    if ms <= 0 {
        return None;
    }
    let dt = Utc.timestamp_millis_opt(ms).single()?.with_timezone(&Local);
    if !(2000..=2100).contains(&dt.year()) {
        return None;
    }
    Some(dt.format("%Y-%m-%d").to_string())
}

pub fn read_context_usage(conversations_dir: &Path, conversation_id: &str) -> Option<(u64, u64)> {
    let id = conversation_id.trim();
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    let file = conversations_dir.join(format!("{id}.db"));
    if !file.is_file() {
        return None;
    }
    let conn = Connection::open_with_flags(
        &file,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(800));
    let mut stmt = conn
        .prepare("SELECT data FROM gen_metadata ORDER BY idx DESC LIMIT 5")
        .ok()?;
    let rows = stmt.query_map([], |r| r.get::<_, Vec<u8>>(0)).ok()?;
    for blob in rows.flatten() {
        if let Some(u) = parse_gen_context_usage(&blob) {
            return Some(u);
        }
    }
    None
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct UsageCache {
    version: u32,
    files: HashMap<String, CachedDb>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedDb {
    sig: String,
    #[serde(rename = "totalTokens")]
    total_tokens: u64,
    #[serde(rename = "perDay")]
    per_day: HashMap<String, u64>,
}

fn scan_conversation_db(file: &Path, fallback_mtime_ms: i64) -> Option<(u64, HashMap<String, u64>)> {
    let conn = Connection::open_with_flags(
        file,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(1000));
    let mut total = 0u64;
    let mut per_day: HashMap<String, u64> = HashMap::new();
    let sql_join = "SELECT g.data, s.metadata FROM gen_metadata g LEFT JOIN steps s ON s.idx = g.idx";
    let sql_plain = "SELECT data, NULL FROM gen_metadata";
    let mut stmt = conn.prepare(sql_join).or_else(|_| conn.prepare(sql_plain)).ok()?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, Option<Vec<u8>>>(0).ok().flatten(),
                r.get::<_, Option<Vec<u8>>>(1).ok().flatten(),
            ))
        })
        .ok()?;
    for (data_opt, meta_opt) in rows.flatten() {
        let Some(data) = data_opt else {
            continue;
        };
        let tokens = parse_gen_total_tokens(&data);
        if tokens == 0 {
            continue;
        }
        total = total.saturating_add(tokens);
        let ms = meta_opt
            .as_deref()
            .and_then(parse_step_metadata_time_ms)
            .unwrap_or(fallback_mtime_ms);
        if let Some(day) = to_local_iso_date(ms) {
            *per_day.entry(day).or_insert(0) += tokens;
        }
    }
    Some((total, per_day))
}

pub fn collect_antigravity_usage(dir: &Path, agent_id: &str, cache_file: Option<&Path>) -> Value {
    let cache: UsageCache = cache_file
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|raw| serde_json::from_str::<UsageCache>(&raw).ok())
        .filter(|c| c.version == CACHE_VERSION)
        .unwrap_or(UsageCache {
            version: CACHE_VERSION,
            files: HashMap::new(),
        });
    let mut next_files: HashMap<String, CachedDb> = HashMap::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()).map(String::from) else {
                continue;
            };
            if !name.ends_with(".db") {
                continue;
            }
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let sig = format!("{mtime_ms}:{}", meta.len());
            if let Some(prev) = cache.files.get(&name) {
                if prev.sig == sig {
                    next_files.insert(name, prev.clone());
                    continue;
                }
            }
            if let Some((total_tokens, per_day)) = scan_conversation_db(&path, mtime_ms) {
                next_files.insert(
                    name,
                    CachedDb {
                        sig,
                        total_tokens,
                        per_day,
                    },
                );
            } else if let Some(prev) = cache.files.get(&name) {
                next_files.insert(name, prev.clone());
            }
        }
    }
    if let Some(cf) = cache_file {
        if let Ok(val) = serde_json::to_value(UsageCache {
            version: CACHE_VERSION,
            files: next_files.clone(),
        }) {
            let _ = write_json_atomic(cf, &val);
        }
    }
    let mut total_tokens = 0u64;
    let mut day_totals: BTreeMap<String, u64> = BTreeMap::new();
    for entry in next_files.into_values() {
        total_tokens = total_tokens.saturating_add(entry.total_tokens);
        for (date, t) in entry.per_day {
            if t > 0 && date.len() == 10 {
                *day_totals.entry(date).or_insert(0) += t;
            }
        }
    }
    let per_day: Vec<Value> = day_totals
        .into_iter()
        .map(|(date, tokens)| json!({"date": date, "tokens": tokens}))
        .collect();
    json!({
        "agentId": agent_id,
        "totalTokens": total_tokens,
        "perDay": per_day,
        "updatedAtMs": Utc::now().timestamp_millis(),
    })
}

fn read_internal_token(cfg: &AgyConfig) -> Option<String> {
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

pub async fn report_antigravity_usage(cfg: &AgyConfig) -> bool {
    let cache = cfg.state_dir.join("usage-cache.json");
    let payload = collect_antigravity_usage(&cfg.conversations_dir, &cfg.agent_id, Some(&cache));
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
    else {
        return false;
    };
    let mut req = client
        .post(format!("{}/api/usage", cfg.office_url))
        .json(&payload);
    if let Some(tok) = read_internal_token(cfg) {
        req = req.header("x-console-internal", tok);
    }
    req.send().await.is_ok_and(|r| r.status().is_success())
}

pub async fn report_antigravity_context(cfg: &AgyConfig, session_id: &str) -> bool {
    let Some((used, window)) = read_context_usage(&cfg.conversations_dir, session_id) else {
        return false;
    };
    if window == 0 {
        return false;
    }
    let ratio = (used as f64 / window as f64).clamp(0.0, 1.0);
    let payload = json!({
        "sessionId": session_id.trim(),
        "agentId": cfg.agent_id,
        "used": used,
        "window": window,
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
        .post(format!("{}/api/context", cfg.office_url))
        .json(&payload);
    if let Some(tok) = read_internal_token(cfg) {
        req = req.header("x-console-internal", tok);
    }
    req.send().await.is_ok_and(|r| r.status().is_success())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc_varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    fn enc_bytes(field: u64, data: &[u8], out: &mut Vec<u8>) {
        enc_varint((field << 3) | 2, out);
        enc_varint(data.len() as u64, out);
        out.extend_from_slice(data);
    }

    fn enc_u64(field: u64, val: u64, out: &mut Vec<u8>) {
        enc_varint(field << 3, out);
        enc_varint(val, out);
    }

    #[test]
    fn parses_gen_metadata_protobuf_usage_and_window() {
        let mut usage = Vec::new();
        enc_u64(2, 1000, &mut usage);
        enc_u64(3, 200, &mut usage);
        enc_u64(5, 500, &mut usage);
        let mut m10 = Vec::new();
        enc_u64(4, 200_000, &mut m10);
        let mut m9 = Vec::new();
        enc_bytes(10, &m10, &mut m9);
        let mut m1 = Vec::new();
        enc_bytes(4, &usage, &mut m1);
        enc_bytes(9, &m9, &mut m1);
        let mut top = Vec::new();
        enc_bytes(1, &m1, &mut top);

        assert_eq!(parse_gen_total_tokens(&top), 1700);
        assert_eq!(parse_gen_context_usage(&top), Some((1500, 200_000)));
    }
}
