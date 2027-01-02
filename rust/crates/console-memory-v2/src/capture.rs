//! 正式采集接口的**合成**结构与最小行为（R2 #187 提出的字段要求）。
//!
//! 这不是宿主采集：没有任何日用宿主、旧库或真实会话接入本模块。
//! 它只在隔离合成目录中保存正式采集所需的来源身份字段，并实现以下约束：
//! - 身份键 = 原宿主 / 成员 / 稳定工作区 / 会话 / 原始 UID；不按正文跨会话去重；
//! - 机器信号（machine_injection）不会被记为 user；
//! - 分支 superseded / deleted 以来源状态记录，保留历史行；
//! - 源改写生成新的来源版本并把旧版本标为 superseded；重放同一版本同一内容幂等；
//! - 源截断记录 truncated 状态；
//! - 采集 cursor 只在调用方确认提交（confirm）后前移；
//! - 不把老 raw 重新提炼：本模块不生成任何提炼内容。

use rusqlite::{OptionalExtension, TransactionBehavior};
use sha1::{Digest, Sha1};

use crate::alloc::IssuedId;
use crate::error::{MemoryError, Result};
use crate::phase2::{
    classify_capture_mode, PayloadExclusionKind, UtteranceOrigin,
};
use crate::store::MemoryStore;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceStatus {
    Active,
    Superseded,
    Deleted,
    Truncated,
}

impl SourceStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            SourceStatus::Active => "active",
            SourceStatus::Superseded => "superseded",
            SourceStatus::Deleted => "deleted",
            SourceStatus::Truncated => "truncated",
        }
    }
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "active" => Ok(SourceStatus::Active),
            "superseded" => Ok(SourceStatus::Superseded),
            "deleted" => Ok(SourceStatus::Deleted),
            "truncated" => Ok(SourceStatus::Truncated),
            other => Err(MemoryError::InvalidArgument(format!(
                "unknown source status: {other}"
            ))),
        }
    }
}

/// 正式采集输入。字段对应办公室 #187 对正式采集接口的要求。
#[derive(Debug, Clone)]
pub struct FormalCaptureInput {
    pub body: String,
    pub host: String,
    pub member: String,
    pub workspace: String,
    pub session_id: String,
    pub source_uid: String,
    pub role: String,
    pub sequence: Option<i64>,
    pub source_offset: Option<i64>,
    pub source_version: String,
    pub source_status: SourceStatus,
    pub event_time_ms: Option<i64>,
    pub time_source: Option<String>,
    pub origin: UtteranceOrigin,
    pub freeze_cutoff_ms: Option<i64>,
    pub payload_kind: PayloadExclusionKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormalCaptureOutcome {
    pub transcript_internal_id: i64,
    pub display_id: String,
    pub source_version: String,
    pub source_status: SourceStatus,
    /// 记录下来的角色；机器信号不会被记为 user。
    pub recorded_role: String,
    pub replayed: bool,
    pub superseded_previous: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureCursor {
    pub committed_offset: Option<i64>,
    pub pending_offset: Option<i64>,
}

fn body_hash(body: &str) -> String {
    let mut hex = String::new();
    for b in Sha1::digest(body.as_bytes()) {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

fn require_non_empty(name: &str, value: &str) -> Result<()> {
    if value.trim().is_empty() {
        return Err(MemoryError::InvalidArgument(format!(
            "formal capture requires {name}"
        )));
    }
    Ok(())
}

/// R2 #188：transcript.db 与 core.db 之间的正式采集持久 outbox。
/// 与 transcript 行、来源行在同一个 transcript.db 事务中写入，记录待写入 core.utterance_origin 的来源分类。
/// 只有 core.utterance_origin 已存在时才标记 applied；崩溃后重开或重放按此记录幂等补写。
const FORMAL_OUTBOX_DDL: &str = "CREATE TABLE IF NOT EXISTS formal_capture_outbox (
    transcript_internal_id INTEGER PRIMARY KEY,
    host TEXT NOT NULL,
    member TEXT NOT NULL,
    workspace TEXT NOT NULL,
    session_id TEXT NOT NULL,
    origin_classification TEXT NOT NULL,
    source_label TEXT,
    status TEXT NOT NULL CHECK (status IN ('pending','applied')),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
)";

struct StoredFormalSource {
    transcript_internal_id: i64,
    display_id: String,
    body_hash: String,
    source_status: String,
    role: String,
    sequence: Option<i64>,
    source_offset: Option<i64>,
    event_time_ms: Option<i64>,
    time_source: Option<String>,
}

fn opt_i64(v: Option<i64>) -> String {
    v.map(|x| x.to_string()).unwrap_or_else(|| "none".into())
}

impl MemoryStore {
    fn ensure_formal_outbox_table(&self) -> Result<()> {
        self.transcript.execute_batch(FORMAL_OUTBOX_DDL)?;
        Ok(())
    }

    fn origin_count(&self, transcript_internal_id: i64) -> Result<i64> {
        Ok(self.core.query_row(
            "SELECT count(*) FROM utterance_origin WHERE transcript_internal_id = ?1",
            [transcript_internal_id],
            |r| r.get(0),
        )?)
    }

    fn stored_origin(&self, transcript_internal_id: i64) -> Result<Option<String>> {
        Ok(self
            .core
            .query_row(
                "SELECT classification FROM utterance_origin WHERE transcript_internal_id = ?1
                 ORDER BY id LIMIT 1",
                [transcript_internal_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// 幂等补写一条正式采集的 core.utterance_origin。
    /// 来源分类只取自持久记录：outbox 中的分类，或 transcript_entries 中随原话一起提交的分类；
    /// 两者都缺失时不补写、不猜测，返回 false（provenance 仍不完整）。
    fn complete_formal_origin(&mut self, transcript_internal_id: i64) -> Result<bool> {
        self.ensure_formal_outbox_table()?;
        if self.origin_count(transcript_internal_id)? == 0 {
            let from_outbox: Option<(String, Option<String>, i64)> = self
                .transcript
                .query_row(
                    "SELECT origin_classification, source_label, created_at_ms
                     FROM formal_capture_outbox WHERE transcript_internal_id = ?1",
                    [transcript_internal_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let payload = match from_outbox {
                Some(p) => Some(p),
                None => {
                    let row: Option<(Option<String>, Option<String>, Option<i64>)> = self
                        .transcript
                        .query_row(
                            "SELECT origin_classification, source_label, created_at_ms
                             FROM transcript_entries WHERE internal_id = ?1",
                            [transcript_internal_id],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                        )
                        .optional()?;
                    match row {
                        Some((Some(origin), label, created)) => {
                            Some((origin, label, created.unwrap_or_else(|| self.now_ms())))
                        }
                        _ => None,
                    }
                }
            };
            let Some((origin, label, recorded_at)) = payload else {
                return Ok(false);
            };
            UtteranceOrigin::parse(&origin)?;
            self.core.execute(
                "INSERT INTO utterance_origin (
                     transcript_internal_id, classification, source_label, recorded_at_ms
                 )
                 SELECT ?1, ?2, ?3, ?4
                 WHERE NOT EXISTS (
                     SELECT 1 FROM utterance_origin WHERE transcript_internal_id = ?1
                 )",
                rusqlite::params![transcript_internal_id, origin, label, recorded_at],
            )?;
        }
        let now = self.now_ms();
        self.transcript.execute(
            "UPDATE formal_capture_outbox SET status = 'applied', updated_at_ms = ?1
             WHERE transcript_internal_id = ?2 AND status <> 'applied'",
            rusqlite::params![now, transcript_internal_id],
        )?;
        Ok(self.origin_count(transcript_internal_id)? > 0)
    }

    /// 恢复所有 provenance 不完整的正式采集（重开时调用，也可由重放/确认路径调用）。
    /// 返回仍不完整的条数。
    pub(crate) fn reconcile_formal_capture_provenance(&mut self) -> Result<usize> {
        self.ensure_formal_outbox_table()?;
        let ids: Vec<i64> = {
            let mut stmt = self.transcript.prepare(
                "SELECT transcript_internal_id FROM formal_capture_sources
                 ORDER BY transcript_internal_id",
            )?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            out
        };
        let mut incomplete = 0usize;
        for id in ids {
            if !self.complete_formal_origin(id)? {
                incomplete += 1;
            }
        }
        Ok(incomplete)
    }

    /// 该 cursor 范围内 provenance 不完整（缺 core.utterance_origin）的正式采集条数。
    fn incomplete_formal_provenance_for_cursor(
        &self,
        host: &str,
        member: &str,
        workspace: &str,
        session_id: &str,
    ) -> Result<usize> {
        let ids: Vec<i64> = {
            let mut stmt = self.transcript.prepare(
                "SELECT transcript_internal_id FROM formal_capture_sources
                 WHERE host = ?1 AND member = ?2 AND workspace = ?3 AND session_id = ?4",
            )?;
            let rows = stmt.query_map(rusqlite::params![host, member, workspace, session_id], |r| {
                r.get(0)
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            out
        };
        let mut incomplete = 0usize;
        for id in ids {
            if self.origin_count(id)? == 0 {
                incomplete += 1;
            }
        }
        Ok(incomplete)
    }

    /// 合成正式采集：按来源身份键幂等；返回后 cursor 仍停留在 pending，需 confirm 才前移。
    ///
    /// 跨库顺序（R2 #188）：
    /// 1. transcript.db 单事务写入 transcript_entries、formal_capture_sources 与 formal_capture_outbox(pending)；
    /// 2. core.db 写入 utterance_origin；
    /// 3. outbox 标记 applied；
    /// 4. 只有 provenance 完整时才推进 pending cursor。
    /// 第 1 步之后任一步失败，重开或重放会按 outbox 幂等补写 utterance_origin；补写不成功时重放返回错误。
    pub fn capture_formal_synthetic(
        &mut self,
        input: &FormalCaptureInput,
    ) -> Result<FormalCaptureOutcome> {
        self.ensure_no_business_tx("capture_formal_synthetic")?;
        self.ensure_content_reads_allowed()?;
        crate::phase2::ensure_payload_allowed(input.payload_kind)?;
        require_non_empty("host", &input.host)?;
        require_non_empty("member", &input.member)?;
        require_non_empty("workspace", &input.workspace)?;
        require_non_empty("session_id", &input.session_id)?;
        require_non_empty("source_uid", &input.source_uid)?;
        require_non_empty("source_version", &input.source_version)?;
        let event_time = input.event_time_ms.ok_or_else(|| {
            MemoryError::InvalidArgument(
                "formal capture requires event_time_ms with a time source; time is not fabricated"
                    .into(),
            )
        })?;
        // R2 #188：event_time 存在但 time_source 缺失或为空时拒绝，不暗补时间来源。
        let time_source = input
            .time_source
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                MemoryError::InvalidArgument(
                    "formal capture requires an explicit time_source for event_time_ms; a missing time source is not filled in"
                        .into(),
                )
            })?
            .to_string();
        let capture_mode = classify_capture_mode(event_time, input.freeze_cutoff_ms)?;
        // A proven machine signal or unresolved origin is raw evidence, never
        // an active extraction candidate; preserve exact body for explicit search.
        let capture_mode = if matches!(input.origin, UtteranceOrigin::MachineInjection | UtteranceOrigin::UnknownPurpose) {
            crate::phase2::CaptureMode::Raw
        } else { capture_mode };
        let recorded_role = if input.origin == UtteranceOrigin::MachineInjection
            && input.role.eq_ignore_ascii_case("user")
        {
            "machine".to_string()
        } else {
            input.role.clone()
        };
        let hash = body_hash(&input.body);
        self.ensure_formal_outbox_table()?;

        // 重放：同一身份键 + 同一来源版本。
        let existing: Option<StoredFormalSource> = self
            .transcript
            .query_row(
                "SELECT transcript_internal_id, display_id, body_hash, source_status, role,
                        sequence, source_offset, event_time_ms, time_source
                 FROM formal_capture_sources
                 WHERE host = ?1 AND member = ?2 AND workspace = ?3 AND session_id = ?4
                   AND source_uid = ?5 AND source_version = ?6",
                rusqlite::params![
                    input.host,
                    input.member,
                    input.workspace,
                    input.session_id,
                    input.source_uid,
                    input.source_version
                ],
                |r| {
                    Ok(StoredFormalSource {
                        transcript_internal_id: r.get(0)?,
                        display_id: r.get(1)?,
                        body_hash: r.get(2)?,
                        source_status: r.get(3)?,
                        role: r.get(4)?,
                        sequence: r.get(5)?,
                        source_offset: r.get(6)?,
                        event_time_ms: r.get(7)?,
                        time_source: r.get(8)?,
                    })
                },
            )
            .optional()?;
        if let Some(prev) = existing {
            let id = prev.transcript_internal_id;
            if prev.body_hash != hash {
                return Err(MemoryError::Conflict(format!(
                    "source {} version {} replayed with different content; explicit conflict",
                    input.source_uid, input.source_version
                )));
            }
            // R2 #188：同一身份/版本/正文的重放必须核对全部不可变来源字段；
            // 任一不同即显式冲突，不推进 pending cursor，也不改写已存来源证据。
            let mut diffs: Vec<String> = Vec::new();
            if prev.role != recorded_role {
                diffs.push(format!("role {} -> {}", prev.role, recorded_role));
            }
            if prev.sequence != input.sequence {
                diffs.push(format!(
                    "sequence {} -> {}",
                    opt_i64(prev.sequence),
                    opt_i64(input.sequence)
                ));
            }
            if prev.source_offset != input.source_offset {
                diffs.push(format!(
                    "source_offset {} -> {}",
                    opt_i64(prev.source_offset),
                    opt_i64(input.source_offset)
                ));
            }
            if prev.event_time_ms != Some(event_time) {
                diffs.push(format!(
                    "event_time_ms {} -> {}",
                    opt_i64(prev.event_time_ms),
                    event_time
                ));
            }
            if prev.time_source.as_deref() != Some(time_source.as_str()) {
                diffs.push(format!(
                    "time_source {} -> {}",
                    prev.time_source.as_deref().unwrap_or("none"),
                    time_source
                ));
            }
            if !diffs.is_empty() {
                return Err(MemoryError::Conflict(format!(
                    "source {} version {} replayed with changed immutable source fields ({}); explicit conflict, pending cursor unchanged",
                    input.source_uid,
                    input.source_version,
                    diffs.join(", ")
                )));
            }
            // 上次在 transcript 提交后、utterance_origin 写入前中断：先按 outbox 补写。
            if !self.complete_formal_origin(id)? {
                return Err(MemoryError::Conflict(format!(
                    "formal capture {id} has incomplete origin provenance that cannot be recovered; replay is not acknowledged"
                )));
            }
            if let Some(stored) = self.stored_origin(id)? {
                if stored != input.origin.as_str() {
                    return Err(MemoryError::Conflict(format!(
                        "source {} version {} replayed with changed immutable source fields (origin {} -> {}); explicit conflict, pending cursor unchanged",
                        input.source_uid,
                        input.source_version,
                        stored,
                        input.origin.as_str()
                    )));
                }
            }
            if input.source_status != SourceStatus::Active {
                self.transcript.execute(
                    "UPDATE formal_capture_sources SET source_status = ?1
                     WHERE transcript_internal_id = ?2",
                    rusqlite::params![input.source_status.as_str(), id],
                )?;
            }
            self.note_pending_cursor(input)?;
            return Ok(FormalCaptureOutcome {
                transcript_internal_id: id,
                display_id: prev.display_id,
                source_version: input.source_version.clone(),
                source_status: if input.source_status != SourceStatus::Active {
                    input.source_status
                } else {
                    SourceStatus::parse(&prev.source_status)?
                },
                recorded_role,
                replayed: true,
                superseded_previous: 0,
            });
        }

        self.ensure_allocator()?;
        let issued: IssuedId = self.allocate(crate::alloc::Prefix::Tx)?;
        let now = self.now_ms();
        let source_label = format!("{}:{}", input.host, input.session_id);
        let ttx = self
            .transcript
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ttx.execute(
            "INSERT INTO transcript_entries (
                internal_id, display_id, body, event_time_ms, created_at_ms, modified_at_ms,
                origin_classification, capture_mode, source_label, forgotten
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6, ?7, ?8, 0)",
            rusqlite::params![
                issued.internal_id,
                issued.display_id,
                input.body,
                event_time,
                now,
                input.origin.as_str(),
                capture_mode.as_str(),
                source_label
            ],
        )?;
        // 源改写：同一身份键的旧版本标为 superseded，历史行保留。
        let superseded = ttx.execute(
            "UPDATE formal_capture_sources SET source_status = 'superseded'
             WHERE host = ?1 AND member = ?2 AND workspace = ?3 AND session_id = ?4
               AND source_uid = ?5 AND source_status = 'active'",
            rusqlite::params![
                input.host,
                input.member,
                input.workspace,
                input.session_id,
                input.source_uid
            ],
        )?;
        ttx.execute(
            "INSERT INTO formal_capture_sources (
                transcript_internal_id, display_id, host, member, workspace, session_id, source_uid,
                role, sequence, source_offset, source_version, source_status, event_time_ms,
                time_source, body_hash, recorded_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            rusqlite::params![
                issued.internal_id,
                issued.display_id,
                input.host,
                input.member,
                input.workspace,
                input.session_id,
                input.source_uid,
                recorded_role,
                input.sequence,
                input.source_offset,
                input.source_version,
                input.source_status.as_str(),
                event_time,
                time_source,
                hash,
                now
            ],
        )?;
        // 持久 outbox：与 transcript 行同一事务提交。
        ttx.execute(
            "INSERT INTO formal_capture_outbox (
                 transcript_internal_id, host, member, workspace, session_id,
                 origin_classification, source_label, status, created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?8)",
            rusqlite::params![
                issued.internal_id,
                input.host,
                input.member,
                input.workspace,
                input.session_id,
                input.origin.as_str(),
                source_label,
                now
            ],
        )?;
        ttx.commit()?;

        let ctx = self
            .core
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ctx.execute(
            "INSERT INTO utterance_origin (
                 transcript_internal_id, classification, source_label, recorded_at_ms
             )
             SELECT ?1, ?2, ?3, ?4
             WHERE NOT EXISTS (
                 SELECT 1 FROM utterance_origin WHERE transcript_internal_id = ?1
             )",
            rusqlite::params![
                issued.internal_id,
                input.origin.as_str(),
                source_label,
                now
            ],
        )?;
        ctx.commit()?;
        if !self.complete_formal_origin(issued.internal_id)? {
            return Err(MemoryError::Conflict(format!(
                "formal capture {} origin provenance incomplete after commit",
                issued.internal_id
            )));
        }

        self.note_pending_cursor(input)?;
        Ok(FormalCaptureOutcome {
            transcript_internal_id: issued.internal_id,
            display_id: issued.display_id,
            source_version: input.source_version.clone(),
            source_status: input.source_status,
            recorded_role,
            replayed: false,
            superseded_previous: superseded,
        })
    }

    fn note_pending_cursor(&mut self, input: &FormalCaptureInput) -> Result<()> {
        let Some(offset) = input.source_offset else {
            return Ok(());
        };
        let now = self.now_ms();
        self.transcript.execute(
            "INSERT INTO capture_cursors (host, member, workspace, session_id, committed_offset, pending_offset, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6)
             ON CONFLICT(host, member, workspace, session_id) DO UPDATE SET
                pending_offset = CASE
                    WHEN capture_cursors.pending_offset IS NULL OR excluded.pending_offset > capture_cursors.pending_offset
                    THEN excluded.pending_offset ELSE capture_cursors.pending_offset END,
                updated_at_ms = excluded.updated_at_ms",
            rusqlite::params![input.host, input.member, input.workspace, input.session_id, offset, now],
        )?;
        Ok(())
    }

    pub fn capture_cursor(
        &self,
        host: &str,
        member: &str,
        workspace: &str,
        session_id: &str,
    ) -> Result<CaptureCursor> {
        let row: Option<(Option<i64>, Option<i64>)> = self
            .transcript
            .query_row(
                "SELECT committed_offset, pending_offset FROM capture_cursors
                 WHERE host = ?1 AND member = ?2 AND workspace = ?3 AND session_id = ?4",
                rusqlite::params![host, member, workspace, session_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (committed_offset, pending_offset) = row.unwrap_or((None, None));
        Ok(CaptureCursor {
            committed_offset,
            pending_offset,
        })
    }

    /// 只在调用方确认提交后前移 committed cursor；确认位置不能超过已采集的 pending 位置。
    /// R2 #188：先尝试补写未完成的正式采集 provenance；该 cursor 范围内仍有缺 utterance_origin
    /// 的正式采集时拒绝确认。
    pub fn confirm_capture_cursor(
        &mut self,
        host: &str,
        member: &str,
        workspace: &str,
        session_id: &str,
        confirmed_offset: i64,
    ) -> Result<CaptureCursor> {
        self.ensure_no_business_tx("confirm_capture_cursor")?;
        self.ensure_content_reads_allowed()?;
        self.reconcile_formal_capture_provenance()?;
        let incomplete =
            self.incomplete_formal_provenance_for_cursor(host, member, workspace, session_id)?;
        if incomplete > 0 {
            return Err(MemoryError::Conflict(format!(
                "cannot confirm capture cursor: {incomplete} formal capture(s) in this cursor lack origin provenance"
            )));
        }
        let cursor = self.capture_cursor(host, member, workspace, session_id)?;
        let Some(pending) = cursor.pending_offset else {
            return Err(MemoryError::InvalidArgument(
                "no staged capture to confirm for this cursor".into(),
            ));
        };
        if confirmed_offset > pending {
            return Err(MemoryError::InvalidArgument(format!(
                "confirmed offset {confirmed_offset} is beyond staged offset {pending}"
            )));
        }
        if cursor
            .committed_offset
            .map(|c| confirmed_offset < c)
            .unwrap_or(false)
        {
            return Err(MemoryError::InvalidArgument(
                "capture cursor cannot move backwards".into(),
            ));
        }
        self.transcript.execute(
            "UPDATE capture_cursors SET committed_offset = ?1, updated_at_ms = ?2
             WHERE host = ?3 AND member = ?4 AND workspace = ?5 AND session_id = ?6",
            rusqlite::params![
                confirmed_offset,
                self.now_ms(),
                host,
                member,
                workspace,
                session_id
            ],
        )?;
        self.capture_cursor(host, member, workspace, session_id)
    }

    /// 合成读取：列出某来源身份下的采集记录（含 superseded/deleted 历史）。
    pub fn list_formal_capture_sources(
        &self,
        host: &str,
        session_id: &str,
    ) -> Result<Vec<(i64, String, String, String)>> {
        self.ensure_content_reads_allowed()?;
        let mut stmt = self.transcript.prepare(
            "SELECT transcript_internal_id, source_uid, source_version, source_status
             FROM formal_capture_sources WHERE host = ?1 AND session_id = ?2
             ORDER BY transcript_internal_id",
        )?;
        let rows = stmt.query_map(rusqlite::params![host, session_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }
}
