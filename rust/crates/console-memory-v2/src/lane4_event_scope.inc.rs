// Explicit legacy event scope and same-scope parent projection.
#[derive(Debug, Clone)]
struct LegacyEventScopeProof {
    scope: String,
    owner: Option<String>,
    workspace: String,
    member: String,
    evidence_ref: String,
}
fn validate_event_scope_schema(c: &Connection) -> Result<()> {
    for col in [
        "scope",
        "owner_agent_id",
        "workspace_key",
        "parent_event_id",
    ] {
        if !column_exists(c, "event_anchors", col)? {
            return Err(MemoryError::Conflict(
                "verified event source missing tracked scope/parent fields".into(),
            ));
        }
    }
    Ok(())
}
fn persist_event_scope_source(store: &MemoryStore, p: &MigrationPolicy) -> Result<()> {
    if let Some(e) = &p.shared_event_scope_evidence_ref {
        store.core().execute("INSERT INTO lane4_shared_event_source(source_db,evidence_ref) VALUES(?1,?2) ON CONFLICT(source_db) DO NOTHING",params![p.source_db_label,e])?;
        let got: String = store.core().query_row(
            "SELECT evidence_ref FROM lane4_shared_event_source WHERE source_db=?1",
            [&p.source_db_label],
            |r| r.get(0),
        )?;
        if got != *e {
            return Err(MemoryError::Conflict("event scope policy differs".into()));
        }
    }
    Ok(())
}
fn event_scope_evidence(store: &MemoryStore, db: &str) -> Result<Option<String>> {
    Ok(store
        .core()
        .query_row(
            "SELECT evidence_ref FROM lane4_shared_event_source WHERE source_db=?1",
            [db],
            |r| r.get(0),
        )
        .optional()?)
}
fn proven_event_scope(
    store: &MemoryStore,
    c: &Connection,
    db: &str,
    old: &str,
) -> Result<Option<(String, String, Option<SharedLegacyScope>)>> {
    let Some(evidence_ref) = event_scope_evidence(store, db)? else {
        return Ok(proven_scope(c, "event_anchors", old)?.map(|(m, w)| (m, w, None)));
    };
    let (scope, owner, workspace): (String, Option<String>, String) = c.query_row(
        "SELECT scope,owner_agent_id,workspace_key FROM event_anchors WHERE id=?1",
        [old],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if workspace.trim().is_empty() || bound_workspace(store, db, &workspace)?.is_none() {
        return Ok(None);
    }
    let member = match scope.as_str() {
        "shared" => "shared".into(),
        "personal" | "private" | "agent-private" => {
            let Some(m) = owner
                .as_deref()
                .filter(|s| !s.trim().is_empty() && *s != "shared")
            else {
                return Ok(None);
            };
            m.to_owned()
        }
        _ => return Ok(None),
    };
    let proof = LegacyEventScopeProof {
        scope,
        owner,
        workspace: workspace.clone(),
        member: member.clone(),
        evidence_ref: evidence_ref.clone(),
    };
    Ok(Some((
        member,
        workspace,
        Some(SharedLegacyScope {
            track: String::new(),
            scope: String::new(),
            agent_key: None,
            workspace_key: None,
            author_id: None,
            author_name: None,
            evidence_ref,
            memo: None,
            entry: None,
            event: Some(proof),
        }),
    )))
}
fn record_event_scope(
    store: &MemoryStore,
    db: &str,
    old: &str,
    iid: i64,
    ws: &str,
    p: &LegacyEventScopeProof,
    event_id: Option<i64>,
) -> Result<()> {
    let scope:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_layer_scope WHERE object_internal_id=?1 AND layer='event' AND member=?2 AND workspace=?3)",params![iid,p.member,ws],|r|r.get(0))?;
    if !scope || ws.is_empty() {
        return Err(MemoryError::Conflict("event actual scope missing".into()));
    }
    if let Some(eid) = event_id {
        let model:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane1_event_anchors e JOIN content_objects o ON o.display_id=e.display_id WHERE e.event_id=?1 AND o.internal_id=?2 AND e.workspace=?3 AND e.created_by=?4)",params![eid,iid,ws,p.member],|r|r.get(0))?;
        if !model {
            return Err(MemoryError::Conflict("event actual anchor mismatch".into()));
        }
        if p.member == "shared" {
            store.core().execute("INSERT INTO memory_shared_event_scope(event_id,visibility,source_evidence_ref) VALUES(?1,'workspace',?2) ON CONFLICT(event_id) DO NOTHING",params![eid,p.evidence_ref])?;
        }
    }
    store.core().execute("INSERT INTO lane4_event_scope_evidence(target_internal_id,source_db,old_id,old_scope,old_owner_agent_id,old_workspace_key,evidence_ref,event_id) VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(target_internal_id) DO NOTHING",params![iid,db,old,p.scope,p.owner,p.workspace,p.evidence_ref,event_id])?;
    if !verify_event_scope(store, db, old, iid, ws, p)? {
        return Err(MemoryError::Conflict("event scope evidence differs".into()));
    }
    Ok(())
}
fn verify_event_scope(
    store: &MemoryStore,
    db: &str,
    old: &str,
    iid: i64,
    ws: &str,
    p: &LegacyEventScopeProof,
) -> Result<bool> {
    let model:Option<i64>=store.core().query_row("SELECT e.event_id FROM lane1_event_anchors e JOIN content_objects o ON o.display_id=e.display_id WHERE o.internal_id=?1 AND e.workspace=?2 AND e.created_by=?3",params![iid,ws,p.member],|r|r.get(0)).optional()?;
    let archived:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane1_object_archive_state WHERE object_internal_id=?1 AND archived<>0)",[iid],|r|r.get(0))?;
    let marker = match model {
        Some(eid) => {
            let m:Option<(String,String)>=store.core().query_row("SELECT visibility,source_evidence_ref FROM memory_shared_event_scope WHERE event_id=?1",[eid],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
            if p.member == "shared" {
                m == Some(("workspace".into(), p.evidence_ref.clone()))
            } else {
                m.is_none()
            }
        }
        None => archived,
    };
    let forensic:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_event_scope_evidence WHERE target_internal_id=?1 AND source_db=?2 AND old_id=?3 AND old_scope=?4 AND old_owner_agent_id IS ?5 AND old_workspace_key=?6 AND evidence_ref=?7 AND event_id IS ?8)",params![iid,db,old,p.scope,p.owner,p.workspace,p.evidence_ref,model],|r|r.get(0))?;
    Ok(marker && forensic)
}
fn event_parent_projection_inputs(
    store: &MemoryStore,
    sdb: &str,
    so: &str,
    ddb: &str,
    dold: &str,
    sd: &str,
    dd: &str,
    sm: &str,
    sw: &str,
    dm: &str,
    dw: &str,
) -> Result<Option<(i64, i64, String)>> {
    let (Some(se), Some(de)) = (
        event_scope_evidence(store, sdb)?,
        event_scope_evidence(store, ddb)?,
    ) else {
        return Ok(None);
    };
    if sm != dm || sw != dw || sw.is_empty() {
        return Ok(None);
    }
    let ev = |display: &str| -> Result<Option<i64>> {
        let id:Option<i64>=store.core().query_row("SELECT event_id FROM lane1_event_anchors WHERE display_id=?1 AND created_by=?2 AND workspace=?3",params![display,sm,sw],|r|r.get(0)).optional()?;
        if let Some(id) = id {
            if sm == "shared" {
                let has:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_shared_event_scope WHERE event_id=?1 AND visibility='workspace')",[id],|r|r.get(0))?;
                if !has {
                    return Ok(None);
                }
            }
        }
        Ok(id)
    };
    let (Some(child), Some(parent)) = (ev(sd)?, ev(dd)?) else {
        return Ok(None);
    };
    if child == parent {
        return Ok(None);
    }
    Ok(Some((
        child,
        parent,
        format!("legacy same-scope parent {sdb}:{so}->{ddb}:{dold}; source={se}; parent={de}"),
    )))
}
fn try_project_event_parent(
    store: &MemoryStore,
    link: i64,
    sdb: &str,
    so: &str,
    ddb: &str,
    dold: &str,
    sd: &str,
    dd: &str,
    sm: &str,
    sw: &str,
    dm: &str,
    dw: &str,
    created: Option<i64>,
) -> Result<bool> {
    if event_scope_evidence(store, sdb)?.is_none() || event_scope_evidence(store, ddb)?.is_none() {
        return Ok(false);
    }
    let (Some((child, parent, evidence)), Some(time)) = (
        event_parent_projection_inputs(store, sdb, so, ddb, dold, sd, dd, sm, sw, dm, dw)?,
        created,
    ) else {
        relation_projection(
            store,
            link,
            "gap",
            "event parent lacks matching active verified scope/time",
        )?;
        return Ok(true);
    };
    let cycle:bool=store.core().query_row("WITH RECURSIVE ancestors(id) AS (SELECT ?1 UNION SELECT p.parent_event_id FROM lane1_event_parents p JOIN ancestors a ON p.child_event_id=a.id) SELECT EXISTS(SELECT 1 FROM ancestors WHERE id=?2)",params![parent,child],|r|r.get(0))?;
    if cycle {
        relation_projection(store, link, "gap", "event parent would form a cycle")?;
        return Ok(true);
    }
    store.core().execute("INSERT INTO lane1_event_parents(child_event_id,parent_event_id,linked_at_ms,source_evidence_ref) VALUES(?1,?2,?3,?4) ON CONFLICT(child_event_id) DO NOTHING",params![child,parent,time,evidence])?;
    if !verify_projected_event_parent(store, link, sdb, so, ddb, dold, sd, dd, sm, sw, dm, dw)? {
        return Err(MemoryError::Conflict(
            "event parent projection differs".into(),
        ));
    }
    relation_projection(
        store,
        link,
        "materialized",
        "actual lane1 event parent (same verified owner/workspace)",
    )?;
    Ok(true)
}
fn verify_projected_event_parent(
    store: &MemoryStore,
    link: i64,
    sdb: &str,
    so: &str,
    ddb: &str,
    dold: &str,
    sd: &str,
    dd: &str,
    sm: &str,
    sw: &str,
    dm: &str,
    dw: &str,
) -> Result<bool> {
    let Some((child, parent, evidence)) =
        event_parent_projection_inputs(store, sdb, so, ddb, dold, sd, dd, sm, sw, dm, dw)?
    else {
        return Ok(false);
    };
    let time: Option<i64> = store.core().query_row(
        "SELECT created_at_ms FROM lane4_migration_links WHERE id=?1",
        [link],
        |r| r.get(0),
    )?;
    Ok(store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane1_event_parents WHERE child_event_id=?1 AND parent_event_id=?2 AND linked_at_ms IS ?3 AND source_evidence_ref=?4)",params![child,parent,time,evidence],|r|r.get(0))?)
}

