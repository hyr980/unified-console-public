//! Split wake channel (2026-12-06 refactor):
//!   1. `plan_wake` — PURE target decision (confirm-only, empty targets, @all expansion,
//!      echo protection, per-target dedup). Performs ZERO network/disk/state mutation.
//!   2. `deliver_to_target` — Delivery & confirmation. 2026-12-13 起**底层投递已下沉**
//!      到 `console_shared::wake`（花园 `purpose="garden"` 要共用同一条链路），
//!      这里只保留办公室自己的两件事：挑宿主门牌号（`pick_host`，依赖办公室成员卡）
//!      和办公室话术（`build_wake_text`）。
//!
//! Shared by BOTH office `@` messages and Bilibili IM notifications (office never parses or
//! rewrites Bilibili `note`/`imUnread` fields).

use crate::data::OfficeDataLayer;
use crate::dot_wake::DotWakeQueue;
use chrono::DateTime;
use console_shared::store::ControlStore;
use console_shared::wake::{
    self as shared_wake, DeliveryOutcome, DeliveryVia, WakeDelivery,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

// ⚠️⚠️ 2026-12-06 修（复审发现，阻断 B7）：投递路径原来写的是 `"/office/wake"`。
//
//    真实插件（`host/plugin/lib/index.js`）只认两个路径：
//      · `/dsh-office/wake`（旧 Node 办公室写死的那个，正本）
//      · `/console/wake`（更早的名字，保留兼容）
//    而 `/office/wake` **一个都不匹配** ⇒ 真实环境里每次唤醒都落到插件端点的 404，
//    整个办公室投递在真链路上一次也唤不醒。
//
//    为什么自带测试没抓到：那 20 项测试用的是假插件端点，什么路径都收，
//    于是"POST 成功"这条断言永远为真 —— 判据不成立。
//
//    ⚠️ 2026-12-13：常量已随投递器搬到 `console_shared::wake`，这里保留再导出，
//       免得外部（测试／诊断脚本）引用路径断掉。
pub use console_shared::wake::{LEGACY_PLUGIN_WAKE_PATH, PLUGIN_WAKE_PATH};
/// 与共享投递器同一个常量，再导出让外部引用不断。
pub use console_shared::wake::DEFAULT_PUSH_TIMEOUT_MS;

const OFFICE_PURPOSE: &str = shared_wake::OFFICE_PURPOSE;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveredRecord {
    pub seq: u64,
    pub targets: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WakeVerdict {
    pub target_id: String,
    pub wake: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WakeGate {
    ConfirmOnly,
    NoTargets,
    AllSkipped,
    Proceed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WakePlan {
    pub targets: Vec<String>,
    pub verdicts: Vec<WakeVerdict>,
    pub gate: WakeGate,
    pub key: Option<String>,
}

/// Confirm-only messages: written to ledger, NEVER wake recipients.
///   - `task.ack`
///   - `task.status` with `data.state == "done"`
pub fn is_confirm_only(msg: &Value) -> bool {
    let t = msg.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if t == "task.ack" {
        return true;
    }
    if t == "task.status"
        && msg
            .get("data")
            .and_then(|d| d.get("state"))
            .and_then(|v| v.as_str())
            == Some("done")
    {
        return true;
    }
    false
}

/// Expand `msg.to` (`@all` -> all known member IDs excluding `boss`/`system`).
pub fn targets_of(msg: &Value, all_members: &[String]) -> Vec<String> {
    let Some(to) = msg.get("to").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for item in to {
        let Some(t) = item.as_str() else {
            continue;
        };
        if t == "@all" {
            for m in all_members {
                if m != "boss" && m != "system" && seen.insert(m.clone()) {
                    out.push(m.clone());
                }
            }
        } else if seen.insert(t.to_string()) {
            out.push(t.to_string());
        }
    }
    out
}

/// Pure wake target decision layer (`planWake` in backend/office/bridge.js).
pub fn plan_wake(
    msg: &Value,
    all_members: &[String],
    delivered_recent: &BTreeMap<String, DeliveredRecord>,
) -> WakePlan {
    let targets = targets_of(msg, all_members);
    let mut verdicts = Vec::new();

    if is_confirm_only(msg) {
        for target_id in &targets {
            verdicts.push(WakeVerdict {
                target_id: target_id.clone(),
                wake: false,
                reason: Some("确认类不叫醒（收条／验收通过）—— 只进账本".to_string()),
            });
        }
        return WakePlan {
            targets,
            verdicts,
            gate: WakeGate::ConfirmOnly,
            key: None,
        };
    }

    if targets.is_empty() {
        return WakePlan {
            targets,
            verdicts,
            gate: WakeGate::NoTargets,
            key: None,
        };
    }

    let source = msg.get("source").and_then(|v| v.as_str()).unwrap_or("");
    let id = msg.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let key = format!("{source}:{id}");
    let already_woke: BTreeSet<&str> = delivered_recent
        .get(&key)
        .map(|r| r.targets.iter().map(String::as_str).collect())
        .unwrap_or_default();
    let all_woke = already_woke.contains("*");

    for target_id in &targets {
        if target_id == source {
            verdicts.push(WakeVerdict {
                target_id: target_id.clone(),
                wake: false,
                reason: Some("回声保护（自己发的不叫自己）".to_string()),
            });
            continue;
        }
        if all_woke || already_woke.contains(target_id.as_str()) {
            verdicts.push(WakeVerdict {
                target_id: target_id.clone(),
                wake: false,
                reason: Some("这个目标已经叫醒过（按目标防重）".to_string()),
            });
            continue;
        }
        verdicts.push(WakeVerdict {
            target_id: target_id.clone(),
            wake: true,
            reason: None,
        });
    }

    let gate = if verdicts.iter().any(|v| v.wake) {
        WakeGate::Proceed
    } else {
        WakeGate::AllSkipped
    };

    WakePlan {
        targets,
        verdicts,
        gate,
        key: Some(key),
    }
}

/// Pick outbound wake host by comparing timestamps across:
///   1. Control-plane office binding (`boundAt` / `firstBoundAt`)
///   2. Office member card (`hostAt`)
///   3. Control-plane agent `hosts` (`lastSeenAt`)
///
/// ⚠️ 留在办公室这一份：第 2 条读的是**办公室成员卡**，花园没有那张卡。
///    投递器只收算好的门牌号，不在共享层里摸办公室的数据层。
pub fn pick_host(dl: &OfficeDataLayer, member_id: &str) -> (String, i64, &'static str) {
    struct Cand {
        host: String,
        at: i64,
        rank: u8,
        from: &'static str,
    }
    let mut cands: Vec<Cand> = Vec::new();
    let store = ControlStore::new(&dl.control_data_root);

    if let Some(b) = store.find_binding(member_id, OFFICE_PURPOSE) {
        if !b.host.is_empty() {
            let at = parse_ts(&b.bound_at).or_else(|| parse_ts(&b.first_bound_at)).unwrap_or(0);
            cands.push(Cand {
                host: b.host,
                at,
                rank: 0,
                from: "绑定",
            });
        }
    }

    if let Some(card) = dl.load_members().get(member_id) {
        if !card.host.is_empty() {
            let at = parse_ts(&card.host_at).unwrap_or(0);
            cands.push(Cand {
                host: card.host.clone(),
                at,
                rank: 1,
                from: "成员卡",
            });
        }
    }

    if let Some(agent) = store.get_agent(member_id) {
        let mut best: Option<(String, i64)> = None;
        for (h, rec) in &agent.hosts {
            let at = parse_ts(&rec.last_seen_at).unwrap_or(0);
            if best.as_ref().map(|b| at > b.1).unwrap_or(true) {
                best = Some((h.clone(), at));
            }
        }
        if let Some((host, at)) = best {
            if !cands.iter().any(|c| c.host == host) {
                cands.push(Cand {
                    host,
                    at,
                    rank: 2,
                    from: "控制面",
                });
            }
        }
    }

    if cands.is_empty() {
        return (String::new(), 0, "");
    }
    let mut timed: Vec<&Cand> = cands.iter().filter(|c| c.at > 0).collect();
    if !timed.is_empty() {
        timed.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| a.rank.cmp(&b.rank)));
        let top = timed[0];
        return (top.host.clone(), top.at, top.from);
    }
    cands.sort_by_key(|c| c.rank);
    let top = &cands[0];
    (top.host.clone(), top.at, top.from)
}

fn parse_ts(s: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

pub fn build_wake_text(msg: &Value, event_id: &str) -> String {
    let from = msg.get("source").and_then(|v| v.as_str()).unwrap_or("system");
    let seq = msg.get("seq").and_then(|v| v.as_u64()).unwrap_or(0);
    format!(
        "[办公室通知] 收到来自 {from} 的新消息（seq={seq}, eventId={event_id}），请调 office_call read_messages 查看。"
    )
}

/// 办公室侧投递结果 —— 与共享层同一个枚举，供 `bridge.rs` 匹配。
pub type DeliverTargetOutcome = DeliveryOutcome;

/// Delivery & confirmation layer for a single target (`deliverToTarget` in bridge.js).
///
/// ⚠️⚠️ 2026-12-13：底层已下沉到 `console_shared::wake::deliver_wake`，本函数只做三件事：
///    ① Dot 唤醒队列入队（办公室独有）；② 挑门牌号；③ 传办公室话术与 `purpose="office"`。
///
///    `internal_token` 必须带过去（2026-12-07 真故障：漏了这个头，收端 401，
///    消息入账成功但回执永远 `delivered` 为空）。凭条那一行在共享投递器里。
#[allow(clippy::too_many_arguments)]
pub async fn deliver_to_target(
    client: &reqwest::Client,
    dl: &OfficeDataLayer,
    dot_wake: &DotWakeQueue,
    msg: &Value,
    target_id: &str,
    event_id: &str,
    mem_session: Option<&str>,
    push_timeout_ms: u64,
    internal_token: &str,
) -> DeliverTargetOutcome {
    // 2026-12-15: multi-target. Previously only `dot` enqueued; now every deliver_to_target
    // attempt calls `enqueue`, which classifies per configured target (legacy config = dot only).
    let _ = dot_wake.enqueue(msg);

    let store = ControlStore::new(&dl.control_data_root);
    let (host, _, _) = pick_host(dl, target_id);

    let outcome = shared_wake::deliver_wake(
        client,
        WakeDelivery {
            store: &store,
            target_id,
            purpose: OFFICE_PURPOSE,
            session_id: mem_session,
            host: &host,
            text: &build_wake_text(msg, event_id),
            codex_text: None,
            msg_id: msg.get("id").and_then(|v| v.as_str()).unwrap_or(""),
            seq: msg.get("seq").and_then(|v| v.as_u64()),
            event_id,
            push_timeout_ms,
            internal_token,
        },
    )
    .await;

    // 直写队列／HTTP 两条路的落地都记一行，与改造前同一个事件名，方便对照旧日志。
    match &outcome {
        DeliveryOutcome::Woke {
            via: DeliveryVia::DirectQueue,
            delivered,
            ..
        } => {
            let _ = dl.log_event(json!({
                "type": "state",
                "who": target_id,
                "why": format!("直写队列库（绕开守护）：order={}", delivered.get("queueOrder").and_then(|v| v.as_i64()).unwrap_or(-1)),
                "extra": { "event": "push-direct-queue", "queueDb": store.get_agent(target_id).map(|a| a.wake_queue_db).unwrap_or_default(), "queueId": delivered.get("queueId").cloned().unwrap_or(Value::Null) }
            }));
        }
        // ⚠️ 2026-12-13 加（猫猫审查建议）：直写失败、但 HTTP 退回**成功**时也要留痕。
        //    原来只有 `Silent` 分支能看出"直写坏了"；一旦退回到位就什么都不记，
        //    事后查"为什么这次慢了几秒"无从下手（直写 3.6s vs 走 cli/HTTP 更久）。
        //    只加日志，不动任何结构。
        DeliveryOutcome::Woke {
            via: DeliveryVia::PluginHttp,
            fell_back_from: Some((code, err)),
            ..
        } => {
            let _ = dl.log_event(json!({
                "type": "state",
                "who": target_id,
                "why": format!("直写队列库失败（{code}），已退回 HTTP 推送并成功：{}", err.chars().take(300).collect::<String>()),
                "extra": { "event": "push-direct-queue-failed-http-ok", "code": code }
            }));
        }
        DeliveryOutcome::Silent { silent } => {
            if silent.get("codexDirectCode").is_some() {
                let _ = dl.log_event(json!({
                    "type": "state",
                    "who": target_id,
                    "why": format!(
                        "直写队列库失败（{}），退回 HTTP 推送：{}",
                        silent.get("codexDirectCode").and_then(|v| v.as_str()).unwrap_or("?"),
                        silent.get("codexDirectError").and_then(|v| v.as_str()).unwrap_or("")
                    ),
                    "extra": { "event": "push-direct-queue-failed", "code": silent.get("codexDirectCode").cloned().unwrap_or(Value::Null) }
                }));
            }
        }
        _ => {}
    }

    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_wake_enforces_all_gates_and_per_target_dedup() {
        let members = vec!["fish".to_string(), "codex".to_string(), "antigravity".to_string()];
        let empty = BTreeMap::new();

        let ack = json!({ "id": "m1", "source": "fish", "type": "task.ack", "to": ["codex"], "data": {} });
        let p = plan_wake(&ack, &members, &empty);
        assert_eq!(p.gate, WakeGate::ConfirmOnly);
        assert!(p.verdicts.iter().all(|v| !v.wake));

        let done = json!({ "id": "m2", "source": "boss", "type": "task.status", "to": ["fish"], "data": { "state": "done" } });
        assert_eq!(plan_wake(&done, &members, &empty).gate, WakeGate::ConfirmOnly);
        let blocked = json!({ "id": "m3", "source": "fish", "type": "task.status", "to": ["codex"], "data": { "state": "blocked" } });
        assert_eq!(plan_wake(&blocked, &members, &empty).gate, WakeGate::Proceed);

        let no_to = json!({ "id": "m4", "source": "fish", "type": "chat.message", "to": [], "data": {} });
        assert_eq!(plan_wake(&no_to, &members, &empty).gate, WakeGate::NoTargets);

        let all_msg = json!({ "id": "m5", "source": "fish", "type": "chat.message", "to": ["@all"], "data": {} });
        let p = plan_wake(&all_msg, &members, &empty);
        assert_eq!(p.gate, WakeGate::Proceed);
        assert!(p.verdicts.iter().any(|v| v.target_id == "fish" && !v.wake));
        assert!(p.verdicts.iter().any(|v| v.target_id == "codex" && v.wake));
        assert!(p.verdicts.iter().any(|v| v.target_id == "antigravity" && v.wake));

        let mut recent = BTreeMap::new();
        recent.insert(
            "fish:m5".to_string(),
            DeliveredRecord {
                seq: 1,
                targets: vec!["codex".to_string()],
            },
        );
        let p2 = plan_wake(&all_msg, &members, &recent);
        assert_eq!(p2.gate, WakeGate::Proceed);
        assert!(p2.verdicts.iter().any(|v| v.target_id == "codex" && !v.wake));
        assert!(p2.verdicts.iter().any(|v| v.target_id == "antigravity" && v.wake));
    }
}
