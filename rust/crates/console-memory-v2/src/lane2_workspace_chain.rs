// SPDX-License-Identifier: GPL-3.0-only
//! Lane 2 (WS-02): 完整工作区解析链。
//!
//! 严格按 #160 契约顺序解析：
//! 1. 显式绝对路径（ExplicitPath）
//! 2. 会话绑定（SessionBinding）
//! 3. 当前定向消息房间（DirectedMessageRoom）
//! 4. 成员默认工作区（MemberDefault）
//!
//! 仍缺失时：项目级操作报缺工作区（绝不跨项目猜），全局操作仅允许全局访问。
//! 显式路径或已存在绑定若失效/已归档/已撤权，则 fail-closed，不静默回退去猜其他项目。

use rusqlite::{params, OptionalExtension};

use console_memory_v2::phase4::Workspace;
use console_memory_v2::{MemoryError, MemoryStore, Result};

pub const LANE2_WORKSPACE_CHAIN_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS lane2_session_workspace_bindings (
    host TEXT NOT NULL,
    session_id TEXT NOT NULL,
    workspace_id INTEGER NOT NULL,
    bound_by TEXT NOT NULL,
    bound_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY(host, session_id)
);
CREATE TABLE IF NOT EXISTS lane2_room_workspace_bindings (
    host TEXT NOT NULL,
    room_id TEXT NOT NULL,
    workspace_id INTEGER NOT NULL,
    bound_by TEXT NOT NULL,
    bound_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY(host, room_id)
);
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceOperationKind {
    /// 需要明确项目工作区的操作；四级均缺失时必须报缺工作区，不跨项目猜。
    ProjectScoped,
    /// 允许在无工作区时仅访问全局记忆的操作。
    GlobalOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceResolutionSource {
    ExplicitPath,
    SessionBinding,
    DirectedMessageRoom,
    MemberDefault,
    GlobalOnlyFallback,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceResolutionRequest {
    pub actor: String,
    pub host: Option<String>,
    pub explicit_path: Option<String>,
    pub session_id: Option<String>,
    pub directed_room_id: Option<String>,
    pub operation: WorkspaceOperationKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceResolutionTraceStep {
    pub level: &'static str,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedWorkspaceScope {
    Workspace {
        workspace: Workspace,
        source: WorkspaceResolutionSource,
        trace: Vec<WorkspaceResolutionTraceStep>,
    },
    GlobalOnly {
        trace: Vec<WorkspaceResolutionTraceStep>,
    },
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

fn opt_non_empty<'a>(value: &'a Option<String>) -> Option<&'a str> {
    value.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

pub fn init_lane2_workspace_chain(store: &mut MemoryStore) -> Result<()> {
    store.init_phase4()?;
    store.core().execute_batch(LANE2_WORKSPACE_CHAIN_SCHEMA)?;
    Ok(())
}

/// 将宿主会话绑定到指定工作区（调用方必须是未归档工作区的成员）。
pub fn bind_session_workspace(
    store: &mut MemoryStore,
    actor: &str,
    host: &str,
    session_id: &str,
    workspace_id: i64,
    now_ms: i64,
) -> Result<Workspace> {
    init_lane2_workspace_chain(store)?;
    let actor = non_empty("actor", actor)?;
    let host = non_empty("host", host)?;
    let session_id = non_empty("session_id", session_id)?;
    let ws = store.get_workspace_for(actor, workspace_id)?;
    if ws.archived {
        return Err(MemoryError::Conflict("workspace is archived".into()));
    }
    store.core().execute(
        "INSERT INTO lane2_session_workspace_bindings(host, session_id, workspace_id, bound_by, bound_at_ms, updated_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5)
         ON CONFLICT(host, session_id) DO UPDATE SET
           workspace_id = excluded.workspace_id,
           bound_by = excluded.bound_by,
           updated_at_ms = excluded.updated_at_ms",
        params![host, session_id, workspace_id, actor, now_ms],
    )?;
    Ok(ws)
}

pub fn unbind_session_workspace(
    store: &mut MemoryStore,
    host: &str,
    session_id: &str,
) -> Result<()> {
    init_lane2_workspace_chain(store)?;
    let host = non_empty("host", host)?;
    let session_id = non_empty("session_id", session_id)?;
    store.core().execute(
        "DELETE FROM lane2_session_workspace_bindings WHERE host = ?1 AND session_id = ?2",
        params![host, session_id],
    )?;
    Ok(())
}

/// 将定向消息房间绑定到指定工作区（调用方必须是未归档工作区的成员）。
pub fn bind_room_workspace(
    store: &mut MemoryStore,
    actor: &str,
    host: &str,
    room_id: &str,
    workspace_id: i64,
    now_ms: i64,
) -> Result<Workspace> {
    init_lane2_workspace_chain(store)?;
    let actor = non_empty("actor", actor)?;
    let host = non_empty("host", host)?;
    let room_id = non_empty("room_id", room_id)?;
    let ws = store.get_workspace_for(actor, workspace_id)?;
    if ws.archived {
        return Err(MemoryError::Conflict("workspace is archived".into()));
    }
    store.core().execute(
        "INSERT INTO lane2_room_workspace_bindings(host, room_id, workspace_id, bound_by, bound_at_ms, updated_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5)
         ON CONFLICT(host, room_id) DO UPDATE SET
           workspace_id = excluded.workspace_id,
           bound_by = excluded.bound_by,
           updated_at_ms = excluded.updated_at_ms",
        params![host, room_id, workspace_id, actor, now_ms],
    )?;
    Ok(ws)
}

pub fn unbind_room_workspace(store: &mut MemoryStore, host: &str, room_id: &str) -> Result<()> {
    init_lane2_workspace_chain(store)?;
    let host = non_empty("host", host)?;
    let room_id = non_empty("room_id", room_id)?;
    store.core().execute(
        "DELETE FROM lane2_room_workspace_bindings WHERE host = ?1 AND room_id = ?2",
        params![host, room_id],
    )?;
    Ok(())
}

fn validate_bound_workspace(store: &MemoryStore, actor: &str, workspace_id: i64) -> Result<Workspace> {
    let ws = store.get_workspace_for(actor, workspace_id)?;
    if ws.archived {
        return Err(MemoryError::Conflict(format!(
            "workspace {} is archived",
            ws.display_id
        )));
    }
    Ok(ws)
}

/// 执行完整四级工作区解析链：
/// 显式路径 -> 会话绑定 -> 当前定向消息房间 -> 成员默认；
/// 仍缺失则项目操作报缺工作区，仅允许全局访问，绝不跨项目猜。
pub fn resolve_workspace_chain(
    store: &MemoryStore,
    req: &WorkspaceResolutionRequest,
) -> Result<ResolvedWorkspaceScope> {
    let actor = non_empty("actor", &req.actor)?;
    let mut trace = Vec::with_capacity(5);

    // 1. 显式路径（最高优先级；一旦提供，未注册或无权限/归档必须直接报错，不得回退猜其他工作区）
    if let Some(path) = opt_non_empty(&req.explicit_path) {
        let found = store.resolve_workspace_by_path(path)?;
        match found {
            Some(ws) => {
                let checked = validate_bound_workspace(store, actor, ws.internal_id)?;
                trace.push(WorkspaceResolutionTraceStep {
                    level: "explicit_path",
                    status: format!("matched:{}", checked.display_id),
                });
                return Ok(ResolvedWorkspaceScope::Workspace {
                    workspace: checked,
                    source: WorkspaceResolutionSource::ExplicitPath,
                    trace,
                });
            }
            None => {
                return Err(MemoryError::NotFound(format!(
                    "explicit workspace path is not registered: {path}"
                )));
            }
        }
    } else {
        trace.push(WorkspaceResolutionTraceStep {
            level: "explicit_path",
            status: "absent".into(),
        });
    }

    let host = opt_non_empty(&req.host);

    // 2. 会话绑定
    if let (Some(h), Some(sid)) = (host, opt_non_empty(&req.session_id)) {
        let bound_id: Option<i64> = store
            .core()
            .query_row(
                "SELECT workspace_id FROM lane2_session_workspace_bindings WHERE host = ?1 AND session_id = ?2",
                params![h, sid],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(ws_id) = bound_id {
            let checked = validate_bound_workspace(store, actor, ws_id)?;
            trace.push(WorkspaceResolutionTraceStep {
                level: "session_binding",
                status: format!("matched:{}", checked.display_id),
            });
            return Ok(ResolvedWorkspaceScope::Workspace {
                workspace: checked,
                source: WorkspaceResolutionSource::SessionBinding,
                trace,
            });
        }
        trace.push(WorkspaceResolutionTraceStep {
            level: "session_binding",
            status: "unbound".into(),
        });
    } else {
        trace.push(WorkspaceResolutionTraceStep {
            level: "session_binding",
            status: "absent".into(),
        });
    }

    // 3. 当前定向消息房间
    if let (Some(h), Some(rid)) = (host, opt_non_empty(&req.directed_room_id)) {
        let bound_id: Option<i64> = store
            .core()
            .query_row(
                "SELECT workspace_id FROM lane2_room_workspace_bindings WHERE host = ?1 AND room_id = ?2",
                params![h, rid],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(ws_id) = bound_id {
            let checked = validate_bound_workspace(store, actor, ws_id)?;
            trace.push(WorkspaceResolutionTraceStep {
                level: "directed_message_room",
                status: format!("matched:{}", checked.display_id),
            });
            return Ok(ResolvedWorkspaceScope::Workspace {
                workspace: checked,
                source: WorkspaceResolutionSource::DirectedMessageRoom,
                trace,
            });
        }
        trace.push(WorkspaceResolutionTraceStep {
            level: "directed_message_room",
            status: "unbound".into(),
        });
    } else {
        trace.push(WorkspaceResolutionTraceStep {
            level: "directed_message_room",
            status: "absent".into(),
        });
    }

    // 4. 成员默认工作区（复用 phase4_current_workspace）
    let default_id: Option<i64> = store
        .core()
        .query_row(
            "SELECT workspace_id FROM phase4_current_workspace WHERE member = ?1",
            [actor],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(ws_id) = default_id {
        let checked = validate_bound_workspace(store, actor, ws_id)?;
        trace.push(WorkspaceResolutionTraceStep {
            level: "member_default",
            status: format!("matched:{}", checked.display_id),
        });
        return Ok(ResolvedWorkspaceScope::Workspace {
            workspace: checked,
            source: WorkspaceResolutionSource::MemberDefault,
            trace,
        });
    }
    trace.push(WorkspaceResolutionTraceStep {
        level: "member_default",
        status: "unbound".into(),
    });

    // 5. 四级均缺失：项目操作报缺工作区，全局操作仅允许全局访问，绝不跨项目猜
    match req.operation {
        WorkspaceOperationKind::ProjectScoped => Err(MemoryError::NotFound(
            "missing workspace for project-scoped operation; refusing to guess across projects"
                .into(),
        )),
        WorkspaceOperationKind::GlobalOnly => {
            trace.push(WorkspaceResolutionTraceStep {
                level: "fallback",
                status: "global_only".into(),
            });
            Ok(ResolvedWorkspaceScope::GlobalOnly { trace })
        }
    }
}
