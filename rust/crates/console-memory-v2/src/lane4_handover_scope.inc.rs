fn verified_handover_author<'a>(author:Option<&'a str>,agent:Option<&str>)->Option<&'a str>{
    let a=author.filter(|s| !s.trim().is_empty() && *s==s.trim() && !matches!(s.to_ascii_lowercase().as_str(),"shared"|"default"|"unknown"|"__migration_unknown_member__"))?;
    if agent.is_some_and(|v|!v.trim().is_empty()&&v!=a){return None} Some(a)
}
fn persist_handover_scope_source(store:&MemoryStore,p:&MigrationPolicy)->Result<()> {
    store.core().execute_batch("CREATE TABLE IF NOT EXISTS lane4_handover_scope_source(source_db TEXT PRIMARY KEY,evidence_ref TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS lane4_handover_scope_evidence(target_internal_id INTEGER PRIMARY KEY,source_db TEXT NOT NULL,old_id TEXT NOT NULL,
      old_author_id TEXT,old_agent_key TEXT,old_workspace_key TEXT,verified_author TEXT,state TEXT NOT NULL,evidence_ref TEXT NOT NULL)")?;
    if let Some(e)=&p.handover_scope_evidence_ref{
        store.core().execute("INSERT OR IGNORE INTO lane4_handover_scope_source VALUES(?1,?2)",params![p.source_db_label,e])?;
        if handover_scope_source(store,&p.source_db_label)?.as_ref()!=Some(e){return Err(MemoryError::Conflict("HO source evidence differs".into()));}
    }
    Ok(())
}
fn handover_scope_source(store:&MemoryStore,db:&str)->Result<Option<String>>{
    if !table_exists(store.core(),"lane4_handover_scope_source")?{return Ok(None)}
    Ok(store.core().query_row("SELECT evidence_ref FROM lane4_handover_scope_source WHERE source_db=?1",[db],|r|r.get(0)).optional()?)
}
type HandoverSourceValues=(Option<String>,Option<String>,(Option<String>,Option<String>,Option<String>));
fn handover_scope_values(c:&Connection,old:&str)->Result<Option<HandoverSourceValues>>{
    let row:Option<(Option<String>,Option<String>,Option<String>)>=c.query_row("SELECT author_id,agent_key,workspace_key FROM items WHERE id=?1",[old],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    Ok(row.map(|(a,g,w)|{let author=verified_handover_author(a.as_deref(),g.as_deref()).map(str::to_owned);
        let ws=w.as_deref().filter(|s|!s.trim().is_empty()&&*s==s.trim()).map(str::to_owned);(author,ws,(a,g,w))}))
}
fn known_handover_scope(store:&MemoryStore,db:&str,d:&DispositionRecord,author:Option<&str>,ws:Option<&str>)->Result<bool>{
    let (Some(author),Some(ws))=(author,ws) else{return Ok(false)};
    Ok(d.legacy_status=="active"&&d.sort_time_quality=="exact"&&d.sort_time_ms.is_some()&&
       bound_workspace(store,db,ws)?.is_some()&&projected_scope(store,db,author,ws)?.is_some())
}
fn record_handover_scope(store:&MemoryStore,c:&Connection,db:&str,d:&DispositionRecord,iid:i64)->Result<()>{
    let Some(e)=handover_scope_source(store,db)? else{return Ok(())};
    let Some((author,ws,(a,g,w)))=handover_scope_values(c,&d.old_id)? else{return Err(MemoryError::Conflict("missing HO source row".into()))};
    let known=known_handover_scope(store,db,d,author.as_deref(),ws.as_deref())?;
    let state=if known{"native_exact"}else{"historical_gap"};
    store.core().execute("INSERT OR IGNORE INTO lane4_handover_scope_evidence VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",params![iid,db,d.old_id,a,g,w,author,state,e])?;
    let same:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_handover_scope_evidence WHERE target_internal_id=?1 AND source_db=?2 AND old_id=?3 AND old_author_id IS ?4 AND old_agent_key IS ?5 AND old_workspace_key IS ?6 AND verified_author IS ?7 AND state=?8 AND evidence_ref=?9)",params![iid,db,d.old_id,a,g,w,author,state,e],|r|r.get(0))?;
    if !same{return Err(MemoryError::Conflict("HO source evidence mismatch".into()))}
    if !known && d.legacy_status=="active"{
        console_memory_v2::lane1_vector_model::set_object_archived(store,iid,true,store.get_object(iid)?.ok_or_else(||MemoryError::Conflict("HO target missing".into()))?.modified_at_ms)?;
    }
    Ok(())
}
fn verify_handover_scope(store:&MemoryStore,c:&Connection,db:&str,mismatch:&mut Vec<String>)->Result<()>{
    let Some(e)=handover_scope_source(store,db)? else{return Ok(())};
    for d in list_dispositions(store,db)?{
        if d.source_table!="items"||d.disposition==Disposition::Merged{continue;}
        let Some(iid)=d.new_internal_id else{continue};
        let Some((author,ws,(a,g,w)))=handover_scope_values(c,&d.old_id)? else{mismatch.push(format!("HO source missing {}",d.old_id));continue};
        let known=known_handover_scope(store,db,&d,author.as_deref(),ws.as_deref())?;
        let state=if known{"native_exact"}else{"historical_gap"};
        let same:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_handover_scope_evidence WHERE target_internal_id=?1 AND source_db=?2 AND old_id=?3 AND old_author_id IS ?4 AND old_agent_key IS ?5 AND old_workspace_key IS ?6 AND verified_author IS ?7 AND state=?8 AND evidence_ref=?9)",params![iid,db,d.old_id,a,g,w,author,state,e],|r|r.get(0))?;
        let actual:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM phase4_work_handovers WHERE handover_id=?1)",[iid],|r|r.get(0))?;
        let archived:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane1_object_archive_state WHERE object_internal_id=?1 AND archived<>0)",[iid],|r|r.get(0))?;
        if !same||actual!=known||(!known&&d.legacy_status=="active"&&!archived){mismatch.push(format!("HO scope/history mismatch {}",d.old_id));}
    }
    Ok(())
}
