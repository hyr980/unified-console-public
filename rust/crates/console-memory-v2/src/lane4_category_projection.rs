//! Offline projection of legacy flat categories. Only an explicit sealed source and
//! item-level scope witness may create real topic membership. No online legacy API.
use crate::{MemoryError, MemoryStore, Prefix, Result};
use crate::lane1_topic_event::init_topic_event_tables;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::{BTreeMap, BTreeSet}, fs, io::Read, path::Path};

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS lane4_category_projection_source(source_db TEXT PRIMARY KEY, source_sha256 TEXT NOT NULL, manifest_sha256 TEXT NOT NULL, projection_ms INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS lane4_category_cli_contract(source_db TEXT PRIMARY KEY, operator_plan_sha256 TEXT NOT NULL, approved_gaps_sha256 TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS lane4_category_evidence(source_db TEXT NOT NULL, old_seq INTEGER NOT NULL, name TEXT NOT NULL, description TEXT, created_at_ms INTEGER, PRIMARY KEY(source_db,old_seq));
CREATE TABLE IF NOT EXISTS lane4_category_topics(source_db TEXT NOT NULL, old_seq INTEGER NOT NULL, member TEXT NOT NULL, workspace TEXT NOT NULL, topic_id INTEGER NOT NULL UNIQUE, display_id TEXT NOT NULL UNIQUE, canonical_key TEXT NOT NULL UNIQUE, alias_key TEXT NOT NULL UNIQUE, PRIMARY KEY(source_db,old_seq,member,workspace));
CREATE TABLE IF NOT EXISTS lane4_category_membership(source_db TEXT NOT NULL, old_item_id TEXT NOT NULL, raw_category TEXT NOT NULL, old_seq INTEGER, member TEXT, workspace TEXT, target_internal_id INTEGER, topic_id INTEGER, evidence_ref TEXT, state TEXT NOT NULL, PRIMARY KEY(source_db,old_item_id));
"#;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemScopeEvidence { pub old_item_id:String, pub member:String, pub workspace:String, pub evidence_ref:String }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryProjectionPlan { pub source_db:String, pub source_sha256:String, pub projection_ms:i64, pub items:Vec<ItemScopeEvidence> }
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryProjectionReport { pub categories:usize, pub topics:usize, pub assigned:usize, pub gaps:usize }
#[derive(Debug,Clone,PartialEq,Eq,PartialOrd,Ord,Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CategoryGap {pub old_item_id:String,pub state:String}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedCategory { pub topic_id:i64, pub display_id:String, pub name:String, pub description:Option<String>, pub original_created_at_ms:Option<i64> }
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnprojectedRelation { pub link_id:i64, pub source_db:String, pub source_table:String, pub src_kind:String, pub src_old_id:String, pub dst_kind:String, pub dst_old_id:String, pub relation_kind:String, pub created_at_ms:Option<i64>, pub detail:String, pub src_source_db:String, pub dst_source_db:String, pub src_display_id:Option<String>, pub dst_display_id:Option<String>, pub mapping_status:String }
fn bad(s:impl Into<String>)->MemoryError { MemoryError::Conflict(s.into()) }
fn hash(bytes:&[u8])->String { Sha256::digest(bytes).iter().map(|b|format!("{b:02x}")).collect() }
fn file_hash(path:&Path)->Result<String>{ let mut file=fs::File::open(path).map_err(|e|bad(format!("sealed category source: {e}")))?;let mut h=Sha256::new();let mut buf=[0u8;65536];loop{let n=file.read(&mut buf).map_err(|e|bad(e.to_string()))?;if n==0{break;}h.update(&buf[..n]);}Ok(h.finalize().iter().map(|b|format!("{b:02x}")).collect()) }
fn sidecar(path:&Path,suffix:&str)->bool { let mut p=path.as_os_str().to_os_string();p.push(suffix);fs::symlink_metadata(Path::new(&p)).is_ok() }
fn key(db:&str,seq:i64,member:&str,workspace:&str)->String { hash(&serde_json::to_vec(&(db,seq,member,workspace)).expect("serializable tuple")) }
type Group=(i64,String,String);
#[derive(Debug,Clone)]
struct Cat {seq:i64,name:String,desc:Option<String>,created:Option<i64>}
#[derive(Debug,Clone)]
struct Membership {old:String,raw:String,seq:Option<i64>,owner:Option<String>,ws:Option<String>,target:Option<i64>,proof:Option<String>,state:String}

/// Reconcile a complete source-category snapshot in the isolated, offline target.
/// `plan.items` is a per-item evidence manifest, never a default scope. An empty
/// workspace is admitted only with an authoritative shared or member-global marker. `shared` is admitted
/// only if explicitly witnessed and the actual mapped target is also shared.
/// All business tables are one transaction; IDs reserved before it are never reused.
pub fn project_categories(store:&mut MemoryStore, path:&Path, plan:&CategoryProjectionPlan)->Result<CategoryProjectionReport>{project_impl(store,path,plan,None)}
/// CLI contract binds exact operator plan and approved gaps atomically with the projection.
pub(crate) fn project_categories_checked(store:&mut MemoryStore,path:&Path,plan:&CategoryProjectionPlan,operator_sha:&str,approved_gaps:&[CategoryGap],reconcile:bool)->Result<CategoryProjectionReport>{project_impl(store,path,plan,Some((operator_sha,approved_gaps,reconcile)))}
fn project_impl(store:&mut MemoryStore,path:&Path,plan:&CategoryProjectionPlan,contract:Option<(&str,&[CategoryGap],bool)>)->Result<CategoryProjectionReport>{
    if plan.source_db.trim().is_empty() || plan.projection_ms<=0 || plan.source_sha256.len()!=64 || sidecar(path,"-wal") || sidecar(path,"-shm") || sidecar(path,"-journal") {return Err(bad("source identity/time/hash or standalone source invalid"));}
    let sha=plan.source_sha256.to_ascii_lowercase();
    if file_hash(path)?!=sha{return Err(bad("sealed source hash mismatch"));}
    let mut proofs=BTreeMap::new();
    for p in &plan.items { if p.old_item_id.trim().is_empty()||p.member.trim().is_empty()||p.member.trim()!=p.member||p.workspace.trim()!=p.workspace||p.evidence_ref.trim().is_empty()||proofs.insert(p.old_item_id.clone(),p.clone()).is_some(){return Err(bad("invalid or duplicate item scope witness"));} }
    let manifest=hash(&serde_json::to_vec(&proofs).map_err(|e|bad(e.to_string()))?);
    let uri=crate::offline_migrate::immutable_uri(path).map_err(|e|bad(e.to_string()))?;let legacy=Connection::open_with_flags(uri,OpenFlags::SQLITE_OPEN_READ_ONLY|OpenFlags::SQLITE_OPEN_URI|OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    legacy.execute_batch("BEGIN")?;
    let cats={let mut q=legacy.prepare("SELECT seq,name,description,created_at FROM categories ORDER BY seq")?;let rows=q.query_map([],|r|Ok(Cat{seq:r.get(0)?,name:r.get(1)?,desc:r.get(2)?,created:r.get(3)?}))?.collect::<std::result::Result<Vec<_>,_>>()?;rows};
    let names:BTreeMap<_,_>=cats.iter().map(|c|(c.name.clone(),c.seq)).collect();
    if names.len()!=cats.len(){return Err(bad("duplicate source category"));}
    let items={let mut q=legacy.prepare("SELECT CAST(id AS TEXT),category FROM items ORDER BY id")?;let rows=q.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?.collect::<std::result::Result<Vec<_>,_>>()?;rows};
    if proofs.keys().any(|k|!items.iter().any(|(id,_)|id==k)){return Err(bad("scope witness references absent source item"));}
    let completed:Option<String>=store.core().query_row("SELECT source_sha1 FROM lane4_source_state WHERE source_db=?1 AND status='completed'",[&plan.source_db],|r|r.get(0)).optional()?;
    if completed.as_deref()!=Some(crate::lane4_legacy_migration::source_digest(&legacy)?.as_str()){return Err(bad("source migration receipt digest mismatch or not completed"));}
    init_topic_event_tables(store)?;store.core().execute_batch(SCHEMA)?;
    let receipt:Option<(String,String,i64)>=store.core().query_row("SELECT source_sha256,manifest_sha256,projection_ms FROM lane4_category_projection_source WHERE source_db=?1",[&plan.source_db],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    if let Some(r)=&receipt {if r!=&(sha.clone(),manifest.clone(),plan.projection_ms){return Err(bad("projection receipt changed"));}}
    let contract_digest=if let Some((operator_sha,approved,reconcile))=contract{
        let expected:BTreeSet<_>=approved.iter().cloned().collect();if expected.len()!=approved.len(){return Err(bad("duplicate approved category gap"));}
        let digest=hash(&serde_json::to_vec(&expected).map_err(|e|bad(e.to_string()))?);
        let prior:Option<(String,String)>=store.core().query_row("SELECT operator_plan_sha256,approved_gaps_sha256 FROM lane4_category_cli_contract WHERE source_db=?1",[&plan.source_db],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        if receipt.is_some()&&prior.as_ref()!=Some(&(operator_sha.to_string(),digest.clone())) || receipt.is_none()&&prior.is_some() || reconcile&&receipt.is_none(){return Err(bad("missing or changed exact category CLI contract"));}
        Some((operator_sha,digest))
    }else{None};
    let mut memberships=Vec::new();let mut groups=BTreeSet::<Group>::new();
    for (old,raw) in items {
        let seq=names.get(&raw).copied();let mut m=Membership{old:old.clone(),raw,seq,owner:None,ws:None,target:None,proof:None,state:"missing_category".into()};
        if let Some(seq)=seq {
            m.state="missing_scope_evidence".into();
            if let Some(p)=proofs.get(&old){
                m.owner=Some(p.member.clone());m.ws=Some(p.workspace.clone());m.proof=Some(p.evidence_ref.clone());
                let mapped:Vec<(String,String,Option<i64>,Option<String>)>={let mut q=store.core().prepare("SELECT member,workspace,new_internal_id,new_display_id FROM lane4_migration_dispositions WHERE source_db=?1 AND source_table='items' AND old_id=?2 AND active=1")?;let rows=q.query_map(params![plan.source_db,old],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?.collect::<std::result::Result<Vec<_>,_>>()?;rows};
                m.state="unmapped_or_inactive_item".into();
                if let [(member,ws,Some(iid),Some(display))]=mapped.as_slice(){
                    // The lane4 identity ledger stores the legacy naming scope, not the
                    // materialized visibility. Verify source identity in its original
                    // namespace, then separately verify the actual scoped projection.
                    let mapped_id:bool=store.core().query_row("SELECT COUNT(*)=1 FROM offline_id_map WHERE source_db=?1 AND item_type LIKE 'items:%' AND old_id=?2 AND member=?3 AND workspace=?4 AND new_internal_id=?5 AND new_display_id=?6",params![plan.source_db,old,member,ws,iid,display],|r|r.get(0))?;
                    let projected:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_read_projection WHERE source_db=?1 AND source_table='items' AND old_id=?2 AND projection_kind='scope' AND target_internal_id=?3 AND state='materialized')",params![plan.source_db,old,iid],|r|r.get(0))?;
                    let actual:Option<(String,String)>=store.core().query_row("SELECT s.member,s.workspace FROM content_objects c JOIN memory_layer_scope s ON s.object_internal_id=c.internal_id WHERE c.internal_id=?1 AND c.display_id=?2 AND c.deleted=0 AND c.forgotten=0",params![iid,display],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
                    if mapped_id&&projected {if let Some((target_member,target_ws))=&actual{if target_member!=&p.member||target_ws!=&p.workspace{return Err(bad(format!("scope evidence contradicts materialized target for item {old}")));}}}
                    let shared_proof=if p.member=="shared" { if crate::recall_service_scope::table(store,"memory_shared_scope")? { let visibility=if p.workspace.is_empty(){"user-global"}else{"workspace"};store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_shared_scope e JOIN content_objects o ON o.internal_id=e.object_internal_id WHERE e.object_internal_id=?1 AND e.visibility=?2 AND TRIM(e.evidence_ref)!='' AND o.prefix IN ('ST','LT','PM'))",params![iid,visibility],|r|r.get::<_,bool>(0))? } else{false} }else{true};
                    let member_global_proof=if p.member!="shared"&&p.workspace.is_empty(){if crate::recall_service_scope::table(store,"memory_member_global_scope")?{store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_member_global_scope e JOIN memory_layer_scope s ON s.object_internal_id=e.object_internal_id JOIN content_objects o ON o.internal_id=e.object_internal_id WHERE e.object_internal_id=?1 AND s.member=?2 AND s.workspace='' AND s.layer='permanent' AND o.prefix='PM' AND TRIM(e.evidence_ref)<>'')",params![iid,p.member],|r|r.get::<_,bool>(0))?}else{false}}else{true};
                    if mapped_id&&projected&&actual.as_ref()==Some(&(p.member.clone(),p.workspace.clone()))&&shared_proof&&member_global_proof {m.target=Some(*iid);m.state="assigned".into();groups.insert((seq,p.member.clone(),p.workspace.clone()));}
                    else {m.state=if !shared_proof{"missing_shared_visibility_evidence"}else if !member_global_proof{"missing_member_global_visibility_evidence"}else{"missing_exact_live_target"}.into();}
                } else if mapped.len()>1{return Err(bad("ambiguous active migration disposition"));}
            }
        }
        memberships.push(m);
    }
    if let Some((_,approved,_))=contract{let actual:BTreeSet<_>=memberships.iter().filter(|m|m.state!="assigned").map(|m|CategoryGap{old_item_id:m.old.clone(),state:m.state.clone()}).collect();let expected:BTreeSet<_>=approved.iter().cloned().collect();if actual!=expected{return Err(bad(format!("category approved gaps mismatch: actual={}, approved={}",actual.len(),expected.len())));}}
    // Existing projections are read-verified instead of repairing drift silently.
    let mut issued=BTreeMap::new();
    if receipt.is_none(){for group in &groups{let cat=cats.iter().find(|c|c.seq==group.0).unwrap();let id=match cat.created.filter(|t|*t>0&&*t<=plan.projection_ms){Some(t)=>store.allocate_historical_display(Prefix::Tp,t)?,None=>store.allocate_historical_display(Prefix::Tp,plan.projection_ms)?};issued.insert(group.clone(),id.display_id);}}
    if file_hash(path)?!=sha||sidecar(path,"-wal")||sidecar(path,"-shm")||sidecar(path,"-journal"){return Err(bad("source changed during projection"));}
    let tx=store.core().unchecked_transaction()?;
    if receipt.is_none(){tx.execute("INSERT INTO lane4_category_projection_source VALUES(?1,?2,?3,?4)",params![plan.source_db,sha,manifest,plan.projection_ms])?;if let Some((operator_sha,digest))=&contract_digest{tx.execute("INSERT INTO lane4_category_cli_contract VALUES(?1,?2,?3)",params![plan.source_db,operator_sha,digest])?;}}
    for c in &cats{if receipt.is_none(){tx.execute("INSERT INTO lane4_category_evidence VALUES(?1,?2,?3,?4,?5)",params![plan.source_db,c.seq,c.name,c.desc,c.created])?;}let ok:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM lane4_category_evidence WHERE source_db=?1 AND old_seq=?2 AND name=?3 AND description IS ?4 AND created_at_ms IS ?5)",params![plan.source_db,c.seq,c.name,c.desc,c.created],|r|r.get(0))?;if !ok{return Err(bad("category evidence drift"));}}
    let mut topics=BTreeMap::new();
    for g in &groups{
        let (seq,member,ws)=g;let opaque=key(&plan.source_db,*seq,member,ws);let canonical=format!("migrated-topic-{opaque}");let alias=format!("legacy-category-{opaque}");
        if receipt.is_none(){let collision:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM lane1_topics WHERE LOWER(TRIM(name))=?1 OR LOWER(TRIM(name))=?2)",params![canonical,alias],|r|r.get(0))?;if collision{return Err(bad("reserved opaque topic name collision"));}let display=&issued[g];let cat=cats.iter().find(|c|c.seq==*seq).unwrap();let created=cat.created.filter(|t|*t>0&&*t<=plan.projection_ms).unwrap_or(plan.projection_ms);
            // No source member/name is exposed through global topic metadata.
            tx.execute("INSERT INTO lane1_topics(display_id,name,parent_topic_id,created_by,created_at_ms) VALUES(?1,?2,NULL,'offline-projection',?3)",params![display,canonical,created])?;let tid=tx.last_insert_rowid();
            tx.execute("INSERT INTO lane1_topic_aliases VALUES(?1,?1,?2,?3)",params![alias,tid,plan.projection_ms])?;
            tx.execute("INSERT INTO lane4_category_topics VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",params![plan.source_db,seq,member,ws,tid,display,canonical,alias])?;
        }
        let tid:Option<i64>=tx.query_row("SELECT m.topic_id FROM lane4_category_topics m JOIN lane1_topics t ON t.topic_id=m.topic_id JOIN lane1_topic_aliases a ON a.topic_id=t.topic_id WHERE m.source_db=?1 AND m.old_seq=?2 AND m.member=?3 AND m.workspace=?4 AND m.canonical_key=?5 AND m.alias_key=?6 AND t.name=?5 AND a.alias_norm=?6 AND t.display_id=m.display_id AND t.parent_topic_id IS NULL AND t.merged_into_topic_id IS NULL",params![plan.source_db,seq,member,ws,canonical,alias],|r|r.get(0)).optional()?;
        topics.insert(g.clone(),tid.ok_or_else(||bad("actual topic projection drift"))?);
    }
    for m in &memberships {let topic=if m.state=="assigned"{Some(topics[&(m.seq.unwrap(),m.owner.clone().unwrap(),m.ws.clone().unwrap())])}else{None};
        if receipt.is_none(){if let (Some(oid),Some(tid))=(m.target,topic){tx.execute("INSERT OR IGNORE INTO lane1_object_topics VALUES(?1,?2,?3)",params![oid,tid,plan.projection_ms])?;}tx.execute("INSERT INTO lane4_category_membership VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",params![plan.source_db,m.old,m.raw,m.seq,m.owner,m.ws,m.target,topic,m.proof,m.state])?;}
        let ok:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM lane4_category_membership WHERE source_db=?1 AND old_item_id=?2 AND raw_category=?3 AND old_seq IS ?4 AND member IS ?5 AND workspace IS ?6 AND target_internal_id IS ?7 AND topic_id IS ?8 AND evidence_ref IS ?9 AND state=?10)",params![plan.source_db,m.old,m.raw,m.seq,m.owner,m.ws,m.target,topic,m.proof,m.state],|r|r.get(0))?;if !ok{return Err(bad("membership evidence drift"));}
        if let (Some(oid),Some(tid))=(m.target,topic){let ok:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM lane1_object_topics WHERE object_internal_id=?1 AND topic_id=?2)",params![oid,tid],|r|r.get(0))?;if !ok{return Err(bad("actual topic membership drift"));}}
    }
    let extra:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM lane4_category_topics t JOIN lane1_object_topics o ON o.topic_id=t.topic_id WHERE t.source_db=?1 AND NOT EXISTS(SELECT 1 FROM lane4_category_membership m WHERE m.source_db=t.source_db AND m.topic_id=t.topic_id AND m.target_internal_id=o.object_internal_id AND m.state='assigned')) OR EXISTS(SELECT 1 FROM lane4_category_topics t WHERE t.source_db=?1 AND (SELECT COUNT(*) FROM lane1_topic_aliases a WHERE a.topic_id=t.topic_id)<>1)",[&plan.source_db],|r|r.get(0))?;if extra{return Err(bad("unexpected actual topic association or alias"));}
    let counts:(usize,usize,usize)=tx.query_row("SELECT (SELECT COUNT(*) FROM lane4_category_evidence WHERE source_db=?1),(SELECT COUNT(*) FROM lane4_category_topics WHERE source_db=?1),(SELECT COUNT(*) FROM lane4_category_membership WHERE source_db=?1)",[&plan.source_db],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    if counts!=(cats.len(),groups.len(),memberships.len()){return Err(bad("projection count drift"));}
    tx.commit()?;let assigned=memberships.iter().filter(|m|m.state=="assigned").count();Ok(CategoryProjectionReport{categories:cats.len(),topics:groups.len(),assigned,gaps:memberships.len()-assigned})
}

/// Backend helper only: callers supply authenticated actor and an authorized
/// workspace, not arbitrary user-facing parameters. Label lookup never hits
/// global topic names/aliases. No workspace wildcard or member fallback.
pub fn list_scoped_categories(store:&MemoryStore,actor:&str,workspace:&str)->Result<Vec<ScopedCategory>>{
    if actor.trim().is_empty()||actor=="shared"||workspace.trim()!=workspace||!crate::recall_service_scope::allow_exact_workspace(workspace)||!store.p4_item_workspace_allowed(actor,workspace)?{return Err(bad("exact authorized actor/workspace required"));} store.ensure_content_reads_allowed()?;
    let mut q=store.core().prepare("SELECT t.topic_id,t.display_id,c.name,c.description,c.created_at_ms FROM lane4_category_topics t JOIN lane4_category_evidence c ON c.source_db=t.source_db AND c.old_seq=t.old_seq JOIN lane1_topics n ON n.topic_id=t.topic_id WHERE ((t.member=?1 AND (t.workspace=?2 OR t.workspace='')) OR (t.member='shared' AND (t.workspace=?2 OR t.workspace=''))) ORDER BY c.name,t.display_id")?;
    let rows=q.query_map(params![actor,workspace],|r|Ok(ScopedCategory{topic_id:r.get(0)?,display_id:r.get(1)?,name:r.get(2)?,description:r.get(3)?,original_created_at_ms:r.get(4)?}))?.collect::<std::result::Result<Vec<_>,_>>()?;let scope=crate::recall_service_scope::ServiceScope{member:actor.into(),workspace:workspace.into()}; let mut visible=Vec::new();for row in rows{if crate::recall_service_scope::topic_visible(store,row.topic_id,&scope)?{visible.push(row);}}Ok(visible)
}
pub fn resolve_scoped_category(store:&MemoryStore,actor:&str,workspace:&str,name:&str)->Result<Vec<ScopedCategory>>{Ok(list_scoped_categories(store,actor,workspace)?.into_iter().filter(|row|row.name==name).collect())}
/// Exact typed source evidence already persisted by lane4. This module cannot
/// materialize item lineage or parent-event edges without an R2 business model.
pub fn unprojected_lineage(store:&MemoryStore,source_db:&str)->Result<Vec<UnprojectedRelation>>{
    let mut q=store.core().prepare("SELECT l.id,l.source_db,l.source_table,l.src_kind,l.src_old_id,l.dst_kind,l.dst_old_id,l.rel_kind,l.created_at_ms,COALESCE(p.detail,'no proven R2 business projection'),l.src_source_db,l.dst_source_db,l.src_new_display_id,l.dst_new_display_id,l.status FROM lane4_migration_links l LEFT JOIN lane4_relation_projection p ON p.link_id=l.id WHERE l.source_db=?1 AND l.active=1 AND (l.source_table='links' OR l.rel_kind='parent_event') AND COALESCE(p.state,'gap')!='materialized' ORDER BY l.id")?;
    let rows=q.query_map([source_db],|r|Ok(UnprojectedRelation{link_id:r.get(0)?,source_db:r.get(1)?,source_table:r.get(2)?,src_kind:r.get(3)?,src_old_id:r.get(4)?,dst_kind:r.get(5)?,dst_old_id:r.get(6)?,relation_kind:r.get(7)?,created_at_ms:r.get(8)?,detail:r.get(9)?,src_source_db:r.get(10)?,dst_source_db:r.get(11)?,src_display_id:r.get(12)?,dst_display_id:r.get(13)?,mapping_status:r.get(14)?}))?.collect::<std::result::Result<Vec<_>,_>>()?;Ok(rows)
}



/// Roll back only this offline projection, before rolling back its lane4 migration.
/// Reject post-projection edits or foreign associations; allocator stays monotonic.
pub fn rollback_category_projection(store:&MemoryStore,source_db:&str,expected_sha256:&str)->Result<()> {
    let tx=store.core().unchecked_transaction()?;
    let sha:Option<String>=tx.query_row("SELECT source_sha256 FROM lane4_category_projection_source WHERE source_db=?1",[source_db],|r|r.get(0)).optional()?;
    if sha.as_deref()!=Some(expected_sha256.to_ascii_lowercase().as_str()){return Err(bad("rollback source receipt mismatch"));}
    let groups:Vec<(i64,String,String,String)>={let mut q=tx.prepare("SELECT topic_id,display_id,canonical_key,alias_key FROM lane4_category_topics WHERE source_db=?1 ORDER BY topic_id")?;let rows=q.query_map([source_db],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?.collect::<std::result::Result<Vec<_>,_>>()?;rows};
    for (id,display,canonical,alias) in groups {
        let unchanged:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM lane1_topics WHERE topic_id=?1 AND display_id=?2 AND name=?3 AND parent_topic_id IS NULL AND merged_into_topic_id IS NULL AND created_by='offline-projection') AND NOT EXISTS(SELECT 1 FROM lane1_topics WHERE parent_topic_id=?1 OR merged_into_topic_id=?1) AND (SELECT COUNT(*) FROM lane1_topic_aliases WHERE topic_id=?1)=1 AND EXISTS(SELECT 1 FROM lane1_topic_aliases WHERE topic_id=?1 AND alias_norm=?4 AND alias_display=?4) AND NOT EXISTS(SELECT 1 FROM lane1_object_topics o WHERE o.topic_id=?1 AND NOT EXISTS(SELECT 1 FROM lane4_category_membership m WHERE m.source_db=?5 AND m.topic_id=o.topic_id AND m.target_internal_id=o.object_internal_id AND m.state='assigned')) AND NOT EXISTS(SELECT 1 FROM lane4_category_membership m WHERE m.source_db=?5 AND m.topic_id=?1 AND m.state='assigned' AND NOT EXISTS(SELECT 1 FROM lane1_object_topics o WHERE o.topic_id=m.topic_id AND o.object_internal_id=m.target_internal_id))",params![id,display,canonical,alias,source_db],|r|r.get(0))?;
        if !unchanged{return Err(bad("rollback refused: projection topic has changed"));}
        tx.execute("DELETE FROM lane1_object_topics WHERE topic_id=?1",[id])?;
        tx.execute("DELETE FROM lane1_topic_aliases WHERE topic_id=?1",[id])?;
        tx.execute("DELETE FROM lane1_topics WHERE topic_id=?1",[id])?;
    }
    for table in ["lane4_category_membership","lane4_category_topics","lane4_category_evidence","lane4_category_cli_contract","lane4_category_projection_source"]{tx.execute(&format!("DELETE FROM {table} WHERE source_db=?1"),[source_db])?;}
    tx.commit()?;Ok(())
}








