use console_shared::env::{LocalLayout, Ports};
use console_shared::store::FieldPatch;
use console_supervisor::server::{build_router, SupervisorState};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;

#[tokio::test]
async fn supervisor_overview_binding_precedence_hints_agent_validation_and_douyin_isolation() {
    let tmp = TempDir::new().unwrap();
    let layout = LocalLayout::from_roots(
        tmp.path().to_path_buf(),
        tmp.path().join("local").join("data"),
        tmp.path().join("local").join("models"),
    );
    let ports = Ports {
        control: 0,
        office: 1,
        memory: 2,
        bili: 3,
        douyin: 4,
        git: 5,
    };
    let state = SupervisorState::new(layout, ports, None);
    let store = state.store.clone();
    let token = state.internal_token.clone();
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });

    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. Douyin is stopped by default
    let st: Value = client.get(format!("{base}/status")).send().await.unwrap().json().await.unwrap();
    assert_eq!(st["required"], json!(["office", "memory", "git"]));
    for name in ["bili", "douyin"] {
        assert_eq!(st["services"][name]["phase"], "stopped");
        assert_eq!(st["services"][name]["enabled"], false);
        let retry = client.post(format!("{base}/retry")).json(&json!({"service": name})).send().await.unwrap();
        assert_eq!(retry.status(), 409);
        let denied = client.post(format!("{base}/media/service")).json(&json!({"service": name, "enabled": true})).send().await.unwrap();
        assert_eq!(denied.status(), 403);
    }
    let bad = client.post(format!("{base}/media/service"))
        .header("x-console-internal", &token)
        .json(&json!({"service": "git", "enabled": false})).send().await.unwrap();
    assert_eq!(bad.status(), 400);

    // 2. Invalid agent id with spaces rejected (400)
    let bad_id = client
        .post(format!("{base}/agents"))
        .json(&json!({ "id": "the coding assistant" }))
        .send().await.unwrap();
    assert_eq!(bad_id.status(), 400);

    // 3. Any valid agentId + hostName accepted (200)
    let custom = client
        .post(format!("{base}/agents"))
        .json(&json!({ "id": "custom_host", "hostName": "codex.exe" }))
        .send().await.unwrap();
    assert_eq!(custom.status(), 200);
    let custom_body: Value = custom.json().await.unwrap();
    assert_eq!(custom_body["agent"]["hostName"], "codex.exe");

    // 4. Register fish with BOTH office and maintenance bindings -> /overview picks office + returns hints array
    let reg = client
        .post(format!("{base}/agents"))
        .json(&json!({ "id": "fish", "nick": "大肥鱼", "model": "deepseek" }))
        .send().await.unwrap();
    assert_eq!(reg.status(), 200);
    store.register_session("fish", "sess-off", Some("/ws/a"), Some("127.0.0.1:9001")).unwrap();
    store.register_session("fish", "sess-mnt", Some("/ws/m"), Some("127.0.0.1:9001")).unwrap();
    store.set_binding("fish", "office", "sess-off", FieldPatch::Set("127.0.0.1:9001".into()), FieldPatch::Keep, None).unwrap().unwrap();
    store.set_binding("fish", "maintenance", "sess-mnt", FieldPatch::Set("127.0.0.1:9001".into()), FieldPatch::Keep, None).unwrap().unwrap();

    let ov: Value = client.get(format!("{base}/overview")).send().await.unwrap().json().await.unwrap();
    let fish = ov["agents"].as_array().unwrap().iter().find(|a| a["id"] == "fish").unwrap();
    assert_eq!(fish["nick"], "大肥鱼");
    assert_eq!(fish["displayName"], "大肥鱼");
    assert_eq!(fish["officeBinding"]["sessionId"], "sess-off");
    assert_eq!(fish["officeBinding"]["purpose"], "office");
    assert_eq!(fish["maintenanceBinding"]["sessionId"], "sess-mnt");
    assert!(ov["hints"].as_array().unwrap().len() >= 1, "/overview must include hints array");

    // 4b. Empty plugin workspaces cache must fall back to sessions-fallback
    store.register_session("codex", "sess-codex-1", Some("D:\\ws\\codex"), None).unwrap();
    client
        .post(format!("{base}/agents/codex/workspaces"))
        .json(&json!({ "workspaces": [] }))
        .send()
        .await
        .unwrap();
    let codex_ws: Value = client.get(format!("{base}/agents/codex/workspaces")).send().await.unwrap().json().await.unwrap();
    assert_eq!(codex_ws["source"], "sessions-fallback");
    assert_eq!(codex_ws["workspaces"].as_array().unwrap().len(), 1);

    // 4c. DELETE /bindings via query parameters (frontend clearOfficeBinding style) must succeed
    let clear_q: Value = client
        .delete(format!("{base}/bindings?agentId=fish&purpose=office"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(clear_q["ok"], true);
    assert_eq!(clear_q["cleared"], true);

    // 5. DELETE /agents/fish without force rejected (409), with force=1 succeeds (200)
    let del_no_force = client.delete(format!("{base}/agents/fish")).send().await.unwrap();
    assert_eq!(del_no_force.status(), 409);
    let del_force: Value = client.delete(format!("{base}/agents/fish?force=1")).send().await.unwrap().json().await.unwrap();
    assert_eq!(del_force["ok"], true);
    assert_eq!(del_force["sessions"], 2);
    assert_eq!(del_force["bindings"], 1);
}
