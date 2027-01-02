pub mod maintenance;
pub mod capture_service;

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use console_memory_v2::compat::json::MAX_REQUEST_BYTES;
use console_memory_v2::compat::{CompatCaller, HttpResponse};
use console_memory_v2::{MemoryStore, SystemClock};
use std::io::{self, BufRead, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

pub mod recall_service;
pub mod onnx_service;

/// Ports reserved by the daily-use Unified Console instance; this isolated v2
/// service must never bind to them.
mod mileage;
mod desktop;
pub mod principal_registry;
pub const RESERVED_DAILY_PORTS: &[u16] = &[8787, 19395];

/// Maximum single JSON-RPC line length accepted on MCP stdio (16 MiB).
pub const MAX_STDIO_LINE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct CallerPolicy {
    pub member: String,
    pub workspace: String,
    pub allow_write: bool,
    pub allow_permanent: bool,
    pub allow_forget: bool,
    pub allow_offline_mapping: bool,
}

impl CallerPolicy {
    pub fn build_caller(
        &self,
        member_override: Option<&str>,
        workspace_override: Option<&str>,
    ) -> Result<CompatCaller, String> {
        let member = member_override.unwrap_or(&self.member);
        let workspace = workspace_override.unwrap_or(&self.workspace);
        let mut caller = CompatCaller::read_only(member, workspace)
            .map_err(|e| format!("{}: {}", e.code, e.message))?;
        if self.allow_write {
            caller = caller.with_write();
        }
        if self.allow_permanent {
            caller = caller.with_permanent_write();
        }
        if self.allow_forget {
            caller = caller.with_forget();
        }
        if self.allow_offline_mapping {
            caller = caller.with_offline_mapping();
        }
        Ok(caller)
    }
}

#[derive(Debug, Clone)]
pub struct ServiceConfig {
    pub data_dir: PathBuf,
    pub anchor_dir: PathBuf,
    pub caller_policy: CallerPolicy,
    pub auth_token: Option<String>,
    pub allow_header_scope: bool,
}

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<Mutex<MemoryStore>>,
    pub config: Arc<ServiceConfig>,
}

/// Parses a bind address and strictly requires a loopback IP (127.0.0.1 / ::1 / localhost)
/// and refuses reserved daily-use Unified Console ports.
pub fn parse_loopback_bind(raw: &str) -> Result<SocketAddr, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("bind address must not be empty".into());
    }
    let normalized = if let Some(rest) = trimmed.strip_prefix("localhost:") {
        format!("127.0.0.1:{rest}")
    } else {
        trimmed.to_string()
    };
    let addr: SocketAddr = normalized
        .parse()
        .map_err(|e| format!("invalid bind address '{trimmed}': {e}"))?;
    if !addr.ip().is_loopback() {
        return Err(format!(
            "refusing non-loopback bind address '{addr}'; only 127.0.0.1 / ::1 is allowed"
        ));
    }
    if RESERVED_DAILY_PORTS.contains(&addr.port()) {
        return Err(format!(
            "refusing reserved daily-use Unified Console port {}; choose an isolated port",
            addr.port()
        ));
    }
    Ok(addr)
}

pub fn open_isolated_store(
    data_dir: &PathBuf,
    anchor_dir: &PathBuf,
) -> Result<MemoryStore, String> {
    std::fs::create_dir_all(data_dir)
        .map_err(|e| format!("failed to create data_dir '{}': {e}", data_dir.display()))?;
    std::fs::create_dir_all(anchor_dir).map_err(|e| {
        format!(
            "failed to create anchor_dir '{}': {e}",
            anchor_dir.display()
        )
    })?;
    let store = MemoryStore::open_with_anchor(data_dir, anchor_dir, Arc::new(SystemClock))
        .map_err(|e| format!("failed to open MemoryStore: {e}"))?;
    onnx_service::attach(&store).map_err(|e| format!("ONNX service configuration failed: {e}"))?;
    Ok(store)
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .fallback(handle_http_request)
        .with_state(state)
}

fn is_loopback_origin(origin: &str) -> bool {
    let lower = origin.to_ascii_lowercase();
    matches!(lower.as_str(),"http://127.0.0.1"|"http://localhost"|"http://[::1]"|"tauri://localhost"|"http://tauri.localhost"|"https://tauri.localhost")
        || ["http://127.0.0.1:","http://localhost:","http://[::1]:"].iter().any(|prefix|lower.strip_prefix(prefix).is_some_and(|p|p.parse::<u16>().is_ok()&&p.bytes().all(|b|b.is_ascii_digit())))
}

fn attach_cors_headers(headers: &HeaderMap, resp: &mut Response<Body>) {
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        if is_loopback_origin(origin) {
            if let Ok(val) = HeaderValue::from_str(origin) {
                resp.headers_mut()
                    .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, val);
                resp.headers_mut()
                    .insert(header::VARY, HeaderValue::from_static("Origin"));
                resp.headers_mut().insert(
                    header::ACCESS_CONTROL_ALLOW_HEADERS,
                    HeaderValue::from_static(
                        "Content-Type, Authorization, X-UC-Member, X-UC-Workspace, X-UC-Workspace-B64",
                    ),
                );
                resp.headers_mut().insert(
                    header::ACCESS_CONTROL_ALLOW_METHODS,
                    HeaderValue::from_static("GET, POST, OPTIONS"),
                );
            }
        }
    }
}

fn json_error_response(status: StatusCode, code: &str, message: &str) -> Response<Body> {
    let body = serde_json::json!({
        "ok": false,
        "code": code,
        "error": message,
    })
    .to_string();
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn translate_http_response(resp: HttpResponse) -> Response<Body> {
    let status = StatusCode::from_u16(resp.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, resp.content_type);
    if let Some(allow) = resp.allow {
        builder = builder.header(header::ALLOW, allow);
    }
    builder
        .body(Body::from(resp.body))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn supervisor_maintenance_active(store:&MemoryStore)->Result<bool,rusqlite::Error>{
    let exists:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='lane2_maint_leases')",[],|r|r.get(0))?;
    if !exists{return Ok(false)}
    let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as i64;
    store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane2_maint_leases WHERE released_at_ms IS NULL AND expires_at_ms>?1)",[now],|r|r.get(0))
}

async fn handle_http_request(State(state): State<AppState>, req: Request<Body>) -> Response<Body> {
    let (parts, body) = req.into_parts();

    let principals=principal_registry::get(&state.config);
    if let Some(reg)=&principals {
        let path=parts.uri.path();
        if path.starts_with("/internal/supervisor/") {
            if !reg.supervisor(&parts.headers){return json_error_response(StatusCode::UNAUTHORIZED,"unauthorized","supervisor credential required")}
            let shutdown=path=="/internal/supervisor/shutdown";
            if (path!="/internal/supervisor/health"&&!shutdown)||parts.uri.query().is_some()||
                (shutdown&&parts.method!=Method::POST)||(!shutdown&&parts.method!=Method::GET){
                return json_error_response(StatusCode::NOT_FOUND,"not-found","unsupported supervisor route")
            }
            let store=match state.store.lock(){Ok(g)=>g,Err(_)=>return json_error_response(StatusCode::SERVICE_UNAVAILABLE,"store-unavailable","store unavailable")};
            if !shutdown && (store.is_allocator_blocked() || store.is_content_read_blocked() || !store.diagnostics().anchor_verified) { return json_error_response(StatusCode::SERVICE_UNAVAILABLE,"store-not-ready","store integrity not ready"); }
            let active=match supervisor_maintenance_active(&store){Ok(v)=>v,Err(_)=>return json_error_response(StatusCode::SERVICE_UNAVAILABLE,"maintenance-unknown","maintenance state unavailable")};
            if shutdown {
                if active{return json_error_response(StatusCode::CONFLICT,"maintenance-active","active maintenance lease prevents shutdown")}
                reg.begin_close();
            }
            let vector=match onnx_service::supervisor_backend(&store){
                Ok(console_memory_v2::lane1_vector_model::VectorBackendKind::UnifiedOnnxModel{dim,provider,device_id,..})=>serde_json::json!({"kind":"unified-onnx","provider":provider,"dimensions":dim,"deviceId":device_id}),
                Ok(console_memory_v2::lane1_vector_model::VectorBackendKind::LexicalKeywordFallback{..})=>serde_json::json!({"kind":"lexical-only"}),
                Err(_)=>serde_json::json!({"kind":"unavailable"}),
            };
            let info=serde_json::json!({"ok":true,"service":"memory-v2","pid":std::process::id(),"dataRoot":state.config.data_dir,
                "anchorRoot":state.config.anchor_dir,"maintenanceActive":active,"vectorBackend":vector});
            return Response::builder().status(StatusCode::OK).header(header::CONTENT_TYPE,"application/json").body(Body::from(info.to_string())).unwrap();
        }
        if reg.is_closing(){return json_error_response(StatusCode::SERVICE_UNAVAILABLE,"shutting-down","service is closing")}
        if !reg.origin_allowed(&parts.headers){return json_error_response(StatusCode::FORBIDDEN,"origin-denied","browser origin not authorized")}
    }
    if let Some(name)=parts.uri.path().strip_prefix("/v2/maint-profile/"){
        if parts.method!=Method::POST||parts.uri.query().is_some()||!matches!(name,
            "maintenance_inspect"|"maintenance_lease_acquire"|"maintenance_lease_renew"|
            "maintenance_lease_release"|"maintenance_plan"|"maintenance_commit"){
            return json_error_response(StatusCode::NOT_FOUND,"not-found","unsupported maintenance operation")
        }
        let Some(reg)=principals else{return json_error_response(StatusCode::FORBIDDEN,"maint-auth","maintenance profile disabled")};
        let Some(proof)=reg.maint_profile(&parts.headers) else{return json_error_response(StatusCode::FORBIDDEN,"maint-auth","未通过独立维护身份验证")};
        let Ok(bytes)=axum::body::to_bytes(body,MAX_REQUEST_BYTES).await else{return json_error_response(StatusCode::PAYLOAD_TOO_LARGE,"too-large","请求过大")};
        let Ok(text)=String::from_utf8(bytes.to_vec()) else{return json_error_response(StatusCode::BAD_REQUEST,"bad-request","无效请求")};
        let name=name.to_owned();
        let store=state.store.clone();
        return match tokio::task::spawn_blocking(move||{
            let mut guard=store.lock().ok()?;
            if reg.is_closing() || reg.maint_profile(&parts.headers).as_ref()!=Some(&proof){return None}
            Some(maintenance::profile_request(&mut guard,proof,&name,&text))
        }).await {
            Ok(Some(resp))=>translate_http_response(resp),
            _=>json_error_response(StatusCode::SERVICE_UNAVAILABLE,"offline","维护入口暂不可用")
        };
    }
    if parts.uri.path().starts_with("/v2/desktop/"){
        let Some(reg)=principals.filter(|r|r.desktop(&parts.headers)) else{
            return json_error_response(StatusCode::UNAUTHORIZED,"desktop-auth","需要本机用户授权")
        };
        let Ok(bytes)=axum::body::to_bytes(body,MAX_REQUEST_BYTES).await else{
            return json_error_response(StatusCode::PAYLOAD_TOO_LARGE,"too-large","请求过大")
        };
        let Ok(text)=String::from_utf8(bytes.to_vec()) else{return json_error_response(StatusCode::BAD_REQUEST,"bad-request","无效请求")};
        let method=parts.method.to_string();
        let target=parts.uri.path_and_query().unwrap().as_str()["/v2/desktop".len()..].to_owned();
        let store=state.store.clone();
        return match tokio::task::spawn_blocking(move||{
            let mut guard=store.lock().ok()?;
            if reg.is_closing(){return None}
            Some(desktop::handle(&mut guard,&reg,&method,&target,&text))
        }).await {
            Ok(Some(r))=>translate_http_response(r),
            _=>json_error_response(StatusCode::SERVICE_UNAVAILABLE,"offline","记忆库暂不可用")
        }
    }

    // Handle loopback CORS preflight cleanly without polluting non-CORS OPTIONS -> 405 behavior.
    if parts.method == Method::OPTIONS
        && parts.headers.contains_key(header::ORIGIN)
        && parts
            .headers
            .contains_key(header::ACCESS_CONTROL_REQUEST_METHOD)
    {
        let mut resp = Response::builder()
            .status(StatusCode::NO_CONTENT)
            .body(Body::empty())
            .unwrap_or_else(|_| Response::new(Body::empty()));
        attach_cors_headers(&parts.headers, &mut resp);
        return resp;
    }

    // Optional bearer token authentication.
    if let Some(expected_token) = state.config.auth_token.as_deref() {
        let provided = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
            .map(str::trim);
        if provided != Some(expected_token) {
            let mut resp = json_error_response(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "缺少或无效的 Bearer 认证令牌",
            );
            attach_cors_headers(&parts.headers, &mut resp);
            return resp;
        }
    }

    let (member_override, workspace_override) = if state.config.allow_header_scope {
        let m = parts
            .headers
            .get(HeaderName::from_static("x-uc-member"))
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let w = parts
            .headers
            .get(HeaderName::from_static("x-uc-workspace"))
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        (m, w)
    } else {
        (None, None)
    };

    let (caller,capture_context,maintenance_context,static_context_workspace)=if let Some(reg)=&principals{
        let auth=match reg.authenticate(&parts.headers){Ok(a)=>a,Err(status)=>return json_error_response(
            StatusCode::from_u16(status).unwrap_or(StatusCode::FORBIDDEN),if status==401{"unauthorized"}else{"forbidden"},"principal authentication or exact scope rejected")};
        let caller=match auth.policy.build_caller(None,None){Ok(c)=>c,Err(_)=>return json_error_response(StatusCode::FORBIDDEN,"forbidden","principal scope rejected")};
        let cap=capture_service::CaptureCaller::principal(&caller,auth.capture_host.as_deref());
        (caller,cap,auth.maintenance,auth.static_context_workspace)
    }else{
        let caller=match state.config.caller_policy.build_caller(member_override.as_deref(),workspace_override.as_deref()){
            Ok(c)=>c,Err(msg)=>{let mut resp=json_error_response(StatusCode::FORBIDDEN,"forbidden",&msg);attach_cors_headers(&parts.headers,&mut resp);return resp;}
        };
        let cap=capture_service::CaptureCaller::http(&caller,&state.config);
        let maint=maintenance::context_for(&state.config,member_override.as_deref(),workspace_override.as_deref());
        (caller,cap,maint,None)
    };

    // Only an authenticated, configured fixed writer's exact capture route may expand.
    let large_capture=parts.method==Method::POST && parts.uri.path_and_query().is_some_and(|p|p.as_str()==capture_service::SNAPSHOT_PATH)
        && capture_context.allows_large_envelope()
        && state.store.lock().ok().is_some_and(|store|capture_context.validated_advertisement(&store).allows_large_envelope());
    let request_limit=if large_capture{capture_service::MAX_CAPTURE_ENVELOPE_BYTES}else{MAX_REQUEST_BYTES};
    let bytes = match axum::body::to_bytes(body, request_limit + 1).await {
        Ok(b) if b.len()<=request_limit => b,
        _ => {
            let mut resp =
                json_error_response(StatusCode::PAYLOAD_TOO_LARGE, "too-large", "请求过大");
            attach_cors_headers(&parts.headers, &mut resp);
            return resp;
        }
    };
    let body_str = match String::from_utf8(bytes.to_vec()) {
        Ok(s) => s,
        Err(_) => {
            let mut resp =
                json_error_response(StatusCode::BAD_REQUEST, "bad-utf8", "请求正文必须是 UTF-8");
            attach_cors_headers(&parts.headers, &mut resp);
            return resp;
        }
    };

    let method_str = parts.method.as_str().to_string();
    let target_str = parts
        .uri
        .path_and_query()
        .map(|pq| pq.as_str().to_string())
        .unwrap_or_else(|| "/".to_string());

    let store = Arc::clone(&state.store);
    let closing=principals.clone();
    let dispatch = tokio::task::spawn_blocking(move || {
        let mut guard = store
            .lock()
            .map_err(|_| "memory store mutex poisoned".to_string())?;
        if closing.as_ref().is_some_and(|r|r.is_closing()){
            return Ok::<HttpResponse,String>(HttpResponse{status:503, content_type:"application/json".into(),
                body:serde_json::json!({"ok":false,"code":"shutting-down"}).to_string(),allow:None});
        }
        if let Some(response) = capture_service::handle_http(&mut guard, &capture_context, &method_str, &target_str, &body_str) {
            return Ok::<HttpResponse, String>(response);
        }
        let identity=caller.trusted_identity();
        let mut maintenance_context=maintenance_context;
        // Static session/room proof belongs to the principal's initial
        // authorized workspace, not all alternative workspace selectors.
        // Resolve both using the native registry under the same store lock;
        // genuine path/WS aliases preserve context, unknown/conflicting scope
        // fails closed. The host identity and ordinary permissions are unchanged.
        if let Some(initial)=static_context_workspace.as_deref(){
            use console_memory_v2::recall_service_scope::canonical_fixed_workspace;
            let same=canonical_fixed_workspace(&guard,identity.0,initial).ok().zip(
                canonical_fixed_workspace(&guard,identity.0,identity.1).ok())
                .is_some_and(|(a,b)|a==b);
            if !same{maintenance_context.session_id=None;maintenance_context.room_id=None;}
        }
        let maintenance_context=if console_memory_v2::recall_service_scope::maintenance_fixed_scope_known(&guard,identity.0,identity.1){
            maintenance_context
        }else{maintenance_context.with_permissions(false,false,false)};
        let capture_advertisement=capture_context.validated_advertisement(&guard);
        if let Some(response) = maintenance::handle_http(
            &mut guard,
            &maintenance_context,
            &method_str,
            &target_str,
            &body_str,
        ) {
            return Ok::<HttpResponse, String>(response);
        }
        let caller=match caller.canonical_for_store(&guard) {
            Ok(c)=>c,
            Err(e)=>{
                let status=if matches!(e,console_memory_v2::MemoryError::Conflict(_)){409}else{403};
                return Ok::<HttpResponse,String>(HttpResponse{
                    status,content_type:"application/json; charset=utf-8".into(),
                    body:serde_json::json!({"ok":false,"code":"workspace-scope-rejected","error":"fixed workspace is unknown, ambiguous, archived or unauthorized"}).to_string(),allow:None,
                });
            }
        };
        let identity = caller.trusted_identity();
        let trusted = recall_service::RecallCaller {
            member: identity.0.to_string(),
            workspace: identity.1.to_string(),
            allow_write: identity.2,
        };
        let mut response = match recall_service::handle_http(
            &mut guard,
            &trusted,
            caller.clone(),
            console_memory_v2::compat::HttpRequest {
                method: &method_str,
                target: &target_str,
                body: &body_str,
            },
        ) {
            Some(response) => response,
            None => console_memory_v2::compat::CompatAdapter::new(&mut guard, caller).handle_http(
                console_memory_v2::compat::HttpRequest {
                    method: &method_str,
                    target: &target_str,
                    body: &body_str,
                },
            ),
        };
        let path = target_str.split_once('?').map(|(p, _)| p).unwrap_or(&target_str);
        if method_str.eq_ignore_ascii_case("POST")
            && (path == "/mcp" || path == "/v2/mcp")
            && response.status == 200
        {
            response.body = maintenance::augment_tools_list(&maintenance_context, &body_str, response.body);
            response.body = capture_service::augment_tools_list(&capture_advertisement, &body_str, response.body);
        }
        Ok::<HttpResponse, String>(response)
    })
    .await;

    let mut resp = match dispatch {
        Ok(Ok(http_resp)) => translate_http_response(http_resp),
        Ok(Err(e)) => json_error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal", &e),
        Err(e) => json_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            &format!("worker join error: {e}"),
        ),
    };
    attach_cors_headers(&parts.headers, &mut resp);
    resp
}

pub async fn serve_http(
    bind_addr: SocketAddr,
    state: AppState,
    ready_file: Option<PathBuf>,
) -> Result<(), String> {
    if !bind_addr.ip().is_loopback() {
        return Err(format!("refusing non-loopback bind address '{bind_addr}'"));
    }
    if RESERVED_DAILY_PORTS.contains(&bind_addr.port()) {
        return Err(format!(
            "refusing reserved daily-use port {}",
            bind_addr.port()
        ));
    }

    let listener = TcpListener::bind(bind_addr)
        .await
        .map_err(|e| format!("failed to bind {bind_addr}: {e}"))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| format!("failed to read local_addr: {e}"))?;
    let base_url = format!("http://{local_addr}");

    if let Some(path) = ready_file {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&path, format!("{base_url}\n"))
            .map_err(|e| format!("failed to write ready file '{}': {e}", path.display()))?;
    }

    eprintln!("READY {base_url}");

    let signal=principal_registry::get(&state.config);
    let meter=signal.clone();
    let heartbeat=meter.clone().map(|registry|{
        if let Ok(mut slot)=registry.mileage.lock(){
            *slot=mileage::Mileage::open(&state.config.data_dir).ok();
        }
        tokio::spawn(async move {
            loop{
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                persist_mileage(&registry);
            }
        })
    });
    let router = build_router(state);
    let result=axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            if let Some(reg)=signal {
                tokio::select!{ _=tokio::signal::ctrl_c()=>{}, _=reg.shutdown.notified()=>{} }
            }else{let _=tokio::signal::ctrl_c().await;}
        })
        .await
        .map_err(|e| format!("http server error: {e}"));
    if let Some(task)=heartbeat {task.abort()}
    if let Some(reg)=meter {persist_mileage(&reg)}
    result
}

fn persist_mileage(reg:&principal_registry::PrincipalRegistry){
    if let Ok(mut guard)=reg.mileage.lock(){
        if let Some(m)=guard.as_mut(){
            if m.beat(std::time::Instant::now()).is_err(){eprintln!("memory runtime checkpoint failed")}
        }
    }
}

/// Runs a real newline-delimited JSON-RPC 2.0 MCP server over stdin/stdout.
/// All diagnostics go to stderr; stdout carries only JSON-RPC responses.
pub fn serve_mcp_stdio_io<R: BufRead, W: Write>(
    store: MemoryStore,
    caller: CompatCaller,
    reader: R,
    writer: W,
) -> Result<(), String> {
    let context = maintenance::MaintenanceContext::from_caller(&caller);
    serve_mcp_stdio_io_with_maintenance(store, caller, context, reader, writer)
}

pub fn serve_mcp_stdio_io_with_maintenance<R: BufRead, W: Write>(
    mut store: MemoryStore,
    caller: CompatCaller,
    context: maintenance::MaintenanceContext,
    mut reader: R,
    mut writer: W,
) -> Result<(), String> {
    let context = context.with_workspace(caller.trusted_identity().1);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let capture_cap=capture_service::CaptureCaller::stdio(&caller).validated_advertisement(&store).allows_large_envelope();
        let line_limit=if capture_cap{capture_service::MAX_CAPTURE_ENVELOPE_BYTES}else{MAX_STDIO_LINE_BYTES};
        let n = std::io::Read::take(&mut reader,(line_limit+1) as u64)
            .read_until(b'\n', &mut buf)
            .map_err(|e| format!("stdin read error: {e}"))?;
        if n == 0 {
            break;
        }
        if buf.len() > line_limit {
            // Drain overlong input without allocating unbounded memory or interpreting
            // the rest of that request as a new JSON-RPC operation.
            if buf.last()!=Some(&b'\n'){
                loop{
                    let available=reader.fill_buf().map_err(|e|format!("stdin drain error: {e}"))?;
                    if available.is_empty(){break;}
                    let end=available.iter().position(|b|*b==b'\n');
                    let count=end.map(|i|i+1).unwrap_or(available.len());
                    reader.consume(count);
                    if end.is_some(){break;}
                }
            }
            let err_json = serde_json::json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": { "code": -32600, "message": "MCP request line exceeds maximum allowed size" }
            })
            .to_string();
            writeln!(writer, "{err_json}").map_err(|e| format!("stdout write error: {e}"))?;
            writer
                .flush()
                .map_err(|e| format!("stdout flush error: {e}"))?;
            continue;
        }
        let line = match String::from_utf8(buf.clone()) {
            Ok(s) => s,
            Err(_) => {
                let err_json = serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32700, "message": "Invalid UTF-8 in JSON-RPC request" }
                })
                .to_string();
                writeln!(writer, "{err_json}").map_err(|e| format!("stdout write error: {e}"))?;
                writer
                    .flush()
                    .map_err(|e| format!("stdout flush error: {e}"))?;
                continue;
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let capture_context = capture_service::CaptureCaller::stdio(&caller);
        let capture_advertisement=capture_context.validated_advertisement(&store);
        let identity=caller.trusted_identity();
        let context=if console_memory_v2::recall_service_scope::maintenance_fixed_scope_known(&store,identity.0,identity.1){
            context.clone()
        } else {context.clone().with_permissions(false,false,false)};
        let response = match capture_service::intercept_mcp(&mut store, &capture_context, trimmed) {
            Some(response) => response,
            None if trimmed.len()>MAX_STDIO_LINE_BYTES=>Some(serde_json::json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"oversized non-capture request"}}).to_string()),
            None => match maintenance::intercept_mcp(&mut store, &context, trimmed) {
                Some(response) => response,
                None => match caller.clone().canonical_for_store(&store) {
                    Ok(canonical)=>{
                        let identity=canonical.trusted_identity();
                        let trusted=recall_service::RecallCaller{
                            member:identity.0.to_string(),workspace:identity.1.to_string(),allow_write:identity.2,
                        };
                        recall_service::handle_mcp(&mut store,&trusted,canonical,trimmed)
                            .map(|out|maintenance::augment_tools_list(&context,trimmed,out))
                            .map(|out|capture_service::augment_tools_list(&capture_advertisement,trimmed,out))
                    }
                    Err(_)=>serde_json::from_str::<serde_json::Value>(trimmed).ok()
                        .and_then(|v|v.get("id").cloned())
                        .map(|id|serde_json::json!({"jsonrpc":"2.0","id":id,"error":{"code":-32003,"message":"fixed workspace is unknown, ambiguous, archived or unauthorized"}}).to_string()),
                },
            },
        };
        if let Some(resp) = response {
            writeln!(writer, "{resp}").map_err(|e| format!("stdout write error: {e}"))?;
            writer
                .flush()
                .map_err(|e| format!("stdout flush error: {e}"))?;
        }
    }
    Ok(())
}

pub fn serve_mcp_stdio(store: MemoryStore, caller: CompatCaller) -> Result<(), String> {
    let context = maintenance::MaintenanceContext::from_caller(&caller);
    serve_mcp_stdio_with_maintenance(store, caller, context)
}

pub fn serve_mcp_stdio_with_maintenance(
    store: MemoryStore,
    caller: CompatCaller,
    context: maintenance::MaintenanceContext,
) -> Result<(), String> {
    let (member, write, permanent, forget) = caller.service_scope();
    if context.member != member
        || (context.write && !write)
        || (context.permanent && !permanent)
        || (context.forget && !forget)
    {
        return Err("maintenance context does not match authenticated MCP caller".into());
    }
    let stdin = io::stdin();
    let stdout = io::stdout();
    serve_mcp_stdio_io_with_maintenance(store, caller, context, stdin.lock(), stdout.lock())
}

pub fn default_loopback_addr() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
}

#[cfg(test)]
mod review_fix_tests {
    use super::*;
    use axum::response::IntoResponse;
    use console_memory_v2::compat::HttpRequest;

    #[test]
    fn recall_extended_rejects_out_of_range_limit() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = MemoryStore::open(dir.path()).unwrap();
        let caller = recall_service::RecallCaller {
            member: "alice".into(),
            workspace: "ws-test".into(),
            allow_write: false,
        };
        let req = HttpRequest {
            method: "POST",
            target: "/recall-api/extended",
            body: r#"{"query":"hello","limit":-5}"#,
        };
        let resp = recall_service::handle_http(
            &mut store,
            &caller,
            CompatCaller::read_only("alice", "ws-test").unwrap(),
            req,
        )
        .unwrap();
        assert_eq!(resp.status, 400);
        let body: serde_json::Value = serde_json::from_str(&resp.body).unwrap();
        assert_eq!(body["ok"], false);
        assert_eq!(body["code"], "bad-args");
    }

    #[test]
    fn cors_allows_workspace_b64_header() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:1420"),
        );
        let mut resp = StatusCode::NO_CONTENT.into_response();
        attach_cors_headers(&headers, &mut resp);
        let allow = resp
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_HEADERS)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(allow.contains("X-UC-Workspace-B64"), "allow={allow}");
    }
}
