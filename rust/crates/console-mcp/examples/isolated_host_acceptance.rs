// Synthetic transport harness only. Actual production McpServer::handle_rpc;
// no supervisor lease/task, no host process, no notifications/heartbeat.
use console_mcp::server::{McpServer,McpProfile};
use serde_json::Value;
use std::io::{self,BufRead,Write};
#[tokio::main]
async fn main(){
 let base=std::env::var("UC_MEMORY_V2_BASE_URL").unwrap();
 console_mcp::memory_v2_host::resolve_isolated_base_url(&base).unwrap();
 let root=std::env::var("CONSOLE_DATA_ROOT").unwrap();
 assert!(root.contains("synthetic-host-"));
 let mut s=McpServer::from_env();
 if std::env::args().any(|x|x=="maint"){s=s.with_profile(McpProfile::Maintenance);}
 for line in io::stdin().lock().lines(){
  let line=line.unwrap();let msg:Value=serde_json::from_str(&line).unwrap();
  assert!(matches!(msg["method"].as_str(),Some("initialize"|"tools/list"|"tools/call")));
  if let Some(v)=s.handle_rpc(&msg).await{println!("{v}");io::stdout().flush().unwrap();}
 }
}
