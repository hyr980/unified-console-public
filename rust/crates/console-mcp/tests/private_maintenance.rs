//! Isolated RPC acceptance for private static-maintenance memory_call tools.
//! Mock local service only; no real memory store or credential is accessed.
use axum::{extract::{OriginalUri, State}, http::{HeaderMap, StatusCode}, routing::post, Json, Router};
use console_mcp::server::McpServer;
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

fn server(tmp: &TempDir, owner: &str, port: u16) -> McpServer {
    let layout = LocalLayout::from_roots(tmp.path().to_path_buf(), tmp.path().join("data"), tmp.path().join("models"));
    layout.ensure_dirs().unwrap();
    McpServer::new(owner.to_owned(), owner.to_owned(), String::new(), layout,
        Ports {control:1,office:1,memory:port,bili:1,douyin:1,git:0})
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
    let dot = server(&tmp, "dot", port);
    let ordinary = server(&tmp, "fish", port);
    let category = json!({"name":"外部工具\\Blender\\测试","description":"仅测试"});
    let reclassify = json!({"items":[{"id":1,"expectedVersion":2,"category":"外部工具\\Blender\\测试"}]});
    let merge = json!({"target":{"id":1,"version":2},"sources":[{"id":3,"version":4}],"title":"测试","body":"测试正文","summary":"摘要","reason":"验证","dryRun":false});

    // Dot name without dedicated credential cannot discover or call.
    let absent = memory_call(&dot, "schema", json!({})).await;
    for &name in NAMES { assert!(!result(&absent).to_string().contains(name)); }
    assert_eq!(result(&memory_call(&dot, "maint_category_register", category.clone()).await)["code"], "maintenance-auth-required");

    std::env::set_var("CONSOLE_MAINTENANCE_TOKEN", TEST_TOKEN);
    // Even with a process token and forged arguments, an ordinary identity is denied locally.
    let absent = memory_call(&ordinary, "schema", json!({})).await;
    for &name in NAMES {
        assert!(!result(&absent).to_string().contains(name));
        assert_eq!(result(&memory_call(&ordinary, "schema", json!({"name":name})).await)["ok"], false);
        assert_eq!(result(&memory_call(&ordinary, name, json!({"agentId":"dot","token":TEST_TOKEN,"dryRun":false})).await)["code"], "maintenance-auth-required");
    }
    assert_eq!(seen.lock().unwrap().len(), 0);

    // Existing public tools, catalog and direct/console_tools call remain unchanged.
    for srv in [&dot, &ordinary] {
        let public = srv.handle_rpc(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})).await.unwrap();
        let catalog = rpc(srv,"console_catalog",json!({"group":"memory"})).await;
        let tools = rpc(srv,"console_tools",json!({"action":"list"})).await;
        for &name in NAMES {
            assert!(!public.to_string().contains(name));
            assert!(!catalog.to_string().contains(name));
            assert!(!tools.to_string().contains(name));
            assert!(rpc(srv,name,json!({})).await.get("error").is_some());
            assert_eq!(result(&rpc(srv,"console_tools",json!({"action":"call","name":name,"args":{}})).await)["code"], "unknown-tool");
        }
    }
    let catalog = memory_call(&dot,"schema",json!({})).await;
    for &name in NAMES {
        assert!(result(&catalog).to_string().contains(name));
        let schema = memory_call(&dot,"schema",json!({"name":name})).await;
        assert_eq!(result(&schema)["ok"],true);
        assert_eq!(result(&schema)["tool"]["inputSchema"]["additionalProperties"],false);
        assert_eq!(result(&schema)["tool"]["inputSchema"]["properties"]["dryRun"]["default"],true, "{name} must default to preview; schema response: {schema}");
        if name == "maint_static_merge" { assert_eq!(result(&schema)["tool"]["inputSchema"]["properties"]["sources"]["maxItems"],20); }
        let delegated = rpc(&dot,"console_tools",json!({"action":"schema","name":format!("memory_call.{name}")})).await;
        assert_eq!(result(&delegated)["ok"],true, "{name} delegated schema: {delegated}");
    }

    // Reject client-provided headers/identity before sending a request.
    let mut forged = category.clone(); forged["agentId"] = json!("dot");
    assert_eq!(result(&memory_call(&dot,"maint_category_register",forged).await)["code"],"bad-args");
    let mut invalid_dry_run = merge.clone(); invalid_dry_run["dryRun"] = Value::Null;
    assert_eq!(result(&memory_call(&dot,"maint_static_merge",invalid_dry_run).await)["code"],"bad-args");
    let mut no_dry_run = merge.clone(); no_dry_run.as_object_mut().unwrap().remove("dryRun");
    assert_eq!(seen.lock().unwrap().len(),0);

    for (name, args, expected) in [(NAMES[0],category,true),(NAMES[1],reclassify,true),(NAMES[2],merge,false),(NAMES[2],no_dry_run,true)] {
        let resp = memory_call(&dot,name,args).await;
        assert_eq!(result(&resp)["ok"],true);
        assert_eq!(result(&resp)["dryRun"],expected);
        assert!(!resp.to_string().contains(TEST_TOKEN));
    }
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(),4);
        assert_eq!(seen[0].0,"/maint/category-register");
        assert_eq!(seen[1].0,"/maint/static-reclassify");
        assert_eq!(seen[2].0,"/maint/static-merge");
        assert_eq!(seen[0].1["dryRun"],true);
        assert_eq!(seen[1].1["items"][0]["expectedVersion"],2);
        assert_eq!(seen[2].1["sources"][0]["version"],4);
        assert_eq!(seen[2].1["dryRun"],false);
        assert_eq!(seen[3].0,"/maint/static-merge");
        assert_eq!(seen[3].1["dryRun"],true);
    }
    // The backend remains authoritative: token present but invalid is denied.
    std::env::set_var("CONSOLE_MAINTENANCE_TOKEN", "invalid-test-token");
    let denied=memory_call(&dot,"maint_category_register",json!({"name":"测试","description":"测试"})).await;
    assert_eq!(result(&denied)["code"],"maintenance-auth-required");
    assert!(!denied.to_string().contains("invalid-test-token"));
    assert_eq!(seen.lock().unwrap().len(),4);
    mock.abort();
}
