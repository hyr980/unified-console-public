// Exact independent native event time repairs never edit original source, role, or body.
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct VerifiedLegacyTxTime{
    pub legacy_event_time_ms:i64,
    pub verified_event_time_ms:i64,
    pub time_evidence_ref:String,
    pub source_time_source:String,
    pub verified_source_role:String,
    pub verified_source_sequence:i64,
}
fn time_policy<'a>(p:&'a MigrationPolicy,old:&str)->Option<&'a VerifiedLegacyTxTime>{
    p.verified_tx_times.get(&(p.source_db_label.clone(),old.into()))
}
fn verified_tx_event_time(p:&MigrationPolicy,old:&str,legacy:i64,role:&str,sequence:i64,origin:UtteranceOrigin)->Result<i64>{
    let Some(v)=time_policy(p,old) else{return Ok(normalize_ts_ms(Some(legacy)).unwrap_or(legacy))};
    if origin==UtteranceOrigin::UnknownPurpose || !p.verified_tx_origins.contains_key(&(p.source_db_label.clone(),old.into())) ||
        v.legacy_event_time_ms!=legacy || legacy<=0 || v.verified_source_role!=role || v.verified_source_sequence!=sequence || sequence<0 ||
        v.verified_event_time_ms<10_000_000_000 || chrono::DateTime::from_timestamp_millis(v.verified_event_time_ms).is_none() ||
        p.freeze_cutoff_ms.is_none_or(|t|v.verified_event_time_ms>t) ||
        v.time_evidence_ref.trim().is_empty() || v.source_time_source.trim().is_empty() ||
        v.source_time_source.starts_with("legacy ") || v.source_time_source=="transcript_messages.ts_ms"{
        return Err(MemoryError::Conflict(format!("verified native event time mismatches exact source row {}:{old}",p.source_db_label)));
    }
    Ok(v.verified_event_time_ms)
}
fn tx_sort_source(p:&MigrationPolicy,old:&str)->String{
    time_policy(p,old).map(|v|format!("verified_native:{}",v.source_time_source)).unwrap_or_else(||"transcript_messages.ts_ms".into())
}
fn record_verified_tx_time(store:&MemoryStore,p:&MigrationPolicy,old:&str,iid:i64,uid:&str,role:&str,hash:&str,actual_event:i64)->Result<()>{
    let Some(v)=time_policy(p,old) else{return Ok(())};
    let cutoff=p.freeze_cutoff_ms.ok_or_else(||MemoryError::Conflict("verified native time requires frozen cutoff".into()))?;
    store.core().execute_batch("CREATE TABLE IF NOT EXISTS lane4_tx_time_evidence(
        transcript_internal_id INTEGER PRIMARY KEY,source_db TEXT NOT NULL,old_id TEXT NOT NULL,source_uid TEXT NOT NULL,
        body_sha256 TEXT NOT NULL,original_role TEXT NOT NULL,original_sequence INTEGER NOT NULL,legacy_event_time_ms INTEGER NOT NULL,
        verified_event_time_ms INTEGER NOT NULL,time_evidence_ref TEXT NOT NULL,source_time_source TEXT NOT NULL,freeze_cutoff_ms INTEGER NOT NULL)")?;
    store.core().execute("INSERT OR IGNORE INTO lane4_tx_time_evidence VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![iid,p.source_db_label,old,uid,hash,role,v.verified_source_sequence,v.legacy_event_time_ms,v.verified_event_time_ms,v.time_evidence_ref,v.source_time_source,cutoff])?;
    let matching:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_tx_time_evidence WHERE transcript_internal_id=?1 AND source_db=?2 AND old_id=?3 AND source_uid=?4 AND body_sha256=?5 AND original_role=?6 AND original_sequence=?7 AND legacy_event_time_ms=?8 AND verified_event_time_ms=?9 AND time_evidence_ref=?10 AND source_time_source=?11 AND freeze_cutoff_ms=?12)",params![iid,p.source_db_label,old,uid,hash,role,v.verified_source_sequence,v.legacy_event_time_ms,v.verified_event_time_ms,v.time_evidence_ref,v.source_time_source,cutoff],|r|r.get(0))?;
    if !matching||actual_event!=v.verified_event_time_ms{return Err(MemoryError::Conflict("native time evidence replay mismatch".into()))}
    Ok(())
}
fn verified_tx_target_time(store:&MemoryStore,db:&str,old:&str,iid:i64,legacy:i64,uid:&str,role:&str,sequence:i64,hash:&str)->Result<(i64,String)>{
    let fallback=(normalize_ts_ms(Some(legacy)).unwrap_or(legacy),"legacy transcript_messages.ts_ms".into());
    if !table_exists(store.core(),"lane4_tx_time_evidence")?{return Ok(fallback)}
    let row:Option<(String,String,String,String,String,i64,i64,i64,String,String,i64)>=store.core().query_row(
        "SELECT source_db,old_id,source_uid,body_sha256,original_role,original_sequence,legacy_event_time_ms,verified_event_time_ms,time_evidence_ref,source_time_source,freeze_cutoff_ms FROM lane4_tx_time_evidence WHERE transcript_internal_id=?1",[iid],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?,r.get(9)?,r.get(10)?))).optional()?;
    let Some((d,o,u,h,r,s,t,v,e,source,freeze))=row else{return Ok(fallback)};
    if d!=db||o!=old||u!=uid||!h.eq_ignore_ascii_case(hash)||r!=role||s!=sequence||t!=legacy||
        e.trim().is_empty()||source.trim().is_empty()||v<10_000_000_000||v>freeze{return Err(MemoryError::Conflict("native time projection evidence differs from exact legacy identity".into()))}
    Ok((v,source))
}
fn verify_tx_time_projection(store:&MemoryStore,c:&Connection,db:&str,d:&DispositionRecord,iid:i64)->Result<bool>{
    let (legacy,uid,role,seq,hash):(i64,String,String,i64,String)=c.query_row("SELECT ts_ms,msg_uid,role,msg_seq,body_sha256 FROM transcript_messages WHERE id=?1",[&d.old_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
    let (event,source)=verified_tx_target_time(store,db,&d.old_id,iid,legacy,&uid,&role,seq,&hash)?;
    let expected_sort=if source=="legacy transcript_messages.ts_ms"{"transcript_messages.ts_ms".into()}else{format!("verified_native:{source}")};
    let raw:Option<i64>=store.transcript().query_row("SELECT event_time_ms FROM transcript_entries WHERE internal_id=?1",[iid],|r|r.get(0)).optional()?.flatten();
    Ok(raw==Some(event)&&d.sort_time_ms==Some(event)&&d.sort_time_source.as_deref()==Some(expected_sort.as_str()))
}
