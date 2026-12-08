//! Layer 4: Host Compatibility & Output Rendering.
//!
//! Hard invariants:
//! - Natural Chinese mood + concrete real cause + real-time warmth only.
//! - Zero tone/style/behavior directives.
//! - Calm (`items` empty) renders as `""` (silent, never injected).
//! - Default `/emotion2/state` keeps `"episodes"` as an integer for legacy clients;
//!   explicit `?view=items` adds structured `"episodeView"` without changing `"episodes"` type.

use crate::emotion_engine::state::ReadSnapshot;
use crate::emotion_engine::types::{ActiveEpisodeView, EmotionKind};
use serde_json::{json, Value};

pub fn adverb_of(intensity: f64) -> &'static str {
    if intensity >= 0.65 {
        "特别"
    } else if intensity >= 0.45 {
        "很"
    } else if intensity >= 0.28 {
        "挺"
    } else {
        "有一点"
    }
}

pub fn format_age_zh(age_minutes: f64) -> String {
    if !age_minutes.is_finite() || age_minutes < 2.0 {
        "刚刚".to_string()
    } else if age_minutes < 60.0 {
        format!("{}分钟前", age_minutes.round() as i64)
    } else if age_minutes < 24.0 * 60.0 {
        format!("{}小时前", (age_minutes / 60.0).round() as i64)
    } else {
        format!("{}天前", (age_minutes / (24.0 * 60.0)).round() as i64)
    }
}

/// Render a single natural Chinese line for prompt injection.
/// Returns `""` when calm (no active episodes).
pub fn render_mood_line(items: &[ActiveEpisodeView]) -> String {
    let Some(first) = items.first() else {
        return String::new();
    };
    let kind = EmotionKind::parse(first.emotion, "task").unwrap_or(EmotionKind::Calm);
    if kind == EmotionKind::Calm {
        return String::new();
    }
    let phrase = kind.display_phrase(adverb_of(first.intensity));
    let age = format_age_zh(first.age_minutes);
    let cause = first.cause_zh.trim();
    let main_part = if cause.is_empty() {
        format!("{phrase}（{age}）")
    } else {
        format!("{phrase}（{cause}，{age}）")
    };

    if items.len() == 1 {
        return format!("当前心境余温：{main_part}");
    }

    let mut extras = Vec::new();
    for item in items.iter().skip(1) {
        if let Some(k) = EmotionKind::parse(item.emotion, "task") {
            if k != EmotionKind::Calm {
                extras.push(k.display_phrase(adverb_of(item.intensity)));
            }
        }
    }
    if extras.is_empty() {
        format!("当前心境余温：{main_part}")
    } else {
        format!("当前心境余温：{main_part}；另有{}", extras.join("、"))
    }
}

/// Build the `/emotion2/state` JSON response.
/// - Top-level `episodes` is ALWAYS an integer for legacy client compatibility.
/// - When `include_items_view` is true (`?view=items` / `?view=v3`), attaches `episodeView`.
pub fn build_state_response(
    agent_id: &str,
    snap: &ReadSnapshot,
    now_ms: i64,
    include_items_view: bool,
) -> Value {
    let rendered = render_mood_line(&snap.active_items);
    let view_empty = snap.active_items.is_empty();

    let (view_emotion, view_label, view_intensity, view_updated_at, view_age_min) =
        if let Some(top) = snap.active_items.first() {
            (
                top.emotion,
                top.zh.to_string(),
                top.intensity,
                Some(top.t0),
                Some(top.age_minutes),
            )
        } else {
            ("calm", "平静".to_string(), 0.0, None, None)
        };

    // Legacy summary fields (`state.*` and top-level `mood`):
    // - If v3 tables exist, derive strictly from v3 real-time decayed episodes.
    // - If DB is untouched legacy-only (`!has_v3_tables`), preserve legacy `state.mood` on
    //   default calls so legacy dashboards/tests stay compatible, while `episodeView` always
    //   reflects v3 real-time state (calm/empty for stale legacy rows).
    let (sum_label, sum_v, sum_a, sum_dom, sum_rel, sum_updated, sum_age) =
        if !snap.has_v3_tables {
            if let Some((lv, la, ref ll, lts, ldom, laff)) = snap.legacy_mood {
                let age = lts.map(|ts| (((now_ms - ts).max(0) as f64) / 60_000.0 * 10.0).round() / 10.0);
                (ll.clone(), lv, la, ldom, laff, lts, age)
            } else {
                ("平静".to_string(), 0.0, 0.0, 0.0, 0.0, None, None)
            }
        } else if let Some(top) = snap.active_items.first() {
            let kind = EmotionKind::parse(top.emotion, "task").unwrap_or(EmotionKind::Calm);
            let (v, a) = kind.legacy_va(top.intensity);
            (
                top.zh.to_string(),
                (v * 1000.0).round() / 1000.0,
                (a * 1000.0).round() / 1000.0,
                0.0,
                0.0,
                Some(top.t0),
                Some(top.age_minutes),
            )
        } else {
            ("平静".to_string(), 0.0, 0.0, 0.0, 0.0, None, None)
        };

    let mut payload = json!({
        "ok": true,
        "engine": "v3",
        "agentId": agent_id,
        "hasData": snap.has_data,
        "empty": view_empty,
        "rounds": snap.rounds,
        // Legacy integer contract preserved unconditionally.
        "episodes": snap.total_episodes,
        "mood": {
            "emotion": view_emotion,
            "label": sum_label,
            "intensity": view_intensity,
            "valence": sum_v,
            "arousal": sum_a,
            "wallAt": sum_updated,
            "ageMinutes": sum_age,
        },
        "state": {
            "mood": sum_label,
            "emotion": view_emotion,
            "intensity": view_intensity,
            "valence": sum_v,
            "arousal": sum_a,
            "dominance": sum_dom,
            "relation": sum_rel,
            "updatedAt": sum_updated,
            "ageMinutes": sum_age,
        }
    });

    if include_items_view {
        payload["view"] = json!("items");
        payload["episodeView"] = json!({
            "count": snap.total_episodes,
            "activeCount": snap.active_items.len(),
            "empty": view_empty,
            "mood": {
                "emotion": view_emotion,
                "label": view_label,
                "intensity": view_intensity,
                "updatedAt": view_updated_at,
                "ageMinutes": view_age_min,
            },
            "items": snap.active_items,
            "rendered": rendered,
        });
    }

    payload
}
