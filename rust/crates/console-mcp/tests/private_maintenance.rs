//! Isolated RPC acceptance for static-maintenance tools on Maintenance profile
//! and strict removal from Standard MCP.
//! Mock local service only; no real memory store or credential is accessed.
use axum::{extract::{OriginalUri, State}, http::{HeaderMap, StatusCode}, routing::post, Json, Router};
use console_mcp::server::{McpProfile, McpServer};
use console_shared::env::{LocalLayout, Ports};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio::net::TcpListener;

const TEST_TOKEN: &str = "isolated-static-maintenance-test";
const NAMES: &[&str] = &["maint_category_register", "maint_static_reclassify", "maint_static_merge"];

type Seen = Arc<Mutex<Vec<(String, Value)>>>;

struct EnvGuard {
    token: Option<std::ffi::OsString>,
    extensions: Option<std::ffi::OsString>,
}
impl EnvGuard {
    fn capture() -> Self {
        Self { token: std::env::var_os("CONSOLE_MAINTENANCE_TOKEN"), extensions: std::env::var_os("UC_EXTENSIONS_DIR") }
    }
}
impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, value) in [("CONSOLE_MAINTENANCE_TOKEN", &self.token), ("UC_EXTENSIONS_DIR", &self.extensions)] {
            match value { Some(value) => std::env::set_var(key, value), None => std::env::remove_var(key) }
        }
    }
}

async fn mock_maint(State(seen): State<Seen>, OriginalUri(uri): OriginalUri, headers: HeaderMap, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
    let valid = headers.get("x-mem3-agent").and_then(|v| v.to_str().ok()) == Some("dot")
        && headers.get("x-console-maintenance-token").and_then(|v| v.to_str().ok()) == Some(TEST_TOKEN)
        && headers.get("x-console-internal").is_none();
    if !valid {
        return (StatusCode::FORBIDDEN, Json(json!({"ok":false,"code":"maintenance-auth-required"})));
    }
    seen.lock().unwrap().push((uri.path().to_owned(), body.clone()));
    (StatusCode::OK, Json(json!({"ok":true,"dryRun":body["dryRun"]})))
}

fn server(tmp: &TempDir, owner: &str, port: u16, profile: McpProfile) -> McpServer {
    let layout = LocalLayout::from_roots(tmp.path().to_path_buf(), tmp.path().join("data"), tmp.path().join("models"));
    layout.ensure_dirs().unwrap();
    McpServer::new(owner.to_owned(), owner.to_owned(), String::new(), layout,
        Ports {control:1,office:1,memory:port,bili:1,douyin:1,git:0}).with_profile(profile)
}
async fn rpc(server: &McpServer, name: &str, args: Value) -> Value {
    server.handle_rpc(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}})).await.unwrap()
}
fn result(resp: &Value) -> &Value { &resp["result"]["structuredContent"] }
async fn memory_call(server: &McpServer, tool: &str, args: Value) -> Value {
    rpc(server, "memory_call", json!({"tool":tool,"args":args})).await
}

#[tokio::test]
async fn static_maintenance_private_rpc_discovery_auth_and_routes() {
    let _env = EnvGuard::capture();
    let tmp = TempDir::new().unwrap();
    let ext = tmp.path().join("empty_extensions");
    std::fs::create_dir(&ext).unwrap();
    std::env::set_var("UC_EXTENSIONS_DIR", ext);
    std::env::remove_var("CONSOLE_MAINTENANCE_TOKEN");
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route("/maint/category-register", post(mock_maint))
        .route("/maint/static-reclassify", post(mock_maint))
        .route("/maint/static-merge", post(mock_maint))
        .with_state(seen.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mock = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dot_std = server(&tmp, "dot", port, McpProfile::Standard);
    let ordinary_std = server(&tmp, "fish", port, McpProfile::Standard);
    let dot_maint = server(&tmp, "dot", port, McpProfile::Maintenance);
    let category = json!({"name":"外部工具\\Blender\\测试","description":"仅测试"});
    let reclassify = json!({"items":[{"id":1,"expectedVersion":2,"category":"外部工具\\Blender\\测试"}]});
    let merge = json!({"target":{"id":1,"version":2},"sources":[{"id":3,"version":4}],"title":"测试","body":"测试正文","summary":"摘要","reason":"验证","dryRun":false});

    // Maintenance profile without token cannot discover or call static tools.
    let list_no_tok = dot_maint.handle_rpc(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})).await.unwrap();
    for &name in NAMES {
        assert!(!list_no_tok.to_string().contains(name));
        assert_eq!(rpc(&dot_maint, name, category.clone()).await["error"]["code"], -32602);
    }

    std::env::set_var("CONSOLE_MAINTENANCE_TOKEN", TEST_TOKEN);

    // Standard MCP (even as dot with token) completely denies all maintenance discovery & calls.
    for srv in [&dot_std, &ordinary_std] {
        let public = srv.handle_rpc(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})).await.unwrap();
        let catalog = rpc(srv, "console_catalog", json!({"group":"memory"})).await;
        let tools = rpc(srv, "console_tools", json!({"action":"list"})).await;
        let mem_schema = memory_call(srv, "schema", json!({})).await;
        for &name in NAMES.iter().chain(["maint_status", "maint_claim", "maint_apply"].iter()) {
            assert!(!public.to_string().contains(name));
            assert!(!catalog.to_string().contains(name));
            assert!(!tools.to_string().contains(name));
            assert!(!result(&mem_schema).to_string().contains(name));
            assert!(rpc(srv, name, json!({})).await.get("error").is_some());
            assert_eq!(result(&memory_call(srv, name, json!({})).await)["code"], "maintenance-profile-required");
        }
    }
    assert_eq!(seen.lock().unwrap().len(), 0);

    // Maintenance profile with token exposes all 3 static tools and routes directly to backend.
    let maint_list = dot_maint.handle_rpc(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})).await.unwrap();
    let tools_arr = maint_list["result"]["tools"].as_array().unwrap();
    for &name in NAMES {
        let def = tools_arr.iter().find(|t| t["name"] == name).expect("missing static tool in maint profile");
        assert_eq!(def["inputSchema"]["additionalProperties"], false);
        assert_eq!(def["inputSchema"]["properties"]["dryRun"]["default"], true);
        if name == "maint_static_merge" {
            assert_eq!(def["inputSchema"]["properties"]["sources"]["maxItems"], 20);
        }
    }

    // Missing dryRun defaults to preview (true); explicit false is forwarded.
    assert_eq!(result(&rpc(&dot_maint, "maint_category_register", category).await)["dryRun"], true);
    assert_eq!(result(&rpc(&dot_maint, "maint_static_reclassify", reclassify).await)["dryRun"], true);
    assert_eq!(result(&rpc(&dot_maint, "maint_static_merge", merge).await)["dryRun"], false);
    assert_eq!(seen.lock().unwrap().len(), 3);

    // Wrong identity on Maintenance profile is rejected by backend (403 -> maintenance-auth-required).
    let wrong_maint = server(&tmp, "fish", port, McpProfile::Maintenance);
    assert_eq!(
        result(&rpc(&wrong_maint, "maint_category_register", json!({"name":"测试\\X","description":"x"})).await)["code"],
        "maintenance-auth-required"
    );

    mock.abort();
}
