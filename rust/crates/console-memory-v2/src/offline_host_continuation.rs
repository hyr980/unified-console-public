//! Operator-only continuation proof installer. No daemon, network or default paths.
use super::*;
use crate::host_capture_adapter::{CaptureOptions,CaptureRequest,ContinuationRowProof,VerifiedContinuationProof,
    IsolatedFsSource,HostCaptureSource,IsolatedHostCaptureAdapter,MachineEnvelopeEvidence,PushedSnapshot,install_verified_continuation,snapshot_sha256};
use crate::lane4_host_capture::{HostCaptureConfig,HostKind,NativeContinuationRecord};
use crate::zstd_frames::DecodeLimits;

const CONT_SCHEMA:u32=1;
const MAX_RAW:usize=crate::host_capture_adapter::PUSH_MAX_RAW_BYTES;
const MAX_DECODED:usize=crate::host_capture_adapter::PUSH_MAX_DECODED_BYTES;
#[derive(Debug,Deserialize,Clone,PartialEq,Eq)]
#[serde(deny_unknown_fields)]
pub struct EvidenceInput{
    pub line:usize,pub record_sha256:String,pub envelope:String,pub evidence_ref:String,
}
impl EvidenceInput{
    fn core(&self)->MachineEnvelopeEvidence{MachineEnvelopeEvidence{line:self.line,record_sha256:self.record_sha256.clone(),envelope:self.envelope.clone(),evidence_ref:self.evidence_ref.clone()}}
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotProof{
    pub relative_path:String,pub sha256:String,pub bytes:u64,
    #[serde(default)]pub machine_evidence:Vec<EvidenceInput>,
}
/// Explicit operator assertion for an already verified raw-only legacy speech
/// row now omitted by native Office RPC policy. No new transcript/body write.
#[derive(Debug,Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LegacyRawExclusionInput{
    pub old_id:String,pub source_uid:String,pub source_offset:i64,
    pub body_sha256:String,pub record_sha256:String,pub original_line:i64,pub decoded_start:i64,pub decoded_end:i64,pub evidence_ref:String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorContinuationPlan{
    pub schema_version:u32,
    pub plan_id:String,
    pub migration_manifest_sha256:String,
    pub migration_receipt_sha256:String,
    pub expected_target_store_id:String,
    pub host:String,pub member:String,pub workspace_key:String,pub stable_workspace_id:String,pub session_id:String,pub source_id:String,
    pub encoding:String,pub expected_cwd:Option<String>,
    pub frozen_cursor:i64,pub cursor_coordinate:String,pub cursor_evidence_ref:String,
    pub expected_formal_committed_offset:Option<i64>,pub expected_formal_pending_offset:Option<i64>,
    pub frozen:SnapshotProof,pub first:SnapshotProof,
    pub operator_offline_evidence:String,
    #[serde(default)] pub legacy_raw_exclusions:Vec<LegacyRawExclusionInput>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceCopyMarker{
    schema_version:u32,plan_id:String,migration_manifest_sha256:String,
    host:String,member:String,session_id:String,source_copy:bool,
    evidence_ref:String,
}
pub struct ContinuationRunnerArgs{
    pub migration_plan:PathBuf,pub continuation_plan:PathBuf,pub host_source_copy:PathBuf,
    pub dest_root:PathBuf,pub anchor_root:PathBuf,pub apply:bool,
}
fn host(s:&str)->R<HostKind>{match s{"codex"=>Ok(HostKind::Codex),"antigravity"=>Ok(HostKind::Antigravity),"dsh"=>Ok(HostKind::DeepSeekHarness),_=>Err(err("unsupported host"))}}
fn check_hash(s:&str)->R<()> {if !hash_ok(s) || s.bytes().any(|b|b.is_ascii_uppercase()){Err(err("expected lowercase SHA256"))}else{Ok(())}}
fn read_snapshot(root:&IsolatedFsSource,p:&SnapshotProof)->R<Vec<u8>>{
    check_hash(&p.sha256)?;
    if p.bytes>MAX_RAW as u64 || p.machine_evidence.len()>4096{return Err(err("snapshot exceeds service bounds"));}
    let snap=root.read_snapshot(&p.relative_path,MAX_RAW)?;
    if snap.bytes.len() as u64!=p.bytes || snapshot_sha256(&snap.bytes)!=p.sha256{return Err(err("source snapshot hash/size mismatch"))}
    Ok(snap.bytes)
}
fn canonical_evidence(e:&[EvidenceInput])->R<(Vec<MachineEnvelopeEvidence>,String)>{
    let mut sorted=e.to_vec();sorted.sort_by_key(|e|e.line);
    let body=serde_json::json!(sorted.iter().map(|e|serde_json::json!([e.line,e.record_sha256,e.envelope,e.evidence_ref])).collect::<Vec<_>>()).to_string();
    Ok((sorted.iter().map(EvidenceInput::core).collect(),snapshot_sha256(body.as_bytes())))
}
fn inspect(bytes:Vec<u8>,e:&[MachineEnvelopeEvidence],p:&OperatorContinuationPlan,h:HostKind)->R<crate::host_capture_adapter::CaptureReport>{
    let suffix=match p.encoding.as_str(){"jsonl"=>"jsonl","zstd" if h!=HostKind::Antigravity=>"jsonl.zstd",_=>return Err(err("bad encoding"))};
    let adapter=IsolatedHostCaptureAdapter::with_source(PushedSnapshot{identity:format!("pushed:{}:{}",p.host,p.source_id),bytes})
        .with_limits(DecodeLimits{max_input_bytes:MAX_RAW,max_output_bytes:MAX_DECODED,max_frames:16_384,max_window_log:24});
    let req=CaptureRequest{relative_path:format!("snapshot.{suffix}"),config:HostCaptureConfig{host:h,member:p.member.clone(),workspace:p.stable_workspace_id.clone(),session_id:p.session_id.clone(),freeze_cutoff_ms:None,fail_after_n_ingests:None},
        options:CaptureOptions{expected_cwd:p.expected_cwd.clone(),include_related_sessions:false}};
    let out=adapter.inspect_verified(&req,e)?;
    if out.skipped_reason.is_some() || out.inspected_records.is_empty(){return Err(err("source not eligible or no complete native records"))}
    Ok(out)
}
fn check_cursor(p:&OperatorContinuationPlan,frozen:&crate::host_capture_adapter::CaptureReport)->R<()>{
    if frozen.incomplete_line_bytes!=0||frozen.incomplete_compressed_bytes!=0{return Err(err("frozen cursor must end at complete decoded line and compressed frame"))}
    let observed=match p.cursor_coordinate.as_str(){
        "raw_bytes"=>frozen.source_bytes as i64,
        "decoded_bytes"=>frozen.decoded_bytes as i64,
        "native_sequence"=>frozen.inspected_records.iter().filter_map(|r|r.sequence).max().ok_or_else(||err("no native sequence"))?,
        _=>return Err(err("unknown old host cursor coordinate; no guessed conversion")),
    };
    if observed!=p.frozen_cursor{return Err(err("frozen source cursor does not match exact verified coordinate"))}
    Ok(())
}
fn verify_markers(dst:&Path,anchor:&Path,p:&OperatorContinuationPlan,plan:&MigrationPlan,manifest_sha:&str)->R<()>{
    let (d,_):(RunMarker,String)=read_json(&dst.join(RUN_MARKER),64*1024)?;
    let (a,_):(RunMarker,String)=read_json(&anchor.join(ANCHOR_MARKER),64*1024)?;
    if d!=a || d.plan_id!=plan.plan_id || d.manifest_sha256!=manifest_sha || d.dest_root!=key(dst) || d.anchor_root!=key(anchor){return Err(err("migration destination/anchor identity mismatch"))}
    let (receipt,sha):(serde_json::Value,String)=read_json(&dst.join(RECEIPT),128*1024*1024)?;
    if sha!=p.migration_receipt_sha256 || receipt["manifest_sha256"].as_str()!=Some(manifest_sha)
        || receipt["plan_id"].as_str()!=Some(&plan.plan_id)||receipt["target_store_id"].as_str()!=Some(&p.expected_target_store_id)
        || receipt["cutover_ready"].as_bool()!=Some(false){return Err(err("sealed migration receipt mismatch"))}
    Ok(())
}
fn target_rows(store:&MemoryStore,p:&OperatorContinuationPlan,records:&[NativeContinuationRecord],plan:&MigrationPlan)->R<Vec<ContinuationRowProof>>{
    let native:BTreeMap<_,_>=records.iter().map(|r|(r.source_uid.as_str(),r)).collect();
    if native.len()!=records.len(){return Err(err("duplicate native records"))}
    let mut q=store.transcript().prepare(
        "SELECT f.transcript_internal_id,f.source_uid,f.source_version,f.source_offset,f.role,f.sequence,
           f.event_time_ms,f.time_source,f.source_status,t.origin_classification
         FROM formal_capture_sources f JOIN transcript_entries t ON t.internal_id=f.transcript_internal_id
         WHERE f.host=?1 AND f.member=?2 AND f.workspace=?3 AND f.session_id=?4 AND t.forgotten=0 ORDER BY f.transcript_internal_id")?;
    let rows=q.query_map(rusqlite::params![p.host,p.member,p.stable_workspace_id,p.session_id],|r|
        Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,Option<i64>>(3)?,
            r.get::<_,String>(4)?,r.get::<_,Option<i64>>(5)?,r.get::<_,Option<i64>>(6)?,r.get::<_,Option<String>>(7)?,
            r.get::<_,String>(8)?,r.get::<_,String>(9)?)))?;
    let mut out=Vec::new();let mut seen=BTreeSet::new();let mut offsets=BTreeSet::new();let mut lines=BTreeSet::new();
    for row in rows{
        let (iid,uid,version,offset,role,seq,event,stored_time,status,origin)=row?;
        if status!="active" {continue;} // Never resurrect unknown historical branches.
        let r=native.get(uid.as_str()).ok_or_else(||err("active migrated source missing in frozen snapshot"))?;
        let (Some(offset),Some(seq),Some(event),Some(stored_time))=(offset,seq,event,stored_time) else{return Err(err("migrated source offset/sequence/timestamp/time source missing"))};
        if !seen.insert(uid.clone())||offset<0||!offsets.insert(offset)||!lines.insert(r.original_line)
            ||r.role!=role||r.sequence!=Some(seq)||r.event_time_ms!=event||r.origin!=origin||stored_time.trim().is_empty(){
            return Err(err("native metadata, source offset or coordinate does not agree with migrated active source"));
        }
        let origin_ok:bool=store.core().query_row("SELECT COUNT(*)=1 AND MIN(classification)=?1 FROM utterance_origin WHERE transcript_internal_id=?2",
            rusqlite::params![origin,iid],|v|v.get(0))?;
        if !origin_ok{return Err(err("persisted core origin classification missing or differs"))}
        let old=store.get_transcript(iid)?.ok_or_else(||err("migrated transcript missing"))?;
        if old.body.as_deref().map(|s|snapshot_sha256(s.as_bytes())).as_deref()!=Some(r.body_sha256.as_str()){return Err(err("migrated body hash differs from native record"))}
        let ledger:(String,String,String,String,String,Option<String>,Option<String>,Option<i64>,String)=store.core().query_row(
            "SELECT source_db,old_id,source_uid,body_sha256,origin,evidence_ref,host_source_version,source_offset,state FROM lane4_tx_origin_ledger WHERE transcript_internal_id=?1",[iid],
            |v|Ok((v.get(0)?,v.get(1)?,v.get(2)?,v.get(3)?,v.get(4)?,v.get(5)?,v.get(6)?,v.get(7)?,v.get(8)?)))?;
        let (db,old_id,luid,lh,lo,evidence,host_version,loff,state)=ledger;
        let approved=plan.origins.iter().find(|x|x.source_db==db&&x.old_id==old_id).ok_or_else(||err("migrated origin is not in exact migration plan"))?;
        if state!="verified"||luid!=uid||lh!=r.body_sha256||lo!=origin||loff!=Some(offset)
            ||approved.source_uid!=uid||approved.body_sha256!=r.body_sha256||approved.origin!=origin
            ||approved.source_offset!=Some(offset)||evidence.as_deref()!=Some(approved.evidence_ref.as_str())
            ||host_version!=approved.host_source_version{return Err(err("migration origin ledger differs from attested manifest"))}
        if r.identity_kind=="legacy_raw_exclusion"{
            let proof=p.legacy_raw_exclusions.iter().find(|x|x.source_uid==uid).ok_or_else(||err("raw exclusion lacks explicit operator row"))?;
            let raw:bool=store.transcript().query_row("SELECT EXISTS(SELECT 1 FROM transcript_entries WHERE internal_id=?1 AND capture_mode='raw' AND forgotten=0)",[iid],|v|v.get(0))?;
            let exact_raw:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_tx_origin_ledger WHERE transcript_internal_id=?1 AND source_db=?2 AND old_id=?3 AND raw_only=1 AND original_role='user' AND origin='actual_speech' AND state='verified')",rusqlite::params![iid,db,old_id],|v|v.get(0))?;
            if p.host!="dsh"||role!="user"||origin!="actual_speech"||!raw||!approved.raw_only||!exact_raw||proof.old_id!=old_id||proof.source_offset!=offset{
                return Err(err("raw exclusion is not an existing verified migrated raw-only user record"));
            }
        }
        if let Some(t)=origin_time_proof(approved,plan.freeze_cutoff_ms)?{
            let exact:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_tx_time_evidence WHERE transcript_internal_id=?1 AND source_db=?2 AND old_id=?3 AND source_uid=?4 AND lower(body_sha256)=lower(?5) AND original_role=?6 AND original_sequence=?7 AND legacy_event_time_ms=?8 AND verified_event_time_ms=?9 AND time_evidence_ref=?10 AND source_time_source=?11 AND freeze_cutoff_ms=?12)",rusqlite::params![iid,db,old_id,uid,r.body_sha256,t.verified_source_role,t.verified_source_sequence,t.legacy_event_time_ms,t.verified_event_time_ms,t.time_evidence_ref,t.source_time_source,plan.freeze_cutoff_ms],|q|q.get(0))?;
            if !exact||event!=t.verified_event_time_ms||stored_time!=t.source_time_source||r.time_source!=t.source_time_source{return Err(err("verified native time proof or source label differs from frozen continuation"));}
        }
        if let Some(v)=host_version{if v!=version{return Err(err("native source version differs from attested legacy version"))}}
        else if version!=format!("legacy-row:{}:{}:{}",db,old_id,r.body_sha256){return Err(err("legacy-derived source version mismatch"))}
        out.push(ContinuationRowProof{transcript_internal_id:iid,source_uid:uid,source_version:version,source_offset:offset,
            role,native_role:r.native_role.clone(),sequence:seq,event_time_ms:event,stored_time_source:stored_time,native_time_source:r.time_source.clone(),
            origin,body_sha256:r.body_sha256.clone(),record_sha256:r.record_sha256.clone(),original_line:r.original_line,decoded_start:r.decoded_start,
            decoded_end:r.decoded_end,identity_kind:r.identity_kind.clone(),machine_evidence_ref:r.evidence_ref.clone()});
    }
    let active_count:i64=store.transcript().query_row("SELECT COUNT(*) FROM formal_capture_sources WHERE host=?1 AND member=?2 AND workspace=?3 AND session_id=?4 AND source_status='active'",
        rusqlite::params![p.host,p.member,p.stable_workspace_id,p.session_id],|v|v.get(0))?;
    if out.is_empty()||seen.len()!=records.len()||active_count!=out.len() as i64{
        return Err(err("frozen native snapshot has unaccounted, forgotten or historical-only record; preserve ledger and leave session blocked"));
    }
    Ok(out)
}
/// Validate one existing migrated session. Apply only after offline verification
/// and exact frozen-prefix/first-snapshot match, with no ordinary service route.
pub fn run_host_continuation(args:ContinuationRunnerArgs)->R<serde_json::Value>{
    let migration_path=file_path(&args.migration_plan)?;
    let cp_path=file_path(&args.continuation_plan)?;
    let src=root_path(&args.host_source_copy,true)?;
    let dst=root_path(&args.dest_root,true)?;
    let anchor=root_path(&args.anchor_root,true)?;
    for path in [&src,&dst,&anchor]{no_sealed(path)?;}
    if !disjoint(&src,&dst)||!disjoint(&src,&anchor)||!disjoint(&dst,&anchor)||inside(&migration_path,&dst)||inside(&migration_path,&anchor)||inside(&cp_path,&dst)||inside(&cp_path,&anchor){return Err(err("source copy, target and anchor must be distinct; manifests outside outputs"))}
    let (plan,manifest_sha):(MigrationPlan,String)=read_json(&migration_path,128*1024*1024)?;
    validate(&plan)?;
    let (p,cp_sha):(OperatorContinuationPlan,String)=read_json(&cp_path,16*1024*1024)?;
    if p.schema_version!=CONT_SCHEMA||p.plan_id!=plan.plan_id||p.migration_manifest_sha256!=manifest_sha||p.operator_offline_evidence.trim().is_empty(){return Err(err("continuation manifest does not bind migration plan and explicit offline evidence"))}
    check_hash(&p.migration_receipt_sha256)?;
    let valid_id=|x:&str|!x.is_empty()&&x.len()<=256&&x.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'_'|b'-'|b'.'|b':'));
    if !valid_id(&p.source_id)||!valid_id(&p.session_id)||p.expected_cwd.as_ref().is_some_and(|x|x.trim().is_empty()||x.len()>4096){return Err(err("invalid opaque native identity or expected cwd"))}
    if p.stable_workspace_id.trim().is_empty()||!p.stable_workspace_id.starts_with("WS-"){return Err(err("exact registered canonical WS-ID required"))}
    let proof=plan.continuation_proofs.iter().find(|r|r.host==p.host&&r.member==p.member&&r.workspace_key==p.workspace_key&&r.session_id==p.session_id)
        .ok_or_else(||err("session absent from frozen migration cursor ledger"))?;
    if proof.committed_offset!=p.frozen_cursor||proof.evidence_ref!=p.cursor_evidence_ref{return Err(err("frozen cursor/evidence differs from migration ledger"))}
    let ws=plan.workspaces.iter().find(|w|w.key==p.workspace_key).ok_or_else(||err("workspace missing from plan"))?;
    if ws.owner!=p.member&&!ws.members.contains(&p.member){return Err(err("caller absent from migration workspace grant"))}
    let (marker,_):(SourceCopyMarker,String)=read_json(&src.join(".uc-r2-host-continuation-copy.json"),64*1024)?;
    if marker.schema_version!=CONT_SCHEMA||!marker.source_copy||marker.plan_id!=p.plan_id||marker.migration_manifest_sha256!=manifest_sha
        ||marker.host!=p.host||marker.member!=p.member||marker.session_id!=p.session_id||marker.evidence_ref!=p.cursor_evidence_ref{return Err(err("explicit frozen host source-copy marker mismatch"))}
    verify_markers(&dst,&anchor,&p,&plan,&manifest_sha)?;
    let h=host(&p.host)?;
    let source=IsolatedFsSource::new(&src)?;
    let frozen=read_snapshot(&source,&p.frozen)?;
    let first=read_snapshot(&source,&p.first)?;
    if !first.starts_with(&frozen){return Err(err("first fresh snapshot is not exact frozen-byte prefix plus append"))}
    let (frozen_ev,_)=canonical_evidence(&p.frozen.machine_evidence)?;
    let (first_ev,first_ev_hash)=canonical_evidence(&p.first.machine_evidence)?;
    if p.frozen.machine_evidence.iter().any(|e|!p.first.machine_evidence.contains(e)){return Err(err("frozen machine evidence missing/changed in first snapshot"))}
    let fi=inspect(frozen.clone(),&frozen_ev,&p,h)?;
    let ni=inspect(first.clone(),&first_ev,&p,h)?;
    check_cursor(&p,&fi)?;
    let old=&fi.inspected_records;
    if ni.inspected_records.len()<old.len()||ni.inspected_records.get(..old.len())!=Some(old.as_slice()){
        return Err(err("first snapshot rewrote native record identity or evidence"));
    }
    // Select only operator-attested raw exclusions; every candidate is metadata
    // derived from exact parser-excluded native DSH bytes, not supplied body.
    if !p.legacy_raw_exclusions.is_empty() && p.host!="dsh"{return Err(err("legacy raw exclusions restricted to native DSH"));}
    if p.legacy_raw_exclusions.len()>4096{return Err(err("too many legacy raw exclusions"));}
    let mut projection=old.clone();
    let mut excluded=BTreeSet::new();
    for x in &p.legacy_raw_exclusions{
        check_hash(&x.body_sha256)?;check_hash(&x.record_sha256)?;
        if x.old_id.trim().is_empty()||x.source_offset<0||x.original_line<=0||x.decoded_start<0||x.decoded_end<=x.decoded_start
            ||x.evidence_ref.trim().is_empty()||x.evidence_ref.len()>256||!excluded.insert(x.source_uid.as_str()){
            return Err(err("invalid or duplicate operator raw exclusion"));
        }
        let matched=|r:&NativeContinuationRecord|r.source_uid==x.source_uid&&r.original_line==x.original_line&&r.decoded_start==x.decoded_start&&r.decoded_end==x.decoded_end&&r.body_sha256==x.body_sha256&&r.record_sha256==x.record_sha256;
        let matches:Vec<_>=fi.legacy_raw_exclusion_candidates.iter().filter(|r|matched(r)).collect();
        if matches.len()!=1||ni.legacy_raw_exclusion_candidates.iter().filter(|r|*r==matches[0]).count()!=1||old.iter().any(|r|r.source_uid==x.source_uid)
            ||ni.inspected_records.iter().any(|r|r.source_uid==x.source_uid){
            return Err(err("raw exclusion lacks exact unchanged native record or is now eligible for ordinary capture"));
        }
        let mut r=matches[0].clone();r.evidence_ref=Some(x.evidence_ref.clone());projection.push(r);
    }
    // Same locks as migration runner and capture service. No service discovery.
    let _l1=lock(&dst.join(".uc-r2.lock"))?;let _l2=lock(&anchor.join(".uc-r2.lock"))?;
    let data=dst.join("data");no_reparse(&data)?;
    for f in [CORE_FILE,RUNTIME_FILE,TRANSCRIPT_FILE]{if !data.join(f).is_file(){return Err(err("existing migrated databases required"))}}
    let _capture=lock(&data.join("lane4-pushed-capture.lock"))?;
    let store=MemoryStore::open_with_anchor(&data,&anchor,Arc::new(OfflineClock(plan.migration_now_ms)))?;
    if store.store_id()!=Some(p.expected_target_store_id.as_str()){return Err(err("target store id mismatch"))}
    let registered=store.resolve_workspace_by_path(&ws.abs_path)?.ok_or_else(||err("registered workspace missing"))?;
    if registered.display_id!=p.stable_workspace_id||crate::recall_service_scope::canonical_fixed_workspace(&store,&p.member,&ws.abs_path)?!=p.stable_workspace_id{
        return Err(err("canonical workspace/actual registered grant mismatch"));
    }
    // Read-only preflight of existing state tables; don't initialize them
    // merely because validation was requested. Same scope restrictions as
    // actual host dispatch, including old path-alias buckets.
    for table in ["formal_capture_sources","lane4_pushed_capture_binding","lane4_host_file_state","lane4_verified_continuation_binding"]{
        let exists:bool=store.transcript().query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",[table],|v|v.get(0))?;
        if !exists{continue;}
        let mut st=store.transcript().prepare(&format!("SELECT DISTINCT workspace FROM {table} WHERE host=?1 AND member=?2 AND session_id=?3"))?;
        let old=st.query_map(rusqlite::params![p.host,p.member,p.session_id],|v|v.get::<_,String>(0))?;
        for row in old{
            let scope=row?;
            if scope==p.stable_workspace_id{
                if table=="lane4_host_file_state"{return Err(err("continuation must be installed before first host checkpoint"))}
            }else{
                match crate::recall_service_scope::canonical_fixed_workspace(&store,&p.member,&scope){
                    Ok(other) if other!=p.stable_workspace_id=>{},
                    _=>return Err(err("preexisting equivalent or unverified legacy workspace bucket; offline reconciliation required")),
                }
            }
        }
    }
    let cursor=store.capture_cursor(&p.host,&p.member,&p.stable_workspace_id,&p.session_id)?;
    if cursor.committed_offset!=p.expected_formal_committed_offset||cursor.pending_offset!=p.expected_formal_pending_offset||cursor.pending_offset>cursor.committed_offset{return Err(err("formal cursor stale or pending gap"))}
    let rows=target_rows(&store,&p,&projection,&plan)?;
    // First fresh append records must be new identities beyond frozen source;
    // any historical UID not in the exact active proof cannot silently reappear.
    for row in ni.inspected_records.iter().skip(old.len()){
        let exists:bool=store.transcript().query_row("SELECT EXISTS(SELECT 1 FROM formal_capture_sources WHERE host=?1 AND member=?2 AND workspace=?3 AND session_id=?4 AND source_uid=?5)",
            rusqlite::params![p.host,p.member,p.stable_workspace_id,p.session_id,row.source_uid],|r|r.get(0))?;
        if exists{return Err(err("fresh append includes preexisting historical UID"))}
    }
    if read_snapshot(&source,&p.frozen)?!=frozen || read_snapshot(&source,&p.first)?!=first{return Err(err("source changed before installation"))}
    verify_markers(&dst,&anchor,&p,&plan,&manifest_sha)?;
    let count=rows.len();
    let proof=VerifiedContinuationProof{config:HostCaptureConfig{host:h,member:p.member.clone(),workspace:p.stable_workspace_id.clone(),session_id:p.session_id.clone(),freeze_cutoff_ms:None,fail_after_n_ingests:None},
        source_id:p.source_id.clone(),encoding:p.encoding.clone(),expected_cwd:p.expected_cwd.clone(),first_snapshot_sha256:p.first.sha256.clone(),first_evidence_sha256:first_ev_hash.clone(),
        manifest_ref:format!("operator-continuation-sha256:{cp_sha}"),host_cursor_evidence:format!("{}:{}:{}",p.cursor_evidence_ref,p.cursor_coordinate,p.frozen_cursor),
        expected_committed_offset:p.expected_formal_committed_offset,expected_pending_offset:p.expected_formal_pending_offset,rows};
    if args.apply{install_verified_continuation(&store,&proof)?;}
    Ok(serde_json::json!({"status":if args.apply{"continuation-proof-installed"}else{"continuation-preflight-verified"},"host":p.host,"sessionId":p.session_id,
        "workspaceId":p.stable_workspace_id,"sourceId":p.source_id,"manifestSha256":cp_sha,"frozenSnapshotSha256":p.frozen.sha256,
        "firstSnapshotSha256":p.first.sha256,"firstEvidenceSha256":first_ev_hash,"verifiedMigratedRows":count,"verifiedLegacyRawExclusions":p.legacy_raw_exclusions.len(),"freshAppendRows":ni.inspected_records.len()-old.len(),
        "frozenCursor":p.frozen_cursor,"cursorCoordinate":p.cursor_coordinate,"expectedFormalCommittedOffset":p.expected_formal_committed_offset,
        "expectedFormalPendingOffset":p.expected_formal_pending_offset,"firstCapturePending":true,"cutoverReady":false}))
}

/// Offline metadata inspection manifest: no target store or migration receipt needed.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativePrefixInspectionPlan {
    pub schema_version:u32,pub host:String,pub member:String,pub stable_workspace_id:String,
    pub session_id:String,pub source_id:String,pub encoding:String,pub expected_cwd:Option<String>,
    pub frozen_cursor:i64,pub cursor_coordinate:String,pub snapshot:SnapshotProof,
}
pub fn inspect_host_prefix(plan_path:&Path,source_copy:&Path)->R<serde_json::Value>{
    let manifest=file_path(plan_path)?;
    let src=root_path(source_copy,true)?;
    no_sealed(&src)?;
    // Require a separate marked copy, not a live directory. Exact marker binds source and snapshot.
    let (p,_):(NativePrefixInspectionPlan,String)=read_json(&manifest,16*1024*1024)?;
    let (marker,_):(serde_json::Value,String)=read_json(&src.join(".uc-r2-host-prefix-inspection-copy.json"),64*1024)?;
    if p.schema_version!=CONT_SCHEMA||marker["schema_version"].as_u64()!=Some(1)
        ||marker["source_copy"].as_bool()!=Some(true)||marker["host"].as_str()!=Some(&p.host)
        ||marker["session_id"].as_str()!=Some(&p.session_id)||marker["snapshot_sha256"].as_str()!=Some(&p.snapshot.sha256){
        return Err(err("prefix copy marker mismatch"));
    }
    let valid_id=|x:&str|!x.is_empty()&&x.len()<=256&&x.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'_'|b'-'|b'.'|b':'));
    if !valid_id(&p.source_id)||!valid_id(&p.session_id)||!valid_id(&p.member)||!p.stable_workspace_id.starts_with("WS-")||!valid_id(&p.stable_workspace_id){return Err(err("invalid scope/native identity"))}
    let h=host(&p.host)?;
    let source=IsolatedFsSource::new(&src)?;
    let bytes=read_snapshot(&source,&p.snapshot)?;
    let (e,_)=canonical_evidence(&p.snapshot.machine_evidence)?;
    let expected=OperatorContinuationPlan{schema_version:1,plan_id:String::new(),migration_manifest_sha256:String::new(),migration_receipt_sha256:String::new(),expected_target_store_id:String::new(),
        host:p.host,member:p.member,workspace_key:String::new(),stable_workspace_id:p.stable_workspace_id,session_id:p.session_id,source_id:p.source_id,
        encoding:p.encoding,expected_cwd:p.expected_cwd,frozen_cursor:p.frozen_cursor,cursor_coordinate:p.cursor_coordinate,cursor_evidence_ref:String::new(),
        expected_formal_committed_offset:None,expected_formal_pending_offset:None,
        frozen:SnapshotProof{relative_path:String::new(),sha256:String::new(),bytes:0,machine_evidence:vec![]},
        first:SnapshotProof{relative_path:String::new(),sha256:String::new(),bytes:0,machine_evidence:vec![]},operator_offline_evidence:String::new(),legacy_raw_exclusions:vec![]};
    let report=inspect(bytes,&e,&expected,h)?;
    check_cursor(&expected,&report)?;
    // Verify source stability across the full inspection.
    let _=read_snapshot(&source,&p.snapshot)?;
    let rows:Vec<_>=report.inspected_records.iter().enumerate().map(|(i,r)|serde_json::json!({
        "uid":r.source_uid,"role":r.role,"nativeRole":r.native_role,"bodySha256":r.body_sha256,
        "timestampMs":r.event_time_ms,"timeSource":r.time_source,"sequence":r.sequence,
        "sourceOffset":r.decoded_start,"sourceOffsetKind":"native_decoded_byte_start",
        "nativeOrdinal":i+1,"originalLine":r.original_line,"decodedEnd":r.decoded_end,
        "recordSha256":r.record_sha256,"sourceVersion":format!("derived-record-1-{}",r.record_sha256),
        "sourceVersionKind":"candidate_only_not_migrated_version","identityKind":r.identity_kind,
        "origin":r.origin,"status":"native_candidate_requires_migrated_projection_join",
        "machineEvidencePresent":r.evidence_ref.is_some()})).collect();
    let legacy:Vec<_>=report.legacy_raw_exclusion_candidates.iter().map(|r|serde_json::json!({
        "source_uid":r.source_uid,"body_sha256":r.body_sha256,"record_sha256":r.record_sha256,
        "original_line":r.original_line,"decoded_start":r.decoded_start,"decoded_end":r.decoded_end,
        "sequence":r.sequence,"timestampMs":r.event_time_ms,"timeSource":r.time_source,
        "status":"candidate_only_requires_existing_verified_raw_legacy_row"})).collect();
    Ok(serde_json::json!({"status":"inspected","snapshotSha256":p.snapshot.sha256,"rawBytes":report.source_bytes,
        "decodedBytes":report.decoded_bytes,"completeCompressedOffset":report.complete_compressed_offset,"frameCount":report.zstd_frames,
        "incompleteCompressedBytes":report.incomplete_compressed_bytes,"incompleteLineBytes":report.incomplete_line_bytes,
        "cursor":expected.frozen_cursor,"cursorCoordinate":expected.cursor_coordinate,
        "inheritedEventsFiltered":report.inherited_events_filtered,"completeNativeLines":report.complete_native_line_count,
        "nonCandidateNativeLines":report.complete_native_line_count.saturating_sub(rows.len()),"nativeCandidateCount":rows.len(),"records":rows,"legacyRawExclusionCandidates":legacy,
        "formalOffsetsAndVersionsVerified":false,"cutoverReady":false}))
}
