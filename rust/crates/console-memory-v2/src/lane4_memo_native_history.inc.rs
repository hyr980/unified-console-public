// Only operator opt-in for tracked memo schema, never infer history from arbitrary source.
fn project_native_memo_histories(store:&mut MemoryStore,conn:&Connection,policy:&MigrationPolicy,
    mapped:&BTreeMap<(String,String),(i64,String)>)->Result<()> {
    let Some(evidence)=policy.native_history_evidence_ref.as_deref() else{return Ok(())};
    if evidence.trim().is_empty() || policy.memo_scope_policy.is_none() {
        return Err(MemoryError::InvalidArgument("native memo history requires explicit verified memo namespace and evidence".into()));
    }
    store.core().execute_batch("CREATE TABLE IF NOT EXISTS lane4_native_history_source(source_db TEXT PRIMARY KEY,evidence_ref TEXT NOT NULL); CREATE TABLE IF NOT EXISTS lane4_native_history_gaps(source_db TEXT NOT NULL,gap_key TEXT NOT NULL,reason TEXT NOT NULL,PRIMARY KEY(source_db,gap_key)); CREATE TABLE IF NOT EXISTS lane4_native_history_status_snapshots(object_internal_id INTEGER NOT NULL,source_row_id INTEGER NOT NULL,source_version INTEGER NOT NULL,initial_version_id INTEGER NOT NULL,archive_time_ms INTEGER NOT NULL,source_json_sha256 TEXT NOT NULL,old_status TEXT NOT NULL,current_status TEXT NOT NULL,evidence_ref TEXT NOT NULL,PRIMARY KEY(object_internal_id,source_row_id))")?;
    let prior:Option<String>=store.core().query_row("SELECT evidence_ref FROM lane4_native_history_source WHERE source_db=?1",[&policy.source_db_label],|r|r.get(0)).optional()?;
    if prior.as_deref().is_some_and(|p|p!=evidence){return Err(MemoryError::Conflict("native history evidence changed".into()));}
    store.core().execute("INSERT OR IGNORE INTO lane4_native_history_source VALUES(?1,?2)",params![policy.source_db_label,evidence])?;
    let (groups,snapshots)=partition_native_memo_snapshots(conn,read_native_memo_groups(conn)?)?;
    let missing=missing_native_memo_versions(conn,&groups)?;
    if missing!=policy.native_history_approved_missing_versions.keys().cloned().collect(){return Err(MemoryError::Conflict(format!("native memo missing version approvals differ: {missing:?}")));}
    for (key,reason) in &policy.native_history_approved_missing_versions {store.core().execute("INSERT OR IGNORE INTO lane4_native_history_gaps VALUES(?1,?2,?3)",params![policy.source_db_label,key,reason])?;}
    for (parent,history) in groups{
        let key=("memos".to_string(),parent.to_string());
        let current:Option<i64>=conn.query_row("SELECT version FROM memos WHERE id=?1",[parent],|r|r.get(0)).optional()?;
        let Some(current)=current else{return Err(MemoryError::Conflict(format!("native memo history missing parent {parent}")))};
        let Some((object,_))=mapped.get(&key) else{return Err(MemoryError::Conflict(format!("native memo history missing mapped parent {parent}")))};
        if policy.merge_targets.contains_key(&key){return Err(MemoryError::Conflict(format!("native memo history merged parent {parent}")));}
        let scope:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_read_projection p JOIN memory_layer_scope s ON s.object_internal_id=p.target_internal_id WHERE p.source_db=?1 AND p.source_table='memos' AND p.old_id=?2 AND p.target_internal_id=?3 AND p.projection_kind='scope' AND p.state='materialized' AND s.layer='permanent')",params![policy.source_db_label,parent.to_string(),object],|r|r.get(0))?;
        if !scope{return Err(MemoryError::Conflict(format!("native memo history lacks verified permanent scope {parent}")));}
        if history.iter().any(|r|policy.freeze_cutoff_ms.is_some_and(|t|r.archive_time_ms>t)){return Err(MemoryError::Conflict(format!("native memo history exceeds freeze time {parent}")));}
        store.project_verified_native_history(*object,&policy.source_db_label,&parent.to_string(),current,evidence,&history)?;
        if let Some(rows)=snapshots.get(&parent){for row in rows{
          if row.archive_time_ms<=0||row.archive_time_ms>policy.migration_now_ms||policy.freeze_cutoff_ms.is_some_and(|t|row.archive_time_ms>t){return Err(MemoryError::Conflict(format!("invalid status snapshot time {parent}")));}
          let initial:i64=store.core().query_row("SELECT initial_version_id FROM lane4_native_history_groups WHERE object_internal_id=?1",[object],|r|r.get(0))?;
          store.core().execute("INSERT OR IGNORE INTO lane4_native_history_status_snapshots VALUES(?1,?2,?3,?4,?5,?6,'active','superseded',?7)",params![object,row.source_row_id,row.version_no,initial,row.archive_time_ms,memo_history_hash(row),evidence])?;
          if !verify_status_snapshot(store,*object,row,evidence)?{return Err(MemoryError::Conflict(format!("status snapshot replay mismatch {parent}")));}
        }}
    }
    Ok(())
}

fn read_native_memo_groups(conn:&Connection)->Result<BTreeMap<i64,Vec<console_memory_v2::VerifiedHistoryRow>>>{
    let mut groups:BTreeMap<i64,Vec<console_memory_v2::VerifiedHistoryRow>>=BTreeMap::new();
    if !table_exists(conn,"memos")?{return Ok(groups)}
    {let mut q=conn.prepare("SELECT id FROM memos WHERE version>1")?;let mut rs=q.query([])?;while let Some(r)=rs.next()?{groups.entry(r.get(0)?).or_default();}}
    if !table_exists(conn,"memos_history")?{return Ok(groups)}
    let mut q=conn.prepare("SELECT id,memo_id,version,topic,content,detail,keywords,status,archived_at,reason
      FROM memos_history ORDER BY memo_id,version,id")?;
    let mut rows=q.query([])?;
    while let Some(r)=rows.next()? {
        let id:i64=r.get(0)?;let parent:i64=r.get(1)?;let version:i64=r.get(2)?;
        let topic:String=r.get(3)?;let content:String=r.get(4)?;let detail:Option<String>=r.get(5)?;
        let keywords:Option<String>=r.get(6)?;let status:String=r.get(7)?;let time:i64=r.get(8)?;
        let reason:Option<String>=r.get(9)?;
        let body=match detail.as_deref(){Some(d) if !d.trim().is_empty()=>format!("[{topic}] {content}\n{d}"),_=>format!("[{topic}] {content}")};
        let raw=serde_json::json!({"id":id,"memo_id":parent,"version":version,"topic":topic,"content":content,
            "detail":detail,"keywords":keywords,"status":status,"archived_at":time,"reason":reason});
        groups.entry(parent).or_default().push(console_memory_v2::VerifiedHistoryRow{
            source_row_id:id,version_no:version,body,archive_time_ms:normalize_ts_ms(Some(time)).unwrap_or(0),
            exact_source_json:raw.to_string()
        });
    }
    Ok(groups)
}

fn verify_native_memo_histories(store:&MemoryStore,conn:&Connection,db:&str,mismatch:&mut Vec<String>)->Result<()> {
    if !table_exists(store.core(),"lane4_native_history_source")? {return Ok(())}
    let evidence:Option<String>=store.core().query_row("SELECT evidence_ref FROM lane4_native_history_source WHERE source_db=?1",[db],|r|r.get(0)).optional()?;
    let Some(evidence)=evidence else{return Ok(())};
    let (groups,snapshots)=partition_native_memo_snapshots(conn,read_native_memo_groups(conn)?)?;
    let missing=missing_native_memo_versions(conn,&groups)?;
    let actual_missing:BTreeSet<String>={let mut q=store.core().prepare("SELECT gap_key FROM lane4_native_history_gaps WHERE source_db=?1")?;let v=q.query_map([db],|r|r.get(0))?.collect::<std::result::Result<BTreeSet<_>,_>>()?;v};if missing!=actual_missing{mismatch.push("native history missing version ledger mismatch".into());}
    if groups.is_empty(){return Ok(())}
    let mut total=0i64; let mut snapshot_total=0i64;
    for (parent,rows) in groups{
        total+=rows.len() as i64;
        let current:Option<i64>=conn.query_row("SELECT version FROM memos WHERE id=?1",[parent],|r|r.get(0)).optional()?;
        let Some(current)=current else{mismatch.push(format!("native memo missing parent {parent}"));continue};
        let obj:Option<i64>=store.core().query_row("SELECT new_internal_id FROM lane4_migration_dispositions WHERE source_db=?1 AND source_table='memos' AND old_id=?2 AND active=1 AND disposition!='merged'",params![db,parent.to_string()],|r|r.get(0)).optional()?;
        let Some(obj)=obj else{mismatch.push(format!("native memo missing mapped target {parent}"));continue};
        let exact:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_native_history_groups g
            JOIN content_objects o ON o.internal_id=g.object_internal_id JOIN versions v ON v.internal_id=g.initial_version_id
            WHERE g.object_internal_id=?1 AND g.source_db=?2 AND g.source_parent=?3 AND g.old_current=?4
            AND g.evidence_ref=?5 AND g.source_rows=?6 AND v.object_internal_id=?1 AND v.version_no=?4
            AND o.current_version_internal_id=g.current_version_id AND o.content_revision=g.at_projection_revision)",
            params![obj,db,parent.to_string(),current,evidence,rows.len() as i64],|r|r.get(0))?;
        if !exact{mismatch.push(format!("native memo group mismatch {parent}"));}
        if let Some(snap)=snapshots.get(&parent){for row in snap{snapshot_total+=1;if !verify_status_snapshot(store,obj,row,&evidence)?{mismatch.push(format!("native memo status snapshot mismatch {parent}:{}",row.source_row_id));}}}
        for row in rows{
            let exact:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_native_history_rows h
             JOIN versions v ON v.internal_id=h.version_internal_id JOIN commits c ON c.internal_id=v.commit_internal_id
             WHERE h.object_internal_id=?1 AND h.source_row_id=?2 AND h.source_version=?3 AND h.archive_time_ms=?4
             AND h.source_json_sha256=?5 AND h.evidence_ref=?6 AND v.object_internal_id=?1 AND v.version_no=?3
             AND v.event_time_ms=?4 AND v.body=?7 AND c.created_at_ms=v.created_at_ms)",params![obj,row.source_row_id,row.version_no,row.archive_time_ms,memo_history_hash(&row),evidence,row.body],|r|r.get(0))?;
            if !exact{mismatch.push(format!("native memo history mismatch {parent}:{}",row.source_row_id));}
        }
    }
    let actual:i64=store.core().query_row("SELECT count(*) FROM lane4_native_history_rows h JOIN lane4_migration_dispositions d ON d.new_internal_id=h.object_internal_id WHERE d.source_db=?1 AND d.source_table='memos' AND d.active=1 AND d.disposition!='merged'",[db],|r|r.get(0))?;
    if actual!=total{mismatch.push("native memo history count mismatch".into());}
    let actual_snapshots:i64=store.core().query_row("SELECT count(*) FROM lane4_native_history_status_snapshots h JOIN lane4_migration_dispositions d ON d.new_internal_id=h.object_internal_id WHERE d.source_db=?1 AND d.source_table='memos' AND d.active=1 AND d.disposition!='merged'",[db],|r|r.get(0))?;if actual_snapshots!=snapshot_total{mismatch.push("native status snapshot count mismatch".into());}
    Ok(())
}
fn missing_native_memo_versions(conn:&Connection,groups:&BTreeMap<i64,Vec<console_memory_v2::VerifiedHistoryRow>>)->Result<BTreeSet<String>>{
    let mut gaps=BTreeSet::new();
    for (parent,rows) in groups{
        let current:Option<i64>=conn.query_row("SELECT version FROM memos WHERE id=?1",[parent],|r|r.get(0)).optional()?;
        let Some(current)=current else{return Err(MemoryError::Conflict(format!("native history orphan parent {parent}")))};
        if current<1||current>1000000{return Err(MemoryError::Conflict(format!("native history invalid current version {parent}:{current}")));}
        let actual:BTreeSet<i64>=rows.iter().map(|r|r.version_no).collect();
        if actual.len()!=rows.len()||actual.iter().any(|v|*v<=0||*v>=current){return Err(MemoryError::Conflict(format!("native history conflicting source revisions for {parent}")));}
        for v in 1..current{if !actual.contains(&v){gaps.insert(format!("{parent}:{v}"));}}
    }
    Ok(gaps)
}
fn memo_history_hash(row:&console_memory_v2::VerifiedHistoryRow)->String {
    <sha2::Sha256 as sha2::Digest>::digest(row.exact_source_json.as_bytes()).iter().map(|b|format!("{b:02x}")).collect::<String>()
}
type MemoHistoryGroups=BTreeMap<i64,Vec<console_memory_v2::VerifiedHistoryRow>>;
fn partition_native_memo_snapshots(conn:&Connection,groups:MemoHistoryGroups)->Result<(MemoHistoryGroups,MemoHistoryGroups)>{
    let mut priors=BTreeMap::new();let mut snapshots=BTreeMap::new();
    for (parent,rows) in groups {
        let current:Option<(i64,String,String,Option<String>,Option<String>,String)>=conn.query_row("SELECT version,topic,content,detail,keywords,status FROM memos WHERE id=?1",[parent],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).optional()?;
        let Some((n,topic,content,detail,keywords,status))=current else{return Err(MemoryError::Conflict(format!("native history orphan parent {parent}")))};
        let p=priors.entry(parent).or_insert_with(Vec::new);
        for row in rows{
            if row.version_no!=n {p.push(row);continue;}
            let source:serde_json::Value=serde_json::from_str(&row.exact_source_json).map_err(|_|MemoryError::Conflict("invalid history source metadata".into()))?;
            // A same-version row is older status only if all immutable payload fields exactly match.
            if status!="superseded"||source["status"]!="active"||source["topic"]!=serde_json::json!(topic)||source["content"]!=serde_json::json!(content)||source["detail"]!=serde_json::json!(detail)||source["keywords"]!=serde_json::json!(keywords){
                return Err(MemoryError::Conflict(format!("same-version memo payload/status conflict {parent}:{n}")));
            }
            snapshots.entry(parent).or_insert_with(Vec::new).push(row);
        }
    }
    Ok((priors,snapshots))
}
fn verify_status_snapshot(store:&MemoryStore,object:i64,row:&console_memory_v2::VerifiedHistoryRow,evidence:&str)->Result<bool>{
    Ok(store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_native_history_status_snapshots s JOIN lane4_native_history_groups g ON g.object_internal_id=s.object_internal_id JOIN versions v ON v.internal_id=s.initial_version_id AND v.object_internal_id=s.object_internal_id WHERE s.object_internal_id=?1 AND s.source_row_id=?2 AND s.source_version=?3 AND s.archive_time_ms=?4 AND s.source_json_sha256=?5 AND s.evidence_ref=?6 AND s.old_status='active' AND s.current_status='superseded' AND s.initial_version_id=g.initial_version_id AND v.version_no=s.source_version)",params![object,row.source_row_id,row.version_no,row.archive_time_ms,memo_history_hash(row),evidence],|r|r.get(0))?)
}