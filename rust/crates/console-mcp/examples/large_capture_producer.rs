use console_mcp::memory_v2_host::{self,SnapshotInput};
use console_mcp::remote_gateway;
use std::path::Path;
#[path="../src/codex_host/mod.rs"] mod codex_host;
#[path="../src/agy_host/mod.rs"] mod agy_host;
#[tokio::main]
async fn main(){
 let root=std::env::var("CONSOLE_DATA_ROOT").unwrap();
 assert!(root.contains("synthetic-host-"));
 let args:Vec<_>=std::env::args().collect();
 if args[1]=="codex-scan" {let cfg=codex_host::config::CodexConfig::load();codex_host::transcript::scan_once(&cfg).await;println!("{}",serde_json::json!({"scan":"codex"}));return;}
 if args[1]=="agy-scan" {let cfg=agy_host::config::AgyConfig::load();agy_host::transcript::scan_once_with(&cfg,Path::new(&args[2]),Path::new(&args[3])).await;println!("{}",serde_json::json!({"scan":"agy"}));return;}
 let host=&args[1];let session=&args[2];let workspace=&args[3];let file=Path::new(&args[4]);
 assert!(file.to_string_lossy().contains("synthetic-host-"));
 let result=match memory_v2_host::read_native_snapshot(file){
   Ok(bytes)=>memory_v2_host::capture_snapshot(SnapshotInput{host,session_id:session,source_id:session,encoding:"jsonl",snapshot_text:None,snapshot_bytes:Some(&bytes),expected_cwd:if host=="codex"{Some(workspace)}else{None}}).await,
   Err(e)=>Err(e)
 };
 println!("{}", match result{Ok(v)=>v,Err(e)=>serde_json::json!({"ok":false,"error":e})});
}
