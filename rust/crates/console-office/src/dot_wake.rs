//! Persistent wake email queues (`dot-wake-queue.json`, matching legacy `backend/office/dot-wake.js`).
//!   - Default disabled (`enabled = false`); controlled by `dot-wake-config.json` or `OFFICE_DOT_WAKE_ENABLED`.
//!   - Only structured `to` containing the target id or `"@all"` is enqueued (idempotent by `(target, seq)`).
//!   - Excludes confirm-only (`task.ack`, `task.status` done), echo (`source == target.id`),
//!     and bili / memory / maintenance messages.
//!   - Subject format: `<subjectPrefix> #<seq>` (no raw message text). Default prefix `[Dot Office Wake]`.
//!   - One background worker dispatches opted-in mail without waiting on Gmail in the message path.
//!
//! ⚠️ 2026-12-15: generalized from Dot-only to multi-target (`targets` list in dot-wake-config.json).
//!    Backward compatible: a legacy config (no `targets`) yields a single target `dot` using the old
//!    `to` address, and old queue items without a `target` field are read as target `dot`.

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
pub const DEFAULT_SUBJECT_PREFIX_DOT: &str = "[Dot Office Wake]";
// Separate v2 email wake references from legacy board.seq and keep integers JS-safe.
// This is transport-only, never a room cursor or public message ID.
pub const V2_WAKE_BASE: u64 = 1 << 52;
pub fn v2_wake_seq(cursor: u64) -> Option<u64> {
    (cursor > 0 && cursor < V2_WAKE_BASE).then(|| V2_WAKE_BASE + cursor)
}
pub fn v2_wake_cursor(seq: u64) -> Option<u64> {
    seq.checked_sub(V2_WAKE_BASE).filter(|&c| c > 0 && c < V2_WAKE_BASE)
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct V2WakeRef {
    pub room_id: String,
    pub delivery_id: String,
    pub text: String,
    #[serde(default)]
    pub from_session: String,
    #[serde(default)]
    pub reply_policy: String,
}


/// One wake target from `dot-wake-config.json`'s optional `targets` array.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeTarget {
    pub id: String,
    pub to: String,
    pub subject_prefix: String,
}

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
///
/// 2026-12-15: generalized to any target id (`classify_dot_wake_for`). Keep the old
/// `classify_dot_wake` wrapper for `dot` so existing callers/tests stay unchanged.
pub fn classify_dot_wake_for(msg: &Value, target_id: &str) -> DotWakeClass {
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
    if msg.get("source").and_then(|v| v.as_str()) == Some(target_id) {
        return DotWakeClass::Skip { reason: "echo" };
    }
    if is_excluded_source_or_type(msg) {
        return DotWakeClass::Skip {
            reason: "excluded-source-or-type",
        };
    }
    let Some(to) = msg.get("to").and_then(|v| v.as_array()) else {
        return DotWakeClass::Skip {
            reason: "not-addressed-to-target",
        };
    };
    let has_direct = to.iter().any(|x| x.as_str() == Some(target_id));
    let has_all = to.iter().any(|x| x.as_str() == Some("@all"));
    if !has_direct && !has_all {
        return DotWakeClass::Skip {
            reason: "not-addressed-to-target",
        };
    }
    let kind = if has_all && !has_direct {
        "all"
    } else {
        "direct"
    };
    DotWakeClass::Wake { kind }
}

/// Backward-compatible wrapper: classify for the `dot` target.
pub fn classify_dot_wake(msg: &Value) -> DotWakeClass {
    classify_dot_wake_for(msg, DOT_ID)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DotWakeItem {
    pub seq: u64,
    /// Target member id. 2026-12-15 (multi-target). Old queue files lack this field:
    /// empty string is treated as `dot` (see `item_target`).
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub msg_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v2: Option<V2WakeRef>,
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

impl DotWakeItem {
    /// Effective target id (legacy items without target are dot's).
    pub fn target_id(&self) -> &str {
        if self.target.is_empty() {
            DOT_ID
        } else {
            &self.target
        }
    }
}

#[derive(Clone)]
pub struct DotWakeQueue {
    pub config_path: PathBuf,
    pub queue_path: PathBuf,
    bridge_root: PathBuf,
    items: Arc<Mutex<Vec<DotWakeItem>>>,
    last_error: Arc<Mutex<String>>,
    queue_readable: bool,
}

impl DotWakeQueue {
    pub fn new(office_dir: PathBuf) -> Self {
        let root=office_dir.parent().unwrap_or(&office_dir).to_path_buf();
        Self::new_with_root(office_dir,root)
    }
    pub fn new_with_root(office_dir: PathBuf, bridge_root: PathBuf) -> Self {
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
            bridge_root,
            items: Arc::new(Mutex::new(loaded.unwrap_or_default())),
            last_error: Arc::new(Mutex::new(if queue_readable {
                String::new()
            } else {
                "queue-read-failed".into()
            })),
            queue_readable,
        }
    }

    /// Resolve the effective target list from config.
    ///
    /// - If `targets` is a non-empty array: each entry `{id, to, subjectPrefix?}`. Entries with
    ///   empty id/to are skipped; duplicate ids keep the first.
    /// - Otherwise: legacy single-target config ⇒ one target `dot` using `to` +
    ///   `[Dot Office Wake]` prefix (so old dot-wake-config.json keeps working unchanged).
    ///
    /// Per-target GmailConfig: reused OAuth credentials (clientId/secret/refreshToken/from/proxy)
    /// from the top level; `to` comes from the target entry (with optional per-target `from`
    /// override, else top-level `from`).
    fn load_targets(&self, cfg: &Value) -> Vec<(WakeTarget, Option<GmailConfig>)> {
        let env = |key: &str| std::env::var(key).ok();
        let mut out: Vec<(WakeTarget, Option<GmailConfig>)> = Vec::new();
        // ⚠️ 2026-12-17 M1：`targets` **字段存在**（哪怕清空成 []）＝新多目标配置，以它为准。
        //   以前数组为空会掉进下面的 legacy 分支读顶层 `to` ⇒ 设置页删光目标后旧 `to`（兼容镜像）
        //   仍被当 legacy dot 目标继续发信（已删目标复活）。只有真正没有 `targets` 字段的旧配置
        //   才走 legacy 单目标迁移。
        let has_targets_field = cfg.get("targets").map(|v| v.is_array()).unwrap_or(false);
        if let Some(arr) = cfg.get("targets").and_then(|v| v.as_array()) {
            for t in arr {
                let id = t
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                let to = t
                    .get("to")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                if id.is_empty() || to.is_empty() {
                    continue;
                }
                if out.iter().any(|(x, _)| x.id == id) {
                    continue;
                }
                let clean_prefix = sanitize_subject_prefix(
                    t.get("subjectPrefix").and_then(|v| v.as_str()).unwrap_or(""),
                );
                let subject_prefix = if clean_prefix.is_empty() {
                    default_subject_prefix(id)
                } else {
                    clean_prefix
                };
                // Build a per-target config view merging the shared OAuth credentials.
                let mut merged = cfg.clone();
                if let Some(obj) = merged.as_object_mut() {
                    obj.insert("to".into(), json!(to));
                    if let Some(from) = t.get("from").and_then(|v| v.as_str()) {
                        obj.insert("from".into(), json!(from));
                    }
                }
                let gmail = GmailConfig::parse(&merged, env);
                out.push((
                    WakeTarget {
                        id: id.to_string(),
                        to: to.to_string(),
                        subject_prefix,
                    },
                    gmail,
                ));
            }
        }
        if out.is_empty() && !has_targets_field {
            // Legacy single-target config (no `targets` field at all): keep the historical Dot behavior.
            // `to` may be empty here — enqueue/classification never needed it (only GmailConfig
            // parsing does, and that returns None when `to` is not a valid mailbox).
            let legacy_to = cfg
                .get("to")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let gmail = GmailConfig::parse(cfg, env);
            out.push((
                WakeTarget {
                    id: DOT_ID.to_string(),
                    to: legacy_to,
                    subject_prefix: DEFAULT_SUBJECT_PREFIX_DOT.to_string(),
                },
                gmail,
            ));
        }
        out
    }

    /// Effective enabled flag: env OFFICE_DOT_WAKE_ENABLED overrides config `enabled`.
    fn load_enabled(&self, cfg: &Value) -> bool {
        if let Ok(ev) = std::env::var("OFFICE_DOT_WAKE_ENABLED") {
            matches!(
                ev.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        } else {
            cfg.get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        }
    }

    /// Legacy helper retained for tests: returns `(enabled, first/target config)`.
    #[allow(dead_code)]
    fn load_config(&self) -> (bool, Option<GmailConfig>) {
        let cfg = read_json_value(&self.config_path).unwrap_or_else(|| json!({}));
        let enabled = self.load_enabled(&cfg);
        let targets = self.load_targets(&cfg);
        // First target's GmailConfig (or parse legacy top-level view when no targets resolved).
        let cfg_for_status = match targets.into_iter().next() {
            Some((_, g)) => g,
            None => GmailConfig::parse(&cfg, |key| std::env::var(key).ok()),
        };
        (enabled, cfg_for_status)
    }

    fn save_locked(&self, list: &mut Vec<DotWakeItem>) -> std::io::Result<()> {
        let mut pending: Vec<DotWakeItem> = list
            .iter()
            .filter(|i| i.status == "pending")
            .cloned()
            .collect();
        let mut sent: Vec<DotWakeItem> = list
            .iter()
            .filter(|i| i.status != "pending")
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

    /// Synchronously enqueue a ledgered message for every matching wake target
    /// (idempotent by `(target, seq)`). Does not make network calls on the office message path.
    ///
    /// Returns a summary value: `{ "queued": true, "targets": [...], ... }` when at least one
    /// target queued; otherwise the skip reason (kept backward-compatible for callers that only
    /// log/inspect it).
    pub fn enqueue(&self, msg: &Value) -> Value {
        if msg.get("seq").and_then(Value::as_u64).unwrap_or(0) >= V2_WAKE_BASE {
            return json!({"queued":false,"reason":"legacy-wake-id-out-of-range"});
        }
        self.enqueue_inner(msg, None)
    }

    pub(crate) fn enqueue_v2(&self, msg: &Value, wake: V2WakeRef) -> Value {
        let seq = msg.get("seq").and_then(Value::as_u64).unwrap_or(0);
        let msg_id = msg.get("id").and_then(Value::as_str).unwrap_or("");
        if v2_wake_cursor(seq).is_none()
            || !crate::ulid::is_valid_prefixed_ulid("msg", msg_id)
            || !crate::ulid::is_valid_prefixed_ulid("room", &wake.room_id)
            || wake.delivery_id.trim().is_empty()
            || wake.text.is_empty() || wake.text.len() > 1600
        {
            return json!({"queued":false,"reason":"invalid-v2-wake-ref"});
        }
        self.enqueue_inner(msg, Some(wake))
    }

    fn enqueue_inner(&self, msg: &Value, v2: Option<V2WakeRef>) -> Value {
        let cfg = read_json_value(&self.config_path).unwrap_or_else(|| json!({}));
        let enabled = self.load_enabled(&cfg);
        let bridge_only = v2.is_some() && console_shared::gemini_bridge::bridge_mode(&self.bridge_root)
            && msg.get("to").and_then(Value::as_array).is_some_and(|arr| arr.iter().any(|t|t.as_str()==Some("gemini")));
        if !enabled && !bridge_only {
            return json!({ "queued": false, "reason": "disabled" });
        }
        if !self.queue_readable {
            return json!({ "queued": false, "reason": "queue-read-failed" });
        }
        let mut targets = if enabled { self.load_targets(&cfg) } else { Vec::new() };
        if bridge_only && !targets.iter().any(|(t,_)|t.id=="gemini") {
            targets.push((WakeTarget{id:"gemini".into(),to:String::new(),subject_prefix:default_subject_prefix("gemini")},None));
        }
        if targets.is_empty() {
            return json!({ "queued": false, "reason": "no-targets-configured" });
        }
        let seq = msg.get("seq").and_then(|v| v.as_u64()).unwrap_or(0);
        let Ok(mut g) = self.items.lock() else {
            eprintln!("[office::dot_wake] items lock poisoned in enqueue_v2");
            return json!({ "queued": false, "reason": "queue-lock-poisoned" });
        };
        let mut queued_ids: Vec<String> = Vec::new();
        let mut queued_kinds: Vec<(String, String)> = Vec::new();
        let mut saw_wake = false;
        let mut last_skip = "not-addressed-to-target";
        for (t, _) in &targets {
            let kind = match classify_dot_wake_for(msg, &t.id) {
                DotWakeClass::Wake { kind } => kind,
                DotWakeClass::Skip { reason } => {
                    last_skip = reason;
                    continue;
                }
            };
            saw_wake = true;
            if let Some(existing) = g.iter().find(|i| i.seq == seq && i.target_id() == t.id) {
                if let Some(ref expected) = v2 {
                    if existing.msg_id != msg.get("id").and_then(Value::as_str).unwrap_or("")
                        || existing.v2.as_ref().map(|r| (&r.room_id, &r.delivery_id))
                            != Some((&expected.room_id, &expected.delivery_id))
                    {
                        return json!({"queued":false,"reason":"v2-wake-id-conflict"});
                    }
                }
                continue; // duplicate for this target
            }
            let entry = DotWakeItem {
                seq,
                target: t.id.clone(),
                msg_id: msg
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                v2: v2.clone(),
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
            queued_ids.push(t.id.clone());
            queued_kinds.push((t.id.clone(), kind.to_string()));
        }
        if queued_ids.is_empty() {
            if saw_wake {
                // 已经给这些目标入过队了 → duplicate
                return json!({
                    "queued": false,
                    "duplicate": true,
                    "seq": seq,
                    "reason": "duplicate-seq",
                });
            }
            return json!({ "queued": false, "reason": last_skip });
        }
        if self.save_locked(&mut g).is_err() {
            // Roll back the entries we just pushed.
            let n = queued_ids.len();
            let len = g.len();
            g.truncate(len - n);
            if let Ok(mut e) = self.last_error.lock() {
                *e = "queue-write-failed".into();
            }
            return json!({ "queued": false, "reason": "queue-write-failed" });
        }
        json!({
            "queued": true,
            "seq": seq,
            // Backward-compatible top-level "kind" (first queued target) for legacy callers/tests.
            "kind": queued_kinds.first().map(|(_, k)| k.clone()).unwrap_or_default(),
            "targets": queued_ids,
            "kinds": queued_kinds.into_iter().map(|(t, k)| json!({"target": t, "kind": k})).collect::<Vec<_>>(),
        })
    }

    pub(crate) fn v2_receipt(&self, target: &str, msg_id: &str, delivery_id: &str) -> Option<DotWakeItem> {
        self.items.lock().ok()?.iter().find(|item| {
            item.target_id()==target && item.msg_id==msg_id
                && item.v2.as_ref().is_some_and(|v| v.delivery_id==delivery_id)
        }).cloned()
    }

    fn next_due(&self, now: i64) -> Option<(String, u64)> {
        self.next_due_allowed(now, true, true)
    }

    fn next_due_allowed(&self, now:i64, mail_enabled:bool, bridge_enabled:bool) -> Option<(String,u64)> {
        self.items
            .lock()
            .ok()?
            .iter()
            .find(|item| item.seq > 0 && item.status == "pending" && item.next_retry_at <= now
                && (mail_enabled || (item.v2.is_some() && item.target_id()=="gemini"
                    && (bridge_enabled || item.last_error.starts_with("bridge-inflight:") || item.last_error=="mail-inflight"))))
            .map(|item| (item.target_id().to_string(), item.seq))
    }

    /// Legacy single-target lookup (dot) retained for tests.
    #[allow(dead_code)]
    fn next_due_seq(&self, now: i64) -> Option<u64> {
        self.next_due(now).map(|(_, seq)| seq)
    }

    fn record_attempt(
        &self,
        target: &str,
        seq: u64,
        now: i64,
        result: Result<(), String>,
    ) -> bool {
        let Ok(mut items) = self.items.lock() else {
            eprintln!("[office::dot_wake] items lock poisoned in record_attempt");
            return false;
        };
        if let Some(item) = items
            .iter_mut()
            .find(|i| i.seq == seq && i.target_id() == target && i.status == "pending")
        {
            let Ok(mut last_error) = self.last_error.lock() else {
                eprintln!("[office::dot_wake] last_error lock poisoned in record_attempt");
                return false;
            };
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
            if let Ok(mut e) = self.last_error.lock() {
                *e = "queue-write-failed".into();
            }
            return false;
        }
        true
    }

    fn record_bridge(&self,target:&str,seq:u64,status:&str,error:&str,delay:i64)->bool {
        let Ok(mut g) = self.items.lock() else {
            eprintln!("[office::dot_wake] items lock poisoned in record_bridge");
            return false;
        };
        if let Some(item)=g.iter_mut().find(|i|i.seq==seq&&i.target_id()==target&&i.status=="pending"){
            item.status=status.into();item.last_error=error.into();
            item.next_retry_at=Utc::now().timestamp_millis().saturating_add(delay);
        }
        if status=="uncertain" { if let Ok(mut e)=self.last_error.lock() { *e=error.into(); } }
        self.save_locked(&mut g).is_ok()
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
            // Per-target sender cache keyed by target id.
            let mut senders: std::collections::HashMap<String, GmailSender> =
                std::collections::HashMap::new();
            let mut persist_pending = false;
            loop {
                ticker.tick().await;
                if persist_pending {
                    // Keep the outcome in memory and retry the disk write, not the mail.
                    let Ok(mut items_guard) = queue.items.lock() else {
                        eprintln!("[office::dot_wake] items lock poisoned in worker persist retry");
                        continue;
                    };
                    if queue.save_locked(&mut items_guard).is_err() {
                        continue;
                    }
                    persist_pending = false;
                    let Ok(mut error) = queue.last_error.lock() else {
                        eprintln!("[office::dot_wake] last_error lock poisoned in worker");
                        continue;
                    };
                    if error.as_str() == "queue-write-failed" {
                        error.clear();
                    }
                }
                let cfg = read_json_value(&queue.config_path).unwrap_or_else(|| json!({}));
                let enabled = queue.load_enabled(&cfg);
                if !enabled { senders.clear(); }
                let bridge_enabled=console_shared::gemini_bridge::bridge_mode(&queue.bridge_root);
                let Some((target_id, seq)) = queue.next_due_allowed(Utc::now().timestamp_millis(), enabled, bridge_enabled) else {
                    continue;
                };
                let item_snapshot=queue.items.lock().ok().and_then(|g| g.iter()
                    .find(|i|i.target_id()==target_id && i.seq==seq).cloned());
                let is_v2=item_snapshot.as_ref().is_some_and(|i|i.v2.is_some());
                if is_v2 && item_snapshot.as_ref().is_some_and(|i|i.last_error=="mail-inflight") {
                    persist_pending=!queue.record_bridge(&target_id,seq,"uncertain","mail-inflight-unknown",0);
                    continue;
                }
                let targets = if enabled {queue.load_targets(&cfg)} else {Vec::new()};
                let target=targets.into_iter().find(|(t, _)| t.id == target_id);
                if target.is_none() && !(is_v2 && target_id=="gemini") {
                    if !queue.record_attempt(&target_id,seq,Utc::now().timestamp_millis(),
                        Err(format!("target-not-configured:{target_id}"))) {persist_pending=true;}
                    continue;
                }
                let (t,gmail_cfg)=target.unwrap_or_else(||(WakeTarget{id:target_id.clone(),to:String::new(),subject_prefix:default_subject_prefix(&target_id)},None));
                // Gemini only: route the existing durable office wake item to the
                // desktop bridge before considering the original sequence-only mail.
                // An ambiguous submission is terminal rather than double-delivered.
                if target_id == "gemini" {
                    use console_shared::gemini_bridge as gb;
                    let item = queue.items.lock().ok().and_then(|g| g.iter()
                        .find(|i|i.target_id()==target_id && i.seq==seq).cloned());
                    if let Some(item)=item {
                        let prior=item.last_error.strip_prefix("bridge-inflight:");
                        if gb::bridge_mode(&queue.bridge_root) || prior.is_some() {
                            let runtime=gb::read_runtime(&queue.bridge_root);
                            if prior.is_some() && runtime.as_ref().map(|x|x.epoch.as_str())!=prior {
                                persist_pending=!queue.record_bridge(&target_id,seq,"uncertain","bridge-runtime-changed",0);
                                continue;
                            }
                            if let Some(runtime)=runtime {
                                let stamp=format!("bridge-inflight:{}",runtime.epoch);
                                // Save the in-flight marker BEFORE external submission.
                                if !queue.record_bridge(&target_id,seq,"pending",&stamp,0) {
                                    persist_pending=true;continue;
                                }
                                let (id,text)=if let Some(ref v2)=item.v2 {
                                    (format!("office:{}:{}",v2.room_id,item.msg_id), v2.text.clone())
                                } else {
                                    (format!("office:{seq}"),crate::wake::build_wake_text(
                                        &json!({"source":item.source,"seq":seq}),
                                        &format!("office-bridge-{seq}")))
                                };
                                let outcome=tokio::task::spawn_blocking(move||
                                    gb::request(&runtime,id,"wake",text,Vec::new()))
                                    .await.unwrap_or(gb::Outcome::Uncertain);
                                match outcome {
                                    gb::Outcome::Sent=>{
                                        if item.v2.is_some() {
                                            persist_pending=!queue.record_bridge(&target_id,seq,"sent","bridge-sent",0);
                                        } else {
                                            persist_pending=!queue.record_attempt(&target_id,seq,Utc::now().timestamp_millis(),Ok(()));
                                        }
                                        continue;
                                    },
                                    gb::Outcome::Pending=>{
                                        persist_pending=!queue.record_bridge(&target_id,seq,"pending",&stamp,2_000);continue;
                                    },
                                    gb::Outcome::Busy=>{
                                        persist_pending=!queue.record_bridge(&target_id,seq,"pending","bridge-busy",2_000);continue;
                                    },
                                    gb::Outcome::Uncertain=>{
                                        persist_pending=!queue.record_bridge(&target_id,seq,"uncertain","bridge-delivery-uncertain",0);continue;
                                    },
                                    gb::Outcome::Offline if prior.is_some()=>{persist_pending=!queue.record_bridge(&target_id,seq,"uncertain","bridge-offline-after-inflight",0);continue;}, gb::Outcome::Offline|gb::Outcome::Unavailable|gb::Outcome::Dropped=>{
                                        // Confirmed not submitted: office may fall back to mail.
                                        if !queue.record_bridge(&target_id,seq,"pending","",0) {
                                            persist_pending=true;continue;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                let Some(gmail_cfg) = gmail_cfg else {
                    senders.remove(&target_id);
                    if is_v2 && (!enabled || t.to.is_empty()) {
                        persist_pending=!queue.record_bridge(&target_id,seq,"skipped","mail-fallback-disabled",0);
                        continue;
                    }
                    if !queue.record_attempt(
                        &target_id,
                        seq,
                        Utc::now().timestamp_millis(),
                        Err("gmail-missing-or-invalid-config".into()),
                    ) {
                        persist_pending = true;
                    }
                    continue;
                };
                let v2_ref = queue.items.lock().ok().and_then(|g| g.iter()
                    .find(|i|i.target_id()==target_id && i.seq==seq)
                    .filter(|i|i.v2.is_some())
                    .map(|i| {
                        let v2 = i.v2.as_ref().unwrap();
                        (
                            gmail::V2MailMeta {
                                msg_id: i.msg_id.clone(),
                                room_id: v2.room_id.clone(),
                                from_session: v2.from_session.clone(),
                                reply_policy: v2.reply_policy.clone(),
                            },
                            i.last_error.clone(),
                        )
                    }));
                if v2_ref.as_ref().is_some_and(|(_,error)|error=="mail-inflight") {
                    persist_pending=!queue.record_bridge(&target_id,seq,"uncertain","mail-inflight-unknown",0);
                    continue;
                }
                if v2_ref.is_some() && !queue.record_bridge(&target_id,seq,"pending","mail-inflight",0) {
                    persist_pending=true;continue;
                }
                let mail_meta = v2_ref.as_ref().map(|(meta, _)| meta);
                let subject_prefix = t.subject_prefix.clone();
                let result = if senders
                    .get(&target_id)
                    .is_some_and(|s| s.matches(&gmail_cfg))
                {
                    senders
                        .get_mut(&target_id)
                        .unwrap()
                        .send_for_v2(seq, &subject_prefix, &target_id, mail_meta)
                        .await
                } else {
                    match make_sender(gmail_cfg) {
                        Ok(mut next) => {
                            let r = next.send_for_v2(seq, &subject_prefix, &target_id, mail_meta).await;
                            senders.insert(target_id.clone(), next);
                            r
                        }
                        Err(code) => {
                            senders.remove(&target_id);
                            Err(code)
                        }
                    }
                };
                if v2_ref.is_some() && result.as_ref().err().is_some_and(|err|err=="gmail-network" || err.starts_with("gmail-http-5")) {
                    persist_pending=!queue.record_bridge(&target_id,seq,"uncertain","mail-submit-unknown",0);
                } else {
                    persist_pending =
                        !queue.record_attempt(&target_id, seq, Utc::now().timestamp_millis(), result);
                }
            }
        })
    }

    pub fn get_status(&self) -> Value {
        let cfg = read_json_value(&self.config_path).unwrap_or_else(|| json!({}));
        let enabled = self.load_enabled(&cfg);
        let targets = self.load_targets(&cfg);
        let Ok(g) = self.items.lock() else {
            return json!({
                "enabled": enabled,
                "configured": false,
                "error": "queue-lock-poisoned",
                "targets": [],
            });
        };
        let pending_count = g.iter().filter(|i| i.status == "pending").count();
        let sent_count = g.iter().filter(|i| i.status == "sent").count();
        let configured = targets.iter().any(|(_, g)| g.is_some());
        let targets_json: Vec<Value> = targets
            .iter()
            .map(|(t, g)| {
                json!({
                    "id": t.id,
                    "configured": g.is_some(),
                    "subjectPrefix": t.subject_prefix,
                })
            })
            .collect();
        json!({
            "enabled": enabled,
            "configured": configured,
            "pendingCount": pending_count,
            "sentCount": sent_count,
            "lastError": self.last_error.lock().map(|g| g.clone()).unwrap_or_else(|_| "queue-lock-poisoned".into()),
            "targets": targets_json,
        })
    }
}

/// Default subject prefix for a target id: `dot` keeps the historical label; others get
/// `[<CapitalizedId> Office Wake]` (e.g. gemini → `[Gemini Office Wake]`).
pub(super) fn sanitize_subject_prefix(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(80)
        .collect()
}

fn default_subject_prefix(target_id: &str) -> String {
    if target_id == DOT_ID {
        return DEFAULT_SUBJECT_PREFIX_DOT.to_string();
    }
    let mut chars = target_id.chars();
    let cap = match chars.next() {
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    };
    format!("[{cap} Office Wake]")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn v2_wake_namespace_does_not_collide_with_legacy_or_accept_mismatch() {
        let dir=tempfile::tempdir().unwrap();
        let queue=DotWakeQueue::new(dir.path().to_path_buf());
        write_json_atomic(&queue.config_path,&json!({"enabled":true})).unwrap();
        let id=crate::ulid::new_msg_id();
        let room=crate::ulid::new_room_id();
        let seq=v2_wake_seq(1).unwrap();
        assert_eq!(v2_wake_cursor(seq),Some(1));
        assert!(v2_wake_cursor(1).is_none());
        assert!(v2_wake_seq(V2_WAKE_BASE).is_none());
        let old=json!({"seq":1,"id":"legacy","source":"fish","type":"chat.message","to":["dot"]});
        assert_eq!(queue.enqueue(&old)["queued"],true);
        let new=json!({"seq":seq,"id":id,"source":"fish","type":"chat.message","to":["dot"]});
        let r=V2WakeRef{room_id:room,delivery_id:"delivery-1".into(),text:"fixture reference".into(),from_session:"sess-fish-1".into(),reply_policy:"on_done".into()};
        assert_eq!(queue.enqueue(&new)["queued"],false);
        assert_eq!(queue.enqueue_v2(&new,r.clone())["queued"],true);
        assert_eq!(queue.enqueue_v2(&new,r.clone())["duplicate"],true);
        let mismatch=V2WakeRef{delivery_id:"different".into(),..r};
        assert_eq!(queue.enqueue_v2(&new,mismatch)["reason"],"v2-wake-id-conflict");
        assert_eq!(queue.items.lock().unwrap().len(),2);
    }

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
        assert_eq!(q.next_due_seq(100), Some(5));
        assert!(q.record_attempt("dot", 5, 100, Err("gmail-http-429".into())));
        let q = DotWakeQueue::new(dir.clone());
        assert_eq!(q.next_due_seq(5099), None);
        assert_eq!(q.next_due_seq(5100), Some(5));
        assert!(q.record_attempt("dot", 5, 5100, Ok(())));
        let q = DotWakeQueue::new(dir);
        assert_eq!(q.get_status()["sentCount"], 2);
        assert_eq!(q.next_due_seq(i64::MAX), None);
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

    /// 2026-12-15: multi-target config enqueues by target and keeps targets isolated.
    #[test]
    fn multi_target_config_classifies_per_target() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().to_path_buf();
        write_json_atomic(
            &dir.join("dot-wake-config.json"),
            &json!({
                "enabled": true,
                "oauth": { "clientId": "cid", "clientSecret": "sec", "refreshToken": "rt" },
                "from": "sender@example.test",
                "targets": [
                    { "id": "dot", "to": "dot@example.test" },
                    { "id": "gemini", "to": "boss@example.test", "subjectPrefix": "[Gemini Office Wake]" }
                ]
            }),
        )
        .unwrap();
        let q = DotWakeQueue::new(dir.clone());

        // To gemini only → only gemini queued
        let m1 = json!({"seq": 21, "id": "m21", "source": "fish", "type": "chat.message", "to": ["gemini"], "data": {}});
        let r1 = q.enqueue(&m1);
        assert_eq!(r1["queued"], true, "{r1}");
        assert_eq!(r1["targets"], json!(["gemini"]));
        assert_eq!(r1["kind"], "direct");
        let q2 = DotWakeQueue::new(dir.clone());
        let items = q2.items.lock().unwrap().clone();
        assert!(items.iter().any(|i| i.seq == 21 && i.target == "gemini"));
        assert!(!items.iter().any(|i| i.seq == 21 && i.target_id() == "dot"));

        // Same seq to dot only → dot queued separately (idempotency is per (target, seq))
        let m2 = json!({"seq": 21, "id": "m21b", "source": "fish", "type": "chat.message", "to": ["dot"], "data": {}});
        let r2 = q.enqueue(&m2);
        assert_eq!(r2["queued"], true, "{r2}");
        assert_eq!(r2["targets"], json!(["dot"]));

        // @all → both queued
        let m3 = json!({"seq": 22, "id": "m22", "source": "fish", "type": "chat.message", "to": ["@all"], "data": {}});
        let r3 = q.enqueue(&m3);
        assert_eq!(r3["queued"], true, "{r3}");
        let mut ts: Vec<String> = serde_json::from_value(r3["targets"].clone()).unwrap();
        ts.sort();
        assert_eq!(ts, vec!["dot", "gemini"]);

        // echo protection: source == gemini → gemini not queued
        let m4 = json!({"seq": 23, "id": "m23", "source": "gemini", "type": "chat.message", "to": ["gemini"], "data": {}});
        let r4 = q.enqueue(&m4);
        assert_eq!(r4["queued"], false, "{r4}");

        // legacy config (no targets) → only dot is ever queued; gemini message is skipped
        let dir2 = TempDir::new().unwrap();
        write_json_atomic(&dir2.path().join("dot-wake-config.json"), &json!({"enabled": true})).unwrap();
        let qleg = DotWakeQueue::new(dir2.path().to_path_buf());
        let rg = qleg.enqueue(&m1);
        assert_eq!(rg["queued"], false, "legacy single-target config must not wake gemini: {rg}");
    }

    /// 2026-12-17 M1：targets 字段存在但为空 ⇒ 多目标模式下的「没有目标」，绝不回落到 legacy 顶层 to。
    /// 否则设置页删光目标后旧 `to` 仍会把 dot 唤醒（已删目标复活）。
    #[test]
    fn empty_targets_list_does_not_fall_back_to_legacy_to() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().to_path_buf();
        // 新多目标配置：targets=[] 且残留旧顶层 to（模拟旧版前端写入的兼容镜像）
        write_json_atomic(
            &dir.join("dot-wake-config.json"),
            &json!({
                "enabled": true,
                "from": "sender@example.test",
                "to": "legacy-dot@example.test",
                "targets": []
            }),
        )
        .unwrap();
        let q = DotWakeQueue::new(dir.clone());
        let m = json!({"seq": 40, "id": "m40", "source": "fish", "type": "chat.message", "to": ["dot"], "data": {}});
        let r = q.enqueue(&m);
        assert_eq!(r["queued"], false, "targets=[] ⇒ 没有任何目标，旧顶层 to 不得复活 dot：{r}");
        assert_eq!(r["reason"], "no-targets-configured", "{r}");
        // 只有真正旧配置（没有 targets 字段）才走 legacy 迁移：顶层 to 能唤醒 dot
        let dir2 = TempDir::new().unwrap();
        write_json_atomic(
            &dir2.path().join("dot-wake-config.json"),
            &json!({ "enabled": true, "from": "sender@example.test", "to": "legacy-dot@example.test" }),
        )
        .unwrap();
        let q2 = DotWakeQueue::new(dir2.path().to_path_buf());
        let r2 = q2.enqueue(&m);
        assert_eq!(r2["queued"], true, "无 targets 字段的旧配置仍应迁移为 dot 单目标：{r2}");
        assert_eq!(r2["targets"], json!(["dot"]));
    }

    /// 2026-12-17 M1：targets 里只有半残行（缺 id 或邮箱）⇒ 等同无可用目标，同样不回落顶层 to。
    #[test]
    fn incomplete_targets_only_do_not_fall_back_to_legacy_to() {
        let tmp = TempDir::new().unwrap();
        write_json_atomic(
            &tmp.path().join("dot-wake-config.json"),
            &json!({
                "enabled": true,
                "to": "legacy-dot@example.test",
                "targets": [{ "id": "gemini", "to": "" }, { "id": "", "to": "x@example.test" }]
            }),
        )
        .unwrap();
        let q = DotWakeQueue::new(tmp.path().to_path_buf());
        let m = json!({"seq": 41, "id": "m41", "source": "fish", "type": "chat.message", "to": ["dot"], "data": {}});
        let r = q.enqueue(&m);
        assert_eq!(r["queued"], false, "targets 存在但无有效条目时不得回落 legacy to：{r}");
        assert_eq!(r["reason"], "no-targets-configured", "{r}");
    }

    #[test]
    fn subject_prefix_defaults() {
        assert_eq!(default_subject_prefix("dot"), "[Dot Office Wake]");
        assert_eq!(default_subject_prefix("gemini"), "[Gemini Office Wake]");
        assert_eq!(default_subject_prefix("alice"), "[Alice Office Wake]");
    }

    #[test]
    fn subject_prefix_strips_control_chars_and_truncates() {
        let dirty = format!("  [Test]\r\nBcc: evil@x.test\x00 {}  ", "a".repeat(100));
        let clean = sanitize_subject_prefix(&dirty);
        assert!(!clean.contains('\r') && !clean.contains('\n') && !clean.contains('\0'));
        assert!(clean.chars().count() <= 80);
    }

    #[test]
    fn head_of_line_failure_backs_off_so_healthy_target_can_send() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().to_path_buf();
        write_json_atomic(
            &dir.join("dot-wake-config.json"),
            &json!({
                "enabled": true,
                "oauth": { "clientId": "cid", "clientSecret": "sec", "refreshToken": "rt" },
                "from": "sender@example.test",
                "targets": [
                    { "id": "broken", "to": "broken@example.test" },
                    { "id": "gemini", "to": "gemini@example.test" }
                ]
            }),
        )
        .unwrap();
        let q = DotWakeQueue::new(dir);
        q.enqueue(&json!({"seq": 30, "id": "m30", "source": "fish", "type": "chat.message", "to": ["broken"], "data": {}}));
        q.enqueue(&json!({"seq": 31, "id": "m31", "source": "fish", "type": "chat.message", "to": ["gemini"], "data": {}}));

        let now = 1_000_000;
        assert_eq!(q.next_due(now), Some(("broken".to_string(), 30)));
        assert!(q.record_attempt("broken", 30, now, Err("target-not-configured:broken".into())));
        // Broken head is now backed off, so healthy target `gemini` is picked immediately.
        assert_eq!(q.next_due(now + 100), Some(("gemini".to_string(), 31)));
    }
}
