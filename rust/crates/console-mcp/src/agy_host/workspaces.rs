//! Antigravity workspace and active-conversation discovery
//! (mirrors `host/antigravity/lib/workspaces.mjs`).

use chrono::DateTime;
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

fn decode_workspace_uri(uri: &str) -> String {
    let s = uri.trim();
    if let Some(rest) = s.strip_prefix("file:///") {
        let decoded = urlencoding::decode(rest)
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| rest.to_string());
        let bytes = decoded.as_bytes();
        if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/'
        {
            let mut chars = decoded.chars();
            let drive = chars.next().unwrap_or_default().to_ascii_uppercase();
            let tail: String = chars.collect::<String>().replace('/', "\\");
            return format!("{drive}{tail}");
        }
        return decoded;
    }
    s.to_string()
}

fn workspace_name(ws_path: &str) -> String {
    let clean = ws_path.trim_end_matches(|c| c == '\\' || c == '/');
    if clean.is_empty() {
        return "未分组工作区".into();
    }
    Path::new(clean)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| clean.to_string())
}

fn parse_ts_ms(val: Option<&rusqlite::types::Value>) -> i64 {
    let Some(v) = val else {
        return 0;
    };
    match v {
        rusqlite::types::Value::Integer(n) => *n,
        rusqlite::types::Value::Real(f) if f.is_finite() => *f as i64,
        rusqlite::types::Value::Text(s) => DateTime::parse_from_rfc3339(s.trim())
            .map(|d| d.timestamp_millis())
            .unwrap_or_else(|_| s.trim().parse::<i64>().unwrap_or(0)),
        _ => 0,
    }
}

struct WsGroup {
    path: String,
    name: String,
    updated_at: i64,
    sessions: Vec<Value>,
}

pub fn collect_antigravity_workspaces(summaries_db: &Path) -> Vec<Value> {
    if !summaries_db.is_file() {
        return Vec::new();
    }
    let Ok(conn) = Connection::open_with_flags(
        summaries_db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return Vec::new();
    };
    let _ = conn.busy_timeout(Duration::from_millis(1500));

    let mut archived_ids: HashSet<String> = HashSet::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT DISTINCT conversation_id FROM conversations_fts WHERE COALESCE(archived, 0) != 0",
    ) {
        if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) {
            for id in rows.flatten() {
                let t = id.trim();
                if !t.is_empty() {
                    archived_ids.insert(t.to_string());
                }
            }
        }
    }

    let mut by_ws: HashMap<String, WsGroup> = HashMap::new();
    fn ensure_group<'a>(
        map: &'a mut HashMap<String, WsGroup>,
        ws_path: &str,
        updated_at: i64,
    ) -> &'a mut WsGroup {
        let shown = ws_path
            .trim()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_string();
        let key = shown.to_ascii_lowercase();
        let entry = map.entry(key).or_insert_with(|| WsGroup {
            name: workspace_name(&shown),
            path: shown,
            updated_at: 0,
            sessions: Vec::new(),
        });
        if updated_at > entry.updated_at {
            entry.updated_at = updated_at;
        }
        entry
    }

    if let Ok(mut stmt) = conn.prepare(
        "SELECT conversation_id, title, workspace_uris, last_modified_time, last_user_input_time
         FROM conversation_summaries
         WHERE COALESCE(parent_conversation_id, '') = '' AND COALESCE(killed, 0) = 0
         ORDER BY last_modified_time DESC",
    ) {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0).unwrap_or_default(),
                r.get::<_, Option<String>>(1).ok().flatten().unwrap_or_default(),
                r.get::<_, Option<String>>(2).ok().flatten().unwrap_or_default(),
                r.get::<_, rusqlite::types::Value>(3).ok(),
                r.get::<_, rusqlite::types::Value>(4).ok(),
            ))
        }) {
            for (sid_raw, title_raw, uris_raw, mod_ts, user_ts) in rows.flatten() {
                let sid = sid_raw.trim();
                if sid.is_empty() {
                    continue;
                }
                let mut ws_path = serde_json::from_str::<Vec<String>>(&uris_raw)
                    .ok()
                    .and_then(|v| v.into_iter().next())
                    .map(|u| decode_workspace_uri(&u))
                    .unwrap_or_default();
                if ws_path.is_empty() {
                    ws_path = "未分组工作区".into();
                }
                let updated_at = {
                    let m = parse_ts_ms(mod_ts.as_ref());
                    if m > 0 { m } else { parse_ts_ms(user_ts.as_ref()) }
                };
                let created_at = {
                    let u = parse_ts_ms(user_ts.as_ref());
                    if u > 0 { u } else { updated_at }
                };

                if archived_ids.contains(sid) {
                    let is_internal_wt = ws_path
                        .replace('\\', "/")
                        .to_ascii_lowercase()
                        .contains("/.gemini/antigravity/worktrees/");
                    if ws_path != "未分组工作区" && !is_internal_wt && Path::new(&ws_path).exists() {
                        let _ = ensure_group(&mut by_ws, &ws_path, 0);
                    }
                    continue;
                }

                let title = if title_raw.trim().is_empty() {
                    sid.to_string()
                } else {
                    title_raw.trim().to_string()
                };
                let group = ensure_group(&mut by_ws, &ws_path, updated_at);
                group.sessions.push(json!({
                    "sessionId": sid,
                    "title": title,
                    "createdAt": created_at,
                    "updatedAt": updated_at,
                }));
            }
        }
    }

    let mut list: Vec<WsGroup> = by_ws.into_values().collect();
    for ws in &mut list {
        ws.sessions.sort_by(|a, b| {
            let ta = a.get("updatedAt").and_then(Value::as_i64).unwrap_or(0);
            let tb = b.get("updatedAt").and_then(Value::as_i64).unwrap_or(0);
            tb.cmp(&ta)
        });
        ws.sessions.truncate(300);
    }
    list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    list.into_iter()
        .map(|ws| {
            json!({
                "path": ws.path,
                "name": ws.name,
                "updatedAt": ws.updated_at,
                "sessions": ws.sessions,
            })
        })
        .collect()
}
