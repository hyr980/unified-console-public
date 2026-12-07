//! Split wake channel (2026-12-06 refactor):
//!   1. `plan_wake` — PURE target decision (confirm-only, empty targets, @all expansion,
//!      echo protection, per-target dedup). Performs ZERO network/disk/state mutation.
//!   2. `deliver_to_target` — Delivery & confirmation (Dot wake queue enqueue, binding session priority,
//!      Codex SQLite direct queue `queued_items` with exact `UserInput` JSON & HTTP fallback,
//!      HTTP plugin push waiting for `{ok:true}`).
//!
//! Shared by BOTH office `@` messages and Bilibili IM notifications (office never parses or
//! rewrites Bilibili `note`/`imUnread` fields).

use crate::data::OfficeDataLayer;
use crate::dot_wake::{DotWakeQueue, DOT_ID};
use chrono::{DateTime, Utc};
use console_shared::store::ControlStore;
use rand::RngCore;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

// ⚠️⚠️ 2026-12-06 修（复审发现，阻断 B7）：这行原来写的是 `"/office/wake"`。
//
//    真实插件（`host/plugin/lib/index.js`）只认两个路径：
//      · `/dsh-office/wake`（旧 Node 办公室写死的那个，正本）
//      · `/console/wake`（更早的名字，保留兼容）
//    而 `/office/wake` **一个都不匹配** ⇒ 真实环境里每次唤醒都落到插件端点的 404，
//    整个办公室投递在真链路上一次也唤不醒。
//
//    为什么自带测试没抓到：那 20 项测试用的是假插件端点，什么路径都收，
//    于是"POST 成功"这条断言永远为真 —— 判据不成立。
pub const PLUGIN_WAKE_PATH: &str = "/console/wake";
pub const LEGACY_PLUGIN_WAKE_PATH: &str = "/dsh-office/wake";
pub const DEFAULT_PUSH_TIMEOUT_MS: u64 = 8000;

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
pub fn pick_host(dl: &OfficeDataLayer, member_id: &str) -> (String, i64, &'static str) {
    struct Cand {
        host: String,
        at: i64,
        rank: u8,
        from: &'static str,
    }
    let mut cands: Vec<Cand> = Vec::new();
    let store = ControlStore::new(&dl.control_data_root);

    if let Some(b) = store.find_binding(member_id, "office") {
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

pub fn build_wake_text(msg: &Value, event_id: &str) -> String {
    let from = msg.get("source").and_then(|v| v.as_str()).unwrap_or("system");
    let seq = msg.get("seq").and_then(|v| v.as_u64()).unwrap_or(0);
    format!(
        "[办公室通知] 收到来自 {from} 的新消息（seq={seq}, eventId={event_id}），请调 office_call read_messages 查看。"
    )
}

/// Exact Codex wake nudge matching `buildCodexNudgeText` in `backend/office/bridge.js:1049-1058`.
pub fn build_codex_nudge_text(thread_id: &str, event_id: &str, msg_id: &str, seq: Option<u64>) -> String {
    let ev = if event_id.is_empty() { "-" } else { event_id };
    let mid = if msg_id.is_empty() { "-" } else { msg_id };
    let sq = seq.map(|s| s.to_string()).unwrap_or_else(|| "-".to_string());
    format!(
        "[Unified Console 4.0 办公室] 有定向到你的消息，请立刻处理： 调用 office_call(tool=\"read_messages\") 读取正文。 eventId={ev} msgId={mid} seq={sq} threadId={thread_id}"
    )
}

/// Direct SQLite queue write for Codex desktop (`queue_1.sqlite`), matching `backend/office/bridge.js:983-1038`:
///   - Table: `queued_items(id, thread_id, payload_json, queue_order, created_at_ms, updated_at_ms)`
///   - `queue_order`: 0-based `COALESCE(MAX(queue_order), -1) + 1` inside `BEGIN IMMEDIATE`
///   - `payload_json`: `{"UserInput":{"content":[{"type":"text","text":"...","text_elements":[]}],"client_id":"<uuid>"}}`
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
    let mut conn = Connection::open(queue_db_path)
        .map_err(|e| classify_sqlite_err(&e.to_string()))?;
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

#[derive(Debug, Clone)]
pub enum DeliverTargetOutcome {
    Woke {
        delivered: Value,
    },
    Silent {
        silent: Value,
    },
}

/// Delivery & confirmation layer for a single target (`deliverToTarget` in bridge.js).
///
/// ⚠️⚠️ 2026-12-07 修（阻断：定向唤醒全废）：`internal_token` 必须带到插件那一步。
///
///    收端 `host/antigravity/lib/core.mjs:1441` 是**全局闸门** —— 除 `GET /console/status`
///    外的每个请求都先过 `verifyInternalRequest`，`/dsh-office/wake` 也不例外。没凭条
///    直接 401 `internal-token-required`「缺少 x-console-internal 发送方凭条」。
///
///    旧 Node 版在 `backend/office/bridge.js` 的 `pushToPlugin` 里是带了的：
///        `...(outboundInternalToken ? { 'x-console-internal': outboundInternalToken } : {})`
///    其中 `outboundInternalToken = process.env.OFFICE_INTERNAL_TOKEN`。Rust 迁移时漏了这行，
///    于是**消息入账成功、回执 `delivered` 永远为空**，而办公室自己看不出错。
///
///    为什么自带测试没抓到：那套 `spawn_fake_plugin` 对什么请求都回 `{ok:true}`，
///    不校验凭条 ⇒「推送成功」永远成立，与真链路无关。判据必须让假插件**照真实规则拒**。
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
    if target_id == DOT_ID {
        let _ = dot_wake.enqueue(msg);
    }

    let store = ControlStore::new(&dl.control_data_root);
    let binding_session = store
        .find_binding(target_id, "office")
        .map(|b| b.session_id)
        .filter(|s| !s.is_empty());
    let session_id = binding_session.or_else(|| mem_session.map(String::from));

    // 1. Codex direct SQLite queue (`queued_items`) if agent declared `wakeQueueDb` and has a session_id.
    //    If direct write fails, DO NOT give up: fall back to HTTP plugin push!
    let wake_queue_db = store
        .get_agent(target_id)
        .map(|a| a.wake_queue_db)
        .filter(|s| !s.is_empty());

    if let (Some(qdb), Some(sid)) = (wake_queue_db, session_id.as_deref()) {
        let msg_id = msg.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let seq = msg.get("seq").and_then(|v| v.as_u64());
        let nudge = build_codex_nudge_text(sid, event_id, msg_id, seq);
        match queue_direct_to_codex(&qdb, sid, &nudge) {
            Ok((queue_id, queue_order)) => {
                let _ = dl.log_event(json!({
                    "type": "state",
                    "who": target_id,
                    "why": format!("直写队列库（绕开守护）：order={queue_order}"),
                    "extra": { "event": "push-direct-queue", "queueDb": qdb, "queueId": queue_id }
                }));
                return DeliverTargetOutcome::Woke {
                    delivered: json!({
                        "targetId": target_id,
                        "sessionId": sid,
                        "wake": true,
                        "via": "direct-queue",
                        "queueId": queue_id,
                    }),
                };
            }
            Err((code, err)) => {
                let _ = dl.log_event(json!({
                    "type": "state",
                    "who": target_id,
                    "why": format!("直写队列库失败（{code}），退回 HTTP 推送：{err}"),
                    "extra": { "event": "push-direct-queue-failed", "queueDb": qdb, "code": code }
                }));
            }
        }
    }

    // 2. HTTP plugin push (waits for `{ ok: true }`)
    let (host, _, _) = pick_host(dl, target_id);
    if host.is_empty() {
        return DeliverTargetOutcome::Silent {
            silent: json!({
                "targetId": target_id,
                "reason": "没报门牌号，推不到插件（消息在账本里，等它自己来读）"
            }),
        };
    }

    let base_host = if host.starts_with("http://") || host.starts_with("https://") {
        host.trim_end_matches('/').to_string()
    } else {
        format!("http://{host}")
    };

    let payload = json!({
        "memberId": target_id,
        "reason": "message",
        "msgId": msg.get("id").and_then(|v| v.as_str()).unwrap_or(""),
        "seq": msg.get("seq").and_then(|v| v.as_u64()).unwrap_or(0),
        "sessionId": session_id,
        "eventId": event_id,
        "text": build_wake_text(msg, event_id),
    });

    // 优先标准路径 `/console/wake`，若旧版插件返回 404/405 再兼容回退 `/dsh-office/wake`
    let mut last_resp = None;
    let mut last_err = None;
    for path in [PLUGIN_WAKE_PATH, LEGACY_PLUGIN_WAKE_PATH] {
        let url = format!("{base_host}{path}");
        match client
            .post(&url)
            .header("x-console-internal", internal_token)
            .timeout(Duration::from_millis(push_timeout_ms))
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
                last_err = Some(e);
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
                DeliverTargetOutcome::Woke {
                    delivered: json!({
                        "targetId": target_id,
                        "sessionId": who,
                        "wake": true,
                    }),
                }
            } else {
                let err_msg = body
                    .get("error")
                    .and_then(|v| v.as_str())
                    .map(String::from)
                    .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
                DeliverTargetOutcome::Silent {
                    silent: json!({
                        "targetId": target_id,
                        "reason": format!("推给插件没成：{err_msg}（消息在账本里，等它自己来读）")
                    }),
                }
            }
        }
        (None, Some(e)) => DeliverTargetOutcome::Silent {
            silent: json!({
                "targetId": target_id,
                "reason": format!("推给插件没成：{e}（消息在账本里，等它自己来读）")
            }),
        },
        (Some(_), Some(e)) => DeliverTargetOutcome::Silent {
            silent: json!({
                "targetId": target_id,
                "reason": format!("推给插件没成：{e}（消息在账本里，等它自己来读）")
            }),
        },
        (None, None) => DeliverTargetOutcome::Silent {
            silent: json!({
                "targetId": target_id,
                "reason": "推给插件没成（消息在账本里，等它自己来读）"
            }),
        },
    }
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
