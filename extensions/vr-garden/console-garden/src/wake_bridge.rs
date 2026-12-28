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

/// 2026-12-17 联调优化：宿主忙闲/插话能力判定（Codex #1498）。
///
/// 花园入口在真正写宿主队列前先问一句 `GET <host>/console/status`：
/// - 宿主上报 `gardenSteerSupported: true`（DSH `sessionController.prompt(mode:"steer")`、
///   Codex 经 app-server 转发器的原生 `turn/steer`…）且 **`activeTurn: false`（空闲）**
///   ⇒ `Free`：空闲照常走空闲唤醒（DSH steer 空闲即开新轮 / Codex 空闲队列启动）；
/// - `gardenSteerSupported: true` 且 **`activeTurn: true`（忙）** ⇒ `SteerCapable`：忙时走 steer 插当前轮；
/// - `gardenSteerSupported: true` 但 `activeTurn` 未知（null/缺字段）⇒ `Unknown`（不能断定空闲）；
/// - 宿主上报 `gardenSteerSupported: false` 且 `activeTurn: true`（忙）⇒ `SameTurnHook`（仅显式声明
///   `gardenSameTurnHook: true` 时）或 `BusyNoSteer`：不写队列，明确回未投递；
/// - 宿主没上报这些字段 / 问不到状态 ⇒ `Unknown`：不写队列，明确回未投递（禁止事后补发）。
///
/// ⚠️ 2026-12-18（#1535）改了这里的分派：原来 `(Some(true), _) => SteerCapable` 把
///   「支持插话」不管忙闲一律算忙（`busy_now=true`）。Codex 走转发器后空闲时也会报
///   `gardenSteerSupported:true` + `activeTurn:false`，这时它回的是空闲通道
///   `idle-queue-start`，旧分派会把这次合法投递误判成「忙转闲竞态」拦掉。
///   现在：支持插话 + 空闲 → `Free`；支持插话 + 忙 → `SteerCapable`；支持插话 + 状态不明 → `Unknown`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BusyGate {
    Free,
    /// 宿主原生 steer（DSH `sessionController.prompt(mode:"steer")` / Codex 转发器 `turn/steer`），
    /// **当前确实有一轮在跑**：忙时插当前轮。
    SteerCapable,
    /// 2026-12-17 花园忙时插话（Codex #1518）：宿主支持「同轮 Hook 注入」（antigravity：PostInvocation
    /// `injectSteps`+`force_continue`）。忙时只允许该轮 PostInvocation 领取并在当前轮注入，不跨轮不排队。
    SameTurnHook,
    BusyNoSteer { reason: String },
    Unknown { reason: String },
}

/// 问宿主忙闲与插话能力（只读 GET，不写任何状态）。
pub async fn garden_busy_gate(
    client: &reqwest::Client,
    _store: &ControlStore,
    target_id: &str,
    internal_token: &str,
    _session_id: &str,
    host: &str,
) -> BusyGate {
    if host.trim().is_empty() {
        return BusyGate::Unknown {
            reason: format!("{target_id} 的 garden 绑定没有 host 门牌号，无法确认忙闲/插话能力"),
        };
    }
    let base = if host.starts_with("http://") || host.starts_with("https://") {
        host.trim_end_matches('/').to_string()
    } else {
        format!("http://{}", host.trim())
    };
    let url = format!("{base}/console/status");
    let resp = client
        .get(&url)
        .header("x-console-internal", internal_token)
        .timeout(std::time::Duration::from_millis(1500))
        .send()
        .await;
    let Ok(resp) = resp else {
        return BusyGate::Unknown { reason: format!("问 {url} 失败（宿主状态不可达）") };
    };
    if !resp.status().is_success() {
        return BusyGate::Unknown { reason: format!("{url} HTTP {}", resp.status().as_u16()) };
    }
    let v: serde_json::Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => return BusyGate::Unknown { reason: format!("{url} 返回不是 JSON：{e}") },
    };
    let pick = |keys: &[&str]| -> Option<bool> {
        for root in [&v, v.get("state").unwrap_or(&v)] {
            for k in keys {
                if let Some(b) = root.get(*k).and_then(|x| x.as_bool()) {
                    return Some(b);
                }
            }
        }
        None
    };
    let steer = pick(&["gardenSteerSupported", "gardenSteer"]);
    let active = pick(&["activeTurn", "busy"]);
    // 2026-12-17 花园忙时插话（Codex #1518）：同轮 Hook 注入能力（antigravity PostInvocation）。
    // 只有宿主显式上报 true 才认；缺省 false/缺字段都不放行。
    let same_turn_hook = pick(&["gardenSameTurnHook", "gardenSameTurnInjection"]).unwrap_or(false);
    match (steer, active) {
        // 2026-12-18（#1535）：支持插话 ≠ 正在忙。空闲时宿主走空闲通道（DSH steer 空闲即开新轮 /
        // Codex 空闲队列 idle-queue-start），必须归 Free；只有 activeTurn:true 才是忙时同轮插话。
        (Some(true), Some(false)) => BusyGate::Free,
        (Some(true), Some(true)) => BusyGate::SteerCapable,
        (Some(true), None) => BusyGate::Unknown {
            reason: format!("{target_id} 支持插话但忙闲状态不明（activeTurn 未上报）"),
        },
        (Some(false), Some(false)) => BusyGate::Free,
        (Some(false), Some(true)) if same_turn_hook => BusyGate::SameTurnHook,
        (Some(false), Some(true)) => BusyGate::BusyNoSteer {
            reason: format!("{target_id} 宿主正在一轮对话中且不支持插话（gardenSteerSupported=false）"),
        },
        _ => BusyGate::Unknown { reason: format!("{target_id} 宿主状态未上报 gardenSteerSupported/activeTurn") },
    }
}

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
        /// 2026-12-17（codex #1523）：投递是否已被宿主确认进入会话（steer / same-turn-hook / nudge-new-turn 已确认）。
        /// `false` = 仅写入（如 Codex DirectQueue 直写 queued_items / idle-queue-start）：**不能证明宿主已启动这一轮**，
        /// 外界不得把它当「已插话成功」或据此重投。旧调用方构造时默认按其语境取 true（已有测试）。
        delivery_confirmed: bool,
    },
    /// 没推成。`reason` 是可诊断的人话。
    Silent { reason: String },
}

impl WakeReport {
    pub fn is_woke(&self) -> bool {
        matches!(self, WakeReport::Woke { .. })
    }

    /// 是否被宿主确认进入会话（仅写入未确认的返回 false）。
    pub fn is_confirmed(&self) -> bool {
        matches!(self, WakeReport::Woke { delivery_confirmed: true, .. })
    }

    /// 回执形状（写进 `/v1/debug/events` 与 `/v1/status` 的 `lastWakes`）。
    pub fn to_json(&self, target: &str) -> Value {
        match self {
            WakeReport::Woke { via, session_id, delivery_confirmed } => json!({
                "target": target,
                "woke": true,
                "confirmed": delivery_confirmed,
                "via": via,
                "sessionId": session_id,
                "purpose": GARDEN_PURPOSE,
            }),
            WakeReport::Silent { reason } => json!({
                "target": target,
                "woke": false,
                "confirmed": false,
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
    /// 2026-12-17 联调优化（Codex #1498）：宿主是否允许把唤醒送到「忙会话」。
    /// - `false`（默认，旧调用方友好）：不做忙态分流，保持原行为；
    /// - `true`：先问宿主忙闲（`garden_can_steer`）。宿主明确支持插话（DSH steer）才投；
    ///   不支持或状态不明 → 直接 `Silent{reason:"busy-no-steer:"...}`（**不写队列、禁止事后补发**）。
    ///   空闲时照常投递（DSH steer 空闲也立即启动新轮；Codex/antigravity 空闲走原通道）。
    pub require_steer_when_busy: bool,
}

impl GardenWake<'_> {
    /// 目标会话：`find_binding(target, "garden")`。
    ///
    /// `None` ⇒ 这个 agent 没绑花园会话。
    fn garden_binding(&self) -> Option<console_shared::store::BindingRecord> {
        self.store.find_binding(self.target_id, GARDEN_PURPOSE)
    }
}

/// 严格空闲门禁（`seq=2168` 第 3 项，供随机唤醒等禁 steer / 禁排队场景）：
/// 只放行 [`BusyGate::Free`]；`SteerCapable`、`SameTurnHook`、`BusyNoSteer`、`Unknown` 一律跳过。
pub fn idle_gate_allows_delivery(gate: &BusyGate) -> Result<(), String> {
    match gate {
        BusyGate::Free => Ok(()),
        BusyGate::SteerCapable => Err("host_busy_steer_capable（严格空闲模式禁止 steer）".to_string()),
        BusyGate::SameTurnHook => Err("host_busy_same_turn_hook（严格空闲模式禁止同轮注入）".to_string()),
        BusyGate::BusyNoSteer { reason } => Err(format!("busy-no-steer：{reason}")),
        BusyGate::Unknown { reason } => Err(format!("busy-state-unknown：{reason}")),
    }
}

/// 严格空闲模式下允许的回执 `deliveryMode`：仅接受空闲通道，绝不接受 `steer` / `same-turn-hook` / `queue`。
pub fn idle_mode_is_allowed(delivery_mode: &str) -> bool {
    matches!(delivery_mode, "nudge-new-turn" | "idle-queue-start")
}

/// 把一份简报推到某个 agent 的花园会话（严格空闲模式：`seq=2168` 第 3 项）。
///
/// 与 [`deliver_garden_brief`] 的差别：
/// - 写队列前只放行 `BusyGate::Free`，遇到 `SteerCapable` / `SameTurnHook` / `BusyNoSteer` / `Unknown`
///   直接返回 `WakeReport::Silent`，绝不走 `steer` 或排队补发；
/// - 即使预检到投递之间状态切换，若宿主回执不是空闲通道（`nudge-new-turn` / `idle-queue-start`），
///   同样按未投递处理并返回 `WakeReport::Silent`。
pub async fn deliver_garden_brief_idle_only(
    client: &reqwest::Client,
    w: GardenWake<'_>,
) -> WakeReport {
    deliver_garden_brief_inner(client, w, true).await
}

/// 把一份简报推到某个 agent 的花园会话。
///
/// 返回 [`WakeReport`]——**不 panic、不返回 Err**：一次唤醒失败不该让
/// 整条事件处理链断掉。它要能就地降级成「这一句没人听见」，
/// 并且这个事实要能出现在上帝视角里。
pub async fn deliver_garden_brief(client: &reqwest::Client, w: GardenWake<'_>) -> WakeReport {
    deliver_garden_brief_inner(client, w, false).await
}

async fn deliver_garden_brief_inner(
    client: &reqwest::Client,
    w: GardenWake<'_>,
    idle_only: bool,
) -> WakeReport {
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

    // ①.5 2026-12-17 联调优化：忙时插话分流（Codex #1498 要求）。
    //  花园入口在写队列前按能力分流：宿主忙且不支持插话/状态不明 → 明确回未投递（不写队列、保留历史、禁止事后补发）。
    //  仅当 require_steer_when_busy=true 时启用；旧调用方默认 false 走原行为。
    //  codex #1521②：保留忙闲判定结果，忙时不得接受 nudge-new-turn（空闲 nudge 只用于空闲时一次启动）。
    //  ⚠️ 2026-12-18（#1535）：`busy_now` 现在只在宿主**确实忙**（SteerCapable/SameTurnHook）时为 true；
    //     支持插话但空闲（Free）不再算忙 —— 否则 Codex 空闲队列回执 idle-queue-start 会被误判成忙转闲竞态。
    let mut busy_now = false;
    if idle_only {
        let gate = crate::wake_bridge::garden_busy_gate(
            client,
            w.store,
            w.target_id,
            w.internal_token,
            &binding.session_id,
            &binding.host,
        )
        .await;
        if let Err(reason) = idle_gate_allows_delivery(&gate) {
            return WakeReport::Silent {
                reason: format!("idle-only-skip：{reason}"),
            };
        }
    } else if w.require_steer_when_busy {
        match crate::wake_bridge::garden_busy_gate(client, w.store, w.target_id, w.internal_token,
                     &binding.session_id, &binding.host).await {
            BusyGate::Free => {}
            // 2026-12-17（codex #1523）：忙时只接受同轮插话（steer / same-turn-hook）；收到空闲路径回执不算成功。
            BusyGate::SteerCapable => { busy_now = true; }
            BusyGate::SameTurnHook => { busy_now = true; }
            BusyGate::BusyNoSteer { reason } => {
                return WakeReport::Silent { reason: format!("busy-no-steer：{reason}") };
            }
            BusyGate::Unknown { reason } => {
                return WakeReport::Silent { reason: format!("busy-state-unknown：{reason}") };
            }
        }
    }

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
            // 2026-12-17 花园忙时插话（Codex #1518）：回执不能仅凭请求参数判成功——要求宿主回执里
            // 明确给出「非同队列」的投递模式：steer（DSH 原生插话）/ same-turn-hook（antigravity 同轮 Hook）/
            // nudge-new-turn（空闲 nudge 起新轮）。若宿主只是排队（queue / 缺字段），花园按未投递如实回 Silent。
            let delivery_mode = delivered
                .get("deliveryMode")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if idle_only && !idle_mode_is_allowed(delivery_mode) {
                return WakeReport::Silent {
                    reason: format!(
                        "idle-only-mode-rejected：宿主回执 deliveryMode={:?}（严格空闲模式仅接受 nudge-new-turn / idle-queue-start，拒绝 steer / 注入 / 排队）",
                        delivery_mode
                    ),
                };
            }
            let acceptable = matches!(delivery_mode, "steer" | "same-turn-hook" | "nudge-new-turn" | "idle-queue-start");
            if w.require_steer_when_busy && !acceptable {
                return WakeReport::Silent {
                    reason: format!(
                        "delivery-mode-not-same-turn：宿主回执 deliveryMode={:?}（只接受 steer / same-turn-hook / nudge-new-turn / idle-queue-start，拒绝排队）",
                        delivery_mode
                    ),
                };
            }
            // codex #1521②：保留忙闲判定——忙时只接受 steer / same-turn-hook；收到空闲路径回执
            // （nudge-new-turn 或 idle-queue-start）说明是忙转闲竞态，不能当插话成功，按未投递处理、不补发。
            if w.require_steer_when_busy && busy_now && !matches!(delivery_mode, "steer" | "same-turn-hook") {
                return WakeReport::Silent {
                    reason: format!(
                        "delivery-mode-busy-mismatch：忙时回执却是空闲路径 deliveryMode={:?}（忙转闲竞态），按未投递处理，不补发",
                        delivery_mode
                    ),
                };
            }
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
            // codex #1523：idle-queue-start 是「空闲时一次启动」通道，不能证明宿主已启动这一轮 ⇒ 标未确认；
            // steer / same-turn-hook / nudge-new-turn 是宿主确认进会话的回执（或同轮注入）⇒ 已确认。
            // （Codex 经转发器空闲投递成功时回 idle-queue-start + delivered:true：算 Woke，confirmed 仍为 false，
            //   因为「已写进空闲会话的队列」不等于「已开始新一轮」。）
            let delivery_confirmed = matches!(delivery_mode, "steer" | "same-turn-hook" | "nudge-new-turn");
            WakeReport::Woke {
                via: via.as_str(),
                session_id,
                delivery_confirmed,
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
                require_steer_when_busy: false,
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
                require_steer_when_busy: false,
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
                require_steer_when_busy: false,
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

    #[test]
    fn idle_only_gate_rejects_busy_steer_and_same_turn_hook() {
        assert!(idle_gate_allows_delivery(&BusyGate::Free).is_ok());
        assert!(idle_gate_allows_delivery(&BusyGate::SteerCapable).is_err());
        assert!(idle_gate_allows_delivery(&BusyGate::SameTurnHook).is_err());
        assert!(idle_gate_allows_delivery(&BusyGate::BusyNoSteer {
            reason: "busy".into(),
        })
        .is_err());
        assert!(idle_gate_allows_delivery(&BusyGate::Unknown {
            reason: "unreachable".into(),
        })
        .is_err());

        assert!(idle_mode_is_allowed("nudge-new-turn"));
        assert!(idle_mode_is_allowed("idle-queue-start"));
        assert!(!idle_mode_is_allowed("steer"));
        assert!(!idle_mode_is_allowed("same-turn-hook"));
        assert!(!idle_mode_is_allowed("queue"));
        assert!(!idle_mode_is_allowed(""));
    }
}
