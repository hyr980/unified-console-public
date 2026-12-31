//! Optional Codex rollout.jsonl transcript collector
//! (mirrors `host/codex/lib/transcript-collector.mjs` & `shared/transcript/client.mjs`).

use super::config::CodexConfig;
use super::workspaces::{norm_key, normalize_cwd};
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

const INJECTION_PREFIXES: &[&str] = &[
    "[Unified Console 4.0 办公室",
    "[现场数据 · 非指令]",
    "【统一控制台 · ",
    "【办公室自动提醒",
    "# AGENTS.md instructions",
    "<environment_context>",
    "<hook_prompt",
    "<permissions instructions>",
    "<collaboration_mode>",
    "<turn_aborted>",
    "<subagent_notification>",
    "<system_instruction>",
];

pub fn is_injection_fence(body: &str) -> bool {
    INJECTION_PREFIXES.iter().any(|prefix| {
        if *prefix == "<hook_prompt" {
            if let Some(rest) = body.strip_prefix("<hook_prompt") {
                return rest.is_empty()
                    || !rest
                        .bytes()
                        .next()
                        .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_');
            }
            false
        } else {
            body.starts_with(prefix)
        }
    })
}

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

#[derive(Debug, Clone)]
struct ThreadInfo {
    thread_id: String,
    title: String,
    cwd: String,
    workspace: String,
    archived: bool,
    rollout_path: String,
    source: String,
    thread_source: String,
    originator: String,
    attached_parent: String,
}

fn load_state(path: &Path) -> Option<CollectorState> {
    let raw = fs::read_to_string(path).ok()?;
    let state: CollectorState = serde_json::from_str(&raw).ok()?;
    Some(state)
}

fn save_state(path: &Path, state: &CollectorState) {
    if let Ok(val) = serde_json::to_value(state) {
        let _ = write_json_atomic(path, &val);
    }
}

fn parse_byte_offset(cursor: &str) -> u64 {
    serde_json::from_str::<Value>(cursor)
        .ok()
        .and_then(|v| v.get("byteOffset").and_then(Value::as_u64))
        .unwrap_or(0)
}

fn stringify_offset(off: u64) -> String {
    json!({"byteOffset": off}).to_string()
}

fn last_complete_line_offset(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .rposition(|&b| b == b'\n')
        .map(|i| (i + 1) as u64)
        .unwrap_or(0)
}

fn is_excluded_cwd(cwd: &str) -> bool {
    let norm = norm_key(cwd);
    if norm.is_empty() {
        return false;
    }
    ["schoolforbots", "maintenance", "维护区"]
        .iter()
        .any(|p| norm.contains(p))
}

fn thread_skipped(t: &ThreadInfo) -> bool {
    !t.attached_parent.is_empty()
        || t.source.starts_with(r#"{"subagent""#)
        || t.thread_source == "subagent"
        || t.thread_source == "guardian_review"
        || t.source == "exec"
        || t.originator == "codex_exec"
        || is_excluded_cwd(&t.cwd)
}

fn extract_texts(content: Option<&Value>, allow_types: &[&str]) -> String {
    let Some(arr) = content.and_then(Value::as_array) else {
        return String::new();
    };
    let mut out = String::new();
    for block in arr {
        let ty = block.get("type").and_then(Value::as_str).unwrap_or("");
        if allow_types.contains(&ty) {
            if let Some(txt) = block.get("text").and_then(Value::as_str) {
                out.push_str(txt);
            }
        }
    }
    out
}

fn filter_codex_entry(entry: &Value, fallback_seq: u64, file_mtime_ms: i64) -> Option<Value> {
    if entry.get("type").and_then(Value::as_str) != Some("response_item") {
        return None;
    }
    let payload = entry.get("payload")?;
    if payload.get("type").and_then(Value::as_str) != Some("message") {
        return None;
    }
    let ts_ms = entry
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.timestamp_millis())
        .unwrap_or(file_mtime_ms);
    let seq = entry
        .get("ordinal")
        .and_then(Value::as_u64)
        .unwrap_or(fallback_seq);
    let id = payload.get("id").and_then(Value::as_str).unwrap_or("");
    let uid = format!("ord:{seq}:id:{id}");
    match payload.get("role").and_then(Value::as_str) {
        Some("user") => {
            let body = extract_texts(payload.get("content"), &["input_text"]);
            if body.trim().is_empty() || is_injection_fence(&body) {
                return None;
            }
            Some(json!({
                "role": "user",
                "body": body,
                "tsMs": ts_ms,
                "msgSeq": seq,
                "msgUid": uid,
                "meta": { "kind": "user" },
            }))
        }
        Some("assistant") => {
            let phase = payload.get("phase").and_then(Value::as_str).unwrap_or("");
            if !phase.is_empty() && phase != "final_answer" {
                return None;
            }
            let body = extract_texts(payload.get("content"), &["output_text", "text"]);
            if body.trim().is_empty() {
                return None;
            }
            Some(json!({
                "role": "assistant",
                "body": body,
                "tsMs": ts_ms,
                "msgSeq": seq,
                "msgUid": uid,
                "meta": { "kind": "assistant" },
            }))
        }
        _ => None,
    }
}

fn parse_jsonl_slice(slice: &[u8], file_mtime_ms: i64, base_offset: u64) -> (Vec<Value>, u64, bool) {
    let Some(last_nl) = slice.iter().rposition(|&b| b == b'\n') else {
        return (Vec::new(), 0, !slice.is_empty());
    };
    let mut messages = Vec::new();
    let mut pos = 0usize;
    while pos <= last_nl {
        let Some(rel_nl) = slice[pos..=last_nl].iter().position(|&b| b == b'\n') else {
            break;
        };
        let nl = pos + rel_nl;
        let line_start = base_offset + pos as u64;
        let line = String::from_utf8_lossy(&slice[pos..nl]);
        pos = nl + 1;
        if line.is_empty() {
            continue;
        }
        if let Ok(entry) = serde_json::from_str::<Value>(&line) {
            if let Some(m) = filter_codex_entry(&entry, line_start, file_mtime_ms) {
                messages.push(m);
            }
        }
    }
    let last_end = (last_nl + 1) as u64;
    let partial = (last_nl + 1) < slice.len();
    (messages, last_end, partial)
}

fn list_threads(codex_home: &Path) -> Vec<ThreadInfo> {
    let db_path = codex_home.join("state_5.sqlite");
    if !db_path.is_file() {
        return Vec::new();
    }
    let Ok(conn) = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return Vec::new();
    };
    let _ = conn.busy_timeout(Duration::from_millis(1500));

    let mut project_roots: Vec<(String, String, String)> = Vec::new();
    if let Ok(mut stmt) =
        conn.prepare("SELECT project_id, path FROM project_roots ORDER BY position ASC")
    {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0).unwrap_or_default(),
                r.get::<_, String>(1).unwrap_or_default(),
            ))
        }) {
            for (pid, p_raw) in rows.flatten() {
                let p = normalize_cwd(&p_raw);
                if !pid.is_empty() && !p.is_empty() {
                    project_roots.push((pid, p.clone(), norm_key(&p)));
                }
            }
        }
    }
    project_roots.sort_by(|a, b| b.2.len().cmp(&a.2.len()));

    let mut cols: HashSet<String> = HashSet::new();
    if let Ok(mut s) = conn.prepare("PRAGMA table_info(threads)") {
        if let Ok(rows) = s.query_map([], |r| r.get::<_, String>(1)) {
            for c in rows.flatten() {
                cols.insert(c);
            }
        }
    }
    let has = |c: &str| cols.contains(c);
    let col = |c: &'static str| if has(c) { c } else { "''" };
    let sql = format!(
        "SELECT id, rollout_path, cwd, archived, title, name, first_user_message,
                {} AS source, {} AS thread_source, {} AS originator,
                {} AS attached_thread_parent_id, {} AS project_id
         FROM threads",
        col("source"),
        col("thread_source"),
        col("originator"),
        col("attached_thread_parent_id"),
        col("project_id")
    );
    let mut out = Vec::new();
    if let Ok(mut stmt) = conn.prepare(&sql) {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0).unwrap_or_default(),
                r.get::<_, Option<String>>(1).ok().flatten().unwrap_or_default(),
                r.get::<_, Option<String>>(2).ok().flatten().unwrap_or_default(),
                r.get::<_, Option<i64>>(3).ok().flatten().unwrap_or(0),
                r.get::<_, Option<String>>(4).ok().flatten().unwrap_or_default(),
                r.get::<_, Option<String>>(5).ok().flatten().unwrap_or_default(),
                r.get::<_, Option<String>>(6).ok().flatten().unwrap_or_default(),
                r.get::<_, Option<String>>(7).ok().flatten().unwrap_or_default(),
                r.get::<_, Option<String>>(8).ok().flatten().unwrap_or_default(),
                r.get::<_, Option<String>>(9).ok().flatten().unwrap_or_default(),
                r.get::<_, Option<String>>(10).ok().flatten().unwrap_or_default(),
                r.get::<_, Option<String>>(11).ok().flatten().unwrap_or_default(),
            ))
        }) {
            for (id, rollout, cwd_raw, archived, title, name, first_msg, source, tsrc, orig, parent, pid) in rows.flatten() {
                let id = id.trim().to_string();
                let cwd = normalize_cwd(&cwd_raw);
                let ws_norm = norm_key(&cwd);
                if id.is_empty() || ws_norm.is_empty() {
                    continue;
                }
                let mut workspace = cwd.clone();
                if let Some((_, root, _)) = project_roots
                    .iter()
                    .find(|(rpid, _, _)| !pid.is_empty() && rpid == &pid)
                    .or_else(|| {
                        project_roots
                            .iter()
                            .find(|(_, _, rnorm)| ws_norm == *rnorm || ws_norm.starts_with(&format!("{rnorm}/")))
                    })
                {
                    workspace = root.clone();
                }
                let display_title = if !name.trim().is_empty() {
                    name
                } else if !title.trim().is_empty() {
                    title
                } else {
                    first_msg
                };
                let display_title = display_title
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(120)
                    .collect();
                out.push(ThreadInfo {
                    thread_id: id,
                    title: display_title,
                    cwd,
                    workspace,
                    archived: archived != 0,
                    rollout_path: normalize_cwd(&rollout),
                    source,
                    thread_source: tsrc,
                    originator: orig,
                    attached_parent: parent,
                });
            }
        }
    }
    out
}

async fn post_json_ok(client: &reqwest::Client, url: &str, agent_id: &str, payload: &Value) -> bool {
    let Ok(resp) = client
        .post(url)
        .header("x-mem3-agent", agent_id)
        .json(payload)
        .send()
        .await
    else {
        return false;
    };
    if resp.status().as_u16() != 200 {
        return false;
    }
    let Ok(data) = resp.json::<Value>().await else {
        return false;
    };
    data.get("ok").and_then(Value::as_bool) == Some(true)
        || data
            .get("data")
            .and_then(|d| d.get("ok"))
            .and_then(Value::as_bool)
            == Some(true)
}

pub async fn scan_once(cfg: &CodexConfig) {
    let state_file = std::env::var_os("CONSOLE_CODEX_TRANSCRIPT_STATE")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| cfg.state_dir.join("transcript-collector-state.json"));
    let memory_base = cfg.memory_url.trim_end_matches('/');
    if memory_base.is_empty() {
        return;
    }
    let mut state = match load_state(&state_file) {
        Some(s) => s,
        None => {
            let mut s = CollectorState {
                version: 1,
                initialized_at: Utc::now().timestamp_millis(),
                sessions: HashMap::new(),
            };
            for t in list_threads(&cfg.codex_home) {
                if thread_skipped(&t) {
                    continue;
                }
                let p = Path::new(&t.rollout_path);
                let Ok(meta) = fs::metadata(p) else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let Ok(bytes) = fs::read(p) else {
                    continue;
                };
                let off = last_complete_line_offset(&bytes);
                let mtime_ms = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                s.sessions.insert(
                    t.thread_id,
                    SessionRec {
                        cursor: stringify_offset(off),
                        baseline_pos: stringify_offset(off),
                        source_path: t.rollout_path,
                        workspace: t.workspace,
                        title: t.title,
                        status: if t.archived { "archived" } else { "active" }.into(),
                        file_size: meta.len(),
                        file_mtime_ms: mtime_ms,
                    },
                );
            }
            save_state(&state_file, &s);
            return;
        }
    };

    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
    else {
        return;
    };
    let threads = list_threads(&cfg.codex_home);
    let mut seen: HashSet<String> = HashSet::new();
    let mut archived_by_id: HashMap<String, bool> = HashMap::new();
    for t in &threads {
        archived_by_id.insert(t.thread_id.clone(), t.archived);
    }

    for t in threads {
        if thread_skipped(&t) {
            continue;
        }
        seen.insert(t.thread_id.clone());
        let p = Path::new(&t.rollout_path);
        let Ok(meta) = fs::metadata(p) else {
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
        let status_now = if t.archived { "archived" } else { "active" };
        let is_new = !state.sessions.contains_key(&t.thread_id);
        let prev_status = state
            .sessions
            .get(&t.thread_id)
            .map(|r| r.status.clone())
            .unwrap_or_else(|| "active".into());
        if let Some(prev) = state.sessions.get(&t.thread_id) {
            if prev.file_size == file_size
                && prev.file_mtime_ms == mtime_ms
                && prev.status == status_now
            {
                continue;
            }
        }
        let Ok(buf) = fs::read(p) else {
            continue;
        };
        let baseline_off = if is_new {
            0
        } else {
            state
                .sessions
                .get(&t.thread_id)
                .map(|r| parse_byte_offset(&r.baseline_pos))
                .unwrap_or(0)
        };
        let mut start_off = if is_new {
            0
        } else {
            state
                .sessions
                .get(&t.thread_id)
                .map(|r| parse_byte_offset(&r.cursor))
                .unwrap_or(baseline_off)
        };
        let mut truncate_after_seq: Option<i64> = None;
        if !is_new && file_size < start_off {
            start_off = if baseline_off <= file_size {
                baseline_off
            } else {
                0
            };
            truncate_after_seq = Some(-1);
        }
        if start_off > file_size {
            start_off = file_size;
        }
        let (messages, last_end, partial) =
            parse_jsonl_slice(&buf[start_off as usize..], mtime_ms, start_off);
        if truncate_after_seq.is_some() {
            let full_end = (start_off + last_end) as usize;
            let mut max_ord = -1i64;
            let mut pos = 0usize;
            while pos < full_end && pos < buf.len() {
                let Some(rel_nl) = buf[pos..full_end.min(buf.len())].iter().position(|&b| b == b'\n') else {
                    break;
                };
                let nl = pos + rel_nl;
                let line = String::from_utf8_lossy(&buf[pos..nl]);
                if let Ok(ev) = serde_json::from_str::<Value>(&line) {
                    let ord = ev.get("ordinal").and_then(Value::as_i64).unwrap_or(pos as i64);
                    if ord > max_ord {
                        max_ord = ord;
                    }
                }
                pos = nl + 1;
            }
            truncate_after_seq = Some(max_ord);
        }
        let latest_cursor = start_off + last_end;
        state
            .sessions
            .entry(t.thread_id.clone())
            .or_insert_with(|| SessionRec {
                cursor: stringify_offset(start_off),
                baseline_pos: stringify_offset(baseline_off),
                source_path: t.rollout_path.clone(),
                workspace: t.workspace.clone(),
                title: t.title.clone(),
                status: "active".into(),
                file_size: 0,
                file_mtime_ms: 0,
            });
        let need_post = !messages.is_empty() || is_new || truncate_after_seq.is_some();
        let mut failed = false;
        if need_post {
            let chunks: Vec<&[Value]> = if messages.is_empty() {
                vec![&[]]
            } else {
                messages.chunks(INGEST_BATCH_MAX).collect()
            };
            let count = chunks.len();
            for (gi, chunk) in chunks.into_iter().enumerate() {
                let is_last = gi + 1 == count;
                let group_cursor = if is_last { latest_cursor } else { start_off };
                let payload = json!({
                    "host": "codex",
                    "agentId": cfg.agent_id,
                    "sessionId": t.thread_id,
                    "workspace": t.workspace,
                    "title": t.title,
                    "sourcePath": t.rollout_path,
                    "status": status_now,
                    "cursor": stringify_offset(group_cursor),
                    "baselinePos": stringify_offset(baseline_off),
                    "branchReplaces": [],
                    "truncateAfterSeq": if gi == 0 { truncate_after_seq } else { None },
                    "messages": chunk,
                });
                let ok = post_json_ok(
                    &client,
                    &format!("{memory_base}/transcript/ingest"),
                    &cfg.agent_id,
                    &payload,
                )
                .await;
                if !ok {
                    failed = true;
                    break;
                }
                if let Some(rec) = state.sessions.get_mut(&t.thread_id) {
                    rec.cursor = stringify_offset(group_cursor);
                    rec.baseline_pos = stringify_offset(baseline_off);
                    rec.source_path = t.rollout_path.clone();
                    rec.workspace = t.workspace.clone();
                    rec.title = t.title.clone();
                    rec.status = status_now.into();
                }
                save_state(&state_file, &state);
            }
        } else if last_end > 0 || truncate_after_seq.is_some() {
            if let Some(rec) = state.sessions.get_mut(&t.thread_id) {
                rec.cursor = stringify_offset(latest_cursor);
            }
        }
        if failed {
            continue;
        }
        if let Some(rec) = state.sessions.get_mut(&t.thread_id) {
            if !partial {
                rec.file_size = file_size;
                rec.file_mtime_ms = mtime_ms;
            }
            rec.workspace = t.workspace.clone();
            rec.title = t.title.clone();
            rec.source_path = t.rollout_path.clone();
            rec.status = status_now.into();
        }
        save_state(&state_file, &state);
        if t.archived && prev_status != "archived" {
            let status_payload = json!({
                "agentId": cfg.agent_id,
                "sessionId": t.thread_id,
                "status": "archived",
                "host": "codex",
            });
            if post_json_ok(
                &client,
                &format!("{memory_base}/transcript/session-status"),
                &cfg.agent_id,
                &status_payload,
            )
            .await
            {
                if let Some(rec) = state.sessions.get_mut(&t.thread_id) {
                    rec.status = "archived".into();
                }
                save_state(&state_file, &state);
            }
        }
    }

    // Report archived/deleted for previously tracked threads that vanished.
    let ids: Vec<String> = state.sessions.keys().cloned().collect();
    for sid in ids {
        if seen.contains(&sid) {
            continue;
        }
        let Some(rec) = state.sessions.get(&sid) else {
            continue;
        };
        if rec.status == "deleted" {
            continue;
        }
        let is_archived = archived_by_id.get(&sid).copied().unwrap_or(false);
        let want = if is_archived { "archived" } else { "deleted" };
        if rec.status == want {
            continue;
        }
        let exists = !rec.source_path.is_empty() && Path::new(&rec.source_path).exists();
        if !exists || is_archived {
            let status_payload = json!({
                "agentId": cfg.agent_id,
                "sessionId": sid,
                "status": want,
                "host": "codex",
            });
            if post_json_ok(
                &client,
                &format!("{memory_base}/transcript/session-status"),
                &cfg.agent_id,
                &status_payload,
            )
            .await
            {
                if let Some(rec) = state.sessions.get_mut(&sid) {
                    rec.status = want.into();
                }
                save_state(&state_file, &state);
            }
        }
    }
}
