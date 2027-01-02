//! Offline, operator-only native ST sibling creation from verified corrected imported parents.
//! SPDX-License-Identifier: GPL-3.0-only
use super::*;
use super::category_project::{offline_tree,verify_existing_hash,read_receipt_bytes,persist_category_receipt};
use crate::{Prefix,SourceInput,WriteContext,SystemClock};
use rusqlite::{params,OptionalExtension};

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum SplitMode {Apply,Reconcile}
impl SplitMode {pub fn parse(s:&str)->R<Self>{match s{"apply"=>Ok(Self::Apply),"reconcile"=>Ok(Self::Reconcile),_=>Err(err("invalid split mode"))}}}
pub struct SplitRunnerArgs{pub mode:SplitMode,pub migration_plan:PathBuf,pub split_plan:PathBuf,pub source_root:PathBuf,pub dest_root:PathBuf,pub anchor_root:PathBuf}

#[derive(Debug,Deserialize)]
#[serde(deny_unknown_fields)]
struct SplitPlan{
 schema_version:u32,plan_id:String,migration_plan_id:String,migration_manifest_sha256:String,migration_receipt_sha256:String,target_store_id:String,
 parents:Vec<ParentPlan>,
}
#[derive(Debug,Deserialize)]
#[serde(deny_unknown_fields)]
struct ParentPlan{
 source_db:String,old_id:String,parent_st_id:String,parent_vr_id:String,parent_revision:i64,original_body_sha256:String,
 workspace:String,visibility:String,grant_member:String,shared_evidence_ref:String,
 heat_ratio:f64,heat_anchor_ms:i64,
 // Exact currently materialized event IDs (may be empty). Do not invent event links.
 event_ids:Vec<i64>,
 siblings:Vec<SiblingPlan>,
}
#[derive(Debug,Deserialize)]
#[serde(deny_unknown_fields)]
struct SiblingPlan{request_key:String,corrected_body:String,body_sha256:String,evidence_ref:String}
#[derive(Debug,Clone,PartialEq,Eq)]
struct EventLink{id:i64,owner:String,workspace:String,visibility:String}
#[derive(Debug)]
struct VerifiedParent{id:i64,vr:i64,event_time:Option<i64>,author:String,events:Vec<EventLink>,heat:f64,anchor:i64}
#[derive(Debug,Serialize,PartialEq,Eq)]
struct ChildReceipt{source_db:String,old_id:String,parent_st_id:String,request_key:String,child_st_id:String,child_vr_id:String,created_at_ms:i64,body_sha256:String}
#[derive(Debug,Serialize)]
struct Receipt<'a>{schema_version:u32,plan_id:&'a str,split_manifest_sha256:&'a str,migration_manifest_sha256:&'a str,migration_receipt_sha256:&'a str,target_store_id:&'a str,children:Vec<ChildReceipt>,cutover_ready:bool}
const SCHEMA_SQL:&str=r#"
CREATE TABLE IF NOT EXISTS lane4_semantic_split_plan(plan_id TEXT PRIMARY KEY,plan_sha256 TEXT NOT NULL,migration_receipt_sha256 TEXT NOT NULL,target_store_id TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS lane4_semantic_split_parent(parent_id INTEGER PRIMARY KEY,plan_id TEXT NOT NULL,source_db TEXT NOT NULL,old_id TEXT NOT NULL,parent_vr_id INTEGER NOT NULL,parent_revision INTEGER NOT NULL,original_sha256 TEXT NOT NULL,workspace TEXT NOT NULL,UNIQUE(source_db,old_id));
CREATE TABLE IF NOT EXISTS lane4_semantic_split_child(request_key TEXT PRIMARY KEY,parent_id INTEGER NOT NULL,ordinal INTEGER NOT NULL,child_id INTEGER NOT NULL UNIQUE,child_vr_id INTEGER NOT NULL UNIQUE,child_st_display_id TEXT NOT NULL UNIQUE,child_vr_display_id TEXT NOT NULL UNIQUE,body_sha256 TEXT NOT NULL,evidence_ref TEXT NOT NULL,created_at_ms INTEGER NOT NULL,heat_ratio REAL NOT NULL,heat_anchor_ms INTEGER NOT NULL,UNIQUE(parent_id,ordinal));
"#;
fn exact(s:&str)->bool{!s.is_empty()&&s.trim()==s&&!s.contains('\0')&&s.len()<=4096}
fn single_sentence(s:&str)->bool{
 let v:Vec<char>=s.chars().collect();
 if !exact(s)||s.starts_with('#')||v.iter().any(|x|matches!(x,'\r'|'\n')){return false;}
 for (i,c) in v.iter().enumerate(){
  let trailing=v[i+1..].iter().all(|x|matches!(x,'。'|'！'|'？'|'!'|'?'|'”'|'’'|'"'|')'|'）'|']'|'】'));
  if (matches!(c,'。'|'！'|'？'|'!'|'?')||(*c=='.'&&v.get(i+1).is_some_and(|x|x.is_whitespace())))&&!trailing{return false;}
 }
 true
}
fn check_plan(p:&SplitPlan,m:&MigrationPlan,mig_sha:&str)->R<()>{
 if p.schema_version!=1||!component_ok(&p.plan_id)||p.migration_plan_id!=m.plan_id||!p.migration_manifest_sha256.eq_ignore_ascii_case(mig_sha)||!hash_ok(&p.migration_receipt_sha256)||!component_ok(&p.target_store_id)||p.parents.is_empty()||p.parents.len()>1000{return Err(err("invalid exact semantic split plan identity"));}
 let mut parents=BTreeSet::new(); let mut requests=BTreeSet::new();
 for a in &p.parents{
  if !m.sources.iter().any(|s|s.label==a.source_db)||!exact(&a.old_id)||!exact(&a.parent_st_id)||!a.parent_st_id.starts_with("ST-")||!a.parent_vr_id.starts_with("VR-")||!exact(&a.parent_vr_id)||a.parent_revision<=0||!hash_ok(&a.original_body_sha256)||a.visibility!="workspace"||!exact(&a.workspace)||!exact(&a.grant_member)||a.grant_member=="shared"||!exact(&a.shared_evidence_ref)||!a.heat_ratio.is_finite()||a.heat_ratio<0.0||a.heat_ratio>1.0||a.heat_anchor_ms<0||a.siblings.is_empty()||a.siblings.len()>4||!parents.insert((a.source_db.clone(),a.old_id.clone())){return Err(err("invalid parent identity/scope/thermal or sibling count"));}
  if a.event_ids.iter().any(|i|*i<=0)||a.event_ids.windows(2).any(|w|w[0]>=w[1]){return Err(err("event IDs must be positive, sorted and unique"));}
  let mut bodies=BTreeSet::new();
  for c in &a.siblings{
   if !exact(&c.request_key)||!requests.insert(c.request_key.clone())||!single_sentence(&c.corrected_body)||!hash_ok(&c.body_sha256)||!hash_bytes(c.corrected_body.as_bytes()).eq_ignore_ascii_case(&c.body_sha256)||!exact(&c.evidence_ref)||!bodies.insert(c.corrected_body.clone()){return Err(err("invalid, duplicate or non-single-sentence sibling"));}
  }
 }
 Ok(())
}

fn verify_parent(store:&MemoryStore,a:&ParentPlan)->R<VerifiedParent>{
 let conn=store.core();
 let row:Option<(i64,String,String,String,i64,i64,String,String,String,String,String)> =conn.query_row(
 "SELECT o.internal_id,o.display_id,o.prefix,o.body,o.content_revision,o.current_version_internal_id,v.display_id,s.member,s.workspace,m.visibility,m.evidence_ref
 FROM lane4_migration_dispositions d JOIN content_objects o ON o.internal_id=d.new_internal_id
 JOIN versions v ON v.internal_id=o.current_version_internal_id AND v.object_internal_id=o.internal_id
 JOIN memory_layer_scope s ON s.object_internal_id=o.internal_id AND s.layer='short_term'
 JOIN memory_shared_scope m ON m.object_internal_id=o.internal_id
 WHERE d.source_db=?1 AND d.source_table='items' AND d.old_id=?2 AND d.active=1 AND d.disposition='corrected' AND d.target_status='active' AND d.legacy_status='active' AND o.deleted=0 AND o.forgotten=0
 AND NOT EXISTS(SELECT 1 FROM lane1_object_archive_state z WHERE z.object_internal_id=o.internal_id AND z.archived<>0)",params![a.source_db,a.old_id],
 |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?,r.get(9)?,r.get(10)?))).optional()?;
 let Some((id,display,prefix,primary,revision,vr,vrdisplay,member,ws,vis,evidence))=row else{return Err(err("parent is not active corrected shared ordinary imported ST"));};
 if display!=a.parent_st_id||prefix!="ST"||revision!=a.parent_revision||vrdisplay!=a.parent_vr_id||member!="shared"||ws!=a.workspace||vis!=a.visibility||evidence!=a.shared_evidence_ref||!single_sentence(&primary){return Err(err("parent exact ST/VR/revision/scope or primary sentence mismatch"));}
 let old:Option<(String,String)> =conn.query_row("SELECT old_body,correction_evidence_ref FROM lane4_item_lifecycle_projection WHERE target_internal_id=?1 AND source_db=?2 AND old_id=?3 AND new_layer='short_term' AND semantic_state='verified_corrected' AND content_revision=?4 AND version_internal_id=?5 AND trim(source_evidence_ref)<>'' AND trim(correction_evidence_ref)<>''",params![id,a.source_db,a.old_id,revision,vr],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
 let Some((original,_))=old else{return Err(err("verified corrected source provenance absent"));};
 if !hash_bytes(original.as_bytes()).eq_ignore_ascii_case(&a.original_body_sha256){return Err(err("original body SHA-256 mismatch"));}
 if a.siblings.iter().any(|s|s.corrected_body==primary||s.corrected_body==original){return Err(err("sibling duplicates primary or complete original"));}
 // Real explicit workspace admission, not merely a shared member marker.
 if !crate::recall_service_scope::shared_visible(store,id,&crate::recall_service_scope::ServiceScope{member:a.grant_member.clone(),workspace:a.workspace.clone()})?{return Err(err("explicit shared workspace grant missing"));}
 let author:String=conn.query_row("SELECT source_author FROM memory_shared_scope WHERE object_internal_id=?1",[id],|r|r.get(0))?;
 let ledger:Option<(f64,i64,String)> =conn.query_row("SELECT heat_ratio,rebased_anchor_ms,proof_json FROM lane4_migration_thermal_ledger WHERE source_db=?1 AND source_table='items' AND old_id=?2 AND target_internal_id=?3 AND state='verified' AND heat_ratio IS NOT NULL AND rebased_anchor_ms IS NOT NULL",params![a.source_db,a.old_id,id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
 let Some((heat,anchor,proof))=ledger else{return Err(err("parent verified thermal ledger required"));};
 let proof:ThermalProof=serde_json::from_str(&proof)?;
 if proof.member!="shared"||proof.layer!="short_term"||(heat-a.heat_ratio).abs()>1e-12||anchor!=a.heat_anchor_ms{return Err(err("parent thermal plan differs from verified ledger"));}
 let actual:(f64,f64,i64,Option<i64>)=conn.query_row("SELECT o.heat,h.last_heat,h.updated_at_ms,o.event_time_ms FROM content_objects o JOIN lane1_heat h ON h.object_internal_id=o.internal_id WHERE o.internal_id=?1",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
 if actual.0!=heat||actual.1!=heat||actual.2!=anchor{return Err(err("parent thermal witness differs"));}
 let mut events=Vec::new();
 if crate::recall_service_scope::table(store,"lane1_event_links")?{
  let mut q=conn.prepare("SELECT l.event_id,l.owner_member,l.workspace,l.visibility,e.workspace FROM lane1_event_links l LEFT JOIN lane1_event_anchors e ON e.event_id=l.event_id WHERE l.target_id=?1 AND l.target_kind='ST' ORDER BY l.event_id")?;
  let rows=q.query_map([id],|r|Ok((EventLink{id:r.get(0)?,owner:r.get(1)?,workspace:r.get(2)?,visibility:r.get(3)?},r.get::<_,Option<String>>(4)?)))?.collect::<std::result::Result<Vec<_>,_>>()?;
  for (l,event_ws) in rows{
   // Never copy a private/member-owned event association into a new shared object.
   if l.owner!="shared"||l.workspace!=a.workspace||event_ws.as_deref()!=Some(&a.workspace)||!conn.query_row("SELECT EXISTS(SELECT 1 FROM memory_shared_event_scope WHERE event_id=?1 AND visibility='workspace' AND trim(source_evidence_ref)<>'')",[l.id],|r|r.get::<_,bool>(0))?||!crate::recall_service_scope::event_visible(store,l.id,&crate::recall_service_scope::ServiceScope{member:a.grant_member.clone(),workspace:a.workspace.clone()})?{return Err(err("parent event link lacks exact shared workspace provenance"));}
   events.push(l);
  }
 }
 if events.iter().map(|v|v.id).collect::<Vec<_>>()!=a.event_ids{return Err(err("parent event links differ from exact split plan"));}
 Ok(VerifiedParent{id,vr,event_time:actual.3,author,events,heat,anchor})
}

fn receipt_for(store:&MemoryStore,a:&ParentPlan,p:&VerifiedParent,s:&SiblingPlan,ordinal:usize)->R<Option<ChildReceipt>>{
 let conn=store.core();
 let row:Option<(i64,i64,String,String,String,String,i64,f64,i64,i64,i64)> =conn.query_row("SELECT child_id,child_vr_id,child_st_display_id,child_vr_display_id,body_sha256,evidence_ref,created_at_ms,heat_ratio,heat_anchor_ms,parent_id,ordinal FROM lane4_semantic_split_child WHERE request_key=?1",[&s.request_key],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?,r.get(9)?,r.get(10)?))).optional()?;
 let Some((id,vr,disp,vrdisp,hash,evidence,created,heat,anchor,parent,ord))=row else{return Ok(None);};
 if parent!=p.id||ord!=ordinal as i64||!hash.eq_ignore_ascii_case(&s.body_sha256)||evidence!=s.evidence_ref||heat!=p.heat||anchor!=p.anchor{return Err(err("split child request/receipt semantic drift"));}
 let obj=store.get_object(id)?.ok_or_else(||err("split child missing"))?;
 let ver=store.get_version(vr)?.ok_or_else(||err("split child version missing"))?;
 if obj.prefix!=Prefix::St||obj.deleted||obj.forgotten||obj.content_revision!=1||obj.current_version_internal_id!=Some(vr)||obj.body.as_deref()!=Some(&s.corrected_body)||obj.display_id!=disp||obj.created_at_ms!=created||obj.event_time_ms!=p.event_time||obj.heat!=heat||ver.object_internal_id!=id||ver.display_id!=vrdisp||ver.body.as_deref()!=Some(&s.corrected_body)||ver.version_no!=1{return Err(err("split child body/version/event/thermal identity drift"));}
 let scope:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM memory_layer_scope s JOIN memory_shared_scope m ON m.object_internal_id=s.object_internal_id JOIN lane1_heat h ON h.object_internal_id=s.object_internal_id WHERE s.object_internal_id=?1 AND s.layer='short_term' AND s.member='shared' AND s.workspace=?2 AND m.visibility='workspace' AND m.source_author=?3 AND m.evidence_ref=?4 AND h.updated_at_ms=?5 AND h.last_heat=?6 AND h.access_count=0 AND h.last_access_ms IS NULL)",params![id,a.workspace,p.author,a.shared_evidence_ref,p.anchor,p.heat],|r|r.get(0))?;
 let source:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM sources WHERE object_internal_id=?1 AND source_kind='semantic_split' AND source_ref=?2 AND note=?3 AND commit_internal_id=?4)",params![id,a.parent_st_id,s.evidence_ref,ver.commit_internal_id],|r|r.get(0))?;
 let legacy:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM offline_id_map WHERE new_internal_id=?1)",[id],|r|r.get(0))?;
 if !scope||!source||legacy||!crate::recall_service_scope::shared_visible(store,id,&crate::recall_service_scope::ServiceScope{member:a.grant_member.clone(),workspace:a.workspace.clone()})?{return Err(err("split child provenance/scope/thermal invalid"));}
 let mut q=conn.prepare("SELECT event_id,owner_member,workspace,visibility FROM lane1_event_links WHERE target_id=?1 AND target_kind='ST' ORDER BY event_id")?;
 let actual=q.query_map([id],|r|Ok(EventLink{id:r.get(0)?,owner:r.get(1)?,workspace:r.get(2)?,visibility:r.get(3)?}))?.collect::<std::result::Result<Vec<_>,_>>()?;
 if actual!=p.events{return Err(err("split child event links differ"));}
 Ok(Some(ChildReceipt{source_db:a.source_db.clone(),old_id:a.old_id.clone(),parent_st_id:a.parent_st_id.clone(),request_key:s.request_key.clone(),child_st_id:disp,child_vr_id:vrdisp,created_at_ms:created,body_sha256:hash}))
}

fn create_child(store:&mut MemoryStore,a:&ParentPlan,p:&VerifiedParent,s:&SiblingPlan,ordinal:usize)->R<ChildReceipt>{
 let ctx=WriteContext{event_time_ms:p.event_time,note:Some("verified semantic split sibling".into()),sources:vec![SourceInput{source_kind:"semantic_split".into(),source_ref:a.parent_st_id.clone(),note:Some(s.evidence_ref.clone())}],..WriteContext::default()};
 store.create_object_in_scope_with_hook(Prefix::St,&s.corrected_body,"shared",&a.workspace,&ctx,|conn,id|{
  // This is the same core transaction as native CM/ST/VR, scope and creation.
  let (disp,vr,vrdisp,created):(String,i64,String,i64)=conn.query_row("SELECT o.display_id,v.internal_id,v.display_id,o.created_at_ms FROM content_objects o JOIN versions v ON v.internal_id=o.current_version_internal_id WHERE o.internal_id=?1",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
  conn.execute("INSERT INTO memory_shared_scope(object_internal_id,visibility,source_author,evidence_ref) VALUES(?1,'workspace',?2,?3)",params![id,p.author,a.shared_evidence_ref])?;
  conn.execute("UPDATE content_objects SET heat=?1 WHERE internal_id=?2",params![p.heat,id])?;
  conn.execute("UPDATE lane1_heat SET updated_at_ms=?1,last_heat=?2,access_count=0,last_access_ms=NULL WHERE object_internal_id=?3",params![p.anchor,p.heat,id])?;
  for l in &p.events{conn.execute("INSERT INTO lane1_event_links(event_id,target_kind,target_id,owner_member,workspace,visibility,linked_at_ms) VALUES(?1,'ST',?2,?3,?4,?5,?6)",params![l.id,id,l.owner,l.workspace,l.visibility,created])?;}
  conn.execute("INSERT INTO lane4_semantic_split_child(request_key,parent_id,ordinal,child_id,child_vr_id,child_st_display_id,child_vr_display_id,body_sha256,evidence_ref,created_at_ms,heat_ratio,heat_anchor_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",params![s.request_key,p.id,ordinal as i64,id,vr,disp,vrdisp,s.body_sha256.to_lowercase(),s.evidence_ref,created,p.heat,p.anchor])?;
  Ok(())
 })?;
 receipt_for(store,a,p,s,ordinal)?.ok_or_else(||err("atomic child receipt absent"))
}
pub fn run_semantic_split(args:SplitRunnerArgs)->R<serde_json::Value>{
 let mig_path=file_path(&args.migration_plan)?;let split_path=file_path(&args.split_plan)?;
 let src=root_path(&args.source_root,true)?;let dst=root_path(&args.dest_root,true)?;let anchor=root_path(&args.anchor_root,true)?;
 for p in [&src,&dst,&anchor]{no_sealed(p)?;}
 if !disjoint(&src,&dst)||!disjoint(&src,&anchor)||!disjoint(&dst,&anchor)||inside(&mig_path,&dst)||inside(&mig_path,&anchor)||inside(&split_path,&dst)||inside(&split_path,&anchor)||key(&split_path)==key(&mig_path){return Err(err("disjoint copied source, offline target, independent anchor; plans outside output required"));}
 let (migration,mig_sha):(MigrationPlan,String)=read_json(&mig_path,128*1024*1024)?;validate(&migration)?;
 let (plan,split_sha):(SplitPlan,String)=read_json(&split_path,128*1024*1024)?;check_plan(&plan,&migration,&mig_sha)?;
 let (copy,_):(CopyMarker,String)=read_json(&src.join(COPY_MARKER),64*1024)?;
 if copy.schema_version!=SCHEMA||copy.plan_id!=migration.plan_id||!copy.source_copy||!copy.manifest_sha256.eq_ignore_ascii_case(&mig_sha){return Err(err("copied-source marker differs"));}
 let marker=RunMarker{schema_version:SCHEMA,plan_id:migration.plan_id.clone(),manifest_sha256:mig_sha.clone(),source_root:key(&src),dest_root:key(&dst),anchor_root:key(&anchor)};
 let (d,_):(RunMarker,String)=read_json(&dst.join(RUN_MARKER),64*1024)?;let(a,_):(RunMarker,String)=read_json(&anchor.join(ANCHOR_MARKER),64*1024)?;
 if d!=marker||a!=marker{return Err(err("offline run or independent anchor marker mismatch"));}
 let _lock1=lock(&dst.join(".uc-r2.lock"))?;let _lock2=lock(&anchor.join(".uc-r2.lock"))?;
 let migration_receipt_path=dst.join(RECEIPT);let mig_receipt=read_receipt_bytes(&migration_receipt_path)?;
 if !hash_bytes(&mig_receipt).eq_ignore_ascii_case(&plan.migration_receipt_sha256){return Err(err("sealed migration receipt hash mismatch"));}
 let saved:serde_json::Value=serde_json::from_slice(&mig_receipt)?;
 if saved.get("target_store_id").and_then(|v|v.as_str())!=Some(plan.target_store_id.as_str())||saved.get("cutover_ready").and_then(|v|v.as_bool())!=Some(false){return Err(err("not exact non-live completed target receipt"));}
 let data=dst.join("data");let cache=dst.join("source-cache");let mut offline_guards=Vec::new();offline_tree(&data,&mut offline_guards)?;offline_tree(&anchor,&mut offline_guards)?;no_reparse(&cache)?;
 for p in [data.join(CORE_FILE),data.join(TRANSCRIPT_FILE),data.join(RUNTIME_FILE),data.join(crate::HIGHWATER_FILE),data.join(crate::WITNESS_FILE),anchor.join(format!("{}.anchor.db",plan.target_store_id))]{no_reparse(&p)?;if !p.is_file(){return Err(err("completed target and allocator files required"));}}
 verify_thermal_evidence_file(&src,&migration)?;
 let originals=migration.sources.iter().map(|s|verify_source(&src,s)).collect::<R<Vec<_>>>()?;
 let caches=migration.sources.iter().enumerate().map(|(i,s)|{let p=cache.join(format!("source-{i:04}.sqlite"));verify_existing_hash(&p,&s.sha256,s.bytes)?;Ok(p)}).collect::<R<Vec<_>>>()?;
 drop(offline_guards);
 // Native siblings use actual creation time and native ID allocator, not migration's historical clock.
 let mut store=MemoryStore::open_with_anchor(&data,&anchor,Arc::new(SystemClock))?;
 if store.is_allocator_blocked()||store.is_content_read_blocked()||store.store_id()!=Some(plan.target_store_id.as_str()){return Err(err("allocator or independent target identity invalid"));}
 let check_original=|store:&mut MemoryStore|->R<()>{
  let ids=register_workspaces(store,&migration,false)?;let mut current=verify_all(store,&migration,&caches,&mig_sha)?;
  (current.thermal_verified_count,current.thermal_unknown_count)=import_thermal(store,&migration,&caches,&ids,false)?;
  register_maintenance(store,&migration,&caches,&ids,false)?;
  if serde_json::to_vec_pretty(&current)?!=mig_receipt{return Err(err("completed migration receipt differs from reconciled actual store"));}
  Ok(())
 };
 check_original(&mut store)?;
 // Validate all parents and sentence plans before business writes.
 let parents=plan.parents.iter().map(|a|verify_parent(&store,a)).collect::<R<Vec<_>>>()?;
 let receipt_path=dst.join(format!("semantic-split-{}.json",hash_bytes(plan.plan_id.as_bytes())));no_reparse(&receipt_path)?;
 let tables=crate::recall_service_scope::table(&store,"lane4_semantic_split_plan")?;
 let sealed=receipt_path.exists()||suff(&receipt_path,".partial").exists();
 if sealed&&!tables{return Err(err("sealed or partially sealed split receipt lacks actual ledger"));}
 if args.mode==SplitMode::Reconcile&&!tables{return Err(err("reconcile requires prior semantic split apply"));}
 if args.mode==SplitMode::Reconcile&&!receipt_path.exists(){return Err(err("reconcile requires completed split receipt; resume via apply"));}
 if receipt_path.exists(){let r:serde_json::Value=serde_json::from_slice(&read_receipt_bytes(&receipt_path)?)?;if r.get("split_manifest_sha256").and_then(|x|x.as_str())!=Some(&split_sha){return Err(err("existing split receipt binds different exact plan"));}}
 let same_plan=(split_sha.clone(),plan.migration_receipt_sha256.to_lowercase(),plan.target_store_id.clone());
 if tables{
  let prior:Option<(String,String,String)>=store.core().query_row("SELECT plan_sha256,migration_receipt_sha256,target_store_id FROM lane4_semantic_split_plan WHERE plan_id=?1",[&plan.plan_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
  if (sealed&&prior.is_none())||prior.as_ref().is_some_and(|v|v!=&same_plan){return Err(err("split plan drift"));}
  for (a,p) in plan.parents.iter().zip(&parents){
   let prior:Option<(String,String,String,i64,i64,String,String)>=store.core().query_row("SELECT plan_id,source_db,old_id,parent_vr_id,parent_revision,original_sha256,workspace FROM lane4_semantic_split_parent WHERE parent_id=?1",[p.id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?))).optional()?;
   let expected=(plan.plan_id.clone(),a.source_db.clone(),a.old_id.clone(),p.vr,a.parent_revision,a.original_body_sha256.to_lowercase(),a.workspace.clone());
   if (sealed&&prior.is_none())||prior.as_ref().is_some_and(|v|v!=&expected){return Err(err("parent already reserved to another split or changed"));}
   for (ordinal,s) in a.siblings.iter().enumerate(){if receipt_for(&store,a,p,s,ordinal)?.is_none()&&sealed{return Err(err("sealed split child receipt missing; refuse minting replacement"));}}
  }
 }
 if args.mode==SplitMode::Apply && !sealed {
  let conn=store.core();
  conn.execute_batch("BEGIN IMMEDIATE")?;
  let reserve=(||->R<()>{
   conn.execute_batch(SCHEMA_SQL)?;
   conn.execute("INSERT OR IGNORE INTO lane4_semantic_split_plan VALUES(?1,?2,?3,?4)",params![plan.plan_id,same_plan.0,same_plan.1,same_plan.2])?;
   for(a,p)in plan.parents.iter().zip(&parents){conn.execute("INSERT OR IGNORE INTO lane4_semantic_split_parent VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",params![p.id,plan.plan_id,a.source_db,a.old_id,p.vr,a.parent_revision,a.original_body_sha256.to_lowercase(),a.workspace])?;}
   Ok(())
  })();
  match reserve{Ok(())=>conn.execute_batch("COMMIT")?,Err(e)=>{let _=conn.execute_batch("ROLLBACK");return Err(e);}}
 }
 let mut children=Vec::new();
 for(a,p)in plan.parents.iter().zip(&parents){
  for(ordinal,s)in a.siblings.iter().enumerate(){
   let x=match receipt_for(&store,a,p,s,ordinal)?{Some(r)=>r,None if args.mode==SplitMode::Apply&&!sealed=>create_child(&mut store,a,p,s,ordinal)?,None=>return Err(err("split child receipt missing"))};
   children.push(x);
  }
 }
 let actual:i64=store.core().query_row("SELECT COUNT(*) FROM lane4_semantic_split_child c JOIN lane4_semantic_split_parent p ON p.parent_id=c.parent_id WHERE p.plan_id=?1",[&plan.plan_id],|r|r.get(0))?;
 if actual!=children.len() as i64{return Err(err("unexpected split children in ledger"));}
 // New siblings must never alter original source reconciliation or immutable receipt.
 check_original(&mut store)?;
 for((s,o),c)in migration.sources.iter().zip(&originals).zip(&caches){verify_existing_hash(&o.path,&s.sha256,s.bytes)?;verify_existing_hash(c,&s.sha256,s.bytes)?;}
 if read_receipt_bytes(&migration_receipt_path)?!=mig_receipt||hash_file(&mig_path)?.0!=mig_sha||hash_file(&split_path)?.0!=split_sha{return Err(err("original migration receipt or exact input changed during split"));}
 let count=children.len();
 let receipt=Receipt{schema_version:1,plan_id:&plan.plan_id,split_manifest_sha256:&split_sha,migration_manifest_sha256:&mig_sha,migration_receipt_sha256:&plan.migration_receipt_sha256,target_store_id:&plan.target_store_id,children,cutover_ready:false};
 let receipt_sha=persist_category_receipt(&receipt_path,&serde_json::to_vec_pretty(&receipt)?)?;
 Ok(serde_json::json!({"status":"consistent","planId":plan.plan_id,"splitManifestSha256":split_sha,"receiptSha256":receipt_sha,"targetStoreId":plan.target_store_id,"parents":plan.parents.len(),"children":count,"cutoverReady":false}))
}

// Invoked by original migration reconciliation: count exactly the independently
// authorized native child review states, without changing original migration
// evidence/counts. No generic native object is exempted.
pub(super) fn verified_fresh_review_count(store:&MemoryStore)->R<i64>{
 if !crate::recall_service_scope::table(store,"lane4_semantic_split_child")?{return Ok(0)}
 let c=store.core();
 let total:i64=c.query_row("SELECT COUNT(*) FROM lane4_semantic_split_child",[],|r|r.get(0))?;
 let ok:i64=c.query_row("SELECT COUNT(*) FROM lane4_semantic_split_child l
 JOIN lane4_semantic_split_parent p ON p.parent_id=l.parent_id
 JOIN lane4_semantic_split_plan plan ON plan.plan_id=p.plan_id
 JOIN content_objects parent ON parent.internal_id=p.parent_id
 JOIN content_objects o ON o.internal_id=l.child_id
 JOIN versions v ON v.internal_id=l.child_vr_id AND v.object_internal_id=o.internal_id
 JOIN memory_layer_scope s ON s.object_internal_id=o.internal_id
 JOIN memory_shared_scope m ON m.object_internal_id=o.internal_id
 JOIN memory_shared_scope pm ON pm.object_internal_id=parent.internal_id
 JOIN lane1_heat h ON h.object_internal_id=o.internal_id
 JOIN lane2_maint_fresh_short_term f ON f.memory_internal_id=o.internal_id
 JOIN lane2_memory_review_state r ON r.memory_internal_id=o.internal_id
 WHERE parent.prefix='ST' AND parent.deleted=0 AND parent.forgotten=0 AND parent.content_revision=p.parent_revision AND parent.current_version_internal_id=p.parent_vr_id
 AND o.prefix='ST' AND o.deleted=0 AND o.forgotten=0 AND o.content_revision=1 AND o.current_version_internal_id=v.internal_id AND o.display_id=l.child_st_display_id AND v.display_id=l.child_vr_display_id AND o.created_at_ms=l.created_at_ms
 AND o.heat=l.heat_ratio AND h.last_heat=l.heat_ratio AND h.updated_at_ms=l.heat_anchor_ms AND h.access_count=0 AND h.last_access_ms IS NULL
 AND s.layer='short_term' AND s.member='shared' AND s.workspace=p.workspace AND m.visibility='workspace' AND m.evidence_ref=pm.evidence_ref AND m.source_author=pm.source_author
 AND f.registered_at_ms=o.created_at_ms AND r.created_at_ms=o.created_at_ms AND r.member=s.member AND r.workspace=s.workspace AND r.consolidation_eligible=0 AND r.consolidated_at_ms IS NULL
 AND NOT EXISTS(SELECT 1 FROM offline_id_map m2 WHERE m2.new_internal_id=o.internal_id)
 AND EXISTS(SELECT 1 FROM sources src WHERE src.object_internal_id=o.internal_id AND src.source_kind='semantic_split' AND src.source_ref=parent.display_id AND src.note=l.evidence_ref AND src.commit_internal_id=v.commit_internal_id)",[],|r|r.get(0))?;
 if ok!=total{return Err(err("semantic split native fresh review evidence disagrees"));}
 // Avoid allowing arbitrary ledger row with forged shape/body hash. All child
 // bodies, source parent identity and actual native version are checked.
 let mut q=c.prepare("SELECT l.body_sha256,o.body,v.body,p.original_sha256,lp.old_body,p.source_db,p.old_id,lp.source_db,lp.old_id,plan.target_store_id FROM lane4_semantic_split_child l JOIN lane4_semantic_split_parent p ON p.parent_id=l.parent_id JOIN lane4_semantic_split_plan plan ON plan.plan_id=p.plan_id JOIN content_objects o ON o.internal_id=l.child_id JOIN versions v ON v.internal_id=l.child_vr_id JOIN lane4_item_lifecycle_projection lp ON lp.target_internal_id=p.parent_id WHERE lp.semantic_state='verified_corrected' AND lp.content_revision=p.parent_revision AND lp.version_internal_id=p.parent_vr_id AND lp.new_layer='short_term'")?;
 let mut rows=q.query([])?;let mut seen=0i64;
 while let Some(r)=rows.next()?{let h:String=r.get(0)?;let b:String=r.get(1)?;let vb:String=r.get(2)?;let orig:String=r.get(3)?;let ob:String=r.get(4)?;let db:String=r.get(5)?;let old:String=r.get(6)?;let ldb:String=r.get(7)?;let lo:String=r.get(8)?;let target:String=r.get(9)?;if !single_sentence(&b)||b!=vb||hash_bytes(b.as_bytes())!=h||hash_bytes(ob.as_bytes())!=orig||db!=ldb||old!=lo||store.store_id()!=Some(target.as_str()){return Err(err("semantic split native child or parent provenance mismatch"));}seen+=1;}
 if seen!=total{return Err(err("semantic split native parent proof absent"));}
 Ok(ok)
}
