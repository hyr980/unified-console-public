//! Dot persistent wake email queue (`dot-wake-queue.json`), matching `backend/office/dot-wake.js`.
//!   - Default disabled (`enabled = false`); controlled by `dot-wake-config.json` or `OFFICE_DOT_WAKE_ENABLED`.
//!   - Only structured `to` containing `"dot"` or `"@all"` is enqueued (idempotent by `seq`).
//!   - Excludes confirm-only (`task.ack`, `task.status` done), echo (`source == "dot"`),
//!     and bili / memory / maintenance messages.
//!   - Subject format: `[Dot Office Wake] #<seq>` (no raw message text).
//!   - Note: This module performs persistent queueing only; external Gmail OAuth dispatch is NOT triggered automatically.

use crate::wake::is_confirm_only;
use chrono::Utc;
use console_shared::store::{read_json_value, write_json_atomic};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub const DOT_ID: &str = "dot";
pub const MAX_SENT_HISTORY: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DotWakeClass {
    Wake { kind: &'static str },
    Skip { reason: &'static str },
}

fn is_excluded_source_or_type(msg: &Value) -> bool {
    let src = msg.get("source").and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase();
    let mtype = msg.get("type").and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase();
    let id = msg.get("id").and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase();
    let kind = msg
        .get("data")
        .and_then(|d| d.get("kind"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if matches!(src.as_str(), "bili" | "memory" | "maintenance") {
        return true;
    }
    if mtype.starts_with("bili.") || mtype.starts_with("memory.") || mtype.starts_with("maint.") {
        return true;
    }
    if id.starts_with("bili-") || id.starts_with("maint-") || id.starts_with("dream-") {
        return true;
    }
    if matches!(kind.as_str(), "bili" | "memory" | "maintenance") {
        return true;
    }
    false
}

/// Pure classification matching `classifyDotWake` in `backend/office/dot-wake.js`.
pub fn classify_dot_wake(msg: &Value) -> DotWakeClass {
    let seq = msg.get("seq").and_then(|v| v.as_u64()).unwrap_or(0);
    if seq == 0 {
        return DotWakeClass::Skip { reason: "missing-seq" };
    }
    if is_confirm_only(msg) {
        return DotWakeClass::Skip { reason: "confirm-only" };
    }
    if msg.get("source").and_then(|v| v.as_str()) == Some(DOT_ID) {
        return DotWakeClass::Skip { reason: "echo" };
    }
    if is_excluded_source_or_type(msg) {
        return DotWakeClass::Skip { reason: "excluded-source-or-type" };
    }
    let Some(to) = msg.get("to").and_then(|v| v.as_array()) else {
        return DotWakeClass::Skip { reason: "not-addressed-to-dot" };
    };
    let has_direct = to.iter().any(|x| x.as_str() == Some(DOT_ID));
    let has_all = to.iter().any(|x| x.as_str() == Some("@all"));
    if !has_direct && !has_all {
        return DotWakeClass::Skip { reason: "not-addressed-to-dot" };
    }
    let kind = if has_all && !has_direct { "all" } else { "direct" };
    DotWakeClass::Wake { kind }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DotWakeItem {
    pub seq: u64,
    #[serde(default)]
    pub msg_id: String,
    #[serde(default)]
    pub source: String,
    pub kind: String,
    pub status: String,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub next_retry_at: i64,
    #[serde(default)]
    pub last_error: String,
    #[serde(default)]
    pub created_at: String,
}

#[derive(Clone)]
pub struct DotWakeQueue {
    pub config_path: PathBuf,
    pub queue_path: PathBuf,
    items: Arc<Mutex<Vec<DotWakeItem>>>,
    last_error: Arc<Mutex<String>>,
}

impl DotWakeQueue {
    pub fn new(office_dir: PathBuf) -> Self {
        let config_path = std::env::var("OFFICE_DOT_WAKE_CONFIG")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| office_dir.join("dot-wake-config.json"));
        let queue_path = office_dir.join("dot-wake-queue.json");
        let loaded = read_json_value(&queue_path)
            .and_then(|v| v.get("items").cloned())
            .and_then(|arr| serde_json::from_value::<Vec<DotWakeItem>>(arr).ok())
            .unwrap_or_default();
        Self {
            config_path,
            queue_path,
            items: Arc::new(Mutex::new(loaded)),
            last_error: Arc::new(Mutex::new(String::new())),
        }
    }

    fn load_enabled_and_configured(&self) -> (bool, bool) {
        let cfg = read_json_value(&self.config_path).unwrap_or_else(|| json!({}));
        let enabled = if let Ok(ev) = std::env::var("OFFICE_DOT_WAKE_ENABLED") {
            matches!(ev.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
        } else {
            cfg.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false)
        };
        let has = |k: &str| {
            cfg.get(k)
                .and_then(|v| v.as_str())
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false)
        };
        let configured = has("clientId") && has("clientSecret") && has("refreshToken") && has("to");
        (enabled, configured)
    }

    fn save_locked(&self, list: &mut Vec<DotWakeItem>) {
        let mut pending: Vec<DotWakeItem> = list.iter().filter(|i| i.status != "sent").cloned().collect();
        let mut sent: Vec<DotWakeItem> = list.iter().filter(|i| i.status == "sent").cloned().collect();
        if sent.len() > MAX_SENT_HISTORY {
            let drop = sent.len() - MAX_SENT_HISTORY;
            sent.drain(0..drop);
        }
        sent.append(&mut pending);
        sent.sort_by_key(|i| i.seq);
        *list = sent;
        let _ = write_json_atomic(&self.queue_path, &json!({ "version": 1, "items": &*list }));
    }

    /// Synchronously enqueue a ledgered message for Dot wake (idempotent by `seq`).
    /// Never blocks message delivery and never sends real emails in this crate.
    pub fn enqueue(&self, msg: &Value) -> Value {
        let (enabled, _) = self.load_enabled_and_configured();
        if !enabled {
            return json!({ "queued": false, "reason": "disabled" });
        }
        let kind = match classify_dot_wake(msg) {
            DotWakeClass::Wake { kind } => kind,
            DotWakeClass::Skip { reason } => return json!({ "queued": false, "reason": reason }),
        };
        let seq = msg.get("seq").and_then(|v| v.as_u64()).unwrap_or(0);
        let mut g = self.items.lock().unwrap();
        if let Some(ex) = g.iter().find(|i| i.seq == seq) {
            return json!({
                "queued": false,
                "duplicate": true,
                "seq": seq,
                "kind": ex.kind,
                "reason": "duplicate-seq",
            });
        }
        let entry = DotWakeItem {
            seq,
            msg_id: msg.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            source: msg.get("source").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            kind: kind.to_string(),
            status: "pending".to_string(),
            attempts: 0,
            next_retry_at: 0,
            last_error: String::new(),
            created_at: Utc::now().to_rfc3339(),
        };
        g.push(entry);
        self.save_locked(&mut g);
        json!({ "queued": true, "seq": seq, "kind": kind })
    }

    pub fn get_status(&self) -> Value {
        let (enabled, configured) = self.load_enabled_and_configured();
        let g = self.items.lock().unwrap();
        let pending_count = g.iter().filter(|i| i.status == "pending").count();
        let sent_count = g.iter().filter(|i| i.status == "sent").count();
        json!({
            "enabled": enabled,
            "configured": configured,
            "pendingCount": pending_count,
            "sentCount": sent_count,
            "lastError": self.last_error.lock().unwrap().clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn dot_wake_classifies_and_enqueues_idempotently_when_enabled() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().to_path_buf();
        let q = DotWakeQueue::new(dir.clone());

        // Disabled by default
        let msg = json!({ "seq": 7, "id": "m7", "source": "fish", "type": "chat.message", "to": ["dot"], "data": {} });
        assert_eq!(q.enqueue(&msg)["reason"], "disabled");

        // Enable in config
        write_json_atomic(&dir.join("dot-wake-config.json"), &json!({ "enabled": true })).unwrap();
        let r1 = q.enqueue(&msg);
        assert_eq!(r1["queued"], true);
        assert_eq!(r1["kind"], "direct");
        let r2 = q.enqueue(&msg);
        assert_eq!(r2["queued"], false);
        assert_eq!(r2["duplicate"], true);

        // Confirm-only & bili excluded
        let ack = json!({ "seq": 8, "id": "m8", "source": "fish", "type": "task.ack", "to": ["dot"], "data": {} });
        assert_eq!(q.enqueue(&ack)["reason"], "confirm-only");
        let bili = json!({ "seq": 9, "id": "bili-9", "source": "system", "type": "chat.message", "to": ["dot"], "data": {} });
        assert_eq!(q.enqueue(&bili)["reason"], "excluded-source-or-type");
    }
}
