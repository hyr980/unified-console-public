// SPDX-License-Identifier: GPL-3.0-only
//! Read-only support queries for the isolated maintenance service boundary.
use crate::{MemoryStore, Result};
use rusqlite::{params, OptionalExtension};

pub fn commit_objects(store: &MemoryStore, id: i64) -> Result<Vec<i64>> {
    let mut stmt = store.core().prepare(
        "SELECT DISTINCT object_internal_id FROM commit_items WHERE commit_internal_id=?1",
    )?;
    let rows = stmt.query_map([id], |r| r.get(0))?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

pub fn now_ms(store: &MemoryStore) -> i64 {
    store.now_ms()
}

pub fn ensure_readable(store: &MemoryStore) -> Result<()> {
    store.ensure_content_reads_allowed().map(|_| ())
}

pub fn initialize(store: &mut MemoryStore) -> Result<()> {
    ensure_readable(store)?;
    let count: i64 = store.core().query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN
         ('phase4_workspaces','phase4_handover_refs','lane2_maintainer_grants',
          'lane2_session_workspace_bindings','lane2_host_session_bindings')",
        [],
        |r| r.get(0),
    )?;
    if count != 5 {
        crate::lane2_maint::init_lane2_maint(store)?;
        crate::lane2_workspace_chain::init_lane2_workspace_chain(store)?;
        crate::lane2_auto_handover::init_lane2_auto_handover(store)?;
    }
    Ok(())
}

pub fn memory_scope(store: &MemoryStore, id: i64) -> Result<Option<(String, String)>> {
    Ok(store
        .core()
        .query_row(
            "SELECT member, workspace FROM memory_layer_scope WHERE object_internal_id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

#[derive(Debug, Clone)]
pub struct TranscriptSource {
    pub internal_id: i64,
    pub display_id: String,
    pub member: String,
    pub workspace: String,
    pub source_uid: String,
    pub source_version: String,
    pub source_status: String,
}

fn map_source(r: &rusqlite::Row<'_>) -> rusqlite::Result<TranscriptSource> {
    Ok(TranscriptSource {
        internal_id: r.get(0)?,
        display_id: r.get(1)?,
        member: r.get(2)?,
        workspace: r.get(3)?,
        source_uid: r.get(4)?,
        source_version: r.get(5)?,
        source_status: r.get(6)?,
    })
}

const SOURCE_SELECT: &str = "SELECT f.transcript_internal_id, f.display_id, f.member, f.workspace,
 f.source_uid, f.source_version, f.source_status FROM formal_capture_sources f";

pub fn transcript_by_id(store: &MemoryStore, id: i64) -> Result<Option<TranscriptSource>> {
    Ok(store
        .transcript()
        .query_row(
            &format!("{SOURCE_SELECT} WHERE f.transcript_internal_id=?1"),
            [id],
            map_source,
        )
        .optional()?)
}

pub fn transcript_by_display(store: &MemoryStore, id: &str) -> Result<Option<TranscriptSource>> {
    Ok(store
        .transcript()
        .query_row(
            &format!("{SOURCE_SELECT} WHERE f.display_id=?1"),
            [id],
            map_source,
        )
        .optional()?)
}

#[derive(Debug, Clone)]
pub struct Draft {
    pub draft_id: i64,
    pub member: String,
    pub workspace: String,
    pub body: String,
}

pub fn draft(store: &MemoryStore, id: i64) -> Result<Option<Draft>> {
    Ok(store
        .core()
        .query_row(
            "SELECT draft_id, member, workspace, body FROM lane2_episodic_drafts WHERE draft_id=?1",
            [id],
            |r| {
                Ok(Draft {
                    draft_id: r.get(0)?,
                    member: r.get(1)?,
                    workspace: r.get(2)?,
                    body: r.get(3)?,
                })
            },
        )
        .optional()?)
}

#[derive(Debug, Clone)]
pub struct LeaseOwner {
    pub grant_id: String,
    pub member: String,
    pub session_id: String,
    pub fencing_token: i64,
}

pub fn lease_owner(store: &MemoryStore, lease_id: &str) -> Result<Option<LeaseOwner>> {
    Ok(store
        .core()
        .query_row(
            "SELECT grant_id, holder_member, holder_session_id, fencing_token
             FROM lane2_maint_leases WHERE lease_id=?1",
            [lease_id],
            |r| {
                Ok(LeaseOwner {
                    grant_id: r.get(0)?,
                    member: r.get(1)?,
                    session_id: r.get(2)?,
                    fencing_token: r.get(3)?,
                })
            },
        )
        .optional()?)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedBatch {
    pub grant_id: String,
    pub member: String,
    pub session_id: String,
    pub bucket_member: String,
    pub bucket_workspace: String,
    pub task_kind: String,
    pub decision_kind: String,
    pub reason: String,
    pub evidence_refs: String,
    pub item_count: i64,
}

pub fn completed_batch(store: &MemoryStore, batch_id: &str) -> Result<Option<CompletedBatch>> {
    Ok(store
        .core()
        .query_row(
            "SELECT grant_id, actor_member, actor_session_id, bucket_member, bucket_workspace,
                    task_kind, decision_kind, reason, evidence_refs, item_count
             FROM lane2_maint_batches WHERE batch_id=?1 AND status='completed'",
            [batch_id],
            |r| {
                Ok(CompletedBatch {
                    grant_id: r.get(0)?,
                    member: r.get(1)?,
                    session_id: r.get(2)?,
                    bucket_member: r.get(3)?,
                    bucket_workspace: r.get(4)?,
                    task_kind: r.get(5)?,
                    decision_kind: r.get(6)?,
                    reason: r.get(7)?,
                    evidence_refs: r.get(8)?,
                    item_count: r.get(9)?,
                })
            },
        )
        .optional()?)
}

pub fn commit_display_id(store: &MemoryStore, id: i64) -> Result<Option<String>> {
    Ok(store
        .core()
        .query_row(
            "SELECT display_id FROM commits WHERE internal_id=?1",
            [id],
            |r| r.get(0),
        )
        .optional()?)
}

pub fn commit_internal_id(store: &MemoryStore, id: &str) -> Result<Option<i64>> {
    Ok(store
        .core()
        .query_row(
            "SELECT internal_id FROM commits WHERE display_id=?1",
            [id],
            |r| r.get(0),
        )
        .optional()?)
}

pub fn handover_available(store: &MemoryStore, handover_id: i64, version_id: i64) -> Result<bool> {
    ensure_readable(store)?;
    let Some(o) = store.get_object(handover_id)? else {
        return Ok(false);
    };
    if o.deleted || o.forgotten || o.body.is_none() {
        return Ok(false);
    }
    let redacted: bool = store.core().query_row(
        "SELECT EXISTS(SELECT 1 FROM phase4_redacted_handovers WHERE handover_id=?1)",
        [handover_id],
        |r| r.get(0),
    )?;
    if redacted {
        return Ok(false);
    }
    let mut stmt = store
        .core()
        .prepare("SELECT object_id FROM phase4_handover_refs WHERE handover_id=?1")?;
    let refs = stmt
        .query_map([handover_id], |r| r.get::<_, i64>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for id in refs {
        if store.is_forgotten(id)? {
            return Ok(false);
        }
    }
    Ok(store
        .get_version(version_id)?
        .map(|v| v.object_internal_id == handover_id && v.body.is_some())
        .unwrap_or(false))
}

pub fn transcript_ref_memories(store: &MemoryStore, source_uid: &str) -> Result<Vec<i64>> {
    let mut stmt = store.core().prepare(
        "SELECT DISTINCT memory_internal_id FROM lane2_memory_transcript_refs WHERE source_uid=?1",
    )?;
    let rows = stmt.query_map(params![source_uid], |r| r.get(0))?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}
