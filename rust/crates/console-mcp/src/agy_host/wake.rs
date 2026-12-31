//! Antigravity wake queue, deduplication, and read-only receipt endpoint
//! (mirrors `host/antigravity/lib/core.mjs` & `nudge.mjs`).

use super::config::AgyConfig;
use crate::codex_host::crypto::{constant_time_eq, sha256_hex};
use crate::codex_host::wake::{frame_garden_observation, frame_media_wake};
use axum::http::HeaderMap;
use chrono::Utc;
use console_shared::store::write_json_atomic;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::time::Duration;
use tokio::sync::Mutex;

static QUEUE_LOCK: Mutex<()> = Mutex::const_new(());

pub fn internal_authenticated(cfg: &AgyConfig, headers: &HeaderMap) -> bool {
    let token_path = cfg.data_root.join("control").join("internal.token");
    let expected_raw = std::env::var("CONSOLE_INTERNAL_TOKEN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| fs::read_to_string(token_path).ok())
        .unwrap_or_default();
    let expected = expected_raw.trim().as_bytes();
    let supplied = headers
        .get("x-console-internal")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .as_bytes();
    !expected.is_empty() && constant_time_eq(expected, supplied)
}

fn load_queue(path: &Path) -> Value {
    if let Ok(raw) = fs::read_to_string(path) {
        if let Ok(mut v) = serde_json::from_str::<Value>(&raw) {
            if v.is_object() {
                if !v.get("items").is_some_and(Value::is_array) {
                    v["items"] = json!([]);
                }
                if !v.get("seen").is_some_and(Value::is_array) {
                    v["seen"] = json!([]);
                }
                return v;
            }
        }
    }
    json!({"items": [], "seen": []})
}

fn save_queue(path: &Path, doc: &Value) {
    if let Err(e) = write_json_atomic(path, doc) {
        eprintln!("[antigravity-host] wake queue write failed ({}): {e}", path.display());
    }
}

fn safe_id(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 200
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn query_receipt(cfg: &AgyConfig, delivery_id: &str, headers: &HeaderMap) -> (u16, Value) {
    if !internal_authenticated(cfg, headers) {
        return (403, json!({"ok": false, "code": "invalid-office-v2-sender"}));
    }
    let dlv = delivery_id.trim();
    if !safe_id(dlv) {
        return (
            400,
            json!({"ok": false, "code": "invalid-office-v2-target", "error": "invalid deliveryId"}),
        );
    }
    let doc = load_queue(&cfg.wake_queue_file());
    if let Some(items) = doc.get("items").and_then(Value::as_array) {
        if let Some(it) = items
            .iter()
            .find(|x| x.get("deliveryId").and_then(Value::as_str) == Some(dlv))
        {
            let stage = it.get("stage").and_then(Value::as_str).unwrap_or("queued");
            let status = match stage {
                "delivered" | "acked" => "delivered",
                "skipped" => "skipped",
                "expired" | "failed" => "failed",
                "offline" => "offline",
                _ => "queued",
            };
            return (
                200,
                json!({
                    "ok": true,
                    "found": true,
                    "deliveryId": dlv,
                    "roomId": it.get("roomId").cloned().unwrap_or(Value::Null),
                    "msgId": it.get("msgId").cloned().unwrap_or(Value::Null),
                    "sessionId": it.get("sessionId").cloned().unwrap_or(Value::Null),
                    "deliveryStatus": status,
                    "stage": stage,
                }),
            );
        }
    }
    (200, json!({"ok": true, "found": false, "deliveryId": dlv}))
}

pub async fn handle_wake(cfg: &AgyConfig, body: &Value, headers: &HeaderMap) -> (u16, Value) {
    let purpose = body
        .get("purpose")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("office");
    let is_v2_office = purpose == "office" && body.get("roomId").is_some();
    let who = body
        .get("agentId")
        .or_else(|| body.get("memberId"))
        .and_then(Value::as_str)
        .unwrap_or("");

    if is_v2_office && (!internal_authenticated(cfg, headers) || who != cfg.agent_id) {
        return (403, json!({"ok": false, "deliveryStatus": "failed", "code": "invalid-office-v2-sender"}));
    }
    if purpose == "media" && (!internal_authenticated(cfg, headers) || who != cfg.agent_id) {
        return (403, json!({"ok": false, "code": "invalid-media-sender"}));
    }
    if !who.is_empty() && who != cfg.agent_id {
        return (
            200,
            json!({
                "ok": false,
                "code": "agent-mismatch",
                "error": format!("推来的 agent 与本进程不符（{who} !== {}）", cfg.agent_id)
            }),
        );
    }

    let session_id = body
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let event_id = body
        .get("eventId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let delivery_id = body
        .get("deliveryId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let room_id = body
        .get("roomId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let msg_id = body
        .get("msgId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();

    if is_v2_office && ![room_id, session_id, msg_id, delivery_id].into_iter().all(safe_id) {
        return (400, json!({"ok": false, "deliveryStatus": "failed", "code": "invalid-office-v2-target"}));
    }
    if session_id.is_empty() {
        return (
            200,
            json!({
                "ok": false,
                "code": "no-binding",
                "recoverable": true,
                "error": format!("没有目标 Antigravity 会话（purpose={purpose}）")
            }),
        );
    }

    let wake_mode = body.get("wakeMode").and_then(Value::as_str).unwrap_or("");
    if is_v2_office && wake_mode == "mute" {
        let _g = QUEUE_LOCK.lock().await;
        let path = cfg.wake_queue_file();
        let mut doc = load_queue(&path);
        if let Some(items) = doc.get_mut("items").and_then(Value::as_array_mut) {
            if !items.iter().any(|x| x.get("deliveryId").and_then(Value::as_str) == Some(delivery_id)) {
                items.push(json!({
                    "id": delivery_id,
                    "deliveryId": delivery_id,
                    "eventId": event_id,
                    "roomId": room_id,
                    "msgId": msg_id,
                    "sessionId": session_id,
                    "purpose": purpose,
                    "stage": "skipped",
                    "createdAt": Utc::now().to_rfc3339(),
                }));
                let max = cfg.max_queue_items.max(10);
                if items.len() > max {
                    let drop_n = items.len() - max;
                    items.drain(..drop_n);
                }
                save_queue(&path, &doc);
            }
        }
        return (
            200,
            json!({
                "ok": true,
                "accepted": true,
                "delivered": false,
                "queued": false,
                "deliveryStatus": "skipped",
                "code": "muted",
                "deliveryId": delivery_id,
            }),
        );
    }

    let dedupe_key = if !delivery_id.is_empty() {
        format!("dlv:{delivery_id}")
    } else if !event_id.is_empty() {
        if purpose == "office" {
            event_id.to_string()
        } else {
            format!("{purpose}:{event_id}")
        }
    } else {
        String::new()
    };

    let raw_text = body.get("text").and_then(Value::as_str).unwrap_or("");
    let text = if purpose == "garden" && !raw_text.trim().is_empty() {
        frame_garden_observation(raw_text, event_id)
    } else if purpose == "media" && !raw_text.trim().is_empty() {
        frame_media_wake(raw_text, event_id)
    } else if is_v2_office {
        format!(
            "[Unified Console 办公室 v2] 有定向到你的消息，请处理：调用 office_call(tool=\"read_message\", args={{\"msgId\":\"{msg_id}\"}}) 精确读取正文，回复保留 roomId 与 replyTo。roomId={room_id} msgId={msg_id} eventId={event_id} sessionId={session_id}"
        )
    } else {
        format!(
            "[Unified Console 4.0 办公室] 有定向到你的消息：eventId={event_id} msgId={msg_id} sessionId={session_id}"
        )
    };

    let item_id = if !delivery_id.is_empty() {
        delivery_id.to_string()
    } else if !event_id.is_empty() {
        event_id.to_string()
    } else {
        format!("w-{:016x}", rand::random::<u64>())
    };

    {
        let _g = QUEUE_LOCK.lock().await;
        let path = cfg.wake_queue_file();
        let mut doc = load_queue(&path);
        if !dedupe_key.is_empty() {
            if let Some(items) = doc.get("items").and_then(Value::as_array) {
                if let Some(prev) = items.iter().find(|x| {
                    (!delivery_id.is_empty() && x.get("deliveryId").and_then(Value::as_str) == Some(delivery_id))
                        || (!event_id.is_empty() && x.get("dedupeKey").and_then(Value::as_str) == Some(&dedupe_key))
                }) {
                    if is_v2_office
                        && (prev.get("roomId").and_then(Value::as_str) != Some(room_id)
                            || prev.get("msgId").and_then(Value::as_str) != Some(msg_id)
                            || prev.get("sessionId").and_then(Value::as_str) != Some(session_id))
                    {
                        return (
                            409,
                            json!({"ok": false, "deliveryStatus": "failed", "code": "delivery-id-conflict"}),
                        );
                    }
                    let prev_stage = prev.get("stage").and_then(Value::as_str).unwrap_or("queued");
                    return (
                        200,
                        json!({
                            "ok": true,
                            "duplicate": true,
                            "accepted": true,
                            "queued": prev_stage == "queued",
                            "delivered": matches!(prev_stage, "delivered" | "acked"),
                            "deliveryStatus": if matches!(prev_stage, "delivered" | "acked") { "delivered" } else { "queued" },
                            "stage": prev_stage,
                            "deliveryId": if delivery_id.is_empty() { Value::Null } else { json!(delivery_id) },
                        }),
                    );
                }
            }
        }
        let now_ms = Utc::now().timestamp_millis();
        if let Some(items) = doc.get_mut("items").and_then(Value::as_array_mut) {
            items.push(json!({
                "id": item_id,
                "dedupeKey": dedupe_key,
                "deliveryId": if delivery_id.is_empty() { Value::Null } else { json!(delivery_id) },
                "eventId": event_id,
                "roomId": if room_id.is_empty() { Value::Null } else { json!(room_id) },
                "msgId": if msg_id.is_empty() { Value::Null } else { json!(msg_id) },
                "sessionId": session_id,
                "purpose": purpose,
                "text": text,
                "stage": "queued",
                "createdAt": Utc::now().to_rfc3339(),
                "expiresAt": now_ms + cfg.emit_lease_ms.max(15_000),
            }));
            let max = cfg.max_queue_items.max(10);
            if items.len() > max {
                let drop_n = items.len() - max;
                items.drain(..drop_n);
            }
        }
        if !dedupe_key.is_empty() {
            if let Some(seen) = doc.get_mut("seen").and_then(Value::as_array_mut) {
                seen.push(json!({
                    "eventId": dedupe_key,
                    "stage": "queued",
                    "sessionId": session_id,
                    "at": Utc::now().to_rfc3339(),
                }));
                let max_seen = cfg.dedupe_size.max(20);
                if seen.len() > max_seen {
                    let drop_n = seen.len() - max_seen;
                    seen.drain(..drop_n);
                }
            }
        }
        save_queue(&path, &doc);
    }

    // Active-turn check: never nudge a busy session; only nudge idle sessions.
    let busy = super::nudge::is_session_busy(cfg, session_id);
    if cfg.nudge_enabled && !busy {
        let timeout_ms = cfg.nudge_wait_ms.min(5500).max(1000);
        let res = super::nudge::nudge_session(cfg, session_id, &text, timeout_ms).await;
        if res.ok {
            let _g = QUEUE_LOCK.lock().await;
            let path = cfg.wake_queue_file();
            let mut doc = load_queue(&path);
            if let Some(items) = doc.get_mut("items").and_then(Value::as_array_mut) {
                if let Some(it) = items
                    .iter_mut()
                    .find(|x| x.get("id").and_then(Value::as_str) == Some(&item_id))
                {
                    it["nudged"] = json!(true);
                    it["nudgedAt"] = json!(Utc::now().to_rfc3339());
                    save_queue(&path, &doc);
                }
            }
            return (
                200,
                json!({
                    "ok": true,
                    "accepted": true,
                    "queued": true,
                    "delivered": false,
                    "nudged": true,
                    "deliveryStatus": "queued",
                    "stage": "queued",
                    "sessionId": session_id,
                    "deliveryCapability": "agentapi-nudge",
                    "deliveryId": if delivery_id.is_empty() { Value::Null } else { json!(delivery_id) },
                    "wakeHash": &sha256_hex(text.as_bytes())[..16],
                }),
            );
        }
        let status = if res.code == "no-live-hub" {
            "offline"
        } else {
            "queued"
        };
        return (
            200,
            json!({
                "ok": status == "queued",
                "accepted": true,
                "queued": true,
                "delivered": false,
                "nudged": false,
                "nudgeCode": res.code,
                "nudgeError": res.error,
                "deliveryStatus": status,
                "stage": "queued",
                "sessionId": session_id,
                "deliveryCapability": "agentapi-nudge",
                "deliveryId": if delivery_id.is_empty() { Value::Null } else { json!(delivery_id) },
                "wakeHash": &sha256_hex(text.as_bytes())[..16],
            }),
        );
    }

    (
        200,
        json!({
            "ok": true,
            "accepted": true,
            "queued": true,
            "delivered": false,
            "nudged": false,
            "busy": busy,
            "deliveryStatus": "queued",
            "stage": "queued",
            "sessionId": session_id,
            "deliveryCapability": if cfg.nudge_enabled { "agentapi-nudge" } else { "queue-and-poll-only" },
            "deliveryId": if delivery_id.is_empty() { Value::Null } else { json!(delivery_id) },
            "wakeHash": &sha256_hex(text.as_bytes())[..16],
        }),
    )
}

/// Claim queued wake items for a session on PreInvocation (marks them `delivered`).
pub async fn claim_queued_for_session(cfg: &AgyConfig, session_id: &str) -> Vec<Value> {
    let _g = QUEUE_LOCK.lock().await;
    let path = cfg.wake_queue_file();
    let mut doc = load_queue(&path);
    let mut claimed = Vec::new();
    let mut changed = false;
    if let Some(items) = doc.get_mut("items").and_then(Value::as_array_mut) {
        let now_rfc = Utc::now().to_rfc3339();
        for it in items.iter_mut() {
            if it.get("stage").and_then(Value::as_str) == Some("queued")
                && it.get("sessionId").and_then(Value::as_str) == Some(session_id)
            {
                it["stage"] = json!("delivered");
                it["deliveredAt"] = json!(now_rfc);
                claimed.push(it.clone());
                changed = true;
            }
        }
    }
    if changed {
        save_queue(&path, &doc);
    }
    claimed
}

pub fn load_turns_registered_sessions(cfg: &AgyConfig) -> Vec<String> {
    let Ok(raw) = fs::read_to_string(cfg.turns_file()) else {
        return Vec::new();
    };
    let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let Some(sessions) = doc.get("sessions").and_then(Value::as_object) else {
        return Vec::new();
    };
    sessions
        .iter()
        .filter(|(_, info)| info.get("registeredAt").is_some_and(|v| !v.is_null()))
        .map(|(sid, _)| sid.clone())
        .collect()
}

pub async fn http_post_json(url: &str, body: &Value, timeout_ms: u64) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(timeout_ms))
        .build()
    else {
        return false;
    };
    client
        .post(url)
        .json(body)
        .send()
        .await
        .is_ok_and(|r| r.status().is_success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[tokio::test]
    async fn agy_wake_auth_mute_dedupe_conflict_claim_and_receipt() {
        let tmp = tempfile::tempdir().unwrap();
        let data_root = tmp.path().join("data");
        fs::create_dir_all(data_root.join("control")).unwrap();
        fs::write(data_root.join("control/internal.token"), "agy-tok").unwrap();
        let mut cfg = AgyConfig::load();
        cfg.agent_id = "antigravity".into();
        cfg.data_root = data_root;
        cfg.state_dir = tmp.path().join("state");
        cfg.nudge_enabled = false;

        // Missing token -> 403
        let (st, _) = handle_wake(
            &cfg,
            &json!({"agentId":"antigravity","roomId":"r1","sessionId":"s1","msgId":"m1","deliveryId":"d1"}),
            &HeaderMap::new(),
        )
        .await;
        assert_eq!(st, 403);

        let mut headers = HeaderMap::new();
        headers.insert("x-console-internal", HeaderValue::from_static("agy-tok"));

        // Valid v2 wake -> queued
        let body = json!({"agentId":"antigravity","roomId":"r1","sessionId":"s1","msgId":"m1","deliveryId":"d1"});
        let (st, r1) = handle_wake(&cfg, &body, &headers).await;
        assert_eq!(st, 200);
        assert_eq!(r1["deliveryStatus"], "queued");

        // Duplicate -> duplicate=true
        let (st, r2) = handle_wake(&cfg, &body, &headers).await;
        assert_eq!(st, 200);
        assert_eq!(r2["duplicate"], true);

        // Conflict -> 409
        let bad = json!({"agentId":"antigravity","roomId":"r2","sessionId":"s1","msgId":"m1","deliveryId":"d1"});
        let (st, _) = handle_wake(&cfg, &bad, &headers).await;
        assert_eq!(st, 409);

        // Claim -> transitions to delivered & visible on read-only receipt
        let claimed = claim_queued_for_session(&cfg, "s1").await;
        assert_eq!(claimed.len(), 1);
        let (st, rec) = query_receipt(&cfg, "d1", &headers);
        assert_eq!(st, 200);
        assert_eq!(rec["deliveryStatus"], "delivered");
    }

    #[tokio::test]
    async fn agy_wake_skips_nudge_when_busy_and_reports_offline_when_idle_without_hub() {
        let tmp = tempfile::tempdir().unwrap();
        let data_root = tmp.path().join("data");
        fs::create_dir_all(data_root.join("control")).unwrap();
        fs::write(data_root.join("control/internal.token"), "tok").unwrap();
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&state_dir).unwrap();
        let mut cfg = AgyConfig::load();
        cfg.agent_id = "antigravity".into();
        cfg.data_root = data_root;
        cfg.state_dir = state_dir.clone();
        cfg.daemon_dir = tmp.path().join("empty-daemon");
        cfg.nudge_enabled = true;

        let mut headers = HeaderMap::new();
        headers.insert("x-console-internal", HeaderValue::from_static("tok"));

        // Mark session busy -> must skip nudge and return queued with busy=true
        let now = Utc::now().timestamp_millis();
        fs::write(
            state_dir.join("turns.json"),
            json!({"sessions": {"sess-busy": {"activeTurn": true, "activeUpdatedAt": now}}}).to_string(),
        )
        .unwrap();
        let (st, r_busy) = handle_wake(
            &cfg,
            &json!({"agentId":"antigravity","roomId":"r1","sessionId":"sess-busy","msgId":"m1","deliveryId":"d-busy"}),
            &headers,
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(r_busy["busy"], true);
        assert_eq!(r_busy["nudged"], false);
        assert_eq!(r_busy["deliveryStatus"], "queued");

        // Idle session without live hub -> honest offline + no-live-hub
        let (st, r_idle) = handle_wake(
            &cfg,
            &json!({"agentId":"antigravity","roomId":"r1","sessionId":"sess-idle","msgId":"m2","deliveryId":"d-idle"}),
            &headers,
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(r_idle["deliveryStatus"], "offline");
        assert_eq!(r_idle["nudgeCode"], "no-live-hub");
        assert_eq!(r_idle["deliveryCapability"], "agentapi-nudge");
    }
}
