//! Lane 1 (RC-03): Active `transcript_search` tool.
//!
//! #160 Host/Recall §3 contract:
//! - "原话绝不向量化，按时间、关键词、成员、发言人、会话、工作区、ID、上下文查。
//!    主动原话工具 transcript_search；自动只查本人有权内容，限定范围与耗时，超时仅丢该通道。"

use std::time::{Duration, Instant};

use console_memory_v2::{MemoryError, MemoryStore, Result};
use rusqlite::{params, OptionalExtension};

pub const DEFAULT_TRANSCRIPT_SEARCH_LIMIT: usize = 20;
pub const MAX_TRANSCRIPT_SEARCH_LIMIT: usize = 100;
pub const DEFAULT_TRANSCRIPT_TIMEOUT_MS: u64 = 150;

#[derive(Debug, Clone)]
pub struct TranscriptSearchRequest {
    /// Caller identity — visibility is always enforced first!
    pub caller_member: String,
    /// Workspaces caller is authorized to read (empty workspace entries are treated as global/member-scoped).
    pub allowed_workspaces: Vec<String>,
    pub time_from_ms: Option<i64>,
    pub time_to_ms: Option<i64>,
    pub keywords: Vec<String>,
    pub member: Option<String>,
    pub speaker: Option<String>,
    pub session_id: Option<String>,
    pub workspace: Option<String>,
    /// Matches either `display_id` (e.g. TX-...) or numeric `internal_id`.
    pub entry_id: Option<String>,
    /// Number of surrounding visible entries in the same session to return before & after each hit.
    pub context_window: usize,
    pub limit: usize,
    pub timeout_ms: u64,
    /// Optional synthetic per-row delay (ms) used ONLY by deterministic timeout tests.
    pub test_simulated_delay_per_row_ms: Option<u64>,
    /// Internal transcript IDs excluded before the limit (auto-recall cooldown).
    pub(crate) excluded_internal_ids: std::collections::BTreeSet<i64>,
}

impl TranscriptSearchRequest {
    pub fn new(caller_member: impl Into<String>) -> Self {
        Self {
            caller_member: caller_member.into(),
            allowed_workspaces: Vec::new(),
            time_from_ms: None,
            time_to_ms: None,
            keywords: Vec::new(),
            member: None,
            speaker: None,
            session_id: None,
            workspace: None,
            entry_id: None,
            context_window: 0,
            limit: DEFAULT_TRANSCRIPT_SEARCH_LIMIT,
            timeout_ms: DEFAULT_TRANSCRIPT_TIMEOUT_MS,
            test_simulated_delay_per_row_ms: None,
            excluded_internal_ids: std::collections::BTreeSet::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptContextLine {
    pub internal_id: i64,
    pub display_id: String,
    pub speaker: String,
    pub body: String,
    pub event_time_ms: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct TranscriptHit {
    pub internal_id: i64,
    pub display_id: String,
    pub member: String,
    pub speaker: String,
    pub session_id: String,
    pub workspace: String,
    pub body: String,
    pub event_time_ms: Option<i64>,
    pub capture_mode: String,
    pub origin_classification: Option<String>,
    pub context_before: Vec<TranscriptContextLine>,
    pub context_after: Vec<TranscriptContextLine>,
    pub matched_keywords: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct TranscriptSearchOutcome {
    pub hits: Vec<TranscriptHit>,
    pub timed_out: bool,
    /// When `timed_out == true`, callers drop ONLY the transcript channel and keep other recall channels.
    pub dropped_channel_only: bool,
    pub scanned_rows: usize,
    pub elapsed_ms: u64,
    /// Explicitly false: transcripts are NEVER vectorized.
    pub used_vector_search: bool,
}

#[derive(Debug, Clone)]
struct RawTranscriptRow {
    internal_id: i64,
    display_id: String,
    body: String,
    event_time_ms: Option<i64>,
    capture_mode: String,
    origin_classification: Option<String>,
    source_label: Option<String>,
    member: String,
    workspace: String,
    session_id: String,
    role: String,
    source_status: String,
}

/// Verify invariant: transcript entries NEVER appear in any vector table.
pub fn assert_transcript_never_vectorized(store: &MemoryStore) -> Result<()> {
    for table in ["lane1_vectors", "lane1_unified_vectors"] {
        let exists: bool = store.core().query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            params![table],
            |r| r.get(0),
        )?;
        if exists {
            let count: i64 = store.core().query_row(
                &format!(
                    "SELECT COUNT(*) FROM {table} v
                     JOIN content_objects co ON co.internal_id = v.object_internal_id
                     WHERE co.prefix = 'TX'"
                ),
                [],
                |r| r.get(0),
            )?;
            if count > 0 {
                return Err(MemoryError::Conflict(format!(
                    "invariant violation: {count} transcript entries found in {table}"
                )));
            }
        }
    }
    Ok(())
}

/// Execute active `transcript_search` over `transcript.db` (strictly non-vectorized).
/// Enforces visibility first, supports all #160 filters + context window, and respects `timeout_ms`.
pub fn transcript_search(
    store: &MemoryStore,
    req: &TranscriptSearchRequest,
) -> Result<TranscriptSearchOutcome> {
    if req.caller_member.trim().is_empty() {
        return Err(MemoryError::Forbidden(
            "transcript_search requires a non-empty caller_member".into(),
        ));
    }
    if store.is_content_read_blocked() {
        return Err(MemoryError::ContentReadBlocked(
            "content reads are blocked by tombstone/recovery gate".into(),
        ));
    }
    assert_transcript_never_vectorized(store)?;

    let start = Instant::now();
    let deadline = Duration::from_millis(req.timeout_ms.max(1));
    let limit = req.limit.clamp(1, MAX_TRANSCRIPT_SEARCH_LIMIT);

    // Fetch candidate rows joined with formal_capture_sources (if present)
    let mut stmt = store.transcript().prepare(
        "SELECT te.internal_id,
                COALESCE(te.display_id, ''),
                COALESCE(te.body, ''),
                COALESCE(te.event_time_ms, te.created_at_ms),
                te.capture_mode,
                te.origin_classification,
                te.source_label,
                COALESCE(fcs.member, ''),
                COALESCE(fcs.workspace, ''),
                COALESCE(fcs.session_id, ''),
                COALESCE(fcs.role, COALESCE(te.source_label, '')),
                COALESCE(fcs.source_status, 'active')
         FROM transcript_entries te
         LEFT JOIN formal_capture_sources fcs ON fcs.transcript_internal_id = te.internal_id
         WHERE te.forgotten = 0
         ORDER BY COALESCE(te.event_time_ms, te.created_at_ms, 0) DESC, te.internal_id DESC",
    )?;

    let rows_iter = stmt.query_map([], |r| {
        Ok(RawTranscriptRow {
            internal_id: r.get(0)?,
            display_id: r.get(1)?,
            body: r.get(2)?,
            event_time_ms: r.get(3)?,
            capture_mode: r.get(4)?,
            origin_classification: r.get(5)?,
            source_label: r.get(6)?,
            member: r.get(7)?,
            workspace: r.get(8)?,
            session_id: r.get(9)?,
            role: r.get(10)?,
            source_status: r.get(11)?,
        })
    })?;

    let keywords_lower: Vec<String> = req
        .keywords
        .iter()
        .map(|k| k.trim().to_lowercase())
        .filter(|k| !k.is_empty())
        .collect();

    let mut hits = Vec::new();
    let mut scanned = 0usize;

    for row_res in rows_iter {
        if start.elapsed() >= deadline {
            return Ok(TranscriptSearchOutcome {
                hits: Vec::new(),
                timed_out: true,
                dropped_channel_only: true,
                scanned_rows: scanned,
                elapsed_ms: start.elapsed().as_millis() as u64,
                used_vector_search: false,
            });
        }
        if let Some(delay_ms) = req.test_simulated_delay_per_row_ms {
            std::thread::sleep(Duration::from_millis(delay_ms));
            if start.elapsed() >= deadline {
                return Ok(TranscriptSearchOutcome {
                    hits: Vec::new(),
                    timed_out: true,
                    dropped_channel_only: true,
                    scanned_rows: scanned,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                    used_vector_search: false,
                });
            }
        }

        let row = row_res?;
        scanned += 1;

        // Exclude deleted/superseded/truncated formal capture entries
        if row.source_status != "active" {
            continue;
        }
        // Visibility check FIRST: caller can only read their own member's transcripts (or explicitly shared)
        if !is_transcript_visible(&row, &req.caller_member, &req.allowed_workspaces)
            || !console_memory_v2::recall_service_scope::allow_transcript(store, row.internal_id)? {
            continue;
        }

        // Apply filters
        if let Some(from_ms) = req.time_from_ms {
            if row.event_time_ms.is_none_or(|t| t < from_ms) {
                continue;
            }
        }
        if let Some(to_ms) = req.time_to_ms {
            if row.event_time_ms.is_none_or(|t| t > to_ms) {
                continue;
            }
        }
        if let Some(ref m) = req.member {
            if row.member != m.trim() {
                continue;
            }
        }
        if let Some(ref sp) = req.speaker {
            let sp_l = sp.trim().to_lowercase();
            let role_l = row.role.to_lowercase();
            let label_l = row.source_label.as_deref().unwrap_or("").to_lowercase();
            if role_l != sp_l && label_l != sp_l {
                continue;
            }
        }
        if let Some(ref sid) = req.session_id {
            if row.session_id != sid.trim() {
                continue;
            }
        }
        if let Some(ref ws) = req.workspace {
            if row.workspace != ws.trim() {
                continue;
            }
        }
        if let Some(ref eid) = req.entry_id {
            let trimmed = eid.trim();
            let matches_display = !row.display_id.is_empty() && row.display_id == trimmed;
            let matches_internal = trimmed.parse::<i64>().ok() == Some(row.internal_id);
            if !matches_display && !matches_internal {
                continue;
            }
        }

        if req.excluded_internal_ids.contains(&row.internal_id) {
            continue;
        }

        let body_lower = row.body.to_lowercase();
        let mut matched_keywords = Vec::new();
        if !keywords_lower.is_empty() {
            for kw in &keywords_lower {
                if body_lower.contains(kw.as_str()) {
                    matched_keywords.push(kw.clone());
                }
            }
            if matched_keywords.is_empty() {
                continue;
            }
        }

        let (context_before, context_after) = if req.context_window > 0 && !row.session_id.is_empty()
        {
            load_session_context(
                store,
                &row.session_id,
                row.internal_id,
                req.context_window,
                &req.caller_member,
                &req.allowed_workspaces,
            )?
        } else {
            (Vec::new(), Vec::new())
        };

        hits.push(TranscriptHit {
            internal_id: row.internal_id,
            display_id: row.display_id,
            member: row.member,
            speaker: row.role,
            session_id: row.session_id,
            workspace: row.workspace,
            body: row.body,
            event_time_ms: row.event_time_ms,
            capture_mode: row.capture_mode,
            origin_classification: row.origin_classification,
            context_before,
            context_after,
            matched_keywords,
        });

        if hits.len() >= limit {
            break;
        }
    }

    Ok(TranscriptSearchOutcome {
        hits,
        timed_out: false,
        dropped_channel_only: false,
        scanned_rows: scanned,
        elapsed_ms: start.elapsed().as_millis() as u64,
        used_vector_search: false,
    })
}

fn is_transcript_visible(
    row: &RawTranscriptRow,
    caller_member: &str,
    allowed_workspaces: &[String],
) -> bool {
    let member_ok = row.member == caller_member || row.member == "shared";
    if !member_ok {
        return false;
    }
    if row.workspace.is_empty() {
        return true;
    }
    if allowed_workspaces.is_empty() {
        // When caller didn't supply explicit workspace allow-list, allow only their own member's entries
        return row.member == caller_member;
    }
    allowed_workspaces.iter().any(|w| w == &row.workspace)
}

fn load_session_context(
    store: &MemoryStore,
    session_id: &str,
    center_internal_id: i64,
    window: usize,
    caller_member: &str,
    allowed_workspaces: &[String],
) -> Result<(Vec<TranscriptContextLine>, Vec<TranscriptContextLine>)> {
    let mut stmt = store.transcript().prepare(
        "SELECT te.internal_id,
                COALESCE(te.display_id, ''),
                COALESCE(te.body, ''),
                COALESCE(te.event_time_ms, te.created_at_ms),
                te.capture_mode,
                te.origin_classification,
                te.source_label,
                COALESCE(fcs.member, ''),
                COALESCE(fcs.workspace, ''),
                COALESCE(fcs.session_id, ''),
                COALESCE(fcs.role, COALESCE(te.source_label, '')),
                COALESCE(fcs.source_status, 'active')
         FROM transcript_entries te
         JOIN formal_capture_sources fcs ON fcs.transcript_internal_id = te.internal_id
         WHERE te.forgotten = 0 AND fcs.source_status = 'active' AND fcs.session_id = ?1
         ORDER BY COALESCE(fcs.sequence, te.internal_id) ASC, te.internal_id ASC",
    )?;
    let rows: Vec<RawTranscriptRow> = stmt
        .query_map(params![session_id], |r| {
            Ok(RawTranscriptRow {
                internal_id: r.get(0)?,
                display_id: r.get(1)?,
                body: r.get(2)?,
                event_time_ms: r.get(3)?,
                capture_mode: r.get(4)?,
                origin_classification: r.get(5)?,
                source_label: r.get(6)?,
                member: r.get(7)?,
                workspace: r.get(8)?,
                session_id: r.get(9)?,
                role: r.get(10)?,
                source_status: r.get(11)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
        .into_iter()
        .filter_map(|r| {
            if !is_transcript_visible(&r, caller_member, allowed_workspaces) {
                return None;
            }
            match console_memory_v2::recall_service_scope::allow_transcript(store, r.internal_id) {
                Ok(true) => Some(Ok(r)),
                Ok(false) => None,
                Err(e) => Some(Err(e)),
            }
        })
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .collect();

    let Some(pos) = rows.iter().position(|r| r.internal_id == center_internal_id) else {
        return Ok((Vec::new(), Vec::new()));
    };
    let start = pos.saturating_sub(window);
    let end = (pos + 1 + window).min(rows.len());

    let to_line = |r: &RawTranscriptRow| TranscriptContextLine {
        internal_id: r.internal_id,
        display_id: r.display_id.clone(),
        speaker: r.role.clone(),
        body: r.body.clone(),
        event_time_ms: r.event_time_ms,
    };
    let before = rows[start..pos].iter().map(to_line).collect();
    let after = rows[pos + 1..end].iter().map(to_line).collect();
    Ok((before, after))
}

/// Helper to insert a synthetic transcript row + formal capture source for isolated testing.
pub fn insert_synthetic_transcript_entry(
    store: &mut MemoryStore,
    member: &str,
    workspace: &str,
    session_id: &str,
    speaker: &str,
    body: &str,
    event_time_ms: i64,
    sequence: i64,
) -> Result<(i64, String)> {
    let issued = store.allocate(console_memory_v2::Prefix::Tx)?;
    store.transcript().execute(
        "INSERT INTO transcript_entries
         (internal_id, display_id, body, event_time_ms, created_at_ms, modified_at_ms, origin_classification, capture_mode, source_label, forgotten)
         VALUES (?1, ?2, ?3, ?4, ?4, ?4, 'actual_speech', 'active', ?5, 0)",
        params![issued.internal_id, issued.display_id, body, event_time_ms, speaker],
    )?;
    store.transcript().execute(
        "INSERT INTO formal_capture_sources
         (transcript_internal_id, display_id, host, member, workspace, session_id, source_uid, role, sequence, source_offset, source_version, source_status, event_time_ms, time_source, body_hash, recorded_at_ms)
         VALUES (?1, ?2, 'synthetic-host', ?3, ?4, ?5, ?6, ?7, ?8, ?8, 'v1', 'active', ?9, 'synthetic', ?10, ?9)",
        params![
            issued.internal_id,
            issued.display_id,
            member,
            workspace,
            session_id,
            format!("uid-{}", issued.internal_id),
            speaker,
            sequence,
            event_time_ms,
            format!("hash-{}", issued.internal_id),
        ],
    )?;
    let _check: Option<i64> = store
        .transcript()
        .query_row(
            "SELECT internal_id FROM transcript_entries WHERE internal_id = ?1",
            params![issued.internal_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok((issued.internal_id, issued.display_id))
}
