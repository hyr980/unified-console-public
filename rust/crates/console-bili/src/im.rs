//! Bilibili IM unread trigger decision & shared Office wake channel notification.
//! Preserves the exact boundary:
//!   - Bilibili decides WHEN to notify (`decide_notify`: baseline on first run, wake only on unread rise)
//!     and builds `note` + `imUnread`.
//!   - Delivery goes through the shared Office wake channel (`POST /api/message` with `source="system"`,
//!     `type="chat.message"`, `data: { note, imUnread }`), and Office does NOT parse or rewrite them.

use chrono::Utc;
use console_shared::env::read_internal_token;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotifyDecision {
    pub notify: bool,
    pub first: bool,
    pub rose: bool,
    pub reason: String,
}

/// Pure trigger decision (`decideNotify` in backend/bili/lib/im.mjs).
pub fn decide_notify(prev: Option<i64>, total: i64, force: bool, notify_flag: bool) -> NotifyDecision {
    let first = prev.is_none();
    let rose = prev.map(|p| total > p).unwrap_or(false);
    if !notify_flag {
        return NotifyDecision {
            notify: false,
            first,
            rose,
            reason: "这次只算不叫（notify=false）".into(),
        };
    }
    if first {
        return NotifyDecision {
            notify: force,
            first,
            rose,
            reason: if force {
                String::new()
            } else {
                "第一次跑，只记基线".into()
            },
        };
    }
    if !rose && !force {
        return NotifyDecision {
            notify: false,
            first,
            rose,
            reason: "未读没有涨".into(),
        };
    }
    NotifyDecision {
        notify: true,
        first,
        rose,
        reason: if force && !rose {
            "手动强制叫一次".into()
        } else {
            "未读涨了".into()
        },
    }
}

pub fn format_signed_im(text: &str, sender: Option<&Value>, sign: bool) -> String {
    let trimmed = text.trim();
    if !sign {
        return trimmed.to_string();
    }
    let id = sender
        .and_then(|s| s.get("id"))
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");
    let nick = sender
        .and_then(|s| s.get("nick"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(id);
    format!("{trimmed}\n—— {nick}（{id}）")
}

/// Send Bilibili IM notification through the shared Office wake channel.
pub async fn notify_office(
    client: &reqwest::Client,
    office_base: &str,
    data_root: &Path,
    targets: &[String],
    note: &str,
    total_unread: i64,
) -> Value {
    let token = read_internal_token(data_root);
    if token.is_empty() {
        return json!({
            "ok": false,
            "error": "读不到内部凭条，办公室会拒这条通知"
        });
    }
    let now = Utc::now();
    let env = json!({
        "id": format!("sys-im-{}-{}", now.format("%Y%m%d%H%M%S"), now.timestamp_millis() % 1000),
        "source": "system",
        "specversion": "1.0",
        "type": "chat.message",
        "to": targets,
        "time": now.to_rfc3339(),
        "data": {
            "note": note,
            "imUnread": total_unread,
        }
    });
    let url = format!("{}/api/message", office_base.trim_end_matches('/'));
    match client
        .post(&url)
        .header("x-console-internal", token)
        .timeout(Duration::from_secs(15))
        .json(&json!({ "memberId": "system", "envelope": env }))
        .send()
        .await
    {
        Ok(resp) => {
            let status = resp.status();
            let b: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() || b.get("ok").and_then(|v| v.as_bool()) == Some(false) {
                json!({
                    "ok": false,
                    "error": b.get("error").and_then(|v| v.as_str()).map(String::from).unwrap_or_else(|| format!("办公室回 {}", status.as_u16()))
                })
            } else {
                json!({
                    "ok": true,
                    "seq": b.get("data").and_then(|d| d.get("seq")).cloned(),
                    "delivered": b.get("data").and_then(|d| d.get("delivered")).cloned().unwrap_or_else(|| json!([])),
                })
            }
        }
        Err(e) => json!({ "ok": false, "error": format!("打办公室失败：{e}") }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decide_notify_sets_baseline_first_then_wakes_only_on_rise() {
        let d1 = decide_notify(None, 3, false, true);
        assert!(!d1.notify && d1.first);
        let d2 = decide_notify(Some(3), 3, false, true);
        assert!(!d2.notify && !d2.rose);
        let d3 = decide_notify(Some(3), 4, false, true);
        assert!(d3.notify && d3.rose);
        let d4 = decide_notify(Some(4), 4, true, true);
        assert!(d4.notify);
    }
}
