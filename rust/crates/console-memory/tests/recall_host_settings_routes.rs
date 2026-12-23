//! Owner-only member toggles, isolated loopback server and temporary data.
use console_memory::{db::MemoryPaths, http_api::{build_router, MemoryState}};
use serde_json::{json, Value};

#[tokio::test]
async fn member_switch_requires_internal_token_and_blocks_only_passive_recall() {
    let temp = tempfile::tempdir().unwrap();
    let mut state = MemoryState::open(MemoryPaths::new(temp.path().join("memory"), temp.path().to_path_buf())).unwrap();
    state.internal_token_env = "test-only-recall-settings".into();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap(); });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("{base}/recall/unified/host-settings");
    let denied = client.post(&url).json(&json!({"memberId":"codex","enabled":true})).send().await.unwrap();
    assert_eq!(denied.status().as_u16(), 403);
    for (member, enabled) in [("antigravity", true), ("codex", false)] {
        let res = client.post(&url).header("x-console-internal", "test-only-recall-settings")
            .json(&json!({"memberId":member,"enabled":enabled})).send().await.unwrap();
        assert_eq!(res.status().as_u16(), 200);
    }
    let invalid = client.post(&url).header("x-console-internal", "test-only-recall-settings")
        .json(&json!({"memberId":"dot","enabled":true})).send().await.unwrap();
    assert_eq!(invalid.status().as_u16(), 400);
    let doc: Value = client.get(&url).send().await.unwrap().json().await.unwrap();
    assert_eq!(doc["members"], json!({"antigravity":true,"codex":false}));
    let recall = format!("{base}/recall/unified");
    let disabled: Value = client.post(&recall).json(&json!({
        "mode":"passive","agentId":"codex","text":"测试长句不会进入召回","touch":false
    })).send().await.unwrap().json().await.unwrap();
    assert_eq!(disabled["skippedReason"], "member_disabled");
    assert_eq!(disabled["items"], json!([]));
    let active: Value = client.post(&recall).json(&json!({
        "mode":"active","agentId":"codex","text":"","touch":false
    })).send().await.unwrap().json().await.unwrap();
    assert_ne!(active["skippedReason"], "member_disabled");
    let other: Value = client.post(&recall).json(&json!({
        "mode":"passive","agentId":"antigravity","text":"好的","touch":false
    })).send().await.unwrap().json().await.unwrap();
    assert_ne!(other["skippedReason"], "member_disabled");
}
