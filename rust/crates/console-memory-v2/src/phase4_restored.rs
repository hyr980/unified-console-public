// SPDX-License-Identifier: GPL-3.0-only
//! 恢复整合前 lane2 的维护、工作区成员与工具分发能力，按 R2 #160 调整交接为工作区内互读。
use rusqlite::{params, OptionalExtension};
use std::collections::HashSet;

use super::{normalize_abs_path, RecallCurrentRequest, RecallCurrentResult, WorkHandover, Workspace};
use crate::alloc::Prefix;
use crate::error::{MemoryError, Result};
use crate::phase3::{MemoryLayer, Temperature};
use crate::recall_ext::RecallPolicy;
use crate::store::{
    BatchOp, CommitOutcome, ContentObject, ForgetAuthorization, MemoryStore, SourceInput,
    UndoOutcome, WriteContext,
};

pub const PHASE4_RESTORED_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS phase4_handover_refs (
 handover_id INTEGER NOT NULL,
 object_id INTEGER NOT NULL,
 recorded_version_id INTEGER,
 recorded_revision INTEGER NOT NULL,
 PRIMARY KEY(handover_id, object_id)
);
CREATE INDEX IF NOT EXISTS phase4_handover_refs_object ON phase4_handover_refs(object_id);
CREATE TABLE IF NOT EXISTS phase4_redacted_handovers (
 handover_id INTEGER PRIMARY KEY,
 redacted_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS phase4_intents (
 id INTEGER PRIMARY KEY AUTOINCREMENT,
 kind TEXT NOT NULL CHECK(kind IN ('workspace','memory','handover','update','undo')),
 actor TEXT NOT NULL,
 workspace_id INTEGER,
 recipient TEXT,
 object_id INTEGER,
 expected_revision INTEGER,
 commit_id INTEGER,
 abs_path TEXT
);
CREATE TABLE IF NOT EXISTS phase4_intent_refs (
 intent_id INTEGER NOT NULL,
 object_id INTEGER NOT NULL,
 recorded_version_id INTEGER,
 recorded_revision INTEGER NOT NULL,
 PRIMARY KEY(intent_id, object_id)
);

CREATE TRIGGER IF NOT EXISTS phase4_r2_apply_intent
AFTER INSERT ON sources
WHEN NEW.source_kind = 'phase4-intent'
BEGIN
 SELECT RAISE(ABORT, 'phase4 conflict: missing intent')
 WHERE NOT EXISTS (SELECT 1 FROM phase4_intents WHERE CAST(id AS TEXT)=NEW.source_ref);

 SELECT RAISE(ABORT, 'phase4 conflict: workspace access changed')
 WHERE EXISTS (
   SELECT 1 FROM phase4_intents i
   LEFT JOIN phase4_workspaces w ON w.workspace_id=i.workspace_id
   LEFT JOIN content_objects o ON o.internal_id=w.workspace_id
   WHERE CAST(i.id AS TEXT)=NEW.source_ref AND i.kind <> 'workspace'
   AND (w.workspace_id IS NULL OR w.archived<>0 OR o.internal_id IS NULL
        OR o.deleted<>0 OR o.forgotten<>0
        OR NOT EXISTS (SELECT 1 FROM phase4_workspace_members m
                       WHERE m.workspace_id=i.workspace_id AND m.member=i.actor))
 );

 SELECT RAISE(ABORT, 'phase4 forbidden: only the author may update a work handover')
 WHERE EXISTS (
   SELECT 1 FROM phase4_intents i
   JOIN content_objects o ON o.internal_id=i.object_id
   WHERE CAST(i.id AS TEXT)=NEW.source_ref AND i.kind='update' AND o.prefix='HO'
   AND NOT EXISTS (
     SELECT 1 FROM phase4_work_handovers h
     WHERE h.handover_id=i.object_id AND h.member=i.actor AND h.workspace_id=i.workspace_id
       AND NOT EXISTS (SELECT 1 FROM phase4_redacted_handovers r WHERE r.handover_id=h.handover_id)
   )
 );

 SELECT RAISE(ABORT, 'phase4 forbidden: only the owner may update a workspace')
 WHERE EXISTS (
   SELECT 1 FROM phase4_intents i
   JOIN content_objects o ON o.internal_id=i.object_id
   JOIN phase4_workspaces w ON w.workspace_id=o.internal_id
   WHERE CAST(i.id AS TEXT)=NEW.source_ref AND i.kind='update' AND o.prefix='WS'
   AND (w.owner<>i.actor OR w.workspace_id<>i.workspace_id)
 );

 SELECT RAISE(ABORT, 'phase4 conflict: revision changed')
 WHERE EXISTS (
   SELECT 1 FROM phase4_intents i
   JOIN content_objects o ON o.internal_id=NEW.object_internal_id
   WHERE CAST(i.id AS TEXT)=NEW.source_ref AND i.kind='update'
   AND (i.object_id<>o.internal_id OR o.content_revision<>i.expected_revision+1
        OR o.forgotten<>0 OR o.deleted<>0)
 );

 SELECT RAISE(ABORT, 'phase4 conflict: memory scope changed')
 WHERE EXISTS (
   SELECT 1 FROM phase4_intents i
   JOIN content_objects o ON o.internal_id=i.object_id
   JOIN phase4_workspaces w ON w.workspace_id=i.workspace_id
   WHERE CAST(i.id AS TEXT)=NEW.source_ref AND i.kind='update'
   AND o.prefix NOT IN ('WS','HO')
   AND NOT EXISTS (
      SELECT 1 FROM memory_layer_scope s
      WHERE s.object_internal_id=o.internal_id AND s.member=i.actor
        AND s.workspace IN (w.scope_key,w.abs_path)
   )
 );

 SELECT RAISE(ABORT, 'phase4 conflict: referenced memory changed')
 WHERE EXISTS (
   SELECT 1 FROM phase4_intents i
   JOIN phase4_intent_refs r ON r.intent_id=i.id
   JOIN phase4_workspaces w ON w.workspace_id=i.workspace_id
   LEFT JOIN content_objects o ON o.internal_id=r.object_id
   LEFT JOIN memory_layer_scope s ON s.object_internal_id=r.object_id
   WHERE CAST(i.id AS TEXT)=NEW.source_ref
   AND (o.internal_id IS NULL OR o.deleted<>0 OR o.forgotten<>0 OR o.body IS NULL
        OR o.content_revision<>r.recorded_revision
        OR s.object_internal_id IS NULL OR s.member<>i.actor
        OR s.workspace NOT IN (w.scope_key,w.abs_path))
 );

 INSERT INTO phase4_workspaces(workspace_id,scope_key,abs_path,display_name,owner,created_at_ms,updated_at_ms)
 SELECT o.internal_id,o.display_id,i.abs_path,o.body,i.actor,NEW.created_at_ms,NEW.created_at_ms
 FROM phase4_intents i JOIN content_objects o ON o.internal_id=NEW.object_internal_id
 WHERE CAST(i.id AS TEXT)=NEW.source_ref AND i.kind='workspace';

 INSERT INTO phase4_workspace_members(workspace_id,member,added_at_ms)
 SELECT NEW.object_internal_id,i.actor,NEW.created_at_ms
 FROM phase4_intents i
 WHERE CAST(i.id AS TEXT)=NEW.source_ref AND i.kind='workspace';

 UPDATE phase4_workspaces
 SET display_name=(SELECT body FROM content_objects WHERE internal_id=NEW.object_internal_id),
     updated_at_ms=NEW.created_at_ms
 WHERE workspace_id=NEW.object_internal_id
   AND EXISTS (SELECT 1 FROM phase4_intents i
               WHERE CAST(i.id AS TEXT)=NEW.source_ref AND i.kind='update');

 INSERT INTO memory_layer_scope(object_internal_id,layer,member,workspace,updated_at_ms)
 SELECT o.internal_id,
   CASE o.prefix WHEN 'PM' THEN 'permanent' WHEN 'ST' THEN 'short_term'
     WHEN 'LT' THEN 'long_term' WHEN 'EP' THEN 'episodic'
     WHEN 'EV' THEN 'event' WHEN 'TP' THEN 'topic' END,
   i.actor,w.scope_key,NEW.created_at_ms
 FROM phase4_intents i
 JOIN content_objects o ON o.internal_id=NEW.object_internal_id
 JOIN phase4_workspaces w ON w.workspace_id=i.workspace_id
 WHERE CAST(i.id AS TEXT)=NEW.source_ref AND i.kind='memory';

 INSERT INTO phase4_work_handovers(handover_id,workspace_id,member,created_at_ms)
 SELECT NEW.object_internal_id,i.workspace_id,i.actor,NEW.created_at_ms
 FROM phase4_intents i
 WHERE CAST(i.id AS TEXT)=NEW.source_ref AND i.kind='handover';

 INSERT INTO phase4_handover_refs(handover_id,object_id,recorded_version_id,recorded_revision)
 SELECT NEW.object_internal_id,r.object_id,r.recorded_version_id,r.recorded_revision
 FROM phase4_intents i JOIN phase4_intent_refs r ON r.intent_id=i.id
 WHERE CAST(i.id AS TEXT)=NEW.source_ref AND i.kind='handover';

 INSERT INTO phase4_audit(workspace_id,object_id,actor,action,created_at_ms)
 SELECT CASE WHEN i.kind='workspace' THEN NEW.object_internal_id ELSE i.workspace_id END,
        NEW.object_internal_id,i.actor,
        CASE i.kind WHEN 'workspace' THEN 'register_workspace'
                    WHEN 'handover' THEN 'publish_handover'
                    ELSE i.kind END,
        NEW.created_at_ms
 FROM phase4_intents i WHERE CAST(i.id AS TEXT)=NEW.source_ref;

 DELETE FROM phase4_intent_refs
 WHERE intent_id IN (SELECT id FROM phase4_intents WHERE CAST(id AS TEXT)=NEW.source_ref);
 DELETE FROM phase4_intents WHERE CAST(id AS TEXT)=NEW.source_ref;
END;

-- 被引用内容彻底遗忘时，交接说明可能包含派生正文，保守地一并清除。
CREATE TRIGGER IF NOT EXISTS phase4_r2_forget_dependents
AFTER INSERT ON forget_records
BEGIN
 UPDATE content_objects
 SET body=NULL, content_revision=content_revision+1, modified_at_ms=NEW.forgotten_at_ms
 WHERE internal_id IN (
   SELECT r.handover_id FROM phase4_handover_refs r
   WHERE r.object_id=NEW.object_internal_id
     AND NOT EXISTS (SELECT 1 FROM phase4_redacted_handovers x WHERE x.handover_id=r.handover_id)
 );
 UPDATE versions SET body=NULL
 WHERE object_internal_id IN (
   SELECT handover_id FROM phase4_handover_refs WHERE object_id=NEW.object_internal_id
 );
 UPDATE commit_items SET previous_body=NULL
 WHERE object_internal_id IN (
   SELECT handover_id FROM phase4_handover_refs WHERE object_id=NEW.object_internal_id
 );
 INSERT OR IGNORE INTO phase4_redacted_handovers(handover_id,redacted_at_ms)
 SELECT handover_id,NEW.forgotten_at_ms FROM phase4_handover_refs
 WHERE object_id=NEW.object_internal_id;
END;

CREATE TRIGGER IF NOT EXISTS phase4_r2_block_redacted_body
BEFORE UPDATE OF body ON content_objects
WHEN NEW.body IS NOT NULL AND EXISTS (
 SELECT 1 FROM phase4_redacted_handovers WHERE handover_id=NEW.internal_id
)
BEGIN
 SELECT RAISE(ABORT, 'phase4 forbidden: redacted handover');
END;

CREATE TRIGGER IF NOT EXISTS phase4_r2_block_redacted_version
BEFORE INSERT ON versions
WHEN NEW.body IS NOT NULL AND EXISTS (
 SELECT 1 FROM phase4_redacted_handovers WHERE handover_id=NEW.object_internal_id
)
BEGIN
 SELECT RAISE(ABORT, 'phase4 forbidden: redacted handover');
END;
"#;

#[derive(Debug, Clone)]
pub struct MemoryReference {
    pub object_internal_id: i64,
    pub recorded_version_internal_id: Option<i64>,
    pub recorded_revision: i64,
    pub current: Option<CurrentMemory>,
    pub status: ReferenceStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceStatus {
    Current,
    Changed,
    Unavailable,
    Forgotten,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CurrentMemory {
    pub internal_id: i64,
    pub display_id: String,
    pub layer: MemoryLayer,
    pub body: String,
    pub version_internal_id: Option<i64>,
    pub content_revision: i64,
    pub member: String,
    pub workspace: String,
    pub heat: f64,
    pub temperature: Option<Temperature>,
    pub modified_at_ms: i64,
}

/// 工作区内发布的工作交接，可附带引用；没有接收人和接受流程。
#[derive(Debug, Clone)]
pub struct HandoverInput {
    pub workspace_internal_id: i64,
    pub note: String,
    pub memory_ids: Vec<i64>,
}

#[derive(Debug, Clone)]
pub struct HandoverView {
    pub internal_id: i64,
    pub display_id: String,
    pub workspace_internal_id: i64,
    pub workspace_display_id: String,
    pub sender: String,
    pub note: Option<String>,
    pub redacted: bool,
    pub content_revision: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub memories: Vec<MemoryReference>,
}


#[derive(Debug, Clone)]
pub enum MaintenanceAction {
    Update(String),
    RestoreVersion(i64),
    Trash,
    RestoreFromTrash,
    SetHeat(f64),
    Promote(Prefix),
    UndoCommit(i64),
    Forget(ForgetAuthorization),
}

#[derive(Debug, Clone)]
pub struct MaintenanceRequest {
    pub workspace_internal_id: i64,
    pub object_internal_id: i64,
    pub expected_revision: i64,
    pub action: MaintenanceAction,
}

#[derive(Debug, Clone)]
pub enum MaintenanceOutcome {
    Applied {
        object_internal_id: i64,
        commit_internal_id: Option<i64>,
    },
    Undo(UndoOutcome),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaintenanceInspection {
    pub core_integrity_ok: bool,
    pub transcript_integrity_ok: bool,
    pub pending_cross_db: i64,
    pub orphan_layer_scopes: i64,
    pub stale_layer_scopes: i64,
    pub dependent_handovers_needing_redaction: i64,
    pub interrupted_maintenance_runs: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaintenanceRun {
    pub id: i64,
    pub actor: String,
    pub status: String,
    pub started_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    pub applied: i64,
    pub remaining_pending: i64,
    pub error_kind: Option<String>,
}
fn invalid(s: &str) -> MemoryError {
    MemoryError::InvalidArgument(s.into())
}
fn forbidden(s: &str) -> MemoryError {
    MemoryError::Forbidden(s.into())
}
fn conflict(s: &str) -> MemoryError {
    MemoryError::Conflict(s.into())
}

fn actor_ok(actor: &str) -> Result<()> {
    if actor.trim().is_empty() || actor.trim() != actor {
        return Err(invalid(
            "member must be nonempty and have no surrounding whitespace",
        ));
    }
    Ok(())
}

fn text_ok(text: &str) -> Result<()> {
    if text.trim().is_empty() {
        Err(invalid("content must not be empty"))
    } else {
        Ok(())
    }
}

fn map_trigger_error(e: MemoryError) -> MemoryError {
    let s = e.to_string();
    if s.contains("phase4 conflict:") {
        MemoryError::Conflict(s)
    } else if s.contains("phase4 forbidden:") {
        MemoryError::Forbidden(s)
    } else {
        e
    }
}

pub(super) struct Intent<'a> {
    kind: &'a str,
    actor: &'a str,
    workspace: Option<i64>,
    abs_path: Option<&'a str>,
    object: Option<i64>,
    revision: Option<i64>,
}

fn layer_of(o: &ContentObject) -> Option<MemoryLayer> {
    MemoryLayer::from_prefix(o.prefix)
}
impl MemoryStore {
    fn p4_ready(&self) -> Result<()> {
        self.ensure_content_reads_allowed()?;
        let exists: bool = self.core.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='phase4_workspaces')",
            [], |r| r.get(0),
        )?;
        if !exists {
            return Err(invalid(
                "phase 4 is not initialized; call init_phase4 first",
            ));
        }
        Ok(())
    }

    fn p4_tx<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.ensure_no_business_tx("phase4")?;
        self.begin_business()?;
        let result = f(self).and_then(|v| {
            self.commit_business()?;
            Ok(v)
        });
        let result = match result {
            Ok(v) => Ok(v),
            Err(e) => {
                if self.core.is_autocommit() {
                    return Err(e);
                }
                match self.rollback_business() {
                    Ok(()) => Err(e),
                    Err(rb) => Err(MemoryError::Conflict(format!("{e}; rollback failed: {rb}"))),
                }
            }
        };
        self.invalidate_object_cache();
        result
    }

    fn p4_audit(
        &mut self,
        workspace: Option<i64>,
        object: Option<i64>,
        actor: &str,
        action: &str,
    ) -> Result<()> {
        self.core.execute(
            "INSERT INTO phase4_audit(workspace_id,object_id,actor,action,created_at_ms) VALUES (?1,?2,?3,?4,?5)",
            params![workspace, object, actor, action, self.now_ms()],
        )?;
        Ok(())
    }

    fn p4_forgotten(&self, id: i64) -> Result<bool> {
        Ok(self.is_forgotten(id)? || self.is_forgotten_in_anchor(id)?)
    }

    fn p4_object(&self, id: i64) -> Result<ContentObject> {
        let o = self
            .get_object(id)?
            .ok_or_else(|| MemoryError::NotFound(format!("object {id}")))?;
        if o.forgotten || self.p4_forgotten(id)? {
            return Err(forbidden("object was permanently forgotten"));
        }
        Ok(o)
    }

    fn p4_scope(&self, id: i64) -> Result<Option<(String, String)>> {
        Ok(self
            .core
            .query_row(
                "SELECT member,workspace FROM memory_layer_scope WHERE object_internal_id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    pub(super) fn p4_workspace(&self, actor: &str, id: i64, write: bool) -> Result<Workspace> {
        actor_ok(actor)?;
        self.p4_ready()?;
        let exists: bool = self.core.query_row(
            "SELECT EXISTS(SELECT 1 FROM phase4_workspaces WHERE workspace_id=?1)",
            [id], |r| r.get(0),
        )?;
        if !exists {
            return Err(MemoryError::NotFound(format!("workspace {id}")));
        }
        let member: bool = self.core.query_row(
            "SELECT EXISTS(SELECT 1 FROM phase4_workspace_members WHERE workspace_id=?1 AND member=?2)",
            params![id, actor], |r| r.get(0),
        )?;
        if !member {
            return Err(forbidden("member has no access to this workspace"));
        }
        let o = self.p4_object(id)?;
        if o.deleted || o.prefix != Prefix::Ws {
            return Err(conflict("workspace is unavailable"));
        }
        let w = self.load_workspace(id)?;
        if write && w.archived {
            return Err(conflict("workspace is archived"));
        }
        Ok(w)
    }

    pub(super) fn p4_require_owner(&self, actor: &str, id: i64, write: bool) -> Result<Workspace> {
        self.p4_owner(actor, id, write)
    }

    fn p4_owner(&self, actor: &str, id: i64, write: bool) -> Result<Workspace> {
        let w = self.p4_workspace(actor, id, write)?;
        if w.owner != actor {
            return Err(forbidden(
                "only the workspace owner may perform this action",
            ));
        }
        Ok(w)
    }

    fn p4_memory(
        &self,
        owner: &str,
        w: &Workspace,
        id: i64,
        allow_deleted: bool,
    ) -> Result<ContentObject> {
        let o = self.p4_object(id)?;
        if layer_of(&o).is_none() {
            return Err(invalid("object is not a memory"));
        }
        match self.p4_scope(id)? {
            Some((m, ws)) if m == owner && (ws == w.display_id
                || crate::workspace_path::same_scope(&ws, &w.abs_path)?) => {}
            _ => {
                return Err(forbidden(
                    "memory is not owned by this member in this workspace",
                ))
            }
        }
        if o.deleted && !allow_deleted {
            return Err(conflict("memory is in the recycle bin"));
        }
        Ok(o)
    }

    pub(super) fn p4_commit_intent(
        &mut self,
        intent: Intent<'_>,
        op: BatchOp,
        refs: &[ContentObject],
        restore: Option<i64>,
    ) -> Result<CommitOutcome> {
        self.ensure_no_business_tx("phase4")?;
        self.p4_ready()?;
        self.ensure_allocator()?;
        let id = self.p4_tx(|s| {
            s.core.execute(
                "INSERT INTO phase4_intents(kind,actor,workspace_id,abs_path,object_id,expected_revision)
                 VALUES (?1,?2,?3,?4,?5,?6)",
                params![intent.kind,intent.actor,intent.workspace,intent.abs_path,intent.object,intent.revision],
            )?;
            let id = s.core.last_insert_rowid();
            for o in refs {
                s.core.execute(
                    "INSERT INTO phase4_intent_refs(intent_id,object_id,recorded_version_id,recorded_revision)
                     VALUES (?1,?2,?3,?4)",
                    params![id,o.internal_id,o.current_version_internal_id,o.content_revision],
                )?;
            }
            Ok(id)
        })?;
        let ctx = WriteContext {
            sources: vec![SourceInput {
                source_kind: "phase4-intent".into(),
                source_ref: id.to_string(),
                note: Some(intent.actor.to_string()),
            }],
            ..WriteContext::default()
        };
        let result = match restore {
            Some(version) => {
                let object = intent
                    .object
                    .ok_or_else(|| invalid("restore requires an object"));
                object.and_then(|object| self.restore_version(object, version, &ctx))
            }
            None => self.commit_batch(&[op], &ctx),
        };
        // 成功时触发器已在同一事务内删除 intent。失败时清理未消费的元数据。
        let cleanup = (|| -> Result<()> {
            self.core
                .execute("DELETE FROM phase4_intent_refs WHERE intent_id=?1", [id])?;
            self.core
                .execute("DELETE FROM phase4_intents WHERE id=?1", [id])?;
            Ok(())
        })();
        let outcome = result.map_err(map_trigger_error)?;
        // 提交已成功，清理失败不应让调用方误以为提交失败而重复创建。
        let _ = cleanup;
        self.invalidate_object_cache();
        Ok(outcome)
    }
}

impl MemoryStore {
    pub fn get_workspace_for(&self, actor: &str, workspace_id: i64) -> Result<Workspace> {
        self.p4_workspace(actor, workspace_id, false)
    }

    pub fn list_workspaces(&self, actor: &str) -> Result<Vec<Workspace>> {
        actor_ok(actor)?;
        self.p4_ready()?;
        let ids = self.p4_ids(
            "SELECT w.workspace_id FROM phase4_workspaces w
             JOIN phase4_workspace_members m ON m.workspace_id=w.workspace_id
             JOIN content_objects o ON o.internal_id=w.workspace_id
             WHERE m.member=?1 AND o.deleted=0 AND o.forgotten=0
             ORDER BY w.workspace_id",
            actor,
        )?;
        let mut out = Vec::new();
        for id in ids {
            if !self.p4_forgotten(id)? {
                out.push(self.p4_workspace(actor, id, false)?);
            }
        }
        Ok(out)
    }

    fn p4_ids(&self, sql: &str, value: &str) -> Result<Vec<i64>> {
        let mut st = self.core.prepare(sql)?;
        let rows = st.query_map([value], |r| r.get::<_, i64>(0))?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn rename_workspace_if_revision(
        &mut self,
        actor: &str,
        workspace_id: i64,
        name: &str,
        expected_revision: i64,
    ) -> Result<Workspace> {
        text_ok(name)?;
        let w = self.p4_owner(actor, workspace_id, true)?;
        if w.content_revision != expected_revision {
            return Err(conflict("workspace revision changed"));
        }
        self.p4_commit_intent(
            Intent {
                kind: "update",
                actor,
                workspace: Some(workspace_id),
                abs_path: None,
                object: Some(workspace_id),
                revision: Some(expected_revision),
            },
            BatchOp::Update {
                internal_id: workspace_id,
                body: name.to_string(),
            },
            &[],
            None,
        )?;
        self.get_workspace_for(actor, workspace_id)
    }

    pub fn add_workspace_member(
        &mut self,
        actor: &str,
        workspace_id: i64,
        member: &str,
    ) -> Result<()> {
        actor_ok(member)?;
        self.p4_ready()?;
        self.p4_tx(|s| {
            s.p4_owner(actor,workspace_id,true)?;
            let changed=s.core.execute(
                "INSERT OR IGNORE INTO phase4_workspace_members(workspace_id,member,added_at_ms) VALUES (?1,?2,?3)",
                params![workspace_id,member,s.now_ms()],
            )?;
            if changed>0 { s.p4_audit(Some(workspace_id),None,actor,"add_member")?; }
            Ok(())
        })
    }

    pub fn remove_workspace_member(
        &mut self,
        actor: &str,
        workspace_id: i64,
        member: &str,
    ) -> Result<()> {
        actor_ok(member)?;
        self.p4_ready()?;
        self.p4_tx(|s| {
            let w = s.p4_owner(actor, workspace_id, true)?;
            if member == w.owner {
                return Err(invalid("workspace owner cannot be removed"));
            }
            let changed = s.core.execute(
                "DELETE FROM phase4_workspace_members WHERE workspace_id=?1 AND member=?2",
                params![workspace_id, member],
            )?;
            s.core.execute(
                "DELETE FROM phase4_current_workspace WHERE workspace_id=?1 AND member=?2",
                params![workspace_id, member],
            )?;
            if changed > 0 {
                s.p4_audit(Some(workspace_id), None, actor, "remove_member")?;
            }
            Ok(())
        })
    }

    pub fn set_workspace_archived(
        &mut self,
        actor: &str,
        workspace_id: i64,
        archived: bool,
    ) -> Result<()> {
        self.p4_ready()?;
        self.p4_tx(|s| {
            let w=s.p4_owner(actor,workspace_id,false)?;
            if w.archived!=archived {
                s.core.execute(
                    "UPDATE phase4_workspaces SET archived=?1,updated_at_ms=?2 WHERE workspace_id=?3",
                    params![archived,s.now_ms(),workspace_id],
                )?;
                s.p4_audit(Some(workspace_id),None,actor,if archived {"archive_workspace"} else {"unarchive_workspace"})?;
            }
            Ok(())
        })
    }

    pub fn clear_current_workspace(&mut self, actor: &str) -> Result<()> {
        actor_ok(actor)?;
        self.p4_ready()?;
        self.p4_tx(|s| {
            s.core.execute(
                "DELETE FROM phase4_current_workspace WHERE member=?1",
                [actor],
            )?;
            Ok(())
        })
    }

    pub fn create_workspace_memory(
        &mut self,
        actor: &str,
        workspace_id: i64,
        prefix: Prefix,
        body: &str,
    ) -> Result<CurrentMemory> {
        text_ok(body)?;
        self.p4_workspace(actor, workspace_id, true)?;
        if MemoryLayer::from_prefix(prefix).is_none() {
            return Err(invalid("prefix must identify a memory layer"));
        }
        let out = self.p4_commit_intent(
            Intent {
                kind: "memory",
                actor,
                workspace: Some(workspace_id),
                abs_path: None,
                object: None,
                revision: None,
            },
            BatchOp::Create {
                prefix,
                body: body.to_string(),
            },
            &[],
            None,
        )?;
        let w = self.p4_workspace(actor, workspace_id, false)?;
        let o = self.p4_memory(actor, &w, out.objects[0].internal_id, false)?;
        self.p4_current(&o, &w.display_id, actor)
    }

    /// 将阶段 3 中未分配工作区、且属于同一成员的记忆绑定到工作区。
    /// 不允许跨成员转移，也不移动已属于其他工作区的记忆。
    pub fn bind_unassigned_memory(
        &mut self,
        actor: &str,
        workspace_id: i64,
        object_id: i64,
        expected_revision: i64,
    ) -> Result<()> {
        self.p4_ready()?;
        self.p4_tx(|s| {
            let w=s.p4_workspace(actor,workspace_id,true)?;
            let o=s.p4_object(object_id)?;
            let layer=layer_of(&o).ok_or_else(||invalid("object is not a memory"))?;
            if o.deleted { return Err(conflict("memory is deleted")); }
            if o.content_revision!=expected_revision { return Err(conflict("memory revision changed")); }
            match s.p4_scope(object_id)? {
                Some((m,ws)) if m==actor && ws.is_empty()=>{},
                _=>return Err(forbidden("only an unassigned memory owned by this member can be bound")),
            }
            s.core.execute(
                "UPDATE memory_layer_scope SET workspace=?1,layer=?2,updated_at_ms=?3 WHERE object_internal_id=?4",
                params![w.display_id,layer.as_str(),s.now_ms(),object_id],
            )?;
            s.p4_audit(Some(workspace_id),Some(object_id),actor,"bind_memory")?;
            Ok(())
        })
    }

    fn p4_current(
        &self,
        o: &ContentObject,
        workspace: &str,
        member: &str,
    ) -> Result<CurrentMemory> {
        let layer = layer_of(o).ok_or_else(|| invalid("object is not a memory"))?;
        if o.deleted || o.forgotten || self.p4_forgotten(o.internal_id)? {
            return Err(forbidden("memory is unavailable"));
        }
        let body = o
            .body
            .clone()
            .ok_or_else(|| forbidden("memory content is unavailable"))?;
        Ok(CurrentMemory {
            internal_id: o.internal_id,
            display_id: o.display_id.clone(),
            layer,
            body,
            version_internal_id: o.current_version_internal_id,
            content_revision: o.content_revision,
            member: member.to_string(),
            workspace: workspace.to_string(),
            heat: o.heat,
            temperature: if layer == MemoryLayer::LongTerm {
                Some(self.p4_temperature(o)?)
            } else {
                None
            },
            modified_at_ms: o.modified_at_ms,
        })
    }
}
impl MemoryStore {
    pub fn maintain_memory(
        &mut self,
        actor: &str,
        request: &MaintenanceRequest,
    ) -> Result<MaintenanceOutcome> {
        self.ensure_no_business_tx("maintain_memory")?;
        self.p4_ready()?;
        let wid = request.workspace_internal_id;
        let id = request.object_internal_id;
        let w = self.p4_workspace(actor, wid, true)?;
        let allow_deleted = matches!(
            &request.action,
            MaintenanceAction::RestoreFromTrash | MaintenanceAction::Forget(_)
        );
        let o = self.p4_memory(actor, &w, id, allow_deleted)?;
        if o.content_revision != request.expected_revision {
            return Err(conflict("memory revision changed"));
        }
        match &request.action {
            MaintenanceAction::Update(_) | MaintenanceAction::RestoreVersion(_) => {
                let (body, restore) = match &request.action {
                    MaintenanceAction::Update(body) => {
                        text_ok(body)?;
                        (body.clone(), None)
                    }
                    MaintenanceAction::RestoreVersion(v) => (String::new(), Some(*v)),
                    _ => unreachable!(),
                };
                let out = self.p4_commit_intent(
                    Intent {
                        kind: "update",
                        actor,
                        workspace: Some(wid),
                        abs_path: None,
                        object: Some(id),
                        revision: Some(request.expected_revision),
                    },
                    BatchOp::Update {
                        internal_id: id,
                        body,
                    },
                    &[],
                    restore,
                )?;
                return Ok(MaintenanceOutcome::Applied {
                    object_internal_id: id,
                    commit_internal_id: Some(out.commit_internal_id),
                });
            }
            MaintenanceAction::Promote(prefix) => {
                if MemoryLayer::from_prefix(*prefix).is_none() {
                    return Err(invalid("promotion target must be a memory layer"));
                }
                let from = o
                    .prefix
                    .promotion_tier()
                    .ok_or_else(|| invalid("this memory layer cannot be promoted"))?;
                let to = prefix
                    .promotion_tier()
                    .ok_or_else(|| invalid("invalid promotion target"))?;
                if to <= from {
                    return Err(invalid("promotion must move to a higher memory tier"));
                }
                self.promote(id, *prefix)?;
                // 若此处失败，维护检查会报告旧层级，可由全局维护修复。
                self.p4_tx(|s| {
                    s.core.execute(
                        "UPDATE memory_layer_scope SET layer=?1,updated_at_ms=?2 WHERE object_internal_id=?3",
                        params![MemoryLayer::from_prefix(*prefix).expect("validated").as_str(),s.now_ms(),id],
                    )?;
                    s.p4_audit(Some(wid),Some(id),actor,"promote")?;
                    Ok(())
                })?;
            }
            MaintenanceAction::Forget(auth) => {
                if !auth.explicit || auth.authorized_by.trim().is_empty() {
                    return Err(forbidden(
                        "permanent forget requires explicit authorization",
                    ));
                }
                self.forget_permanently(id, auth)?;
                self.p4_audit(Some(wid), Some(id), actor, "forget")?;
            }
            MaintenanceAction::UndoCommit(commit_id) => {
                let objects: Vec<i64> = {
                    let mut st=self.core.prepare(
                        "SELECT DISTINCT object_internal_id FROM commit_items WHERE commit_internal_id=?1 ORDER BY object_internal_id")?;
                    let rows = st.query_map([commit_id], |r| r.get::<_, i64>(0))?;
                    rows.collect::<std::result::Result<Vec<_>, _>>()?
                };
                if !objects.contains(&id) {
                    return Err(invalid("commit does not contain the requested memory"));
                }
                for other in objects {
                    // 已遗忘项由核心撤销跳过；仍须确认它们原来属于同一成员和工作区。
                    if self.p4_forgotten(other)? {
                        if !matches!(self.p4_scope(other)?, Some((ref m, ref ws)) if m == actor && (*ws == w.display_id || *ws == w.abs_path))
                        {
                            return Err(forbidden(
                                "commit contains an object outside this maintenance scope",
                            ));
                        }
                    } else {
                        self.p4_memory(actor, &w, other, true)?;
                    }
                }
                let out = self.undo_commit(*commit_id)?;
                if matches!(out, UndoOutcome::Undone { .. }) {
                    self.p4_audit(Some(wid), Some(id), actor, "undo")?;
                }
                return Ok(MaintenanceOutcome::Undo(out));
            }
            MaintenanceAction::Trash
            | MaintenanceAction::RestoreFromTrash
            | MaintenanceAction::SetHeat(_) => {
                self.p4_tx(|s| {
                    let w=s.p4_workspace(actor,wid,true)?;
                    let current=s.p4_memory(actor,&w,id,allow_deleted)?;
                    if current.content_revision!=request.expected_revision {
                        return Err(conflict("memory revision changed"));
                    }
                    let now=s.now_ms();
                    let action=match &request.action {
                        MaintenanceAction::Trash=>{
                            s.core.execute(
                                "UPDATE content_objects SET deleted=1,content_revision=content_revision+1,modified_at_ms=?1
                                 WHERE internal_id=?2 AND forgotten=0",params![now,id])?;
                            "trash"
                        }
                        MaintenanceAction::RestoreFromTrash=>{
                            if !current.deleted || current.body.is_none() {
                                return Err(conflict("memory is not restorable from the recycle bin"));
                            }
                            s.core.execute(
                                "UPDATE content_objects SET deleted=0,content_revision=content_revision+1,modified_at_ms=?1
                                 WHERE internal_id=?2 AND forgotten=0",params![now,id])?;
                            "restore_from_trash"
                        }
                        MaintenanceAction::SetHeat(heat)=>{
                            if !heat.is_finite() || *heat<0.0 {
                                return Err(invalid("heat must be a finite nonnegative number"));
                            }
                            s.core.execute(
                                "UPDATE content_objects SET heat=?1 WHERE internal_id=?2 AND forgotten=0",
                                params![heat,id])?;
                            let tracked: bool = s.core.query_row(
                                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='lane1_heat')",
                                [], |r| r.get(0))?;
                            if tracked {
                                s.core.execute(
                                    "UPDATE lane1_heat SET updated_at_ms=?1,last_heat=?2 WHERE object_internal_id=?3",
                                    params![now,heat,id])?;
                            }
                            "set_heat"
                        }
                        _=>return Err(invalid("unsupported maintenance action")),
                    };
                    s.p4_audit(Some(wid),Some(id),actor,action)?;
                    Ok(())
                })?;
            }
        }
        self.invalidate_object_cache();
        Ok(MaintenanceOutcome::Applied {
            object_internal_id: id,
            commit_internal_id: None,
        })
    }

    /// 全库只读检查，仅返回计数，不返回正文。应由可信宿主调用。
    pub fn inspect_maintenance(&self) -> Result<MaintenanceInspection> {
        self.p4_ready()?;
        let integrity = |c: &rusqlite::Connection| -> Result<bool> {
            let mut st = c.prepare("PRAGMA quick_check")?;
            let rows = st.query_map([], |r| r.get::<_, String>(0))?;
            let values = rows.collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(values.len() == 1 && values[0] == "ok")
        };
        let count = |sql: &str| -> Result<i64> { Ok(self.core.query_row(sql, [], |r| r.get(0))?) };
        let needing = self.p4_dependents_needing_redaction()?;
        Ok(MaintenanceInspection {
            core_integrity_ok: integrity(&self.core)?,
            transcript_integrity_ok: integrity(&self.transcript)?,
            pending_cross_db: self.pending_cross_db_count()?,
            orphan_layer_scopes: count(
                "SELECT COUNT(*) FROM memory_layer_scope s LEFT JOIN content_objects o
                 ON o.internal_id=s.object_internal_id WHERE o.internal_id IS NULL",
            )?,
            stale_layer_scopes: count(
                "SELECT COUNT(*) FROM memory_layer_scope s JOIN content_objects o
                 ON o.internal_id=s.object_internal_id
                 WHERE o.prefix IN ('PM','ST','LT','EP','EV','TP') AND s.layer <>
                 CASE o.prefix WHEN 'PM' THEN 'permanent' WHEN 'ST' THEN 'short_term'
                   WHEN 'LT' THEN 'long_term' WHEN 'EP' THEN 'episodic'
                   WHEN 'EV' THEN 'event' WHEN 'TP' THEN 'topic' END",
            )?,
            dependent_handovers_needing_redaction: needing.len() as i64,
            interrupted_maintenance_runs: count(
                "SELECT COUNT(*) FROM phase4_maintenance_runs WHERE status='running'",
            )?,
        })
    }

    fn p4_handover_redacted(&self, id: i64) -> Result<bool> {
        Ok(self.core.query_row(
            "SELECT EXISTS(SELECT 1 FROM phase4_redacted_handovers WHERE handover_id=?1)",
            [id], |r| r.get(0),
        )?)
    }

    pub(super) fn p4_handover_unavailable(&self, id: i64) -> Result<bool> {
        // 只读兼容：上一版重写创建、尚未重新初始化的库没有引用表。
        let exists: bool = self.core.query_row(
            "SELECT COUNT(*)=2 FROM sqlite_master WHERE type='table'
             AND name IN ('phase4_handover_refs','phase4_redacted_handovers')",
            [], |r| r.get(0),
        )?;
        if !exists {
            return Ok(false);
        }
        if self.p4_handover_redacted(id)? {
            return Ok(true);
        }
        let mut st = self.core.prepare(
            "SELECT object_id FROM phase4_handover_refs WHERE handover_id=?1",
        )?;
        let ids = st.query_map([id], |r| r.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for o in ids {
            if self.p4_forgotten(o)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn p4_dependents_needing_redaction(&self) -> Result<Vec<i64>> {
        let tombstones = self.load_anchor_tombstone_ids()?;
        let mut st = self.core.prepare(
            "SELECT r.handover_id,r.object_id FROM phase4_handover_refs r
             JOIN phase4_work_handovers h ON h.handover_id=r.handover_id
             WHERE NOT EXISTS (SELECT 1 FROM phase4_redacted_handovers x
                               WHERE x.handover_id=r.handover_id)",
        )?;
        let rows = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
        let mut out = std::collections::BTreeSet::new();
        for row in rows {
            let (h, o) = row?;
            if tombstones.contains(&o) || self.is_forgotten(o)? {
                out.insert(h);
            }
        }
        Ok(out.into_iter().collect())
    }

    pub(super) fn p4_scrub_dependents(&self) -> Result<()> {
        let ids = self.p4_dependents_needing_redaction()?;
        for id in ids {
            self.core.execute(
                "UPDATE content_objects SET body=NULL,content_revision=content_revision+1,modified_at_ms=?1
                 WHERE internal_id=?2",params![self.now_ms(),id])?;
            self.core.execute(
                "UPDATE versions SET body=NULL WHERE object_internal_id=?1",
                [id],
            )?;
            self.core.execute(
                "UPDATE commit_items SET previous_body=NULL WHERE object_internal_id=?1",
                [id],
            )?;
            self.core.execute(
                "INSERT OR IGNORE INTO phase4_redacted_handovers(handover_id,redacted_at_ms) VALUES (?1,?2)",
                params![id,self.now_ms()],
            )?;
        }
        Ok(())
    }

    /// 可信宿主执行的全库维护。跨库步骤不是单一事务；剩余待办会如实报告。
    /// 不自动删除记忆，不执行彻底遗忘。失败后可再次运行。
    pub fn run_maintenance(&mut self, actor: &str) -> Result<MaintenanceRun> {
        actor_ok(actor)?;
        self.ensure_no_business_tx("run_maintenance")?;
        self.p4_ready()?;
        self.core.execute(
            "INSERT INTO phase4_maintenance_runs(actor,status,started_at_ms) VALUES (?1,'running',?2)",
            params![actor,self.now_ms()])?;
        let id = self.core.last_insert_rowid();
        let result = (|| -> Result<()> {
            self.sync_tombstones()?;
            self.reconcile_formal_capture_provenance()?;
            let report = self.reconcile_cross_db_pending()?;
            self.p4_tx(|s| {
                s.p4_scrub_dependents()?;
                s.core.execute(
                    "UPDATE memory_layer_scope
                     SET layer=(SELECT CASE o.prefix WHEN 'PM' THEN 'permanent' WHEN 'ST' THEN 'short_term'
                                      WHEN 'LT' THEN 'long_term' WHEN 'EP' THEN 'episodic'
                                      WHEN 'EV' THEN 'event' WHEN 'TP' THEN 'topic' END
                                FROM content_objects o WHERE o.internal_id=memory_layer_scope.object_internal_id),
                         updated_at_ms=?1
                     WHERE EXISTS (
                       SELECT 1 FROM content_objects o
                       WHERE o.internal_id=memory_layer_scope.object_internal_id
                         AND o.prefix IN ('PM','ST','LT','EP','EV','TP')
                         AND memory_layer_scope.layer <>
                           CASE o.prefix WHEN 'PM' THEN 'permanent' WHEN 'ST' THEN 'short_term'
                             WHEN 'LT' THEN 'long_term' WHEN 'EP' THEN 'episodic'
                             WHEN 'EV' THEN 'event' WHEN 'TP' THEN 'topic' END
                     )",
                    [s.now_ms()])?;
                Ok(())
            })?;
            let status = if report.remaining_pending == 0 {
                "completed"
            } else {
                "incomplete"
            };
            self.core.execute(
                "UPDATE phase4_maintenance_runs SET status=?1,finished_at_ms=?2,applied=?3,remaining_pending=?4 WHERE id=?5",
                params![status,self.now_ms(),report.applied as i64,report.remaining_pending as i64,id])?;
            Ok(())
        })();
        if let Err(e) = result {
            let kind = match &e {
                MemoryError::Io(_) => "io",
                MemoryError::Sqlite(_) => "sqlite",
                MemoryError::AllocatorUnsafe(_) => "allocator_unsafe",
                MemoryError::ContentReadBlocked(_) => "content_read_blocked",
                MemoryError::InvalidArgument(_) => "invalid_argument",
                MemoryError::NotFound(_) => "not_found",
                MemoryError::Forbidden(_) => "forbidden",
                MemoryError::Conflict(_) => "conflict",
            };
            self.core.execute(
                "UPDATE phase4_maintenance_runs SET status='failed',finished_at_ms=?1,error_kind=?2,
                 remaining_pending=(SELECT COUNT(*) FROM cross_db_pending WHERE status='pending') WHERE id=?3",
                params![self.now_ms(),kind,id])?;
            return Err(e);
        }
        self.p4_maintenance_run(id)
    }

    fn p4_maintenance_run(&self, id: i64) -> Result<MaintenanceRun> {
        Ok(self.core.query_row(
            "SELECT id,actor,status,started_at_ms,finished_at_ms,applied,remaining_pending,error_kind
             FROM phase4_maintenance_runs WHERE id=?1",[id],
            |r|Ok(MaintenanceRun{
                id:r.get(0)?,actor:r.get(1)?,status:r.get(2)?,started_at_ms:r.get(3)?,
                finished_at_ms:r.get(4)?,applied:r.get(5)?,remaining_pending:r.get(6)?,error_kind:r.get(7)?,
            }))?)
    }

    pub fn list_maintenance_runs(&self) -> Result<Vec<MaintenanceRun>> {
        self.p4_ready()?;
        let mut st = self
            .core
            .prepare("SELECT id FROM phase4_maintenance_runs ORDER BY id DESC")?;
        let ids = st
            .query_map([], |r| r.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        ids.into_iter()
            .map(|id| self.p4_maintenance_run(id))
            .collect()
    }
}


impl MemoryStore {
    fn p4_temperature(&self, o: &ContentObject) -> Result<Temperature> {
        let p = RecallPolicy::default();
        let exists: bool = self.core.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='lane1_importance')",
            [], |r| r.get(0),
        )?;
        let mut importance: i64 = crate::recall_ext::DEFAULT_IMPORTANCE as i64;
        let mut was_cold = false;
        if exists {
            importance = self.core.query_row(
                "SELECT importance FROM lane1_importance WHERE object_internal_id=?1",
                [o.internal_id], |r| r.get(0),
            ).optional()?.unwrap_or(importance);
            was_cold = self.core.query_row(
                "SELECT is_cold FROM lane1_cold_state WHERE object_internal_id=?1",
                [o.internal_id], |r| r.get::<_, i64>(0),
            ).optional()?.unwrap_or(0) != 0;
        }
        if importance >= 4 {
            return Ok(Temperature::Hot);
        }
        let ratio = o.heat / p.max_heat;
        let cold = if was_cold {
            ratio < p.long_term_reheat_threshold
        } else {
            ratio < p.long_term_cold_threshold
        };
        Ok(if cold { Temperature::Cold } else { Temperature::Hot })
    }

    pub(super) fn p4_create_workspace(
        &mut self, actor: &str, abs_path: &str, display_name: &str,
    ) -> Result<Workspace> {
        let out = self.p4_commit_intent(
            Intent { kind: "workspace", actor, workspace: None, abs_path: Some(abs_path),
                     object: None, revision: None },
            BatchOp::Create { prefix: Prefix::Ws, body: display_name.to_string() },
            &[], None,
        )?;
        self.load_workspace(out.objects[0].internal_id)
    }

    pub(super) fn p4_publish(
        &mut self, actor: &str, wid: i64, body: &str, memory_ids: &[i64],
    ) -> Result<i64> {
        text_ok(body)?;
        self.ensure_no_business_tx("publish_handover")?;
        let w = self.p4_workspace(actor, wid, true)?;
        if memory_ids.len() > 100 {
            return Err(invalid("at most 100 memory references are allowed"));
        }
        let mut seen = HashSet::new();
        let mut refs = Vec::new();
        for &id in memory_ids {
            if !seen.insert(id) {
                return Err(invalid("duplicate memory reference"));
            }
            refs.push(self.p4_memory(actor, &w, id, false)?);
        }
        let out = self.p4_commit_intent(
            Intent { kind: "handover", actor, workspace: Some(wid), abs_path: None,
                     object: None, revision: None },
            BatchOp::Create { prefix: Prefix::Ho, body: body.to_string() },
            &refs, None,
        )?;
        Ok(out.objects[0].internal_id)
    }

    fn p4_handover_view(&self, actor: &str, id: i64) -> Result<HandoverView> {
        actor_ok(actor)?;
        self.p4_ready()?;
        let (workspace, sender, created): (i64, String, i64) = self.core.query_row(
            "SELECT workspace_id,member,created_at_ms FROM phase4_work_handovers WHERE handover_id=?1",
            [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).optional()?.ok_or_else(|| MemoryError::NotFound(format!("handover {id}")))?;
        let w = self.p4_workspace(actor, workspace, false)?;
        let o = self.p4_object(id)?;
        if o.deleted || o.prefix != Prefix::Ho {
            return Err(conflict("handover is unavailable"));
        }
        let refs = {
            let mut st = self.core.prepare(
                "SELECT object_id,recorded_version_id,recorded_revision FROM phase4_handover_refs
                 WHERE handover_id=?1 ORDER BY object_id",
            )?;
            let rows = st.query_map([id], |r| Ok((
                r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?, r.get::<_, i64>(2)?,
            )))?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        let mut redacted = self.p4_handover_redacted(id)?;
        let mut memories = Vec::new();
        for (object_id, version, revision) in refs {
            let mut reference = MemoryReference {
                object_internal_id: object_id,
                recorded_version_internal_id: version,
                recorded_revision: revision,
                current: None,
                status: ReferenceStatus::Unavailable,
            };
            let obj = self.get_object(object_id)?;
            if self.p4_forgotten(object_id)? || obj.as_ref().map(|x| x.forgotten).unwrap_or(false) {
                redacted = true;
                reference.status = ReferenceStatus::Forgotten;
            } else if let Some(obj) = obj {
                let scope = self.p4_scope(object_id)?;
                let same_scope = matches!(&scope, Some((m, ws))
                    if *m == sender && (*ws == w.display_id || *ws == w.abs_path));
                if !obj.deleted && obj.body.is_some() && layer_of(&obj).is_some() && same_scope {
                    // #160：工作交接互读不授予其他成员对引用记忆的访问权。
                    if actor == sender {
                        reference.status = if obj.content_revision == revision
                            && obj.current_version_internal_id == version {
                            ReferenceStatus::Current
                        } else {
                            ReferenceStatus::Changed
                        };
                        let ws = scope.as_ref().map(|x| x.1.as_str()).unwrap_or(&w.display_id);
                        reference.current = Some(self.p4_current(&obj, ws, &sender)?);
                    }
                }
            }
            memories.push(reference);
        }
        Ok(HandoverView {
            internal_id: id,
            display_id: o.display_id,
            workspace_internal_id: workspace,
            workspace_display_id: w.display_id,
            sender,
            note: if redacted { None } else { o.body },
            redacted,
            content_revision: o.content_revision,
            created_at_ms: created,
            updated_at_ms: o.modified_at_ms,
            memories,
        })
    }

    /// 发布带引用的工作交接，向工作区所有成员直接可读；引用不授予额外权限。
    pub fn create_handover(&mut self, actor: &str, input: &HandoverInput) -> Result<HandoverView> {
        let id = self.p4_publish(actor, input.workspace_internal_id, &input.note, &input.memory_ids)?;
        self.p4_handover_view(actor, id)
    }

    /// 列出工作区内所有成员发布的工作交接。阅读不产生正文版本。
    pub fn list_handovers(&self, actor: &str, workspace_id: i64) -> Result<Vec<HandoverView>> {
        self.p4_workspace(actor, workspace_id, false)?;
        let generation = self.ensure_content_reads_allowed()?;
        let ids = {
            let mut st = self.core.prepare(
                "SELECT h.handover_id FROM phase4_work_handovers h
                 JOIN content_objects o ON o.internal_id=h.handover_id
                 WHERE h.workspace_id=?1 AND o.deleted=0 AND o.forgotten=0
                 ORDER BY h.handover_id",
            )?;
            let rows = st.query_map([workspace_id], |r| r.get::<_, i64>(0))?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        let mut out = Vec::new();
        for id in ids {
            if !self.p4_forgotten(id)? {
                out.push(self.p4_handover_view(actor, id)?);
            }
        }
        if self.ensure_content_reads_allowed()? != generation {
            return Err(conflict("forget state changed while listing handovers; retry"));
        }
        Ok(out)
    }

    pub fn update_handover(
        &mut self, actor: &str, handover_id: i64, note: &str, expected_revision: i64,
    ) -> Result<HandoverView> {
        text_ok(note)?;
        let h = self.p4_handover_view(actor, handover_id)?;
        if h.sender != actor {
            return Err(forbidden("only the author may update a handover"));
        }
        if h.redacted {
            return Err(forbidden("redacted handover cannot be updated"));
        }
        if h.content_revision != expected_revision {
            return Err(conflict("handover revision changed"));
        }
        self.p4_workspace(actor, h.workspace_internal_id, true)?;
        self.p4_commit_intent(
            Intent { kind: "update", actor, workspace: Some(h.workspace_internal_id),
                     abs_path: None, object: Some(handover_id), revision: Some(expected_revision) },
            BatchOp::Update { internal_id: handover_id, body: note.to_string() },
            &[], None,
        )?;
        self.p4_handover_view(actor, handover_id)
    }
}

/// 库内类型化工具请求。actor 单独传入，必须来自可信宿主。
#[derive(Debug, Clone)]
pub enum Phase4ToolRequest {
    CreateWorkspace { abs_path: String, name: String },
    GetWorkspace { workspace_id: i64 },
    ResolveWorkspace { abs_path: String },
    ListWorkspaces,
    RenameWorkspace { workspace_id: i64, name: String, expected_revision: i64 },
    RelocateWorkspace { workspace_id: i64, new_abs_path: String },
    CloneWorkspace { workspace_id: i64, new_abs_path: String, name: String },
    AddWorkspaceMember { workspace_id: i64, member: String },
    RemoveWorkspaceMember { workspace_id: i64, member: String },
    SetWorkspaceArchived { workspace_id: i64, archived: bool },
    SelectWorkspace { workspace_id: i64 },
    CurrentWorkspace,
    ClearCurrentWorkspace,
    CreateMemory { workspace_id: i64, prefix: Prefix, body: String },
    BindUnassignedMemory { workspace_id: i64, object_id: i64, expected_revision: i64 },
    MaintainMemory(MaintenanceRequest),
    CreateHandover(HandoverInput),
    HandoverRead { agent: Option<String>, workspace: Option<String> },
    ListHandovers { workspace_id: i64 },
    UpdateHandover { handover_id: i64, note: String, expected_revision: i64 },
    MemoryRecallCurrent { request: RecallCurrentRequest, policy: RecallPolicy },
}

#[derive(Debug, Clone)]
pub enum Phase4ToolResponse {
    Done,
    Workspace(Option<Workspace>),
    Workspaces(Vec<Workspace>),
    Memory(CurrentMemory),
    Maintenance(MaintenanceOutcome),
    Handover(HandoverView),
    Handovers(Vec<HandoverView>),
    WorkHandover(WorkHandover),
    Recall(RecallCurrentResult),
}

impl MemoryStore {
    /// 不包含全库维护；全库维护由可信宿主单独调用。
    pub fn phase4_tool(&mut self, actor: &str, request: Phase4ToolRequest) -> Result<Phase4ToolResponse> {
        actor_ok(actor)?;
        use Phase4ToolRequest as Q;
        use Phase4ToolResponse as R;
        match request {
            Q::CreateWorkspace { abs_path, name } =>
                Ok(R::Workspace(Some(self.create_workspace(actor, &abs_path, &name)?))),
            Q::GetWorkspace { workspace_id } =>
                Ok(R::Workspace(Some(self.get_workspace_for(actor, workspace_id)?))),
            Q::ResolveWorkspace { abs_path } => {
                normalize_abs_path(&abs_path)?;
                match self.resolve_workspace_by_path(&abs_path)? {
                    Some(w) => Ok(R::Workspace(Some(self.p4_workspace(actor, w.internal_id, false)?))),
                    None => Ok(R::Workspace(None)),
                }
            }
            Q::ListWorkspaces => Ok(R::Workspaces(self.list_workspaces(actor)?)),
            Q::RenameWorkspace { workspace_id, name, expected_revision } =>
                Ok(R::Workspace(Some(self.rename_workspace_if_revision(
                    actor, workspace_id, &name, expected_revision)?))),
            Q::RelocateWorkspace { workspace_id, new_abs_path } =>
                Ok(R::Workspace(Some(self.relocate_workspace(actor, workspace_id, &new_abs_path)?))),
            Q::CloneWorkspace { workspace_id, new_abs_path, name } =>
                Ok(R::Workspace(Some(self.clone_workspace_as_new(
                    actor, workspace_id, &new_abs_path, &name)?))),
            Q::AddWorkspaceMember { workspace_id, member } => {
                self.add_workspace_member(actor, workspace_id, &member)?;
                Ok(R::Done)
            }
            Q::RemoveWorkspaceMember { workspace_id, member } => {
                self.remove_workspace_member(actor, workspace_id, &member)?;
                Ok(R::Done)
            }
            Q::SetWorkspaceArchived { workspace_id, archived } => {
                self.set_workspace_archived(actor, workspace_id, archived)?;
                Ok(R::Done)
            }
            Q::SelectWorkspace { workspace_id } =>
                Ok(R::Workspace(Some(self.select_workspace(actor, workspace_id)?))),
            Q::CurrentWorkspace => Ok(R::Workspace(self.current_workspace(actor)?)),
            Q::ClearCurrentWorkspace => {
                self.clear_current_workspace(actor)?;
                Ok(R::Done)
            }
            Q::CreateMemory { workspace_id, prefix, body } =>
                Ok(R::Memory(self.create_workspace_memory(actor, workspace_id, prefix, &body)?)),
            Q::BindUnassignedMemory { workspace_id, object_id, expected_revision } => {
                self.bind_unassigned_memory(actor, workspace_id, object_id, expected_revision)?;
                Ok(R::Done)
            }
            Q::MaintainMemory(request) => Ok(R::Maintenance(self.maintain_memory(actor, &request)?)),
            Q::CreateHandover(input) => Ok(R::Handover(self.create_handover(actor, &input)?)),
            Q::HandoverRead { agent, workspace } => Ok(R::WorkHandover(self.handover_read(
                actor, agent.as_deref(), workspace.as_deref())?)),
            Q::ListHandovers { workspace_id } =>
                Ok(R::Handovers(self.list_handovers(actor, workspace_id)?)),
            Q::UpdateHandover { handover_id, note, expected_revision } =>
                Ok(R::Handover(self.update_handover(actor, handover_id, &note, expected_revision)?)),
            Q::MemoryRecallCurrent { request, policy } => {
                if request.member.trim() != actor {
                    return Err(forbidden("recall request member does not match actor"));
                }
                Ok(R::Recall(self.memory_recall_current(&request, &policy)?))
            }
        }
    }

    /// 解析召回工作区别名：绝对路径映射到当前位于该路径的稳定工作区。
    /// 返回 (registered workspace id, stable id, absolute path, archived, member allowed)。
    pub(crate) fn p4_recall_scope(
        &self, member: &str, workspace: &str,
    ) -> Result<Option<(i64, String, String, bool, bool)>> {
        let exists: bool = self.core.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='phase4_workspaces')",
            [], |r| r.get(0),
        )?;
        if !exists {
            return Ok(None);
        }
        let stable_rows: Vec<_> = crate::workspace_path::workspace_rows(&self.core)?
            .into_iter().filter(|w| w.scope_key == workspace).collect();
        let path_rows = if crate::workspace_path::normalize_abs_path(workspace).is_ok() {
            crate::workspace_path::find_matches(&self.core, workspace)?
        } else if workspace.trim().starts_with('/') || workspace.trim().starts_with("\\\\")
            || (workspace.as_bytes().get(1) == Some(&b':')) {
            // 非法绝对路径不能退回成未注册范围而绕过工作区权限。
            normalize_abs_path(workspace)?;
            Vec::new()
        } else {
            Vec::new()
        };
        let mut found = stable_rows;
        for w in path_rows {
            if !found.iter().any(|x| x.id == w.id) {
                found.push(w);
            }
        }
        if found.len() > 1 {
            return Err(MemoryError::Conflict(format!(
                "ambiguous workspace path or identity: {workspace}"
            )));
        }
        let row = found.pop().map(|w| (w.id, w.scope_key, w.abs_path, w.archived as i64));
        match row {
            Some((id, stable, path, archived)) => {
                let allowed: bool = self.core.query_row(
                    "SELECT EXISTS(SELECT 1 FROM phase4_workspace_members WHERE workspace_id=?1 AND member=?2)",
                    params![id, member], |r| r.get(0),
                )?;
                let workspace_forgotten = self.is_forgotten(id)?;
                Ok(Some((id, stable, path, archived != 0, allowed && !workspace_forgotten)))
            }
            None => Ok(None),
        }
    }

    /// 已关联到稳定工作区的记忆必须满足成员权限；未注册路径上的独立召回数据保持原行为。
    pub(crate) fn p4_item_workspace_allowed(&self, member: &str, stored_workspace: &str) -> Result<bool> {
        match self.p4_recall_scope(member, stored_workspace)? {
            Some((_, _, _, archived, allowed)) => Ok(!archived && allowed),
            None => Ok(true),
        }
    }
}

impl MemoryStore {
    pub(crate) fn p4_any_workspace(&self) -> Result<bool> {
        let exists: bool = self.core.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='phase4_workspaces')",
            [], |r| r.get(0),
        )?;
        if !exists {
            return Ok(false);
        }
        Ok(self.core.query_row("SELECT EXISTS(SELECT 1 FROM phase4_workspaces)", [], |r| r.get(0))?)
    }

    pub(crate) fn p4_scope_matches(&self, member: &str, requested: &str, stored: &str) -> Result<bool> {
        match self.p4_recall_scope(member, requested)? {
            Some((_, stable, path, archived, allowed)) => {
                let same = stored == stable || crate::workspace_path::same_scope(stored, &path)?;
                Ok(allowed && !archived && same && self.p4_item_workspace_allowed(member, stored)?)
            }
            None => Ok(crate::workspace_path::same_scope(requested, stored)?
                && self.p4_item_workspace_allowed(member, stored)?),
        }
    }
}
