// SPDX-License-Identifier: GPL-3.0-only
//! Lane 2 (MT-01): 指定维护者授权、Lease、每小时查有活才领、阈值触发、公平/可续/幂等调度、
//! 独立复核时间、原话版本引用失效标待复核（严格对齐 #160 架构与数据契约第 7 条）。

use std::collections::{BTreeMap, HashSet};

use rusqlite::{params, OptionalExtension};

use console_memory_v2::{MemoryError, MemoryStore, Result};

#[path="maintenance_outputs.rs"]
mod outputs;
pub use outputs::{MaintenanceOutput,output_receipts};

pub const LANE2_MAINT_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS lane2_maint_outputs(
    batch_id TEXT NOT NULL, ordinal INTEGER NOT NULL, display_id TEXT NOT NULL UNIQUE,
    PRIMARY KEY(batch_id,ordinal)
);
CREATE TABLE IF NOT EXISTS lane2_maintainer_grants (
    grant_id TEXT PRIMARY KEY,
    member TEXT NOT NULL,
    allowed_session_id TEXT NOT NULL,
    scope_member TEXT,
    scope_workspace TEXT,
    allowed_actions TEXT NOT NULL,
    granted_by TEXT NOT NULL,
    granted_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER,
    revoked_at_ms INTEGER
);

CREATE TABLE IF NOT EXISTS lane2_maint_leases (
    lease_key TEXT PRIMARY KEY,
    lease_id TEXT NOT NULL UNIQUE,
    grant_id TEXT NOT NULL,
    holder_member TEXT NOT NULL,
    holder_session_id TEXT NOT NULL,
    fencing_token INTEGER NOT NULL,
    acquired_at_ms INTEGER NOT NULL,
    heartbeat_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    released_at_ms INTEGER
);

CREATE TABLE IF NOT EXISTS lane2_maint_poll_state (
    poll_key TEXT PRIMARY KEY,
    last_polled_at_ms INTEGER NOT NULL,
    last_outcome TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS lane2_maint_fairness (
    bucket_key TEXT PRIMARY KEY,
    member TEXT NOT NULL,
    workspace TEXT NOT NULL,
    last_served_at_ms INTEGER NOT NULL DEFAULT 0,
    serve_count INTEGER NOT NULL DEFAULT 0,
    last_served_seq INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS lane2_maint_fairness_clock (
    id INTEGER PRIMARY KEY CHECK(id = 1),
    seq INTEGER NOT NULL DEFAULT 0
);
INSERT OR IGNORE INTO lane2_maint_fairness_clock(id, seq) VALUES (1, 0);

CREATE TABLE IF NOT EXISTS lane2_maint_checkpoints (
    bucket_key TEXT NOT NULL,
    task_kind TEXT NOT NULL CHECK(task_kind IN ('extract','draft_fallback','consolidate','review')),
    cursor_id INTEGER NOT NULL DEFAULT 0,
    last_batch_id TEXT,
    last_run_at_ms INTEGER NOT NULL DEFAULT 0,
    last_completed_at_ms INTEGER,
    processed_total INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(bucket_key, task_kind)
);

CREATE TABLE IF NOT EXISTS lane2_maint_batches (
    batch_id TEXT PRIMARY KEY,
    lease_id TEXT NOT NULL,
    fencing_token INTEGER NOT NULL,
    grant_id TEXT NOT NULL,
    actor_member TEXT NOT NULL,
    actor_session_id TEXT NOT NULL,
    bucket_member TEXT NOT NULL,
    bucket_workspace TEXT NOT NULL,
    task_kind TEXT NOT NULL CHECK(task_kind IN ('extract','draft_fallback','consolidate','review')),
    decision_kind TEXT NOT NULL,
    reason TEXT NOT NULL,
    evidence_refs TEXT NOT NULL,
    item_count INTEGER NOT NULL,
    char_count INTEGER NOT NULL,
    status TEXT NOT NULL CHECK(status IN ('running','completed','failed')),
    started_at_ms INTEGER NOT NULL,
    finished_at_ms INTEGER
);

CREATE TABLE IF NOT EXISTS lane2_maint_processed_items (
    idempotency_key TEXT PRIMARY KEY,
    batch_id TEXT NOT NULL,
    task_kind TEXT NOT NULL,
    bucket_key TEXT NOT NULL,
    item_id INTEGER NOT NULL,
    item_version TEXT NOT NULL,
    processed_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS lane2_maint_processed_lookup
    ON lane2_maint_processed_items(task_kind, bucket_key, item_id);


-- Exact request/receipt data includes no bodies. Historical receipts are never
-- reactivated or rewritten, even after a candidate is deleted/forgotten.
CREATE TABLE IF NOT EXISTS lane2_maint_batch_payload (
    batch_id TEXT PRIMARY KEY,
    payload TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS lane2_maint_batch_item_receipts (
    batch_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    item_id INTEGER NOT NULL,
    display_id TEXT NOT NULL,
    item_version TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    char_count INTEGER NOT NULL,
    PRIMARY KEY(batch_id, ordinal)
);
CREATE TABLE IF NOT EXISTS lane2_maint_manual_requests (
    request_id TEXT PRIMARY KEY,
    grant_id TEXT NOT NULL,
    actor_member TEXT NOT NULL,
    actor_session_id TEXT NOT NULL,
    member TEXT NOT NULL,
    workspace TEXT NOT NULL,
    task_kind TEXT NOT NULL CHECK(task_kind IN ('consolidate','review')),
    payload TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS lane2_maint_manual_items (
    request_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    item_id INTEGER NOT NULL,
    display_id TEXT NOT NULL,
    item_version TEXT NOT NULL,
    consumed_batch_id TEXT,
    PRIMARY KEY(request_id, ordinal),
    UNIQUE(request_id,item_id)
);
CREATE INDEX IF NOT EXISTS lane2_maint_manual_pending
    ON lane2_maint_manual_items(item_id,item_version,consumed_batch_id);
CREATE INDEX IF NOT EXISTS lane2_maint_manual_bucket
    ON lane2_maint_manual_requests(member,workspace,task_kind,created_at_ms,request_id);

-- Holds are not processed work; independent state survives retries and restart.
CREATE TABLE IF NOT EXISTS lane2_maint_conflict_holds (
    batch_id TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    task_kind TEXT NOT NULL,
    bucket_key TEXT NOT NULL,
    item_id INTEGER NOT NULL,
    item_version TEXT NOT NULL,
    held_at_ms INTEGER NOT NULL,
    resumed_at_ms INTEGER,
    resumed_by TEXT,
    resume_reason TEXT,
    resume_evidence TEXT,
    PRIMARY KEY(batch_id,idempotency_key)
);
CREATE UNIQUE INDEX IF NOT EXISTS lane2_maint_conflict_active
    ON lane2_maint_conflict_holds(idempotency_key) WHERE resumed_at_ms IS NULL;

CREATE TABLE IF NOT EXISTS lane2_episodic_drafts (
    draft_id INTEGER PRIMARY KEY AUTOINCREMENT,
    member TEXT NOT NULL,
    workspace TEXT NOT NULL,
    session_id TEXT NOT NULL,
    body TEXT NOT NULL,
    status TEXT NOT NULL CHECK(status IN ('pending','promoted','discarded')),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS lane2_episodic_drafts_lookup
    ON lane2_episodic_drafts(status, member, workspace, created_at_ms);

CREATE TABLE IF NOT EXISTS lane2_memory_review_state (
    memory_internal_id INTEGER PRIMARY KEY,
    member TEXT NOT NULL,
    workspace TEXT NOT NULL,
    consolidation_eligible INTEGER NOT NULL DEFAULT 0,
    consolidation_queued_at_ms INTEGER,
    consolidated_at_ms INTEGER,
    last_reviewed_at_ms INTEGER,
    review_count INTEGER NOT NULL DEFAULT 0,
    needs_review INTEGER NOT NULL DEFAULT 0,
    needs_review_reason TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS lane2_memory_review_bucket
    ON lane2_memory_review_state(member, workspace);

-- Fresh ST is tracked for thermal eligibility, not counted as a new long-term
-- review. This is a lifecycle marker, not a fabricated semantic review date.
CREATE TABLE IF NOT EXISTS lane2_maint_fresh_short_term (
    memory_internal_id INTEGER PRIMARY KEY,
    registered_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS lane2_maint_registration_evidence (
    memory_internal_id INTEGER PRIMARY KEY,
    member TEXT NOT NULL,
    workspace TEXT NOT NULL,
    layer TEXT NOT NULL,
    consolidation_eligible INTEGER NOT NULL,
    evidence_ref TEXT NOT NULL,
    origin TEXT NOT NULL CHECK(origin IN ('explicit_maintainer','verified_migration')),
    registered_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS lane2_memory_transcript_refs (
    memory_internal_id INTEGER NOT NULL,
    transcript_internal_id INTEGER NOT NULL,
    source_uid TEXT NOT NULL,
    bound_source_version TEXT NOT NULL,
    bound_source_status TEXT NOT NULL,
    bound_branch_id TEXT,
    bound_at_ms INTEGER NOT NULL,
    stale INTEGER NOT NULL DEFAULT 0,
    stale_reason TEXT,
    PRIMARY KEY(memory_internal_id, transcript_internal_id)
);
CREATE INDEX IF NOT EXISTS lane2_memory_transcript_refs_uid
    ON lane2_memory_transcript_refs(source_uid);
"#;

pub const HOUR_MS: i64 = 3_600_000;
pub const DAY_MS: i64 = 86_400_000;

/// 可配置维护策略（不硬编码阈值；Default 为 #160 第 7 条规定的默认值）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaintenancePolicy {
    pub poll_interval_ms: i64,
    pub lease_ttl_ms: i64,
    pub extract_min_entries: usize,
    pub extract_min_sessions: usize,
    pub extract_max_age_ms: i64,
    pub extract_batch_max_entries: usize,
    pub extract_batch_max_chars: usize,
    pub draft_fallback_min_age_ms: i64,
    pub draft_fallback_batch_max_entries: usize,
    pub consolidate_min_candidates: usize,
    pub consolidate_max_age_ms: i64,
    pub consolidate_batch_max_entries: usize,
    pub review_min_new_items: usize,
    pub review_max_age_ms: i64,
    pub review_batch_max_entries: usize,
}

impl Default for MaintenancePolicy {
    fn default() -> Self {
        Self {
            poll_interval_ms: HOUR_MS,
            lease_ttl_ms: 15 * 60 * 1_000,
            extract_min_entries: 12,
            extract_min_sessions: 3,
            extract_max_age_ms: 6 * HOUR_MS,
            extract_batch_max_entries: 60,
            extract_batch_max_chars: 24_000,
            draft_fallback_min_age_ms: 6 * HOUR_MS,
            draft_fallback_batch_max_entries: 6,
            consolidate_min_candidates: 100,
            consolidate_max_age_ms: 7 * DAY_MS,
            consolidate_batch_max_entries: 100,
            review_min_new_items: 20,
            review_max_age_ms: 7 * DAY_MS,
            review_batch_max_entries: 20,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MaintenanceTaskKind {
    Extract,
    DraftFallback,
    Consolidate,
    Review,
}

impl MaintenanceTaskKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Extract => "extract",
            Self::DraftFallback => "draft_fallback",
            Self::Consolidate => "consolidate",
            Self::Review => "review",
        }
    }

    pub fn from_str(s: &str) -> Result<Self> {
        match s {
            "extract" => Ok(Self::Extract),
            "draft_fallback" => Ok(Self::DraftFallback),
            "consolidate" => Ok(Self::Consolidate),
            "review" => Ok(Self::Review),
            other => Err(MemoryError::InvalidArgument(format!(
                "unknown task kind: {other}"
            ))),
        }
    }
}

/// 按 #160 第 7 条区分更新、纠错、不同视角、冲突及常规维护批次。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaintenanceDecisionKind {
    NoMemory,
    Extract,
    DraftFallback,
    Consolidate,
    Review,
    Update,
    Correction,
    DifferentPerspective,
    ConflictHold,
}

impl MaintenanceDecisionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NoMemory => "no_memory",
            Self::Extract => "extract",
            Self::DraftFallback => "draft_fallback",
            Self::Consolidate => "consolidate",
            Self::Review => "review",
            Self::Update => "update",
            Self::Correction => "correction",
            Self::DifferentPerspective => "different_perspective",
            Self::ConflictHold => "conflict_hold",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaintainerGrantInput {
    pub grant_id: String,
    pub member: String,
    /// 专门授权绑定的维护者会话 ID（可与日用成员同身份、不同会话）。
    pub allowed_session_id: String,
    pub scope_member: Option<String>,
    pub scope_workspace: Option<String>,
    pub allowed_actions: Vec<String>,
    pub granted_by: String,
    pub granted_at_ms: i64,
    pub expires_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaintainerGrant {
    pub grant_id: String,
    pub member: String,
    pub allowed_session_id: String,
    pub scope_member: Option<String>,
    pub scope_workspace: Option<String>,
    pub allowed_actions: Vec<String>,
    pub granted_by: String,
    pub granted_at_ms: i64,
    pub expires_at_ms: Option<i64>,
    pub revoked_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaintainerCredentials {
    pub grant_id: String,
    pub member: String,
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaintenanceLease {
    pub lease_key: String,
    pub lease_id: String,
    pub grant_id: String,
    pub holder_member: String,
    pub holder_session_id: String,
    pub fencing_token: i64,
    pub acquired_at_ms: i64,
    pub heartbeat_at_ms: i64,
    pub expires_at_ms: i64,
    pub released_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BucketWorkStatus {
    pub member: String,
    pub workspace: String,
    pub last_served_at_ms: i64,
    pub last_served_seq: i64,
    pub pending_extract_entries: usize,
    pub pending_extract_sessions: usize,
    pub oldest_extract_age_ms: i64,
    pub extract_ready: bool,
    pub pending_fallback_drafts: usize,
    pub draft_fallback_ready: bool,
    pub pending_consolidate_candidates: usize,
    pub oldest_consolidate_age_ms: i64,
    pub consolidate_ready: bool,
    pub pending_review_new_items: usize,
    pub pending_review_stale_items: usize,
    pub oldest_review_wait_ms: i64,
    pub review_ready: bool,
}

impl BucketWorkStatus {
    pub fn ready_tasks(&self) -> Vec<MaintenanceTaskKind> {
        let mut tasks = Vec::new();
        if self.extract_ready {
            tasks.push(MaintenanceTaskKind::Extract);
        }
        if self.draft_fallback_ready {
            tasks.push(MaintenanceTaskKind::DraftFallback);
        }
        if self.consolidate_ready {
            tasks.push(MaintenanceTaskKind::Consolidate);
        }
        if self.review_ready {
            tasks.push(MaintenanceTaskKind::Review);
        }
        tasks
    }

    pub fn has_ready_work(&self) -> bool {
        self.extract_ready || self.draft_fallback_ready || self.consolidate_ready || self.review_ready
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaintenanceWorkSummary {
    pub checked_at_ms: i64,
    pub buckets: Vec<BucketWorkStatus>,
    pub total_ready_buckets: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedWorkAssignment {
    pub member: String,
    pub workspace: String,
    pub task_kind: MaintenanceTaskKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HourlyPollRequest {
    pub poll_key: String,
    pub lease_key: String,
    pub now_ms: i64,
    pub force_check: bool,
    /// 可选：若无维护者配置，传 None；有活时返回 WorkPendingNoMaintainer，不影响正常使用。
    pub maintainer: Option<MaintainerCredentials>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HourlyPollOutcome {
    /// 尚未到下一个每小时检查窗口。
    TooSoon { next_poll_at_ms: i64 },
    /// 本小时检查无待办活：不领 lease、不唤醒维护者。
    Idle {
        next_poll_at_ms: i64,
        summary: MaintenanceWorkSummary,
    },
    /// 有待办活但当前未配置维护者：不影响正常使用，不领 lease。
    WorkPendingNoMaintainer {
        next_poll_at_ms: i64,
        summary: MaintenanceWorkSummary,
    },
    /// 有活且维护者具备有效专门授权：成功领取 lease 并分配最公平的待办桶。
    Claimed {
        lease: MaintenanceLease,
        assignment: ClaimedWorkAssignment,
        summary: MaintenanceWorkSummary,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedBatchItem {
    pub item_id: i64,
    pub item_version: String,
    pub char_count: usize,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaintenanceBatchPlan {
    pub member: String,
    pub workspace: String,
    pub task_kind: MaintenanceTaskKind,
    pub items: Vec<PlannedBatchItem>,
    pub total_chars: usize,
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitMaintenanceBatchRequest {
    pub batch_id: String,
    pub lease_id: String,
    pub fencing_token: i64,
    pub credentials: MaintainerCredentials,
    pub member: String,
    pub workspace: String,
    pub task_kind: MaintenanceTaskKind,
    pub decision_kind: MaintenanceDecisionKind,
    pub reason: String,
    pub evidence_refs: Vec<String>,
    pub items: Vec<PlannedBatchItem>,
    pub now_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaintenanceBatchRecord {
    pub batch_id: String,
    pub lease_id: String,
    pub fencing_token: i64,
    pub grant_id: String,
    pub actor_member: String,
    pub actor_session_id: String,
    pub bucket_member: String,
    pub bucket_workspace: String,
    pub task_kind: MaintenanceTaskKind,
    pub decision_kind: String,
    pub reason: String,
    pub evidence_refs: String,
    pub item_count: usize,
    pub char_count: usize,
    pub newly_applied_items: usize,
    pub skipped_idempotent_items: usize,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryReviewState {
    pub memory_internal_id: i64,
    pub member: String,
    pub workspace: String,
    pub consolidation_eligible: bool,
    pub consolidation_queued_at_ms: Option<i64>,
    pub consolidated_at_ms: Option<i64>,
    pub last_reviewed_at_ms: Option<i64>,
    pub review_count: i64,
    pub needs_review: bool,
    pub needs_review_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleReferenceHit {
    pub memory_internal_id: i64,
    pub transcript_internal_id: i64,
    pub source_uid: String,
    pub reason: String,
}

fn non_empty<'a>(field: &str, value: &'a str) -> Result<&'a str> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(MemoryError::InvalidArgument(format!(
            "{field} must not be empty"
        )));
    }
    Ok(trimmed)
}

fn bucket_key(member: &str, workspace: &str) -> String {
    format!("{member} {workspace}")
}

pub fn make_item_idempotency_key(
    task_kind: MaintenanceTaskKind,
    member: &str,
    workspace: &str,
    item_id: i64,
    item_version: &str,
) -> String {
    format!(
        "{}:{}:{}:{}:{}",
        task_kind.as_str(),
        member,
        workspace,
        item_id,
        item_version
    )
}

pub fn init_lane2_maint(store: &mut MemoryStore) -> Result<()> {
    store.init_phase4()?;
    store.core().execute_batch(LANE2_MAINT_SCHEMA)?;
    Ok(())
}


#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualCandidate {
    pub display_id: String,
    pub item: PlannedBatchItem,
    pub version_no: i64,
    pub version_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualTaskReceipt {
    pub request_id: String,
    pub member: String,
    pub workspace: String,
    pub kind: MaintenanceTaskKind,
    pub item_count: usize,
    pub pending_count: usize,
    pub completed_count: usize,
    pub stale_count: usize,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualTaskRequest {
    pub request_id: String,
    pub credentials: MaintainerCredentials,
    pub member: String,
    pub workspace: String,
    pub kind: MaintenanceTaskKind,
    pub payload: String,
    pub items: Vec<ManualCandidate>,
    pub now_ms: i64,
}

fn table_exists(store: &MemoryStore, name: &str) -> Result<bool> {
    Ok(store.core().query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name], |r|r.get(0)
    )?)
}


pub fn is_migrated_maintenance_memory(store:&MemoryStore,id:i64)->Result<bool>{
    if !table_exists(store,"lane4_migration_dispositions")?{return Ok(false);}
    Ok(store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_migration_dispositions WHERE new_internal_id=?1 AND active=1)",[id],|r|r.get(0))?)
}
fn migration_scope_proven(store:&MemoryStore,id:i64)->Result<bool>{
    if !table_exists(store,"lane4_read_projection")?{return Ok(false);}
    Ok(store.core().query_row(
        "SELECT EXISTS(SELECT 1 FROM lane4_read_projection WHERE target_internal_id=?1 AND projection_kind='scope' AND state='materialized')
          AND NOT EXISTS(SELECT 1 FROM lane4_read_projection WHERE target_internal_id=?1 AND projection_kind='scope' AND state='gap')",
        [id],|r|r.get(0))?)
}
/// Legacy object default heat=0 does not constitute evidence. Only the
/// operator's verified migration manifest may admit migrated maintenance rows.
pub fn maintenance_candidate_admitted(store:&MemoryStore,id:i64,member:&str,workspace:&str)->Result<bool>{
    if console_memory_v2::st_semantic_guard::pending_st_semantic_review(store,id,None)?{return Ok(false)}
    let migrated=is_migrated_maintenance_memory(store,id)?;
    let Some(o)=store.get_object(id)? else{return Ok(!migrated);}; // preserve queue-only synthetic arithmetic; not service-admissible
    if o.deleted || o.forgotten || archived(store,id)? || store.is_forgotten(id)? {return Ok(false);}
    if !migrated{return Ok(true);}
    if !migration_scope_proven(store,id)?{return Ok(false);}
    let Some(layer)=console_memory_v2::MemoryLayer::from_prefix(o.prefix) else{return Ok(false);};
    Ok(store.core().query_row(
        "SELECT EXISTS(SELECT 1 FROM lane2_maint_registration_evidence e JOIN lane2_memory_review_state m ON m.memory_internal_id=e.memory_internal_id
         JOIN memory_layer_scope s ON s.object_internal_id=e.memory_internal_id
         WHERE e.memory_internal_id=?1 AND e.member=?2 AND e.workspace=?3 AND e.layer=?4 AND e.origin='verified_migration'
           AND length(trim(e.evidence_ref))>0 AND e.consolidation_eligible=m.consolidation_eligible
           AND s.member=e.member AND s.workspace=e.workspace AND s.layer=e.layer)",
        params![id,member,workspace,layer.as_str()],|r|r.get(0))?)
}


/// Separate explicit organization backlog, never an automatic digest/extract
/// admission. Scope is the exact already-authorized ordinary maintenance bucket.
pub fn pending_semantic_st_ids(store:&MemoryStore,member:&str,workspace:&str,offset:usize,limit:usize)->Result<(Vec<i64>,bool)>{
    if !console_memory_v2::st_semantic_guard::table_exists(store)? || !table_exists(store,"lane4_migration_dispositions")?{
        return Ok((Vec::new(),false))
    }
    if member.is_empty() || workspace.is_empty() || !(1..=100).contains(&limit){
        return Err(MemoryError::InvalidArgument("explicit semantic review scope/limit".into()))
    }
    let mut st=store.core().prepare("SELECT p.target_internal_id FROM lane4_item_lifecycle_projection p
      JOIN content_objects o ON o.internal_id=p.target_internal_id
      JOIN memory_layer_scope s ON s.object_internal_id=o.internal_id
      WHERE s.member=?1 AND s.workspace=?2 AND s.layer='short_term'
       AND o.prefix='ST' AND o.deleted=0 AND o.forgotten=0 AND o.body IS NOT NULL
       AND p.new_layer='short_term' AND length(trim(p.source_evidence_ref))>0
       AND EXISTS(SELECT 1 FROM lane4_migration_dispositions d WHERE d.new_internal_id=o.internal_id
          AND d.source_db=p.source_db AND d.old_id=p.old_id AND d.source_table='entries' AND d.active=1)
       ORDER BY p.target_internal_id")?;
    let rows=st.query_map(params![member,workspace],|r|r.get::<_,i64>(0))?;
    let mut skip=offset;let mut ids=Vec::new();
    for row in rows{
        let id=row?;
        if !migration_scope_proven(store,id)? || archived(store,id)? || store.is_forgotten(id)?
          || !console_memory_v2::st_semantic_guard::pending_st_semantic_review(store,id,None)?{continue}
        if skip>0{skip-=1;continue}
        if ids.len()==limit{return Ok((ids,true))}
        ids.push(id);
    }
    Ok((ids,false))
}

fn thermal_st_witness_on_conn(conn:&rusqlite::Connection,id:i64)->Result<bool>{
    let has_heat:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='lane1_heat')",[],|r|r.get(0))?;
    if !has_heat{return Ok(false);}
    let row:Option<(String,f64,f64,i64)>=conn.query_row(
        "SELECT o.prefix,o.heat,h.last_heat,h.updated_at_ms FROM content_objects o
         JOIN lane1_heat h ON h.object_internal_id=o.internal_id WHERE o.internal_id=?1 AND o.deleted=0 AND o.forgotten=0",
        [id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))
    ).optional()?;
    Ok(row.is_some_and(|(prefix,heat,last,time)|prefix=="ST" && time>0 && heat.is_finite() && last.is_finite()
         && (0.0..0.30).contains(&heat) && (heat-last).abs()<1e-12))
}

fn eligible_consolidation(store:&MemoryStore,id:i64)->Result<bool>{
    let existing:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM content_objects WHERE internal_id=?1)",[id],|r|r.get(0))?;
    // Keep legacy arithmetic-only synthetic queue IDs; service admission
    // requires an actual object and never exposes these IDs.
    if !existing{return Ok(true);}
    thermal_st_witness_on_conn(store.core(),id)
}

fn archived(store: &MemoryStore, id: i64) -> Result<bool> {
    if !table_exists(store, "lane1_object_archive_state")? { return Ok(false); }
    Ok(store.core().query_row(
        "SELECT EXISTS(SELECT 1 FROM lane1_object_archive_state WHERE object_internal_id=?1 AND archived<>0)",
        [id], |r|r.get(0)
    )?)
}

fn pinned_memory_version(store: &MemoryStore, id: i64, base: &str) -> Result<String> {
    let identity: Option<(i64,Option<String>)> = store.core().query_row(
        "SELECT o.content_revision,v.display_id FROM content_objects o LEFT JOIN versions v ON v.internal_id=o.current_version_internal_id WHERE o.internal_id=?1",
        [id], |r|Ok((r.get(0)?,r.get(1)?))
    ).optional()?;
    Ok(match identity {
        Some((revision,version)) => {
            use sha1::{Digest,Sha1};
            // Pin not just the current object version but its exact source refs.
            // Stale source edits/branches occurring after a plan cannot silently
            // be called reviewed under that plan's previous marker.
            let mut state=Sha1::new();
            let mut count=0usize;
            let mut refs=store.core().prepare(
                "SELECT transcript_internal_id,source_uid,bound_source_version,bound_source_status,
                 COALESCE(bound_branch_id,''),stale,COALESCE(stale_reason,'')
                 FROM lane2_memory_transcript_refs WHERE memory_internal_id=?1
                 ORDER BY transcript_internal_id"
            )?;
            let mut rows=refs.query([id])?;
            while let Some(row)=rows.next()?{
                count+=1;
                let tx:i64=row.get(0)?;
                let mut values=vec![tx.to_string(),row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,
                    row.get::<_,i64>(5)?.to_string(),row.get(6)?];
                let source:Option<(String,String,String,i64)>=store.transcript().query_row(
                    "SELECT f.source_uid,f.source_version,f.source_status,t.forgotten
                     FROM formal_capture_sources f JOIN transcript_entries t ON t.internal_id=f.transcript_internal_id WHERE f.transcript_internal_id=?1",
                    [tx],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))
                ).optional()?;
                match source{
                    Some((uid,ver,status,forgotten))=>{values.push("present".into());values.push(uid);values.push(ver);values.push(status);values.push(forgotten.to_string());}
                    None=>values.push("missing".into())
                }
                for v in values{
                    state.update(v.len().to_string().as_bytes());
                    state.update(b":");state.update(v.as_bytes());
                }
            }
            format!("{base}:r{revision}:{}:refs-{count}-{:x}",version.as_deref().unwrap_or("no-version"),state.finalize())
        },
        // Legacy synthetic queue-only fixtures can still test threshold arithmetic.
        // Service admission never accepts a non-existing object.
        None => base.to_owned(),
    })
}

fn maintenance_marker(store: &MemoryStore, kind: MaintenanceTaskKind, member: &str, workspace: &str, id: i64) -> Result<Option<String>> {
    let row: Option<(bool,Option<i64>,Option<i64>,i64,i64)> = store.core().query_row(
        "SELECT consolidation_eligible, consolidation_queued_at_ms, consolidated_at_ms, review_count, created_at_ms
         FROM lane2_memory_review_state WHERE memory_internal_id=?1 AND member=?2 AND workspace=?3",
        params![id,member,workspace],
        |r| Ok((r.get::<_,i64>(0)?!=0,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))
    ).optional()?;
    let Some((eligible,queued,consolidated,review_count,created)) = row else {return Ok(None);};
    let base = match kind {
        MaintenanceTaskKind::Consolidate if eligible && consolidated.is_none() => format!("cons-q-{}",queued.unwrap_or(created)),
        MaintenanceTaskKind::Review => format!("rev-round-{}",review_count+1),
        _ => return Ok(None)
    };
    Ok(Some(pinned_memory_version(store,id,&base)?))
}

/// Return only live, currently registered and scoped digest/dream candidates.
/// Their marker pins both the maintenance round and the actual content version.
pub fn manual_candidate(store: &MemoryStore, kind: MaintenanceTaskKind, member: &str, workspace: &str, id: i64) -> Result<Option<ManualCandidate>> {
    if !matches!(kind, MaintenanceTaskKind::Consolidate|MaintenanceTaskKind::Review) { return Ok(None); }
    let Some(marker)=maintenance_marker(store,kind,member,workspace,id)? else{return Ok(None);};
    if !maintenance_candidate_admitted(store,id,member,workspace)? || (kind==MaintenanceTaskKind::Consolidate && !thermal_st_witness_on_conn(store.core(),id)?){return Ok(None);}
    let Some(o)=store.get_object(id)? else{return Ok(None);};
    if o.deleted || o.forgotten || o.body.is_none() || store.is_forgotten(id)? || archived(store,id)? {
        return Ok(None);
    }
    // Authoritative read scope must agree with review state. No synthetic
    // default owner, guessed path or wildcard workspace.
    let scope: Option<(String,String)> = store.core().query_row(
        "SELECT member,workspace FROM memory_layer_scope WHERE object_internal_id=?1",
        [id], |r|Ok((r.get(0)?,r.get(1)?))
    ).optional()?;
    if scope.as_ref().map(|(m,w)|(m.as_str(),w.as_str()))!=Some((member,workspace)) {return Ok(None);}
    use console_memory_v2::Prefix;
    let valid = match kind {
        MaintenanceTaskKind::Consolidate => o.prefix==Prefix::St,
        MaintenanceTaskKind::Review => matches!(o.prefix,Prefix::Lt|Prefix::Ep),
        _ => false
    };
    if !valid {return Ok(None);}
    let Some(version_internal)=o.current_version_internal_id else{return Ok(None);};
    let Some(version)=store.get_version(version_internal)? else{return Ok(None);};
    if version.object_internal_id!=id || version.body.is_none(){return Ok(None);}
    Ok(Some(ManualCandidate{
        display_id:o.display_id,
        version_no:version.version_no,
        version_id:version.display_id,
        item:PlannedBatchItem{
            item_id:id,
            item_version:marker.clone(),
            char_count:0,
            idempotency_key:make_item_idempotency_key(kind,member,workspace,id,&marker)
        }
    }))
}

/// Candidate selection is server-owned. It does not create work or touch heat.
pub fn manual_candidates(store:&MemoryStore, kind:MaintenanceTaskKind, member:&str, workspace:&str, policy:&MaintenancePolicy)->Result<(Vec<ManualCandidate>,bool)> {
    let limit=match kind {
        MaintenanceTaskKind::Consolidate=>policy.consolidate_batch_max_entries,
        MaintenanceTaskKind::Review=>policy.review_batch_max_entries,
        _=>return Err(MemoryError::InvalidArgument("unsupported manual task kind".into()))
    };
    let order=match kind {
        MaintenanceTaskKind::Consolidate=>"COALESCE(consolidation_queued_at_ms,created_at_ms) ASC,memory_internal_id ASC",
        _=>"needs_review DESC,(last_reviewed_at_ms IS NOT NULL) ASC,COALESCE(last_reviewed_at_ms,created_at_ms) ASC,memory_internal_id ASC"
    };
    let extra=if kind==MaintenanceTaskKind::Consolidate {" AND consolidation_eligible=1 AND consolidated_at_ms IS NULL"} else {""};
    let mut st=store.core().prepare(&format!("SELECT memory_internal_id FROM lane2_memory_review_state WHERE member=?1 AND workspace=?2{extra} ORDER BY {order}"))?;
    let mut rows=st.query(params![member,workspace])?;
    let mut out=Vec::new();
    while let Some(row)=rows.next()?{
        let id=row.get(0)?;
        if let Some(candidate)=manual_candidate(store,kind,member,workspace,id)? {
            if out.len()==limit {return Ok((out,true));}
            out.push(candidate);
        }
    }
    Ok((out,false))
}

fn manual_receipt(store:&MemoryStore, request_id:&str, member:&str, workspace:&str, kind:MaintenanceTaskKind, created:i64)->Result<ManualTaskReceipt> {
    let mut st=store.core().prepare("SELECT item_id,display_id,item_version,consumed_batch_id FROM lane2_maint_manual_items WHERE request_id=?1 ORDER BY ordinal")?;
    let mut rows=st.query([request_id])?;
    let mut r=ManualTaskReceipt{request_id:request_id.to_owned(),member:member.to_owned(),workspace:workspace.to_owned(),kind,item_count:0,pending_count:0,completed_count:0,stale_count:0,created_at_ms:created};
    while let Some(row)=rows.next()? {
        let id:i64=row.get(0)?;
        let display:String=row.get(1)?;
        let pinned:String=row.get(2)?;
        let consumed:Option<String>=row.get(3)?;
        r.item_count+=1;
        if consumed.is_some(){r.completed_count+=1;}
        else if manual_candidate(store,kind,member,workspace,id)?.map(|c|c.display_id==display && c.item.item_version==pinned).unwrap_or(false){r.pending_count+=1;}
        else {r.stale_count+=1;}
    }
    Ok(r)
}

/// Replay authenticates the exact original actor, grant, bucket and payload.
/// A receipt remains available after content changes without reusing stale pins.
pub fn manual_task_replay(store:&MemoryStore, req:&ManualTaskRequest)->Result<Option<ManualTaskReceipt>>{
    authorize_maintainer(store,&req.credentials,req.kind.as_str(),Some(&req.member),Some(&req.workspace),req.now_ms)?;
    manual_task_replay_pins(store,req)
}
// Called only after the dedicated native desktop credential is verified by the
// service; reserve audit labels, never mint a normal maintainer grant.
pub fn desktop_owner_manual_replay(store:&MemoryStore,req:&ManualTaskRequest)->Result<Option<ManualTaskReceipt>>{
    check_desktop_manual_request(req)?;
    manual_task_replay_pins(store,req)
}
fn check_desktop_manual_request(req:&ManualTaskRequest)->Result<()>{
    if req.credentials.grant_id!="desktop-explicit-owner"||req.credentials.member!="desktop-owner"||
       req.credentials.session_id!="local-desktop"||!req.request_id.starts_with("desktop:"){
        return Err(MemoryError::Forbidden("invalid desktop owner audit identity".into()))
    }
    Ok(())
}
fn manual_task_replay_pins(store:&MemoryStore, req:&ManualTaskRequest)->Result<Option<ManualTaskReceipt>>{
    let old:Option<(String,String,String,String,String,String,String,i64)>=store.core().query_row(
        "SELECT grant_id,actor_member,actor_session_id,member,workspace,task_kind,payload,created_at_ms FROM lane2_maint_manual_requests WHERE request_id=?1",
        [&req.request_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?))
    ).optional()?;
    let Some((grant,actor,session,member,workspace,kind,payload,created))=old else{return Ok(None);};
    if grant!=req.credentials.grant_id || actor!=req.credentials.member || session!=req.credentials.session_id
        || member!=req.member || workspace!=req.workspace || kind!=req.kind.as_str() || payload!=req.payload {
        return Err(MemoryError::Conflict("manual task idempotency conflict".into()));
    }
    if !req.items.is_empty(){
        let mut st=store.core().prepare("SELECT item_id,display_id,item_version FROM lane2_maint_manual_items WHERE request_id=?1 ORDER BY ordinal")?;
        let old=st.query_map([&req.request_id],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)))?
            .collect::<std::result::Result<Vec<_>,_>>()?;
        if old.len()!=req.items.len() || old.iter().zip(req.items.iter()).any(|((id,display,pin),c)|*id!=c.item.item_id || display!=&c.display_id || pin!=&c.item.item_version){
            return Err(MemoryError::Conflict("manual task replay candidate identity differs".into()));
        }
    }
    Ok(Some(manual_receipt(store,&req.request_id,&member,&workspace,req.kind,created)?))
}

/// Explicit authorized maintenance request: durable exact pins + receipt.
/// Does not mutate the memory, claim a lease, or advance scheduler cursors.
pub fn enqueue_manual_task(store:&mut MemoryStore,req:&ManualTaskRequest,policy:&MaintenancePolicy)->Result<ManualTaskReceipt>{
    enqueue_manual_task_inner(store,req,policy,false)
}
/// Dedicated authenticated desktop owner may queue exact pins but cannot lease,
/// change grants, or execute automatic maintenance.
pub fn desktop_owner_enqueue_manual(store:&mut MemoryStore,req:&ManualTaskRequest,policy:&MaintenancePolicy)->Result<ManualTaskReceipt>{
    check_desktop_manual_request(req)?;
    enqueue_manual_task_inner(store,req,policy,true)
}
fn enqueue_manual_task_inner(store:&mut MemoryStore,req:&ManualTaskRequest,policy:&MaintenancePolicy,desktop:bool)->Result<ManualTaskReceipt>{
    init_lane2_maint(store)?;
    let max=match req.kind{
        MaintenanceTaskKind::Consolidate=>policy.consolidate_batch_max_entries,
        MaintenanceTaskKind::Review=>policy.review_batch_max_entries,
        _=>return Err(MemoryError::InvalidArgument("unsupported manual task".into()))
    };
    if req.items.is_empty() || req.items.len()>max || req.request_id.trim().is_empty() || req.request_id.len()>256 || req.payload.is_empty(){
        return Err(MemoryError::InvalidArgument("manual task requires 1..batch_cap exact candidates and request ID".into()));
    }
    store.core().execute_batch("BEGIN IMMEDIATE")?;
    let result=(||->Result<ManualTaskReceipt>{
        if let Some(r)=if desktop{desktop_owner_manual_replay(store,req)?}else{manual_task_replay(store,req)?}{return Ok(r);}
        let mut seen=HashSet::new();
        for c in &req.items{
            if !seen.insert(c.item.item_id) || manual_candidate(store,req.kind,&req.member,&req.workspace,c.item.item_id)?.as_ref()!=Some(c) {
                return Err(MemoryError::Conflict("manual candidate version or scope changed".into()));
            }
            let exists:bool=store.core().query_row(
                "SELECT EXISTS(SELECT 1 FROM lane2_maint_manual_items i JOIN lane2_maint_manual_requests r ON r.request_id=i.request_id
                 WHERE i.item_id=?1 AND i.item_version=?2 AND i.consumed_batch_id IS NULL AND r.member=?3 AND r.workspace=?4 AND r.task_kind=?5)",
                params![c.item.item_id,c.item.item_version,req.member,req.workspace,req.kind.as_str()],|r|r.get(0)
            )?;
            if exists{return Err(MemoryError::Conflict("candidate already queued by another request".into()));}
        }
        store.core().execute("INSERT INTO lane2_maint_manual_requests(request_id,grant_id,actor_member,actor_session_id,member,workspace,task_kind,payload,created_at_ms)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",params![req.request_id,req.credentials.grant_id,req.credentials.member,req.credentials.session_id,req.member,req.workspace,req.kind.as_str(),req.payload,req.now_ms])?;
        for (ordinal,c) in req.items.iter().enumerate(){
            store.core().execute("INSERT INTO lane2_maint_manual_items(request_id,ordinal,item_id,display_id,item_version) VALUES(?1,?2,?3,?4,?5)",
              params![req.request_id,ordinal as i64,c.item.item_id,c.display_id,c.item.item_version])?;
        }
        manual_receipt(store,&req.request_id,&req.member,&req.workspace,req.kind,req.now_ms)
    })();
    match result{
        Ok(r)=>{if let Err(e)=store.core().execute_batch("COMMIT"){let _=store.core().execute_batch("ROLLBACK");return Err(e.into());} Ok(r)},
        Err(e)=>{let _=store.core().execute_batch("ROLLBACK");Err(e)}
    }
}

/// Select oldest explicitly requested pins in this exact bucket. Stale pins
/// remain auditable, are not retried as new versions and cannot block auto work.
fn manual_plan(store:&MemoryStore, kind:MaintenanceTaskKind, member:&str, workspace:&str, limit:usize)->Result<Option<MaintenanceBatchPlan>> {
    let mut st=store.core().prepare(
        "SELECT i.item_id,i.display_id,i.item_version FROM lane2_maint_manual_items i
         JOIN lane2_maint_manual_requests r ON r.request_id=i.request_id
         WHERE r.member=?1 AND r.workspace=?2 AND r.task_kind=?3 AND i.consumed_batch_id IS NULL
         ORDER BY r.created_at_ms,r.request_id,i.ordinal"
    )?;
    let mut rows=st.query(params![member,workspace,kind.as_str()])?;
    let unavailable=load_unavailable_keys(store,kind)?;
    let mut items=Vec::new();
    let mut has_more=false;
    while let Some(row)=rows.next()?{
        let id:i64=row.get(0)?;
        let display:String=row.get(1)?;
        let pin:String=row.get(2)?;
        if let Some(c)=manual_candidate(store,kind,member,workspace,id)?{
            if c.display_id==display && c.item.item_version==pin && !unavailable.contains(&c.item.idempotency_key) {
                if items.len()>=limit {has_more=true;break;}
                items.push(c.item);
            }
        }
    }
    if items.is_empty(){return Ok(None);}
    Ok(Some(MaintenanceBatchPlan{member:member.to_owned(),workspace:workspace.to_owned(),task_kind:kind,total_chars:0,items,has_more}))
}

/// Length framed evidence/identity payload, not a lossy comma join.
/// Exact persisted form makes duplicate batchId with different item identity
/// conflict even when count, reason, and bucket coincide.
fn canonical_batch_payload(req:&CommitMaintenanceBatchRequest)->String{
    fn frame(out:&mut String,s:&str){out.push_str(&format!("{}:",s.len()));out.push_str(s);}
    let mut out=String::new();
    for value in [&req.lease_id,&req.credentials.grant_id,&req.credentials.member,&req.credentials.session_id,&req.member,&req.workspace,&req.reason]{
        frame(&mut out,value);
    }
    frame(&mut out,&req.fencing_token.to_string());
    frame(&mut out,req.task_kind.as_str());
    frame(&mut out,req.decision_kind.as_str());
    frame(&mut out,&req.evidence_refs.len().to_string());
    for ev in &req.evidence_refs{frame(&mut out,ev);}
    frame(&mut out,&req.items.len().to_string());
    for item in &req.items{
        frame(&mut out,&item.item_id.to_string());
        frame(&mut out,&item.item_version);
        frame(&mut out,&item.idempotency_key);
        frame(&mut out,&item.char_count.to_string());
    }
    out
}

pub fn exact_batch_items(store:&MemoryStore,batch_id:&str)->Result<Vec<(String,PlannedBatchItem)>>{
    let mut st=store.core().prepare("SELECT display_id,item_id,item_version,idempotency_key,char_count FROM lane2_maint_batch_item_receipts WHERE batch_id=?1 ORDER BY ordinal")?;
    let rows=st.query_map([batch_id],|r|Ok((r.get(0)?,PlannedBatchItem{item_id:r.get(1)?,item_version:r.get(2)?,idempotency_key:r.get(3)?,char_count:r.get::<_,i64>(4)? as usize})))?;
    Ok(rows.collect::<std::result::Result<Vec<_>,_>>()?)
}

fn receipt_display_id(store:&MemoryStore,kind:MaintenanceTaskKind,id:i64)->Result<String>{
    Ok(match kind{
        MaintenanceTaskKind::Extract=>store.transcript().query_row("SELECT display_id FROM formal_capture_sources WHERE transcript_internal_id=?1",[id],|r|r.get(0))?,
        MaintenanceTaskKind::DraftFallback=>format!("draft-{id}"),
        _=>store.core().query_row("SELECT display_id FROM content_objects WHERE internal_id=?1",[id],|r|r.get(0))?
    })
}

pub fn derived_manual_request_id(payload:&str)->String{
    use sha1::{Digest,Sha1};
    format!("manual-{:x}",Sha1::digest(payload.as_bytes()))
}

/// 授予指定维护者专门授权（可与日用成员同身份，但绑定独立维护会话）。
pub fn grant_maintainer(
    store: &mut MemoryStore,
    input: &MaintainerGrantInput,
) -> Result<MaintainerGrant> {
    init_lane2_maint(store)?;
    let grant_id = non_empty("grant_id", &input.grant_id)?;
    let member = non_empty("member", &input.member)?;
    let allowed_session_id = non_empty("allowed_session_id", &input.allowed_session_id)?;
    let granted_by = non_empty("granted_by", &input.granted_by)?;
    if input.allowed_actions.is_empty() {
        return Err(MemoryError::InvalidArgument(
            "allowed_actions must not be empty".into(),
        ));
    }
    let actions_csv = input
        .allowed_actions
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(",");
    if actions_csv.is_empty() {
        return Err(MemoryError::InvalidArgument(
            "allowed_actions must contain at least one action".into(),
        ));
    }

    store.core().execute(
        "INSERT INTO lane2_maintainer_grants(
            grant_id, member, allowed_session_id, scope_member, scope_workspace,
            allowed_actions, granted_by, granted_at_ms, expires_at_ms, revoked_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL)",
        params![
            grant_id,
            member,
            allowed_session_id,
            input.scope_member.as_deref(),
            input.scope_workspace.as_deref(),
            actions_csv,
            granted_by,
            input.granted_at_ms,
            input.expires_at_ms,
        ],
    )?;

    Ok(MaintainerGrant {
        grant_id: grant_id.to_string(),
        member: member.to_string(),
        allowed_session_id: allowed_session_id.to_string(),
        scope_member: input.scope_member.clone(),
        scope_workspace: input.scope_workspace.clone(),
        allowed_actions: actions_csv.split(',').map(str::to_string).collect(),
        granted_by: granted_by.to_string(),
        granted_at_ms: input.granted_at_ms,
        expires_at_ms: input.expires_at_ms,
        revoked_at_ms: None,
    })
}

pub fn revoke_maintainer_grant(
    store: &mut MemoryStore,
    grant_id: &str,
    now_ms: i64,
) -> Result<()> {
    init_lane2_maint(store)?;
    let grant_id = non_empty("grant_id", grant_id)?;
    let changed = store.core().execute(
        "UPDATE lane2_maintainer_grants SET revoked_at_ms = ?1 WHERE grant_id = ?2 AND revoked_at_ms IS NULL",
        params![now_ms, grant_id],
    )?;
    if changed == 0 {
        return Err(MemoryError::NotFound(format!(
            "active maintainer grant not found: {grant_id}"
        )));
    }
    Ok(())
}

/// 校验维护者专门授权：同身份不同会话必须匹配授权绑定的维护会话 ID。
pub fn authorize_maintainer(
    store: &MemoryStore,
    creds: &MaintainerCredentials,
    action: &str,
    target_member: Option<&str>,
    target_workspace: Option<&str>,
    now_ms: i64,
) -> Result<MaintainerGrant> {
    let grant_id = non_empty("grant_id", &creds.grant_id)?;
    let member = non_empty("member", &creds.member)?;
    let session_id = non_empty("session_id", &creds.session_id)?;
    let action = non_empty("action", action)?;

    let row = store
        .core()
        .query_row(
            "SELECT grant_id, member, allowed_session_id, scope_member, scope_workspace,
                    allowed_actions, granted_by, granted_at_ms, expires_at_ms, revoked_at_ms
             FROM lane2_maintainer_grants WHERE grant_id = ?1",
            [grant_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get::<_, Option<i64>>(8)?,
                    r.get::<_, Option<i64>>(9)?,
                ))
            },
        )
        .optional()?;

    let g = row.ok_or_else(|| {
        MemoryError::Forbidden(format!("maintainer grant not found: {grant_id}"))
    })?;
    if g.9.is_some() {
        return Err(MemoryError::Forbidden("maintainer grant is revoked".into()));
    }
    if let Some(exp) = g.8 {
        if now_ms >= exp {
            return Err(MemoryError::Forbidden("maintainer grant is expired".into()));
        }
    }
    if g.1 != member {
        return Err(MemoryError::Forbidden(
            "maintainer grant member mismatch".into(),
        ));
    }
    if g.2 != session_id {
        return Err(MemoryError::Forbidden(
            "dedicated maintainer session mismatch (daily session cannot bypass dedicated authorization)".into(),
        ));
    }
    let actions: Vec<String> = g.5.split(',').map(|s| s.trim().to_string()).collect();
    if !actions.iter().any(|a| a == "*" || a == action) {
        return Err(MemoryError::Forbidden(format!(
            "maintainer grant does not permit action: {action}"
        )));
    }
    if let (Some(sm), Some(tm)) = (g.3.as_deref(), target_member) {
        if sm != tm {
            return Err(MemoryError::Forbidden(
                "maintainer grant out of member scope".into(),
            ));
        }
    }
    if let (Some(sw), Some(tw)) = (g.4.as_deref(), target_workspace) {
        if sw != tw {
            return Err(MemoryError::Forbidden(
                "maintainer grant out of workspace scope".into(),
            ));
        }
    }

    Ok(MaintainerGrant {
        grant_id: g.0,
        member: g.1,
        allowed_session_id: g.2,
        scope_member: g.3,
        scope_workspace: g.4,
        allowed_actions: actions,
        granted_by: g.6,
        granted_at_ms: g.7,
        expires_at_ms: g.8,
        revoked_at_ms: g.9,
    })
}

/// 申请维护 lease（原子防并发争抢 + 单调递增 fencing_token）。
pub fn acquire_lease(
    store: &mut MemoryStore,
    lease_key: &str,
    creds: &MaintainerCredentials,
    now_ms: i64,
    ttl_ms: i64,
) -> Result<MaintenanceLease> {
    init_lane2_maint(store)?;
    let lease_key = non_empty("lease_key", lease_key)?;
    if ttl_ms <= 0 {
        return Err(MemoryError::InvalidArgument("ttl_ms must be > 0".into()));
    }
    authorize_maintainer(store, creds, "lease", None, None, now_ms)
        .or_else(|_| authorize_maintainer(store, creds, "extract", None, None, now_ms))
        .or_else(|_| authorize_maintainer(store, creds, "review", None, None, now_ms))
        .or_else(|_| authorize_maintainer(store, creds, "consolidate", None, None, now_ms))
        .or_else(|_| authorize_maintainer(store, creds, "draft_fallback", None, None, now_ms))?;

    store.core().execute_batch("BEGIN IMMEDIATE")?;
    let tx_res = (|| -> Result<MaintenanceLease> {
        let existing: Option<(String, String, String, i64, i64, Option<i64>)> = store
            .core()
            .query_row(
                "SELECT lease_id, holder_member, holder_session_id, fencing_token, expires_at_ms, released_at_ms
                 FROM lane2_maint_leases WHERE lease_key = ?1",
                [lease_key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?;

        let next_fencing = match existing {
            Some((old_id, old_member, old_sess, old_fence, old_exp, old_rel)) => {
                if old_rel.is_none() && now_ms < old_exp {
                    return Err(MemoryError::Conflict(format!(
                        "maintenance lease '{lease_key}' already held by {old_member}/{old_sess} (lease_id={old_id}) until {old_exp}"
                    )));
                }
                old_fence + 1
            }
            None => 1,
        };

        let lease_id = format!("lease-{lease_key}-{next_fencing}-{now_ms}");
        let expires_at_ms = now_ms + ttl_ms;
        store.core().execute(
            "INSERT INTO lane2_maint_leases(
                lease_key, lease_id, grant_id, holder_member, holder_session_id,
                fencing_token, acquired_at_ms, heartbeat_at_ms, expires_at_ms, released_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8, NULL)
             ON CONFLICT(lease_key) DO UPDATE SET
               lease_id = excluded.lease_id,
               grant_id = excluded.grant_id,
               holder_member = excluded.holder_member,
               holder_session_id = excluded.holder_session_id,
               fencing_token = excluded.fencing_token,
               acquired_at_ms = excluded.acquired_at_ms,
               heartbeat_at_ms = excluded.heartbeat_at_ms,
               expires_at_ms = excluded.expires_at_ms,
               released_at_ms = NULL",
            params![
                lease_key,
                lease_id,
                creds.grant_id,
                creds.member,
                creds.session_id,
                next_fencing,
                now_ms,
                expires_at_ms
            ],
        )?;

        Ok(MaintenanceLease {
            lease_key: lease_key.to_string(),
            lease_id,
            grant_id: creds.grant_id.clone(),
            holder_member: creds.member.clone(),
            holder_session_id: creds.session_id.clone(),
            fencing_token: next_fencing,
            acquired_at_ms: now_ms,
            heartbeat_at_ms: now_ms,
            expires_at_ms,
            released_at_ms: None,
        })
    })();

    match tx_res {
        Ok(lease) => {
            if let Err(e) = store.core().execute_batch("COMMIT") {
                let _ = store.core().execute_batch("ROLLBACK");
                return Err(e.into());
            }
            Ok(lease)
        }
        Err(e) => {
            let _ = store.core().execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

pub fn renew_lease(
    store: &mut MemoryStore,
    lease_id: &str,
    fencing_token: i64,
    now_ms: i64,
    ttl_ms: i64,
) -> Result<MaintenanceLease> {
    init_lane2_maint(store)?;
    let lease_id = non_empty("lease_id", lease_id)?;
    if ttl_ms <= 0 {
        return Err(MemoryError::InvalidArgument("ttl_ms must be > 0".into()));
    }
    let current = verify_active_lease(store, lease_id, fencing_token, now_ms)?;
    let new_exp = now_ms + ttl_ms;
    store.core().execute(
        "UPDATE lane2_maint_leases SET heartbeat_at_ms = ?1, expires_at_ms = ?2
         WHERE lease_id = ?3 AND fencing_token = ?4 AND released_at_ms IS NULL",
        params![now_ms, new_exp, lease_id, fencing_token],
    )?;
    Ok(MaintenanceLease {
        heartbeat_at_ms: now_ms,
        expires_at_ms: new_exp,
        ..current
    })
}

pub fn release_lease(
    store: &mut MemoryStore,
    lease_id: &str,
    fencing_token: i64,
    now_ms: i64,
) -> Result<()> {
    init_lane2_maint(store)?;
    let lease_id = non_empty("lease_id", lease_id)?;
    let changed = store.core().execute(
        "UPDATE lane2_maint_leases SET released_at_ms = ?1
         WHERE lease_id = ?2 AND fencing_token = ?3 AND released_at_ms IS NULL",
        params![now_ms, lease_id, fencing_token],
    )?;
    if changed == 0 {
        return Err(MemoryError::Conflict(
            "lease is not active or fencing_token mismatch".into(),
        ));
    }
    Ok(())
}

pub fn verify_active_lease(
    store: &MemoryStore,
    lease_id: &str,
    fencing_token: i64,
    now_ms: i64,
) -> Result<MaintenanceLease> {
    let lease_id = non_empty("lease_id", lease_id)?;
    let row = store
        .core()
        .query_row(
            "SELECT lease_key, lease_id, grant_id, holder_member, holder_session_id,
                    fencing_token, acquired_at_ms, heartbeat_at_ms, expires_at_ms, released_at_ms
             FROM lane2_maint_leases WHERE lease_id = ?1",
            [lease_id],
            |r| {
                Ok(MaintenanceLease {
                    lease_key: r.get(0)?,
                    lease_id: r.get(1)?,
                    grant_id: r.get(2)?,
                    holder_member: r.get(3)?,
                    holder_session_id: r.get(4)?,
                    fencing_token: r.get(5)?,
                    acquired_at_ms: r.get(6)?,
                    heartbeat_at_ms: r.get(7)?,
                    expires_at_ms: r.get(8)?,
                    released_at_ms: r.get(9)?,
                })
            },
        )
        .optional()?;
    let lease = row.ok_or_else(|| {
        MemoryError::Conflict(format!("maintenance lease not found: {lease_id}"))
    })?;
    if lease.fencing_token != fencing_token {
        return Err(MemoryError::Conflict(
            "stale fencing_token for maintenance lease".into(),
        ));
    }
    if lease.released_at_ms.is_some() {
        return Err(MemoryError::Conflict(
            "maintenance lease has already been released".into(),
        ));
    }
    if now_ms >= lease.expires_at_ms {
        return Err(MemoryError::Conflict(
            "maintenance lease has expired".into(),
        ));
    }
    Ok(lease)
}

/// 登记情景草稿（用于 6h 兜底每批最多 6 条）。
pub fn enqueue_episodic_draft(
    store: &mut MemoryStore,
    member: &str,
    workspace: &str,
    session_id: &str,
    body: &str,
    created_at_ms: i64,
) -> Result<i64> {
    init_lane2_maint(store)?;
    let member = non_empty("member", member)?;
    let workspace = non_empty("workspace", workspace)?;
    let session_id = non_empty("session_id", session_id)?;
    let body = non_empty("body", body)?;
    store.core().execute(
        "INSERT INTO lane2_episodic_drafts(member, workspace, session_id, body, status, created_at_ms, updated_at_ms)
         VALUES (?1, ?2, ?3, ?4, 'pending', ?5, ?5)",
        params![member, workspace, session_id, body, created_at_ms],
    )?;
    Ok(store.core().last_insert_rowid())
}

/// 登记记忆对象到维护状态表（成功复核时间独立于访问热度）。
pub fn register_memory_for_maintenance(
    store: &mut MemoryStore,
    memory_internal_id: i64,
    member: &str,
    workspace: &str,
    consolidation_eligible: bool,
    now_ms: i64,
) -> Result<()> {
    init_lane2_maint(store)?;
    let member = non_empty("member", member)?;
    let workspace = non_empty("workspace", workspace)?;
    let queued_at = if consolidation_eligible {
        Some(now_ms)
    } else {
        None
    };
    store.core().execute(
        "INSERT INTO lane2_memory_review_state(
            memory_internal_id, member, workspace,
            consolidation_eligible, consolidation_queued_at_ms, consolidated_at_ms,
            last_reviewed_at_ms, review_count, needs_review, needs_review_reason,
            created_at_ms, updated_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, NULL, 0, 0, NULL, ?6, ?6)
         ON CONFLICT(memory_internal_id) DO UPDATE SET
           consolidation_eligible = excluded.consolidation_eligible,
           consolidation_queued_at_ms = COALESCE(lane2_memory_review_state.consolidation_queued_at_ms, excluded.consolidation_queued_at_ms),
           updated_at_ms = excluded.updated_at_ms",
        params![
            memory_internal_id,
            member,
            workspace,
            if consolidation_eligible { 1 } else { 0 },
            queued_at,
            now_ms
        ],
    )?;
    Ok(())
}


/// Explicit admission with auditable proof. Only the offline importer may pass
/// verified_migration, after it independently verifies the manifest, source
/// identity, thermal/effective-time evidence, and scope. This helper does NOT
/// infer eligibility from numerical heat (especially migration's default 0).
pub fn register_memory_for_maintenance_with_evidence(
    store:&mut MemoryStore,id:i64,member:&str,workspace:&str,eligible:bool,
    evidence_ref:&str,origin:&str,now_ms:i64
)->Result<()>{
    init_lane2_maint(store)?;
    let member=non_empty("member",member)?;
    let workspace=non_empty("workspace",workspace)?;
    let evidence_ref=non_empty("evidence_ref",evidence_ref)?;
    if !matches!(origin,"explicit_maintainer"|"verified_migration"){return Err(MemoryError::InvalidArgument("registration origin".into()));}
    let o=store.get_object(id)?.ok_or_else(||MemoryError::NotFound("maintenance registration object".into()))?;
    if o.deleted || o.forgotten || archived(store,id)? || store.is_forgotten(id)? {return Err(MemoryError::Conflict("unavailable registration object".into()));}
    let layer=console_memory_v2::MemoryLayer::from_prefix(o.prefix).ok_or_else(||MemoryError::InvalidArgument("registration layer".into()))?;
    if eligible && (o.prefix!=console_memory_v2::Prefix::St || console_memory_v2::st_semantic_guard::pending_st_semantic_review(store,id,None)? || !thermal_st_witness_on_conn(store.core(),id)?){
        return Err(MemoryError::InvalidArgument("consolidation admission requires a verified low-heat ST witness".into()));
    }
    let scoped:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_layer_scope WHERE object_internal_id=?1 AND member=?2 AND workspace=?3 AND layer=?4)",
        params![id,member,workspace,layer.as_str()],|r|r.get(0))?;
    if !scoped{return Err(MemoryError::Forbidden("registration scope mismatch".into()));}
    let migrated=is_migrated_maintenance_memory(store,id)?;
    if migrated != (origin=="verified_migration") || (migrated&&!migration_scope_proven(store,id)?){
        return Err(MemoryError::Forbidden("migrated candidate requires verified manifest and materialized scope".into()));
    }
    store.core().execute_batch("BEGIN IMMEDIATE")?;
    let result=(||->Result<()>{
        let prior:Option<(String,String,String,bool,String,String)>=store.core().query_row("SELECT member,workspace,layer,consolidation_eligible,evidence_ref,origin FROM lane2_maint_registration_evidence WHERE memory_internal_id=?1",[id],
            |row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get::<_,i64>(3)?!=0,row.get(4)?,row.get(5)?))).optional()?;
        let state=get_memory_review_state(store,id)?;
        if let Some((m,w,l,e,ev,src))=prior{
            if m!=member || w!=workspace || l!=layer.as_str() || e!=eligible || ev!=evidence_ref || src!=origin || state.as_ref().is_none_or(|r|r.member!=member || r.workspace!=workspace || r.consolidation_eligible!=eligible){
                return Err(MemoryError::Conflict("registration evidence replay differs".into()));
            }
            return Ok(());
        }
        if let Some(existing)=state{
            if existing.member!=member || existing.workspace!=workspace || existing.consolidation_eligible!=eligible{
                return Err(MemoryError::Conflict("registration state differs".into()));
            }
        }else{
            store.core().execute("INSERT INTO lane2_memory_review_state(memory_internal_id,member,workspace,consolidation_eligible,consolidation_queued_at_ms,created_at_ms,updated_at_ms)
                 VALUES(?1,?2,?3,?4,?5,?6,?6)",
              params![id,member,workspace,eligible,if eligible{Some(now_ms)}else{None},now_ms])?;
        }
        store.core().execute("INSERT INTO lane2_maint_registration_evidence(memory_internal_id,member,workspace,layer,consolidation_eligible,evidence_ref,origin,registered_at_ms)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",params![id,member,workspace,layer.as_str(),eligible,evidence_ref,origin,now_ms])?;
        Ok(())
    })();
    match result{
        Ok(())=>{if let Err(e)=store.core().execute_batch("COMMIT"){let _=store.core().execute_batch("ROLLBACK");return Err(e.into());}Ok(())},
        Err(e)=>{let _=store.core().execute_batch("ROLLBACK");Err(e)}
    }
}


/// Called only from the trusted fresh scoped creation transaction, AFTER the
/// scope and true object exist. Never grants permission; never registers
/// migrated data, infers thermal state, or marks a fresh ST eligible.
pub(crate) fn register_fresh_memory_on_conn(conn:&rusqlite::Connection,id:i64,member:&str,workspace:&str,now_ms:i64)->Result<()> {
    if member.trim().is_empty() || workspace.trim().is_empty(){return Ok(());}
    let row:Option<String>=conn.query_row(
        "SELECT o.prefix FROM content_objects o JOIN memory_layer_scope s ON s.object_internal_id=o.internal_id
         WHERE o.internal_id=?1 AND s.member=?2 AND s.workspace=?3 AND o.deleted=0 AND o.forgotten=0
         AND o.current_version_internal_id IS NOT NULL",params![id,member,workspace],|r|r.get(0)).optional()?;
    let Some(prefix)=row else{return Ok(());};
    if !matches!(prefix.as_str(),"ST"|"LT"|"EP"){return Ok(());}
    let has_migration_table:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='lane4_migration_dispositions')",[],|r|r.get(0))?;
    if has_migration_table {
        let migrated:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM lane4_migration_dispositions WHERE new_internal_id=?1 AND active=1)",[id],|r|r.get(0))?;
        if migrated{return Err(MemoryError::Forbidden("fresh registration cannot claim migrated object".into()));}
    }
    conn.execute_batch(LANE2_MAINT_SCHEMA)?;
    let inserted=conn.execute("INSERT OR IGNORE INTO lane2_memory_review_state(memory_internal_id,member,workspace,consolidation_eligible,created_at_ms,updated_at_ms)
        VALUES(?1,?2,?3,0,?4,?4)",params![id,member,workspace,now_ms])?;
    if inserted==1 && prefix=="ST"{
        conn.execute("INSERT INTO lane2_maint_fresh_short_term(memory_internal_id,registered_at_ms) VALUES(?1,?2)",params![id,now_ms])?;
    }
    Ok(())
}

/// Only lifecycle code that just verified actual thermal state may call this
/// crate-private bridge in the same transaction. No public API accepts this
/// eligibility flag. Unknown/migrated rows are deliberately ineligible here;
/// their separate verified migration manifest is the authority.
pub(crate) fn register_thermal_st_candidate_on_conn(conn:&rusqlite::Connection,id:i64,member:&str,workspace:&str,eligible:bool,now_ms:i64)->Result<()>{
    register_fresh_memory_on_conn(conn,id,member,workspace,now_ms)?;
    let admitted:bool=conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM lane2_maint_fresh_short_term f JOIN content_objects o ON o.internal_id=f.memory_internal_id
          JOIN memory_layer_scope s ON s.object_internal_id=o.internal_id JOIN lane2_memory_review_state r ON r.memory_internal_id=o.internal_id
          WHERE f.memory_internal_id=?1 AND o.prefix='ST' AND o.deleted=0 AND o.forgotten=0 AND s.member=?2 AND s.workspace=?3 AND r.member=?2 AND r.workspace=?3)",
          params![id,member,workspace],|r|r.get(0))?;
    if !admitted{return Err(MemoryError::Forbidden("thermal eligibility only for verified fresh ST scope".into()));}
    if eligible && !thermal_st_witness_on_conn(conn,id)?{return Err(MemoryError::Conflict("eligible ST requires matching verified low-heat projection".into()));}
    // A stale manual pin becomes unready when thermal eligibility clears. Do
    // not reset a processed candidate or its fairness/checkpoint history.
    conn.execute("UPDATE lane2_memory_review_state SET consolidation_eligible=?1,
      consolidation_queued_at_ms=CASE WHEN ?1 THEN COALESCE(consolidation_queued_at_ms,?2) ELSE NULL END,updated_at_ms=?2
      WHERE memory_internal_id=?3 AND consolidated_at_ms IS NULL",
      params![eligible,now_ms,id])?;
    Ok(())
}


/// Clear stale digest admission on a real ST promotion, preserving the
/// independent review and consolidation/checkpoint/receipt history.
pub(crate) fn clear_thermal_st_candidate_on_conn(conn:&rusqlite::Connection,id:i64,member:&str,workspace:&str,now_ms:i64)->Result<()>{
    let has:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='lane2_memory_review_state')",[],|r|r.get(0))?;
    if !has{return Ok(());}
    conn.execute("UPDATE lane2_memory_review_state SET consolidation_eligible=0,consolidation_queued_at_ms=NULL,updated_at_ms=?1
      WHERE memory_internal_id=?2 AND member=?3 AND workspace=?4 AND consolidation_eligible<>0
      AND EXISTS(SELECT 1 FROM content_objects o JOIN memory_layer_scope s ON s.object_internal_id=o.internal_id
        WHERE o.internal_id=?2 AND o.prefix<>'ST' AND s.member=?3 AND s.workspace=?4)",
      params![now_ms,id,member,workspace])?;
    Ok(())
}

fn fresh_short_term_review_excluded(store:&MemoryStore,id:i64)->Result<bool>{
    Ok(store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane2_maint_fresh_short_term f JOIN content_objects o ON o.internal_id=f.memory_internal_id WHERE f.memory_internal_id=?1 AND o.prefix='ST')",
        [id],|r|r.get(0))?)
}

pub fn get_memory_review_state(
    store: &MemoryStore,
    memory_internal_id: i64,
) -> Result<Option<MemoryReviewState>> {
    store
        .core()
        .query_row(
            "SELECT memory_internal_id, member, workspace,
                    consolidation_eligible, consolidation_queued_at_ms, consolidated_at_ms,
                    last_reviewed_at_ms, review_count, needs_review, needs_review_reason
             FROM lane2_memory_review_state WHERE memory_internal_id = ?1",
            [memory_internal_id],
            |r| {
                Ok(MemoryReviewState {
                    memory_internal_id: r.get(0)?,
                    member: r.get(1)?,
                    workspace: r.get(2)?,
                    consolidation_eligible: r.get::<_, i64>(3)? != 0,
                    consolidation_queued_at_ms: r.get(4)?,
                    consolidated_at_ms: r.get(5)?,
                    last_reviewed_at_ms: r.get(6)?,
                    review_count: r.get(7)?,
                    needs_review: r.get::<_, i64>(8)? != 0,
                    needs_review_reason: r.get(9)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
}

/// 绑定记忆对原话版本的引用（用于编辑或分支变化时标待复核）。
#[allow(clippy::too_many_arguments)]
pub fn bind_memory_transcript_ref(
    store: &mut MemoryStore,
    memory_internal_id: i64,
    transcript_internal_id: i64,
    source_uid: &str,
    bound_source_version: &str,
    bound_source_status: &str,
    bound_branch_id: Option<&str>,
    now_ms: i64,
) -> Result<()> {
    init_lane2_maint(store)?;
    let source_uid = non_empty("source_uid", source_uid)?;
    let bound_source_version = non_empty("bound_source_version", bound_source_version)?;
    let bound_source_status = non_empty("bound_source_status", bound_source_status)?;
    store.core().execute(
        "INSERT INTO lane2_memory_transcript_refs(
            memory_internal_id, transcript_internal_id, source_uid,
            bound_source_version, bound_source_status, bound_branch_id,
            bound_at_ms, stale, stale_reason
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, NULL)
         ON CONFLICT(memory_internal_id, transcript_internal_id) DO UPDATE SET
           source_uid = excluded.source_uid,
           bound_source_version = excluded.bound_source_version,
           bound_source_status = excluded.bound_source_status,
           bound_branch_id = excluded.bound_branch_id,
           bound_at_ms = excluded.bound_at_ms,
           stale = 0,
           stale_reason = NULL",
        params![
            memory_internal_id,
            transcript_internal_id,
            source_uid,
            bound_source_version,
            bound_source_status,
            bound_branch_id,
            now_ms
        ],
    )?;
    Ok(())
}

/// 扫描原话库版本/状态变更：编辑、替代、删除、截断均自动将引用记忆标为待复核。
pub fn detect_stale_transcript_references(
    store: &mut MemoryStore,
    now_ms: i64,
) -> Result<Vec<StaleReferenceHit>> {
    init_lane2_maint(store)?;
    let refs: Vec<(i64, i64, String, String, String)> = {
        let mut stmt = store.core().prepare(
            "SELECT memory_internal_id, transcript_internal_id, source_uid, bound_source_version, bound_source_status
             FROM lane2_memory_transcript_refs WHERE stale = 0",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()?
    };

    let mut hits = Vec::new();
    for (mem_id, tx_id, source_uid, bound_ver, bound_status) in refs {
        let current: Option<(String, String)> = store
            .transcript()
            .query_row(
                "SELECT f.source_version, f.source_status
                 FROM formal_capture_sources f
                 JOIN transcript_entries t ON t.internal_id = f.transcript_internal_id
                 WHERE f.transcript_internal_id = ?1 AND t.forgotten = 0",
                [tx_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;

        let reason = match current {
            None => Some(format!("transcript {tx_id} removed")),
            Some((cur_ver, _cur_status)) if cur_ver != bound_ver => Some(format!(
                "transcript version changed: {bound_ver} -> {cur_ver}"
            )),
            Some((_, cur_status)) if cur_status != bound_status || cur_status != "active" => {
                Some(format!(
                    "transcript status changed: {bound_status} -> {cur_status}"
                ))
            }
            _ => None,
        };

        if let Some(r) = reason {
            store.core().execute(
                "UPDATE lane2_memory_transcript_refs SET stale = 1, stale_reason = ?1
                 WHERE memory_internal_id = ?2 AND transcript_internal_id = ?3",
                params![r, mem_id, tx_id],
            )?;
            store.core().execute(
                "UPDATE lane2_memory_review_state
                 SET needs_review = 1, needs_review_reason = ?1, updated_at_ms = ?2
                 WHERE memory_internal_id = ?3",
                params![r, now_ms, mem_id],
            )?;
            hits.push(StaleReferenceHit {
                memory_internal_id: mem_id,
                transcript_internal_id: tx_id,
                source_uid,
                reason: r,
            });
        }
    }
    Ok(hits)
}

/// 分支变化触发：将绑定到旧分支的记忆标为待复核。
pub fn mark_transcript_branch_changed(
    store: &mut MemoryStore,
    source_uid: &str,
    new_branch_id: &str,
    now_ms: i64,
) -> Result<usize> {
    init_lane2_maint(store)?;
    let source_uid = non_empty("source_uid", source_uid)?;
    let new_branch_id = non_empty("new_branch_id", new_branch_id)?;
    let affected: Vec<(i64, i64, Option<String>)> = {
        let mut stmt = store.core().prepare(
            "SELECT memory_internal_id, transcript_internal_id, bound_branch_id
             FROM lane2_memory_transcript_refs
             WHERE source_uid = ?1 AND (bound_branch_id IS NULL OR bound_branch_id != ?2)",
        )?;
        let rows = stmt.query_map(params![source_uid, new_branch_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()?
    };

    let mut count = 0usize;
    for (mem_id, tx_id, old_branch) in affected {
        let reason = format!(
            "transcript branch changed: {} -> {}",
            old_branch.as_deref().unwrap_or("<none>"),
            new_branch_id
        );
        store.core().execute(
            "UPDATE lane2_memory_transcript_refs SET stale = 1, stale_reason = ?1
             WHERE memory_internal_id = ?2 AND transcript_internal_id = ?3",
            params![reason, mem_id, tx_id],
        )?;
        store.core().execute(
            "UPDATE lane2_memory_review_state
             SET needs_review = 1, needs_review_reason = ?1, updated_at_ms = ?2
             WHERE memory_internal_id = ?3",
            params![reason, now_ms, mem_id],
        )?;
        count += 1;
    }
    Ok(count)
}

fn load_unavailable_keys(
    store: &MemoryStore,
    task_kind: MaintenanceTaskKind,
) -> Result<HashSet<String>> {
    let mut stmt = store.core().prepare(
        "SELECT idempotency_key FROM lane2_maint_processed_items WHERE task_kind = ?1
         UNION SELECT idempotency_key FROM lane2_maint_conflict_holds
          WHERE task_kind = ?1 AND resumed_at_ms IS NULL",
    )?;
    let rows = stmt.query_map([task_kind.as_str()], |r| r.get::<_, String>(0))?;
    let mut set = HashSet::new();
    for r in rows {
        set.insert(r?);
    }
    Ok(set)
}

/// 检查所有 (member, workspace) 桶的待办维护状态，按公平调度序排序。

/// An explicit positive origin from both persisted databases is required.
/// Machine/unknown remains raw-searchable, even if an older row claims active.
fn verified_extract_origins(store:&MemoryStore)->Result<HashSet<(i64,String)>>{
    let mut st=store.core().prepare(
        "SELECT transcript_internal_id,MIN(classification) FROM utterance_origin
         WHERE transcript_internal_id IS NOT NULL GROUP BY transcript_internal_id
         HAVING COUNT(*)=1 AND MIN(classification) IN('actual_speech','explicit_source')"
    )?;
    let rows=st.query_map([],|r|Ok((r.get(0)?,r.get(1)?)))?;
    Ok(rows.collect::<std::result::Result<HashSet<_>,_>>()?)
}
fn verify_extract_item(store:&MemoryStore,member:&str,workspace:&str,item:&PlannedBatchItem)->Result<bool>{
    let row:Option<(String,String,String)>=store.transcript().query_row(
        "SELECT f.source_version,t.origin_classification,COALESCE(t.body,'') FROM formal_capture_sources f
         JOIN transcript_entries t ON t.internal_id=f.transcript_internal_id
         WHERE f.transcript_internal_id=?1 AND f.member=?2 AND f.workspace=?3 AND f.role IN('user','assistant')
         AND f.source_status='active' AND t.forgotten=0 AND t.capture_mode='active'
         AND t.origin_classification IN('actual_speech','explicit_source')",
        params![item.item_id,member,workspace],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))
    ).optional()?;
    let Some((version,origin,body))=row else{return Ok(false);};
    let agreed:bool=store.core().query_row(
        "SELECT COUNT(*)=1 AND MIN(classification)=?2 FROM utterance_origin WHERE transcript_internal_id=?1",
        params![item.item_id,origin],|r|r.get::<_,Option<bool>>(0)
    )?.unwrap_or(false);
    Ok(agreed && version==item.item_version && body.chars().count()==item.char_count && !store.is_forgotten(item.item_id)?)
}

pub fn inspect_maintenance_work(
    store: &MemoryStore,
    policy: &MaintenancePolicy,
    now_ms: i64,
) -> Result<MaintenanceWorkSummary> {
    let processed_extract = load_unavailable_keys(store, MaintenanceTaskKind::Extract)?;
    let held_drafts = load_unavailable_keys(store, MaintenanceTaskKind::DraftFallback)?;
    let held_consolidate = load_unavailable_keys(store, MaintenanceTaskKind::Consolidate)?;
    let held_review = load_unavailable_keys(store, MaintenanceTaskKind::Review)?;
    let verified_origins=verified_extract_origins(store)?;

    #[derive(Default)]
    struct Acc {
        extract_entries: usize,
        extract_sessions: HashSet<String>,
        oldest_extract_ts: Option<i64>,
        fallback_drafts: usize,
        consolidate_candidates: usize,
        oldest_consolidate_ts: Option<i64>,
        review_new_items: usize,
        review_stale_items: usize,
        oldest_review_wait_ts: Option<i64>,
    }

    let mut map: BTreeMap<(String, String), Acc> = BTreeMap::new();

    // 1. 扫描未提取的活跃原话
    {
        let mut stmt = store.transcript().prepare(
            "SELECT f.transcript_internal_id, f.member, f.workspace, f.session_id, f.source_version,
                    COALESCE(t.created_at_ms, f.recorded_at_ms),t.origin_classification
             FROM formal_capture_sources f
             JOIN transcript_entries t ON t.internal_id = f.transcript_internal_id
             WHERE f.source_status = 'active' AND t.forgotten = 0 AND t.capture_mode = 'active'
               AND f.role IN('user','assistant') AND t.origin_classification IN('actual_speech','explicit_source')
             ORDER BY f.transcript_internal_id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_,String>(6)?,
            ))
        })?;
        for row in rows {
            let (id, member, workspace, session_id, version, created_at_ms,origin) = row?;
            if !verified_origins.contains(&(id,origin)){continue;}
            let key = make_item_idempotency_key(
                MaintenanceTaskKind::Extract,
                &member,
                &workspace,
                id,
                &version,
            );
            if processed_extract.contains(&key) {
                continue;
            }
            let acc = map.entry((member, workspace)).or_default();
            acc.extract_entries += 1;
            acc.extract_sessions.insert(session_id);
            acc.oldest_extract_ts = Some(match acc.oldest_extract_ts {
                Some(old) => old.min(created_at_ms),
                None => created_at_ms,
            });
        }
    }

    // 2. 扫描待兜底草稿（等待 >= draft_fallback_min_age_ms）
    {
        let mut stmt = store.core().prepare(
            "SELECT member, workspace, created_at_ms, draft_id, updated_at_ms
             FROM lane2_episodic_drafts
             WHERE status = 'pending'",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?;
        for row in rows {
            let (member, workspace, created_at_ms, id, updated) = row?;
            if held_drafts.contains(&make_item_idempotency_key(MaintenanceTaskKind::DraftFallback, &member, &workspace, id, &format!("draft-ts-{updated}"))) {
                continue;
            }
            if now_ms - created_at_ms >= policy.draft_fallback_min_age_ms {
                let acc = map.entry((member, workspace)).or_default();
                acc.fallback_drafts += 1;
            }
        }
    }

    // 3. 扫描待整合与待复核记忆
    {
        let mut stmt = store.core().prepare(
            "SELECT member, workspace, consolidation_eligible, consolidation_queued_at_ms,
                    consolidated_at_ms, last_reviewed_at_ms, needs_review, created_at_ms,memory_internal_id
             FROM lane2_memory_review_state",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)? != 0,
                r.get::<_, Option<i64>>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, i64>(6)? != 0,
                r.get::<_, i64>(7)?,
                r.get::<_,i64>(8)?,
            ))
        })?;
        for row in rows {
            let (
                member,
                workspace,
                elig,
                queued_at,
                consolidated_at,
                last_reviewed_at,
                needs_review,
                created_at_ms,
                memory_id,
            ) = row?;
            if !maintenance_candidate_admitted(store,memory_id,&member,&workspace)?{continue;}
            let held_cons=maintenance_marker(store,MaintenanceTaskKind::Consolidate,&member,&workspace,memory_id)?
                .map(|v|held_consolidate.contains(&make_item_idempotency_key(MaintenanceTaskKind::Consolidate,&member,&workspace,memory_id,&v))).unwrap_or(false);
            let held_rev=maintenance_marker(store,MaintenanceTaskKind::Review,&member,&workspace,memory_id)?
                .map(|v|held_review.contains(&make_item_idempotency_key(MaintenanceTaskKind::Review,&member,&workspace,memory_id,&v))).unwrap_or(false);
            let acc = map.entry((member, workspace)).or_default();
            if elig && consolidated_at.is_none() && !held_cons && eligible_consolidation(store,memory_id)? {
                acc.consolidate_candidates += 1;
                let qts = queued_at.unwrap_or(created_at_ms);
                acc.oldest_consolidate_ts = Some(match acc.oldest_consolidate_ts {
                    Some(old) => old.min(qts),
                    None => qts,
                });
            }
            if !held_rev && (!fresh_short_term_review_excluded(store,memory_id)? || needs_review) {
                if needs_review {
                    acc.review_stale_items += 1;
                }
                if last_reviewed_at.is_none() {
                    acc.review_new_items += 1;
                }
                let review_anchor = last_reviewed_at.unwrap_or(created_at_ms);
                acc.oldest_review_wait_ts = Some(match acc.oldest_review_wait_ts {
                    Some(old) => old.min(review_anchor),
                    None => review_anchor,
                });
            }
        }
    }

    // 加载公平调度状态
    let mut fairness_map: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    {
        let mut stmt = store.core().prepare(
            "SELECT bucket_key, last_served_at_ms, last_served_seq FROM lane2_maint_fairness",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (k, ts, seq) = row?;
            fairness_map.insert(k, (ts, seq));
        }
    }

    let mut buckets = Vec::with_capacity(map.len());
    for ((member, workspace), acc) in map {
        let bk = bucket_key(&member, &workspace);
        let (last_served_at_ms, last_served_seq) = fairness_map.get(&bk).copied().unwrap_or((0, 0));

        let oldest_extract_age_ms = acc
            .oldest_extract_ts
            .map(|t| (now_ms - t).max(0))
            .unwrap_or(0);
        let extract_ready = acc.extract_entries > 0
            && (acc.extract_entries >= policy.extract_min_entries
                || acc.extract_sessions.len() >= policy.extract_min_sessions
                || oldest_extract_age_ms >= policy.extract_max_age_ms);

        let draft_fallback_ready = acc.fallback_drafts > 0;

        let oldest_consolidate_age_ms = acc
            .oldest_consolidate_ts
            .map(|t| (now_ms - t).max(0))
            .unwrap_or(0);
        let manual_consolidate=manual_plan(store,MaintenanceTaskKind::Consolidate,&member,&workspace,1)?.is_some();
        let consolidate_ready = manual_consolidate || (acc.consolidate_candidates > 0
            && (acc.consolidate_candidates >= policy.consolidate_min_candidates
                || oldest_consolidate_age_ms >= policy.consolidate_max_age_ms));

        let oldest_review_wait_ms = acc
            .oldest_review_wait_ts
            .map(|t| (now_ms - t).max(0))
            .unwrap_or(0);
        let manual_review=manual_plan(store,MaintenanceTaskKind::Review,&member,&workspace,1)?.is_some();
        let review_ready = manual_review || acc.review_stale_items > 0
            || acc.review_new_items >= policy.review_min_new_items
            || (acc.oldest_review_wait_ts.is_some()
                && oldest_review_wait_ms >= policy.review_max_age_ms);

        buckets.push(BucketWorkStatus {
            member,
            workspace,
            last_served_at_ms,
            last_served_seq,
            pending_extract_entries: acc.extract_entries,
            pending_extract_sessions: acc.extract_sessions.len(),
            oldest_extract_age_ms,
            extract_ready,
            pending_fallback_drafts: acc.fallback_drafts,
            draft_fallback_ready,
            pending_consolidate_candidates: acc.consolidate_candidates,
            oldest_consolidate_age_ms,
            consolidate_ready,
            pending_review_new_items: acc.review_new_items,
            pending_review_stale_items: acc.review_stale_items,
            oldest_review_wait_ms,
            review_ready,
        });
    }

    // 公平排序：最久未服务的 (member, workspace) 排在最前面
    buckets.sort_by(|a, b| {
        a.last_served_at_ms
            .cmp(&b.last_served_at_ms)
            .then_with(|| a.last_served_seq.cmp(&b.last_served_seq))
            .then_with(|| a.member.cmp(&b.member))
            .then_with(|| a.workspace.cmp(&b.workspace))
    });

    let total_ready_buckets = buckets.iter().filter(|b| b.has_ready_work()).count();
    Ok(MaintenanceWorkSummary {
        checked_at_ms: now_ms,
        buckets,
        total_ready_buckets,
    })
}

/// 宿主每小时定时检查入口：未到周期返回 TooSoon；无活返回 Idle（不领 lease）；
/// 有活且无维护者返回 WorkPendingNoMaintainer；有活且授权有效则领 lease 并分配最公平桶。
pub fn hourly_poll_and_claim(
    store: &mut MemoryStore,
    req: &HourlyPollRequest,
    policy: &MaintenancePolicy,
) -> Result<HourlyPollOutcome> {
    init_lane2_maint(store)?;
    let poll_key = non_empty("poll_key", &req.poll_key)?;
    let lease_key = non_empty("lease_key", &req.lease_key)?;

    if req.maintainer.is_none() {
        let summary = inspect_maintenance_work(store, policy, req.now_ms)?;
        let next_poll_at_ms = req.now_ms + policy.poll_interval_ms;
        return Ok(if summary.buckets.iter().any(|b| b.has_ready_work()) {
            HourlyPollOutcome::WorkPendingNoMaintainer { next_poll_at_ms, summary }
        } else {
            HourlyPollOutcome::Idle { next_poll_at_ms, summary }
        });
    }
    if !req.force_check {
        let last_polled: Option<i64> = store
            .core()
            .query_row(
                "SELECT last_polled_at_ms FROM lane2_maint_poll_state WHERE poll_key = ?1",
                [poll_key],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(prev) = last_polled {
            let next_poll_at_ms = prev + policy.poll_interval_ms;
            if req.now_ms < next_poll_at_ms {
                return Ok(HourlyPollOutcome::TooSoon { next_poll_at_ms });
            }
        }
    }

    let summary = inspect_maintenance_work(store, policy, req.now_ms)?;
    let next_poll_at_ms = req.now_ms + policy.poll_interval_ms;

    let mut chosen=None;
    let mut any_ready=false;
    'buckets:for b in &summary.buckets {
        for task_kind in b.ready_tasks(){
            any_ready=true;
            if let Some(creds)=&req.maintainer{
                match authorize_maintainer(store,creds,task_kind.as_str(),Some(&b.member),Some(&b.workspace),req.now_ms){
                    Ok(_)=>{},
                    Err(MemoryError::Forbidden(_))=>continue,
                    Err(e)=>return Err(e)
                }
            }
            chosen=Some(ClaimedWorkAssignment{member:b.member.clone(),workspace:b.workspace.clone(),task_kind});
            break 'buckets;
        }
    }
    // Invalid or exhausted scoped grants must not claim someone else's work.
    // Do not consume the global polling window on an unauthorized check.
    if any_ready && chosen.is_none() && req.maintainer.is_some(){
        return Err(MemoryError::Forbidden("no authorized ready maintenance bucket".into()));
    }

    let Some(assignment) = chosen else {
        store.core().execute(
            "INSERT INTO lane2_maint_poll_state(poll_key, last_polled_at_ms, last_outcome)
             VALUES (?1, ?2, 'idle')
             ON CONFLICT(poll_key) DO UPDATE SET last_polled_at_ms=excluded.last_polled_at_ms, last_outcome=excluded.last_outcome",
            params![poll_key, req.now_ms],
        )?;
        return Ok(HourlyPollOutcome::Idle {
            next_poll_at_ms,
            summary,
        });
    };

    let creds = req.maintainer.as_ref().expect("maintainer checked above");

    authorize_maintainer(
        store,
        creds,
        assignment.task_kind.as_str(),
        Some(&assignment.member),
        Some(&assignment.workspace),
        req.now_ms,
    )?;

    let lease = acquire_lease(store, lease_key, creds, req.now_ms, policy.lease_ttl_ms)?;

    store.core().execute(
        "INSERT INTO lane2_maint_poll_state(poll_key, last_polled_at_ms, last_outcome)
         VALUES (?1, ?2, 'claimed')
         ON CONFLICT(poll_key) DO UPDATE SET last_polled_at_ms=excluded.last_polled_at_ms, last_outcome=excluded.last_outcome",
        params![poll_key, req.now_ms],
    )?;

    Ok(HourlyPollOutcome::Claimed {
        lease,
        assignment,
        summary,
    })
}

/// 规划提取批次：遵循每批上限 60 条 AND 24000 字符，跳过已幂等处理项，支持断点续跑。
pub fn plan_extract_batch(
    store: &MemoryStore,
    member: &str,
    workspace: &str,
    policy: &MaintenancePolicy,
) -> Result<MaintenanceBatchPlan> {
    let member = non_empty("member", member)?;
    let workspace = non_empty("workspace", workspace)?;
    let processed = load_unavailable_keys(store, MaintenanceTaskKind::Extract)?;
    let verified_origins=verified_extract_origins(store)?;

    let mut stmt = store.transcript().prepare(
        "SELECT f.transcript_internal_id, f.source_version, COALESCE(t.body, ''),t.origin_classification
         FROM formal_capture_sources f
         JOIN transcript_entries t ON t.internal_id = f.transcript_internal_id
         WHERE f.member = ?1 AND f.workspace = ?2
           AND f.source_status = 'active' AND t.forgotten = 0 AND t.capture_mode = 'active'
           AND f.role IN('user','assistant') AND t.origin_classification IN('actual_speech','explicit_source')
         ORDER BY f.transcript_internal_id ASC",
    )?;
    let rows = stmt.query_map(params![member, workspace], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_,String>(3)?,
        ))
    })?;

    let mut items = Vec::new();
    let mut total_chars = 0usize;
    let mut has_more = false;

    for row in rows {
        let (id, version, body,origin) = row?;
        if !verified_origins.contains(&(id,origin)){continue;}
        let idem = make_item_idempotency_key(
            MaintenanceTaskKind::Extract,
            member,
            workspace,
            id,
            &version,
        );
        if processed.contains(&idem) {
            continue;
        }
        let c = body.chars().count();
        if !items.is_empty()
            && (items.len() >= policy.extract_batch_max_entries
                || total_chars + c > policy.extract_batch_max_chars)
        {
            has_more = true;
            break;
        }
        total_chars += c;
        items.push(PlannedBatchItem {
            item_id: id,
            item_version: version,
            char_count: c,
            idempotency_key: idem,
        });
    }

    Ok(MaintenanceBatchPlan {
        member: member.to_string(),
        workspace: workspace.to_string(),
        task_kind: MaintenanceTaskKind::Extract,
        items,
        total_chars,
        has_more,
    })
}

/// 规划草稿 6h 兜底批次：每批最多 6 条。
pub fn plan_draft_fallback_batch(
    store: &MemoryStore,
    member: &str,
    workspace: &str,
    policy: &MaintenancePolicy,
    now_ms: i64,
) -> Result<MaintenanceBatchPlan> {
    let member = non_empty("member", member)?;
    let workspace = non_empty("workspace", workspace)?;
    let cutoff = now_ms - policy.draft_fallback_min_age_ms;

    let mut stmt = store.core().prepare(
        "SELECT draft_id, body, updated_at_ms
         FROM lane2_episodic_drafts
         WHERE member = ?1 AND workspace = ?2 AND status = 'pending' AND created_at_ms <= ?3
         ORDER BY created_at_ms ASC, draft_id ASC",
    )?;
    let rows = stmt.query_map(params![member, workspace, cutoff], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;

    let unavailable = load_unavailable_keys(store, MaintenanceTaskKind::DraftFallback)?;
    let mut items = Vec::new();
    let mut total_chars = 0usize;
    let mut has_more = false;
    for row in rows {
        let (draft_id, body, updated_at_ms) = row?;
        let ver = format!("draft-ts-{updated_at_ms}");
        if unavailable.contains(&make_item_idempotency_key(MaintenanceTaskKind::DraftFallback,member,workspace,draft_id,&ver)) {continue;}
        if items.len() >= policy.draft_fallback_batch_max_entries {
            has_more = true;
            break;
        }
        let c = body.chars().count();
        total_chars += c;
        items.push(PlannedBatchItem {
            item_id: draft_id,
            item_version: ver.clone(),
            char_count: c,
            idempotency_key: make_item_idempotency_key(
                MaintenanceTaskKind::DraftFallback,
                member,
                workspace,
                draft_id,
                &ver,
            ),
        });
    }

    Ok(MaintenanceBatchPlan {
        member: member.to_string(),
        workspace: workspace.to_string(),
        task_kind: MaintenanceTaskKind::DraftFallback,
        items,
        total_chars,
        has_more,
    })
}

/// 规划整合批次。
pub fn plan_consolidate_batch(
    store: &MemoryStore,
    member: &str,
    workspace: &str,
    policy: &MaintenancePolicy,
) -> Result<MaintenanceBatchPlan> {
    let member = non_empty("member", member)?;
    let workspace = non_empty("workspace", workspace)?;

    if let Some(plan)=manual_plan(store,MaintenanceTaskKind::Consolidate,member,workspace,policy.consolidate_batch_max_entries)?{return Ok(plan);}
    let mut stmt = store.core().prepare(
        "SELECT memory_internal_id, COALESCE(consolidation_queued_at_ms, created_at_ms)
         FROM lane2_memory_review_state
         WHERE member = ?1 AND workspace = ?2 AND consolidation_eligible = 1 AND consolidated_at_ms IS NULL
         ORDER BY COALESCE(consolidation_queued_at_ms, created_at_ms) ASC, memory_internal_id ASC",
    )?;
    let rows = stmt.query_map(params![member, workspace], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
    })?;

    let unavailable = load_unavailable_keys(store, MaintenanceTaskKind::Consolidate)?;
    let mut items = Vec::new();
    let mut has_more = false;
    for row in rows {
        let (mem_id, qts) = row?;
        if !maintenance_candidate_admitted(store,mem_id,member,workspace)? || !eligible_consolidation(store,mem_id)?{continue;}
        let ver = pinned_memory_version(store,mem_id,&format!("cons-q-{qts}"))?;
        if unavailable.contains(&make_item_idempotency_key(MaintenanceTaskKind::Consolidate,member,workspace,mem_id,&ver)) {continue;}
        if items.len() >= policy.consolidate_batch_max_entries {
            has_more = true;
            break;
        }
        items.push(PlannedBatchItem {
            item_id: mem_id,
            item_version: ver.clone(),
            char_count: 0,
            idempotency_key: make_item_idempotency_key(
                MaintenanceTaskKind::Consolidate,
                member,
                workspace,
                mem_id,
                &ver,
            ),
        });
    }

    Ok(MaintenanceBatchPlan {
        member: member.to_string(),
        workspace: workspace.to_string(),
        task_kind: MaintenanceTaskKind::Consolidate,
        items,
        total_chars: 0,
        has_more,
    })
}

/// 规划复核批次：每批最多 20 条，优先处理 needs_review=1（原话编辑/分支变化），其次未复核与最久未复核。
pub fn plan_review_batch(
    store: &MemoryStore,
    member: &str,
    workspace: &str,
    policy: &MaintenancePolicy,
) -> Result<MaintenanceBatchPlan> {
    let member = non_empty("member", member)?;
    let workspace = non_empty("workspace", workspace)?;

    if let Some(plan)=manual_plan(store,MaintenanceTaskKind::Review,member,workspace,policy.review_batch_max_entries)?{return Ok(plan);}
    let mut stmt = store.core().prepare(
        "SELECT memory_internal_id, review_count, COALESCE(last_reviewed_at_ms, 0), needs_review
         FROM lane2_memory_review_state
         WHERE member = ?1 AND workspace = ?2
         ORDER BY needs_review DESC, (last_reviewed_at_ms IS NOT NULL) ASC, COALESCE(last_reviewed_at_ms, created_at_ms) ASC, memory_internal_id ASC",
    )?;
    let rows = stmt.query_map(params![member, workspace], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, i64>(3)?,
        ))
    })?;

    let unavailable = load_unavailable_keys(store, MaintenanceTaskKind::Review)?;
    let mut items = Vec::new();
    let mut has_more = false;
    for row in rows {
        let (mem_id, rev_cnt, _last_rev, needs) = row?;
        if !maintenance_candidate_admitted(store,mem_id,member,workspace)? || (needs==0 && fresh_short_term_review_excluded(store,mem_id)?){continue;}
        let ver = pinned_memory_version(store,mem_id,&format!("rev-round-{}", rev_cnt + 1))?;
        if unavailable.contains(&make_item_idempotency_key(MaintenanceTaskKind::Review,member,workspace,mem_id,&ver)) {continue;}
        if items.len() >= policy.review_batch_max_entries {
            has_more = true;
            break;
        }
        items.push(PlannedBatchItem {
            item_id: mem_id,
            item_version: ver.clone(),
            char_count: 0,
            idempotency_key: make_item_idempotency_key(
                MaintenanceTaskKind::Review,
                member,
                workspace,
                mem_id,
                &ver,
            ),
        });
    }

    Ok(MaintenanceBatchPlan {
        member: member.to_string(),
        workspace: workspace.to_string(),
        task_kind: MaintenanceTaskKind::Review,
        items,
        total_chars: 0,
        has_more,
    })
}

/// 幂等提交维护批次：校验活跃 lease + fencing_token + 专门授权；按批记原由和依据；
/// 推进检查点与公平调度序；复核只更新 last_reviewed_at_ms，绝不触碰访问热度或 read_log。
pub fn commit_maintenance_batch(
    store: &mut MemoryStore,
    req: &CommitMaintenanceBatchRequest,
) -> Result<MaintenanceBatchRecord> {
    commit_with_outputs(store,req,&[])
}

pub fn commit_with_outputs(store:&mut MemoryStore,req:&CommitMaintenanceBatchRequest,outputs:&[MaintenanceOutput])->Result<MaintenanceBatchRecord>{
    outputs::validate(req,outputs)?;
    commit_inner(store,req,outputs)
}

fn commit_inner(store:&mut MemoryStore,req:&CommitMaintenanceBatchRequest,outputs:&[MaintenanceOutput])->Result<MaintenanceBatchRecord>{
    store.ensure_content_reads_allowed()?;
    init_lane2_maint(store)?;
    let batch_id = non_empty("batch_id", &req.batch_id)?;
    let member = non_empty("member", &req.member)?;
    let workspace = non_empty("workspace", &req.workspace)?;
    let reason = non_empty("reason", &req.reason)?;

    authorize_maintainer(store,&req.credentials,req.task_kind.as_str(),Some(member),Some(workspace),req.now_ms)?;
    if req.items.is_empty() || req.evidence_refs.is_empty(){return Err(MemoryError::InvalidArgument("batch requires items and evidence".into()));}
    let mut distinct=HashSet::new();
    for item in &req.items{
        if !distinct.insert(item.item_id) || item.idempotency_key!=make_item_idempotency_key(req.task_kind,member,workspace,item.item_id,&item.item_version){
            return Err(MemoryError::Conflict("invalid duplicate or mismatched batch item".into()));
        }
    }
    let mut payload=canonical_batch_payload(req);
    if !outputs.is_empty(){
        let bytes=serde_json::to_vec(outputs).map_err(|_|MemoryError::InvalidArgument("invalid outputs".into()))?;
        payload.push_str(&format!("|outputs-v1:{}",crate::lane_onnx::artifact_sha256(&bytes)));
    }
    // 幂等重放检查：只有完整已记录的原请求完全一致才重放。
    let existing_completed: Option<(String, String, i64, String, String, String, String, String, String, String, String, String, i64, i64, String)> = store
        .core()
        .query_row(
            "SELECT batch_id, lease_id, fencing_token, grant_id, actor_member, actor_session_id,
                    bucket_member, bucket_workspace, task_kind, decision_kind, reason, evidence_refs,
                    item_count, char_count, status
             FROM lane2_maint_batches WHERE batch_id = ?1 AND status = 'completed'",
            [batch_id],
            |r| {
                Ok((
                    r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?,
                    r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?, r.get(11)?,
                    r.get(12)?, r.get(13)?, r.get(14)?,
                ))
            },
        )
        .optional()?;
    if let Some(b) = existing_completed {
        let prior:Option<String>=store.core().query_row("SELECT payload FROM lane2_maint_batch_payload WHERE batch_id=?1",[batch_id],|r|r.get(0)).optional()?;
        if prior.as_deref()!=Some(payload.as_str()) || b.3!=req.credentials.grant_id || b.4!=req.credentials.member || b.5!=req.credentials.session_id{
            return Err(MemoryError::Conflict("batchId replay is not identical".into()));
        }
        let status = if b.9 == "conflict_hold" { "conflict_held".into() } else { b.14.clone() };
        return Ok(MaintenanceBatchRecord {
            batch_id: b.0,
            lease_id: b.1,
            fencing_token: b.2,
            grant_id: b.3,
            actor_member: b.4,
            actor_session_id: b.5,
            bucket_member: b.6,
            bucket_workspace: b.7,
            task_kind: MaintenanceTaskKind::from_str(&b.8)?,
            decision_kind: b.9,
            reason: b.10,
            evidence_refs: b.11,
            item_count: b.12 as usize,
            char_count: b.13 as usize,
            newly_applied_items: 0,
            skipped_idempotent_items: b.12 as usize,
            status,
        });
    }

    // 校验专门授权 + 活跃 lease + fencing_token
    authorize_maintainer(
        store,
        &req.credentials,
        req.task_kind.as_str(),
        Some(member),
        Some(workspace),
        req.now_ms,
    )?;
    let lease = verify_active_lease(store, &req.lease_id, req.fencing_token, req.now_ms)?;
    if lease.holder_member != req.credentials.member
        || lease.holder_session_id != req.credentials.session_id
        || lease.grant_id != req.credentials.grant_id
    {
        return Err(MemoryError::Forbidden(
            "lease holder does not match maintainer credentials".into(),
        ));
    }

    let bk = bucket_key(member, workspace);
    let evidence_csv = req.evidence_refs.join(",");
    let total_chars: usize = req.items.iter().map(|i| i.char_count).sum();
    let reserved=outputs::reserve(store,outputs)?;

    store.core().execute_batch("BEGIN IMMEDIATE")?;
    let tx_res = (|| -> Result<(usize, usize)> {
        store.core().execute(
            "INSERT INTO lane2_maint_batches(
                batch_id, lease_id, fencing_token, grant_id, actor_member, actor_session_id,
                bucket_member, bucket_workspace, task_kind, decision_kind, reason, evidence_refs,
                item_count, char_count, status, started_at_ms, finished_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, 'running', ?15, NULL)",
            params![
                batch_id,
                req.lease_id,
                req.fencing_token,
                req.credentials.grant_id,
                req.credentials.member,
                req.credentials.session_id,
                member,
                workspace,
                req.task_kind.as_str(),
                req.decision_kind.as_str(),
                reason,
                evidence_csv,
                req.items.len() as i64,
                total_chars as i64,
                req.now_ms,
            ],
        )?;

        store.core().execute("INSERT INTO lane2_maint_batch_payload(batch_id,payload) VALUES(?1,?2)",params![batch_id,payload])?;
        let mut newly_applied = 0usize;
        let mut skipped = 0usize;
        let mut max_item_id = 0i64;

        for (ordinal,item) in req.items.iter().enumerate() {
            max_item_id = max_item_id.max(item.item_id);
            let display=receipt_display_id(store,req.task_kind,item.item_id)?;
            // Explicit queue and regular maintenance both pin actual content.
            // A prior processed version may be replayed by another batch (skip),
            // but a new mutation can never use a stale candidate version.
            let was_processed:bool=store.core().query_row(
                "SELECT EXISTS(SELECT 1 FROM lane2_maint_processed_items WHERE idempotency_key=?1)",
                [&item.idempotency_key],|r|r.get(0))?;
            if !was_processed && req.task_kind==MaintenanceTaskKind::Extract && !verify_extract_item(store,member,workspace,item)?{
                return Err(MemoryError::Conflict("extract source origin or version changed".into()));
            }
            if !was_processed && matches!(req.task_kind,MaintenanceTaskKind::Consolidate|MaintenanceTaskKind::Review){
                if !maintenance_candidate_admitted(store,item.item_id,member,workspace)? || (req.task_kind==MaintenanceTaskKind::Consolidate && !thermal_st_witness_on_conn(store.core(),item.item_id)?) || maintenance_marker(store,req.task_kind,member,workspace,item.item_id)?.as_deref()!=Some(item.item_version.as_str()){
                    return Err(MemoryError::Conflict("candidate changed before commit".into()));
                }
                let o=store.get_object(item.item_id)?.ok_or_else(||MemoryError::NotFound("maintenance candidate".into()))?;
                if o.deleted || o.forgotten || archived(store,item.item_id)? || store.is_forgotten(item.item_id)?{
                    return Err(MemoryError::Conflict("candidate is no longer live".into()));
                }
            }
            store.core().execute("INSERT INTO lane2_maint_batch_item_receipts(batch_id,ordinal,item_id,display_id,item_version,idempotency_key,char_count) VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![batch_id,ordinal as i64,item.item_id,display,item.item_version,item.idempotency_key,item.char_count as i64])?;
            if req.decision_kind == MaintenanceDecisionKind::ConflictHold {
                if was_processed {
                    return Err(MemoryError::Conflict("cannot hold completed item".into()));
                }
                store.core().execute(
                    "INSERT INTO lane2_maint_conflict_holds(batch_id,idempotency_key,task_kind,bucket_key,item_id,item_version,held_at_ms)
                     VALUES(?1,?2,?3,?4,?5,?6,?7)",
                    params![batch_id,item.idempotency_key,req.task_kind.as_str(),bk,item.item_id,item.item_version,req.now_ms],
                )?;
                continue;
            }
            if store.core().query_row(
                "SELECT EXISTS(SELECT 1 FROM lane2_maint_conflict_holds WHERE idempotency_key=?1 AND resumed_at_ms IS NULL)",
                [&item.idempotency_key],|r|r.get::<_,bool>(0))? {
                return Err(MemoryError::Conflict("item is held pending explicit resolution".into()));
            }
            let inserted = store.core().execute(
                "INSERT OR IGNORE INTO lane2_maint_processed_items(
                    idempotency_key, batch_id, task_kind, bucket_key, item_id, item_version, processed_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    item.idempotency_key,
                    batch_id,
                    req.task_kind.as_str(),
                    bk,
                    item.item_id,
                    item.item_version,
                    req.now_ms,
                ],
            )?;
            if inserted == 0 {
                skipped += 1;
                continue;
            }
            newly_applied += 1;
            store.core().execute(
                "UPDATE lane2_maint_manual_items SET consumed_batch_id=?1 WHERE item_id=?2 AND item_version=?3 AND consumed_batch_id IS NULL
                 AND request_id IN(SELECT request_id FROM lane2_maint_manual_requests WHERE member=?4 AND workspace=?5 AND task_kind=?6)",
                params![batch_id,item.item_id,item.item_version,member,workspace,req.task_kind.as_str()]
            )?;

            match req.task_kind {
                MaintenanceTaskKind::Extract => {
                    // 原话提取记录由 lane2_maint_processed_items 与 checkpoint 追踪，不重复提取
                }
                MaintenanceTaskKind::DraftFallback => {
                    store.core().execute(
                        "UPDATE lane2_episodic_drafts SET status = 'promoted', updated_at_ms = ?1 WHERE draft_id = ?2",
                        params![req.now_ms, item.item_id],
                    )?;
                }
                MaintenanceTaskKind::Consolidate => {
                    store.core().execute(
                        "UPDATE lane2_memory_review_state SET consolidated_at_ms = ?1, updated_at_ms = ?1 WHERE memory_internal_id = ?2",
                        params![req.now_ms, item.item_id],
                    )?;
                }
                MaintenanceTaskKind::Review => {
                    // 关键契约：成功复核时间独立于访问热度，绝不修改 content_objects.heat 或写入 read_log！
                    store.core().execute(
                        "UPDATE lane2_memory_review_state
                         SET last_reviewed_at_ms = ?1,
                             review_count = review_count + 1,
                             needs_review = 0,
                             needs_review_reason = NULL,
                             updated_at_ms = ?1
                         WHERE memory_internal_id = ?2",
                        params![req.now_ms, item.item_id],
                    )?;
                    store.core().execute(
                        "UPDATE lane2_memory_transcript_refs
                         SET stale = 0, stale_reason = NULL
                         WHERE memory_internal_id = ?1 AND stale = 1",
                        [item.item_id],
                    )?;
                }
            }
        }

        if !outputs.is_empty(){
            if skipped!=0{return Err(MemoryError::Conflict("source already processed".into()))}
            outputs::persist(store,req,outputs,&reserved)?;
        }
        // 推进断点续跑检查点
        if req.decision_kind == MaintenanceDecisionKind::ConflictHold {
            store.core().execute(
                "UPDATE lane2_maint_batches SET status='completed',finished_at_ms=?1 WHERE batch_id=?2",
                params![req.now_ms,batch_id],
            )?;
            return Ok((0,0));
        }
        store.core().execute(
            "INSERT INTO lane2_maint_checkpoints(
                bucket_key, task_kind, cursor_id, last_batch_id, last_run_at_ms, last_completed_at_ms, processed_total
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)
             ON CONFLICT(bucket_key, task_kind) DO UPDATE SET
               cursor_id = MAX(lane2_maint_checkpoints.cursor_id, excluded.cursor_id),
               last_batch_id = excluded.last_batch_id,
               last_run_at_ms = excluded.last_run_at_ms,
               last_completed_at_ms = excluded.last_completed_at_ms,
               processed_total = lane2_maint_checkpoints.processed_total + excluded.processed_total",
            params![
                bk,
                req.task_kind.as_str(),
                max_item_id,
                batch_id,
                req.now_ms,
                newly_applied as i64,
            ],
        )?;

        // 推进公平调度序
        store.core().execute(
            "UPDATE lane2_maint_fairness_clock SET seq = seq + 1 WHERE id = 1",
            [],
        )?;
        let next_seq: i64 = store.core().query_row(
            "SELECT seq FROM lane2_maint_fairness_clock WHERE id = 1",
            [],
            |r| r.get(0),
        )?;
        store.core().execute(
            "INSERT INTO lane2_maint_fairness(bucket_key, member, workspace, last_served_at_ms, serve_count, last_served_seq)
             VALUES (?1, ?2, ?3, ?4, 1, ?5)
             ON CONFLICT(bucket_key) DO UPDATE SET
               last_served_at_ms = excluded.last_served_at_ms,
               serve_count = lane2_maint_fairness.serve_count + 1,
               last_served_seq = excluded.last_served_seq",
            params![bk, member, workspace, req.now_ms, next_seq],
        )?;

        store.core().execute(
            "UPDATE lane2_maint_batches SET status = 'completed', finished_at_ms = ?1 WHERE batch_id = ?2",
            params![req.now_ms, batch_id],
        )?;

        Ok((newly_applied, skipped))
    })();

    match tx_res {
        Ok((newly_applied, skipped)) => {
            if let Err(e) = store.core().execute_batch("COMMIT") {
                let _ = store.core().execute_batch("ROLLBACK");
                return Err(e.into());
            }
            if !outputs.is_empty(){store.invalidate_object_cache();}
            Ok(MaintenanceBatchRecord {
                batch_id: batch_id.to_string(),
                lease_id: req.lease_id.clone(),
                fencing_token: req.fencing_token,
                grant_id: req.credentials.grant_id.clone(),
                actor_member: req.credentials.member.clone(),
                actor_session_id: req.credentials.session_id.clone(),
                bucket_member: member.to_string(),
                bucket_workspace: workspace.to_string(),
                task_kind: req.task_kind,
                decision_kind: req.decision_kind.as_str().to_string(),
                reason: reason.to_string(),
                evidence_refs: evidence_csv,
                item_count: req.items.len(),
                char_count: total_chars,
                newly_applied_items: newly_applied,
                skipped_idempotent_items: skipped,
                status: if req.decision_kind == MaintenanceDecisionKind::ConflictHold { "conflict_held".into() } else { "completed".into() },
            })
        }
        Err(e) => {
            let _ = store.core().execute_batch("ROLLBACK");
            Err(e)
        }
    }
}


#[cfg(test)]
mod fresh_admission_tests {
    use super::*;
    use console_memory_v2::{Prefix,SystemClock};
    use std::sync::Arc;

    #[test]
    fn fresh_scope_registration_is_atomic_and_thermal_candidate_requires_tracked_st() {
        let d=tempfile::tempdir().unwrap();
        let mut store=MemoryStore::open_with_anchor(d.path().join("data"),d.path().join("anchor"),Arc::new(SystemClock)).unwrap();
        init_lane2_maint(&mut store).unwrap();
        let abs=d.path().join("synthetic-project").to_string_lossy().replace('\\',"/");
        let w=store.create_workspace("alice",&abs,"fresh synthetic workspace").unwrap();
        let m=store.create_workspace_memory("alice",w.internal_id,Prefix::St,"fresh synthetic ST").unwrap();
        let lt=store.create_workspace_memory("alice",w.internal_id,Prefix::Lt,"fresh synthetic LT").unwrap();
        let now=1_798_790_000_000i64;
        store.core().execute_batch("BEGIN IMMEDIATE").unwrap();
        register_fresh_memory_on_conn(store.core(),m.internal_id,"alice",&w.display_id,now).unwrap();
        assert!(get_memory_review_state(&store,m.internal_id).unwrap().is_some());
        store.core().execute_batch("ROLLBACK").unwrap();
        assert!(get_memory_review_state(&store,m.internal_id).unwrap().is_none());
        register_fresh_memory_on_conn(store.core(),m.internal_id,"alice",&w.display_id,now).unwrap();
        register_fresh_memory_on_conn(store.core(),lt.internal_id,"alice",&w.display_id,now).unwrap();
        let st=get_memory_review_state(&store,m.internal_id).unwrap().unwrap();
        assert!(!st.consolidation_eligible);
        assert!(st.last_reviewed_at_ms.is_none());
        assert_eq!(plan_review_batch(&store,"alice",&w.display_id,&MaintenancePolicy::default()).unwrap().items.iter().map(|i|i.item_id).collect::<Vec<_>>(),vec![lt.internal_id]);
        assert!(register_thermal_st_candidate_on_conn(store.core(),lt.internal_id,"alice",&w.display_id,true,now).is_err());
        assert!(register_thermal_st_candidate_on_conn(store.core(),m.internal_id,"alice",&w.display_id,true,now+100).is_err(),"default heat alone cannot admit");
        store.core().execute_batch("CREATE TABLE IF NOT EXISTS lane1_heat(object_internal_id INTEGER PRIMARY KEY,updated_at_ms INTEGER NOT NULL,last_heat REAL NOT NULL,access_count INTEGER NOT NULL DEFAULT 0,last_access_ms INTEGER);").unwrap();
        store.set_heat(m.internal_id,0.2).unwrap();
        store.core().execute("INSERT OR REPLACE INTO lane1_heat(object_internal_id,updated_at_ms,last_heat) VALUES(?1,?2,0.2)",params![m.internal_id,now+100]).unwrap();
        register_thermal_st_candidate_on_conn(store.core(),m.internal_id,"alice",&w.display_id,true,now+100).unwrap();
        assert!(get_memory_review_state(&store,m.internal_id).unwrap().unwrap().consolidation_eligible);
        assert_eq!(plan_consolidate_batch(&store,"alice",&w.display_id,&MaintenancePolicy::default()).unwrap().items.len(),1);
        register_thermal_st_candidate_on_conn(store.core(),m.internal_id,"alice",&w.display_id,false,now+200).unwrap();
        assert!(!get_memory_review_state(&store,m.internal_id).unwrap().unwrap().consolidation_eligible);
        assert!(plan_consolidate_batch(&store,"alice",&w.display_id,&MaintenancePolicy::default()).unwrap().items.is_empty());
    }
}

/// An audit record for a held maintenance batch; item material is not disclosed here.
#[derive(Debug, Clone)]
pub struct HeldMaintenanceBatch {
    pub batch_id: String,
    pub reason: String,
    pub evidence_refs: String,
    pub live_item_count: i64,
    pub held_at_ms: i64,
}

pub fn list_held_maintenance(
    store: &MemoryStore, credentials: &MaintainerCredentials,
    member: &str, workspace: &str, kind: MaintenanceTaskKind, now_ms: i64,
) -> Result<Vec<HeldMaintenanceBatch>> {
    authorize_maintainer(store, credentials, kind.as_str(), Some(member), Some(workspace), now_ms)?;
    let mut stmt=store.core().prepare(
        "SELECT b.batch_id,b.reason,b.evidence_refs,COUNT(*),MIN(h.held_at_ms)
         FROM lane2_maint_batches b JOIN lane2_maint_conflict_holds h ON h.batch_id=b.batch_id
         WHERE b.bucket_member=?1 AND b.bucket_workspace=?2 AND b.task_kind=?3
         AND b.decision_kind='conflict_hold' AND h.resumed_at_ms IS NULL
         GROUP BY b.batch_id ORDER BY MIN(h.held_at_ms),b.batch_id LIMIT 100")?;
    let rows=stmt.query_map(params![member,workspace,kind.as_str()],|r| Ok(HeldMaintenanceBatch {
        batch_id:r.get(0)?,reason:r.get(1)?, evidence_refs:r.get(2)?,
        live_item_count:r.get(3)?, held_at_ms:r.get(4)?,
    }))?;
    Ok(rows.collect::<std::result::Result<Vec<_>,_>>()?)
}

/// Release only a named unresolved scoped batch after a recorded owner decision.
/// This never edits memories or marks held work completed: the exact items re-enter planning.
pub fn resume_held_maintenance(
    store: &mut MemoryStore, credentials: &MaintainerCredentials,
    member: &str, workspace: &str, kind: MaintenanceTaskKind, batch_id: &str,
    lease_id: &str, fence: i64, reason: &str, evidence: &str, now_ms: i64,
) -> Result<usize> {
    authorize_maintainer(store, credentials, kind.as_str(), Some(member), Some(workspace), now_ms)?;
    let l=verify_active_lease(store, lease_id, fence, now_ms)?;
    if l.holder_member != credentials.member || l.holder_session_id != credentials.session_id || l.grant_id != credentials.grant_id {
        return Err(MemoryError::Forbidden("maintenance lease holder mismatch".into()));
    }
    let batch_id=non_empty("batch_id",batch_id)?;
    let reason=non_empty("resolution_reason",reason)?;
    let evidence=non_empty("resolution_evidence",evidence)?;
    let n=store.core().execute(
        "UPDATE lane2_maint_conflict_holds SET resumed_at_ms=?1,resumed_by=?2,resume_reason=?3,resume_evidence=?4
         WHERE batch_id=?5 AND resumed_at_ms IS NULL AND EXISTS(
            SELECT 1 FROM lane2_maint_batches b WHERE b.batch_id=?5 AND b.bucket_member=?6
              AND b.bucket_workspace=?7 AND b.task_kind=?8 AND b.decision_kind='conflict_hold')",
        params![now_ms,credentials.member,reason,evidence,batch_id,member,workspace,kind.as_str()],
    )?;
    if n==0 {return Err(MemoryError::NotFound("active scoped hold not found".into()));}
    Ok(n)
}

