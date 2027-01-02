//! Lane 1 (RC-02 full closure): Complete auto-recall pipeline with
//! - Input cleaning & short-reply/noise detection
//! - Sliding context vector (CMR + EST boundary reset) & topic switching
//! - Reference channel quotas (Transcript 1 / Short-Term 2 / Long-Term 3 / Episodic 2) with dynamic borrowing
//! - 8-item / 1000-char (including frame overhead) budget & no padding ("不凑数")
//! - Deduplication & 6-turn cooldown
//! - Topic/Event candidate discovery & recent life / shared experience / cross-session cue support
//! - Transcript channel timeout isolation (drops only transcript channel, other channels borrow slot)
//! - Visibility enforced before ranking/formatting.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use console_memory_v2::recall_ext::{cosine_similarity, normalize_vector, offline_text_vector};
use console_memory_v2::{MemoryError, MemoryStore, Result};
use rusqlite::params;

use crate::lane1_topic_event::expand_candidates_by_topics_and_events;
use crate::lane1_transcript_search::{
    transcript_search, TranscriptSearchRequest, DEFAULT_TRANSCRIPT_TIMEOUT_MS,
};
use crate::lane1_vector_model::{query_unified_vector, VectorBackendKind, VectorEncoder};

pub const DEFAULT_FULL_RECALL_LIMIT: usize = 8;
pub const DEFAULT_FULL_RECALL_MAX_CHARS: usize = 1000;
pub const DEFAULT_FULL_RECALL_COOLDOWN_TURNS: u64 = 6;
pub const DEFAULT_SLIDING_ALPHA: f64 = 0.65;
pub const DEFAULT_TOPIC_SWITCH_THRESHOLD: f64 = 0.35;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RecallChannel {
    Transcript,
    ShortTerm,
    LongTerm,
    Episodic,
}

impl RecallChannel {
    pub fn label(self) -> &'static str {
        match self {
            RecallChannel::Transcript => "原话",
            RecallChannel::ShortTerm => "短期",
            RecallChannel::LongTerm => "长期",
            RecallChannel::Episodic => "情景",
        }
    }
}

/// Reference quotas: Transcript 1, Short-Term 2, Long-Term 3, Episodic 2 (sum = 8), with dynamic borrowing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelQuotas {
    pub transcript: usize,
    pub short_term: usize,
    pub long_term: usize,
    pub episodic: usize,
}

impl Default for ChannelQuotas {
    fn default() -> Self {
        Self {
            transcript: 1,
            short_term: 2,
            long_term: 3,
            episodic: 2,
        }
    }
}

impl ChannelQuotas {
    pub fn for_channel(&self, ch: RecallChannel) -> usize {
        match ch {
            RecallChannel::Transcript => self.transcript,
            RecallChannel::ShortTerm => self.short_term,
            RecallChannel::LongTerm => self.long_term,
            RecallChannel::Episodic => self.episodic,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CleanedQuery {
    pub cleaned_text: String,
    pub tokens: Vec<String>,
    pub is_noise: bool,
}

const NOISE_REPLIES: &[&str] = &[
    "ok", "okay", "yes", "no", "yep", "nope", "sure", "thanks", "thx", "ty", "good", "nice",
    "cool", "great", "hi", "hello", "hey", "好的", "好", "嗯", "嗯嗯", "哦", "哦哦", "收到",
    "明白", "知道了", "谢谢", "感谢", "哈哈", "哈哈哈", "行", "可以", "没问题", "赞", "加油",
];

const STOPWORDS: &[&str] = &[
    "the", "and", "for", "that", "this", "with", "from", "have", "what", "when", "where",
    "的", "了", "吗", "呢", "吧", "啊", "呀", "在", "是", "有", "和", "就", "都", "也", "把",
];

/// Input cleaning: strips recall frames, code fences, URLs, excessive whitespace;
/// detects short replies/noise and extracts ASCII technical tokens + CJK 2-grams.
pub fn clean_recall_input(raw: &str) -> CleanedQuery {
    let mut s = raw.to_string();
    // Strip injected recall frames
    for (open, close) in [
        ("[记忆召回]", "[/记忆召回]"),
        ("<memory_recall>", "</memory_recall>"),
    ] {
        while let Some(start) = s.find(open) {
            if let Some(end_rel) = s[start..].find(close) {
                s.replace_range(start..start + end_rel + close.len(), " ");
            } else {
                s.replace_range(start.., " ");
                break;
            }
        }
    }
    // Strip fenced code blocks
    while let Some(start) = s.find("```") {
        let rest = &s[start + 3..];
        if let Some(end_rel) = rest.find("```") {
            s.replace_range(start..start + 3 + end_rel + 3, " ");
        } else {
            s.replace_range(start.., " ");
            break;
        }
    }
    // Strip URLs
    let cleaned_words: Vec<&str> = s
        .split_whitespace()
        .filter(|w| !w.starts_with("http://") && !w.starts_with("https://"))
        .collect();
    let cleaned_text = cleaned_words.join(" ").trim().to_string();

    let stripped_punct: String = cleaned_text
        .chars()
        .filter(|c| c.is_alphanumeric() || is_cjk(*c) || c.is_whitespace())
        .collect();
    let norm = stripped_punct.trim().to_lowercase();

    let is_noise = norm.is_empty()
        || NOISE_REPLIES.iter().any(|n| *n == norm)
        || (norm.chars().count() <= 2 && !norm.chars().any(is_cjk));

    if is_noise {
        return CleanedQuery {
            cleaned_text,
            tokens: Vec::new(),
            is_noise: true,
        };
    }

    let tokens = tokenize_for_full_recall(&cleaned_text);
    CleanedQuery {
        cleaned_text,
        is_noise: tokens.is_empty(),
        tokens,
    }
}

pub fn tokenize_for_full_recall(text: &str) -> Vec<String> {
    let stop: BTreeSet<&str> = STOPWORDS.iter().copied().collect();
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();

    // ASCII tokens len >= 3
    let mut ascii_buf = String::new();
    let mut cjk_run: Vec<char> = Vec::new();

    let flush_ascii = |buf: &mut String, out: &mut Vec<String>, seen: &mut BTreeSet<String>| {
        if buf.len() >= 3 {
            let lower = buf.to_lowercase();
            if !stop.contains(lower.as_str()) && seen.insert(lower.clone()) {
                out.push(lower);
            }
        }
        buf.clear();
    };
    let flush_cjk = |run: &mut Vec<char>, out: &mut Vec<String>, seen: &mut BTreeSet<String>| {
        if run.len() >= 2 {
            // Also include full run if 2..=4 chars (useful for exact topic/name match)
            if run.len() <= 4 {
                let whole: String = run.iter().collect();
                if !stop.contains(whole.as_str()) && seen.insert(whole.clone()) {
                    out.push(whole);
                }
            }
            for w in run.windows(2) {
                let bi: String = w.iter().collect();
                if !stop.contains(bi.as_str()) && seen.insert(bi.clone()) {
                    out.push(bi);
                }
            }
        }
        run.clear();
    };

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            flush_cjk(&mut cjk_run, &mut out, &mut seen);
            ascii_buf.push(ch);
        } else if is_cjk(ch) {
            flush_ascii(&mut ascii_buf, &mut out, &mut seen);
            cjk_run.push(ch);
        } else {
            flush_ascii(&mut ascii_buf, &mut out, &mut seen);
            flush_cjk(&mut cjk_run, &mut out, &mut seen);
        }
    }
    flush_ascii(&mut ascii_buf, &mut out, &mut seen);
    flush_cjk(&mut cjk_run, &mut out, &mut seen);
    out
}

/// Per-session state tracking sliding context vector, topic switch detection, and 6-turn cooldown.
#[derive(Debug, Clone, Default)]
pub struct RecallSessionState {
    pub turn_counter: u64,
    pub sliding_vec: Option<Vec<f64>>,
    pub last_recalled_turn: HashMap<String, u64>,
}

impl RecallSessionState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Update sliding context with CMR + EST boundary reset.
    /// Returns `(effective_context_vec, topic_switched)`.
    pub fn update_sliding_context(
        &mut self,
        curr_vec: &[f64],
        alpha: f64,
        topic_switch_threshold: f64,
    ) -> Result<(Vec<f64>, bool)> {
        let curr_norm = normalize_vector(curr_vec)?;
        let Some(prev) = &self.sliding_vec else {
            self.sliding_vec = Some(curr_norm.clone());
            return Ok((curr_norm, false));
        };
        if prev.len() != curr_norm.len() {
            self.sliding_vec = Some(curr_norm.clone());
            return Ok((curr_norm, true));
        }
        let sim = cosine_similarity(prev, &curr_norm)?;
        if sim < topic_switch_threshold {
            // EST boundary reset: topic switched!
            self.sliding_vec = Some(curr_norm.clone());
            return Ok((curr_norm, true));
        }
        let a = alpha.clamp(0.0, 1.0);
        let b = 1.0 - a;
        let blended: Vec<f64> = curr_norm
            .iter()
            .zip(prev.iter())
            .map(|(c, p)| a * c + b * p)
            .collect();
        let next = normalize_vector(&blended)?;
        self.sliding_vec = Some(next.clone());
        Ok((next, false))
    }

    pub fn is_in_cooldown(&self, item_key: &str, cooldown_turns: u64) -> bool {
        let Some(&last_turn) = self.last_recalled_turn.get(item_key) else {
            return false;
        };
        self.turn_counter.saturating_sub(last_turn) < cooldown_turns
    }

    pub fn mark_recalled(&mut self, item_key: &str) {
        self.last_recalled_turn
            .insert(item_key.to_string(), self.turn_counter);
    }
}

#[derive(Debug, Clone)]
pub struct FullRecallRequest {
    pub caller_member: String,
    pub workspace: Option<String>,
    pub allowed_workspaces: Vec<String>,
    pub session_id: String,
    pub raw_input: String,
    pub emotion: Option<String>,
    pub max_items: usize,
    pub max_total_chars: usize,
    pub frame_overhead_chars: usize,
    pub cooldown_turns: u64,
    pub quotas: ChannelQuotas,
    pub min_relevance_score: f64,
    pub sliding_alpha: f64,
    pub topic_switch_threshold: f64,
    pub transcript_timeout_ms: u64,
    pub test_transcript_delay_per_row_ms: Option<u64>,
}

impl FullRecallRequest {
    pub fn new(
        caller_member: impl Into<String>,
        session_id: impl Into<String>,
        raw_input: impl Into<String>,
    ) -> Self {
        Self {
            caller_member: caller_member.into(),
            workspace: None,
            allowed_workspaces: Vec::new(),
            session_id: session_id.into(),
            raw_input: raw_input.into(),
            emotion: None,
            max_items: DEFAULT_FULL_RECALL_LIMIT,
            max_total_chars: DEFAULT_FULL_RECALL_MAX_CHARS,
            frame_overhead_chars: 48,
            cooldown_turns: DEFAULT_FULL_RECALL_COOLDOWN_TURNS,
            quotas: ChannelQuotas::default(),
            min_relevance_score: 0.15,
            sliding_alpha: DEFAULT_SLIDING_ALPHA,
            topic_switch_threshold: DEFAULT_TOPIC_SWITCH_THRESHOLD,
            transcript_timeout_ms: DEFAULT_TRANSCRIPT_TIMEOUT_MS,
            test_transcript_delay_per_row_ms: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct FullRecallHit {
    pub channel: RecallChannel,
    pub item_key: String,
    pub display_id: String,
    pub snippet: String,
    pub score: f64,
    pub borrowed_slot: bool,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct FullRecallOutcome {
    pub skipped_noise: bool,
    pub topic_switched: bool,
    pub transcript_channel_timed_out: bool,
    pub vector_backend: VectorBackendKind,
    pub cleaned_query: CleanedQuery,
    pub hits: Vec<FullRecallHit>,
    pub formatted_block: String,
    pub total_chars_with_frame: usize,
    pub per_channel_counts: BTreeMap<RecallChannel, usize>,
}

#[derive(Debug, Clone)]
struct ScoredCandidate {
    channel: RecallChannel,
    item_key: String,
    display_id: String,
    snippet: String,
    score: f64,
    reasons: Vec<String>,
}

/// Execute complete auto-recall pipeline for one turn.
/// `unified_encoder` is optional: when `Some((encoder, backend))`, uses unified vectors for LT Hot / Formal EP;
/// when `None`, transparently reports `VectorBackendKind::LexicalKeywordFallback` and degrades to keyword/lexical matching.
pub fn execute_full_recall(
    store: &MemoryStore,
    session: &mut RecallSessionState,
    req: &FullRecallRequest,
    unified_encoder: Option<(&dyn VectorEncoder, VectorBackendKind)>,
) -> Result<FullRecallOutcome> {
    if req.caller_member.trim().is_empty() {
        return Err(MemoryError::Forbidden(
            "full recall requires caller_member".into(),
        ));
    }
    if store.is_content_read_blocked() {
        return Err(MemoryError::ContentReadBlocked(
            "content reads are blocked".into(),
        ));
    }

    session.turn_counter = session.turn_counter.saturating_add(1);
    let cleaned = clean_recall_input(&req.raw_input);

    let vector_backend = match &unified_encoder {
        Some((_, kind)) => kind.clone(),
        None => VectorBackendKind::lexical_fallback("no local unified ONNX encoder supplied"),
    };

    if cleaned.is_noise {
        return Ok(FullRecallOutcome {
            skipped_noise: true,
            topic_switched: false,
            transcript_channel_timed_out: false,
            vector_backend,
            cleaned_query: cleaned,
            hits: Vec::new(),
            formatted_block: String::new(),
            total_chars_with_frame: 0,
            per_channel_counts: BTreeMap::new(),
        });
    }

    // 1. Sliding context & topic switch detection
    let lexical_q_vec = offline_text_vector(&cleaned.cleaned_text);
    let (_sliding_lexical, topic_switched) = session.update_sliding_context(
        &lexical_q_vec,
        req.sliding_alpha,
        req.topic_switch_threshold,
    )?;

    // Optional unified query vector (only for LT Hot & Formal EP)
    let unified_q_vec: Option<Vec<f64>> = match unified_encoder {
        Some((enc, _)) => {
            let v = enc.encode(&cleaned.cleaned_text)?;
            Some(normalize_vector(
                &v.into_iter().map(f64::from).collect::<Vec<_>>(),
            )?)
        }
        None => None,
    };

    let ws_refs: Vec<&str> = if !req.allowed_workspaces.is_empty() {
        req.allowed_workspaces.iter().map(|s| s.as_str()).collect()
    } else if let Some(ref w) = req.workspace {
        vec![w.as_str()]
    } else {
        Vec::new()
    };

    // 2. Topic & Event candidate expansion (visibility enforced inside)
    let te_boosts = expand_candidates_by_topics_and_events(
        store,
        &cleaned.cleaned_text,
        &cleaned.tokens,
        &req.caller_member,
        &ws_refs,
    )?;

    let mut by_channel: BTreeMap<RecallChannel, Vec<ScoredCandidate>> = BTreeMap::new();
    for ch in [
        RecallChannel::Transcript,
        RecallChannel::ShortTerm,
        RecallChannel::LongTerm,
        RecallChannel::Episodic,
    ] {
        by_channel.insert(ch, Vec::new());
    }

    // 3. Channel A: Transcript (strictly non-vectorized, bounded timeout; timeout drops ONLY this channel)
    let mut tx_req = TranscriptSearchRequest::new(&req.caller_member);
    tx_req.allowed_workspaces = ws_refs.iter().map(|s| s.to_string()).collect();
    tx_req.workspace = req.workspace.clone();
    tx_req.keywords = cleaned.tokens.clone();
    tx_req.limit = req.max_items.max(4);
    tx_req.timeout_ms = req.transcript_timeout_ms;
    tx_req.test_simulated_delay_per_row_ms = req.test_transcript_delay_per_row_ms;
    // Filter cooldown entries before the transcript channel applies its limit.
    tx_req.excluded_internal_ids = session
        .last_recalled_turn
        .keys()
        .filter(|key| session.is_in_cooldown(key, req.cooldown_turns))
        .filter_map(|key| key.strip_prefix("TX:")?.parse::<i64>().ok())
        .collect();

    let tx_outcome = transcript_search(store, &tx_req)?;
    let transcript_channel_timed_out = tx_outcome.timed_out;
    if !tx_outcome.timed_out {
        for hit in tx_outcome.hits {
            let key = format!("TX:{}", hit.internal_id);
            if session.is_in_cooldown(&key, req.cooldown_turns) {
                continue;
            }
            let kw_ratio = hit.matched_keywords.len() as f64 / cleaned.tokens.len().max(1) as f64;
            let mut score = 0.25 + 0.65 * kw_ratio;
            let mut reasons = vec![format!("tx_kw:{}", hit.matched_keywords.join(","))];
            if !hit.session_id.is_empty() && hit.session_id != req.session_id {
                score += 0.08;
                reasons.push("cross_session_cue".to_string());
            }
            if score >= req.min_relevance_score {
                by_channel
                    .get_mut(&RecallChannel::Transcript)
                    .unwrap()
                    .push(ScoredCandidate {
                        channel: RecallChannel::Transcript,
                        item_key: key,
                        display_id: hit.display_id,
                        snippet: trim_snippet(&hit.body, 80),
                        score,
                        reasons,
                    });
            }
        }
    }

    // Emotion only contributes to already relevant, visible memory candidates.
    let emotion_scores = console_memory_v2::recall_ext::full_recall_emotion_scores(
        store,
        &console_memory_v2::recall_ext::RecallScope::new(req.caller_member.clone(), req.workspace.as_deref()),
        req.emotion.as_deref(),
    )?;
    // 4. Channels B/C/D: ST, LT (Hot + Cold lexical), Formal EP
    let mut stmt = store.core().prepare(
        "SELECT co.internal_id, co.display_id, co.prefix, COALESCE(co.body, ''), co.heat,
                COALESCE(mls.member, ''), COALESCE(mls.workspace, '')
         FROM content_objects co
         LEFT JOIN memory_layer_scope mls ON mls.object_internal_id = co.internal_id
         WHERE co.prefix IN ('ST', 'LT', 'EP')
           AND co.deleted = 0
           AND co.forgotten = 0
         ORDER BY co.internal_id ASC",
    )?;
    let obj_rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, f64>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, String>(6)?,
        ))
    })?;

    for row_res in obj_rows {
        let (id, display_id, prefix, body, _heat, owner, ws) = row_res?;
        if body.trim().is_empty() || console_memory_v2::st_semantic_guard::pending_st_semantic_review(store,id,None)? {
            continue;
        }
        // Visibility check FIRST
        let member_ok = owner == req.caller_member && owner!="shared";
        let ws_ok = ws.is_empty() || ws_refs.is_empty() || ws_refs.iter().any(|w| *w == ws);
        let shared_ok = owner=="shared" && console_memory_v2::recall_service_scope::shared_in_workspaces(store,id,&req.caller_member,&ws_refs)?;
        if ((!member_ok || !ws_ok) && !shared_ok) || !console_memory_v2::recall_service_scope::allow_object(store, id)? {
            continue;
        }
        // Check archive state if table exists
        if is_object_archived(store, id)? {
            continue;
        }

        let channel = match prefix.as_str() {
            "ST" => RecallChannel::ShortTerm,
            "LT" => RecallChannel::LongTerm,
            "EP" => RecallChannel::Episodic,
            _ => continue,
        };
        let key = format!("{prefix}:{id}");
        if session.is_in_cooldown(&key, req.cooldown_turns) {
            continue;
        }

        // Lexical token overlap
        let body_lower = body.to_lowercase();
        let matched_kw: Vec<&String> = cleaned
            .tokens
            .iter()
            .filter(|t| body_lower.contains(t.as_str()))
            .collect();
        let kw_score = matched_kw.len() as f64 / cleaned.tokens.len().max(1) as f64;

        let mut reasons = Vec::new();
        let mut score = kw_score * 0.75;
        if !matched_kw.is_empty() {
            reasons.push(format!("kw:{}", matched_kw.len()));
        }

        // Unified vector similarity ONLY for LT Hot and Formal EP when encoder + vector exist
        if matches!(channel, RecallChannel::LongTerm | RecallChannel::Episodic) {
            if let Some(ref qv) = unified_q_vec {
                if let Some(ov) = query_unified_vector(store, id)? {
                    if ov.len() == qv.len() {
                        let ov64: Vec<f64> = ov.into_iter().map(f64::from).collect();
                        let sim = cosine_similarity(qv, &ov64)?.max(0.0);
                        if sim > 0.0 {
                            score = score.max(sim * 0.85) + 0.15 * kw_score;
                            reasons.push(format!("unified_vec:{sim:.2}"));
                        }
                    }
                }
            }
        }

        // Topic/Event candidate discovery boost
        if let Some(te_tags) = te_boosts.get(&id) {
            score += 0.35;
            for tag in te_tags {
                reasons.push(tag.clone());
            }
        }

        // Recent life / shared experience cue boost (only when already relevant)
        if score >= req.min_relevance_score {
            if owner == "shared" {
                score += 0.05;
                reasons.push("shared_experience".to_string());
            }
            if contains_life_schedule_cue(&body_lower) {
                score += 0.05;
                reasons.push("recent_life_schedule".to_string());
            }

            if let Some(bonus) = emotion_scores.get(&id).filter(|v| **v > 0.0 && score > 0.0) {
                score += bonus;
                reasons.push("emotion_assist".to_string());
            }
            let snippet = match channel {
                RecallChannel::ShortTerm => trim_snippet(&body, 90),
                RecallChannel::LongTerm | RecallChannel::Episodic => extract_title_or_snippet(&body, 60),
                RecallChannel::Transcript => trim_snippet(&body, 80),
            };
            by_channel.get_mut(&channel).unwrap().push(ScoredCandidate {
                channel,
                item_key: key,
                display_id,
                snippet,
                score,
                reasons,
            });
        }
    }

    // Sort each channel descending by score, then display_id
    for list in by_channel.values_mut() {
        list.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.display_id.cmp(&b.display_id))
        });
    }

    // 5. Reference quota allocation + dynamic borrowing (never pads with irrelevant items)
    let mut selected: Vec<(ScoredCandidate, bool)> = Vec::new();
    let mut overflow_pool: Vec<ScoredCandidate> = Vec::new();
    let mut seen_keys = BTreeSet::new();

    for ch in [
        RecallChannel::Transcript,
        RecallChannel::ShortTerm,
        RecallChannel::LongTerm,
        RecallChannel::Episodic,
    ] {
        let quota = req.quotas.for_channel(ch);
        let list = by_channel.remove(&ch).unwrap_or_default();
        let mut taken = 0usize;
        for cand in list {
            if !seen_keys.insert(cand.item_key.clone()) {
                continue;
            }
            if taken < quota && selected.len() < req.max_items {
                selected.push((cand, false));
                taken += 1;
            } else {
                overflow_pool.push(cand);
            }
        }
    }

    // Dynamic borrowing: fill remaining slots (up to max_items) from best overflow candidates
    overflow_pool.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.display_id.cmp(&b.display_id))
    });
    for cand in overflow_pool {
        if selected.len() >= req.max_items {
            break;
        }
        selected.push((cand, true));
    }

    // 6. Character budget enforcement (including frame_overhead_chars <= max_total_chars)
    let mut hits = Vec::new();
    let mut lines = Vec::new();
    let mut used_chars = req.frame_overhead_chars;
    let mut per_channel_counts: BTreeMap<RecallChannel, usize> = BTreeMap::new();

    for (cand, borrowed) in selected {
        let idx = hits.len() + 1;
        let line = format!(
            "{idx}. [{}|{}] {}",
            cand.channel.label(),
            cand.display_id,
            cand.snippet
        );
        let add_chars = line.chars().count() + usize::from(!lines.is_empty());
        if used_chars + add_chars > req.max_total_chars {
            continue;
        }
        used_chars += add_chars;
        session.mark_recalled(&cand.item_key);
        *per_channel_counts.entry(cand.channel).or_insert(0) += 1;
        lines.push(line);
        hits.push(FullRecallHit {
            channel: cand.channel,
            item_key: cand.item_key,
            display_id: cand.display_id,
            snippet: cand.snippet,
            score: cand.score,
            borrowed_slot: borrowed,
            reasons: cand.reasons,
        });
    }

    let formatted_block = if lines.is_empty() {
        String::new()
    } else {
        format!("[记忆召回]\n{}\n[/记忆召回]", lines.join("\n"))
    };
    let total_chars_with_frame = if lines.is_empty() {
        0
    } else {
        used_chars
    };

    Ok(FullRecallOutcome {
        skipped_noise: false,
        topic_switched,
        transcript_channel_timed_out,
        vector_backend,
        cleaned_query: cleaned,
        hits,
        formatted_block,
        total_chars_with_frame,
        per_channel_counts,
    })
}

fn is_object_archived(store: &MemoryStore, object_internal_id: i64) -> Result<bool> {
    let exists: bool = store.core().query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='lane1_object_archive_state')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(false);
    }
    let archived: i64 = store.core().query_row(
        "SELECT COALESCE((SELECT archived FROM lane1_object_archive_state WHERE object_internal_id = ?1), 0)",
        params![object_internal_id],
        |r| r.get(0),
    )?;
    Ok(archived != 0)
}

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x30ff
            | 0x3400..=0x4dbf
            | 0x4e00..=0x9fff
            | 0xac00..=0xd7af
            | 0xf900..=0xfaff
            | 0x20000..=0x2fa1f
    )
}

fn contains_life_schedule_cue(lower: &str) -> bool {
    ["安排", "日程", "明天", "下周", "计划", "截止", "会议", "schedule", "deadline"]
        .iter()
        .any(|k| lower.contains(k))
}

fn trim_snippet(s: &str, max_chars: usize) -> String {
    let one_line = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = one_line.chars().count();
    if count <= max_chars {
        one_line
    } else {
        let mut out: String = one_line.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn extract_title_or_snippet(body: &str, max_chars: usize) -> String {
    let first_line = body.lines().next().unwrap_or(body).trim();
    if let Some((title, _)) = first_line.split_once('：') {
        if !title.trim().is_empty() && title.chars().count() <= max_chars {
            return title.trim().to_string();
        }
    }
    trim_snippet(first_line, max_chars)
}
