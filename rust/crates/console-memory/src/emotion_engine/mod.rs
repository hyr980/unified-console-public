//! Unified Emotion Engine v3 facade with single-engine mode switching.
//!
//! Layers:
//! - `input`: Fact normalization, stable `check_key` sanitization, strict user-emotion isolation.
//! - `appraise`: Deterministic blocker state machine and explicit event appraisal (10+1 emotions).
//! - `state`: Per-agent isolated SQLite (`emo3_*` tables) and real-time exponential decay.
//! - `output`: Natural Chinese mood/cause/warmth rendering and backward-compatible API views.
//!
//! Switch: `CONSOLE_EMOTION_ENGINE` = `"v3"` (default) | `"legacy"` | `"off"`.
//! Only ONE engine drives emotion at a time: zero dual-write, zero dual-injection.

pub mod appraise;
pub mod input;
pub mod output;
pub mod state;
pub mod types;

use crate::buckets::canonical_agent;
use crate::db::MemoryPaths;
use chrono::Utc;
use serde_json::{json, Value};
use std::path::Path;
use types::EngineMode;

/// Resolve the active single-engine mode from `CONSOLE_EMOTION_ENGINE`.
pub fn active_engine_mode() -> EngineMode {
    match std::env::var("CONSOLE_EMOTION_ENGINE")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "legacy" | "v2" => EngineMode::Legacy,
        "off" | "disabled" | "none" => EngineMode::Off,
        _ => EngineMode::V3,
    }
}

/// Record a round using the v3 engine (with explicit `EngineMode` for deterministic testing).
pub fn record_round_v3(paths: &MemoryPaths, agent_id: &str, body: &Value) -> Value {
    let aid = canonical_agent(Some(agent_id));
    let fact = match input::parse_round_fact(body) {
        Ok(f) => f,
        Err(reason) => {
            return json!({
                "ok": true,
                "engine": "v3",
                "agentId": aid,
                "skipped": true,
                "reason": reason,
                "emitted": [],
            });
        }
    };

    let mut conn = match state::open_v3_db_rw(paths, &aid) {
        Ok(c) => c,
        Err(e) => return json!({ "ok": false, "engine": "v3", "error": e }),
    };

    if state::is_duplicate_round(&conn, &fact.workspace_key, &fact.session_id, &fact.round_id) {
        return json!({
            "ok": true,
            "engine": "v3",
            "agentId": aid,
            "skipped": true,
            "duplicate": true,
            "emitted": [],
        });
    }

    let open_blockers = state::load_open_blockers(&conn, &fact.workspace_key, &fact.session_id);
    let recent_rounds = state::load_recent_rounds(&conn, 20);
    let recent_episodes = state::load_recent_episodes(&conn, 20);

    let outcome = appraise::appraise_round(&fact, &open_blockers, &recent_rounds, &recent_episodes);
    if let Err(e) = state::persist_round_and_outcome(&mut conn, &fact, &outcome) {
        return json!({ "ok": false, "engine": "v3", "error": e });
    }

    let emitted: Vec<Value> = outcome
        .new_episodes
        .iter()
        .map(|ep| {
            json!({
                "id": ep.id,
                "emotion": ep.emotion.key(),
                "zh": ep.emotion.zh(),
                "amp0": ep.amp0,
                "causeZh": ep.cause_zh,
                "checkKey": ep.check_key,
            })
        })
        .collect();

    let snap = state::read_snapshot(paths, &aid, fact.wall_at, 2);
    let rendered = output::render_mood_line(&snap.active_items);
    let mood_label = snap
        .active_items
        .first()
        .map(|x| x.zh)
        .unwrap_or("平静");

    json!({
        "ok": true,
        "engine": "v3",
        "agentId": aid,
        "skipped": false,
        "emitted": emitted,
        "state": {
            "mood": mood_label,
            "empty": snap.active_items.is_empty(),
            "rendered": rendered,
        }
    })
}

/// Record a trusted explicit emotion event (`POST /emotion2/event` / MCP `feel`) in v3.
pub fn record_event_v3(paths: &MemoryPaths, agent_id: &str, body: &Value) -> Result<Value, (u16, Value)> {
    let aid = canonical_agent(Some(agent_id));
    let parsed = input::parse_explicit_event(body).map_err(|(code, msg)| {
        (
            400_u16,
            json!({ "ok": false, "engine": "v3", "code": code, "error": msg }),
        )
    })?;

    let mut conn = state::open_v3_db_rw(paths, &aid).map_err(|e| {
        (
            500_u16,
            json!({ "ok": false, "engine": "v3", "error": e }),
        )
    })?;

    let Some(ep) = appraise::appraise_explicit(&parsed) else {
        return Ok(json!({
            "ok": true,
            "engine": "v3",
            "agentId": aid,
            "emotion": "calm",
            "zh": "平静",
            "silent": true,
        }));
    };

    state::persist_episode(&mut conn, &ep).map_err(|e| {
        (
            500_u16,
            json!({ "ok": false, "engine": "v3", "error": e }),
        )
    })?;

    let snap = state::read_snapshot(paths, &aid, ep.t0, 2);
    let rendered = output::render_mood_line(&snap.active_items);

    Ok(json!({
        "ok": true,
        "engine": "v3",
        "agentId": aid,
        "id": ep.id,
        "emotion": ep.emotion.key(),
        "zh": ep.emotion.zh(),
        "causeZh": ep.cause_zh,
        "amp0": ep.amp0,
        "tauH": ep.tau_h,
        "rendered": rendered,
    }))
}

/// Read v3 state at explicit timestamp `now_ms` (deterministic for tests).
pub fn read_state_v3_at(
    paths: &MemoryPaths,
    agent_id: &str,
    now_ms: i64,
    max_items: usize,
    include_items_view: bool,
) -> Value {
    let aid = canonical_agent(Some(agent_id));
    let snap = state::read_snapshot(paths, &aid, now_ms, max_items);
    output::build_state_response(&aid, &snap, now_ms, include_items_view)
}

/// Dispatch `POST /emotion2/round` under the single active engine mode.
pub fn dispatch_round(
    mode: EngineMode,
    paths: &MemoryPaths,
    agent_id: &str,
    body: &Value,
    models_root: &Path,
) -> Value {
    match mode {
        EngineMode::V3 => record_round_v3(paths, agent_id, body),
        EngineMode::Legacy => crate::emotion::legacy_record_round_with_models(paths, agent_id, body, models_root),
        EngineMode::Off => json!({
            "ok": true,
            "engine": "off",
            "agentId": canonical_agent(Some(agent_id)),
            "skipped": true,
            "reason": "engine-off",
        }),
    }
}

/// Dispatch `POST /emotion2/event` under the single active engine mode.
pub fn dispatch_event(
    mode: EngineMode,
    paths: &MemoryPaths,
    agent_id: &str,
    body: &Value,
) -> Result<Value, (u16, Value)> {
    match mode {
        EngineMode::V3 => record_event_v3(paths, agent_id, body),
        EngineMode::Legacy => Ok(crate::emotion::legacy_record_event(paths, agent_id, body)),
        EngineMode::Off => Ok(json!({
            "ok": true,
            "engine": "off",
            "agentId": canonical_agent(Some(agent_id)),
            "skipped": true,
            "reason": "engine-off",
        })),
    }
}

/// Dispatch `GET /emotion2/state` under the single active engine mode.
pub fn dispatch_state(
    mode: EngineMode,
    paths: &MemoryPaths,
    agent_id: &str,
    max_items: usize,
    include_items_view: bool,
) -> Value {
    match mode {
        EngineMode::V3 => read_state_v3_at(
            paths,
            agent_id,
            Utc::now().timestamp_millis(),
            max_items,
            include_items_view,
        ),
        EngineMode::Legacy => {
            let mut v = crate::emotion::legacy_read_state(paths, agent_id);
            v["engine"] = json!("legacy");
            v
        }
        EngineMode::Off => {
            let aid = canonical_agent(Some(agent_id));
            let mut v = json!({
                "ok": true,
                "engine": "off",
                "agentId": aid,
                "hasData": false,
                "empty": true,
                "rounds": 0,
                "episodes": 0,
                "state": { "mood": "平静", "valence": 0.0, "arousal": 0.0, "dominance": 0.0, "relation": 0.0 }
            });
            if include_items_view {
                v["view"] = json!("items");
                v["episodeView"] = json!({
                    "count": 0,
                    "activeCount": 0,
                    "empty": true,
                    "mood": { "emotion": "calm", "label": "平静", "intensity": 0.0 },
                    "items": [],
                    "rendered": "",
                });
            }
            v
        }
    }
}

/// Status payload for `GET /emotion2/model`.
pub fn model_info(mode: EngineMode) -> Value {
    match mode {
        EngineMode::V3 => json!({
            "ok": true,
            "engine": "v3",
            "mode": "structured-fact-state-machine",
            "loaded": true,
            "usesLexicon": false,
            "usesLlm": false,
            "selfRecall": false,
        }),
        EngineMode::Legacy => json!({
            "ok": true,
            "engine": "legacy",
            "mode": "arithmetic-fallback",
            "loaded": false,
        }),
        EngineMode::Off => json!({
            "ok": true,
            "engine": "off",
            "mode": "disabled",
            "loaded": false,
        }),
    }
}
