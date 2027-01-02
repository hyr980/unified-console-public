use super::*;
use std::{fs,path::{Path,PathBuf},process::{Child,Command,Stdio},time::{Duration,Instant}};
use rusqlite::{Connection,OpenFlags};
use serde_json::{json,Value};
struct ChildGuard(Child);
impl Drop for ChildGuard { fn drop(&mut self){let _=self.0.kill();let _=self.0.wait();} }
fn count(db:&Path)->i64 {
 let c=Connection::open_with_flags(db,OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
 c.query_row("SELECT COUNT(*) FROM formal_capture_sources",[],|r|r.get(0)).unwrap()
}
async fn await_state(path:&Path,expected_len:usize){
 let end=Instant::now()+Duration::from_secs(20);
 while Instant::now()<end {
  if let Ok(s)=fs::read_to_string(path){if let Ok(v)=serde_json::from_str::<Value>(&s){
    if v["sessions"]["codex-synth"]["fileSize"].as_u64()==Some(expected_len as u64){return;}
  }} tokio::time::sleep(Duration::from_millis(100)).await;
 }
 panic!("native periodic collector did not commit a receipt")
}
#[tokio::test]
#[ignore = "requires isolated R2_TEST_SERVICE_BIN binary; run explicitly"]
async fn periodic_codex_native_identity_append_and_replay_actual_http(){
 // No inherited host credentials; exact private local file only.
 for (k,_) in std::env::vars(){if k.starts_with("UC_MEMORY_V2_")||matches!(k.as_str(),"CONSOLE_AGENT_ID"|"CONSOLE_DATA_ROOT"|"CONSOLE_CODEX_STATE_DIR"|"CONSOLE_CODEX_CONFIG"|"CONSOLE_CODEX_TRANSCRIPT_STATE"|"CODEX_HOME"){std::env::remove_var(k);}}
 let td=tempfile::tempdir().unwrap();let root=td.path().join("host-data");let ctrl=root.join("control");fs::create_dir_all(&ctrl).unwrap();
 let data=td.path().join("service-data");let anchor=td.path().join("anchor");let ready=td.path().join("ready");
 let bin=PathBuf::from(std::env::var_os("R2_TEST_SERVICE_BIN").expect("isolated test service binary required"));
 let mut cmd=Command::new(bin);cmd.arg("--data-dir").arg(&data).arg("--anchor-dir").arg(&anchor).arg("--bind").arg("127.0.0.1:0").arg("--member").arg("codex").arg("--workspace").arg("ws-alpha").arg("--allow-write").arg("--auth-token").arg("synthetic-token-periodic-only").arg("--ready-file").arg(&ready).env("UC_MEMORY_V2_ENABLE_ISOLATED_HOST_CAPTURE","1").stdout(Stdio::null()).stderr(Stdio::null());
 #[cfg(windows)] {use std::os::windows::process::CommandExt;cmd.creation_flags(0x08000000);}
 let _server=ChildGuard(cmd.spawn().unwrap());
 let deadline=Instant::now()+Duration::from_secs(15);
 let base=loop{if let Ok(s)=fs::read_to_string(&ready){if s.starts_with("http://127.0.0.1:"){break s.trim().to_string()}}assert!(Instant::now()<deadline);tokio::time::sleep(Duration::from_millis(50)).await;};
 let token=ctrl.join("token.fixture");fs::write(&token,"synthetic-token-periodic-only").unwrap();
 fs::write(ctrl.join("memory-v2-local-host-credentials.json"),json!({"schemaVersion":1,"hosts":{"codex":{"UC_MEMORY_V2_MEMBER":"codex","UC_MEMORY_V2_WORKSPACE":"ws-alpha","UC_MEMORY_V2_TOKEN_FILE":token,"UC_MEMORY_V2_BASE_URL":base}}}).to_string()).unwrap();
 let home=td.path().join("codex-home");fs::create_dir_all(&home).unwrap();let rollout=home.join("rollout.jsonl");
 let header=json!({"type":"session_meta","payload":{"id":"codex-synth","cwd":"ws-alpha"}}).to_string();
 let msg=|ordinal,id,txt|json!({"type":"response_item","timestamp":"2027-01-01T00:00:00Z","ordinal":ordinal,"payload":{"type":"message","id":id,"role":"user","content":[{"type":"input_text","text":txt}]}}).to_string();
 let mut source=format!("{header}\n{}\n",msg(1,"synthetic-1","first synthetic native"));
 fs::write(&rollout,&source).unwrap();
 let conn=Connection::open(home.join("state_5.sqlite")).unwrap();conn.execute_batch("CREATE TABLE threads (id TEXT, rollout_path TEXT, cwd TEXT, archived INTEGER, title TEXT, name TEXT, first_user_message TEXT);").unwrap();conn.execute("INSERT INTO threads VALUES (?1,?2,'ws-alpha',0,'fixture','fixture','fixture')",rusqlite::params!["codex-synth",rollout.to_string_lossy()]).unwrap();drop(conn);
 let cfg_path=td.path().join("host-config.json");let state_dir=td.path().join("state");fs::write(&cfg_path,json!({"agentId":"codex","dataRoot":root,"codexHome":home,"stateDir":state_dir,"transcriptIngestEnabled":true}).to_string()).unwrap();
 let cfg=CodexConfig::load_with_overrides(Some(&cfg_path));assert_eq!(cfg.agent_id,"codex");assert!(cfg.transcript_ingest_enabled);
 let state=state_dir.join("transcript-collector-state.json");
 let spawn_and_wait=|cfg:CodexConfig| tokio::spawn(periodic_transcript(cfg));
 let task=spawn_and_wait(cfg.clone());await_state(&state,source.len()).await;task.abort();let _=task.await;assert_eq!(count(&data.join("transcript.db")),1);
 source.push_str(&format!("{}\n",msg(2,"synthetic-2","second synthetic native")));
 fs::write(&rollout,&source).unwrap();let task=spawn_and_wait(cfg.clone());await_state(&state,source.len()).await;task.abort();let _=task.await;assert_eq!(count(&data.join("transcript.db")),2);
 // Force replay by removing only the synthetic collector's local cursor.
 fs::remove_file(&state).unwrap();let task=spawn_and_wait(cfg);await_state(&state,source.len()).await;task.abort();let _=task.await;assert_eq!(count(&data.join("transcript.db")),2);
 let c=Connection::open_with_flags(data.join("transcript.db"),OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();let pair:(i64,i64)=c.query_row("select committed_offset,pending_offset from capture_cursors where host='codex'",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();assert_eq!(pair,(2,2));
}
