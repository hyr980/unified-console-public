//! Native Rust Codex host runtime: owns the loopback callback listener,
//! reporting, Office v2 durable wake/receipts, personal Dot direct wake,
//! periodic usage & optional transcript collection, and Hook CLI subcommands.
//! Zero Node.js dependency and no extra daemon process.

pub mod config;
pub mod crypto;
pub mod dot;
pub mod hooks;
pub(crate) mod native_handover;
pub mod office_v2;
pub mod prompt_scope;
pub mod queue;
pub mod transcript;
pub mod usage;
pub mod wake;
pub mod workspaces;

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, OriginalUri, State},
    http::{HeaderMap, Method, StatusCode},
    Json, Router,
};
use chrono::Utc;
use config::CodexConfig;
use console_shared::identity::is_valid_agent_id;
use console_shared::store::write_json_atomic;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::time::sleep;
use wake::WakeState;

struct Host {
    cfg: CodexConfig,
    wake_state: WakeState,
    started_at: String,
    host_port: String,
    key: String,
    active: Semaphore,
}

impl Host {
    fn status_json(&self) -> Value {
        let cli_available = !self.cfg.codex_exe.as_os_str().is_empty() && self.cfg.codex_exe.is_file();
        json!({
            "ok": true,
            "service": "codex-console-host",
            "startedAt": self.started_at,
            "runtime": "rust",
            "state": {
                "agentId": self.cfg.agent_id,
                "consoleUrl": self.cfg.console_url,
                "dataRoot": self.cfg.data_root.to_string_lossy().to_ascii_lowercase(),
                "hostPort": self.host_port,
                "wakeSupported": cli_available,
                "deliveryCapability": if cli_available { "cli-queue" } else { "unavailable" },
                "codexCliAvailable": cli_available,
                "threadId": "",
                "gardenSteerSupported": false,
                "gardenSameTurnHook": false,
                "activeTurn": Value::Null,
                "officeSteerSupported": false,
            }
        })
    }
}

pub(crate) fn is_loopback_host_header(raw: &str) -> bool {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return false;
    }
    let host = if let Some(rest) = trimmed.strip_prefix('[') {
        match rest.split_once(']') {
            Some((ipv6, suffix)) => {
                if !suffix.is_empty() && !(suffix.starts_with(':') && suffix[1..].bytes().all(|b| b.is_ascii_digit())) {
                    return false;
                }
                ipv6
            }
            None => return false,
        }
    } else if let Some((h, p)) = trimmed.rsplit_once(':') {
        if !p.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        h
    } else {
        trimmed.as_str()
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

pub(crate) fn is_allowed_origin_header(raw: &str) -> bool {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed == "null" {
        return false;
    }
    if matches!(
        trimmed.as_str(),
        "tauri://localhost" | "http://tauri.localhost" | "https://tauri.localhost"
    ) {
        return true;
    }
    let Some(rest) = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
    else {
        return false;
    };
    if rest.contains('/') || rest.contains('?') || rest.contains('#') || rest.contains('@') {
        return false;
    }
    is_loopback_host_header(rest)
}

pub(crate) fn check_local_http_guard(headers: &HeaderMap, is_mutating: bool, has_body: bool) -> bool {
    if let Some(host) = headers.get("host").and_then(|h| h.to_str().ok()) {
        if !is_loopback_host_header(host) {
            return false;
        }
    }
    if let Some(origin) = headers.get("origin").and_then(|h| h.to_str().ok()) {
        if !is_allowed_origin_header(origin) {
            return false;
        }
    }
    if is_mutating && has_body {
        let ct = headers
            .get("content-type")
            .and_then(|h| h.to_str().ok())
            .unwrap_or("");
        let media = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        if media != "application/json" {
            return false;
        }
    }
    true
}

async fn callback(
    State(host): State<Arc<Host>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    bytes: Bytes,
) -> (StatusCode, Json<Value>) {
    let error = |code| (code, Json(json!({"ok": false})));
    if !check_local_http_guard(&headers, method == Method::POST, !bytes.is_empty()) {
        return error(StatusCode::FORBIDDEN);
    }
    if method == Method::GET && uri.path() == "/console/status" {
        return (StatusCode::OK, Json(host.status_json()));
    }
    if !matches!(
        (method.as_str(), uri.path()),
        (
            "GET",
            "/console/workspaces" | "/console/wake/receipt" | "/dsh-office/wake/receipt"
        ) | (
            "POST",
            "/console/wake"
                | "/console/dot/wake"
                | "/console/steer"
                | "/console/steer-direct"
                | "/dsh-office/wake"
                | "/dsh-office/online"
                | "/dsh-office/challenge"
                | "/dsh-office/connect"
                | "/dsh-office/interrupt"
        )
    ) {
        return error(StatusCode::NOT_FOUND);
    }

    let auth_header = headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    if uri.path() == "/console/dot/wake" {
        let expected = format!("Bearer {}", host.key);
        if !crypto::constant_time_eq(auth_header.as_bytes(), expected.as_bytes()) {
            return error(StatusCode::FORBIDDEN);
        }
    } else if matches!(
        uri.path(),
        "/console/wake"
            | "/dsh-office/wake"
            | "/dsh-office/online"
            | "/dsh-office/interrupt"
            | "/console/steer"
            | "/console/steer-direct"
    ) && !office_v2::internal_authenticated(&host.cfg, &headers)
    {
        return error(StatusCode::FORBIDDEN);
    }

    let Ok(_permit) = host.active.try_acquire() else {
        return error(StatusCode::SERVICE_UNAVAILABLE);
    };

    let body: Value = if bytes.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(b) => b,
            Err(_) => return error(StatusCode::BAD_REQUEST),
        }
    };

    if uri.path() == "/console/dot/wake" {
        let (status, detail) = dot::wake_dot_detailed(&host.cfg, &body, auth_header, &host.key).await;
        let code = if status == "rejected" {
            StatusCode::FORBIDDEN
        } else {
            StatusCode::OK
        };
        return (code, Json(json!({"status": status, "detail": detail})));
    }

    let (status_u16, data) =
        wake::dispatch(&host.cfg, &host.wake_state, &method, &uri, &headers, &body).await;
    let status = StatusCode::from_u16(status_u16).unwrap_or(StatusCode::BAD_GATEWAY);
    (status, Json(data))
}

async fn periodic_usage(cfg: CodexConfig) {
    loop {
        usage::report_codex_usage(&cfg).await;
        sleep(Duration::from_secs(300)).await;
    }
}

async fn periodic_transcript(cfg: CodexConfig) {
    loop {
        // Tokio task-local request identities are not inherited by spawned tasks.
        // Bind the collector to its own trusted native host identity on every scan.
        crate::memory_v2_host::with_request_identity(
            &cfg.agent_id, false, false, &cfg.data_root, transcript::scan_once(&cfg)
        ).await;
        sleep(Duration::from_secs(30)).await;
    }
}

pub async fn run(agent: String, root: std::path::PathBuf) {
    let cfg = CodexConfig::load();
    if !is_valid_agent_id(&agent) || cfg.agent_id != agent || cfg.data_root != root {
        eprintln!("Codex host instance mismatch");
        return;
    }
    let port = if cfg.callback_host == "127.0.0.1" {
        cfg.callback_port
    } else {
        0
    };
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
    else {
        return;
    };

    let identity_base = json!({
        "id": cfg.agent_id,
        "nick": cfg.nick,
        "model": cfg.model,
        "wakeQueueDb": cfg.queue_db.to_string_lossy(),
    });
    let workspaces = Value::Array(workspaces::collect_codex_workspaces(&cfg.codex_home));

    if port == 0 {
        tokio::spawn(periodic_usage(cfg.clone()));
        if cfg.transcript_ingest_enabled {
            tokio::spawn(periodic_transcript(cfg.clone()));
        }
        while !report(&client, &cfg.console_url, &agent, &identity_base, Some(&workspaces)).await {
            sleep(Duration::from_secs(5)).await;
        }
        return;
    }

    let data_root_lower = cfg.data_root.to_string_lossy().to_ascii_lowercase();
    let socket = loop {
        match TcpListener::bind(("127.0.0.1", port)).await {
            Ok(listener) => break listener,
            Err(_) => {
                if let Ok(resp) = client
                    .get(format!("http://127.0.0.1:{port}/console/status"))
                    .send()
                    .await
                {
                    if let Ok(v) = resp.json::<Value>().await {
                        if v["service"] == "codex-console-host"
                            && v["state"]["agentId"] == agent
                            && v["state"]["consoleUrl"] == cfg.console_url
                            && v["state"]["dataRoot"] == data_root_lower
                        {
                            sleep(Duration::from_secs(5)).await;
                            continue;
                        }
                    }
                }
                if let Ok(other) = TcpListener::bind(("127.0.0.1", 0)).await {
                    break other;
                }
                sleep(Duration::from_secs(5)).await;
            }
        }
    };
    let Ok(addr) = socket.local_addr() else {
        return;
    };

    let key = format!(
        "{:032x}{:032x}",
        rand::random::<u128>(),
        rand::random::<u128>()
    );
    let host_port = addr.to_string();
    let host = Arc::new(Host {
        cfg: cfg.clone(),
        wake_state: WakeState::new(),
        started_at: Utc::now().to_rfc3339(),
        host_port: host_port.clone(),
        key: key.clone(),
        active: Semaphore::new(4),
    });

    let router = Router::new()
        .fallback(callback)
        .layer(DefaultBodyLimit::max(65536))
        .with_state(host);
    tokio::spawn(async move {
        let _ = axum::serve(socket, router).await;
    });

    tokio::spawn(periodic_usage(cfg.clone()));
    if cfg.transcript_ingest_enabled {
        tokio::spawn(periodic_transcript(cfg.clone()));
    }

    let mut identity = identity_base;
    identity["host"] = json!(host_port);
    let runtime_path = cfg.state_dir.join("wake-runtime.json");
    let dot_listener_path = root
        .join("control")
        .join("codex-dots")
        .join(format!("{agent}.listener"));
    let mut initial = true;
    loop {
        let now = Utc::now();
        let _ = write_json_atomic(
            &runtime_path,
            &json!({
                "agentId": agent,
                "hostPort": host_port,
                "pid": std::process::id(),
                "consoleUrl": cfg.console_url,
                "dataRoot": data_root_lower,
                "updatedAt": now.to_rfc3339(),
            }),
        );
        let _ = write_json_atomic(
            &dot_listener_path,
            &json!({
                "key": key,
                "port": addr.port(),
                "updated": now.timestamp_millis(),
            }),
        );
        let ws = initial.then_some(&workspaces);
        let registered = report(&client, &cfg.console_url, &agent, &identity, ws).await;
        if registered {
            initial = false;
        }
        sleep(Duration::from_secs(if registered { 60 } else { 5 })).await;
    }
}

async fn report(
    client: &reqwest::Client,
    base: &str,
    agent: &str,
    identity: &Value,
    workspaces: Option<&Value>,
) -> bool {
    let registered = client
        .post(format!("{base}/agents"))
        .json(identity)
        .send()
        .await
        .is_ok_and(|r| r.status().is_success());
    if !registered {
        return false;
    }
    let Some(ws) = workspaces else {
        return true;
    };
    client
        .post(format!("{base}/agents/{agent}/workspaces"))
        .json(&json!({
            "workspaces": ws,
            "updatedAt": Utc::now().timestamp_millis(),
        }))
        .send()
        .await
        .is_ok_and(|r| r.status().is_success())
}

#[cfg(test)] mod periodic_capture_test;
