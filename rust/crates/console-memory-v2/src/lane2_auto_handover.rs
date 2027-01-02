// SPDX-License-Identifier: GPL-3.0-only
//! Lane 2 (HO-02): 自动换会话交接状态机。
//!
//! 严格遵循 #160 宿主、交接和召回第 2 条：
//! - 固定交接编号（HO-...）和版本（VR-... / version_no），直接传正文
//! - 记录并展示旧 -> 新宿主会话 ID
//! - 保留宿主原有识别协议和来源标识
//! - 确认新会话接收后才安全换绑对应用途
//! - 失败保持旧绑定，缺能力退回手动
//! - 不恢复私人交接或接收人接受流程，不唤醒真实宿主

use rusqlite::{params, OptionalExtension};

use console_memory_v2::{MemoryError, MemoryStore, Result};

pub const LANE2_AUTO_HANDOVER_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS lane2_host_session_bindings (
    host TEXT NOT NULL,
    member TEXT NOT NULL,
    purpose TEXT NOT NULL,
    workspace_id INTEGER,
    active_host_session_id TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY(host, member, purpose)
);

CREATE TABLE IF NOT EXISTS lane2_session_handover_transitions (
    transition_id TEXT PRIMARY KEY,
    host TEXT NOT NULL,
    member TEXT NOT NULL,
    purpose TEXT NOT NULL,
    workspace_id INTEGER NOT NULL,
    handover_internal_id INTEGER NOT NULL,
    handover_display_id TEXT NOT NULL,
    handover_version_internal_id INTEGER NOT NULL,
    handover_version_display_id TEXT NOT NULL,
    handover_version_no INTEGER NOT NULL,
    pinned_body TEXT NOT NULL,
    old_host_session_id TEXT NOT NULL,
    new_host_session_id TEXT,
    protocol_tag TEXT NOT NULL,
    source_identity TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN (
        'pending_dispatch',
        'dispatched',
        'rebound',
        'failed_kept_old',
        'fallback_manual'
    )),
    failure_reason TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    confirmed_at_ms INTEGER
);
CREATE INDEX IF NOT EXISTS lane2_session_handover_transitions_lookup
    ON lane2_session_handover_transitions(host, member, purpose, created_at_ms DESC);
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostHandoverCapabilities {
    pub supports_auto_session_switch: bool,
    pub supports_direct_body_delivery: bool,
    pub supports_delivery_ack: bool,
    /// 宿主原有识别协议标识（不硬编码，透传保留）。
    pub protocol_tag: String,
    /// 宿主来源标识（不硬编码，透传保留）。
    pub source_identity: String,
}

impl HostHandoverCapabilities {
    pub fn missing_capability_reason(&self) -> Option<String> {
        let mut missing = Vec::new();
        if !self.supports_auto_session_switch {
            missing.push("auto_session_switch");
        }
        if !self.supports_direct_body_delivery {
            missing.push("direct_body_delivery");
        }
        if !self.supports_delivery_ack {
            missing.push("delivery_ack");
        }
        if missing.is_empty() {
            None
        } else {
            Some(format!(
                "host lacks required capabilities ({}); falling back to manual handover",
                missing.join(", ")
            ))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoverTransitionState {
    PendingDispatch,
    Dispatched,
    Rebound,
    FailedKeptOld,
    FallbackManual,
}

impl HandoverTransitionState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PendingDispatch => "pending_dispatch",
            Self::Dispatched => "dispatched",
            Self::Rebound => "rebound",
            Self::FailedKeptOld => "failed_kept_old",
            Self::FallbackManual => "fallback_manual",
        }
    }

    pub fn from_str(s: &str) -> Result<Self> {
        match s {
            "pending_dispatch" => Ok(Self::PendingDispatch),
            "dispatched" => Ok(Self::Dispatched),
            "rebound" => Ok(Self::Rebound),
            "failed_kept_old" => Ok(Self::FailedKeptOld),
            "fallback_manual" => Ok(Self::FallbackManual),
            other => Err(MemoryError::InvalidArgument(format!(
                "unknown transition state: {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSessionBinding {
    pub host: String,
    pub member: String,
    pub purpose: String,
    pub workspace_id: Option<i64>,
    pub active_host_session_id: String,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoverDeliveryPayload {
    pub transition_id: String,
    pub handover_internal_id: i64,
    pub handover_display_id: String,
    pub handover_version_internal_id: i64,
    pub handover_version_display_id: String,
    pub handover_version_no: i64,
    pub body: String,
    pub old_host_session_id: String,
    pub protocol_tag: String,
    pub source_identity: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionHandoverTransition {
    pub transition_id: String,
    pub host: String,
    pub member: String,
    pub purpose: String,
    pub workspace_id: i64,
    pub handover_internal_id: i64,
    pub handover_display_id: String,
    pub handover_version_internal_id: i64,
    pub handover_version_display_id: String,
    pub handover_version_no: i64,
    pub pinned_body: String,
    pub old_host_session_id: String,
    pub new_host_session_id: Option<String>,
    pub protocol_tag: String,
    pub source_identity: String,
    pub state: HandoverTransitionState,
    pub failure_reason: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub confirmed_at_ms: Option<i64>,
}

impl SessionHandoverTransition {
    /// 展示旧 -> 新宿主会话 ID 及固定交接编号与版本。
    pub fn display_summary(&self) -> String {
        let target = self
            .new_host_session_id
            .as_deref()
            .unwrap_or("<unassigned>");
        format!(
            "[{}] {} v{} ({}) | {} -> {} | state={}",
            self.purpose,
            self.handover_display_id,
            self.handover_version_no,
            self.handover_version_display_id,
            self.old_host_session_id,
            target,
            self.state.as_str()
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeginAutoHandoverRequest {
    pub transition_id: String,
    pub host: String,
    pub member: String,
    pub purpose: String,
    pub workspace_id: i64,
    pub handover_internal_id: i64,
    /// 若指定版本号则固定该版本；若为 None 则固定该交接当前最新版本。
    pub handover_version_no: Option<i64>,
    pub capabilities: HostHandoverCapabilities,
    pub now_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeginAutoHandoverOutcome {
    pub transition: SessionHandoverTransition,
    pub payload: HandoverDeliveryPayload,
    pub manual_fallback_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSessionReceiptAck {
    pub transition_id: String,
    pub new_host_session_id: String,
    pub handover_display_id: String,
    pub handover_version_no: i64,
    pub protocol_tag: String,
    pub source_identity: String,
}

/// 纯库内传输抽象（测试用合成 mock，不唤醒任何真实宿主）。
pub trait SessionSwitchTransport {
    /// 创建/投递到新宿主会话，返回新宿主会话 ID 及可选的接收回执。
    fn open_and_deliver(
        &mut self,
        payload: &HandoverDeliveryPayload,
    ) -> std::result::Result<(String, Option<NewSessionReceiptAck>), String>;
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

pub fn init_lane2_auto_handover(store: &mut MemoryStore) -> Result<()> {
    store.init_phase4()?;
    store.core().execute_batch(LANE2_AUTO_HANDOVER_SCHEMA)?;
    Ok(())
}

pub fn set_host_session_binding(
    store: &mut MemoryStore,
    host: &str,
    member: &str,
    purpose: &str,
    workspace_id: Option<i64>,
    host_session_id: &str,
    now_ms: i64,
) -> Result<HostSessionBinding> {
    init_lane2_auto_handover(store)?;
    let host = non_empty("host", host)?;
    let member = non_empty("member", member)?;
    let purpose = non_empty("purpose", purpose)?;
    let host_session_id = non_empty("host_session_id", host_session_id)?;
    store.core().execute(
        "INSERT INTO lane2_host_session_bindings(host, member, purpose, workspace_id, active_host_session_id, updated_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(host, member, purpose) DO UPDATE SET
           workspace_id = excluded.workspace_id,
           active_host_session_id = excluded.active_host_session_id,
           updated_at_ms = excluded.updated_at_ms",
        params![host, member, purpose, workspace_id, host_session_id, now_ms],
    )?;
    Ok(HostSessionBinding {
        host: host.to_string(),
        member: member.to_string(),
        purpose: purpose.to_string(),
        workspace_id,
        active_host_session_id: host_session_id.to_string(),
        updated_at_ms: now_ms,
    })
}

pub fn get_host_session_binding(
    store: &MemoryStore,
    host: &str,
    member: &str,
    purpose: &str,
) -> Result<Option<HostSessionBinding>> {
    let host = non_empty("host", host)?;
    let member = non_empty("member", member)?;
    let purpose = non_empty("purpose", purpose)?;
    store
        .core()
        .query_row(
            "SELECT host, member, purpose, workspace_id, active_host_session_id, updated_at_ms
             FROM lane2_host_session_bindings
             WHERE host = ?1 AND member = ?2 AND purpose = ?3",
            params![host, member, purpose],
            |r| {
                Ok(HostSessionBinding {
                    host: r.get(0)?,
                    member: r.get(1)?,
                    purpose: r.get(2)?,
                    workspace_id: r.get(3)?,
                    active_host_session_id: r.get(4)?,
                    updated_at_ms: r.get(5)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
}

fn load_transition(
    store: &MemoryStore,
    transition_id: &str,
) -> Result<Option<SessionHandoverTransition>> {
    let row = store
        .core()
        .query_row(
            "SELECT transition_id, host, member, purpose, workspace_id,
                    handover_internal_id, handover_display_id,
                    handover_version_internal_id, handover_version_display_id, handover_version_no,
                    pinned_body, old_host_session_id, new_host_session_id,
                    protocol_tag, source_identity, state, failure_reason,
                    created_at_ms, updated_at_ms, confirmed_at_ms
             FROM lane2_session_handover_transitions
             WHERE transition_id = ?1",
            [transition_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, i64>(9)?,
                    r.get::<_, String>(10)?,
                    r.get::<_, String>(11)?,
                    r.get::<_, Option<String>>(12)?,
                    r.get::<_, String>(13)?,
                    r.get::<_, String>(14)?,
                    r.get::<_, String>(15)?,
                    r.get::<_, Option<String>>(16)?,
                    r.get::<_, i64>(17)?,
                    r.get::<_, i64>(18)?,
                    r.get::<_, Option<i64>>(19)?,
                ))
            },
        )
        .optional()?;
    match row {
        None => Ok(None),
        Some(t) => Ok(Some(SessionHandoverTransition {
            transition_id: t.0,
            host: t.1,
            member: t.2,
            purpose: t.3,
            workspace_id: t.4,
            handover_internal_id: t.5,
            handover_display_id: t.6,
            handover_version_internal_id: t.7,
            handover_version_display_id: t.8,
            handover_version_no: t.9,
            pinned_body: t.10,
            old_host_session_id: t.11,
            new_host_session_id: t.12,
            protocol_tag: t.13,
            source_identity: t.14,
            state: HandoverTransitionState::from_str(&t.15)?,
            failure_reason: t.16,
            created_at_ms: t.17,
            updated_at_ms: t.18,
            confirmed_at_ms: t.19,
        })),
    }
}

pub fn get_handover_transition(
    store: &MemoryStore,
    transition_id: &str,
) -> Result<Option<SessionHandoverTransition>> {
    let transition_id = non_empty("transition_id", transition_id)?;
    load_transition(store, transition_id)
}

pub fn list_handover_transitions(
    store: &MemoryStore,
    host: &str,
    member: &str,
    purpose: Option<&str>,
) -> Result<Vec<SessionHandoverTransition>> {
    let host = non_empty("host", host)?;
    let member = non_empty("member", member)?;
    let mut ids = Vec::new();
    if let Some(p) = purpose {
        let p = non_empty("purpose", p)?;
        let mut stmt = store.core().prepare(
            "SELECT transition_id FROM lane2_session_handover_transitions
             WHERE host = ?1 AND member = ?2 AND purpose = ?3
             ORDER BY created_at_ms DESC, transition_id DESC",
        )?;
        let rows = stmt.query_map(params![host, member, p], |r| r.get::<_, String>(0))?;
        for r in rows {
            ids.push(r?);
        }
    } else {
        let mut stmt = store.core().prepare(
            "SELECT transition_id FROM lane2_session_handover_transitions
             WHERE host = ?1 AND member = ?2
             ORDER BY created_at_ms DESC, transition_id DESC",
        )?;
        let rows = stmt.query_map(params![host, member], |r| r.get::<_, String>(0))?;
        for r in rows {
            ids.push(r?);
        }
    }
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(t) = load_transition(store, &id)? {
            out.push(t);
        }
    }
    Ok(out)
}

/// 发起自动换会话：固定交接编号与版本、直接准备正文负载、检查宿主能力。
/// Bootstrap only from a caller-supplied *trusted host context*, never a model
/// argument. The service binds this context to a verified principal and workspace.
/// An existing incumbent is never replaced by this helper.
pub fn begin_auto_handover_with_trusted_session(
    store:&mut MemoryStore,req:&BeginAutoHandoverRequest,trusted_session_id:&str,
)->Result<BeginAutoHandoverOutcome>{
    init_lane2_auto_handover(store)?;
    let sid=non_empty("trusted_session_id",trusted_session_id)?;
    let host=non_empty("host",&req.host)?;
    let member=non_empty("member",&req.member)?;
    let purpose=non_empty("purpose",&req.purpose)?;
    store.core().execute_batch("BEGIN IMMEDIATE")?;
    let result=(||->Result<BeginAutoHandoverOutcome>{
        if get_host_session_binding(store,host,member,purpose)?.is_none(){
            check_session_workspace_incumbent(store,host,sid,member,req.workspace_id)?;
            check_host_member_incumbent(store,host,sid,member,req.workspace_id)?;
            let count=store.core().execute(
                "INSERT INTO lane2_host_session_bindings(host,member,purpose,workspace_id,active_host_session_id,updated_at_ms)
                 VALUES (?1,?2,?3,?4,?5,?6)",
                params![host,member,purpose,req.workspace_id,sid,req.now_ms],
            )?;
            if count!=1{return Err(MemoryError::Conflict("initial host binding did not apply".into()))}
        }
        begin_auto_handover(store,req)
    })();
    match result {
        Ok(out)=>{if let Err(e)=store.core().execute_batch("COMMIT"){let _=store.core().execute_batch("ROLLBACK");return Err(e.into())}Ok(out)}
        Err(e)=>{let _=store.core().execute_batch("ROLLBACK");Err(e)}
    }
}

/// Validate existing native session/workspace proof without repairing or overwriting it.
fn check_session_workspace_incumbent(store:&MemoryStore,host:&str,sid:&str,member:&str,workspace:i64)->Result<bool>{
    let has_table:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='lane2_session_workspace_bindings')",[],|r|r.get(0))?;
    if !has_table{return Ok(false)}
    let existing:Option<(i64,String)>=store.core().query_row(
        "SELECT workspace_id,bound_by FROM lane2_session_workspace_bindings WHERE host=?1 AND session_id=?2",
        params![host,sid],|r|Ok((r.get(0)?,r.get(1)?))
    ).optional()?;
    if let Some((w,m))=existing{
        if w!=workspace||m!=member{return Err(MemoryError::Conflict("session already bound to a different workspace or member".into()))}
        return Ok(true)
    }
    Ok(false)
}
fn check_host_member_incumbent(store:&MemoryStore,host:&str,sid:&str,member:&str,workspace:i64)->Result<()>{
    let conflict:bool=store.core().query_row(
        "SELECT EXISTS(SELECT 1 FROM lane2_host_session_bindings
         WHERE host=?1 AND active_host_session_id=?2 AND (member<>?3 OR workspace_id IS NOT ?4))",
        params![host,sid,member,workspace],|r|r.get(0))?;
    if conflict{return Err(MemoryError::Conflict("session already active for another member or workspace".into()))}
    Ok(())
}

/// 此时绝对不改绑旧会话；缺能力则记录 FallbackManual 并保持旧绑定。
pub fn begin_auto_handover(
    store: &mut MemoryStore,
    req: &BeginAutoHandoverRequest,
) -> Result<BeginAutoHandoverOutcome> {
    init_lane2_auto_handover(store)?;
    let transition_id = non_empty("transition_id", &req.transition_id)?;
    let host = non_empty("host", &req.host)?;
    let member = non_empty("member", &req.member)?;
    let purpose = non_empty("purpose", &req.purpose)?;
    let protocol_tag = non_empty("protocol_tag", &req.capabilities.protocol_tag)?;
    let source_identity = non_empty("source_identity", &req.capabilities.source_identity)?;

    if load_transition(store, transition_id)?.is_some() {
        return Err(MemoryError::Conflict(format!(
            "transition_id already exists: {transition_id}"
        )));
    }

    // 校验工作区成员权限且未归档
    let ws = store.get_workspace_for(member, req.workspace_id)?;
    if ws.archived {
        return Err(MemoryError::Conflict("workspace is archived".into()));
    }

    // 校验交接记录属于该工作区（按工作区互读，不引入私人交接或接收人接受流程）
    let handover_ws_id: Option<i64> = store
        .core()
        .query_row(
            "SELECT workspace_id FROM phase4_work_handovers WHERE handover_id = ?1",
            [req.handover_internal_id],
            |r| r.get(0),
        )
        .optional()?;
    match handover_ws_id {
        None => {
            return Err(MemoryError::NotFound(format!(
                "handover not found: {}",
                req.handover_internal_id
            )));
        }
        Some(hw) if hw != req.workspace_id => {
            return Err(MemoryError::Forbidden(
                "handover does not belong to target workspace".into(),
            ));
        }
        Some(_) => {}
    }

    let obj = store
        .get_object(req.handover_internal_id)?
        .ok_or_else(|| MemoryError::NotFound("handover object missing".into()))?;
    if obj.deleted || obj.forgotten {
        return Err(MemoryError::Conflict(
            "handover is deleted or forgotten".into(),
        ));
    }

    let versions = store.list_versions(req.handover_internal_id)?;
    let pinned_ver = match req.handover_version_no {
        Some(vno) => versions
            .into_iter()
            .find(|v| v.version_no == vno)
            .ok_or_else(|| {
                MemoryError::NotFound(format!(
                    "handover version {vno} not found for {}",
                    obj.display_id
                ))
            })?,
        None => versions
            .into_iter()
            .max_by_key(|v| v.version_no)
            .ok_or_else(|| MemoryError::NotFound("handover has no versions".into()))?,
    };
    let pinned_body = pinned_ver
        .body
        .ok_or_else(|| MemoryError::Conflict("handover version body is redacted".into()))?;

    let binding = get_host_session_binding(store, host, member, purpose)?.ok_or_else(|| {
        MemoryError::NotFound(format!(
            "no active host session bound for ({host}, {member}, {purpose})"
        ))
    })?;

    if binding.workspace_id!=Some(req.workspace_id){
        return Err(MemoryError::Conflict("active host session is not bound to the requested workspace".into()));
    }
    check_session_workspace_incumbent(store,host,&binding.active_host_session_id,member,req.workspace_id)?;
    check_host_member_incumbent(store,host,&binding.active_host_session_id,member,req.workspace_id)?;

    let manual_fallback_reason = req.capabilities.missing_capability_reason();
    let initial_state = if manual_fallback_reason.is_some() {
        HandoverTransitionState::FallbackManual
    } else {
        HandoverTransitionState::PendingDispatch
    };

    store.core().execute(
        "INSERT INTO lane2_session_handover_transitions(
            transition_id, host, member, purpose, workspace_id,
            handover_internal_id, handover_display_id,
            handover_version_internal_id, handover_version_display_id, handover_version_no,
            pinned_body, old_host_session_id, new_host_session_id,
            protocol_tag, source_identity, state, failure_reason,
            created_at_ms, updated_at_ms, confirmed_at_ms
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5,
            ?6, ?7,
            ?8, ?9, ?10,
            ?11, ?12, NULL,
            ?13, ?14, ?15, ?16,
            ?17, ?17, NULL
         )",
        params![
            transition_id,
            host,
            member,
            purpose,
            req.workspace_id,
            req.handover_internal_id,
            obj.display_id,
            pinned_ver.internal_id,
            pinned_ver.display_id,
            pinned_ver.version_no,
            pinned_body,
            binding.active_host_session_id,
            protocol_tag,
            source_identity,
            initial_state.as_str(),
            manual_fallback_reason,
            req.now_ms,
        ],
    )?;

    let transition = load_transition(store, transition_id)?
        .ok_or_else(|| MemoryError::NotFound("failed to reload transition".into()))?;
    let payload = HandoverDeliveryPayload {
        transition_id: transition.transition_id.clone(),
        handover_internal_id: transition.handover_internal_id,
        handover_display_id: transition.handover_display_id.clone(),
        handover_version_internal_id: transition.handover_version_internal_id,
        handover_version_display_id: transition.handover_version_display_id.clone(),
        handover_version_no: transition.handover_version_no,
        body: transition.pinned_body.clone(),
        old_host_session_id: transition.old_host_session_id.clone(),
        protocol_tag: transition.protocol_tag.clone(),
        source_identity: transition.source_identity.clone(),
    };

    Ok(BeginAutoHandoverOutcome {
        transition,
        payload,
        manual_fallback_reason,
    })
}

/// 记录新宿主会话已建立并投递正文；此时仍保持旧会话绑定。
pub fn record_new_session_dispatch(
    store: &mut MemoryStore,
    transition_id: &str,
    new_host_session_id: &str,
    now_ms: i64,
) -> Result<SessionHandoverTransition> {
    init_lane2_auto_handover(store)?;
    let transition_id = non_empty("transition_id", transition_id)?;
    let new_host_session_id = non_empty("new_host_session_id", new_host_session_id)?;

    let current = load_transition(store, transition_id)?
        .ok_or_else(|| MemoryError::NotFound(format!("transition not found: {transition_id}")))?;
    if current.state != HandoverTransitionState::PendingDispatch {
        return Err(MemoryError::Conflict(format!(
            "cannot dispatch transition in state {}",
            current.state.as_str()
        )));
    }
    if current.old_host_session_id == new_host_session_id {
        return Err(MemoryError::InvalidArgument(
            "new_host_session_id must differ from old_host_session_id".into(),
        ));
    }

    let changed=store.core().execute(
        "UPDATE lane2_session_handover_transitions
         SET new_host_session_id = ?1, state = 'dispatched', updated_at_ms = ?2
         WHERE transition_id = ?3 AND state = 'pending_dispatch'
         AND EXISTS (SELECT 1 FROM lane2_host_session_bindings b WHERE b.host=lane2_session_handover_transitions.host
           AND b.member=lane2_session_handover_transitions.member AND b.purpose=lane2_session_handover_transitions.purpose
           AND b.workspace_id=lane2_session_handover_transitions.workspace_id
           AND b.active_host_session_id=lane2_session_handover_transitions.old_host_session_id)",
        params![new_host_session_id, now_ms, transition_id],
    )?;
    if changed!=1{return Err(MemoryError::Conflict("transition or its old binding changed; dispatch did not apply".into()))}

    load_transition(store, transition_id)?
        .ok_or_else(|| MemoryError::NotFound("transition vanished".into()))
}

/// 只有在确认新会话收到固定编号、固定版本与保留协议/来源标识的交接正文后，才原子安全换绑对应用途。
pub fn confirm_new_session_receipt_and_rebind(
    store: &mut MemoryStore,
    ack: &NewSessionReceiptAck,
    now_ms: i64,
) -> Result<SessionHandoverTransition> {
    init_lane2_auto_handover(store)?;
    let transition_id = non_empty("transition_id", &ack.transition_id)?;
    let new_sid = non_empty("new_host_session_id", &ack.new_host_session_id)?;

    store.core().execute_batch("BEGIN IMMEDIATE")?;
    let tx_res = (|| -> Result<()> {
        let current = load_transition(store, transition_id)?.ok_or_else(|| {
            MemoryError::NotFound(format!("transition not found: {transition_id}"))
        })?;
        if current.state != HandoverTransitionState::Dispatched {
            return Err(MemoryError::Conflict(format!(
                "cannot confirm transition in state {}",
                current.state.as_str()
            )));
        }
        let expected_new_sid = current
            .new_host_session_id
            .as_deref()
            .ok_or_else(|| MemoryError::Conflict("transition has no dispatched new session".into()))?;
        if expected_new_sid != new_sid {
            return Err(MemoryError::Conflict(format!(
                "ack session mismatch: expected {expected_new_sid}, got {new_sid}"
            )));
        }
        if current.handover_display_id != ack.handover_display_id
            || current.handover_version_no != ack.handover_version_no
        {
            return Err(MemoryError::Conflict(format!(
                "ack handover version mismatch: expected {} v{}, got {} v{}",
                current.handover_display_id,
                current.handover_version_no,
                ack.handover_display_id,
                ack.handover_version_no
            )));
        }
        if current.protocol_tag != ack.protocol_tag
            || current.source_identity != ack.source_identity
        {
            return Err(MemoryError::Conflict(
                "ack protocol_tag or source_identity mismatch".into(),
            ));
        }

        // CAS 校验当前活跃绑定仍是旧会话，避免覆盖并发改绑
        let w=store.get_workspace_for(&current.member,current.workspace_id)?;
        if w.archived{return Err(MemoryError::Conflict("workspace is archived".into()))}
        check_host_member_incumbent(store,&current.host,new_sid,&current.member,current.workspace_id)?;
        let existing_target=check_session_workspace_incumbent(store,&current.host,new_sid,&current.member,current.workspace_id)?;
        check_session_workspace_incumbent(store,&current.host,&current.old_host_session_id,&current.member,current.workspace_id)?;
        let updated_bindings = store.core().execute(
            "UPDATE lane2_host_session_bindings
             SET active_host_session_id = ?1, workspace_id = ?2, updated_at_ms = ?3
             WHERE host = ?4 AND member = ?5 AND purpose = ?6 AND active_host_session_id = ?7 AND workspace_id = ?2",
            params![
                new_sid,
                current.workspace_id,
                now_ms,
                current.host,
                current.member,
                current.purpose,
                current.old_host_session_id
            ],
        )?;
        if updated_bindings != 1 {
            return Err(MemoryError::Conflict(
                "active host session binding changed concurrently; refusing to overwrite".into(),
            ));
        }

        // 若已初始化 WS-02 会话工作区绑定表且旧会话有工作区绑定，则同步给新会话
        let has_ws_table: bool = store
            .core()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='lane2_session_workspace_bindings')",
                [],
                |r| r.get::<_, i64>(0),
            )?
            != 0;
        if has_ws_table && !existing_target {
            let changed=store.core().execute(
                "INSERT INTO lane2_session_workspace_bindings(host, session_id, workspace_id, bound_by, bound_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                params![current.host, new_sid, current.workspace_id, current.member, now_ms],
            )?;
            if changed!=1{return Err(MemoryError::Conflict("new workspace binding did not apply".into()))}
        }

        let changed=store.core().execute(
            "UPDATE lane2_session_handover_transitions
             SET state = 'rebound', updated_at_ms = ?1, confirmed_at_ms = ?1
             WHERE transition_id = ?2 AND state = 'dispatched'",
            params![now_ms, transition_id],
        )?;
        if changed!=1{return Err(MemoryError::Conflict("confirmation did not apply; rolling back binding".into()))}
        Ok(())
    })();

    match tx_res {
        Ok(()) => {
            if let Err(e) = store.core().execute_batch("COMMIT") {
                let _ = store.core().execute_batch("ROLLBACK");
                return Err(e.into());
            }
            load_transition(store, transition_id)?
                .ok_or_else(|| MemoryError::NotFound("transition vanished".into()))
        }
        Err(e) => {
            let _ = store.core().execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

/// 投递失败或未收到有效确认：标记 FailedKeptOld，严格保持旧会话绑定不变。
pub fn fail_handover_transition(
    store: &mut MemoryStore,
    transition_id: &str,
    reason: &str,
    now_ms: i64,
) -> Result<SessionHandoverTransition> {
    init_lane2_auto_handover(store)?;
    let transition_id = non_empty("transition_id", transition_id)?;
    let reason = non_empty("reason", reason)?;
    let current = load_transition(store, transition_id)?
        .ok_or_else(|| MemoryError::NotFound(format!("transition not found: {transition_id}")))?;
    match current.state {
        HandoverTransitionState::PendingDispatch | HandoverTransitionState::Dispatched => {}
        other => {
            return Err(MemoryError::Conflict(format!(
                "cannot fail transition in terminal state {}",
                other.as_str()
            )));
        }
    }
    let changed=store.core().execute(
        "UPDATE lane2_session_handover_transitions
         SET state = 'failed_kept_old', failure_reason = ?1, updated_at_ms = ?2
         WHERE transition_id = ?3 AND state IN ('pending_dispatch','dispatched')",
        params![reason, now_ms, transition_id],
    )?;
    if changed!=1{return Err(MemoryError::Conflict("transition state changed; failure did not apply".into()))}
    load_transition(store, transition_id)?
        .ok_or_else(|| MemoryError::NotFound("transition vanished".into()))
}

/// 用纯库内 Transport 驱动完整自动换会话状态机（不唤醒任何真实宿主）。
pub fn execute_auto_handover_with_transport<T: SessionSwitchTransport>(
    store: &mut MemoryStore,
    req: &BeginAutoHandoverRequest,
    transport: &mut T,
    confirm_now_ms: i64,
) -> Result<SessionHandoverTransition> {
    let begun = begin_auto_handover(store, req)?;
    if begun.transition.state == HandoverTransitionState::FallbackManual {
        return Ok(begun.transition);
    }
    match transport.open_and_deliver(&begun.payload) {
        Ok((new_sid, maybe_ack)) => {
            let dispatched = record_new_session_dispatch(
                store,
                &begun.transition.transition_id,
                &new_sid,
                confirm_now_ms,
            )?;
            match maybe_ack {
                Some(ack) => match confirm_new_session_receipt_and_rebind(store, &ack, confirm_now_ms) {
                    Ok(rebound) => Ok(rebound),
                    Err(err) => fail_handover_transition(
                        store,
                        &dispatched.transition_id,
                        &format!("receipt validation failed: {err}"),
                        confirm_now_ms,
                    ),
                },
                None => fail_handover_transition(
                    store,
                    &dispatched.transition_id,
                    "new session did not confirm receipt",
                    confirm_now_ms,
                ),
            }
        }
        Err(reason) => fail_handover_transition(
            store,
            &begun.transition.transition_id,
            &reason,
            confirm_now_ms,
        ),
    }
}
