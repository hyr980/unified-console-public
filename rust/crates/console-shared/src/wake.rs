//! 通用唤醒投递器（2026-12-13 从 `console-office/src/wake.rs` 下沉）。
//!
//! ## 为什么下沉
//!
//! 原来的投递实现只在办公室那一份：查 `bindings(agent_id, "office")` →
//! Codex 直写 `wakeQueueDb` 的 `queued_items`／其余宿主带内部凭条 POST `/console/wake`。
//! 花园（`purpose="garden"`）要走**同一条**底层链路，如果再抄一份，
//! 凭条、路径、退避这些细节迟早漂开，而且漂了不报错。
//!
//! ⇒ 这里只留**与时序无关的底层动作**，`purpose` 由调用方传进来：
//!   · `console-office` 传 `"office"`（默认正文是办公室话术）
//!   · `console-garden` 传 `"garden"` + 自定义人话简报正文
//!
//! ⚠️ 这里**不做**唤醒目标决策（去重／回声保护／@all 展开）——那是办公室的策略层
//!    （`plan_wake`），花园没有「一条消息叫醒多个目标」的语义。混进来会让两边都难测。
//!
//! ## 两条投递路（都没变，只是搬了家）
//!
//! 1. **Codex 直写队列库**：它自己的桌面端会消费 `queued_items`。这条路依赖 Codex
//!    的内部格式，所以失败必须能退回 HTTP 推送（不在这里重试，直接往下走）。
//! 2. **HTTP 插件推送**：`POST /console/wake`，等 `{ok:true}`。先标准路径再兼容旧路径。
//!
//! ⚠️⚠️ 凭条（`x-console-internal`）**必须**带。2026-12-07 真故障：漏了这个头，
//!    收端 `host/antigravity/lib/core.mjs` 的全局闸门直接 401，消息入账成功、
//!    回执永远 `delivered` 为空，而办公室自己看不出错。搬家时这一行原样保留。

use crate::store::ControlStore;
use chrono::Utc;
use rand::RngCore;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

pub const PLUGIN_WAKE_PATH: &str = "/console/wake";
pub const LEGACY_PLUGIN_WAKE_PATH: &str = "/dsh-office/wake";
pub const DEFAULT_PUSH_TIMEOUT_MS: u64 = 8000;

/// 办公室用途（缺省值，保持与改造前 100% 一致）。
pub const OFFICE_PURPOSE: &str = "office";
/// 花园用途（《共在之境》VR 空间，专用独立工作区）。
pub const GARDEN_PURPOSE: &str = "garden";

/// 用途规范化：空／纯空白一律回落到 `office`。
///
/// ⚠️ 这是**向后兼容的唯一闸口**：改造前所有调用方都不传 purpose，
///    它们必须继续落到 office 那条绑定上，否则一升级办公室就全哑了。
pub fn normalize_purpose(purpose: Option<&str>) -> String {
    let s = purpose.map(str::trim).unwrap_or("");
    if s.is_empty() {
        OFFICE_PURPOSE.to_string()
    } else {
        s.to_string()
    }
}

/// 是否「花园直塞」形态：`purpose=garden` 且给了非空正文。
///
/// ⚠️ 两个条件缺一不可：只给 purpose 没给正文 ⇒ 仍然走寻址话术（让 AI 自己去读）；
///    给了正文但 purpose 不是 garden ⇒ 那是别的用途的自定义话术，与花园无关。
pub fn is_garden_direct(purpose: &str, text: Option<&str>) -> bool {
    purpose == GARDEN_PURPOSE && text.map(|t| !t.trim().is_empty()).unwrap_or(false)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryVia {
    /// Codex 直写队列库（`queued_items`）
    DirectQueue,
    /// HTTP 推到宿主插件
    PluginHttp,
}

impl DeliveryVia {
    pub fn as_str(self) -> &'static str {
        match self {
            DeliveryVia::DirectQueue => "direct-queue",
            DeliveryVia::PluginHttp => "plugin-http",
        }
    }
}

#[derive(Debug, Clone)]
pub enum DeliveryOutcome {
    Woke {
        via: DeliveryVia,
        delivered: Value,
        /// 直写那一步失败过、靠 HTTP 退回才成功时带出来的原因。
        /// ⚠️ 2026-12-13 加（猫猫审查建议）：原来只有 `Silent` 分支能看出"直写坏了"，
        /// 一旦 HTTP 退回到位就什么都看不出来 —— 事后查"为什么这次慢了 3 秒"无从下手。
        fell_back_from: Option<(String, String)>,
    },
    Silent { silent: Value },
}

/// 一次投递的全部入参。
///
/// ⚠️ `text` 是**HTTP 推送正文**，`codex_text` 是**Codex 直写队列正文**：
///    两条路的话术本来就不一样（Codex 那条带 `threadId=`，插件那条带「请调 office_call」），
///    所以不能合成一个字段。`codex_text = None` ⇒ 用默认办公室话术（改造前的行为）。
pub struct WakeDelivery<'a> {
    pub store: &'a ControlStore,
    /// 目标 agent（`fish` / `codex` / `antigravity`…）
    pub target_id: &'a str,
    /// 用途：office / garden / 其他
    pub purpose: &'a str,
    /// 调用方已知的会话（办公室从自己的会话表带过来）。绑定的优先级更高。
    pub session_id: Option<&'a str>,
    /// 宿主门牌号 `host:port`；空 ⇒ 没门牌号，只能如实回 silent。
    pub host: &'a str,
    /// HTTP 推送正文
    pub text: &'a str,
    /// Codex 直写队列正文；`None` ⇒ 用默认办公室话术
    pub codex_text: Option<String>,
    pub msg_id: &'a str,
    pub seq: Option<u64>,
    pub event_id: &'a str,
    pub push_timeout_ms: u64,
    pub internal_token: &'a str,
}

/// 投递到**一个**目标。不做任何唤醒策略判断。
pub async fn deliver_wake(client: &reqwest::Client, d: WakeDelivery<'_>) -> DeliveryOutcome {
    let target_id = d.target_id;
    let purpose = d.purpose;

    // ① 绑定优先级最高：正本是控制面的 `bindings.json`，不用"最后上报的会话"。
    let binding_session = d
        .store
        .find_binding(target_id, purpose)
        .map(|b| b.session_id)
        .filter(|s| !s.is_empty());
    let session_id = binding_session.or_else(|| d.session_id.map(String::from));

    // ② Codex 直写队列（仅当它登记过 wakeQueueDb 且有会话）
    let wake_queue_db = d
        .store
        .get_agent(target_id)
        .map(|a| a.wake_queue_db)
        .filter(|s| !s.is_empty());

    let mut direct_error: Option<(String, String)> = None;
    if let (Some(qdb), Some(sid)) = (wake_queue_db, session_id.as_deref()) {
        let nudge = match d.codex_text.as_deref() {
            // 自定义正文（花园直塞）⇒ 原样投，不套办公室模板
            Some(t) if !t.trim().is_empty() => t.to_string(),
            _ => build_codex_nudge_text(sid, d.event_id, d.msg_id, d.seq),
        };
        match queue_direct_to_codex(&qdb, sid, &nudge) {
            Ok((queue_id, queue_order)) => {
                return DeliveryOutcome::Woke {
                    via: DeliveryVia::DirectQueue,
                    delivered: json!({
                        "targetId": target_id,
                        "sessionId": sid,
                        "purpose": purpose,
                        "wake": true,
                        "via": DeliveryVia::DirectQueue.as_str(),
                        "queueId": queue_id,
                        "queueOrder": queue_order,
                    }),
                    fell_back_from: None,
                };
            }
            Err((code, err)) => direct_error = Some((code, err)),
        }
    }

    // ③ HTTP 推送（直写失败也走这里，不放弃）
    if d.host.trim().is_empty() {
        return DeliveryOutcome::Silent {
            silent: silent_json(
                target_id,
                purpose,
                direct_error,
                "没报门牌号，推不到插件（消息在账本里，等它自己来读）",
            ),
        };
    }

    let base_host = if d.host.starts_with("http://") || d.host.starts_with("https://") {
        d.host.trim_end_matches('/').to_string()
    } else {
        format!("http://{}", d.host)
    };

    let payload = json!({
        "memberId": target_id,
        "agentId": target_id,
        "reason": "message",
        "purpose": purpose,
        "msgId": d.msg_id,
        "seq": d.seq.unwrap_or(0),
        "sessionId": session_id,
        "eventId": d.event_id,
        "text": d.text,
    });

    let mut last_resp = None;
    let mut last_err: Option<String> = None;
    for path in [PLUGIN_WAKE_PATH, LEGACY_PLUGIN_WAKE_PATH] {
        let url = format!("{base_host}{path}");
        match client
            .post(&url)
            .header("x-console-internal", d.internal_token)
            .timeout(Duration::from_millis(d.push_timeout_ms))
            .json(&payload)
            .send()
            .await
        {
            Ok(resp) if matches!(resp.status().as_u16(), 404 | 405) && path == PLUGIN_WAKE_PATH => {
                last_resp = Some(resp);
                continue;
            }
            Ok(resp) => {
                last_resp = Some(resp);
                last_err = None;
                break;
            }
            Err(e) => {
                last_err = Some(e.to_string());
                break;
            }
        }
    }

    match (last_resp, last_err) {
        (Some(resp), None) => {
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if status.is_success() && body.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                let who = body
                    .get("sessionId")
                    .and_then(|v| v.as_str())
                    .map(String::from)
                    .or(session_id);
                DeliveryOutcome::Woke {
                    via: DeliveryVia::PluginHttp,
                    delivered: json!({
                        "targetId": target_id,
                        "sessionId": who,
                        "purpose": purpose,
                        "wake": true,
                        "via": DeliveryVia::PluginHttp.as_str(),
                    }),
                    fell_back_from: direct_error.clone(),
                }
            } else {
                let err_msg = body
                    .get("error")
                    .and_then(|v| v.as_str())
                    .map(String::from)
                    .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
                DeliveryOutcome::Silent {
                    silent: silent_json(
                        target_id,
                        purpose,
                        direct_error,
                        &format!("推给插件没成：{err_msg}（消息在账本里，等它自己来读）"),
                    ),
                }
            }
        }
        (_, Some(e)) => DeliveryOutcome::Silent {
            silent: silent_json(
                target_id,
                purpose,
                direct_error,
                &format!("推给插件没成：{e}（消息在账本里，等它自己来读）"),
            ),
        },
        (None, None) => DeliveryOutcome::Silent {
            silent: silent_json(
                target_id,
                purpose,
                direct_error,
                "推给插件没成（消息在账本里，等它自己来读）",
            ),
        },
    }
}

fn silent_json(
    target_id: &str,
    purpose: &str,
    direct_error: Option<(String, String)>,
    reason: &str,
) -> Value {
    let mut v = json!({
        "targetId": target_id,
        "purpose": purpose,
        "reason": reason,
    });
    // 直写那一步失败过就一并带出来：不然「为什么这次走 HTTP 慢了一截」无从查。
    if let Some((code, err)) = direct_error {
        v["codexDirectCode"] = json!(code);
        v["codexDirectError"] = json!(err.chars().take(400).collect::<String>());
    }
    v
}

/// 办公室话术的 Codex 直写正文（改造前一字不改，`bridge.js:1049-1058` 同口径）。
pub fn build_codex_nudge_text(
    thread_id: &str,
    event_id: &str,
    msg_id: &str,
    seq: Option<u64>,
) -> String {
    let ev = if event_id.is_empty() { "-" } else { event_id };
    let mid = if msg_id.is_empty() { "-" } else { msg_id };
    let sq = seq.map(|s| s.to_string()).unwrap_or_else(|| "-".to_string());
    format!(
        "[Unified Console 4.0 办公室] 有定向到你的消息，请立刻处理： 调用 office_call(tool=\"read_messages\") 读取正文。 eventId={ev} msgId={mid} seq={sq} threadId={thread_id}"
    )
}

fn random_uuid_v4() -> String {
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// 直写 Codex 桌面的队列库（`queue_1.sqlite`），与 `backend/office/bridge.js:983-1038` 同形：
///   - 表：`queued_items(id, thread_id, payload_json, queue_order, created_at_ms, updated_at_ms)`
///   - `queue_order`：同一 thread 内 `COALESCE(MAX(queue_order), -1) + 1`，在 `BEGIN IMMEDIATE` 里取
///   - `payload_json`：`{"UserInput":{"content":[{"type":"text","text":"...","text_elements":[]}],"client_id":"<uuid>"}}`
pub fn queue_direct_to_codex(
    queue_db_path: &str,
    thread_id: &str,
    nudge_text: &str,
) -> Result<(String, i64), (String, String)> {
    if queue_db_path.trim().is_empty() || !Path::new(queue_db_path).exists() {
        return Err((
            "no-queue-db".to_string(),
            format!("找不到 Codex 队列库：{queue_db_path}"),
        ));
    }
    let mut conn =
        Connection::open(queue_db_path).map_err(|e| classify_sqlite_err(&e.to_string()))?;
    conn.busy_timeout(Duration::from_millis(5000))
        .map_err(|e| classify_sqlite_err(&e.to_string()))?;

    let now = Utc::now().timestamp_millis();
    let id = random_uuid_v4();
    let payload = json!({
        "UserInput": {
            "content": [{ "type": "text", "text": nudge_text, "text_elements": [] }],
            "client_id": random_uuid_v4(),
        }
    })
    .to_string();

    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| classify_sqlite_err(&e.to_string()))?;

    let next_order: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(queue_order), -1) + 1 FROM queued_items WHERE thread_id = ?",
            params![thread_id],
            |r| r.get(0),
        )
        .map_err(|e| classify_sqlite_err(&e.to_string()))?;

    tx.execute(
        "INSERT INTO queued_items (id, thread_id, payload_json, queue_order, created_at_ms, updated_at_ms)
         VALUES (?, ?, ?, ?, ?, ?)",
        params![id, thread_id, payload, next_order, now, now],
    )
    .map_err(|e| classify_sqlite_err(&e.to_string()))?;

    tx.commit()
        .map_err(|e| classify_sqlite_err(&e.to_string()))?;

    Ok((id, next_order))
}

fn classify_sqlite_err(msg: &str) -> (String, String) {
    let low = msg.to_ascii_lowercase();
    let code = if low.contains("no such table") || low.contains("no such column") {
        "queue-schema-changed"
    } else if low.contains("unique constraint") {
        "queue-order-conflict"
    } else if low.contains("database is locked") || low.contains("database table is locked") {
        "queue-busy"
    } else {
        "queue-write-failed"
    };
    (code.to_string(), msg.chars().take(400).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn purpose_defaults_to_office_and_keeps_any_other_value() {
        assert_eq!(normalize_purpose(None), "office");
        assert_eq!(normalize_purpose(Some("")), "office");
        assert_eq!(normalize_purpose(Some("   ")), "office");
        assert_eq!(normalize_purpose(Some("office")), "office");
        assert_eq!(normalize_purpose(Some("garden")), "garden");
        assert_eq!(normalize_purpose(Some(" maintenance ")), "maintenance");
    }

    #[test]
    fn garden_direct_needs_both_purpose_and_body() {
        assert!(is_garden_direct("garden", Some("进来坐")));
        assert!(!is_garden_direct("garden", Some("   ")));
        assert!(!is_garden_direct("garden", None));
        assert!(!is_garden_direct("office", Some("进来坐")));
    }

    #[test]
    fn office_nudge_text_is_byte_identical_to_legacy() {
        let got = build_codex_nudge_text("sess-1", "fish:msg-1", "msg-1", Some(7));
        assert_eq!(
            got,
            "[Unified Console 4.0 办公室] 有定向到你的消息，请立刻处理： 调用 office_call(tool=\"read_messages\") 读取正文。 eventId=fish:msg-1 msgId=msg-1 seq=7 threadId=sess-1"
        );
        // 空字段回落到 `-`，与改造前一致
        let blank = build_codex_nudge_text("sess-2", "", "", None);
        assert!(blank.contains("eventId=- msgId=- seq=-"));
    }
}
