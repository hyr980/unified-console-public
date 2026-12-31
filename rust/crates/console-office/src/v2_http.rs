//! Office v2 P2-A HTTP API router, SSE event stream, and MCP `office_call` dispatcher.
//!
//! Conventions aligned with `crate::http_api`:
//! - Auth headers: `x-console-internal` / `x-office-ui` (fail-closed when configured)
//! - CORS: allows loopback & Tauri origins, rejects `Origin: null` and external origins
//! - Body limit: 2 MiB (`DefaultBodyLimit::max(2 * 1024 * 1024)`)
//!
//! Uses only existing workspace crates (`axum`, `chrono`, `futures`, `serde`,
//! `serde_json`, `tokio`, plus `reqwest` and `tempfile` in tests).

use crate::ulid::{new_ulid, LOBBY_ROOM_ID, LOBBY_WORKSPACE_ID};
use crate::v2_dispatch::V2Dispatcher;
use crate::v2_router::{
    reject_archive_write, reject_deprecated_op, reject_identity_override, reject_legacy_params,
    validate_id_or_lobby, CallerContext, OfficeV2Router, RouteSendOutcome,
    RouteSendRequest, V2ApiError, ERR_REPLY_ROOM_MISMATCH,
};
use crate::v2_store::{
    DeliveryStatus, MemberKind, OfficeV2Store, ReplyPolicy, RoomMemberRecord, RoomRecord,
    StoreError, WakeMode,
};
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use futures::stream::Stream;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;

const EVENT_CHANNEL_CAPACITY: usize = 256;
const DEFAULT_PAGE_LIMIT: usize = 50;
const DEFAULT_DISPATCH_LIMIT: usize = 32;
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
const SSE_TICKET_TTL_SECS: u64 = 60;
const ERR_SESSION_UNREGISTERED: &str = "OFFICE_SESSION_UNREGISTERED";
/// Cooldown starts when a background read-only recheck *finishes*; in-flight
/// de-duplication handles anything slower than this (up to the request timeout).
const RECHECK_COOLDOWN_SECS: u64 = 3;
/// Upper bound on concurrent background delivery rechecks across all requests.
const MAX_CONCURRENT_BACKGROUND_RECHECKS: usize = 8;

/// RAII guard for a background recheck slot: releases the concurrency permit and
/// switches the per-delivery slot from `in_flight` to cooldown when dropped (even on
/// cancellation/panic).
struct RecheckPermit {
    app: V2AppState,
    delivery_id: String,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

impl Drop for RecheckPermit {
    fn drop(&mut self) {
        self.app.finish_recheck_slot(&self.delivery_id);
    }
}

// ---------------------------------------------------------------------------
// 1. SSE Event types & Application State
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum V2Event {
    MessageCreated {
        room_id: String,
        msg_id: String,
        cursor: u64,
        from_agent: String,
        created_at: String,
    },
    DeliveryUpdated {
        room_id: String,
        msg_id: String,
        agent_id: String,
        delivery_id: String,
        status: DeliveryStatus,
        detail: String,
        updated_at: String,
    },
    MemberSlotUpdated {
        room_id: String,
        agent_id: String,
        kind: MemberKind,
        active_session_id: String,
        handover_in_progress: bool,
        wake_mode: WakeMode,
        last_read_cursor: u64,
    },
    RoomUpdated {
        room_id: String,
        workspace_id: String,
        name: String,
        archived: bool,
    },
}

impl V2Event {
    fn event_name(&self) -> &'static str {
        match self {
            Self::MessageCreated { .. } => "message_created",
            Self::DeliveryUpdated { .. } => "delivery_updated",
            Self::MemberSlotUpdated { .. } => "member_slot_updated",
            Self::RoomUpdated { .. } => "room_updated",
        }
    }

    fn from_member(member: &RoomMemberRecord) -> Self {
        Self::MemberSlotUpdated {
            room_id: member.room_id.clone(),
            agent_id: member.agent_id.clone(),
            kind: member.kind,
            active_session_id: member.active_session_id.clone(),
            handover_in_progress: member.handover_in_progress,
            wake_mode: member.wake_mode,
            last_read_cursor: member.last_read_cursor,
        }
    }

    fn from_room(room: &RoomRecord) -> Self {
        Self::RoomUpdated {
            room_id: room.id.clone(),
            workspace_id: room.workspace_id.clone(),
            name: room.name.clone(),
            archived: room.archived,
        }
    }
}

/// Outcome of verifying a local session against authoritative `ControlStore` records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustedSessionResolution {
    /// Session is registered for this agent; `workspace_id` is `Some(...)` if mapped to a known workspace.
    Registered { workspace_id: Option<String> },
    /// Session is NOT registered for this agent in `ControlStore` (must reject local send).
    Unregistered,
}

/// Resolves a local caller's trusted `workspace_id` from auth context / `ControlStore`.
///
/// Remote callers bypass this check and are never constrained to a local workspace binding.
pub trait TrustedWorkspaceResolver: Send + Sync {
    fn resolve_trusted_workspace(
        &self,
        agent_id: &str,
        session_id: Option<&str>,
    ) -> Option<String>;

    /// Distinguishes a registered session without a mapped workspace from an unregistered session.
    fn resolve_trusted_session(
        &self,
        agent_id: &str,
        session_id: Option<&str>,
    ) -> TrustedSessionResolution {
        match self.resolve_trusted_workspace(agent_id, session_id) {
            Some(ws) => TrustedSessionResolution::Registered {
                workspace_id: Some(ws),
            },
            None => TrustedSessionResolution::Unregistered,
        }
    }

    /// Validates that a handover target `new_session_id` belongs to `agent_id` and matches `room_workspace_id`.
    fn validate_handover_target(
        &self,
        _agent_id: &str,
        _new_session_id: &str,
        _room_workspace_id: &str,
    ) -> Result<(), V2ApiError> {
        Ok(())
    }
}

/// Resolves a caller's authoritative `MemberKind` (`local` | `remote`) from runtime evidence
/// (`ControlStore` hosts + `dot_wake` target list) — never from untrusted request body fields.
pub trait RuntimeKindResolver: Send + Sync {
    fn resolve_kind(&self, agent_id: &str) -> Option<MemberKind>;
}

/// Production `TrustedWorkspaceResolver` backed by `ControlStore` (`sessions.json`) + `OfficeV2Store`.
pub struct ControlStoreWorkspaceResolver {
    control_data_root: PathBuf,
    store: Arc<OfficeV2Store>,
}

impl ControlStoreWorkspaceResolver {
    pub fn new(control_data_root: PathBuf, store: Arc<OfficeV2Store>) -> Self {
        Self {
            control_data_root,
            store,
        }
    }
}

impl TrustedWorkspaceResolver for ControlStoreWorkspaceResolver {
    fn resolve_trusted_workspace(
        &self,
        agent_id: &str,
        session_id: Option<&str>,
    ) -> Option<String> {
        match self.resolve_trusted_session(agent_id, session_id) {
            TrustedSessionResolution::Registered { workspace_id } => workspace_id,
            TrustedSessionResolution::Unregistered => None,
        }
    }

    fn resolve_trusted_session(
        &self,
        agent_id: &str,
        session_id: Option<&str>,
    ) -> TrustedSessionResolution {
        let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return TrustedSessionResolution::Unregistered;
        };
        let cs = console_shared::store::ControlStore::new(&self.control_data_root);
        let Some(rec) = cs
            .load_sessions()
            .into_iter()
            .find(|s| s.agent_id.eq_ignore_ascii_case(agent_id) && s.session_id == sid)
        else {
            return TrustedSessionResolution::Unregistered;
        };
        let ws_path = rec.workspace.trim();
        if ws_path.is_empty() {
            return TrustedSessionResolution::Registered { workspace_id: None };
        }
        let mapped = self
            .store
            .get_workspace_by_path(ws_path)
            .ok()
            .flatten()
            .map(|w| w.id);
        TrustedSessionResolution::Registered {
            workspace_id: mapped,
        }
    }

    fn validate_handover_target(
        &self,
        agent_id: &str,
        new_session_id: &str,
        room_workspace_id: &str,
    ) -> Result<(), V2ApiError> {
        let sid = new_session_id.trim();
        let cs = console_shared::store::ControlStore::new(&self.control_data_root);
        let sessions = cs.load_sessions();
        let Some(rec) = sessions.iter().find(|s| s.session_id == sid) else {
            return Err(V2ApiError::new(
                ERR_SESSION_UNREGISTERED,
                404,
                Some("new_session_id"),
                format!("session `{sid}` is not registered in control store"),
                false,
                Some(json!({ "agentId": agent_id, "newSessionId": sid })),
            ));
        };
        if !rec.agent_id.eq_ignore_ascii_case(agent_id) {
            return Err(V2ApiError::new(
                ERR_REPLY_ROOM_MISMATCH,
                409,
                Some("new_session_id"),
                format!(
                    "session `{sid}` belongs to agent `{}`, not `{agent_id}`",
                    rec.agent_id
                ),
                false,
                Some(json!({
                    "expectedAgentId": agent_id,
                    "actualAgentId": rec.agent_id,
                    "newSessionId": sid,
                })),
            ));
        }
        if room_workspace_id != LOBBY_WORKSPACE_ID {
            let ws_path = rec.workspace.trim();
            if !ws_path.is_empty() {
                let mapped_ws = self
                    .store
                    .get_workspace_by_path(ws_path)
                    .ok()
                    .flatten()
                    .map(|w| w.id);
                if mapped_ws.as_deref() != Some(room_workspace_id) {
                    return Err(V2ApiError::new(
                        ERR_REPLY_ROOM_MISMATCH,
                        409,
                        Some("new_session_id"),
                        format!(
                            "session `{sid}` workspace `{ws_path}` does not match room workspace `{room_workspace_id}`"
                        ),
                        false,
                        Some(json!({
                            "sessionWorkspace": ws_path,
                            "mappedWorkspaceId": mapped_ws,
                            "roomWorkspaceId": room_workspace_id,
                        })),
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Production `RuntimeKindResolver` matching `desktop/src/utils/memberClassification.ts`.
pub struct ControlStoreKindResolver {
    control_data_root: PathBuf,
    office_dir: PathBuf,
}

impl ControlStoreKindResolver {
    pub fn new(control_data_root: PathBuf, office_dir: PathBuf) -> Self {
        Self {
            control_data_root,
            office_dir,
        }
    }
}

impl RuntimeKindResolver for ControlStoreKindResolver {
    fn resolve_kind(&self, agent_id: &str) -> Option<MemberKind> {
        let cs = console_shared::store::ControlStore::new(&self.control_data_root);
        let has_hosts = cs
            .get_agent(agent_id)
            .map(|a| !a.hosts.is_empty())
            .unwrap_or(false);
        let cfg_path = self.office_dir.join("dot-wake-config.json");
        let is_dot_target = std::fs::read_to_string(&cfg_path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v.get("targets").and_then(Value::as_array).cloned())
            .map(|arr| {
                arr.iter().any(|t| {
                    t.get("id")
                        .and_then(Value::as_str)
                        .map(|id| id.eq_ignore_ascii_case(agent_id))
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false);
        Some(crate::v2_router::classify_member_kind(
            has_hosts,
            false,
            is_dot_target || crate::codex_dot::registered(&self.control_data_root, agent_id),
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthKind {
    Internal,
    Ui,
    Unconfigured,
}

#[derive(Clone)]
pub struct V2AppState {
    pub store: Arc<OfficeV2Store>,
    pub router: Arc<OfficeV2Router>,
    pub dispatcher: Arc<V2Dispatcher>,
    pub events: broadcast::Sender<V2Event>,
    pub archive_dir: Option<PathBuf>,
    pub internal_token: Option<String>,
    pub ui_token: Option<String>,
    pub require_auth: bool,
    pub workspace_resolver: Option<Arc<dyn TrustedWorkspaceResolver>>,
    pub kind_resolver: Option<Arc<dyn RuntimeKindResolver>>,
    sse_tickets: Arc<Mutex<HashMap<String, Instant>>>,
    /// Per-deliveryId in-flight guard for background read-only rechecks plus the
    /// cooldown start time (set when a recheck *finishes*, not when it starts).
    recheck_inflight: Arc<Mutex<HashMap<String, RecheckSlot>>>,
    recheck_concurrency: Arc<tokio::sync::Semaphore>,
}

#[derive(Debug, Clone, Copy)]
struct RecheckSlot {
    in_flight: bool,
    cooldown_until: Option<Instant>,
}

impl V2AppState {
    pub fn new(
        store: Arc<OfficeV2Store>,
        router: Arc<OfficeV2Router>,
        dispatcher: Arc<V2Dispatcher>,
        archive_dir: Option<PathBuf>,
        internal_token: Option<String>,
        ui_token: Option<String>,
    ) -> Self {
        let (events, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self {
            store,
            router,
            dispatcher,
            events,
            archive_dir,
            internal_token,
            ui_token,
            require_auth: false,
            workspace_resolver: None,
            kind_resolver: None,
            sse_tickets: Arc::new(Mutex::new(HashMap::new())),
            recheck_inflight: Arc::new(Mutex::new(HashMap::new())),
            recheck_concurrency: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_BACKGROUND_RECHECKS)),
        }
    }

    /// Try to reserve a background recheck slot for `delivery_id`.
    ///
    /// A recheck can take up to the default request timeout (8s), much longer than the
    /// old 3s cooldown, so the guard is per-delivery **in-flight** plus a cooldown that
    /// only starts after the recheck finishes. Bounded total concurrency prevents slow
    /// hosts from piling up tasks. Returns `None` when busy/cooling or at capacity.
    fn try_acquire_recheck_slot(&self, delivery_id: &str) -> Option<RecheckPermit> {
        let now = Instant::now();
        let mut map = self.recheck_inflight.lock().ok()?;
        map.retain(|_, slot| {
            slot.in_flight || slot.cooldown_until.is_some_and(|until| until > now)
        });
        if map
            .get(delivery_id)
            .is_some_and(|slot| slot.in_flight || slot.cooldown_until.is_some_and(|until| until > now))
        {
            return None;
        }
        let permit = self.recheck_concurrency.clone().try_acquire_owned().ok()?;
        map.insert(
            delivery_id.to_string(),
            RecheckSlot {
                in_flight: true,
                cooldown_until: None,
            },
        );
        Some(RecheckPermit {
            app: self.clone(),
            delivery_id: delivery_id.to_string(),
            _permit: permit,
        })
    }

    fn finish_recheck_slot(&self, delivery_id: &str) {
        if let Ok(mut map) = self.recheck_inflight.lock() {
            map.insert(
                delivery_id.to_string(),
                RecheckSlot {
                    in_flight: false,
                    cooldown_until: Some(Instant::now() + Duration::from_secs(RECHECK_COOLDOWN_SECS)),
                },
            );
        }
    }

    pub fn issue_sse_ticket(&self) -> String {
        let now = Instant::now();
        let ticket = format!("evt_{}", new_ulid());
        if let Ok(mut map) = self.sse_tickets.lock() {
            map.retain(|_, exp| *exp > now);
            map.insert(ticket.clone(), now + Duration::from_secs(SSE_TICKET_TTL_SECS));
        }
        ticket
    }

    pub fn consume_sse_ticket(&self, ticket: &str) -> bool {
        let clean = ticket.trim();
        if clean.is_empty() {
            return false;
        }
        let now = Instant::now();
        if let Ok(mut map) = self.sse_tickets.lock() {
            map.retain(|_, exp| *exp > now);
            return map.remove(clean).is_some_and(|exp| exp > now);
        }
        false
    }

    fn auth_kind(&self, headers: &HeaderMap) -> Option<AuthKind> {
        let cfg_internal = non_empty_opt(&self.internal_token);
        let cfg_ui = non_empty_opt(&self.ui_token);
        if cfg_internal.is_none() && cfg_ui.is_none() {
            return Some(AuthKind::Unconfigured);
        }
        let got_internal = headers
            .get("x-console-internal")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let got_ui = headers
            .get("x-office-ui")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let (Some(expected), Some(actual)) = (cfg_internal, got_internal) {
            if constant_time_eq(expected.as_bytes(), actual.as_bytes()) {
                return Some(AuthKind::Internal);
            }
        }
        if let (Some(expected), Some(actual)) = (cfg_ui, got_ui) {
            if constant_time_eq(expected.as_bytes(), actual.as_bytes()) {
                return Some(AuthKind::Ui);
            }
        }
        None
    }

    pub fn with_require_auth(mut self, require: bool) -> Self {
        self.require_auth = require;
        self
    }

    pub fn with_workspace_resolver(mut self, resolver: Arc<dyn TrustedWorkspaceResolver>) -> Self {
        self.workspace_resolver = Some(resolver);
        self
    }

    pub fn with_kind_resolver(mut self, resolver: Arc<dyn RuntimeKindResolver>) -> Self {
        self.kind_resolver = Some(resolver);
        self
    }

    pub fn publish(&self, event: V2Event) {
        let _ = self.events.send(event);
    }

    fn has_configured_tokens(&self) -> bool {
        non_empty_opt(&self.internal_token).is_some() || non_empty_opt(&self.ui_token).is_some()
    }

    fn is_authorized(&self, headers: &HeaderMap) -> bool {
        let cfg_internal = non_empty_opt(&self.internal_token);
        let cfg_ui = non_empty_opt(&self.ui_token);
        if cfg_internal.is_none() && cfg_ui.is_none() {
            return true;
        }
        let got_internal = headers
            .get("x-console-internal")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let got_ui = headers
            .get("x-office-ui")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let (Some(expected), Some(actual)) = (cfg_internal, got_internal) {
            if constant_time_eq(expected.as_bytes(), actual.as_bytes()) {
                return true;
            }
        }
        if let (Some(expected), Some(actual)) = (cfg_ui, got_ui) {
            if constant_time_eq(expected.as_bytes(), actual.as_bytes()) {
                return true;
            }
        }
        false
    }
}

fn non_empty_opt(opt: &Option<String>) -> Option<&str> {
    opt.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

// ---------------------------------------------------------------------------
// 2. CORS & Auth middleware (matching `crate::http_api` conventions)
// ---------------------------------------------------------------------------

fn is_allowed_origin(origin: &str) -> bool {
    if origin == "http://tauri.localhost"
        || origin == "https://tauri.localhost"
        || origin == "tauri://localhost"
        || origin == "http://127.0.0.1:1420"
        || origin == "http://localhost:1420"
    {
        return true;
    }
    for prefix in ["http://127.0.0.1:", "http://localhost:"] {
        if let Some(port_str) = origin.strip_prefix(prefix) {
            if !port_str.is_empty() && port_str.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(port) = port_str.parse::<u16>() {
                    return port > 0;
                }
            }
        }
    }
    false
}

fn check_cors(headers: &HeaderMap) -> Result<Option<String>, Response> {
    let Some(origin) = headers.get("origin").and_then(|v| v.to_str().ok()) else {
        return Ok(None);
    };
    if is_allowed_origin(origin) {
        Ok(Some(origin.to_string()))
    } else {
        Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "error": "跨源请求被拒：只接受本机 UC 桌面端、本机 loopback 页面与不带 Origin 的接入端（已拒绝 Origin: null）"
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
            h.insert(
                "access-control-allow-methods",
                HeaderValue::from_static("GET, POST, DELETE, OPTIONS"),
            );
            h.insert(
                "access-control-allow-headers",
                HeaderValue::from_static("Content-Type, X-Office-UI, X-Console-Internal, X-SSE-Ticket"),
            );
        }
    }
    resp
}

async fn v2_guard_middleware(
    State(state): State<V2AppState>,
    mut req: Request<Body>,
    next: Next,
) -> Response {
    let cors = match check_cors(req.headers()) {
        Ok(c) => c,
        Err(err_resp) => return err_resp,
    };

    if req.method() == Method::OPTIONS {
        return with_cors(StatusCode::NO_CONTENT.into_response(), cors);
    }

    let header_sse_ticket = req
        .headers()
        .get("x-sse-ticket")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let query_sse_ticket = extract_query_param(req.uri().query(), "ticket");
    let is_sse_ticket_ok = req.method() == Method::GET
        && req.uri().path() == "/api/v2/events"
        && header_sse_ticket
            .or(query_sse_ticket.as_deref())
            .is_some_and(|t| state.consume_sse_ticket(t));

    if (state.require_auth || state.has_configured_tokens())
        && !is_sse_ticket_ok
        && (!state.has_configured_tokens() || !state.is_authorized(req.headers()))
    {
        let resp = (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "code": "OFFICE_UNAUTHORIZED",
                "message": "需要有效的本机内部凭据（X-Console-Internal / X-Office-UI）",
            })),
        )
            .into_response();
        return with_cors(resp, cors);
    }

    // No request tracing currently logs these fields in console-office. Redact
    // compatibility query credentials at the middleware boundary anyway, and
    // consume/remove the header before handlers or downstream diagnostics.
    strip_sse_credentials(&mut req);
    let resp = next.run(req).await;
    with_cors(resp, cors)
}

fn strip_sse_credentials(req: &mut Request<Body>) {
    if req.uri().path() != "/api/v2/events" {
        return;
    }
    req.headers_mut().remove("x-sse-ticket");
    if let Some(path_query) = req.uri().path_and_query() {
        let redacted = redact_query_ticket(path_query.as_str());
        if redacted != path_query.as_str() {
            let mut parts = req.uri().clone().into_parts();
            // The bracket form is for human diagnostics. Encode it for URI grammar.
            if let Ok(safe) = redacted.replace("[REDACTED]", "%5BREDACTED%5D").parse() {
                parts.path_and_query = Some(safe);
                if let Ok(uri) = axum::http::Uri::from_parts(parts) {
                    *req.uri_mut() = uri.clone();
                    // Axum also keeps the original URI for nested routing.
                    if req.extensions().get::<axum::extract::OriginalUri>().is_some() {
                        req.extensions_mut().insert(axum::extract::OriginalUri(uri));
                    }
                }
            }
        }
    }
}

fn extract_query_param(query: Option<&str>, key: &str) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key && !v.trim().is_empty() {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

fn is_sse_ticket_key(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| (b as char).to_digit(16).map(|n| n as u8);
            if let (Some(hi), Some(lo)) = (hex(bytes[i+1]), hex(bytes[i+2])) {
                decoded.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    decoded.eq_ignore_ascii_case(b"ticket")
}

/// Redacts the compatibility SSE ticket query before downstream diagnostics.
pub fn redact_query_ticket(raw: &str) -> String {
    let (prefix, query_and_frag) = match raw.split_once('?') {
        Some((p, q)) => (Some(p), q),
        None => (None, raw),
    };
    let (query, fragment) = match query_and_frag.split_once('#') {
        Some((q, f)) => (q, Some(f)),
        None => (query_and_frag, None),
    };
    if query.is_empty() {
        return raw.to_string();
    }
    let redacted = query
        .split('&')
        .map(|pair| match pair.split_once('=') {
            Some((k, _)) if is_sse_ticket_key(k) => format!("{k}=[REDACTED]"),
            _ => pair.to_string(),
        })
        .collect::<Vec<_>>()
        .join("&");
    let mut out = String::new();
    if let Some(p) = prefix {
        out.push_str(p);
        out.push('?');
    }
    out.push_str(&redacted);
    if let Some(f) = fragment {
        out.push('#');
        out.push_str(f);
    }
    out
}

// ---------------------------------------------------------------------------
// 3. Router builder
// ---------------------------------------------------------------------------

pub fn build_v2_router(state: V2AppState) -> Router {
    Router::new()
        .route(
            "/api/v2/workspaces",
            get(list_workspaces).post(register_workspace),
        )
        .route("/api/v2/rooms", get(list_rooms))
        .route("/api/v2/rooms/:id/archive", post(archive_room))
        .route(
            "/api/v2/rooms/:id/members",
            get(list_room_members).post(upsert_room_member),
        )
        .route(
            "/api/v2/rooms/:id/members/:agent_id",
            axum::routing::delete(remove_room_member),
        )
        .route(
            "/api/v2/rooms/:id/members/:agent_id/bind",
            post(bind_room_member),
        )
        .route("/api/v2/rooms/:id/handover", post(room_handover))
        .route(
            "/api/v2/rooms/:id/messages",
            get(list_room_messages).post(send_room_message),
        )
        .route("/api/v2/rooms/:id/read", post(mark_room_read))
        .route("/api/v2/messages/:id", get(get_message))
        .route("/api/v2/messages/:id/deliveries", get(get_message_deliveries))
        .route("/api/v2/deliveries/:id/recheck", post(recheck_delivery_handler))
        .route("/api/v2/archive/messages", get(get_archive_messages))
        .route("/api/v2/events/ticket", post(issue_sse_ticket_handler))
        .route("/api/v2/events", get(sse_events))
        .route("/api/v2/mcp/call", post(mcp_office_call))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            v2_guard_middleware,
        ))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

// ---------------------------------------------------------------------------
// 4. Error helpers
// ---------------------------------------------------------------------------

fn api_error_response(err: V2ApiError) -> Response {
    let status = StatusCode::from_u16(err.http_status).unwrap_or(StatusCode::BAD_REQUEST);
    (status, Json(err.to_json())).into_response()
}

fn store_error_response(err: StoreError) -> Response {
    api_error_response(V2ApiError::from(err))
}

/// Launch once at production startup, after acquiring the listener and before
/// accepting new requests. Previous claims are ambiguous and must never be
/// replayed; only genuinely unsubmitted rows can enter the normal CAS dispatcher.
pub(crate) fn start_delivery_recovery(state: &V2AppState) {
    // Do not start the periodic dispatcher if the startup boundary could
    // not be recorded durably. Old queued rows may still be ambiguous.
    if let Err(error) = state.store.mark_interrupted_claims() {
        eprintln!("[v2_recovery] unable to record interrupted claims: {error}");
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        use futures::StreamExt;
        let mut after_id = String::new();
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            if let Err(error) = state.dispatcher
                .dispatch_pending(None, "v2-recovery", DEFAULT_DISPATCH_LIMIT).await
            {
                eprintln!("[v2_recovery] dispatch scan failed: {error}");
            }
            let rows = match state.store.list_recovery_receipts(&after_id, DEFAULT_DISPATCH_LIMIT) {
                Ok(rows) => rows,
                Err(error) => {
                    eprintln!("[v2_recovery] receipt scan failed: {error}");
                    continue;
                }
            };
            after_id = if rows.len() < DEFAULT_DISPATCH_LIMIT {
                String::new()
            } else {
                rows.last().map(|row| row.delivery_id.clone()).unwrap_or_default()
            };
            futures::stream::iter(rows.into_iter().map(|delivery| {
                let state = state.clone();
                async move {
                    let Some(_guard) = state.try_acquire_recheck_slot(&delivery.delivery_id)
                    else { return; };
                    match state.dispatcher.recover_receipt(&delivery).await {
                        Ok(Some(updated)) => {
                            if let Ok(Some(msg)) = state.store.get_message_by_id(&updated.msg_id) {
                                state.publish(V2Event::DeliveryUpdated {
                                    room_id: msg.room_id,
                                    msg_id: updated.msg_id,
                                    agent_id: updated.agent_id,
                                    delivery_id: updated.delivery_id,
                                    status: updated.status,
                                    detail: updated.detail,
                                    updated_at: updated.updated_at,
                                });
                            }
                        }
                        Ok(None) => {},
                        Err(error) => eprintln!("[v2_recovery] receipt check failed: {error}"),
                    }
                }
            })).buffer_unordered(MAX_CONCURRENT_BACKGROUND_RECHECKS)
                .collect::<Vec<_>>().await;
        }
    });
}

fn spawn_dispatch(state: &V2AppState, room_id: String, worker_id: &'static str) {
    let dispatcher = state.dispatcher.clone();
    tokio::spawn(async move {
        // Bounded multi-batch drain: claim/dispatch DEFAULT_DISPATCH_LIMIT per batch and
        // continue while the previous batch filled the limit, so backlog beyond 32 is
        // delivered automatically without waiting for another trigger.
        const MAX_BATCHES: usize = 64;
        for _ in 0..MAX_BATCHES {
            let Ok(report) = dispatcher
                .dispatch_pending(Some(&room_id), worker_id, DEFAULT_DISPATCH_LIMIT)
                .await
            else {
                break;
            };
            if report.claimed < DEFAULT_DISPATCH_LIMIT {
                break;
            }
        }
    });
}

// ---------------------------------------------------------------------------
// 5. Workspace & Room handlers
// ---------------------------------------------------------------------------

async fn list_workspaces(State(st): State<V2AppState>) -> Response {
    match st.store.list_workspaces() {
        Ok(workspaces) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "workspaces": workspaces })),
        )
            .into_response(),
        Err(e) => store_error_response(e),
    }
}

#[derive(Debug, Deserialize)]
struct RegisterWorkspaceBody {
    #[serde(default)]
    name: String,
    path: String,
}

async fn register_workspace(
    State(st): State<V2AppState>,
    Json(body): Json<RegisterWorkspaceBody>,
) -> Response {
    if body.path.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "code": "OFFICE_WORKSPACE_REQUIRED",
                "message": "workspace path is required",
            })),
        )
            .into_response();
    }
    match st.store.ensure_workspace_and_room(&body.name, &body.path) {
        Ok((ws, room)) => {
            st.publish(V2Event::from_room(&room));
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "workspace": ws,
                    "room": room,
                })),
            )
                .into_response()
        }
        Err(e) => store_error_response(e),
    }
}

#[derive(Debug, Default, Deserialize)]
struct ListRoomsQuery {
    #[serde(default, rename = "include_archived")]
    include_archived: Option<bool>,
    #[serde(default, rename = "includeArchived")]
    include_archived_camel: Option<bool>,
}

async fn list_rooms(State(st): State<V2AppState>, Query(q): Query<ListRoomsQuery>) -> Response {
    let include_archived = q
        .include_archived
        .or(q.include_archived_camel)
        .unwrap_or(false);
    match st.store.list_rooms(include_archived) {
        Ok(rooms) => (StatusCode::OK, Json(json!({ "ok": true, "rooms": rooms }))).into_response(),
        Err(e) => store_error_response(e),
    }
}

async fn archive_room(State(st): State<V2AppState>, headers: HeaderMap, AxumPath(room_id): AxumPath<String>) -> Response {
    if let Some(caller) = headers.get("x-office-caller").and_then(|v| v.to_str().ok()).map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if !caller.eq_ignore_ascii_case("boss") {
            return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "code": "OFFICE_FORBIDDEN", "message": "仅老板可归档房间" }))).into_response();
        }
    }
    if let Err(err) = validate_id_or_lobby("room_id", &room_id, "room") {
        return api_error_response(err);
    }
    if room_id == LOBBY_ROOM_ID {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "code": "OFFICE_LOBBY_PROTECTED",
                "message": "lobby room cannot be archived",
            })),
        )
            .into_response();
    }
    match st.store.archive_room(&room_id, true) {
        Ok(room) => {
            st.publish(V2Event::from_room(&room));
            (StatusCode::OK, Json(json!({ "ok": true, "room": room }))).into_response()
        }
        Err(e) => store_error_response(e),
    }
}

// ---------------------------------------------------------------------------
// 6. Member & Handover CAS handlers
// ---------------------------------------------------------------------------

async fn list_room_members(
    State(st): State<V2AppState>,
    AxumPath(room_id): AxumPath<String>,
) -> Response {
    if let Err(err) = validate_id_or_lobby("room_id", &room_id, "room") {
        return api_error_response(err);
    }
    match st.store.get_room(&room_id) {
        Ok(Some(_)) => {}
        Ok(None) => return api_error_response(V2ApiError::room_not_found(&room_id)),
        Err(e) => return store_error_response(e),
    }
    match st.store.list_room_members(&room_id) {
        Ok(members) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "roomId": room_id, "members": members })),
        )
            .into_response(),
        Err(e) => store_error_response(e),
    }
}

#[derive(Debug, Deserialize)]
struct UpsertMemberBody {
    #[serde(alias = "agentId")]
    agent_id: String,
    kind: MemberKind,
    #[serde(default = "default_wake_mode", alias = "wakeMode")]
    wake_mode: WakeMode,
}

fn default_wake_mode() -> WakeMode {
    WakeMode::Auto
}

async fn upsert_room_member(
    State(st): State<V2AppState>,
    AxumPath(room_id): AxumPath<String>,
    Json(body): Json<UpsertMemberBody>,
) -> Response {
    if let Err(err) = validate_id_or_lobby("room_id", &room_id, "room") {
        return api_error_response(err);
    }
    match st.store.get_room(&room_id) {
        Ok(Some(room)) if room.archived => {
            return api_error_response(V2ApiError::archive_read_only("upsert_room_member"));
        }
        Ok(Some(_)) => {}
        Ok(None) => return api_error_response(V2ApiError::room_not_found(&room_id)),
        Err(e) => return store_error_response(e),
    }
    let agent_id = body.agent_id.trim();
    if agent_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "code": "OFFICE_INVALID_ID_FORMAT",
                "field": "agent_id",
                "message": "agent_id cannot be empty",
            })),
        )
            .into_response();
    }
    match st
        .store
        .upsert_room_member(&room_id, agent_id, body.kind, body.wake_mode)
    {
        Ok(member) => {
            st.publish(V2Event::from_member(&member));
            (StatusCode::OK, Json(json!({ "ok": true, "member": member }))).into_response()
        }
        Err(e) => store_error_response(e),
    }
}

async fn remove_room_member(
    State(st): State<V2AppState>,
    AxumPath((room_id, agent_id)): AxumPath<(String, String)>,
) -> Response {
    if let Err(err) = validate_id_or_lobby("room_id", &room_id, "room") {
        return api_error_response(err);
    }
    if agent_id.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "code": "OFFICE_INVALID_ID_FORMAT",
                "field": "agent_id",
                "message": "agent_id cannot be empty",
            })),
        )
            .into_response();
    }
    match st.store.remove_room_member(&room_id, agent_id.trim()) {
        Ok(removed) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "roomId": room_id, "agentId": agent_id.trim(), "removed": removed })),
        )
            .into_response(),
        Err(e) => store_error_response(e),
    }
}

#[derive(Debug, Deserialize)]
struct BindMemberBody {
    kind: MemberKind,
    #[serde(default = "default_wake_mode", alias = "wakeMode")]
    wake_mode: WakeMode,
    /// Current slot session the UI observed when it opened the picker (CAS guard).
    #[serde(default, alias = "expectedOldSession", alias = "old_session_id", alias = "oldSessionId")]
    expected_old_session: Option<String>,
    #[serde(alias = "newSessionId")]
    new_session_id: String,
}

/// Atomic "first join + CAS bind": for an absent member the join and the session
/// bind succeed or fail together (no orphan member row); for an existing member
/// its `kind` / `wake_mode` are preserved (e.g. muted stays muted) and only the
/// session endpoint changes when the CAS guard matches.
async fn bind_room_member(
    State(st): State<V2AppState>,
    AxumPath((room_id, agent_id)): AxumPath<(String, String)>,
    Json(body): Json<BindMemberBody>,
) -> Response {
    if let Err(err) = validate_id_or_lobby("room_id", &room_id, "room") {
        return api_error_response(err);
    }
    let room = match st.store.get_room(&room_id) {
        Ok(Some(room)) if room.archived => {
            return api_error_response(V2ApiError::archive_read_only("bind_room_member"));
        }
        Ok(Some(room)) => room,
        Ok(None) => return api_error_response(V2ApiError::room_not_found(&room_id)),
        Err(e) => return store_error_response(e),
    };
    let agent_id = agent_id.trim();
    if agent_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "code": "OFFICE_INVALID_ID_FORMAT",
                "field": "agent_id",
                "message": "agent_id cannot be empty",
            })),
        )
            .into_response();
    }
    let new_session = body.new_session_id.trim();
    if new_session.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "code": "OFFICE_INVALID_ID_FORMAT",
                "field": "new_session_id",
                "message": "new_session_id is required",
            })),
        )
            .into_response();
    }
    let expected_old = body.expected_old_session.as_deref().map(str::trim).unwrap_or("");
    // Same workspace/ownership validation as handover finish.
    if let Some(resolver) = st.workspace_resolver.as_ref() {
        if let Err(err) = resolver.validate_handover_target(agent_id, new_session, &room.workspace_id) {
            return api_error_response(err);
        }
    }
    match st.store.bind_local_session_atomic(
        &room_id,
        agent_id,
        body.kind,
        body.wake_mode,
        expected_old,
        new_session,
    ) {
        Ok(member) => {
            st.publish(V2Event::from_member(&member));
            spawn_dispatch(&st, room_id.clone(), "v2_member_bind");
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "roomId": room_id, "member": member })),
            )
                .into_response()
        }
        Err(e) => store_error_response(e),
    }
}

#[derive(Debug, Deserialize)]
struct HandoverBody {
    action: String,
    #[serde(alias = "agentId")]
    agent_id: String,
    #[serde(default, alias = "expectedOldSession", alias = "old_session_id", alias = "oldSessionId")]
    expected_old_session: Option<String>,
    #[serde(default, alias = "handoverToken", alias = "handover_token")]
    token: Option<String>,
    #[serde(default, alias = "newSessionId")]
    new_session_id: Option<String>,
    #[serde(default, alias = "maxAgeSecs")]
    max_age_secs: Option<i64>,
}

async fn room_handover(
    State(st): State<V2AppState>,
    AxumPath(room_id): AxumPath<String>,
    Json(body): Json<HandoverBody>,
) -> Response {
    if let Err(err) = validate_id_or_lobby("room_id", &room_id, "room") {
        return api_error_response(err);
    }
    let room = match st.store.get_room(&room_id) {
        Ok(Some(r)) => r,
        Ok(None) => return api_error_response(V2ApiError::room_not_found(&room_id)),
        Err(e) => return store_error_response(e),
    };

    let agent_id = body.agent_id.trim();
    if agent_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "code": "OFFICE_INVALID_ID_FORMAT",
                "field": "agent_id",
                "message": "agent_id cannot be empty",
            })),
        )
            .into_response();
    }

    match body.action.trim().to_ascii_lowercase().as_str() {
        "begin" => {
            let expected_old = body.expected_old_session.as_deref().unwrap_or("");
            match st.store.begin_handover_cas(&room_id, agent_id, expected_old) {
                Ok(member) => {
                    st.publish(V2Event::from_member(&member));
                    (
                        StatusCode::OK,
                        Json(json!({
                            "ok": true,
                            "action": "begin",
                            "token": member.handover_token.clone(),
                            "member": member,
                        })),
                    )
                        .into_response()
                }
                Err(e) => store_error_response(e),
            }
        }
        "finish" => {
            let token = body.token.as_deref().map(str::trim).unwrap_or("");
            if token.is_empty() {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "ok": false,
                        "code": "OFFICE_INVALID_ID_FORMAT",
                        "field": "token",
                        "message": "CAS handover token is required for action=finish",
                    })),
                )
                    .into_response();
            }
            let Some(expected_old_raw) = body.expected_old_session.as_deref() else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "ok": false,
                        "code": "OFFICE_INVALID_ID_FORMAT",
                        "field": "expected_old_session",
                        "message": "expected_old_session field is required for action=finish (pass \"\" for an empty slot)",
                    })),
                )
                    .into_response();
            };
            let expected_old = expected_old_raw.trim();
            let new_session = body.new_session_id.as_deref().map(str::trim).unwrap_or("");
            if new_session.is_empty() {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "ok": false,
                        "code": "OFFICE_INVALID_ID_FORMAT",
                        "field": "new_session_id",
                        "message": "new_session_id is required for action=finish",
                    })),
                )
                    .into_response();
            }
            if let Some(resolver) = st.workspace_resolver.as_ref() {
                if let Err(err) =
                    resolver.validate_handover_target(agent_id, new_session, &room.workspace_id)
                {
                    return api_error_response(err);
                }
            }
            match st.store.finish_handover_cas(
                &room_id,
                agent_id,
                token,
                expected_old,
                new_session,
            ) {
                Ok(member) => {
                    st.publish(V2Event::from_member(&member));
                    // Immediately resume any queued deliveries parked during handover.
                    spawn_dispatch(&st, room_id.clone(), "v2_handover_finish");
                    (
                        StatusCode::OK,
                        Json(json!({
                            "ok": true,
                            "action": "finish",
                            "member": member,
                        })),
                    )
                        .into_response()
                }
                Err(e) => store_error_response(e),
            }
        }
        "cancel" => {
            let token = body.token.as_deref().map(str::trim).unwrap_or("");
            if token.is_empty() {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "ok": false,
                        "code": "OFFICE_INVALID_ID_FORMAT",
                        "field": "token",
                        "message": "CAS handover token is required for action=cancel",
                    })),
                )
                    .into_response();
            }
            let Some(expected_old_raw) = body.expected_old_session.as_deref() else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "ok": false,
                        "code": "OFFICE_INVALID_ID_FORMAT",
                        "field": "expected_old_session",
                        "message": "expected_old_session field is required for action=cancel (pass \"\" for an empty slot)",
                    })),
                )
                    .into_response();
            };
            let expected_old = expected_old_raw.trim();
            match st
                .store
                .cancel_handover_cas(&room_id, agent_id, token, expected_old)
            {
                Ok(member) => {
                    st.publish(V2Event::from_member(&member));
                    // The store restored parked local deliveries to the still-active
                    // original session in the same transaction; resume dispatch now.
                    spawn_dispatch(&st, room_id.clone(), "v2_handover_cancel");
                    (
                        StatusCode::OK,
                        Json(json!({
                            "ok": true,
                            "action": "cancel",
                            "member": member,
                        })),
                    )
                        .into_response()
                }
                Err(e) => store_error_response(e),
            }
        }
        "recover" => {
            let max_age_secs = body.max_age_secs.unwrap_or(60).max(0);
            match st
                .store
                .recover_stale_handover(&room_id, agent_id, max_age_secs)
            {
                Ok(Some(member)) => {
                    st.publish(V2Event::from_member(&member));
                    // Stale-lock recovery restored parked deliveries to the original
                    // session in the store transaction; resume dispatch now.
                    spawn_dispatch(&st, room_id.clone(), "v2_handover_recover");
                    (
                        StatusCode::OK,
                        Json(json!({
                            "ok": true,
                            "action": "recover",
                            "recovered": true,
                            "member": member,
                        })),
                    )
                        .into_response()
                }
                Ok(None) => (
                    StatusCode::OK,
                    Json(json!({
                        "ok": true,
                        "action": "recover",
                        "recovered": false,
                    })),
                )
                    .into_response(),
                Err(e) => store_error_response(e),
            }
        }
        other => (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "code": "OFFICE_INVALID_HANDOVER_ACTION",
                "message": format!("unsupported handover action `{other}` (expected begin|finish|cancel|recover)"),
            })),
        )
            .into_response(),
    }
}

// ---------------------------------------------------------------------------
// 7. Messages, Read Cursor & Deliveries handlers
// ---------------------------------------------------------------------------

async fn list_room_messages(
    State(st): State<V2AppState>,
    AxumPath(room_id): AxumPath<String>,
    Query(raw_query): Query<BTreeMap<String, String>>,
) -> Response {
    if let Err(err) = validate_id_or_lobby("room_id", &room_id, "room") {
        return api_error_response(err);
    }

    let query_val = Value::Object(
        raw_query
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect(),
    );
    if let Err(err) = reject_legacy_params(&query_val, false) {
        return api_error_response(err);
    }

    match st.store.get_room(&room_id) {
        Ok(Some(_)) => {}
        Ok(None) => return api_error_response(V2ApiError::room_not_found(&room_id)),
        Err(e) => return store_error_response(e),
    }

    let after_cursor = match parse_opt_u64_query(&raw_query, &["after_cursor", "afterCursor"]) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let before_cursor = match parse_opt_u64_query(&raw_query, &["before_cursor", "beforeCursor"]) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let limit = match parse_opt_u64_query(&raw_query, &["limit"]) {
        Ok(Some(n)) => n as usize,
        Ok(None) => DEFAULT_PAGE_LIMIT,
        Err(resp) => return resp,
    };

    match st
        .store
        .list_messages_page(&room_id, after_cursor, before_cursor, limit)
    {
        Ok(page) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "roomId": room_id,
                "items": page.items,
                "hasMore": page.has_more,
                "nextCursor": page.next_cursor,
                "prevCursor": page.prev_cursor,
            })),
        )
            .into_response(),
        Err(e) => store_error_response(e),
    }
}

fn parse_opt_u64_query(
    raw: &BTreeMap<String, String>,
    keys: &[&str],
) -> Result<Option<u64>, Response> {
    for &key in keys {
        if let Some(s) = raw.get(key) {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                continue;
            }
            let parsed = trimmed.parse::<u64>().map_err(|_| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "ok": false,
                        "code": "OFFICE_INVALID_ID_FORMAT",
                        "field": key,
                        "message": format!("invalid integer query parameter `{key}`: {trimmed}"),
                    })),
                )
                    .into_response()
            })?;
            if (key == "after_cursor" || key == "afterCursor" || key == "before_cursor" || key == "beforeCursor")
                && parsed > i64::MAX as u64
            {
                return Err(store_error_response(StoreError::InvalidInput(format!(
                    "{key} exceeds i64::MAX: {parsed}"
                ))));
            }
            return Ok(Some(parsed));
        }
    }
    Ok(None)
}

async fn send_room_message(
    State(st): State<V2AppState>,
    headers: HeaderMap,
    AxumPath(room_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(err) = validate_id_or_lobby("room_id", &room_id, "room") {
        return api_error_response(err);
    }

    let auth = st.auth_kind(&headers);
    let body_from = str_field(
        &body,
        &[
            "from_agent",
            "fromAgent",
            "caller_agent",
            "callerAgent",
            "agentId",
            "agent_id",
        ],
    )
    .map(str::trim)
    .filter(|s| !s.is_empty());

    let (caller_agent, human_ui_caller) = match auth {
        Some(AuthKind::Ui) => {
            // UI token authenticates strictly as human `boss`; reject attempts to impersonate agents.
            if let Some(req_from) = body_from {
                if !req_from.eq_ignore_ascii_case("boss") {
                    return api_error_response(V2ApiError::identity_override_forbidden(
                        "from_agent",
                        "boss",
                        req_from,
                    ));
                }
            }
            ("boss".to_string(), true)
        }
        Some(AuthKind::Internal) | Some(AuthKind::Unconfigured) => {
            if let Some(req_from) = body_from {
                let is_boss = req_from.eq_ignore_ascii_case("boss");
                (
                    if is_boss {
                        "boss".to_string()
                    } else {
                        req_from.to_string()
                    },
                    is_boss,
                )
            } else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "ok": false,
                        "code": "OFFICE_IDENTITY_OVERRIDE_FORBIDDEN",
                        "field": "from_agent",
                        "message": "from_agent (or agentId) is required",
                    })),
                )
                    .into_response();
            }
        }
        None => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "ok": false,
                    "code": "OFFICE_UNAUTHORIZED",
                    "message": "需要有效的本机内部凭据（X-Console-Internal / X-Office-UI）",
                })),
            )
                .into_response();
        }
    };

    let member_kind = resolve_caller_kind(&st, &room_id, &caller_agent);
    let session_id = str_field(&body, &["session_id", "sessionId", "from_session", "fromSession"])
        .map(String::from);
    let requested_source = str_field(&body, &["source"]).map(String::from);
    let requested_agent_id = str_field(&body, &["agentId"]).map(String::from);
    let archive = body.get("archive").and_then(Value::as_bool).unwrap_or(false);
    let requested_ws = str_field(&body, &["workspace_id", "workspaceId", "wsId"]);
    let workspace_id = if human_ui_caller {
        requested_ws.map(str::trim).filter(|s| !s.is_empty()).map(String::from)
    } else {
        match enforce_trusted_workspace(
            &st,
            &caller_agent,
            member_kind,
            session_id.as_deref(),
            requested_ws,
        ) {
            Ok(ws) => ws,
            Err(err) => return api_error_response(err),
        }
    };
    let reply_to = str_field(&body, &["reply_to", "replyTo"]).map(String::from);
    let op = if reply_to.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        "reply"
    } else {
        "send"
    };

    let reply_policy = parse_reply_policy_field(&body);
    let mentions = parse_mentions(&body);
    let attachments = body
        .get("attachments")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if attachments.len() > 32 || attachments.iter().any(|a| !a.is_object() && !a.is_string()) || serde_json::to_string(&attachments).map(|s| s.len()).unwrap_or(usize::MAX) > 64 * 1024 {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "OFFICE_INVALID_ATTACHMENTS", "message": "attachments 最多 32 项、总大小不超过 64KB，且每项必须是对象或字符串" }))).into_response();
    }
    let msg_body = str_field(&body, &["body", "text", "content"])
        .unwrap_or("")
        .to_string();
    let request_id = str_field(&body, &["request_id", "requestId"])
        .unwrap_or("")
        .to_string();

    let caller = CallerContext {
        agent_id: caller_agent,
        member_kind,
        session_id,
        workspace_id: workspace_id.clone(),
        archive,
        requested_source,
        requested_agent_id,
        human_ui_caller,
    };
    let req = RouteSendRequest {
        op: op.to_string(),
        request_id,
        room_id: Some(room_id),
        workspace_id,
        reply_to,
        body: msg_body,
        mentions,
        reply_policy,
        attachments,
        raw_params: body,
    };

    match st.router.route_send(&caller, &req) {
        Ok(outcome) => {
            if !outcome.duplicate {
                st.publish(V2Event::MessageCreated {
                    room_id: outcome.room_id.clone(),
                    msg_id: outcome.message.id.clone(),
                    cursor: outcome.message.cursor,
                    from_agent: outcome.message.from_agent.clone(),
                    created_at: outcome.message.created_at.clone(),
                });
                if !outcome.planned_wakes.is_empty() {
                    spawn_dispatch(&st, outcome.room_id.clone(), "v2_http");
                }
            }
            (StatusCode::OK, Json(route_outcome_json(&outcome))).into_response()
        }
        Err(err) => api_error_response(err),
    }
}

fn route_outcome_json(outcome: &RouteSendOutcome) -> Value {
    json!({
        "ok": true,
        "duplicate": outcome.duplicate,
        "roomId": outcome.room_id,
        "roomName": outcome.room_name,
        "resolvedFromSession": outcome.resolved_from_session,
        "resolvedReplyTargetAgent": outcome.resolved_reply_target_agent,
        "resolvedReplyTargetSession": outcome.resolved_reply_target_session,
        "replyPolicy": outcome.message.reply_policy.as_str(),
        "message": outcome.message,
        "deliveries": outcome.deliveries,
        "plannedWakes": outcome.planned_wakes,
        "unreadIncrementedFor": outcome.unread_incremented_for,
    })
}

#[derive(Debug, Deserialize)]
struct MarkReadBody {
    #[serde(alias = "agentId")]
    agent_id: String,
    #[serde(alias = "upToCursor")]
    up_to_cursor: u64,
    #[serde(alias = "msgId")]
    msg_id: String,
}

async fn mark_room_read(
    headers: HeaderMap,
    State(st): State<V2AppState>,
    AxumPath(room_id): AxumPath<String>,
    Json(body): Json<MarkReadBody>,
) -> Response {
    if let Err(err) = validate_id_or_lobby("room_id", &room_id, "room") {
        return api_error_response(err);
    }
    if let Some(caller) = headers.get("x-office-caller").and_then(|v| v.to_str().ok()).map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if !caller.eq_ignore_ascii_case("boss") && !caller.eq_ignore_ascii_case(body.agent_id.trim()) {
            return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "code": "OFFICE_FORBIDDEN", "message": "不能替其他成员标记已读" }))).into_response();
        }
    }
    if let Err(err) = validate_id_or_lobby("msg_id", &body.msg_id, "msg") {
        return api_error_response(err);
    }
    match st
        .store
        .mark_read(&room_id, body.agent_id.trim(), body.up_to_cursor, body.msg_id.trim())
    {
        Ok(member) => {
            st.publish(V2Event::from_member(&member));
            let unread = st.store.unread_count(&room_id, &member.agent_id).unwrap_or(0);
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "member": member,
                    "unreadCount": unread,
                })),
            )
                .into_response()
        }
        Err(e) => store_error_response(e),
    }
}

async fn get_message(State(st): State<V2AppState>, AxumPath(msg_id): AxumPath<String>) -> Response {
    if let Err(err) = validate_id_or_lobby("msg_id", &msg_id, "msg") {
        return api_error_response(err);
    }
    match st.store.get_message_by_id(&msg_id) {
        Ok(Some(message)) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "message": message })),
        )
            .into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "ok": false,
                "code": "OFFICE_MESSAGE_NOT_FOUND",
                "message": format!("message not found: {msg_id}"),
            })),
        )
            .into_response(),
        Err(e) => store_error_response(e),
    }
}

async fn get_message_deliveries(
    State(st): State<V2AppState>,
    AxumPath(msg_id): AxumPath<String>,
) -> Response {
    if let Err(err) = validate_id_or_lobby("msg_id", &msg_id, "msg") {
        return api_error_response(err);
    }
    let msg_room_id = match st.store.get_message_by_id(&msg_id) {
        Ok(Some(m)) => m.room_id,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({
                    "ok": false,
                    "code": "OFFICE_MESSAGE_NOT_FOUND",
                    "message": format!("message not found: {msg_id}"),
                })),
            )
                .into_response();
        }
        Err(e) => return store_error_response(e),
    };
    let mut deliveries = match st.store.list_deliveries_for_message(&msg_id) {
        Ok(d) => d,
        Err(e) => return store_error_response(e),
    };
    // Auto-reconcile in-flight deliveries (strictly read-only, never re-POSTs /wake):
    // - remote-wake: fast local queue/bridge receipt check right inline
    // - plugin-http: throttled non-blocking background read-only receipt check + SSE update
    let mut remote_changed = false;
    for dlv in &deliveries {
        if !matches!(dlv.status, DeliveryStatus::Accepted | DeliveryStatus::Queued) {
            continue;
        }
        if dlv.driver == "remote-wake" {
            if let Ok(Some((updated, true))) = st.dispatcher.recheck_delivery(&dlv.delivery_id).await {
                remote_changed = true;
                st.publish(V2Event::DeliveryUpdated {
                    room_id: msg_room_id.clone(),
                    msg_id: updated.msg_id,
                    agent_id: updated.agent_id,
                    delivery_id: updated.delivery_id,
                    status: updated.status,
                    detail: updated.detail,
                    updated_at: updated.updated_at,
                });
            }
        } else if dlv.driver == "plugin-http" {
            if let Some(permit) = st.try_acquire_recheck_slot(&dlv.delivery_id) {
                let st_bg = st.clone();
                let dlv_id = dlv.delivery_id.clone();
                let room_bg = msg_room_id.clone();
                tokio::spawn(async move {
                    let _guard = permit;
                    if let Ok(Some((updated, true))) = st_bg.dispatcher.recheck_delivery(&dlv_id).await {
                        st_bg.publish(V2Event::DeliveryUpdated {
                            room_id: room_bg,
                            msg_id: updated.msg_id,
                            agent_id: updated.agent_id,
                            delivery_id: updated.delivery_id,
                            status: updated.status,
                            detail: updated.detail,
                            updated_at: updated.updated_at,
                        });
                    }
                });
            }
        }
    }
    if remote_changed {
        if let Ok(refreshed) = st.store.list_deliveries_for_message(&msg_id) {
            deliveries = refreshed;
        }
    }
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "msgId": msg_id,
            "deliveries": deliveries,
        })),
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// 8. Legacy Archive (strictly read-only) & SSE Events handlers
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct ArchiveMessagesQuery {
    #[serde(default, alias = "legacy_seq")]
    seq: Option<u64>,
    #[serde(default, alias = "legacy_msg_id", alias = "msgId")]
    msg_id: Option<String>,
    #[serde(default, alias = "afterSeq")]
    after_seq: Option<u64>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn get_archive_messages(
    State(st): State<V2AppState>,
    Query(q): Query<ArchiveMessagesQuery>,
) -> Response {
    let Some(archive_dir) = &st.archive_dir else {
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "readOnly": true,
                "archiveConfigured": false,
                "items": [],
            })),
        )
            .into_response();
    };
    let limit = q.limit.unwrap_or(DEFAULT_PAGE_LIMIT).min(200);
    match OfficeV2Store::read_legacy_archive(
        archive_dir,
        q.seq,
        q.msg_id.as_deref(),
        q.after_seq,
        limit,
    ) {
        Ok(items) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "readOnly": true,
                "archiveConfigured": true,
                "items": items,
            })),
        )
            .into_response(),
        Err(e) => store_error_response(e),
    }
}

async fn recheck_delivery_handler(
    State(st): State<V2AppState>,
    AxumPath(delivery_id): AxumPath<String>,
) -> Response {
    if delivery_id.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "code": "OFFICE_INVALID_ID_FORMAT",
                "field": "delivery_id",
                "message": "delivery_id cannot be empty",
            })),
        )
            .into_response();
    }
    match st.dispatcher.recheck_delivery(delivery_id.trim()).await {
        Ok(Some((delivery, changed))) => {
            if changed {
                if let Ok(Some(msg)) = st.store.get_message_by_id(&delivery.msg_id) {
                    st.publish(V2Event::DeliveryUpdated {
                        room_id: msg.room_id,
                        msg_id: delivery.msg_id.clone(),
                        agent_id: delivery.agent_id.clone(),
                        delivery_id: delivery.delivery_id.clone(),
                        status: delivery.status,
                        detail: delivery.detail.clone(),
                        updated_at: delivery.updated_at.clone(),
                    });
                }
            }
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "changed": changed,
                    "delivery": delivery,
                })),
            )
                .into_response()
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "ok": false,
                "code": "OFFICE_DELIVERY_NOT_FOUND",
                "message": format!("delivery not found: {delivery_id}"),
            })),
        )
            .into_response(),
        Err(e) => store_error_response(e),
    }
}

async fn issue_sse_ticket_handler(State(st): State<V2AppState>) -> Response {
    let ticket = st.issue_sse_ticket();
    (
        StatusCode::OK,
        [("cache-control", "no-store")],
        Json(json!({
            "ok": true,
            "ticket": ticket,
            "expiresInSecs": SSE_TICKET_TTL_SECS,
        })),
    )
        .into_response()
}

async fn mcp_office_call(
    State(st): State<V2AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if st.has_configured_tokens() && st.auth_kind(&headers) != Some(AuthKind::Internal) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "code": "OFFICE_INTERNAL_ONLY",
                "message": "/api/v2/mcp/call requires X-Console-Internal authentication",
            })),
        )
            .into_response();
    }
    let caller_agent = str_field(&body, &["callerAgent", "caller_agent", "memberId"])
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(caller_agent) = caller_agent else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "code": "OFFICE_IDENTITY_OVERRIDE_FORBIDDEN",
                "field": "callerAgent",
                "message": "callerAgent is required",
            })),
        )
            .into_response();
    };
    let Some(tool) = str_field(&body, &["tool"]).map(str::trim).filter(|s| !s.is_empty()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "code": "OFFICE_SUBTOOL_NOT_ALLOWED",
                "field": "tool",
                "message": "tool is required",
            })),
        )
            .into_response();
    };
    let args = body.get("args").cloned().unwrap_or_else(|| json!({}));
    let out = dispatch_v2_office_call(&st, caller_agent, tool, args).await;
    let status = if out.get("ok").and_then(Value::as_bool) == Some(true) {
        StatusCode::OK
    } else {
        let code_u16 = out
            .get("httpStatus")
            .and_then(Value::as_u64)
            .and_then(|n| u16::try_from(n).ok())
            .unwrap_or(400);
        StatusCode::from_u16(code_u16).unwrap_or(StatusCode::BAD_REQUEST)
    };
    (status, Json(out)).into_response()
}

async fn sse_events(State(st): State<V2AppState>, Query(raw_query): Query<BTreeMap<String, String>>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let room_filter = raw_query.get("roomId").or_else(|| raw_query.get("room_id")).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let rx = st.events.subscribe();
    let stream = futures::stream::unfold((rx, room_filter), |(mut rx, room_filter)| async move {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    let event_name = ev.event_name();
                    let payload = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_string());
                    if let Some(ref want_room) = room_filter {
                        if let Some(ev_room) = serde_json::to_value(&ev).ok().and_then(|v| v.get("roomId").or_else(|| v.get("room_id")).and_then(|r| r.as_str()).map(String::from)) {
                            if &ev_room != want_room { continue; }
                        }
                    }
                    return Some((Ok(Event::default().event(event_name).data(payload)), (rx, room_filter)));
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    let payload = json!({
                        "type": "lagged",
                        "skipped": skipped,
                        "timestamp": Utc::now().to_rfc3339(),
                    })
                    .to_string();
                    return Some((Ok(Event::default().event("lagged").data(payload)), (rx, room_filter)));
                }
                Err(broadcast::error::RecvError::Closed) => {
                    return None;
                }
            }
        }
    });

    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("ping"))
}

// ---------------------------------------------------------------------------
// 9. MCP `dispatch_v2_office_call` (all 12 v2 sub-actions from #2296)
// ---------------------------------------------------------------------------

/// Advances a caller's own in-flight delivery (`accepted` / `queued`, and
/// optionally `ledgered` on explicit read/reply) to `delivered` when the
/// caller actually reads or replies to the message. Never overwrites terminal
/// states (`unknown`, `failed`, `skipped`, `delivered`).
fn ack_caller_in_flight_delivery(
    state: &V2AppState,
    msg_id: &str,
    room_id: &str,
    caller: &str,
    include_ledgered: bool,
    detail: &str,
) {
    if msg_id.trim().is_empty() || caller.trim().is_empty() {
        return;
    }
    let Ok(deliveries) = state.store.list_deliveries_for_message(msg_id) else {
        return;
    };
    for dlv in deliveries {
        if !dlv.agent_id.eq_ignore_ascii_case(caller) {
            continue;
        }
        let eligible = match dlv.status {
            DeliveryStatus::Accepted | DeliveryStatus::Queued => true,
            DeliveryStatus::Ledgered => include_ledgered,
            _ => false,
        };
        if !eligible {
            continue;
        }
        if state
            .store
            .update_delivery_status_by_id(&dlv.delivery_id, DeliveryStatus::Delivered, detail)
            .unwrap_or(false)
        {
            if let Ok(Some(updated)) = state.store.get_delivery_by_id(&dlv.delivery_id) {
                state.publish(V2Event::DeliveryUpdated {
                    room_id: room_id.to_string(),
                    msg_id: updated.msg_id,
                    agent_id: updated.agent_id,
                    delivery_id: updated.delivery_id,
                    status: updated.status,
                    detail: updated.detail,
                    updated_at: updated.updated_at,
                });
            }
        }
    }
}

pub async fn dispatch_v2_office_call(
    state: &V2AppState,
    caller_agent: &str,
    tool: &str,
    args: Value,
) -> Value {
    let op = tool.trim().to_ascii_lowercase();
    let caller = caller_agent.trim();

    if let Err(err) = reject_deprecated_op(&op) {
        return err.to_json();
    }

    let is_archive = op == "archive_read"
        || args.get("archive").and_then(Value::as_bool).unwrap_or(false);

    if let Err(err) = reject_identity_override(
        caller,
        str_field(&args, &["source"]),
        str_field(&args, &["agentId"]),
    ) {
        return err.to_json();
    }

    if let Err(err) = reject_legacy_params(&args, is_archive) {
        return err.to_json();
    }

    let is_write_op = matches!(op.as_str(), "send" | "reply" | "mark_read" | "heartbeat")
        || (op == "resolve_workspace" && args.get("create").and_then(Value::as_bool).unwrap_or(false));
    if is_write_op {
        if let Err(err) = reject_archive_write(is_archive, &op) {
            return err.to_json();
        }
    }

    match op.as_str() {
        "schema" => json!({
            "ok": true,
            "version": "v2",
            "subtools": [
                "schema",
                "resolve_workspace",
                "list_rooms",
                "get_room",
                "list_members",
                "get_members",
                "send",
                "reply",
                "read",
                "read_message",
                "read_wake",
                "read_messages",
                "list_messages",
                "mark_read",
                "bind_session",
                "heartbeat",
                "archive_read"
            ],
            "replyPolicies": ["silent", "none", "needed"],
            "errorCodes": [
                "OFFICE_SESSION_ID_REQUIRED",
                "OFFICE_WORKSPACE_REQUIRED",
                "OFFICE_ROOM_NOT_FOUND",
                "OFFICE_WORKSPACE_NOT_FOUND",
                "OFFICE_REPLY_TARGET_NOT_FOUND",
                "OFFICE_REPLY_ROOM_MISMATCH",
                "OFFICE_REPLY_POLICY_REQUIRED",
                "OFFICE_MENTIONS_REQUIRED",
                "OFFICE_LEGACY_PARAM_REJECTED",
                "OFFICE_ARCHIVE_READ_ONLY",
                "OFFICE_OP_DEPRECATED",
                "OFFICE_INVALID_ID_FORMAT",
                "OFFICE_IDENTITY_OVERRIDE_FORBIDDEN",
                "OFFICE_SUBTOOL_NOT_ALLOWED"
            ]
        }),

        "resolve_workspace" => {
            let ws_path = str_field(&args, &["path", "workspacePath", "workspace_path"]);
            let ws_name = str_field(&args, &["name", "workspaceName", "workspace_name"])
                .unwrap_or("");
            let create = args.get("create").and_then(Value::as_bool).unwrap_or(false);
            let Some(raw_path) = ws_path.map(str::trim).filter(|s| !s.is_empty()) else {
                return V2ApiError::workspace_required("workspace path is required").to_json();
            };

            let res = if create {
                state.store.ensure_workspace_and_room(ws_name, raw_path)
            } else {
                match state.store.get_workspace_by_path(raw_path) {
                    Ok(Some(ws)) => match state.store.get_room(&ws.room_id) {
                        Ok(Some(room)) => Ok((ws, room)),
                        Ok(None) => return V2ApiError::room_not_found(&ws.room_id).to_json(),
                        Err(e) => Err(e),
                    },
                    Ok(None) => return V2ApiError::workspace_not_found(raw_path).to_json(),
                    Err(e) => Err(e),
                }
            };
            match res {
                Ok((workspace, room)) => {
                    if create {
                        state.publish(V2Event::from_room(&room));
                    }
                    json!({
                        "ok": true,
                        "workspace": workspace,
                        "room": room,
                    })
                }
                Err(e) => V2ApiError::from(e).to_json(),
            }
        }

        "list_rooms" => {
            let include_archived = args
                .get("includeArchived")
                .or_else(|| args.get("include_archived"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            match state.store.list_rooms(include_archived) {
                Ok(rooms) => json!({ "ok": true, "rooms": rooms }),
                Err(e) => V2ApiError::from(e).to_json(),
            }
        }

        "get_room" => {
            let Some(room_id) = str_field(&args, &["roomId", "room_id"])
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return V2ApiError::invalid_id_format("room_id", "").to_json();
            };
            if let Err(err) = validate_id_or_lobby("room_id", room_id, "room") {
                return err.to_json();
            }
            match state.store.get_room(room_id) {
                Ok(Some(room)) => json!({ "ok": true, "room": room }),
                Ok(None) => V2ApiError::room_not_found(room_id).to_json(),
                Err(e) => V2ApiError::from(e).to_json(),
            }
        }

        "list_members" | "get_members" => {
            let room_id = str_field(&args, &["roomId", "room_id"])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(LOBBY_ROOM_ID);
            if let Err(err) = validate_id_or_lobby("room_id", room_id, "room") {
                return err.to_json();
            }
            match state.store.get_room(room_id) {
                Ok(Some(_)) => {}
                Ok(None) => return V2ApiError::room_not_found(room_id).to_json(),
                Err(e) => return V2ApiError::from(e).to_json(),
            }
            // Membership gate: only room members (or privileged human/system callers)
            // may enumerate a room's slots. Remote agents must never harvest other
            // rooms' session ids / handover tokens / read cursors.
            let caller_member = state.store.get_room_member(room_id, caller).ok().flatten();
            let privileged = is_privileged_reader(caller);
            if !privileged && caller_member.is_none() {
                return V2ApiError::new(
                    "OFFICE_ROOM_FORBIDDEN",
                    403,
                    Some("room_id"),
                    format!("caller `{caller}` is not a member of room `{room_id}`"),
                    false,
                    None,
                )
                .to_json();
            }
            match state.store.list_room_members(room_id) {
                Ok(members) => {
                    // The MCP/agent path never needs handover secrets. The desktop UI
                    // reads the full shape via `GET /api/v2/rooms/:id/members`.
                    //
                    // Redaction rules for this dispatcher path:
                    // - `handover_token` is NEVER returned to any caller.
                    // - Remote callers additionally lose every other member's
                    //   `active_session_id` and read cursors.
                    // - Local/internal callers keep the rest (they may legitimately
                    //   inspect slots while coordinating).
                    let caller_is_remote = caller_member
                        .as_ref()
                        .is_some_and(|m| m.kind == MemberKind::Remote);
                    let redact_others = caller_is_remote && !privileged;
                    let members = members
                        .into_iter()
                        .map(|m| {
                            let own = m.agent_id.eq_ignore_ascii_case(caller);
                            let mut v = json!({
                                "room_id": m.room_id,
                                "agent_id": m.agent_id,
                                "kind": m.kind,
                                "handover_in_progress": m.handover_in_progress,
                                "wake_mode": m.wake_mode,
                                "joined_at": m.joined_at,
                            });
                            if own || !redact_others {
                                v["active_session_id"] = json!(m.active_session_id);
                                v["last_read_cursor"] = json!(m.last_read_cursor);
                                v["last_read_msg_id"] = json!(m.last_read_msg_id);
                            }
                            v
                        })
                        .collect::<Vec<Value>>();
                    json!({ "ok": true, "roomId": room_id, "members": members })
                }
                Err(e) => V2ApiError::from(e).to_json(),
            }
        }

        "send" | "reply" => {
            let room_id = str_field(&args, &["roomId", "room_id"]).map(String::from);
            let requested_ws = str_field(&args, &["workspaceId", "workspace_id", "wsId"]);
            let reply_to = str_field(&args, &["replyTo", "reply_to"]).map(String::from);
            let lookup_room = room_id.as_deref().unwrap_or("");
            let member_kind = resolve_caller_kind(state, lookup_room, caller);
            let session_id = match member_kind {
                MemberKind::Local => str_field(&args, &["sessionId", "session_id", "from_session"])
                    .map(String::from),
                // Remote callers NEVER supply or bind a sessionId.
                MemberKind::Remote => None,
            };
            let workspace_id = match enforce_trusted_workspace(
                state,
                caller,
                member_kind,
                session_id.as_deref(),
                requested_ws,
            ) {
                Ok(ws) => ws,
                Err(err) => return err.to_json(),
            };

            let caller_ctx = CallerContext {
                agent_id: caller.to_string(),
                member_kind,
                session_id,
                workspace_id: workspace_id.clone(),
                archive: false,
                requested_source: str_field(&args, &["source"]).map(String::from),
                requested_agent_id: str_field(&args, &["agentId"]).map(String::from),
                human_ui_caller: false,
            };
            let req = RouteSendRequest {
                op: op.clone(),
                request_id: str_field(&args, &["requestId", "request_id"])
                    .unwrap_or("")
                    .to_string(),
                room_id,
                workspace_id,
                reply_to,
                body: str_field(&args, &["body", "text", "content"])
                    .unwrap_or("")
                    .to_string(),
                mentions: parse_mentions(&args),
                reply_policy: parse_reply_policy_field(&args),
                attachments: args
                    .get("attachments")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
                raw_params: args,
            };
            match state.router.route_send(&caller_ctx, &req) {
                Ok(outcome) => {
                    if !outcome.duplicate {
                        if !outcome.message.reply_to.is_empty() {
                            ack_caller_in_flight_delivery(
                                state,
                                &outcome.message.reply_to,
                                &outcome.room_id,
                                caller,
                                true,
                                "acked:reply",
                            );
                        }
                        // Only the exact message referenced by `replyTo` is acknowledged.
                        // Never batch-ack other in-flight deliveries from ordinary room sends:
                        // during a handover an in-flight message (queued for the new session)
                        // must stay unconfirmed until that session actually reads/replies to it.
                        state.publish(V2Event::MessageCreated {
                            room_id: outcome.room_id.clone(),
                            msg_id: outcome.message.id.clone(),
                            cursor: outcome.message.cursor,
                            from_agent: outcome.message.from_agent.clone(),
                            created_at: outcome.message.created_at.clone(),
                        });
                        if !outcome.planned_wakes.is_empty() {
                            spawn_dispatch(state, outcome.room_id.clone(), "v2_office_call");
                        }
                    }
                    route_outcome_json(&outcome)
                }
                Err(err) => err.to_json(),
            }
        }

        // Numeric wakeId is an internal mail reference, not a legacy seq or room cursor.
        // Verify exact target and remote delivery before exposing the body.
        "read_wake" => {
            let Some(cursor)=u64_field(&args,&["wakeId","wake_id"]).and_then(crate::dot_wake::v2_wake_cursor) else {
                return V2ApiError::new("OFFICE_INVALID_WAKE_ID",400,Some("wakeId"),"invalid v2 wake reference".to_string(),false,None).to_json();
            };
            match state.store.get_message_by_cursor(cursor) {
                Ok(Some(msg))=>{
                    let active_member=state.store.get_room_member(&msg.room_id,caller).ok().flatten();
                    let deliveries=state.store.list_deliveries_for_message(&msg.id).unwrap_or_default();
                    if msg.from_agent==caller || !msg.mentions.iter().any(|m|m==caller)
                        || !active_member.is_some_and(|m|m.kind==MemberKind::Remote)
                        || !deliveries.iter().any(|d|d.agent_id==caller && d.driver=="remote-wake") {
                        return V2ApiError::new("OFFICE_WAKE_FORBIDDEN",403,Some("wakeId"),"wake not directed to caller".to_string(),false,None).to_json();
                    }
                    let silent = match state.store.silent_for_wake(&msg, caller) {
                        Ok(items) => items,
                        Err(e) => return V2ApiError::from(e).to_json(),
                    };
                    ack_caller_in_flight_delivery(state, &msg.id, &msg.room_id, caller, true, "acked:read_wake");
                    let latest_deliveries = state
                        .store
                        .list_deliveries_for_message(&msg.id)
                        .unwrap_or(deliveries);
                    json!({"ok":true,"message":msg,"silentMessages":silent,"deliveries":latest_deliveries.into_iter().filter(|d|d.agent_id==caller).collect::<Vec<_>>()})
                },
                Ok(None)=>V2ApiError::new("OFFICE_WAKE_NOT_FOUND",404,Some("wakeId"),"no matching v2 wake".to_string(),false,None).to_json(),
                Err(e)=>V2ApiError::from(e).to_json(),
            }
        }
        "read_message" => {
            let Some(msg_id) = str_field(&args, &["msgId", "msg_id"])
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return V2ApiError::invalid_id_format("msg_id", "").to_json();
            };
            if let Err(err) = validate_id_or_lobby("msg_id", msg_id, "msg") {
                return err.to_json();
            }
            match state.store.get_message_by_id(msg_id) {
                Ok(Some(msg)) => {
                    if !is_privileged_reader(caller)
                        && state
                            .store
                            .get_room_member(&msg.room_id, caller)
                            .ok()
                            .flatten()
                            .is_none()
                    {
                        return V2ApiError::new(
                            "OFFICE_ROOM_FORBIDDEN",
                            403,
                            Some("room_id"),
                            format!("caller `{caller}` is not a member of room `{}`", msg.room_id),
                            false,
                            None,
                        )
                        .to_json();
                    }
                    let silent = match state.store.silent_for_wake(&msg, caller) {
                        Ok(items) => items,
                        Err(e) => return V2ApiError::from(e).to_json(),
                    };
                    ack_caller_in_flight_delivery(
                        state,
                        &msg.id,
                        &msg.room_id,
                        caller,
                        true,
                        "acked:read_message",
                    );
                    let deliveries = state
                        .store
                        .list_deliveries_for_message(&msg.id)
                        .unwrap_or_default();
                    json!({ "ok": true, "message": msg, "silentMessages": silent, "deliveries": deliveries })
                }
                Ok(None) => V2ApiError::reply_target_not_found(msg_id).to_json(),
                Err(e) => V2ApiError::from(e).to_json(),
            }
        }

        "read" | "list_messages" | "read_messages" => {
            if op == "read" {
                if let Some(exact_id) = str_field(&args, &["msgId", "msg_id"])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if let Err(err) = validate_id_or_lobby("msg_id", exact_id, "msg") {
                        return err.to_json();
                    }
                    return match state.store.get_message_by_id(exact_id) {
                        Ok(Some(msg)) => {
                            if !is_privileged_reader(caller)
                                && state
                                    .store
                                    .get_room_member(&msg.room_id, caller)
                                    .ok()
                                    .flatten()
                                    .is_none()
                            {
                                return V2ApiError::new(
                                    "OFFICE_ROOM_FORBIDDEN",
                                    403,
                                    Some("room_id"),
                                    format!("caller `{caller}` is not a member of room `{}`", msg.room_id),
                                    false,
                                    None,
                                )
                                .to_json();
                            }
                            let silent = match state.store.silent_for_wake(&msg, caller) {
                                Ok(items) => items,
                                Err(e) => return V2ApiError::from(e).to_json(),
                            };
                            ack_caller_in_flight_delivery(
                                state,
                                &msg.id,
                                &msg.room_id,
                                caller,
                                true,
                                "acked:read_message",
                            );
                            let deliveries = state
                                .store
                                .list_deliveries_for_message(&msg.id)
                                .unwrap_or_default();
                            json!({ "ok": true, "message": msg, "silentMessages": silent, "deliveries": deliveries })
                        }
                        Ok(None) => V2ApiError::reply_target_not_found(exact_id).to_json(),
                        Err(e) => V2ApiError::from(e).to_json(),
                    };
                }
            }
            let Some(room_id) = str_field(&args, &["roomId", "room_id"])
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return V2ApiError::invalid_id_format("room_id", "").to_json();
            };
            if let Err(err) = validate_id_or_lobby("room_id", room_id, "room") {
                return err.to_json();
            }
            match state.store.get_room(room_id) {
                Ok(Some(_)) => {}
                Ok(None) => return V2ApiError::room_not_found(room_id).to_json(),
                Err(e) => return V2ApiError::from(e).to_json(),
            }
            if !is_privileged_reader(caller)
                && state
                    .store
                    .get_room_member(room_id, caller)
                    .ok()
                    .flatten()
                    .is_none()
            {
                return V2ApiError::new(
                    "OFFICE_ROOM_FORBIDDEN",
                    403,
                    Some("room_id"),
                    format!("caller `{caller}` is not a member of room `{room_id}`"),
                    false,
                    None,
                )
                .to_json();
            }
            let after_cursor = u64_field(&args, &["afterCursor", "after_cursor"]);
            let before_cursor = u64_field(&args, &["beforeCursor", "before_cursor"]);
            let limit = u64_field(&args, &["limit"])
                .map(|n| n as usize)
                .unwrap_or(DEFAULT_PAGE_LIMIT);
            match state
                .store
                .list_messages_page(room_id, after_cursor, before_cursor, limit)
            {
                Ok(page) => {
                    for item in &page.items {
                        ack_caller_in_flight_delivery(
                            state,
                            &item.id,
                            room_id,
                            caller,
                            false,
                            "acked:list_messages",
                        );
                    }
                    json!({
                        "ok": true,
                        "roomId": room_id,
                        "items": page.items,
                        "hasMore": page.has_more,
                        "nextCursor": page.next_cursor,
                        "prevCursor": page.prev_cursor,
                    })
                }
                Err(e) => V2ApiError::from(e).to_json(),
            }
        }

        "mark_read" => {
            let Some(room_id) = str_field(&args, &["roomId", "room_id"])
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return V2ApiError::invalid_id_format("room_id", "").to_json();
            };
            if let Err(err) = validate_id_or_lobby("room_id", room_id, "room") {
                return err.to_json();
            }
            let Some(msg_id) = str_field(&args, &["msgId", "msg_id"])
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return V2ApiError::invalid_id_format("msg_id", "").to_json();
            };
            if let Err(err) = validate_id_or_lobby("msg_id", msg_id, "msg") {
                return err.to_json();
            }
            let Some(up_to_cursor) = u64_field(&args, &["upToCursor", "up_to_cursor", "cursor"])
            else {
                return V2ApiError::invalid_id_format("up_to_cursor", "").to_json();
            };
            match state.store.mark_read(room_id, caller, up_to_cursor, msg_id) {
                Ok(member) => {
                    state.publish(V2Event::from_member(&member));
                    let unread = state.store.unread_count(room_id, caller).unwrap_or(0);
                    json!({
                        "ok": true,
                        "roomId": room_id,
                        "member": member,
                        "unreadCount": unread,
                    })
                }
                Err(e) => V2ApiError::from(e).to_json(),
            }
        }

        "heartbeat" => {
            let room_id = str_field(&args, &["roomId", "room_id"])
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let mut updated_member = None;
            if let Some(rid) = room_id {
                if let Err(err) = validate_id_or_lobby("room_id", rid, "room") {
                    return err.to_json();
                }
                match state.store.get_room(rid) {
                    Ok(Some(_)) => {}
                    Ok(None) => return V2ApiError::room_not_found(rid).to_json(),
                    Err(e) => return V2ApiError::from(e).to_json(),
                }
                let kind = resolve_caller_kind(state, rid, caller);
                if kind == MemberKind::Local {
                    if let Some(sid) = str_field(&args, &["sessionId", "session_id"])
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        match state
                            .store
                            .claim_or_handover_session(rid, caller, kind, sid, true, false)
                        {
                            Ok(member) => {
                                state.publish(V2Event::from_member(&member));
                                updated_member = Some(member);
                            }
                            Err(e) => return V2ApiError::from(e).to_json(),
                        }
                    }
                }
            }
            json!({
                "ok": true,
                "agentId": caller,
                "timestamp": Utc::now().to_rfc3339(),
                "member": updated_member,
            })
        }

        "bind_session" => {
            if caller.is_empty() {
                return V2ApiError::invalid_id_format("caller_agent", "").to_json();
            }
            let room = if let Some(rid) = str_field(&args, &["roomId", "room_id"])
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Err(err) = validate_id_or_lobby("room_id", rid, "room") {
                    return err.to_json();
                }
                match state.store.get_room(rid) {
                    Ok(Some(r)) => r,
                    Ok(None) => return V2ApiError::room_not_found(rid).to_json(),
                    Err(e) => return V2ApiError::from(e).to_json(),
                }
            } else if let Some(raw_ws) =
                str_field(&args, &["workspace", "workspacePath", "workspace_path", "path"])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                if raw_ws.eq_ignore_ascii_case("lobby://")
                    || raw_ws.eq_ignore_ascii_case(LOBBY_ROOM_ID)
                {
                    match state.store.get_room(LOBBY_ROOM_ID) {
                        Ok(Some(r)) => r,
                        Ok(None) => return V2ApiError::room_not_found(LOBBY_ROOM_ID).to_json(),
                        Err(e) => return V2ApiError::from(e).to_json(),
                    }
                } else {
                    match state.store.get_workspace_by_path(raw_ws) {
                        Ok(Some(ws)) => match state.store.get_room(&ws.room_id) {
                            Ok(Some(r)) => r,
                            Ok(None) => return V2ApiError::room_not_found(&ws.room_id).to_json(),
                            Err(e) => return V2ApiError::from(e).to_json(),
                        },
                        Ok(None) => return V2ApiError::workspace_not_found(raw_ws).to_json(),
                        Err(e) => return V2ApiError::from(e).to_json(),
                    }
                }
            } else if let Some(ws_id) = str_field(&args, &["workspaceId", "workspace_id", "wsId"])
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let found = if ws_id.eq_ignore_ascii_case("ws_lobby") {
                    state.store.get_room(LOBBY_ROOM_ID)
                } else {
                    state.store.list_rooms(true).map(|rooms| {
                        rooms.into_iter().find(|r| r.workspace_id == ws_id)
                    })
                };
                match found {
                    Ok(Some(r)) => r,
                    Ok(None) => return V2ApiError::workspace_not_found(ws_id).to_json(),
                    Err(e) => return V2ApiError::from(e).to_json(),
                }
            } else {
                return V2ApiError::new(
                    "OFFICE_INVALID_ID_FORMAT",
                    400,
                    Some("room_id"),
                    "bind_session requires `roomId` or `workspace`",
                    false,
                    None,
                )
                .to_json();
            };

            if room.archived {
                return V2ApiError::archive_read_only("bind_session").to_json();
            }

            let kind = resolve_caller_kind(state, &room.id, caller);
            if kind != MemberKind::Local {
                return V2ApiError::new(
                    "OFFICE_REMOTE_BIND_FORBIDDEN",
                    403,
                    Some("agent_id"),
                    format!("remote member `{caller}` cannot bind a local session slot"),
                    false,
                    None,
                )
                .to_json();
            }

            let Some(new_session) = str_field(
                &args,
                &["sessionId", "session_id", "newSessionId", "new_session_id"],
            )
            .map(str::trim)
            .filter(|s| !s.is_empty()) else {
                return V2ApiError::invalid_id_format("session_id", "").to_json();
            };

            if let Some(resolver) = state.workspace_resolver.as_ref() {
                if let Err(err) =
                    resolver.validate_handover_target(caller, new_session, &room.workspace_id)
                {
                    return err.to_json();
                }
            }

            let raw_expected_old = str_field(
                &args,
                &[
                    "expectedOldSession",
                    "expected_old_session",
                    "oldSessionId",
                    "old_session_id",
                ],
            )
            .map(str::trim);

            // Idempotent re-bind of the exact same session when expectedOldSession is omitted;
            // replacing a *different* active session always requires explicit expectedOldSession.
            let effective_expected_old = match raw_expected_old {
                Some(v) => v.to_string(),
                None => match state.store.get_room_member(&room.id, caller) {
                    Ok(Some(m))
                        if !m.handover_in_progress && m.active_session_id == new_session =>
                    {
                        new_session.to_string()
                    }
                    _ => String::new(),
                },
            };

            match state.store.bind_local_session_atomic(
                &room.id,
                caller,
                MemberKind::Local,
                WakeMode::Auto,
                &effective_expected_old,
                new_session,
            ) {
                Ok(member) => {
                    state.publish(V2Event::from_member(&member));
                    spawn_dispatch(state, room.id.clone(), "v2_mcp_bind_session");
                    json!({
                        "ok": true,
                        "roomId": room.id,
                        "workspaceId": room.workspace_id,
                        "member": {
                            "room_id": member.room_id,
                            "agent_id": member.agent_id,
                            "kind": member.kind,
                            "active_session_id": member.active_session_id,
                            "handover_in_progress": member.handover_in_progress,
                            "wake_mode": member.wake_mode,
                            "last_read_cursor": member.last_read_cursor,
                            "last_read_msg_id": member.last_read_msg_id,
                            "joined_at": member.joined_at,
                        }
                    })
                }
                Err(e) => V2ApiError::from(e).to_json(),
            }
        }

        "archive_read" => {
            let Some(archive_dir) = &state.archive_dir else {
                return json!({
                    "ok": true,
                    "readOnly": true,
                    "archiveConfigured": false,
                    "items": [],
                });
            };
            let seq = u64_field(&args, &["seq", "legacy_seq"]);
            let msg_id = str_field(&args, &["msgId", "msg_id", "legacy_msg_id"]);
            let after_seq = u64_field(&args, &["afterSeq", "after_seq"]);
            let limit = u64_field(&args, &["limit"])
                .map(|n| (n as usize).min(200))
                .unwrap_or(DEFAULT_PAGE_LIMIT);
            match OfficeV2Store::read_legacy_archive(archive_dir, seq, msg_id, after_seq, limit) {
                Ok(items) => json!({
                    "ok": true,
                    "readOnly": true,
                    "archiveConfigured": true,
                    "items": items,
                }),
                Err(e) => V2ApiError::from(e).to_json(),
            }
        }

        _ => V2ApiError::subtool_not_allowed(tool).to_json(),
    }
}

// ---------------------------------------------------------------------------
// 10. Small JSON parsing helpers
// ---------------------------------------------------------------------------

fn str_field<'a>(val: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| val.get(*k).and_then(Value::as_str))
}

fn u64_field(val: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|k| val.get(*k).and_then(Value::as_u64))
}

fn parse_reply_policy_field(val: &Value) -> Option<ReplyPolicy> {
    str_field(val, &["replyPolicy", "reply_policy"]).and_then(ReplyPolicy::parse)
}

fn parse_mentions(val: &Value) -> Option<Vec<String>> {
    serde_json::from_value(val.get("mentions")?.clone()).ok()
}

fn enforce_trusted_workspace(
    state: &V2AppState,
    caller_agent: &str,
    member_kind: MemberKind,
    session_id: Option<&str>,
    requested_ws: Option<&str>,
) -> Result<Option<String>, V2ApiError> {
    let req_clean = requested_ws.map(str::trim).filter(|s| !s.is_empty());
    if member_kind == MemberKind::Remote {
        return Ok(req_clean.map(String::from));
    }
    let Some(resolver) = state.workspace_resolver.as_ref() else {
        return Ok(req_clean.map(String::from));
    };
    match resolver.resolve_trusted_session(caller_agent, session_id) {
        TrustedSessionResolution::Unregistered => Err(V2ApiError::new(
            ERR_SESSION_UNREGISTERED,
            403,
            Some("session_id"),
            format!(
                "local caller `{caller_agent}` session `{}` is not registered in control store",
                session_id.unwrap_or("")
            ),
            false,
            Some(json!({
                "agentId": caller_agent,
                "sessionId": session_id,
            })),
        )),
        TrustedSessionResolution::Registered {
            workspace_id: Some(trusted),
        } => {
            let trusted = trusted.trim().to_string();
            if let Some(req) = req_clean {
                if req != trusted {
                    return Err(V2ApiError::new(
                        ERR_REPLY_ROOM_MISMATCH,
                        409,
                        Some("workspace_id"),
                        format!(
                            "caller `{caller_agent}` is bound to trusted workspace `{trusted}` and cannot override with `{req}`"
                        ),
                        false,
                        Some(json!({
                            "trustedWorkspaceId": trusted,
                            "requestedWorkspaceId": req,
                        })),
                    ));
                }
            }
            Ok(Some(trusted))
        }
        TrustedSessionResolution::Registered { workspace_id: None } => {
            if let Some(req) = req_clean {
                if req != LOBBY_WORKSPACE_ID {
                    return Err(V2ApiError::new(
                        ERR_REPLY_ROOM_MISMATCH,
                        409,
                        Some("workspace_id"),
                        format!(
                            "caller `{caller_agent}` session has no mapped workspace and cannot claim `{req}`"
                        ),
                        false,
                        Some(json!({
                            "requestedWorkspaceId": req,
                        })),
                    ));
                }
                return Ok(Some(req.to_string()));
            }
            Ok(None)
        }
    }
}

fn is_privileged_reader(caller: &str) -> bool {
    caller.eq_ignore_ascii_case("boss") || caller.eq_ignore_ascii_case("system")
}

/// Resolves caller `MemberKind` from authoritative server-side sources only:
/// 1. Persisted `room_members.kind` in the target room
/// 2. `RuntimeKindResolver` (ControlStore hosts + dot_wake target list)
/// 3. Fail-safe default `MemberKind::Local` (never trusts request body `memberKind`/`kind`).
fn resolve_caller_kind(
    state: &V2AppState,
    room_id: &str,
    caller_agent: &str,
) -> MemberKind {
    if !room_id.trim().is_empty() {
        if let Ok(Some(member)) = state.store.get_room_member(room_id, caller_agent) {
            return member.kind;
        }
    }
    if let Some(resolver) = state.kind_resolver.as_ref() {
        if let Some(kind) = resolver.resolve_kind(caller_agent) {
            return kind;
        }
    }
    MemberKind::Local
}

// ---------------------------------------------------------------------------
// 11. Integration tests (using TcpListener + reqwest, zero extra dev-deps)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v2_router::AddressBook;
    use crate::v2_dispatch::{HostEndpointResolver, NoopOrLogRemoteAdapter};
    use std::fs;
    use tempfile::tempdir;

    struct NoopHostResolver;

    impl HostEndpointResolver for NoopHostResolver {
        fn resolve_loopback_endpoint(
            &self,
            _agent_id: &str,
            _session_id: &str,
        ) -> Option<(String, Option<String>)> {
            None
        }
    }

    fn make_state(
        archive_dir: Option<PathBuf>,
        internal_token: Option<&str>,
        ui_token: Option<&str>,
    ) -> V2AppState {
        let store = Arc::new(OfficeV2Store::open_in_memory().expect("open in-memory store"));
        let router = Arc::new(OfficeV2Router::new(store.clone(), AddressBook::default()));
        let dispatcher = Arc::new(V2Dispatcher::new(
            store.clone(),
            AddressBook::default(),
            Arc::new(NoopHostResolver),
            Arc::new(NoopOrLogRemoteAdapter),
        ));
        V2AppState::new(
            store,
            router,
            dispatcher,
            archive_dir,
            internal_token.map(String::from),
            ui_token.map(String::from),
        )
    }

    async fn spawn_server(state: V2AppState) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let app = build_v2_router(state);
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn v2_mail_wake_exact_recipient_and_namespace() {
        let state=make_state(None,Some("secret-internal"),Some("secret-ui"));
        let (_ws,room)=state.store.ensure_workspace_and_room("Wake","D:\\wake-test").unwrap();
        for agent in ["dot","gemini"] {
            state.store.upsert_room_member(&room.id,agent,MemberKind::Remote,WakeMode::Auto).unwrap();
        }
        let (_, other) = state.store.ensure_workspace_and_room("Other", "D:/other-test").unwrap();
        for agent in ["dot", "gemini"] {
            state.store.upsert_room_member(&other.id, agent, MemberKind::Remote, WakeMode::Auto).unwrap();
        }
        for id in [&room.id, &other.id] {
            let quiet = dispatch_v2_office_call(&state, "gemini", "send", json!({
                "roomId":id, "body":"background", "mentions":["dot"], "replyPolicy":"silent"
            })).await;
            assert_eq!(quiet["ok"], true, "{quiet}");
            assert_eq!(quiet["plannedWakes"], json!([]));
        }
        let (msg,_,_)=state.store.send_message_atomic(&crate::v2_store::NewMessageInput {
            id:None,request_id:"wake-test".into(),room_id:room.id.clone(),
            from_agent:"boss".into(),from_session:"ui:boss".into(),mentions:vec!["dot".into()],
            reply_to:String::new(),reply_policy:ReplyPolicy::OnDone,body:"fixture message".into(),attachments:vec![],
        },&["dot".into()],|member|Some(crate::v2_store::NewDeliveryIntent{
            agent_id:member.agent_id.clone(),delivery_id:"dlv-fixture".into(),
            target_session_snapshot:String::new(),driver:"remote-wake".into(),status:crate::v2_store::DeliveryStatus::Ledgered,detail:String::new()
        })).unwrap();
        let wake_id=crate::dot_wake::v2_wake_seq(msg.cursor).unwrap();
        let ok=dispatch_v2_office_call(&state,"dot","read_wake",json!({"wakeId":wake_id})).await;
        assert_eq!(ok["ok"],true);
        assert_eq!(ok["message"]["id"],msg.id);
        assert_eq!(ok["silentMessages"].as_array().unwrap().len(), 1);
        assert_eq!(ok["silentMessages"][0]["room_id"], room.id);
        let blocked=dispatch_v2_office_call(&state,"gemini","read_wake",json!({"wakeId":wake_id})).await;
        assert_eq!(blocked["code"],"OFFICE_WAKE_FORBIDDEN");
        let legacy=dispatch_v2_office_call(&state,"dot","read_wake",json!({"wakeId":msg.cursor})).await;
        assert_eq!(legacy["code"],"OFFICE_INVALID_WAKE_ID");
    }

    #[tokio::test]
    async fn auth_guard_rejects_unauthorized_when_token_configured() {
        let state = make_state(None, Some("secret-internal"), Some("secret-ui"));
        let (base, handle) = spawn_server(state).await;
        let client = reqwest::Client::new();

        // Missing headers -> 401
        let resp = client
            .get(format!("{base}/api/v2/rooms"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // Wrong header -> 401
        let resp = client
            .get(format!("{base}/api/v2/rooms"))
            .header("x-console-internal", "wrong")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // Valid internal token -> 200
        let resp = client
            .get(format!("{base}/api/v2/rooms"))
            .header("x-console-internal", "secret-internal")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // Valid UI token -> 200
        let resp = client
            .get(format!("{base}/api/v2/rooms"))
            .header("x-office-ui", "secret-ui")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        handle.abort();
    }

    #[tokio::test]
    async fn full_crud_workspace_members_send_page_read_deliveries() {
        let state = make_state(None, None, None);
        let mut rx = state.events.subscribe();
        let (base, handle) = spawn_server(state).await;
        let client = reqwest::Client::new();

        // 1. Register workspace + permanent room
        let ws_resp: Value = client
            .post(format!("{base}/api/v2/workspaces"))
            .json(&json!({ "name": "UC", "path": "D:\\unified-console-public" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ws_resp["ok"], true);
        let room_id = ws_resp["room"]["id"].as_str().unwrap().to_string();

        // 2. Add members (local sender + remote target)
        let m1: Value = client
            .post(format!("{base}/api/v2/rooms/{room_id}/members"))
            .json(&json!({ "agent_id": "antigravity", "kind": "local", "wake_mode": "auto" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(m1["ok"], true);

        let m2: Value = client
            .post(format!("{base}/api/v2/rooms/{room_id}/members"))
            .json(&json!({ "agent_id": "gemini", "kind": "remote", "wake_mode": "auto" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(m2["ok"], true);

        // 3. Send message with replyPolicy
        let send_resp: Value = client
            .post(format!("{base}/api/v2/rooms/{room_id}/messages"))
            .json(&json!({
                "from_agent": "antigravity",
                "session_id": "sess_1",
                "mentions": ["gemini"],
                "replyPolicy": "needed",
                "body": "hello v2"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(send_resp["ok"], true);
        assert_eq!(send_resp["replyPolicy"], "needed");
        let msg_id = send_resp["message"]["id"].as_str().unwrap().to_string();
        let cursor = send_resp["message"]["cursor"].as_u64().unwrap();

        // 4. Verify SSE broadcast received MessageCreated
        let mut saw_msg_created = false;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, V2Event::MessageCreated { msg_id: ref id, .. } if id == &msg_id) {
                saw_msg_created = true;
            }
        }
        assert!(saw_msg_created);

        // 5. Read paginated messages
        let page: Value = client
            .get(format!("{base}/api/v2/rooms/{room_id}/messages?limit=10"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(page["ok"], true);
        assert_eq!(page["items"].as_array().unwrap().len(), 1);

        // 6. Mark read
        let read_resp: Value = client
            .post(format!("{base}/api/v2/rooms/{room_id}/read"))
            .json(&json!({
                "agent_id": "gemini",
                "up_to_cursor": cursor,
                "msg_id": msg_id
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(read_resp["ok"], true);
        assert_eq!(read_resp["unreadCount"], 0);

        // 7. Fetch message & deliveries
        let got_msg: Value = client
            .get(format!("{base}/api/v2/messages/{msg_id}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(got_msg["ok"], true);
        assert_eq!(got_msg["message"]["body"], "hello v2");

        let got_dlv: Value = client
            .get(format!("{base}/api/v2/messages/{msg_id}/deliveries"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(got_dlv["ok"], true);
        assert_eq!(got_dlv["deliveries"].as_array().unwrap().len(), 1);

        handle.abort();
    }

    #[tokio::test]
    async fn handover_cas_begin_mismatch_rejected_and_finish_succeeds() {
        let state = make_state(None, None, None);
        let room_id = LOBBY_ROOM_ID.to_string();
        state
            .store
            .claim_or_handover_session(&room_id, "codex", MemberKind::Local, "sess_old", false, false)
            .unwrap();
        let (base, handle) = spawn_server(state).await;
        let client = reqwest::Client::new();

        // begin
        let begin_resp: Value = client
            .post(format!("{base}/api/v2/rooms/{room_id}/handover"))
            .json(&json!({
                "action": "begin",
                "agent_id": "codex",
                "expected_old_session": "sess_old"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(begin_resp["ok"], true);
        let token = begin_resp["token"].as_str().unwrap().to_string();

        // finish missing token -> 400
        let missing_tok = client
            .post(format!("{base}/api/v2/rooms/{room_id}/handover"))
            .json(&json!({
                "action": "finish",
                "agent_id": "codex",
                "expected_old_session": "sess_old",
                "new_session_id": "sess_new"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(missing_tok.status(), StatusCode::BAD_REQUEST);

        // cancel missing expected_old_session -> 400
        let missing_old = client
            .post(format!("{base}/api/v2/rooms/{room_id}/handover"))
            .json(&json!({
                "action": "cancel",
                "agent_id": "codex",
                "token": token
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(missing_old.status(), StatusCode::BAD_REQUEST);

        // mismatch token rejected
        let bad_resp = client
            .post(format!("{base}/api/v2/rooms/{room_id}/handover"))
            .json(&json!({
                "action": "finish",
                "agent_id": "codex",
                "token": "hov_wrong",
                "expected_old_session": "sess_old",
                "new_session_id": "sess_new"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_resp.status(), StatusCode::CONFLICT);

        // matching token succeeds
        let ok_resp: Value = client
            .post(format!("{base}/api/v2/rooms/{room_id}/handover"))
            .json(&json!({
                "action": "finish",
                "agent_id": "codex",
                "token": token,
                "expected_old_session": "sess_old",
                "new_session_id": "sess_new"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ok_resp["ok"], true);
        assert_eq!(ok_resp["member"]["active_session_id"], "sess_new");
        assert_eq!(ok_resp["member"]["handover_in_progress"], false);

        handle.abort();
    }

    #[tokio::test]
    async fn archive_messages_reads_legacy_jsonl_read_only() {
        let dir = tempdir().unwrap();
        let ledger = dir.path().join("board.jsonl");
        fs::write(
            &ledger,
            "{\"seq\":1,\"id\":\"old_1\",\"text\":\"first\"}\n{\"seq\":2,\"id\":\"old_2\",\"text\":\"second\"}\n",
        )
        .unwrap();

        let state = make_state(Some(dir.path().to_path_buf()), None, None);
        let (base, handle) = spawn_server(state).await;
        let client = reqwest::Client::new();

        let resp: Value = client
            .get(format!("{base}/api/v2/archive/messages?after_seq=1&limit=10"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resp["ok"], true);
        assert_eq!(resp["readOnly"], true);
        let items = resp["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], "old_2");

        handle.abort();
    }

    #[tokio::test]
    async fn silent_mentions_follow_the_next_directed_read_per_recipient() {
        let state = make_state(None, None, None);
        let room = LOBBY_ROOM_ID;
        for agent in ["sender", "one", "two"] {
            state.store.upsert_room_member(room, agent, MemberKind::Remote, WakeMode::Auto).unwrap();
        }
        let send = |args| dispatch_v2_office_call(&state, "sender", "send", args);
        for args in [
            json!({"roomId":room,"body":"missing","mentions":["one"]}),
            json!({"roomId":room,"body":"missing","replyPolicy":"none"}),
            json!({"roomId":room,"body":"invalid","mentions":["one"],"replyPolicy":"typo"}),
            json!({"roomId":room,"body":"empty","mentions":[],"replyPolicy":"silent"}),
            json!({"roomId":room,"body":"unknown","mentions":["ghost"],"replyPolicy":"needed"}),
        ] {
            assert_eq!(send(args).await["ok"], false);
        }
        let quiet = json!({"roomId":room,"body":"later","mentions":["one","two"],
                           "requestId":"quiet-1","replyPolicy":"silent"});
        let first = send(quiet.clone()).await;
        assert_eq!(first["ok"], true, "{first}");
        assert_eq!(first["deliveries"], json!([]));
        assert_eq!(send(quiet).await["message"]["id"], first["message"]["id"]);
        let reply = dispatch_v2_office_call(&state, "one", "reply", json!({
            "roomId":room, "body":"@sender text", "replyTo":first["message"]["id"], "replyPolicy":"none"
        })).await;
        assert_eq!(reply["code"], "OFFICE_MENTIONS_REQUIRED");
        let empty_reply = dispatch_v2_office_call(&state, "one", "reply", json!({
            "roomId":room, "body":"reply", "replyTo":first["message"]["id"],
            "mentions":[], "replyPolicy":"none"
        })).await;
        assert_eq!(empty_reply["code"], "OFFICE_MENTIONS_REQUIRED");
        let read = |who, id: Value| dispatch_v2_office_call(&state, who, "read_message", json!({"msgId":id}));
        for policy in ["needed", "none"] {
            let wake = send(json!({"roomId":room,"body":"now","mentions":["one","two"],"replyPolicy":policy})).await;
            assert_eq!(wake["deliveries"].as_array().unwrap().len(), 2);
            for who in ["one","two"] {
                let id = wake["message"]["id"].clone();
                let res = read(who, id.clone()).await;
                let batch = &res["silentMessages"];
                if policy == "needed" {
                    assert_eq!(batch, &json!([first["message"]]));
                    assert_eq!(&read(who, id).await["silentMessages"], batch);
                } else {
                    assert_eq!(batch, &json!([]));
                }
            }
        }
    }

    #[tokio::test]
    async fn dispatch_v2_office_call_guardrails_and_reply_policy() {
        let state = make_state(None, None, None);
        let room_id = LOBBY_ROOM_ID.to_string();
        state
            .store
            .upsert_room_member(&room_id, "local_a", MemberKind::Local, WakeMode::Auto)
            .unwrap();
        state
            .store
            .upsert_room_member(&room_id, "remote_b", MemberKind::Remote, WakeMode::Auto)
            .unwrap();

        // 1. local missing sessionId -> OFFICE_SESSION_ID_REQUIRED
        let err = dispatch_v2_office_call(
            &state,
            "local_a",
            "send",
            json!({ "roomId": room_id, "body": "no session" }),
        )
        .await;
        assert_eq!(err["ok"], false);
        assert_eq!(err["code"], "OFFICE_SESSION_ID_REQUIRED");

        // 2. remote short-circuits sessionId requirement
        let sent = dispatch_v2_office_call(
            &state,
            "remote_b",
            "send",
            json!({
                "roomId": room_id,
                "mentions": ["local_a"],
                "replyPolicy": "needed",
                "body": "from remote"
            }),
        )
        .await;
        assert_eq!(sent["ok"], true);
        assert_eq!(sent["resolvedFromSession"], "remote:remote_b");
        assert_eq!(sent["replyPolicy"], "needed");
        let sent_id = sent["message"]["id"].as_str().unwrap().to_string();

        // 3. reply preserves replyPolicy
        let replied = dispatch_v2_office_call(
            &state,
            "local_a",
            "reply",
            json!({
                "roomId": room_id,
                "replyTo": sent_id,
                "sessionId": "sess_a",
                "replyPolicy": "needed",
                "mentions": ["remote_b"], "body": "ack"
            }),
        )
        .await;
        assert_eq!(replied["ok"], true);
        assert_eq!(replied["replyPolicy"], "needed");

        // 4. deprecated task op -> OFFICE_OP_DEPRECATED
        let dep = dispatch_v2_office_call(&state, "local_a", "next_task_id", json!({})).await;
        assert_eq!(dep["code"], "OFFICE_OP_DEPRECATED");

        // 5. legacy seq param rejected -> OFFICE_LEGACY_PARAM_REJECTED
        let leg = dispatch_v2_office_call(
            &state,
            "local_a",
            "read",
            json!({ "roomId": room_id, "seq": 1 }),
        )
        .await;
        assert_eq!(leg["code"], "OFFICE_LEGACY_PARAM_REJECTED");

        // 6. unknown op -> OFFICE_SUBTOOL_NOT_ALLOWED
        let unk = dispatch_v2_office_call(&state, "local_a", "bogus_op", json!({})).await;
        assert_eq!(unk["code"], "OFFICE_SUBTOOL_NOT_ALLOWED");
    }

    struct FixedWorkspaceResolver {
        ws_id: String,
    }

    impl TrustedWorkspaceResolver for FixedWorkspaceResolver {
        fn resolve_trusted_workspace(
            &self,
            _agent_id: &str,
            _session_id: Option<&str>,
        ) -> Option<String> {
            Some(self.ws_id.clone())
        }
    }

    #[tokio::test]
    async fn trusted_workspace_blocks_local_override_and_short_circuits_remote() {
        let base_state = make_state(None, None, None);
        let (ws_a, room_a) = base_state
            .store
            .ensure_workspace_and_room("A", "D:\\ws-a")
            .unwrap();
        let (ws_b, _room_b) = base_state
            .store
            .ensure_workspace_and_room("B", "D:\\ws-b")
            .unwrap();
        base_state
            .store
            .upsert_room_member(&room_a.id, "local_a", MemberKind::Local, WakeMode::Auto)
            .unwrap();
        base_state
            .store
            .upsert_room_member(&room_a.id, "remote_b", MemberKind::Remote, WakeMode::Auto)
            .unwrap();

        let state = base_state.with_workspace_resolver(Arc::new(FixedWorkspaceResolver {
            ws_id: ws_a.id.clone(),
        }));

        // Local caller attempting to override workspace via wsId -> 409 OFFICE_REPLY_ROOM_MISMATCH
        let overridden = dispatch_v2_office_call(
            &state,
            "local_a",
            "send",
            json!({
                "roomId": room_a.id,
                "sessionId": "sess_a",
                "wsId": ws_b.id,
                "body": "spoof ws"
            }),
        )
        .await;
        assert_eq!(overridden["ok"], false);
        assert_eq!(overridden["code"], "OFFICE_REPLY_ROOM_MISMATCH");

        // Remote caller short-circuits trusted workspace check
        let remote_ok = dispatch_v2_office_call(
            &state,
            "remote_b",
            "send",
            json!({
                "roomId": room_a.id,
                "mentions": ["local_a"],
                "replyPolicy":"none", "body": "remote ok"
            }),
        )
        .await;
        assert_eq!(remote_ok["ok"], true);
        assert_eq!(remote_ok["resolvedFromSession"], "remote:remote_b");

        // HTTP path also enforces trusted workspace constraint
        let (base, handle) = spawn_server(state).await;
        let client = reqwest::Client::new();
        let http_err = client
            .post(format!("{base}/api/v2/rooms/{}/messages", room_a.id))
            .json(&json!({
                "from_agent": "local_a",
                "session_id": "sess_a",
                "workspace_id": ws_b.id,
                "body": "spoof http ws"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(http_err.status(), StatusCode::CONFLICT);
        handle.abort();
    }

    #[tokio::test]
    async fn blocker_regression_ui_boss_empty_handover_sse_ticket_gemini_bridge_and_recheck() {
        use crate::dot_wake::DotWakeQueue;
        use crate::v2_dispatch::{HostEndpointResolver, LiveRemoteWakeAdapter, RemoteDispatchOutcome, RemoteWakeAdapter};
        use axum::extract::Query as AxumQuery;
        use console_shared::gemini_bridge as gb;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // --- Part A: LiveRemoteWakeAdapter real Gemini local bridge TCP frame + dot_wake fallback ---
        let tmp = tempdir().unwrap();
        let data_root = tmp.path().join("data");
        let office_dir = data_root.join("office");
        fs::create_dir_all(data_root.join("desktop")).unwrap();
        fs::create_dir_all(data_root.join("control")).unwrap();
        fs::create_dir_all(&office_dir).unwrap();

        let store = Arc::new(OfficeV2Store::open_in_memory().unwrap());
        let (_ws, room) = store.ensure_workspace_and_room("E2E", "D:\\repo-e2e").unwrap();
        store.upsert_room_member(&room.id, "gemini", MemberKind::Remote, WakeMode::Auto).unwrap();
        let (msg, _, _) = store
            .send_message_atomic(
                &crate::v2_store::NewMessageInput {
                    id: None,
                    request_id: "req_gb_1".into(),
                    room_id: room.id.clone(),
                    from_agent: "boss".into(),
                    from_session: "ui:boss".into(),
                    mentions: vec!["gemini".into()],
                    reply_to: String::new(),
                    reply_policy: ReplyPolicy::OnDone,
                    body: "wake gemini bridge".into(),
                    attachments: vec![],
                },
                &[],
                |_| None,
            )
            .unwrap();

        let token_hex = "a".repeat(64);
        let bridge_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let bridge_port = bridge_listener.local_addr().unwrap().port();
        fs::write(gb::mode_path(&data_root), "bridge").unwrap();
        fs::write(
            gb::descriptor(&data_root),
            serde_json::to_vec(&gb::Runtime {
                port: bridge_port,
                epoch: "ep-test-1".into(),
                token: token_hex.clone(),
            })
            .unwrap(),
        )
        .unwrap();

        let expected_tok = token_hex.clone();
        let expected_room = room.id.clone();
        let expected_msg = msg.id.clone();
        let wake_text_for_bridge = crate::v2_router::build_wake_text_v2(&crate::v2_router::WakeTextV2Input {
            room_name: &room.name,
            room_id: &room.id,
            msg_id: &msg.id,
            from: "boss",
            from_session: "ui:boss",
            to: &["gemini".to_string()],
            reply_policy: ReplyPolicy::OnDone,
            address_book: &AddressBook::default(),
            fallback_boss_label: None,
        });
        let bridge_thread = std::thread::spawn(move || {
            let (mut sock, _) = bridge_listener.accept().unwrap();
            let req: gb::Request = gb::read_frame(&mut sock).unwrap();
            // Enforce exact production admission rules from desktop/src-tauri/src/gemini_bridge.rs:63 & :123
            assert_eq!(req.token, expected_tok);
            assert!(gb::valid_id(&req.id), "invalid bridge id: {}", req.id);
            assert_eq!(req.kind, "wake");
            assert!(
                req.id.starts_with("office:"),
                "real gemini_bridge.rs:63 requires office: prefix, got {}",
                req.id
            );
            assert_eq!(req.id, format!("office:{expected_room}:{expected_msg}"));
            assert!(!req.text.is_empty() && req.text.len() <= 1600);
            let expected_marker = format!(
                "eventId=office-bridge-{}",
                req.id.trim_start_matches("office:")
            );
            assert!(
                req.text.contains(&expected_marker),
                "wake text must contain exact composer confirm marker `{expected_marker}`"
            );
            gb::write_frame(&mut sock, &gb::Outcome::Sent).unwrap();
        });

        fs::write(office_dir.join("dot-wake-config.json"),serde_json::to_vec(&json!({
            "enabled":true,"targets":[{"id":"gemini","to":"gemini@example.test"}]
        })).unwrap()).unwrap();
        let dot_wake = DotWakeQueue::new(office_dir.clone());
        let worker=dot_wake.start_worker();
        let live_remote = LiveRemoteWakeAdapter::new(dot_wake.clone(), data_root.clone(), store.clone());
        let outcome = live_remote.dispatch_remote(
            "gemini",
            &room.id,
            &msg.id,
            "dlv_01JTESTBRIDGE0000000000001",
            "ev-bridge-1",
            &wake_text_for_bridge,
        );
        assert_eq!(outcome,RemoteDispatchOutcome::Queued("remote-queue:pending".into()));
        tokio::time::timeout(std::time::Duration::from_secs(8),tokio::task::spawn_blocking(move||bridge_thread.join().unwrap())).await.unwrap().unwrap();
        let mut receipt=None;
        for _ in 0..50 {
            receipt=live_remote.read_receipt("gemini",&msg.id,"dlv_01JTESTBRIDGE0000000000001");
            if receipt==Some(RemoteDispatchOutcome::Delivered("gemini-bridge:sent".into())) {break}
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(receipt,Some(RemoteDispatchOutcome::Delivered("gemini-bridge:sent".into())));
        worker.abort();

        // --- Part B: Mock host for wake + read-only /console/wake/receipt recheck ---
        let wake_posts = Arc::new(AtomicUsize::new(0));
        let receipt_gets = Arc::new(AtomicUsize::new(0));
        let wp = wake_posts.clone();
        let rg = receipt_gets.clone();
        let mock_host = axum::Router::new()
            .route(
                "/console/wake",
                post(move |Json(body): Json<Value>| {
                    let wp = wp.clone();
                    async move {
                        wp.fetch_add(1, Ordering::SeqCst);
                        Json(json!({
                            "ok": true,
                            "officeV2": true,
                            "sessionId": body["sessionId"],
                            "deliveryId": body["deliveryId"],
                            "deliveryStatus": "accepted",
                            "reason": "accepted-by-mock"
                        }))
                    }
                }),
            )
            .route(
                "/console/wake/receipt",
                get(move |AxumQuery(q): AxumQuery<BTreeMap<String, String>>| {
                    let rg = rg.clone();
                    async move {
                        rg.fetch_add(1, Ordering::SeqCst);
                        let dlv = q.get("deliveryId").cloned().unwrap_or_default();
                        Json(json!({
                            "ok": true,
                            "found": true,
                            "deliveryId": dlv,
                            "sessionId": "sess_new_1",
                            "deliveryStatus": "delivered",
                            "reason": "transcript-written"
                        }))
                    }
                }),
            );
        let host_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host_addr = host_listener.local_addr().unwrap();
        let host_handle = tokio::spawn(async move {
            axum::serve(host_listener, mock_host).await.unwrap();
        });

        struct OneHostResolver(String);
        impl HostEndpointResolver for OneHostResolver {
            fn resolve_loopback_endpoint(&self, _agent_id: &str, _session_id: &str) -> Option<(String, Option<String>)> {
                Some((self.0.clone(), None))
            }
        }

        let router = Arc::new(OfficeV2Router::new(store.clone(), AddressBook::default()));
        let dispatcher = Arc::new(V2Dispatcher::new(
            store.clone(),
            AddressBook::default(),
            Arc::new(OneHostResolver(format!("127.0.0.1:{}", host_addr.port()))),
            Arc::new(NoopOrLogRemoteAdapter),
        ));
        let state = V2AppState::new(
            store.clone(),
            router,
            dispatcher,
            None,
            Some("int-secret".into()),
            Some("ui-secret".into()),
        );
        // Add empty local slot for worker_a (no session yet)
        state
            .store
            .upsert_room_member(&room.id, "worker_a", MemberKind::Local, WakeMode::Auto)
            .unwrap();

        let (base, srv_handle) = spawn_server(state).await;
        let client = reqwest::Client::new();

        // 1. UI boss sends without sessionId & without membership & with mentions: [] -> 200 OK, zero wakes, idempotent by request_id
        let boss_send1 = client
            .post(format!("{base}/api/v2/rooms/{}/messages", room.id))
            .header("x-office-ui", "ui-secret")
            .json(&json!({
                "from_agent": "boss",
                "request_id": "req-boss-001",
                "body": "quiet note",
                "mentions": [], "replyPolicy":"none"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(boss_send1.status(), StatusCode::OK);
        let boss_v1: Value = boss_send1.json().await.unwrap();
        assert_eq!(boss_v1["ok"], true);
        assert_eq!(boss_v1["duplicate"], false);
        assert_eq!(boss_v1["resolvedFromSession"], "ui:boss");
        assert_eq!(boss_v1["plannedWakes"].as_array().unwrap().len(), 0);

        let boss_send_dup = client
            .post(format!("{base}/api/v2/rooms/{}/messages", room.id))
            .header("x-office-ui", "ui-secret")
            .json(&json!({
                "from_agent": "boss",
                "request_id": "req-boss-001",
                "body": "quiet note",
                "mentions": [], "replyPolicy":"none"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(boss_send_dup.status(), StatusCode::OK);
        let dup_v: Value = boss_send_dup.json().await.unwrap();
        assert_eq!(dup_v["duplicate"], true);

        // UI token cannot impersonate worker_a
        let spoof_ui = client
            .post(format!("{base}/api/v2/rooms/{}/messages", room.id))
            .header("x-office-ui", "ui-secret")
            .json(&json!({ "from_agent": "worker_a", "body": "spoof" }))
            .send()
            .await
            .unwrap();
        assert_eq!(spoof_ui.status(), StatusCode::FORBIDDEN);

        // 2. Empty-slot handover CAS: begin("") -> park queued msg -> missing expected_old_session=400 -> finish("") auto-dispatches!
        let begin_resp: Value = client
            .post(format!("{base}/api/v2/rooms/{}/handover", room.id))
            .header("x-console-internal", "int-secret")
            .json(&json!({
                "action": "begin",
                "agent_id": "worker_a",
                "expected_old_session": ""
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(begin_resp["ok"], true);
        let h_tok = begin_resp["token"].as_str().unwrap().to_string();

        // Boss @worker_a while handover in progress -> parked as queued
        let parked_v: Value = client
            .post(format!("{base}/api/v2/rooms/{}/messages", room.id))
            .header("x-office-ui", "ui-secret")
            .json(&json!({
                "from_agent": "boss",
                "body": "ping during handover",
                "mentions": ["worker_a"], "replyPolicy":"needed"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(parked_v["ok"], true);
        let dlv_id = parked_v["deliveries"][0]["delivery_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(parked_v["deliveries"][0]["status"], "queued");

        // Omitting expected_old_session on finish -> 400
        let missing_old = client
            .post(format!("{base}/api/v2/rooms/{}/handover", room.id))
            .header("x-console-internal", "int-secret")
            .json(&json!({
                "action": "finish",
                "agent_id": "worker_a",
                "token": h_tok,
                "new_session_id": "sess_new_1"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(missing_old.status(), StatusCode::BAD_REQUEST);

        // Explicit expected_old_session: "" -> 200 OK AND immediately spawns dispatch!
        let finish_ok = client
            .post(format!("{base}/api/v2/rooms/{}/handover", room.id))
            .header("x-console-internal", "int-secret")
            .json(&json!({
                "action": "finish",
                "agent_id": "worker_a",
                "token": h_tok,
                "expected_old_session": "",
                "new_session_id": "sess_new_1"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(finish_ok.status(), StatusCode::OK);

        // Wait briefly for spawned dispatch to hit mock host
        for _ in 0..30 {
            if wake_posts.load(Ordering::SeqCst) > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(wake_posts.load(Ordering::SeqCst), 1);

        // 3. Read-only receipt recheck upgrades accepted -> delivered WITHOUT re-calling POST /wake
        let recheck_resp: Value = client
            .post(format!("{base}/api/v2/deliveries/{dlv_id}/recheck"))
            .header("x-console-internal", "int-secret")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(recheck_resp["ok"], true);
        assert_eq!(recheck_resp["changed"], true);
        assert_eq!(recheck_resp["delivery"]["status"], "delivered");
        assert_eq!(wake_posts.load(Ordering::SeqCst), 1);
        assert_eq!(receipt_gets.load(Ordering::SeqCst), 1);

        // 4. SSE single-use ticket auth: unauth=401, ticket=200 SSE, reuse ticket=401
        let unauth_sse = client.get(format!("{base}/api/v2/events")).send().await.unwrap();
        assert_eq!(unauth_sse.status(), StatusCode::UNAUTHORIZED);

        let ticket_v: Value = client
            .post(format!("{base}/api/v2/events/ticket"))
            .header("x-console-internal", "int-secret")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ticket_v["ok"], true);
        let ticket = ticket_v["ticket"].as_str().unwrap().to_string();

        let sse_ok = client
            .get(format!("{base}/api/v2/events?ticket={ticket}"))
            .send()
            .await
            .unwrap();
        assert_eq!(sse_ok.status(), StatusCode::OK);
        drop(sse_ok);

        let sse_reuse = client
            .get(format!("{base}/api/v2/events?ticket={ticket}"))
            .send()
            .await
            .unwrap();
        assert_eq!(sse_reuse.status(), StatusCode::UNAUTHORIZED);

        srv_handle.abort();
        host_handle.abort();
    }

    #[tokio::test]
    async fn in_flight_deliveries_advance_on_read_reply_and_preserves_terminal_unknown() {
        let state = make_state(None, None, None);
        let store = &state.store;
        let (_ws, room) = store.ensure_workspace_and_room("AckRepo", r"D:\ack-repo").unwrap();
        for (agent, sid) in [("antigravity", "sess-agy"), ("fish", "sess-fish"), ("codex", "sess-codex")] {
            store
                .upsert_room_member(&room.id, agent, MemberKind::Local, WakeMode::Auto)
                .unwrap();
            store.begin_handover(&room.id, agent).unwrap();
            store.finish_handover(&room.id, agent, sid).unwrap();
        }

        let targets = vec!["fish".to_string(), "codex".to_string(), "antigravity".to_string()];
        let (msg, deliveries, _) = store
            .send_message_atomic(
                &crate::v2_store::NewMessageInput {
                    id: None,
                    room_id: room.id.clone(),
                    from_agent: "boss".into(),
                    from_session: String::new(),
                    body: "ping team".into(),
                    mentions: targets.clone(),
                    reply_to: String::new(),
                    reply_policy: ReplyPolicy::Needed,
                    attachments: vec![],
                    request_id: "req-ack-1".into(),
                },
                &targets,
                |member| {
                    Some(crate::v2_store::NewDeliveryIntent {
                        agent_id: member.agent_id.clone(),
                        delivery_id: format!("dlv_{}", member.agent_id),
                        target_session_snapshot: member.active_session_id.clone(),
                        driver: "plugin-http".into(),
                        status: DeliveryStatus::Ledgered,
                        detail: String::new(),
                    })
                },
            )
            .unwrap();
        let dlv_for = |agent: &str| {
            deliveries
                .iter()
                .find(|d| d.agent_id == agent)
                .unwrap()
                .delivery_id
                .clone()
        };
        let fish_id = dlv_for("fish");
        let codex_id = dlv_for("codex");
        let agy_id = dlv_for("antigravity");
        store
            .update_delivery_status_by_id(&fish_id, DeliveryStatus::Accepted, "http-200")
            .unwrap();
        store
            .update_delivery_status_by_id(&codex_id, DeliveryStatus::Queued, "http-200")
            .unwrap();
        store
            .update_delivery_status_by_id(&agy_id, DeliveryStatus::Unknown, "handover_superseded")
            .unwrap();

        let fish_read = dispatch_v2_office_call(&state, "fish", "read_message", json!({ "msgId": msg.id })).await;
        assert_eq!(fish_read["ok"], true);
        let fish_dlv = store.get_delivery_by_id(&fish_id).unwrap().unwrap();
        assert_eq!(fish_dlv.status, DeliveryStatus::Delivered);
        assert_eq!(fish_dlv.detail, "acked:read_message");

        let codex_reply = dispatch_v2_office_call(
            &state,
            "codex",
            "reply",
            json!({
                "roomId": room.id,
                "sessionId": "sess-codex",
                "replyTo": msg.id,
                "body": "got it",
                "mentions": [],
                "replyPolicy": "none"
            }),
        )
        .await;
        assert_eq!(codex_reply["ok"], true);
        let codex_dlv = store.get_delivery_by_id(&codex_id).unwrap().unwrap();
        assert_eq!(codex_dlv.status, DeliveryStatus::Delivered);
        assert_eq!(codex_dlv.detail, "acked:reply");

        let agy_read = dispatch_v2_office_call(&state, "antigravity", "read_message", json!({ "msgId": msg.id })).await;
        assert_eq!(agy_read["ok"], true);
        let agy_dlv = store.get_delivery_by_id(&agy_id).unwrap().unwrap();
        assert_eq!(agy_dlv.status, DeliveryStatus::Unknown);
        assert_eq!(agy_dlv.detail, "handover_superseded");
    }

    /// M3: `list_members` must check room membership and redact remote callers:
    /// no `handover_token` ever, and no other member's session id / read cursor.
    #[tokio::test]
    async fn list_members_requires_membership_and_redacts_remote_callers() {
        let state = make_state(None, None, None);
        let store = &state.store;
        let (_ws, room) = store.ensure_workspace_and_room("MembersGate", r"D:\members-gate").unwrap();
        store
            .claim_or_handover_session(&room.id, "fish", MemberKind::Local, "sess-fish-secret", false, false)
            .unwrap();
        store
            .claim_or_handover_session(&room.id, "codex", MemberKind::Local, "sess-codex-secret", false, false)
            .unwrap();
        store
            .upsert_room_member(&room.id, "gemini", MemberKind::Remote, WakeMode::Auto)
            .unwrap();
        // Put codex in an in-progress handover so a real handover token exists.
        let began = store.begin_handover_cas(&room.id, "codex", "sess-codex-secret").unwrap();
        let secret_token = began.handover_token.clone();
        assert!(!secret_token.is_empty());

        // 1. Outsider (not a member of this room) is rejected.
        let outsider = dispatch_v2_office_call(
            &state,
            "intruder",
            "list_members",
            json!({ "roomId": room.id }),
        )
        .await;
        assert_eq!(outsider["ok"], false);
        assert_eq!(outsider["code"], "OFFICE_ROOM_FORBIDDEN");
        assert_eq!(outsider["httpStatus"], 403);

        // 2. Remote member gets a redacted list: never any handover_token, and
        //    only its own session/cursor (it has none bound -> empty).
        let gemini_view = dispatch_v2_office_call(
            &state,
            "gemini",
            "list_members",
            json!({ "roomId": room.id }),
        )
        .await;
        assert_eq!(gemini_view["ok"], true, "{gemini_view}");
        let members = gemini_view["members"].as_array().unwrap();
        assert_eq!(members.len(), 3);
        let dumped = serde_json::to_string(members).unwrap();
        assert!(!dumped.contains(&secret_token), "handover token leaked: {dumped}");
        assert!(!dumped.contains("handover_token"), "handover_token key leaked: {dumped}");
        assert!(!dumped.contains("sess-fish-secret"), "other session leaked: {dumped}");
        assert!(!dumped.contains("sess-codex-secret"), "other session leaked: {dumped}");
        let fish_row = members.iter().find(|m| m["agent_id"] == "fish").unwrap();
        assert!(fish_row.get("active_session_id").is_none(), "remote must not see other's session: {fish_row}");
        assert!(fish_row.get("last_read_cursor").is_none());
        assert_eq!(fish_row["handover_in_progress"], false);

        // 3. Local member keeps slot shape (minus handover_token) for coordination.
        let fish_view = dispatch_v2_office_call(
            &state,
            "fish",
            "list_members",
            json!({ "roomId": room.id }),
        )
        .await;
        assert_eq!(fish_view["ok"], true, "{fish_view}");
        let fish_members = fish_view["members"].as_array().unwrap();
        let fish_dump = serde_json::to_string(fish_members).unwrap();
        assert!(!fish_dump.contains(&secret_token), "token leaked to local via MCP: {fish_dump}");
        assert!(!fish_dump.contains("handover_token"));
        let codex_row = fish_members.iter().find(|m| m["agent_id"] == "codex").unwrap();
        assert_eq!(codex_row["active_session_id"], "sess-codex-secret");
        assert_eq!(codex_row["handover_in_progress"], true);
    }

    /// B1 regression: an unread message A parked during handover must NOT be
    /// acknowledged by an unrelated room-send B from the same (old) session.
    /// After the handover finishes, A must still be pending for the new session.
    #[tokio::test]
    async fn unrelated_room_send_during_handover_does_not_ack_parked_message() {
        let state = make_state(None, None, None);
        let store = &state.store;
        let (_ws, room) = store.ensure_workspace_and_room("AckPark", r"D:\ack-park").unwrap();
        // fish has an old live session; other members keep the room usable.
        store
            .claim_or_handover_session(&room.id, "fish", MemberKind::Local, "sess-old", false, false)
            .unwrap();
        store
            .claim_or_handover_session(&room.id, "antigravity", MemberKind::Local, "sess-agy", false, false)
            .unwrap();

        // Start CAS handover for fish: its slot is now handover_in_progress.
        let began = store.begin_handover_cas(&room.id, "fish", "sess-old").unwrap();
        let token = began.handover_token.clone();

        // Message A from antigravity mentions fish while handover is in progress:
        // delivery must be parked queued with empty target snapshot.
        let sent_a = dispatch_v2_office_call(
            &state,
            "antigravity",
            "send",
            json!({
                "roomId": room.id,
                "sessionId": "sess-agy",
                "body": "A: please handle this after handover",
                "mentions": ["fish"],
                "replyPolicy": "needed",
                "requestId": "req-a-1"
            }),
        )
        .await;
        assert_eq!(sent_a["ok"], true, "send A failed: {sent_a}");
        let msg_a_id = sent_a["message"]["id"].as_str().unwrap().to_string();
        let dlv_a = store
            .list_deliveries_for_message(&msg_a_id)
            .unwrap()
            .into_iter()
            .find(|d| d.agent_id == "fish")
            .unwrap();
        assert_eq!(dlv_a.status, DeliveryStatus::Queued);
        assert_eq!(dlv_a.target_session_snapshot, "");

        // Old session fish sends an UNRELATED message B (no replyTo, mentions nobody).
        // Before the fix this batch-acked the recent parked A as `acked:room_send`.
        let sent_b = dispatch_v2_office_call(
            &state,
            "fish",
            "send",
            json!({
                "roomId": room.id,
                "sessionId": "sess-old",
                "body": "B: unrelated chatter from old session",
                "mentions": [],
                "replyPolicy": "none",
                "requestId": "req-b-1"
            }),
        )
        .await;
        assert_eq!(sent_b["ok"], true, "send B failed: {sent_b}");

        // A must remain queued/unacked.
        let dlv_a_after_b = store.get_delivery_by_id(&dlv_a.delivery_id).unwrap().unwrap();
        assert_eq!(dlv_a_after_b.status, DeliveryStatus::Queued, "B must not ack parked A");
        assert_eq!(dlv_a_after_b.target_session_snapshot, "");

        // Finish handover onto a new session: A is backfilled to sess-new and remains claimable.
        let finished = store
            .finish_handover_cas(&room.id, "fish", &token, "sess-old", "sess-new")
            .unwrap();
        assert_eq!(finished.active_session_id, "sess-new");
        let dlv_a_final = store.get_delivery_by_id(&dlv_a.delivery_id).unwrap().unwrap();
        assert_eq!(dlv_a_final.status, DeliveryStatus::Queued);
        assert_eq!(dlv_a_final.target_session_snapshot, "sess-new");
        assert_eq!(dlv_a_final.detail, crate::v2_store::UNSUBMITTED_HANDOVER_RESUMED);

        // The parked A is claimable for the new session (dispatched to sess-new once).
        let claimed = store
            .claim_pending_deliveries("test-worker", Some(&room.id), DEFAULT_DISPATCH_LIMIT)
            .unwrap();
        let a_claims: Vec<_> = claimed.iter().filter(|d| d.msg_id == msg_a_id).collect();
        assert_eq!(a_claims.len(), 1);
        assert_eq!(a_claims[0].agent_id, "fish");
        assert_eq!(a_claims[0].target_session_snapshot, "sess-new");
        // A second claim finds nothing left for A (no duplicate delivery).
        let claimed_again = store
            .claim_pending_deliveries("test-worker", Some(&room.id), DEFAULT_DISPATCH_LIMIT)
            .unwrap();
        assert!(!claimed_again.iter().any(|d| d.msg_id == msg_a_id && d.agent_id == "fish"));
    }

    /// M1 regression: a handover backlog larger than one dispatch batch (> 32 parked
    /// deliveries) must be drained automatically by bounded multi-batch dispatch after
    /// `finish`, with every delivery reaching the new session exactly once.
    #[tokio::test]
    async fn handover_finish_drains_backlog_beyond_one_batch_without_duplicates() {
        const TOTAL: usize = 33;
        let store = Arc::new(OfficeV2Store::open_in_memory().unwrap());
        let (_ws, room) = store.ensure_workspace_and_room("Backlog", r"D:\backlog").unwrap();

        // Mock loopback host that records every wake delivered to the new session.
        let received = Arc::new(Mutex::new(Vec::<String>::new()));
        let rec = received.clone();
        let mock_host = Router::new().route(
            "/console/wake",
            post(move |Json(body): Json<Value>| {
                let rec = rec.clone();
                async move {
                    rec.lock().unwrap().push(
                        body["deliveryId"].as_str().unwrap_or_default().to_string(),
                    );
                    Json(json!({
                        "ok": true,
                        "officeV2": true,
                        "sessionId": body["sessionId"],
                        "deliveryId": body["deliveryId"],
                        "deliveryStatus": "delivered",
                        "reason": "delivered-by-mock"
                    }))
                }
            }),
        );
        let host_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host_addr = host_listener.local_addr().unwrap();
        let host_handle = tokio::spawn(async move {
            axum::serve(host_listener, mock_host).await.unwrap();
        });

        struct NewSessionResolver(String);
        impl HostEndpointResolver for NewSessionResolver {
            fn resolve_loopback_endpoint(&self, _a: &str, session: &str) -> Option<(String, Option<String>)> {
                if session == "sess-new" {
                    Some((self.0.clone(), None))
                } else {
                    None
                }
            }
        }

        let router = Arc::new(OfficeV2Router::new(store.clone(), AddressBook::default()));
        let dispatcher = Arc::new(V2Dispatcher::new(
            store.clone(),
            AddressBook::default(),
            Arc::new(NewSessionResolver(format!("127.0.0.1:{}", host_addr.port()))),
            Arc::new(NoopOrLogRemoteAdapter),
        ));
        let state = V2AppState::new(store.clone(), router, dispatcher, None, None, None);

        // fish has an old live session, then starts a handover (parking all deliveries).
        store
            .claim_or_handover_session(&room.id, "fish", MemberKind::Local, "sess-old", false, false)
            .unwrap();
        let began = store.begin_handover_cas(&room.id, "fish", "sess-old").unwrap();

        let mut delivered_ids = Vec::new();
        for i in 0..TOTAL {
            let (msg, deliveries, _dup) = store
                .send_message_atomic(
                    &crate::v2_store::NewMessageInput {
                        id: None,
                        request_id: format!("backlog-{i}"),
                        room_id: room.id.clone(),
                        from_agent: "boss".into(),
                        from_session: String::new(),
                        body: format!("backlog message {i}"),
                        mentions: vec!["fish".into()],
                        reply_to: String::new(),
                        reply_policy: ReplyPolicy::Needed,
                        attachments: vec![],
                    },
                    &["fish".to_string()],
                    |member| {
                        Some(crate::v2_store::NewDeliveryIntent {
                            agent_id: member.agent_id.clone(),
                            delivery_id: format!("dlv-backlog-{i}"),
                            target_session_snapshot: member.active_session_id.clone(),
                            driver: "plugin-http".into(),
                            status: DeliveryStatus::Ledgered,
                            detail: String::new(),
                        })
                    },
                )
                .unwrap();
            assert_eq!(deliveries.len(), 1);
            assert_eq!(deliveries[0].status, DeliveryStatus::Queued);
            assert_eq!(deliveries[0].target_session_snapshot, "");
            let _ = msg;
            delivered_ids.push(deliveries[0].delivery_id.clone());
        }

        // Finish handover -> handler schedules spawn_dispatch (bounded multi-batch drain).
        let finished = store
            .finish_handover_cas(&room.id, "fish", &began.handover_token, "sess-old", "sess-new")
            .unwrap();
        assert_eq!(finished.active_session_id, "sess-new");
        spawn_dispatch(&state, room.id.clone(), "test_handover_finish");

        // Wait until all 33 wakes reached the mock host (or timeout).
        let mut ok = false;
        for _ in 0..200 {
            if received.lock().unwrap().len() >= TOTAL {
                ok = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(ok, "only {} of {TOTAL} wakes delivered", received.lock().unwrap().len());

        // Small grace period to catch any unintended duplicate wake.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let got = received.lock().unwrap().clone();
        assert_eq!(got.len(), TOTAL, "expected exactly {TOTAL} wakes, got {got:?}");

        // Every parked delivery is now Delivered and hit the host exactly once.
        for id in &delivered_ids {
            let d = store.get_delivery_by_id(id).unwrap().unwrap();
            assert_eq!(d.status, DeliveryStatus::Delivered, "delivery {id} not delivered: {d:?}");
            assert_eq!(d.target_session_snapshot, "sess-new");
        }
        let mut sorted = got.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), TOTAL, "duplicate wake sent for a delivery");

        // Nothing remains claimable after the drain.
        let leftover = store
            .claim_pending_deliveries("worker-after", Some(&room.id), DEFAULT_DISPATCH_LIMIT)
            .unwrap();
        assert!(leftover.is_empty(), "leftover claimable deliveries: {}", leftover.len());

        host_handle.abort();
    }

    /// S1: background recheck guard must de-duplicate per delivery while a recheck is
    /// in flight (even longer than the old 3s cooldown), then allow one again only after
    /// the cooldown that starts when the first finishes.
    #[tokio::test]
    async fn background_recheck_slot_is_inflight_guarded_then_cooldown_after_finish() {
        let state = make_state(None, None, None);
        // First claim succeeds.
        let permit = state
            .try_acquire_recheck_slot("dlv-guard-1")
            .expect("first slot should be granted");
        // While in flight (no cooldown yet), repeats for the same delivery are rejected.
        assert!(state.try_acquire_recheck_slot("dlv-guard-1").is_none());
        // A different delivery still gets its own slot while capacity remains.
        let other = state
            .try_acquire_recheck_slot("dlv-guard-2")
            .expect("independent delivery should have its own slot");
        // Dropping the permit ends the in-flight window and starts the cooldown.
        drop(permit);
        assert!(
            state.try_acquire_recheck_slot("dlv-guard-1").is_none(),
            "must still be cooling down right after finish"
        );
        drop(other);

        // Concurrency cap: never more than MAX_CONCURRENT_BACKGROUND_RECHECKS in flight.
        let mut held = Vec::new();
        for i in 0..MAX_CONCURRENT_BACKGROUND_RECHECKS {
            held.push(
                state
                    .try_acquire_recheck_slot(&format!("dlv-cap-{i}"))
                    .unwrap_or_else(|| panic!("slot {i} should be granted within capacity")),
            );
        }
        assert!(
            state.try_acquire_recheck_slot("dlv-over-cap").is_none(),
            "slots beyond the concurrency cap must be refused"
        );
        drop(held);
        // After freeing capacity, a fresh delivery is accepted again.
        let after = state
            .try_acquire_recheck_slot("dlv-over-cap")
            .expect("capacity released should allow a new slot");
        drop(after);
    }

    /// M6 HTTP route: atomic join+bind — existing muted member keeps wake_mode,
    /// stale CAS returns 409 and preserves the setting, absent member conflict leaves
    /// no member row behind.
    #[tokio::test]
    async fn bind_member_route_is_atomic_and_preserves_existing_wake_mode() {
        let state = make_state(None, Some("int-secret"), None);
        let store = state.store.clone();
        let (_ws, room) = store.ensure_workspace_and_room("BindRoute", r"D:\bind-route").unwrap();
        // Existing muted member with no session yet.
        store
            .upsert_room_member(&room.id, "quiet", MemberKind::Local, WakeMode::Mute)
            .unwrap();

        let (base, handle) = spawn_server(state).await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // 1. Existing muted member: wrong expected_old_session -> 409, mute preserved.
        let stale = client
            .post(format!("{base}/api/v2/rooms/{}/members/quiet/bind", room.id))
            .header("x-console-internal", "int-secret")
            .json(&json!({
                "kind": "local",
                "wake_mode": "auto",
                "expected_old_session": "wrong-old",
                "new_session_id": "sess-q-new"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(stale.status(), StatusCode::CONFLICT);
        let q = store.get_room_member(&room.id, "quiet").unwrap().unwrap();
        assert_eq!(q.wake_mode, WakeMode::Mute, "conflict must not flip mute -> auto");
        assert_eq!(q.active_session_id, "");

        // 2. Existing muted member: correct expected_old_session ("") -> bound, still muted.
        let ok = client
            .post(format!("{base}/api/v2/rooms/{}/members/quiet/bind", room.id))
            .header("x-console-internal", "int-secret")
            .json(&json!({
                "kind": "local",
                "wake_mode": "auto",
                "expected_old_session": "",
                "new_session_id": "sess-q-new"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        let ok_v: Value = ok.json().await.unwrap();
        assert_eq!(ok_v["member"]["active_session_id"], "sess-q-new");
        assert_eq!(ok_v["member"]["wake_mode"], "mute");

        // 3. Absent member with non-empty expected_old_session -> 409 and NO member row.
        let conflict = client
            .post(format!("{base}/api/v2/rooms/{}/members/newbie/bind", room.id))
            .header("x-console-internal", "int-secret")
            .json(&json!({
                "kind": "local",
                "expected_old_session": "ghost",
                "new_session_id": "sess-n1"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(conflict.status(), StatusCode::CONFLICT);
        assert!(store.get_room_member(&room.id, "newbie").unwrap().is_none());

        // 4. Absent member with empty expected_old_session -> atomic join + bind.
        let joined = client
            .post(format!("{base}/api/v2/rooms/{}/members/newbie/bind", room.id))
            .header("x-console-internal", "int-secret")
            .json(&json!({
                "kind": "local",
                "expected_old_session": "",
                "new_session_id": "sess-n1"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(joined.status(), StatusCode::OK);
        let joined_v: Value = joined.json().await.unwrap();
        assert_eq!(joined_v["member"]["active_session_id"], "sess-n1");

        handle.abort();
    }

    #[tokio::test]
    async fn mcp_bind_session_atomic_handover_workspace_resolution_and_guards() {
        let state = make_state(None, Some("int-secret"), Some("ui-secret"));
        let store = state.store.clone();
        let (_ws, room) = store
            .ensure_workspace_and_room("BindWs", r"D:\bind-ws")
            .unwrap();
        // Add a remote peer to verify remote bind rejection.
        store
            .upsert_room_member(&room.id, "gemini", MemberKind::Remote, WakeMode::Auto)
            .unwrap();
        // Add a muted local peer with an empty slot.
        store
            .upsert_room_member(&room.id, "antigravity", MemberKind::Local, WakeMode::Mute)
            .unwrap();

        // 1. Remote member cannot bind a local session slot.
        let remote_res = dispatch_v2_office_call(
            &state,
            "gemini",
            "bind_session",
            json!({ "roomId": room.id, "sessionId": "sess-remote" }),
        )
        .await;
        assert_eq!(remote_res["ok"], false);
        assert_eq!(remote_res["code"], "OFFICE_REMOTE_BIND_FORBIDDEN");

        // 2. Identity override (trying to bind another agent) is rejected.
        let spoof_res = dispatch_v2_office_call(
            &state,
            "antigravity",
            "bind_session",
            json!({ "roomId": room.id, "agentId": "codex", "sessionId": "sess-1" }),
        )
        .await;
        assert_eq!(spoof_res["ok"], false);
        assert_eq!(spoof_res["code"], "OFFICE_IDENTITY_OVERRIDE_FORBIDDEN");

        // 3. First bind by workspace path succeeds, preserves WakeMode::Mute, omits handover_token.
        let first_res = dispatch_v2_office_call(
            &state,
            "antigravity",
            "bind_session",
            json!({ "workspace": r"D:\bind-ws", "sessionId": "sess-old" }),
        )
        .await;
        assert_eq!(first_res["ok"], true, "{first_res}");
        assert_eq!(first_res["roomId"], room.id);
        assert_eq!(first_res["member"]["active_session_id"], "sess-old");
        assert_eq!(first_res["member"]["wake_mode"], "mute");
        assert!(first_res["member"].get("handover_token").is_none());

        // 4. Idempotent re-bind with the exact same sessionId succeeds without expectedOldSession.
        let idem_res = dispatch_v2_office_call(
            &state,
            "antigravity",
            "bind_session",
            json!({ "roomId": room.id, "sessionId": "sess-old" }),
        )
        .await;
        assert_eq!(idem_res["ok"], true, "{idem_res}");
        assert_eq!(idem_res["member"]["active_session_id"], "sess-old");

        // 5. Replacing a different active session without expectedOldSession is rejected (409).
        let hijack_res = dispatch_v2_office_call(
            &state,
            "antigravity",
            "bind_session",
            json!({ "roomId": room.id, "sessionId": "sess-new" }),
        )
        .await;
        assert_eq!(hijack_res["ok"], false);
        assert_eq!(hijack_res["httpStatus"], 409, "{hijack_res}");
        assert_eq!(
            store.get_room_member(&room.id, "antigravity").unwrap().unwrap().active_session_id,
            "sess-old"
        );

        // 6. Explicit expectedOldSession atomically hands over the slot while keeping mute.
        let handover_res = dispatch_v2_office_call(
            &state,
            "antigravity",
            "bind_session",
            json!({
                "roomId": room.id,
                "sessionId": "sess-new",
                "expectedOldSession": "sess-old"
            }),
        )
        .await;
        assert_eq!(handover_res["ok"], true, "{handover_res}");
        assert_eq!(handover_res["member"]["active_session_id"], "sess-new");
        assert_eq!(handover_res["member"]["wake_mode"], "mute");

        // 7. Absent local member can self-join + bind to room_lobby cleanly.
        let lobby_res = dispatch_v2_office_call(
            &state,
            "codex",
            "bind_session",
            json!({ "roomId": LOBBY_ROOM_ID, "sessionId": "sess-codex-lobby" }),
        )
        .await;
        assert_eq!(lobby_res["ok"], true, "{lobby_res}");
        assert_eq!(lobby_res["member"]["active_session_id"], "sess-codex-lobby");
    }

    #[test]
    fn sse_ticket_redaction_masks_query_values() {
        assert_eq!(
            redact_query_ticket("/api/v2/events?ticket=evt_01SECRET&roomId=room_1"),
            "/api/v2/events?ticket=[REDACTED]&roomId=room_1"
        );
        assert_eq!(
            redact_query_ticket("roomId=room_1&TICKET=evt_02SECRET#frag"),
            "roomId=room_1&TICKET=[REDACTED]#frag"
        );
        assert_eq!(
            redact_query_ticket("/api/v2/events?roomId=room_1"),
            "/api/v2/events?roomId=room_1"
        );
        assert!(!redact_query_ticket("/api/v2/events?ticket=evt_03SECRET").contains("evt_03SECRET"));
    }

    #[tokio::test]
    async fn sse_ticket_supports_header_and_remains_single_use() {
        let state = make_state(None, Some("internal-secret"), Some("ui-secret"));
        let (base, handle) = spawn_server(state.clone()).await;

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let preflight = client.request(reqwest::Method::OPTIONS, format!("{base}/api/v2/events"))
            .header("origin", "http://tauri.localhost")
            .header("access-control-request-method", "GET")
            .header("access-control-request-headers", "x-sse-ticket")
            .send().await.unwrap();
        assert_eq!(preflight.status(), reqwest::StatusCode::NO_CONTENT);
        assert!(preflight.headers()["access-control-allow-headers"].to_str().unwrap().to_lowercase().contains("x-sse-ticket"));

        let issue = client.post(format!("{base}/api/v2/events/ticket"))
            .header("x-console-internal", "internal-secret")
            .send().await.unwrap();
        assert_eq!(issue.status(), reqwest::StatusCode::OK);
        assert_eq!(issue.headers()["cache-control"], "no-store");
        let ticket: Value = issue.json().await.unwrap();
        let ticket = ticket["ticket"].as_str().unwrap();
        let mut stream = client.get(format!("{base}/api/v2/events?roomId=room-fixture"))
            .header("origin", "http://tauri.localhost")
            .header("x-sse-ticket", ticket)
            .send().await.unwrap();
        assert_eq!(stream.status(), reqwest::StatusCode::OK);
        assert_eq!(stream.headers()["access-control-allow-origin"], "http://tauri.localhost");
        assert!(stream.headers()["content-type"].to_str().unwrap().starts_with("text/event-stream"));
        state.publish(V2Event::RoomUpdated {
            room_id: "other-fixture".into(), workspace_id: "ws-fixture".into(),
            name: "filtered".into(), archived: false,
        });
        state.publish(V2Event::RoomUpdated {
            room_id: "room-fixture".into(), workspace_id: "ws-fixture".into(),
            name: "fixture-event".into(), archived: false,
        });
        let mut event = String::new();
        tokio::time::timeout(Duration::from_secs(2), async {
            while !event.contains("fixture-event") {
                let bytes = stream.chunk().await.unwrap().unwrap();
                event.push_str(&String::from_utf8_lossy(&bytes));
            }
        }).await.unwrap();
        assert!(event.contains("event: room_updated"));
        assert!(!event.contains("filtered"));
        assert!(!event.contains(ticket));
        drop(stream);

        // Reconnection must obtain a fresh ticket; the former one is consumed.
        let reuse = client.get(format!("{base}/api/v2/events"))
            .header("x-sse-ticket", ticket).send().await.unwrap();
        assert_eq!(reuse.status(), reqwest::StatusCode::UNAUTHORIZED);
        let legacy = state.issue_sse_ticket();
        let legacy_stream = client.get(format!("{base}/api/v2/events?ticket={legacy}"))
            .send().await.unwrap();
        assert_eq!(legacy_stream.status(), reqwest::StatusCode::OK);
        drop(legacy_stream);
        let legacy_reuse = client.get(format!("{base}/api/v2/events?ticket={legacy}"))
            .send().await.unwrap();
        assert_eq!(legacy_reuse.status(), reqwest::StatusCode::UNAUTHORIZED);
        let fresh = state.issue_sse_ticket();
        let reconnected = client.get(format!("{base}/api/v2/events"))
            .header("x-sse-ticket", fresh).send().await.unwrap();
        assert_eq!(reconnected.status(), reqwest::StatusCode::OK);
        drop(reconnected);
        let expired = state.issue_sse_ticket();
        state.sse_tickets.lock().unwrap().insert(expired.clone(), Instant::now());
        let denied = client.get(format!("{base}/api/v2/events"))
            .header("x-sse-ticket", expired).send().await.unwrap();
        assert_eq!(denied.status(), reqwest::StatusCode::UNAUTHORIZED);
        handle.abort();
    }
    #[tokio::test]
    async fn sse_gate_discards_credentials_before_downstream_diagnostics() {
        let state = make_state(None, Some("internal-secret"), Some("ui-secret"));
        let app = Router::new()
            .route("/api/v2/events", get(
                |uri: axum::http::Uri, axum::extract::OriginalUri(original): axum::extract::OriginalUri,
                 headers: HeaderMap| async move {
                    Json(json!({"uri":uri.to_string(),"original":original.to_string(),
                                "hasTicketHeader":headers.contains_key("x-sse-ticket")}))
                }
            ))
            .layer(middleware::from_fn_with_state(state.clone(), v2_guard_middleware));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let ticket = state.issue_sse_ticket();
        let legacy_secret = "fixture-url-secret";
        let response = reqwest::Client::builder().no_proxy().build().unwrap()
            .get(format!("http://{addr}/api/v2/events?ticket={legacy_secret}&%74icket=another-secret&roomId=fixture"))
            .header("x-sse-ticket", &ticket).send().await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let body = response.text().await.unwrap();
        assert!(!body.contains(&ticket));
        assert!(!body.contains(legacy_secret));
        assert!(!body.contains("another-secret"));
        assert!(body.contains("roomId=fixture"));
        assert!(body.contains("\"hasTicketHeader\":false"));
        server.abort();
    }

}
