use rusqlite::{Connection,OpenFlags};
use serde_json::{Value,json};
use sha2::{Digest,Sha256};
use sha1::{Sha1,Digest as Sha1Digest};
use std::{fs,path::PathBuf,process::{Command,Output,Stdio},sync::Arc,io::{BufRead,BufReader,Write}};
use tempfile::TempDir;
fn sha(b:&[u8])->String{Sha256::digest(b).iter().map(|v|format!("{v:02x}")).collect()}
fn sha1(b:&[u8])->String{Sha1::digest(b).iter().map(|v|format!("{v:02x}")).collect()}
fn ok(o:Output)->Value{assert!(o.status.success(),"{} {}",String::from_utf8_lossy(&o.stdout),String::from_utf8_lossy(&o.stderr));serde_json::from_slice(&o.stdout).unwrap()}
fn fail(o:Output)->Value{assert!(!o.status.success(),"unexpected success {}",String::from_utf8_lossy(&o.stdout));serde_json::from_slice(&o.stderr).unwrap()}
struct Rig{_tmp:TempDir,src:PathBuf,dst:PathBuf,anchor:PathBuf,mig:PathBuf,split:PathBuf,plan:Value,source_bytes:Vec<u8>,mig_receipt:Vec<u8>}
impl Rig{
 fn new(verified_thermal:bool)->Self{
 let tmp=TempDir::new_in(env!("CARGO_MANIFEST_DIR")).unwrap();let root=tmp.path();let src=root.join("source-copy");fs::create_dir(&src).unwrap();let data=src.join("memory.sqlite");let c=Connection::open(&data).unwrap();
 c.execute_batch(include_str!("fixtures/legacy_migration/tracked_main.sql").split("INSERT INTO items").next().unwrap()).unwrap();
 c.execute_batch("ALTER TABLE items ADD COLUMN created_at INTEGER; INSERT INTO items(id,rel,title,category,body,indexed_at,scope,workspace_key,agent_key,author_id,domain,tier,event_kind,status,created_at,event_at) VALUES(1,'synthetic/1','','rule','Original primary. Sibling one. Sibling two.',1790000000000,'workspace','old-ws','','member','memory','dynamic','competition','active',1790000000000,1790000000000);").unwrap();
 let mut q=c.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name").unwrap();let names=q.query_map([],|r|r.get::<_,String>(0)).unwrap().collect::<Result<Vec<_>,_>>().unwrap();drop(q);
 let counts=names.iter().map(|n|{let rows:i64=c.query_row(&format!("SELECT count(*) FROM {n}"),[],|r|r.get(0)).unwrap();json!({"table":n,"rows":rows})}).collect::<Vec<_>>();drop(c);
 let source_bytes=fs::read(&data).unwrap();let ws=root.join("project");fs::create_dir(&ws).unwrap();let other=root.join("other-project");fs::create_dir(&other).unwrap();let mig=root.join("migration.json");let split=root.join("split.json");let dst=root.join("dest");let anchor=root.join("anchor");
 let raw="Original primary. Sibling one. Sibling two.";
 let wrapped=format!("# \n{raw}");
 let mut migration=json!({"schema_version":1,"plan_id":"synthetic-split-migration","migration_now_ms":1798790000000i64,"freeze_cutoff_ms":1798790000000i64,"batch_size":4,
 "sources":[{"label":"mem","relative_path":"memory.sqlite","bytes":source_bytes.len(),"sha256":sha(&source_bytes),"expected_tables":counts,
 "shared_scope_evidence_ref":"synthetic shared proof","legacy_item_lifecycle_evidence_ref":"synthetic verified lifecycle","corrections":[{"source_table":"items","old_id":"1","corrected_body":"Original primary.","reason":"approved semantic extract","evidence_ref":"synthetic semantic evidence"}]}],
 "workspaces":[{"key":"ws","abs_path":ws.to_string_lossy(),"display_name":"project","owner":"member","members":["peer"],"evidence_ref":"synthetic explicit grant"},{"key":"other","abs_path":other.to_string_lossy(),"display_name":"other","owner":"intruder","members":[],"evidence_ref":"synthetic other grant"}],
 "workspace_bindings":[{"source_db":"mem","legacy_workspace":"old-ws","workspace_key":"ws","evidence_ref":"synthetic binding"}]});
 if verified_thermal{let thermal=json!([{"source_db":"mem","source_table":"items","old_id":"1","source_body_sha1":sha1(wrapped.as_bytes()),"member":"shared","workspace_key":"ws","layer":"short_term","old_heat":20.0,"old_max_heat":110.0,"old_full_heat_base":100.0,"old_importance":null,"old_cold":null,"last_effective_anchor_ms":1798790000000i64,"freeze_cutoff_ms":1798790000000i64,"already_at_freeze":true,"effective_elapsed_hours":0.0,"old_half_life_effective_hours":90.0,"access_count":null,"last_access_ms":null,"source_policy_ref":"synthetic legacy heat","evidence_ref":"synthetic actual heat"}]);let tb=serde_json::to_vec(&thermal).unwrap();fs::write(src.join("thermal-evidence.json"),&tb).unwrap();migration["thermal_proofs"]=thermal;migration["thermal_evidence_file"]=json!({"relative_path":"thermal-evidence.json","sha256":sha(&tb),"bytes":tb.len()});}
 let mb=serde_json::to_vec_pretty(&migration).unwrap();fs::write(&mig,&mb).unwrap();fs::write(src.join(".uc-r2-source-copy.json"),serde_json::to_vec(&json!({"schema_version":1,"plan_id":"synthetic-split-migration","manifest_sha256":sha(&mb),"source_copy":true})).unwrap()).unwrap();
 let mut r=Self{_tmp:tmp,src,dst,anchor,mig,split,plan:Value::Null,source_bytes,mig_receipt:Vec::new()};
 let out=ok(r.migrate("apply"));r.mig_receipt=fs::read(r.dst.join("migration-receipt.json")).unwrap();
 let c=r.core();let(parent,vr,revision,workspace):(String,String,i64,String)=c.query_row("SELECT o.display_id,v.display_id,o.content_revision,s.workspace FROM lane4_migration_dispositions d JOIN content_objects o ON o.internal_id=d.new_internal_id JOIN versions v ON v.internal_id=o.current_version_internal_id JOIN memory_layer_scope s ON s.object_internal_id=o.internal_id WHERE d.old_id='1' AND d.source_table='items'",[],|x|Ok((x.get(0)?,x.get(1)?,x.get(2)?,x.get(3)?))).unwrap();drop(c);
 r.plan=json!({"schema_version":1,"plan_id":"synthetic-split","migration_plan_id":"synthetic-split-migration","migration_manifest_sha256":sha(&mb),"migration_receipt_sha256":sha(&r.mig_receipt),"target_store_id":out["targetStoreId"],"parents":[{"source_db":"mem","old_id":"1","parent_st_id":parent,"parent_vr_id":vr,"parent_revision":revision,"original_body_sha256":sha(raw.as_bytes()),"workspace":workspace,"visibility":"workspace","grant_member":"peer","shared_evidence_ref":"synthetic shared proof","heat_ratio":0.2,"heat_anchor_ms":1798790000000i64,"event_ids":[],"siblings":[{"request_key":"synthetic-key-1","corrected_body":"Sibling one.","body_sha256":sha(b"Sibling one."),"evidence_ref":"synthetic sibling evidence one"},{"request_key":"synthetic-key-2","corrected_body":"Sibling two.","body_sha256":sha(b"Sibling two."),"evidence_ref":"synthetic sibling evidence two"}]}]});r.write();r
 }
 fn write(&self){fs::write(&self.split,serde_json::to_vec_pretty(&self.plan).unwrap()).unwrap()}
 fn migrate(&self,m:&str)->Output{Command::new(env!("CARGO_BIN_EXE_console-memory-v2-migrate")).args(["--mode",m,"--plan"]).arg(&self.mig).arg("--source-root").arg(&self.src).arg("--dest-root").arg(&self.dst).arg("--anchor").arg(&self.anchor).output().unwrap()}
 fn run(&self,m:&str)->Output{Command::new(env!("CARGO_BIN_EXE_console-memory-v2-split-semantic")).args(["--mode",m,"--migration-plan"]).arg(&self.mig).arg("--split-plan").arg(&self.split).arg("--source-root").arg(&self.src).arg("--dest-root").arg(&self.dst).arg("--anchor").arg(&self.anchor).output().unwrap()}
 fn core(&self)->Connection{Connection::open_with_flags(self.dst.join("data/core.db"),OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()}
 fn rw(&self)->Connection{Connection::open(self.dst.join("data/core.db")).unwrap()}
 fn objects(&self)->i64{self.core().query_row("SELECT count(*) FROM content_objects WHERE prefix='ST'",[],|r|r.get(0)).unwrap()}
 fn receipt(&self)->PathBuf{self.dst.join(format!("semantic-split-{}.json",sha(b"synthetic-split")))}
}
#[test]fn native_siblings_exact_replay_scope_and_immutable_original(){
 let r=Rig::new(true);fail(r.run("reconcile"));assert_eq!(r.objects(),1);
 let result=ok(r.run("apply"));assert_eq!(result["children"],2);assert_eq!(r.objects(),3);let receipt=fs::read(r.receipt()).unwrap();assert_eq!(ok(r.run("apply"))["receiptSha256"],result["receiptSha256"]);assert_eq!(ok(r.run("reconcile"))["receiptSha256"],result["receiptSha256"]);
 assert_eq!(fs::read(r.receipt()).unwrap(),receipt);assert_eq!(fs::read(r.dst.join("migration-receipt.json")).unwrap(),r.mig_receipt);assert_eq!(fs::read(r.src.join("memory.sqlite")).unwrap(),r.source_bytes);assert_eq!(ok(r.migrate("reconcile"))["receiptSha256"],sha(&r.mig_receipt));
 let c=r.core();let heat:i64=c.query_row("SELECT count(*) FROM lane4_semantic_split_child l JOIN lane1_heat h ON h.object_internal_id=l.child_id JOIN content_objects o ON o.internal_id=l.child_id WHERE h.updated_at_ms=1798790000000 AND h.last_heat=0.2 AND o.heat=0.2 AND h.access_count=0 AND NOT EXISTS(SELECT 1 FROM offline_id_map m WHERE m.new_internal_id=l.child_id)",[],|x|x.get(0)).unwrap();assert_eq!(heat,2);drop(c);
 let store=console_memory_v2::MemoryStore::open_with_anchor(&r.dst.join("data"),&r.anchor,Arc::new(console_memory_v2::SystemClock)).unwrap();
 let c=store.core();let mut q=c.prepare("SELECT child_id FROM lane4_semantic_split_child ORDER BY ordinal").unwrap();let ids=q.query_map([],|x|x.get::<_,i64>(0)).unwrap().collect::<Result<Vec<_>,_>>().unwrap();drop(q);
 let ws=r.plan["parents"][0]["workspace"].as_str().unwrap();
 for id in ids{assert!(console_memory_v2::recall_service_scope::shared_visible(&store,id,&console_memory_v2::recall_service_scope::ServiceScope{member:"peer".into(),workspace:ws.into()}).unwrap());assert!(!console_memory_v2::recall_service_scope::shared_visible(&store,id,&console_memory_v2::recall_service_scope::ServiceScope{member:"intruder".into(),workspace:ws.into()}).unwrap());}
}
#[test]fn reject_wrong_exact_scope_vr_hash_thermal_live_and_duplicate(){
 let mut r=Rig::new(true);let good=r.plan.clone();
 for(k,v)in [("grant_member",json!("intruder")),("parent_vr_id",json!("VR-wrong")),("parent_revision",json!(999)),("workspace",json!("wrong-ws")),("visibility",json!("private")),("original_body_sha256",json!("0".repeat(64))),("heat_ratio",json!(0.7)),("heat_anchor_ms",json!(1))]{r.plan=good.clone();r.plan["parents"][0][k]=v;r.write();fail(r.run("apply"));assert_eq!(r.objects(),1);}
 r.plan=good.clone();r.plan["parents"][0]["siblings"][1]["request_key"]=json!("synthetic-key-1");r.write();fail(r.run("apply"));assert_eq!(r.objects(),1);
 r.plan=good.clone();r.write();let live=r.rw();let _:i64=live.query_row("SELECT count(*) FROM content_objects",[],|x|x.get(0)).unwrap();#[cfg(windows)]fail(r.run("apply"));drop(live);
 ok(r.run("apply"));let receipt=fs::read(r.receipt()).unwrap();r.plan["parents"][0]["siblings"][1]["evidence_ref"]=json!("changed evidence");r.write();fail(r.run("apply"));assert_eq!(r.objects(),3);assert_eq!(fs::read(r.receipt()).unwrap(),receipt);
 r.plan=good.clone();r.plan["plan_id"]=json!("other-plan");r.write();fail(r.run("apply"));assert_eq!(r.objects(),3);
 let unknown=Rig::new(false);fail(unknown.run("apply"));assert_eq!(unknown.objects(),1);
}
#[test]fn failure_rolls_back_child_and_resume_no_duplicate(){
 let mut r=Rig::new(true);let c=r.rw();c.execute_batch("CREATE TRIGGER synthetic_fail_split BEFORE INSERT ON memory_shared_scope WHEN (SELECT body FROM content_objects WHERE internal_id=NEW.object_internal_id)='Sibling two.' BEGIN SELECT RAISE(ABORT,'synthetic failure'); END;").unwrap();drop(c);
 fail(r.run("apply"));assert_eq!(r.objects(),2);assert!(!r.receipt().exists());fail(r.run("reconcile"));let c=r.rw();let (original_child,first_internal):(String,i64)=c.query_row("SELECT child_st_display_id,child_id FROM lane4_semantic_split_child",[],|x|Ok((x.get(0)?,x.get(1)?))).unwrap();c.execute_batch("DROP TRIGGER synthetic_fail_split").unwrap();drop(c);
 let exact=r.plan.clone();r.plan["parents"][0]["siblings"][1]["evidence_ref"]=json!("partial-plan drift");r.write();fail(r.run("apply"));assert_eq!(r.objects(),2);r.plan=exact;r.write();ok(r.run("apply"));assert_eq!(r.objects(),3);let c=r.core();let second_internal:i64=c.query_row("SELECT child_id FROM lane4_semantic_split_child WHERE ordinal=1",[],|x|x.get(0)).unwrap();assert!(second_internal>=first_internal+6,"failed native CM/ST/VR IDs must not be reused");let preserved:String=c.query_row("SELECT child_st_display_id FROM lane4_semantic_split_child WHERE ordinal=0",[],|x|x.get(0)).unwrap();assert_eq!(preserved,original_child);drop(c);ok(r.run("reconcile"));
 // A final receipt must not permit a missing ledger row to mint a replacement.
 let c=r.rw();c.execute("DELETE FROM lane4_semantic_split_child WHERE ordinal=1",[]).unwrap();drop(c);fail(r.run("apply"));assert_eq!(r.objects(),3);
}

#[test]fn inherits_exact_existing_shared_event_and_denies_changed_event_scope(){
 let mut r=Rig::new(true);let ws=r.plan["parents"][0]["workspace"].as_str().unwrap().to_owned();
 let mut store=console_memory_v2::MemoryStore::open_with_anchor(&r.dst.join("data"),&r.anchor,Arc::new(console_memory_v2::SystemClock)).unwrap();
 let p=store.resolve_display_id(r.plan["parents"][0]["parent_st_id"].as_str().unwrap()).unwrap().unwrap();
 let e=console_memory_v2::lane1_topic_event::create_event_anchor(&mut store,"Synthetic event","",1790000000000,&ws,"shared",1798790000000).unwrap();
 console_memory_v2::lane1_topic_event::register_legacy_shared_event_scope(&store,e.event_id,"synthetic explicit event evidence").unwrap();
 console_memory_v2::lane1_topic_event::link_item_to_event(&store,e.event_id,"ST",p,"shared",&ws,"shared",1798790000000).unwrap();drop(store);
 fail(r.run("apply"));assert_eq!(r.objects(),1);
 r.plan["parents"][0]["event_ids"]=json!([e.event_id]);r.write();
 let c=r.rw();c.execute("UPDATE lane1_event_links SET owner_member='intruder' WHERE event_id=?1",[e.event_id]).unwrap();drop(c);fail(r.run("apply"));assert_eq!(r.objects(),1);
 let c=r.rw();c.execute("UPDATE lane1_event_links SET owner_member='shared' WHERE event_id=?1",[e.event_id]).unwrap();drop(c);
 ok(r.run("apply"));ok(r.run("reconcile"));let c=r.core();let count:i64=c.query_row("SELECT COUNT(*) FROM lane1_event_links l JOIN lane4_semantic_split_child ch ON ch.child_id=l.target_id WHERE l.event_id=?1 AND l.owner_member='shared' AND l.visibility='shared'",[e.event_id],|r|r.get(0)).unwrap();assert_eq!(count,2);
}

#[test]#[ignore="set UC_SPLIT_TEST_MCP to this isolated source build's real stdio service executable"]
fn actual_mcp_service_read_sibling_scope(){
 let r=Rig::new(true);ok(r.run("apply"));let c=r.core();let id:String=c.query_row("SELECT child_st_display_id FROM lane4_semantic_split_child WHERE ordinal=0",[],|x|x.get(0)).unwrap();drop(c);
 let bin=PathBuf::from(std::env::var_os("UC_SPLIT_TEST_MCP").unwrap());assert!(bin.is_absolute()&&bin.file_name().unwrap().to_string_lossy().starts_with("console-memory-v2-mcp"));
 let workspace=r.plan["parents"][0]["workspace"].as_str().unwrap();
 for member in ["peer","intruder"] {
  let mut child=Command::new(&bin).arg("--data-dir").arg(r.dst.join("data")).arg("--anchor-dir").arg(&r.anchor).arg("--member").arg(member).arg("--workspace").arg(workspace).env_remove("UC_MEMORY_V2_ONNX_MODELS_ROOT").env_remove("UC_MEMORY_V2_ONNX_WORKER").env_remove("UC_MEMORY_V2_ONNX_PROVIDER").env_remove("UC_MEMORY_V2_ONNX_TIMEOUT_MS").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
  let mut input=child.stdin.take().unwrap();let mut output=BufReader::new(child.stdout.take().unwrap());writeln!(input,"{}",json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"memory_get","arguments":{"id":id}}})).unwrap();input.flush().unwrap();let mut line=String::new();assert!(output.read_line(&mut line).unwrap()>0);let response:Value=serde_json::from_str(&line).unwrap();drop(input);drop(output);let _=child.kill();let _=child.wait();
  if member=="peer"{assert_eq!(response["result"]["isError"],false,"{response}");assert_eq!(response["result"]["structuredContent"]["id"],id,"{response}");assert!(response.to_string().contains("Sibling one."));}else{assert!(response["result"]["isError"]==true||response["error"]["code"]==-32003,"{response}");assert!(!response.to_string().contains("Sibling one."));}
 }
}
