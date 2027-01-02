//! Optional Antigravity `transcript_full.jsonl` incremental collector
//! (mirrors `host/antigravity/lib/transcript-collector.mjs`).

use super::config::AgyConfig;
use crate::codex_host::config::home_dir;
use crate::codex_host::transcript::is_injection_fence;
use chrono::{DateTime, Utc};
use console_shared::store::write_json_atomic;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

const INGEST_BATCH_MAX: usize = 100;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct CollectorState {
    version: u32,
    #[serde(rename = "initializedAt")]
    initialized_at: i64,
    sessions: HashMap<String, SessionRec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SessionRec {
    cursor: String,
    #[serde(rename = "baselinePos")]
    baseline_pos: String,
    #[serde(rename = "sourcePath")]
    source_path: String,
    workspace: String,
    title: String,
    status: String,
    #[serde(rename = "fileSize")]
    file_size: u64,
    #[serde(rename = "fileMtimeMs")]
    file_mtime_ms: i64,
}

fn load_state(path: &Path) -> Option<CollectorState> {
    fs::read_to_string(path)
        .ok()
        .and_then(|r| serde_json::from_str(&r).ok())
}

fn save_state(path: &Path, st: &CollectorState) {
    if let Ok(v) = serde_json::to_value(st) {
        let _ = write_json_atomic(path, &v);
    }
}

fn parse_offset(cursor: &str) -> u64 {
    serde_json::from_str::<Value>(cursor)
        .ok()
        .and_then(|v| v.get("byteOffset").and_then(Value::as_u64))
        .unwrap_or(0)
}

fn fmt_offset(off: u64) -> String {
    json!({"byteOffset": off}).to_string()
}

fn last_complete_line_offset(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .rposition(|&b| b == b'\n')
        .map(|i| (i + 1) as u64)
        .unwrap_or(0)
}

pub fn extract_user_request(content: &str) -> Option<String> {
    let start_tag = "<USER_REQUEST>";
    let end_tag = "</USER_REQUEST>";
    let s = content.find(start_tag)?;
    let mut inner_start = s + start_tag.len();
    let rest = &content[inner_start..];
    if rest.starts_with("\r\n") {
        inner_start += 2;
    } else if rest.starts_with('\n') {
        inner_start += 1;
    }
    let after = &content[inner_start..];
    let e = after.find(end_tag)?;
    let mut inner = &after[..e];
    if let Some(stripped) = inner.strip_suffix("\r\n") {
        inner = stripped;
    } else if let Some(stripped) = inner.strip_suffix('\n') {
        inner = stripped;
    }
    Some(inner.to_string())
}

fn filter_agy_entry(entry: &Value, file_mtime_ms: i64) -> Option<Value> {
    let ty = entry.get("type").and_then(Value::as_str).unwrap_or("");
    let src = entry.get("source").and_then(Value::as_str).unwrap_or("");
    let step_idx = entry.get("step_index").and_then(Value::as_u64).unwrap_or(0);
    let ts_ms = entry
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.timestamp_millis())
        .unwrap_or(file_mtime_ms);
    if ty == "USER_INPUT" && src == "USER_EXPLICIT" {
        let raw = entry.get("content").and_then(Value::as_str)?;
        let body = extract_user_request(raw)?;
        if body.trim().is_empty() || body.trim() == "/compact" || is_injection_fence(&body) {
            return None;
        }
        return Some(json!({
            "role": "user",
            "body": body,
            "tsMs": ts_ms,
            "msgSeq": step_idx,
            "msgUid": format!("step:{step_idx}"),
            "meta": { "kind": "user" },
        }));
    }
    if ty == "PLANNER_RESPONSE" && src == "MODEL" {
        let has_tools = entry
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        if has_tools {
            return None;
        }
        let body = entry.get("content").and_then(Value::as_str)?;
        if body.trim().is_empty() {
            return None;
        }
        return Some(json!({
            "role": "assistant",
            "body": body,
            "tsMs": ts_ms,
            "msgSeq": step_idx,
            "msgUid": format!("step:{step_idx}"),
            "meta": { "kind": "assistant" },
        }));
    }
    None
}

fn parse_slice(slice: &[u8], file_mtime_ms: i64) -> (Vec<Value>, u64, bool) {
    let Some(last_nl) = slice.iter().rposition(|&b| b == b'\n') else {
        return (Vec::new(), 0, !slice.is_empty());
    };
    let mut msgs = Vec::new();
    let mut pos = 0usize;
    while pos <= last_nl {
        let Some(rel_nl) = slice[pos..=last_nl].iter().position(|&b| b == b'\n') else {
            break;
        };
        let nl = pos + rel_nl;
        let line = String::from_utf8_lossy(&slice[pos..nl]);
        pos = nl + 1;
        if let Ok(entry) = serde_json::from_str::<Value>(&line) {
            if let Some(m) = filter_agy_entry(&entry, file_mtime_ms) {
                msgs.push(m);
            }
        }
    }
    (msgs, (last_nl + 1) as u64, (last_nl + 1) < slice.len())
}

fn decode_workspace_uris(raw: &str) -> String {
    let first = serde_json::from_str::<Vec<String>>(raw)
        .ok()
        .and_then(|v| v.into_iter().next())
        .unwrap_or_default();
    if let Some(rest) = first.strip_prefix("file:///") {
        let decoded = urlencoding::decode(rest)
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| rest.to_string());
        let bytes = decoded.as_bytes();
        if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let mut chars = decoded.chars();
            let d = chars.next().unwrap_or_default().to_ascii_uppercase();
            return format!("{d}{}", chars.collect::<String>().replace('/', "\\"));
        }
        return decoded;
    }
    first
}

async fn post_ok(client: &reqwest::Client, url: &str, agent_id: &str, payload: &Value) -> bool {
    let Ok(r) = client
        .post(url)
        .header("x-mem3-agent", agent_id)
        .json(payload)
        .send()
        .await
    else {
        return false;
    };
    if r.status().as_u16() != 200 {
        return false;
    }
    let Ok(j) = r.json::<Value>().await else {
        return false;
    };
    j.get("ok").and_then(Value::as_bool) == Some(true)
        || j.get("data").and_then(|d| d.get("ok")).and_then(Value::as_bool) == Some(true)
}

pub async fn scan_once(cfg: &AgyConfig) {
    let brain_root = std::env::var_os("CONSOLE_ANTIGRAVITY_BRAIN_ROOT")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".gemini").join("antigravity").join("brain"));
    let state_file = std::env::var_os("CONSOLE_ANTIGRAVITY_TRANSCRIPT_STATE")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| cfg.state_dir.join("transcript-collector-state.json"));
    scan_once_with(cfg, &brain_root, &state_file).await;
}

pub async fn scan_once_with(cfg: &AgyConfig, brain_root: &Path, state_file: &Path) {
    let memory_base = cfg.memory_url.trim_end_matches('/');
    if memory_base.is_empty() || !cfg.summaries_db_path.is_file() {
        return;
    }
    let Ok(conn) = Connection::open_with_flags(
        &cfg.summaries_db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return;
    };
    let _ = conn.busy_timeout(Duration::from_millis(1500));
    let mut parents: HashSet<String> = HashSet::new();
    if let Ok(mut s) = conn.prepare("SELECT conversation_id FROM conversation_parents") {
        if let Ok(rows) = s.query_map([], |r| r.get::<_, String>(0)) {
            for id in rows.flatten() {
                parents.insert(id);
            }
        }
    }
    let mut archived: HashSet<String> = HashSet::new();
    if let Ok(mut s) = conn.prepare(
        "SELECT DISTINCT conversation_id FROM conversations_fts WHERE COALESCE(archived, 0) != 0",
    ) {
        if let Ok(rows) = s.query_map([], |r| r.get::<_, String>(0)) {
            for id in rows.flatten() {
                archived.insert(id);
            }
        }
    }
    let mut rows_vec: Vec<(String, String, String, bool, bool)> = Vec::new();
    if let Ok(mut s) = conn.prepare(
        "SELECT conversation_id, title, workspace_uris, COALESCE(parent_conversation_id, ''), COALESCE(killed, 0)
         FROM conversation_summaries",
    ) {
        if let Ok(rows) = s.query_map([], |r| {
            Ok((
                r.get::<_, String>(0).unwrap_or_default(),
                r.get::<_, Option<String>>(1).ok().flatten().unwrap_or_default(),
                r.get::<_, Option<String>>(2).ok().flatten().unwrap_or_default(),
                r.get::<_, String>(3).unwrap_or_default(),
                r.get::<_, i64>(4).unwrap_or(0),
            ))
        }) {
            for (cid, title, uris, parent, killed) in rows.flatten() {
                if !parent.trim().is_empty() || parents.contains(&cid) {
                    continue;
                }
                let ws = decode_workspace_uris(&uris);
                rows_vec.push((cid.clone(), title, ws, archived.contains(&cid), killed != 0));
            }
        }
    }

    let mut state = match load_state(state_file) {
        Some(s) => s,
        None => {
            CollectorState {
                version: 1,
                initialized_at: Utc::now().timestamp_millis(),
                sessions: HashMap::new(),
            }
        }
    };

    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
    else {
        return;
    };
    for (cid, title, ws, is_arch, killed) in rows_vec {
        if killed {
            if let Some(rec) = state.sessions.get_mut(&cid) {
                if rec.status != "deleted" {
                    // Legacy session-status deleted has no v2 archive/delete equivalent.
                    // Read host-status cursor only; do not claim deletion was persisted.
                    let _ = crate::memory_v2_host::capture_status("antigravity", &cid, &cid).await;
                }
            }
            continue;
        }
        let path = brain_root
            .join(&cid)
            .join(".system_generated")
            .join("logs")
            .join("transcript_full.jsonl");
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let file_size = meta.len();
        let mtime_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let status_now = if is_arch { "archived" } else { "active" };
        let is_new = !state.sessions.contains_key(&cid);
        if let Some(prev) = state.sessions.get(&cid) {
            if prev.file_size == file_size && prev.file_mtime_ms == mtime_ms && prev.status == status_now {
                continue;
            }
        }
        let Ok(buf) = crate::memory_v2_host::read_native_snapshot(&path) else {
            continue;
        };
        let captured = crate::memory_v2_host::capture_snapshot(crate::memory_v2_host::SnapshotInput {
            host: "antigravity",
            session_id: &cid,
            source_id: &cid,
            encoding: "jsonl",
            snapshot_text: None,
            snapshot_bytes: Some(&buf),
            expected_cwd: if ws.trim().is_empty() { None } else { Some(ws.as_str()) },
        }).await;
        let ok = captured.as_ref().ok().and_then(|v| v.get("ok")).and_then(|v| v.as_bool()) == Some(true);
        if ok {
            state.sessions.insert(
                cid.clone(),
                SessionRec {
                    cursor: fmt_offset(buf.len() as u64),
                    baseline_pos: fmt_offset(0),
                    source_path: path.to_string_lossy().into_owned(),
                    workspace: ws.clone(),
                    title: title.clone(),
                    status: status_now.into(),
                    file_size,
                    file_mtime_ms: mtime_ms,
                },
            );
            save_state(state_file, &state);
        }
        continue;
        let baseline_off = if is_new {
            0
        } else {
            state.sessions.get(&cid).map(|r| parse_offset(&r.baseline_pos)).unwrap_or(0)
        };
        let mut start_off = if is_new {
            0
        } else {
            state.sessions.get(&cid).map(|r| parse_offset(&r.cursor)).unwrap_or(baseline_off)
        };
        if !is_new && file_size < start_off {
            start_off = if baseline_off <= file_size { baseline_off } else { 0 };
        }
        if start_off > file_size {
            start_off = file_size;
        }
        let (messages, last_end, partial) = parse_slice(&buf[start_off as usize..], mtime_ms);
        let latest_cursor = start_off + last_end;
        state.sessions.entry(cid.clone()).or_insert_with(|| SessionRec {
            cursor: fmt_offset(start_off),
            baseline_pos: fmt_offset(baseline_off),
            source_path: path.to_string_lossy().into_owned(),
            workspace: ws.clone(),
            title: title.clone(),
            status: status_now.into(),
            file_size: 0,
            file_mtime_ms: 0,
        });
        let chunks: Vec<&[Value]> = if messages.is_empty() {
            if !is_new {
                if !partial {
                    if let Some(r) = state.sessions.get_mut(&cid) {
                        r.cursor = fmt_offset(latest_cursor);
                        r.file_size = file_size;
                        r.file_mtime_ms = mtime_ms;
                        r.status = status_now.into();
                    }
                    save_state(state_file, &state);
                }
                continue;
            }
            vec![&[]]
        } else {
            messages.chunks(INGEST_BATCH_MAX).collect()
        };
        let count = chunks.len();
        let mut failed = false;
        for (gi, chunk) in chunks.into_iter().enumerate() {
            let is_last = gi + 1 == count;
            let group_cursor = if is_last { latest_cursor } else { start_off };
            let payload = json!({
                "host": "antigravity",
                "agentId": cfg.agent_id,
                "sessionId": cid,
                "workspace": ws,
                "title": title,
                "sourcePath": path.to_string_lossy(),
                "status": status_now,
                "cursor": fmt_offset(group_cursor),
                "baselinePos": fmt_offset(baseline_off),
                "branchReplaces": [],
                "messages": chunk,
            });
            if !post_ok(&client, &format!("{memory_base}/transcript/ingest"), &cfg.agent_id, &payload).await {
                failed = true;
                break;
            }
            if let Some(r) = state.sessions.get_mut(&cid) {
                r.cursor = fmt_offset(group_cursor);
                r.status = status_now.into();
            }
            save_state(state_file, &state);
        }
        if !failed && !partial {
            if let Some(r) = state.sessions.get_mut(&cid) {
                r.file_size = file_size;
                r.file_mtime_ms = mtime_ms;
            }
            save_state(state_file, &state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_user_request_and_filters_assistant_tool_calls() {
        let u = json!({"type":"USER_INPUT","source":"USER_EXPLICIT","step_index":5,"content":"<USER_REQUEST>\nhello world\n</USER_REQUEST>"});
        let m = filter_agy_entry(&u, 1000).unwrap();
        assert_eq!(m["role"], "user");
        assert_eq!(m["body"], "hello world");
        assert_eq!(m["msgUid"], "step:5");

        let a_tool = json!({"type":"PLANNER_RESPONSE","source":"MODEL","step_index":6,"content":"thinking","tool_calls":[{"name":"x"}]});
        assert!(filter_agy_entry(&a_tool, 1000).is_none());

        let a_ok = json!({"type":"PLANNER_RESPONSE","source":"MODEL","step_index":7,"content":"done!"});
        assert_eq!(filter_agy_entry(&a_ok, 1000).unwrap()["body"], "done!");
    }
}

#[cfg(test)]
mod v2_capture_callsite_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    fn spawn_mock() -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buf = vec![0u8; 65536];
                let n = stream.read(&mut buf).unwrap_or(0);
                seen2.lock().unwrap().push(String::from_utf8_lossy(&buf[..n]).to_string());
                let body = "{\"ok\":true}";
                let resp = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}", body.len(), body);
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        (format!("http://{addr}"), seen)
    }

    #[tokio::test]
    async fn agy_scan_posts_full_native_snapshot() {
        let (base, seen) = spawn_mock();
        let dir = tempfile::tempdir().unwrap();
        let brain = dir.path().join("brain");
        let cid = "agy-synth";
        let logdir = brain.join(cid).join(".system_generated").join("logs");
        fs::create_dir_all(&logdir).unwrap();
        let text = "{\"type\":\"USER_INPUT\",\"source\":\"USER_EXPLICIT\",\"step_index\":1,\"created_at\":\"2027-01-01T00:00:00Z\",\"content\":\"synthetic agy\"}\n";
        fs::write(logdir.join("transcript_full.jsonl"), text).unwrap();
        let db = dir.path().join("summaries.sqlite");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE conversation_summaries (conversation_id TEXT, title TEXT, workspace_uris TEXT, parent_conversation_id TEXT, killed INTEGER);").unwrap();
        conn.execute("INSERT INTO conversation_summaries VALUES (?1, 't', ?2, '', 0)", rusqlite::params![cid, "D:\\synthetic"]).unwrap();
        drop(conn);
        let data_root = dir.path().join("data");
        let ctrl_dir = data_root.join("control");
        fs::create_dir_all(&ctrl_dir).unwrap();
        let tok_file = ctrl_dir.join("agy.token");
        fs::write(&tok_file, "synthetic-host-token").unwrap();
        fs::write(
            ctrl_dir.join("memory-v2-local-host-credentials.json"),
            serde_json::to_string(&json!({
                "schemaVersion": 1,
                "hosts": {
                    "antigravity": {
                        "UC_MEMORY_V2_MEMBER": "antigravity",
                        "UC_MEMORY_V2_WORKSPACE": "D:\\synthetic",
                        "UC_MEMORY_V2_BASE_URL": &base,
                        "UC_MEMORY_V2_TOKEN_FILE": tok_file.to_string_lossy()
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let mut cfg = AgyConfig::load();
        cfg.agent_id = "antigravity".into();
        cfg.data_root = data_root.clone();
        cfg.summaries_db_path = db;
        let state = dir.path().join("agy-state.json");
        crate::memory_v2_host::with_request_identity(
            "antigravity",
            false,
            false,
            &data_root,
            scan_once_with(&cfg, &brain, &state),
        )
        .await;
        let reqs = seen.lock().unwrap().join("\n---\n");
        assert!(reqs.contains("POST /v2/capture/host-snapshot"), "{reqs}");
        assert!(reqs.contains("\"host\":\"antigravity\""), "{reqs}");
        assert!(reqs.contains("USER_INPUT"), "{reqs}");
        assert!(!reqs.contains("/transcript/ingest"), "{reqs}");
        assert!(!reqs.contains("sourcePath"), "{reqs}");
    }
}
