//! Lane 4 offline migration adapter for tracked legacy SQLite schemas (MG-02, ID-03).
//!
//! Reads ONLY caller-supplied synthetic legacy SQLite databases whose schema matches
//! the tracked source definitions in `console-memory/src/{db.rs, buckets.rs, resident.rs, transcript.rs, audit.rs}`.
//! Never opens real snapshot A, daily `mem.db`, or real user transcripts.
//!
//! All new tables are created with `CREATE TABLE IF NOT EXISTS lane4_*` so frozen `schema.rs` is untouched.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use chrono::{DateTime, NaiveDateTime};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use sha1::{Digest, Sha1};

use console_memory_v2::{
    resolve_sort_time, MemoryError, MemoryStore, OfflineIdMapping, PayloadExclusionKind, Prefix,
    Result, SortTimeCandidate, SortTimeInputs, SortTimeTier, SyntheticObjectMigrationInput,
    SyntheticTranscriptMigrationInput, TimeQuality, TranscriptCaptureInput, UtteranceOrigin,
};

use super::lane4_json::{parse_json, JsonValue};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
    Verbatim,
    Merged,
    Corrected,
    Archived,
    SkippedExcluded,
}

impl Disposition {
    pub fn as_str(self) -> &'static str {
        match self {
            Disposition::Verbatim => "verbatim",
            Disposition::Merged => "merged",
            Disposition::Corrected => "corrected",
            Disposition::Archived => "archived",
            Disposition::SkippedExcluded => "skipped_excluded",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "verbatim" => Ok(Disposition::Verbatim),
            "merged" => Ok(Disposition::Merged),
            "corrected" => Ok(Disposition::Corrected),
            "archived" => Ok(Disposition::Archived),
            "skipped_excluded" => Ok(Disposition::SkippedExcluded),
            other => Err(MemoryError::InvalidArgument(format!(
                "unknown disposition: {other}"
            ))),
        }
    }
}

/// Evidence supplied by the authorized migration operator from its separately
/// verified source ledger. This module does not access that ledger or guess
/// provenance from text. Map key is (exact source namespace, exact old row ID).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedLegacyTxOrigin {
    pub source_uid: String,
    pub body_sha256: String,
    pub origin: UtteranceOrigin,
    /// Opaque, nonempty source-proof reference (e.g. verified sidecar row hash).
    pub evidence_ref: String,
    /// True original source version only when independently evidenced.
    pub host_source_version: Option<String>,
    pub source_offset: Option<i64>,
    /// Preserve explicit preexisting raw-only status; never promote it.
    pub raw_only: bool,
}

/// Explicit old workspace binding supplied after the operator creates/validates
/// the *new* workspace registry and memberships. No registration/grant is inferred.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedLegacyWorkspaceBinding {
    pub workspace_internal_id: i64,
    pub abs_path: String,
    pub evidence_ref: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedLegacyMemoScopePolicy{
    pub kind:String,pub source_owner_member:Option<String>,pub evidence_ref:String,
}
#[derive(Debug, Clone)]
pub struct MigrationPolicy {
    pub source_db_label: String,
    pub batch_size: usize,
    pub default_member: String,
    pub default_workspace: String,
    pub migration_now_ms: i64,
    pub freeze_cutoff_ms: Option<i64>,
    /// Explicit merge map: (source_table, old_id) -> (canonical_source_table, canonical_old_id).
    pub merge_targets: BTreeMap<(String, String), (String, String)>,
    /// Explicit correction map: (source_table, old_id) -> (corrected_body, reason).
    pub corrections: BTreeMap<(String, String), (String, String)>,
    /// Rewrite unambiguous numeric refs (item #N, [#N], mem:N, tx:N) in non-transcript bodies.
    pub rewrite_body_refs: bool,
    /// Explicit source namespaces for relation targets and sources (no bare-ID fallback).
    pub cross_db_table_sources: BTreeMap<String, Vec<String>>,
    pub verified_tx_origins: BTreeMap<(String, String), VerifiedLegacyTxOrigin>,
    pub verified_tx_times:BTreeMap<(String,String),VerifiedLegacyTxTime>,
    pub verified_workspace_bindings: BTreeMap<(String, String), VerifiedLegacyWorkspaceBinding>,
    /// Operator-approved exact legacy item visibility semantics for this source.
    pub shared_scope_evidence_ref: Option<String>,
    pub shared_event_scope_evidence_ref: Option<String>,
    pub legacy_item_lifecycle_evidence_ref: Option<String>,
    pub correction_evidence_refs:BTreeMap<(String,String),String>,
    pub memo_scope_policy: Option<VerifiedLegacyMemoScopePolicy>,
    pub native_history_evidence_ref: Option<String>,
    pub native_history_approved_missing_versions:BTreeMap<String,String>,
    /// Dedicated old handover source, explicitly identified by migration operator.
    pub legacy_handover_source: bool,
    pub handover_scope_evidence_ref:Option<String>,
}

impl Default for MigrationPolicy {
    fn default() -> Self {
        Self {
            source_db_label: "synthetic-legacy.db".into(),
            batch_size: 50,
            default_member: "synthetic-member".into(),
            default_workspace: "synthetic-workspace".into(),
            migration_now_ms: 1_798_790_000_000,
            freeze_cutoff_ms: None,
            merge_targets: BTreeMap::new(),
            corrections: BTreeMap::new(),
            rewrite_body_refs: true,
            cross_db_table_sources: BTreeMap::new(),
            verified_tx_origins: BTreeMap::new(),
            verified_tx_times:BTreeMap::new(),
            verified_workspace_bindings: BTreeMap::new(),
            shared_scope_evidence_ref: None,
            shared_event_scope_evidence_ref: None,
            legacy_item_lifecycle_evidence_ref:None,
            correction_evidence_refs:BTreeMap::new(),
            memo_scope_policy: None,
            native_history_evidence_ref: None,
            native_history_approved_missing_versions:BTreeMap::new(),
            legacy_handover_source: false,
            handover_scope_evidence_ref:None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchSummary {
    pub batch_id: i64,
    pub batch_index: i64,
    pub status: String,
    pub item_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationRunOutcome {
    pub job_id: i64,
    pub import_record_id: i64,
    pub batches: Vec<BatchSummary>,
    pub migrated_objects: usize,
    pub migrated_transcripts: usize,
    pub merged_count: usize,
    pub corrected_count: usize,
    pub archived_count: usize,
    pub rewritten_body_refs: usize,
    pub migrated_versions: usize,
    pub resolved_links: usize,
    pub dangling_links: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchRollbackOutcome {
    pub batch_id: i64,
    pub deactivated_dispositions: usize,
    pub deactivated_versions: usize,
    pub deactivated_links: usize,
    pub removed_id_mappings: usize,
    pub removed_content_objects: usize,
    pub highwater_preserved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispositionRecord {
    pub batch_id: i64,
    pub source_db: String,
    pub source_table: String,
    pub old_id: String,
    pub member: String,
    pub workspace: String,
    pub disposition: Disposition,
    pub new_internal_id: Option<i64>,
    pub new_display_id: Option<String>,
    pub legacy_status: String,
    pub target_status: String,
    pub sort_time_tier: String,
    pub sort_time_ms: Option<i64>,
    pub sort_time_source: Option<String>,
    pub sort_time_quality: String,
    pub evidence_note: String,
    pub rewritten_refs_count: i64,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableReconcileCount {
    pub table_name: String,
    pub source_rows: usize,
    pub accounted_rows: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationReconcileReport {
    pub source_db_label: String,
    pub total_source_rows: usize,
    pub total_accounted_rows: usize,
    pub by_table: Vec<TableReconcileCount>,
    pub verbatim_count: usize,
    pub merged_count: usize,
    pub corrected_count: usize,
    pub archived_count: usize,
    pub skipped_excluded_count: usize,
    pub offline_id_map_count: usize,
    pub migrated_versions_count: usize,
    pub resolved_links_count: usize,
    pub dangling_links_count: usize,
    pub audit_entries_count: usize,
    pub missing_records: Vec<(String, String)>,
    pub all_accounted_for: bool,
}

pub fn init_lane4_migration_tables(store: &MemoryStore) -> Result<()> {
    store.core().execute_batch(
        "CREATE TABLE IF NOT EXISTS lane4_migration_batches (
            batch_id INTEGER PRIMARY KEY AUTOINCREMENT,
            job_id INTEGER NOT NULL,
            source_db TEXT NOT NULL,
            batch_index INTEGER NOT NULL,
            status TEXT NOT NULL,
            item_count INTEGER NOT NULL DEFAULT 0,
            started_at_ms INTEGER NOT NULL,
            finished_at_ms INTEGER,
            rollback_reason TEXT,
            rolled_back_at_ms INTEGER,
            receipt_sha1 TEXT NOT NULL DEFAULT ''
        );
        CREATE TABLE IF NOT EXISTS lane4_migration_dispositions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            batch_id INTEGER NOT NULL,
            source_db TEXT NOT NULL,
            source_table TEXT NOT NULL,
            old_id TEXT NOT NULL,
            member TEXT NOT NULL,
            workspace TEXT NOT NULL,
            disposition TEXT NOT NULL,
            new_internal_id INTEGER,
            new_display_id TEXT,
            legacy_status TEXT NOT NULL,
            target_status TEXT NOT NULL,
            sort_time_tier TEXT NOT NULL,
            sort_time_ms INTEGER,
            sort_time_source TEXT,
            sort_time_quality TEXT NOT NULL,
            evidence_note TEXT NOT NULL,
            rewritten_refs_count INTEGER NOT NULL DEFAULT 0,
            record_sha1 TEXT NOT NULL DEFAULT '',
            active INTEGER NOT NULL DEFAULT 1
        );
        CREATE INDEX IF NOT EXISTS idx_lane4_disp_lookup
            ON lane4_migration_dispositions (source_db, source_table, old_id, active);
        CREATE TABLE IF NOT EXISTS lane4_migration_versions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            batch_id INTEGER NOT NULL,
            source_db TEXT NOT NULL,
            source_table TEXT NOT NULL,
            old_parent_id TEXT NOT NULL,
            legacy_version INTEGER NOT NULL,
            new_object_internal_id INTEGER NOT NULL,
            new_display_id TEXT NOT NULL,
            action TEXT NOT NULL,
            actor TEXT NOT NULL,
            reason TEXT NOT NULL,
            title TEXT NOT NULL,
            body TEXT NOT NULL,
            body_sha1 TEXT NOT NULL,
            archived_at_ms INTEGER NOT NULL,
            active INTEGER NOT NULL DEFAULT 1
        );
        CREATE TABLE IF NOT EXISTS lane4_migration_links (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            batch_id INTEGER NOT NULL,
            source_db TEXT NOT NULL,
            source_table TEXT NOT NULL,
            src_kind TEXT NOT NULL,
            src_old_id TEXT NOT NULL,
            src_new_display_id TEXT,
            dst_kind TEXT NOT NULL,
            dst_old_id TEXT NOT NULL,
            dst_new_display_id TEXT,
            rel_kind TEXT NOT NULL,
            status TEXT NOT NULL,
            created_at_ms INTEGER,
            src_source_db TEXT NOT NULL DEFAULT '',
            dst_source_db TEXT NOT NULL DEFAULT '',
            active INTEGER NOT NULL DEFAULT 1
        );
        CREATE TABLE IF NOT EXISTS lane4_migration_audit (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            batch_id INTEGER NOT NULL,
            source_db TEXT NOT NULL,
            source_table TEXT NOT NULL,
            old_id TEXT NOT NULL,
            action TEXT NOT NULL,
            before_sha1 TEXT,
            after_sha1 TEXT,
            ts_ms INTEGER NOT NULL,
            note TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS lane4_source_state (
            source_db TEXT PRIMARY KEY,
            policy_sha1 TEXT NOT NULL,
            source_sha1 TEXT NOT NULL,
            job_id INTEGER NOT NULL,
            import_id INTEGER NOT NULL,
            status TEXT NOT NULL CHECK(status IN ('running','completed','rolled_back'))
        );
        CREATE TABLE IF NOT EXISTS lane4_source_routes (
            source_db TEXT NOT NULL,
            target_table TEXT NOT NULL,
            target_db TEXT NOT NULL,
            PRIMARY KEY(source_db,target_table,target_db)
        );
        CREATE TABLE IF NOT EXISTS lane4_workspace_bindings (
            source_db TEXT NOT NULL, legacy_workspace TEXT NOT NULL, workspace_internal_id INTEGER NOT NULL,
            scope_key TEXT NOT NULL, abs_path TEXT NOT NULL, evidence_ref TEXT NOT NULL,
            PRIMARY KEY(source_db,legacy_workspace)
        );
        CREATE TABLE IF NOT EXISTS lane4_item_lifecycle_source(source_db TEXT PRIMARY KEY,evidence_ref TEXT NOT NULL,legacy_handover_source INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS lane4_item_correction_evidence(source_db TEXT NOT NULL,old_id TEXT NOT NULL,corrected_body TEXT NOT NULL,evidence_ref TEXT NOT NULL,PRIMARY KEY(source_db,old_id));
        CREATE TABLE IF NOT EXISTS lane4_item_lifecycle_projection(
            target_internal_id INTEGER PRIMARY KEY,source_db TEXT NOT NULL,old_id TEXT NOT NULL,old_tier TEXT,old_event_kind TEXT,
            old_title TEXT NOT NULL,old_body TEXT,old_summary TEXT,new_layer TEXT NOT NULL,
            semantic_state TEXT NOT NULL CHECK(semantic_state IN ('pending_semantic_review','verified_corrected','not_applicable')),
            source_evidence_ref TEXT NOT NULL,correction_evidence_ref TEXT,content_revision INTEGER NOT NULL,version_internal_id INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS lane4_shared_event_source(source_db TEXT PRIMARY KEY,evidence_ref TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS memory_shared_event_scope(event_id INTEGER PRIMARY KEY,visibility TEXT NOT NULL CHECK(visibility='workspace'),source_evidence_ref TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS lane1_event_parents(child_event_id INTEGER PRIMARY KEY,parent_event_id INTEGER NOT NULL,linked_at_ms INTEGER NOT NULL,source_evidence_ref TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS lane4_event_scope_evidence(target_internal_id INTEGER PRIMARY KEY,source_db TEXT NOT NULL,old_id TEXT NOT NULL,old_scope TEXT NOT NULL,old_owner_agent_id TEXT,old_workspace_key TEXT,evidence_ref TEXT NOT NULL,event_id INTEGER);
        CREATE TABLE IF NOT EXISTS lane4_shared_scope_source(source_db TEXT PRIMARY KEY,evidence_ref TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS lane4_memo_scope_source(source_db TEXT PRIMARY KEY,kind TEXT NOT NULL,source_owner_member TEXT,evidence_ref TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS memory_member_global_scope(object_internal_id INTEGER PRIMARY KEY,source_author TEXT NOT NULL,evidence_ref TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS lane4_memo_scope_evidence(target_internal_id INTEGER PRIMARY KEY,source_db TEXT NOT NULL,old_id TEXT NOT NULL,source_kind TEXT NOT NULL,verified_source_owner TEXT,old_owner_agent TEXT,old_shared INTEGER NOT NULL,old_source_item_id INTEGER,evidence_ref TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS memory_shared_scope(
            object_internal_id INTEGER PRIMARY KEY,
            visibility TEXT NOT NULL CHECK(visibility IN ('workspace','user-global')),
            source_author TEXT,evidence_ref TEXT);
        CREATE TABLE IF NOT EXISTS lane4_resident_scope_evidence(
            target_internal_id INTEGER PRIMARY KEY,source_db TEXT NOT NULL,old_id TEXT NOT NULL,old_track TEXT NOT NULL,
            old_scope TEXT NOT NULL,old_agent_key TEXT,old_workspace_key TEXT,evidence_ref TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS lane4_shared_scope_evidence(
            target_internal_id INTEGER PRIMARY KEY,
            source_db TEXT NOT NULL,old_id TEXT NOT NULL,old_track TEXT NOT NULL,old_scope TEXT NOT NULL,
            old_agent_key TEXT,old_workspace_key TEXT,old_author_id TEXT,old_author_name TEXT,
            evidence_ref TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS lane4_read_projection (
            source_db TEXT NOT NULL, source_table TEXT NOT NULL, old_id TEXT NOT NULL,
            projection_kind TEXT NOT NULL, target_internal_id INTEGER NOT NULL,
            state TEXT NOT NULL CHECK(state IN ('materialized','gap','retired')),
            detail TEXT NOT NULL,
            PRIMARY KEY(source_db,source_table,old_id,projection_kind,target_internal_id)
        );
        CREATE TABLE IF NOT EXISTS lane4_tx_source_metadata(
            transcript_internal_id INTEGER PRIMARY KEY,source_db TEXT NOT NULL,old_id TEXT NOT NULL,
            legacy_role TEXT NOT NULL,legacy_status TEXT NOT NULL,meta_json TEXT,
            legacy_ingested_at INTEGER,legacy_event_time INTEGER);
        CREATE TABLE IF NOT EXISTS lane4_tx_origin_ledger(
            transcript_internal_id INTEGER PRIMARY KEY,
            source_db TEXT NOT NULL, old_id TEXT NOT NULL, source_uid TEXT NOT NULL,
            body_sha256 TEXT NOT NULL, original_role TEXT NOT NULL, origin TEXT NOT NULL,
            evidence_ref TEXT, host_source_version TEXT, source_offset INTEGER, raw_only INTEGER NOT NULL,
            state TEXT NOT NULL CHECK(state IN ('verified','unverified','retired'))
        );
        CREATE TABLE IF NOT EXISTS lane4_tx_projection_evidence (
            transcript_internal_id INTEGER PRIMARY KEY, session_key TEXT NOT NULL,
            legacy_source_db TEXT NOT NULL, legacy_old_id TEXT NOT NULL, body_sha256 TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS lane4_relation_tx_evidence (
            link_id INTEGER PRIMARY KEY, session_key TEXT NOT NULL, msg_uid TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS lane4_relation_projection (
            link_id INTEGER PRIMARY KEY,
            state TEXT NOT NULL CHECK(state IN ('materialized','gap','retired')),
            detail TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS lane4_audit_by_source_row ON lane4_migration_audit(source_db,source_table,old_id,id DESC);
        CREATE INDEX IF NOT EXISTS lane4_audit_by_batch_row ON lane4_migration_audit(batch_id,source_db,source_table,old_id);
        CREATE INDEX IF NOT EXISTS lane4_dispositions_by_batch ON lane4_migration_dispositions(batch_id,active,source_table,old_id);
        CREATE INDEX IF NOT EXISTS lane4_offline_id_target ON offline_id_map(new_internal_id,source_db,old_id);
        CREATE INDEX IF NOT EXISTS idx_lane4_read_projection_target_kind_state ON lane4_read_projection(target_internal_id,projection_kind,state);
        CREATE UNIQUE INDEX IF NOT EXISTS lane4_disposition_active_unique
          ON lane4_migration_dispositions(source_db,source_table,old_id) WHERE active=1;
        CREATE UNIQUE INDEX IF NOT EXISTS lane4_version_active_unique
          ON lane4_migration_versions(source_db,source_table,old_parent_id,legacy_version) WHERE active=1;
        CREATE UNIQUE INDEX IF NOT EXISTS lane4_link_active_unique
          ON lane4_migration_links(source_db,source_table,src_kind,src_old_id,dst_kind,dst_old_id,rel_kind)
          WHERE active=1;",
    )?;
    Ok(())
}

fn sha1_hex(text: &str) -> String {
    let mut h = Sha1::new();
    h.update(text.as_bytes());
    let d = h.finalize();
    let mut out = String::with_capacity(40);
    for b in d {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn table_exists(conn: &Connection, table: &str) -> Result<bool> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |r| r.get(0),
        )
        .optional()?;
    Ok(exists.is_some())
}

fn column_exists(conn: &Connection, table: &str, col: &str) -> Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
    for name in rows {
        if name? == col {
            return Ok(true);
        }
    }
    Ok(false)
}

fn parse_timestamp_str_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(num) = s.parse::<i64>() {
        if num > 0 {
            return Some(if num < 10_000_000_000 {
                num * 1000
            } else {
                num
            });
        }
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp_millis());
    }
    for fmt in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d"] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(s, fmt) {
            return Some(ndt.and_utc().timestamp_millis());
        }
    }
    if let Ok(nd) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        if let Some(ndt) = nd.and_hms_opt(0, 0, 0) {
            return Some(ndt.and_utc().timestamp_millis());
        }
    }
    None
}

fn normalize_ts_ms(ts: Option<i64>) -> Option<i64> {
    ts.and_then(|v| {
        if v <= 0 {
            None
        } else if v < 10_000_000_000 {
            Some(v * 1000)
        } else {
            Some(v)
        }
    })
}

fn tier_str(tier: SortTimeTier) -> &'static str {
    match tier {
        SortTimeTier::OriginalCreated => "original_created",
        SortTimeTier::EarliestCreateAudit => "earliest_create_audit",
        SortTimeTier::EarliestTraceableVersion => "earliest_traceable_version",
        SortTimeTier::ReliableIndexTime => "reliable_index_time",
        SortTimeTier::SortModified => "sort_modified",
        SortTimeTier::MigrationTime => "migration_time",
        SortTimeTier::None => "none",
    }
}

fn quality_str(q: TimeQuality) -> &'static str {
    match q {
        TimeQuality::Exact => "exact",
        TimeQuality::Approximate => "approximate",
        TimeQuality::Unknown => "unknown",
    }
}

fn pick_non_empty<'a>(val: Option<&'a str>, fallback: &'a str) -> String {
    match val.map(str::trim) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => fallback.to_string(),
    }
}

fn is_historical_archive(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "archived" | "obsolete" | "retired" | "superseded"
    )
}
fn is_archived_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "archived" | "deleted" | "obsolete" | "retired" | "removed" | "superseded"
    )
}

#[derive(Debug, Clone)]
enum LegacyRecord {
    Object {
        source_table: String,
        old_id: String,
        item_type: String,
        prefix: Prefix,
        member: String,
        workspace: String,
        #[allow(dead_code)]
        title: String,
        body: String,
        legacy_status: String,
        event_time_ms: Option<i64>,
        sort_times: SortTimeInputs,
        provenance_ref: String,
        provenance_detail: String,
    },
    Transcript {
        source_table: String,
        old_id: String,
        member: String,
        workspace: String,
        session_key: String,
        msg_uid: String,
        role: String,
        body: String,
        legacy_status: String,
        event_time_ms: i64,
        origin: UtteranceOrigin,
        source_label: String,
    },
}

impl LegacyRecord {
    fn source_table(&self) -> &str {
        match self {
            LegacyRecord::Object { source_table, .. }
            | LegacyRecord::Transcript { source_table, .. } => source_table,
        }
    }

    fn old_id(&self) -> &str {
        match self {
            LegacyRecord::Object { old_id, .. } | LegacyRecord::Transcript { old_id, .. } => old_id,
        }
    }

    fn member(&self) -> &str {
        match self {
            LegacyRecord::Object { member, .. } | LegacyRecord::Transcript { member, .. } => member,
        }
    }

    fn workspace(&self) -> &str {
        match self {
            LegacyRecord::Object { workspace, .. } | LegacyRecord::Transcript { workspace, .. } => {
                workspace
            }
        }
    }

    fn legacy_status(&self) -> &str {
        match self {
            LegacyRecord::Object { legacy_status, .. }
            | LegacyRecord::Transcript { legacy_status, .. } => legacy_status,
        }
    }

    fn raw_body(&self) -> &str {
        match self {
            LegacyRecord::Object { body, .. } | LegacyRecord::Transcript { body, .. } => body,
        }
    }
}

fn infer_item_prefix(
    legacy_handover_source: bool,
    domain: &str,
    tier: &str,
    inject_kind: &str,
    category: &str,
) -> (Prefix, &'static str) {
    if legacy_handover_source
        || domain.eq_ignore_ascii_case("handover")
        || category.eq_ignore_ascii_case("handover")
    {
        return (Prefix::Ho, "handover");
    }
    if inject_kind.eq_ignore_ascii_case("resident")
        || tier.eq_ignore_ascii_case("resident")
        || domain.eq_ignore_ascii_case("resident")
    {
        return (Prefix::Pm, "resident");
    }
    if tier.eq_ignore_ascii_case("short_term") || tier.eq_ignore_ascii_case("short") {
        return (Prefix::St, "short_term");
    }
    (Prefix::Lt, "long_term")
}

fn earliest_create_audit_ms(conn: &Connection, item_id: i64) -> Result<Option<i64>> {
    if !table_exists(conn, "audit")? {
        return Ok(None);
    }
    let ts: Option<i64> = conn
        .query_row(
            "SELECT MIN(ts) FROM audit WHERE item_id = ?1 AND LOWER(action) = 'create' AND ts > 0",
            [item_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    Ok(normalize_ts_ms(ts))
}

fn earliest_item_history_ms(conn: &Connection, item_id: i64) -> Result<Option<i64>> {
    if !table_exists(conn, "item_history")? {
        return Ok(None);
    }
    let ts: Option<i64> = conn
        .query_row(
            "SELECT MIN(archived_at) FROM item_history WHERE item_id = ?1 AND archived_at > 0",
            [item_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    Ok(normalize_ts_ms(ts))
}

fn earliest_memo_history_ms(conn: &Connection, memo_id: i64) -> Result<Option<i64>> {
    if !table_exists(conn, "memos_history")? {
        return Ok(None);
    }
    let ts: Option<i64> = conn
        .query_row(
            "SELECT MIN(archived_at) FROM memos_history WHERE memo_id = ?1 AND archived_at > 0",
            [memo_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    Ok(normalize_ts_ms(ts))
}

fn make_migration_time_candidate(now_ms: i64) -> Option<SortTimeCandidate> {
    if now_ms > 0 {
        Some(SortTimeCandidate {
            timestamp_ms: Some(now_ms),
            source: "migration_clock".into(),
            quality: TimeQuality::Approximate,
        })
    } else {
        None
    }
}

fn read_legacy_records(conn: &Connection, policy: &MigrationPolicy) -> Result<Vec<LegacyRecord>> {
    let mut records = Vec::new();

    // 1. items (console-memory/src/db.rs)
    if table_exists(conn, "items")? {
        let has_created_at = column_exists(conn, "items", "created_at")?;
        let has_updated_at = column_exists(conn, "items", "updated_at")?;
        let has_event_kind=column_exists(conn,"items","event_kind")?;
        let sql = format!(
            "SELECT id, rel, title, category, mtime, summary, body, status, version,
                    file_mtime, indexed_at, workspace_key, agent_key, domain, tier,
                    inject_kind, event_at, {created_col}, {updated_col}, {event_kind_col}
             FROM items ORDER BY id ASC",
            created_col = if has_created_at { "created_at" } else { "NULL" },
            updated_col = if has_updated_at { "updated_at" } else { "NULL" },
            event_kind_col=if has_event_kind{"event_kind"}else{"NULL"},
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, i64>(8)?,
                r.get::<_, Option<i64>>(9)?,
                r.get::<_, Option<i64>>(10)?,
                r.get::<_, Option<String>>(11)?,
                r.get::<_, Option<String>>(12)?,
                r.get::<_, Option<String>>(13)?,
                r.get::<_, Option<String>>(14)?,
                r.get::<_, Option<String>>(15)?,
                r.get::<_, Option<i64>>(16)?,
                r.get::<_, Option<i64>>(17)?,
                r.get::<_, Option<i64>>(18)?,
                r.get::<_, Option<String>>(19)?,
            ))
        })?;
        for row in rows {
            let (
                id,
                rel,
                title,
                category,
                mtime,
                summary,
                body,
                status,
                version,
                file_mtime,
                indexed_at,
                workspace_key,
                agent_key,
                domain,
                tier,
                inject_kind,
                event_at,
                created_at,
                updated_at,
                event_kind,
            ) = row?;

            let domain_s = domain.as_deref().unwrap_or("memory");
            let tier_s = tier.as_deref().unwrap_or("dynamic");
            let inject_s = inject_kind.as_deref().unwrap_or("none");
            let (prefix,item_type)=infer_lifecycle_item_prefix(policy.legacy_handover_source,domain_s,tier_s,inject_s,&category,event_kind.as_deref(),policy.legacy_item_lifecycle_evidence_ref.is_some());

            let orig_created = normalize_ts_ms(created_at).map(|ts| SortTimeCandidate {
                timestamp_ms: Some(ts),
                source: "items.created_at".into(),
                quality: TimeQuality::Exact,
            });
            let audit_created = earliest_create_audit_ms(conn, id)?.map(|ts| SortTimeCandidate {
                timestamp_ms: Some(ts),
                source: "audit.create.min_ts".into(),
                quality: TimeQuality::Exact,
            });
            let ver_created = earliest_item_history_ms(conn, id)?.map(|ts| SortTimeCandidate {
                timestamp_ms: Some(ts),
                source: "item_history.min_archived_at".into(),
                quality: TimeQuality::Approximate,
            });
            let reliable_idx = normalize_ts_ms(indexed_at).map(|ts| SortTimeCandidate {
                timestamp_ms: Some(ts),
                source: "items.indexed_at".into(),
                quality: TimeQuality::Approximate,
            });
            let sort_mod = normalize_ts_ms(updated_at)
                .map(|ts| (ts, "items.updated_at"))
                .or_else(|| normalize_ts_ms(file_mtime).map(|ts| (ts, "items.file_mtime")))
                .or_else(|| {
                    mtime
                        .as_deref()
                        .and_then(parse_timestamp_str_ms)
                        .map(|ts| (ts, "items.mtime"))
                })
                .map(|(ts, src)| SortTimeCandidate {
                    timestamp_ms: Some(ts),
                    source: src.into(),
                    quality: TimeQuality::Approximate,
                });

            let verified_handover_author=if prefix==Prefix::Ho && policy.handover_scope_evidence_ref.is_some(){let a:Option<String>=conn.query_row("SELECT author_id FROM items WHERE id=?1",[id],|r|r.get(0))?; verified_handover_author(a.as_deref(),agent_key.as_deref()).map(str::to_owned)}else{None};
            let full_body = match (body.as_deref(), summary.as_deref()) {
                (Some(b), _) if !b.trim().is_empty() => format!(
                    "# {title}
{b}"
                ),
                (_, Some(s)) if !s.trim().is_empty() => format!(
                    "# {title}
{s}"
                ),
                _ => title.clone(),
            };

            records.push(LegacyRecord::Object {
                source_table: "items".into(),
                old_id: id.to_string(),
                item_type: item_type.into(),
                prefix,
                member: if prefix==Prefix::Ho && policy.handover_scope_evidence_ref.is_some(){verified_handover_author.unwrap_or_else(||policy.default_member.clone())}else{pick_non_empty(agent_key.as_deref(), &policy.default_member)},
                workspace: pick_non_empty(workspace_key.as_deref(), &policy.default_workspace),
                title,
                body: full_body,
                legacy_status: status,
                event_time_ms: normalize_ts_ms(event_at),
                sort_times: SortTimeInputs {
                    original_created: orig_created,
                    earliest_create_audit: audit_created,
                    earliest_traceable_version: ver_created,
                    reliable_index_time: reliable_idx,
                    sort_modified: sort_mod,
                    migration_time: make_migration_time_candidate(policy.migration_now_ms),
                },
                provenance_ref: format!("items:{id}:{rel}"),
                provenance_detail: format!("legacy_version={version};category={category}"),
            });
        }
    }

    // 2. memos (console-memory/src/buckets.rs -> ST)
    if table_exists(conn, "memos")? {
        let mut stmt = conn.prepare(
            "SELECT id, topic, content, detail, created_at, updated_at, status, version, owner_agent
             FROM memos ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, Option<String>>(8)?,
            ))
        })?;
        for row in rows {
            let (id, topic, content, detail, created_at, updated_at, status, version, owner_agent) =
                row?;
            let orig_created = normalize_ts_ms(created_at).map(|ts| SortTimeCandidate {
                timestamp_ms: Some(ts),
                source: "memos.created_at".into(),
                quality: TimeQuality::Exact,
            });
            let ver_created = earliest_memo_history_ms(conn, id)?.map(|ts| SortTimeCandidate {
                timestamp_ms: Some(ts),
                source: "memos_history.min_archived_at".into(),
                quality: TimeQuality::Approximate,
            });
            let sort_mod = normalize_ts_ms(updated_at).map(|ts| SortTimeCandidate {
                timestamp_ms: Some(ts),
                source: "memos.updated_at".into(),
                quality: TimeQuality::Approximate,
            });
            let body = match detail.as_deref() {
                Some(d) if !d.trim().is_empty() => format!(
                    "[{topic}] {content}
{d}"
                ),
                _ => format!("[{topic}] {content}"),
            };
            records.push(LegacyRecord::Object {
                source_table: "memos".into(),
                old_id: id.to_string(),
                item_type: if policy.memo_scope_policy.is_some(){"static_memo"}else{"short_term_memo"}.into(),
                prefix: if policy.memo_scope_policy.is_some(){Prefix::Pm}else{Prefix::St},
                member: pick_non_empty(owner_agent.as_deref(), &policy.default_member),
                workspace: if policy.memo_scope_policy.is_some(){String::new()}else{proven_scope(conn, "memos", &id.to_string())?
                    .map(|(_, w)| w)
                    .unwrap_or_else(|| policy.default_workspace.clone())},
                title: topic,
                body,
                legacy_status: status,
                event_time_ms: normalize_ts_ms(created_at),
                sort_times: SortTimeInputs {
                    original_created: orig_created,
                    earliest_create_audit: None,
                    earliest_traceable_version: ver_created,
                    reliable_index_time: None,
                    sort_modified: sort_mod,
                    migration_time: make_migration_time_candidate(policy.migration_now_ms),
                },
                provenance_ref: format!("memos:{id}"),
                provenance_detail: format!("legacy_version={version}"),
            });
        }
    }

    // 3. entries (console-memory/src/resident.rs -> PM)
    if table_exists(conn, "entries")? {
        let mut stmt = conn.prepare(
            "SELECT id, workspace_key, agent_key, text, created_at, updated_at
             FROM entries ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, Option<i64>>(5)?,
            ))
        })?;
        for row in rows {
            let (id, workspace_key, agent_key, text, created_at, updated_at) = row?;
            let orig_created = normalize_ts_ms(created_at).map(|ts| SortTimeCandidate {
                timestamp_ms: Some(ts),
                source: "entries.created_at".into(),
                quality: TimeQuality::Exact,
            });
            let sort_mod = normalize_ts_ms(updated_at).map(|ts| SortTimeCandidate {
                timestamp_ms: Some(ts),
                source: "entries.updated_at".into(),
                quality: TimeQuality::Approximate,
            });
            records.push(LegacyRecord::Object {
                source_table: "entries".into(),
                old_id: id.clone(),
                item_type: "resident_entry".into(),
                prefix: Prefix::Pm,
                member: pick_non_empty(agent_key.as_deref(), &policy.default_member),
                workspace: pick_non_empty(workspace_key.as_deref(), &policy.default_workspace),
                title: id.clone(),
                body: text.unwrap_or_default(),
                legacy_status: "active".into(),
                event_time_ms: normalize_ts_ms(created_at),
                sort_times: SortTimeInputs {
                    original_created: orig_created,
                    earliest_create_audit: None,
                    earliest_traceable_version: None,
                    reliable_index_time: None,
                    sort_modified: sort_mod,
                    migration_time: make_migration_time_candidate(policy.migration_now_ms),
                },
                provenance_ref: format!("entries:{id}"),
                provenance_detail: "resident_table".into(),
            });
        }
    }

    // 4. event_anchors (console-memory/src/db.rs -> EV)
    if table_exists(conn, "event_anchors")? {
        let mut stmt = conn.prepare(
            "SELECT id, title, owner_agent_id, workspace_key, cues_json, first_ts, status, created_at, updated_at
             FROM event_anchors ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, Option<i64>>(7)?,
                r.get::<_, Option<i64>>(8)?,
            ))
        })?;
        for row in rows {
            let (id, title, owner, ws, cues, first_ts, status, created_at, updated_at) = row?;
            let orig_created = normalize_ts_ms(created_at).map(|ts| SortTimeCandidate {
                timestamp_ms: Some(ts),
                source: "event_anchors.created_at".into(),
                quality: TimeQuality::Exact,
            });
            let sort_mod = normalize_ts_ms(updated_at).map(|ts| SortTimeCandidate {
                timestamp_ms: Some(ts),
                source: "event_anchors.updated_at".into(),
                quality: TimeQuality::Approximate,
            });
            records.push(LegacyRecord::Object {
                source_table: "event_anchors".into(),
                old_id: id.clone(),
                item_type: "event_anchor".into(),
                prefix: Prefix::Ev,
                member: pick_non_empty(owner.as_deref(), &policy.default_member),
                workspace: pick_non_empty(ws.as_deref(), &policy.default_workspace),
                title: title.clone(),
                body: format!(
                    "{title}
cues={cues}"
                ),
                legacy_status: status,
                event_time_ms: normalize_ts_ms(first_ts),
                sort_times: SortTimeInputs {
                    original_created: orig_created,
                    earliest_create_audit: None,
                    earliest_traceable_version: None,
                    reliable_index_time: None,
                    sort_modified: sort_mod,
                    migration_time: make_migration_time_candidate(policy.migration_now_ms),
                },
                provenance_ref: format!("event_anchors:{id}"),
                provenance_detail: "event_anchor".into(),
            });
        }
    }

    // 5. episodic_items (console-memory/src/db.rs -> EP)
    if table_exists(conn, "episodic_items")? {
        let mut stmt = conn.prepare(
            "SELECT id, owner_agent_id, workspace_key, title, body, status, version, created_at, updated_at
             FROM episodic_items ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, Option<i64>>(7)?,
                r.get::<_, Option<i64>>(8)?,
            ))
        })?;
        for row in rows {
            let (id, owner, ws, title, body, status, version, created_at, updated_at) = row?;
            let orig_created = normalize_ts_ms(created_at).map(|ts| SortTimeCandidate {
                timestamp_ms: Some(ts),
                source: "episodic_items.created_at".into(),
                quality: TimeQuality::Exact,
            });
            let sort_mod = normalize_ts_ms(updated_at).map(|ts| SortTimeCandidate {
                timestamp_ms: Some(ts),
                source: "episodic_items.updated_at".into(),
                quality: TimeQuality::Approximate,
            });
            records.push(LegacyRecord::Object {
                source_table: "episodic_items".into(),
                old_id: id.to_string(),
                item_type: "episodic".into(),
                prefix: Prefix::Ep,
                member: pick_non_empty(owner.as_deref(), &policy.default_member),
                workspace: pick_non_empty(ws.as_deref(), &policy.default_workspace),
                title: title.clone(),
                body: format!(
                    "# {title}
{body}"
                ),
                legacy_status: status,
                event_time_ms: normalize_ts_ms(created_at),
                sort_times: SortTimeInputs {
                    original_created: orig_created,
                    earliest_create_audit: None,
                    earliest_traceable_version: None,
                    reliable_index_time: None,
                    sort_modified: sort_mod,
                    migration_time: make_migration_time_candidate(policy.migration_now_ms),
                },
                provenance_ref: format!("episodic_items:{id}"),
                provenance_detail: format!("legacy_version={version}"),
            });
        }
    }

    // 6. transcript_messages (console-memory/src/transcript.rs -> TX, verbatim body NEVER altered)
    if table_exists(conn, "transcript_messages")? {
        let mut stmt = conn.prepare(
            "SELECT id, session_key, host, agent_id, workspace_key, msg_uid, role, body, ts_ms, status, body_sha256, msg_seq
             FROM transcript_messages ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, i64>(8)?,
                r.get::<_, String>(9)?,
                r.get::<_, String>(10)?,
                r.get::<_, i64>(11)?,
            ))
        })?;
        for row in rows {
            let (
                id,
                session_key,
                host,
                agent_id,
                ws,
                msg_uid,
                role,
                body,
                ts_ms,
                status,
                legacy_sha256,
                msg_seq,
            ) = row?;
            let origin = if let Some(e) = policy
                .verified_tx_origins
                .get(&(policy.source_db_label.clone(), id.to_string()))
            {
                let computed = console_memory_v2::lane_onnx::artifact_sha256(body.as_bytes());
                if e.source_uid != msg_uid
                    || !e.body_sha256.eq_ignore_ascii_case(&computed)
                    || !legacy_sha256.eq_ignore_ascii_case(&computed)
                    || e.evidence_ref.trim().is_empty()
                    || e.host_source_version
                        .as_ref()
                        .is_some_and(|v| v.trim().is_empty())
                    || e.source_offset.is_some_and(|v| v < 0)
                {
                    return Err(MemoryError::Conflict(format!(
                        "verified legacy transcript provenance mismatches source row {}:{}",
                        policy.source_db_label, id
                    )));
                }
                if role=="machine"&&e.origin!=UtteranceOrigin::MachineInjection {
                    return Err(MemoryError::Conflict("verified machine role contradicts typed origin".into()));
                }
                e.origin
            } else {
                // A body that quotes a wake header is not proof that a machine sent it.
                UtteranceOrigin::UnknownPurpose
            };
            let chosen_time=verified_tx_event_time(policy,&id.to_string(),ts_ms,&role,msg_seq,origin)?;
            records.push(LegacyRecord::Transcript {
                source_table: "transcript_messages".into(),
                old_id: id.to_string(),
                member: pick_non_empty(agent_id.as_deref(), &policy.default_member),
                workspace: pick_non_empty(ws.as_deref(), &policy.default_workspace),
                session_key: session_key.clone(),
                msg_uid: msg_uid.clone(),
                role,
                body,
                legacy_status: status,
                event_time_ms: chosen_time,
                origin,
                source_label: format!("{host}:{session_key}:{msg_uid}"),
            });
        }
    }

    Ok(records)
}

/// Rewrite unambiguous legacy numeric references in non-transcript bodies:
/// - `item #12` -> `item <NEW_ID>`
/// - `[#12]` -> `[<NEW_ID>]`
/// - `mem:12` -> `<NEW_ID>`
/// - `tx:5` -> `<NEW_TX_ID>`
fn rewrite_numeric_refs(
    body: &str,
    item_map: &BTreeMap<String, String>,
    tx_map: &BTreeMap<String, String>,
) -> (String, usize) {
    let mut out = String::with_capacity(body.len() + 32);
    let bytes = body.as_bytes();
    let mut i = 0usize;
    let mut count = 0usize;

    while i < bytes.len() {
        // Pattern 1: "item #" + digits
        if bytes[i..].starts_with(b"item #") {
            let start_digits = i + 6;
            let mut end = start_digits;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end > start_digits {
                let num = &body[start_digits..end];
                if let Some(new_id) = item_map.get(num) {
                    out.push_str("item ");
                    out.push_str(new_id);
                    count += 1;
                    i = end;
                    continue;
                }
            }
        }
        // Pattern 2: "[#" + digits + "]"
        if bytes[i..].starts_with(b"[#") {
            let start_digits = i + 2;
            let mut end = start_digits;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end > start_digits && end < bytes.len() && bytes[end] == b']' {
                let num = &body[start_digits..end];
                if let Some(new_id) = item_map.get(num) {
                    out.push('[');
                    out.push_str(new_id);
                    out.push(']');
                    count += 1;
                    i = end + 1;
                    continue;
                }
            }
        }
        // Pattern 3: "mem:" + digits
        if bytes[i..].starts_with(b"mem:") {
            let start_digits = i + 4;
            let mut end = start_digits;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end > start_digits {
                let num = &body[start_digits..end];
                if let Some(new_id) = item_map.get(num) {
                    out.push_str(new_id);
                    count += 1;
                    i = end;
                    continue;
                }
            }
        }
        // Pattern 4: "tx:" + digits
        if bytes[i..].starts_with(b"tx:") {
            let start_digits = i + 3;
            let mut end = start_digits;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end > start_digits {
                let num = &body[start_digits..end];
                if let Some(new_id) = tx_map.get(num) {
                    out.push_str(new_id);
                    count += 1;
                    i = end;
                    continue;
                }
            }
        }
        // Advance one UTF-8 char
        let ch = body[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    (out, count)
}

// Digest the complete typed-source values under the pinned SQLite read transaction.
// Stream in deterministic declared primary-key order rather than retaining every
// encoded row in RAM. SQL identifiers are derived from fixed source schema/table
// catalogs and escaped; WITHOUT ROWID/composite primary keys are supported.
pub(crate) fn source_digest(c: &Connection) -> Result<String> {
    use rusqlite::types::ValueRef;
    let tables = [
        "items",
        "memos",
        "entries",
        "event_anchors",
        "episodic_items",
        "transcript_sessions",
        "transcript_messages",
        "item_history",
        "memos_history",
        "links",
        "event_links",
        "transcript_refs",
        "audit",
    ];
    let mut h = Sha1::new();
    h.update(b"lane4-source-digest-v2-stream");
    for table in tables {
        if !table_exists(c, table)? {
            continue;
        }
        h.update((table.len() as u64).to_be_bytes());
        h.update(table.as_bytes());
        let mut p = c.prepare(&format!("PRAGMA table_info({table})"))?;
        let mut keys = p
            .query_map([], |r| Ok((r.get::<_, i64>(5)?, r.get::<_, String>(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        keys.retain(|(rank, _)| *rank > 0);
        keys.sort_by_key(|(rank, _)| *rank);
        let order = if keys.is_empty() {
            "rowid".into()
        } else {
            keys.into_iter()
                .map(|(_, name)| format!("\"{}\"", name.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(",")
        };
        let mut stmt = c.prepare(&format!("SELECT * FROM {table} ORDER BY {order}"))?;
        let n = stmt.column_count();
        h.update((n as u64).to_be_bytes());
        for name in stmt.column_names() {
            h.update((name.len() as u64).to_be_bytes());
            h.update(name.as_bytes());
        }
        let mut rows = stmt.query([])?;
        let mut count = 0u64;
        while let Some(row) = rows.next()? {
            h.update(b"\x01");
            count += 1;
            for i in 0..n {
                match row.get_ref(i)? {
                    ValueRef::Null => {
                        h.update([0]);
                        h.update(0u64.to_be_bytes());
                    }
                    ValueRef::Integer(v) => {
                        h.update([1]);
                        h.update(8u64.to_be_bytes());
                        h.update(v.to_be_bytes());
                    }
                    ValueRef::Real(v) => {
                        h.update([2]);
                        h.update(8u64.to_be_bytes());
                        h.update(v.to_bits().to_be_bytes());
                    }
                    ValueRef::Text(v) => {
                        h.update([3]);
                        h.update((v.len() as u64).to_be_bytes());
                        h.update(v);
                    }
                    ValueRef::Blob(v) => {
                        h.update([4]);
                        h.update((v.len() as u64).to_be_bytes());
                        h.update(v);
                    }
                }
            }
        }
        h.update(b"\x00");
        h.update(count.to_be_bytes());
    }
    Ok(format!("{:x}", h.finalize()))
}

fn source_row_digest(c: &Connection, table: &str, old: &str) -> Result<String> {
    use rusqlite::types::ValueRef;
    if !matches!(
        table,
        "items" | "memos" | "entries" | "event_anchors" | "episodic_items" | "transcript_messages"
    ) {
        return Err(MemoryError::InvalidArgument(
            "unknown legacy row table".into(),
        ));
    }
    let mut q = c.prepare(&format!("SELECT * FROM {table} WHERE id=?1"))?;
    let count = q.column_count();
    let mut h = Sha1::new();
    for name in q.column_names() {
        h.update((name.len() as u64).to_be_bytes());
        h.update(name.as_bytes());
    }
    let mut rows = q.query([old])?;
    let Some(row) = rows.next()? else {
        return Err(MemoryError::Conflict(format!(
            "legacy source row missing: {table}:{old}"
        )));
    };
    for i in 0..count {
        let (ty, b): (u8, Vec<u8>) = match row.get_ref(i)? {
            ValueRef::Null => (0, vec![]),
            ValueRef::Integer(v) => (1, v.to_be_bytes().to_vec()),
            ValueRef::Real(v) => (2, v.to_bits().to_be_bytes().to_vec()),
            ValueRef::Text(v) => (3, v.to_vec()),
            ValueRef::Blob(v) => (4, v.to_vec()),
        };
        h.update([ty]);
        h.update((b.len() as u64).to_be_bytes());
        h.update(&b);
    }
    if rows.next()?.is_some() {
        return Err(MemoryError::Conflict(format!(
            "ambiguous legacy row: {table}:{old}"
        )));
    }
    Ok(format!("{:x}", h.finalize()))
}
fn route_table(kind: &str) -> &str {
    match kind {
        "item" => "items",
        "memo" => "memos",
        "episodic" => "episodic_items",
        "event" => "event_anchors",
        "transcript" => "transcript_messages",
        x => x,
    }
}
fn mapping_target(
    store: &MemoryStore,
    db: &str,
    table: &str,
    old: &str,
) -> Result<Option<(i64, String)>> {
    let d:Option<(Option<i64>,Option<String>,String,String,String)>=store.core().query_row(
        "SELECT new_internal_id,new_display_id,disposition,member,workspace FROM lane4_migration_dispositions
         WHERE source_db=?1 AND source_table=?2 AND old_id=?3 AND active=1",
        params![db,table,old],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional()?;
    let Some((Some(iid), Some(disp), kind, member, workspace)) = d else {
        return Ok(None);
    };
    let actual: Option<(String, i64)> = if table == "transcript_messages" {
        store
            .transcript()
            .query_row(
                "SELECT display_id,forgotten FROM transcript_entries WHERE internal_id=?1",
                [iid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
    } else {
        store
            .core()
            .query_row(
                "SELECT display_id,forgotten FROM content_objects WHERE internal_id=?1",
                [iid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
    };
    if actual.as_ref() != Some(&(disp.clone(), 0)) {
        return Err(MemoryError::Conflict(format!(
            "migration target missing/forgotten/mismatched: {db}:{table}:{old}"
        )));
    }
    if kind != "merged" {
        let count:i64=store.core().query_row(
            "SELECT COUNT(*) FROM offline_id_map WHERE source_db=?1 AND old_id=?2 AND member=?3 AND workspace=?4 AND new_internal_id=?5 AND new_display_id=?6
             AND (item_type=?7 OR substr(item_type,1,length(?7)+1)=?7||':')",
             params![db,old,member,workspace,iid,disp,table],|r|r.get(0))?;
        if count != 1 {
            return Err(MemoryError::Conflict(format!(
                "migration target mapping invalid: {db}:{table}:{old}"
            )));
        }
    }
    Ok(Some((iid, disp)))
}
#[derive(Debug)]
enum Endpoint {
    Found(String, String),
    Pending,
    Missing,
    Ambiguous,
    Undeclared,
}
fn endpoint(store: &MemoryStore, db: &str, kind: &str, old: &str) -> Result<Endpoint> {
    let table = route_table(kind);
    if let Some((_, display)) = mapping_target(store, db, table, old)? {
        return Ok(Endpoint::Found(db.into(), display));
    }
    let routes: Vec<String> = {
        let mut q=store.core().prepare("SELECT target_db FROM lane4_source_routes WHERE source_db=?1 AND target_table=?2 ORDER BY target_db")?;
        let a = q
            .query_map(params![db, table], |r| r.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        a
    };
    if routes.is_empty() {
        return Ok(Endpoint::Undeclared);
    }
    let mut hits = Vec::new();
    let mut pending = false;
    for target in routes {
        // Do not select a candidate until all declared namespaces have completed.
        let complete:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_source_state WHERE source_db=?1 AND status='completed')",[&target],|r|r.get(0))?;
        if !complete {
            pending = true;
            continue;
        }
        if let Some((_, display)) = mapping_target(store, &target, table, old)? {
            hits.push((target, display))
        }
    }
    if hits.len() > 1 {
        return Ok(Endpoint::Ambiguous);
    }
    if pending {
        return Ok(Endpoint::Pending);
    }
    Ok(match hits.pop() {
        Some((db, id)) => Endpoint::Found(db, id),
        None => Endpoint::Missing,
    })
}
fn endpoint_columns(e: Endpoint) -> (String, Option<String>, &'static str) {
    match e {
        Endpoint::Found(db, d) => (db, Some(d), "resolved"),
        Endpoint::Pending => ("".into(), None, "pending_external_source"),
        Endpoint::Missing => ("".into(), None, "missing_source"),
        Endpoint::Ambiguous => ("".into(), None, "ambiguous_conflict"),
        Endpoint::Undeclared => ("".into(), None, "dangling"),
    }
}
fn resolve_link(
    store: &MemoryStore,
    row: i64,
    source_db: &str,
    sk: &str,
    so: &str,
    dk: &str,
    dold: &str,
) -> Result<String> {
    let (sdb, sid, ss) = endpoint_columns(endpoint(store, source_db, sk, so)?);
    let (ddb, did, ds) = endpoint_columns(endpoint(store, source_db, dk, dold)?);
    let status = if ss == "resolved" && ds == "resolved" {
        "resolved"
    } else if ss == "ambiguous_conflict" || ds == "ambiguous_conflict" {
        "ambiguous_conflict"
    } else if ss == "pending_external_source" || ds == "pending_external_source" {
        "pending_external_source"
    } else if ss == "missing_source" || ds == "missing_source" {
        "missing_source"
    } else {
        "dangling"
    };
    store.core().execute(
        "UPDATE lane4_migration_links SET src_source_db=?1,src_new_display_id=?2,dst_source_db=?3,dst_new_display_id=?4,status=?5 WHERE id=?6 AND active=1",
        params![sdb,sid,ddb,did,status,row])?;
    Ok(status.into())
}
fn backfill_links(store: &MemoryStore) -> Result<()> {
    // Re-resolve all active edges, including cross-source ones invalidated by rollback.
    let rows: Vec<(i64, String, String, String, String, String)> = {
        let mut q=store.core().prepare("SELECT id,source_db,src_kind,src_old_id,dst_kind,dst_old_id FROM lane4_migration_links WHERE active=1 ORDER BY id")?;
        let a = q
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        a
    };
    for (id, db, sk, so, dk, dold) in rows {
        resolve_link(store, id, &db, &sk, &so, &dk, &dold)?;
    }
    Ok(())
}
fn batch_receipt(store: &MemoryStore, batch: i64) -> Result<String> {
    let rows: Vec<(String, String, String, String, String, String)> = {
        let mut q=store.core().prepare("SELECT source_table,old_id,disposition,coalesce(new_display_id,''),target_status,record_sha1
             FROM lane4_migration_dispositions WHERE batch_id=?1 AND active=1 ORDER BY source_table,old_id")?;
        let a = q
            .query_map([batch], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        a
    };
    Ok(sha1_hex(&format!("{batch}:{rows:?}")))
}
fn seal_receipts(store: &MemoryStore, source_db: &str) -> Result<()> {
    let batches: Vec<i64> = {
        let mut q=store.core().prepare("SELECT batch_id FROM lane4_migration_batches WHERE source_db=?1 AND status='committed'")?;
        let a = q
            .query_map([source_db], |r| r.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        a
    };
    for b in batches {
        store.core().execute(
            "UPDATE lane4_migration_batches SET receipt_sha1=?1 WHERE batch_id=?2",
            params![batch_receipt(store, b)?, b],
        )?;
    }
    Ok(())
}
fn check_receipts(store: &MemoryStore, source_db: &str) -> Result<()> {
    let mut q=store.core().prepare("SELECT batch_id,receipt_sha1 FROM lane4_migration_batches WHERE source_db=?1 AND status='committed'")?;
    let rows = q.query_map([source_db], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (b, expected) = row?;
        if expected.is_empty() || batch_receipt(store, b)? != expected {
            return Err(MemoryError::Conflict(format!(
                "migration batch receipt mismatch for {source_db}:{b}"
            )));
        }
    }
    Ok(())
}
// The same read-only enumeration drives migration and independent reconciliation.
fn visit_legacy_links(
    legacy_conn: &Connection,
    mut record_link: impl FnMut(&str, &str, &str, &str, &str, &str, Option<i64>) -> Result<()>,
) -> Result<()> {
    if table_exists(&legacy_conn, "links")? {
        let mut stmt = legacy_conn
            .prepare("SELECT src, dst, kind, created_at FROM links ORDER BY src, dst")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<i64>>(3)?,
            ))
        })?;
        for row in rows {
            let (src, dst, kind, ts) = row?;
            record_link(
                "links",
                "item",
                &src.to_string(),
                "item",
                &dst.to_string(),
                &kind,
                ts,
            )?;
        }
    }

    if table_exists(&legacy_conn, "event_links")? {
        let mut stmt = legacy_conn.prepare(
            "SELECT event_id, target_kind, target_id, created_at FROM event_links ORDER BY event_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<i64>>(3)?,
            ))
        })?;
        for row in rows {
            let (evt_id, target_kind, target_id, ts) = row?;
            record_link(
                "event_links",
                "event",
                &evt_id,
                &target_kind,
                &target_id,
                "event_link",
                ts,
            )?;
        }
    }

    if table_exists(&legacy_conn, "transcript_refs")? {
        let mut stmt = legacy_conn.prepare(
            "SELECT item_id, tx_id, stance, created_at FROM transcript_refs ORDER BY item_id, tx_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<i64>>(3)?,
            ))
        })?;
        for row in rows {
            let (item_id, tx_id, stance, ts) = row?;
            record_link(
                "transcript_refs",
                "item",
                &item_id.to_string(),
                "transcript",
                &tx_id.to_string(),
                &stance,
                ts,
            )?;
        }
    }

    if table_exists(&legacy_conn, "episodic_items")? {
        let mut stmt = legacy_conn
            .prepare("SELECT id, event_id, source_tx_refs_json, created_at FROM episodic_items")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<i64>>(3)?,
            ))
        })?;
        for row in rows {
            let (ep_id, event_id, refs_json, ts) = row?;
            if let Some(eid) = event_id.filter(|s| !s.trim().is_empty()) {
                record_link(
                    "episodic_items",
                    "episodic",
                    &ep_id.to_string(),
                    "event",
                    &eid,
                    "belongs_to_event",
                    ts,
                )?;
            }
            if let Ok(JsonValue::Array(arr)) = parse_json(&refs_json) {
                for item in arr {
                    if let Some(tx_num) = item.as_i64() {
                        record_link(
                            "episodic_items",
                            "episodic",
                            &ep_id.to_string(),
                            "transcript",
                            &tx_num.to_string(),
                            "source_tx_ref",
                            ts,
                        )?;
                    }
                }
            }
        }
    }

    if table_exists(&legacy_conn, "memos")? {
        let mut stmt = legacy_conn.prepare(
            "SELECT id, source_item_id, created_at FROM memos WHERE source_item_id IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<i64>>(2)?,
            ))
        })?;
        for row in rows {
            let (memo_id, src_item_id, ts) = row?;
            record_link(
                "memos",
                "memo",
                &memo_id.to_string(),
                "item",
                &src_item_id.to_string(),
                "derived_from_item",
                ts,
            )?;
        }
    }

    if table_exists(&legacy_conn, "event_anchors")? {
        let mut stmt = legacy_conn.prepare(
            "SELECT id, parent_event_id, created_at FROM event_anchors WHERE parent_event_id IS NOT NULL AND parent_event_id != ''",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<i64>>(2)?,
            ))
        })?;
        for row in rows {
            let (evt_id, parent_id, ts) = row?;
            record_link(
                "event_anchors",
                "event",
                &evt_id,
                "event",
                &parent_id,
                "parent_event",
                ts,
            )?;
        }
    }

    Ok(())
}

include!("lane4_tx_metadata.inc.rs");
fn normalize_legacy_tx_status(s:&str)->Option<&'static str>{
    match s{"active"=>Some("active"),"superseded"|"superseded_branch"=>Some("superseded"),"deleted"=>Some("deleted"),"truncated"=>Some("truncated"),_=>None}
}
fn bind_legacy_origin(
    store: &MemoryStore,
    policy: &MigrationPolicy,
    old: &str,
    iid: i64,
    uid: &str,
    role: &str,
    body: &str,
    origin: UtteranceOrigin,
    event: i64,
    legacy_status:&str,
) -> Result<()> {
    let verified = policy
        .verified_tx_origins
        .get(&(policy.source_db_label.clone(), old.to_string()));
    let state = if verified.is_some() {
        "verified"
    } else {
        "unverified"
    };
    let raw_only = legacy_status!="active" || verified.is_none_or(|e| e.raw_only)
        || origin == UtteranceOrigin::UnknownPurpose
        || event < console_memory_v2::FORMAL_ACTIVATION_BEIJING_MS;
    let hash = console_memory_v2::lane_onnx::artifact_sha256(body.as_bytes());
    let (evidence, version, offset) = verified
        .map(|v| {
            (
                Some(v.evidence_ref.as_str()),
                v.host_source_version.as_deref(),
                v.source_offset,
            )
        })
        .unwrap_or((None, None, None));
    store.core().execute("INSERT INTO lane4_tx_origin_ledger(transcript_internal_id,source_db,old_id,source_uid,body_sha256,original_role,origin,evidence_ref,host_source_version,source_offset,raw_only,state)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12) ON CONFLICT(transcript_internal_id) DO NOTHING",
        params![iid,policy.source_db_label,old,uid,hash,role,origin.as_str(),evidence,version,offset,raw_only,state])?;
    let matched:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_tx_origin_ledger WHERE transcript_internal_id=?1 AND source_db=?2 AND old_id=?3 AND source_uid=?4 AND body_sha256=?5 AND original_role=?6 AND origin=?7 AND evidence_ref IS ?8 AND host_source_version IS ?9 AND source_offset IS ?10 AND raw_only=?11 AND state=?12)",
        params![iid,policy.source_db_label,old,uid,hash,role,origin.as_str(),evidence,version,offset,raw_only,state],|r|r.get(0))?;
    if !matched {
        return Err(MemoryError::Conflict(
            "existing origin evidence differs from migration policy".into(),
        ));
    }
    record_verified_tx_time(store,policy,old,iid,uid,role,&hash,event)?;
    if raw_only {
        store.transcript().execute(
            "UPDATE transcript_entries SET capture_mode='raw' WHERE internal_id=?1",
            [iid],
        )?;
    }
    Ok(())
}
// Publish only fields with source evidence into v2 read models. A fallback migration
// label is useful for bookkeeping but is not authority to expose content to a member.
fn projection(
    store: &MemoryStore,
    db: &str,
    table: &str,
    old: &str,
    kind: &str,
    iid: i64,
    state: &str,
    detail: &str,
) -> Result<()> {
    store.core().execute("INSERT INTO lane4_read_projection VALUES(?1,?2,?3,?4,?5,?6,?7)
     ON CONFLICT(source_db,source_table,old_id,projection_kind,target_internal_id) DO UPDATE SET state=excluded.state,detail=excluded.detail",
     params![db,table,old,kind,iid,state,detail])?;
    Ok(())
}

fn proven_scope(c: &Connection, table: &str, old: &str) -> Result<Option<(String, String)>> {
    if table == "entries" {
        let row: Option<(
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        )> = c
            .query_row(
                "SELECT track,scope,agent_key,workspace_key FROM entries WHERE id=?1",
                [old],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((Some(track), Some(scope), member, workspace)) = row else {
            return Ok(None);
        };
        let ws = match scope.as_str() {
            "workspace" => workspace.filter(|w| !w.trim().is_empty()),
            "global" | "user-global" if workspace.as_deref().unwrap_or("").trim().is_empty() => {
                Some(String::new())
            }
            _ => None,
        };
        let member = match track.as_str() {
            "agent" => member.filter(|m| !m.trim().is_empty() && m != "shared"),
            "shared" => Some("shared".into()),
            _ => None,
        };
        return Ok(member.zip(ws));
    }
    if table == "memos" {
        if !table_exists(c, "items")? {
            return Ok(None);
        }
        let row:Option<(Option<String>,i64,Option<String>,Option<String>)>=c.query_row(
          "SELECT m.owner_agent,m.shared,i.agent_key,i.workspace_key FROM memos m JOIN items i ON i.id=m.source_item_id WHERE m.id=?1",
          [old],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
        let Some((Some(owner), shared, Some(item_owner), Some(ws))) = row else {
            return Ok(None);
        };
        // The old memo has no workspace field. An exact foreign-key source item
        // with matching owner and explicit workspace is evidence, not a default.
        if owner.trim().is_empty()
            || owner != item_owner
            || ws.trim().is_empty()
            || !matches!(shared, 0 | 1)
        {
            return Ok(None);
        }
        return Ok(Some((
            if shared == 1 { "shared".into() } else { owner },
            ws,
        )));
    }
    let sql = match table {
        "items" => "SELECT agent_key,workspace_key FROM items WHERE id=?1",
        "event_anchors" => "SELECT owner_agent_id,workspace_key FROM event_anchors WHERE id=?1",
        "episodic_items" => "SELECT owner_agent_id,workspace_key FROM episodic_items WHERE id=?1",
        _ => return Ok(None),
    };
    let scope: Option<(Option<String>, Option<String>)> = c
        .query_row(sql, [old], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    Ok(scope
        .and_then(|(m, w)| Some((m?, w?)))
        .filter(|(m, w)| !m.trim().is_empty() && !w.trim().is_empty()))
}
include!("lane4_shared_scope.inc.rs");
include!("lane4_memo_scope.inc.rs");
include!("lane4_resident_scope.inc.rs");
include!("lane4_event_scope.inc.rs");
include!("lane4_item_lifecycle.inc.rs");
fn persist_workspace_bindings(store: &mut MemoryStore, policy: &MigrationPolicy) -> Result<()> {
    store.init_phase4()?;
    for ((db, legacy), b) in &policy.verified_workspace_bindings {
        if db != &policy.source_db_label {
            continue;
        }
        if legacy.trim().is_empty() || b.evidence_ref.trim().is_empty() {
            return Err(MemoryError::InvalidArgument(
                "workspace binding needs exact old key and provenance".into(),
            ));
        }
        let Some(ws) = store.resolve_workspace_by_path(&b.abs_path)? else {
            return Err(MemoryError::Conflict(
                "workspace binding target not registered".into(),
            ));
        };
        if ws.internal_id != b.workspace_internal_id || ws.archived {
            return Err(MemoryError::Conflict(
                "workspace binding target changed/archived".into(),
            ));
        }
        store.core().execute("INSERT INTO lane4_workspace_bindings VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(source_db,legacy_workspace) DO NOTHING",params![db,legacy,ws.internal_id,ws.display_id,ws.abs_path,b.evidence_ref])?;
        let matched:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_workspace_bindings WHERE source_db=?1 AND legacy_workspace=?2 AND workspace_internal_id=?3 AND scope_key=?4 AND abs_path=?5 AND evidence_ref=?6)",params![db,legacy,ws.internal_id,ws.display_id,ws.abs_path,b.evidence_ref],|r|r.get(0))?;
        if !matched {
            return Err(MemoryError::Conflict(
                "workspace binding conflicts with prior plan".into(),
            ));
        }
    }
    Ok(())
}
fn bound_workspace(store: &MemoryStore, db: &str, legacy: &str) -> Result<Option<(i64, String)>> {
    let b:Option<(i64,String,String)>=store.core().query_row("SELECT workspace_internal_id,scope_key,abs_path FROM lane4_workspace_bindings WHERE source_db=?1 AND legacy_workspace=?2",params![db,legacy],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    if let Some((iid, key, path)) = b {
        let Some(ws) = store.resolve_workspace_by_path(&path)? else {
            return Err(MemoryError::Conflict(
                "workspace binding lost target registry".into(),
            ));
        };
        if ws.internal_id != iid || ws.display_id != key || ws.archived {
            return Err(MemoryError::Conflict(
                "workspace binding registry mismatch".into(),
            ));
        }
        Ok(Some((iid, key)))
    } else {
        Ok(None)
    }
}
fn projected_scope(
    store: &MemoryStore,
    db: &str,
    member: &str,
    legacy: &str,
) -> Result<Option<(String, String)>> {
    let Some((wid, key)) = bound_workspace(store, db, legacy)? else {
        return Ok(Some((member.into(), legacy.into())));
    };
    if member == "shared" {
        return Ok(Some((member.into(), key)));
    }
    let allowed: bool = store.core().query_row(
        "SELECT EXISTS(SELECT 1 FROM phase4_workspace_members WHERE workspace_id=?1 AND member=?2)",
        params![wid, member],
        |r| r.get(0),
    )?;
    Ok(allowed.then(|| (member.into(), key)))
}
fn materialize_read_models(store: &MemoryStore, c: &Connection, db: &str) -> Result<()> {
    let has_tx_meta=table_exists(c,"transcript_messages")?&&column_exists(c,"transcript_messages","meta_json")?;
    use console_memory_v2::{lane1_topic_event::init_topic_event_tables, MemoryLayer};
    init_topic_event_tables(store)?;
    console_memory_v2::lane1_vector_model::init_vector_model_tables(store)?;
    if table_exists(c, "transcript_refs")?
        && column_exists(c, "transcript_refs", "session_key")?
        && column_exists(c, "transcript_refs", "msg_uid")?
    {
        let mut q=c.prepare("SELECT CAST(item_id AS TEXT),CAST(tx_id AS TEXT),stance,session_key,msg_uid FROM transcript_refs")?;
        let rows = q.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        for row in rows {
            let (item, tx, stance, session, uid) = row?;
            let link:Option<i64>=store.core().query_row("SELECT id FROM lane4_migration_links WHERE source_db=?1 AND source_table='transcript_refs' AND src_kind='item' AND src_old_id=?2 AND dst_kind='transcript' AND dst_old_id=?3 AND rel_kind=?4 AND active=1",params![db,item,tx,stance],|r|r.get(0)).optional()?;
            if let Some(link) = link {
                store.core().execute("INSERT INTO lane4_relation_tx_evidence VALUES(?1,?2,?3) ON CONFLICT(link_id) DO NOTHING",params![link,session,uid])?;
            }
        }
    }
    for d in list_dispositions(store, db)? {
        let Some(iid) = d.new_internal_id else {
            continue;
        };
        let old = &d.old_id;
        if d.disposition == Disposition::Merged {
            projection(
                store,
                db,
                &d.source_table,
                old,
                "scope",
                iid,
                "gap",
                "legacy merged alias; canonical scope only",
            )?;
            continue;
        }
        if d.source_table == "transcript_messages" {
            record_tx_source_metadata(store,c,db,old,iid,has_tx_meta)?;
            type Src = (
                String,
                String,
                String,
                String,
                String,
                i64,
                String,
                String,
                String,
                i64,
                String,
                i64,
            );
            let row:Src=c.query_row("SELECT session_key,host,agent_id,session_id,workspace_key,msg_seq,msg_uid,role,body,ts_ms,body_sha256,ingested_at FROM transcript_messages WHERE id=?1",[old],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?,r.get(9)?,r.get(10)?,r.get(11)?)))?;
            let (
                session_key,
                host,
                member,
                session,
                ws,
                seq,
                uid,
                role,
                body,
                ts,
                old_hash,
                ingested,
            ) = row;
            let (actual_event,time_source)=verified_tx_target_time(store,db,old,iid,ts,&uid,&role,seq,&old_hash)?;
            let source_status = normalize_legacy_tx_status(&d.legacy_status).unwrap_or("unknown");
            // Hash is evidence from old source, not a fabricated host version.
            let actual_hash = console_memory_v2::lane_onnx::artifact_sha256(body.as_bytes());
            let known_status = matches!(
                source_status,
                "active" | "superseded" | "deleted" | "truncated"
            );
            let metadata_complete = [&session_key, &host, &member, &session, &ws, &uid]
                .iter()
                .all(|x| !x.trim().is_empty());
            if !metadata_complete
                || !known_status
                || !old_hash.eq_ignore_ascii_case(&actual_hash)
                || normalize_ts_ms(Some(ts)).is_none()
                || normalize_ts_ms(Some(ingested)).is_none()
            {
                projection(
                    store,
                    db,
                    &d.source_table,
                    old,
                    "formal_capture",
                    iid,
                    "gap",
                    "incomplete identity, unsupported legacy status, invalid source hash or time",
                )?;
                continue;
            }
            let Some((member, ws)) = projected_scope(store, db, &member, &ws)? else {
                projection(
                    store,
                    db,
                    &d.source_table,
                    old,
                    "formal_capture",
                    iid,
                    "gap",
                    "workspace binding lacks confirmed member access",
                )?;
                continue;
            };
            let display = d
                .new_display_id
                .as_deref()
                .ok_or_else(|| MemoryError::Conflict("transcript display ID missing".into()))?;
            let (recorded_body, origin): (String, String) = store.transcript().query_row(
                "SELECT body,origin_classification FROM transcript_entries WHERE internal_id=?1",
                [iid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if recorded_body != body {
                return Err(MemoryError::Conflict(
                    "projected transcript bytes differ".into(),
                ));
            }
            // The legacy collector discarded host source_version. Use an explicit
            // namespace-qualified *legacy row* version and retain its exact source hash.
            let (verified_version,offset):(Option<String>,Option<i64>)=store.core().query_row("SELECT host_source_version,source_offset FROM lane4_tx_origin_ledger WHERE transcript_internal_id=?1",[iid],|r|Ok((r.get(0)?,r.get(1)?)))?;
            let version = verified_version.unwrap_or_else(|| {
                format!(
                    "legacy-row:{}:{}:{}",
                    db,
                    old,
                    old_hash.to_ascii_lowercase()
                )
            });
            let recorded_role = if origin == "machine_injection" && role == "user" {
                "machine"
            } else {
                &role
            };
            store.transcript().execute(
                "INSERT INTO formal_capture_sources(transcript_internal_id,display_id,host,member,workspace,session_id,source_uid,role,sequence,source_offset,source_version,source_status,event_time_ms,time_source,body_hash,recorded_at_ms)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?15,?10,?11,?12,?16,?13,?14)
                 ON CONFLICT(transcript_internal_id) DO NOTHING",
                params![iid,display,host,member,ws,session,uid,recorded_role,seq,version,source_status,actual_event,sha1_hex(&body),normalize_ts_ms(Some(ingested)),offset,time_source])?;
            let matches:bool=store.transcript().query_row(
                "SELECT EXISTS(SELECT 1 FROM formal_capture_sources WHERE transcript_internal_id=?1 AND display_id=?2 AND host=?3 AND member=?4 AND workspace=?5 AND session_id=?6 AND source_uid=?7 AND role=?8 AND sequence=?9 AND source_version=?10 AND source_status=?11 AND body_hash=?12 AND source_offset IS ?13 AND event_time_ms=?14 AND time_source=?15)",
                params![iid,display,host,member,ws,session,uid,recorded_role,seq,version,source_status,sha1_hex(&body),offset,actual_event,time_source],|r|r.get(0))?;
            if !matches {
                return Err(MemoryError::Conflict(
                    "formal capture projection mismatch".into(),
                ));
            }
            store.core().execute("INSERT INTO lane4_tx_projection_evidence VALUES(?1,?2,?3,?4,?5) ON CONFLICT(transcript_internal_id) DO NOTHING",params![iid,session_key,db,old,actual_hash])?;
            projection(
                store,
                db,
                &d.source_table,
                old,
                "formal_capture",
                iid,
                "materialized",
                "exact legacy metadata; legacy-row-derived version (not host original)",
            )?;
            continue;
        }
        let Some(object) = store.get_object(iid)? else {
            return Err(MemoryError::Conflict("projection object absent".into()));
        };
        if d.source_table=="items"{record_item_lifecycle_projection(store,c,db,old,iid,&d.disposition)?;}
        let is_handover = object.prefix == Prefix::Ho;
        if is_handover && d.source_table=="items" { record_handover_scope(store,c,db,&d,iid)?; }
        let kind = if is_handover { "handover" } else { "scope" };
        let Some((member, legacy_ws, shared_proof)) = proven_scope_with_shared(store,c,db,&d.source_table,old,object.prefix)? else {
            projection(
                store,
                db,
                &d.source_table,
                old,
                kind,
                iid,
                "gap",
                "no explicit legacy member and workspace; withheld from ordinary reads",
            )?;
            continue;
        };
        if is_handover {
            let binding = bound_workspace(store, db, &legacy_ws)?;
            let scope = projected_scope(store, db, &member, &legacy_ws)?;
            if d.legacy_status != "active"
                || d.sort_time_quality != "exact"
                || d.sort_time_ms.is_none()
                || member == "shared"
                || scope.is_none()
                || binding.is_none()
            {
                projection(store,db,&d.source_table,old,"handover",iid,"gap","handover needs active source, exact creation time, explicit registered workspace and author membership")?;
                continue;
            }
            let (wid, _) = binding.unwrap();
            let time = d.sort_time_ms.unwrap();
            store.core().execute("INSERT INTO phase4_work_handovers(handover_id,workspace_id,member,created_at_ms) VALUES(?1,?2,?3,?4) ON CONFLICT(handover_id) DO NOTHING",params![iid,wid,member,time])?;
            let correct:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM phase4_work_handovers WHERE handover_id=?1 AND workspace_id=?2 AND member=?3 AND created_at_ms=?4)",params![iid,wid,member,time],|r|r.get(0))?;
            if !correct {
                return Err(MemoryError::Conflict(
                    "existing handover read model differs".into(),
                ));
            }
            projection(
                store,
                db,
                &d.source_table,
                old,
                "handover",
                iid,
                "materialized",
                "explicit old author/workspace binding and exact creation time; no private grant",
            )?;
            continue;
        }
        let Some((member, ws)) = projected_scope(store, db, &member, &legacy_ws)? else {
            projection(
                store,
                db,
                &d.source_table,
                old,
                "scope",
                iid,
                "gap",
                "workspace binding lacks confirmed member access",
            )?;
            continue;
        };
        if d.legacy_status != "active" && !is_historical_archive(&d.legacy_status) {
            projection(
                store,
                db,
                &d.source_table,
                old,
                "scope",
                iid,
                "gap",
                "legacy object not active or archive; no ordinary recall",
            )?;
            continue;
        }
        let Some(layer) = MemoryLayer::from_prefix(object.prefix) else {
            projection(
                store,
                db,
                &d.source_table,
                old,
                "scope",
                iid,
                "gap",
                "not a supported active memory layer",
            )?;
            continue;
        };
        store.core().execute("INSERT INTO memory_layer_scope(object_internal_id,layer,member,workspace,updated_at_ms) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(object_internal_id) DO NOTHING",
           params![iid,layer.as_str(),member,ws,object.modified_at_ms])?;
        let matches:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_layer_scope WHERE object_internal_id=?1 AND layer=?2 AND member=?3 AND workspace=?4)",params![iid,layer.as_str(),member,ws],|r|r.get(0))?;
        if !matches {
            return Err(MemoryError::Conflict(
                "existing scope differs from explicit legacy scope".into(),
            ));
        }
        projection(
            store,
            db,
            &d.source_table,
            old,
            "scope",
            iid,
            "materialized",
            "explicit legacy member/workspace",
        )?;
        if let Some(proof)=shared_proof.as_ref() {
            if proof.event.is_none(){record_shared_scope(store,db,old,iid,&ws,proof)?;}
            else if is_historical_archive(&d.legacy_status){record_event_scope(store,db,old,iid,&ws,proof.event.as_ref().unwrap(),None)?;}
        }
        if is_historical_archive(&d.legacy_status) {
            continue;
        }
        if d.source_table == "event_anchors" {
            let (title, cues, event, created): (String, String, Option<i64>, Option<i64>) = c
                .query_row(
                    "SELECT title,cues_json,first_ts,created_at FROM event_anchors WHERE id=?1",
                    [old],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )?;
            let (Some(event), Some(created)) = (normalize_ts_ms(event), normalize_ts_ms(created))
            else {
                projection(
                    store,
                    db,
                    &d.source_table,
                    old,
                    "event",
                    iid,
                    "gap",
                    "legacy event time absent",
                )?;
                continue;
            };
            store.core().execute("INSERT INTO lane1_event_anchors(display_id,title,summary,event_time_ms,workspace,created_by,created_at_ms)
                VALUES(?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(display_id) DO NOTHING",
                params![object.display_id,title,cues,event,ws,member,created])?;
            let matches:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane1_event_anchors WHERE display_id=?1 AND title=?2 AND summary=?3 AND event_time_ms=?4 AND workspace=?5 AND created_by=?6 AND created_at_ms=?7)",params![object.display_id,title,cues,event,ws,member,created],|r|r.get(0))?;
            if !matches {
                return Err(MemoryError::Conflict("event projection mismatch".into()));
            }
            projection(
                store,
                db,
                &d.source_table,
                old,
                "event",
                iid,
                "materialized",
                "exact legacy event ID/title/cues/time/scope",
            )?;
            if let Some(p)=shared_proof.as_ref().and_then(|p|p.event.as_ref()){
                let event_id:i64=store.core().query_row("SELECT event_id FROM lane1_event_anchors WHERE display_id=?1",[&object.display_id],|r|r.get(0))?;
                record_event_scope(store,db,old,iid,&ws,p,Some(event_id))?;
            }
        }
        if d.source_table == "episodic_items" {
            let (title,cues,refs,emotion,created):(String,String,String,Option<String>,i64)=c.query_row("SELECT title,cues_json,source_tx_refs_json,emotion_snapshot_json,created_at FROM episodic_items WHERE id=?1",[old],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
            let Some(created) = normalize_ts_ms(Some(created)) else {
                projection(
                    store,
                    db,
                    &d.source_table,
                    old,
                    "episodic",
                    iid,
                    "gap",
                    "episodic created_at absent",
                )?;
                continue;
            };
            // Preserve raw reference evidence only in migration link ledger, not a
            // business field that expects new IDs. Relation projection follows below.
            let _ = refs;
            store.core().execute("INSERT INTO lane1_episodic_meta(object_internal_id,owner_member,title,cues,source_refs,emotion_snapshot,is_formal,created_at_ms)
              VALUES(?1,?2,?3,?4,'',?5,1,?6) ON CONFLICT(object_internal_id) DO NOTHING",params![iid,member,title,cues,emotion,created])?;
            projection(
                store,
                db,
                &d.source_table,
                old,
                "episodic",
                iid,
                "materialized",
                "active legacy episode metadata; related source refs remapped separately",
            )?;
        }
    }
    Ok(())
}

fn model_scope(
    store: &MemoryStore,
    kind: &str,
    iid: i64,
) -> Result<Option<(String, String, String)>> {
    if kind == "transcript" {
        Ok(store.transcript().query_row("SELECT member,workspace,'TX' FROM formal_capture_sources WHERE transcript_internal_id=?1 AND source_status='active'",[iid],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?)
    } else {
        Ok(store.core().query_row("SELECT s.member,s.workspace,o.prefix FROM memory_layer_scope s JOIN content_objects o ON o.internal_id=s.object_internal_id WHERE o.internal_id=?1 AND o.deleted=0 AND o.forgotten=0 AND NOT EXISTS(SELECT 1 FROM lane1_object_archive_state a WHERE a.object_internal_id=o.internal_id AND a.archived<>0)",[iid],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?)
    }
}
fn relation_projection(store: &MemoryStore, link: i64, state: &str, detail: &str) -> Result<()> {
    store.core().execute("INSERT INTO lane4_relation_projection VALUES(?1,?2,?3) ON CONFLICT(link_id) DO UPDATE SET state=excluded.state,detail=excluded.detail",params![link,state,detail])?;
    Ok(())
}
fn backfill_read_relations(store: &MemoryStore) -> Result<()> {
    type Link = (
        i64,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        Option<i64>,
        String,
    );
    let links: Vec<Link> = {
        let mut q=store.core().prepare("SELECT id,src_source_db,src_kind,src_old_id,dst_source_db,dst_kind,dst_old_id,source_table,rel_kind,created_at_ms,status FROM lane4_migration_links WHERE active=1 ORDER BY id")?;
        let a = q
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        a
    };
    for (link, sdb, sk, so, ddb, dk, dold, table, rk, created, status) in links {
        if status != "resolved" {
            relation_projection(store, link, "gap", "unresolved legacy endpoints")?;
            continue;
        }
        let (Some((si, sd)), Some((di, dd))) = (
            mapping_target(store, &sdb, route_table(&sk), &so)?,
            mapping_target(store, &ddb, route_table(&dk), &dold)?,
        ) else {
            relation_projection(store, link, "gap", "actual endpoint absent")?;
            continue;
        };
        let (Some((sm, sw, sp)), Some((dm, dw, dp))) =
            (model_scope(store, &sk, si)?, model_scope(store, &dk, di)?)
        else {
            relation_projection(store, link, "gap", "missing exact active business scope")?;
            continue;
        };
        if sk=="event"&&dk=="event"&&table=="event_anchors"&&rk=="parent_event"{
            if try_project_event_parent(store,link,&sdb,&so,&ddb,&dold,&sd,&dd,&sm,&sw,&dm,&dw,created)?{continue}
        }
        if (sk=="event"&&dk!="event"&&table=="event_links")||(sk=="episodic"&&dk=="event"&&rk=="belongs_to_event"){
            let Some(created)=created else{relation_projection(store,link,"gap","relation creation time missing")?;continue};
            let scope=if sk=="event"{event_link_scope(store,&sdb,&so,&sd,&sm,&sw,di,&dp,&dm,&dw)?}
                else{event_link_scope(store,&ddb,&dold,&dd,&dm,&dw,si,&sp,&sm,&sw)?};
            let Some(s)=scope else{relation_projection(store,link,"gap","event link lacks exact native visibility")?;continue};
            store.core().execute("INSERT INTO lane1_event_links(event_id,target_kind,target_id,owner_member,workspace,visibility,linked_at_ms) VALUES(?1,?2,?3,?4,?5,?6,?7)
              ON CONFLICT(event_id,target_kind,target_id) DO NOTHING",params![s.event_id,s.target_kind,s.target_id,s.owner_member,s.workspace,s.visibility,created])?;
            if !exact_native_event_link(store,&s)?{return Err(MemoryError::Conflict("event link conflicts with native visibility".into()));}
            relation_projection(store,link,"materialized","lane1_event_links (exact native visibility)")?;
            continue;
        }
        // Other relationship types retain their existing exact private scope.
        if sm != dm || sw != dw || sm == "shared" {
            relation_projection(store,link,"gap","cross-scope relationship requires explicit migration review")?;
            continue;
        }
        let Some(created)=created else{relation_projection(store,link,"gap","relation creation time missing")?;continue};
        if dk == "transcript"
            && (table == "transcript_refs" || (sk == "episodic" && rk == "source_tx_ref"))
        {
            let (uid,version,source_status):(String,String,String)=store.transcript().query_row("SELECT source_uid,source_version,source_status FROM formal_capture_sources WHERE transcript_internal_id=?1",[di],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
            if table == "transcript_refs" {
                let ev:Option<(String,String)>=store.core().query_row("SELECT session_key,msg_uid FROM lane4_relation_tx_evidence WHERE link_id=?1",[link],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
                let actual:Option<String>=store.core().query_row("SELECT session_key FROM lane4_tx_projection_evidence WHERE transcript_internal_id=?1",[di],|r|r.get(0)).optional()?;
                if !matches!((ev,actual),(Some((s,u)),Some(a)) if s==a&&u==uid) {
                    relation_projection(
                        store,
                        link,
                        "gap",
                        "transcript_ref legacy session_key/msg_uid does not prove mapped target",
                    )?;
                    continue;
                }
            }
            store.core().execute("INSERT INTO lane2_memory_transcript_refs(memory_internal_id,transcript_internal_id,source_uid,bound_source_version,bound_source_status,bound_branch_id,bound_at_ms,stale,stale_reason)
               VALUES(?1,?2,?3,?4,?5,NULL,?6,0,NULL) ON CONFLICT(memory_internal_id,transcript_internal_id) DO NOTHING",
               params![si,di,uid,version,source_status,created])?;
            let correct:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane2_memory_transcript_refs WHERE memory_internal_id=?1 AND transcript_internal_id=?2 AND source_uid=?3 AND bound_source_version=?4 AND bound_source_status=?5 AND bound_branch_id IS NULL)",
               params![si,di,uid,version,source_status],|r|r.get(0))?;
            if !correct {
                return Err(MemoryError::Conflict(
                    "actual transcript ref conflicts with pinned legacy projection".into(),
                ));
            }
            if sk == "episodic" {
                store.core().execute("INSERT OR IGNORE INTO episodic_evidence(episode_internal_id,transcript_internal_id,linked_at_ms) VALUES(?1,?2,?3)",params![si,di,created])?;
            }
            relation_projection(
                store,
                link,
                "materialized",
                "lane2_memory_transcript_refs; actual pinned formal source version",
            )?;
            continue;
        }
        relation_projection(
            store,
            link,
            "gap",
            "legacy relation has no proven equivalent v2 business relation",
        )?;
    }
    Ok(())
}
/// Migrate a synthetic legacy SQLite database in batches with per-batch evidence,
/// ID-03 sort-time fallback, disposition recording, version & relation remapping,
/// and reversible batch rollback support.
pub fn migrate_legacy_sqlite(
    store: &mut MemoryStore,
    legacy_db_path: &Path,
    policy: &MigrationPolicy,
) -> Result<MigrationRunOutcome> {
    if policy.batch_size == 0 {
        return Err(MemoryError::InvalidArgument(
            "batch_size must be >= 1".into(),
        ));
    }
    init_lane4_migration_tables(store)?;
    store.ensure_migration_source_not_forgotten(&policy.source_db_label)?;

    let legacy_conn = open_legacy_source(legacy_db_path)?;

    legacy_conn.execute_batch("BEGIN")?;
    if policy.shared_scope_evidence_ref.is_some(){validate_shared_scope_schema(&legacy_conn)?;}
    if let Some(e)=&policy.shared_event_scope_evidence_ref{if e.trim().is_empty()||policy.legacy_handover_source{return Err(MemoryError::InvalidArgument("verified event source evidence invalid".into()))}validate_event_scope_schema(&legacy_conn)?;}
    if let Some(m)=&policy.memo_scope_policy{validate_memo_scope_policy(m,policy.legacy_handover_source)?;validate_memo_scope_schema(&legacy_conn)?;}
    if policy.legacy_item_lifecycle_evidence_ref.is_some(){validate_lifecycle_schema(&legacy_conn)?;}
    if let Some(e)=&policy.handover_scope_evidence_ref{if e.trim().is_empty()||!policy.legacy_handover_source{return Err(MemoryError::InvalidArgument("handover proof requires dedicated legacy source".into()))} for col in ["agent_key","author_id","workspace_key"] {if !column_exists(&legacy_conn,"items",col)?{return Err(MemoryError::Conflict("missing tracked HO scope field".into()));}}}
    let records = read_legacy_records(&legacy_conn, policy)?;
    let source_tx_ids: BTreeSet<&str> = records
        .iter()
        .filter(|r| r.source_table() == "transcript_messages")
        .map(LegacyRecord::old_id)
        .collect();
    for ((db,id),_) in &policy.verified_tx_times {if db!=&policy.source_db_label || !source_tx_ids.contains(id.as_str()) || !policy.verified_tx_origins.contains_key(&(db.clone(),id.clone())) {return Err(MemoryError::Conflict("time proof lacks exact source row/origin".into()));}}
    for ((db, id), _) in &policy.verified_tx_origins {
        if db == &policy.source_db_label && !source_tx_ids.contains(id.as_str()) {
            return Err(MemoryError::Conflict(format!(
                "verified origin evidence names absent source row {db}:{id}"
            )));
        }
    }
    drop(source_tx_ids);
    let digest = source_digest(&legacy_conn)?;
    let routes: BTreeMap<String, BTreeSet<String>> = policy
        .cross_db_table_sources
        .iter()
        .map(|(t, v)| (t.clone(), v.iter().cloned().collect()))
        .collect();
    if routes.values().any(|v| {
        v.is_empty() || v.contains(&policy.source_db_label) || v.iter().any(|x| x.trim().is_empty())
    }) {
        return Err(MemoryError::InvalidArgument(
            "migration routes must name nonempty external source namespaces".into(),
        ));
    }
    let policy_hash = {
        let mut h = Sha1::new();
        let base = format!(
            "{:?}",
            (
                &policy.default_member,
                &policy.default_workspace,
                policy.batch_size,
                &policy.freeze_cutoff_ms,
                policy.migration_now_ms,
                &policy.merge_targets,
                &policy.corrections,
                policy.rewrite_body_refs,
                &routes,
                &policy.verified_workspace_bindings,
                &policy.shared_scope_evidence_ref,
                policy.legacy_handover_source
            )
        );
        h.update((base.len() as u64).to_be_bytes());
        h.update(base.as_bytes());
        let memo=format!("{:?}",policy.memo_scope_policy);h.update((memo.len() as u64).to_be_bytes());h.update(memo.as_bytes());
        let ev=format!("{:?}",policy.shared_event_scope_evidence_ref);h.update((ev.len() as u64).to_be_bytes());h.update(ev.as_bytes());
        let handover_proof=format!("{:?}",policy.handover_scope_evidence_ref);h.update((handover_proof.len() as u64).to_be_bytes());h.update(handover_proof.as_bytes());
        let native_history=format!("{:?}",(&policy.native_history_evidence_ref,&policy.native_history_approved_missing_versions));h.update((native_history.len() as u64).to_be_bytes());h.update(native_history.as_bytes());
        let lifecycle=format!("{:?}",(&policy.legacy_item_lifecycle_evidence_ref,&policy.correction_evidence_refs));h.update((lifecycle.len() as u64).to_be_bytes());h.update(lifecycle.as_bytes());
        for (key, proof) in &policy.verified_tx_times {let v=format!("{key:?}:{proof:?}");h.update((v.len() as u64).to_be_bytes());h.update(v.as_bytes());}
        for (key, proof) in &policy.verified_tx_origins {
            let v = format!("{key:?}:{proof:?}");
            h.update((v.len() as u64).to_be_bytes());
            h.update(v.as_bytes());
        }
        format!("{:x}", h.finalize())
    };
    let rollback_pending:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_migration_batches WHERE source_db=?1 AND status='rollback_pending')",[&policy.source_db_label],|r|r.get(0))?;
    if rollback_pending {
        return Err(MemoryError::Conflict(
            "source has interrupted rollback; resume rollback before migration".into(),
        ));
    }
    let state:Option<(String,String,i64,i64,String)>=store.core().query_row(
        "SELECT policy_sha1,source_sha1,job_id,import_id,status FROM lane4_source_state WHERE source_db=?1",
        [&policy.source_db_label],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional()?;
    if let Some((p, _, _, _, _)) = &state {
        if p != &policy_hash {
            return Err(MemoryError::Conflict(format!(
                "migration policy changed for {}",
                policy.source_db_label
            )));
        }
    }
    if let Some((_, old_digest, job_id, import_record_id, status)) = &state {
        if status == "completed" {
            if old_digest != &digest {
                return Err(MemoryError::Conflict(format!(
                    "completed migration source changed: {}",
                    policy.source_db_label
                )));
            }
            let verified = reconcile_legacy_migration_deep(
                store,
                legacy_db_path,
                &policy.source_db_label,
                &BTreeSet::new(),
            )?;
            // Pending or explicitly ledgered source gaps are allowed to be tracked,
            // but corrupt targets, missing keys, receipts, changed source are not.
            if !verified.base.all_accounted_for
                || !verified.source_matches_seal
                || !verified.receipts_verified
                || !verified.mismatch_details.is_empty()
            {
                return Err(MemoryError::Conflict(
                    "completed migration failed deep reconciliation".into(),
                ));
            }
            let q = |sql: &str| -> Result<usize> {
                Ok(store
                    .core()
                    .query_row(sql, [&policy.source_db_label], |r| r.get::<_, i64>(0))?
                    as usize)
            };
            let batches = {
                let mut st=store.core().prepare("SELECT batch_id,batch_index,status,item_count FROM lane4_migration_batches WHERE source_db=?1 AND status='committed' ORDER BY batch_id")?;
                let rows = st
                    .query_map([&policy.source_db_label], |r| {
                        Ok(BatchSummary {
                            batch_id: r.get(0)?,
                            batch_index: r.get(1)?,
                            status: r.get(2)?,
                            item_count: r.get::<_, i64>(3)? as usize,
                        })
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                rows
            };
            return Ok(MigrationRunOutcome{job_id:*job_id,import_record_id:*import_record_id,batches,
                migrated_objects:q("SELECT count(*) FROM lane4_migration_dispositions WHERE source_db=?1 AND active=1 AND source_table!='transcript_messages' AND disposition!='merged'")?,
                migrated_transcripts:q("SELECT count(*) FROM lane4_migration_dispositions WHERE source_db=?1 AND active=1 AND source_table='transcript_messages'")?,
                merged_count:q("SELECT count(*) FROM lane4_migration_dispositions WHERE source_db=?1 AND active=1 AND disposition='merged'")?,
                corrected_count:q("SELECT count(*) FROM lane4_migration_dispositions WHERE source_db=?1 AND active=1 AND disposition='corrected'")?,
                archived_count:q("SELECT count(*) FROM lane4_migration_dispositions WHERE source_db=?1 AND active=1 AND disposition='archived'")?,
                rewritten_body_refs:q("SELECT coalesce(sum(rewritten_refs_count),0) FROM lane4_migration_dispositions WHERE source_db=?1 AND active=1")?,
                migrated_versions:q("SELECT count(*) FROM lane4_migration_versions WHERE source_db=?1 AND active=1")?,
                resolved_links:q("SELECT count(*) FROM lane4_migration_links WHERE source_db=?1 AND active=1 AND status='resolved'")?,
                dangling_links:q("SELECT count(*) FROM lane4_migration_links WHERE source_db=?1 AND active=1 AND status!='resolved'")?});
        }
    }
    persist_workspace_bindings(store, policy)?;
    persist_handover_scope_source(store,policy)?;
    persist_shared_scope_source(store,policy)?;
    persist_memo_scope_source(store,policy)?;
    persist_event_scope_source(store,policy)?;
    persist_item_lifecycle_source(store,policy)?;
    let (job_id, import_record_id) = if let Some((_, _, jid, iid, status)) = &state {
        if status == "running" {
            (*jid, *iid)
        } else {
            let j = store.start_migration_job(
                "lane4_legacy_schema_offline",
                Some(&policy.source_db_label),
            )?;
            (
                j,
                store.record_import_start(
                    j,
                    &policy.source_db_label,
                    "lane4_legacy_adapter",
                    Some("synthetic legacy SQLite offline migration"),
                )?,
            )
        }
    } else {
        let j = store
            .start_migration_job("lane4_legacy_schema_offline", Some(&policy.source_db_label))?;
        (
            j,
            store.record_import_start(
                j,
                &policy.source_db_label,
                "lane4_legacy_adapter",
                Some("synthetic legacy SQLite offline migration"),
            )?,
        )
    };
    store.core().execute("INSERT INTO lane4_source_state VALUES(?1,?2,?3,?4,?5,'running')
      ON CONFLICT(source_db) DO UPDATE SET source_sha1=excluded.source_sha1,job_id=excluded.job_id,import_id=excluded.import_id,status='running'",
      params![policy.source_db_label,policy_hash,digest,job_id,import_record_id])?;
    for (table, dbs) in &routes {
        for db in dbs {
            store.core().execute(
                "INSERT OR IGNORE INTO lane4_source_routes VALUES(?1,?2,?3)",
                params![policy.source_db_label, table, db],
            )?;
        }
    }

    // Build lookup maps for canonical targets (non-merged records first, then merged records).
    let mut non_merged = Vec::new();
    let mut merged_rows = Vec::new();
    for rec in records {
        let key = (rec.source_table().to_string(), rec.old_id().to_string());
        if policy.merge_targets.contains_key(&key) {
            merged_rows.push(rec);
        } else {
            non_merged.push(rec);
        }
    }
    let ordered: Vec<LegacyRecord> = non_merged.into_iter().chain(merged_rows).collect();

    let mut mapped_by_table: BTreeMap<(String, String), (i64, String)> = BTreeMap::new();
    let mut batches = Vec::new();
    let mut migrated_objects = 0usize;
    let mut migrated_transcripts = 0usize;
    let mut merged_count = 0usize;
    let mut corrected_count = 0usize;
    let mut archived_count = 0usize;
    let mut last_batch_id = 0i64;

    for (chunk_idx, chunk) in ordered.chunks(policy.batch_size).enumerate() {
        let batch_index = (chunk_idx + 1) as i64;
        let prior_batch:Option<i64>=store.core().query_row(
            "SELECT batch_id FROM lane4_migration_batches WHERE source_db=?1 AND batch_index=?2 AND status!='rolled_back' ORDER BY batch_id DESC LIMIT 1",
            params![policy.source_db_label,batch_index],|r|r.get(0)).optional()?;
        let batch_id = if let Some(b) = prior_batch {
            b
        } else {
            store.core().execute("INSERT INTO lane4_migration_batches(job_id,source_db,batch_index,status,item_count,started_at_ms) VALUES(?1,?2,?3,'running',?4,?5)",
                params![job_id,policy.source_db_label,batch_index,chunk.len() as i64,policy.migration_now_ms])?;
            store.core().last_insert_rowid()
        };
        last_batch_id = batch_id;

        for rec in chunk {
            let key = (rec.source_table().to_string(), rec.old_id().to_string());
            let before_hash = sha1_hex(rec.raw_body());
            let record_sha1 = sha1_hex(&format!(
                "{rec:?}:{}",
                source_row_digest(&legacy_conn, &key.0, &key.1)?
            ));
            if let Some((iid, display)) =
                mapping_target(store, &policy.source_db_label, &key.0, &key.1)?
            {
                let (old_hash,disp,old_record_sha1):(String,String,String)=store.core().query_row(
                    "SELECT a.before_sha1,d.disposition,d.record_sha1 FROM lane4_migration_dispositions d
                     JOIN lane4_migration_audit a ON a.batch_id=d.batch_id AND a.source_db=d.source_db
                      AND a.source_table=d.source_table AND a.old_id=d.old_id AND a.action IN ('merge','migrate_object','migrate_transcript','replay_idempotent')
                     WHERE d.source_db=?1 AND d.source_table=?2 AND d.old_id=?3 AND d.active=1",
                     params![policy.source_db_label,key.0,key.1],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
                if old_hash != before_hash || old_record_sha1 != record_sha1 {
                    return Err(MemoryError::Conflict(format!(
                        "active migration source changed: {}:{}",
                        key.0, key.1
                    )));
                }
                if let LegacyRecord::Transcript {
                    old_id,
                    msg_uid,
                    role,
                    body,
                    origin,
                    event_time_ms,
                    legacy_status,
                    ..
                } = rec
                {
                    bind_legacy_origin(
                        store,
                        policy,
                        old_id,
                        iid,
                        msg_uid,
                        role,
                        body,
                        *origin,
                        *event_time_ms,
                        legacy_status,
                    )?;
                }
                mapped_by_table.insert(key, (iid, display));
                if disp == "merged" {
                    merged_count += 1;
                } else if rec.source_table() == "transcript_messages" {
                    migrated_transcripts += 1;
                } else {
                    migrated_objects += 1;
                }
                if disp == "archived" {
                    archived_count += 1;
                } else if disp == "corrected" {
                    corrected_count += 1;
                }
                continue;
            }

            // Handle explicit merge disposition
            if let Some((canon_table, canon_old_id)) = policy.merge_targets.get(&key) {
                let target = mapped_by_table
                    .get(&(canon_table.clone(), canon_old_id.clone()))
                    .cloned()
                    .ok_or_else(|| {
                        MemoryError::InvalidArgument(format!(
                            "merge target ({canon_table}, {canon_old_id}) not found for ({}, {})",
                            key.0, key.1
                        ))
                    })?;
                let (sort_tier, sort_ms, sort_src, sort_qual) = match rec {
                    LegacyRecord::Object { sort_times, .. } => {
                        let r = resolve_sort_time(sort_times);
                        (
                            tier_str(r.tier),
                            r.timestamp_ms,
                            r.source,
                            quality_str(r.quality),
                        )
                    }
                    LegacyRecord::Transcript { event_time_ms, .. } => (
                        "original_created",
                        Some(*event_time_ms),
                        Some(tx_sort_source(policy,rec.old_id())),
                        "exact",
                    ),
                };
                let row_tx = store.core().unchecked_transaction()?;
                row_tx.execute(
                    "INSERT INTO lane4_migration_dispositions (
                        batch_id, source_db, source_table, old_id, member, workspace,
                        disposition, new_internal_id, new_display_id, legacy_status, target_status,
                        sort_time_tier, sort_time_ms, sort_time_source, sort_time_quality,
                        evidence_note, rewritten_refs_count, active
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, 0, 1)",
                    params![
                        batch_id,
                        policy.source_db_label,
                        rec.source_table(),
                        rec.old_id(),
                        rec.member(),
                        rec.workspace(),
                        Disposition::Merged.as_str(),
                        target.0,
                        target.1,
                        rec.legacy_status(),
                        "merged",
                        sort_tier,
                        sort_ms,
                        sort_src,
                        sort_qual,
                        format!("merged into {canon_table}:{canon_old_id} -> {}", target.1),
                    ],
                )?;
                row_tx.execute(
                    "INSERT INTO lane4_migration_audit
                        (batch_id, source_db, source_table, old_id, action, before_sha1, after_sha1, ts_ms, note)
                     VALUES (?1, ?2, ?3, ?4, 'merge', ?5, ?6, ?7, ?8)",
                    params![
                        batch_id,
                        policy.source_db_label,
                        rec.source_table(),
                        rec.old_id(),
                        before_hash,
                        Option::<String>::None,
                        policy.migration_now_ms,
                        format!("merged into {}", target.1),
                    ],
                )?;
                row_tx.execute("UPDATE lane4_migration_dispositions SET record_sha1=?1 WHERE source_db=?2 AND source_table=?3 AND old_id=?4 AND active=1",params![record_sha1,policy.source_db_label,key.0,key.1])?;
                row_tx.commit()?;
                mapped_by_table.insert(key, target);
                merged_count += 1;
                continue;
            }

            match rec {
                LegacyRecord::Object {
                    source_table,
                    old_id,
                    item_type,
                    prefix,
                    member,
                    workspace,
                    body,
                    legacy_status,
                    event_time_ms,
                    sort_times,
                    provenance_ref,
                    provenance_detail,
                    ..
                } => {
                    let (final_body, mut disp, mut note) =
                        if let Some((corr_body, reason)) = policy.corrections.get(&key) {
                            (
                                corr_body.clone(),
                                Disposition::Corrected,
                                format!("corrected: {reason}"),
                            )
                        } else {
                            (
                                body.clone(),
                                Disposition::Verbatim,
                                "migrated verbatim".into(),
                            )
                        };

                    let target_status = if is_archived_status(legacy_status) {
                        disp = Disposition::Archived;
                        note = format!("archived legacy_status={legacy_status}");
                        "archived"
                    } else {
                        "active"
                    };

                    let resolved = resolve_sort_time(sort_times);
                    let mapping: OfflineIdMapping =
                        store.import_synthetic_object(&SyntheticObjectMigrationInput {
                            source_db: policy.source_db_label.clone(),
                            item_type: format!("{source_table}:{item_type}"),
                            member: member.clone(),
                            workspace: workspace.clone(),
                            old_id: old_id.clone(),
                            prefix: *prefix,
                            body: final_body.clone(),
                            event_time_ms: *event_time_ms,
                            sort_times: sort_times.clone(),
                            provenance_kind: "lane4_legacy_sqlite".into(),
                            provenance_ref: provenance_ref.clone(),
                            provenance_detail: Some(provenance_detail.clone()),
                            payload_kind: PayloadExclusionKind::Allowed,
                        })?;

                    if target_status == "archived" {
                        if is_historical_archive(legacy_status) {
                            console_memory_v2::lane1_vector_model::set_object_archived(
                                store,
                                mapping.new_internal_id,
                                true,
                                policy.migration_now_ms,
                            )?;
                        } else {
                            store.delete_object(mapping.new_internal_id)?;
                        }
                        archived_count += 1;
                    } else if disp == Disposition::Corrected {
                        corrected_count += 1;
                    }

                    let after_hash = sha1_hex(&final_body);
                    let row_tx = store.core().unchecked_transaction()?;
                    row_tx.execute(
                        "INSERT INTO lane4_migration_dispositions (
                            batch_id, source_db, source_table, old_id, member, workspace,
                            disposition, new_internal_id, new_display_id, legacy_status, target_status,
                            sort_time_tier, sort_time_ms, sort_time_source, sort_time_quality,
                            evidence_note, rewritten_refs_count, active
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, 0, 1)",
                        params![
                            batch_id,
                            policy.source_db_label,
                            source_table,
                            old_id,
                            member,
                            workspace,
                            disp.as_str(),
                            mapping.new_internal_id,
                            mapping.new_display_id,
                            legacy_status,
                            target_status,
                            tier_str(resolved.tier),
                            resolved.timestamp_ms,
                            resolved.source,
                            quality_str(resolved.quality),
                            note,
                        ],
                    )?;
                    row_tx.execute(
                        "INSERT INTO lane4_migration_audit
                            (batch_id, source_db, source_table, old_id, action, before_sha1, after_sha1, ts_ms, note)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                        params![
                            batch_id,
                            policy.source_db_label,
                            source_table,
                            old_id,
                            if mapping.already_mapped { "replay_idempotent" } else { "migrate_object" },
                            before_hash,
                            after_hash,
                            policy.migration_now_ms,
                            format!("new_id={};tier={}", mapping.new_display_id, tier_str(resolved.tier)),
                        ],
                    )?;
                    row_tx.execute("UPDATE lane4_migration_dispositions SET record_sha1=?1 WHERE source_db=?2 AND source_table=?3 AND old_id=?4 AND active=1",params![record_sha1,policy.source_db_label,key.0,key.1])?;
                    row_tx.commit()?;

                    mapped_by_table.insert(
                        key,
                        (mapping.new_internal_id, mapping.new_display_id.clone()),
                    );
                    migrated_objects += 1;
                }
                LegacyRecord::Transcript {
                    source_table,
                    old_id,
                    member,
                    workspace,
                    session_key,
                    msg_uid,
                    role,
                    body,
                    legacy_status,
                    event_time_ms,
                    origin,
                    source_label,
                } => {
                    // Contract invariant: transcript body is NEVER modified.
                    let mapping =
                        store.import_synthetic_transcript(&SyntheticTranscriptMigrationInput {
                            source_db: policy.source_db_label.clone(),
                            item_type: "transcript_messages".into(),
                            member: member.clone(),
                            workspace: workspace.clone(),
                            old_id: old_id.clone(),
                            capture: TranscriptCaptureInput {
                                body: body.clone(),
                                event_time_ms: *event_time_ms,
                                origin: *origin,
                                source_label: Some(source_label.clone()),
                                freeze_cutoff_ms: policy.freeze_cutoff_ms,
                                payload_kind: PayloadExclusionKind::Allowed,
                            },
                            provenance_kind: "lane4_legacy_transcript".into(),
                            provenance_ref: format!("{session_key}:{msg_uid}"),
                            provenance_detail: Some(format!("role={role}")),
                        })?;

                    bind_legacy_origin(
                        store,
                        policy,
                        old_id,
                        mapping.new_internal_id,
                        msg_uid,
                        role,
                        body,
                        *origin,
                        *event_time_ms,
                        legacy_status,
                    )?;
                    let disp = if is_archived_status(legacy_status) || normalize_legacy_tx_status(legacy_status).is_some_and(|status|status!="active") {
                        archived_count += 1;
                        Disposition::Archived
                    } else {
                        Disposition::Verbatim
                    };

                    let row_tx = store.core().unchecked_transaction()?;
                    row_tx.execute(
                        "INSERT INTO lane4_migration_dispositions (
                            batch_id, source_db, source_table, old_id, member, workspace,
                            disposition, new_internal_id, new_display_id, legacy_status, target_status,
                            sort_time_tier, sort_time_ms, sort_time_source, sort_time_quality,
                            evidence_note, rewritten_refs_count, active
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'original_created', ?12, ?14, 'exact', ?13, 0, 1)",
                        params![
                            batch_id,
                            policy.source_db_label,
                            source_table,
                            old_id,
                            member,
                            workspace,
                            disp.as_str(),
                            mapping.new_internal_id,
                            mapping.new_display_id,
                            legacy_status,
                            normalize_legacy_tx_status(legacy_status).unwrap_or(if is_archived_status(legacy_status) {"archived"} else {"unknown"}),
                            *event_time_ms,
                            format!("transcript verbatim;session={session_key};msg_uid={msg_uid}"),
                            tx_sort_source(policy,old_id),
                        ],
                    )?;
                    row_tx.execute(
                        "INSERT INTO lane4_migration_audit
                            (batch_id, source_db, source_table, old_id, action, before_sha1, after_sha1, ts_ms, note)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                        params![
                            batch_id,
                            policy.source_db_label,
                            source_table,
                            old_id,
                            if mapping.already_mapped { "replay_idempotent" } else { "migrate_transcript" },
                            before_hash,
                            before_hash,
                            policy.migration_now_ms,
                            format!("new_id={};verbatim_preserved", mapping.new_display_id),
                        ],
                    )?;
                    row_tx.execute("UPDATE lane4_migration_dispositions SET record_sha1=?1 WHERE source_db=?2 AND source_table=?3 AND old_id=?4 AND active=1",params![record_sha1,policy.source_db_label,key.0,key.1])?;
                    row_tx.commit()?;

                    mapped_by_table.insert(
                        key,
                        (mapping.new_internal_id, mapping.new_display_id.clone()),
                    );
                    migrated_transcripts += 1;
                }
            }
        }

        store.core().execute(
            "UPDATE lane4_migration_batches SET status = 'committed', finished_at_ms = ?1 WHERE batch_id = ?2",
            params![policy.migration_now_ms, batch_id],
        )?;
        batches.push(BatchSummary {
            batch_id,
            batch_index,
            status: "committed".into(),
            item_count: chunk.len(),
        });
    }

    // Build quick lookup tables for ref rewriting & relation remapping
    let mut item_id_map: BTreeMap<String, String> = BTreeMap::new();
    let mut tx_id_map: BTreeMap<String, String> = BTreeMap::new();
    for ((tbl, old_id), (_, new_disp)) in &mapped_by_table {
        if tbl == "items" {
            item_id_map.insert(old_id.clone(), new_disp.clone());
        } else if tbl == "transcript_messages" {
            tx_id_map.insert(old_id.clone(), new_disp.clone());
        }
    }

    // Pass 2: Rewrite unambiguous numeric references in non-transcript bodies (NEVER transcripts!)
    let mut rewritten_body_refs = 0usize;
    if policy.rewrite_body_refs && (!item_id_map.is_empty() || !tx_id_map.is_empty()) {
        for ((tbl, old_id), (new_internal_id, new_disp)) in &mapped_by_table {
            if tbl == "transcript_messages"
                || policy
                    .merge_targets
                    .contains_key(&(tbl.clone(), old_id.clone()))
            {
                continue;
            }
            if store
                .get_object(*new_internal_id)?
                .is_some_and(|o| o.deleted || o.forgotten)
            {
                continue;
            }
            let current_body: Option<String> = store
                .core()
                .query_row(
                    "SELECT body FROM content_objects WHERE internal_id = ?1",
                    [new_internal_id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            if let Some(cur) = current_body {
                let (rewritten, count) = rewrite_numeric_refs(&cur, &item_id_map, &tx_id_map);
                if count > 0 {
                    store.update_body(
                        *new_internal_id,
                        &rewritten,
                        &console_memory_v2::WriteContext {
                            note: Some("lane4 verified local reference rewrite".into()),
                            ..Default::default()
                        },
                    )?;
                    store.core().execute(
                        "UPDATE lane4_migration_dispositions
                         SET rewritten_refs_count = ?1,
                             disposition = CASE WHEN disposition = 'verbatim' THEN 'corrected' ELSE disposition END,
                             evidence_note = evidence_note || ';rewritten_refs=' || ?1
                         WHERE source_db = ?2 AND source_table = ?3 AND old_id = ?4 AND active = 1",
                        params![count as i64, policy.source_db_label, tbl, old_id],
                    )?;
                    store.core().execute(
                        "INSERT INTO lane4_migration_audit
                            (batch_id, source_db, source_table, old_id, action, before_sha1, after_sha1, ts_ms, note)
                         VALUES (?1, ?2, ?3, ?4, 'rewrite_refs', ?5, ?6, ?7, ?8)",
                        params![
                            last_batch_id,
                            policy.source_db_label,
                            tbl,
                            old_id,
                            sha1_hex(&cur),
                            sha1_hex(&rewritten),
                            policy.migration_now_ms,
                            format!("rewrote {count} legacy numeric ref(s) in {new_disp}"),
                        ],
                    )?;
                    rewritten_body_refs += count;
                }
            }
        }
    }

    // Pass 3: Migrate historical versions (item_history, memos_history)
    let mut migrated_versions = 0usize;
    if table_exists(&legacy_conn, "item_history")? {
        let mut stmt = legacy_conn.prepare(
            "SELECT item_id, version, action, actor, reason, title, body, archived_at
             FROM item_history ORDER BY item_id ASC, version ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, i64>(7)?,
            ))
        })?;
        for row in rows {
            let (item_id, ver, action, actor, reason, title, body, archived_at) = row?;
            let old_key = ("items".to_string(), item_id.to_string());
            if let Some((new_iid, new_disp)) = mapped_by_table.get(&old_key) {
                let batch_for_item: i64 = store
                    .core()
                    .query_row(
                        "SELECT batch_id FROM lane4_migration_dispositions
                         WHERE source_db = ?1 AND source_table = 'items' AND old_id = ?2 AND active = 1
                         ORDER BY id DESC LIMIT 1",
                        params![policy.source_db_label, item_id.to_string()],
                        |r| r.get(0),
                    )
                    .optional()?.unwrap_or(last_batch_id);
                let existing:Option<(i64,String,String)>=store.core().query_row(
                    "SELECT new_object_internal_id,new_display_id,body_sha1 FROM lane4_migration_versions WHERE source_db=?1 AND source_table='item_history' AND old_parent_id=?2 AND legacy_version=?3 AND active=1",
                    params![policy.source_db_label,item_id.to_string(),ver],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
                if let Some((iid, disp, sha)) = existing {
                    if iid != *new_iid || disp != *new_disp || sha != sha1_hex(&body) {
                        return Err(MemoryError::Conflict("history replay mismatch".into()));
                    }
                    migrated_versions += 1;
                    continue;
                }
                store.core().execute(
                    "INSERT INTO lane4_migration_versions (
                        batch_id, source_db, source_table, old_parent_id, legacy_version,
                        new_object_internal_id, new_display_id, action, actor, reason,
                        title, body, body_sha1, archived_at_ms, active
                     ) VALUES (?1, ?2, 'item_history', ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 1)",
                    params![
                        batch_for_item,
                        policy.source_db_label,
                        item_id.to_string(),
                        ver,
                        *new_iid,
                        new_disp,
                        action,
                        actor,
                        reason,
                        title,
                        body,
                        sha1_hex(&body),
                        normalize_ts_ms(Some(archived_at)).unwrap_or(archived_at),
                    ],
                )?;
                migrated_versions += 1;
            }
        }
    }
    if table_exists(&legacy_conn, "memos_history")? {
        let mut stmt = legacy_conn.prepare(
            "SELECT memo_id, version, topic, content, reason, archived_at
             FROM memos_history ORDER BY memo_id ASC, version ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })?;
        for row in rows {
            let (memo_id, ver, topic, content, reason, archived_at) = row?;
            let old_key = ("memos".to_string(), memo_id.to_string());
            if let Some((new_iid, new_disp)) = mapped_by_table.get(&old_key) {
                let batch_for_memo: i64 = store
                    .core()
                    .query_row(
                        "SELECT batch_id FROM lane4_migration_dispositions
                         WHERE source_db = ?1 AND source_table = 'memos' AND old_id = ?2 AND active = 1
                         ORDER BY id DESC LIMIT 1",
                        params![policy.source_db_label, memo_id.to_string()],
                        |r| r.get(0),
                    )
                    .optional()?.unwrap_or(last_batch_id);
                let existing:Option<(i64,String,String)>=store.core().query_row(
                    "SELECT new_object_internal_id,new_display_id,body_sha1 FROM lane4_migration_versions WHERE source_db=?1 AND source_table='memos_history' AND old_parent_id=?2 AND legacy_version=?3 AND active=1",
                    params![policy.source_db_label,memo_id.to_string(),ver],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
                if let Some((iid, disp, sha)) = existing {
                    if iid != *new_iid || disp != *new_disp || sha != sha1_hex(&content) {
                        return Err(MemoryError::Conflict("history replay mismatch".into()));
                    }
                    migrated_versions += 1;
                    continue;
                }
                store.core().execute(
                    "INSERT INTO lane4_migration_versions (
                        batch_id, source_db, source_table, old_parent_id, legacy_version,
                        new_object_internal_id, new_display_id, action, actor, reason,
                        title, body, body_sha1, archived_at_ms, active
                     ) VALUES (?1, ?2, 'memos_history', ?3, ?4, ?5, ?6, 'archive', 'legacy', ?7, ?8, ?9, ?10, ?11, 1)",
                    params![
                        batch_for_memo,
                        policy.source_db_label,
                        memo_id.to_string(),
                        ver,
                        *new_iid,
                        new_disp,
                        reason.unwrap_or_default(),
                        topic,
                        content,
                        sha1_hex(&content),
                        normalize_ts_ms(Some(archived_at)).unwrap_or(archived_at),
                    ],
                )?;
                migrated_versions += 1;
            }
        }
    }


    // Pass 4: Remap relations (links, event_links, transcript_refs, episodic source_tx_refs_json, memos.source_item_id, event_anchors.parent_event_id)
    let mut resolved_links = 0usize;
    let mut dangling_links = 0usize;

    let mut record_link = |source_table: &str,
                           src_kind: &str,
                           src_old: &str,
                           dst_kind: &str,
                           dst_old: &str,
                           rel_kind: &str,
                           created_at: Option<i64>|
     -> Result<()> {
        let src_tbl = route_table(src_kind);
        let batch_for_src: i64=store.core().query_row(
            "SELECT batch_id FROM lane4_migration_dispositions WHERE source_db=?1 AND source_table=?2 AND old_id=?3 AND active=1",
            params![policy.source_db_label,src_tbl,src_old],|r|r.get(0)).optional()?.unwrap_or(last_batch_id);
        store.core().execute(
            "INSERT INTO lane4_migration_links (batch_id,source_db,source_table,src_kind,src_old_id,dst_kind,dst_old_id,rel_kind,status,created_at_ms,active)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'dangling',?9,1)
             ON CONFLICT(source_db,source_table,src_kind,src_old_id,dst_kind,dst_old_id,rel_kind) WHERE active=1 DO NOTHING",
            params![batch_for_src,policy.source_db_label,source_table,src_kind,src_old,dst_kind,dst_old,rel_kind,normalize_ts_ms(created_at)])?;
        let row:i64=store.core().query_row("SELECT id FROM lane4_migration_links WHERE source_db=?1 AND source_table=?2 AND src_kind=?3 AND src_old_id=?4 AND dst_kind=?5 AND dst_old_id=?6 AND rel_kind=?7 AND active=1",
            params![policy.source_db_label,source_table,src_kind,src_old,dst_kind,dst_old,rel_kind],|r|r.get(0))?;
        let status = resolve_link(
            store,
            row,
            &policy.source_db_label,
            src_kind,
            src_old,
            dst_kind,
            dst_old,
        )?;
        if status == "resolved" {
            resolved_links += 1;
        } else {
            dangling_links += 1;
        }
        Ok(())
    };

    visit_legacy_links(&legacy_conn, &mut record_link)?;

    materialize_read_models(store, &legacy_conn, &policy.source_db_label)?;
    project_native_memo_histories(store,&legacy_conn,policy,&mapped_by_table)?;
    console_memory_v2::lane2_maint::init_lane2_maint(store)?;
    {
        // Only whole-source completion, exact cross-DB resolutions and final
        // receipts become visible together. Faults here are retryable under same job.
        let final_tx = store.core().unchecked_transaction()?;
        seal_receipts(store, &policy.source_db_label)?;
        final_tx.execute(
            "UPDATE lane4_source_state SET status='completed' WHERE source_db=?1 AND job_id=?2",
            params![policy.source_db_label, job_id],
        )?;
        backfill_links(store)?;
        backfill_read_relations(store)?;
        if final_tx.execute("UPDATE import_records SET finished_at_ms=?1,status='completed',note=?2 WHERE id=?3",
            params![policy.migration_now_ms,format!("objects={migrated_objects};transcripts={migrated_transcripts};merged={merged_count}"),import_record_id])?!=1{
            return Err(MemoryError::Conflict("missing import receipt".into()))
        }
        if final_tx.execute(
            "UPDATE migration_jobs SET status='completed',updated_at_ms=?1,detail=?2 WHERE id=?3",
            params![
                policy.migration_now_ms,
                format!("batches={}", batches.len()),
                job_id
            ],
        )? != 1
        {
            return Err(MemoryError::Conflict("missing migration job".into()));
        }
        final_tx.commit()?;
    }
    Ok(MigrationRunOutcome {
        job_id,
        import_record_id,
        batches,
        migrated_objects,
        migrated_transcripts,
        merged_count,
        corrected_count,
        archived_count,
        rewritten_body_refs,
        migrated_versions,
        resolved_links,
        dangling_links,
    })
}

/// Reversible rollback of a single migration batch.
/// Deactivates the batch's dispositions/versions/links and removes its offline_id_map & object rows
/// while STRICTLY PRESERVING id-highwater / id-witness / external anchor (ID-01 / ID-02).
pub fn rollback_batch(
    store: &mut MemoryStore,
    batch_id: i64,
    reason: &str,
    now_ms: i64,
) -> Result<BatchRollbackOutcome> {
    init_lane4_migration_tables(store)?;

    let batch_info: Option<(String, String)> = store
        .core()
        .query_row(
            "SELECT source_db, status FROM lane4_migration_batches WHERE batch_id = ?1",
            [batch_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((source_db, status)) = batch_info else {
        return Err(MemoryError::NotFound(format!(
            "lane4 migration batch {batch_id}"
        )));
    };
    if status == "rolled_back" {
        return Err(MemoryError::Conflict(format!(
            "batch {batch_id} is already rolled back"
        )));
    }

    if !matches!(status.as_str(), "committed" | "rollback_pending") {
        return Err(MemoryError::Conflict(
            "only committed migration batches may be rolled back".into(),
        ));
    }
    console_memory_v2::lane1_topic_event::init_topic_event_tables(store)?;
    console_memory_v2::lane2_maint::init_lane2_maint(store)?;
    // Collect records created by this batch (excluding merged pointers to canonical targets in other batches)
    let mut disp_rows: Vec<(String, String, String, String, String, Option<i64>)> = Vec::new();
    {
        let mut stmt = store.core().prepare(
            "SELECT source_table, old_id, member, workspace, disposition, new_internal_id
             FROM lane4_migration_dispositions
             WHERE batch_id = ?1 AND active = 1",
        )?;
        let iter = stmt.query_map([batch_id], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?;
        for row in iter {
            disp_rows.push(row?);
        }
    }

    for (_, _, _, _, disp, iid) in &disp_rows {
        if disp != "merged" {
            if let Some(iid) = iid {
                let refs:i64=store.core().query_row("SELECT count(*) FROM lane4_migration_dispositions WHERE new_internal_id=?1 AND active=1 AND disposition='merged' AND batch_id!=?2",params![iid,batch_id],|r|r.get(0))?;
                if refs > 0 {
                    return Err(MemoryError::Conflict("rollback target has active merged rows in another batch; roll back dependent batch first".into()));
                }
            }
        }
    }
    // Make interruption recoverable: source is no longer a completed namespace,
    // and future imports refuse until this exact rollback has been finalized.
    {
        let tx = store.core().unchecked_transaction()?;
        tx.execute(
            "UPDATE lane4_migration_batches SET status='rollback_pending' WHERE batch_id=?1",
            [batch_id],
        )?;
        tx.execute(
            "UPDATE lane4_source_state SET status='rolled_back' WHERE source_db=?1",
            [&source_db],
        )?;
        tx.commit()?;
    }
    let mut removed_id_mappings = 0usize;
    let mut removed_content_objects = 0usize;

    for (source_table, old_id, member, workspace, disp, new_iid) in &disp_rows {
        if disp != "merged" {
            if let Some(iid) = new_iid {
                store.core().execute(
                    "UPDATE lane4_read_projection SET state='retired' WHERE target_internal_id=?1",
                    [iid],
                )?;
                if source_table != "transcript_messages" {
                    store.core().execute("DELETE FROM memory_shared_scope WHERE object_internal_id=?1",[iid])?;
                    store.core().execute("DELETE FROM memory_member_global_scope WHERE object_internal_id=?1",[iid])?;
                    store.core().execute(
                        "DELETE FROM lane2_memory_transcript_refs WHERE memory_internal_id=?1",
                        [iid],
                    )?;
                    store.core().execute(
                        "DELETE FROM episodic_evidence WHERE episode_internal_id=?1",
                        [iid],
                    )?;
                    store.core().execute(
                        "DELETE FROM phase4_work_handovers WHERE handover_id=?1",
                        [iid],
                    )?;
                    store.core().execute(
                        "DELETE FROM memory_layer_scope WHERE object_internal_id=?1",
                        [iid],
                    )?;
                    // Retire business versions of the removed migration object. The
                    // inactive lane4 history and issued-ID allocator remain intact.
                    store
                        .core()
                        .execute("DELETE FROM sources WHERE object_internal_id=?1", [iid])?;
                    store.core().execute(
                        "DELETE FROM task_credentials WHERE object_internal_id=?1",
                        [iid],
                    )?;
                    store
                        .core()
                        .execute("DELETE FROM read_log WHERE object_internal_id=?1", [iid])?;
                    store.core().execute(
                        "DELETE FROM commit_items WHERE object_internal_id=?1",
                        [iid],
                    )?;
                    store
                        .core()
                        .execute("DELETE FROM versions WHERE object_internal_id=?1", [iid])?;
                    store.core().execute(
                        "DELETE FROM lane1_episodic_meta WHERE object_internal_id=?1",
                        [iid],
                    )?;
                    store.core().execute(
                        "DELETE FROM lane1_event_links WHERE target_id=?1 AND target_kind!='TX'",
                        [iid],
                    )?;
                    store.core().execute("DELETE FROM lane1_event_links WHERE event_id IN (SELECT event_id FROM lane1_event_anchors WHERE display_id IN(SELECT display_id FROM content_objects WHERE internal_id=?1))",[iid])?;
                    store.core().execute("DELETE FROM lane1_event_parents WHERE child_event_id IN(SELECT event_id FROM lane1_event_anchors WHERE display_id IN(SELECT display_id FROM content_objects WHERE internal_id=?1)) OR parent_event_id IN(SELECT event_id FROM lane1_event_anchors WHERE display_id IN(SELECT display_id FROM content_objects WHERE internal_id=?1))",[iid])?;
                    store.core().execute("DELETE FROM memory_shared_event_scope WHERE event_id IN(SELECT event_id FROM lane1_event_anchors WHERE display_id IN(SELECT display_id FROM content_objects WHERE internal_id=?1))",[iid])?;
                    store.core().execute("DELETE FROM lane1_event_anchors WHERE display_id IN(SELECT display_id FROM content_objects WHERE internal_id=?1)",[iid])?;
                    let deleted = store
                        .core()
                        .execute("DELETE FROM content_objects WHERE internal_id = ?1", [iid])?;
                    removed_content_objects += deleted;
                    store
                        .core()
                        .execute("DELETE FROM display_aliases WHERE internal_id = ?1", [iid])?;
                    store.core().execute(
                        "DELETE FROM provenance WHERE object_internal_id = ?1",
                        [iid],
                    )?;
                } else {
                    store.core().execute(
                        "DELETE FROM lane2_memory_transcript_refs WHERE transcript_internal_id=?1",
                        [iid],
                    )?;
                    store.core().execute(
                        "DELETE FROM episodic_evidence WHERE transcript_internal_id=?1",
                        [iid],
                    )?;
                    store.core().execute("UPDATE lane4_tx_origin_ledger SET state='retired' WHERE transcript_internal_id=?1",[iid])?;
                    store.transcript().execute(
                        "DELETE FROM formal_capture_sources WHERE transcript_internal_id=?1",
                        [iid],
                    )?;
                    store.core().execute(
                        "DELETE FROM lane1_event_links WHERE target_id=?1 AND target_kind='TX'",
                        [iid],
                    )?;
                    store.transcript().execute(
                        "DELETE FROM transcript_entries WHERE internal_id = ?1",
                        [iid],
                    )?;
                    // The retired reservation must never be replayed. Retain the
                    // historical outbox receipt with its old display ID but release
                    // the active uniqueness key for the next, freshly allocated ID.
                    store.core().execute(
                        "UPDATE cross_db_pending SET status='rolled_back', idempotency_key=NULL,
                            payload_body=NULL,payload_meta=NULL,updated_at_ms=?1
                         WHERE object_internal_id=?2 AND op_kind='transcript_upsert'",
                        params![now_ms, iid],
                    )?;
                    store.core().execute(
                        "DELETE FROM utterance_origin WHERE transcript_internal_id = ?1",
                        [iid],
                    )?;
                    store.core().execute(
                        "DELETE FROM provenance WHERE object_internal_id = ?1",
                        [iid],
                    )?;
                }
            }
            let del_map = store.core().execute(
                "DELETE FROM offline_id_map
                 WHERE source_db = ?1 AND member = ?2 AND workspace = ?3 AND old_id = ?4 AND (item_type=?5 OR substr(item_type,1,length(?5)+1)=?5||':')",
                params![source_db, member, workspace, old_id,source_table],
            )?;
            store.core().execute(
                "DELETE FROM migration_source_keys
                 WHERE source_db = ?1 AND member = ?2 AND workspace = ?3 AND old_id = ?4 AND (item_type=?5 OR substr(item_type,1,length(?5)+1)=?5||':')",
                params![source_db, member, workspace, old_id,source_table],
            )?;
            removed_id_mappings += del_map;
        }
    }

    let finalize = store.core().unchecked_transaction()?;
    let deactivated_dispositions = store.core().execute(
        "UPDATE lane4_migration_dispositions SET active = 0 WHERE batch_id = ?1 AND active = 1",
        [batch_id],
    )?;
    let deactivated_versions = store.core().execute(
        "UPDATE lane4_migration_versions SET active = 0 WHERE batch_id = ?1 AND active = 1",
        [batch_id],
    )?;
    let deactivated_links = store.core().execute(
        "UPDATE lane4_migration_links SET active = 0 WHERE batch_id = ?1 AND active = 1",
        [batch_id],
    )?;

    store.core().execute(
        "UPDATE lane4_migration_batches
         SET status = 'rolled_back', rollback_reason = ?1, rolled_back_at_ms = ?2
         WHERE batch_id = ?3",
        params![reason, now_ms, batch_id],
    )?;
    store.core().execute(
        "INSERT INTO lane4_migration_audit
            (batch_id, source_db, source_table, old_id, action, before_sha1, after_sha1, ts_ms, note)
         VALUES (?1, ?2, '*', '*', 'rollback_batch', NULL, NULL, ?3, ?4)",
        params![batch_id, source_db, now_ms, reason],
    )?;

    store.core().execute(
        "UPDATE lane4_source_state SET status='rolled_back' WHERE source_db=?1",
        [&source_db],
    )?;
    store.core().execute("UPDATE lane4_relation_projection SET state='retired' WHERE link_id IN(SELECT id FROM lane4_migration_links WHERE active=0)",[])?;
    backfill_links(store)?;
    backfill_read_relations(store)?;
    finalize.commit()?;
    Ok(BatchRollbackOutcome {
        batch_id,
        deactivated_dispositions,
        deactivated_versions,
        deactivated_links,
        removed_id_mappings,
        removed_content_objects,
        highwater_preserved: true,
    })
}

/// List all active dispositions for a migrated source_db.
pub fn list_dispositions(
    store: &MemoryStore,
    source_db_label: &str,
) -> Result<Vec<DispositionRecord>> {
    init_lane4_migration_tables(store)?;
    let mut stmt = store.core().prepare(
        "SELECT batch_id, source_db, source_table, old_id, member, workspace,
                disposition, new_internal_id, new_display_id, legacy_status, target_status,
                sort_time_tier, sort_time_ms, sort_time_source, sort_time_quality,
                evidence_note, rewritten_refs_count, active
         FROM lane4_migration_dispositions
         WHERE source_db = ?1 AND active = 1
         ORDER BY id ASC",
    )?;
    let rows = stmt.query_map([source_db_label], |r| {
        let disp_s: String = r.get(6)?;
        let active_i: i64 = r.get(17)?;
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
            disp_s,
            r.get(7)?,
            r.get(8)?,
            r.get(9)?,
            r.get(10)?,
            r.get(11)?,
            r.get(12)?,
            r.get(13)?,
            r.get(14)?,
            r.get(15)?,
            r.get(16)?,
            active_i != 0,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (
            batch_id,
            source_db,
            source_table,
            old_id,
            member,
            workspace,
            disp_s,
            new_internal_id,
            new_display_id,
            legacy_status,
            target_status,
            sort_time_tier,
            sort_time_ms,
            sort_time_source,
            sort_time_quality,
            evidence_note,
            rewritten_refs_count,
            active,
        ) = row?;
        out.push(DispositionRecord {
            batch_id,
            source_db,
            source_table,
            old_id,
            member,
            workspace,
            disposition: Disposition::parse(&disp_s)?,
            new_internal_id,
            new_display_id,
            legacy_status,
            target_status,
            sort_time_tier,
            sort_time_ms,
            sort_time_source,
            sort_time_quality,
            evidence_note,
            rewritten_refs_count,
            active,
        });
    }
    Ok(out)
}

/// Produce a full reconciliation report verifying every source row has an explicit disposition.
// A verified standalone source/cache must not create WAL/SHM sidecars merely
// from offline reads. Preserve normal read-only semantics for a source which
// already has a sidecar (the operator rejects such inputs before this call).
fn open_legacy_source(path: &Path) -> Result<Connection> {
    let has_sidecar=["-wal","-shm","-journal"].iter().any(|suffix|{
        let mut p=path.as_os_str().to_os_string();p.push(suffix);Path::new(&p).exists()
    });
    let flags=OpenFlags::SQLITE_OPEN_READ_ONLY|OpenFlags::SQLITE_OPEN_NO_MUTEX;
    if has_sidecar {return Ok(Connection::open_with_flags(path,flags)?);}
    let uri=crate::offline_migrate::immutable_uri(path).map_err(|e|MemoryError::InvalidArgument(e.to_string()))?;
    Ok(Connection::open_with_flags(uri,flags|OpenFlags::SQLITE_OPEN_URI)?)
}

pub fn reconcile_legacy_migration(
    store: &MemoryStore,
    legacy_db_path: &Path,
    source_db_label: &str,
) -> Result<MigrationReconcileReport> {
    init_lane4_migration_tables(store)?;
    store.ensure_migration_source_not_forgotten(source_db_label)?;
    let legacy_conn = open_legacy_source(legacy_db_path)?;

    let dispositions = list_dispositions(store, source_db_label)?;
    let mut accounted: BTreeSet<(String, String)> = BTreeSet::new();
    let mut verbatim_count = 0usize;
    let mut merged_count = 0usize;
    let mut corrected_count = 0usize;
    let mut archived_count = 0usize;
    let mut skipped_excluded_count = 0usize;
    for d in &dispositions {
        accounted.insert((d.source_table.clone(), d.old_id.clone()));
        match d.disposition {
            Disposition::Verbatim => verbatim_count += 1,
            Disposition::Merged => merged_count += 1,
            Disposition::Corrected => corrected_count += 1,
            Disposition::Archived => archived_count += 1,
            Disposition::SkippedExcluded => skipped_excluded_count += 1,
        }
    }

    let source_tables: [(&str, &str); 6] = [
        ("items", "SELECT CAST(id AS TEXT) FROM items"),
        ("memos", "SELECT CAST(id AS TEXT) FROM memos"),
        ("entries", "SELECT CAST(id AS TEXT) FROM entries"),
        (
            "event_anchors",
            "SELECT CAST(id AS TEXT) FROM event_anchors",
        ),
        (
            "episodic_items",
            "SELECT CAST(id AS TEXT) FROM episodic_items",
        ),
        (
            "transcript_messages",
            "SELECT CAST(id AS TEXT) FROM transcript_messages",
        ),
    ];

    let mut by_table = Vec::new();
    let mut missing_records = Vec::new();
    let mut total_source_rows = 0usize;
    let mut total_accounted_rows = 0usize;

    for (tbl, sql) in source_tables {
        if !table_exists(&legacy_conn, tbl)? {
            continue;
        }
        let mut stmt = legacy_conn.prepare(sql)?;
        let ids: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut acc_in_tbl = 0usize;
        for id in &ids {
            if accounted.contains(&(tbl.to_string(), id.clone())) {
                acc_in_tbl += 1;
            } else {
                missing_records.push((tbl.to_string(), id.clone()));
            }
        }
        total_source_rows += ids.len();
        total_accounted_rows += acc_in_tbl;
        by_table.push(TableReconcileCount {
            table_name: tbl.to_string(),
            source_rows: ids.len(),
            accounted_rows: acc_in_tbl,
        });
    }

    let offline_id_map_count: i64 = store.core().query_row(
        "SELECT COUNT(*) FROM offline_id_map WHERE source_db = ?1",
        [source_db_label],
        |r| r.get(0),
    )?;
    let migrated_versions_count: i64 = store.core().query_row(
        "SELECT COUNT(*) FROM lane4_migration_versions WHERE source_db = ?1 AND active = 1",
        [source_db_label],
        |r| r.get(0),
    )?;
    let resolved_links_count: i64 = store.core().query_row(
        "SELECT COUNT(*) FROM lane4_migration_links WHERE source_db = ?1 AND active = 1 AND status = 'resolved'",
        [source_db_label],
        |r| r.get(0),
    )?;
    let dangling_links_count: i64 = store.core().query_row(
        "SELECT COUNT(*) FROM lane4_migration_links WHERE source_db = ?1 AND active = 1 AND status != 'resolved'",
        [source_db_label],
        |r| r.get(0),
    )?;
    let audit_entries_count: i64 = store.core().query_row(
        "SELECT COUNT(*) FROM lane4_migration_audit WHERE source_db = ?1",
        [source_db_label],
        |r| r.get(0),
    )?;

    Ok(MigrationReconcileReport {
        source_db_label: source_db_label.to_string(),
        total_source_rows,
        total_accounted_rows,
        by_table,
        verbatim_count,
        merged_count,
        corrected_count,
        archived_count,
        skipped_excluded_count,
        offline_id_map_count: offline_id_map_count as usize,
        migrated_versions_count: migrated_versions_count as usize,
        resolved_links_count: resolved_links_count as usize,
        dangling_links_count: dangling_links_count as usize,
        audit_entries_count: audit_entries_count as usize,
        all_accounted_for: missing_records.is_empty() && total_source_rows == total_accounted_rows,
        missing_records,
    })
}

fn verify_read_projection(
    store: &MemoryStore,
    c: &Connection,
    db: &str,
    mismatches: &mut Vec<String>,
) -> Result<usize> {
    let mut gaps = 0;
    for d in list_dispositions(store, db)? {
        let Some(iid) = d.new_internal_id else {
            continue;
        };
        let kind = if d.source_table == "transcript_messages" {
            "formal_capture"
        } else if d
            .new_display_id
            .as_deref()
            .is_some_and(|id| id.starts_with("HO-"))
        {
            "handover"
        } else {
            "scope"
        };
        let state:Option<String>=store.core().query_row("SELECT state FROM lane4_read_projection WHERE source_db=?1 AND source_table=?2 AND old_id=?3 AND projection_kind=?4 AND target_internal_id=?5",
            params![db,d.source_table,d.old_id,kind,iid],|r|r.get(0)).optional()?;
        match state.as_deref() {
            Some("gap") => {
                gaps += 1;
                // Gap rows must not silently enter normal read scope.
                if d.disposition != Disposition::Merged {
                    let leaked: bool = if kind == "formal_capture" {
                        store.transcript().query_row("SELECT EXISTS(SELECT 1 FROM formal_capture_sources WHERE transcript_internal_id=?1)",[iid],|r|r.get(0))?
                    } else if kind == "handover" {
                        store.core().query_row("SELECT EXISTS(SELECT 1 FROM phase4_work_handovers WHERE handover_id=?1)",[iid],|r|r.get(0))?
                    } else {
                        store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_layer_scope WHERE object_internal_id=?1)",[iid],|r|r.get(0))?
                    };
                    if leaked {
                        mismatches.push(format!(
                            "gap unexpectedly has ordinary read metadata: {}:{}",
                            d.source_table, d.old_id
                        ));
                    }
                }
            }
            Some("materialized") => {
                let good = if kind == "formal_capture" {
                    let (host,member,ws,session,uid,role,seq,body,hash,ts,ingested):(String,String,String,String,String,String,i64,String,String,i64,i64)=c.query_row(
                         "SELECT host,agent_id,workspace_key,session_id,msg_uid,role,msg_seq,body,body_sha256,ts_ms,ingested_at FROM transcript_messages WHERE id=?1",
                         [&d.old_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?,r.get(9)?,r.get(10)?)))?;
                    let origin:Option<String>=store.transcript().query_row("SELECT origin_classification FROM transcript_entries WHERE internal_id=?1",[iid],|r|r.get(0)).optional()?.flatten();
                    let recorded_role =
                        if origin.as_deref() == Some("machine_injection") && role == "user" {
                            "machine"
                        } else {
                            &role
                        };
                    let ev:Option<(String,String,String,String,Option<String>,Option<String>,Option<i64>,bool)>=store.core().query_row("SELECT source_uid,body_sha256,original_role,origin,evidence_ref,host_source_version,source_offset,raw_only FROM lane4_tx_origin_ledger WHERE transcript_internal_id=?1 AND source_db=?2 AND old_id=?3 AND state!='retired'",params![iid,db,d.old_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?))).optional()?;
                    let Some((euid, ehash, erole, eorigin, eref, eversion, offset, raw)) = ev
                    else {
                        mismatches.push(format!("origin ledger absent: {}", d.old_id));
                        continue;
                    };
                    let computed = console_memory_v2::lane_onnx::artifact_sha256(body.as_bytes());
                    let capture_mode: String = store.transcript().query_row(
                        "SELECT capture_mode FROM transcript_entries WHERE internal_id=?1",
                        [iid],
                        |r| r.get(0),
                    )?;
                    if euid != uid
                        || ehash != computed
                        || erole != role
                        || origin.as_deref() != Some(eorigin.as_str())
                        || (eref.is_none() && (eorigin != "unknown_purpose" || !raw))
                        || (raw && capture_mode != "raw")
                    {
                        mismatches.push(format!(
                            "origin provenance/capture mode mismatch: {}",
                            d.old_id
                        ));
                    }
                    let Some((member, ws)) = projected_scope(store, db, &member, &ws)? else {
                        mismatches.push(format!("formal scope binding lost: {}", d.old_id));
                        continue;
                    };
                    let (actual_event,time_source)=verified_tx_target_time(store,db,&d.old_id,iid,ts,&uid,&role,seq,&hash)?;
                    let v = eversion.unwrap_or_else(|| {
                        format!(
                            "legacy-row:{}:{}:{}",
                            db,
                            d.old_id,
                            hash.to_ascii_lowercase()
                        )
                    });
                    store.transcript().query_row("SELECT EXISTS(SELECT 1 FROM formal_capture_sources WHERE transcript_internal_id=?1 AND host=?2 AND member=?3 AND workspace=?4 AND session_id=?5 AND source_uid=?6 AND role=?7 AND sequence=?8 AND source_version=?9 AND source_status=?10 AND body_hash=?11 AND event_time_ms=?12 AND recorded_at_ms=?13 AND source_offset IS ?14 AND time_source=?15)",
                       params![iid,host,member,ws,session,uid,recorded_role,seq,v,normalize_legacy_tx_status(&d.legacy_status).unwrap_or("unknown"),sha1_hex(&body),actual_event,normalize_ts_ms(Some(ingested)),offset,time_source],|r|r.get::<_,bool>(0))?
                } else if kind == "handover" {
                    if let Some((member, legacy_ws,_)) = proven_scope_with_shared(store,c,db,&d.source_table,&d.old_id,Prefix::Ho)?
                    {
                        if let Some((wid, _)) = bound_workspace(store, db, &legacy_ws)? {
                            store.core().query_row("SELECT EXISTS(SELECT 1 FROM phase4_work_handovers h JOIN phase4_workspace_members m ON m.workspace_id=h.workspace_id AND m.member=h.member WHERE h.handover_id=?1 AND h.workspace_id=?2 AND h.member=?3 AND h.created_at_ms=?4)",params![iid,wid,member,d.sort_time_ms],|r|r.get(0))?
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                } else {
                    match store.get_object(iid)? {
                        Some(o) => {
                            let Some((member,ws,shared_proof))=proven_scope_with_shared(store,c,db,&d.source_table,&d.old_id,o.prefix)? else {
                                mismatches.push(format!("scope source evidence lost: {}",d.old_id));continue;
                            };
                            match console_memory_v2::MemoryLayer::from_prefix(o.prefix) {
                                Some(layer) => {
                                    let Some((member, ws)) =
                                        projected_scope(store, db, &member, &ws)?
                                    else {
                                        mismatches
                                            .push(format!("scope binding lost: {}", d.old_id));
                                        continue;
                                    };
                                    let correct:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_layer_scope WHERE object_internal_id=?1 AND member=?2 AND workspace=?3 AND layer=?4)",params![iid,member,ws,layer.as_str()],|r|r.get(0))?;
                                    let archive:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane1_object_archive_state WHERE object_internal_id=?1 AND archived<>0)",[iid],|r|r.get(0))?;
                                    correct && archive == is_historical_archive(&d.legacy_status)
                                        && verify_shared_scope(store,db,&d.source_table,&d.old_id,iid,&ws,shared_proof.as_ref())?
                                }
                                None => false,
                            }
                        }
                        _ => false,
                    }
                };
                if !good {
                    mismatches.push(format!(
                        "actual read metadata differs: {}:{}",
                        d.source_table, d.old_id
                    ))
                }
                if !is_historical_archive(&d.legacy_status)
                    && matches!(d.source_table.as_str(), "event_anchors" | "episodic_items")
                {
                    let k = if d.source_table == "event_anchors" {
                        "event"
                    } else {
                        "episodic"
                    };
                    let model:Option<String>=store.core().query_row("SELECT state FROM lane4_read_projection WHERE source_db=?1 AND source_table=?2 AND old_id=?3 AND projection_kind=?4 AND target_internal_id=?5",params![db,d.source_table,d.old_id,k,iid],|r|r.get(0)).optional()?;
                    match model.as_deref() {
                        Some("gap") => gaps += 1,
                        Some("materialized") => {
                            let good: bool = if k == "event" {
                                let (title,cues,event,created):(String,String,Option<i64>,Option<i64>)=c.query_row("SELECT title,cues_json,first_ts,created_at FROM event_anchors WHERE id=?1",[&d.old_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
                                store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane1_event_anchors WHERE display_id=?1 AND title=?2 AND summary=?3 AND event_time_ms=?4 AND created_at_ms=?5 AND workspace=?6 AND created_by=?7)",
                                params![d.new_display_id,title,cues,normalize_ts_ms(event),normalize_ts_ms(created),store.core().query_row("SELECT workspace FROM memory_layer_scope WHERE object_internal_id=?1",[iid],|r|r.get::<_,String>(0))?,store.core().query_row("SELECT member FROM memory_layer_scope WHERE object_internal_id=?1",[iid],|r|r.get::<_,String>(0))?],|r|r.get(0))?
                            } else {
                                let (title,cues,emotion,created):(String,String,Option<String>,i64)=c.query_row("SELECT title,cues_json,emotion_snapshot_json,created_at FROM episodic_items WHERE id=?1",[&d.old_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
                                store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane1_episodic_meta WHERE object_internal_id=?1 AND owner_member=?2 AND title=?3 AND cues=?4 AND emotion_snapshot IS ?5 AND is_formal=1 AND created_at_ms=?6)",params![iid,d.member,title,cues,emotion,normalize_ts_ms(Some(created))],|r|r.get(0))?
                            };
                            if !good {
                                mismatches
                                    .push(format!("actual {k} read model differs: {}", d.old_id))
                            }
                        }
                        _ => {
                            mismatches.push(format!("missing {k} projection ledger: {}", d.old_id))
                        }
                    }
                }
            }
            _ => mismatches.push(format!(
                "missing projection ledger: {}:{}",
                d.source_table, d.old_id
            )),
        }
    }
    let mut q=store.core().prepare("SELECT l.id,l.src_source_db,l.src_kind,l.src_old_id,l.dst_source_db,l.dst_kind,l.dst_old_id,l.source_table,l.rel_kind,p.state FROM lane4_migration_links l LEFT JOIN lane4_relation_projection p ON l.id=p.link_id WHERE l.source_db=?1 AND l.active=1")?;
    let rows = q.query_map([db], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, String>(7)?,
            r.get::<_, String>(8)?,
            r.get::<_, Option<String>>(9)?,
        ))
    })?;
    for row in rows {
        let (id, sdb, sk, so, ddb, dk, dold, table, rk, state) = row?;
        if state.as_deref() == Some("gap") {
            gaps += 1;
            continue;
        }
        if state.as_deref() != Some("materialized") {
            mismatches.push(format!("relation projection ledger missing: {id}"));
            continue;
        }
        let (Some((si, sd)), Some((di, dd))) = (
            mapping_target(store, &sdb, route_table(&sk), &so)?,
            mapping_target(store, &ddb, route_table(&dk), &dold)?,
        ) else {
            mismatches.push(format!("projected relation endpoints absent: {id}"));
            continue;
        };
        let (Some((sm, sw, sp)), Some((dm, dw, dp))) =
            (model_scope(store, &sk, si)?, model_scope(store, &dk, di)?)
        else {
            mismatches.push(format!("projected relation scope absent: {id}"));
            continue;
        };
        if sk=="event"&&dk=="event"&&table=="event_anchors"&&rk=="parent_event"{
            if !verify_projected_event_parent(store,id,&sdb,&so,&ddb,&dold,&sd,&dd,&sm,&sw,&dm,&dw)?{mismatches.push(format!("projected event parent differs: {id}"))}continue;
        }
        if (sk=="event"&&dk!="event"&&table=="event_links")||(sk=="episodic"&&dk=="event"&&rk=="belongs_to_event"){
            let scope=if sk=="event"{event_link_scope(store,&sdb,&so,&sd,&sm,&sw,di,&dp,&dm,&dw)?}
                else{event_link_scope(store,&ddb,&dold,&dd,&dm,&dw,si,&sp,&sm,&sw)?};
            if !scope.as_ref().map(|s|exact_native_event_link(store,s)).transpose()?.unwrap_or(false){
                mismatches.push(format!("projected event link native visibility differs: {id}"));
            }
            continue;
        }
        if sm != dm || sw != dw || sm == "shared" {
            mismatches.push(format!("projected relation crosses scope: {id}"));
            continue;
        }
        let good = if dk == "transcript"
            && (table == "transcript_refs" || (sk == "episodic" && rk == "source_tx_ref"))
        {
            let (uid,version,source_status):(String,String,String)=store.transcript().query_row("SELECT source_uid,source_version,source_status FROM formal_capture_sources WHERE transcript_internal_id=?1",[di],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
            let bound:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane2_memory_transcript_refs WHERE memory_internal_id=?1 AND transcript_internal_id=?2 AND source_uid=?3 AND bound_source_version=?4 AND bound_source_status=?5)",params![si,di,uid,version,source_status],|r|r.get(0))?;
            let ep = if sk == "episodic" {
                store.core().query_row("SELECT EXISTS(SELECT 1 FROM episodic_evidence WHERE episode_internal_id=?1 AND transcript_internal_id=?2)",params![si,di],|r|r.get(0))?
            } else {
                true
            };
            bound && ep
        } else {
            false
        };
        if !good {
            mismatches.push(format!(
                "projected business relation missing or changed: {id}"
            ))
        }
    }
    Ok(gaps)
}
/// Gap keys preserve namespace and link kind, and are never inferred from bare IDs.
pub type LegacyGapKey = (String, String, String, String, String, String, String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeepMigrationReconcileReport {
    pub base: MigrationReconcileReport,
    pub source_matches_seal: bool,
    pub receipts_verified: bool,
    pub mismatch_details: Vec<String>,
    pub pending: usize,
    pub ambiguous: usize,
    pub missing: Vec<LegacyGapKey>,
    pub verified_with_known_gaps: bool,
    /// Known-incomplete business projections are separate from exact ledger reconciliation.
    pub business_projection_gaps: usize,
    pub all_business_projections_ready: bool,
}

/// Verifies migrated content bytes, historical bodies, expected edge ledger and the
/// actual destination identities. This explicitly does NOT claim that legacy edge
/// semantics have been materialized into the separate v2 business event/ref tables.
pub fn reconcile_legacy_migration_deep(
    store: &MemoryStore,
    legacy_db_path: &Path,
    db: &str,
    known_missing: &BTreeSet<LegacyGapKey>,
) -> Result<DeepMigrationReconcileReport> {
    let base = reconcile_legacy_migration(store, legacy_db_path, db)?;
    let c = open_legacy_source(legacy_db_path)?;
    c.execute_batch("BEGIN")?;
    let sealed: Option<(String, String)> = store
        .core()
        .query_row(
            "SELECT source_sha1,status FROM lane4_source_state WHERE source_db=?1",
            [db],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let source_matches_seal = match sealed {
        Some((digest, status)) => status == "completed" && digest == source_digest(&c)?,
        None => false,
    };
    let receipts_verified = match check_receipts(store, db) {
        Ok(()) => true,
        Err(MemoryError::Conflict(_)) => false,
        Err(e) => return Err(e),
    };
    let shared_source:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_shared_scope_source WHERE source_db=?1)",[db],|r|r.get(0))?;
    if shared_source{validate_shared_scope_schema(&c)?;}
    let has_tx_meta=table_exists(&c,"transcript_messages")?&&column_exists(&c,"transcript_messages","meta_json")?;
    let mut mismatch_details = Vec::new();
    for d in list_dispositions(store, db)? {
        let mapping = match mapping_target(store, db, &d.source_table, &d.old_id) {
            Ok(Some(m)) => m,
            Ok(None) | Err(MemoryError::Conflict(_)) => {
                mismatch_details.push(format!(
                    "target identity missing: {}:{}",
                    d.source_table, d.old_id
                ));
                continue;
            }
            Err(e) => return Err(e),
        };
        if d.disposition == Disposition::Merged {
            continue;
        }
        // A verified source-time display ID must agree with the six-tier provenance.
        // Merged source rows retain their canonical target's minute by design.
        if let Some(ts) = d.sort_time_ms {
            let expected_minute = chrono::DateTime::from_timestamp_millis(ts)
                .ok_or_else(|| {
                    MemoryError::InvalidArgument("historical sort time out of range".into())
                })?
                .with_timezone(
                    &chrono::FixedOffset::east_opt(8 * 3600).expect("valid Beijing offset"),
                )
                .format("%Y%m%d%H%M")
                .to_string();
            match console_memory_v2::parse_display_id(&mapping.1) {
                Ok((_, minute, _)) if minute == expected_minute => {}
                _ => mismatch_details.push(format!(
                    "historical display minute mismatch: {}:{}",
                    d.source_table, d.old_id
                )),
            }
        } else {
            mismatch_details.push(format!(
                "historical display sort time absent: {}:{}",
                d.source_table, d.old_id
            ));
        }
        let actual: Option<Option<String>> = if d.source_table == "transcript_messages" {
            store
                .transcript()
                .query_row(
                    "SELECT body FROM transcript_entries WHERE internal_id=?1",
                    [mapping.0],
                    |r| r.get(0),
                )
                .optional()?
        } else {
            store
                .core()
                .query_row(
                    "SELECT body FROM content_objects WHERE internal_id=?1",
                    [mapping.0],
                    |r| r.get(0),
                )
                .optional()?
        };
        let expected:Option<String>=store.core().query_row(
            "SELECT after_sha1 FROM lane4_migration_audit WHERE source_db=?1 AND source_table=?2 AND old_id=?3 AND after_sha1 IS NOT NULL
              AND (batch_id=?4 OR action='rewrite_refs') ORDER BY id DESC LIMIT 1",
            params![db,d.source_table,d.old_id,d.batch_id],|r|r.get(0)).optional()?;
        let actual_hash = actual.flatten().map(|b| sha1_hex(&b));
        if actual_hash.is_none() || expected != actual_hash {
            mismatch_details.push(format!(
                "content bytes mismatch: {}:{}",
                d.source_table, d.old_id
            ));
        }
        if d.source_table=="items"&&!verify_item_lifecycle_projection(store,&c,db,&d.old_id,mapping.0,&d.disposition)?{mismatch_details.push(format!("actual item lifecycle proof differs: {}",d.old_id));}
        if d.source_table != "transcript_messages" {
            let actual_version:Option<Option<String>>=store.core().query_row(
                "SELECT v.body FROM content_objects o JOIN versions v ON v.internal_id=o.current_version_internal_id AND v.object_internal_id=o.internal_id WHERE o.internal_id=?1",
                [mapping.0],|r|r.get(0)).optional()?;
            if actual_version.flatten().map(|b| sha1_hex(&b)) != actual_hash {
                mismatch_details.push(format!(
                    "current business version differs: {}:{}",
                    d.source_table, d.old_id
                ));
            }
        }
        if d.source_table == "transcript_messages" {
            if !verify_tx_time_projection(store,&c,db,&d,mapping.0)?{mismatch_details.push(format!("raw transcript time proof differs: {}",d.old_id));}
            if !verify_tx_source_metadata(store,&c,db,&d.old_id,mapping.0,has_tx_meta)?{
                mismatch_details.push(format!("raw transcript source metadata differs: {}",d.old_id));
            }
            let original: Option<String> = c
                .query_row(
                    "SELECT body FROM transcript_messages WHERE id=?1",
                    [&d.old_id],
                    |r| r.get(0),
                )
                .optional()?;
            if original.map(|b| sha1_hex(&b)) != actual_hash {
                mismatch_details.push(format!("verbatim source mismatch: {}", d.old_id));
            }
        }
    }
    // Check expected historical source keys and actual bytes (not hash column alone).
    let mut expected_versions = BTreeSet::new();
    for (table, parent, sql) in [
        (
            "item_history",
            "items",
            "SELECT CAST(item_id AS TEXT),version,body FROM item_history",
        ),
        (
            "memos_history",
            "memos",
            "SELECT CAST(memo_id AS TEXT),version,content FROM memos_history",
        ),
    ] {
        if !table_exists(&c, table)? {
            continue;
        }
        let mut q = c.prepare(sql)?;
        let rows = q.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (old, ver, body) = row?;
            expected_versions.insert((table.to_string(), old.clone(), ver));
            let actual:Option<(i64,String,String,String)>=store.core().query_row(
               "SELECT new_object_internal_id,new_display_id,body,body_sha1 FROM lane4_migration_versions WHERE source_db=?1 AND source_table=?2 AND old_parent_id=?3 AND legacy_version=?4 AND active=1",
               params![db,table,old,ver],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
            match (actual, mapping_target(store, db, parent, &old)) {
                (Some((iid, id, actual_body, hash)), Ok(Some((expected_iid, expected_id))))
                    if iid == expected_iid
                        && id == expected_id
                        && actual_body == body
                        && hash == sha1_hex(&body) => {}
                (_, Err(e)) if !matches!(e, MemoryError::Conflict(_)) => return Err(e),
                _ => mismatch_details
                    .push(format!("historical version mismatch: {table}:{old}:{ver}")),
            }
        }
    }
    let actual_versions: BTreeSet<(String, String, i64)> = {
        let mut q=store.core().prepare("SELECT source_table,old_parent_id,legacy_version FROM lane4_migration_versions WHERE source_db=?1 AND active=1")?;
        let a = q
            .query_map([db], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<std::result::Result<BTreeSet<_>, _>>()?;
        a
    };
    if actual_versions != expected_versions {
        mismatch_details.push("historical version key set differs".into())
    }
    let mut expected_links = BTreeSet::new();
    visit_legacy_links(&c, |table, sk, so, dk, dold, rk, _| {
        expected_links.insert((
            db.to_string(),
            table.into(),
            sk.into(),
            so.into(),
            dk.into(),
            dold.into(),
            rk.into(),
        ));
        Ok(())
    })?;
    let mut pending = 0;
    let mut ambiguous = 0;
    let mut missing = Vec::new();
    let mut actual_links = BTreeSet::new();
    let mut stmt=store.core().prepare("SELECT source_table,src_kind,src_old_id,dst_kind,dst_old_id,rel_kind,status,src_source_db,src_new_display_id,dst_source_db,dst_new_display_id FROM lane4_migration_links WHERE source_db=?1 AND active=1")?;
    let rows = stmt.query_map([db], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, String>(7)?,
            r.get::<_, Option<String>>(8)?,
            r.get::<_, String>(9)?,
            r.get::<_, Option<String>>(10)?,
        ))
    })?;
    for row in rows {
        let (table, sk, so, dk, dold, rk, stat, sdb, sid, ddb, did) = row?;
        let key = (
            db.into(),
            table,
            sk.clone(),
            so.clone(),
            dk.clone(),
            dold.clone(),
            rk,
        );
        actual_links.insert(key.clone());
        let (esdb, esid, ss) = match endpoint(store, db, &sk, &so) {
            Ok(e) => endpoint_columns(e),
            Err(MemoryError::Conflict(_)) => {
                mismatch_details.push(format!("relation source target invalid: {key:?}"));
                continue;
            }
            Err(e) => return Err(e),
        };
        let (eddb, edid, ds) = match endpoint(store, db, &dk, &dold) {
            Ok(e) => endpoint_columns(e),
            Err(MemoryError::Conflict(_)) => {
                mismatch_details.push(format!("relation target invalid: {key:?}"));
                continue;
            }
            Err(e) => return Err(e),
        };
        let expected = if ss == "resolved" && ds == "resolved" {
            "resolved"
        } else if ss == "ambiguous_conflict" || ds == "ambiguous_conflict" {
            "ambiguous_conflict"
        } else if ss == "pending_external_source" || ds == "pending_external_source" {
            "pending_external_source"
        } else if ss == "missing_source" || ds == "missing_source" {
            "missing_source"
        } else {
            "dangling"
        };
        if expected != stat || sdb != esdb || sid != esid || ddb != eddb || did != edid {
            mismatch_details.push(format!("relation target/status inconsistent: {key:?}"));
        }
        match stat.as_str() {
            "resolved" => {}
            "pending_external_source" => pending += 1,
            "ambiguous_conflict" => ambiguous += 1,
            "missing_source" | "dangling" => missing.push(key),
            _ => mismatch_details.push("unknown relation status".into()),
        }
    }
    if actual_links != expected_links {
        mismatch_details.push("relation key set differs from source".into())
    }
    let bad_batch:i64=store.core().query_row(
      "SELECT (SELECT count(*) FROM lane4_migration_dispositions d WHERE d.source_db=?1 AND active=1 AND NOT EXISTS(SELECT 1 FROM lane4_migration_batches b WHERE d.batch_id=b.batch_id AND b.source_db=d.source_db AND b.status='committed'))
      +(SELECT count(*) FROM lane4_migration_versions d WHERE d.source_db=?1 AND active=1 AND NOT EXISTS(SELECT 1 FROM lane4_migration_batches b WHERE d.batch_id=b.batch_id AND b.source_db=d.source_db AND b.status='committed'))
      +(SELECT count(*) FROM lane4_migration_links d WHERE d.source_db=?1 AND active=1 AND NOT EXISTS(SELECT 1 FROM lane4_migration_batches b WHERE d.batch_id=b.batch_id AND b.source_db=d.source_db AND b.status='committed'))",
      [db],|r|r.get(0))?;
    if bad_batch != 0 {
        mismatch_details.push(format!(
            "{bad_batch} active records reference missing/noncommitted batches"
        ))
    }
    verify_native_memo_histories(store,&c,db,&mut mismatch_details)?;
    verify_handover_scope(store,&c,db,&mut mismatch_details)?;
    let business_projection_gaps = verify_read_projection(store, &c, db, &mut mismatch_details)?;
    let verified_with_known_gaps = base.all_accounted_for
        && source_matches_seal
        && receipts_verified
        && mismatch_details.is_empty()
        && pending == 0
        && ambiguous == 0
        && missing.iter().all(|k| known_missing.contains(k));
    let all_business_projections_ready = verified_with_known_gaps && business_projection_gaps == 0;
    Ok(DeepMigrationReconcileReport {
        base,
        source_matches_seal,
        receipts_verified,
        mismatch_details,
        pending,
        ambiguous,
        missing,
        verified_with_known_gaps,
        business_projection_gaps,
        all_business_projections_ready,
    })
}

include!("lane4_memo_native_history.inc.rs");

include!("lane4_handover_scope.inc.rs");

include!("lane4_tx_time.inc.rs");

include!("lane4_event_link_scope.inc.rs");
