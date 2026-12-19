//! Layer 2: Event Appraisal — deterministic rules for converting sanitized facts into emotion episodes.
//!
//! Hard invariants:
//! - Ordinary single-tool or routine successful rounds emit ZERO episodes.
//! - Blockers are matched ONLY by `(workspace_key, session_id, check_key)` where `check_key` is a
//!   strict `v2:<kind>:<hex>` key (NEVER `errorCode`, NEVER legacy broad keys).
//! - Without a matching `check_key` in the same workspace and session, `relieved` is NEVER emitted.
//! - `tired` is NEVER guessed from tool call counts.
//! - Subjective/relational emotions require trusted explicit events with concrete `cause_zh`.

use crate::emotion_engine::types::{
    AppraisalOutcome, BlockerRecord, EmotionEpisode, EmotionKind, ExplicitEventInput,
    RecentRoundSnap, RoundFact,
};
use rand::Rng;
use serde_json::json;
use std::collections::{HashMap, HashSet};

const THIRTY_MIN_MS: i64 = 30 * 60 * 1000;
const TWENTY_MIN_MS: i64 = 20 * 60 * 1000;
const TEN_MIN_MS: i64 = 10 * 60 * 1000;

fn make_ep_id(now_ms: i64) -> String {
    format!("ep3-{now_ms}-{:08x}", rand::thread_rng().gen::<u32>())
}

#[allow(clippy::too_many_arguments)]
fn episode(
    emotion: EmotionKind,
    amp0: f64,
    t0: i64,
    cause_zh: String,
    source: &str,
    workspace: &str,
    session_id: &str,
    check_key: Option<String>,
    evidence: serde_json::Value,
) -> EmotionEpisode {
    EmotionEpisode {
        id: make_ep_id(t0),
        emotion,
        amp0: amp0.clamp(0.15, 0.95),
        tau_h: emotion.default_tau_h(),
        t0,
        cause_zh,
        source: source.to_string(),
        workspace: workspace.to_string(),
        session_id: session_id.to_string(),
        check_key,
        evidence_json: Some(evidence.to_string()),
        resolved_at: None,
    }
}

/// Evaluate a sanitized round fact against open blockers, recent rounds, and recent episodes.
pub fn appraise_round(
    fact: &RoundFact,
    open_blockers: &[BlockerRecord],
    recent_rounds: &[RecentRoundSnap],
    recent_episodes: &[EmotionEpisode],
) -> AppraisalOutcome {
    let mut out = AppraisalOutcome::default();
    let now = fact.wall_at;
    let ws = fact.workspace_key.as_str();
    let sid = fact.session_id.as_str();

    // Index existing open blockers ONLY for the exact same (workspace, session_id) and v2 key.
    let mut blocker_map: HashMap<String, BlockerRecord> = open_blockers
        .iter()
        .filter(|b| {
            b.status == "open"
                && b.workspace == ws
                && b.session_id == sid
                && b.check_key.starts_with("v2:")
        })
        .map(|b| (b.check_key.clone(), b.clone()))
        .collect();

    let mut touched_keys: HashSet<String> = HashSet::new();
    let mut resolved_this_round: Vec<(String, String, i64)> = Vec::new();
    let mut passed_check_keys: HashSet<String> = HashSet::new();

    // 1. Replay tool events in chronological order for strict v2 check_keys only.
    for ev in &fact.tool_events {
        let Some(ref key) = ev.check_key else {
            continue;
        };
        if !key.starts_with("v2:") {
            continue;
        }
        let label = ev
            .check_label
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "指定检查项".to_string());

        if !ev.ok {
            let entry = blocker_map.entry(key.clone()).or_insert_with(|| BlockerRecord {
                workspace: ws.to_string(),
                session_id: sid.to_string(),
                check_key: key.clone(),
                label_zh: label.clone(),
                fail_count: 0,
                last_error_code: None,
                first_at: now,
                last_at: now,
                status: "open".to_string(),
                resolved_at: None,
            });
            entry.fail_count += 1;
            entry.last_at = now;
            if !label.is_empty() {
                entry.label_zh = label;
            }
            if ev.error_code.is_some() {
                entry.last_error_code = ev.error_code.clone();
            }
            entry.status = "open".to_string();
            entry.resolved_at = None;
            passed_check_keys.remove(key);
            resolved_this_round.retain(|(k, _, _)| k != key);
            touched_keys.insert(key.clone());
        } else {
            passed_check_keys.insert(key.clone());
            // ONLY resolve if an open blocker with the EXACT SAME (workspace, session_id, check_key) exists.
            if let Some(b) = blocker_map.get_mut(key) {
                if b.status == "open" {
                    let prev_fails = b.fail_count;
                    let prev_label = b.label_zh.clone();
                    b.status = "resolved".to_string();
                    b.resolved_at = Some(now);
                    b.last_at = now;
                    touched_keys.insert(key.clone());
                    if prev_fails >= 2 {
                        resolved_this_round.push((key.clone(), prev_label, prev_fails));
                    }
                }
            }
        }
    }

    for key in &touched_keys {
        if let Some(b) = blocker_map.get(key) {
            out.upsert_blockers.push(b.clone());
        }
    }

    // 2. Emit `relieved` for resolved blockers (>= 2 prior fails on same workspace+session+check_key)
    let mut emitted_relieved = false;
    for (key, label, prev_fails) in resolved_this_round {
        out.resolve_check_keys
            .push((ws.to_string(), sid.to_string(), key.clone(), now));
        let amp0 = if prev_fails >= 4 {
            0.70
        } else if prev_fails >= 3 {
            0.60
        } else {
            0.46
        };
        let cause = format!("卡了 {prev_fails} 次的{label}刚跑通");
        out.new_episodes.push(episode(
            EmotionKind::Relieved,
            amp0,
            now,
            cause,
            "auto_rule",
            ws,
            sid,
            Some(key.clone()),
            json!({
                "kind": "blocker_resolved",
                "checkKey": key,
                "priorFails": prev_fails,
            }),
        ));
        emitted_relieved = true;
    }

    // 3. Emit `frustrated` or escalating `anxious` for still-open blockers touched this round.
    let mut emitted_negative = false;
    for key in &touched_keys {
        if let Some(b) = blocker_map.get(key) {
            if b.status == "open" && b.fail_count >= 2 {
                if b.fail_count >= 4 {
                    let amp0 = (0.48 + ((b.fail_count - 4) as f64) * 0.08).min(0.75);
                    let cause = format!("在{}上已反复受阻 {} 次", b.label_zh, b.fail_count);
                    out.new_episodes.push(episode(
                        EmotionKind::Anxious,
                        amp0,
                        now,
                        cause,
                        "auto_rule",
                        ws,
                        sid,
                        Some(key.clone()),
                        json!({
                            "kind": "blocker_escalated",
                            "checkKey": key,
                            "failCount": b.fail_count,
                        }),
                    ));
                    emitted_negative = true;
                } else {
                    let amp0 = if b.fail_count >= 3 { 0.55 } else { 0.38 };
                    let cause = format!("在{}上连续失败 {} 次", b.label_zh, b.fail_count);
                    out.new_episodes.push(episode(
                        EmotionKind::Frustrated,
                        amp0,
                        now,
                        cause,
                        "auto_rule",
                        ws,
                        sid,
                        Some(key.clone()),
                        json!({
                            "kind": "blocker_repeated_fail",
                            "checkKey": key,
                            "failCount": b.fail_count,
                        }),
                    ));
                    emitted_negative = true;
                }
            }
        }
    }

    // 4. Repeated aborts in a 30-minute window within the same workspace+session -> `anxious`.
    if fact.aborted {
        let recent_aborts = recent_rounds
            .iter()
            .filter(|r| {
                r.workspace == ws
                    && r.session_id == sid
                    && r.aborted
                    && (now - r.wall_at).abs() <= THIRTY_MIN_MS
                    && r.wall_at <= now
            })
            .count()
            + 1;
        if recent_aborts >= 2 {
            let amp0 = (0.40 + ((recent_aborts - 2) as f64) * 0.10).min(0.70);
            let cause = format!("半小时内连续中断 {recent_aborts} 次");
            out.new_episodes.push(episode(
                EmotionKind::Anxious,
                amp0,
                now,
                cause,
                "auto_rule",
                ws,
                sid,
                fact.task_key.clone(),
                json!({
                    "kind": "repeated_abort",
                    "abortCount": recent_aborts,
                    "windowMinutes": 30,
                }),
            ));
            emitted_negative = true;
        }
    }

    // 5. Verified multi-check or explicit milestone completion -> `accomplished`.
    if !fact.aborted && fact.tool_fails == 0 && !emitted_negative && !emitted_relieved {
        if let Some(ref vo) = fact.verified_outcome {
            if vo.verified {
                let cause = format!("完成了 {}", vo.label_zh);
                out.new_episodes.push(episode(
                    EmotionKind::Accomplished,
                    0.58,
                    now,
                    cause,
                    "auto_rule",
                    ws,
                    sid,
                    Some(vo.task_key.clone()),
                    json!({
                        "kind": "verified_outcome",
                        "taskKey": vo.task_key,
                    }),
                ));
                return out;
            }
        } else if passed_check_keys.len() >= 2 && fact.steps >= 4 {
            let n = passed_check_keys.len();
            let cause = format!("连续推进 {} 步，{} 项检查全部通过", fact.steps, n);
            out.new_episodes.push(episode(
                EmotionKind::Accomplished,
                0.50,
                now,
                cause,
                "auto_rule",
                ws,
                sid,
                fact.task_key.clone(),
                json!({
                    "kind": "multi_check_verified",
                    "steps": fact.steps,
                    "passedChecks": n,
                }),
            ));
            return out;
        }
    }

    // 6. Conservative `focused`: >= 3 consecutive clean rounds in same workspace+session within 20 min.
    if !fact.aborted
        && fact.tool_fails == 0
        && fact.steps >= 2
        && !emitted_negative
        && !emitted_relieved
        && out.new_episodes.is_empty()
    {
        let on_cooldown = recent_episodes.iter().any(|ep| {
            ep.emotion == EmotionKind::Focused
                && ep.workspace == ws
                && ep.session_id == sid
                && now - ep.t0 >= 0
                && now - ep.t0 < THIRTY_MIN_MS
        });
        if !on_cooldown {
            let mut streak = 1usize;
            let mut prev_t = now;
            for r in recent_rounds
                .iter()
                .filter(|r| r.workspace == ws && r.session_id == sid)
            {
                if r.wall_at > prev_t {
                    continue;
                }
                if prev_t - r.wall_at > TEN_MIN_MS || now - r.wall_at > TWENTY_MIN_MS {
                    break;
                }
                if r.aborted || r.tool_fails > 0 || r.steps < 2 {
                    break;
                }
                streak += 1;
                prev_t = r.wall_at;
            }
            if streak >= 3 {
                let span_min = ((now - prev_t).max(60_000) / 60_000).max(1);
                let cause = format!("近 {span_min} 分钟连续顺畅推进了 {streak} 轮");
                out.new_episodes.push(episode(
                    EmotionKind::Focused,
                    0.32,
                    now,
                    cause,
                    "auto_rule",
                    ws,
                    sid,
                    fact.task_key.clone(),
                    json!({
                        "kind": "sustained_clean_flow",
                        "streakRounds": streak,
                        "spanMinutes": span_min,
                    }),
                ));
            }
        }
    }

    out
}

/// Convert a validated explicit event into an `EmotionEpisode` (returns `None` for `Calm`).
pub fn appraise_explicit(input: &ExplicitEventInput) -> Option<EmotionEpisode> {
    if input.emotion == EmotionKind::Calm {
        return None;
    }
    Some(episode(
        input.emotion,
        input.intensity,
        input.wall_at,
        input.cause_zh.clone(),
        &input.source,
        &input.workspace_key,
        &input.session_id,
        input.check_key.clone(),
        json!({
            "kind": "explicit_event",
            "scope": input.scope,
            "source": input.source,
        }),
    ))
}
