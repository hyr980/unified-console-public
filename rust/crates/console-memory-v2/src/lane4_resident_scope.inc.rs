// Explicit tracked legacy resident entries: no inference of author from routing owner.
#[derive(Debug, Clone)]
struct ResidentEntryScopeProof {
    track: String,
    scope: String,
    agent: Option<String>,
    workspace: Option<String>,
    member: String,
    visibility: Option<String>,
    evidence_ref: String,
}
fn proven_resident_scope(
    store: &MemoryStore,
    c: &Connection,
    db: &str,
    old: &str,
) -> Result<Option<(String, String, Option<SharedLegacyScope>)>> {
    let e: Option<String> = store
        .core()
        .query_row(
            "SELECT evidence_ref FROM lane4_shared_scope_source WHERE source_db=?1",
            [db],
            |r| r.get(0),
        )
        .optional()?;
    let Some(evidence_ref) = e else {
        return Ok(proven_scope(c, "entries", old)?.map(|(m, w)| (m, w, None)));
    };
    let row: (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = c.query_row(
        "SELECT track,scope,agent_key,workspace_key FROM entries WHERE id=?1",
        [old],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let (Some(track), Some(scope), agent, workspace) = row else {
        return Ok(None);
    };
    let member = match track.as_str() {
        "shared" => "shared".to_owned(),
        "agent" => {
            let Some(m) = agent
                .as_deref()
                .filter(|s| !s.trim().is_empty() && *s != "shared")
            else {
                return Ok(None);
            };
            m.to_owned()
        }
        _ => return Ok(None),
    };
    let ws = match scope.as_str() {
        "global" | "user-global" if workspace.as_deref().unwrap_or("").trim().is_empty() => {
            String::new()
        }
        "workspace" => {
            let Some(w) = workspace.as_deref().filter(|s| !s.trim().is_empty()) else {
                return Ok(None);
            };
            if bound_workspace(store, db, w)?.is_none() {
                return Ok(None);
            }
            w.to_owned()
        }
        _ => return Ok(None),
    };
    let visibility = if member == "shared" {
        Some(if ws.is_empty() {
            "user-global".into()
        } else {
            "workspace".into()
        })
    } else {
        None
    };
    let proof = ResidentEntryScopeProof {
        track,
        scope,
        agent,
        workspace,
        member: member.clone(),
        visibility,
        evidence_ref: evidence_ref.clone(),
    };
    Ok(Some((
        member,
        ws,
        Some(SharedLegacyScope {
            track: String::new(),
            scope: String::new(),
            agent_key: None,
            workspace_key: None,
            author_id: None,
            author_name: None,
            evidence_ref,
            memo: None,
            entry: Some(proof),
            event: None,
        }),
    )))
}
fn record_resident_scope(
    store: &MemoryStore,
    db: &str,
    old: &str,
    iid: i64,
    ws: &str,
    p: &ResidentEntryScopeProof,
) -> Result<()> {
    let obj = store
        .get_object(iid)?
        .ok_or_else(|| MemoryError::Conflict("resident target missing".into()))?;
    if obj.prefix != Prefix::Pm || obj.deleted || obj.forgotten {
        return Err(MemoryError::Conflict("resident target not live PM".into()));
    }
    let scoped:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_layer_scope s JOIN lane4_read_projection p ON p.target_internal_id=s.object_internal_id WHERE s.object_internal_id=?1 AND s.layer='permanent' AND s.member=?2 AND s.workspace=?3 AND p.source_db=?4 AND p.source_table='entries' AND p.old_id=?5 AND p.projection_kind='scope' AND p.state='materialized')",params![iid,p.member,ws,db,old],|r|r.get(0))?;
    if !scoped {
        return Err(MemoryError::Conflict("resident scope missing".into()));
    }
    if let Some(v) = &p.visibility {
        store.core().execute("INSERT INTO memory_shared_scope(object_internal_id,visibility,source_author,evidence_ref) VALUES(?1,?2,'',?3) ON CONFLICT(object_internal_id) DO NOTHING",params![iid,v,p.evidence_ref])?;
    } else if ws.is_empty() {
        store.core().execute("INSERT INTO memory_member_global_scope(object_internal_id,source_author,evidence_ref) VALUES(?1,'',?2) ON CONFLICT(object_internal_id) DO NOTHING",params![iid,p.evidence_ref])?;
    }
    store.core().execute("INSERT INTO lane4_resident_scope_evidence(target_internal_id,source_db,old_id,old_track,old_scope,old_agent_key,old_workspace_key,evidence_ref) VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(target_internal_id) DO NOTHING",params![iid,db,old,p.track,p.scope,p.agent,p.workspace,p.evidence_ref])?;
    if !verify_resident_scope(store, db, old, iid, ws, p)? {
        return Err(MemoryError::Conflict(
            "resident marker/evidence differs".into(),
        ));
    }
    Ok(())
}
fn verify_resident_scope(
    store: &MemoryStore,
    db: &str,
    old: &str,
    iid: i64,
    ws: &str,
    p: &ResidentEntryScopeProof,
) -> Result<bool> {
    let scoped:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_layer_scope WHERE object_internal_id=?1 AND layer='permanent' AND member=?2 AND workspace=?3)",params![iid,p.member,ws],|r|r.get(0))?;
    let shared:Option<(String,String,String)>=store.core().query_row("SELECT visibility,source_author,evidence_ref FROM memory_shared_scope WHERE object_internal_id=?1",[iid],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    let private:Option<(String,String)>=store.core().query_row("SELECT source_author,evidence_ref FROM memory_member_global_scope WHERE object_internal_id=?1",[iid],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    let marker = if let Some(v) = &p.visibility {
        shared == Some((v.clone(), String::new(), p.evidence_ref.clone())) && private.is_none()
    } else if ws.is_empty() {
        private == Some((String::new(), p.evidence_ref.clone())) && shared.is_none()
    } else {
        private.is_none() && shared.is_none()
    };
    let forensic:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_resident_scope_evidence WHERE target_internal_id=?1 AND source_db=?2 AND old_id=?3 AND old_track=?4 AND old_scope=?5 AND old_agent_key IS ?6 AND old_workspace_key IS ?7 AND evidence_ref=?8)",params![iid,db,old,p.track,p.scope,p.agent,p.workspace,p.evidence_ref],|r|r.get(0))?;
    Ok(scoped && marker && forensic)
}
