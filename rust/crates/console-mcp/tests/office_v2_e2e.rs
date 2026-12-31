//! Office v2 Full-Stack Isolated E2E Test:
//! Desktop HTTP (`boss`) -> `console_office::http_api::build_router` -> `V2Dispatcher`
//! -> Loopback Mock Host Wake -> `console_mcp::McpServer` (`office_call` -> `/api/v2/mcp/call`)
//! -> Exact `read_message` + `reply` + Unregistered Session Rejection + Spoofing Rejection.
//!
//! Uses only temporary directories, synthetic accounts, and loopback mock servers.

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use console_mcp::server::McpServer;
use console_office::bridge::OfficeBridge;
use console_office::data::OfficeDataLayer;
use console_office::http_api::build_router as build_office;
use console_shared::env::{LocalLayout, Ports};
use console_shared::store::ControlStore;
use console_supervisor::server::{build_router as build_supervisor, SupervisorState};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::Mutex as AsyncMutex;

fn env_lock() -> &'static AsyncMutex<()> {
    static LOCK: OnceLock<AsyncMutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| AsyncMutex::new(()))
}

#[derive(Clone)]
struct MockHostState {
    token: String,
    received_wakes: Arc<Mutex<Vec<Value>>>,
}

async fn spawn_mock_v2_host(token: String) -> (String, Arc<Mutex<Vec<Value>>>) {
    let received_wakes = Arc::new(Mutex::new(Vec::new()));
    let st = MockHostState {
        token,
        received_wakes: received_wakes.clone(),
    };
    let app = Router::new()
        .route(
            "/console/wake",
            post(
                |State(st): State<MockHostState>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    let got = headers
                        .get("x-console-internal")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .trim();
                    if got != st.token {
                        return (
                            StatusCode::FORBIDDEN,
                            Json(json!({ "ok": false, "code": "invalid-office-v2-sender" })),
                        );
                    }
                    st.received_wakes.lock().unwrap().push(body.clone());
                    (
                        StatusCode::OK,
                        Json(json!({
                            "ok": true,
                            "officeV2": true,
                            "roomId": body["roomId"],
                            "sessionId": body["sessionId"],
                            "msgId": body["msgId"],
                            "deliveryId": body["deliveryId"],
                            "deliveryStatus": "delivered",
                            "itemId": "item-e2e-1"
                        })),
                    )
                },
            ),
        )
        .route(
            "/console/wake/receipt",
            get(
                |State(st): State<MockHostState>,
                 headers: HeaderMap,
                 Query(q): Query<BTreeMap<String, String>>| async move {
                    let got = headers
                        .get("x-console-internal")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .trim();
                    if got != st.token {
                        return (StatusCode::FORBIDDEN, Json(json!({ "ok": false })));
                    }
                    let dlv = q.get("deliveryId").cloned().unwrap_or_default();
                    let hit = st
                        .received_wakes
                        .lock()
                        .unwrap()
                        .iter()
                        .find(|w| w.get("deliveryId").and_then(Value::as_str) == Some(dlv.as_str()))
                        .cloned();
                    match hit {
                        Some(w) => (
                            StatusCode::OK,
                            Json(json!({
                                "ok": true,
                                "found": true,
                                "deliveryId": dlv,
                                "sessionId": w["sessionId"],
                                "deliveryStatus": "delivered",
                                "itemId": "item-e2e-1"
                            })),
                        ),
                        None => (
                            StatusCode::OK,
                            Json(json!({ "ok": true, "found": false, "deliveryId": dlv })),
                        ),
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
    (format!("127.0.0.1:{}", addr.port()), received_wakes)
}

#[tokio::test]
async fn office_v2_desktop_wake_to_mcp_exact_read_and_reply_e2e() {
    let _lock = env_lock().lock().await;
    let tmp = TempDir::new().unwrap();
    let empty_ext = tmp.path().join("no-ext");
    std::fs::create_dir_all(&empty_ext).unwrap();
    let ws_dir = tmp.path().join("repo-alpha");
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
    let off_bridge = OfficeBridge::new(off_dl, token.clone(), "ui-token-e2e".into(), 2000);
    tokio::spawn(async move {
        axum::serve(l_off, build_office(off_bridge, ports.office))
            .await
            .unwrap();
    });

    let (codex_host, codex_wakes) = spawn_mock_v2_host(token.clone()).await;
    let cs = ControlStore::new(&data_root);
    cs.upsert_agent(
        "codex",
        Some("GPT"),
        Some("test-model"),
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    cs.register_session(
        "codex",
        "sess-codex-alpha",
        Some(&ws_dir.to_string_lossy()),
        Some(&codex_host),
    )
    .unwrap();

    let client = reqwest::Client::new();
    let off_base = format!("http://127.0.0.1:{}", ports.office);

    // 1. Register workspace & room via Office v2 HTTP
    let reg_v: Value = client
        .post(format!("{off_base}/api/v2/workspaces"))
        .header("x-console-internal", &token)
        .json(&json!({
            "name": "Repo Alpha",
            "path": ws_dir.to_string_lossy()
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reg_v["ok"], true, "register workspace failed: {reg_v}");
    let room_id = reg_v["room"]["id"].as_str().unwrap().to_string();

    // 2. Add codex member slot & bind via empty-slot CAS handover
    let add_m: Value = client
        .post(format!("{off_base}/api/v2/rooms/{room_id}/members"))
        .header("x-console-internal", &token)
        .json(&json!({
            "agent_id": "codex",
            "kind": "local",
            "wake_mode": "auto"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(add_m["ok"], true);

    let begin_v: Value = client
        .post(format!("{off_base}/api/v2/rooms/{room_id}/handover"))
        .header("x-console-internal", &token)
        .json(&json!({
            "action": "begin",
            "agent_id": "codex",
            "expected_old_session": ""
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let h_tok = begin_v["token"].as_str().unwrap().to_string();

    let finish_v: Value = client
        .post(format!("{off_base}/api/v2/rooms/{room_id}/handover"))
        .header("x-console-internal", &token)
        .json(&json!({
            "action": "finish",
            "agent_id": "codex",
            "token": h_tok,
            "expected_old_session": "",
            "new_session_id": "sess-codex-alpha"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(finish_v["ok"], true, "handover finish failed: {finish_v}");

    // 3. Desktop UI sends message as human `boss` with explicit `@codex`
    let send_v: Value = client
        .post(format!("{off_base}/api/v2/rooms/{room_id}/messages"))
        .header("x-office-ui", "ui-token-e2e")
        .json(&json!({
            "from_agent": "boss",
            "request_id": "req-e2e-boss-1",
            "body": "Review Office v2 MCP bridge",
            "mentions": ["codex"],
            "reply_policy": "needed"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(send_v["ok"], true, "boss send failed: {send_v}");
    let boss_msg_id = send_v["message"]["id"].as_str().unwrap().to_string();

    // 4. Wait for real V2Dispatcher wake to hit codex mock host
    let mut woke = None;
    for _ in 0..40 {
        let list = codex_wakes.lock().unwrap().clone();
        if let Some(first) = list.into_iter().next() {
            woke = Some(first);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let woke = woke.expect("codex mock host should have received v2 wake");
    assert_eq!(woke["roomId"], room_id);
    assert_eq!(woke["msgId"], boss_msg_id);
    assert_eq!(woke["sessionId"], "sess-codex-alpha");

    // 5. Real `console_mcp::McpServer` for `codex` reads the exact V2 message via `office_call`
    let mcp_codex = McpServer::new(
        "codex".into(),
        "GPT".into(),
        String::new(),
        layout.clone(),
        ports,
    );
    let read_res = mcp_codex
        .dispatch_tool(
            "office_call",
            &json!({
                "tool": "read_message",
                "args": { "msgId": boss_msg_id }
            }),
        )
        .await
        .unwrap();
    assert_eq!(read_res["ok"], true, "mcp read_message failed: {read_res}");
    assert_eq!(read_res["message"]["id"], boss_msg_id);
    assert_eq!(read_res["message"]["body"], "Review Office v2 MCP bridge");
    assert_eq!(read_res["message"]["from_agent"], "boss");

    // 6. Real `console_mcp::McpServer` replies via `office_call` -> `/api/v2/mcp/call`
    let reply_res = mcp_codex
        .dispatch_tool(
            "office_call",
            &json!({
                "tool": "reply",
                "args": {
                    "roomId": room_id,
                    "replyTo": boss_msg_id,
                    "sessionId": "sess-codex-alpha",
                    "mentions": [], "replyPolicy": "none",
                    "body": "E2E verified via real MCP v2 route"
                }
            }),
        )
        .await
        .unwrap();
    assert_eq!(reply_res["ok"], true, "mcp reply failed: {reply_res}");
    assert_eq!(reply_res["message"]["from_agent"], "codex");
    assert_eq!(reply_res["message"]["from_session"], "sess-codex-alpha");
    assert_eq!(reply_res["message"]["reply_to"], boss_msg_id);
    assert_eq!(reply_res["replyPolicy"], "none");

    // 7. Unregistered local session is rejected (never falls back to untrusted workspace)
    let bad_sess = mcp_codex
        .dispatch_tool(
            "office_call",
            &json!({
                "tool": "send",
                "args": {
                    "roomId": room_id,
                    "sessionId": "sess-never-registered",
                    "body": "should fail",
                    "replyPolicy": "none"
                }
            }),
        )
        .await
        .unwrap();
    assert_eq!(bad_sess["ok"], false, "unregistered session must be rejected");
    assert_eq!(bad_sess["code"], "OFFICE_SESSION_UNREGISTERED");

    // 8. Identity override attempt via MCP is rejected
    let spoof = mcp_codex
        .dispatch_tool(
            "office_call",
            &json!({
                "tool": "read_message",
                "args": {
                    "msgId": boss_msg_id,
                    "source": "boss"
                }
            }),
        )
        .await
        .unwrap();
    assert_eq!(spoof["ok"], false);
    assert_eq!(spoof["code"], "OFFICE_IDENTITY_OVERRIDE_FORBIDDEN");
}
