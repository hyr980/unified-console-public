use console_mcp::lifecycle::{
    ensure_supervisor_running, host_lease_id, release_host_lease, send_lease_acquire,
};
use console_mcp::server::{McpProfile, McpServer};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn parse_cli_profile() -> Option<McpProfile> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--maint" || arg == "--maintenance" {
            return Some(McpProfile::Maintenance);
        }
        if arg == "--profile" {
            if let Some(val) = args.next() {
                return Some(McpProfile::from_str_lossy(&val));
            }
        } else if let Some(val) = arg.strip_prefix("--profile=") {
            return Some(McpProfile::from_str_lossy(val));
        }
    }
    None
}

#[tokio::main]
async fn main() {
    let mut server = McpServer::from_env();
    if let Some(profile) = parse_cli_profile() {
        server = server.with_profile(profile);
    }
    let lease_id = host_lease_id(&server.agent_id);
    let bg_client = server.client.clone();
    let bg_ports = server.ports;
    let bg_layout = server.layout.clone();
    let bg_host_name = server.host_name.clone();
    let bg_lease_id = lease_id.clone();

    let lease_task = tokio::spawn(async move {
        ensure_supervisor_running(&bg_client, &bg_ports, &bg_layout).await;
        send_lease_acquire(&bg_client, bg_ports.control, &bg_lease_id, &bg_host_name).await;
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        loop {
            interval.tick().await;
            send_lease_acquire(&bg_client, bg_ports.control, &bg_lease_id, &bg_host_name).await;
        }
    });

    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut lines = BufReader::new(stdin).lines();

    while let Ok(Some(line)) = lines.next_line().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) => {
                let err = json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32700, "message": "不是合法 JSON" }
                });
                let _ = stdout.write_all(format!("{err}\n").as_bytes()).await;
                let _ = stdout.flush().await;
                continue;
            }
        };
        if let Some(resp) = server.handle_rpc(&msg).await {
            let _ = stdout.write_all(format!("{resp}\n").as_bytes()).await;
            let _ = stdout.flush().await;
        }
    }

    lease_task.abort();
    release_host_lease(&server.client, server.ports.control, &lease_id).await;
}
