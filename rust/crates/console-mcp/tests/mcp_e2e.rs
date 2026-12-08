use console_bili::http_api::{build_router as build_bili, BiliState};
use console_douyin::http_api::{build_router as build_douyin, DouyinState};
use console_mcp::server::McpServer;
use console_mcp::tools::VISIBLE_CORE_ORDER;
use console_memory::db::MemoryPaths;
use console_memory::http_api::{build_router as build_memory, MemoryState};
use console_office::bridge::OfficeBridge;
use console_office::data::OfficeDataLayer;
use console_office::http_api::build_router as build_office;
use console_shared::env::{LocalLayout, Ports};
use console_supervisor::server::{build_router as build_supervisor, SupervisorState};
use serde_json::json;
use tempfile::TempDir;
use tokio::net::TcpListener;

#[tokio::test]
async fn mcp_fixed_prompt_cache_prefix_compat_errors_catalog_and_full_stack_e2e() {
    let tmp = TempDir::new().unwrap();
    let data_root = tmp.path().join("local").join("data");
    let models_root = tmp.path().join("local").join("models");
    let layout = LocalLayout::from_roots(tmp.path().to_path_buf(), data_root.clone(), models_root);
    layout.ensure_dirs().unwrap();

    let l_ctrl = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l_off = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l_mem = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l_bili = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l_dy = TcpListener::bind("127.0.0.1:0").await.unwrap();

    let ports = Ports {
        control: l_ctrl.local_addr().unwrap().port(),
        office: l_off.local_addr().unwrap().port(),
        memory: l_mem.local_addr().unwrap().port(),
        bili: l_bili.local_addr().unwrap().port(),
        douyin: l_dy.local_addr().unwrap().port(),
    };

    let sup_state = SupervisorState::new(layout.clone(), ports, None);
    let token = sup_state.internal_token.clone();
    tokio::spawn(async move { axum::serve(l_ctrl, build_supervisor(sup_state)).await.unwrap(); });

    let off_dl = OfficeDataLayer::new(data_root.join("office"), data_root.clone());
    let off_bridge = OfficeBridge::new(off_dl, token.clone(), String::new(), 2000);
    tokio::spawn(async move { axum::serve(l_off, build_office(off_bridge, ports.office)).await.unwrap(); });

    let mem_paths = MemoryPaths::new(data_root.join("memory"), data_root.clone());
    let mut mem_state = MemoryState::open(mem_paths.clone()).unwrap();
    mem_state.internal_token_env = token.clone();
    tokio::spawn(async move { axum::serve(l_mem, build_memory(mem_state)).await.unwrap(); });

    let bili_state = BiliState::new(
        data_root.join("bili"),
        data_root.clone(),
        format!("http://127.0.0.1:{}", ports.office),
    );
    tokio::spawn(async move { axum::serve(l_bili, build_bili(bili_state)).await.unwrap(); });

    let mut dy_state = DouyinState::new(data_root.join("douyin"), data_root.clone());
    dy_state.internal_token_env = token;
    tokio::spawn(async move { axum::serve(l_dy, build_douyin(dy_state)).await.unwrap(); });

    let mcp_fish = McpServer::new("fish".into(), "fish".into(), String::new(), layout.clone(), ports);

    // 1. Exact fixed 16-tool prefix & byte stability
    let list1 = mcp_fish.handle_rpc(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })).await.unwrap();
    let tools1 = list1["result"]["tools"].as_array().unwrap();
    let names1: Vec<&str> = tools1.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names1, VISIBLE_CORE_ORDER);

    // 2. Unknown tool returns JSON-RPC error -32602 (matching control/mcp.mjs:2047)
    let unk = mcp_fish
        .handle_rpc(&json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "tools/call",
            "params": { "name": "nonexistent_tool", "arguments": {} }
        }))
        .await
        .unwrap();
    assert_eq!(unk["error"]["code"], -32602);

    // 3. console_catalog({ group: "memory" }) returns structured {name, what, args} + what/note, and does NOT mutate tools/list
    let cat = mcp_fish
        .handle_rpc(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "console_catalog", "arguments": { "group": "memory" } }
        }))
        .await
        .unwrap();
    let cat_sc = &cat["result"]["structuredContent"];
    assert!(cat_sc["what"].is_string());
    assert!(cat_sc["note"].is_string());
    let mem_tools = cat_sc["tools"].as_array().unwrap();
    assert!(mem_tools.iter().any(|t| t["name"] == "pool_write" && t["args"].as_str().unwrap().contains("workspace")));

    let list2 = mcp_fish.handle_rpc(&json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" })).await.unwrap();
    assert_eq!(
        serde_json::to_string(&list1["result"]).unwrap(),
        serde_json::to_string(&list2["result"]).unwrap(),
    );

    // 4. bili_ops & douyin_ops include `args` and `hint`
    let bops = mcp_fish.dispatch_tool("bili_ops", &json!({})).await.unwrap();
    assert!(bops["hint"].is_string());
    assert!(bops["ops"].as_array().unwrap().iter().any(|o| o["op"] == "search" && o["args"].as_str().unwrap().contains("keyword")));
    let dops = mcp_fish.dispatch_tool("douyin_ops", &json!({})).await.unwrap();
    assert!(dops["hint"].is_string());
    assert!(dops["ops"].as_array().unwrap().iter().any(|o| o["op"] == "search_video" && o["args"].as_str().unwrap().contains("keyword")));

    // 5. Invalid agentId on open_account writes ZERO bytes
    let mcp_invalid = McpServer::new("bad id".into(), "bad id".into(), "codex.exe".into(), layout.clone(), ports);
    let bad_open = mcp_invalid.dispatch_tool("open_account", &json!({ "nick": "非法" })).await.unwrap();
    assert_eq!(bad_open["ok"], false);
    assert!(!mem_paths.agent_db("fish").exists());

    // 6. Valid open_account + register + bind + remove_agent 409 counts
    let ok_open = mcp_fish.dispatch_tool("open_account", &json!({ "nick": "大肥鱼", "model": "deepseek" })).await.unwrap();
    assert_eq!(ok_open["ok"], true);
    assert!(mem_paths.agent_db("fish").exists());

    let reg = mcp_fish
        .dispatch_tool("console_register_session", &json!({ "sessionId": "s1", "workspace": "/ws/u", "host": "127.0.0.1:9999" }))
        .await.unwrap();
    assert_eq!(reg["ok"], true);
    let bnd = mcp_fish
        .dispatch_tool("console_bind_session", &json!({ "sessionId": "s1", "purpose": "office", "workspace": "/ws/u" }))
        .await.unwrap();
    assert_eq!(bnd["ok"], true);

    let rm_conflict = mcp_fish.dispatch_tool("console_remove_agent", &json!({ "agentId": "fish" })).await.unwrap();
    assert_eq!(rm_conflict["ok"], false);
    assert_eq!(rm_conflict["code"], "has-live-state");
    assert_eq!(rm_conflict["sessions"], 1);
    assert_eq!(rm_conflict["bindings"], 1);

    // 7. Handover write + pool_write + feel + memory_budget + bili_call
    let hw = mcp_fish
        .dispatch_tool("memory_write", &json!({
            "text": "本轮已完成 Rust 重构联调，下一步做 diff 自审",
            "domain": "handover",
            "workspace": "/ws/u"
        }))
        .await.unwrap();
    assert_eq!(hw["ok"], true);
    assert_eq!(hw["authorId"], "fish");
    assert_eq!(hw["table"], "items@handover.db(handover)");

    // Scoped handover listing must filter by signed author and full path before applying limit.
    let other = McpServer::new("codex".into(), "codex".into(), String::new(), layout.clone(), ports);
    for (writer, ws) in [(&other, "/ws/u"), (&mcp_fish, "/other/u"), (&mcp_fish, "")] {
        let written = writer.dispatch_tool("memory_write", &json!({
            "domain": "handover", "workspace": ws, "text": "This newer handover is not from the current author and workspace."
        })).await.unwrap();
        assert_eq!(written["ok"], true);
    }
    let own = mcp_fish.dispatch_tool("memory_call", &json!({
        "tool": "memory_list",
        "args": {"domain": "handover", "mine": true, "workspace": "/ws/u/", "limit": 1}
    })).await.unwrap();
    assert_eq!(own["items"].as_array().unwrap().len(), 1);
    assert_eq!(own["items"][0]["id"], hw["id"]);
    assert_eq!(own["items"][0]["authorId"], "fish");
    assert_eq!(own["items"][0]["workspaceKey"], "/ws/u");

    let pw = mcp_fish
        .dispatch_tool("memory_call", &json!({
            "tool": "pool_write",
            "args": { "workspace": "/ws/u", "kind": "rule", "body": "测试竞争档写入" }
        }))
        .await.unwrap();
    assert_eq!(pw["ok"], true);

    let fl = mcp_fish
        .dispatch_tool("memory_call", &json!({
            "tool": "feel",
            "args": { "who": "self", "goal": "把活干成", "good": true, "strength": 0.5, "reason": "全部单测通过" }
        }))
        .await.unwrap();
    assert_eq!(fl["ok"], true);

    let bd = mcp_fish
        .dispatch_tool("memory_call", &json!({ "tool": "memory_budget", "args": {} }))
        .await.unwrap();
    assert_eq!(bd["source"], "default");
    assert_eq!(bd["defaultChars"], 8000);
}
