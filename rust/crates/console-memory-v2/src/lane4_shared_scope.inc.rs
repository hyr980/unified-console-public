// Opt-in legacy items visibility proof. Other old source tables keep existing scope rules.
#[derive(Debug, Clone)]
struct SharedLegacyScope {
    track: String,
    scope: String,
    agent_key: Option<String>,
    workspace_key: Option<String>,
    author_id: Option<String>,
    author_name: Option<String>,
    evidence_ref: String,
    memo: Option<MemoScopeProof>,
    entry: Option<ResidentEntryScopeProof>,
    event: Option<LegacyEventScopeProof>,
}
impl SharedLegacyScope {
    fn visibility(&self) -> &str {
        &self.scope
    }
    fn author(&self) -> &str {
        self.author_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.author_name.as_deref().filter(|s| !s.trim().is_empty()))
            .unwrap_or("")
    }
}
fn persist_shared_scope_source(store: &MemoryStore, p: &MigrationPolicy) -> Result<()> {
    if let Some(e) = &p.shared_scope_evidence_ref {
        if p.legacy_handover_source || e.trim().is_empty() {
            return Err(MemoryError::InvalidArgument(
                "shared source needs explicitly verified ordinary item visibility".into(),
            ));
        }
        store.core().execute("INSERT INTO lane4_shared_scope_source(source_db,evidence_ref) VALUES(?1,?2) ON CONFLICT(source_db) DO NOTHING",params![p.source_db_label,e])?;
        let actual: String = store.core().query_row(
            "SELECT evidence_ref FROM lane4_shared_scope_source WHERE source_db=?1",
            [&p.source_db_label],
            |r| r.get(0),
        )?;
        if actual != *e {
            return Err(MemoryError::Conflict(
                "legacy shared source policy differs".into(),
            ));
        }
    }
    Ok(())
}
fn validate_shared_scope_schema(c: &Connection) -> Result<()> {
    let items = table_exists(c, "items")?;
    let entries = table_exists(c, "entries")?;
    if !items && !entries {
        return Err(MemoryError::Conflict(
            "verified shared source has no tracked items/resident entries".into(),
        ));
    }
    if items {
        for name in [
            "track",
            "scope",
            "agent_key",
            "workspace_key",
            "author_id",
            "author_name",
        ] {
            if !column_exists(c, "items", name)? {
                return Err(MemoryError::Conflict(
                    "verified shared item source missing tracked scope/author column".into(),
                ));
            }
        }
    }
    if entries {
        for name in ["track", "scope", "agent_key", "workspace_key"] {
            if !column_exists(c, "entries", name)? {
                return Err(MemoryError::Conflict(
                    "verified resident source missing tracked scope column".into(),
                ));
            }
        }
    }
    Ok(())
}
fn proven_scope_with_shared(
    store: &MemoryStore,
    c: &Connection,
    db: &str,
    table: &str,
    old: &str,
    prefix: Prefix,
) -> Result<Option<(String, String, Option<SharedLegacyScope>)>> {
    if table=="items" && prefix==Prefix::Ho {if let Some(e)=handover_scope_source(store,db)? {let _=e;return Ok(handover_scope_values(c,old)?.and_then(|(a,w,_)|Some((a?,w?,None))))}}
    if table == "event_anchors" && prefix == Prefix::Ev {
        return proven_event_scope(store, c, db, old);
    }
    if table == "memos" && prefix == Prefix::Pm {
        return proven_memo_scope(store, c, db, old);
    }
    if table == "entries" && prefix == Prefix::Pm {
        return proven_resident_scope(store, c, db, old);
    }
    if table != "items" || !matches!(prefix, Prefix::St | Prefix::Lt | Prefix::Pm) {
        return Ok(proven_scope(c, table, old)?.map(|(m, w)| (m, w, None)));
    }
    let e: Option<String> = store
        .core()
        .query_row(
            "SELECT evidence_ref FROM lane4_shared_scope_source WHERE source_db=?1",
            [db],
            |r| r.get(0),
        )
        .optional()?;
    let Some(evidence_ref) = e else {
        return Ok(proven_scope(c, table, old)?.map(|(m, w)| (m, w, None)));
    };
    let row:Option<(String,String,Option<String>,Option<String>,Option<String>,Option<String>)>=c.query_row(
   "SELECT track,scope,agent_key,workspace_key,author_id,author_name FROM items WHERE id=?1",[old],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).optional()?;
    let Some((track, scope, agent_key, workspace_key, author_id, author_name)) = row else {
        return Ok(None);
    };
    // Tracked old http_api::item_visible_to gates visibility by explicit scope/agentKey, not by track.
    // Existing user/persona ordinary records have equally explicit scope; reject only unrecognized tracks.
    if !matches!(track.as_str(), "agent" | "user" | "persona") {
        return Ok(None);
    }
    let owner = agent_key
        .as_deref()
        .filter(|s| !s.trim().is_empty() && *s != "shared");
    let ws = workspace_key.as_deref().filter(|s| !s.trim().is_empty());
    let proof = SharedLegacyScope {
        track: track.clone(),
        scope: scope.clone(),
        agent_key: agent_key.clone(),
        workspace_key: workspace_key.clone(),
        author_id,
        author_name,
        evidence_ref,
        memo: None,
        entry: None,
        event: None,
    };
    match scope.as_str() {
        "user-global" => Ok(Some(("shared".into(), String::new(), Some(proof)))),
        "workspace" => {
            let Some(w) = ws else { return Ok(None) };
            if bound_workspace(store, db, w)?.is_none() {
                return Ok(None);
            }
            if agent_key.as_deref().unwrap_or("").trim().is_empty() {
                Ok(Some(("shared".into(), w.into(), Some(proof))))
            } else {
                Ok(owner.map(|m| (m.into(), w.into(), None)))
            }
        }
        "agent-private" => {
            let Some(m) = owner else { return Ok(None) };
            match ws {
                Some(w) if bound_workspace(store, db, w)?.is_some() => {
                    Ok(Some((m.into(), w.into(), None)))
                }
                Some(_) => Ok(None),
                None => Ok(Some((m.into(), String::new(), None))),
            }
        }
        _ => Ok(None),
    }
}
fn record_shared_scope(
    store: &MemoryStore,
    db: &str,
    old: &str,
    iid: i64,
    ws: &str,
    proof: &SharedLegacyScope,
) -> Result<()> {
    if let Some(m) = &proof.memo {
        return record_memo_scope(store, db, old, iid, ws, m);
    }
    if let Some(e) = &proof.entry {
        return record_resident_scope(store, db, old, iid, ws, e);
    }
    let o = store
        .get_object(iid)?
        .ok_or_else(|| MemoryError::Conflict("shared target absent".into()))?;
    if o.deleted
        || o.forgotten
        || !matches!(o.prefix, Prefix::St | Prefix::Lt | Prefix::Pm)
        || (proof.visibility() == "user-global" && !ws.is_empty())
        || (proof.visibility() == "workspace" && ws.is_empty())
    {
        return Err(MemoryError::Conflict("shared target invalid".into()));
    }
    let scoped:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_layer_scope s JOIN lane4_read_projection p ON p.target_internal_id=s.object_internal_id WHERE s.object_internal_id=?1 AND s.member='shared' AND s.workspace=?2 AND p.source_db=?3 AND p.source_table='items' AND p.old_id=?4 AND p.projection_kind='scope' AND p.state='materialized')",params![iid,ws,db,old],|r|r.get(0))?;
    if !scoped {
        return Err(MemoryError::Conflict(
            "shared target scope proof absent".into(),
        ));
    }
    // Same authoritative marker schema as recall service helper. Keep original routing/author
    // fields separately; agent_key is not fabricated as a writer. Archived objects retain marker.
    store.core().execute("INSERT INTO memory_shared_scope(object_internal_id,visibility,source_author,evidence_ref) VALUES(?1,?2,?3,?4) ON CONFLICT(object_internal_id) DO NOTHING",params![iid,proof.visibility(),proof.author(),proof.evidence_ref])?;
    store.core().execute("INSERT INTO lane4_shared_scope_evidence(target_internal_id,source_db,old_id,old_track,old_scope,old_agent_key,old_workspace_key,old_author_id,old_author_name,evidence_ref) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) ON CONFLICT(target_internal_id) DO NOTHING",params![iid,db,old,proof.track,proof.scope,proof.agent_key,proof.workspace_key,proof.author_id,proof.author_name,proof.evidence_ref])?;
    if !verify_shared_scope(store, db, "items", old, iid, ws, Some(proof))? {
        return Err(MemoryError::Conflict(
            "legacy shared marker or provenance differs".into(),
        ));
    }
    Ok(())
}
fn verify_shared_scope(
    store: &MemoryStore,
    db: &str,
    table: &str,
    old: &str,
    iid: i64,
    ws: &str,
    proof: Option<&SharedLegacyScope>,
) -> Result<bool> {
    if table == "event_anchors" {
        if let Some(e) = proof.and_then(|p| p.event.as_ref()) {
            return verify_event_scope(store, db, old, iid, ws, e);
        }
        return Ok(true);
    }
    if table == "event_anchors" {
        if let Some(e) = proof.and_then(|p| p.event.as_ref()) {
            return verify_event_scope(store, db, old, iid, ws, e);
        }
        return Ok(true);
    }
    if table == "memos" {
        if let Some(m) = proof.and_then(|p| p.memo.as_ref()) {
            return verify_memo_scope(store, db, old, iid, ws, m);
        }
        return Ok(true);
    }
    if table == "entries" {
        if let Some(e) = proof.and_then(|p| p.entry.as_ref()) {
            return verify_resident_scope(store, db, old, iid, ws, e);
        }
        return Ok(true);
    }
    if table != "items" {
        return Ok(true);
    }
    let enabled: bool = store.core().query_row(
        "SELECT EXISTS(SELECT 1 FROM lane4_shared_scope_source WHERE source_db=?1)",
        [db],
        |r| r.get(0),
    )?;
    if !enabled {
        return Ok(true);
    }
    if let Some(p) = proof {
        let marker:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_shared_scope m JOIN memory_layer_scope s ON s.object_internal_id=m.object_internal_id WHERE m.object_internal_id=?1 AND m.visibility=?2 AND m.source_author=?3 AND m.evidence_ref=?4 AND s.member='shared' AND s.workspace=?5)",params![iid,p.visibility(),p.author(),p.evidence_ref,ws],|r|r.get(0))?;
        let forensic:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_shared_scope_evidence WHERE target_internal_id=?1 AND source_db=?2 AND old_id=?3 AND old_track=?4 AND old_scope=?5 AND old_agent_key IS ?6 AND old_workspace_key IS ?7 AND old_author_id IS ?8 AND old_author_name IS ?9 AND evidence_ref=?10)",params![iid,db,old,p.track,p.scope,p.agent_key,p.workspace_key,p.author_id,p.author_name,p.evidence_ref],|r|r.get(0))?;
        Ok(marker && forensic)
    } else {
        Ok(!store.core().query_row(
            "SELECT EXISTS(SELECT 1 FROM memory_shared_scope WHERE object_internal_id=?1)",
            [iid],
            |r| r.get::<_, bool>(0),
        )?)
    }
}
