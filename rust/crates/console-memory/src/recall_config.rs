//! Unified recall configuration, 4-source dynamic stopword loader, and
//! pre-tokenization input cleaner.

use console_shared::address::address_label;
use console_shared::store::ControlStore;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

/// Configuration for the unified memory recall core (defaults mirror design spec 07 §4.4).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct RecallConfig {
    /// Rollout switch for passive recall (disabled by default during shadow validation).
    pub enabled: bool,
    /// Skip passive recall when cleaned user input exceeds this character count.
    pub max_paste_chars: usize,
    /// Exponential smoothing weight for the current turn in the sliding context vector.
    pub sliding_alpha: f64,
    /// Cosine similarity threshold below which a topic boundary resets the context vector.
    pub boundary_cos_threshold: f64,
    /// Adaptive high-fan-out stopword threshold (df / N > max_df_ratio).
    pub max_df_ratio: f64,
    /// Dynamic upper ratio for channel C ultra-rare technical terms.
    pub ultra_rare_df_ratio: f64,
    /// Minimum document-frequency floor for channel C ultra-rare terms on small stores.
    pub ultra_rare_min_df: usize,
    /// Per-turn passive recall quota for the work bucket.
    pub work_quota: usize,
    /// Per-turn passive recall quota for the episodic bucket.
    pub episodic_quota: usize,
    /// Hard recall threshold for the episodic bucket.
    pub tau_episodic: f64,
    /// Hard recall threshold for static memory retrieval.
    pub tau_static: f64,
    /// Conservative hard threshold for legacy pool fallback.
    pub tau_pool: f64,
    /// Channel D: passive-only "recent activity" fallback. When the query looks
    /// like a progress/recency question (or no other layer matched), recent pool
    /// items that share at least `recent_min_overlap` query tokens are eligible
    /// even though their tokens are not rare. 0 duration disables the channel.
    pub recent_window_days: u64,
    /// Minimum number of lexical overlaps for Channel D (default 1).
    pub recent_min_overlap: usize,
    /// Minimum share of the query's non-stopword tokens that must match (default 0.34).
    pub recent_min_coverage: f64,
    /// Score assigned to a Channel D hit (must be >= tau_pool to pass).
    pub recent_score_floor: f64,
    /// Extra intent words that mark a recency/progress question (comma separated).
    pub recent_intent_words: String,
    /// Weight assigned to explicit cue matches in episodic scoring.
    pub w_cue: f64,
    /// Semantic-only bypass threshold for episodic items without cue overlap.
    pub episodic_semantic_solo_threshold: f64,
    /// Semantic-only bypass threshold for static items without lexical confirmation.
    pub static_semantic_solo_threshold: f64,
    /// Passive static semantic floor, calibrated per embedding model (legacy default .65).
    pub static_semantic_floor: f64,
    /// Number of recent turns during which an injected item receives a cooldown penalty.
    pub cooldown_turns: usize,
    /// Score multiplier applied to items inside the cooldown window.
    pub cooldown_penalty: f64,
    /// TTL (seconds) for in-memory sliding context and cooldown ring buffers.
    pub session_state_ttl_sec: u64,
    /// Maximum number of active event anchors sent with an Extract task claim.
    pub extract_active_events_limit: usize,
    /// Optional path to a deployer-provided stopword file (one term per line).
    pub extra_stopwords_path: String,
    /// Optional host-specific patterns stripped before encoding and tokenization.
    pub strip_patterns: Vec<String>,
}

impl Default for RecallConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_paste_chars: 600,
            sliding_alpha: 0.78,
            boundary_cos_threshold: 0.42,
            max_df_ratio: 0.05,
            ultra_rare_df_ratio: 0.006,
            ultra_rare_min_df: 5,
            work_quota: 2,
            episodic_quota: 1,
            tau_episodic: 0.66,
            tau_static: 0.68,
            tau_pool: 0.72,
            recent_window_days: 14,
            recent_min_overlap: 1,
            recent_min_coverage: 0.34,
            recent_score_floor: 0.72,
            recent_intent_words: String::new(),
            w_cue: 0.45,
            episodic_semantic_solo_threshold: 0.75,
            static_semantic_solo_threshold: 0.78,
            static_semantic_floor: 0.65,
            cooldown_turns: 6,
            cooldown_penalty: 0.20,
            session_state_ttl_sec: 7200,
            extract_active_events_limit: 20,
            extra_stopwords_path: String::new(),
            strip_patterns: Vec::new(),
        }
    }
}

impl RecallConfig {
    /// Dynamic upper bound for channel C ultra-rare document frequency.
    pub fn ultra_rare_max_df(&self, doc_count: usize) -> usize {
        let ratio_cap = (doc_count as f64 * self.ultra_rare_df_ratio.max(0.0)).floor() as usize;
        self.ultra_rare_min_df.max(ratio_cap)
    }

    /// Parse from a JSON object, accepting both camelCase and snake_case keys.
    pub fn from_value(v: &Value) -> Self {
        let mut c = Self::default();
        let Some(o) = v.as_object() else {
            return c;
        };

        let get_bool = |a: &str, b: &str| o.get(a).or_else(|| o.get(b)).and_then(Value::as_bool);
        let get_f64 = |a: &str, b: &str| {
            o.get(a)
                .or_else(|| o.get(b))
                .and_then(Value::as_f64)
                .filter(|x| x.is_finite())
        };
        let get_usize = |a: &str, b: &str| {
            o.get(a)
                .or_else(|| o.get(b))
                .and_then(Value::as_u64)
                .map(|x| x as usize)
        };
        let get_u64 = |a: &str, b: &str| o.get(a).or_else(|| o.get(b)).and_then(Value::as_u64);
        let get_str = |a: &str, b: &str| {
            o.get(a)
                .or_else(|| o.get(b))
                .and_then(Value::as_str)
                .map(str::to_string)
        };

        if let Some(x) = get_bool("enabled", "enabled") {
            c.enabled = x;
        }
        if let Some(x) = get_usize("maxPasteChars", "max_paste_chars") {
            c.max_paste_chars = x;
        }
        if let Some(x) = get_f64("slidingAlpha", "sliding_alpha") {
            c.sliding_alpha = x.clamp(0.0, 1.0);
        }
        if let Some(x) = get_f64("boundaryCosThreshold", "boundary_cos_threshold") {
            c.boundary_cos_threshold = x.clamp(-1.0, 1.0);
        }
        if let Some(x) = get_f64("maxDfRatio", "max_df_ratio") {
            c.max_df_ratio = x.clamp(0.0, 1.0);
        }
        if let Some(x) = get_f64("ultraRareDfRatio", "ultra_rare_df_ratio") {
            c.ultra_rare_df_ratio = x.clamp(0.0, 1.0);
        }
        if let Some(x) = get_usize("ultraRareMinDf", "ultra_rare_min_df") {
            c.ultra_rare_min_df = x;
        }
        if let Some(x) = get_usize("workQuota", "work_quota") {
            c.work_quota = x;
        }
        if let Some(x) = get_usize("episodicQuota", "episodic_quota") {
            c.episodic_quota = x;
        }
        if let Some(x) = get_f64("tauEpisodic", "tau_episodic") {
            c.tau_episodic = x.clamp(0.0, 1.0);
        }
        if let Some(x) = get_f64("tauStatic", "tau_static") {
            c.tau_static = x.clamp(0.0, 1.0);
        }
        if let Some(x) = get_f64("tauPool", "tau_pool") {
            c.tau_pool = x.clamp(0.0, 1.0);
        }
        if let Some(x) = get_u64("recentWindowDays", "recent_window_days") {
            c.recent_window_days = x;
        }
        if let Some(x) = get_usize("recentMinOverlap", "recent_min_overlap") {
            c.recent_min_overlap = x.max(1);
        }
        if let Some(x) = get_f64("recentMinCoverage", "recent_min_coverage") {
            c.recent_min_coverage = x.clamp(0.0, 1.0);
        }
        if let Some(x) = get_f64("recentScoreFloor", "recent_score_floor") {
            c.recent_score_floor = x.clamp(0.0, 1.0);
        }
        if let Some(x) = get_str("recentIntentWords", "recent_intent_words") {
            c.recent_intent_words = x;
        }
        if let Some(x) = get_f64("wCue", "w_cue") {
            c.w_cue = x.clamp(0.0, 1.0);
        }
        if let Some(x) = get_f64(
            "episodicSemanticSoloThreshold",
            "episodic_semantic_solo_threshold",
        ) {
            c.episodic_semantic_solo_threshold = x.clamp(0.0, 1.0);
        }
        if let Some(x) = get_f64(
            "staticSemanticSoloThreshold",
            "static_semantic_solo_threshold",
        ) {
            c.static_semantic_solo_threshold = x.clamp(0.0, 1.0);
        }
        if let Some(x)=get_f64("staticSemanticFloor","static_semantic_floor") {c.static_semantic_floor=x.clamp(0.45,1.0);}
        if let Some(x) = get_usize("cooldownTurns", "cooldown_turns") {
            c.cooldown_turns = x;
        }
        if let Some(x) = get_f64("cooldownPenalty", "cooldown_penalty") {
            c.cooldown_penalty = x.clamp(0.0, 1.0);
        }
        if let Some(x) = get_u64("sessionStateTtlSec", "session_state_ttl_sec") {
            c.session_state_ttl_sec = x;
        }
        if let Some(x) = get_usize("extractActiveEventsLimit", "extract_active_events_limit") {
            c.extract_active_events_limit = x;
        }
        if let Some(x) = get_str("extraStopwordsPath", "extra_stopwords_path") {
            c.extra_stopwords_path = x;
        }
        if let Some(arr) = o
            .get("stripPatterns")
            .or_else(|| o.get("strip_patterns"))
            .and_then(Value::as_array)
        {
            c.strip_patterns = arr
                .iter()
                .filter_map(Value::as_str)
                .map(|s| s.to_string())
                .collect();
        }
        c
    }

    /// Load `recall-config.json` from `dir`, falling back to defaults if absent or invalid.
    pub fn load_from_dir(dir: &Path) -> Self {
        let path = dir.join("recall-config.json");
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(v) = serde_json::from_str::<Value>(&raw) else {
            return Self::default();
        };
        Self::from_value(&v)
    }
}

fn push_stopword(set: &mut BTreeSet<String>, raw: &str) {
    let cleaned = raw.trim().to_lowercase();
    if !cleaned.is_empty() {
        set.insert(cleaned);
    }
}

fn extract_member_entry_terms(set: &mut BTreeSet<String>, val: &Value) {
    let Some(obj) = val.as_object() else {
        return;
    };
    for key in ["id", "name", "nick"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            push_stopword(set, s);
        }
    }
}

fn read_optional_file(path: &Path) -> Option<String> {
    match fs::read_to_string(path) {
        Ok(raw) => Some(raw),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            eprintln!("recall_config: failed to read {}: {e}", path.display());
            None
        }
    }
}

fn read_optional_json(path: &Path) -> Option<Value> {
    let raw = read_optional_file(path)?;
    match serde_json::from_str::<Value>(&raw) {
        Ok(v) => Some(v),
        Err(e) => {
            eprintln!("recall_config: invalid JSON in {}: {e}", path.display());
            None
        }
    }
}

/// Load dynamic member and address stopwords from all 4 runtime data sources:
/// 1. `<data_root>/office/address.json` -> `term` (via `console_shared::address::address_label`)
/// 2. `<data_root>/desktop/member-profiles.json` -> `[<id>].nick`
/// 3. `<data_root>/control/agents.json` -> `agents[*].id`, `agents[*].nick` (via `ControlStore::load_agents`)
/// 4. `<data_root>/office/members.json` -> `members[*].id`, `name`, `nick`
///    (tolerates `{ "members": {...} }`, `{ "members": [...] }`, top-level array, and legacy flat map)
pub fn load_dynamic_stopwords(
    data_root: &Path,
    extra_stopwords_path: Option<&str>,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();

    // 1. office/address.json -> term (reuse shared helper)
    let address_path = data_root.join("office").join("address.json");
    let _ = read_optional_json(&address_path);
    let addr = address_label(data_root);
    push_stopword(&mut out, &addr);

    // 2. desktop/member-profiles.json -> [<id>].nick
    let profiles_path = data_root.join("desktop").join("member-profiles.json");
    if let Some(Value::Object(map)) = read_optional_json(&profiles_path) {
        for (_id, entry) in map {
            if let Some(nick) = entry.get("nick").and_then(Value::as_str) {
                push_stopword(&mut out, nick);
            }
        }
    }

    // 3. control/agents.json -> agents[*].id, agents[*].nick (reuse ControlStore::load_agents)
    let store = ControlStore::new(data_root);
    let loaded_agents = store.load_agents();
    for (key, rec) in loaded_agents {
        push_stopword(&mut out, &key);
        push_stopword(&mut out, &rec.id);
        push_stopword(&mut out, &rec.nick);
    }
    // Also tolerate array-shaped `{ "agents": [{ "id", "nick", "name"? }] }` payloads.
    let agents_path = data_root.join("control").join("agents.json");
    if let Some(val) = read_optional_json(&agents_path) {
        if let Some(arr) = val.get("agents").and_then(Value::as_array) {
            for entry in arr {
                extract_member_entry_terms(&mut out, entry);
            }
        }
    }

    // 4. office/members.json -> members[*].id, name, nick
    let members_path = data_root.join("office").join("members.json");
    if let Some(val) = read_optional_json(&members_path) {
        if let Some(inner) = val.get("members") {
            match inner {
                Value::Object(map) => {
                    for (k, entry) in map {
                        push_stopword(&mut out, k);
                        extract_member_entry_terms(&mut out, entry);
                    }
                }
                Value::Array(arr) => {
                    for entry in arr {
                        extract_member_entry_terms(&mut out, entry);
                    }
                }
                _ => {}
            }
        } else if let Some(arr) = val.as_array() {
            for entry in arr {
                extract_member_entry_terms(&mut out, entry);
            }
        } else if let Some(map) = val.as_object() {
            // Legacy flat map shape: { "<id>": { id?, name?, nick? } }
            for (k, entry) in map {
                if k == "savedAt" {
                    continue;
                }
                push_stopword(&mut out, k);
                extract_member_entry_terms(&mut out, entry);
            }
        }
    }

    // Optional deployer-provided extra stopword file (one term per line; '#' comments ignored).
    if let Some(path_str) = extra_stopwords_path.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(raw) = read_optional_file(Path::new(path_str)) {
            for line in raw.lines() {
                let t = line.trim();
                if t.is_empty() || t.starts_with('#') {
                    continue;
                }
                push_stopword(&mut out, t);
            }
        }
    }

    out
}

/// Remove XML-like `<image ...>` tags (case-insensitive) without external regex crates.
fn strip_image_tags(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find("<image") {
        let start = cursor + rel;
        let after_tag = start + "<image".len();
        let valid_boundary = input[after_tag..]
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_whitespace() || ch == '>' || ch == '/');
        if !valid_boundary {
            out.push_str(&input[cursor..after_tag]);
            cursor = after_tag;
            continue;
        }
        out.push_str(&input[cursor..start]);
        let mut in_quote: Option<char> = None;
        let mut end = None;
        for (off, ch) in input[after_tag..].char_indices() {
            match in_quote {
                Some(q) if ch == q => in_quote = None,
                Some(_) => {}
                None if ch == '"' || ch == '\'' => in_quote = Some(ch),
                None if ch == '>' => {
                    end = Some(after_tag + off + ch.len_utf8());
                    break;
                }
                None => {}
            }
        }
        match end {
            Some(next) => {
                out.push(' ');
                cursor = next;
            }
            None => {
                cursor = input.len();
                break;
            }
        }
    }
    out.push_str(&input[cursor..]);
    out
}

fn is_path_like_token(token: &str) -> bool {
    let trimmed =
        token.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | '(' | ')' | '[' | ']'));
    if trimmed.is_empty() {
        return false;
    }
    let bytes = trimmed.as_bytes();
    // Windows absolute path, e.g. C:\dir\file.png or D:/dir/file.txt
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
    {
        return true;
    }
    let sep_count = trimmed.chars().filter(|&c| c == '/' || c == '\\').count();
    if sep_count >= 2 {
        return true;
    }
    if sep_count == 1 && !trimmed.contains("://") {
        if let Some(dot) = trimmed.rfind('.') {
            let last_sep = trimmed.rfind(|c| c == '/' || c == '\\').unwrap_or(0);
            if dot > last_sep + 1 {
                let ext = &trimmed[dot + 1..];
                if !ext.is_empty()
                    && ext.len() <= 8
                    && ext.chars().all(|c| c.is_ascii_alphanumeric())
                {
                    return true;
                }
            }
        }
    }
    false
}

/// Apply one configurable strip pattern:
/// - If it contains `.*` or `...`, strips any span starting with prefix and ending with suffix.
/// - Otherwise performs case-insensitive literal substring removal.
fn apply_strip_pattern(input: &str, pattern: &str) -> String {
    let pat = pattern.trim();
    if pat.is_empty() {
        return input.to_string();
    }
    let wildcard = if pat.contains(".*") {
        Some(".*")
    } else if pat.contains("...") {
        Some("...")
    } else {
        None
    };

    if let Some(sep) = wildcard {
        let mut parts = pat.splitn(2, sep);
        let prefix = parts.next().unwrap_or("");
        let suffix = parts.next().unwrap_or("");
        if prefix.is_empty() || suffix.is_empty() {
            return input.to_string();
        }
        let lower_input = input.to_lowercase();
        let lower_pre = prefix.to_lowercase();
        let lower_suf = suffix.to_lowercase();
        let mut out = String::with_capacity(input.len());
        let mut cursor = 0usize;
        while let Some(rel) = lower_input[cursor..].find(&lower_pre) {
            let start = cursor + rel;
            let after_pre = start + lower_pre.len();
            if let Some(suf_rel) = lower_input[after_pre..].find(&lower_suf) {
                out.push_str(&input[cursor..start]);
                out.push(' ');
                cursor = after_pre + suf_rel + lower_suf.len();
            } else {
                out.push_str(&input[cursor..]);
                return out;
            }
        }
        out.push_str(&input[cursor..]);
        return out;
    }

    let lower_input = input.to_lowercase();
    let lower_pat = pat.to_lowercase();
    if !lower_input.contains(&lower_pat) {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    while let Some(rel) = lower_input[cursor..].find(&lower_pat) {
        let start = cursor + rel;
        out.push_str(&input[cursor..start]);
        out.push(' ');
        cursor = start + lower_pat.len();
    }
    out.push_str(&input[cursor..]);
    out
}

/// Clean user text before encoding and tokenization:
/// 1. Applies caller-configured `strip_patterns`.
/// 2. Strips `<image ...>` attachment tags.
/// 3. Drops path-like tokens (Windows/Unix absolute paths and multi-segment paths).
/// 4. Collapses repeated whitespace.
pub fn clean_input_for_recall(input: &str, strip_patterns: &[String]) -> String {
    let mut s = input.to_string();
    for pat in strip_patterns {
        s = apply_strip_pattern(&s, pat);
    }
    s = strip_image_tags(&s);
    let kept: Vec<&str> = s
        .split_whitespace()
        .filter(|tok| !is_path_like_token(tok))
        .collect();
    kept.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn recall_config_defaults_and_dynamic_ultra_rare() {
        let cfg = RecallConfig::default();
        assert!(!cfg.enabled);
        assert_eq!(cfg.max_paste_chars, 600);
        assert_eq!(cfg.ultra_rare_min_df, 5);
        assert_eq!(cfg.session_state_ttl_sec, 7200);
        assert_eq!(cfg.ultra_rare_max_df(100), 5);
        assert_eq!(cfg.ultra_rare_max_df(1000), 6);
        assert_eq!(cfg.ultra_rare_max_df(2000), 12);
    }

    #[test]
    fn load_dynamic_stopwords_all_four_sources_and_formats() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("office")).unwrap();
        fs::create_dir_all(root.join("desktop")).unwrap();
        fs::create_dir_all(root.join("control")).unwrap();

        fs::write(
            root.join("office/address.json"),
            json!({ "term": "Boss" }).to_string(),
        )
        .unwrap();
        fs::write(
            root.join("desktop/member-profiles.json"),
            json!({ "alpha": { "nick": "AlphaNick" } }).to_string(),
        )
        .unwrap();
        fs::write(
            root.join("control/agents.json"),
            json!({
                "agents": {
                    "beta": { "id": "beta", "nick": "BetaNick", "hostName": "BetaHost" }
                }
            })
            .to_string(),
        )
        .unwrap();

        fs::write(
            root.join("office/members.json"),
            json!({
                "members": {
                    "gamma": { "id": "gamma", "name": "GammaName", "nick": "GammaNick" }
                }
            })
            .to_string(),
        )
        .unwrap();
        let sw = load_dynamic_stopwords(root, None);
        for expected in [
            "boss",
            "alphanick",
            "beta",
            "betanick",
            "gamma",
            "gammaname",
            "gammanick",
        ] {
            assert!(sw.contains(expected), "missing {expected} in {sw:?}");
        }

        fs::write(
            root.join("office/members.json"),
            json!([{ "id": "delta", "name": "DeltaName", "nick": "DeltaNick" }]).to_string(),
        )
        .unwrap();
        let sw_arr = load_dynamic_stopwords(root, None);
        for expected in ["delta", "deltaname", "deltanick"] {
            assert!(sw_arr.contains(expected), "missing {expected} in {sw_arr:?}");
        }

        fs::write(
            root.join("office/members.json"),
            json!({
                "epsilon": { "id": "epsilon", "name": "EpsName", "nick": "EpsNick" }
            })
            .to_string(),
        )
        .unwrap();
        let sw_flat = load_dynamic_stopwords(root, None);
        for expected in ["epsilon", "epsname", "epsnick"] {
            assert!(sw_flat.contains(expected), "missing {expected} in {sw_flat:?}");
        }
    }

    #[test]
    fn clean_input_strips_image_tags_paths_and_custom_patterns() {
        let raw = r#"请看 <image name="shot.png" path="D:\tmp\captures\shot.png"> 还有 /var/log/app/error.log [block]ignored[/block] 这个问题"#;
        let cleaned = clean_input_for_recall(raw, &["[block].*[/block]".to_string()]);
        assert_eq!(cleaned, "请看 还有 这个问题");
    }

    #[test]
    fn from_value_clamps_thresholds_and_ignores_non_finite() {
        let cfg = RecallConfig::from_value(&json!({
            "tauEpisodic": 1.5,
            "tauStatic": -0.25,
            "tauPool": 2.0,
            "episodicSemanticSoloThreshold": -1.0,
            "staticSemanticSoloThreshold": 1.2
        }));
        assert_eq!(cfg.tau_episodic, 1.0);
        assert_eq!(cfg.tau_static, 0.0);
        assert_eq!(cfg.tau_pool, 1.0);
        assert_eq!(cfg.episodic_semantic_solo_threshold, 0.0);
        assert_eq!(cfg.static_semantic_solo_threshold, 1.0);

        let fallback = RecallConfig::from_value(&json!({
            "tauEpisodic": "NaN",
            "tauStatic": null,
            "tauPool": "Infinity"
        }));
        let defaults = RecallConfig::default();
        assert_eq!(fallback.tau_episodic, defaults.tau_episodic);
        assert_eq!(fallback.tau_static, defaults.tau_static);
        assert_eq!(fallback.tau_pool, defaults.tau_pool);
    }
}
