//! End-to-end tests for the Modular Remote MCP Hub:
//! - Built-in per-module & per-tool gating (`uc.console`, `uc.office`, `uc.git` read-only enforcement)
//! - External loopback HTTP MCP server mounting, prefixing, disabled-tool blocking, probe & hot reload
//! - External Stdio MCP child-process mounting & clean teardown (when `node` is available)
//! - Per-token `allowedModules` isolation & `/_admin/modules/*` token guard

use axum::routing::post;
use axum::{Json, Router};
use console_mcp::hub_modules::{
    CustomModuleConfig, CustomTransport, HubModulesConfig, MOD_CONSOLE, MOD_GIT, MOD_MEMORY,
    MOD_OFFICE,
};
use console_mcp::remote_gateway::{
    build_router, RemoteGatewayConfig, RemoteGatewayState, TokenStore,
};
use console_mcp::server::McpServer;
use console_shared::env::{LocalLayout, Ports};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use tempfile::TempDir;

async fn spawn_mock_http_mcp() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    async fn handler(Json(msg): Json<Value>) -> Json<Value> {
        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        match method {
            "initialize" => Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "mock-blender", "version": "1.0.0" }
                }
            })),
            "tools/list" => Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "tools": [
                        {
                            "name": "look",
                            "description": "Inspect viewport",
                            "inputSchema": {
                                "type": "object",
                                "properties": { "angle": { "type": "string" } }
                            }
                        },
                        {
                            "name": "danger_eval",
                            "description": "Arbitrary python exec",
                            "inputSchema": { "type": "object", "properties": {} }
                        }
                    ]
                }
            })),
            "tools/call" => {
                let name = msg
                    .get("params")
                    .and_then(|p| p.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let angle = msg
                    .get("params")
                    .and_then(|p| p.get("arguments"))
                    .and_then(|a| a.get("angle"))
                    .and_then(Value::as_str)
                    .unwrap_or("front");
                let mut content = vec![json!({ "type": "text", "text": format!("blender:{name}:{angle}") })];
                if angle == "side" {
                    // MCP external results are opaque; preserve even image blocks byte-for-byte.
                    content.push(json!({ "type": "image", "mimeType": "image/png", "data": "c3ludGhldGljLWltYWdlLWJsb2Nr" }));
                    content.push(json!({ "type": "text", "text": "synthetic marker" }));
                }
                Json(json!({ "jsonrpc": "2.0", "id": id, "result": { "content": content } }))
            }
            _ => Json(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
        }
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route("/mcp", post(handler));
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, handle)
}

async fn spawn_gateway(state: RemoteGatewayState) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(state);
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, handle)
}

async fn rpc_post(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    body: Value,
) -> Value {
    let resp = client
        .post(format!("{base}/mcp"))
        .header("Authorization", format!("Bearer {token}"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    resp.json::<Value>().await.unwrap()
}

#[tokio::test]
async fn modular_hub_builtins_external_http_probe_reload_and_token_module_isolation() {
    let tmp = TempDir::new().unwrap();
    let data_root = tmp.path().join("data");
    let models_root = tmp.path().join("models");
    std::fs::create_dir_all(&data_root).unwrap();
    std::fs::create_dir_all(&models_root).unwrap();

    let (mock_addr, mock_handle) = spawn_mock_http_mcp().await;

    let mut modules = HubModulesConfig::default();
    // Enable only `now` & `console_whoami` in uc.console, disable uc.office & uc.memory, enable uc.git (read-only)
    modules.builtins.get_mut(MOD_CONSOLE).unwrap().enabled_tools =
        vec!["now".into(), "console_whoami".into()];
    modules.builtins.get_mut(MOD_MEMORY).unwrap().enabled = false;
    modules.builtins.get_mut(MOD_OFFICE).unwrap().enabled = false;
    {
        let git = modules.builtins.get_mut(MOD_GIT).unwrap();
        git.enabled = true;
        git.read_only = true;
        git.lazy = false;
    }

    let blender_mod = CustomModuleConfig {
        id: "blender".into(),
        name: "Blender MCP".into(),
        enabled: true,
        transport: CustomTransport::Http,
        command: None,
        args: vec![],
        env: BTreeMap::new(),
        cwd: None,
        url: Some(format!("http://{mock_addr}/mcp")),
        headers: BTreeMap::new(),
        tool_prefix: Some("blender__".into()),
        disabled_tools: vec!["danger_eval".into()],
        timeout_ms: 10_000,
        lazy: false,
    };
    modules.custom.push(blender_mod.clone());

    let mut cfg = RemoteGatewayConfig {
        enabled: true,
        bind_host: "127.0.0.1".into(),
        port: 0,
        public_base_url: None,
        enable_standard_toolkit: true,
        enable_maint_toolkit: false,
        standard_agent_id: Some("remote-hub".into()),
        maint_agent_id: None,
        allowed_client_ids: vec![],
        allowed_maint_client_ids: vec![],
        modules: Some(modules.clone()),
    };
    cfg.sync_legacy_flags_from_modules();
    cfg.save(&data_root).unwrap();

    let srv = McpServer::new(
        "remote-hub".into(),
        "remote-hub".into(),
        "test-host".into(),
        LocalLayout {
            repo_root: tmp.path().to_path_buf(),
            data_root: data_root.clone(),
            models_root,
        },
        Ports::from_env(),
    );
    let admin_secret = "adm_secret_test_1234567890abcdef";
    let state = RemoteGatewayState::new(srv, cfg.clone())
        .with_admin_token(Some(admin_secret.into()));
    state.sync_external_modules(false).await;

    // Mint two static Bearer tokens: one unrestricted, one restricted solely to `blender`
    let (_full_id, full_tok) = state.generate_bearer_token("full-client").unwrap();
    let (scoped_id, scoped_tok) = state.generate_bearer_token("blender-only").unwrap();
    {
        let mut store = TokenStore::load(&data_root);
        let entry = store
            .bearer_tokens
            .iter_mut()
            .find(|e| e.id == scoped_id)
            .unwrap();
        entry.allowed_modules = vec!["blender".into()];
        store.save(&data_root).unwrap();
    }

    let (gw_addr, gw_handle) = spawn_gateway(state.clone()).await;
    let base = format!("http://{gw_addr}");
    let client = reqwest::Client::new();

    // 1. Admin endpoint rejects unauthorized callers
    let unauth_admin = client
        .get(format!("{base}/_admin/modules/status"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_admin.status(), 403);

    // 2. Admin probe discovers both raw tools on external HTTP MCP
    let probe_resp = client
        .post(format!("{base}/_admin/modules/probe"))
        .header("X-UC-Admin-Token", admin_secret)
        .json(&blender_mod)
        .send()
        .await
        .unwrap();
    assert_eq!(probe_resp.status(), 200);
    let probe_val = probe_resp.json::<Value>().await.unwrap();
    assert_eq!(probe_val["ok"], true);
    assert_eq!(probe_val["tools"].as_array().unwrap().len(), 2);

    // 3. Full token sees `now`, `console_whoami`, `git_ops`, `git_call`, `blender__look` — NOT `office_send`, `memory_search`, `blender__danger_eval`
    let list_full = rpc_post(
        &client,
        &base,
        &full_tok,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}),
    )
    .await;
    let names: Vec<String> = list_full["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_string))
        .collect();
    assert!(names.contains(&"now".to_string()));
    assert!(names.contains(&"console_whoami".to_string()));
    assert!(names.contains(&"git_call".to_string()));
    assert!(names.contains(&"blender__look".to_string()));
    assert!(!names.contains(&"office_send".to_string()));
    assert!(!names.contains(&"memory_search".to_string()));
    assert!(!names.contains(&"blender__danger_eval".to_string()));

    // 4. `uc.git` read-only mode blocks `push` write op
    let git_push = rpc_post(
        &client,
        &base,
        &full_tok,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"git_call","arguments":{"op":"push"}}}),
    )
    .await;
    assert!(git_push["error"]["message"]
        .as_str()
        .unwrap_or("")
        .contains("只读模式"));

    // 5. External tool call routes to mock HTTP MCP and strips prefix
    let look_res = rpc_post(
        &client,
        &base,
        &full_tok,
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"blender__look","arguments":{"angle":"top"}}}),
    )
    .await;
    assert_eq!(
        look_res["result"]["content"][0]["text"].as_str(),
        Some("blender:look:top")
    );

    // 6. Disabled external tool is blocked on call too
    let danger_res = rpc_post(
        &client,
        &base,
        &full_tok,
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"blender__danger_eval","arguments":{}}}),
    )
    .await;
    assert!(danger_res["error"]["message"]
        .as_str()
        .unwrap_or("")
        .contains("已被禁用"));

    // 7. Module-scoped token ONLY sees & calls `blender`, cannot see/call `now`
    let list_scoped = rpc_post(
        &client,
        &base,
        &scoped_tok,
        json!({"jsonrpc":"2.0","id":5,"method":"tools/list","params":{}}),
    )
    .await;
    let scoped_names: Vec<String> = list_scoped["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_string))
        .collect();
    assert_eq!(scoped_names, vec!["blender__look".to_string()]);

    let denied_now = rpc_post(
        &client,
        &base,
        &scoped_tok,
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"now","arguments":{}}}),
    )
    .await;
    assert!(denied_now["error"]["message"]
        .as_str()
        .unwrap_or("")
        .contains("无权调用模块"));

    // 8. Hot-reload disabling `blender` removes it immediately from tools/list & calls
    cfg.modules.as_mut().unwrap().custom[0].enabled = false;
    cfg.sync_legacy_flags_from_modules();
    cfg.save(&data_root).unwrap();

    let reload_resp = client
        .post(format!("{base}/_admin/modules/reload"))
        .header("X-UC-Admin-Token", admin_secret)
        .json(&json!({ "force": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(reload_resp.status(), 200);
    let reload_val = reload_resp.json::<Value>().await.unwrap();
    assert_eq!(reload_val["externalStatuses"][0]["status"], "stopped");

    let list_after = rpc_post(
        &client,
        &base,
        &full_tok,
        json!({"jsonrpc":"2.0","id":7,"method":"tools/list","params":{}}),
    )
    .await;
    let after_names: Vec<String> = list_after["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_string))
        .collect();
    assert!(!after_names.contains(&"blender__look".to_string()));

    state.shutdown_external_modules().await;
    gw_handle.abort();
    mock_handle.abort();
}

#[tokio::test]
async fn modular_hub_external_stdio_child_lifecycle_when_node_present() {
    // Skip gracefully if node is not on PATH
    let node_ok = std::process::Command::new("node")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !node_ok {
        return;
    }

    let tmp = TempDir::new().unwrap();
    let data_root = tmp.path().join("data");
    let models_root = tmp.path().join("models");
    std::fs::create_dir_all(&data_root).unwrap();
    std::fs::create_dir_all(&models_root).unwrap();

    let script = r#"
const readline = require('readline');
const rl = readline.createInterface({ input: process.stdin });
rl.on('line', (line) => {
  const s = line.trim();
  if (!s) return;
  const msg = JSON.parse(s);
  if (msg.id === undefined) return;
  if (msg.method === 'initialize') {
    console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: '2024-11-05', capabilities: { tools: {} }, serverInfo: { name: 'stdio-unity', version: '1.0' } } }));
  } else if (msg.method === 'tools/list') {
    console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { tools: [{ name: 'scene_info', description: 'Unity scene', inputSchema: { type: 'object', properties: {} } }] } }));
  } else if (msg.method === 'tools/call') {
    console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { content: [{ type: 'text', text: 'unity-ok:' + msg.params.name }] } }));
  }
});
"#;
    let script_path = tmp.path().join("mock-stdio-mcp.cjs");
    std::fs::write(&script_path, script).unwrap();

    let mut modules = HubModulesConfig::default();
    modules.custom.push(CustomModuleConfig {
        id: "unity".into(),
        name: "Unity MCP".into(),
        enabled: true,
        transport: CustomTransport::Stdio,
        command: Some("node".into()),
        args: vec![script_path.to_string_lossy().to_string()],
        env: BTreeMap::new(),
        cwd: None,
        url: None,
        headers: BTreeMap::new(),
        tool_prefix: None,
        disabled_tools: vec![],
        timeout_ms: 10_000,
        lazy: false,
    });

    let cfg = RemoteGatewayConfig {
        enabled: true,
        bind_host: "127.0.0.1".into(),
        port: 0,
        modules: Some(modules),
        ..RemoteGatewayConfig::default()
    };
    let srv = McpServer::new(
        "remote-std".into(),
        "remote-std".into(),
        "test-host".into(),
        LocalLayout {
            repo_root: tmp.path().to_path_buf(),
            data_root,
            models_root,
        },
        Ports::from_env(),
    );
    let state = RemoteGatewayState::new(srv, cfg);
    state.sync_external_modules(false).await;

    let (_id, tok) = state.generate_bearer_token("stdio-test").unwrap();
    let (gw_addr, gw_handle) = spawn_gateway(state.clone()).await;
    let base = format!("http://{gw_addr}");
    let client = reqwest::Client::new();

    let call_res = rpc_post(
        &client,
        &base,
        &tok,
        json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"unity__scene_info","arguments":{}}}),
    )
    .await;
    assert_eq!(
        call_res["result"]["content"][0]["text"].as_str(),
        Some("unity-ok:scene_info")
    );

    state.shutdown_external_modules().await;
    gw_handle.abort();
}

#[tokio::test]
async fn modular_hub_lazy_folding_and_hub_tools_enforces_all_gates() {
    let tmp = TempDir::new().unwrap();
    let data_root = tmp.path().join("data");
    let models_root = tmp.path().join("models");
    std::fs::create_dir_all(&data_root).unwrap();
    std::fs::create_dir_all(&models_root).unwrap();

    let (mock_addr, mock_handle) = spawn_mock_http_mcp().await;

    let mut modules = HubModulesConfig::default();
    modules.builtins.get_mut(MOD_CONSOLE).unwrap().enabled_tools = vec!["now".into()];
    modules.builtins.get_mut(MOD_MEMORY).unwrap().enabled = false;
    modules.builtins.get_mut(MOD_OFFICE).unwrap().enabled = false;
    {
        let git = modules.builtins.get_mut(MOD_GIT).unwrap();
        git.enabled = true;
        git.read_only = true;
        git.lazy = true; // folded
    }
    modules.custom.push(CustomModuleConfig {
        id: "blender".into(),
        name: "Blender MCP".into(),
        enabled: true,
        transport: CustomTransport::Http,
        command: None,
        args: vec![],
        env: BTreeMap::new(),
        cwd: None,
        url: Some(format!("http://{mock_addr}/mcp")),
        headers: BTreeMap::new(),
        tool_prefix: Some("blender__".into()),
        disabled_tools: vec!["danger_eval".into()],
        timeout_ms: 10_000,
        lazy: true, // folded
    });

    let mut cfg = RemoteGatewayConfig {
        enabled: true,
        bind_host: "127.0.0.1".into(),
        port: 0,
        modules: Some(modules),
        ..RemoteGatewayConfig::default()
    };
    cfg.sync_legacy_flags_from_modules();
    cfg.save(&data_root).unwrap();

    let srv = McpServer::new(
        "remote-hub".into(),
        "remote-hub".into(),
        "test-host".into(),
        LocalLayout {
            repo_root: tmp.path().to_path_buf(),
            data_root: data_root.clone(),
            models_root,
        },
        Ports::from_env(),
    );
    let state = RemoteGatewayState::new(srv, cfg);
    state.sync_external_modules(false).await;

    let (_full_id, full_tok) = state.generate_bearer_token("full-lazy").unwrap();
    let (console_only_id, console_only_tok) = state.generate_bearer_token("console-only").unwrap();
    {
        let mut store = TokenStore::load(&data_root);
        let entry = store
            .bearer_tokens
            .iter_mut()
            .find(|e| e.id == console_only_id)
            .unwrap();
        entry.allowed_modules = vec![MOD_CONSOLE.into()];
        store.save(&data_root).unwrap();
    }

    let (gw_addr, gw_handle) = spawn_gateway(state.clone()).await;
    let base = format!("http://{gw_addr}");
    let client = reqwest::Client::new();

    // 1. tools/list exposes only resident `now` + meta `hub_tools` (folded modules stay out of top-level list)
    let list_full = rpc_post(
        &client,
        &base,
        &full_tok,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}),
    )
    .await;
    let tools_arr = list_full["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools_arr
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(names, vec!["now", "hub_tools"]);
    let hub_desc = tools_arr[1]["description"].as_str().unwrap();
    assert!(hub_desc.contains("uc.git"));
    assert!(hub_desc.contains("blender"));

    // 2. hub_tools(action="list") returns folded tools and NEVER leaks disabled `blender__danger_eval`
    let meta_list = rpc_post(
        &client,
        &base,
        &full_tok,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"hub_tools","arguments":{"action":"list"}}}),
    )
    .await;
    let list_text = meta_list["result"]["content"][0]["text"].as_str().unwrap();
    assert!(list_text.contains("blender__look"));
    assert!(list_text.contains("git_call"));
    assert!(!list_text.contains("danger_eval"));
    assert!(!list_text.contains("office_send"));

    // 3. hub_tools(action="schema") works for allowed folded tool, rejects disabled tool
    let schema_ok = rpc_post(
        &client,
        &base,
        &full_tok,
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"hub_tools","arguments":{"action":"schema","name":"blender__look"}}}),
    )
    .await;
    assert!(schema_ok["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("inputSchema"));

    let schema_denied = rpc_post(
        &client,
        &base,
        &full_tok,
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"hub_tools","arguments":{"action":"schema","name":"blender__danger_eval"}}}),
    )
    .await;
    assert!(schema_denied["error"]["code"].as_i64() == Some(-32602));

    // 4. hub_tools(action="call") routes to external module & still enforces read-only gate on uc.git
    let call_ok = rpc_post(
        &client,
        &base,
        &full_tok,
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"hub_tools","arguments":{"action":"call","name":"blender__look","args":{"angle":"side"}}}}),
    )
    .await;
    assert_eq!(
        call_ok["result"]["content"][0]["text"].as_str(),
        Some("blender:look:side")
    );
    assert_eq!(call_ok["result"]["content"][1], json!({"type":"image","mimeType":"image/png","data":"c3ludGhldGljLWltYWdlLWJsb2Nr"}));
    assert_eq!(call_ok["result"]["content"][2]["text"], "synthetic marker");

    let call_ro_blocked = rpc_post(
        &client,
        &base,
        &full_tok,
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"hub_tools","arguments":{"action":"call","name":"git_call","args":{"op":"push"}}}}),
    )
    .await;
    assert!(call_ro_blocked["error"]["message"]
        .as_str()
        .unwrap_or("")
        .contains("只读模式"));

    // 5. Token restricted to `uc.console` sees NO folded modules -> does NOT see or invoke `hub_tools`
    let list_scoped = rpc_post(
        &client,
        &base,
        &console_only_tok,
        json!({"jsonrpc":"2.0","id":7,"method":"tools/list","params":{}}),
    )
    .await;
    let scoped_names: Vec<&str> = list_scoped["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(scoped_names, vec!["now"]);

    let scoped_meta_denied = rpc_post(
        &client,
        &base,
        &console_only_tok,
        json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"hub_tools","arguments":{"action":"list"}}}),
    )
    .await;
    assert!(scoped_meta_denied["error"]["code"].as_i64() == Some(-32602));

    state.shutdown_external_modules().await;
    gw_handle.abort();
    mock_handle.abort();
}
