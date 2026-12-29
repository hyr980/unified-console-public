//! 任务 1 第 4 条：测试工作区借绑放行（`purpose="garden"` 绑定指向当前工作区）。
//!
//! 判据（均走真 `handle_rpc` + 假 supervisor/假花园）：
//!   1. 未借绑：普通工作区 tools/list 恰 10 个常驻，无任何 garden_*；
//!   2. 借绑命中（agentId=fish、purpose=garden、workspace=当前工作区）：
//!      tools/list = 10 普通常驻 + garden_presence/read/write（13 个）；
//!      **不**加载 garden_pool_write，memory_call(pool_write) 仍放行（不屏蔽）；
//!   3. 别人的 garden 绑定 / 自己的 office 绑定 / garden 绑定指向别的工作区，都不放行；
//!   4. garden_presence 经独立工具转发为 /v1/write interaction {op:enter|leave}；
//!   5. 借绑下 garden_write(steps) 跨步保序，garden_read 合并查询带 fields。
//!
//! 单函数原因同 garden_tools.rs：环境变量是进程级。

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use console_mcp::server::McpServer;
use console_mcp::tools::{GARDEN_POOL_WRITE, ORDINARY_RESIDENT};
use console_shared::env::{LocalLayout, Ports};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio::net::TcpListener;

#[derive(Default)]
struct FakeControl {
    extensions: Value,
    bindings: Value,
}

type ControlState = Arc<Mutex<FakeControl>>;
type Seen = Arc<Mutex<Vec<(&'static str, Value)>>>;

async fn supervisor_extensions(State(s): State<ControlState>) -> Json<Value> {
    Json(s.lock().unwrap().extensions.clone())
}
async fn supervisor_bindings(State(s): State<ControlState>) -> Json<Value> {
    Json(s.lock().unwrap().bindings.clone())
}
async fn garden_read(State(seen): State<Seen>, Json(body): Json<Value>) -> Json<Value> {
    seen.lock().unwrap().push(("read", body));
    Json(json!({
        "sceneSeq": 5,
        "payload": { "result": "query", "nearby": { "people": [] } }
    }))
}
async fn garden_write(State(seen): State<Seen>, Json(body): Json<Value>) -> Json<Value> {
    seen.lock().unwrap().push(("write", body.clone()));
    Json(json!({
        "replyId": body.get("replyId").cloned().unwrap_or(Value::Null),
        "accepted": [{ "requestId": "x", "what": "interaction" }]
    }))
}

fn install_garden(root: &std::path::Path) -> std::path::PathBuf {
    let ext = root.join("vr-garden");
    std::fs::create_dir_all(&ext).unwrap();
    std::fs::write(
        ext.join("extension.json"),
        r#"{"id":"vr-garden","name":"VR 花园","defaultPort":19390,"workspaceRel":"workspace"}"#,
    )
    .unwrap();
    root.to_path_buf()
}

async fn names(srv: &McpServer) -> Vec<String> {
    let r = srv
        .handle_rpc(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
        .await
        .unwrap();
    r["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

async fn call(srv: &McpServer, name: &str, args: Value) -> Value {
    srv.handle_rpc(&json!({
        "jsonrpc": "2.0", "id": 9, "method": "tools/call",
        "params": { "name": name, "arguments": args }
    }))
    .await
    .unwrap()
}

#[tokio::test]
async fn borrowed_garden_binding_exposes_garden_tools_but_keeps_pool_write() {
    let tmp = TempDir::new().unwrap();

    let ctl_state: ControlState = Arc::new(Mutex::new(FakeControl::default()));
    let l_ctrl = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ctrl_port = l_ctrl.local_addr().unwrap().port();
    {
        let st = ctl_state.clone();
        let app = Router::new()
            .route("/extensions", get(supervisor_extensions))
            .route("/bindings", get(supervisor_bindings))
            .with_state(st);
        tokio::spawn(async move { axum::serve(l_ctrl, app).await.unwrap() });
    }

    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let l_garden = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let garden_port = l_garden.local_addr().unwrap().port();
    {
        let s = seen.clone();
        let app = Router::new()
            .route("/v1/read", post(garden_read))
            .route("/v1/write", post(garden_write))
            .with_state(s);
        tokio::spawn(async move { axum::serve(l_garden, app).await.unwrap() });
    }

    let dead_port = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().port()
    };

    let ext_root = install_garden(&tmp.path().join("extensions"));
    let garden_ws = ext_root.join("vr-garden").join("workspace");
    std::fs::create_dir_all(&garden_ws).unwrap();
    // 测试工作区：名字里没有花园特征片段
    let dev_ws = tmp.path().join("vr-aichat");
    std::fs::create_dir_all(&dev_ws).unwrap();
    let dev_ws_str = dev_ws.to_string_lossy().to_string();

    std::env::set_var("UC_EXTENSIONS_DIR", &ext_root);
    std::env::set_var("CONSOLE_WORKSPACE", &dev_ws);
    std::env::remove_var("GARDEN_PORT");

    {
        let mut st = ctl_state.lock().unwrap();
        st.extensions = json!({
            "ok": true,
            "extensions": [{
                "id": "vr-garden", "installed": true, "running": true, "ready": true,
                "port": garden_port, "defaultPort": 19390,
                "workspacePath": garden_ws.to_string_lossy(),
            }]
        });
        st.bindings = json!({ "ok": true, "bindings": [] });
    }

    let data_root = tmp.path().join("local").join("data");
    let models_root = tmp.path().join("local").join("models");
    let layout = LocalLayout::from_roots(tmp.path().to_path_buf(), data_root.clone(), models_root);
    layout.ensure_dirs().unwrap();
    let ports = Ports {
        control: ctrl_port,
        office: dead_port,
        memory: dead_port,
        media: dead_port,
        git: 0,
    };
    let srv = McpServer::new("fish".into(), "fish".into(), String::new(), layout, ports);

    // ---- 1. 未借绑：普通 10 个 ----
    let n0 = names(&srv).await;
    assert_eq!(n0, ORDINARY_RESIDENT.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert!(!n0.iter().any(|n| n.starts_with("garden_")));

    // ---- 2. 借绑命中 ----
    ctl_state.lock().unwrap().bindings = json!({
        "ok": true,
        "bindings": [{
            "agentId": "fish", "purpose": "garden", "sessionId": "s-g",
            "workspace": dev_ws_str, "host": "127.0.0.1:1", "version": 1
        }]
    });
    let n1 = names(&srv).await;
    for want in ["garden_presence", "garden_read", "garden_write"] {
        assert!(n1.contains(&want.to_string()), "借绑命中应常驻 {want}：{n1:?}");
    }
    assert!(!n1.contains(&GARDEN_POOL_WRITE.to_string()), "借绑不加载 garden_pool_write：{n1:?}");
    assert_eq!(n1.len(), ORDINARY_RESIDENT.len() + 3, "普通常驻工具加 3 个花园工具：{n1:?}");
    for want in ["console_status", "console_whoami", "memory_call", "office_call", "console_tools"] {
        assert!(n1.contains(&want.to_string()), "借绑应保留普通常驻 {want}");
    }
    // 不屏蔽 pool_write：memory_call(pool_write) 不应被拦成 garden-use-garden-pool-write
    let pw = call(&srv, "memory_call", json!({
        "tool": "pool_write",
        "args": { "workspace": dev_ws_str, "kind": "rule", "body": "x" }
    }))
    .await;
    assert_ne!(
        pw["result"]["structuredContent"]["code"], "garden-use-garden-pool-write",
        "借绑不能屏蔽普通 pool_write：{pw}"
    );
    // garden_pool_write 在借绑下不是可调用工具
    let gpw = call(&srv, GARDEN_POOL_WRITE, json!({ "workspace": dev_ws_str, "kind": "rule", "body": "x" })).await;
    assert!(gpw.get("error").is_some(), "借绑下 garden_pool_write 不该是一等工具：{gpw}");

    // ---- 3a. 别人的 garden 绑定不生效 ----
    ctl_state.lock().unwrap().bindings = json!({
        "ok": true,
        "bindings": [{ "agentId": "codex", "purpose": "garden", "sessionId": "s", "workspace": dev_ws_str }]
    });
    let n2 = names(&srv).await;
    assert_eq!(n2.len(), ORDINARY_RESIDENT.len(), "别人的绑定不该放行我：{n2:?}");

    // ---- 3b. 自己的 office 绑定不生效 ----
    ctl_state.lock().unwrap().bindings = json!({
        "ok": true,
        "bindings": [{ "agentId": "fish", "purpose": "office", "sessionId": "s", "workspace": dev_ws_str }]
    });
    assert_eq!(names(&srv).await.len(), console_mcp::tools::ORDINARY_RESIDENT.len(), "office 绑定不是花园借绑");

    // ---- 3c. 指向别的工作区的 garden 绑定不生效 ----
    ctl_state.lock().unwrap().bindings = json!({
        "ok": true,
        "bindings": [{ "agentId": "fish", "purpose": "garden", "sessionId": "s", "workspace": "/some/other/ws" }]
    });
    assert_eq!(names(&srv).await.len(), console_mcp::tools::ORDINARY_RESIDENT.len(), "别的工作区的 garden 绑定不该放行当前工作区");

    // ---- 4. 借绑命中下：garden_presence / garden_write steps / garden_read 转发 ----
    ctl_state.lock().unwrap().bindings = json!({
        "ok": true,
        "bindings": [{ "agentId": "fish", "purpose": "garden", "sessionId": "s-g", "workspace": dev_ws_str }]
    });
    seen.lock().unwrap().clear();
    let ent = call(&srv, "garden_presence", json!({ "action": "enter", "requestId": "p-1" })).await;
    let esc = &ent["result"]["structuredContent"];
    assert_eq!(esc["ok"], true, "garden_presence(enter) 应成功：{esc}");
    assert_eq!(esc["requestId"], "p-1");
    assert_eq!(esc["presence"], "enter");
    let leave = call(&srv, "garden_presence", json!({ "action": "leave" })).await;
    assert_eq!(leave["result"]["structuredContent"]["ok"], true);
    assert!(!leave["result"]["structuredContent"]["requestId"].as_str().unwrap_or("").is_empty(), "自动生成 requestId");
    let badp = call(&srv, "garden_presence", json!({ "action": "dance" })).await;
    assert_eq!(badp["result"]["structuredContent"]["code"], "bad-args");
    {
        let got = seen.lock().unwrap();
        let writes: Vec<&Value> = got.iter().filter(|(k, _)| *k == "write").map(|(_, b)| b).collect();
        assert_eq!(writes.len(), 2, "两次合法 presence 各发一条写请求");
        assert_eq!(writes[0]["characterId"], "fish");
        assert_eq!(writes[0]["interaction"], json!({ "op": "enter" }), "enter → interaction.op=enter");
        assert_eq!(writes[1]["interaction"], json!({ "op": "leave" }));
        assert!(writes[0].get("steps").is_none(), "presence 走旧式单动作写请求");
    }

    seen.lock().unwrap().clear();
    let w = call(&srv, "garden_write", json!({
        "requestId": "st-1",
        "steps": [
            { "text": "大家好", "expression": "开心" },
            { "motion": "抬起右手挥手" },
            { "moveTo": { "x": 1.0, "y": 0.0, "z": 2.0 } },
            { "lookAt": "codex" }
        ]
    }))
    .await;
    assert_eq!(w["result"]["structuredContent"]["ok"], true, "{w}");
    {
        let got = seen.lock().unwrap();
        let body = &got.iter().find(|(k, _)| *k == "write").unwrap().1;
        let steps = body["steps"].as_array().unwrap();
        assert_eq!(steps.len(), 4);
        let reqs: Vec<&str> = steps.iter().map(|s| s["requestId"].as_str().unwrap()).collect();
        assert_eq!(reqs, vec!["st-1", "st-1::step1", "st-1::step2", "st-1::step3"], "跨步保序且指令键不撞");
        assert_eq!(steps[0]["speech"]["text"], "大家好");
        assert_eq!(steps[0]["expression"], "开心");
        assert_eq!(steps[1]["motion"]["prompt"], "抬起右手挥手");
        assert_eq!(steps[2]["moveTo"], json!({ "x": 1.0, "y": 0.0, "z": 2.0 }));
        assert_eq!(steps[3]["lookAt"], "codex");
    }

    seen.lock().unwrap().clear();
    let r = call(&srv, "garden_read", json!({ "fields": ["nearby", "seats"], "radiusM": 6.0, "historyLimit": 4 })).await;
    assert_eq!(r["result"]["structuredContent"]["ok"], true, "{r}");
    {
        let got = seen.lock().unwrap();
        let body = &got.iter().find(|(k, _)| *k == "read").unwrap().1;
        assert_eq!(body["query"]["kind"], "query");
        assert_eq!(body["query"]["fields"], json!(["nearby", "seats"]));
        assert_eq!(body["query"]["radiusM"], 6.0);
        assert_eq!(body["query"]["historyLimit"], 4);
    }
    // 默认（不传 fields）也走 kind=query 且不带 fields ⇒ 花园返回默认全套文本现场
    seen.lock().unwrap().clear();
    let r = call(&srv, "garden_read", json!({})).await;
    assert_eq!(r["result"]["structuredContent"]["ok"], true);
    {
        let got = seen.lock().unwrap();
        let body = &got.iter().find(|(k, _)| *k == "read").unwrap().1;
        assert_eq!(body["query"], json!({ "kind": "query" }), "不传 fields：kind=query 不带 fields（默认全套）");
    }

    // console_tools(action=schema) 在借绑下要能查到 garden_pool_write（不常驻 ≠ 不存在）——
    // 但借绑不应暴露它为一等工具；schema 查询按 is_known_tool_gated 收口，所以应为 unknown-tool。
    let sch = call(&srv, "console_tools", json!({ "action": "schema", "name": "garden_presence" })).await;
    assert_eq!(sch["result"]["structuredContent"]["resident"], true);
}
