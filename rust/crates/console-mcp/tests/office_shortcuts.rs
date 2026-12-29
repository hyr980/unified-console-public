//! Stage 1 (Office) 隔离验收测试：UC 办公室 MCP 快捷入口、精确读取、投递回执与懒加载 schema。
//!
//! 全部使用临时目录、合成身份与假投递器，绝不触碰真实用户数据。

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use console_mcp::server::McpServer;
use console_mcp::tools::ORDINARY_RESIDENT;
use console_office::bridge::OfficeBridge;
use console_office::data::OfficeDataLayer;
use console_office::http_api::build_router as build_office;
use console_shared::env::{LocalLayout, Ports};
use console_shared::store::{ControlStore, FieldPatch};
use console_supervisor::server::{build_router as build_supervisor, SupervisorState};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::Mutex as AsyncMutex;

/// 2026-12-21 审查 L9：本文件改 UC_EXTENSIONS_DIR / CONSOLE_WORKSPACE 进程全局环境变量，
/// 与同 crate 其他测试共享进程，必须与 memory_shortcuts.rs 同款进程内互斥锁串行。
fn env_lock() -> &'static AsyncMutex<()> {
    static LOCK: OnceLock<AsyncMutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| AsyncMutex::new(()))
}

#[derive(Clone)]
struct FakeDelivererState {
    token: String,
    ok: bool,
    delivery_mode: Option<String>,
    hits: Arc<AtomicUsize>,
}

async fn spawn_fake_deliverer(
    token: String,
    ok: bool,
    delivery_mode: Option<&str>,
) -> (String, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let st = FakeDelivererState {
        token,
        ok,
        delivery_mode: delivery_mode.map(String::from),
        hits: hits.clone(),
    };
    let app = Router::new()
        .route(
            "/dsh-office/wake",
            post(
                |State(st): State<FakeDelivererState>,
                 headers: axum::http::HeaderMap,
                 Json(_body): Json<Value>| async move {
                    let got = headers
                        .get("x-console-internal")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .trim();
                    if got != st.token {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({ "ok": false, "error": "invalid-token" })),
                        );
                    }
                    st.hits.fetch_add(1, Ordering::SeqCst);
                    if st.ok {
                        let mut resp = json!({ "ok": true, "sessionId": "sess-alice" });
                        if let Some(m) = &st.delivery_mode {
                            resp["deliveryMode"] = json!(m);
                        }
                        (StatusCode::OK, Json(resp))
                    } else {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({ "ok": false, "error": "deliverer-timeout" })),
                        )
                    }
                },
            ),
        )
        .with_state(st);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("127.0.0.1:{}", addr.port()), hits)
}

#[tokio::test]
async fn office_shortcuts_exact_read_delivery_status_schemas_and_compat() {
    let _lock = env_lock().lock().await;
    let tmp = TempDir::new().unwrap();
    let empty_ext = tmp.path().join("no-ext");
    std::fs::create_dir_all(&empty_ext).unwrap();
    std::env::set_var("UC_EXTENSIONS_DIR", &empty_ext);
    std::env::set_var("CONSOLE_WORKSPACE", tmp.path().join("ws-office"));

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
        axum::serve(l_off, build_office(off_bridge, ports.office)).await.unwrap();
    });

    // 启动两个假投递器：alice 成功（deliveryMode=steer），bob 失败（500 deliverer-timeout）
    let (alice_host, alice_hits) = spawn_fake_deliverer(token.clone(), true, Some("steer")).await;
    let (bob_host, bob_hits) = spawn_fake_deliverer(token.clone(), false, None).await;

    // 登记合成身份（alice / bob / charlie / fish）并绑定宿主端点
    let store = ControlStore::new(&data_root);
    for (id, host) in [
        ("alice", Some(alice_host.as_str())),
        ("bob", Some(bob_host.as_str())),
        ("charlie", None),
        ("fish", None),
    ] {
        store
            .upsert_agent(id, Some(id), Some("test-model"), None, None, None, None, None)
            .unwrap();
        if let Some(h) = host {
            store
                .register_session(id, &format!("sess-{id}"), Some("/ws/test"), Some(h))
                .unwrap();
            store
                .set_binding(
                    id,
                    "office",
                    &format!("sess-{id}"),
                    FieldPatch::Set(h.into()),
                    FieldPatch::Set("/ws/test".into()),
                    None,
                )
                .unwrap()
                .unwrap();
        }
    }

    let mcp_charlie = McpServer::new("charlie".into(), "charlie".into(), String::new(), layout.clone(), ports);
    let mcp_fish = McpServer::new("fish".into(), "fish".into(), String::new(), layout.clone(), ports);

    // 1. 常驻工具表仍为精确 10 项；office_call 不再指不存在的 office_tools 目录
    let list_res = mcp_charlie
        .handle_rpc(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
        .await
        .unwrap();
    let tools = list_res["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ORDINARY_RESIDENT);
    let oc = tools.iter().find(|t| t["name"] == "office_call").unwrap();
    let oc_desc = oc["description"].as_str().unwrap();
    assert!(!oc_desc.contains("office_tools"), "office_call 不应再指不存在的 office_tools：{oc_desc}");
    assert!(oc_desc.contains("send") && oc_desc.contains("reply") && oc_desc.contains("read"));

    // 2. 后端 /api/tools 必须给真实 inputSchema，且后端绝不宣称执行 MCP 快捷别名
    let backend_tools_res = mcp_charlie.dispatch_tool("office_tools", &json!({})).await.unwrap();
    let backend_tools = backend_tools_res["tools"].as_array().unwrap();
    let sm = backend_tools.iter().find(|t| t["name"] == "send_message").unwrap();
    assert_eq!(sm["inputSchema"]["required"], json!(["envelope"]));
    assert!(sm["inputSchema"]["properties"]["envelope"]["properties"]["to"].is_object());
    let rm = backend_tools.iter().find(|t| t["name"] == "read_messages").unwrap();
    assert!(rm["inputSchema"]["properties"]["seq"].is_object());
    assert!(rm["inputSchema"]["properties"]["msgId"].is_object());
    for mcp_only in ["send", "reply", "read"] {
        assert!(
            !backend_tools.iter().any(|t| t["name"] == mcp_only),
            "后端 list_tools 不得宣称执行 MCP 层别名 {mcp_only}"
        );
    }

    // 3. 懒加载按子项查 schema（office_call tool=schema 与 console_tools action=schema）
    let sch_send = mcp_charlie
        .dispatch_tool("office_call", &json!({ "tool": "schema", "args": { "name": "send" } }))
        .await
        .unwrap();
    assert_eq!(sch_send["ok"], true);
    assert_eq!(sch_send["layer"], "mcp-shortcut");
    assert_eq!(sch_send["tool"]["inputSchema"]["properties"]["replyPolicy"]["enum"], json!(["none", "on_done", "needed"]));
    assert!(sch_send["tool"]["inputSchema"]["properties"]["to"].is_object());
    // 验：目录/schema 给出的示例可直接执行！
    let send_example = sch_send["tool"]["example"].clone();
    let ex_run = mcp_charlie.dispatch_tool("office_call", &send_example).await.unwrap();
    assert_eq!(ex_run["ok"], true, "schema 示例必须可执行：{ex_run}");

    let sch_rm = mcp_charlie
        .dispatch_tool("office_call", &json!({ "tool": "schema", "args": { "name": "read_messages" } }))
        .await
        .unwrap();
    assert_eq!(sch_rm["ok"], true);
    assert_eq!(sch_rm["layer"], "office-backend");
    assert!(sch_rm["tool"]["inputSchema"]["properties"]["seq"].is_object());

    let ct_sub = mcp_charlie
        .dispatch_tool("console_tools", &json!({ "action": "schema", "name": "office_call.reply" }))
        .await
        .unwrap();
    assert_eq!(ct_sub["ok"], true);
    assert_eq!(ct_sub["layer"], "mcp-shortcut");
    assert_eq!(ct_sub["name"], "reply");
    assert_eq!(ct_sub["tool"]["inputSchema"]["properties"]["replyPolicy"]["enum"], json!(["none", "on_done", "needed"]));

    // 4. 快捷 send：数组去重 + 区分 投递器确认(steer) / 未确认(原原因不猜排队) / 跳过(回声保护) + 单次发送不重试
    let alice_before = alice_hits.load(Ordering::SeqCst);
    let bob_before = bob_hits.load(Ordering::SeqCst);
    let send_res = mcp_charlie
        .dispatch_tool(
            "office_call",
            &json!({
                "tool": "send",
                "args": { "to": ["alice", "bob", "alice", "charlie"], "text": "请分别回执" }
            }),
        )
        .await
        .unwrap();
    assert_eq!(send_res["ok"], true, "{send_res}");
    let seq1 = send_res["seq"].as_u64().unwrap();
    let id1 = send_res["id"].as_str().unwrap().to_string();
    assert_eq!(send_res["ledgered"], true);
    assert_eq!(send_res["ledgerStatus"], "入账");
    assert_eq!(alice_hits.load(Ordering::SeqCst) - alice_before, 1, "单次发送不得重复投递");
    assert_eq!(bob_hits.load(Ordering::SeqCst) - bob_before, 1, "投递失败不得自动重试");

    let recs = send_res["recipients"].as_array().unwrap();
    let r_alice = recs.iter().find(|r| r["targetId"] == "alice").unwrap();
    assert_eq!(r_alice["status"], "投递器确认");
    assert_eq!(r_alice["deliveryMode"], "steer");
    let r_bob = recs.iter().find(|r| r["targetId"] == "bob").unwrap();
    assert_eq!(r_bob["status"], "未确认");
    let bob_reason = r_bob["reason"].as_str().unwrap();
    assert!(bob_reason.contains("deliverer-timeout"), "应保留原始失败原因：{bob_reason}");
    assert!(!bob_reason.contains("已排队"), "不得把 silent 统一推断成已排队：{bob_reason}");
    let r_self = recs.iter().find(|r| r["targetId"] == "charlie").unwrap();
    assert_eq!(r_self["status"], "跳过");
    assert!(r_self["reason"].as_str().unwrap().contains("回声保护"));

    // 5. 参数校验失败：空目标、空正文、覆盖 source；报错带 field/error/example，且绝不回显敏感正文
    let secret = "SENSITIVE_BODY_DO_NOT_ECHO_98765";
    let err_src = mcp_charlie
        .dispatch_tool(
            "office_call",
            &json!({ "tool": "send", "args": { "to": "alice", "text": secret, "source": "boss" } }),
        )
        .await
        .unwrap();
    assert_eq!(err_src["ok"], false);
    assert_eq!(err_src["code"], "identity-override-forbidden");
    assert_eq!(err_src["field"], "source");
    assert!(err_src["example"].is_object());
    assert!(!err_src.to_string().contains(secret), "报错不得回显消息正文：{err_src}");

    let err_empty_to = mcp_charlie
        .dispatch_tool("office_call", &json!({ "tool": "send", "args": { "to": [], "text": secret } }))
        .await
        .unwrap();
    assert_eq!(err_empty_to["ok"], false);
    assert_eq!(err_empty_to["field"], "to");
    assert!(!err_empty_to.to_string().contains(secret));

    let err_empty_text = mcp_charlie
        .dispatch_tool("office_call", &json!({ "tool": "send", "args": { "to": "alice", "text": "   " } }))
        .await
        .unwrap();
    assert_eq!(err_empty_text["ok"], false);
    assert_eq!(err_empty_text["field"], "text");
    assert!(err_empty_text["example"].is_object());

    // 6. 快捷 reply：透传 inreplyto、不自动抄送；兼容 fish 顶层 to/text 无 inreplyto
    let reply_res = mcp_charlie
        .dispatch_tool(
            "office_call",
            &json!({ "tool": "reply", "args": { "to": "alice", "text": "收到", "inreplyto": id1 } }),
        )
        .await
        .unwrap();
    assert_eq!(reply_res["ok"], true, "{reply_res}");
    assert_eq!(reply_res["inreplyto"], id1);
    let reply_seq = reply_res["seq"].as_u64().unwrap();
    let reply_read = mcp_charlie
        .dispatch_tool("office_call", &json!({ "tool": "read", "args": { "seq": reply_seq } }))
        .await
        .unwrap();
    assert_eq!(reply_read["found"], true);
    assert_eq!(reply_read["message"]["inreplyto"], id1);
    assert_eq!(reply_read["message"]["to"], json!(["alice"]), "reply 不应自动抄送其他人");

    let fish_legacy = mcp_fish
        .dispatch_tool("office_call", &json!({ "tool": "reply", "to": "alice", "text": "大肥鱼旧版回信" }))
        .await
        .unwrap();
    assert_eq!(fish_legacy["ok"], true, "fish 顶层 to/text 兼容失败：{fish_legacy}");
    assert!(fish_legacy.get("inreplyto").is_none());

    // 7. 精确 read：按 seq、按 msgId、seq+msgId 一致、seq+msgId 冲突、未命中不回退近期、拒绝 afterSeq
    let r_by_seq = mcp_charlie
        .dispatch_tool("office_call", &json!({ "tool": "read", "args": { "seq": seq1 } }))
        .await
        .unwrap();
    assert_eq!(r_by_seq["ok"], true);
    assert_eq!(r_by_seq["found"], true);
    assert_eq!(r_by_seq["message"]["id"], id1);

    let r_by_id = mcp_charlie
        .dispatch_tool("office_call", &json!({ "tool": "read", "args": { "msgId": id1 } }))
        .await
        .unwrap();
    assert_eq!(r_by_id["ok"], true);
    assert_eq!(r_by_id["found"], true);
    assert_eq!(r_by_id["message"]["seq"], seq1);

    let r_both_ok = mcp_charlie
        .dispatch_tool("office_call", &json!({ "tool": "read", "args": { "seq": seq1, "msgId": id1 } }))
        .await
        .unwrap();
    assert_eq!(r_both_ok["ok"], true);
    assert_eq!(r_both_ok["found"], true);

    let r_mismatch = mcp_charlie
        .dispatch_tool("office_call", &json!({ "tool": "read", "args": { "seq": reply_seq, "msgId": id1 } }))
        .await
        .unwrap();
    assert_eq!(r_mismatch["ok"], false);
    assert_eq!(r_mismatch["code"], "seq-msgid-mismatch");

    let r_miss = mcp_charlie
        .dispatch_tool("office_call", &json!({ "tool": "read", "args": { "seq": 999999 } }))
        .await
        .unwrap();
    assert_eq!(r_miss["ok"], true);
    assert_eq!(r_miss["found"], false);
    assert!(r_miss["message"].is_null(), "未命中绝不能回退近期消息：{r_miss}");

    let r_after = mcp_charlie
        .dispatch_tool("office_call", &json!({ "tool": "read", "args": { "afterSeq": 1 } }))
        .await
        .unwrap();
    assert_eq!(r_after["ok"], false);
    assert_eq!(r_after["field"], "afterSeq");

    // 8. 旧路径兼容 + console_tools 转发
    let legacy_send = mcp_charlie
        .dispatch_tool(
            "office_send",
            &json!({ "to": ["alice"], "type": "chat.message", "data": { "text": "旧 office_send 兼容" } }),
        )
        .await
        .unwrap();
    assert_eq!(legacy_send["ok"], true);
    assert!(legacy_send["data"]["seq"].is_u64());

    let legacy_read = mcp_charlie
        .dispatch_tool("office_call", &json!({ "tool": "read_messages", "args": { "afterSeq": 0, "limit": 5 } }))
        .await
        .unwrap();
    assert_eq!(legacy_read["ok"], true);
    assert!(legacy_read["data"]["messages"].as_array().unwrap().len() >= 3);

    let ct_fwd = mcp_charlie
        .dispatch_tool(
            "console_tools",
            &json!({ "action": "call", "name": "office_call", "args": { "tool": "read", "args": { "seq": seq1 } } }),
        )
        .await
        .unwrap();
    assert_eq!(ct_fwd["ok"], true);
    assert_eq!(ct_fwd["found"], true);
    assert_eq!(ct_fwd["message"]["id"], id1);
}
