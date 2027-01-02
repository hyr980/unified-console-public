//! Native Rust Antigravity host runtime: owns the loopback callback listener,
//! agent/session reporting, wake queue & receipts, periodic usage reporting,
//! and lifecycle hook CLI. Zero Node.js dependency and no extra daemon process.

pub mod config;
pub mod hooks;
pub mod nudge;
pub mod prompt_scope;
pub mod switch;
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
use config::AgyConfig;
use console_shared::identity::is_valid_agent_id;
use console_shared::store::write_json_atomic;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::time::sleep;

struct AgyHost {
    cfg: AgyConfig,
    started_at: String,
    host_port: String,
    active: Semaphore,
}

impl AgyHost {
    fn status_json(&self) -> Value {
        json!({
            "ok": true,
            "service": "antigravity-console-host",
            "runtime": "rust",
            "startedAt": self.started_at,
            "state": {
                "agentId": self.cfg.agent_id,
                "consoleUrl": self.cfg.console_url,
                "dataRoot": self.cfg.data_root.to_string_lossy().to_ascii_lowercase(),
                "scopeHash": self.cfg.scope_hash,
                "hostPort": self.host_port,
                "wakeSupported": true,
                "deliveryCapability": if self.cfg.nudge_enabled { "agentapi-nudge" } else { "queue-and-poll-only" },
                "gardenSteerSupported": false,
                "gardenSameTurnHook": self.cfg.garden_same_turn_hook,
                "officeSteerSupported": false,
            }
        })
    }
}

async fn callback(
    State(host): State<Arc<AgyHost>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    bytes: Bytes,
) -> (StatusCode, Json<Value>) {
    let error = |code| (code, Json(json!({"ok": false})));
    if !crate::codex_host::check_local_http_guard(&headers, method == Method::POST, !bytes.is_empty()) {
        return error(StatusCode::FORBIDDEN);
    }
    let path = uri.path();
    if method == Method::GET && path == "/console/status" {
        return (StatusCode::OK, Json(host.status_json()));
    }
    if method == Method::GET && path == "/console/workspaces" {
        let ws = workspaces::collect_antigravity_workspaces(&host.cfg.summaries_db_path);
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "agentId": host.cfg.agent_id,
                "updatedAt": Utc::now().timestamp_millis(),
                "workspaces": ws,
            })),
        );
    }
    if method == Method::GET && (path == "/console/wake/receipt" || path == "/dsh-office/wake/receipt")
    {
        let dlv = uri
            .query()
            .and_then(|q| q.split('&').find_map(|p| p.strip_prefix("deliveryId=")))
            .and_then(|v| urlencoding::decode(v).ok())
            .map(|c| c.into_owned())
            .unwrap_or_default();
        let (st, data) = wake::query_receipt(&host.cfg, &dlv, &headers);
        return (StatusCode::from_u16(st).unwrap_or(StatusCode::OK), Json(data));
    }
    if method != Method::POST {
        return error(StatusCode::NOT_FOUND);
    }
    if matches!(
        path,
        "/console/wake"
            | "/dsh-office/wake"
            | "/dsh-office/online"
            | "/dsh-office/interrupt"
            | "/console/steer"
            | "/console/steer-direct"
    ) && !wake::internal_authenticated(&host.cfg, &headers)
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

    match path {
        "/console/wake" | "/dsh-office/wake" | "/dsh-office/online" => {
            let (st, data) = wake::handle_wake(&host.cfg, &body, &headers).await;
            (StatusCode::from_u16(st).unwrap_or(StatusCode::OK), Json(data))
        }
        "/dsh-office/challenge" => {
            let nonce = body.get("nonce").and_then(Value::as_str).unwrap_or("");
            let answer = crate::codex_host::crypto::sha256_hex(
                format!("{}/{nonce}", host.cfg.agent_id).as_bytes(),
            );
            (StatusCode::OK, Json(json!({"ok": true, "answer": answer})))
        }
        "/dsh-office/connect" => (
            StatusCode::OK,
            Json(json!({"ok": false, "error": "本端点不维护常驻连接：连／断请走控制面"})),
        ),
        "/dsh-office/interrupt" | "/console/steer" | "/console/steer-direct" => (
            StatusCode::OK,
            Json(json!({"ok": false, "code": "unsupported", "error": "Antigravity 宿主不支持直接插话"})),
        ),
        _ => error(StatusCode::NOT_FOUND),
    }
}

async fn periodic_usage(cfg: AgyConfig) {
    loop {
        usage::report_antigravity_usage(&cfg).await;
        sleep(Duration::from_secs(300)).await;
    }
}

async fn periodic_transcript(cfg: AgyConfig) {
    loop {
        // Tokio task-local request identities are not inherited by spawned tasks.
        // Bind the collector to its own trusted native host identity on every scan.
        crate::memory_v2_host::with_request_identity(
            &cfg.agent_id, false, false, &cfg.data_root, transcript::scan_once(&cfg)
        ).await;
        sleep(Duration::from_secs(30)).await;
    }
}

pub async fn run() {
    let cfg = AgyConfig::load();
    if !is_valid_agent_id(&cfg.agent_id) {
        eprintln!("Antigravity host invalid agentId");
        return;
    }
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
    else {
        return;
    };
    let port = cfg.callback_port;
    let data_root_lower = cfg.data_root.to_string_lossy().to_ascii_lowercase();
    let workspaces = Value::Array(workspaces::collect_antigravity_workspaces(&cfg.summaries_db_path));

    if port == 0 {
        tokio::spawn(periodic_usage(cfg.clone()));
        if cfg.transcript_ingest_enabled {
            tokio::spawn(periodic_transcript(cfg.clone()));
        }
        let identity = json!({
            "id": cfg.agent_id,
            "nick": cfg.nick,
            "model": cfg.model,
        });
        let _ = report(&client, &cfg.console_url, &cfg.agent_id, &identity, Some(&workspaces)).await;
        return;
    }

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
                        if v["service"] == "antigravity-console-host"
                            && v["state"]["agentId"] == cfg.agent_id
                            && v["state"]["consoleUrl"] == cfg.console_url
                            && v["state"]["scopeHash"] == cfg.scope_hash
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
    let host_port = addr.to_string();
    let host = Arc::new(AgyHost {
        cfg: cfg.clone(),
        started_at: Utc::now().to_rfc3339(),
        host_port: host_port.clone(),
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

    let identity = json!({
        "id": cfg.agent_id,
        "nick": cfg.nick,
        "model": cfg.model,
        "host": host_port,
    });
    let mut initial = true;
    loop {
        let _ = write_json_atomic(
            &cfg.runtime_file(),
            &json!({
                "agentId": cfg.agent_id,
                "hostPort": host_port,
                "pid": std::process::id(),
                "consoleUrl": cfg.console_url,
                "scopeHash": cfg.scope_hash,
                "dataRoot": data_root_lower,
                "updatedAt": Utc::now().to_rfc3339(),
            }),
        );
        let ws = initial.then_some(&workspaces);
        let registered = report(&client, &cfg.console_url, &cfg.agent_id, &identity, ws).await;
        if registered && initial {
            for sid in wake::load_turns_registered_sessions(&cfg) {
                let _ = wake::http_post_json(
                    &format!("{}/sessions", cfg.console_url),
                    &json!({
                        "agentId": cfg.agent_id,
                        "sessionId": sid,
                        "host": host_port,
                        "nick": cfg.nick,
                        "model": cfg.model,
                    }),
                    2500,
                )
                .await;
            }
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
