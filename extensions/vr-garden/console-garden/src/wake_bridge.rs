//! `purpose="garden"` 唤醒直塞。
//!
//! # 它替换掉了什么
//!
//! 改造前（`_fixa/pc-console`）宿主是**主动来拉**的：
//! `GET /v1/hosts/events?after=N` 长轮询 → 控制台挂起 → 有事件就回包 →
//! 宿主 `POST /v1/hosts/ack` 推进游标。那套机制在 `http/hosts.rs` 里，
//! 有 `HostStream` / `replay_events` / `replay_cursor` 一整串，
//! 还有 `tests/host_replay.rs` 专门测。
//!
//! UC 4.0 把这条方向翻过来了：绑定归控制面（`bindings.json` 的
//! `agent_id + purpose`），投递用 `console-shared` 的通用投递器。
//! ⇒ 这个文件就是「花园侧怎么调那个投递器」。
//!
//! # 为什么必须共用 `deliver_wake` 而不是自己写一遍 POST
//!
//! 凭条（`x-console-internal`）、两条投递路（Codex 直写队列库 / HTTP 插件推送）、
//! 旧路径兼容（`/dsh-office/wake`）、超时与回执形状——这些细节抄一份就会漂。
//! 2026-12-07 的真故障就是漏了凭条：收端 401，消息入账成功但回执永远为空，
//! 而发送侧看不出错。共用一份实现是唯一可靠的做法。
//!
//! # 三个必须照做的约束
//!
//! 1. **`text` 与 `codex_text` 传同一份简报正文**。
//!    `text` 走 HTTP 插件推送，`codex_text` 走 Codex 直写队列库。
//!    两条路的话术本来不一样（办公室那条带 `threadId=`），但花园是**直塞**，
//!    两边都必须是原样简报。只给 `text` 不给 `codex_text` ⇒ Codex 会收到
//!    `deliver_wake` 内部的**办公室默认话术**（`build_codex_nudge_text`），
//!    那是「请调 office_call 读消息」——在花园里指向一个空账本。
//! 2. **`host` 来自 `find_binding(agent_id, "garden")` 的 `host` 字段**。
//!    没有绑定、或绑定的 `host` 为空 ⇒ 如实回 `silent`，**不假装成功**。
//! 3. **不回退到 office 绑定**。`deliver_wake` 内部已按 purpose 查绑定；
//!    这里再自己兜一层 office 会让「花园没绑好」被静默成全投到开发会话。

use console_shared::store::ControlStore;
use console_shared::wake::{deliver_wake, DeliveryOutcome, WakeDelivery};
use serde_json::{json, Value};

/// 投递一次花园唤醒的结果。
///
/// 刻意区分 `Woke` / `Silent` 两种，并把**为什么没送成**带出来。
/// 上层把这个结构写进上帝视角事件流，于是「AI 没反应」这件事在事后有据可查——
/// 而不是只能猜「是不是模型没醒」。
#[derive(Debug, Clone)]
pub enum WakeReport {
    /// 真的推到宿主的会话里了。
    Woke {
        via: &'static str,
        session_id: Option<String>,
    },
    /// 没推成。`reason` 是可诊断的人话。
    Silent { reason: String },
}

impl WakeReport {
    pub fn is_woke(&self) -> bool {
        matches!(self, WakeReport::Woke { .. })
    }

    /// 回执形状（写进 `/v1/debug/events` 与 `/v1/status` 的 `lastWakes`）。
    pub fn to_json(&self, target: &str) -> Value {
        match self {
            WakeReport::Woke { via, session_id } => json!({
                "target": target,
                "woke": true,
                "via": via,
                "sessionId": session_id,
                "purpose": GARDEN_PURPOSE,
            }),
            WakeReport::Silent { reason } => json!({
                "target": target,
                "woke": false,
                "reason": reason,
                "purpose": GARDEN_PURPOSE,
            }),
        }
    }
}

/// 花园用途常量。跟 `console_shared::wake::GARDEN_PURPOSE` 保持一致，
/// 这里 re-export 一份是为了调用方不必同时 use 两个 crate。
pub const GARDEN_PURPOSE: &str = console_shared::wake::GARDEN_PURPOSE;

/// 一次唤醒投递的全部入参。
pub struct GardenWake<'a> {
    /// `bindings.json` 的读取入口（`CONSOLE_DATA_ROOT/control`）。
    pub store: &'a ControlStore,
    /// 内部凭条。
    pub internal_token: &'a str,
    /// 目标 agent（`fish` / `codex` / `antigravity`）。
    pub target_id: &'a str,
    /// 3～4 行人话简报正文。**同一个字符串同时进 `text` 和 `codex_text`**。
    pub brief: &'a str,
    /// 这条事件的稳定 ID（进 `eventId` 字段，便于对账，但不进简报正文）。
    pub event_id: &'a str,
    /// 消息 ID（同上）。
    pub msg_id: &'a str,
    /// 序号（同上）。
    pub seq: Option<u64>,
    /// 推送超时（毫秒）。
    pub push_timeout_ms: u64,
}

impl GardenWake<'_> {
    /// 目标会话：`find_binding(target, "garden")`。
    ///
    /// `None` ⇒ 这个 agent 没绑花园会话。
    fn garden_binding(&self) -> Option<console_shared::store::BindingRecord> {
        self.store.find_binding(self.target_id, GARDEN_PURPOSE)
    }
}

/// 把一份简报推到某个 agent 的花园会话。
///
/// 返回 [`WakeReport`]——**不 panic、不返回 Err**：一次唤醒失败不该让
/// 整条事件处理链断掉。它要能就地降级成「这一句没人听见」，
/// 并且这个事实要能出现在上帝视角里。
pub async fn deliver_garden_brief(client: &reqwest::Client, w: GardenWake<'_>) -> WakeReport {
    // ① 先确认真有 garden 绑定。没有就当场如实回 silent，不去惊动投递器。
    //
    //    为什么不在这一步兜回 office：兜回去等于「花园没绑好，就投到开发会话里」，
    //    那是把配置错误伪装成成功。宁可 silent。
    let Some(binding) = w.garden_binding() else {
        return WakeReport::Silent {
            reason: format!(
                "{} 没有 purpose=\"garden\" 的会话绑定（不回落 office，如实记 silent）",
                w.target_id
            ),
        };
    };

    // ② 凭条为空就别推了。收端是**照真实规则拒**的（缺头 401），
    //    推过去只会让日志里多一条 401，看不出根因。
    if w.internal_token.trim().is_empty() {
        return WakeReport::Silent {
            reason: "没有内部凭条（CONSOLE_DATA_ROOT/control/internal.token 读不到），推不到插件"
                .to_string(),
        };
    }

    // ③ 绑定里没门牌号（host 为空）：投递器会走 Codex 直写那条路，
    //    或者如实回 silent。这里交给它判，但**把绑定里的 session 带上**，
    //    免得它退化成「用调用方给的 session」（花园这边没有别的会话可给）。
    let outcome = deliver_wake(
        client,
        WakeDelivery {
            store: w.store,
            target_id: w.target_id,
            purpose: GARDEN_PURPOSE,
            session_id: Some(&binding.session_id),
            host: &binding.host,
            text: w.brief,
            // ⚠️ 关键：与 `text` 同一份正文。理由见文件头 §3 第 1 条。
            codex_text: Some(w.brief.to_string()),
            msg_id: w.msg_id,
            seq: w.seq,
            event_id: w.event_id,
            push_timeout_ms: w.push_timeout_ms,
            internal_token: w.internal_token,
        },
    )
    .await;

    match outcome {
        DeliveryOutcome::Woke {
            via,
            delivered,
            fell_back_from,
        } => {
            // 直写那步失败过、靠 HTTP 退回才成功时，必须留痕。
            // 不然「为什么这次慢了 3 秒」事后无从查。
            if let Some((code, err)) = fell_back_from {
                tracing::warn!(
                    "花园唤醒 {} 直写队列失败（{code}: {err}），已退回 HTTP 推送",
                    w.target_id
                );
            }
            let session_id = delivered
                .get("sessionId")
                .and_then(|v| v.as_str())
                .map(String::from);
            WakeReport::Woke {
                via: via.as_str(),
                session_id,
            }
        }
        DeliveryOutcome::Silent { silent } => {
            let reason = silent
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("投递器没给原因")
                .to_string();
            WakeReport::Silent { reason }
        }
    }
}

#[cfg(test)]
mod tests {
    //! ⚠️ 这里的单测**只覆盖不需要网络的判定**（没绑定 / 没凭条）。
    //!
    //! 「真的推到了吗」这类判据必须有一个真在监听的假插件来验，
    //! 放在 `tests/wake_purpose.rs` 集成测试里（照真实收端规则验凭条）。
    //! 在这里塞个本地 server 会让单元测试变成集成测试，还会跟端口打架。

    use super::*;
    use console_shared::store::FieldPatch;

    fn store_with_dir(tmp: &std::path::Path) -> ControlStore {
        ControlStore::new(tmp)
    }

    #[tokio::test]
    async fn missing_garden_binding_reports_silent_instead_of_pretending() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = store_with_dir(tmp.path());
        let client = reqwest::Client::new();
        let report = deliver_garden_brief(
            &client,
            GardenWake {
                store: &store,
                internal_token: "tok",
                target_id: "fish",
                brief: "【VR花园·fish】有人说话",
                event_id: "e1",
                msg_id: "m1",
                seq: Some(1),
                push_timeout_ms: 1000,
            },
        )
        .await;
        match report {
            WakeReport::Silent { reason } => {
                assert!(
                    reason.contains("garden"),
                    "原因要说清是缺 garden 绑定：{reason}"
                );
            }
            other => panic!("没有绑定时必须如实 silent，实际 {other:?}"),
        }
    }

    /// 有 office 绑定但**没有** garden 绑定时，绝不能投到 office。
    #[tokio::test]
    async fn office_binding_is_never_used_as_a_fallback() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = store_with_dir(tmp.path());
        store
            .set_binding(
                "fish",
                "office",
                "sess-office",
                FieldPatch::Set("127.0.0.1:1".into()),
                FieldPatch::Keep,
                None,
            )
            .unwrap()
            .unwrap();
        let client = reqwest::Client::new();
        let report = deliver_garden_brief(
            &client,
            GardenWake {
                store: &store,
                internal_token: "tok",
                target_id: "fish",
                brief: "简报",
                event_id: "e1",
                msg_id: "m1",
                seq: None,
                push_timeout_ms: 200,
            },
        )
        .await;
        assert!(!report.is_woke(), "只有 office 绑定时不该算唤醒成功");
        // 回执里不该泄漏 office 的会话
        let got = report.to_json("fish");
        assert_eq!(got["purpose"], "garden");
        assert!(got.get("sessionId").is_none(), "不该带任何会话 ID：{got}");
    }

    /// 空凭条要在**推之前**就拦下，并且原因可诊断。
    #[tokio::test]
    async fn empty_internal_token_is_reported_before_pushing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = store_with_dir(tmp.path());
        store
            .set_binding(
                "fish",
                "garden",
                "sess-garden",
                FieldPatch::Set("127.0.0.1:1".into()),
                FieldPatch::Keep,
                None,
            )
            .unwrap()
            .unwrap();
        let client = reqwest::Client::new();
        let report = deliver_garden_brief(
            &client,
            GardenWake {
                store: &store,
                internal_token: "   ",
                target_id: "fish",
                brief: "简报",
                event_id: "e1",
                msg_id: "m1",
                seq: None,
                push_timeout_ms: 200,
            },
        )
        .await;
        match report {
            WakeReport::Silent { reason } => {
                assert!(reason.contains("凭条"), "原因要指向凭条：{reason}");
            }
            other => panic!("空凭条必须 silent，实际 {other:?}"),
        }
    }
}
