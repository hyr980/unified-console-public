//! 媒体唤醒投递（#2040）：撤掉 office_link / send_message / MEDIA_OFFICE_BASE，直接复用
//! `console_shared::wake::deliver_wake`（与办公室出站、花园同一条底层链路）。
//!
//! 规则：
//!   - 用途绑定：控制面 bindings.json 里 `agentId=<值班成员>, purpose="media"` 的绑定（含 host 门牌号）。
//!     没有绑定 → **不投递、不回退办公室**：任务保持 queued（缺绑定排队），附原因 media-binding-missing。
//!   - 只投给去重后的唯一值班员（目标已在调度层定为单个成员）；只含引用（任务 id/平台/账号/会话/消息引用），
//!     不含私信正文；正文是给会话看的寻址话术（请自己去带权限的媒体工具读取引用）。
//!   - 按 deliver_wake 的回执记状态：Woke → delivered（woke）；Silent → failed:<reason>（未送达，不显示已唤醒）。
//!   - 仅确需跨成员协作（点名转交）时才另走办公室——那也由调用方显式选择，不回退。
//!   - 永不向多个成员广播。

use console_shared::store::ControlStore;
use console_shared::wake::{deliver_wake, DeliveryOutcome, WakeDelivery};
use serde_json::{json, Value};
use std::path::Path;

/// 媒体用途（与办公室 office、花园 garden 并列；控制面按 purpose 找绑定，绝不串线）。
pub use console_shared::wake::MEDIA_PURPOSE;
pub const MEDIA_WAKE_TIMEOUT_MS: u64 = 8000;

/// 引用型唤醒正文（寻址话术，不含私信正文）。事件里带 eventId 以便宿主核实落地。
pub fn build_media_wake_text(task_id: &str, platform: &str, account: &str, kind: &str, conversation_id: &str, work_id: Option<&str>, references: &[String], relay: bool, event_id: &str) -> String {
    let refs = references.join(",");
    let work = work_id.unwrap_or("-");
    let head = if relay { "有人点名把一条媒体任务转交给你" } else { "有一条媒体任务由你值班处理" };
    format!("[媒体值班] {head}（仅引用，正文请按权限回媒体工具读取，不要在办公室索要私信正文）。eventId={event_id} taskId={task_id} platform={platform} account={account} kind={kind} conversationId={conversation_id} workId={work} references={refs} 处理入口：请用 MCP 工具 media_call（op=assigned_tasks / dm_read / dm_reply）查看并处理，不要重复发送。")
}

#[derive(Debug, Clone)]
pub struct MediaWakeRequest {
    pub task_id: String,
    pub target_member: String,
    pub platform: String,
    pub account: String,
    pub kind: String,
    pub conversation_id: String,
    pub work_id: Option<String>,
    pub references: Vec<String>,
    pub relay: bool,
    pub notice: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MediaWakeDelivery {
    pub task_id: String,
    pub target: String,
    /// delivered / failed / queued（缺绑定）
    pub outcome: String,
    pub code: Option<String>,
    pub detail: Option<Value>,
}

/// 读控制面，判断该成员是否有 media 用途绑定（有 session_id 与 host 才算可投）。
pub fn media_binding_for(member: &str, control_root: &Path) -> Option<console_shared::store::BindingRecord> {
    let store = ControlStore::new(control_root);
    console_shared::wake::media_route(&store, member)
}

/// 投递一条媒体唤醒。返回结构化结果（由调用方回写任务 wakeDelivery 与状态）。
/// 缺绑定 / 无门牌号 → outcome=queued（不假称已唤醒，也不回退办公室、不投给其他人）。
/// 发布 wake 投递（从不群发：一次只给 req.target_member 一人）。
pub async fn deliver_media_wake(client: &reqwest::Client, control_root: &Path, internal_token: &str, req: &MediaWakeRequest) -> MediaWakeDelivery {
    let event_id = format!("media:{}:{}", req.platform, req.task_id);
    let text = build_media_wake_text(&req.task_id, &req.platform, &req.account, &req.kind, &req.conversation_id, req.work_id.as_deref(), &req.references, req.relay, &event_id);
    // 网页版 Gemini（小猫猫）在桥接模式下走桌面内置浏览器 gemini_bridge 直推唤醒
    if req.target_member == "gemini" {
        // http_api 默认传入 data_root（local/data），部分调用方可能传入 local/data/control
        let data_root = if control_root.file_name().and_then(|s| s.to_str()) == Some("control") {
            control_root.parent().unwrap_or(control_root)
        } else {
            control_root
        };
        if console_shared::gemini_bridge::bridge_mode(data_root) {
            if let Some(rt) = console_shared::gemini_bridge::read_runtime(data_root) {
                let id_bg = event_id.clone();
                let text_bg = text.clone();
                let outcome = tokio::task::spawn_blocking(move || {
                    console_shared::gemini_bridge::request(&rt, id_bg, "wake", text_bg, Vec::new())
                })
                .await
                .unwrap_or(console_shared::gemini_bridge::Outcome::Uncertain);
                return match outcome {
                    // Pending 只表示已入桥接临时续接队列（还没写入对话），不能当成已送达；Sent 才是回到了 Gemini 对话里。
                    console_shared::gemini_bridge::Outcome::Sent => MediaWakeDelivery {
                        task_id: req.task_id.clone(),
                        target: req.target_member.clone(),
                        outcome: "delivered".into(),
                        code: None,
                        detail: Some(json!({"via": "gemini-bridge", "status": "sent"})),
                    },
                    console_shared::gemini_bridge::Outcome::Pending => MediaWakeDelivery {
                        task_id: req.task_id.clone(),
                        target: req.target_member.clone(),
                        outcome: "queued".into(),
                        code: Some("gemini-bridge-pending".into()),
                        detail: Some(json!({"via": "gemini-bridge", "status": "pending"})),
                    },
                    console_shared::gemini_bridge::Outcome::Uncertain => MediaWakeDelivery {
                        task_id: req.task_id.clone(),
                        target: req.target_member.clone(),
                        outcome: "failed".into(),
                        code: Some("gemini-bridge-uncertain".into()),
                        detail: Some(json!({"via": "gemini-bridge", "status": "uncertain"})),
                    },
                    other => MediaWakeDelivery {
                        task_id: req.task_id.clone(),
                        target: req.target_member.clone(),
                        outcome: "failed".into(),
                        code: Some("gemini-bridge-unavailable".into()),
                        detail: Some(json!({"via": "gemini-bridge", "status": other})),
                    },
                };
            }
            return MediaWakeDelivery {
                task_id: req.task_id.clone(),
                target: req.target_member.clone(),
                outcome: "failed".into(),
                code: Some("gemini-bridge-offline".into()),
                detail: Some(json!({"via": "gemini-bridge", "reason": "bridge runtime descriptor missing"})),
            };
        }
    }
    let binding = media_binding_for(&req.target_member, control_root);
    let Some(b) = binding else {
        return MediaWakeDelivery { task_id: req.task_id.clone(), target: req.target_member.clone(), outcome: "queued".into(), code: Some("media-binding-missing".into()), detail: Some(json!({"missing_reason": format!("成员 {} 没有 media 用途绑定（purpose=media），唤醒排队不投递；不回退办公室", req.target_member)})) };
    };
    let msg_id = format!("media-wake-{}", req.task_id);
    let d = WakeDelivery {
        store: &ControlStore::new(control_root),
        target_id: &req.target_member,
        purpose: MEDIA_PURPOSE,
        session_id: Some(b.session_id.as_str()),
        host: b.host.as_str(),
        text: &text,
        codex_text: None,
        msg_id: &msg_id,
        seq: None,
        event_id: &event_id,
        push_timeout_ms: MEDIA_WAKE_TIMEOUT_MS,
        internal_token,
    };
    match deliver_wake(client, d).await {
        DeliveryOutcome::Woke { delivered, .. } => MediaWakeDelivery { task_id: req.task_id.clone(), target: req.target_member.clone(), outcome: "delivered".into(), code: None, detail: Some(delivered) },
        DeliveryOutcome::Silent { silent } => {
            // 按回执如实记失败；不把"已唤醒"写进任务状态
            let reason = silent.get("reason").and_then(|v| v.as_str()).unwrap_or("silent").chars().take(300).collect::<String>();
            MediaWakeDelivery { task_id: req.task_id.clone(), target: req.target_member.clone(), outcome: "failed".into(), code: Some("wake-silent".into()), detail: Some(json!({"silent": silent, "reason": reason})) }
        }
    }
}
