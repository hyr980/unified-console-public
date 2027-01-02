// Old competitive event_kind determines ST; old tier itself is not the R2 layer.
fn infer_lifecycle_item_prefix(
    handover: bool,
    domain: &str,
    tier: &str,
    inject: &str,
    category: &str,
    event_kind: Option<&str>,
    opted: bool,
) -> (Prefix, &'static str) {
    let (prefix, kind) = infer_item_prefix(handover, domain, tier, inject, category);
    if !opted || matches!(prefix, Prefix::Ho | Prefix::Pm) {
        return (prefix, kind);
    }
    if event_kind.is_some_and(|s| !s.trim().is_empty()) {
        (Prefix::St, "short_term")
    } else {
        (Prefix::Lt, "long_term")
    }
}
fn validate_lifecycle_schema(c: &Connection) -> Result<()> {
    for col in [
        "tier",
        "event_kind",
        "domain",
        "inject_kind",
        "category",
        "title",
        "body",
        "summary",
    ] {
        if !column_exists(c, "items", col)? {
            return Err(MemoryError::Conflict(
                "verified old lifecycle source missing tracked item fields".into(),
            ));
        }
    }
    Ok(())
}
fn persist_item_lifecycle_source(store: &MemoryStore, p: &MigrationPolicy) -> Result<()> {
    if let Some(e) = &p.legacy_item_lifecycle_evidence_ref {
        if e.trim().is_empty() {
            return Err(MemoryError::InvalidArgument(
                "item lifecycle source evidence required".into(),
            ));
        }
        store.core().execute("INSERT INTO lane4_item_lifecycle_source(source_db,evidence_ref,legacy_handover_source) VALUES(?1,?2,?3) ON CONFLICT(source_db) DO NOTHING",params![p.source_db_label,e,p.legacy_handover_source])?;
        let actual:(String,bool)=store.core().query_row("SELECT evidence_ref,legacy_handover_source FROM lane4_item_lifecycle_source WHERE source_db=?1",[&p.source_db_label],|r|Ok((r.get(0)?,r.get(1)?)))?;
        if actual != (e.clone(), p.legacy_handover_source) {
            return Err(MemoryError::Conflict(
                "item lifecycle policy differs".into(),
            ));
        }
        for ((table, old), ev) in &p.correction_evidence_refs {
            if table != "items" {
                continue;
            }
            let (body, _) = p
                .corrections
                .get(&(table.clone(), old.clone()))
                .ok_or_else(|| {
                    MemoryError::Conflict("correction proof has no exact correction".into())
                })?;
            if ev.trim().is_empty() {
                return Err(MemoryError::InvalidArgument(
                    "item correction evidence absent".into(),
                ));
            }
            store.core().execute("INSERT INTO lane4_item_correction_evidence(source_db,old_id,corrected_body,evidence_ref) VALUES(?1,?2,?3,?4) ON CONFLICT(source_db,old_id) DO NOTHING",params![p.source_db_label,old,body,ev])?;
            let actual:(String,String)=store.core().query_row("SELECT corrected_body,evidence_ref FROM lane4_item_correction_evidence WHERE source_db=?1 AND old_id=?2",params![p.source_db_label,old],|r|Ok((r.get(0)?,r.get(1)?)))?;
            if actual != (body.clone(), ev.clone()) {
                return Err(MemoryError::Conflict(
                    "item correction evidence differs".into(),
                ));
            }
        }
    }
    Ok(())
}
fn is_verified_sentence_shape(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || text.chars().any(|c| c as u32 == 10 || c as u32 == 13) || t.starts_with('#')
    {
        return false;
    }
    let chars: Vec<char> = t.chars().collect();
    for (i, ch) in chars.iter().enumerate() {
        let closes = chars[i + 1..].iter().all(|c| {
            matches!(
                c,
                '。' | '！' | '？' | '!' | '?' | '”' | '’' | '"' | ')' | '）' | ']' | '】'
            )
        });
        if matches!(ch, '。' | '！' | '？' | '!' | '?') && !closes {
            return false;
        }
        if *ch == '.' && chars.get(i + 1).is_some_and(|c| c.is_whitespace()) && !closes {
            return false;
        }
    }
    true
}
#[derive(Debug, PartialEq)]
struct ItemLifecycleProjection {
    tier: Option<String>,
    event_kind: Option<String>,
    title: String,
    body: Option<String>,
    summary: Option<String>,
    layer: String,
    semantic_state: String,
    source_evidence: String,
    correction_evidence: Option<String>,
    revision: i64,
    version: i64,
}
fn expected_item_lifecycle_projection(
    store: &MemoryStore,
    c: &Connection,
    db: &str,
    old: &str,
    iid: i64,
    disp: &Disposition,
) -> Result<Option<ItemLifecycleProjection>> {
    let src:Option<(String,bool)>=store.core().query_row("SELECT evidence_ref,legacy_handover_source FROM lane4_item_lifecycle_source WHERE source_db=?1",[db],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    let Some((source_evidence, handover)) = src else {
        return Ok(None);
    };
    let (tier,event_kind,title,body,summary,domain,inject,category):(Option<String>,Option<String>,String,Option<String>,Option<String>,Option<String>,Option<String>,String)=c.query_row("SELECT tier,event_kind,title,body,summary,domain,inject_kind,category FROM items WHERE id=?1",[old],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?)))?;
    let (prefix, _) = infer_lifecycle_item_prefix(
        handover,
        domain.as_deref().unwrap_or("memory"),
        tier.as_deref().unwrap_or("dynamic"),
        inject.as_deref().unwrap_or("none"),
        &category,
        event_kind.as_deref(),
        true,
    );
    let object = store
        .get_object(iid)?
        .ok_or_else(|| MemoryError::Conflict("item lifecycle target absent".into()))?;
    if object.prefix != prefix {
        return Err(MemoryError::Conflict(
            "actual item prefix differs from verified old lifecycle".into(),
        ));
    }
    let layer = match prefix {
        Prefix::St => "short_term",
        Prefix::Lt => "long_term",
        Prefix::Pm => "permanent",
        Prefix::Ho => "handover",
        _ => return Err(MemoryError::Conflict("invalid ordinary item layer".into())),
    }
    .to_owned();
    let (revision,version,current):(i64,i64,String)=store.core().query_row("SELECT content_revision,current_version_internal_id,body FROM content_objects WHERE internal_id=?1",[iid],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    let proof:Option<(String,String)>=store.core().query_row("SELECT corrected_body,evidence_ref FROM lane4_item_correction_evidence WHERE source_db=?1 AND old_id=?2",params![db,old],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    let verified = prefix == Prefix::St
        && *disp == Disposition::Corrected
        && proof.as_ref().is_some_and(|(b, e)| {
            b == &current && !e.trim().is_empty() && is_verified_sentence_shape(b)
        });
    let semantic_state = if prefix != Prefix::St {
        "not_applicable"
    } else if verified {
        "verified_corrected"
    } else {
        "pending_semantic_review"
    }
    .to_owned();
    Ok(Some(ItemLifecycleProjection {
        tier,
        event_kind,
        title,
        body,
        summary,
        layer,
        semantic_state,
        source_evidence,
        correction_evidence: proof.map(|(_, e)| e),
        revision,
        version,
    }))
}
fn record_item_lifecycle_projection(
    store: &MemoryStore,
    c: &Connection,
    db: &str,
    old: &str,
    iid: i64,
    disp: &Disposition,
) -> Result<()> {
    let Some(p) = expected_item_lifecycle_projection(store, c, db, old, iid, disp)? else {
        return Ok(());
    };
    store.core().execute("INSERT INTO lane4_item_lifecycle_projection(target_internal_id,source_db,old_id,old_tier,old_event_kind,old_title,old_body,old_summary,new_layer,semantic_state,source_evidence_ref,correction_evidence_ref,content_revision,version_internal_id)
 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14) ON CONFLICT(target_internal_id) DO NOTHING",params![iid,db,old,p.tier,p.event_kind,p.title,p.body,p.summary,p.layer,p.semantic_state,p.source_evidence,p.correction_evidence,p.revision,p.version])?;
    if !verify_item_lifecycle_projection(store, c, db, old, iid, disp)? {
        return Err(MemoryError::Conflict(
            "item lifecycle marker differs".into(),
        ));
    }
    Ok(())
}
fn verify_item_lifecycle_projection(
    store: &MemoryStore,
    c: &Connection,
    db: &str,
    old: &str,
    iid: i64,
    disp: &Disposition,
) -> Result<bool> {
    let Some(p) = expected_item_lifecycle_projection(store, c, db, old, iid, disp)? else {
        return Ok(true);
    };
    Ok(store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_item_lifecycle_projection WHERE target_internal_id=?1 AND source_db=?2 AND old_id=?3 AND old_tier IS ?4 AND old_event_kind IS ?5 AND old_title=?6 AND old_body IS ?7 AND old_summary IS ?8 AND new_layer=?9 AND semantic_state=?10 AND source_evidence_ref=?11 AND correction_evidence_ref IS ?12 AND content_revision=?13 AND version_internal_id=?14)",params![iid,db,old,p.tier,p.event_kind,p.title,p.body,p.summary,p.layer,p.semantic_state,p.source_evidence,p.correction_evidence,p.revision,p.version],|r|r.get(0))?)
}
