use console_memory_v2::{MemoryStore,SystemClock,lane2_auto_handover as ho,lane2_workspace_chain as wc};
use std::{path::PathBuf,sync::Arc};
fn main(){
 let args:Vec<String>=std::env::args().collect();
 if args.get(1).map(String::as_str)==Some("agentapi"){
   assert_eq!(args.get(2).map(String::as_str),Some("new-conversation"));
   let prompt=&args[3];assert!(prompt.contains("synthetic pinned agy"));
   let brain=PathBuf::from(std::env::var_os("CONSOLE_ANTIGRAVITY_BRAIN_ROOT").unwrap());
   assert!(brain.parent().unwrap().file_name().unwrap().to_string_lossy().starts_with("synthetic-handover"));
   let dir=brain.join("new-creative-synthetic").join(".system_generated/logs");std::fs::create_dir_all(&dir).unwrap();
   let record=serde_json::json!({"type":"USER_INPUT","source":"USER_EXPLICIT","step_index":1,"content":format!("<USER_REQUEST>\n{prompt}\n</USER_REQUEST>")});
   std::fs::write(dir.join("transcript_full.jsonl"),format!("{record}\n")).unwrap();
   println!("{}",serde_json::json!({"response":{"newConversation":{"conversationId":"new-creative-synthetic"}}}));return;
 }
 assert_eq!(args.len(),5);
 let root=PathBuf::from(&args[1]); assert!(root.file_name().unwrap().to_string_lossy().starts_with("synthetic-handover"));
 let host=&args[2];let member=&args[3];let purpose=&args[4];
 let ws=root.join("workspace");std::fs::create_dir_all(&ws).unwrap();
 let mut s=MemoryStore::open_with_anchor(root.join("data"),root.join("anchor"),Arc::new(SystemClock)).unwrap();
 console_memory_v2::lane2_service_support::initialize(&mut s).unwrap();
 let abs=ws.to_string_lossy().into_owned();
 let w=s.create_workspace(member,&abs,"synthetic workspace").unwrap();
 s.select_workspace(member,w.internal_id).unwrap();
 wc::bind_session_workspace(&mut s,member,host,"old-session",w.internal_id,1798810000000).unwrap();
 ho::set_host_session_binding(&mut s,host,member,purpose,Some(w.internal_id),"old-session",1798810000000).unwrap();
 println!("{}",serde_json::json!({"workspace":abs,"workspaceId":w.display_id}));
}
