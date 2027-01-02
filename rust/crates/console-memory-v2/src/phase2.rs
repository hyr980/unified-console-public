//! 第二阶段：跨库 outbox 幂等补写、原话采集（来源/时间边界/排除项）、合成迁移接口与排序时间回退。
//!
//! 严格遵守 R2 定稿与施工令边界：
//! - 不访问真实母本、旧 mem.db、旧 transcript.db 或快照 A/B；
//! - 所有敏感读取（原话读取/搜索/导出）复用外部墓碑 fail-closed 门控与实时墓碑检查。

use rusqlite::{OptionalExtension, TransactionBehavior};

use crate::alloc::{bump_anchor_tombstone_generation, IssuedId, Prefix};
use crate::error::{MemoryError, Result};
use crate::store::{
    scrub_core_wal_and_freelist, scrub_transcript_forgotten, scrub_migrated_forensics_in_tx, ForgetAuthorization, MemoryStore,
};

/// 正式启用时间切点：2026-12-23 04:08:07.252 北京时间（UTC+8）= 2026-12-22T20:08:07.252Z。
/// 用户确认的精确毫秒值 1797970087252；早于该毫秒（含 1797970087251）保持 raw，该毫秒起为 active。
/// 更早已入库原话保持 raw；该时间点之后到冻结切点按 active 处理。
pub const FORMAL_ACTIVATION_BEIJING_MS: i64 = 1_797_970_087_252;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UtteranceOrigin {
    ExplicitSource,
    UnknownPurpose,
    ActualSpeech,
    MachineInjection,
}

impl UtteranceOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            UtteranceOrigin::ExplicitSource => "explicit_source",
            UtteranceOrigin::UnknownPurpose => "unknown_purpose",
            UtteranceOrigin::ActualSpeech => "actual_speech",
            UtteranceOrigin::MachineInjection => "machine_injection",
        }
    }

    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "explicit_source" => Ok(UtteranceOrigin::ExplicitSource),
            "unknown_purpose" => Ok(UtteranceOrigin::UnknownPurpose),
            "actual_speech" => Ok(UtteranceOrigin::ActualSpeech),
            "machine_injection" => Ok(UtteranceOrigin::MachineInjection),
            other => Err(MemoryError::InvalidArgument(format!(
                "unknown utterance origin: {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureMode {
    Active,
    Raw,
}

impl CaptureMode {
    pub fn as_str(self) -> &'static str {
        match self {
            CaptureMode::Active => "active",
            CaptureMode::Raw => "raw",
        }
    }

    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "active" => Ok(CaptureMode::Active),
            "raw" => Ok(CaptureMode::Raw),
            other => Err(MemoryError::InvalidArgument(format!(
                "unknown capture_mode: {other}"
            ))),
        }
    }
}

/// 契约规定不保存工具过程、附件、内部推理。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadExclusionKind {
    Allowed,
    ToolProcess,
    Attachment,
    InternalReasoning,
}

impl Default for PayloadExclusionKind {
    fn default() -> Self {
        PayloadExclusionKind::Allowed
    }
}

#[derive(Debug, Clone)]
pub struct TranscriptCaptureInput {
    pub body: String,
    pub event_time_ms: i64,
    pub origin: UtteranceOrigin,
    pub source_label: Option<String>,
    /// 可选冻结切点（毫秒）。若设置且 event_time_ms 超过切点，拒绝采集。
    pub freeze_cutoff_ms: Option<i64>,
    pub payload_kind: PayloadExclusionKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptEntry {
    pub internal_id: i64,
    pub display_id: String,
    pub body: Option<String>,
    pub event_time_ms: Option<i64>,
    pub created_at_ms: Option<i64>,
    pub modified_at_ms: Option<i64>,
    pub origin: Option<UtteranceOrigin>,
    pub capture_mode: CaptureMode,
    pub source_label: Option<String>,
    pub forgotten: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxReconcileReport {
    pub applied: usize,
    pub scrubbed_forgotten: usize,
    pub remaining_pending: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeQuality {
    Exact,
    Approximate,
    Unknown,
}

impl TimeQuality {
    pub fn as_str(self) -> &'static str {
        match self {
            TimeQuality::Exact => "exact",
            TimeQuality::Approximate => "approximate",
            TimeQuality::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SortTimeCandidate {
    pub timestamp_ms: Option<i64>,
    pub source: String,
    pub quality: TimeQuality,
}

#[derive(Debug, Clone, Default)]
pub struct SortTimeInputs {
    pub original_created: Option<SortTimeCandidate>,
    pub earliest_create_audit: Option<SortTimeCandidate>,
    pub earliest_traceable_version: Option<SortTimeCandidate>,
    pub reliable_index_time: Option<SortTimeCandidate>,
    pub sort_modified: Option<SortTimeCandidate>,
    pub migration_time: Option<SortTimeCandidate>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortTimeTier {
    OriginalCreated,
    EarliestCreateAudit,
    EarliestTraceableVersion,
    ReliableIndexTime,
    SortModified,
    MigrationTime,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSortTime {
    pub tier: SortTimeTier,
    pub timestamp_ms: Option<i64>,
    pub source: Option<String>,
    pub quality: TimeQuality,
}

/// 按 CONTRACT.md 规定顺序回退排序时间，绝不捏造时间：
/// 原创建时间 -> 最早创建审计 -> 最早可追溯版本 -> 可靠索引时间 -> 修改时间 -> 迁移时间。
pub fn resolve_sort_time(inputs: &SortTimeInputs) -> ResolvedSortTime {
    let candidates: [(SortTimeTier, &Option<SortTimeCandidate>); 6] = [
        (SortTimeTier::OriginalCreated, &inputs.original_created),
        (
            SortTimeTier::EarliestCreateAudit,
            &inputs.earliest_create_audit,
        ),
        (
            SortTimeTier::EarliestTraceableVersion,
            &inputs.earliest_traceable_version,
        ),
        (SortTimeTier::ReliableIndexTime, &inputs.reliable_index_time),
        (SortTimeTier::SortModified, &inputs.sort_modified),
        (SortTimeTier::MigrationTime, &inputs.migration_time),
    ];
    for (tier, candidate) in candidates {
        if let Some(c) = candidate {
            if let Some(ts) = c.timestamp_ms {
                return ResolvedSortTime {
                    tier,
                    timestamp_ms: Some(ts),
                    source: Some(c.source.clone()),
                    quality: c.quality,
                };
            }
        }
    }
    ResolvedSortTime {
        tier: SortTimeTier::None,
        timestamp_ms: None,
        source: None,
        quality: TimeQuality::Unknown,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationJobRecord {
    pub id: i64,
    pub job_kind: String,
    pub status: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportRecordEntry {
    pub id: i64,
    pub job_id: i64,
    pub source_db: String,
    pub started_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    pub status: String,
    pub provenance: String,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineIdMapping {
    pub source_db: String,
    pub item_type: String,
    pub member: String,
    pub workspace: String,
    pub old_id: String,
    pub new_internal_id: i64,
    pub new_display_id: String,
    pub already_mapped: bool,
}

#[derive(Debug, Clone)]
pub struct SyntheticObjectMigrationInput {
    pub source_db: String,
    pub item_type: String,
    pub member: String,
    pub workspace: String,
    pub old_id: String,
    pub prefix: Prefix,
    pub body: String,
    pub event_time_ms: Option<i64>,
    pub sort_times: SortTimeInputs,
    pub provenance_kind: String,
    pub provenance_ref: String,
    pub provenance_detail: Option<String>,
    pub payload_kind: PayloadExclusionKind,
}

#[derive(Debug, Clone)]
pub struct SyntheticTranscriptMigrationInput {
    pub source_db: String,
    pub item_type: String,
    pub member: String,
    pub workspace: String,
    pub old_id: String,
    pub capture: TranscriptCaptureInput,
    pub provenance_kind: String,
    pub provenance_ref: String,
    pub provenance_detail: Option<String>,
}

pub(crate) fn ensure_payload_allowed(kind: PayloadExclusionKind) -> Result<()> {
    match kind {
        PayloadExclusionKind::Allowed => Ok(()),
        PayloadExclusionKind::ToolProcess => Err(MemoryError::InvalidArgument(
            "tool process payloads are excluded by R2 contract".into(),
        )),
        PayloadExclusionKind::Attachment => Err(MemoryError::InvalidArgument(
            "attachment payloads are excluded by R2 contract".into(),
        )),
        PayloadExclusionKind::InternalReasoning => Err(MemoryError::InvalidArgument(
            "internal reasoning payloads are excluded by R2 contract".into(),
        )),
    }
}

pub(crate) fn classify_capture_mode(event_time_ms: i64, freeze_cutoff_ms: Option<i64>) -> Result<CaptureMode> {
    if let Some(cutoff) = freeze_cutoff_ms {
        if event_time_ms > cutoff {
            return Err(MemoryError::InvalidArgument(format!(
                "event_time_ms {event_time_ms} exceeds freeze cutoff {cutoff}"
            )));
        }
    }
    if event_time_ms < FORMAL_ACTIVATION_BEIJING_MS {
        Ok(CaptureMode::Raw)
    } else {
        Ok(CaptureMode::Active)
    }
}

pub(crate) fn encode_tx_meta(
    display_id: &str,
    event_time_ms: i64,
    created_at_ms: i64,
    origin: UtteranceOrigin,
    capture_mode: CaptureMode,
    source_label: Option<&str>,
) -> String {
    let label = source_label.unwrap_or("").replace('\t', " ").replace('\n', " ");
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}",
        display_id,
        event_time_ms,
        created_at_ms,
        origin.as_str(),
        capture_mode.as_str(),
        label
    )
}

fn decode_tx_meta(meta: &str) -> Result<(String, i64, i64, UtteranceOrigin, CaptureMode, Option<String>)> {
    let parts: Vec<&str> = meta.split('\t').collect();
    if parts.len() != 6 {
        return Err(MemoryError::InvalidArgument(
            "corrupt cross_db_pending transcript metadata".into(),
        ));
    }
    let display_id = parts[0].to_string();
    let event_time_ms: i64 = parts[1]
        .parse()
        .map_err(|_| MemoryError::InvalidArgument("bad event_time_ms in outbox".into()))?;
    let created_at_ms: i64 = parts[2]
        .parse()
        .map_err(|_| MemoryError::InvalidArgument("bad created_at_ms in outbox".into()))?;
    let origin = UtteranceOrigin::parse(parts[3])?;
    let capture_mode = CaptureMode::parse(parts[4])?;
    let source_label = if parts[5].is_empty() {
        None
    } else {
        Some(parts[5].to_string())
    };
    Ok((
        display_id,
        event_time_ms,
        created_at_ms,
        origin,
        capture_mode,
        source_label,
    ))
}

impl MemoryStore {
    /// 采集原话：先独立占号，再在 core.db 单事务中记录 utterance_origin 与 cross_db_pending outbox，
    /// 随后幂等补写到 transcript.db。
    pub fn capture_transcript(&mut self, input: &TranscriptCaptureInput) -> Result<TranscriptEntry> {
        let issued = self.capture_transcript_deferred(input)?;
        self.reconcile_cross_db_pending()?;
        self.get_transcript(issued.internal_id)?
            .ok_or_else(|| MemoryError::NotFound(format!("transcript {}", issued.internal_id)))
    }

    /// 仅提交 core.db 与 cross_db_pending outbox，不立即刷写 transcript.db。
    /// 用于确定性模拟跨库提交中间崩溃后的幂等恢复测试。
    pub fn capture_transcript_deferred(
        &mut self,
        input: &TranscriptCaptureInput,
    ) -> Result<IssuedId> {
        self.ensure_no_business_tx("capture_transcript")?;
        self.ensure_allocator()?;
        self.ensure_content_reads_allowed()?;
        ensure_payload_allowed(input.payload_kind)?;
        let capture_mode = classify_capture_mode(input.event_time_ms, input.freeze_cutoff_ms)?;

        let issued = self.allocate(Prefix::Tx)?;
        let now = self.now_ms();
        let meta = encode_tx_meta(
            &issued.display_id,
            input.event_time_ms,
            now,
            input.origin,
            capture_mode,
            input.source_label.as_deref(),
        );
        let idem_key = format!("tx-upsert:{}", issued.internal_id);

        let tx = self
            .core
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO utterance_origin (
                transcript_internal_id, classification, source_label, recorded_at_ms
             ) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![
                issued.internal_id,
                input.origin.as_str(),
                input.source_label,
                now
            ],
        )?;
        tx.execute(
            "INSERT INTO cross_db_pending (
                commit_internal_id, target_db, status, payload_ref, updated_at_ms,
                idempotency_key, op_kind, object_internal_id, payload_body, payload_meta, attempts
             ) VALUES (NULL, 'transcript.db', 'pending', ?1, ?2, ?3, 'transcript_upsert', ?4, ?5, ?6, 0)",
            rusqlite::params![
                issued.display_id,
                now,
                idem_key,
                issued.internal_id,
                input.body,
                meta
            ],
        )?;
        tx.commit()?;
        Ok(issued)
    }

    /// 幂等补写所有待处理的 cross_db_pending 条目到目标库（当前为 transcript.db）。
    /// 崩溃后重复调用不会产生重复记录；若对应条目已彻底遗忘，则清理 payload 且绝不写入遗忘正文。
    pub fn reconcile_cross_db_pending(&mut self) -> Result<OutboxReconcileReport> {
        self.ensure_no_business_tx("reconcile_cross_db_pending")?;
        self.ensure_content_reads_allowed()?;
        let tombstones = self.load_anchor_tombstone_ids()?;
        let now = self.now_ms();

        let pending_rows: Vec<(i64, String, String, Option<i64>, Option<String>, Option<String>)> = {
            let mut stmt = self.core.prepare(
                "SELECT id, target_db, op_kind, object_internal_id, payload_body, payload_meta
                 FROM cross_db_pending
                 WHERE status = 'pending'
                 ORDER BY id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            out
        };

        let mut applied = 0usize;
        let mut scrubbed_forgotten = 0usize;

        for (row_id, target_db, op_kind, obj_id, payload_body, payload_meta) in pending_rows {
            if target_db != "transcript.db" || op_kind != "transcript_upsert" {
                continue;
            }
            let Some(internal_id) = obj_id else {
                continue;
            };
            let forgotten_in_core: bool = self
                .core
                .query_row(
                    "SELECT 1 FROM forget_records WHERE object_internal_id = ?1",
                    [internal_id],
                    |_| Ok(true),
                )
                .optional()?
                .unwrap_or(false);

            if forgotten_in_core || tombstones.contains(&internal_id) {
                let _ = scrub_transcript_forgotten(&self.transcript, internal_id, now)?;
                let tx=self.core.transaction_with_behavior(TransactionBehavior::Immediate)?;
                tx.execute(
                    "UPDATE cross_db_pending
                     SET status = 'completed_scrubbed', payload_body = NULL, payload_meta = NULL,
                         attempts = attempts + 1, updated_at_ms = ?1
                     WHERE id = ?2",
                    rusqlite::params![now, row_id],
                )?;
                scrub_migrated_forensics_in_tx(&tx,internal_id)?;
                tx.commit()?;
                scrubbed_forgotten += 1;
                continue;
            }

            let Some(meta) = payload_meta.as_deref() else {
                continue;
            };
            let (display_id, event_time_ms, created_at_ms, origin, capture_mode, source_label) =
                decode_tx_meta(meta)?;

            let ttx = self
                .transcript
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            ttx.execute(
                "INSERT INTO transcript_entries (
                    internal_id, display_id, body, event_time_ms, created_at_ms, modified_at_ms,
                    origin_classification, capture_mode, source_label, forgotten
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0)
                 ON CONFLICT(internal_id) DO UPDATE SET
                    display_id = excluded.display_id,
                    body = CASE WHEN transcript_entries.forgotten = 1 THEN NULL ELSE excluded.body END,
                    event_time_ms = excluded.event_time_ms,
                    modified_at_ms = excluded.modified_at_ms,
                    origin_classification = excluded.origin_classification,
                    capture_mode = excluded.capture_mode,
                    source_label = excluded.source_label",
                rusqlite::params![
                    internal_id,
                    display_id,
                    payload_body,
                    event_time_ms,
                    created_at_ms,
                    now,
                    origin.as_str(),
                    capture_mode.as_str(),
                    source_label
                ],
            )?;
            ttx.commit()?;

            self.core.execute(
                "UPDATE cross_db_pending
                 SET status = 'applied', payload_body = NULL, payload_meta = NULL,
                     attempts = attempts + 1, last_error = NULL, updated_at_ms = ?1
                 WHERE id = ?2",
                rusqlite::params![now, row_id],
            )?;
            applied += 1;
        }

        if scrubbed_forgotten > 0 {
            scrub_core_wal_and_freelist(&self.core)?;
            scrub_core_wal_and_freelist(&self.transcript)?;
        }

        let remaining_pending = self.pending_cross_db_count()? as usize;
        Ok(OutboxReconcileReport {
            applied,
            scrubbed_forgotten,
            remaining_pending,
        })
    }

    pub fn pending_cross_db_count(&self) -> Result<i64> {
        Ok(self.core.query_row(
            "SELECT COUNT(*) FROM cross_db_pending WHERE status = 'pending'",
            [],
            |row| row.get(0),
        )?)
    }

    /// 彻底遗忘原话：写入外部墓碑锚点并递增 generation，同时清理 outbox 与 transcript.db 正文与 WAL/freelist。
    pub fn forget_transcript_permanently(
        &mut self,
        transcript_internal_id: i64,
        auth: &ForgetAuthorization,
    ) -> Result<()> {
        self.ensure_no_business_tx("forget_transcript_permanently")?;
        if !auth.explicit || auth.authorized_by.trim().is_empty() {
            return Err(MemoryError::Forbidden(
                "permanent forget requires explicit authorization".into(),
            ));
        }
        let entry = self
            .get_transcript(transcript_internal_id)?
            .ok_or_else(|| {
                MemoryError::NotFound(format!("transcript {transcript_internal_id}"))
            })?;
        let now = self.now_ms();

        if let Some(anchor) = self.anchor.as_mut() {
            let atx = anchor.transaction_with_behavior(TransactionBehavior::Immediate)?;
            atx.execute(
                "INSERT OR IGNORE INTO anchor_forget_tombstones (
                    object_internal_id, display_id_at_forget, authorized_by, forgotten_at_ms
                 ) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    transcript_internal_id,
                    entry.display_id,
                    auth.authorized_by,
                    now
                ],
            )?;
            let _ = bump_anchor_tombstone_generation(&atx)?;
            atx.commit()?;
        } else {
            return Err(MemoryError::AllocatorUnsafe(
                "external monotonic anchor unavailable; cannot persist independent forget tombstone"
                    .into(),
            ));
        }
        self.invalidate_object_cache();

        let ctx = self
            .core
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ctx.execute(
            "INSERT OR IGNORE INTO forget_records (
                object_internal_id, display_id_at_forget, authorized_by, forgotten_at_ms
             ) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![
                transcript_internal_id,
                entry.display_id,
                auth.authorized_by,
                now
            ],
        )?;
        ctx.execute(
            "UPDATE cross_db_pending
             SET payload_body = NULL, payload_meta = NULL, status = 'completed_scrubbed', updated_at_ms = ?1
             WHERE object_internal_id = ?2",
            rusqlite::params![now, transcript_internal_id],
        )?;
        ctx.execute(
            "UPDATE provenance SET origin_ref = NULL, detail = NULL WHERE object_internal_id = ?1",
            [transcript_internal_id],
        )?;
        scrub_migrated_forensics_in_tx(&ctx,transcript_internal_id)?;
        ctx.commit()?;
        scrub_core_wal_and_freelist(&self.core)?;

        let _ = scrub_transcript_forgotten(&self.transcript, transcript_internal_id, now)?;
        scrub_core_wal_and_freelist(&self.transcript)?;
        Ok(())
    }

    /// 敏感读取：读取单条原话。受外部墓碑门控与实时墓碑检查保护。
    pub fn get_transcript(&self, internal_id: i64) -> Result<Option<TranscriptEntry>> {
        self.ensure_content_reads_allowed()?;
        let forgotten_in_anchor = self.is_forgotten_in_anchor(internal_id)?;
        let mut entry = self
            .transcript
            .query_row(
                "SELECT internal_id, display_id, body, event_time_ms, created_at_ms, modified_at_ms,
                        origin_classification, capture_mode, source_label, forgotten
                 FROM transcript_entries WHERE internal_id = ?1",
                [internal_id],
                map_transcript,
            )
            .optional()?;
        if let Some(ref mut e) = entry {
            if forgotten_in_anchor || e.forgotten {
                e.forgotten = true;
                e.body = None;
            }
        }
        Ok(entry)
    }

    /// 敏感读取：搜索未遗忘原话正文。受外部墓碑门控与实时墓碑过滤保护。
    pub fn search_transcripts(&self, query: &str) -> Result<Vec<TranscriptEntry>> {
        self.ensure_content_reads_allowed()?;
        let tombstones = self.load_anchor_tombstone_ids()?;
        let mut stmt = self.transcript.prepare(
            "SELECT internal_id, display_id, body, event_time_ms, created_at_ms, modified_at_ms,
                    origin_classification, capture_mode, source_label, forgotten
             FROM transcript_entries
             WHERE forgotten = 0 AND body IS NOT NULL
             ORDER BY internal_id",
        )?;
        let rows = stmt.query_map([], map_transcript)?;
        let mut out = Vec::new();
        for row in rows {
            let entry = row?;
            if tombstones.contains(&entry.internal_id) {
                continue;
            }
            if let Some(body) = &entry.body {
                if query.is_empty() || body.contains(query) {
                    out.push(entry);
                }
            }
        }
        Ok(out)
    }

    /// 敏感读取：导出原话列表。受外部墓碑门控保护，已遗忘条目正文强制为 None。
    pub fn export_transcripts(&self) -> Result<Vec<TranscriptEntry>> {
        self.ensure_content_reads_allowed()?;
        let tombstones = self.load_anchor_tombstone_ids()?;
        let mut stmt = self.transcript.prepare(
            "SELECT internal_id, display_id, body, event_time_ms, created_at_ms, modified_at_ms,
                    origin_classification, capture_mode, source_label, forgotten
             FROM transcript_entries
             ORDER BY internal_id",
        )?;
        let rows = stmt.query_map([], map_transcript)?;
        let mut out = Vec::new();
        for row in rows {
            let mut entry = row?;
            if entry.forgotten || tombstones.contains(&entry.internal_id) {
                entry.forgotten = true;
                entry.body = None;
            }
            out.push(entry);
        }
        Ok(out)
    }

    // ==================== 迁移作业、导入记录与离线对照（仅合成接口） ====================

    pub fn start_migration_job(&mut self, job_kind: &str, detail: Option<&str>) -> Result<i64> {
        self.ensure_no_business_tx("start_migration_job")?;
        if job_kind.trim().is_empty() {
            return Err(MemoryError::InvalidArgument(
                "job_kind cannot be empty".into(),
            ));
        }
        let now = self.now_ms();
        self.core.execute(
            "INSERT INTO migration_jobs (job_kind, status, created_at_ms, updated_at_ms, detail)
             VALUES (?1, 'running', ?2, ?3, ?4)",
            rusqlite::params![job_kind, now, now, detail],
        )?;
        Ok(self.core.last_insert_rowid())
    }

    pub fn update_migration_job_status(
        &mut self,
        job_id: i64,
        status: &str,
        detail: Option<&str>,
    ) -> Result<()> {
        self.ensure_no_business_tx("update_migration_job_status")?;
        let now = self.now_ms();
        let changed = self.core.execute(
            "UPDATE migration_jobs SET status = ?1, updated_at_ms = ?2, detail = COALESCE(?3, detail)
             WHERE id = ?4",
            rusqlite::params![status, now, detail, job_id],
        )?;
        if changed == 0 {
            return Err(MemoryError::NotFound(format!("migration_job {job_id}")));
        }
        Ok(())
    }

    pub fn get_migration_job(&self, job_id: i64) -> Result<Option<MigrationJobRecord>> {
        Ok(self
            .core
            .query_row(
                "SELECT id, job_kind, status, created_at_ms, updated_at_ms, detail
                 FROM migration_jobs WHERE id = ?1",
                [job_id],
                |row| {
                    Ok(MigrationJobRecord {
                        id: row.get(0)?,
                        job_kind: row.get(1)?,
                        status: row.get(2)?,
                        created_at_ms: row.get(3)?,
                        updated_at_ms: row.get(4)?,
                        detail: row.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn record_import_start(
        &mut self,
        job_id: i64,
        source_db: &str,
        provenance: &str,
        note: Option<&str>,
    ) -> Result<i64> {
        self.ensure_no_business_tx("record_import_start")?;
        let now = self.now_ms();
        self.core.execute(
            "INSERT INTO import_records (job_id, source_db, started_at_ms, status, provenance, note)
             VALUES (?1, ?2, ?3, 'running', ?4, ?5)",
            rusqlite::params![job_id, source_db, now, provenance, note],
        )?;
        Ok(self.core.last_insert_rowid())
    }

    pub fn finish_import_record(
        &mut self,
        import_id: i64,
        status: &str,
        note: Option<&str>,
    ) -> Result<()> {
        self.ensure_no_business_tx("finish_import_record")?;
        let now = self.now_ms();
        let changed = self.core.execute(
            "UPDATE import_records
             SET finished_at_ms = ?1, status = ?2, note = COALESCE(?3, note)
             WHERE id = ?4",
            rusqlite::params![now, status, note, import_id],
        )?;
        if changed == 0 {
            return Err(MemoryError::NotFound(format!("import_record {import_id}")));
        }
        Ok(())
    }

    pub fn lookup_offline_id_map(
        &self,
        source_db: &str,
        item_type: &str,
        member: &str,
        workspace: &str,
        old_id: &str,
    ) -> Result<Option<OfflineIdMapping>> {
        let row: Option<(i64, String)> = self
            .core
            .query_row(
                "SELECT new_internal_id, new_display_id
                 FROM offline_id_map
                 WHERE source_db = ?1 AND item_type = ?2 AND member = ?3 AND workspace = ?4 AND old_id = ?5",
                rusqlite::params![source_db, item_type, member, workspace, old_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row.map(|(new_internal_id, new_display_id)| OfflineIdMapping {
            source_db: source_db.to_string(),
            item_type: item_type.to_string(),
            member: member.to_string(),
            workspace: workspace.to_string(),
            old_id: old_id.to_string(),
            new_internal_id,
            new_display_id,
            already_mapped: true,
        }))
    }

}

fn map_transcript(row: &rusqlite::Row<'_>) -> rusqlite::Result<TranscriptEntry> {
    let origin_raw: Option<String> = row.get(6)?;
    let origin = match origin_raw {
        Some(s) => Some(UtteranceOrigin::parse(&s).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                6,
                rusqlite::types::Type::Text,
                Box::new(e),
            )
        })?),
        None => None,
    };
    let mode_raw: String = row.get(7)?;
    let capture_mode = CaptureMode::parse(&mode_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            7,
            rusqlite::types::Type::Text,
            Box::new(e),
        )
    })?;
    Ok(TranscriptEntry {
        internal_id: row.get(0)?,
        display_id: row.get(1)?,
        body: row.get(2)?,
        event_time_ms: row.get(3)?,
        created_at_ms: row.get(4)?,
        modified_at_ms: row.get(5)?,
        origin,
        capture_mode,
        source_label: row.get(8)?,
        forgotten: row.get::<_, i64>(9)? != 0,
    })
}
