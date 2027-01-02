//! Dedicated offline category command. Child of offline_migrate to reuse the
//! exact path, marker, lock and deep-reconciliation contracts of the real runner.
use super::*;
use crate::lane4_category_projection::{CategoryGap,CategoryProjectionPlan,ItemScopeEvidence,project_categories_checked};
use rusqlite::types::ValueRef;

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum CategoryMode {Apply,Reconcile}
impl CategoryMode {pub fn parse(s:&str)->R<Self>{match s{"apply"=>Ok(Self::Apply),"reconcile"=>Ok(Self::Reconcile),_=>Err(err("invalid category mode"))}}}
pub struct CategoryRunnerArgs {pub mode:CategoryMode,pub migration_plan:PathBuf,pub category_plan:PathBuf,pub source_root:PathBuf,pub dest_root:PathBuf,pub anchor_root:PathBuf}
#[derive(Debug,Deserialize)]
#[serde(deny_unknown_fields)]
struct CategoryOperatorPlan {
 schema_version:u32, plan_id:String, migration_plan_id:String, migration_manifest_sha256:String, migration_receipt_sha256:String, target_store_id:String,
 source_db:String, relative_path:String, source_bytes:u64, source_sha256:String, projection_ms:i64,
 items:Vec<OperatorItem>, approved_gaps:Vec<CategoryGap>,
}
#[derive(Debug,Deserialize)]
#[serde(deny_unknown_fields)]
struct OperatorItem {old_item_id:String, member:String, workspace:String, visibility:String, evidence_ref:String}
#[derive(Serialize)]
struct CategoryReceipt<'a>{schema_version:u32,plan_id:&'a str,category_manifest_sha256:&'a str,migration_manifest_sha256:&'a str,migration_receipt_sha256:&'a str,target_store_id:&'a str,source_db:&'a str,source_sha256:&'a str,source_bytes:u64,projection_ms:i64,categories:usize,topics:usize,assigned:usize,gaps:Vec<CategoryGap>,mapping_sha256:String,cutover_ready:bool}
fn no_sidecars(p:&Path)->R<()> {for suffix in ["-wal","-shm","-journal"]{let side=suff(p,suffix);no_reparse(&side)?;if fs::symlink_metadata(&side).is_ok(){return Err(err("SQLite sidecar present; close all writers before offline category projection"));}}Ok(())}
pub(super) fn offline_tree(dir:&Path,guards:&mut Vec<File>)->R<()> {
 no_reparse(dir)?;if !dir.is_dir(){return Err(err("offline data/anchor directory absent"));}
 for e in fs::read_dir(dir)?{let p=e?.path();no_reparse(&p)?;
 if p.is_dir(){offline_tree(&p,guards)?;continue;}if !p.is_file(){return Err(err("unexpected offline file type"));}
 let n=p.file_name().and_then(|x|x.to_str()).ok_or_else(||err("invalid offline file name"))?;
 let is_db=n.ends_with(".db")||n.ends_with(".sqlite");let is_wal=n.ends_with("-wal");let is_shm=n.ends_with("-shm");
 if n.ends_with("-journal"){return Err(err("target has rollback journal; recover with original runner first"));}
 if !(is_db||is_wal||is_shm){continue;}
 // Closed read-only SQLite inspection can leave a valid WAL/SHM pair; a live
 // process with open handles cannot pass the exclusive Windows share check.
 #[cfg(windows)]let mut f={use std::os::windows::fs::OpenOptionsExt;OpenOptions::new().read(true).share_mode(0).open(&p).map_err(|_|err("target has live SQLite file handle; stop all services before offline projection"))?};
 #[cfg(not(windows))]let mut f={if is_db{let c=Connection::open_with_flags(&p,OpenFlags::SQLITE_OPEN_READ_WRITE)?;c.busy_timeout(std::time::Duration::ZERO)?;c.execute_batch("PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE; ROLLBACK;").map_err(|_|err("target has live SQLite connection"))?;}let f=OpenOptions::new().read(true).write(true).open(&p)?;f.try_lock().map_err(|_|err("target file lock held"))?;f};
 let len=f.metadata()?.len();if is_wal&&len!=0{let mut header=[0u8;4];if len<32||f.read_exact(&mut header).is_err()||!matches!(u32::from_be_bytes(header),0x377f0682|0x377f0683){return Err(err("target has invalid SQLite sidecars; recover with migration runner first"));}}
 if is_shm&&len!=0&&len%32768!=0{return Err(err("target has invalid SQLite sidecars; recover with migration runner first"));}
 guards.push(f);
 }
 Ok(())
}
pub(super) fn verify_existing_hash(path:&Path,want:&str,bytes:u64)->R<()> {no_reparse(path)?;no_sidecars(path)?;if !path.is_file(){return Err(err("sealed source/cache missing"));}let (h,n)=hash_file(path)?;if n!=bytes||!h.eq_ignore_ascii_case(want){return Err(err("sealed source/cache differs"));}Ok(())}
pub(super) fn read_receipt_bytes(path:&Path)->R<Vec<u8>>{no_reparse(path)?;if !path.is_file()||fs::metadata(path)?.len()>128*1024*1024{return Err(err("required completed receipt missing or oversized"));}Ok(fs::read(path)?)}
fn digest_mapping(store:&MemoryStore,source:&str)->R<String>{
 let mut h=Sha256::new();h.update(b"uc-r2-category-mapping-v1");
 // All typed original evidence, topic IDs and association receipts; ordered by
 // primary identity, not by an unstable row order. No labels printed to logs.
 for (kind,sql) in [
 ("categories","SELECT old_seq,name,description,created_at_ms FROM lane4_category_evidence WHERE source_db=?1 ORDER BY old_seq"),
 ("topics","SELECT old_seq,member,workspace,topic_id,display_id,canonical_key,alias_key FROM lane4_category_topics WHERE source_db=?1 ORDER BY old_seq,member,workspace"),
 ("membership","SELECT old_item_id,raw_category,old_seq,member,workspace,target_internal_id,topic_id,evidence_ref,state FROM lane4_category_membership WHERE source_db=?1 ORDER BY old_item_id")]{
 h.update((kind.len() as u64).to_be_bytes());h.update(kind.as_bytes());let mut q=store.core().prepare(sql)?;let columns=q.column_count();let mut rows=q.query([source])?;let mut count=0u64;
 while let Some(row)=rows.next()?{count+=1;h.update([1]);for i in 0..columns{match row.get_ref(i)?{ValueRef::Null=>{h.update([0]);h.update(0u64.to_be_bytes());},ValueRef::Integer(v)=>{h.update([1]);h.update(8u64.to_be_bytes());h.update(v.to_be_bytes());},ValueRef::Text(v)=>{h.update([2]);h.update((v.len() as u64).to_be_bytes());h.update(v);},_=>return Err(err("unexpected category receipt value type"))}}}h.update([0]);h.update(count.to_be_bytes());}
 Ok(hex(&h.finalize()))
}
pub(super) fn persist_category_receipt(path:&Path,bytes:&[u8])->R<String>{
 no_reparse(path)?;let part=suff(path,".partial");no_reparse(&part)?;
 if path.exists(){if read_receipt_bytes(path)?!=bytes{return Err(err("sealed category receipt mismatch; not overwritten"));}return Ok(hash_bytes(bytes));}
 if part.exists(){if read_receipt_bytes(&part)?!=bytes{return Err(err("partial category receipt differs; inspect manually"));}}else{let mut f=OpenOptions::new().create_new(true).write(true).open(&part)?;f.write_all(bytes)?;f.sync_all()?;}
 fs::rename(&part,path)?;Ok(hash_bytes(bytes))
}

pub fn run_category_projection(args:CategoryRunnerArgs)->R<serde_json::Value>{
 let mig_path=file_path(&args.migration_plan)?;let cat_path=file_path(&args.category_plan)?;
 let src=root_path(&args.source_root,true)?;let dst=root_path(&args.dest_root,true)?;let anchor=root_path(&args.anchor_root,true)?;
 for p in [&src,&dst,&anchor]{no_sealed(p)?;}
 if !disjoint(&src,&dst)||!disjoint(&src,&anchor)||!disjoint(&dst,&anchor)||inside(&mig_path,&dst)||inside(&mig_path,&anchor)||inside(&cat_path,&dst)||inside(&cat_path,&anchor)||key(&cat_path)==key(&mig_path){return Err(err("disjoint copied source, offline target and external anchor; plans outside outputs required"));}
 let (migration,mig_sha):(MigrationPlan,String)=read_json(&mig_path,128*1024*1024)?;validate(&migration)?;
 let (category,cat_sha):(CategoryOperatorPlan,String)=read_json(&cat_path,128*1024*1024)?;
 if category.schema_version!=1||category.plan_id.trim().is_empty()||category.migration_plan_id!=migration.plan_id||!category.migration_manifest_sha256.eq_ignore_ascii_case(&mig_sha)||!hash_ok(&category.migration_receipt_sha256)||!component_ok(&category.target_store_id)||category.projection_ms!=migration.migration_now_ms{return Err(err("category plan is not bound to migration identity/clock"));}
 let (idx,source)=migration.sources.iter().enumerate().find(|(_,s)|s.label==category.source_db).ok_or_else(||err("category source absent from migration plan"))?;
 if source.relative_path!=category.relative_path||source.bytes!=category.source_bytes||!source.sha256.eq_ignore_ascii_case(&category.source_sha256){return Err(err("category plan source identity differs from original migration manifest"));}
 let mut items=Vec::with_capacity(category.items.len());for p in &category.items{let mode=match p.visibility.as_str(){"private"=>p.member!="shared"&&!p.workspace.is_empty(),"private-global"=>p.member!="shared"&&p.workspace.is_empty(),"workspace"=>p.member=="shared"&&!p.workspace.is_empty(),"user-global"=>p.member=="shared"&&p.workspace.is_empty(),_=>false};if !mode||p.member.trim().is_empty()||p.member.trim()!=p.member||p.workspace.trim()!=p.workspace||p.old_item_id.trim().is_empty()||p.evidence_ref.trim().is_empty(){return Err(err("explicit category item visibility/identity witness invalid"));}items.push(ItemScopeEvidence{old_item_id:p.old_item_id.clone(),member:p.member.clone(),workspace:p.workspace.clone(),evidence_ref:p.evidence_ref.clone()});}
 let (copy,_):(CopyMarker,String)=read_json(&src.join(COPY_MARKER),64*1024)?;
 if copy.schema_version!=SCHEMA||copy.plan_id!=migration.plan_id||!copy.source_copy||!copy.manifest_sha256.eq_ignore_ascii_case(&mig_sha){return Err(err("copied-source marker differs"));}
 let marker=RunMarker{schema_version:SCHEMA,plan_id:migration.plan_id.clone(),manifest_sha256:mig_sha.clone(),source_root:key(&src),dest_root:key(&dst),anchor_root:key(&anchor)};
 let (d,_):(RunMarker,String)=read_json(&dst.join(RUN_MARKER),64*1024)?;let (a,_):(RunMarker,String)=read_json(&anchor.join(ANCHOR_MARKER),64*1024)?;
 if d!=marker||a!=marker{return Err(err("offline run or independent anchor marker mismatch"));}
 let _lock1=lock(&dst.join(".uc-r2.lock"))?;let _lock2=lock(&anchor.join(".uc-r2.lock"))?;
 let migration_receipt_path=dst.join(RECEIPT);let mig_receipt=read_receipt_bytes(&migration_receipt_path)?;
 if !hash_bytes(&mig_receipt).eq_ignore_ascii_case(&category.migration_receipt_sha256){return Err(err("sealed migration receipt hash mismatch"));}
 let saved:serde_json::Value=serde_json::from_slice(&mig_receipt)?;
 if saved.get("target_store_id").and_then(|v|v.as_str())!=Some(category.target_store_id.as_str())||saved.get("cutover_ready").and_then(|v|v.as_bool())!=Some(false){return Err(err("receipt is not the expected non-live offline target identity"));}
 let data=dst.join("data");let cache=dst.join("source-cache");let mut offline_guards=Vec::new();offline_tree(&data,&mut offline_guards)?;offline_tree(&anchor,&mut offline_guards)?;no_reparse(&cache)?;
 for p in [data.join(CORE_FILE),data.join(TRANSCRIPT_FILE),data.join(RUNTIME_FILE),data.join(crate::HIGHWATER_FILE),data.join(crate::WITNESS_FILE),anchor.join(format!("{}.anchor.db",category.target_store_id))]{no_reparse(&p)?;if !p.is_file(){return Err(err("completed target store/independent allocator anchor files required"));}}
 verify_thermal_evidence_file(&src,&migration)?;
 let originals=migration.sources.iter().map(|s|verify_source(&src,s)).collect::<R<Vec<_>>>()?;
 let caches=migration.sources.iter().enumerate().map(|(i,s)|{let p=cache.join(format!("source-{i:04}.sqlite"));verify_existing_hash(&p,&s.sha256,s.bytes)?;Ok(p)}).collect::<R<Vec<_>>>()?;
 drop(offline_guards); // same-process SQLite open; runner dual locks remain held
 let mut store=MemoryStore::open_with_anchor(&data,&anchor,Arc::new(OfflineClock(migration.migration_now_ms)))?;
 if store.is_allocator_blocked()||store.is_content_read_blocked()||store.store_id()!=Some(category.target_store_id.as_str()){return Err(err("allocator or independent target identity invalid"));}
 // Reconcile ALL actual source and batch receipts, workspace, thermal and
 // maintenance proofs under the same lock; never repair or regenerate migration.
 let ids=register_workspaces(&mut store,&migration,false)?;let mut current=verify_all(&store,&migration,&caches,&mig_sha)?;
 (current.thermal_verified_count,current.thermal_unknown_count)=import_thermal(&mut store,&migration,&caches,&ids,false)?;
 register_maintenance(&mut store,&migration,&caches,&ids,false)?;
 if serde_json::to_vec_pretty(&current)?!=mig_receipt{return Err(err("completed migration receipt differs from independently reconciled actual store"));}
 let receipt_path=dst.join(format!("category-projection-{}.json",hash_bytes(category.source_db.as_bytes())));no_reparse(&receipt_path)?;
 if args.mode==CategoryMode::Reconcile&&!crate::recall_service_scope::table(&store,"lane4_category_projection_source")?{return Err(err("reconcile requires previous category apply"));}
 if receipt_path.exists(){let old:serde_json::Value=serde_json::from_slice(&read_receipt_bytes(&receipt_path)?)?;if old.get("category_manifest_sha256").and_then(|x|x.as_str())!=Some(cat_sha.as_str()){return Err(err("existing category receipt binds another exact operator plan"));}}
 let plan=CategoryProjectionPlan{source_db:category.source_db.clone(),source_sha256:category.source_sha256.clone(),projection_ms:category.projection_ms,items};
 let report=project_categories_checked(&mut store,&originals[idx].path,&plan,&cat_sha,&category.approved_gaps,args.mode==CategoryMode::Reconcile)?;
 // Source remains immutable. No copied cache or migration receipt is rewritten.
 for ((s,o),c) in migration.sources.iter().zip(&originals).zip(&caches){verify_existing_hash(&o.path,&s.sha256,s.bytes)?;verify_existing_hash(c,&s.sha256,s.bytes)?;}
 if read_receipt_bytes(&migration_receipt_path)?!=mig_receipt||hash_file(&mig_path)?.0!=mig_sha||hash_file(&cat_path)?.0!=cat_sha{return Err(err("migration receipt or exact input plan changed during category projection"));}
 let gaps={let mut q=store.core().prepare("SELECT old_item_id,state FROM lane4_category_membership WHERE source_db=?1 AND state!='assigned' ORDER BY old_item_id,state")?;let rows=q.query_map([&category.source_db],|r|Ok(CategoryGap{old_item_id:r.get(0)?,state:r.get(1)?}))?.collect::<std::result::Result<Vec<_>,_>>()?;rows};
 let receipt=CategoryReceipt{schema_version:1,plan_id:&category.plan_id,category_manifest_sha256:&cat_sha,migration_manifest_sha256:&mig_sha,migration_receipt_sha256:&category.migration_receipt_sha256,target_store_id:&category.target_store_id,source_db:&category.source_db,source_sha256:&category.source_sha256,source_bytes:category.source_bytes,projection_ms:category.projection_ms,categories:report.categories,topics:report.topics,assigned:report.assigned,gaps,mapping_sha256:digest_mapping(&store,&category.source_db)?,cutover_ready:false};
 let receipt_sha=persist_category_receipt(&receipt_path,&serde_json::to_vec_pretty(&receipt)?)?;
 Ok(serde_json::json!({"status":"consistent","planId":category.plan_id,"categoryManifestSha256":cat_sha,"receiptSha256":receipt_sha,"targetStoreId":category.target_store_id,"sourceDb":category.source_db,"categories":report.categories,"topics":report.topics,"assigned":report.assigned,"gaps":report.gaps,"cutoverReady":false}))
}





