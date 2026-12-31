use crate::bridge::{CallOpts, InvokeError, OfficeBridge};
use crate::usage::{ContextSnapshot, UsageReport, UsageStore};
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use futures::stream::Stream;
use serde::Deserialize;
use serde_json::{json, Value};
use std::convert::Infallible;
use std::time::Duration;

const PLAIN_NOTICE: &str = "成员一律通过「接入插件」连进来，不要直连。还没连上就先在插件面板点「连接」；详见项目根 README 第一屏。";

#[derive(Clone)]
pub struct AppState {
    pub bridge: OfficeBridge,
    pub port: u16,
    pub v2_available: bool,
}

fn check_cors(headers: &HeaderMap, port: u16) -> Result<Option<String>, Response> {
    let Some(origin) = headers.get("origin").and_then(|v| v.to_str().ok()) else {
        return Ok(None);
    };
    let self_origin = format!("http://127.0.0.1:{port}");
    let allowed = origin == self_origin
        || origin == "http://tauri.localhost"
        || origin == "https://tauri.localhost"
        || origin == "tauri://localhost"
        || origin == "http://127.0.0.1:1420"
        || origin == "http://localhost:1420";
    if allowed {
        Ok(Some(origin.to_string()))
    } else {
        Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "error": "跨源请求被拒：只接受本机 UC 桌面端、本服务页面与不带 Origin 的接入端（已拒绝 Origin: null）"
            })),
        )
            .into_response())
    }
}

fn with_cors(mut resp: Response, cors: Option<String>) -> Response {
    if let Some(origin) = cors {
        let h = resp.headers_mut();
        if let Ok(v) = HeaderValue::from_str(&origin) {
            h.insert("access-control-allow-origin", v);
            h.insert("access-control-allow-methods", HeaderValue::from_static("GET, POST, OPTIONS"));
            h.insert("access-control-allow-headers", HeaderValue::from_static("Content-Type, X-Office-UI, X-Console-Internal"));
        }
    }
    resp
}

fn resolve_v1_archive_dir(
    office_data_dir: &std::path::Path,
    control_data_root: &std::path::Path,
) -> Option<std::path::PathBuf> {
    if let Ok(explicit) = std::env::var("OFFICE_V1_ARCHIVE_DIR") {
        let p = std::path::PathBuf::from(explicit.trim());
        if !explicit.trim().is_empty() && p.is_dir() {
            return Some(p);
        }
    }
    let find_latest = |root: &std::path::Path| -> Option<std::path::PathBuf> {
        let arch = root.join("archive");
        let entries = std::fs::read_dir(&arch).ok()?;
        let mut dirs: Vec<std::path::PathBuf> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.is_dir()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("office-v1-"))
            })
            .collect();
        dirs.sort();
        dirs.pop()
    };
    if let Some(dir) = find_latest(office_data_dir).or_else(|| find_latest(control_data_root)) {
        return Some(dir);
    }
    if std::env::var("OFFICE_V2_ARCHIVE_ON_START")
        .map(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
        .unwrap_or(false)
        && office_data_dir.join("messages.jsonl").is_file()
    {
        let stamp = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        if let Ok(report) =
            crate::v2_store::OfficeV2Store::archive_legacy_v1(office_data_dir, &stamp)
        {
            return Some(report.archive_dir);
        }
    }
    None
}

pub fn build_router(bridge: OfficeBridge, port: u16) -> Router {
    build_router_inner(bridge, port, false)
}

/// Production entry after the unique Office TCP listener has been bound.
/// Test fixtures use build_router and never start the recovery worker.
pub fn build_router_with_recovery(bridge: OfficeBridge, port: u16) -> Router {
    build_router_inner(bridge, port, true)
}

fn build_router_inner(bridge: OfficeBridge, port: u16, recovery: bool) -> Router {
    let v2_db_path = bridge.dl.data_dir.join("office_v2.db");
    let v2_router = match crate::v2_store::OfficeV2Store::open(&v2_db_path) {
        Ok(store) => Some(store),
        Err(e) => {
            eprintln!("[office] 警告：无法打开 v2 数据库 {}: {e}", v2_db_path.display());
            None
        }
    }

        .map(|store| {
            let store = std::sync::Arc::new(store);
            let addr_book = crate::v2_router::AddressBook::load_from_data_root(&bridge.dl.control_data_root);
            let v2_core_router = std::sync::Arc::new(crate::v2_router::OfficeV2Router::new(
                store.clone(),
                addr_book.clone(),
            ));
            let host_resolver = std::sync::Arc::new(crate::v2_dispatch::ControlStoreResolver::new(
                console_shared::store::ControlStore::new(&bridge.dl.control_data_root),
            ));
            let remote_adapter = std::sync::Arc::new(
                crate::v2_dispatch::LiveRemoteWakeAdapter::new(
                    bridge.dot_wake.clone(),
                    bridge.dl.control_data_root.clone(),
                    store.clone(),
                ),
            );
            let mut dispatcher = crate::v2_dispatch::V2Dispatcher::new(
                store.clone(),
                addr_book,
                host_resolver,
                remote_adapter,
            )
            .with_timeout(Duration::from_millis(bridge.push_timeout_ms));
            if !bridge.internal_token_env.trim().is_empty() {
                dispatcher = dispatcher.with_internal_token(bridge.internal_token_env.clone());
            }
            let ws_resolver = std::sync::Arc::new(
                crate::v2_http::ControlStoreWorkspaceResolver::new(
                    bridge.dl.control_data_root.clone(),
                    store.clone(),
                ),
            );
            let kind_resolver = std::sync::Arc::new(
                crate::v2_http::ControlStoreKindResolver::new(
                    bridge.dl.control_data_root.clone(),
                    bridge.dl.data_dir.clone(),
                ),
            );
            let archive_dir = resolve_v1_archive_dir(
                &bridge.dl.data_dir,
                &bridge.dl.control_data_root,
            );
            let v2_state = crate::v2_http::V2AppState::new(
                store,
                v2_core_router,
                std::sync::Arc::new(dispatcher),
                archive_dir,
                {
                    let from_env = bridge.internal_token_env.trim();
                    if !from_env.is_empty() { Some(from_env.to_string()) } else {
                        let from_file = console_shared::env::read_internal_token(&bridge.dl.control_data_root);
                        if from_file.trim().is_empty() { None } else { Some(from_file) }
                    }
                },
                if bridge.ui_token_env.trim().is_empty() {
                    None
                } else {
                    Some(bridge.ui_token_env.clone())
                },
            )
            .with_workspace_resolver(ws_resolver)
            .with_kind_resolver(kind_resolver);
            if recovery {
                crate::v2_http::start_delivery_recovery(&v2_state);
            }
            crate::v2_http::build_v2_router(v2_state)
        });

    let v2_available = v2_router.is_some();
    let state = AppState { bridge, port, v2_available };
    let base = Router::new()
        .route("/", get(root_info))
        .route("/health", get(health))
        .route("/api/tools", get(api_tools))
        .route("/api/state", get(api_state))
        .route("/api/alive", get(api_alive))
        .route("/api/call", post(api_call).options(api_options))
        .route("/api/message", post(api_message).options(api_options))
        .route("/api/members", get(api_members).options(api_options))
        .route("/api/usage", get(api_usage_list).post(api_usage_upsert).options(api_options))
        .route("/api/context", get(api_context_list).post(api_context_upsert).options(api_options))
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024))
        .with_state(state);
    if let Some(v2) = v2_router {
        base.merge(v2)
    } else {
        base
    }
}

async fn api_options(State(st): State<AppState>, headers: HeaderMap) -> Response {
    match check_cors(&headers, st.port) {
        Ok(cors) => with_cors(StatusCode::NO_CONTENT.into_response(), cors),
        Err(e) => e,
    }
}

async fn root_info(State(st): State<AppState>, headers: HeaderMap) -> Response {
    let cors = match check_cors(&headers, st.port) {
        Ok(c) => c,
        Err(e) => return e,
    };
    let tools: Vec<String> = st
        .bridge
        .list_tools()
        .into_iter()
        .filter_map(|t| t.get("name").and_then(|v| v.as_str()).map(String::from))
        .collect();
    with_cors(
        Json(json!({
            "service": "office-bridge HTTP 口（M8 对外接口）",
            "endpoints": [
                "GET  /health",
                "GET  /api/tools",
                "GET  /api/alive?memberId=",
                "POST /api/call        { memberId, tool, args }",
                "POST /api/message     { memberId, envelope }",
                "GET  /api/members?availableOnly=false&byMemberId=",
                "GET  /api/usage",
                "POST /api/usage",
                "GET  /api/context",
                "POST /api/context",
            ],
            "tools": tools,
        }))
        .into_response(),
        cors,
    )
}

async fn health(State(st): State<AppState>, headers: HeaderMap) -> Response {
    let cors = match check_cors(&headers, st.port) {
        Ok(c) => c,
        Err(e) => return e,
    };
    with_cors(
        Json(json!({
            "ok": true,
            "service": "office-bridge",
            "pid": std::process::id(),
            "time": Utc::now().to_rfc3339(),
            "notice": PLAIN_NOTICE,
            "v2Available": st.v2_available,
            "dataRoot": st.bridge.dl.data_dir.to_string_lossy(),
        }))
        .into_response(),
        cors,
    )
}

async fn api_tools(State(st): State<AppState>, headers: HeaderMap) -> Response {
    let cors = match check_cors(&headers, st.port) {
        Ok(c) => c,
        Err(e) => return e,
    };
    let tools = st.bridge.list_tools();
    with_cors(
        Json(json!({
            "ok": true,
            "count": tools.len(),
            "tools": tools,
            "notice": PLAIN_NOTICE,
        }))
        .into_response(),
        cors,
    )
}

async fn api_state(State(st): State<AppState>, headers: HeaderMap) -> Response {
    let cors = match check_cors(&headers, st.port) {
        Ok(c) => c,
        Err(e) => return e,
    };
    with_cors(
        Json(json!({
            "ok": true,
            "state": st.bridge.get_state(),
            "notice": PLAIN_NOTICE,
        }))
        .into_response(),
        cors,
    )
}

#[derive(Deserialize)]
struct AliveQuery {
    #[serde(rename = "memberId")]
    member_id: Option<String>,
}

struct AliveGuard {
    bridge: OfficeBridge,
    conn_id: u64,
}
impl Drop for AliveGuard {
    fn drop(&mut self) {
        self.bridge.detach_alive(self.conn_id);
    }
}

async fn api_alive(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AliveQuery>,
) -> Response {
    let cors = match check_cors(&headers, st.port) {
        Ok(c) => c,
        Err(e) => return e,
    };
    let member_id = q.member_id.unwrap_or_default();
    let auth_opts = crate::bridge::CallOpts {
        internal_token: headers.get("x-console-internal").and_then(|v| v.to_str().ok()).map(String::from),
        ui_token: headers.get("x-office-ui").and_then(|v| v.to_str().ok()).map(String::from),
    };
    if !st.bridge.is_alive_authorized(&auth_opts) {
        return with_cors((StatusCode::UNAUTHORIZED, Json(json!({ "ok": false, "code": "OFFICE_UNAUTHORIZED", "error": "需要有效的内部凭据（X-Console-Internal / X-Office-UI）" }))).into_response(), cors);
    }
    let conn_id = st.bridge.attach_alive(&member_id);
    let guard = AliveGuard {
        bridge: st.bridge.clone(),
        conn_id,
    };
    let stream = async_stream(guard);
    let resp = Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(1)).text("ping"))
        .into_response();
    with_cors(resp, cors)
}

fn async_stream(guard: AliveGuard) -> impl Stream<Item = Result<Event, Infallible>> {
    futures::stream::unfold(Some(guard), |g| async move {
        tokio::time::sleep(Duration::from_secs(3600)).await;
        let _keep = &g;
        Some((Ok(Event::default().comment("ping")), g))
    })
}

fn extract_opts(headers: &HeaderMap) -> CallOpts {
    CallOpts {
        ui_token: headers
            .get("x-office-ui")
            .and_then(|v| v.to_str().ok())
            .map(String::from),
        internal_token: headers
            .get("x-console-internal")
            .and_then(|v| v.to_str().ok())
            .map(String::from),
    }
}

async fn api_call(
    State(st): State<AppState>,
    headers: HeaderMap,
    _method: Method,
    Json(body): Json<Value>,
) -> Response {
    let cors = match check_cors(&headers, st.port) {
        Ok(c) => c,
        Err(e) => return e,
    };
    let member_id = body.get("memberId").and_then(|v| v.as_str()).unwrap_or("");
    let tool = body.get("tool").and_then(|v| v.as_str()).unwrap_or("");
    if member_id.is_empty() {
        return with_cors(
            (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "缺 memberId（谁在调）" }))).into_response(),
            cors,
        );
    }
    if tool.is_empty() {
        return with_cors(
            (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "缺 tool（工具名，不带点号）" }))).into_response(),
            cors,
        );
    }
    let args = body.get("args").cloned().unwrap_or_else(|| json!({}));
    let opts = extract_opts(&headers);
    let resp = match st.bridge.invoke_tool(member_id, tool, &args, &opts).await {
        Ok(r) => {
            let ok = r.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
            let code = if ok { StatusCode::OK } else { StatusCode::BAD_REQUEST };
            (code, Json(r)).into_response()
        }
        Err(InvokeError::StaleInternalToken(payload)) => {
            (StatusCode::UNAUTHORIZED, Json(payload)).into_response()
        }
    };
    with_cors(resp, cors)
}

async fn api_message(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let cors = match check_cors(&headers, st.port) {
        Ok(c) => c,
        Err(e) => return e,
    };
    let member_id = body.get("memberId").and_then(|v| v.as_str()).unwrap_or("");
    let Some(envelope) = body.get("envelope").cloned() else {
        return with_cors(
            (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "缺 envelope（01 §2 信封）" }))).into_response(),
            cors,
        );
    };
    if member_id.is_empty() {
        return with_cors(
            (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "缺 memberId（谁在发）" }))).into_response(),
            cors,
        );
    }
    let opts = extract_opts(&headers);
    let args = json!({ "memberId": member_id, "envelope": envelope });
    let resp = match st.bridge.invoke_tool(member_id, "send_message", &args, &opts).await {
        Ok(r) => {
            let ok = r.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
            let code = if ok { StatusCode::OK } else { StatusCode::BAD_REQUEST };
            (code, Json(r)).into_response()
        }
        Err(InvokeError::StaleInternalToken(payload)) => {
            (StatusCode::UNAUTHORIZED, Json(payload)).into_response()
        }
    };
    with_cors(resp, cors)
}

#[derive(Deserialize)]
struct MembersQuery {
    #[serde(default, rename = "availableOnly")]
    available_only: bool,
    #[serde(rename = "byMemberId")]
    by_member_id: Option<String>,
}

async fn api_members(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<MembersQuery>,
) -> Response {
    let cors = match check_cors(&headers, st.port) {
        Ok(c) => c,
        Err(e) => return e,
    };
    let by = q.by_member_id.unwrap_or_default();
    let caller = if by.is_empty() { "boss" } else { by.as_str() };
    let opts = extract_opts(&headers);
    let resp = match st
        .bridge
        .invoke_tool(caller, "list_members", &json!({ "byMemberId": by, "availableOnly": q.available_only }), &opts)
        .await
    {
        Ok(r) => {
            let ok = r.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
            let code = if ok { StatusCode::OK } else { StatusCode::BAD_REQUEST };
            (code, Json(r)).into_response()
        }
        Err(InvokeError::StaleInternalToken(payload)) => {
            (StatusCode::UNAUTHORIZED, Json(payload)).into_response()
        }
    };
    with_cors(resp, cors)
}

async fn api_usage_list(State(st): State<AppState>, headers: HeaderMap) -> Response {
    let cors = match check_cors(&headers, st.port) {
        Ok(c) => c,
        Err(e) => return e,
    };
    let reports = UsageStore::from_data_layer(&st.bridge.dl).list_reports();
    with_cors(Json(json!({ "ok": true, "reports": reports })).into_response(), cors)
}

async fn api_usage_upsert(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(report): Json<UsageReport>,
) -> Response {
    let cors = match check_cors(&headers, st.port) {
        Ok(c) => c,
        Err(e) => return e,
    };
    let opts = extract_opts(&headers);
    if !st.bridge.is_usage_write_authorized(&opts) {
        return with_cors(
            (StatusCode::UNAUTHORIZED, Json(json!({ "ok": false, "error": "需要有效的本机内部凭据（X-Console-Internal / X-Office-UI）" }))).into_response(),
            cors,
        );
    }
    let resp = match UsageStore::from_data_layer(&st.bridge.dl).upsert_report(report) {
        Ok(saved) => (StatusCode::OK, Json(json!({ "ok": true, "report": saved }))).into_response(),
        Err(e) => {
            let code = if e.kind() == std::io::ErrorKind::InvalidInput {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            (code, Json(json!({ "ok": false, "error": e.to_string() }))).into_response()
        }
    };
    with_cors(resp, cors)
}

async fn api_context_list(State(st): State<AppState>, headers: HeaderMap) -> Response {
    let cors = match check_cors(&headers, st.port) {
        Ok(c) => c,
        Err(e) => return e,
    };
    let snapshots = UsageStore::from_data_layer(&st.bridge.dl).list_context_snapshots();
    with_cors(Json(json!({ "ok": true, "snapshots": snapshots })).into_response(), cors)
}

async fn api_context_upsert(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(snap): Json<ContextSnapshot>,
) -> Response {
    let cors = match check_cors(&headers, st.port) {
        Ok(c) => c,
        Err(e) => return e,
    };
    let opts = extract_opts(&headers);
    if !st.bridge.is_usage_write_authorized(&opts) {
        return with_cors(
            (StatusCode::UNAUTHORIZED, Json(json!({ "ok": false, "error": "需要有效的本机内部凭据（X-Console-Internal / X-Office-UI）" }))).into_response(),
            cors,
        );
    }
    let resp = match UsageStore::from_data_layer(&st.bridge.dl).upsert_context_snapshot(snap) {
        Ok(saved) => (StatusCode::OK, Json(json!({ "ok": true, "snapshot": saved }))).into_response(),
        Err(e) => {
            let code = if e.kind() == std::io::ErrorKind::InvalidInput {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            (code, Json(json!({ "ok": false, "error": e.to_string() }))).into_response()
        }
    };
    with_cors(resp, cors)
}
