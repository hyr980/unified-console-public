// SPDX-License-Identifier: GPL-3.0-only
//! Phase 4：工作区注册与稳定搬迁、按成员按需互读的工作交接、本轮实际注入召回展开（memory_recall_current）与维护记录（R2 #160 契约对齐）。

use rusqlite::{params, OptionalExtension};

use crate::{MemoryError, MemoryLayer, MemoryStore, Result};

#[path = "phase4_restored.rs"]
mod restored;
pub use restored::*;

#[path = "phase4_recall.rs"]
mod injected;
pub use injected::InjectedRecallVersion;

pub const PHASE4_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS phase4_workspaces (
    workspace_id INTEGER PRIMARY KEY,
    scope_key TEXT NOT NULL UNIQUE,
    abs_path TEXT NOT NULL UNIQUE,
    display_name TEXT NOT NULL,
    owner TEXT NOT NULL,
    archived INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS phase4_workspace_path_history (
    old_abs_path TEXT NOT NULL,
    workspace_id INTEGER NOT NULL,
    relocated_at_ms INTEGER NOT NULL,
    PRIMARY KEY(old_abs_path, workspace_id)
);
CREATE TABLE IF NOT EXISTS phase4_workspace_members (
    workspace_id INTEGER NOT NULL,
    member TEXT NOT NULL,
    added_at_ms INTEGER NOT NULL,
    PRIMARY KEY(workspace_id, member)
);
CREATE TABLE IF NOT EXISTS phase4_current_workspace (
    member TEXT PRIMARY KEY,
    workspace_id INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS phase4_work_handovers (
    handover_id INTEGER PRIMARY KEY,
    workspace_id INTEGER NOT NULL,
    member TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS phase4_work_handovers_lookup
    ON phase4_work_handovers(member, workspace_id, created_at_ms DESC, handover_id DESC);
CREATE TABLE IF NOT EXISTS phase4_audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    workspace_id INTEGER,
    object_id INTEGER,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS phase4_maintenance_runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    actor TEXT NOT NULL,
    status TEXT NOT NULL CHECK(status IN ('running','completed','incomplete','failed')),
    started_at_ms INTEGER NOT NULL,
    finished_at_ms INTEGER,
    applied INTEGER NOT NULL DEFAULT 0,
    remaining_pending INTEGER NOT NULL DEFAULT 0,
    error_kind TEXT
);
"#;

pub const PHASE4_RUNTIME_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS runtime_recall_turns (
    recall_id TEXT PRIMARY KEY,
    host TEXT NOT NULL,
    member TEXT NOT NULL,
    workspace TEXT NOT NULL,
    session_id TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER,
    UNIQUE(host, member, workspace, session_id, turn_id)
);
CREATE TABLE IF NOT EXISTS runtime_recall_turn_items (
    recall_id TEXT NOT NULL,
    item_index INTEGER NOT NULL,
    object_internal_id INTEGER NOT NULL,
    recorded_body TEXT,
    PRIMARY KEY(recall_id, item_index)
);
CREATE TABLE IF NOT EXISTS runtime_recall_expansions (
    recall_id TEXT NOT NULL,
    object_internal_id INTEGER NOT NULL,
    expanded_at_ms INTEGER NOT NULL,
    PRIMARY KEY(recall_id, object_internal_id)
);
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    pub internal_id: i64,
    pub display_id: String,
    pub abs_path: String,
    pub display_name: String,
    pub owner: String,
    pub members: Vec<String>,
    pub archived: bool,
    pub content_revision: i64,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkHandover {
    pub internal_id: i64,
    pub display_id: String,
    pub workspace_internal_id: i64,
    pub workspace_display_id: String,
    pub workspace_abs_path: String,
    pub member: String,
    pub body: String,
    pub content_revision: i64,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecallTurnContext {
    pub host: String,
    pub member: String,
    pub workspace: String,
    pub session_id: String,
    pub turn_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedRecallTurn {
    pub recall_id: String,
    pub item_count: usize,
    pub created_at_ms: i64,
    pub expires_at_ms: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct RecallCurrentRequest {
    pub host: String,
    pub member: String,
    pub workspace: String,
    pub session_id: String,
    /// 不能确定轮次时置 None，改用 recall_id 消歧；两者皆空则拒绝。
    pub turn_id: Option<String>,
    pub recall_id: Option<String>,
    /// 1-based 序号列表（如 [1, 3]）；None 表示展开本轮全部实际注入命中。
    pub items: Option<Vec<usize>>,
    pub now_ms: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExpandedRecallItem {
    pub index: usize,
    pub internal_id: i64,
    pub display_id: String,
    pub layer: MemoryLayer,
    pub body: String,
    pub heated_this_call: bool,
    pub heat: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RecallCurrentResult {
    pub recall_id: String,
    pub items: Vec<ExpandedRecallItem>,
    pub filtered_unavailable: usize,
}

fn invalid(msg: impl Into<String>) -> MemoryError {
    MemoryError::InvalidArgument(msg.into())
}

fn validate_non_empty<'a>(field: &str, v: &'a str) -> Result<&'a str> {
    let t = v.trim();
    if t.is_empty() {
        return Err(invalid(format!("{field} must not be empty")));
    }
    Ok(t)
}

pub use crate::workspace_path::normalize_abs_path;

impl MemoryStore {
    pub fn init_phase4(&mut self) -> Result<()> {
        self.core().execute_batch(PHASE4_SCHEMA)?;
        self.core().execute_batch(PHASE4_RESTORED_SCHEMA)?;
        self.runtime().execute_batch(PHASE4_RUNTIME_SCHEMA)?;
        self.runtime().execute_batch(injected::SCHEMA)?;
        self.p4_migrate_copied_recall_snapshots()?;
        Ok(())
    }

    /// #160 工作区注册：绝对路径定位、稳定 WS ID、显示名可改、旧路径复用不串库、不向用户目录塞文件。
    pub fn create_workspace(
        &mut self,
        actor: &str,
        abs_path: &str,
        display_name: &str,
    ) -> Result<Workspace> {
        self.init_phase4()?;
        let actor = validate_non_empty("actor", actor)?.to_string();
        let norm_path = crate::workspace_path::registration_path(abs_path)?;
        let display_name = validate_non_empty("display_name", display_name)?.to_string();

        // 拒绝与现有活跃工作区路径冲突；不覆盖、不合并已有登记。
        if !crate::workspace_path::find_matches(self.core(), abs_path)?.is_empty() {
            return Err(MemoryError::Conflict(format!(
                "workspace already registered at absolute path: {norm_path}"
            )));
        }

        // 即使 norm_path 曾属于已搬迁的旧工作区（在 path_history 中），也强制分配全新 WS ID，防止串库！
        // 提交事务前再次检查，防止并发注册等价路径。
        self.p4_create_workspace(&actor, &norm_path, &display_name)
    }

    pub fn get_workspace(&self, workspace_id: i64) -> Result<Workspace> {
        self.load_workspace(workspace_id)
    }

    pub fn resolve_workspace_by_path(&self, abs_path: &str) -> Result<Option<Workspace>> {
        normalize_abs_path(abs_path)?;
        match self.p4_find_workspace_path(abs_path)? {
            Some(ws) => Ok(Some(self.load_workspace(ws.id)?)),
            None => Ok(None),
        }
    }

    /// 显示名可改，保持稳定 ID 和绝对路径不变。
    pub fn rename_workspace(
        &mut self,
        actor: &str,
        workspace_id: i64,
        new_display_name: &str,
    ) -> Result<Workspace> {
        self.init_phase4()?;
        let actor = validate_non_empty("actor", actor)?;
        let new_display_name = validate_non_empty("new_display_name", new_display_name)?;
        let ws = self.p4_require_owner(actor, workspace_id, true)?;
        self.rename_workspace_if_revision(actor, workspace_id, new_display_name, ws.content_revision)
    }

    /// #160 显式搬迁：保留稳定 WS 身份，更新绝对路径，并记录旧路径历史以便旧路径复用时防串库。
    pub fn relocate_workspace(
        &mut self,
        actor: &str,
        workspace_id: i64,
        new_abs_path: &str,
    ) -> Result<Workspace> {
        self.init_phase4()?;
        let actor = validate_non_empty("actor", actor)?;
        let norm_new = crate::workspace_path::registration_path(new_abs_path)?;
        let ws = self.p4_require_owner(actor, workspace_id, true)?;
        if ws.archived {
            return Err(MemoryError::Conflict("workspace is archived".into()));
        }
        if crate::workspace_path::same_scope(&ws.abs_path, new_abs_path)? {
            return Ok(ws);
        }
        let now = self.now_ms();
        self.core().execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<()> {
            let current = self.p4_require_owner(actor, workspace_id, true)?;
            if current.abs_path != ws.abs_path {
                return Err(MemoryError::Conflict("workspace path changed during relocation".into()));
            }
            let clashes = crate::workspace_path::find_matches(self.core(), new_abs_path)?;
            if clashes.iter().any(|w| w.id != workspace_id) {
                return Err(MemoryError::Conflict(format!(
                    "target path already belongs to another workspace: {norm_new}"
                )));
            }
            self.core().execute(
                "INSERT OR REPLACE INTO phase4_workspace_path_history(old_abs_path, workspace_id, relocated_at_ms)
                 VALUES (?1, ?2, ?3)",
                params![ws.abs_path, workspace_id, now],
            )?;
            // 早期按绝对路径登记的记忆（含等价别名）改为稳定工作区 ID，避免旧路径复用后串库。
            let scopes: Vec<String> = {
                let mut stmt = self.core().prepare("SELECT DISTINCT workspace FROM memory_layer_scope")?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                rows
            };
            for stored in scopes {
                if crate::workspace_path::same_scope(&stored, &ws.abs_path)? {
                    self.core().execute(
                        "UPDATE memory_layer_scope SET workspace = ?1, updated_at_ms = ?2 WHERE workspace = ?3",
                        params![ws.display_id, now, stored],
                    )?;
                }
            }
            self.core().execute(
                "UPDATE phase4_workspaces SET abs_path = ?1, updated_at_ms = ?2 WHERE workspace_id = ?3",
                params![norm_new, now, workspace_id],
            )?;
            self.core().execute(
                "INSERT INTO phase4_audit(workspace_id, object_id, actor, action, created_at_ms)
                 VALUES (?1, ?1, ?2, 'relocate_workspace', ?3)",
                params![workspace_id, actor, now],
            )?;
            Ok(())
        })();
        match res {
            Ok(()) => {
                if let Err(e) = self.core().execute_batch("COMMIT") {
                    let _ = self.core().execute_batch("ROLLBACK");
                    return Err(e.into());
                }
            }
            Err(e) => {
                let _ = self.core().execute_batch("ROLLBACK");
                return Err(e);
            }
        }
        self.load_workspace(workspace_id)
    }

    /// #160 复制工作区默认创建全新工作区 ID，绝不共享旧工作区身份。
    pub fn clone_workspace_as_new(
        &mut self,
        actor: &str,
        source_workspace_id: i64,
        new_abs_path: &str,
        new_display_name: &str,
    ) -> Result<Workspace> {
        let actor = validate_non_empty("actor", actor)?;
        let _source = self.p4_workspace(actor, source_workspace_id, false)?;
        self.create_workspace(actor, new_abs_path, new_display_name)
    }

    pub fn select_workspace(&mut self, actor: &str, workspace_id: i64) -> Result<Workspace> {
        self.init_phase4()?;
        let actor = validate_non_empty("actor", actor)?;
        let ws = self.p4_workspace(actor, workspace_id, true)?;
        let now = self.now_ms();
        self.core().execute(
            "INSERT INTO phase4_current_workspace(member, workspace_id, updated_at_ms)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(member) DO UPDATE SET workspace_id=excluded.workspace_id, updated_at_ms=excluded.updated_at_ms",
            params![actor, workspace_id, now],
        )?;
        Ok(ws)
    }

    pub fn current_workspace(&self, actor: &str) -> Result<Option<Workspace>> {
        let actor = validate_non_empty("actor", actor)?;
        let id: Option<i64> = self
            .core()
            .query_row(
                "SELECT workspace_id FROM phase4_current_workspace WHERE member = ?1",
                [actor],
                |r| r.get(0),
            )
            .optional()?;
        match id {
            Some(ws_id) => Ok(Some(self.p4_workspace(actor, ws_id, false)?)),
            None => Ok(None),
        }
    }

    /// #160 工作交接发布：按成员与工作区区分，不设私人交接，无接收人接受/共享私人记忆流程。
    pub fn publish_handover(
        &mut self,
        actor: &str,
        workspace_abs_path: &str,
        body: &str,
    ) -> Result<WorkHandover> {
        self.init_phase4()?;
        let actor = validate_non_empty("actor", actor)?.to_string();
        let body = validate_non_empty("body", body)?;
        let ws = self
            .resolve_workspace_by_path(workspace_abs_path)?
            .ok_or_else(|| {
                MemoryError::NotFound(format!("workspace not found at path: {workspace_abs_path}"))
            })?;
        let now = self.now_ms();
        let id = self.p4_publish(&actor, ws.internal_id, body, &[])?;
        let obj = self
            .get_object(id)?
            .ok_or_else(|| MemoryError::NotFound(format!("handover {id}")))?;
        Ok(WorkHandover {
            internal_id: obj.internal_id,
            display_id: obj.display_id,
            workspace_internal_id: ws.internal_id,
            workspace_display_id: ws.display_id,
            workspace_abs_path: ws.abs_path,
            member: actor,
            body: obj.body.unwrap_or_default(),
            content_revision: obj.content_revision,
            created_at_ms: now,
        })
    }

    /// #160 handover_read(agent?, workspace?)：
    /// - 默认自己和当前工作区；指定成员用成员卡 ID、指定工作区用绝对路径；
    /// - 一次返回最新有效全文（按真实创建顺序，不按字符串猜）；
    /// - 成员间按需互读工作交接，不设私人交接，且绝不授予私人原话（TX）或情景（EP）访问权。
    pub fn handover_read(
        &self,
        caller: &str,
        agent: Option<&str>,
        workspace_abs_path: Option<&str>,
    ) -> Result<WorkHandover> {
        self.ensure_content_reads_allowed()?;
        let caller = validate_non_empty("caller", caller)?;
        let target_member = match agent {
            Some(a) => validate_non_empty("agent", a)?,
            None => caller,
        };
        let ws = match workspace_abs_path {
            Some(path) => self.resolve_workspace_by_path(path)?.ok_or_else(|| {
                MemoryError::NotFound(format!("workspace not found at path: {path}"))
            })?,
            None => self.current_workspace(caller)?.ok_or_else(|| {
                MemoryError::InvalidArgument("missing current workspace".into())
            })?,
        };

        self.p4_workspace(caller, ws.internal_id, false)?;
        let generation = self.ensure_content_reads_allowed()?;
        let mut stmt = self.core().prepare(
            "SELECT h.handover_id, h.created_at_ms
             FROM phase4_work_handovers h
             JOIN content_objects o ON o.internal_id = h.handover_id
             WHERE h.member = ?1 AND h.workspace_id = ?2
               AND o.deleted = 0 AND o.forgotten = 0 AND o.body IS NOT NULL
             ORDER BY h.created_at_ms DESC, h.handover_id DESC",
        )?;
        let rows = stmt
            .query_map(params![target_member, ws.internal_id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for (ho_id, created_at_ms) in rows {
            if self.is_forgotten(ho_id)? || self.p4_handover_unavailable(ho_id)? {
                continue;
            }
            if let Some(obj) = self.get_object(ho_id)? {
                if !obj.deleted && !obj.forgotten {
                    if let Some(body) = obj.body {
                        if self.ensure_content_reads_allowed()? != generation {
                            return Err(MemoryError::Conflict(
                                "forget state changed while reading handover; retry".into(),
                            ));
                        }
                        return Ok(WorkHandover {
                            internal_id: obj.internal_id,
                            display_id: obj.display_id,
                            workspace_internal_id: ws.internal_id,
                            workspace_display_id: ws.display_id,
                            workspace_abs_path: ws.abs_path,
                            member: target_member.to_string(),
                            body,
                            content_revision: obj.content_revision,
                            created_at_ms,
                        });
                    }
                }
            }
        }
        Err(MemoryError::NotFound(format!(
            "no valid handover for member {target_member} in workspace {}",
            ws.abs_path
        )))
    }

    fn load_workspace(&self, workspace_id: i64) -> Result<Workspace> {
        let row: Option<(String, String, String, i64, i64)> = self
            .core()
            .query_row(
                "SELECT abs_path, display_name, owner, archived, created_at_ms
                 FROM phase4_workspaces WHERE workspace_id = ?1",
                [workspace_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((abs_path, display_name, owner, archived, created_at_ms)) = row else {
            return Err(MemoryError::NotFound(format!("workspace {workspace_id}")));
        };
        let obj = self
            .get_object(workspace_id)?
            .ok_or_else(|| MemoryError::NotFound(format!("workspace object {workspace_id}")))?;
        let mut stmt = self.core().prepare(
            "SELECT member FROM phase4_workspace_members WHERE workspace_id = ?1 ORDER BY member",
        )?;
        let members = stmt
            .query_map([workspace_id], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(Workspace {
            internal_id: workspace_id,
            display_id: obj.display_id,
            abs_path,
            display_name,
            owner,
            members,
            archived: archived != 0,
            content_revision: obj.content_revision,
            created_at_ms,
        })
    }
}
