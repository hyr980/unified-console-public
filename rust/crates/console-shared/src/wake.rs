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
//! ## 2026-12-18（#1534/#1535）路由调整：**不再按 `wakeQueueDb` 绕开插件直写队列**
//!
//! 旧逻辑：agent 登记过 `wakeQueueDb` 就直写 `queued_items` 返回 `direct-queue`，
//! 压根不问宿主忙不忙 ⇒ 会话正在跑时插话也只会排队，且无从判断该不该插话。
//! 现在 **办公室与花园统一只走 HTTP 插件判定**（`POST <host>/console/wake`），
//! 由宿主 Codex 插件（`host/codex/lib/wake-endpoint.mjs`）向 app-server 转发器问忙闲后决定：
//!   · 忙 → 原生 `turn/steer` 插当前轮，回执带 `deliveryMode=steer`（成功才是 Woke）；
//!   · 空闲 → 原桌面队列唤醒（office 原话术 / garden 原正文），回执带 `deliveryMode=idle-queue-start`；
//!   · 未知/超时/被拒/失败 → HTTP 非 ok 或 `ok:false` → 这里如实回 `Silent`，
//!     **绝不回落直写队列**（否则又变成事后排队补发）。
//!
//! 宿主门牌号 `host` 来自绑定的 `host` 字段（`wakeQueueDb` 不再参与路由）。
//! `queue_direct_to_codex` 等函数暂时保留给旧测试/诊断引用，但 `deliver_wake` 不再调用它们。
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
pub const MEDIA_PURPOSE: &str = "media";

/// console_bind_session defaults to a session-only binding. Resolve only the
/// matching member/session registration, never an office binding or last active agent.
pub fn media_route(store: &ControlStore, member: &str) -> Option<crate::store::BindingRecord> {
    if member.trim().is_empty() || member == "@all" {
        return None;
    }
    let mut b = store.find_binding(member, MEDIA_PURPOSE)?;
    if b.session_id.trim().is_empty() {
        return None;
    }
    if b.host.trim().is_empty() {
        b.host = store.load_sessions().into_iter()
            .find(|s| s.agent_id == member && s.session_id == b.session_id)?.host;
        if b.host.trim().is_empty() {
            // Desktop listeners register at agent scope, not per thread.
            // The destination session remains the explicitly bound media session.
            b.host = store.get_agent(member)?.hosts.into_iter()
                .max_by(|a, b| a.1.last_seen_at.cmp(&b.1.last_seen_at))?.0;
        }
    }
    // This endpoint receives the local internal token. Remote members must
    // register their local host bridge, never an arbitrary callback URL.
    let host = b.host.trim().trim_end_matches('/');
    let addr = host.strip_prefix("http://").unwrap_or(host);
    let addr = addr.strip_prefix("localhost:").map(|p| format!("127.0.0.1:{p}"))
        .unwrap_or_else(|| addr.to_owned());
    let socket = addr.parse::<std::net::SocketAddr>().ok()?;
    if !socket.ip().is_loopback() || socket.port() == 0 {
        return None;
    }
    b.host = socket.to_string();
    Some(b)
}

fn loopback_base_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("http://") {
        ("http", r)
    } else if let Some(r) = trimmed.strip_prefix("https://") {
        ("https", r)
    } else {
        ("http", trimmed)
    };
    if rest.contains('/') || rest.contains('?') || rest.contains('#') {
        return None;
    }
    let addr = if let Some(p) = rest.strip_prefix("localhost:") {
        format!("127.0.0.1:{p}")
    } else if let Some(p) = rest.strip_prefix("LOCALHOST:") {
        format!("127.0.0.1:{p}")
    } else {
        rest.to_owned()
    };
    let socket = addr.parse::<std::net::SocketAddr>().ok()?;
    if !socket.ip().is_loopback() || socket.port() == 0 {
        return None;
    }
    Some(format!("{scheme}://{rest}"))
}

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
pub async fn deliver_wake(_client: &reqwest::Client, d: WakeDelivery<'_>) -> DeliveryOutcome {
    let target_id = d.target_id;
    let purpose = d.purpose;

    // ① 绑定优先级最高：正本是控制面的 `bindings.json`，不用"最后上报的会话"。
    let media = purpose == MEDIA_PURPOSE;
    let reject = |reason: &str| DeliveryOutcome::Silent {
        silent: silent_json(target_id, purpose, None, reason),
    };
    let (session_id, binding_version) = if media {
        let Some(binding) = media_route(d.store, target_id) else {
            return reject("media-binding-missing");
        };
        if d.session_id != Some(binding.session_id.as_str()) || binding.host != d.host {
            return reject("media-binding-changed");
        }
        if d.text.trim().is_empty() || d.event_id.trim().is_empty() || d.internal_token.trim().is_empty() {
            return reject("media-invalid-delivery");
        }
        (Some(binding.session_id), Some(binding.version))
    } else {
        let session = d.store.find_binding(target_id, purpose)
            .map(|b| b.session_id).filter(|s| !s.is_empty());
        (session.or_else(|| d.session_id.map(String::from)), None)
    };

    // ② 2026-12-18（#1534/#1535）：**不再**因 `wakeQueueDb` 直写 `queued_items` 绕开插件。
    //    办公室与花园统一只走下面的 HTTP 插件判定：插件负责问转发器忙闲、忙时同轮 steer、空闲才写队列。
    //    （直写绕开插件会让忙时插话无从判定、失败也会被误当投变成事后排队。）
    let _ = d.codex_text.as_deref(); // 保留字段（调用方仍在传），路由已不使用
    let direct_error: Option<(String, String)> = None;

    // ③ HTTP 推送：没门牌号就如实 silent（消息在账本里，等它自己来读）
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

    // M3-P2-1: 仅允许向本机回环地址发送带 x-console-internal 的唤醒请求。
    let Some(base_host) = loopback_base_url(d.host) else {
        if media {
            return reject("media-invalid-host");
        }
        return DeliveryOutcome::Silent {
            silent: silent_json(
                target_id,
                purpose,
                direct_error,
                "门牌号不是本机回环地址，已拒绝发送内部凭条",
            ),
        };
    };
    let mut payload = json!({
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

    if let Some(version) = binding_version {
        payload["bindingVersion"] = json!(version);
    }
    // M3-P2-1: 所有分支统一禁用代理与重定向，避免内部凭条通过代理或跳转外泄。
    let client = match reqwest::Client::builder().no_proxy()
            .redirect(reqwest::redirect::Policy::none()).build() {
            Ok(c) => c,
            Err(_) => {
                if media {
                    return reject("media-client-unavailable");
                }
                return DeliveryOutcome::Silent {
                    silent: silent_json(
                        target_id,
                        purpose,
                        direct_error,
                        "唤醒 HTTP 客户端初始化失败",
                    ),
                };
            }
    };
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
            Ok(resp) if matches!(resp.status().as_u16(), 404 | 405) && !media && path == PLUGIN_WAKE_PATH => {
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
                if media {
                    for field in ["sessionId", "threadId"] {
                        if let Some(actual) = body.get(field).and_then(Value::as_str) {
                            if Some(actual) != session_id.as_deref() {
                                return reject("media-wrong-session");
                            }
                        }
                    }
                    if ["delivered", "accepted"].iter().any(|key| body[*key] == false) {
                        return reject("media-delivery-rejected");
                    }
                }
                let who = body
                    .get("sessionId")
                    .and_then(|v| v.as_str())
                    .map(String::from)
                    .or(session_id);
                // 2026-12-17 联调优化：宿主回执里带 deliveryMode=steer 表示插话进当前轮（忙时不排队）。
                // 只有 garden 用途需要如实区分；office 等旧回执没有该字段，保持原样。
                let delivery_mode = body
                    .get("deliveryMode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let mut delivered = json!({
                    "targetId": target_id,
                    "sessionId": who,
                    "purpose": purpose,
                    "wake": true,
                    "via": DeliveryVia::PluginHttp.as_str(),
                });
                if !delivery_mode.is_empty() {
                    delivered["deliveryMode"] = json!(delivery_mode);
                }
                DeliveryOutcome::Woke {
                    via: DeliveryVia::PluginHttp,
                    delivered,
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
