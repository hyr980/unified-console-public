use super::*;
use std::{fs,process::{Command as StdCommand,Child},sync::Arc,time::Duration};
use axum::{Router,routing::{get,post},Json};
struct ChildGuard(Child);
impl Drop for ChildGuard{fn drop(&mut self){let _=self.0.kill();let _=self.0.wait();}}
#[tokio::test]
#[ignore = "requires isolated fixture and HTTP binaries; run serially with explicit R2_HANDOVER_* paths"]
async fn codex_native_handover_actual_http_exact_host_receipt(){
 let td=tempfile::Builder::new().prefix("synthetic-handover-codex-").tempdir().unwrap();
 let p=td.path();let fixture=std::env::var_os("R2_HANDOVER_FIXTURE_BIN").expect("synthetic fixture binary");
 let binary=std::env::var_os("R2_HANDOVER_SERVICE_BIN").expect("isolated service binary");
 let o=StdCommand::new(fixture).arg(p).args(["codex","codex","office"]).output().unwrap();
 assert!(o.status.success(),"fixture start failed");
 let fixture:Value=serde_json::from_slice(&o.stdout).unwrap();let ws=fixture["workspace"].as_str().unwrap().to_string();
 let ready=p.join("ready");let mut cmd=StdCommand::new(binary);cmd.arg("--data-dir").arg(p.join("data")).arg("--anchor-dir").arg(p.join("anchor"))
 .args(["--member","codex","--workspace",&ws,"--workspace-host","codex","--allow-write","--auth-token","synthetic-handover-token","--bind","127.0.0.1:0"])
 .arg("--ready-file").arg(&ready).stdout(Stdio::null()).stderr(Stdio::null());
 for (k,_) in std::env::vars(){if k.starts_with("UC_MEMORY_V2_"){cmd.env_remove(&k);std::env::remove_var(k);}}
 let _server=ChildGuard(cmd.spawn().unwrap());
 let deadline=tokio::time::Instant::now()+Duration::from_secs(15);
 let base=loop {if let Ok(v)=fs::read_to_string(&ready){if v.starts_with("http://127.0.0.1:"){break v.trim().to_string()}}assert!(tokio::time::Instant::now()<deadline);sleep(Duration::from_millis(50)).await;};
 std::env::set_var("UC_MEMORY_V2_BASE_URL",&base);std::env::set_var("UC_MEMORY_V2_MEMBER","codex");std::env::set_var("UC_MEMORY_V2_WORKSPACE",&ws);std::env::set_var("UC_MEMORY_V2_TOKEN","synthetic-handover-token");
 let cfgroot=p.join("cfg");fs::create_dir_all(&cfgroot).unwrap();
 std::env::set_var("CODEX_HOME",p.join("codex-home"));std::env::set_var("CONSOLE_DATA_ROOT",&cfgroot);std::env::set_var("CONSOLE_AGENT_ID","codex");std::env::set_var("CONSOLE_CODEX_STATE_DIR",p.join("state"));let mut cfg=CodexConfig::load_with_overrides(Some(&p.join("no-config.json")));cfg.agent_id="codex".into();cfg.data_root=cfgroot.clone();cfg.state_dir=p.join("state");cfg.codex_home=p.join("codex-home");fs::create_dir_all(&cfg.codex_home).unwrap();cfg.history_db=p.join("history.sqlite");
 let c=Connection::open(&cfg.history_db).unwrap();c.execute_batch("CREATE TABLE thread_items(thread_id TEXT,item_type TEXT,item_id TEXT,turn_id TEXT,item_json TEXT,created_at_ms INT);").unwrap();drop(c);
 let body="synthetic pinned handover\nexact line two";
 let published=crate::memory_v2_host::with_request_identity("codex",false,false,&cfgroot,crate::memory_v2_host::handover_publish(&ws,body)).await.unwrap();
 assert_eq!(published["ok"],true,"{published}");let id=published["id"].as_str().unwrap();
 let conn=open_handover_db(&cfg.state_dir).unwrap();conn.execute("INSERT INTO handover_round VALUES ('old-session',?1,'turn-old','synthetic-event',?2,NULL)",params![workspace_key(&ws),id]).unwrap();drop(conn);
 let reg_count=Arc::new(std::sync::atomic::AtomicUsize::new(0));let hits=reg_count.clone();let ws1=ws.clone();
 let app=Router::new().route("/bindings",get(move||{let ws=ws1.clone();async move{Json(json!({"bindings":[{"agentId":"codex","purpose":"office","sessionId":"old-session","workspace":ws}]}))}}))
 .route("/sessions",post(move|Json(v):Json<Value>|{let hits=hits.clone();async move{assert_eq!(v["sessionId"],"new-synthetic-session");hits.fetch_add(1,std::sync::atomic::Ordering::SeqCst);Json(json!({"ok":true,"session":{"sessionId":"new-synthetic-session"}}))}}));
 let l=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();cfg.console_url=format!("http://{}",l.local_addr().unwrap());let server=tokio::spawn(async move{axum::serve(l,app).await.unwrap();});
 // Fake native app-server on stdio. Persist precisely the received body into
 // synthetic Codex history; never invoke or open an actual Codex session.
 let script=p.join("app.py");let history=json!(cfg.history_db.to_string_lossy());
 fs::write(&script,format!(r#"
import sys,json,sqlite3
for l in sys.stdin:
 m=json.loads(l);i=m.get("id")
 if i==1: print(json.dumps({{"id":1,"result":{{}}}}),flush=True)
 elif i==2: print(json.dumps({{"id":2,"result":{{"thread":{{"id":"new-synthetic-session"}}}}}}),flush=True)
 elif i==3:
  text=m["params"]["input"][0]["text"];assert "synthetic pinned handover\nexact line two" in text
  c=sqlite3.connect({history});c.execute("INSERT INTO thread_items VALUES (?,?,?,?,?,?)",("new-synthetic-session","userMessage","item-synthetic","turn-new",json.dumps({{"type":"userMessage","content":[{{"type":"text","text":text}}]}}),1798810000000));c.commit();c.close()
  print(json.dumps({{"id":3,"result":{{"turn":{{"id":"turn-new"}}}}}}),flush=True)
"#)).unwrap();
 let python=std::env::var_os("PATH").and_then(|paths|std::env::split_paths(&paths).find_map(|d|{let p=d.join(if cfg!(windows){"python.exe"}else{"python3"});p.is_file().then_some(p)})).unwrap();
 let opened=Arc::new(std::sync::atomic::AtomicUsize::new(0));let opened2=opened.clone();let script_arg=script.to_str().unwrap();
 let got=crate::memory_v2_host::with_request_identity("codex",false,false,&cfgroot,do_switch_after_stop_with(&cfg,"old-session","turn-old","office",&python,&[script_arg],move |_|{opened2.fetch_add(1,std::sync::atomic::Ordering::SeqCst);})).await;
 assert_eq!(got["ok"],true,"{got}");assert_eq!(got["sessionId"],"new-synthetic-session");
 let binding=crate::memory_v2_host::with_request_identity("codex",false,false,&cfgroot,crate::memory_v2_host::with_workspace_hint(Some(&ws),crate::memory_v2_host::native_maintenance("handover_session_get",&json!({"purpose":"office"})))).await.unwrap();
 assert_eq!(binding["binding"]["sessionId"],"new-synthetic-session","{binding}");
 let c=Connection::open(&cfg.history_db).unwrap();let persisted:String=c.query_row("SELECT item_json FROM thread_items",[],|r|r.get(0)).unwrap();drop(c);
 let raw:Value=serde_json::from_str(&persisted).unwrap();let prompt=raw["content"][0]["text"].as_str().unwrap();assert!(prompt.ends_with(body));
 assert!(!exact_handover_receipt(&cfg.history_db,"new-synthetic-session","wrong-turn",prompt));assert!(!exact_handover_receipt(&cfg.history_db,"new-synthetic-session","turn-new","different body"));
 let duplicate=crate::memory_v2_host::with_request_identity("codex",false,false,&cfgroot,do_switch_after_stop_with(&cfg,"old-session","turn-old","office",&python,&[script_arg], |_|panic!("duplicate launch"))).await;
 assert_eq!(duplicate["skipped"],true);assert_eq!(opened.load(std::sync::atomic::Ordering::SeqCst),1);assert_eq!(reg_count.load(std::sync::atomic::Ordering::SeqCst),1);server.abort();
}
