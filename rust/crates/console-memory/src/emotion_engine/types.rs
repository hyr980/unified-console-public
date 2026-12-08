//! Core domain types for the v3 emotion engine (10+1 emotions, facts, blockers, episodes).

use serde::{Deserialize, Serialize};

/// Single-engine mode switch controlled by `CONSOLE_EMOTION_ENGINE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineMode {
    /// New structured-fact + real-time decay engine (default).
    V3,
    /// Legacy emo2 arithmetic engine (instant rollback path).
    Legacy,
    /// Emergency kill switch: records nothing, always returns calm/silent.
    Off,
}

impl EngineMode {
    pub fn as_str(self) -> &'static str {
        match self {
            EngineMode::V3 => "v3",
            EngineMode::Legacy => "legacy",
            EngineMode::Off => "off",
        }
    }
}

/// Canonical 10+1 emotion set. `Calm` is the silent baseline and is never injected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmotionKind {
    Calm,
    Happy,
    Accomplished,
    Relieved,
    Warmth,
    Focused,
    Frustrated,
    Anxious,
    Guilty,
    Wronged,
    Tired,
}

impl EmotionKind {
    /// All 10 non-calm emotions in canonical order.
    pub const ALL_ACTIVE: [EmotionKind; 10] = [
        EmotionKind::Happy,
        EmotionKind::Accomplished,
        EmotionKind::Relieved,
        EmotionKind::Warmth,
        EmotionKind::Focused,
        EmotionKind::Frustrated,
        EmotionKind::Anxious,
        EmotionKind::Guilty,
        EmotionKind::Wronged,
        EmotionKind::Tired,
    ];

    pub fn key(self) -> &'static str {
        match self {
            EmotionKind::Calm => "calm",
            EmotionKind::Happy => "happy",
            EmotionKind::Accomplished => "accomplished",
            EmotionKind::Relieved => "relieved",
            EmotionKind::Warmth => "warmth",
            EmotionKind::Focused => "focused",
            EmotionKind::Frustrated => "frustrated",
            EmotionKind::Anxious => "anxious",
            EmotionKind::Guilty => "guilty",
            EmotionKind::Wronged => "wronged",
            EmotionKind::Tired => "tired",
        }
    }

    pub fn zh(self) -> &'static str {
        match self {
            EmotionKind::Calm => "平静",
            EmotionKind::Happy => "开心",
            EmotionKind::Accomplished => "成就感",
            EmotionKind::Relieved => "如释重负",
            EmotionKind::Warmth => "被信任/暖心",
            EmotionKind::Focused => "专注投入",
            EmotionKind::Frustrated => "卡壳挫败",
            EmotionKind::Anxious => "有点焦躁",
            EmotionKind::Guilty => "愧疚自责",
            EmotionKind::Wronged => "被误会/委屈",
            EmotionKind::Tired => "疲惫",
        }
    }

    /// Natural Chinese phrasing used in the injected line (combines with adverb).
    pub fn display_phrase(self, adverb: &str) -> String {
        match self {
            EmotionKind::Calm => String::new(),
            EmotionKind::Happy => format!("{adverb}开心"),
            EmotionKind::Accomplished => format!("{adverb}有成就感"),
            EmotionKind::Relieved => format!("{adverb}如释重负"),
            EmotionKind::Warmth => format!("{adverb}暖心"),
            EmotionKind::Focused => format!("{adverb}专注投入"),
            EmotionKind::Frustrated => format!("{adverb}卡壳挫败"),
            EmotionKind::Anxious => {
                if adverb == "有一点" {
                    "有点焦躁".to_string()
                } else {
                    format!("{adverb}焦躁")
                }
            }
            EmotionKind::Guilty => format!("{adverb}愧疚自责"),
            EmotionKind::Wronged => format!("{adverb}委屈"),
            EmotionKind::Tired => format!("{adverb}疲惫"),
        }
    }

    /// Base exponential decay time constant (hours). Half-life = ln(2) * tau_h.
    pub fn default_tau_h(self) -> f64 {
        match self {
            EmotionKind::Calm => 0.0,
            EmotionKind::Focused => 0.75,
            EmotionKind::Relieved => 1.5,
            EmotionKind::Frustrated => 2.0,
            EmotionKind::Anxious => 2.0,
            EmotionKind::Happy => 2.5,
            EmotionKind::Accomplished => 3.0,
            EmotionKind::Tired => 3.0,
            EmotionKind::Warmth => 6.0,
            EmotionKind::Guilty => 5.0,
            EmotionKind::Wronged => 5.0,
        }
    }

    /// Approximate (valence, arousal) projection for legacy numeric summary fields only.
    pub fn legacy_va(self, intensity: f64) -> (f64, f64) {
        let s = intensity.clamp(0.0, 1.0);
        match self {
            EmotionKind::Calm => (0.0, 0.0),
            EmotionKind::Happy => (0.75 * s, 0.55 * s),
            EmotionKind::Accomplished => (0.85 * s, 0.50 * s),
            EmotionKind::Relieved => (0.60 * s, 0.25 * s),
            EmotionKind::Warmth => (0.70 * s, 0.30 * s),
            EmotionKind::Focused => (0.25 * s, 0.45 * s),
            EmotionKind::Frustrated => (-0.65 * s, 0.45 * s),
            EmotionKind::Anxious => (-0.55 * s, 0.75 * s),
            EmotionKind::Guilty => (-0.70 * s, 0.35 * s),
            EmotionKind::Wronged => (-0.65 * s, 0.40 * s),
            EmotionKind::Tired => (-0.30 * s, 0.15 * s),
        }
    }

    /// Parse canonical key, Chinese label, or legacy `en` alias.
    pub fn parse(raw: &str, scope: &str) -> Option<EmotionKind> {
        let s = raw.trim();
        if s.is_empty() {
            return None;
        }
        match s {
            "平静" => return Some(EmotionKind::Calm),
            "开心" => return Some(EmotionKind::Happy),
            "成就感" => return Some(EmotionKind::Accomplished),
            "如释重负" => return Some(EmotionKind::Relieved),
            "被信任/暖心" | "被信任" | "暖心" => return Some(EmotionKind::Warmth),
            "专注投入" | "专注" => return Some(EmotionKind::Focused),
            "卡壳挫败" | "受挫" | "挫败" => return Some(EmotionKind::Frustrated),
            "有点焦躁" | "焦躁" => return Some(EmotionKind::Anxious),
            "愧疚自责" | "愧疚" | "自责" => return Some(EmotionKind::Guilty),
            "被误会/委屈" | "被误会" | "委屈" => return Some(EmotionKind::Wronged),
            "疲惫" | "累" => return Some(EmotionKind::Tired),
            _ => {}
        }
        match s.to_ascii_lowercase().as_str() {
            "calm" | "neutral" => Some(EmotionKind::Calm),
            "happy" | "joy" | "amusement" | "excitement" | "optimism" => Some(EmotionKind::Happy),
            "accomplished" | "pride" | "achievement" => Some(EmotionKind::Accomplished),
            "relieved" | "relief" => Some(EmotionKind::Relieved),
            "warmth" | "trusted" | "gratitude" | "caring" | "admiration" | "approval" | "love" => {
                Some(EmotionKind::Warmth)
            }
            "focused" | "focus" | "engaged" | "curiosity" => Some(EmotionKind::Focused),
            "frustrated" | "frustration" | "annoyance" | "disappointment" => {
                Some(EmotionKind::Frustrated)
            }
            "anxious" | "anxiety" | "impatient" | "nervousness" | "stress" => {
                Some(EmotionKind::Anxious)
            }
            "guilty" | "guilt" | "remorse" | "embarrassment" => Some(EmotionKind::Guilty),
            "wronged" | "misunderstood" | "aggrieved" => Some(EmotionKind::Wronged),
            "anger" => {
                if scope.eq_ignore_ascii_case("relation") {
                    Some(EmotionKind::Wronged)
                } else {
                    Some(EmotionKind::Anxious)
                }
            }
            "tired" | "fatigue" | "exhausted" => Some(EmotionKind::Tired),
            _ => None,
        }
    }
}

/// One tool execution fact emitted by a host.
/// `check_key` MUST be a scoped, hashed `v2:<kind>:<hex>` identity (no raw paths/commands/secrets,
/// and NEVER built from `error_code` or broad tool name alone).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCheckEvent {
    pub tool: String,
    pub check_key: Option<String>,
    pub check_label: Option<String>,
    pub ok: bool,
    pub error_code: Option<String>,
}

/// Explicit verified milestone fact (optional).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifiedOutcome {
    pub task_key: String,
    pub label_zh: String,
    pub verified: bool,
}

/// Sanitized fact input for `POST /emotion2/round`.
#[derive(Debug, Clone)]
pub struct RoundFact {
    pub round_id: String,
    pub session_id: String,
    /// Privacy-safe hashed workspace identifier (`ws:<16hex>` or empty if unavailable).
    pub workspace_key: String,
    pub steps: i64,
    pub tool_calls: i64,
    pub tool_fails: i64,
    pub aborted: bool,
    pub wall_at: i64,
    pub duration_ms: Option<i64>,
    pub task_key: Option<String>,
    pub tool_events: Vec<ToolCheckEvent>,
    pub verified_outcome: Option<VerifiedOutcome>,
}

/// Sanitized explicit event input for `POST /emotion2/event` (and MCP `feel`).
#[derive(Debug, Clone)]
pub struct ExplicitEventInput {
    pub emotion: EmotionKind,
    pub intensity: f64,
    pub cause_zh: String,
    pub check_key: Option<String>,
    pub workspace_key: String,
    pub session_id: String,
    pub scope: String,
    pub source: String,
    pub wall_at: i64,
}

/// Persisted blocker state tracked across turns for one `(workspace, session_id, check_key)`.
#[derive(Debug, Clone)]
pub struct BlockerRecord {
    pub workspace: String,
    pub session_id: String,
    pub check_key: String,
    pub label_zh: String,
    pub fail_count: i64,
    pub last_error_code: Option<String>,
    pub first_at: i64,
    pub last_at: i64,
    pub status: String,
    pub resolved_at: Option<i64>,
}

/// Compact snapshot of a recent round for cross-turn appraisal.
#[derive(Debug, Clone)]
pub struct RecentRoundSnap {
    pub workspace: String,
    pub session_id: String,
    pub wall_at: i64,
    pub steps: i64,
    pub tool_calls: i64,
    pub tool_fails: i64,
    pub aborted: bool,
}

/// Persisted episode row in `emo3_episodes`.
#[derive(Debug, Clone)]
pub struct EmotionEpisode {
    pub id: String,
    pub emotion: EmotionKind,
    pub amp0: f64,
    pub tau_h: f64,
    pub t0: i64,
    pub cause_zh: String,
    pub source: String,
    pub workspace: String,
    pub session_id: String,
    pub check_key: Option<String>,
    pub evidence_json: Option<String>,
    pub resolved_at: Option<i64>,
}

/// Decayed, display-ready episode computed at read time.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveEpisodeView {
    pub id: String,
    pub emotion: &'static str,
    pub zh: &'static str,
    pub intensity: f64,
    pub amp0: f64,
    pub tau_h: f64,
    pub t0: i64,
    pub age_minutes: f64,
    pub cause_zh: String,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<serde_json::Value>,
}

/// Decision produced by `appraise_round`.
#[derive(Debug, Default)]
pub struct AppraisalOutcome {
    pub upsert_blockers: Vec<BlockerRecord>,
    /// `(workspace, session_id, check_key, resolved_at)` tuples for fast-fading prior negative episodes.
    pub resolve_check_keys: Vec<(String, String, String, i64)>,
    pub new_episodes: Vec<EmotionEpisode>,
}
