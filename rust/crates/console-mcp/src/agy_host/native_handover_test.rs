use super::*;
use std::{process::{Command as StdCommand,Child},sync::Arc};
use axum::{Router,routing::{get,post},Json};
struct Guard(Child);
impl Drop for Guard{fn drop(&mut self){let _=self.0.kill();let _=self.0.wait();}}
#[tokio::test]
#[ignore = "requires isolated fixture and HTTP binaries; run serially with explicit R2_HANDOVER_* paths"]
async fn agy_native_handover_actual_http_exact_transcript(){
 let td=tempfile::Builder::new().prefix("synthetic-handover-agy-").tempdir().unwrap();let p=td.path();
 let init=std::env::var_os("R2_HANDOVER_FIXTURE_BIN").unwrap();let binary=std::env::var_os("R2_HANDOVER_SERVICE_BIN").unwrap();
 let o=StdCommand::new(&init).arg(p).args(["antigravity","antigravity","office"]).output().unwrap();assert!(o.status.success());
 let fixture:Value=serde_json::from_slice(&o.stdout).unwrap();let ws=fixture["workspace"].as_str().unwrap().to_string();
 let ready=p.join("ready");let mut cmd=StdCommand::new(binary);cmd.arg("--data-dir").arg(p.join("data")).arg("--anchor-dir").arg(p.join("anchor")).args(["--member","antigravity","--workspace",&ws,"--workspace-host","antigravity","--allow-write","--auth-token","synthetic-agy-ho-token","--bind","127.0.0.1:0"]).arg("--ready-file").arg(&ready).stdout(Stdio::null()).stderr(Stdio::null());
 for (k,_) in std::env::vars(){if k.starts_with("UC_MEMORY_V2_"){cmd.env_remove(&k);std::env::remove_var(k);}}
 let _server=Guard(cmd.spawn().unwrap());let deadline=tokio::time::Instant::now()+Duration::from_secs(15);
 let base=loop{if let Ok(s)=fs::read_to_string(&ready){if s.starts_with("http://127.0.0.1:"){break s.trim().to_string()}}assert!(tokio::time::Instant::now()<deadline);tokio::time::sleep(Duration::from_millis(50)).await;};
 std::env::set_var("UC_MEMORY_V2_BASE_URL",&base);std::env::set_var("UC_MEMORY_V2_MEMBER","antigravity");std::env::set_var("UC_MEMORY_V2_WORKSPACE",&ws);std::env::set_var("UC_MEMORY_V2_TOKEN","synthetic-agy-ho-token");
 let hostroot=p.join("host");fs::create_dir_all(&hostroot).unwrap();let config=p.join("cfg.json");fs::write(&config,json!({"agentId":"antigravity","dataRoot":hostroot,"stateDir":p.join("state"),"summariesDbPath":p.join("summaries.db")}).to_string()).unwrap();
 std::env::set_var("CONSOLE_ANTIGRAVITY_CONFIG",&config);std::env::set_var("CONSOLE_DATA_ROOT",&hostroot);std::env::set_var("CONSOLE_AGENT_ID","antigravity");std::env::set_var("CONSOLE_ANTIGRAVITY_BRAIN_ROOT",p.join("brain"));
 let mut cfg=AgyConfig::load();cfg.agent_id="antigravity".into();cfg.data_root=hostroot.clone();cfg.state_dir=p.join("state");cfg.summaries_db_path=p.join("summaries.db");cfg.daemon_dir=p.join("daemon");cfg.ls_exe=init.into();cfg.bili_auto_switch=true;
 let c=Connection::open(&cfg.summaries_db_path).unwrap();c.execute_batch("CREATE TABLE conversation_summaries(conversation_id TEXT,project_id TEXT,workspace_uris TEXT)").unwrap();c.execute("INSERT INTO conversation_summaries VALUES ('old-session','fixture-project',?1)",[json!([format!("file:///{}",ws.replace('\\',"/"))]).to_string()]).unwrap();drop(c);
 let hub=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();let port=hub.local_addr().unwrap().port();fs::create_dir_all(&cfg.daemon_dir).unwrap();fs::write(cfg.daemon_dir.join(format!("hub_{port}.json")),json!({"pid":std::process::id(),"httpPort":port,"csrfToken":"synthetic-csrf"}).to_string()).unwrap();
 let reg=Arc::new(std::sync::atomic::AtomicUsize::new(0));let reg2=reg.clone();let ws1=ws.clone();
 let app=Router::new().route("/bindings",get(move||{let ws=ws1.clone();async move{Json(json!({"bindings":[{"agentId":"antigravity","purpose":"office","sessionId":"old-session","workspace":ws}]}))}}))
 .route("/sessions",post(move|Json(v):Json<Value>|{let reg=reg2.clone();async move{assert_eq!(v["sessionId"],"new-creative-synthetic");reg.fetch_add(1,std::sync::atomic::Ordering::SeqCst);Json(json!({"ok":true,"session":{"sessionId":"new-creative-synthetic"}}))}}));
 let l=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();cfg.console_url=format!("http://{}",l.local_addr().unwrap());let srv=tokio::spawn(async move{axum::serve(l,app).await.unwrap();});
 let published=crate::memory_v2_host::with_request_identity("antigravity",false,false,&hostroot,crate::memory_v2_host::handover_publish(&ws,"synthetic pinned agy\nexact line")).await.unwrap();assert_eq!(published["ok"],true,"{published}");
 let id=published["id"].as_str().unwrap();let conn=open_handover_db(&cfg.state_dir).unwrap();conn.execute("INSERT INTO handover_round VALUES('old-session',?1,'trigger','event',?2,NULL,1)",params![&ws,id]).unwrap();drop(conn);
 let out=crate::memory_v2_host::with_request_identity("antigravity",false,false,&hostroot,maybe_switch_after_stop(&cfg,"old-session",&ws)).await;
 assert_eq!(out["ok"],true,"{out}");assert_eq!(out["sessionId"],"new-creative-synthetic");
 let binding=crate::memory_v2_host::with_request_identity("antigravity",false,false,&hostroot,crate::memory_v2_host::with_workspace_hint(Some(&ws),crate::memory_v2_host::native_maintenance("handover_session_get",&json!({"purpose":"office"})))).await.unwrap();
 assert_eq!(binding["binding"]["sessionId"],"new-creative-synthetic");assert_eq!(reg.load(std::sync::atomic::Ordering::SeqCst),1);
 let path=p.join("brain/new-creative-synthetic/.system_generated/logs/transcript_full.jsonl");let data=fs::read_to_string(&path).unwrap();let v:Value=serde_json::from_str(&data).unwrap();let prompt=v["content"].as_str().unwrap().strip_prefix("<USER_REQUEST>\n").unwrap().strip_suffix("\n</USER_REQUEST>").unwrap();
 assert!(exact_native_receipt(&path,prompt));assert!(!exact_native_receipt(&path,"wrong body"));
 let false_path=p.join("false.jsonl");fs::write(&false_path,format!("{}\n",json!({"type":"SYSTEM_MESSAGE","source":"SYSTEM_SDK","step_index":1,"content":prompt}))).unwrap();assert!(!exact_native_receipt(&false_path,prompt));
 srv.abort();
}
