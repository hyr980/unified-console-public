//! Office v2 wake handler & durable SQLite receipt store (mirrors `host/codex/lib/office-v2-wake.mjs`).

use super::config::CodexConfig;
use super::crypto::constant_time_eq;
use super::queue::queue_message;
use axum::http::HeaderMap;
use rusqlite::{params, Connection, OpenFlags};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::Notify;

fn safe_id(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 200
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn internal_authenticated(cfg: &CodexConfig, headers: &HeaderMap) -> bool {
    if cfg.data_root.as_os_str().is_empty() {
        return false;
    }
    let token_path = cfg.data_root.join("control").join("internal.token");
    let Ok(expected_raw) = std::fs::read_to_string(token_path) else {
        return false;
    };
    let expected = expected_raw.trim().as_bytes();
    let supplied = headers
        .get("x-console-internal")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .as_bytes();
    !expected.is_empty() && constant_time_eq(expected, supplied)
}

fn inflight_map() -> &'static Mutex<HashMap<String, Arc<Notify>>> {
    static MAP: OnceLock<Mutex<HashMap<String, Arc<Notify>>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn history_receipt(db_path: &Path, thread_id: &str, marker: &str) -> Option<(String, String)> {
    if !db_path.is_file() {
        return None;
    }
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(1500));
    let mut stmt = conn
        .prepare(
            "SELECT item_id, turn_id, item_json FROM thread_items
             WHERE thread_id = ?1 AND item_type = 'userMessage' AND instr(item_json, ?2) > 0",
        )
        .ok()?;
    let rows = stmt
        .query_map(params![thread_id, marker], |r| {
            Ok((
                r.get::<_, String>(0).unwrap_or_default(),
                r.get::<_, String>(1).unwrap_or_default(),
                r.get::<_, String>(2).unwrap_or_default(),
            ))
        })
        .ok()?;
    for row in rows.flatten() {
        let Ok(item) = serde_json::from_str::<Value>(&row.2) else {
            continue;
        };
        if item.get("type").and_then(Value::as_str) != Some("userMessage") {
            continue;
        }
        let Some(parts) = item.get("content").and_then(Value::as_array) else {
            continue;
        };
        let matched = parts.iter().any(|part| {
            part.get("type").and_then(Value::as_str) == Some("text")
                && part
                    .get("text")
                    .and_then(Value::as_str)
                    .and_then(|t| t.lines().next())
                    == Some(marker)
        });
        if matched {
            return Some((row.1, row.0));
        }
    }
    None
}

fn open_delivery_db(state_dir: &Path) -> Result<Connection, rusqlite::Error> {
    std::fs::create_dir_all(state_dir).ok();
    let conn = Connection::open(state_dir.join("office-v2-deliveries.sqlite"))?;
    conn.busy_timeout(Duration::from_millis(5000))?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS office_deliveries (
            id TEXT PRIMARY KEY,
            room_id TEXT NOT NULL,
            msg_id TEXT NOT NULL,
            thread_id TEXT NOT NULL,
            mode TEXT NOT NULL,
            receipt TEXT NOT NULL
        );",
    )?;
    Ok(conn)
}

fn make_response(http_status: u16, delivery_status: &str, fields: serde_json::Map<String, Value>) -> (u16, Value) {
    let ok = matches!(delivery_status, "accepted" | "queued" | "delivered" | "skipped");
    let accepted = matches!(delivery_status, "accepted" | "queued" | "delivered");
    let mut obj = serde_json::Map::new();
    obj.insert("ok".into(), json!(ok));
    obj.insert("deliveryStatus".into(), json!(delivery_status));
    obj.insert("accepted".into(), json!(accepted));
    obj.insert("queued".into(), json!(delivery_status == "queued"));
    obj.insert("delivered".into(), json!(delivery_status == "delivered"));
    for (k, v) in fields {
        obj.insert(k, v);
    }
    (http_status, Value::Object(obj))
}

fn merge_into_map(target: &mut serde_json::Map<String, Value>, val: &Value) {
    if let Some(obj) = val.as_object() {
        for (k, v) in obj {
            target.insert(k.clone(), v.clone());
        }
    }
}

pub async fn handle_office_v2_wake(cfg: &CodexConfig, body: &Value, headers: &HeaderMap) -> (u16, Value) {
    let who = body
        .get("agentId")
        .or_else(|| body.get("memberId"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if !internal_authenticated(cfg, headers) || who != cfg.agent_id {
        let mut f = serde_json::Map::new();
        f.insert("code".into(), json!("invalid-office-v2-sender"));
        return make_response(403, "failed", f);
    }

    let room_id = body.get("roomId").and_then(Value::as_str).unwrap_or("");
    let thread_id = body.get("sessionId").and_then(Value::as_str).unwrap_or("");
    let msg_id = body.get("msgId").and_then(Value::as_str).unwrap_or("");
    let delivery_id = body.get("deliveryId").and_then(Value::as_str).unwrap_or("");
    if ![room_id, thread_id, msg_id, delivery_id].into_iter().all(safe_id) {
        let mut f = serde_json::Map::new();
        f.insert("code".into(), json!("invalid-office-v2-target"));
        return make_response(400, "failed", f);
    }

    let mut target = serde_json::Map::new();
    target.insert("roomId".into(), json!(room_id));
    target.insert("threadId".into(), json!(thread_id));
    target.insert("msgId".into(), json!(msg_id));
    target.insert("deliveryId".into(), json!(delivery_id));

    let mode = if body.get("wakeMode").and_then(Value::as_str) == Some("mute") {
        "mute"
    } else {
        "cli-queue"
    };
    let marker = format!("[UC Office v2 deliveryId={delivery_id}]");
    let mut lines = vec![
        marker.clone(),
        format!("[统一控制台办公室] 收到定向消息。调用 office_call 读取原文：roomId={room_id} msgId={msg_id}"),
    ];
    if let Some(rp) = body.get("replyPolicy").and_then(Value::as_str) {
        if matches!(rp, "none" | "on_done" | "needed") {
            lines.push(format!("replyPolicy={rp}"));
        }
    }
    let text = lines.join("\n");

    let conn = match open_delivery_db(&cfg.state_dir) {
        Ok(c) => c,
        Err(_) => {
            target.insert("code".into(), json!("delivery-store-unavailable"));
            return make_response(200, "unknown", target);
        }
    };

    let unknown = json!({"deliveryStatus": "unknown", "code": "dispatch-unconfirmed"});
    let inserted = conn
        .execute(
            "INSERT INTO office_deliveries (id, room_id, msg_id, thread_id, mode, receipt)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(id) DO NOTHING",
            params![delivery_id, room_id, msg_id, thread_id, mode, unknown.to_string()],
        )
        .unwrap_or(0);

    let inflight_key = format!("{}:{delivery_id}", cfg.state_dir.display());
    let mut receipt: Value;
    if inserted == 0 {
        let prev = conn.query_row(
            "SELECT room_id, msg_id, thread_id, mode, receipt FROM office_deliveries WHERE id = ?1",
            params![delivery_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        );
        let Ok((pr, pm, pt, pmode, prec)) = prev else {
            target.insert("code".into(), json!("delivery-store-unavailable"));
            return make_response(200, "unknown", target);
        };
        if pr != room_id || pm != msg_id || pt != thread_id || pmode != mode {
            target.insert("code".into(), json!("delivery-id-conflict"));
            return make_response(409, "failed", target);
        }
        let waiter = match inflight_map().lock() {
            Ok(map) => map.get(&inflight_key).cloned(),
            Err(_) => {
                target.insert("code".into(), json!("inflight-lock-poisoned"));
                return make_response(500, "failed", target);
            }
        };
        if let Some(notify) = waiter {
            notify.notified().await;
            let refreshed = conn
                .query_row(
                    "SELECT receipt FROM office_deliveries WHERE id = ?1",
                    params![delivery_id],
                    |r| r.get::<_, String>(0),
                )
                .unwrap_or(prec);
            receipt = serde_json::from_str(&refreshed).unwrap_or(unknown);
        } else {
            receipt = serde_json::from_str(&prec).unwrap_or(unknown);
        }
    } else {
        let notify = Arc::new(Notify::new());
        {
            let Ok(mut map) = inflight_map().lock() else {
                target.insert("code".into(), json!("inflight-lock-poisoned"));
                return make_response(500, "failed", target);
            };
            map.insert(inflight_key.clone(), notify.clone());
        }
        let res = if mode == "mute" {
            json!({"deliveryStatus": "skipped", "code": "muted"})
        } else {
            let q = queue_message(cfg, thread_id, &text, cfg.queue_timeout_ms).await;
            if q.ok {
                json!({"deliveryStatus": "queued", "queueId": q.queue_id, "deliveryMode": "cli-queue"})
            } else {
                let status = if q.code == Some("no-exe") {
                    "offline"
                } else {
                    "failed"
                };
                let mut m = json!({
                    "deliveryStatus": status,
                    "code": q.code.unwrap_or("cli-queue-failed"),
                });
                if let Some(err) = q.error {
                    m["error"] = json!(err.chars().take(300).collect::<String>());
                }
                m
            }
        };
        let _ = conn.execute(
            "UPDATE office_deliveries SET receipt = ?1
             WHERE id = ?2 AND json_extract(receipt, '$.deliveryStatus') <> 'delivered'",
            params![res.to_string(), delivery_id],
        );
        if let Ok(mut map) = inflight_map().lock() {
            map.remove(&inflight_key);
        }
        notify.notify_waiters();
        let stored = conn
            .query_row(
                "SELECT receipt FROM office_deliveries WHERE id = ?1",
                params![delivery_id],
                |r| r.get::<_, String>(0),
            )
            .unwrap_or_else(|_| res.to_string());
        receipt = serde_json::from_str(&stored).unwrap_or(res);
    }

    let ds = receipt
        .get("deliveryStatus")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    if matches!(ds, "unknown" | "queued" | "accepted") {
        if let Some((turn_id, item_id)) = history_receipt(&cfg.history_db, thread_id, &marker) {
            let obj = receipt.as_object_mut();
            if let Some(o) = obj {
                o.insert("turnId".into(), json!(turn_id));
                o.insert("itemId".into(), json!(item_id));
                o.insert("deliveryStatus".into(), json!("delivered"));
                o.insert("code".into(), json!("session-received"));
            }
            let _ = conn.execute(
                "UPDATE office_deliveries SET receipt = ?1
                 WHERE id = ?2 AND json_extract(receipt, '$.deliveryStatus') <> 'delivered'",
                params![receipt.to_string(), delivery_id],
            );
        }
    }

    let final_ds = receipt
        .get("deliveryStatus")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    merge_into_map(&mut target, &receipt);
    make_response(200, &final_ds, target)
}

pub fn query_office_v2_receipt(cfg: &CodexConfig, delivery_id: &str, headers: &HeaderMap) -> (u16, Value) {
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
    let conn = match open_delivery_db(&cfg.state_dir) {
        Ok(c) => c,
        Err(_) => {
            return (
                200,
                json!({"ok": false, "found": false, "deliveryId": dlv, "code": "delivery-store-unavailable"}),
            );
        }
    };
    let row = conn.query_row(
        "SELECT room_id, msg_id, thread_id, receipt FROM office_deliveries WHERE id = ?1",
        params![dlv],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        },
    );
    let Ok((room_id, msg_id, thread_id, receipt_raw)) = row else {
        return (200, json!({"ok": true, "found": false, "deliveryId": dlv}));
    };
    let mut receipt: Value = serde_json::from_str(&receipt_raw)
        .unwrap_or_else(|_| json!({"deliveryStatus": "unknown"}));
    let marker = format!("[UC Office v2 deliveryId={dlv}]");
    let ds = receipt
        .get("deliveryStatus")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    if matches!(ds, "unknown" | "queued" | "accepted") {
        if let Some((turn_id, item_id)) = history_receipt(&cfg.history_db, &thread_id, &marker) {
            if let Some(o) = receipt.as_object_mut() {
                o.insert("turnId".into(), json!(turn_id));
                o.insert("itemId".into(), json!(item_id));
                o.insert("deliveryStatus".into(), json!("delivered"));
                o.insert("code".into(), json!("session-received"));
            }
            let _ = conn.execute(
                "UPDATE office_deliveries SET receipt = ?1
                 WHERE id = ?2 AND json_extract(receipt, '$.deliveryStatus') <> 'delivered'",
                params![receipt.to_string(), dlv],
            );
        }
    }
    let mut out = serde_json::Map::new();
    out.insert("ok".into(), json!(true));
    out.insert("found".into(), json!(true));
    out.insert("deliveryId".into(), json!(dlv));
    out.insert("roomId".into(), json!(room_id));
    out.insert("msgId".into(), json!(msg_id));
    out.insert("sessionId".into(), json!(thread_id));
    out.insert("threadId".into(), json!(thread_id));
    merge_into_map(&mut out, &receipt);
    (200, Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[tokio::test]
    async fn office_v2_receipt_auth_mute_conflict_and_history_upgrade() {
        let tmp = tempfile::tempdir().unwrap();
        let data_root = tmp.path().join("data");
        let ctrl = data_root.join("control");
        let state_dir = tmp.path().join("state");
        std::fs::create_dir_all(&ctrl).unwrap();
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::write(ctrl.join("internal.token"), "tok-test-123").unwrap();
        let history_db = tmp.path().join("thread_history_1.sqlite");
        let hconn = Connection::open(&history_db).unwrap();
        hconn
            .execute_batch(
                "CREATE TABLE thread_items (thread_id TEXT, item_type TEXT, item_id TEXT, turn_id TEXT, item_json TEXT, created_at_ms INTEGER);",
            )
            .unwrap();
        drop(hconn);

        let mut cfg = CodexConfig::load();
        cfg.agent_id = "codex".into();
        cfg.data_root = data_root;
        cfg.state_dir = state_dir;
        cfg.history_db = history_db.clone();

        // Bad token -> 403
        let (st, _) = handle_office_v2_wake(&cfg, &json!({"agentId":"codex"}), &HeaderMap::new()).await;
        assert_eq!(st, 403);

        let mut headers = HeaderMap::new();
        headers.insert("x-console-internal", HeaderValue::from_static("tok-test-123"));

        // Mute delivery succeeds as skipped and persists
        let body = json!({
            "agentId": "codex",
            "roomId": "room_1",
            "sessionId": "sess_1",
            "msgId": "msg_1",
            "deliveryId": "dlv_1",
            "wakeMode": "mute",
        });
        let (st, res) = handle_office_v2_wake(&cfg, &body, &headers).await;
        assert_eq!(st, 200);
        assert_eq!(res["deliveryStatus"], "skipped");

        // Conflicting target with same deliveryId -> 409
        let conflict = json!({
            "agentId": "codex",
            "roomId": "room_2",
            "sessionId": "sess_1",
            "msgId": "msg_1",
            "deliveryId": "dlv_1",
            "wakeMode": "mute",
        });
        let (st, res) = handle_office_v2_wake(&cfg, &conflict, &headers).await;
        assert_eq!(st, 409);
        assert_eq!(res["code"], "delivery-id-conflict");

        // Query receipt for unknown -> upgrades to delivered once history row exists
        let conn = open_delivery_db(&cfg.state_dir).unwrap();
        conn.execute(
            "INSERT INTO office_deliveries VALUES ('dlv_q', 'room_1', 'msg_q', 'sess_1', 'cli-queue', '{\"deliveryStatus\":\"queued\"}')",
            [],
        )
        .unwrap();
        drop(conn);
        let hconn = Connection::open(&history_db).unwrap();
        let marker = "[UC Office v2 deliveryId=dlv_q]";
        let item_json = json!({"type":"userMessage","content":[{"type":"text","text":format!("{marker}\nbody")}]});
        hconn
            .execute(
                "INSERT INTO thread_items VALUES ('sess_1', 'userMessage', 'item_1', 'turn_1', ?1, 1000)",
                params![item_json.to_string()],
            )
            .unwrap();
        drop(hconn);
        let (st, q) = query_office_v2_receipt(&cfg, "dlv_q", &headers);
        assert_eq!(st, 200);
        assert_eq!(q["deliveryStatus"], "delivered");
        assert_eq!(q["turnId"], "turn_1");
        assert_eq!(q["itemId"], "item_1");
    }
}
