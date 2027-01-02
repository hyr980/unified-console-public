// SPDX-License-Identifier: GPL-3.0-only
//! Independently authenticated local human operator. Never an Agent or a maintenance grant.
use console_memory_v2::{MemoryStore,MemoryError,Prefix};
use console_memory_v2::compat::{HttpRequest,HttpResponse};
use console_memory_v2::lane2_maint as mt;
use serde_json::{json,Value};
use serde::Deserialize;
use rusqlite::{params,OptionalExtension};
use crate::principal_registry::PrincipalRegistry;
type R<T>=Result<T,MemoryError>;
const OWNER:&str="desktop-owner";
const AUDIT_GRANT:&str="desktop-explicit-owner";
fn invalid(v:&str)->MemoryError{MemoryError::InvalidArgument(v.into())}
fn denied(v:&str)->MemoryError{MemoryError::Forbidden(v.into())}
fn conflict(v:&str)->MemoryError{MemoryError::Conflict(v.into())}
fn response(status:u16,v:Value)->HttpResponse{HttpResponse{status,content_type:"application/json; charset=utf-8",body:v.to_string(),allow:None}}
fn failure(e:MemoryError)->HttpResponse{
 let (status,code)=match e{MemoryError::InvalidArgument(_)=>(400,"bad-args"),MemoryError::Forbidden(_)=>(403,"forbidden"),MemoryError::NotFound(_)=>(404,"not-found"),MemoryError::Conflict(_)=>(409,"conflict"),MemoryError::ContentReadBlocked(_)|MemoryError::AllocatorUnsafe(_)=>(503,"store-not-ready"),_=>(500,"internal")};
 // No filesystem paths, credentials or query internals in a returned error.
 response(status,json!({"ok":false,"code":code,"error":match status{400=>"参数不符合桌面接口",403=>"此操作不允许",404=>"对象不存在",409=>"版本、维护状态或任务冲突，请刷新",503=>"记忆库尚未就绪",_=>"记忆库操作失败"}}))
}
#[derive(Default,Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct Filter {#[serde(default)] member:Option<String>,#[serde(default)] workspace:Option<String>,#[serde(default)] workspace_id:Option<String>,#[serde(default)] limit:Option<usize>,#[serde(default)] offset:Option<usize>}
impl Filter {
 fn workspace(&self)->R<Option<&str>>{
   let a=self.workspace.as_deref().filter(|v|!v.is_empty());let b=self.workspace_id.as_deref().filter(|v|!v.is_empty());
   if a.is_some()&&b.is_some()&&a!=b{return Err(invalid("workspace filters conflict"))}Ok(a.or(b))
 }
 fn matches(&self,store:&MemoryStore,member:&str,workspace:&str)->R<bool>{
   if self.member.as_deref().filter(|v|!v.is_empty()).is_some_and(|v|v!=member){return Ok(false)}
   let Some(w)=self.workspace()? else{return Ok(true)};
   if w==workspace{return Ok(true)}
   Ok(workspace_id(store,w).ok().flatten().zip(workspace_id(store,workspace).ok().flatten()).is_some_and(|(a,b)|a==b))
 }
}
fn workspace_id(store:&MemoryStore,raw:&str)->R<Option<i64>>{
 if raw.is_empty(){return Ok(None)}
 if raw.starts_with("WS-"){let Some(id)=store.resolve_display_id(raw)? else{return Ok(None)};let w=store.get_workspace(id)?;return Ok((w.display_id==raw).then_some(id))}
 Ok(store.resolve_workspace_by_path(raw)?.map(|w|w.internal_id))
}
fn parse<T:for<'a>Deserialize<'a>>(body:&str)->R<T>{
 serde_json::from_str(if body.trim().is_empty(){"{}"}else{body}).map_err(|_|invalid("invalid desktop input"))
}
fn all_spaces(store:&MemoryStore)->R<Value>{
 let mut q=store.core().prepare("SELECT workspace_id FROM phase4_workspaces ORDER BY workspace_id")?;
 let ids=q.query_map([],|r|r.get::<_,i64>(0))?.collect::<std::result::Result<Vec<_>,_>>()?;
 let mut spaces=vec![];
 for id in ids{if store.is_forgotten(id)?{continue}
   let Some(o)=store.get_object(id)? else{continue};if o.deleted||o.forgotten{continue}
   let w=store.get_workspace(id)?;
   spaces.push(json!({"id":w.display_id,"name":w.display_name,"absPath":w.abs_path,"owner":w.owner,"members":w.members,"archived":w.archived,"revision":w.content_revision,"canInspect":true,"canWrite":true,"canPermanent":true}))
 }
 Ok(json!({"ok":true,"workspaces":spaces,"canInspect":true,"canWrite":true,"canPermanent":true}))
}
fn handovers(store:&MemoryStore,f:Filter)->R<Value>{
 let m_filter=f.member.as_deref().filter(|v|!v.is_empty());
 let ws_filter_id=match f.workspace()?{
   Some(raw)=>match workspace_id(store,raw)?{Some(id)=>Some(id),None=>return Ok(json!({"ok":true,"handovers":[],"total":0}))},
   None=>None,
 };
 let mut q=store.core().prepare("SELECT h.handover_id,h.member,h.workspace_id,h.created_at_ms FROM phase4_work_handovers h WHERE (?1 IS NULL OR h.member=?1) AND (?2 IS NULL OR h.workspace_id=?2) ORDER BY h.created_at_ms DESC,h.handover_id DESC")?;
 let rows=q.query_map(params![m_filter,ws_filter_id],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?)))?.collect::<std::result::Result<Vec<_>,_>>()?;
 let mut ws_cache:std::collections::HashMap<i64,(String,bool)>=std::collections::HashMap::new();
 let mut out=vec![];
 for (id,m,w,created) in rows{
   let (ws_display,ws_archived)=if let Some(hit)=ws_cache.get(&w){hit.clone()}else{
     let ws=store.get_workspace(w)?;
     let pair=(ws.display_id,ws.archived);
     ws_cache.insert(w,pair.clone());
     pair
   };
   let Some(o)=store.get_object(id)?else{continue};if o.deleted||o.forgotten||o.body.is_none()||store.is_forgotten(id)?{continue}
   out.push(json!({"id":o.display_id,"member":m,"workspace":ws_display,"workspaceId":ws_display,"body":o.body,"revision":o.content_revision,"createdAtMs":created,"archived":ws_archived,"writable":false}))
 }
 let total=out.len();
 let start=f.offset.unwrap_or(0).min(total);
 let sliced=if let Some(limit)=f.limit{out.into_iter().skip(start).take(limit).collect::<Vec<_>>()}else if start>0{out.into_iter().skip(start).collect::<Vec<_>>()}else{out};
 Ok(json!({"ok":true,"handovers":sliced,"total":total}))
}
#[derive(Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct Inspect {#[serde(default)] task_kind:Option<String>,#[serde(default)] member:Option<String>,#[serde(default)] workspace:Option<String>}
fn inspect(store:&MemoryStore,a:Inspect)->R<Value>{
 if let Some(k)=a.task_kind.as_deref(){mt::MaintenanceTaskKind::from_str(k)?;}
 let f=Filter{member:a.member,workspace:a.workspace,workspace_id:None,limit:None,offset:None};
 let now=console_memory_v2::lane2_service_support::now_ms(store);
 let policy=mt::MaintenancePolicy::default();let summary=mt::inspect_maintenance_work(store,&policy,now)?;
 let mut buckets=vec![];
 for b in &summary.buckets{if !f.matches(store,&b.member,&b.workspace)?{continue}
 buckets.push(json!({"member":b.member,"workspace":b.workspace,"readyTasks":b.ready_tasks().iter().map(|t|t.as_str()).collect::<Vec<_>>(),"pendingExtractEntries":b.pending_extract_entries,"pendingExtractSessions":b.pending_extract_sessions,"pendingFallbackDrafts":b.pending_fallback_drafts,"pendingConsolidateCandidates":b.pending_consolidate_candidates,"pendingReviewNewItems":b.pending_review_new_items,"pendingReviewStaleItems":b.pending_review_stale_items}))}
 let mut holds=vec![];
 let mut q=store.core().prepare("SELECT b.batch_id,b.bucket_member,b.bucket_workspace,b.task_kind,b.reason,b.evidence_refs,COUNT(*),MIN(h.held_at_ms) FROM lane2_maint_batches b JOIN lane2_maint_conflict_holds h ON h.batch_id=b.batch_id WHERE b.decision_kind='conflict_hold' AND h.resumed_at_ms IS NULL GROUP BY b.batch_id ORDER BY MIN(h.held_at_ms),b.batch_id")?;
 let rows=q.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,String>(5)?,r.get::<_,i64>(6)?,r.get::<_,i64>(7)?)))?;
 for row in rows{let (id,m,w,k,reason,evidence,n,at)=row?;if f.matches(store,&m,&w)?&&a.task_kind.as_ref().map_or(true,|v|v==&k){holds.push(json!({"batchId":id,"member":m,"workspace":w,"taskKind":k,"reason":reason,"evidenceRefs":evidence,"pendingItems":n,"heldAtMs":at}))}}
 let ws_filter=if let Some(w)=f.workspace()?{Some(workspace_id(store,w)?.map(|id|store.get_workspace(id).map(|v|v.display_id)).transpose()?.unwrap_or_else(||w.to_owned()))}else{None};
 let m_filter=f.member.as_deref().filter(|v|!v.is_empty());
 let k_filter=a.task_kind.as_deref();
 let mut receipts=vec![];
 let req_rows:Vec<(String,String,String,String,String,i64)>={
   let mut q=store.core().prepare("SELECT request_id,actor_member,member,workspace,task_kind,created_at_ms FROM lane2_maint_manual_requests WHERE (?1 IS NULL OR member=?1) AND (?2 IS NULL OR workspace=?2) AND (?3 IS NULL OR task_kind=?3) ORDER BY created_at_ms DESC,request_id DESC LIMIT 30")?;
   let collected=q.query_map(params![m_filter,ws_filter,k_filter],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,i64>(5)?)))?.collect::<std::result::Result<Vec<_>,_>>()?;
   collected
 };
 let mut pins_by_req:std::collections::HashMap<String,Vec<(i64,String,String,Option<String>)>>=std::collections::HashMap::new();
 if !req_rows.is_empty(){
   let placeholders=(1..=req_rows.len()).map(|i|format!("?{i}")).collect::<Vec<_>>().join(",");
   let sql=format!("SELECT request_id,item_id,display_id,item_version,consumed_batch_id FROM lane2_maint_manual_items WHERE request_id IN ({placeholders}) ORDER BY request_id,ordinal");
   let mut p=store.core().prepare(&sql)?;
   let req_ids:Vec<&str>=req_rows.iter().map(|r|r.0.as_str()).collect();
   let pin_rows=p.query_map(rusqlite::params_from_iter(req_ids),|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,Option<String>>(4)?)))?;
   for pin in pin_rows{let(rid,i,d,v,consumed)=pin?;pins_by_req.entry(rid).or_default().push((i,d,v,consumed));}
 }
 for (id,actor,m,w,k,created) in req_rows{
   let kind=mt::MaintenanceTaskKind::from_str(&k)?;
   let(mut pending,mut completed,mut stale)=(0usize,0usize,0usize);
   if let Some(pins)=pins_by_req.get(&id){
     for (i,d,v,consumed) in pins{if consumed.is_some(){completed+=1}else if mt::manual_candidate(store,kind,&m,&w,*i)?.is_some_and(|c|c.display_id==*d&&c.item.item_version==*v){pending+=1}else{stale+=1}}
   }
   receipts.push(json!({"requestId":id,"actor":actor,"member":m,"workspace":w,"kind":k,"createdAtMs":created,"itemCount":pending+completed+stale,"pendingCount":pending,"completedCount":completed,"staleCount":stale}));
 }
 let mut batches=vec![];
 let mut q=store.core().prepare("SELECT batch_id,actor_member,bucket_member,bucket_workspace,task_kind,status,decision_kind,reason,item_count,started_at_ms,finished_at_ms FROM lane2_maint_batches WHERE (?1 IS NULL OR bucket_member=?1) AND (?2 IS NULL OR bucket_workspace=?2) AND (?3 IS NULL OR task_kind=?3) ORDER BY started_at_ms DESC,batch_id DESC LIMIT 30")?;
 let rows=q.query_map(params![m_filter,ws_filter,k_filter],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,String>(5)?,r.get::<_,String>(6)?,r.get::<_,String>(7)?,r.get::<_,i64>(8)?,r.get::<_,i64>(9)?,r.get::<_,Option<i64>>(10)?)))?;
 for row in rows{let(id,actor,m,w,k,status,decision,reason,n,start,finish)=row?;
 batches.push(json!({"batchId":id,"actor":actor,"member":m,"workspace":w,"kind":k,"status":status,"decision":decision,"reason":reason,"itemCount":n,"startedAtMs":start,"finishedAtMs":finish}));}
 let active:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane2_maint_leases WHERE released_at_ms IS NULL AND expires_at_ms>?1)",[now],|r|r.get(0))?;
 Ok(json!({"ok":true,"checkedAtMs":now,"buckets":buckets,"holds":holds,"totalReadyBuckets":buckets.iter().filter(|b|b["readyTasks"].as_array().is_some_and(|v|!v.is_empty())).count(),"canInspect":true,"canManage":true,
 "activeLease":active,"receipts":receipts,"batches":batches,"historyLimit":30,
 "policy":{"editable":false,"pollIntervalMs":policy.poll_interval_ms,"leaseTtlMs":policy.lease_ttl_ms,"extractMinEntries":policy.extract_min_entries,"extractMinSessions":policy.extract_min_sessions,"extractMaxAgeMs":policy.extract_max_age_ms,"extractBatchMaxEntries":policy.extract_batch_max_entries,"consolidateMinCandidates":policy.consolidate_min_candidates,"consolidateMaxAgeMs":policy.consolidate_max_age_ms,"consolidateBatchMaxEntries":policy.consolidate_batch_max_entries,"reviewMinNewItems":policy.review_min_new_items,"reviewMaxAgeMs":policy.review_max_age_ms,"reviewBatchMaxEntries":policy.review_batch_max_entries}}))
}
#[derive(Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct CandidateQuery{kind:String,member:String,workspace:String}
fn valid_bucket(a:&CandidateQuery)->R<mt::MaintenanceTaskKind>{
 if a.member.trim().is_empty()||a.workspace.trim().is_empty(){return Err(invalid("exact bucket required"))}
 match a.kind.as_str(){"consolidate"|"digest"=>Ok(mt::MaintenanceTaskKind::Consolidate),"review"|"dream"=>Ok(mt::MaintenanceTaskKind::Review),_=>Err(invalid("unsupported explicit task"))}
}
fn candidates(store:&MemoryStore,a:CandidateQuery)->R<Value>{
 let kind=valid_bucket(&a)?;
 let (items,more)=mt::manual_candidates(store,kind,&a.member,&a.workspace,&mt::MaintenancePolicy::default())?;
 Ok(json!({"ok":true,"kind":kind.as_str(),"member":a.member,"workspace":a.workspace,"hasMore":more,"items":items.into_iter().map(|v|json!({"id":v.display_id,"version":v.version_no,"versionId":v.version_id,"itemVersion":v.item.item_version})).collect::<Vec<_>>()}))
}
#[derive(Deserialize,serde::Serialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct Pin{id:String,version:i64,version_id:String,item_version:String}
#[derive(Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct Enqueue{kind:String,member:String,workspace:String,candidates:Vec<Pin>,request_id:String}
fn enqueue(store:&mut MemoryStore,a:Enqueue)->R<Value>{
 let kind=valid_bucket(&CandidateQuery{kind:a.kind.clone(),member:a.member.clone(),workspace:a.workspace.clone()})?;
 if a.request_id.trim().is_empty()||a.request_id.len()>128||a.request_id.chars().any(|c|c.is_control()||c.is_whitespace())||a.candidates.is_empty(){return Err(invalid("request ID and exact candidates required"))}
 let payload=json!({"actor":"desktop-owner","member":a.member,"workspace":a.workspace,"kind":kind.as_str(),"candidates":a.candidates}).to_string();
 // These are reserved audit labels, NOT a native maintainer grant or lease.
 let mut req=mt::ManualTaskRequest{request_id:format!("desktop:{}",a.request_id),credentials:mt::MaintainerCredentials{grant_id:AUDIT_GRANT.into(),member:OWNER.into(),session_id:"local-desktop".into()},member:a.member,workspace:a.workspace,kind,payload,items:vec![],now_ms:console_memory_v2::lane2_service_support::now_ms(store)};
 let receipt=if let Some(x)=mt::desktop_owner_manual_replay(store,&req)?{x}else{
 for p in a.candidates{let id=store.resolve_display_id(&p.id)?.ok_or_else(||conflict("candidate no longer exists"))?;
 let v=mt::manual_candidate(store,kind,&req.member,&req.workspace,id)?.ok_or_else(||conflict("candidate no longer eligible"))?;
 if v.display_id!=p.id||v.version_no!=p.version||v.version_id!=p.version_id||v.item.item_version!=p.item_version{return Err(conflict("candidate version changed"))}
 req.items.push(v);}
 mt::desktop_owner_enqueue_manual(store,&req,&mt::MaintenancePolicy::default())?};
 Ok(json!({"ok":true,"requestId":receipt.request_id,"member":receipt.member,"workspace":receipt.workspace,"kind":receipt.kind.as_str(),"itemCount":receipt.item_count,"pendingCount":receipt.pending_count,"completedCount":receipt.completed_count,"staleCount":receipt.stale_count,"createdAtMs":receipt.created_at_ms,"automaticStarted":false}))
}
#[derive(Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct Resume{batch_id:String,member:String,workspace:String,task_kind:String,reason:String,evidence_refs:Vec<String>}
fn resume_hold(store:&mut MemoryStore,a:Resume)->R<Value>{
 let kind=mt::MaintenanceTaskKind::from_str(&a.task_kind)?;
 if [&a.batch_id,&a.member,&a.workspace,&a.reason].iter().any(|v|v.trim().is_empty()||v.len()>4096)||a.evidence_refs.is_empty()||a.evidence_refs.len()>32||a.evidence_refs.iter().any(|v|v.trim().is_empty()||v.len()>2048){return Err(invalid("exact hold/decision/evidence required"))}
 let evidence=serde_json::to_string(&a.evidence_refs).map_err(|_|invalid("evidence"))?;
 let now=console_memory_v2::lane2_service_support::now_ms(store);
 store.core().execute_batch("BEGIN IMMEDIATE")?;
 let result=(||->R<usize>{
 // Owner decision is never concurrent with an active dedicated execution lease.
 let active:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane2_maint_leases WHERE released_at_ms IS NULL AND expires_at_ms>?1)",[now],|r|r.get(0))?;
 if active{return Err(conflict("maintenance currently leased"))}
 let n=store.core().execute("UPDATE lane2_maint_conflict_holds SET resumed_at_ms=?1,resumed_by=?2,resume_reason=?3,resume_evidence=?4 WHERE batch_id=?5 AND resumed_at_ms IS NULL AND EXISTS(SELECT 1 FROM lane2_maint_batches b WHERE b.batch_id=?5 AND b.bucket_member=?6 AND b.bucket_workspace=?7 AND b.task_kind=?8 AND b.decision_kind='conflict_hold')",params![now,OWNER,a.reason,evidence,a.batch_id,a.member,a.workspace,kind.as_str()])?;
 if n==0{return Err(MemoryError::NotFound("exact unresolved hold not found".into()))}Ok(n)
 })();
 match result{Ok(n)=>{if let Err(e)=store.core().execute_batch("COMMIT"){let _=store.core().execute_batch("ROLLBACK");return Err(e.into())}Ok(json!({"ok":true,"resumedItems":n,"automaticStarted":false}))},Err(e)=>{let _=store.core().execute_batch("ROLLBACK");Err(e)}}
}
pub(crate) fn handle(store:&mut MemoryStore,reg:&PrincipalRegistry,method:&str,target:&str,body:&str)->HttpResponse{
 if store.is_content_read_blocked(){return failure(MemoryError::ContentReadBlocked("blocked".into()))}
 let result=match (method,target){
  ("GET","/runtime")=>return crate::mileage::runtime_response(store,reg),
  ("GET","/profile")=>Ok(json!({"ok":true,"profiles":[{"key":"desktop","member":"本机用户","initial":"","canInspect":true,"canWrite":true,"canPermanent":true}]})),
  ("POST","/maintenance/workspace_list")=>parse::<Filter>(body).and_then(|_|all_spaces(store)),
  ("POST","/maintenance/handover_list")=>parse(body).and_then(|a|handovers(store,a)),
  ("POST","/maintenance/maintenance_inspect")=>parse(body).and_then(|a|inspect(store,a)),
  ("POST","/maintenance/maintenance_task_candidates")=>parse(body).and_then(|a|candidates(store,a)),
  ("POST","/maintenance/maintenance_task_create")=>parse(body).and_then(|a|enqueue(store,a)),
  ("POST","/maintenance/maintenance_conflict_resume")=>parse(body).and_then(|a|resume_hold(store,a)),
  _=>return console_memory_v2::compat::desktop_request(store,HttpRequest{method,target,body}),
 };
 match result{Ok(v)=>response(200,v),Err(e)=>failure(e)}
}


