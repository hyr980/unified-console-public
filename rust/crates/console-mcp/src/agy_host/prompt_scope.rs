//! Antigravity subagent prompt filter (mirrors `host/antigravity/lib/prompt-scope.mjs`).

use super::config::AgyConfig;
use rusqlite::{params, Connection, OpenFlags};
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

fn is_subagent_payload(payload: &Value) -> bool {
    if payload.get("isSubagent").and_then(Value::as_bool) == Some(true)
        || payload.get("is_subagent").and_then(Value::as_bool) == Some(true)
        || payload.get("origin").and_then(Value::as_str) == Some("subagent")
    {
        return true;
    }
    for k in ["parentConversationId", "parent_conversation_id"] {
        if payload
            .get(k)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            return true;
        }
    }
    payload
        .get("delegationDepth")
        .and_then(Value::as_f64)
        .is_some_and(|d| d > 0.0)
}

fn classify_in_summaries_db(conversation_id: &str, db_path: &Path) -> &'static str {
    if !db_path.is_file() {
        return "main";
    }
    let conn = match Connection::open_with_flags(
        db_path,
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
    let mut saw_busy = false;
    match conn.query_row(
        "SELECT COALESCE(parent_conversation_id, '') FROM conversation_summaries WHERE conversation_id = ?1 LIMIT 1",
        params![conversation_id],
        |r| r.get::<_, String>(0),
    ) {
        Ok(parent) if !parent.trim().is_empty() => return "subagent",
        Ok(_) => {}
        Err(rusqlite::Error::SqliteFailure(e, _))
            if e.code == rusqlite::ErrorCode::DatabaseBusy
                || e.code == rusqlite::ErrorCode::DatabaseLocked =>
        {
            saw_busy = true;
        }
        Err(_) => {}
    }
    match conn.query_row(
        "SELECT 1 FROM conversation_parents WHERE conversation_id = ?1 LIMIT 1",
        params![conversation_id],
        |_| Ok(()),
    ) {
        Ok(()) => return "subagent",
        Err(rusqlite::Error::SqliteFailure(e, _))
            if e.code == rusqlite::ErrorCode::DatabaseBusy
                || e.code == rusqlite::ErrorCode::DatabaseLocked =>
        {
            saw_busy = true;
        }
        Err(_) => {}
    }
    if saw_busy { "unknown" } else { "main" }
}

pub fn should_skip_subagent_prompt(payload: &Value, cfg: &AgyConfig) -> bool {
    if !cfg.subagent_prompt_filter {
        return false;
    }
    if is_subagent_payload(payload) {
        return true;
    }
    let cid = payload
        .get("conversationId")
        .or_else(|| payload.get("conversation_id"))
        .or_else(|| payload.get("sessionId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if cid.is_empty() {
        return false;
    }
    matches!(
        classify_in_summaries_db(cid, &cfg.summaries_db_path),
        "subagent" | "unknown"
    )
}
