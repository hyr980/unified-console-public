use console_douyin::http_api::{build_router, DouyinState};
use console_shared::env::mint_internal_token;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;

#[tokio::test]
async fn douyin_defaults_off_internal_token_guards_config_and_avatar_whitelist() {
    let tmp = TempDir::new().unwrap();
    let data_root = tmp.path().to_path_buf();
    let token = mint_internal_token(&data_root);
    let mut state = DouyinState::new(data_root.join("douyin"), data_root);
    state.internal_token_env = token.clone();
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });

    let client = reqwest::Client::new();

    // 1. Default config is enabled=false, write=false, avatar=false -> business op blocked with 403
    let cfg: Value = client.get(format!("{base}/api/config")).send().await.unwrap().json().await.unwrap();
    assert_eq!(cfg["config"]["enabled"], false);
    assert_eq!(cfg["config"]["write"], false);
    assert_eq!(cfg["config"]["avatar"], false);

    let blocked = client.post(format!("{base}/api/auth/status")).json(&json!({})).send().await.unwrap();
    assert_eq!(blocked.status(), 403);

    // 2. POST /api/config without internal token -> 403
    let no_tok = client.post(format!("{base}/api/config")).json(&json!({ "enabled": true })).send().await.unwrap();
    assert_eq!(no_tok.status(), 403);

    // 3. POST /api/config with valid internal token -> 200
    let ok_tok = client
        .post(format!("{base}/api/config"))
        .header("x-console-internal", &token)
        .json(&json!({ "enabled": true, "avatar": true }))
        .send().await.unwrap();
    assert_eq!(ok_tok.status(), 200);

    // 4. avatar_call rejects non-avatar command prefix
    let bad_avatar: Value = client
        .post(format!("{base}/api/avatar/call"))
        .json(&json!({ "args": ["rm", "-rf", "/"] }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(bad_avatar["ok"], false);
    assert_eq!(bad_avatar["code"], "bad-args");
}

#[tokio::test]
async fn version_route_executes_version_flag() {
    let tmp = TempDir::new().unwrap();
    let data_root = tmp.path().to_path_buf();
    let token = mint_internal_token(&data_root);
    let mut state = DouyinState::new(data_root.join("douyin"), data_root.clone());
    state.internal_token_env = token.clone();
    #[cfg(windows)]
    let (cli, script) = (
        data_root.join("fake cli.cmd"),
        "@echo off\r\nif not \"%~1\"==\"--version\" exit /b 42\r\necho isolated-cli-version\r\n",
    );
    #[cfg(unix)]
    let (cli, script) = (
        data_root.join("fake cli"),
        "#!/bin/sh\n[ \"$1\" = \"--version\" ] || exit 42\necho isolated-cli-version\n",
    );
    std::fs::write(&cli, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    state.cli_bin = Some(cli);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap(); });

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    client
        .post(format!("{base}/api/config"))
        .header("x-console-internal", token)
        .json(&json!({ "enabled": true, "read": true }))
        .send().await.unwrap().error_for_status().unwrap();
    let version: Value = client
        .post(format!("{base}/api/cli/version"))
        .json(&json!({}))
        .send().await.unwrap().error_for_status().unwrap()
        .json().await.unwrap();
    assert_eq!(version["ok"], true, "{version}");
    assert_eq!(version["stdout"].as_str().unwrap().trim(), "isolated-cli-version");
}
