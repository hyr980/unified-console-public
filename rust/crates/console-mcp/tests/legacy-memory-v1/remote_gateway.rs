use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use console_mcp::remote_gateway::{
    parse_loopback_bind, serve_remote_gateway, sha256_hex, RemoteGatewayConfig, RemoteGatewayState,
    SCOPE_MAINT, SCOPE_STANDARD,
};
use console_mcp::server::McpServer;
use console_memory::db::MemoryPaths;
use console_memory::http_api::{build_router as build_memory_router, MemoryState};
use console_shared::env::{LocalLayout, Ports};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::Path;

const TEST_MAINT_TOKEN: &str = "maint-secret-token-for-isolated-e2e-verification-0123456789";

fn make_layout(dir: &tempfile::TempDir) -> LocalLayout {
    LocalLayout {
        repo_root: dir.path().to_path_buf(),
        data_root: dir.path().join("data"),
        models_root: dir.path().join("models"),
    }
}

fn write_maint_auth(data_root: &Path, agent_id: &str, token: &str) {
    std::fs::create_dir_all(data_root).unwrap();
    std::fs::write(
        data_root.join("maintenance-auth.json"),
        json!({ "agentId": agent_id, "token": token }).to_string(),
    )
    .unwrap();
}

async fn spawn_isolated_memory(data_root: &Path) -> (u16, tokio::task::JoinHandle<()>) {
    let paths = MemoryPaths::new(data_root.join("memory"), data_root.to_path_buf());
    let state = MemoryState::open(paths).unwrap();
    let app = build_memory_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    (port, handle)
}

fn make_gateway(
    dir: &tempfile::TempDir,
    mem_port: u16,
    enable_standard: bool,
    enable_maint: bool,
    maint_agent_id: &str,
    maint_token: Option<&str>,
    public_base_url: Option<&str>,
) -> RemoteGatewayState {
    let layout = make_layout(dir);
    let ports = Ports {
        control: 1,
        office: 1,
        memory: mem_port,
        media: 1,
        git: 1,
    };
    let srv = McpServer::new(
        "remote-std".to_string(),
        "remote-std".to_string(),
        "test-host".to_string(),
        layout,
        ports,
    );
    let cfg = RemoteGatewayConfig {
        enabled: true,
        bind_host: "127.0.0.1".to_string(),
        port: 0,
        public_base_url: public_base_url.map(str::to_string),
        enable_standard_toolkit: enable_standard,
        enable_maint_toolkit: enable_maint,
        standard_agent_id: Some("remote-std".to_string()),
        maint_agent_id: Some(maint_agent_id.to_string()),
        allowed_client_ids: Vec::new(),
        allowed_maint_client_ids: Vec::new(),
        modules: None,
    };
    RemoteGatewayState::with_maint_identity(
        srv,
        cfg,
        maint_agent_id,
        maint_token.map(str::to_string),
    )
}

async fn spawn_gateway(state: RemoteGatewayState) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let handle = tokio::spawn(async move {
        let _ = serve_remote_gateway(addr, state).await;
    });
    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
    (addr, handle)
}

fn hex_from_sha256_bytes(input: &[u8]) -> Vec<u8> {
    let hex = sha256_hex(input);
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn extract_nonce(html: &str) -> String {
    let marker = r#"name="nonce" value=""#;
    let start = html.find(marker).expect("consent HTML missing nonce") + marker.len();
    let end = html[start..].find('"').unwrap() + start;
    html[start..end].to_string()
}

fn extract_code_from_location(location: &str) -> String {
    let code_start = location.find("code=").expect("redirect missing code") + 5;
    location[code_start..]
        .split('&')
        .next()
        .unwrap()
        .to_string()
}

async fn run_oauth_pkce_handshake(
    client: &reqwest::Client,
    base: &str,
    client_id: &str,
    redirect_uri: &str,
    scope: Option<&str>,
    owner_code: Option<&str>,
    approve_maint: bool,
) -> (u16, Option<Value>) {
    let verifier = "v".repeat(64);
    let challenge = URL_SAFE_NO_PAD.encode(hex_from_sha256_bytes(verifier.as_bytes()));
    let mut query = vec![
        ("response_type", "code"),
        ("client_id", client_id),
        ("redirect_uri", redirect_uri),
        ("state", "st-1"),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
    ];
    if let Some(s) = scope {
        query.push(("scope", s));
    }
    let auth_resp = client
        .get(format!("{base}/oauth/authorize"))
        .query(&query)
        .send()
        .await
        .unwrap();
    let status = auth_resp.status().as_u16();
    if status != 200 {
        return (status, None);
    }
    assert_eq!(
        auth_resp
            .headers()
            .get("x-frame-options")
            .and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    let csp = auth_resp
        .headers()
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        csp.contains("frame-ancestors 'none'") && !csp.contains("form-action"),
        "CSP must keep frame-ancestors 'none' without blocking multi-hop OAuth form redirects: {csp}"
    );
    let html = auth_resp.text().await.unwrap();
    let nonce = extract_nonce(&html);
    let mut body = format!("nonce={nonce}&decision=approve");
    if let Some(oc) = owner_code {
        body.push_str(&format!("&owner_code={oc}"));
    }
    if approve_maint {
        body.push_str("&approve_maint=1");
    }
    let dec = client
        .post(format!("{base}/oauth/authorize/decision"))
        .body(body)
        .send()
        .await
        .unwrap();
    if dec.status() != 303 {
        return (dec.status().as_u16(), None);
    }
    let loc = dec.headers().get("location").unwrap().to_str().unwrap();
    if loc.contains("error=access_denied") {
        return (403, None);
    }
    let code = extract_code_from_location(loc);
    let tok_resp = client
        .post(format!("{base}/oauth/token"))
        .body(format!(
            "grant_type=authorization_code&code={code}&redirect_uri={redirect_uri}&client_id={client_id}&code_verifier={verifier}"
        ))
        .send()
        .await
        .unwrap();
    let tok_status = tok_resp.status().as_u16();
    let tok_json = tok_resp.json::<Value>().await.ok();
    (tok_status, tok_json)
}

#[test]
fn loopback_bind_and_default_config_and_sha256() {
    assert!(parse_loopback_bind("127.0.0.1:19399").is_ok());
    assert!(parse_loopback_bind("[::1]:19399").is_ok());
    assert!(parse_loopback_bind("0.0.0.0:19399").is_err());
    assert!(parse_loopback_bind("192.168.1.10:19399").is_err());

    let dir = tempfile::tempdir().unwrap();
    let cfg = RemoteGatewayConfig::load_or_default(dir.path());
    assert!(!cfg.enabled, "gateway must default to off");
    assert!(cfg.enable_standard_toolkit);
    assert!(!cfg.enable_maint_toolkit, "maint toolkit must default to off");

    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[tokio::test]
async fn metadata_x_forwarded_host_auth_gate_and_bearer_rotation() {
    let dir = tempfile::tempdir().unwrap();
    let state = make_gateway(&dir, 1, true, false, "keeper", None, None)
        .with_trusted_proxy_secret(Some("verified-tsnet-proxy-secret".to_string()));
    let (addr, task) = spawn_gateway(state.clone()).await;
    let base = format!("http://{addr}");
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    // 1. OAuth 2.1 discovery trusts X-Forwarded-Host ONLY with matching X-UC-Proxy-Secret (M13)
    let prm: Value = client
        .get(format!("{base}/.well-known/oauth-protected-resource"))
        .header("x-uc-proxy-secret", "verified-tsnet-proxy-secret")
        .header("x-forwarded-host", "uc-tunnel.example.ts.net:8443")
        .header("x-forwarded-proto", "https")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prm["resource"], "https://uc-tunnel.example.ts.net:8443/mcp");
    assert_eq!(prm["bearer_methods_supported"][0], "header");
    assert_eq!(prm["scopes_supported"], json!(["mcp:standard"]));

    let asm: Value = client
        .get(format!("{base}/.well-known/oauth-authorization-server"))
        .header("x-uc-proxy-secret", "verified-tsnet-proxy-secret")
        .header("x-forwarded-host", "uc-tunnel.example.ts.net:8443")
        .header("x-forwarded-proto", "https")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(asm["issuer"], "https://uc-tunnel.example.ts.net:8443");
    assert_eq!(
        asm["authorization_endpoint"],
        "https://uc-tunnel.example.ts.net:8443/oauth/authorize"
    );
    assert_eq!(
        asm["registration_endpoint"],
        "https://uc-tunnel.example.ts.net:8443/oauth/register"
    );
    assert_eq!(
        asm["token_endpoint"],
        "https://uc-tunnel.example.ts.net:8443/oauth/token"
    );
    assert_eq!(asm["code_challenge_methods_supported"][0], "S256");

    // 2. Unauthenticated POST/GET /mcp return 401 with WWW-Authenticate
    let unauth_post = client
        .post(format!("{base}/mcp"))
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_post.status(), 401);
    assert!(unauth_post.headers().contains_key("www-authenticate"));

    let unauth_get = client.get(format!("{base}/mcp")).send().await.unwrap();
    assert_eq!(unauth_get.status(), 401);

    // 3. Unknown path returns 404
    let nf = client.get(format!("{base}/unknown")).send().await.unwrap();
    assert_eq!(nf.status(), 404);

    // 4. Static Bearer token auth, standard toolkit filtering, maint/non-standard hard-reject
    let (tok_id, raw_tok) = state.generate_bearer_token("test-client").unwrap();
    let list_resp: Value = client
        .post(format!("{base}/mcp"))
        .bearer_auth(&raw_tok)
        .json(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let names: Vec<String> = list_resp["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    assert!(names.contains(&"memory_search".to_string()));
    assert!(names.contains(&"office_call".to_string()));
    let office = list_resp["result"]["tools"].as_array().unwrap().iter()
        .find(|t| t["name"] == "office_call").unwrap();
    let summary: String = office["description"].as_str().unwrap().chars().take(120).collect();
    for field in ["mentions", "replyPolicy", "silent", "needed", "none"] {
        assert!(summary.contains(field), "{summary}");
    }
    let ops = office["inputSchema"]["properties"]["tool"]["enum"].as_array().unwrap();
    assert!(!ops.contains(&json!("bind_session")));
    for op in ["send", "reply"] {
        assert!(ops.contains(&json!(op)));
        let response: Value = client.post(format!("{base}/mcp")).bearer_auth(&raw_tok)
            .json(&json!({"jsonrpc":"2.0","id":22,"method":"tools/call","params":{
                "name":"office_call","arguments":{"tool":"schema","args":{"name":op}}
            }})).send().await.unwrap().json().await.unwrap();
        let result: Value = serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        let schema = &result["tool"]["inputSchema"];
        for key in ["mentions","replyPolicy"] {
            assert!(schema["required"].as_array().unwrap().contains(&json!(key)));
        }
        assert_eq!(schema["properties"]["replyPolicy"]["enum"], json!(["silent","needed","none"]));
    }
    assert!(!names.contains(&"office_send".to_string()));
    assert!(!names.contains(&"office_members".to_string()));
    assert!(!names.contains(&"office_tools".to_string()));
    assert!(!names.contains(&"maint_status".to_string()));
    assert!(!names.contains(&"git_call".to_string()));
    assert!(!names.contains(&"bili_call".to_string()));

    for forbidden in ["maint_status", "maint_apply", "git_call", "bili_call", "office_send", "office_members", "office_tools"] {
        let resp: Value = client
            .post(format!("{base}/mcp"))
            .bearer_auth(&raw_tok)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": forbidden, "arguments": {} }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resp["error"]["code"], -32602, "expected -32602 for {forbidden}: {resp}");
    }

    // Rotate invalidates old token and enables new token
    let (_new_id, new_tok) = state.rotate_bearer_token(&tok_id).unwrap();
    let old_try = client
        .post(format!("{base}/mcp"))
        .bearer_auth(&raw_tok)
        .json(&json!({"jsonrpc":"2.0","id":4,"method":"ping","params":{}}))
        .send()
        .await
        .unwrap();
    assert_eq!(old_try.status(), 401);

    let new_try = client
        .post(format!("{base}/mcp"))
        .bearer_auth(&new_tok)
        .json(&json!({"jsonrpc":"2.0","id":5,"method":"ping","params":{}}))
        .send()
        .await
        .unwrap();
    assert_eq!(new_try.status(), 200);

    // Audit buffer records requests without leaking token strings
    let audit = state.audit_entries();
    assert!(!audit.is_empty());
    let serialized = serde_json::to_string(&audit).unwrap();
    assert!(!serialized.contains(&raw_tok));
    assert!(!serialized.contains(&new_tok));

    task.abort();
}

#[tokio::test]
async fn maint_switch_without_credential_cannot_mint_or_invoke_maint() {
    let dir = tempfile::tempdir().unwrap();
    // enable_maint = true, but NO maintenance credential passed into gateway process
    let state = make_gateway(&dir, 1, true, true, "keeper", None, Some("https://uc.example.ts.net"));
    let (addr, task) = spawn_gateway(state.clone()).await;
    let base = format!("http://{addr}");
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    // Metadata must NOT advertise mcp:maint when maintenance identity is not configured
    let prm: Value = client
        .get(format!("{base}/.well-known/oauth-protected-resource"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prm["scopes_supported"], json!(["mcp:standard"]));

    // Generating a maintenance bearer token must be rejected
    assert!(state
        .generate_bearer_token_with_scopes("bad-maint", vec![SCOPE_MAINT.to_string()])
        .is_err());

    // OAuth requesting mcp:maint must be rejected with 403
    let reg: Value = client
        .post(format!("{base}/oauth/register"))
        .json(&json!({
            "client_name": "Attempted Maint",
            "redirect_uris": ["https://example.test/cb"]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let (code, _) = run_oauth_pkce_handshake(
        &client,
        &base,
        reg["client_id"].as_str().unwrap(),
        "https://example.test/cb",
        Some(SCOPE_MAINT),
        Some(state.owner_consent_code()),
        true,
    )
    .await;
    assert_eq!(code, 403);

    // M9: Malformed redirect URIs (fragment, userinfo, traversal, non-loopback http) must be rejected
    for bad_uri in [
        "https://example.test/cb#frag",
        "https://user:pass@example.test/cb",
        "https://example.test/../escape",
        "http://evil.example/cb",
    ] {
        let bad_reg = client
            .post(format!("{base}/oauth/register"))
            .json(&json!({
                "client_name": "Bad Client",
                "redirect_uris": [bad_uri]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_reg.status(), 400, "expected 400 for bad redirect_uri {bad_uri}");
    }

    task.abort();
}

#[tokio::test]
async fn e2e_isolated_synthetic_memory_per_client_scope_oauth_maint_lifecycle_and_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let data_root = dir.path().join("data");
    write_maint_auth(&data_root, "designated-keeper", TEST_MAINT_TOKEN);
    let (mem_port, mem_task) = spawn_isolated_memory(&data_root).await;

    let mem_base = format!("http://127.0.0.1:{mem_port}");
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    // Seed synthetic data into the isolated memory DB:
    // 1) One synthetic memory item for standard read-only `memory_search` verification
    let seed_mem = client
        .post(format!("{mem_base}/pool"))
        .header("x-mem3-agent", "remote-std")
        .json(&json!({
            "workspace": "D:/synthetic-workspace",
            "kind": "rule",
            "body": "[2026-12-25] 合成隔离测试标记 ALPHA-991",
            "scope": "user-global"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(seed_mem.status(), 200);

    // 2) Synthetic user/assistant transcript turns for real `maint_status -> maint_claim -> maint_apply`
    let base_ts = chrono::Utc::now().timestamp_millis() - 10_000;
    let ingest = client
        .post(format!("{mem_base}/transcript/ingest"))
        .header("x-mem3-agent", "remote-std")
        .json(&json!({
            "host": "antigravity",
            "agentId": "remote-std",
            "sessionId": "synth-sess-1",
            "workspace": "D:/synthetic-workspace",
            "title": "Synthetic E2E",
            "messages": [
                { "msgSeq": 1, "msgUid": "synth:1", "role": "user", "body": "以后合成项目发布前必须执行隔离验收。", "tsMs": base_ts },
                { "msgSeq": 2, "msgUid": "synth:2", "role": "assistant", "body": "明白，已记录该约定。", "tsMs": base_ts + 5_000 }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ingest.status(), 200);

    // -----------------------------------------------------------------------
    // A. Independent backend verification: wrong maintainer agentId or wrong token rejected by console-memory
    // -----------------------------------------------------------------------
    let wrong_agent_state = make_gateway(
        &dir,
        mem_port,
        false,
        true,
        "wrong-agent",
        Some(TEST_MAINT_TOKEN),
        Some("https://uc-tunnel.example.ts.net"),
    );
    let (wrong_addr, wrong_task) = spawn_gateway(wrong_agent_state.clone()).await;
    let (_, wrong_maint_tok) = wrong_agent_state
        .generate_bearer_token_with_scopes("wrong-owner", vec![SCOPE_MAINT.to_string()])
        .unwrap();
    let wrong_resp: Value = client
        .post(format!("http://{wrong_addr}/mcp"))
        .bearer_auth(&wrong_maint_tok)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "maint_status", "arguments": {} }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        wrong_resp["result"]["isError"] == true
            || wrong_resp["result"]["structuredContent"]["ok"] == false,
        "console-memory must reject wrong maintainer agentId: {wrong_resp}"
    );
    wrong_task.abort();

    // -----------------------------------------------------------------------
    // B. Properly configured gateway: BOTH standard + maint enabled, dedicated maintainer identity
    // -----------------------------------------------------------------------
    let state = make_gateway(
        &dir,
        mem_port,
        true,
        true,
        "designated-keeper",
        Some(TEST_MAINT_TOKEN),
        Some("https://uc-tunnel.example.ts.net"),
    );
    // Persist initial config to disk so we can test live disk hot-reload later.
    state.config().save(&data_root).unwrap();
    let (addr, task) = spawn_gateway(state.clone()).await;
    let base = format!("http://{addr}");

    // 1. Register an ORDINARY OAuth client (standard chat client)
    let std_reg: Value = client
        .post(format!("{base}/oauth/register"))
        .json(&json!({
            "client_name": "Ordinary Web Client",
            "redirect_uris": ["https://ordinary.example/cb"]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let std_client_id = std_reg["client_id"].as_str().unwrap();

    // H1: Without local owner approval code, OAuth consent approval must be rejected (403)
    let (no_owner_status, _) = run_oauth_pkce_handshake(
        &client,
        &base,
        std_client_id,
        "https://ordinary.example/cb",
        None,
        None,
        false,
    )
    .await;
    assert_eq!(no_owner_status, 403);

    // Ordinary client completes OAuth with valid local owner code -> defaults STRICTLY to `mcp:standard`
    let (std_tok_status, std_tok_val) = run_oauth_pkce_handshake(
        &client,
        &base,
        std_client_id,
        "https://ordinary.example/cb",
        None,
        Some(state.owner_consent_code()),
        false,
    )
    .await;
    assert_eq!(std_tok_status, 200);
    let std_tok_json = std_tok_val.unwrap();
    assert_eq!(std_tok_json["scope"], SCOPE_STANDARD);
    let std_access = std_tok_json["access_token"].as_str().unwrap().to_string();
    let std_refresh = std_tok_json["refresh_token"].as_str().unwrap().to_string();

    // Refresh token must NOT escalate from `mcp:standard` to `mcp:maint`
    let escalate = client
        .post(format!("{base}/oauth/token"))
        .body(format!(
            "grant_type=refresh_token&refresh_token={std_refresh}&client_id={std_client_id}&scope=mcp:maint"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(escalate.status(), 400);

    // Ordinary client can call read-only standard tools (`now` and `memory_search`)
    let now_call: Value = client
        .post(format!("{base}/mcp"))
        .bearer_auth(&std_access)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": { "name": "now", "arguments": {} }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        now_call["result"]["structuredContent"]["iso"].as_str().is_some(),
        "expected valid `now` read-only result: {now_call}"
    );

    let search: Value = client
        .post(format!("{base}/mcp"))
        .bearer_auth(&std_access)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": { "name": "memory_search", "arguments": { "query": "ALPHA-991" } }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let search_text = search.to_string();
    assert!(
        search_text.contains("ALPHA-991"),
        "expected synthetic memory hit in memory_search: {search_text}"
    );

    // CRITICAL: Even while maint toolkit is enabled on the gateway, the ordinary client
    // MUST NOT discover or invoke any maintenance tool!
    let std_list: Value = client
        .post(format!("{base}/mcp"))
        .bearer_auth(&std_access)
        .json(&json!({"jsonrpc":"2.0","id":12,"method":"tools/list","params":{}}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let std_names: Vec<String> = std_list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    assert!(
        !std_names.iter().any(|n| n.starts_with("maint_")),
        "ordinary client saw maint tools: {std_names:?}"
    );

    let std_call_maint: Value = client
        .post(format!("{base}/mcp"))
        .bearer_auth(&std_access)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": { "name": "maint_status", "arguments": {} }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(std_call_maint["error"]["code"], -32602);

    // H2 & M7: Remote `memory_call` / `office_call` sub-tool allowlist blocks non-remote sub-tools
    for blocked_mem_sub in ["transcript_search", "transcript_context", "console_switch_session", "episodic_draft", "feel"] {
        let resp: Value = client
            .post(format!("{base}/mcp"))
            .bearer_auth(&std_access)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 14,
                "method": "tools/call",
                "params": { "name": "memory_call", "arguments": { "tool": blocked_mem_sub, "args": {} } }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resp["error"]["code"], -32602, "memory_call sub-tool {blocked_mem_sub} must be blocked: {resp}");
    }
    let blocked_office: Value = client
        .post(format!("{base}/mcp"))
        .bearer_auth(&std_access)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 15,
            "method": "tools/call",
            "params": { "name": "office_call", "arguments": { "tool": "kick_member", "args": {} } }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(blocked_office["error"]["code"], -32602);

    // 2. Register a DEDICATED MAINTENANCE OAuth client
    let maint_reg: Value = client
        .post(format!("{base}/oauth/register"))
        .json(&json!({
            "client_name": "Dedicated Maintainer Client",
            "redirect_uris": ["https://maint.example/cb"]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let maint_client_id = maint_reg["client_id"].as_str().unwrap();

    // H1: Empty `allowed_maint_client_ids` fails closed (403) until client is explicitly allowlisted
    let (unlisted_status, _) = run_oauth_pkce_handshake(
        &client,
        &base,
        maint_client_id,
        "https://maint.example/cb",
        Some(SCOPE_MAINT),
        Some(state.owner_consent_code()),
        true,
    )
    .await;
    assert_eq!(unlisted_status, 403);

    // Explicitly allowlist the dedicated maintenance client ID and persist config
    state.allow_maint_client_id(maint_client_id);
    state.config().save(&data_root).unwrap();

    // Without explicit `approve_maint=1` checkbox, `mcp:maint`-only request is denied
    let (no_check_status, _) = run_oauth_pkce_handshake(
        &client,
        &base,
        maint_client_id,
        "https://maint.example/cb",
        Some(SCOPE_MAINT),
        Some(state.owner_consent_code()),
        false,
    )
    .await;
    assert_eq!(no_check_status, 403);

    // With explicit `approve_maint=1` + local owner code, receives `mcp:maint` scoped access token
    let (maint_tok_status, maint_tok_val) = run_oauth_pkce_handshake(
        &client,
        &base,
        maint_client_id,
        "https://maint.example/cb",
        Some(SCOPE_MAINT),
        Some(state.owner_consent_code()),
        true,
    )
    .await;
    assert_eq!(maint_tok_status, 200);
    let maint_tok_json = maint_tok_val.unwrap();
    assert_eq!(maint_tok_json["scope"], SCOPE_MAINT);
    let maint_access = maint_tok_json["access_token"].as_str().unwrap().to_string();

    // Dedicated maintainer sees all 7 base + 3 static-organize maintenance tools, and NO standard tools
    let maint_list: Value = client
        .post(format!("{base}/mcp"))
        .bearer_auth(&maint_access)
        .json(&json!({"jsonrpc":"2.0","id":20,"method":"tools/list","params":{}}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let maint_names: Vec<String> = maint_list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(maint_names.len(), 10, "expected 7 base + 3 static maint tools: {maint_names:?}");
    assert!(maint_names.contains(&"maint_status".to_string()));
    assert!(maint_names.contains(&"maint_claim".to_string()));
    assert!(maint_names.contains(&"maint_apply".to_string()));
    assert!(maint_names.contains(&"maint_category_register".to_string()));
    assert!(!maint_names.contains(&"office_send".to_string()));

    // Real isolated synthetic memory: maint_status -> maint_claim -> maint_apply
    let m_status: Value = client
        .post(format!("{base}/mcp"))
        .bearer_auth(&maint_access)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "tools/call",
            "params": { "name": "maint_status", "arguments": {} }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(m_status["result"]["structuredContent"]["ok"], true, "maint_status failed: {m_status}");
    assert_eq!(
        m_status["result"]["structuredContent"]["extract"]["unextractedMessages"],
        2
    );

    let m_claim: Value = client
        .post(format!("{base}/mcp"))
        .bearer_auth(&maint_access)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 22,
            "method": "tools/call",
            "params": { "name": "maint_claim", "arguments": { "kind": "extract", "force": true } }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let claim_body = &m_claim["result"]["structuredContent"];
    assert_eq!(claim_body["ok"], true, "maint_claim failed: {m_claim}");
    assert_eq!(claim_body["claimed"], true, "maint_claim not claimed: {m_claim}");
    let task_id = claim_body["taskId"].as_str().unwrap();
    let lease_token = claim_body["token"].as_str().unwrap();
    let user_tx_id = claim_body["transcripts"][0]["txId"].as_i64().unwrap();

    let m_apply: Value = client
        .post(format!("{base}/mcp"))
        .bearer_auth(&maint_access)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 23,
            "method": "tools/call",
            "params": {
                "name": "maint_apply",
                "arguments": {
                    "op": "apply",
                    "taskId": task_id,
                    "token": lease_token,
                    "result": {
                        "entries": [{
                            "action": "write",
                            "stance": "decision",
                            "eventKind": "rule",
                            "category": "约定",
                            "body": "[2026-12-25] 合成项目发布前必须执行隔离验收",
                            "sourceTxIds": [user_tx_id]
                        }]
                    }
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        m_apply["result"]["structuredContent"]["ok"], true,
        "maint_apply failed: {m_apply}"
    );

    // -----------------------------------------------------------------------
    // C. Live config reload & revocation enforcement (no fake-green UI)
    // -----------------------------------------------------------------------
    // 1) Turning off `enableMaintToolkit` in config.json immediately blocks existing maint token
    let mut cfg_off_maint = state.config();
    cfg_off_maint.enable_maint_toolkit = false;
    cfg_off_maint.save(&data_root).unwrap();

    let after_maint_off: Value = client
        .post(format!("{base}/mcp"))
        .bearer_auth(&maint_access)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 30,
            "method": "tools/call",
            "params": { "name": "maint_status", "arguments": {} }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after_maint_off["error"]["code"], -32602);

    // 2) Revoking the OAuth client's tokens immediately returns 401
    let revoked_cnt = state.revoke_oauth_client_tokens(maint_client_id).unwrap();
    assert!(revoked_cnt >= 2);
    let after_revoke = client
        .post(format!("{base}/mcp"))
        .bearer_auth(&maint_access)
        .json(&json!({"jsonrpc":"2.0","id":31,"method":"ping","params":{}}))
        .send()
        .await
        .unwrap();
    assert_eq!(after_revoke.status(), 401);

    // 3) Disabling the gateway (`enabled: false`) in config.json immediately rejects even valid standard tokens with 503
    let mut cfg_disabled = state.config();
    cfg_disabled.enabled = false;
    cfg_disabled.save(&data_root).unwrap();

    let after_disable = client
        .post(format!("{base}/mcp"))
        .bearer_auth(&std_access)
        .json(&json!({"jsonrpc":"2.0","id":32,"method":"ping","params":{}}))
        .send()
        .await
        .unwrap();
    assert_eq!(after_disable.status(), 503);

    task.abort();
    mem_task.abort();
}

#[tokio::test]
async fn m10_m13_m8_and_oauth_refresh_reuse_allowlist_recheck() {
    let dir = tempfile::tempdir().unwrap();
    let data_root = dir.path().join("data");
    write_maint_auth(&data_root, "designated-keeper", TEST_MAINT_TOKEN);
    let (mem_port, mem_task) = spawn_isolated_memory(&data_root).await;

    // 1. M13 + /healthz minimal disclosure (no public_base_url configured, bound proxy secret)
    let state = make_gateway(
        &dir,
        mem_port,
        true,
        true,
        "designated-keeper",
        Some(TEST_MAINT_TOKEN),
        None,
    )
    .with_trusted_proxy_secret(Some("real-proxy-secret-abc123".to_string()));
    state.config().save(&data_root).unwrap();
    let (addr, task) = spawn_gateway(state.clone()).await;
    let base = format!("http://{addr}");
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    // /healthz must not disclose internal agent IDs
    let hz: Value = client
        .get(format!("{base}/healthz"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hz["ok"], true);
    assert!(hz.get("standardAgentId").is_none());
    assert!(hz.get("maintAgentId").is_none());

    // M13 counterexample A: Arbitrary `.ts.net` host WITHOUT verified proxy secret must be REJECTED
    let arbitrary_tsnet: Value = client
        .get(format!("{base}/.well-known/oauth-authorization-server"))
        .header("x-forwarded-host", "evil.tail9999.ts.net")
        .header("x-forwarded-proto", "https")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !arbitrary_tsnet["issuer"].as_str().unwrap().contains("evil.tail9999.ts.net"),
        "arbitrary .ts.net without proxy secret must be rejected: {arbitrary_tsnet}"
    );

    // M13 counterexample B: Forged `x-uc-forwarded-by: uc-tsnet` + wrong proxy secret must be REJECTED
    let forged_hdr: Value = client
        .get(format!("{base}/.well-known/oauth-authorization-server"))
        .header("host", "evil.attacker.test")
        .header("x-uc-forwarded-by", "uc-tsnet")
        .header("x-uc-proxy-secret", "wrong-secret")
        .header("x-forwarded-host", "forged.tail1234.ts.net")
        .header("x-forwarded-proto", "https")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !forged_hdr["issuer"].as_str().unwrap().contains("forged.tail1234.ts.net")
            && !forged_hdr["issuer"].as_str().unwrap().contains("evil.attacker.test"),
        "forged header or wrong proxy secret must be rejected: {forged_hdr}"
    );

    // M13 positive case: Valid `X-UC-Proxy-Secret` binds origin and forces https
    let trusted: Value = client
        .get(format!("{base}/.well-known/oauth-authorization-server"))
        .header("x-uc-proxy-secret", "real-proxy-secret-abc123")
        .header("x-forwarded-host", "uc-node.tail1234.ts.net:8443")
        .header("x-forwarded-proto", "http")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(trusted["issuer"], "https://uc-node.tail1234.ts.net:8443");

    // M13 pinned config precedence: `public_base_url` overrides even a valid proxy secret header
    let pinned_state = make_gateway(
        &dir,
        mem_port,
        true,
        false,
        "designated-keeper",
        None,
        Some("https://pinned.example.ts.net"),
    )
    .with_trusted_proxy_secret(Some("real-proxy-secret-abc123".to_string()));
    let (pinned_addr, pinned_task) = spawn_gateway(pinned_state).await;
    let pinned_meta: Value = client
        .get(format!("http://{pinned_addr}/.well-known/oauth-authorization-server"))
        .header("x-uc-proxy-secret", "real-proxy-secret-abc123")
        .header("x-forwarded-host", "other.tail1234.ts.net:8443")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pinned_meta["issuer"], "https://pinned.example.ts.net");
    pinned_task.abort();

    // 2. OAuth refresh: client_id required, reuse revokes all client tokens, allowlist re-checked
    let reg: Value = client
        .post(format!("{base}/oauth/register"))
        .json(&json!({
            "client_name": "Maint Client",
            "redirect_uris": ["https://maint.example/cb"]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let cid = reg["client_id"].as_str().unwrap();
    state.allow_maint_client_id(cid);
    state.config().save(&data_root).unwrap();

    let (st, tok_val) = run_oauth_pkce_handshake(
        &client,
        &base,
        cid,
        "https://maint.example/cb",
        Some(SCOPE_MAINT),
        Some(state.owner_consent_code()),
        true,
    )
    .await;
    assert_eq!(st, 200);
    let tok1 = tok_val.unwrap();
    let rt1 = tok1["refresh_token"].as_str().unwrap().to_string();

    // Missing client_id must be rejected
    let missing_cid = client
        .post(format!("{base}/oauth/token"))
        .body(format!("grant_type=refresh_token&refresh_token={rt1}"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_cid.status(), 400);

    // Mismatched client_id must be rejected
    let wrong_cid = client
        .post(format!("{base}/oauth/token"))
        .body(format!("grant_type=refresh_token&refresh_token={rt1}&client_id=other_client"))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_cid.status(), 400);

    // Legitimate refresh succeeds and rotates rt1 -> rt2
    let refresh_ok = client
        .post(format!("{base}/oauth/token"))
        .body(format!("grant_type=refresh_token&refresh_token={rt1}&client_id={cid}"))
        .send()
        .await
        .unwrap();
    assert_eq!(refresh_ok.status(), 200);
    let tok2: Value = refresh_ok.json().await.unwrap();
    let at2 = tok2["access_token"].as_str().unwrap().to_string();
    let rt2 = tok2["refresh_token"].as_str().unwrap().to_string();

    // Reusing already-rotated rt1 triggers reuse detection and revokes at2 + rt2 immediately
    let replay = client
        .post(format!("{base}/oauth/token"))
        .body(format!("grant_type=refresh_token&refresh_token={rt1}&client_id={cid}"))
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), 400);

    let at2_after_replay = client
        .post(format!("{base}/mcp"))
        .bearer_auth(&at2)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"ping","params":{}}))
        .send()
        .await
        .unwrap();
    assert_eq!(at2_after_replay.status(), 401, "reuse detection must revoke active access tokens");

    let rt2_after_replay = client
        .post(format!("{base}/oauth/token"))
        .body(format!("grant_type=refresh_token&refresh_token={rt2}&client_id={cid}"))
        .send()
        .await
        .unwrap();
    assert_eq!(rt2_after_replay.status(), 400, "reuse detection must revoke active refresh tokens");

    // Fresh handshake, then remove cid from allowed_maint_client_ids -> refresh must be denied (403)
    let (st3, tok3_val) = run_oauth_pkce_handshake(
        &client,
        &base,
        cid,
        "https://maint.example/cb",
        Some(SCOPE_MAINT),
        Some(state.owner_consent_code()),
        true,
    )
    .await;
    assert_eq!(st3, 200);
    let rt3 = tok3_val.unwrap()["refresh_token"].as_str().unwrap().to_string();

    let mut cfg_rm = state.config();
    cfg_rm.allowed_maint_client_ids.clear();
    cfg_rm.save(&data_root).unwrap();

    let denied_refresh = client
        .post(format!("{base}/oauth/token"))
        .body(format!("grant_type=refresh_token&refresh_token={rt3}&client_id={cid}"))
        .send()
        .await
        .unwrap();
    assert_eq!(denied_refresh.status(), 403, "removing client from maint allowlist must block refresh");

    // 3. M10: Concurrent TokenFileLock mutations across independent writers lose zero updates
    let (seed_id, _) = state.generate_bearer_token("seed").unwrap();
    let dr_clone = data_root.clone();
    let st_clone = state.clone();
    let t1 = std::thread::spawn(move || {
        for i in 0..5 {
            let _ = st_clone.generate_bearer_token(format!("gw-{i}")).unwrap();
        }
    });
    let t2 = std::thread::spawn(move || {
        // Simulate external desktop UI revoking `seed_id` under the shared OS file lock.
        let _lock = console_mcp::remote_gateway::TokenFileLock::acquire(&dr_clone).unwrap();
        let mut store = console_mcp::remote_gateway::TokenStore::load(&dr_clone);
        for e in &mut store.bearer_tokens {
            if e.id == seed_id {
                e.revoked_at_ms = Some(12345);
            }
        }
        store.save(&dr_clone).unwrap();
    });
    t1.join().unwrap();
    t2.join().unwrap();
    let listed = state.list_bearer_tokens();
    assert_eq!(listed.len(), 6, "concurrent RMW must preserve all 6 bearer tokens");
    assert!(
        listed.iter().any(|t| t.label == "seed" && t.revoked),
        "external revocation must never be resurrected"
    );

    // 4. M8: In-memory prune_expired removes expired entries and enforces hard cap
    let mut mem_store = console_mcp::remote_gateway::TokenStore::default();
    let now = chrono::Utc::now().timestamp_millis();
    for i in 0..300 {
        mem_store.access_tokens.push(console_mcp::remote_gateway::IssuedToken {
            token_hash: format!("h_{i}"),
            client_id: "c1".into(),
            scope: SCOPE_STANDARD.into(),
            expires_at_ms: if i < 20 { now - 1000 } else { now + 60_000 + i },
            revoked: false,
        });
    }
    mem_store.prune_expired(now);
    assert!(mem_store.access_tokens.len() <= 256, "access_tokens must be capped in memory");
    assert!(mem_store.access_tokens.iter().all(|t| t.expires_at_ms > now));

    task.abort();
    mem_task.abort();
}
