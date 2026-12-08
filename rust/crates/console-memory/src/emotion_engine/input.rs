//! Layer 1: Fact Input — parse, sanitize, and isolate inputs from `/emotion2/round` and `/emotion2/event`.
//!
//! Hard invariants:
//! - User utterances (`userText`, `text`, `utterance`) are NEVER parsed into Agent emotions and NEVER copied into `cause_zh`.
//! - Bogus debounce rounds (`steps == 0 && toolCalls > 0`) are rejected before appraisal.
//! - `check_key` ONLY accepts scoped, hashed `v2:(id|cmd|file|mcp):<hex>` keys. Legacy broad keys
//!   (`cmd:cargo_test`, `file:emotion.rs`, `tool:unity_compile`), raw paths/commands, and error codes
//!   are strictly rejected (`None`) so old broad keys can never mis-match new checks.
//! - Raw workspace paths are hashed into `ws:<16hex>` so raw filesystem paths never enter the DB.
//! - `check_label` is restricted to short safe labels containing no raw paths, flags, or secrets.

use crate::emotion_engine::types::{
    EmotionKind, ExplicitEventInput, RoundFact, ToolCheckEvent, VerifiedOutcome,
};
use crate::sha256::sha256_hex;
use chrono::Utc;
use serde_json::Value;

const MAX_TOOL_EVENTS: usize = 64;
const MAX_CAUSE_LEN: usize = 80;
const MAX_SAFE_LABEL_LEN: usize = 24;

/// Strictly validate a v2 scoped hashed check key: `v2:(id|cmd|file|mcp):<16..=64 hex>`.
/// Legacy unprefixed broad keys (`cmd:*`, `file:*`, `tool:*`), raw paths/commands, and error codes
/// all return `None`.
pub fn sanitize_check_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let rest = trimmed.strip_prefix("v2:")?;
    let (kind, digest) = rest.split_once(':')?;
    if !matches!(kind, "id" | "cmd" | "file" | "mcp") {
        return None;
    }
    if digest.len() < 16 || digest.len() > 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("v2:{kind}:{digest}"))
}

/// Convert a raw or pre-hashed workspace string into a privacy-safe `ws:<16hex>` key.
/// Never stores raw filesystem paths in the emotion DB.
pub fn sanitize_workspace_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(hex_part) = lower.strip_prefix("ws:") {
        if hex_part.len() == 16 && hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return format!("ws:{hex_part}");
        }
    }
    let mut norm = trimmed.replace('\\', "/");
    while norm.len() > 1 && norm.ends_with('/') {
        norm.pop();
    }
    // Normalize Windows drive letter case (e.g. C:/... -> c:/...)
    if norm.len() >= 2 && norm.as_bytes()[1] == b':' {
        norm = norm.to_ascii_lowercase();
    }
    let digest = sha256_hex(&format!("ws\0{norm}"));
    format!("ws:{}", &digest[..16])
}

/// Sanitize a short safe display label for auto-generated blocker causes.
/// Rejects raw paths, command flags, URLs, secrets, and raw logs.
pub fn sanitize_safe_label(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('=')
        || trimmed.contains("--")
        || trimmed.contains("://")
        || trimmed.contains('|')
        || trimmed.contains(';')
        || trimmed.contains('$')
        || lower.starts_with("round ")
        || lower.contains("token")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("apikey")
        || lower.contains("api_key")
    {
        return None;
    }
    let truncated: String = trimmed.chars().take(MAX_SAFE_LABEL_LEN).collect();
    if truncated.is_empty() {
        None
    } else {
        Some(truncated)
    }
}

/// Sanitize a human-readable Chinese cause. Rejects raw `Round ?:` system logs and control chars.
pub fn sanitize_cause(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("round ") && lower.contains(':') {
        return None;
    }
    let truncated: String = trimmed.chars().take(MAX_CAUSE_LEN).collect();
    if truncated.is_empty() {
        None
    } else {
        Some(truncated)
    }
}

fn sanitize_short_token(raw: &str, max_len: usize) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(max_len)
        .collect();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// Parse and sanitize `POST /emotion2/round` payload into a `RoundFact`.
pub fn parse_round_fact(body: &Value) -> Result<RoundFact, &'static str> {
    let steps = body.get("steps").and_then(Value::as_i64).unwrap_or(0);
    let tool_calls = body.get("toolCalls").and_then(Value::as_i64).unwrap_or(0);
    let tool_fails = body.get("toolFails").and_then(Value::as_i64).unwrap_or(0);
    let aborted = body.get("aborted").and_then(Value::as_bool).unwrap_or(false);

    if steps == 0 && tool_calls > 0 {
        return Err("bogus-round-zero-steps");
    }

    let round_id = body
        .get("roundId")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .chars()
        .take(128)
        .collect::<String>();
    let session_id = body
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .chars()
        .take(128)
        .collect::<String>();
    let workspace_key = body
        .get("workspaceKey")
        .or_else(|| body.get("workspace"))
        .and_then(Value::as_str)
        .map(sanitize_workspace_key)
        .unwrap_or_default();
    let wall_at = body
        .get("wallAt")
        .and_then(Value::as_i64)
        .unwrap_or_else(|| Utc::now().timestamp_millis());
    let duration_ms = body
        .get("durationMs")
        .and_then(Value::as_i64)
        .filter(|&d| d >= 0);
    let task_key = body
        .get("taskKey")
        .or_else(|| body.get("checkKey"))
        .and_then(Value::as_str)
        .and_then(sanitize_check_key);

    let mut tool_events = Vec::new();
    if let Some(arr) = body.get("toolEvents").and_then(Value::as_array) {
        for item in arr.iter().take(MAX_TOOL_EVENTS) {
            let tool = item
                .get("tool")
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
                .and_then(|s| sanitize_short_token(s, 48))
                .unwrap_or_default();
            let ok = item
                .get("ok")
                .and_then(Value::as_bool)
                .unwrap_or_else(|| !item.get("isError").and_then(Value::as_bool).unwrap_or(false));
            // Strictly accept ONLY v2 scoped hashed keys. Never synthesize from errorCode or tool name!
            let check_key = item
                .get("checkKey")
                .or_else(|| item.get("taskKey"))
                .and_then(Value::as_str)
                .and_then(sanitize_check_key);
            let check_label = item
                .get("checkLabel")
                .or_else(|| item.get("label"))
                .and_then(Value::as_str)
                .and_then(sanitize_safe_label);
            let error_code = item
                .get("errorCode")
                .and_then(Value::as_str)
                .and_then(|s| sanitize_short_token(s, 32));

            tool_events.push(ToolCheckEvent {
                tool,
                check_key,
                check_label,
                ok,
                error_code,
            });
        }
    }

    let verified_outcome = body.get("verifiedOutcome").and_then(|v| {
        let verified = v.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let key = v
            .get("taskKey")
            .or_else(|| v.get("checkKey"))
            .and_then(Value::as_str)
            .and_then(sanitize_check_key)?;
        let label_zh = v
            .get("labelZh")
            .or_else(|| v.get("label"))
            .and_then(Value::as_str)
            .and_then(sanitize_cause)?;
        Some(VerifiedOutcome {
            task_key: key,
            label_zh,
            verified,
        })
    });

    Ok(RoundFact {
        round_id,
        session_id,
        workspace_key,
        steps,
        tool_calls,
        tool_fails,
        aborted,
        wall_at,
        duration_ms,
        task_key,
        tool_events,
        verified_outcome,
    })
}

/// Parse and validate `POST /emotion2/event` (and MCP `feel`) payload.
pub fn parse_explicit_event(body: &Value) -> Result<ExplicitEventInput, (&'static str, &'static str)> {
    let scope = body
        .get("scope")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| matches!(*s, "task" | "relation" | "self"))
        .unwrap_or("task")
        .to_string();

    let raw_emotion = body
        .get("emotion")
        .or_else(|| body.get("zh"))
        .or_else(|| body.get("en"))
        .and_then(Value::as_str)
        .unwrap_or("");

    let emotion = EmotionKind::parse(raw_emotion, &scope).ok_or((
        "invalid-emotion",
        "emotion 必须是 10+1 标准枚举或受支持的别名",
    ))?;

    let raw_cause = body
        .get("causeZh")
        .or_else(|| body.get("cause"))
        .or_else(|| body.get("reason"))
        .and_then(Value::as_str)
        .unwrap_or("");

    let cause_zh = if emotion == EmotionKind::Calm {
        String::new()
    } else {
        sanitize_cause(raw_cause).ok_or((
            "missing-cause",
            "显式情绪事件必须提供具体的中文事实来由（causeZh / reason），且不能是系统日志",
        ))?
    };

    let raw_intensity = body
        .get("intensity")
        .or_else(|| body.get("strength"))
        .or_else(|| body.get("importance"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.55);
    let intensity = raw_intensity.clamp(0.20, 0.95);

    let check_key = body
        .get("checkKey")
        .or_else(|| body.get("taskKey"))
        .and_then(Value::as_str)
        .and_then(sanitize_check_key);

    let workspace_key = body
        .get("workspaceKey")
        .or_else(|| body.get("workspace"))
        .and_then(Value::as_str)
        .map(sanitize_workspace_key)
        .unwrap_or_default();

    let session_id = body
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .chars()
        .take(128)
        .collect::<String>();

    let source = body
        .get("source")
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "explicit_feel" | "host_signal"))
        .unwrap_or("explicit_feel")
        .to_string();

    let wall_at = body
        .get("wallAt")
        .and_then(Value::as_i64)
        .unwrap_or_else(|| Utc::now().timestamp_millis());

    Ok(ExplicitEventInput {
        emotion,
        intensity,
        cause_zh,
        check_key,
        workspace_key,
        session_id,
        scope,
        source,
        wall_at,
    })
}
