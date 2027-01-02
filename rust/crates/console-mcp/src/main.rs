mod agy_host;
mod memory_v2_host;
mod codex_host;
use console_mcp::lifecycle::{
    ensure_supervisor_running, host_lease_id, release_host_lease, send_lease_acquire,
};
use console_mcp::remote_gateway::{self,
    parse_loopback_bind, serve_remote_gateway, RemoteGatewayConfig, RemoteGatewayState,
    DEFAULT_REMOTE_MCP_PORT, SCOPE_MAINT, SCOPE_STANDARD,
};
use console_mcp::server::{McpProfile, McpServer};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

struct CliOptions {
    profile: Option<McpProfile>,
    http_mode: bool,
    bind: Option<String>,
    port: Option<u16>,
    public_url: Option<String>,
    enable_maint: bool,
    disable_standard: bool,
    maint_agent_id: Option<String>,
    bearer_token: Option<String>,
    maint_bearer_token: Option<String>,
}

fn parse_cli_options() -> CliOptions {
    let mut opts = CliOptions {
        profile: None,
        http_mode: false,
        bind: None,
        port: None,
        public_url: None,
        enable_maint: false,
        disable_standard: false,
        maint_agent_id: None,
        bearer_token: None,
        maint_bearer_token: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--maint" || arg == "--maintenance" {
            opts.profile = Some(McpProfile::Maintenance);
            opts.enable_maint = true;
        } else if arg == "--profile" {
            if let Some(val) = args.next() {
                let p = McpProfile::from_str_lossy(&val);
                if p == McpProfile::Maintenance {
                    opts.enable_maint = true;
                }
                opts.profile = Some(p);
            }
        } else if let Some(val) = arg.strip_prefix("--profile=") {
            let p = McpProfile::from_str_lossy(val);
            if p == McpProfile::Maintenance {
                opts.enable_maint = true;
            }
            opts.profile = Some(p);
        } else if arg == "--http" || arg == "--serve-http" || arg == "--remote-gateway" {
            opts.http_mode = true;
        } else if arg == "--bind" {
            opts.bind = args.next();
        } else if let Some(val) = arg.strip_prefix("--bind=") {
            opts.bind = Some(val.to_string());
        } else if arg == "--port" {
            opts.port = args.next().and_then(|v| v.parse::<u16>().ok());
        } else if let Some(val) = arg.strip_prefix("--port=") {
            opts.port = val.parse::<u16>().ok();
        } else if arg == "--public-url" {
            opts.public_url = args.next();
        } else if let Some(val) = arg.strip_prefix("--public-url=") {
            opts.public_url = Some(val.to_string());
        } else if arg == "--enable-maint" {
            opts.enable_maint = true;
        } else if arg == "--disable-standard" {
            opts.disable_standard = true;
        } else if arg == "--maint-agent-id" {
            opts.maint_agent_id = args.next();
        } else if let Some(val) = arg.strip_prefix("--maint-agent-id=") {
            opts.maint_agent_id = Some(val.to_string());
        } else if arg == "--bearer-token" {
            opts.bearer_token = args.next();
        } else if let Some(val) = arg.strip_prefix("--bearer-token=") {
            opts.bearer_token = Some(val.to_string());
        } else if arg == "--maint-bearer-token" {
            opts.maint_bearer_token = args.next();
        } else if let Some(val) = arg.strip_prefix("--maint-bearer-token=") {
            opts.maint_bearer_token = Some(val.to_string());
        }
    }
    opts
}

#[tokio::main]
async fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("--probe-codex-host") => {
            println!("uc-codex-host-v2");
            return;
        }
        Some("--probe-antigravity-host") => {
            println!("uc-antigravity-host-v2");
            return;
        }
        Some("--antigravity-hook") => {
            let cfg=agy_host::config::AgyConfig::load();
            memory_v2_host::with_request_identity(&cfg.agent_id,false,false,&cfg.data_root,agy_host::hooks::run_hook()).await;
            return;
        }
        Some("--codex-opening-hook") => {
            let cfg=codex_host::config::CodexConfig::load();
            memory_v2_host::with_request_identity(&cfg.agent_id,false,false,&cfg.data_root,codex_host::hooks::run_opening_hook()).await;
            return;
        }
        Some("--codex-emotion-hook") => {
            let cfg=codex_host::config::CodexConfig::load();
            memory_v2_host::with_request_identity(&cfg.agent_id,false,false,&cfg.data_root,codex_host::hooks::run_emotion_hook()).await;
            return;
        }
        Some("--codex-handover-hook") => {
            codex_host::hooks::run_handover_hook();
            return;
        }
        Some("--codex-garden-busy-hook") => {
            codex_host::hooks::run_garden_busy_hook();
            return;
        }
        Some("--codex-switch-after-stop") => {
            let session = std::env::args().nth(2).unwrap_or_default();
            let turn = std::env::args().nth(3).unwrap_or_default();
            let purpose = std::env::args().nth(4).unwrap_or_default();
            let cfg=codex_host::config::CodexConfig::load();
            memory_v2_host::with_request_identity(&cfg.agent_id,false,false,&cfg.data_root,codex_host::hooks::run_switch_after_stop(session, turn, purpose)).await;
            return;
        }
        Some("--codex-dot") => {
            let action = std::env::args().nth(2).unwrap_or_default();
            let existing = std::env::args().nth(3);
            let cfg = codex_host::config::CodexConfig::load();
            let res = match action.as_str() {
                "enroll" => codex_host::dot::enroll_dot(&cfg, existing.as_deref())
                    .await
                    .map(|id| format!("Personal Dot registered in lobby: {id}")),
                "disable" => codex_host::dot::disable_dot(&cfg, existing.as_deref().unwrap_or(""))
                    .map(|()| format!("Direct Dot delivery disabled: {}", existing.unwrap_or_default())),
                _ => Err("Usage: console-mcp --codex-dot enroll [existing-remote-member-id] | disable <member-id>".to_string()),
            };
            match res {
                Ok(msg) => println!("{msg}"),
                Err(err) => {
                    eprintln!("{err}");
                    std::process::exit(1);
                }
            }
            return;
        }
        _ => {}
    }
    if std::env::args().any(|a| a == "--probe-module") {
        let raw: String;
        const MAX_PROBE_STDIN_BYTES: u64 = 256 * 1024;
        let mut raw_bytes = Vec::new();
        let mut limited = std::io::Read::take(std::io::stdin(), MAX_PROBE_STDIN_BYTES + 1);
        let read_err = std::io::Read::read_to_end(&mut limited, &mut raw_bytes).is_err();
        let too_large = raw_bytes.len() as u64 > MAX_PROBE_STDIN_BYTES;
        if read_err || too_large {
            println!("{}", json!({ "ok": false, "latencyMs": 0, "error": "模块配置超出大小上限（256KB）", "tools": [] }));
            return;
        }
        raw = String::from_utf8_lossy(&raw_bytes).into_owned();
        let mgr = console_mcp::hub_modules::ExternalModuleManager::new();
        let out = match serde_json::from_str::<console_mcp::hub_modules::CustomModuleConfig>(&raw) {
            Ok(cfg) => serde_json::to_value(mgr.probe_module(&cfg).await).unwrap_or_else(|_| json!({ "ok": false, "error": "序列化失败" })),
            Err(e) => json!({ "ok": false, "latencyMs": 0, "error": format!("模块配置 JSON 无效：{e}"), "tools": [] }),
        };
        println!("{out}");
        return;
    }

    let opts = parse_cli_options();
    let mut server = McpServer::from_env();
    if let Some(profile) = opts.profile {
        server = server.with_profile(profile);
    }

    if opts.http_mode {
        let mut cfg = RemoteGatewayConfig::load_or_default(&server.layout.data_root);
        // CLI `--http` explicitly opts into starting the gateway; persisted config defaults to false.
        cfg.enabled = true;
        if let Some(port) = opts.port {
            cfg.port = port;
        } else if cfg.port == 0 {
            cfg.port = DEFAULT_REMOTE_MCP_PORT;
        }
        let bind_raw = opts
            .bind
            .unwrap_or_else(|| format!("{}:{}", cfg.bind_host, cfg.port));
        let addr = match parse_loopback_bind(&bind_raw) {
            Ok(a) => a,
            Err(e) => {
                eprintln!("[remote-mcp] 拒绝启动：{e}");
                std::process::exit(2);
            }
        };
        cfg.bind_host = addr.ip().to_string();
        cfg.port = addr.port();
        if let Some(pub_url) = opts.public_url {
            let trimmed = pub_url.trim().trim_end_matches('/').to_string();
            if !trimmed.is_empty() {
                cfg.public_base_url = Some(trimmed);
            }
        }
        if opts.enable_maint {
            cfg.enable_maint_toolkit = true;
            if let Some(ref mut m) = cfg.modules {
                if let Some(b) = m.builtins.get_mut(console_mcp::hub_modules::MOD_MAINT) {
                    b.enabled = true;
                }
            }
        }
        if opts.disable_standard {
            cfg.enable_standard_toolkit = false;
            if let Some(ref mut m) = cfg.modules {
                for c in &mut m.custom {
                    c.enabled = false;
                }
            }
            if let Some(ref mut m) = cfg.modules {
                for (id, b) in m.builtins.iter_mut() {
                    if id != console_mcp::hub_modules::MOD_MAINT {




                        b.enabled = false;
                    }
                }
            }
        }
        if let Some(mid) = opts.maint_agent_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            cfg.maint_agent_id = Some(mid.to_string());
        }

        let state = RemoteGatewayState::new(server, cfg);
        state.sync_external_modules(false).await;
        let env_token = opts
            .bearer_token
            .or_else(|| std::env::var("CONSOLE_REMOTE_MCP_TOKEN").ok())
            .filter(|t| !t.trim().is_empty());
        if let Some(tok) = env_token {
            // Least privilege: standard bearer token only gets `mcp:standard`.
            state.register_ephemeral_bearer_token_with_scopes(&tok, vec![SCOPE_STANDARD.to_string()]);
        }
        let maint_env_token = opts
            .maint_bearer_token
            .or_else(|| std::env::var("CONSOLE_REMOTE_MCP_MAINT_TOKEN").ok())
            .filter(|t| !t.trim().is_empty());
        if let Some(tok) = maint_env_token {
            state.register_ephemeral_bearer_token_with_scopes(&tok, vec![SCOPE_MAINT.to_string()]);
        }

        eprintln!(
            "[remote-mcp] 监听 http://{addr}/mcp (standard={}, maint={}, maintAuthorized={})",
            state.config().enable_standard_toolkit,
            state.config().enable_maint_toolkit,
            state.has_valid_maint_identity(),
        );
        let serve_res = serve_remote_gateway(addr, state.clone()).await;
        state.shutdown_external_modules().await;
        if let Err(e) = serve_res {
            eprintln!("[remote-mcp] 服务异常退出：{e}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().any(|arg| arg == "--codex-host") {
        let agent=server.agent_id.clone();let root=server.layout.data_root.clone();
        tokio::spawn(async move{memory_v2_host::with_request_identity(&agent,false,false,&root,codex_host::run(agent.clone(),root.clone())).await;});
    }
    if std::env::args().any(|arg| arg == "--antigravity-host") {
        let agent=server.agent_id.clone();let root=server.layout.data_root.clone();
        tokio::spawn(async move{memory_v2_host::with_request_identity(&agent,false,false,&root,agy_host::run()).await;});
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

    const MAX_STDIO_LINE_BYTES: usize = 16 * 1024 * 1024;
    while let Ok(Some(line)) = lines.next_line().await {
        if line.len() > MAX_STDIO_LINE_BYTES {
            let err = json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32600, "message": "请求行超出大小上限（16MB）"}});
            if stdout.write_all(format!("{err}\n").as_bytes()).await.is_err() || stdout.flush().await.is_err() {
                break;
            }
            continue;
        }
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
                if stdout.write_all(format!("{err}\n").as_bytes()).await.is_err() || stdout.flush().await.is_err() { break; }
                let _ = stdout.flush().await;
                continue;
            }
        };
        if let Some(resp) = server.handle_rpc(&msg).await {
            if stdout.write_all(format!("{resp}\n").as_bytes()).await.is_err() || stdout.flush().await.is_err() { break; }
            let _ = stdout.flush().await;
        }
    }

    lease_task.abort();
    release_host_lease(&server.client, server.ports.control, &lease_id).await;
}
