//! Codex subagent prompt filter (mirrors `host/codex/lib/prompt-scope.mjs`).

use super::config::CodexConfig;
use rusqlite::{params, Connection, OpenFlags};
use serde_json::Value;
use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::time::Duration;

fn is_subagent_source_value(val: Option<&Value>) -> bool {
    let Some(v) = val else {
        return false;
    };
    match v {
        Value::String(s) => is_subagent_source_str(s),
        Value::Object(map) => {
            map.contains_key("subagent")
                || map.get("kind").and_then(Value::as_str) == Some("subagent")
        }
        _ => false,
    }
}

fn is_subagent_source_str(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() {
        return false;
    }
    if s == "subagent" || s == "guardian_review" {
        return true;
    }
    if s.starts_with('{') && s.ends_with('}') {
        if let Ok(parsed) = serde_json::from_str::<Value>(s) {
            return is_subagent_source_value(Some(&parsed));
        }
        if s.starts_with(r#"{"subagent""#) || s.starts_with(r#"{ "subagent""#) {
            return true;
        }
    }
    false
}

fn is_subagent_input(input: &Value) -> bool {
    if input.get("is_subagent").and_then(Value::as_bool) == Some(true)
        || input.get("isSubagent").and_then(Value::as_bool) == Some(true)
    {
        return true;
    }
    for key in [
        "parent_session_id",
        "parentSessionId",
        "attached_thread_parent_id",
    ] {
        if input
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            return true;
        }
    }
    for key in ["thread_source", "threadSource"] {
        if matches!(
            input.get(key).and_then(Value::as_str).map(str::trim),
            Some("subagent" | "guardian_review")
        ) {
            return true;
        }
    }
    is_subagent_source_value(input.get("source"))
}

fn classify_transcript_head(path: &Path) -> &'static str {
    let Ok(file) = File::open(path) else {
        return "missing";
    };
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return "missing";
    }
    let Ok(parsed) = serde_json::from_str::<Value>(line.trim()) else {
        return "missing";
    };
    let meta = if parsed.get("type").and_then(Value::as_str) == Some("session_meta") {
        parsed.get("payload").unwrap_or(&parsed)
    } else {
        &parsed
    };
    if is_subagent_source_value(meta.get("source")) {
        return "subagent";
    }
    if matches!(
        meta.get("thread_source").and_then(Value::as_str).map(str::trim),
        Some("subagent" | "guardian_review")
    ) {
        return "subagent";
    }
    if meta
        .get("attached_thread_parent_id")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return "subagent";
    }
    "main"
}

fn classify_in_state_db(session_id: &str, codex_home: &Path) -> &'static str {
    let db_path = codex_home.join("state_5.sqlite");
    if !db_path.is_file() {
        return "main";
    }
    let conn = match Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(c) => c,
        Err(rusqlite::Error::SqliteFailure(e, _))
            if e.code == rusqlite::ErrorCode::DatabaseBusy
                || e.code == rusqlite::ErrorCode::DatabaseLocked =>
        {
            return "unknown";
        }
        Err(_) => return "main",
    };
    let _ = conn.busy_timeout(Duration::from_millis(1500));
    let mut cols = HashSet::new();
    if let Ok(mut s) = conn.prepare("PRAGMA table_info(threads)") {
        if let Ok(rows) = s.query_map([], |r| r.get::<_, String>(1)) {
            for c in rows.flatten() {
                cols.insert(c);
            }
        }
    }
    if !cols.contains("id") {
        return "main";
    }
    let src_col = if cols.contains("source") {
        "COALESCE(source, '')"
    } else {
        "''"
    };
    let ts_col = if cols.contains("thread_source") {
        "COALESCE(thread_source, '')"
    } else {
        "''"
    };
    let parent_col = if cols.contains("attached_thread_parent_id") {
        "COALESCE(attached_thread_parent_id, '')"
    } else {
        "''"
    };
    let sql = format!("SELECT {src_col}, {ts_col}, {parent_col} FROM threads WHERE id = ?1 LIMIT 1");
    let row = conn.query_row(&sql, params![session_id], |r| {
        Ok((
            r.get::<_, String>(0).unwrap_or_default(),
            r.get::<_, String>(1).unwrap_or_default(),
            r.get::<_, String>(2).unwrap_or_default(),
        ))
    });
    match row {
        Ok((source, thread_source, parent)) => {
            if !parent.trim().is_empty()
                || is_subagent_source_str(&source)
                || matches!(thread_source.trim(), "subagent" | "guardian_review")
            {
                "subagent"
            } else {
                "main"
            }
        }
        Err(rusqlite::Error::QueryReturnedNoRows) => "main",
        Err(rusqlite::Error::SqliteFailure(e, _))
            if e.code == rusqlite::ErrorCode::DatabaseBusy
                || e.code == rusqlite::ErrorCode::DatabaseLocked =>
        {
            "unknown"
        }
        Err(_) => "main",
    }
}

pub fn should_skip_subagent_prompt(input: &Value, cfg: &CodexConfig) -> bool {
    if !cfg.subagent_prompt_filter {
        return false;
    }
    if is_subagent_input(input) {
        return true;
    }
    let sid = input
        .get("session_id")
        .or_else(|| input.get("sessionId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let db_status = if !sid.is_empty() {
        classify_in_state_db(sid, &cfg.codex_home)
    } else {
        "main"
    };
    if db_status == "subagent" {
        return true;
    }
    if let Some(tp) = input
        .get("transcript_path")
        .or_else(|| input.get("transcriptPath"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        let th = classify_transcript_head(Path::new(tp));
        if th == "subagent" {
            return true;
        }
        if th == "main" && db_status == "unknown" {
            return false;
        }
    }
    db_status == "unknown"
}
