// Explicit static-bucket semantics from verified namespace, never inferred from source_item_id.
#[derive(Debug, Clone)]
struct MemoScopeProof {
    kind: String,
    verified_owner: Option<String>,
    old_owner: Option<String>,
    old_shared: i64,
    old_source_item_id: Option<i64>,
    member: String,
    shared: bool,
    evidence_ref: String,
}
impl MemoScopeProof {
    fn author(&self) -> &str {
        self.old_owner
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("")
    }
}
fn validate_memo_scope_policy(p: &VerifiedLegacyMemoScopePolicy, handover: bool) -> Result<()> {
    let valid = match p.kind.as_str() {
        "user" => p.source_owner_member.is_none(),
        "agent" => p
            .source_owner_member
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty() && s != "shared"),
        _ => false,
    };
    if handover || !valid || p.evidence_ref.trim().is_empty() {
        return Err(MemoryError::InvalidArgument(
            "static memo scope requires explicit verified user/agent bucket identity".into(),
        ));
    }
    Ok(())
}
fn validate_memo_scope_schema(c: &Connection) -> Result<()> {
    for col in ["owner_agent", "shared", "source_item_id"] {
        if !column_exists(c, "memos", col)? {
            return Err(MemoryError::Conflict(
                "verified memo bucket missing tracked scope fields".into(),
            ));
        }
    }
    Ok(())
}
fn persist_memo_scope_source(store: &MemoryStore, p: &MigrationPolicy) -> Result<()> {
    if let Some(m) = &p.memo_scope_policy {
        validate_memo_scope_policy(m, p.legacy_handover_source)?;
        store.core().execute("INSERT INTO lane4_memo_scope_source(source_db,kind,source_owner_member,evidence_ref) VALUES(?1,?2,?3,?4) ON CONFLICT(source_db) DO NOTHING",params![p.source_db_label,m.kind,m.source_owner_member,m.evidence_ref])?;
        let actual:(String,Option<String>,String)=store.core().query_row("SELECT kind,source_owner_member,evidence_ref FROM lane4_memo_scope_source WHERE source_db=?1",[&p.source_db_label],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
        if actual
            != (
                m.kind.clone(),
                m.source_owner_member.clone(),
                m.evidence_ref.clone(),
            )
        {
            return Err(MemoryError::Conflict(
                "memo bucket scope policy differs on replay".into(),
            ));
        }
    }
    Ok(())
}
fn proven_memo_scope(
    store: &MemoryStore,
    c: &Connection,
    db: &str,
    old: &str,
) -> Result<Option<(String, String, Option<SharedLegacyScope>)>> {
    let p:Option<(String,Option<String>,String)>=store.core().query_row("SELECT kind,source_owner_member,evidence_ref FROM lane4_memo_scope_source WHERE source_db=?1",[db],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    let Some((kind, verified_owner, evidence_ref)) = p else {
        return Ok(None);
    };
    let (old_owner, old_shared, old_source_item_id): (Option<String>, i64, Option<i64>) = c
        .query_row(
            "SELECT owner_agent,shared,source_item_id FROM memos WHERE id=?1",
            [old],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
    if !matches!(old_shared, 0 | 1) {
        return Ok(None);
    }
    let (member, shared) = match kind.as_str() {
        "user" if old_shared == 1 => ("shared".to_owned(), true),
        "user" => {
            let Some(m) = old_owner
                .as_deref()
                .filter(|m| !m.trim().is_empty() && *m != "shared")
            else {
                return Ok(None);
            };
            (m.to_owned(), false)
        }
        "agent" => {
            let Some(m) = verified_owner
                .as_ref()
                .filter(|m| !m.trim().is_empty() && *m != "shared")
            else {
                return Ok(None);
            };
            (m.clone(), false)
        }
        _ => return Ok(None),
    };
    let proof = MemoScopeProof {
        kind,
        verified_owner,
        old_owner,
        old_shared,
        old_source_item_id,
        member: member.clone(),
        shared,
        evidence_ref: evidence_ref.clone(),
    };
    Ok(Some((
        member,
        String::new(),
        Some(SharedLegacyScope {
            track: String::new(),
            scope: String::new(),
            agent_key: None,
            workspace_key: None,
            author_id: None,
            author_name: None,
            evidence_ref,
            memo: Some(proof),
            entry: None,
            event: None,
        }),
    )))
}
fn record_memo_scope(
    store: &MemoryStore,
    db: &str,
    old: &str,
    iid: i64,
    ws: &str,
    p: &MemoScopeProof,
) -> Result<()> {
    let obj = store
        .get_object(iid)?
        .ok_or_else(|| MemoryError::Conflict("memo scope target absent".into()))?;
    if obj.prefix != Prefix::Pm || obj.deleted || obj.forgotten || !ws.is_empty() {
        return Err(MemoryError::Conflict(
            "static memo target must be live PM and global".into(),
        ));
    }
    let scoped:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_layer_scope s JOIN lane4_read_projection p ON p.target_internal_id=s.object_internal_id WHERE s.object_internal_id=?1 AND s.layer='permanent' AND s.member=?2 AND s.workspace='' AND p.source_db=?3 AND p.source_table='memos' AND p.old_id=?4 AND p.projection_kind='scope' AND p.state='materialized')",params![iid,p.member,db,old],|r|r.get(0))?;
    if !scoped {
        return Err(MemoryError::Conflict(
            "static memo actual scope proof absent".into(),
        ));
    }
    if p.shared {
        store.core().execute("INSERT INTO memory_shared_scope(object_internal_id,visibility,source_author,evidence_ref) VALUES(?1,'user-global',?2,?3) ON CONFLICT(object_internal_id) DO NOTHING",params![iid,p.author(),p.evidence_ref])?;
    } else {
        store.core().execute("INSERT INTO memory_member_global_scope(object_internal_id,source_author,evidence_ref) VALUES(?1,?2,?3) ON CONFLICT(object_internal_id) DO NOTHING",params![iid,p.author(),p.evidence_ref])?;
    }
    store.core().execute("INSERT INTO lane4_memo_scope_evidence(target_internal_id,source_db,old_id,source_kind,verified_source_owner,old_owner_agent,old_shared,old_source_item_id,evidence_ref) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9) ON CONFLICT(target_internal_id) DO NOTHING",params![iid,db,old,p.kind,p.verified_owner,p.old_owner,p.old_shared,p.old_source_item_id,p.evidence_ref])?;
    if !verify_memo_scope(store, db, old, iid, ws, p)? {
        return Err(MemoryError::Conflict(
            "static memo marker/evidence differs".into(),
        ));
    }
    Ok(())
}
fn verify_memo_scope(
    store: &MemoryStore,
    db: &str,
    old: &str,
    iid: i64,
    ws: &str,
    p: &MemoScopeProof,
) -> Result<bool> {
    if !ws.is_empty() {
        return Ok(false);
    }
    let actual:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_layer_scope WHERE object_internal_id=?1 AND layer='permanent' AND member=?2 AND workspace='')",params![iid,p.member],|r|r.get(0))?;
    let shared:Option<(String,String,String)>=store.core().query_row("SELECT visibility,source_author,evidence_ref FROM memory_shared_scope WHERE object_internal_id=?1",[iid],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    let private:Option<(String,String)>=store.core().query_row("SELECT source_author,evidence_ref FROM memory_member_global_scope WHERE object_internal_id=?1",[iid],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    let marker = if p.shared {
        shared
            == Some((
                "user-global".into(),
                p.author().into(),
                p.evidence_ref.clone(),
            ))
            && private.is_none()
    } else {
        private == Some((p.author().into(), p.evidence_ref.clone())) && shared.is_none()
    };
    let forensic:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_memo_scope_evidence WHERE target_internal_id=?1 AND source_db=?2 AND old_id=?3 AND source_kind=?4 AND verified_source_owner IS ?5 AND old_owner_agent IS ?6 AND old_shared=?7 AND old_source_item_id IS ?8 AND evidence_ref=?9)",params![iid,db,old,p.kind,p.verified_owner,p.old_owner,p.old_shared,p.old_source_item_id,p.evidence_ref],|r|r.get(0))?;
    Ok(actual && marker && forensic)
}
