//! Office v2 & MCP Schema 隔离验收测试：
//! - 验证常驻 12 工具、`office_call` 纯 Office v2 单轨入口、旧版 v1 工具彻底移除；
//! - 验证 `office_call(tool="schema")` 与 `console_tools(action="schema", name="office_call.<x>")` 全部一致；
//! - 验证 `memory_call(tool="schema")` 返回的全部 shortcuts & extendedTools（含 7 个折叠扩展记忆工具）
//!   经 `memory_call(tool="schema", args={name})` 和 `console_tools(action="schema", name="memory_call.<x>")` 均返回完整 schema；
//! - 验证 `console_bind_session(purpose="office")` 与 `office_call(tool="bind_session")` 全链路自绑与 CAS 交接。

use console_mcp::server::McpServer;
use console_mcp::tools::ORDINARY_RESIDENT;
use console_office::bridge::OfficeBridge;
use console_office::data::OfficeDataLayer;
use console_office::http_api::build_router as build_office;
use console_shared::env::{LocalLayout, Ports};
use console_shared::store::ControlStore;
use console_supervisor::server::{build_router as build_supervisor, SupervisorState};
use serde_json::{json, Value};
use std::sync::OnceLock;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::Mutex as AsyncMutex;

fn env_lock() -> &'static AsyncMutex<()> {
    static LOCK: OnceLock<AsyncMutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| AsyncMutex::new(()))
}

#[tokio::test]
async fn office_v2_only_schemas_bind_session_and_memory_extended_schemas() {
    let _lock = env_lock().lock().await;
    let tmp = TempDir::new().unwrap();
    let empty_ext = tmp.path().join("no-ext");
    std::fs::create_dir_all(&empty_ext).unwrap();
    let ws_dir = tmp.path().join("ws-office");
    std::fs::create_dir_all(&ws_dir).unwrap();
    std::env::set_var("UC_EXTENSIONS_DIR", &empty_ext);
    std::env::set_var("CONSOLE_WORKSPACE", &ws_dir);

    let data_root = tmp.path().join("local").join("data");
    let models_root = tmp.path().join("local").join("models");
    let layout = LocalLayout::from_roots(tmp.path().to_path_buf(), data_root.clone(), models_root);
    layout.ensure_dirs().unwrap();

    let l_ctrl = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l_off = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ports = Ports {
        control: l_ctrl.local_addr().unwrap().port(),
        office: l_off.local_addr().unwrap().port(),
        memory: 0,
        media: 0,
        git: 0,
    };

    let sup_state = SupervisorState::new(layout.clone(), ports, None);
    let token = sup_state.internal_token.clone();
    tokio::spawn(async move {
        axum::serve(l_ctrl, build_supervisor(sup_state)).await.unwrap();
    });

    let off_dl = OfficeDataLayer::new(data_root.join("office"), data_root.clone());
    let off_bridge = OfficeBridge::new(off_dl, token.clone(), String::new(), 1500);
    tokio::spawn(async move {
        axum::serve(l_off, build_office(off_bridge, ports.office))
            .await
            .unwrap();
    });

    let store = ControlStore::new(&data_root);
    let ws_str = ws_dir.to_string_lossy().to_string();
    for id in ["alice", "charlie"] {
        store
            .upsert_agent(id, Some(id), Some("test-model"), None, None, None, None, None)
            .unwrap();
    }
    store
        .register_session("charlie", "sess-charlie-1", Some(&ws_str), None)
        .unwrap();
    store
        .register_session("charlie", "sess-charlie-2", Some(&ws_str), None)
        .unwrap();

    let mcp_charlie = McpServer::new(
        "charlie".into(),
        "charlie".into(),
        String::new(),
        layout.clone(),
        ports,
    );

    // 1. 常驻工具表仍为精确 12 项；office_call 为纯粹 Office v2 单轨入口
    let list_res = mcp_charlie
        .handle_rpc(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
        .await
        .unwrap();
    let tools = list_res["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ORDINARY_RESIDENT);
    let oc = tools.iter().find(|t| t["name"] == "office_call").unwrap();
    let oc_desc = oc["description"].as_str().unwrap();
    assert!(!oc_desc.contains("office_tools"), "office_call 不应再提已删的 office_tools：{oc_desc}");
    assert!(oc_desc.contains("bind_session"));
    assert!(oc["inputSchema"]["properties"].get("to").is_none());
    assert!(oc["inputSchema"]["properties"].get("text").is_none());

    // 2. 纯旧版 v1 办公室工具彻底移除（不可直接调用，也不经 console_tools 放行）
    for removed in ["office_tools", "office_send", "office_members", "office_send_image"] {
        let direct = mcp_charlie.dispatch_tool(removed, &json!({})).await;
        assert!(direct.is_err(), "旧版工具 {removed} 应已移除：{direct:?}");
        let via_ct = mcp_charlie
            .dispatch_tool("console_tools", &json!({ "action": "schema", "name": removed }))
            .await;
        assert!(via_ct.is_err(), "console_tools(schema) 不应再识别旧工具 {removed}：{via_ct:?}");
    }

    // 3. office_call(tool="schema") 与 console_tools(schema, office_call.<x>) 全部一致且含 bind_session
    let off_schema_list = mcp_charlie
        .dispatch_tool("office_call", &json!({ "tool": "schema", "args": {} }))
        .await
        .unwrap();
    assert_eq!(off_schema_list["ok"], true);
    assert_eq!(off_schema_list["layer"], "office-v2");
    let v2_tools = off_schema_list["v2Tools"].as_array().unwrap();
    assert!(v2_tools.iter().any(|t| t["tool"] == "bind_session"));
    for item in v2_tools {
        let sub = item["tool"].as_str().unwrap();
        let by_oc = mcp_charlie
            .dispatch_tool("office_call", &json!({ "tool": "schema", "args": { "name": sub } }))
            .await
            .unwrap();
        assert_eq!(by_oc["ok"], true, "office_call schema {sub} failed: {by_oc}");
        assert_eq!(by_oc["layer"], "office-v2");
        let by_ct = mcp_charlie
            .dispatch_tool(
                "console_tools",
                &json!({ "action": "schema", "name": format!("office_call.{sub}") }),
            )
            .await
            .unwrap();
        assert_eq!(by_ct["ok"], true, "console_tools schema office_call.{sub} failed: {by_ct}");
    }

    // 4. 遍历 memory_call(tool="schema") 返回的全部 shortcuts 和 extendedTools，
    //    逐项验证 memory_call(schema) 与 console_tools(schema, memory_call.<x>) 均成功
    let mem_schema_list = mcp_charlie
        .dispatch_tool("memory_call", &json!({ "tool": "schema", "args": {} }))
        .await
        .unwrap();
    assert_eq!(mem_schema_list["ok"], true);
    let mut mem_sub_names: Vec<String> = Vec::new();
    for arr_key in ["shortcuts", "extendedTools"] {
        for entry in mem_schema_list[arr_key].as_array().unwrap() {
            mem_sub_names.push(entry["name"].as_str().unwrap().to_string());
        }
    }
    for must_have in [
        "memory_list",
        "memory_edit",
        "memory_budget",
        "pool_search",
        "pool_write",
        "feel",
        "console_switch_session",
        "transcript_search",
        "transcript_context",
        "episodic_draft",
    ] {
        assert!(
            mem_sub_names.iter().any(|n| n == must_have),
            "memory_call(schema) 漏列 {must_have}: {mem_sub_names:?}"
        );
    }
    for sub in &mem_sub_names {
        let by_mc = mcp_charlie
            .dispatch_tool("memory_call", &json!({ "tool": "schema", "args": { "name": sub } }))
            .await
            .unwrap();
        assert_eq!(by_mc["ok"], true, "memory_call schema {sub} failed: {by_mc}");
        assert!(by_mc["tool"]["inputSchema"]["properties"].is_object(), "{sub} 缺 properties: {by_mc}");

        let by_ct = mcp_charlie
            .dispatch_tool(
                "console_tools",
                &json!({ "action": "schema", "name": format!("memory_call.{sub}") }),
            )
            .await
            .unwrap();
        assert_eq!(
            by_ct["ok"], true,
            "console_tools schema memory_call.{sub} failed: {by_ct}"
        );
        assert!(by_ct["tool"]["inputSchema"]["properties"].is_object(), "{sub} 缺 properties: {by_ct}");
    }

    // 5. console_bind_session(purpose="office") 打通 Office v2 房间槽位（空槽绑定 + 防误抢 + 显式交接）
    let resolved = mcp_charlie
        .dispatch_tool(
            "office_call",
            &json!({ "tool": "resolve_workspace", "args": { "path": &ws_str, "create": true } }),
        )
        .await
        .unwrap();
    assert_eq!(resolved["ok"], true, "{resolved}");
    let room_id = resolved["room"]["id"].as_str().unwrap().to_string();

    // 空槽直接用 console_bind_session(purpose="office") 按 workspace 绑定
    let bind1 = mcp_charlie
        .dispatch_tool(
            "console_bind_session",
            &json!({
                "purpose": "office",
                "sessionId": "sess-charlie-1",
                "workspace": &ws_str
            }),
        )
        .await
        .unwrap();
    assert_eq!(bind1["ok"], true, "{bind1}");
    assert_eq!(bind1["roomId"], room_id);
    assert_eq!(bind1["member"]["active_session_id"], "sess-charlie-1");

    // 未传 expectedOldSession 直接换新会话必须被 409 拦截
    let hijack = mcp_charlie
        .dispatch_tool(
            "console_bind_session",
            &json!({
                "purpose": "office",
                "sessionId": "sess-charlie-2",
                "roomId": &room_id
            }),
        )
        .await
        .unwrap();
    assert_eq!(hijack["ok"], false, "未传 expectedOldSession 不得覆盖活跃槽位：{hijack}");
    assert_eq!(hijack["httpStatus"], 409, "{hijack}");

    // 显式传 expectedOldSession 原子交接到 sess-charlie-2
    let handover = mcp_charlie
        .dispatch_tool(
            "console_bind_session",
            &json!({
                "purpose": "office",
                "sessionId": "sess-charlie-2",
                "roomId": &room_id,
                "expectedOldSession": "sess-charlie-1"
            }),
        )
        .await
        .unwrap();
    assert_eq!(handover["ok"], true, "{handover}");
    assert_eq!(handover["member"]["active_session_id"], "sess-charlie-2");

    // 交接后可直接用新会话在房间发消息并精确读回
    let sent = mcp_charlie
        .dispatch_tool(
            "office_call",
            &json!({
                "tool": "send",
                "args": {
                    "roomId": &room_id,
                    "sessionId": "sess-charlie-2",
                    "body": "v2 单轨验收消息",
                    "mentions": [],
                    "replyPolicy": "none"
                }
            }),
        )
        .await
        .unwrap();
    assert_eq!(sent["ok"], true, "{sent}");
    let msg_id = sent["message"]["id"].as_str().unwrap();
    let read_back: Value = mcp_charlie
        .dispatch_tool("office_call", &json!({ "tool": "read_message", "args": { "msgId": msg_id } }))
        .await
        .unwrap();
    assert_eq!(read_back["ok"], true, "{read_back}");
    assert_eq!(read_back["message"]["body"], "v2 单轨验收消息");
}
