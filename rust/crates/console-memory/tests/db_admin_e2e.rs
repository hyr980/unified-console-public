//! End-to-end HTTP integration tests for database administration (`/db/*`)
//! and in-database item history snapshots (`/items/:id/history*`).

use console_memory::db::MemoryPaths;
use console_memory::http_api::{build_router, MemoryState};
use reqwest::Client;
use serde_json::{json, Value};
use std::fs;
use tempfile::TempDir;
use tokio::net::TcpListener;

async fn spawn_isolated_server(token: &str) -> (TempDir, String, MemoryPaths) {
    let tmp = TempDir::new().unwrap();
    let data_root = tmp.path().to_path_buf();
    let control_dir = data_root.join("control");
    fs::create_dir_all(&control_dir).unwrap();
    fs::write(control_dir.join("internal.token"), token).unwrap();

    let paths = MemoryPaths::new(data_root.join("memory"), data_root.clone());
    let mut state = MemoryState::open(paths.clone()).unwrap();
    state.internal_token_env = token.to_string();
    let app = build_router(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    (tmp, format!("http://{addr}"), paths)
}

#[tokio::test]
async fn db_admin_auth_overview_snapshots_cleanup_and_item_history_e2e() {
    let token = "test-internal-secret-db-admin-2026";
    let (_tmp, base, paths) = spawn_isolated_server(token).await;
    let client = Client::new();

    // 1. Unauthorized requests to /db/* and /items/:id/history MUST be rejected with 403.
    let unauth_ov = client.get(format!("{base}/db/overview")).send().await.unwrap();
    assert_eq!(unauth_ov.status(), 403);
    let unauth_hist = client
        .get(format!("{base}/items/1/history"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_hist.status(), 403);

    // 2. Authorized overview & integrity check succeed.
    let ov: Value = client
        .get(format!("{base}/db/overview"))
        .header("x-console-internal", token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ov["ok"], true);
    assert!(ov["summary"]["dbCount"].as_u64().unwrap() >= 3);

    let chk: Value = client
        .post(format!("{base}/db/check"))
        .header("x-console-internal", token)
        .json(&json!({ "action": "integrity" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(chk["ok"], true);

    // 3. Create an item, edit it, verify item_history captured pre-edit body, then restore via HTTP.
    let created: Value = client
        .post(format!("{base}/remember"))
        .json(&json!({
            "title": "DB Manager Spec",
            "category": "测试分类",
            "body": "original body v1",
            "summary": "summary v1"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let item_id = created["id"].as_i64().unwrap();

    let edited: Value = client
        .post(format!("{base}/edit"))
        .json(&json!({
            "id": item_id,
            "expectedVersion": 1,
            "body": "mutated body v2",
            "reason": "test edit",
            "by": "tester"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(edited["ok"], true);

    let hist: Value = client
        .get(format!("{base}/items/{item_id}/history"))
        .header("x-console-internal", token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hist["ok"], true);
    assert_eq!(hist["count"], 1);
    assert_eq!(hist["versions"][0]["body"], "original body v1");
    let history_id = hist["versions"][0]["historyId"].as_i64().unwrap();

    // Recent history stream includes this edit.
    let recent: Value = client
        .get(format!("{base}/db/history/recent?limit=10"))
        .header("x-console-internal", token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recent["ok"], true);
    assert!(recent["count"].as_u64().unwrap() >= 1);

    // Restore item back to v1 body via HTTP.
    let restored: Value = client
        .post(format!("{base}/items/{item_id}/history/restore"))
        .header("x-console-internal", token)
        .json(&json!({
            "historyId": history_id,
            "expectedVersion": 2,
            "reason": "undo edit"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(restored["ok"], true);
    assert_eq!(restored["newVersion"], 3);

    let got: Value = client
        .get(format!("{base}/get?id={item_id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(got["body"], "original body v1");

    // 4. Online snapshot -> edit item -> restore snapshot (requires confirm:true) -> body reverted.
    let snap: Value = client
        .post(format!("{base}/db/snapshots"))
        .header("x-console-internal", token)
        .json(&json!({ "label": "e2e checkpoint", "scope": "core" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap["ok"], true);
    let snap_id = snap["snapshot"]["id"].as_str().unwrap().to_string();

    // Edit again after snapshot.
    let edited2: Value = client
        .post(format!("{base}/edit"))
        .json(&json!({
            "id": item_id,
            "expectedVersion": 3,
            "body": "post snapshot body v4"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(edited2["ok"], true);

    // Restore without confirm:true must be rejected with 400.
    let no_confirm = client
        .post(format!("{base}/db/snapshots/restore"))
        .header("x-console-internal", token)
        .json(&json!({ "snapshotId": snap_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_confirm.status(), 400);

    // Restore with confirm:true succeeds and restores v3 body.
    let restored_snap: Value = client
        .post(format!("{base}/db/snapshots/restore"))
        .header("x-console-internal", token)
        .json(&json!({ "snapshotId": snap_id, "confirm": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(restored_snap["ok"], true);
    assert!(restored_snap["preRestoreSnapshotId"].as_str().is_some());

    let got_after_restore: Value = client
        .get(format!("{base}/get?id={item_id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(got_after_restore["body"], "original body v1");

    // 5. Cleanup dryRun + execute on synthetic old log & legacy residual.
    fs::create_dir_all(paths.logs_dir()).unwrap();
    fs::write(paths.logs_dir().join("20200101.jsonl"), b"legacy log\n").unwrap();
    fs::write(paths.memory_dir.join("mem.bak.20200101.db"), b"old bak").unwrap();

    let dry: Value = client
        .post(format!("{base}/db/cleanup"))
        .header("x-console-internal", token)
        .json(&json!({
            "dryRun": true,
            "logsKeepDays": 14,
            "purgeLegacyResiduals": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dry["ok"], true);
    assert_eq!(dry["dryRun"], true);
    assert!(dry["estimatedFileBytes"].as_u64().unwrap() > 0);

    let exec: Value = client
        .post(format!("{base}/db/cleanup"))
        .header("x-console-internal", token)
        .json(&json!({
            "dryRun": false,
            "snapshotBefore": false,
            "logsKeepDays": 14,
            "purgeLegacyResiduals": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(exec["ok"], true);
    assert_eq!(exec["deletedFiles"], 2);
    assert!(!paths.logs_dir().join("20200101.jsonl").exists());
    assert!(!paths.memory_dir.join("mem.bak.20200101.db").exists());
}
