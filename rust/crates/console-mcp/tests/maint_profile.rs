use axum::{
    extract::State,
    http::HeaderMap,
    routing::{get, post},
    Json, Router,
};
use console_mcp::server::{McpProfile, McpServer};
use console_mcp::tools::MAINT_PROFILE_BASE_TOOLS;
use console_shared::env::{LocalLayout, Ports};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, OnceLock};

fn env_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

struct EnvGuard {
    key: &'static str,
    prev: Option<String>,
}

impl EnvGuard {
    fn set(key: &'static str, val: Option<&str>) -> Self {
        let prev = std::env::var(key).ok();
        match val {
            Some(v) => std::env::set_var(key, v),
            None => std::env::remove_var(key),
        }
        Self { key, prev }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => std::env::set_var(self.key, v),
            None => std::env::remove_var(self.key),
        }
    }
}

fn make_server(agent_id: &str, mem_port: u16, profile: McpProfile) -> (tempfile::TempDir, McpServer) {
    let dir = tempfile::tempdir().unwrap();
    let layout = LocalLayout {
        repo_root: dir.path().to_path_buf(),
        data_root: dir.path().join("data"),
        models_root: dir.path().join("models"),
    };
    let ports = Ports {
        control: 1,
        office: 1,
        memory: mem_port,
        bili: 1,
        douyin: 1,
        git: 1,
    };
    let srv = McpServer::new(
        agent_id.to_string(),
        agent_id.to_string(),
        "test-host".to_string(),
        layout,
        ports,
    )
    .with_profile(profile);
    (dir, srv)
}

#[tokio::test]
async fn maint_profile_lists_slim_tools_and_blocks_non_maint_calls() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let _tok = EnvGuard::set("CONSOLE_MAINTENANCE_TOKEN", None);

    let (_dir, srv) = make_server("fish", 1, McpProfile::Maintenance);

    // initialize identifies as unified-console-maint
    let init = srv
        .handle_rpc(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}))
        .await
        .unwrap();
    assert_eq!(init["result"]["serverInfo"]["name"], "unified-console-maint");

    // Without token: exactly the 7 base maintenance tools
    let list = srv
        .handle_rpc(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}))
        .await
        .unwrap();
    let names: Vec<String> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            assert!(t.get("inputSchema").is_some(), "missing inputSchema: {t}");
            t["name"].as_str().unwrap().to_string()
        })
        .collect();
    let expected: Vec<String> = MAINT_PROFILE_BASE_TOOLS.iter().map(|s| s.to_string()).collect();
    assert_eq!(names, expected);

    // Non-maintenance tools must be hard-rejected with -32602
    for forbidden in [
        "office_call",
        "git_call",
        "bili_call",
        "douyin_call",
        "memory_write",
        "console_tools",
        "console_bind_session",
        "maint_category_register",
    ] {
        let resp = srv
            .handle_rpc(&json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": forbidden, "arguments": {} }
            }))
            .await
            .unwrap();
        assert_eq!(
            resp["error"]["code"], -32602,
            "expected -32602 for forbidden tool {forbidden}, got {resp}"
        );
    }
}

#[tokio::test]
async fn maint_profile_with_token_exposes_static_tools_and_forwards_headers() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let _tok = EnvGuard::set("CONSOLE_MAINTENANCE_TOKEN", Some("test-maint-token-0123456789abcdef"));

    #[derive(Clone, Default)]
    struct Captured {
        last_token: Arc<Mutex<String>>,
        last_agent: Arc<Mutex<String>>,
    }

    let cap = Captured::default();
    let app = Router::new()
        .route(
            "/maint/status",
            get(|State(c): State<Captured>, headers: HeaderMap| async move {
                *c.last_token.lock().unwrap() = headers
                    .get("x-console-maintenance-token")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                *c.last_agent.lock().unwrap() = headers
                    .get("x-mem3-agent")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                Json(json!({"ok": true, "anyWorkDue": false}))
            }),
        )
        .route(
            "/maint/category-register",
            post(|State(c): State<Captured>, headers: HeaderMap, Json(body): Json<Value>| async move {
                *c.last_token.lock().unwrap() = headers
                    .get("x-console-maintenance-token")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                *c.last_agent.lock().unwrap() = headers
                    .get("x-mem3-agent")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                Json(json!({"ok": true, "wouldCreate": true, "dryRun": body["dryRun"]}))
            }),
        )
        .with_state(cap.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server_task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    // Any configured maintainer agent_id (e.g. "fish") works in Maintenance profile
    let (_dir, srv) = make_server("fish", port, McpProfile::Maintenance);

    let list = srv
        .handle_rpc(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}))
        .await
        .unwrap();
    let names: Vec<String> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(names.len(), MAINT_PROFILE_BASE_TOOLS.len() + 3);
    assert!(names.contains(&"maint_category_register".to_string()));
    assert!(names.contains(&"maint_static_reclassify".to_string()));
    assert!(names.contains(&"maint_static_merge".to_string()));

    // Call maint_status directly
    let status_res = srv
        .handle_rpc(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "maint_status", "arguments": {} }
        }))
        .await
        .unwrap();
    assert_eq!(status_res["result"]["structuredContent"]["ok"], true);
    assert_eq!(*cap.last_agent.lock().unwrap(), "fish");
    assert_eq!(*cap.last_token.lock().unwrap(), "test-maint-token-0123456789abcdef");

    // Call maint_category_register directly (missing dryRun defaults to true)
    let reg_res = srv
        .handle_rpc(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "maint_category_register",
                "arguments": { "name": "测试\\示例", "description": "示例类目" }
            }
        }))
        .await
        .unwrap();
    assert_eq!(reg_res["result"]["structuredContent"]["ok"], true);
    assert_eq!(reg_res["result"]["structuredContent"]["dryRun"], true);

    server_task.abort();
}
