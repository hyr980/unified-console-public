// SPDX-License-Identifier: GPL-3.0-only
//! 隔离服务召回入口的精确可见范围。
//! 仅在服务调用期间启用；直接调用内核模块时保持原有行为。
use std::cell::RefCell;
use std::collections::BTreeSet;

use rusqlite::OptionalExtension;

use crate::{ContentObject, MemoryError, MemoryLayer, MemoryStore, Result, TranscriptEntry};

#[derive(Debug, Clone)]
pub struct ServiceScope {
    pub member: String,
    pub workspace: String,
}

thread_local! {
    static ACTIVE: RefCell<Option<ServiceScope>> = const { RefCell::new(None) };
}

pub struct ScopeGuard {
    previous: Option<ServiceScope>,
    _not_send: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        ACTIVE.with(|a| *a.borrow_mut() = previous);
    }
}


/// Resolve a trusted fixed host/service scope to its stable registered key.
/// Exact known path identity/alias only; never register or add membership.
/// Opaque synthetic scopes are allowed only in a registry-free isolated store.
pub const GLOBAL_READONLY_SCOPE:&str="__uc_v2_global_read_only_scope__";
/// Unknown opaque external scope may see only independently marked global
/// memory; this is never used for capture or other writes.
pub fn unregistered_opaque_global_fallback(store:&MemoryStore,member:&str,requested:&str)->Result<bool>{
    let opaque=!requested.trim().is_empty()&&!requested.starts_with("WS-")&&requested!=GLOBAL_READONLY_SCOPE
        &&!requested.contains('/')&&!requested.contains('\\')&&requested.as_bytes().get(1)!=Some(&b':');
    Ok(opaque&&store.p4_any_workspace()?&&store.p4_recall_scope(member,requested)?.is_none())
}
pub fn canonical_fixed_workspace(store:&MemoryStore, member:&str, requested:&str)->Result<String>{
    store.ensure_content_reads_allowed()?;
    if member.trim().is_empty() || member=="shared" || requested.trim().is_empty() || requested==GLOBAL_READONLY_SCOPE {
        return Err(MemoryError::Forbidden("fixed caller scope missing".into()));
    }
    match store.p4_recall_scope(member,requested)? {
        Some((_,stable,_,false,true))=>Ok(stable),
        Some(_)=>Err(MemoryError::Forbidden("workspace is archived or caller has no registered grant".into())),
        None=>{
            let path_like=requested.starts_with('/') || requested.starts_with('\\')
                || requested.as_bytes().get(1)==Some(&b':') || requested.contains('/') || requested.contains('\\');
            if path_like || requested.starts_with("WS-") || store.p4_any_workspace()? {
                Err(MemoryError::Forbidden("unknown workspace: exact registered path or stable identity required".into()))
            } else {Ok(requested.to_string())}
        }
    }
}
/// Workspace administration has its own explicit target/member checks and
/// must preserve its archived/conflict reporting. Only an entirely unknown
/// fixed scope is disabled at that dispatcher; known scope is not a grant.
pub fn maintenance_fixed_scope_known(store:&MemoryStore,member:&str,requested:&str)->bool{
    canonical_fixed_workspace(store,member,requested).is_ok()
       || store.p4_recall_scope(member,requested).ok().flatten().is_some()
}
pub fn enter(store: &MemoryStore, member: &str, workspace: &str) -> Result<ScopeGuard> {
    store.ensure_content_reads_allowed()?;
    if !store.p4_item_workspace_allowed(member, workspace)? {
        return Err(MemoryError::Forbidden(
            "workspace is archived or member has no access".into(),
        ));
    }
    let scope = ServiceScope {
        member: member.to_string(),
        workspace: workspace.to_string(),
    };
    let previous = ACTIVE.with(|a| a.borrow_mut().replace(scope));
    Ok(ScopeGuard {
        previous,
        _not_send: std::marker::PhantomData,
    })
}

pub fn table(store: &MemoryStore, name: &str) -> Result<bool> {
    Ok(store.core().query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name],
        |r| r.get(0),
    )?)
}

pub fn gate(store: &MemoryStore) -> Result<i64> {
    store.ensure_content_reads_allowed()
}

pub fn now_ms(store: &MemoryStore) -> i64 {
    store.now_ms()
}

/// Migration-only evidence; never grants workspace membership or exposes EP/TX.
pub fn register_legacy_shared_scope(store: &MemoryStore, id: i64, workspace: &str,
    visibility: &str, source_author: &str, evidence_ref: &str) -> Result<()> {
    if !matches!(visibility, "workspace" | "user-global")
        || (visibility == "workspace" && workspace.trim().is_empty())
        || (visibility == "user-global" && !workspace.is_empty())
        || evidence_ref.trim().is_empty() {
        return Err(MemoryError::InvalidArgument("invalid shared visibility evidence".into()));
    }
    let valid: bool = store.core().query_row(
        "SELECT EXISTS(SELECT 1 FROM memory_layer_scope s JOIN content_objects o
           ON o.internal_id=s.object_internal_id WHERE o.internal_id=?1 AND s.member='shared'
           AND s.workspace=?2 AND o.prefix IN ('ST','LT','PM') AND o.deleted=0 AND o.forgotten=0)",
        rusqlite::params![id,workspace], |r|r.get(0))?;
    if !valid { return Err(MemoryError::Forbidden("shared source must be an ordinary exact-scope object".into())); }
    store.core().execute_batch("CREATE TABLE IF NOT EXISTS memory_shared_scope(
        object_internal_id INTEGER PRIMARY KEY, visibility TEXT NOT NULL CHECK(visibility IN ('workspace','user-global')),
        source_author TEXT NOT NULL, evidence_ref TEXT NOT NULL)")?;
    let prior: Option<(String,String,String)> = store.core().query_row(
        "SELECT visibility,source_author,evidence_ref FROM memory_shared_scope WHERE object_internal_id=?1",
        [id], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    let wanted = (visibility.to_string(),source_author.to_string(),evidence_ref.to_string());
    if let Some(p) = prior {
        if p == wanted { return Ok(()); }
        return Err(MemoryError::Conflict("shared evidence changed".into()));
    }
    store.core().execute("INSERT INTO memory_shared_scope VALUES(?1,?2,?3,?4)",
        rusqlite::params![id,visibility,source_author,evidence_ref])?;
    Ok(())
}

/// Only persisted explicit shared ordinary objects; historical rows need evidence.
pub fn shared_visible(store:&MemoryStore,id:i64,scope:&ServiceScope)->Result<bool> {
    let row:Option<(String,String)> = store.core().query_row(
        "SELECT s.workspace,o.prefix FROM memory_layer_scope s JOIN content_objects o
         ON o.internal_id=s.object_internal_id WHERE o.internal_id=?1 AND s.member='shared'",
         [id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    let Some((ws,prefix))=row else{return Ok(false)};
    if !matches!(prefix.as_str(),"ST"|"LT"|"PM") {return Ok(false)}
    let evidence:Option<String> = if table(store,"memory_shared_scope")? {
        store.core().query_row("SELECT visibility FROM memory_shared_scope WHERE object_internal_id=?1",
            [id],|r|r.get(0)).optional()?
    } else {None};
    let migrated: bool = store.core().query_row(
        "SELECT EXISTS(SELECT 1 FROM offline_id_map WHERE new_internal_id=?1)",[id],|r|r.get(0))?;
    let mode = match evidence.as_deref() {
        Some("workspace") if !ws.is_empty() => "workspace",
        Some("user-global") if ws.is_empty() => "user-global",
        None if !migrated && !ws.is_empty() => "workspace",
        None if !migrated && ws.is_empty() => "user-global",
        _ => return Ok(false)
    };
    if !store.p4_item_workspace_allowed(&scope.member,&scope.workspace)? {return Ok(false)}
    if mode=="user-global" { return Ok(true) }
    if scope.workspace==GLOBAL_READONLY_SCOPE || ws != scope.workspace { return Ok(false) }
    // For historical shared content, require a real explicit grant. Native explicit
    // shared objects retain the existing trusted configured workspace behavior.
    match store.p4_recall_scope(&scope.member,&ws)? {
        Some((_,_,_,archived,allowed))=>Ok(!archived&&allowed),
        None=>Ok(!migrated && evidence.is_none()),
    }
}

/// Kernel callers with explicit actor+scope lists use the same evidence gate
/// as service calls; no workspace list means only explicitly global shared.
pub fn shared_in_workspaces(store:&MemoryStore,id:i64,member:&str,workspaces:&[&str])->Result<bool>{
    if member.is_empty() || member=="shared" {return Ok(false)}
    if workspaces.is_empty(){return shared_visible(store,id,&ServiceScope{member:member.into(),workspace:String::new()})}
    for w in workspaces {
        if shared_visible(store,id,&ServiceScope{member:member.into(),workspace:(*w).into()})?{return Ok(true)}
    }
    Ok(false)
}

pub fn allow_shared_object(store:&MemoryStore,id:i64)->Result<bool> {
    match active(){Some(s)=>shared_visible(store,id,&s),None=>Ok(false)}
}

/// Offline migration-only evidence: old per-member global permanent memos.
pub fn register_legacy_member_global_scope(store:&MemoryStore,id:i64,member:&str,source_author:&str,evidence_ref:&str)->Result<()> {
    if member.trim().is_empty() || member=="shared" || evidence_ref.trim().is_empty() {
        return Err(MemoryError::InvalidArgument("invalid member-global PM evidence".into()));
    }
    let valid:bool=store.core().query_row(
        "SELECT EXISTS(SELECT 1 FROM memory_layer_scope s JOIN content_objects o ON o.internal_id=s.object_internal_id
         WHERE o.internal_id=?1 AND s.member=?2 AND s.workspace='' AND s.layer='permanent'
          AND o.prefix='PM' AND o.deleted=0 AND o.forgotten=0)",rusqlite::params![id,member],|r|r.get(0))?;
    if !valid {return Err(MemoryError::Forbidden("member-global source must be exact private PM".into()))}
    store.core().execute_batch("CREATE TABLE IF NOT EXISTS memory_member_global_scope(
      object_internal_id INTEGER PRIMARY KEY,source_author TEXT NOT NULL,evidence_ref TEXT NOT NULL)")?;
    let prior:Option<(String,String)>=store.core().query_row(
        "SELECT source_author,evidence_ref FROM memory_member_global_scope WHERE object_internal_id=?1",[id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    let wanted=(source_author.to_string(),evidence_ref.to_string());
    if let Some(p)=prior {if p==wanted{return Ok(())}return Err(MemoryError::Conflict("member-global PM evidence changed".into()))}
    store.core().execute("INSERT INTO memory_member_global_scope VALUES(?1,?2,?3)",rusqlite::params![id,source_author,evidence_ref])?;
    Ok(())
}

pub fn member_global_visible(store:&MemoryStore,id:i64,scope:&ServiceScope)->Result<bool>{
    if scope.member.is_empty() || scope.member=="shared" {return Ok(false)}
    let valid:bool=store.core().query_row(
        "SELECT EXISTS(SELECT 1 FROM memory_layer_scope s JOIN content_objects o ON o.internal_id=s.object_internal_id
          WHERE o.internal_id=?1 AND s.member=?2 AND s.workspace='' AND s.layer='permanent' AND o.prefix='PM')",
         rusqlite::params![id,scope.member],|r|r.get(0))?;
    if !valid || !store.p4_item_workspace_allowed(&scope.member,&scope.workspace)? {return Ok(false)}
    let marked:bool=if table(store,"memory_member_global_scope")?{
        store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_member_global_scope WHERE object_internal_id=?1 AND length(trim(evidence_ref))>0)",[id],|r|r.get(0))?
    }else{false};
    // Existing native explicit PM scope is retained. Imported empty workspace
    // without a verified memo marker is not evidence of member-global visibility.
    let migrated:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM offline_id_map WHERE new_internal_id=?1)",[id],|r|r.get(0))?;
    Ok(marked || !migrated)
}

pub fn object(
    store: &MemoryStore,
    id: i64,
    scope: &ServiceScope,
    include_archived: bool,
) -> Result<Option<ContentObject>> {
    let owner: Option<(String, String)> = store
        .core()
        .query_row(
            "SELECT member, workspace FROM memory_layer_scope WHERE object_internal_id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if (scope.workspace==GLOBAL_READONLY_SCOPE || !matches!(owner, Some((ref m, ref w)) if m != "shared" && *m == scope.member && *w == scope.workspace))
        && !shared_visible(store,id,scope)? && !member_global_visible(store,id,scope)? {
        return Ok(None);
    }
    let Some(o) = store.get_object(id)? else {
        return Ok(None);
    };
    if o.prefix==crate::Prefix::Pm && matches!(owner,Some((ref m,ref w)) if m!="shared" && w.is_empty())
        && !member_global_visible(store,id,scope)? {return Ok(None)}
    if MemoryLayer::from_prefix(o.prefix).is_none()
        || o.deleted
        || o.forgotten
        || o.body.is_none()
        || store.is_forgotten(id)?
    {
        return Ok(None);
    }
    if !include_archived {
        if table(store, "lane1_object_archive_state")? {
            let archived: bool = store.core().query_row(
                "SELECT EXISTS(SELECT 1 FROM lane1_object_archive_state WHERE object_internal_id=?1 AND archived<>0)",
                [id], |r| r.get(0),
            )?;
            if archived {
                return Ok(None);
            }
        }
        if crate::recall_ext::expansion_expired(
            store,
            &o,
            store.now_ms(),
            &crate::recall_ext::RecallPolicy::default(),
        )? {
            return Ok(None);
        }
    }
    Ok(Some(o))
}

pub fn transcript(
    store: &MemoryStore,
    id: i64,
    scope: &ServiceScope,
) -> Result<Option<TranscriptEntry>> {
    if scope.workspace==GLOBAL_READONLY_SCOPE {return Ok(None);}
    let mut scopes: Vec<(String, String)> = Vec::new();
    {
        let mut st = store.transcript().prepare(
            "SELECT member, workspace, source_status FROM formal_capture_sources WHERE transcript_internal_id=?1",
        )?;
        let rows = st.query_map([id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (m, w, status) = row?;
            if status != "active" {
                return Ok(None);
            }
            scopes.push((m, w));
        }
    }
    {
        // An offline map retains the original source alias for forensic identity.
        // Only an exact source-specific binding to the active formal workspace
        // can reconcile it; it may never create or widen the caller's grant.
        let formal_matches = !scopes.is_empty() && scopes.iter().all(|(m,w)| *m==scope.member && *w==scope.workspace);
        let mut st = store.core().prepare("SELECT member, workspace, source_db, item_type FROM offline_id_map WHERE new_internal_id=?1")?;
        for row in st.query_map([id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
        })? {
            let (m,w,source_db,item_type)=row?;
            if m!=scope.member { return Ok(None); }
            if w==scope.workspace { scopes.push((m,w)); continue; }
            if !formal_matches || item_type!="transcript_messages" || !table(store,"lane4_workspace_bindings")? || !table(store,"phase4_workspaces")? { return Ok(None); }
            let bound:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_workspace_bindings b JOIN phase4_workspaces ws ON ws.workspace_id=b.workspace_internal_id AND ws.scope_key=b.scope_key AND ws.archived=0 WHERE b.source_db=?1 AND b.legacy_workspace=?2 AND b.scope_key=?3 AND TRIM(b.evidence_ref)<>'' AND EXISTS(SELECT 1 FROM phase4_workspace_members g WHERE g.workspace_id=ws.workspace_id AND g.member=?4))",rusqlite::params![source_db,w,scope.workspace,m],|r|r.get(0))?;
            if !bound { return Ok(None); }
            scopes.push((m,scope.workspace.clone()));
        }
    }
    if scopes.is_empty()
        || !scopes
            .iter()
            .all(|(m, w)| *m == scope.member && *w == scope.workspace)
    {
        return Ok(None);
    }
    let Some(t) = store.get_transcript(id)? else {
        return Ok(None);
    };
    if t.forgotten || t.body.is_none() || store.is_forgotten(id)? {
        return Ok(None);
    }
    Ok(Some(t))
}

fn active() -> Option<ServiceScope> {
    ACTIVE.with(|a| a.borrow().clone())
}

pub fn allow_object(store: &MemoryStore, id: i64) -> Result<bool> {
    match active() {
        Some(s) => Ok(object(store, id, &s, false)?.is_some()),
        None => Ok(true),
    }
}

pub fn allow_transcript(store: &MemoryStore, id: i64) -> Result<bool> {
    match active() {
        Some(s) => Ok(transcript(store, id, &s)?.is_some()),
        None => Ok(true),
    }
}

pub fn allow_source(store: &MemoryStore, id: Option<i64>) -> Result<bool> {
    let Some(s) = active() else { return Ok(true) };
    let Some(id) = id else { return Ok(false) };
    if object(store, id, &s, false)?.is_some() {
        return Ok(true);
    }
    Ok(transcript(store, id, &s)?.is_some())
}

pub fn allow_exact_workspace(workspace: &str) -> bool {
    active().map_or(true, |s| s.workspace == workspace)
}

fn ids(store: &MemoryStore, sql: &str, id: i64) -> Result<Vec<i64>> {
    let mut st = store.core().prepare(sql)?;
    let rows = st.query_map([id], |r| r.get::<_, i64>(0))?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Topic metadata is global in the kernel. Expose it only when the subtree
/// contains a live object in the caller's exact scope.
pub fn topic_visible(store: &MemoryStore, topic: i64, scope: &ServiceScope) -> Result<bool> {
    if !table(store, "lane1_topics")? {
        return Ok(false);
    }
    let mut queue = vec![topic];
    let mut seen = BTreeSet::new();
    while let Some(t) = queue.pop() {
        if !seen.insert(t) {
            continue;
        }
        for o in ids(
            store,
            "SELECT object_internal_id FROM lane1_object_topics WHERE topic_id=?1",
            t,
        )? {
            if object(store, o, scope, false)?.is_some() {
                return Ok(true);
            }
        }
        queue.extend(ids(
            store,
            "SELECT topic_id FROM lane1_topics WHERE parent_topic_id=?1 AND merged_into_topic_id IS NULL",
            t,
        )?);
    }
    Ok(false)
}

pub fn allow_topic(store: &MemoryStore, topic: i64) -> Result<bool> {
    match active() {
        Some(s) => topic_visible(store, topic, &s),
        None => Ok(true),
    }
}

/// Shared event anchors are visible only to actual granted members of their
/// exact registered workspace. Marker-less migrated shared anchors fail closed.
pub fn event_visible(store:&MemoryStore,event:i64,scope:&ServiceScope)->Result<bool>{
    if scope.workspace==GLOBAL_READONLY_SCOPE||scope.member.trim().is_empty()||scope.member=="shared"||!store.p4_item_workspace_allowed(&scope.member,&scope.workspace)?{return Ok(false);}
    let owner:Option<(String,String,String)>=store.core().query_row("SELECT created_by,workspace,display_id FROM lane1_event_anchors WHERE event_id=?1",[event],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    let Some((member,ws,display))=owner else{return Ok(false)};
    if ws!=scope.workspace||member.trim().is_empty(){return Ok(false);}
    // Imported anchors also have a core EV object; honor its tombstone/archive.
    let core:Option<(i64,i64,i64)>=store.core().query_row("SELECT internal_id,deleted,forgotten FROM content_objects WHERE display_id=?1 AND prefix='EV'",[&display],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    if let Some((iid,deleted,forgotten))=core{if deleted!=0||forgotten!=0||store.is_forgotten(iid)?{return Ok(false);} let exact:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_layer_scope WHERE object_internal_id=?1 AND member=?2 AND workspace=?3)",rusqlite::params![iid,member,ws],|r|r.get(0))?;if !exact{return Ok(false);}if table(store,"lane1_object_archive_state")?{let archived:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane1_object_archive_state WHERE object_internal_id=?1 AND archived<>0)",[iid],|r|r.get(0))?;if archived{return Ok(false);}}}
    if member!="shared"{return Ok(member==scope.member);}
    if ws.is_empty()||!table(store,"memory_shared_event_scope")?{return Ok(false);}
    let marker:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_shared_event_scope WHERE event_id=?1 AND visibility='workspace' AND TRIM(source_evidence_ref)<>'')",[event],|r|r.get(0))?;
    if !marker{return Ok(false);}
    match store.p4_recall_scope(&scope.member,&ws)?{Some((_,stable,_,archived,allowed))=>Ok(stable==ws&&!archived&&allowed),None=>Ok(false)}
}
pub fn event_in_workspaces(store:&MemoryStore,event:i64,member:&str,workspaces:&[&str])->Result<bool>{
    if let Some(scope)=active(){return Ok(scope.member==member&&workspaces.iter().any(|w|*w==scope.workspace)&&event_visible(store,event,&scope)?);}
    if workspaces.is_empty(){return event_visible(store,event,&ServiceScope{member:member.into(),workspace:String::new()});}
    for ws in workspaces{if event_visible(store,event,&ServiceScope{member:member.into(),workspace:(*ws).into()})?{return Ok(true);}}Ok(false)
}
pub fn allow_event(store:&MemoryStore,event:i64)->Result<bool>{match active(){Some(s)=>event_visible(store,event,&s),None=>Ok(true)}}

pub fn allow_event_link(owner: &str, workspace: &str) -> bool {
    active().map_or(true, |s| s.member == owner && s.workspace == workspace)
}

pub fn is_active() -> bool {
    ACTIVE.with(|a| a.borrow().is_some())
}
