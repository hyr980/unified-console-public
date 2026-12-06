use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use console_office::bridge::OfficeBridge;
use console_office::data::OfficeDataLayer;
use console_office::http_api::build_router;
use console_shared::env::mint_internal_token;
use console_shared::store::{write_json_atomic, ControlStore, FieldPatch};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio::net::TcpListener;

async fn spawn_office(tmp: &TempDir) -> (String, String, OfficeBridge) {
    let data_root = tmp.path().to_path_buf();
    let office_dir = data_root.join("office");
    let token = mint_internal_token(&data_root);
    let dl = OfficeDataLayer::new(office_dir, data_root);
    let bridge = OfficeBridge::new(dl, token.clone(), String::new(), 2000);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = build_router(bridge.clone(), port);
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://127.0.0.1:{port}"), token, bridge)
}

async fn spawn_fake_plugin(succeed: Arc<Mutex<bool>>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let hits: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let hits_c = hits.clone();
    let app = Router::new()
        .route(
            // ⚠️ 2026-12-06 改：这里模拟**真实插件**，路径必须用真实插件认的 `/dsh-office/wake`。
        //    原来是 `/office/wake` —— 与产品代码里那个错的常量一起错，
        //    于是"推送成功"永远成立，而真链路上一次都唤不醒。
        "/dsh-office/wake",
            post(
                |State((h, ok)): State<(Arc<Mutex<Vec<Value>>>, Arc<Mutex<bool>>)>,
                 Json(body): Json<Value>| async move {
                    h.lock().unwrap().push(body);
                    if *ok.lock().unwrap() {
                        (StatusCode::OK, Json(json!({ "ok": true, "sessionId": "sess-1" })))
                    } else {
                        (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": "down" })))
                    }
                },
            ),
        )
        .with_state((hits_c, succeed));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("127.0.0.1:{}", addr.port()), hits)
}

#[tokio::test]
async fn office_auth_codex_queued_items_legacy_state_reassign_and_dot_wake() {
    let tmp = TempDir::new().unwrap();
    let office_dir = tmp.path().join("office");
    std::fs::create_dir_all(&office_dir).unwrap();

    // Seed legacy Node.js `bridge-state.json` using `"delivered"` key before boot!
    write_json_atomic(
        &office_dir.join("bridge-state.json"),
        &json!({
            "savedAt": "2026-12-05T00:00:00Z",
            "delivered": {
                "fish:legacy-already-sent": { "seq": 99, "targets": ["codex"] }
            }
        }),
    )
    .unwrap();
    // Enable Dot wake queue (persistent enqueue only, NO real email sent)
    write_json_atomic(&office_dir.join("dot-wake-config.json"), &json!({ "enabled": true })).unwrap();

    let (base, token, _bridge) = spawn_office(&tmp).await;
    let client = reqwest::Client::new();

    // 1. CORS & auth checks
    let cors_resp = client
        .get(format!("{base}/health"))
        .header("origin", "http://evil.example:9999")
        .send().await.unwrap();
    assert_eq!(cors_resp.status(), 403);

    let stale_resp = client
        .post(format!("{base}/api/call"))
        .header("x-console-internal", "wrong-token")
        .json(&json!({ "memberId": "fish", "tool": "get_members", "args": {} }))
        .send().await.unwrap();
    assert_eq!(stale_resp.status(), 401);

    // 2. Register fish, codex, dot + fake plugin
    let store = ControlStore::new(tmp.path());
    store.upsert_agent("fish", Some("大肥鱼"), None, None, None, None, None, None).unwrap();
    store.upsert_agent("dot", Some("Dot"), None, None, None, None, None, None).unwrap();

    let succeed = Arc::new(Mutex::new(false));
    let (plugin_host, hits) = spawn_fake_plugin(succeed.clone()).await;

    let bad_qdb = tmp.path().join("broken_queue.sqlite");
    Connection::open(&bad_qdb).unwrap(); // missing queued_items table -> falls back to HTTP
    store
        .upsert_agent("codex", Some("Codex"), None, Some(&plugin_host), None, None, None, Some(&bad_qdb.to_string_lossy()))
        .unwrap();
    store.register_session("codex", "sess-codex-1", Some("/ws/a"), Some(&plugin_host)).unwrap();
    store
        .set_binding("codex", "office", "sess-codex-1", FieldPatch::Set(plugin_host.clone()), FieldPatch::Set("/ws/a".into()), None)
        .unwrap()
        .unwrap();

    // 3. Mismatched envelope.source != memberId MUST be rejected (not silently overwritten!)
    let bad_src = client
        .post(format!("{base}/api/message"))
        .header("x-console-internal", &token)
        .json(&json!({
            "memberId": "fish",
            "envelope": {
                "id": "m-bad-src",
                "source": "codex",
                "specversion": "1.0",
                "type": "chat.message",
                "to": ["dot"],
                "data": { "text": "spoof" }
            }
        }))
        .send().await.unwrap();
    assert_eq!(bad_src.status(), 400);

    // 4. Send message while plugin is DOWN -> silent -> retry when UP -> delivered -> 3rd time skipped
    let env = json!({
        "id": "m-retry-1",
        "source": "fish",
        "specversion": "1.0",
        "type": "chat.message",
        "to": ["codex"],
        "data": { "text": "hello codex" }
    });
    let r1: Value = client
        .post(format!("{base}/api/message"))
        .header("x-console-internal", &token)
        .json(&json!({ "memberId": "fish", "envelope": env }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(r1["data"]["silent"].as_array().unwrap().len(), 1);
    assert_eq!(hits.lock().unwrap().len(), 1);

    *succeed.lock().unwrap() = true;
    let r2: Value = client
        .post(format!("{base}/api/message"))
        .header("x-console-internal", &token)
        .json(&json!({ "memberId": "fish", "envelope": env }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(r2["duplicate"], true);
    assert_eq!(r2["data"]["delivered"].as_array().unwrap().len(), 1);
    assert_eq!(hits.lock().unwrap().len(), 2);

    // Verify bridge-state.json uses Node-compatible `"delivered"` key
    let st_raw: Value = serde_json::from_str(&std::fs::read_to_string(office_dir.join("bridge-state.json")).unwrap()).unwrap();
    assert!(st_raw.get("delivered").and_then(|v| v.get("fish:m-retry-1")).is_some());
    assert!(st_raw.get("delivered").and_then(|v| v.get("fish:legacy-already-sent")).is_some());

    // 5. Real Codex `queued_items` schema -> direct-queue succeeds with 0-based queue_order & UserInput JSON!
    let good_qdb = tmp.path().join("good_queue.sqlite");
    {
        let c = Connection::open(&good_qdb).unwrap();
        c.execute_batch(
            "CREATE TABLE queued_items (
                id TEXT PRIMARY KEY,
                thread_id TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                queue_order INTEGER NOT NULL,
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL,
                UNIQUE(thread_id, queue_order)
            );",
        )
        .unwrap();
    }
    store
        .upsert_agent("codex", Some("Codex"), None, Some(&plugin_host), None, None, None, Some(&good_qdb.to_string_lossy()))
        .unwrap();
    let r_direct: Value = client
        .post(format!("{base}/api/message"))
        .header("x-console-internal", &token)
        .json(&json!({
            "memberId": "fish",
            "envelope": {
                "id": "m-direct-1",
                "source": "fish",
                "specversion": "1.0",
                "type": "chat.message",
                "to": ["codex"],
                "data": { "text": "direct queue wake" }
            }
        }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(r_direct["data"]["delivered"][0]["via"], "direct-queue");
    assert_eq!(hits.lock().unwrap().len(), 2, "direct-queue should bypass HTTP plugin");

    // Inspect written row in queued_items
    {
        let c = Connection::open(&good_qdb).unwrap();
        let (tid, pjson, qord): (String, String, i64) = c
            .query_row("SELECT thread_id, payload_json, queue_order FROM queued_items LIMIT 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(tid, "sess-codex-1");
        assert_eq!(qord, 0, "queue_order must be 0-based matching Node.js bridge.js");
        let pv: Value = serde_json::from_str(&pjson).unwrap();
        let txt = pv["UserInput"]["content"][0]["text"].as_str().unwrap();
        assert!(txt.contains("eventId=fish:m-direct-1"));
        assert!(txt.contains("threadId=sess-codex-1"));
        assert!(pv["UserInput"]["client_id"].as_str().unwrap().len() >= 32);
    }

    // 6. Task reassign appends a `task.assign` message & wakes new executor!
    let _ = client
        .post(format!("{base}/api/message"))
        .header("x-console-internal", &token)
        .json(&json!({
            "memberId": "fish",
            "envelope": {
                "id": "m-assign-1",
                "source": "fish",
                "specversion": "1.0",
                "type": "task.assign",
                "to": ["dot"],
                "data": {
                    "task": "T20261206-001",
                    "subtasks": [{ "id": "T20261206-001-1", "to": "dot", "desc": "核对队列" }]
                }
            }
        }))
        .send().await.unwrap();

    // Dot wake queue should have enqueued the message addressed to `dot`
    let dot_q: Value = serde_json::from_str(&std::fs::read_to_string(office_dir.join("dot-wake-queue.json")).unwrap()).unwrap();
    assert_eq!(dot_q["items"].as_array().unwrap().len(), 1);
    assert_eq!(dot_q["items"][0]["kind"], "direct");

    // Reassign T20261206-001-1 from dot -> codex -> wakes codex via direct-queue!
    let re_resp: Value = client
        .post(format!("{base}/api/call"))
        .header("x-console-internal", &token)
        .json(&json!({
            "memberId": "fish",
            "tool": "reassign",
            "args": { "task": "T20261206-001-1", "to": "codex" }
        }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(re_resp["ok"], true);
    assert_eq!(re_resp["data"]["delivered"][0]["targetId"], "codex");

    // 7. read_messages with `member` filter returns only relevant messages
    let filtered: Value = client
        .post(format!("{base}/api/call"))
        .header("x-console-internal", &token)
        .json(&json!({
            "memberId": "fish",
            "tool": "read_messages",
            "args": { "member": "dot" }
        }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(filtered["data"]["count"], 1);
}
