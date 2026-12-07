//! Dot persistent wake email queue (`dot-wake-queue.json`), matching `backend/office/dot-wake.js`.
//!   - Default disabled (`enabled = false`); controlled by `dot-wake-config.json` or `OFFICE_DOT_WAKE_ENABLED`.
//!   - Only structured `to` containing `"dot"` or `"@all"` is enqueued (idempotent by `seq`).
//!   - Excludes confirm-only (`task.ack`, `task.status` done), echo (`source == "dot"`),
//!     and bili / memory / maintenance messages.
//!   - Subject format: `[Dot Office Wake] #<seq>` (no raw message text).
//!   - One background worker dispatches opted-in mail without waiting on Gmail in the message path.

mod gmail;

use self::gmail::{GmailConfig, GmailSender};
use crate::wake::is_confirm_only;
use chrono::Utc;
use console_shared::store::{read_json_value, write_json_atomic};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const DOT_ID: &str = "dot";
pub const MAX_SENT_HISTORY: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DotWakeClass {
    Wake { kind: &'static str },
    Skip { reason: &'static str },
}

fn is_excluded_source_or_type(msg: &Value) -> bool {
    let src = msg
        .get("source")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mtype = msg
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let id = msg
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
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
        return DotWakeClass::Skip {
            reason: "missing-seq",
        };
    }
    if is_confirm_only(msg) {
        return DotWakeClass::Skip {
            reason: "confirm-only",
        };
    }
    if msg.get("source").and_then(|v| v.as_str()) == Some(DOT_ID) {
        return DotWakeClass::Skip { reason: "echo" };
    }
    if is_excluded_source_or_type(msg) {
        return DotWakeClass::Skip {
            reason: "excluded-source-or-type",
        };
    }
    let Some(to) = msg.get("to").and_then(|v| v.as_array()) else {
        return DotWakeClass::Skip {
            reason: "not-addressed-to-dot",
        };
    };
    let has_direct = to.iter().any(|x| x.as_str() == Some(DOT_ID));
    let has_all = to.iter().any(|x| x.as_str() == Some("@all"));
    if !has_direct && !has_all {
        return DotWakeClass::Skip {
            reason: "not-addressed-to-dot",
        };
    }
    let kind = if has_all && !has_direct {
        "all"
    } else {
        "direct"
    };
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
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sent_at: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub gmail_message_id: String,
}

#[derive(Clone)]
pub struct DotWakeQueue {
    pub config_path: PathBuf,
    pub queue_path: PathBuf,
    items: Arc<Mutex<Vec<DotWakeItem>>>,
    last_error: Arc<Mutex<String>>,
    queue_readable: bool,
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
            .and_then(|arr| serde_json::from_value::<Vec<DotWakeItem>>(arr).ok());
        let queue_readable = loaded.is_some() || matches!(queue_path.try_exists(), Ok(false));
        Self {
            config_path,
            queue_path,
            items: Arc::new(Mutex::new(loaded.unwrap_or_default())),
            last_error: Arc::new(Mutex::new(if queue_readable {
                String::new()
            } else {
                "queue-read-failed".into()
            })),
            queue_readable,
        }
    }

    fn load_config(&self) -> (bool, Option<GmailConfig>) {
        let cfg = read_json_value(&self.config_path).unwrap_or_else(|| json!({}));
        let enabled = if let Ok(ev) = std::env::var("OFFICE_DOT_WAKE_ENABLED") {
            matches!(
                ev.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        } else {
            cfg.get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        };
        (
            enabled,
            GmailConfig::parse(&cfg, |key| std::env::var(key).ok()),
        )
    }

    fn save_locked(&self, list: &mut Vec<DotWakeItem>) -> std::io::Result<()> {
        let mut pending: Vec<DotWakeItem> = list
            .iter()
            .filter(|i| i.status != "sent")
            .cloned()
            .collect();
        let mut sent: Vec<DotWakeItem> = list
            .iter()
            .filter(|i| i.status == "sent")
            .cloned()
            .collect();
        if sent.len() > MAX_SENT_HISTORY {
            let drop = sent.len() - MAX_SENT_HISTORY;
            sent.drain(0..drop);
        }
        sent.append(&mut pending);
        sent.sort_by_key(|i| i.seq);
        write_json_atomic(&self.queue_path, &json!({ "version": 1, "items": &sent }))?;
        *list = sent;
        Ok(())
    }

    /// Synchronously enqueue a ledgered message for Dot wake (idempotent by `seq`).
    /// Does not make network calls on the office message path.
    pub fn enqueue(&self, msg: &Value) -> Value {
        let (enabled, _) = self.load_config();
        if !enabled {
            return json!({ "queued": false, "reason": "disabled" });
        }
        if !self.queue_readable {
            return json!({ "queued": false, "reason": "queue-read-failed" });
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
            msg_id: msg
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            source: msg
                .get("source")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            kind: kind.to_string(),
            status: "pending".to_string(),
            attempts: 0,
            next_retry_at: 0,
            last_error: String::new(),
            created_at: Utc::now().to_rfc3339(),
            sent_at: String::new(),
            gmail_message_id: String::new(),
        };
        g.push(entry);
        if self.save_locked(&mut g).is_err() {
            g.pop();
            *self.last_error.lock().unwrap() = "queue-write-failed".into();
            return json!({ "queued": false, "reason": "queue-write-failed" });
        }
        json!({ "queued": true, "seq": seq, "kind": kind })
    }

    fn next_due(&self, now: i64) -> Option<u64> {
        self.items
            .lock()
            .unwrap()
            .iter()
            .find(|item| item.seq > 0 && item.status == "pending" && item.next_retry_at <= now)
            .map(|item| item.seq)
    }

    fn record_attempt(&self, seq: u64, now: i64, result: Result<(), String>) -> bool {
        let mut items = self.items.lock().unwrap();
        if let Some(item) = items
            .iter_mut()
            .find(|i| i.seq == seq && i.status == "pending")
        {
            let mut last_error = self.last_error.lock().unwrap();
            match result {
                Ok(()) => {
                    item.status = "sent".into();
                    item.sent_at = Utc::now().to_rfc3339();
                    item.next_retry_at = 0;
                    item.last_error.clear();
                    last_error.clear();
                }
                Err(code) => {
                    let delays = [5_000, 15_000, 60_000, 300_000];
                    let delay = delays[(item.attempts as usize).min(delays.len() - 1)];
                    item.attempts = item.attempts.saturating_add(1);
                    item.next_retry_at = now.saturating_add(delay);
                    item.last_error.clone_from(&code);
                    *last_error = code;
                }
            }
        }
        if self.save_locked(&mut items).is_err() {
            *self.last_error.lock().unwrap() = "queue-write-failed".into();
            return false;
        }
        true
    }

    /// Start exactly once for the bound office server, not for each message/router.
    pub fn start_worker(&self) -> tokio::task::JoinHandle<()> {
        self.start_worker_with(GmailSender::new)
    }

    fn start_worker_with(
        &self,
        make_sender: impl Fn(GmailConfig) -> Result<GmailSender, String> + Send + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let queue = self.clone();
        tokio::spawn(async move {
            if !queue.queue_readable {
                return;
            }
            let mut ticker = tokio::time::interval(Duration::from_secs(1));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut sender: Option<GmailSender> = None;
            let mut persist_pending = false;
            loop {
                ticker.tick().await;
                if persist_pending {
                    // Keep the outcome in memory and retry the disk write, not the mail.
                    if queue.save_locked(&mut queue.items.lock().unwrap()).is_err() {
                        continue;
                    }
                    persist_pending = false;
                    let mut error = queue.last_error.lock().unwrap();
                    if error.as_str() == "queue-write-failed" {
                        error.clear();
                    }
                }
                let (enabled, cfg) = queue.load_config();
                if !enabled {
                    sender = None;
                    continue;
                }
                let Some(seq) = queue.next_due(Utc::now().timestamp_millis()) else {
                    continue;
                };
                let Some(cfg) = cfg else {
                    sender = None;
                    *queue.last_error.lock().unwrap() = "gmail-missing-or-invalid-config".into();
                    continue;
                };
                let result = if sender.as_ref().is_some_and(|s| s.matches(&cfg)) {
                    sender.as_mut().unwrap().send(seq).await
                } else {
                    match make_sender(cfg) {
                        Ok(next) => sender.insert(next).send(seq).await,
                        Err(code) => {
                            sender = None;
                            Err(code)
                        }
                    }
                };
                persist_pending = !queue.record_attempt(seq, Utc::now().timestamp_millis(), result);
            }
        })
    }

    pub fn get_status(&self) -> Value {
        let (enabled, cfg) = self.load_config();
        let g = self.items.lock().unwrap();
        let pending_count = g.iter().filter(|i| i.status == "pending").count();
        let sent_count = g.iter().filter(|i| i.status == "sent").count();
        json!({
            "enabled": enabled,
            "configured": cfg.is_some(),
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
    fn retry_and_sent_state_survive_reopening_queue() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().to_path_buf();
        write_json_atomic(
            &dir.join("dot-wake-queue.json"),
            &json!({"version": 1, "items": [
                {"seq": 4, "kind": "direct", "status": "sent", "gmailMessageId": "legacy"},
                {"seq": 5, "kind": "all", "status": "pending"}
            ]}),
        )
        .unwrap();
        let q = DotWakeQueue::new(dir.clone());
        assert_eq!(q.next_due(100), Some(5));
        assert!(q.record_attempt(5, 100, Err("gmail-http-429".into())));
        let q = DotWakeQueue::new(dir.clone());
        assert_eq!(q.next_due(5099), None);
        assert_eq!(q.next_due(5100), Some(5));
        assert!(q.record_attempt(5, 5100, Ok(())));
        let q = DotWakeQueue::new(dir);
        assert_eq!(q.get_status()["sentCount"], 2);
        assert_eq!(q.next_due(i64::MAX), None);
        assert_eq!(q.items.lock().unwrap()[0].gmail_message_id, "legacy");
    }

    #[test]
    fn dot_wake_classifies_and_enqueues_idempotently_when_enabled() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().to_path_buf();
        let q = DotWakeQueue::new(dir.clone());

        // Disabled by default
        let msg = json!({ "seq": 7, "id": "m7", "source": "fish", "type": "chat.message", "to": ["dot"], "data": {} });
        assert_eq!(q.enqueue(&msg)["reason"], "disabled");

        // Enable in config
        write_json_atomic(
            &dir.join("dot-wake-config.json"),
            &json!({ "enabled": true }),
        )
        .unwrap();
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
