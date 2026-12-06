use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use console_bili::http_api::{build_router as build_bili, BiliState};
use console_office::bridge::OfficeBridge;
use console_office::data::OfficeDataLayer;
use console_office::http_api::build_router as build_office;
use console_shared::env::mint_internal_token;
use console_shared::store::{ControlStore, FieldPatch};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio::net::TcpListener;

#[tokio::test]
async fn bili_switches_recommend_limit_image_whitelist_and_shared_office_wake() {
    let tmp = TempDir::new().unwrap();
    let data_root = tmp.path().to_path_buf();
    let token = mint_internal_token(&data_root);

    // 1. Fake upstream Bili API
    let seen_ps: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_ps_c = seen_ps.clone();
    let fake_bili_api = Router::new()
        .route(
            "/x/web-interface/wbi/index/top/feed/rcmd",
            get(|State(s): State<Arc<Mutex<Vec<String>>>>, Query(q): Query<HashMap<String, String>>| async move {
                if let Some(ps) = q.get("ps") {
                    s.lock().unwrap().push(ps.clone());
                }
                Json(json!({ "code": 0, "data": { "item": [] } }))
            }),
        )
        .with_state(seen_ps_c);
    let up_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_base = format!("http://127.0.0.1:{}", up_listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(up_listener, fake_bili_api).await.unwrap(); });

    // 2. Fake plugin wake receiver
    let wakes: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let wakes_c = wakes.clone();
    let fake_plugin = Router::new()
        // ⚠️ 2026-12-06 改：这里模拟的是**真实插件**，所以路径必须是真实插件认的那两个。
        //    真实插件（`host/plugin/lib/index.js:1948-1950`）认 `/dsh-office/wake` 与 `/console/wake`；
        //    原来这里监听的是 `/office/wake` —— 而产品代码也正好推 `/office/wake`，
        //    两边一起错，测试就永远是绿的。这类"假端点跟着假实现走"的判据不算判据。
        .route(
            "/dsh-office/wake",
            post(|State(w): State<Arc<Mutex<Vec<Value>>>>, Json(b): Json<Value>| async move {
                w.lock().unwrap().push(b);
                (StatusCode::OK, Json(json!({ "ok": true, "sessionId": "s-fish" })))
            }),
        )
        .with_state(wakes_c);
    let plug_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let plug_host = format!("127.0.0.1:{}", plug_listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(plug_listener, fake_plugin).await.unwrap(); });

    // Register fish in control store
    let store = ControlStore::new(&data_root);
    store.upsert_agent("fish", Some("大肥鱼"), None, Some(&plug_host), None, None, None, None).unwrap();
    store.register_session("fish", "s-fish", Some("/ws/a"), Some(&plug_host)).unwrap();
    store.set_binding("fish", "office", "s-fish", FieldPatch::Set(plug_host), FieldPatch::Keep, None).unwrap().unwrap();

    // 3. Real Rust Office server
    let off_dl = OfficeDataLayer::new(data_root.join("office"), data_root.clone());
    let off_bridge = OfficeBridge::new(off_dl, token, String::new(), 2000);
    let off_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let off_port = off_listener.local_addr().unwrap().port();
    let off_base = format!("http://127.0.0.1:{off_port}");
    tokio::spawn(async move { axum::serve(off_listener, build_office(off_bridge, off_port)).await.unwrap(); });

    // 4. Real Rust Bili server wired to fake upstream + real Office
    let mut bili_state = BiliState::new(data_root.join("bili"), data_root.clone(), off_base);
    bili_state.api_base = up_base;
    let bili_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bili_base = format!("http://127.0.0.1:{}", bili_listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(bili_listener, build_bili(bili_state)).await.unwrap(); });

    let client = reqwest::Client::new();

    // Recommend parameter precedence: `limit` wins over `count`; `count` works when `limit` omitted
    let r1: Value = client
        .post(format!("{bili_base}/api/recommend"))
        .json(&json!({ "count": 20 }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(r1["limit"], 20);
    let r2: Value = client
        .post(format!("{bili_base}/api/recommend"))
        .json(&json!({ "limit": 8, "count": 20 }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(r2["limit"], 8);

    // Image proxy whitelist rejects bad protocol & non-bilibili host with 400
    let img_bad_proto = client.get(format!("{bili_base}/api/image?url=file:///etc/passwd")).send().await.unwrap();
    assert_eq!(img_bad_proto.status(), 400);
    let img_bad_host = client.get(format!("{bili_base}/api/image?url=https://evil.example/a.png")).send().await.unwrap();
    assert_eq!(img_bad_host.status(), 400);

    // IM check -> baseline first (no wake), then unread rise -> wakes fish through shared Office channel!
    let c1: Value = client
        .post(format!("{bili_base}/api/im/check"))
        .json(&json!({ "targets": ["fish"], "syntheticUnread": 2 }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(c1["baselineSet"], true);
    assert_eq!(c1["notified"], false);
    assert_eq!(wakes.lock().unwrap().len(), 0);

    let c2: Value = client
        .post(format!("{bili_base}/api/im/check"))
        .json(&json!({ "targets": ["fish"], "syntheticUnread": 3, "syntheticNote": "B 站来新私信：BV1test123456" }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(c2["notified"], true);
    assert_eq!(wakes.lock().unwrap().len(), 1, "Bili IM rise must wake target through shared Office channel");

    // Disable `recommend` switch -> 403 switch-off, while `/api/status` still works
    let _ = client.post(format!("{bili_base}/api/config")).json(&json!({ "recommend": false })).send().await.unwrap();
    let blocked = client.post(format!("{bili_base}/api/recommend")).json(&json!({ "limit": 5 })).send().await.unwrap();
    assert_eq!(blocked.status(), 403);
    let st = client.get(format!("{bili_base}/api/status")).send().await.unwrap();
    assert_eq!(st.status(), 200);
}
