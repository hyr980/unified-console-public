// Offline event association must match the existing native reader's permission
// contract. Never manufacture a grant or broaden target visibility.
#[derive(Debug)]
struct LegacyEventLinkScope {
    event_id:i64,
    target_id:i64,
    target_kind:String,
    owner_member:String,
    workspace:String,
    visibility:&'static str,
}

fn event_link_scope(
    store:&MemoryStore,event_db:&str,event_old:&str,event_display:&str,
    event_member:&str,event_ws:&str,target_id:i64,target_kind:&str,
    target_member:&str,target_ws:&str,
)->Result<Option<LegacyEventLinkScope>>{
    use console_memory_v2::recall_service_scope::{ServiceScope,event_visible,object,shared_visible,transcript};
    let ordinary=matches!(target_kind,"ST"|"LT"|"PM");
    if !ordinary&&!matches!(target_kind,"EP"|"TX"){return Ok(None);}
    if event_member.trim().is_empty()||event_ws.trim().is_empty()||target_member.trim().is_empty(){return Ok(None);}
    let event:Option<i64>=store.core().query_row("SELECT event_id FROM lane1_event_anchors WHERE display_id=?1 AND created_by=?2 AND workspace=?3",
        params![event_display,event_member,event_ws],|r|r.get(0)).optional()?;
    let Some(event_id)=event else{return Ok(None)};
    let shared_event=event_member=="shared";
    let shared_target=target_member=="shared";
    let expanded=shared_event||shared_target;
    if expanded {
        // A formerly private legacy event is not reclassified from a link.
        // Expanded cases require explicit source event scope proof materialized
        // with the exact actual anchor, not just an owner/workspace fallback.
        let source_proven:bool=store.core().query_row(
            "SELECT EXISTS(SELECT 1 FROM lane4_event_scope_evidence e JOIN lane4_shared_event_source s ON s.source_db=e.source_db AND s.evidence_ref=e.evidence_ref WHERE e.source_db=?1 AND e.old_id=?2 AND e.event_id=?3 AND TRIM(e.evidence_ref)<>'')",
            params![event_db,event_old,event_id],|r|r.get(0))?;
        if !source_proven{return Ok(None);}
        let registered:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM phase4_workspaces WHERE scope_key=?1 AND archived=0)",[event_ws],|r|r.get(0))?;
        if !registered{return Ok(None);}
        if shared_event {
            let marker:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_shared_event_scope WHERE event_id=?1 AND visibility='workspace' AND TRIM(source_evidence_ref)<>'')",[event_id],|r|r.get(0))?;
            if !marker{return Ok(None);}
        }
    }
    let visibility=if shared_target {
        if !ordinary{return Ok(None);}
        // The only global link supported by the native reader is an expressly
        // shared ordinary item. A private/global PM is not a global exception.
        let marker:Option<String>=store.core().query_row("SELECT visibility FROM memory_shared_scope WHERE object_internal_id=?1 AND TRIM(COALESCE(evidence_ref,''))<>''",
            [target_id],|r|r.get(0)).optional()?;
        if !(target_ws==event_ws&&marker.as_deref()==Some("workspace") ||
            target_ws.is_empty()&&marker.as_deref()==Some("user-global")){return Ok(None);}
        "shared"
    }else{
        if target_ws!=event_ws||(!shared_event&&target_member!=event_member){return Ok(None);}
        "private"
    };
    let actor=if !shared_event{event_member.to_owned()}
        else if !shared_target{target_member.to_owned()}
        else{
            let actor:Option<String>=store.core().query_row("SELECT m.member FROM phase4_workspace_members m JOIN phase4_workspaces w ON w.workspace_id=m.workspace_id WHERE w.scope_key=?1 AND w.archived=0 AND m.member<>'' AND m.member<>'shared' ORDER BY m.member LIMIT 1",[event_ws],|r|r.get(0)).optional()?;
            let Some(actor)=actor else{return Ok(None)};actor
        };
    let caller=ServiceScope{member:actor.clone(),workspace:event_ws.into()};
    if !event_visible(store,event_id,&caller)?{return Ok(None);}
    if target_kind=="TX"{
        if visibility!="private"||transcript(store,target_id,&caller)?.is_none(){return Ok(None);}
    }else{
        if shared_target&&!shared_visible(store,target_id,&caller)?{return Ok(None);}
        if object(store,target_id,&caller,false)?.is_none(){return Ok(None);}
        if target_kind=="EP"{
            let formal:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane1_episodic_meta WHERE object_internal_id=?1 AND owner_member=?2 AND is_formal=1)",params![target_id,target_member],|r|r.get(0))?;
            if !formal{return Ok(None);}
        }
    }
    Ok(Some(LegacyEventLinkScope{event_id,target_id,target_kind:target_kind.into(),owner_member:target_member.into(),workspace:target_ws.into(),visibility}))
}
fn exact_native_event_link(store:&MemoryStore,s:&LegacyEventLinkScope)->Result<bool>{
    // event_link_scope already runs the actual per-target native read gates.
    // Check just this exact native tuple, not the entire event's links on every
    // import/verify row (which would become quadratic for large event anchors).
    Ok(store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane1_event_links WHERE event_id=?1 AND target_id=?2 AND target_kind=?3 AND owner_member=?4 AND workspace=?5 AND visibility=?6)",params![s.event_id,s.target_id,s.target_kind,s.owner_member,s.workspace,s.visibility],|r|r.get(0))?)
}