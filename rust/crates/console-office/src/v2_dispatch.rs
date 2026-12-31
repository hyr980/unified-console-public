//! Office v2 P2-A delivery dispatcher (`v2_dispatch.rs`).
//!
//! Claims pending (`ledgered` / `queued`) deliveries from [`OfficeV2Store`],
//! re-checks live room/message/member state, and dispatches concurrently:
//! - `MemberKind::Local`: resolves a **strictly loopback** (`127.0.0.1` / `localhost` / `[::1]`)
//!   endpoint via [`HostEndpointResolver`] and POSTs [`WakePayloadV2`] to `/console/wake`
//!   with header `x-console-internal`. Timeouts or ambiguous post-connect transport errors
//!   transition directly to [`DeliveryStatus::Unknown`] (never blind-retried).
//! - `MemberKind::Remote`: short-circuits local endpoint resolution and routes through
//!   [`RemoteWakeAdapter`]. [`RemoteDispatchOutcome::Uncertain`] maps directly to
//!   [`DeliveryStatus::Unknown`] to honor `bridge-inflight` zero double-send semantics.

use crate::v2_router::{build_wake_text_v2, AddressBook, WakeTextV2Input};
use crate::v2_store::{
    DeliveryRecord, DeliveryStatus, OfficeV2Store, ReplyPolicy, StoreError, WakeMode,
    HTTP_TIMEOUT_DETAIL_PREFIX, INTERRUPTED_CLAIM_DETAIL, LEGACY_UNVERIFIED_QUEUE_DETAIL, UNSUBMITTED_HANDOVER_RESUMED, UNSUBMITTED_HANDOVER_IN_PROGRESS,
};
use console_shared::store::ControlStore;
use console_shared::wake::{DEFAULT_PUSH_TIMEOUT_MS, OFFICE_PURPOSE, PLUGIN_WAKE_PATH};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::error::Error as StdError;
use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

/// Default maximum number of concurrent outbound wake dispatches per `dispatch_pending` call.
pub const DEFAULT_MAX_CONCURRENT_DISPATCHES: usize = 16;

/// Header used for authenticated loopback delivery to host wake endpoints.
pub const INTERNAL_TOKEN_HEADER: &str = "x-console-internal";

/// Structured Office v2 wake payload POSTed to `/console/wake`.
///
/// Matches the Codex `/console/wake` contract for normal wakes:
/// - carries `purpose: "office"`, `agentId`, and non-empty ASCII-safe IDs
///   (`roomId`, `sessionId`, `msgId`, `deliveryId`)
/// - intentionally omits `urgent` and `steer` fields on normal wakes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WakePayloadV2 {
    pub purpose: String,
    pub agent_id: String,
    pub room_id: String,
    pub msg_id: String,
    pub session_id: String,
    pub delivery_id: String,
    pub event_id: String,
    pub reply_policy: ReplyPolicy,
    pub wake_mode: WakeMode,
    pub text: String,
}

/// Validates that a wake identifier (`roomId`, `sessionId`, `msgId`, `deliveryId`)
/// is non-empty and contains only ASCII-safe identifier characters.
pub fn is_valid_wake_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':' | b'.'))
}

fn validate_wake_payload_ids(payload: &WakePayloadV2) -> Result<(), &'static str> {
    if !is_valid_wake_id(&payload.room_id) {
        return Err("roomId");
    }
    if !is_valid_wake_id(&payload.session_id) {
        return Err("sessionId");
    }
    if !is_valid_wake_id(&payload.msg_id) {
        return Err("msgId");
    }
    if !is_valid_wake_id(&payload.delivery_id) {
        return Err("deliveryId");
    }
    Ok(())
}

/// Summary counters returned by [`V2Dispatcher::dispatch_pending`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DispatchReport {
    pub claimed: usize,
    pub delivered: usize,
    pub accepted: usize,
    pub queued: usize,
    pub offline: usize,
    pub skipped: usize,
    pub failed: usize,
    pub unknown: usize,
}

impl DispatchReport {
    fn record(&mut self, status: DeliveryStatus) {
        match status {
            DeliveryStatus::Delivered => self.delivered += 1,
            DeliveryStatus::Accepted | DeliveryStatus::Ledgered => self.accepted += 1,
            DeliveryStatus::Queued => self.queued += 1,
            DeliveryStatus::Offline => self.offline += 1,
            DeliveryStatus::Skipped => self.skipped += 1,
            DeliveryStatus::Failed => self.failed += 1,
            DeliveryStatus::Unknown => self.unknown += 1,
        }
    }
}

/// Outcome returned by [`RemoteWakeAdapter::dispatch_remote`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemoteDispatchOutcome {
    Delivered(String),
    Accepted(String),
    Queued(String),
    Offline(String),
    Skipped(String),
    Failed(String),
    /// Ambiguous outcome after external submission started; maps directly to
    /// [`DeliveryStatus::Unknown`] to guarantee zero blind retry / double-send.
    Uncertain(String),
}

impl RemoteDispatchOutcome {
    pub fn into_status_and_detail(self) -> (DeliveryStatus, String) {
        match self {
            Self::Delivered(d) => (DeliveryStatus::Delivered, d),
            Self::Accepted(d) => (DeliveryStatus::Accepted, d),
            Self::Queued(d) => {
                let detail = if is_unsubmitted_queue_detail(&d) {
                    format!("remote_queued:{d}")
                } else { d };
                (DeliveryStatus::Queued, detail)
            },
            Self::Offline(d) => (DeliveryStatus::Offline, d),
            Self::Skipped(d) => (DeliveryStatus::Skipped, d),
            Self::Failed(d) => (DeliveryStatus::Failed, d),
            Self::Uncertain(d) => {
                // Reserve timeout eligibility for an actual local HTTP timeout.
                let detail = if d.starts_with(HTTP_TIMEOUT_DETAIL_PREFIX) || d == INTERRUPTED_CLAIM_DETAIL || d == LEGACY_UNVERIFIED_QUEUE_DETAIL {
                    format!("remote_uncertain:{d}")
                } else {
                    d
                };
                (DeliveryStatus::Unknown, detail)
            }
        }
    }
}

/// Resolves a local member's loopback wake endpoint and optional `x-console-internal` token.
pub trait HostEndpointResolver: Send + Sync {
    /// Returns `Some((base_url_or_wake_url, optional_x_console_internal_token))`.
    /// Implementations must validate that the returned host is strictly loopback
    /// (`127.0.0.1`, `localhost`, or `[::1]`).
    fn resolve_loopback_endpoint(
        &self,
        agent_id: &str,
        session_id: &str,
    ) -> Option<(String, Option<String>)>;
}

/// Validates and normalizes a raw host/URL string strictly to a loopback HTTP wake URL.
///
/// Accepts:
/// - `127.0.0.1:PORT`, `localhost:PORT`, `[::1]:PORT`
/// - `http://127.0.0.1:PORT[/console/wake]`, `http://localhost:PORT[/console/wake]`,
///   `http://[::1]:PORT[/console/wake]` (and `https://` for loopback hosts).
///
/// Rejects:
/// - empty strings or missing/zero ports
/// - URLs containing userinfo (`@`), query strings (`?`), or fragments (`#`)
/// - non-loopback hosts/IPs (including `0.0.0.0`, `localhost.evil.com`, `127.0.0.1.evil.com`,
///   private LAN IPs, and public domains).
pub fn normalize_loopback_wake_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }

    let (scheme, rest) = if let Some(s) = trimmed.strip_prefix("http://") {
        ("http", s)
    } else if let Some(s) = trimmed.strip_prefix("https://") {
        ("https", s)
    } else {
        ("http", trimmed)
    };

    if rest.contains('@') || rest.contains('?') || rest.contains('#') || rest.contains('\\') {
        return None;
    }

    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };

    if authority.is_empty() {
        return None;
    }

    let normalized_authority = validate_loopback_authority(authority)?;
    let wake_path = if path.is_empty() {
        PLUGIN_WAKE_PATH
    } else {
        path
    };
    Some(format!("{scheme}://{normalized_authority}{wake_path}"))
}

fn validate_loopback_authority(authority: &str) -> Option<String> {
    if authority.starts_with('[') {
        let socket: SocketAddr = authority.parse().ok()?;
        if !socket.ip().is_loopback() || socket.port() == 0 {
            return None;
        }
        return Some(socket.to_string());
    }

    let (host, port_str) = authority.rsplit_once(':')?;
    let port: u16 = port_str.parse().ok()?;
    if port == 0 {
        return None;
    }

    if host.eq_ignore_ascii_case("localhost") {
        return Some(format!("localhost:{port}"));
    }

    if let Ok(ip) = host.parse::<IpAddr>() {
        if ip.is_loopback() {
            return Some(SocketAddr::new(ip, port).to_string());
        }
    }

    None
}

/// [`HostEndpointResolver`] backed by `ControlStore` (`sessions.json` + `agents.json`).
///
/// Resolution order:
/// 1. Exact `(agent_id, session_id)` entry in `sessions.json` with a valid loopback `host`.
/// 2. Most recently seen (`last_seen_at`) valid loopback entry in `agents.json` `hosts` map.
///
/// Non-loopback endpoints are strictly rejected and skipped.
#[derive(Debug, Clone)]
pub struct ControlStoreResolver {
    store: ControlStore,
    internal_token: Option<String>,
}

impl ControlStoreResolver {
    pub fn new(store: ControlStore) -> Self {
        Self {
            store,
            internal_token: None,
        }
    }

    pub fn from_data_root(data_root: &Path) -> Self {
        Self::new(ControlStore::new(data_root))
    }

    pub fn with_internal_token(mut self, token: impl Into<String>) -> Self {
        let t = token.into();
        let trimmed = t.trim().to_string();
        self.internal_token = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        };
        self
    }
}

impl HostEndpointResolver for ControlStoreResolver {
    fn resolve_loopback_endpoint(
        &self,
        agent_id: &str,
        session_id: &str,
    ) -> Option<(String, Option<String>)> {
        let agent = agent_id.trim();
        let session = session_id.trim();
        if agent.is_empty() {
            return None;
        }

        // 1. Prefer exact (agent_id, session_id) registration in sessions.json.
        if !session.is_empty() {
            let sessions = self.store.load_sessions();
            if let Some(rec) = sessions
                .into_iter()
                .find(|s| s.agent_id == agent && s.session_id == session && !s.host.trim().is_empty())
            {
                if let Some(url) = normalize_loopback_wake_url(&rec.host) {
                    return Some((url, self.internal_token.clone()));
                }
                // Explicitly registered non-loopback host for this session: reject safely.
                return None;
            }
        }

        // 2. Fallback to the most recently seen loopback host in agents.json.
        let agent_rec = self.store.get_agent(agent)?;
        let best_loopback = agent_rec
            .hosts
            .into_iter()
            .filter_map(|(host, meta)| {
                let url = normalize_loopback_wake_url(&host)?;
                Some((meta.last_seen_at, url))
            })
            .max_by(|a, b| a.0.cmp(&b.0))
            .map(|(_, url)| url)?;

        Some((best_loopback, self.internal_token.clone()))
    }
}

/// Adapter for waking `MemberKind::Remote` members (e.g. `DotWakeQueue` / `gemini_bridge`).
///
/// ## Thin wrapper pattern for `DotWakeQueue` / `gemini_bridge` (zero double-send)
///
/// Keep `dot_wake.rs` and `gemini_bridge.rs` untouched and wrap them in a small adapter:
/// ```rust,ignore
/// use console_office::dot_wake::DotWakeQueue;
/// use console_office::v2_dispatch::{RemoteDispatchOutcome, RemoteWakeAdapter};
/// use console_shared::gemini_bridge as gb;
/// use std::path::PathBuf;
///
/// pub struct DotOrGeminiRemoteAdapter {
///     pub dot_wake: DotWakeQueue,
///     pub bridge_root: PathBuf,
/// }
///
/// impl RemoteWakeAdapter for DotOrGeminiRemoteAdapter {
///     fn dispatch_remote(
///         &self,
///         target_agent_id: &str,
///         room_id: &str,
///         msg_id: &str,
///         delivery_id: &str,
///         event_id: &str,
///         wake_text: &str,
///     ) -> RemoteDispatchOutcome {
///         if target_agent_id == "gemini" && gb::bridge_mode(&self.bridge_root) {
///             let Some(runtime) = gb::read_runtime(&self.bridge_root) else {
///                 return RemoteDispatchOutcome::Offline("bridge-runtime-missing".into());
///             };
///             // Persist `bridge-inflight:<epoch>` in your durable state BEFORE calling `gb::request`.
///             // If `bridge-inflight` already exists for a different epoch or target goes offline
///             // after inflight, return `Uncertain` (maps to `DeliveryStatus::Unknown`).
///             return match gb::request(
///                 &runtime,
///                 format!("office-v2:{room_id}:{msg_id}:{delivery_id}"),
///                 "wake",
///                 wake_text.to_string(),
///                 Vec::new(),
///             ) {
///                 gb::Outcome::Sent => RemoteDispatchOutcome::Delivered("bridge-sent".into()),
///                 gb::Outcome::Pending => RemoteDispatchOutcome::Queued("bridge-pending".into()),
///                 gb::Outcome::Busy => RemoteDispatchOutcome::Queued("bridge-busy".into()),
///                 gb::Outcome::Uncertain => {
///                     RemoteDispatchOutcome::Uncertain("bridge-delivery-uncertain".into())
///                 }
///                 gb::Outcome::Offline | gb::Outcome::Unavailable | gb::Outcome::Dropped => {
///                     RemoteDispatchOutcome::Offline("bridge-offline".into())
///                 }
///             };
///         }
///         let queued = self.dot_wake.enqueue(&serde_json::json!({
///             "id": msg_id,
///             "to": [target_agent_id],
///             "eventId": event_id,
///             "roomId": room_id,
///             "deliveryId": delivery_id,
///         }));
///         if queued.get("queued").and_then(|v| v.as_bool()) == Some(true) {
///             RemoteDispatchOutcome::Queued("dot-wake-enqueued".into())
///         } else {
///             let reason = queued.get("reason").and_then(|v| v.as_str()).unwrap_or("skipped");
///             RemoteDispatchOutcome::Skipped(format!("dot-wake:{reason}"))
///         }
///     }
/// }
/// ```
pub trait RemoteWakeAdapter: Send + Sync {
    fn dispatch_remote(
        &self,
        target_agent_id: &str,
        room_id: &str,
        msg_id: &str,
        delivery_id: &str,
        event_id: &str,
        wake_text: &str,
    ) -> RemoteDispatchOutcome;
    /// Optional read-only persisted receipt; no external submission.
    fn read_receipt(&self,_target:&str,_msg_id:&str,_delivery_id:&str)->Option<RemoteDispatchOutcome>{None}
}

/// Production remote adapter: persist the exact v2 reference before any external
/// submission. The existing queue worker owns Gemini bridge and email fallback.
#[derive(Clone)]
pub struct LiveRemoteWakeAdapter {
    root: std::path::PathBuf,
    dot_wake: crate::dot_wake::DotWakeQueue,
    store: Arc<OfficeV2Store>,
}

impl LiveRemoteWakeAdapter {
    pub fn new(
        dot_wake: crate::dot_wake::DotWakeQueue,
        bridge_root: std::path::PathBuf,
        store: Arc<OfficeV2Store>,
    ) -> Self {
        Self { dot_wake, store, root: bridge_root }
    }
}

impl RemoteWakeAdapter for LiveRemoteWakeAdapter {
    fn dispatch_remote(
        &self,
        target_agent_id: &str,
        room_id: &str,
        msg_id: &str,
        delivery_id: &str,
        event_id: &str,
        wake_text: &str,
    ) -> RemoteDispatchOutcome {
        let Some(msg) = self.store.get_message_by_id(msg_id).ok().flatten() else {
            return RemoteDispatchOutcome::Failed("missing-v2-message".into());
        };
        if msg.room_id != room_id || !msg.mentions.iter().any(|m|m==target_agent_id) {
            return RemoteDispatchOutcome::Failed("v2-wake-target-mismatch".into());
        }
        if crate::codex_dot::registered(&self.root, target_agent_id) {
            // A previous fallback already has a durable queue receipt. Never attempt
            // a second transport for the same delivery.
            if let Some(receipt) = self.read_receipt(target_agent_id, msg_id, delivery_id) {
                return receipt;
            }
            let direct = crate::codex_dot::dispatch(&self.root, target_agent_id, delivery_id, wake_text);
            if !crate::codex_dot::mail_fallback_allowed(&direct) {
                return direct;
            }
            // Fall through to the existing, independently configured wake queue.
            // The original message and delivery IDs remain the deduplication keys.
        }
        let Some(seq)=crate::dot_wake::v2_wake_seq(msg.cursor) else {
            return RemoteDispatchOutcome::Failed("v2-wake-cursor-out-of-range".into());
        };
        let synthetic_msg = serde_json::json!({
            "id": msg_id,
            "seq": seq,
            "source": msg.from_agent,
            "specversion": "1.0",
            "type": "chat.message",
            "to": [target_agent_id],
            "roomId": room_id,
            "deliveryId": delivery_id,
            "eventId": event_id,
        });
        let outcome = self.dot_wake.enqueue_v2(&synthetic_msg,crate::dot_wake::V2WakeRef{
            room_id: room_id.to_string(),
            delivery_id: delivery_id.to_string(),
            text: wake_text.to_string(),
            from_session: msg.from_session.clone(),
            reply_policy: msg.reply_policy.as_str().to_string(),
        });
        if outcome.get("queued").and_then(Value::as_bool)==Some(true) {
            return RemoteDispatchOutcome::Queued("remote-queue:pending".into());
        }
        if outcome.get("duplicate").and_then(Value::as_bool)==Some(true) {
            return self.read_receipt(target_agent_id,msg_id,delivery_id)
                .unwrap_or(RemoteDispatchOutcome::Uncertain("remote-queue:missing-receipt".into()));
        }
        let reason=outcome.get("reason").and_then(Value::as_str).unwrap_or("remote-wake-skipped");
        if matches!(reason,"disabled"|"not-addressed-to-target"|"echo"|"confirm-only"|"excluded-source-or-type"|"no-targets-configured") {
            RemoteDispatchOutcome::Skipped(format!("dot-wake:{reason}"))
        } else {RemoteDispatchOutcome::Uncertain(format!("dot-wake:{reason}"))}
    }

    fn read_receipt(&self,target:&str,msg_id:&str,delivery_id:&str)->Option<RemoteDispatchOutcome> {
        // A registered direct target may have a legitimate fallback queue entry.
        // Exact target/message/delivery identity is validated by v2_receipt.
        let item=self.dot_wake.v2_receipt(target,msg_id,delivery_id)?;
        Some(match item.status.as_str() {
            "pending"=>RemoteDispatchOutcome::Queued("remote-queue:pending".into()),
            "sent" if item.last_error=="bridge-sent"=>RemoteDispatchOutcome::Delivered("gemini-bridge:sent".into()),
            // Mail provider accepted the notification, NOT the agent's native turn.
            "sent"=>RemoteDispatchOutcome::Accepted("remote-mail:sent".into()),
            "uncertain"=>RemoteDispatchOutcome::Uncertain("remote-queue:uncertain".into()),
            "skipped"=>RemoteDispatchOutcome::Skipped("remote-queue:skipped".into()),
            _=>RemoteDispatchOutcome::Uncertain("remote-queue:unknown".into()),
        })
    }
}

/// Default no-op remote adapter that logs/records a skip without performing external I/O.
#[derive(Debug, Default, Clone)]
pub struct NoopOrLogRemoteAdapter;

impl RemoteWakeAdapter for NoopOrLogRemoteAdapter {
    fn dispatch_remote(
        &self,
        target_agent_id: &str,
        _room_id: &str,
        _msg_id: &str,
        delivery_id: &str,
        _event_id: &str,
        _wake_text: &str,
    ) -> RemoteDispatchOutcome {
        RemoteDispatchOutcome::Skipped(format!(
            "remote-noop:{target_agent_id}:{delivery_id}"
        ))
    }
}

/// Office v2 delivery dispatcher suitable for sharing as `Arc<V2Dispatcher>` in `v2_http.rs`.
#[derive(Clone)]
pub struct V2Dispatcher {
    store: Arc<OfficeV2Store>,
    address_book: AddressBook,
    host_resolver: Arc<dyn HostEndpointResolver>,
    remote_adapter: Arc<dyn RemoteWakeAdapter>,
    client: reqwest::Client,
    timeout: Duration,
    internal_token: Option<String>,
    max_concurrency: usize,
}

impl V2Dispatcher {
    pub fn new(
        store: Arc<OfficeV2Store>,
        address_book: AddressBook,
        host_resolver: Arc<dyn HostEndpointResolver>,
        remote_adapter: Arc<dyn RemoteWakeAdapter>,
    ) -> Self {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("V2Dispatcher requires a no_proxy/no-redirect HTTP client");

        Self {
            store,
            address_book,
            host_resolver,
            remote_adapter,
            client,
            timeout: Duration::from_millis(DEFAULT_PUSH_TIMEOUT_MS),
            internal_token: None,
            max_concurrency: DEFAULT_MAX_CONCURRENT_DISPATCHES,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_internal_token(mut self, token: impl Into<String>) -> Self {
        let t = token.into();
        let trimmed = t.trim().to_string();
        self.internal_token = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        };
        self
    }

    pub fn store(&self) -> &Arc<OfficeV2Store> {
        &self.store
    }

    /// Claims eligible pending deliveries (`ledgered` / `queued`, strictly excluding terminal
    /// states and `unknown`) and dispatches them concurrently with bounded parallelism.
    pub async fn dispatch_pending(
        &self,
        room_id: Option<&str>,
        worker_id: &str,
        limit: usize,
    ) -> Result<DispatchReport, StoreError> {
        let claimed = self
            .store
            .claim_pending_deliveries(worker_id, room_id, limit)?;
        let mut report = DispatchReport {
            claimed: claimed.len(),
            ..DispatchReport::default()
        };

        if claimed.is_empty() {
            return Ok(report);
        }

        let semaphore = Arc::new(Semaphore::new(self.max_concurrency.max(1)));
        let mut join_set = JoinSet::new();

        for delivery in claimed {
            let dispatcher = self.clone();
            let permit = semaphore.clone().acquire_owned().await;
            join_set.spawn(async move {
                let _permit = permit;
                dispatcher.dispatch_one(delivery).await
            });
        }

        while let Some(joined) = join_set.join_next().await {
            match joined {
                Ok(status) => report.record(status),
                Err(_) => report.unknown += 1,
            }
        }

        Ok(report)
    }

    async fn dispatch_one(&self, delivery: DeliveryRecord) -> DeliveryStatus {
        let (next_status, detail) = self.execute_delivery(&delivery).await;
        self.persist_status(&delivery.delivery_id, next_status, &detail)
    }

    async fn execute_delivery(&self, delivery: &DeliveryRecord) -> (DeliveryStatus, String) {
        let msg = match self.store.get_message_by_id(&delivery.msg_id) {
            Ok(Some(m)) => m,
            Ok(None) => return (DeliveryStatus::Skipped, "message-not-found".to_string()),
            Err(e) => return (DeliveryStatus::Failed, format!("store-error:{e}")),
        };

        let room = match self.store.get_room(&msg.room_id) {
            Ok(Some(r)) => r,
            Ok(None) => return (DeliveryStatus::Skipped, "room-not-found".to_string()),
            Err(e) => return (DeliveryStatus::Failed, format!("store-error:{e}")),
        };

        if room.archived {
            return (DeliveryStatus::Skipped, "room-archived".to_string());
        }

        let member = match self
            .store
            .get_room_member(&room.id, &delivery.agent_id)
        {
            Ok(Some(m)) => m,
            Ok(None) => return (DeliveryStatus::Skipped, "member-not-in-room".to_string()),
            Err(e) => return (DeliveryStatus::Failed, format!("store-error:{e}")),
        };

        if member.wake_mode == WakeMode::Mute {
            return (DeliveryStatus::Skipped, "member-muted".to_string());
        }

        if member.handover_in_progress {
            return (
                DeliveryStatus::Queued,
                UNSUBMITTED_HANDOVER_IN_PROGRESS.to_string(),
            );
        }

        let event_id = format!("office-bridge-{}:{}", room.id, msg.id);
        let wake_text = build_wake_text_v2(&WakeTextV2Input {
            room_name: &room.name,
            room_id: &room.id,
            msg_id: &msg.id,
            from: &msg.from_agent,
            from_session: &msg.from_session,
            to: &msg.mentions,
            reply_policy: msg.reply_policy,
            address_book: &self.address_book,
            fallback_boss_label: None,
        });

        match member.kind {
            crate::v2_store::MemberKind::Remote => {
                // Short-circuit local endpoint resolution completely for remote members.
                let adapter = self.remote_adapter.clone();
                let target_agent_id = delivery.agent_id.clone();
                let room_id = room.id.clone();
                let msg_id = msg.id.clone();
                let delivery_id = delivery.delivery_id.clone();
                let ev = event_id.clone();
                let text = wake_text.clone();
                let joined = tokio::task::spawn_blocking(move || {
                    adapter.dispatch_remote(
                        &target_agent_id,
                        &room_id,
                        &msg_id,
                        &delivery_id,
                        &ev,
                        &text,
                    )
                })
                .await;
                match joined {
                    Ok(outcome) => outcome.into_status_and_detail(),
                    Err(e) => (
                        DeliveryStatus::Unknown,
                        format!("remote-adapter-join-error:{e}"),
                    ),
                }
            }
            crate::v2_store::MemberKind::Local => {
                let target_session = delivery.target_session_snapshot.trim();
                let Some((raw_endpoint, resolved_token)) = self
                    .host_resolver
                    .resolve_loopback_endpoint(&delivery.agent_id, target_session)
                else {
                    return (
                        DeliveryStatus::Offline,
                        "loopback-endpoint-unavailable".to_string(),
                    );
                };

                // Defense-in-depth: never POST to a non-loopback endpoint even if a custom
                // resolver returns one.
                let Some(wake_url) = normalize_loopback_wake_url(&raw_endpoint) else {
                    return (
                        DeliveryStatus::Failed,
                        "non-loopback-endpoint-rejected".to_string(),
                    );
                };

                let payload = WakePayloadV2 {
                    purpose: OFFICE_PURPOSE.to_string(),
                    agent_id: delivery.agent_id.clone(),
                    room_id: room.id,
                    msg_id: msg.id,
                    session_id: target_session.to_string(),
                    delivery_id: delivery.delivery_id.clone(),
                    event_id,
                    reply_policy: msg.reply_policy,
                    wake_mode: member.wake_mode,
                    text: wake_text,
                };

                if let Err(bad_field) = validate_wake_payload_ids(&payload) {
                    return (
                        DeliveryStatus::Skipped,
                        format!("skipped_invalid_wake_id:{bad_field}"),
                    );
                }

                let token = resolved_token
                    .as_deref()
                    .or(self.internal_token.as_deref())
                    .unwrap_or("");

                self.post_local_wake(&wake_url, token, &payload).await
            }
        }
    }

    async fn post_local_wake(
        &self,
        wake_url: &str,
        internal_token: &str,
        payload: &WakePayloadV2,
    ) -> (DeliveryStatus, String) {
        let mut req = self
            .client
            .post(wake_url)
            .timeout(self.timeout)
            .json(payload);
        if !internal_token.is_empty() {
            req = req.header(INTERNAL_TOKEN_HEADER, internal_token);
        }

        let resp = match req.send().await {
            Ok(r) => r,
            Err(err) => {
                if err.is_timeout() {
                    return (DeliveryStatus::Unknown, format!("{HTTP_TIMEOUT_DETAIL_PREFIX}{err}"));
                }
                if is_connection_refused(&err) {
                    return (DeliveryStatus::Offline, format!("connection-refused:{err}"));
                }
                // Any other transport error after request start is ambiguous -> never blind-retry.
                return (
                    DeliveryStatus::Unknown,
                    format!("ambiguous-transport-error:{err}"),
                );
            }
        };

        let status = resp.status();
        let body_text = match resp.text().await {
            Ok(t) => t,
            Err(err) => {
                if err.is_timeout() {
                    return (DeliveryStatus::Unknown, format!("{HTTP_TIMEOUT_DETAIL_PREFIX}{err}"));
                }
                return (
                    DeliveryStatus::Unknown,
                    format!("response-read-error:{}:{}", status.as_u16(), err),
                );
            }
        };

        let parsed: Option<Value> = if body_text.trim().is_empty() {
            None
        } else {
            serde_json::from_str(&body_text).ok()
        };

        if let Some(val) = parsed.as_ref() {
            // Strict target identity check on structured host receipts.
            if let Some(resp_sid) = val.get("sessionId").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                if resp_sid != payload.session_id {
                    return (
                        DeliveryStatus::Unknown,
                        format!("receipt-session-mismatch:{resp_sid}!={}", payload.session_id),
                    );
                }
            }
            if let Some(resp_dlv) = val.get("deliveryId").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                if resp_dlv != payload.delivery_id {
                    return (
                        DeliveryStatus::Unknown,
                        format!("receipt-delivery-mismatch:{resp_dlv}!={}", payload.delivery_id),
                    );
                }
            }
            if let Some(raw_ds) = val.get("deliveryStatus").and_then(Value::as_str) {
                if let Some(mapped) = DeliveryStatus::parse(raw_ds) {
                    let raw_detail = val
                        .get("detail")
                        .or_else(|| val.get("reason"))
                        .or_else(|| val.get("error"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let mut evidence_parts: Vec<String> = Vec::new();
                    for (k, label) in [
                        ("queueId", "queueId"),
                        ("turnId", "turnId"),
                        ("itemId", "itemId"),
                        ("code", "code"),
                    ] {
                        if let Some(v) = val.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                            evidence_parts.push(format!("{label}={v}"));
                        } else if let Some(n) = val.get(k).and_then(Value::as_i64) {
                            evidence_parts.push(format!("{label}={n}"));
                        }
                    }
                    let base_detail = raw_detail
                        .map(String::from)
                        .unwrap_or_else(|| format!("http-{}", status.as_u16()));
                    let with_ev = if evidence_parts.is_empty() {
                        base_detail
                    } else {
                        format!("{base_detail} [{}]", evidence_parts.join(","))
                    };
                    // Distinguish host HTTP `accepted` from local worker claim (`claimed:<worker_id>`).
                    let detail = if mapped == DeliveryStatus::Accepted {
                        format!("host_accepted:{with_ev}")
                    } else if mapped == DeliveryStatus::Queued && is_unsubmitted_queue_detail(&with_ev) {
                        // A host acknowledgement cannot be treated as a never-submitted
                        // handover queue entry by the periodic recovery dispatcher.
                        format!("host_queued:{with_ev}")
                    } else if mapped == DeliveryStatus::Unknown
                        && (with_ev.starts_with(HTTP_TIMEOUT_DETAIL_PREFIX) || with_ev == INTERRUPTED_CLAIM_DETAIL || with_ev == LEGACY_UNVERIFIED_QUEUE_DETAIL)
                    {
                        // A host-provided detail cannot mint timeout eligibility.
                        format!("host_unknown:{with_ev}")
                    } else {
                        with_ev
                    };
                    return (mapped, detail);
                }
            }
        }

        if status.is_success() {
            if let Some(val) = parsed.as_ref() {
                if val.get("ok").and_then(Value::as_bool) == Some(true) {
                    // Never promote unstructured `ok:true` without `deliveryStatus` to `Delivered`.
                    return (
                        DeliveryStatus::Accepted,
                        format!("host_accepted:http-{}-unstructured-ok", status.as_u16()),
                    );
                }
                if val.get("ok").and_then(Value::as_bool) == Some(false) {
                    let err_msg = val
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("ok-false");
                    return (DeliveryStatus::Failed, format!("rejected:{err_msg}"));
                }
            }
            return (
                DeliveryStatus::Unknown,
                format!("http-{}-missing-delivery-status", status.as_u16()),
            );
        }

        if status.is_server_error() {
            return (
                DeliveryStatus::Unknown,
                format!("http-server-error-{}", status.as_u16()),
            );
        }

        (
            DeliveryStatus::Failed,
            format!("http-client-error-{}", status.as_u16()),
        )
    }

    /// Read-only status recheck for an in-flight (`accepted` / `queued`) local delivery.
    /// An unknown caused by a local HTTP timeout can also be checked, but only
    /// matching positive native item/turn evidence may promote it to delivered.
    ///
    /// Queries `GET <loopback>/console/wake/receipt?deliveryId=<id>` without ever
    /// re-issuing a `POST /wake` (zero double-delivery risk).
    pub async fn recheck_delivery(
        &self,
        delivery_id: &str,
    ) -> Result<Option<(DeliveryRecord, bool)>, StoreError> {
        let Some(delivery) = self.store.get_delivery_by_id(delivery_id)? else {
            return Ok(None);
        };
        let timeout_room = if delivery.is_http_timeout_unknown() {
            let Some(room) = self.store.timeout_receipt_room(&delivery)? else {
                return Ok(Some((delivery, false)));
            };
            Some(room)
        } else {
            if !matches!(delivery.status, DeliveryStatus::Accepted | DeliveryStatus::Queued) {
                return Ok(Some((delivery, false)));
            }
            None
        };
        if delivery.driver=="remote-wake" && matches!(delivery.status,DeliveryStatus::Queued|DeliveryStatus::Accepted) {
            let Some(outcome)=self.remote_adapter.read_receipt(&delivery.agent_id,&delivery.msg_id,&delivery.delivery_id) else {
                return Ok(Some((delivery,false)));
            };
            let (status,detail)=outcome.into_status_and_detail();
            let changed=if status!=delivery.status {
                self.store.update_delivery_status_by_id(&delivery.delivery_id,status,&detail).unwrap_or(false)
            } else {false};
            let latest=self.store.get_delivery_by_id(&delivery.delivery_id)?.unwrap_or(delivery);
            return Ok(Some((latest,changed)));
        }
        let target_session = delivery.target_session_snapshot.trim();
        if target_session.is_empty() {
            return Ok(Some((delivery, false)));
        }
        let Some((raw_endpoint, resolved_token)) = self
            .host_resolver
            .resolve_loopback_endpoint(&delivery.agent_id, target_session)
        else {
            return Ok(Some((delivery, false)));
        };
        let Some(receipt_url) =
            normalize_loopback_receipt_url(&raw_endpoint, &delivery.delivery_id)
        else {
            return Ok(Some((delivery, false)));
        };
        let token = resolved_token
            .as_deref()
            .or(self.internal_token.as_deref())
            .unwrap_or("");
        if timeout_room.is_some() && token.trim().is_empty() {
            // The exceptional terminal-state promotion requires an authenticated
            // local host query. Lack of a token is not evidence of delivery.
            return Ok(Some((delivery, false)));
        }
        let mut req = self.client.get(&receipt_url).timeout(self.timeout);
        if !token.is_empty() {
            req = req.header(INTERNAL_TOKEN_HEADER, token);
        }
        let Ok(resp) = req.send().await else {
            return Ok(Some((delivery, false)));
        };
        if !resp.status().is_success() {
            return Ok(Some((delivery, false)));
        }
        let Ok(val) = resp.json::<Value>().await else {
            return Ok(Some((delivery, false)));
        };
        if val.get("found").and_then(Value::as_bool) != Some(true) {
            return Ok(Some((delivery, false)));
        }
        if let Some(room) = timeout_room {
            let changed = match timeout_receipt_detail(&val, &delivery, &room) {
                Some(detail) => self.store.promote_timeout_receipt(&delivery, &detail)?,
                None => false,
            };
            let latest = self.store.get_delivery_by_id(&delivery.delivery_id)?.unwrap_or(delivery);
            return Ok(Some((latest, changed)));
        }
        // Require explicit, matching `sessionId` (or `threadId`) AND `deliveryId` in receipt response.
        let Some(resp_sid) = val
            .get("sessionId")
            .or_else(|| val.get("threadId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(Some((delivery, false)));
        };
        if resp_sid != target_session {
            return Ok(Some((delivery, false)));
        }
        let Some(resp_dlv) = val
            .get("deliveryId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(Some((delivery, false)));
        };
        if resp_dlv != delivery.delivery_id {
            return Ok(Some((delivery, false)));
        }
        let Some(mapped) = val
            .get("deliveryStatus")
            .and_then(Value::as_str)
            .and_then(DeliveryStatus::parse)
        else {
            return Ok(Some((delivery, false)));
        };
        if mapped == delivery.status {
            return Ok(Some((delivery, false)));
        }
        let detail = val
            .get("detail")
            .or_else(|| val.get("reason"))
            .and_then(Value::as_str)
            .map(|s| format!("recheck:{s}"))
            .unwrap_or_else(|| format!("recheck:{}", mapped.as_str()));
        let changed = self
            .store
            .update_delivery_status_by_id(&delivery.delivery_id, mapped, &detail)
            .unwrap_or(false);
        let latest = self
            .store
            .get_delivery_by_id(&delivery.delivery_id)?
            .unwrap_or(delivery);
        Ok(Some((latest, changed)))
    }

    /// Startup/poll recovery only reads receipts. Never posts another wake for
    /// an accepted, previously claimed, uncertain or already queued delivery.
    /// The local receipt must include exact IDs and native item/turn evidence.
    pub(crate) async fn recover_receipt(
        &self, delivery: &DeliveryRecord,
    ) -> Result<Option<DeliveryRecord>, StoreError> {
        let Some(room) = self.store.recovery_receipt_room(delivery)? else {
            return Ok(None);
        };
        let (status, detail) = if delivery.driver == "remote-wake" {
            // This adapter reads the existing queue by all three exact identities.
            let Some(receipt) = self.remote_adapter.read_receipt(
                &delivery.agent_id, &delivery.msg_id, &delivery.delivery_id,
            ) else { return Ok(None); };
            receipt.into_status_and_detail()
        } else {
            let Some((raw_endpoint, resolved_token)) = self.host_resolver
                .resolve_loopback_endpoint(&delivery.agent_id, &delivery.target_session_snapshot)
            else { return Ok(None); };
            let Some(url) = normalize_loopback_receipt_url(&raw_endpoint, &delivery.delivery_id)
            else { return Ok(None); };
            let token = resolved_token.as_deref().or(self.internal_token.as_deref())
                .filter(|s| !s.trim().is_empty());
            let Some(token) = token else { return Ok(None); };
            let Ok(resp) = self.client.get(url).timeout(self.timeout)
                .header(INTERNAL_TOKEN_HEADER, token).send().await
            else { return Ok(None); };
            if !resp.status().is_success() { return Ok(None); }
            let Ok(val) = resp.json::<Value>().await else { return Ok(None); };
            let Some(detail) = timeout_receipt_detail(&val, delivery, &room)
            else { return Ok(None); };
            (DeliveryStatus::Delivered, detail.replacen("timeout-delivered", "recovery-delivered", 1))
        };
        if !self.store.apply_recovery_receipt(delivery, status, &detail)? {
            return Ok(None);
        }
        self.store.get_delivery_by_id(&delivery.delivery_id)
    }

    fn persist_status(
        &self,
        delivery_id: &str,
        next_status: DeliveryStatus,
        detail: &str,
    ) -> DeliveryStatus {
        match self
            .store
            .update_delivery_status_by_id(delivery_id, next_status, detail)
        {
            Ok(_) => next_status,
            Err(StoreError::InvalidStatusTransition { from, .. }) => from,
            Err(e) => {
                eprintln!("[v2_dispatch] persist_status 失败 (delivery_id={delivery_id}, next={next_status:?}): {e}");
                self.store.get_delivery_by_id(delivery_id).ok().flatten().map(|d| d.status).unwrap_or(DeliveryStatus::Unknown)
            }
        }
    }
}

// The terminal-state exception is deliberately stricter than ordinary
// in-flight status rechecks. Compare exact IDs (no normalization/aliases).
// A status label, queueId, or unstructured success alone is not evidence of
// receipt. Preserve only bounded, validated native evidence in local detail.
fn timeout_receipt_detail(val: &Value, delivery: &DeliveryRecord, room: &str) -> Option<String> {
    if val.get("ok").and_then(Value::as_bool) != Some(true)
        || val.get("found").and_then(Value::as_bool) != Some(true)
        || val.get("deliveryStatus").and_then(Value::as_str) != Some("delivered")
        || val.get("sessionId").and_then(Value::as_str) != Some(delivery.target_session_snapshot.as_str())
        || val.get("deliveryId").and_then(Value::as_str) != Some(delivery.delivery_id.as_str())
    {
        return None;
    }
    // If a host supplies additional identity fields, they must agree as well.
    for (key, expected) in [
        ("threadId", delivery.target_session_snapshot.as_str()),
        ("msgId", delivery.msg_id.as_str()),
        ("roomId", room),
    ] {
        if let Some(actual) = val.get(key) {
            if actual.as_str() != Some(expected) {
                return None;
            }
        }
    }
    let evidence: Vec<String> = ["itemId", "turnId"].iter().filter_map(|key| {
        let id = val.get(*key)?.as_str()?;
        is_valid_wake_id(id).then(|| format!("{key}={id}"))
    }).collect();
    if evidence.is_empty() {
        return None;
    }
    Some(format!("recheck:timeout-delivered [{}]", evidence.join(",")))
}

fn normalize_loopback_receipt_url(raw: &str, delivery_id: &str) -> Option<String> {
    let wake_url = normalize_loopback_wake_url(raw)?;
    let parsed = reqwest::Url::parse(&wake_url).ok()?;
    let host = parsed.host_str()?;
    let port = parsed.port_or_known_default()?;
    if !is_valid_wake_id(delivery_id) {
        return None;
    }
    Some(format!(
        "http://{host}:{port}/console/wake/receipt?deliveryId={delivery_id}"
    ))
}

fn is_unsubmitted_queue_detail(detail: &str) -> bool {
    matches!(detail, "" | "handover_resumed" | "handover_in_progress" | "skipped_handover_in_progress" | UNSUBMITTED_HANDOVER_RESUMED | UNSUBMITTED_HANDOVER_IN_PROGRESS)
}

fn is_connection_refused(err: &reqwest::Error) -> bool {
    if !err.is_connect() {
        return false;
    }
    let mut source: Option<&(dyn StdError + 'static)> = err.source();
    while let Some(s) = source {
        if let Some(io_err) = s.downcast_ref::<std::io::Error>() {
            if io_err.kind() == ErrorKind::ConnectionRefused {
                return true;
            }
        }
        source = s.source();
    }
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("connection refused") || msg.contains("os error 10061") || msg.contains("econnrefused")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ulid::new_msg_id;
    use crate::v2_router::classify_member_kind;
    use crate::v2_store::{MemberKind, NewDeliveryIntent, NewMessageInput};
    use axum::{extract::{Query, State}, http::HeaderMap, routing::{get, post}, Json, Router};
    use console_shared::store::ControlStore;
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use tokio::net::TcpListener;

    struct StaticResolver {
        map: HashMap<(String, String), (String, Option<String>)>,
        calls: AtomicUsize,
    }

    impl StaticResolver {
        fn new(map: HashMap<(String, String), (String, Option<String>)>) -> Self {
            Self {
                map,
                calls: AtomicUsize::new(0),
            }
        }

        fn call_count(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl HostEndpointResolver for StaticResolver {
        fn resolve_loopback_endpoint(
            &self,
            agent_id: &str,
            session_id: &str,
        ) -> Option<(String, Option<String>)> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.map
                .get(&(agent_id.to_string(), session_id.to_string()))
                .cloned()
        }
    }

    struct MockRemoteAdapter {
        outcome: RemoteDispatchOutcome,
        calls: AtomicUsize,
        last_wake_text: Mutex<Option<String>>,
    }

    impl MockRemoteAdapter {
        fn new(outcome: RemoteDispatchOutcome) -> Self {
            Self {
                outcome,
                calls: AtomicUsize::new(0),
                last_wake_text: Mutex::new(None),
            }
        }

        fn call_count(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl RemoteWakeAdapter for MockRemoteAdapter {
        fn dispatch_remote(
            &self,
            _target_agent_id: &str,
            _room_id: &str,
            _msg_id: &str,
            _delivery_id: &str,
            _event_id: &str,
            wake_text: &str,
        ) -> RemoteDispatchOutcome {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.last_wake_text.lock().unwrap() = Some(wake_text.to_string());
            self.outcome.clone()
        }
    }

    #[derive(Clone)]
    struct MockHostState {
        status_to_return: String,
        delay: Duration,
        hits: Arc<AtomicUsize>,
        received: Arc<Mutex<Vec<(Option<String>, WakePayloadV2)>>>,
    }

    async fn spawn_mock_host(
        status_to_return: &str,
        delay: Duration,
    ) -> (String, Arc<AtomicUsize>, Arc<Mutex<Vec<(Option<String>, WakePayloadV2)>>>) {
        let hits = Arc::new(AtomicUsize::new(0));
        let received = Arc::new(Mutex::new(Vec::new()));
        let state = MockHostState {
            status_to_return: status_to_return.to_string(),
            delay,
            hits: hits.clone(),
            received: received.clone(),
        };

        let app = Router::new()
            .route(
                PLUGIN_WAKE_PATH,
                post(
                    |State(st): State<MockHostState>,
                     headers: HeaderMap,
                     Json(payload): Json<WakePayloadV2>| async move {
                        st.hits.fetch_add(1, Ordering::SeqCst);
                        let tok = headers
                            .get(INTERNAL_TOKEN_HEADER)
                            .and_then(|v| v.to_str().ok())
                            .map(String::from);
                        st.received.lock().unwrap().push((tok, payload));
                        if !st.delay.is_zero() {
                            tokio::time::sleep(st.delay).await;
                        }
                        Json(json!({
                            "ok": true,
                            "deliveryStatus": st.status_to_return,
                            "detail": format!("mock-{}", st.status_to_return)
                        }))
                    },
                ),
            )
            .with_state(state);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        (format!("http://{addr}"), hits, received)
    }

    #[derive(Clone, Default)]
    struct TimeoutReceiptHost {
        posts: Arc<AtomicUsize>,
        gets: Arc<AtomicUsize>,
        receipt: Arc<Mutex<Value>>,
        block_get: Arc<std::sync::atomic::AtomicBool>,
        get_started: Arc<tokio::sync::Notify>,
        release_get: Arc<tokio::sync::Notify>,
    }

    async fn spawn_timeout_receipt_host() -> (String, TimeoutReceiptHost) {
        let state = TimeoutReceiptHost::default();
        let app = Router::new()
            .route(PLUGIN_WAKE_PATH, post(|State(st): State<TimeoutReceiptHost>| async move {
                st.posts.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(500)).await;
                Json(json!({"ok": true, "deliveryStatus": "accepted"}))
            }))
            .route("/console/wake/receipt", get(
                |State(st): State<TimeoutReceiptHost>, headers: HeaderMap,
                 Query(query): Query<HashMap<String, String>>| async move {
                    st.gets.fetch_add(1, Ordering::SeqCst);
                    let receipt = st.receipt.lock().unwrap().clone();
                    if headers.get(INTERNAL_TOKEN_HEADER).and_then(|v| v.to_str().ok()) != Some("receipt-token")
                        || query.get("deliveryId").map(String::as_str) != receipt.get("requested").and_then(Value::as_str)
                    {
                        return Json(json!({"ok": false, "found": false}));
                    }
                    if st.block_get.load(Ordering::SeqCst) {
                        st.get_started.notify_one();
                        st.release_get.notified().await;
                    }
                    Json(receipt)
                }
            ))
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), state)
    }

    fn setup_room_with_message(
        store: &OfficeV2Store,
        ws_path: &str,
        from_agent: &str,
        members: &[(&str, MemberKind, &str)],
        targets: &[(&str, &str, &str)],
    ) -> (String, String, Vec<DeliveryRecord>) {
        let (_ws, room) = store
            .ensure_workspace_and_room("Test Room", ws_path)
            .unwrap();
        store
            .upsert_room_member(&room.id, from_agent, MemberKind::Local, WakeMode::Auto)
            .unwrap();
        let _ = store.claim_or_handover_session(&room.id, from_agent, MemberKind::Local, "sess-sender", false, true);
        for &(agent_id, kind, session_id) in members {
            store
                .upsert_room_member(&room.id, agent_id, kind, WakeMode::Auto)
                .unwrap();
            if !session_id.is_empty() {
                let _ = store.claim_or_handover_session(&room.id, agent_id, kind, session_id, false, true);
            }
        }
        let msg_input = NewMessageInput {
            id: None,
            request_id: String::new(),
            room_id: room.id.clone(),
            from_agent: from_agent.to_string(),
            from_session: "sess-sender".to_string(),
            mentions: targets.iter().map(|(a, _, _)| a.to_string()).collect(),
            reply_to: String::new(),
            reply_policy: ReplyPolicy::Needed,
            body: "hello v2 dispatch".to_string(),
            attachments: Vec::new(),
        };
        let intents: Vec<NewDeliveryIntent> = targets
            .iter()
            .map(|&(agent_id, session_snapshot, driver)| NewDeliveryIntent {
                agent_id: agent_id.to_string(),
                delivery_id: format!("dlv_{}", new_msg_id()),
                target_session_snapshot: session_snapshot.to_string(),
                driver: driver.to_string(),
                status: DeliveryStatus::Ledgered,
                detail: String::new(),
            })
            .collect();
        let (msg, deliveries) = store
            .insert_message_with_deliveries(&msg_input, &intents)
            .unwrap();
        (room.id, msg.id, deliveries)
    }

    #[tokio::test]
    async fn registered_dot_offline_and_rejected_fall_back_once_but_unknown_does_not() {
        // No actual mail or external Dot requests: only loopback and temporary queue.
        for (case, response, expect_queue) in [
            ("offline", None, true),
            ("unprocessable", Some("post-http-422;read-receipt-not-found"), true),
            ("ambiguous", Some("post-transport-error;read-receipt-not-found"), false),
            ("accepted", Some("post-confirmed"), false),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().to_owned();
            let office = root.join("office");
            let dir = root.join("control/codex-dots");
            std::fs::create_dir_all(&office).unwrap();
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("dot.json"), r#"{"host":"test"}"#).unwrap();
            std::fs::write(office.join("dot-wake-config.json"),
                r#"{"enabled":true,"targets":[{"id":"dot","to":"test@example.invalid"}]}"#).unwrap();
            let hits = Arc::new(AtomicUsize::new(0));
            let mut server = None;
            if let Some(detail) = response {
                let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let port = socket.local_addr().unwrap().port();
                let updated = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                    .unwrap().as_millis();
                std::fs::write(dir.join("test.listener"), json!({
                    "port":port,"key":"a".repeat(64),"updated":updated
                }).to_string()).unwrap();
                let hits = hits.clone();
                let app = Router::new().route("/console/dot/wake", post(move || {
                    let hits = hits.clone();
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        Json(json!({"status":if detail=="post-confirmed" {"accepted"} else {"unknown"},"detail":detail}))
                    }
                }));
                server = Some(tokio::spawn(async move { axum::serve(socket, app).await.unwrap(); }));
            }
            let store = Arc::new(OfficeV2Store::open_in_memory().unwrap());
            let (room,msg,deliveries) = setup_room_with_message(&store, r"D:\wsallback", "sender",
                &[("dot", MemberKind::Remote, "")], &[("dot", "", "remote")]);
            let delivery = deliveries[0].delivery_id.clone();
            let queue = crate::dot_wake::DotWakeQueue::new_with_root(office,root.clone());
            let adapter = Arc::new(LiveRemoteWakeAdapter::new(queue,root,store));
            let (out, receipt, again) = tokio::task::spawn_blocking(move || {
                let out=adapter.dispatch_remote("dot",&room,&msg,&delivery,"event","fixture wake");
                let receipt=adapter.read_receipt("dot",&msg,&delivery);
                let again=if expect_queue {
                    Some(adapter.dispatch_remote("dot",&room,&msg,&delivery,"event","fixture wake"))
                } else { None };
                (out,receipt,again)
            }).await.unwrap();
            if expect_queue {
                assert!(matches!(out,RemoteDispatchOutcome::Queued(_)), "{case}: {out:?}");
                assert!(matches!(receipt,Some(RemoteDispatchOutcome::Queued(_))), "{case}: {receipt:?}");
                assert!(matches!(again,Some(RemoteDispatchOutcome::Queued(_))), "{case}: {again:?}");
            } else if case=="accepted" {
                assert!(matches!(out,RemoteDispatchOutcome::Accepted(_)));
                assert!(receipt.is_none());
            } else {
                assert!(matches!(out,RemoteDispatchOutcome::Uncertain(_)));
                assert!(receipt.is_none());
            }
            assert_eq!(hits.load(Ordering::SeqCst), usize::from(response.is_some()), "{case}");
            if let Some(server)=server { server.abort(); }
        }
    }

    #[tokio::test]
    async fn dual_concurrent_sessions_dispatch_to_respective_loopback_ports() {
        let (url_a, _hits_a, recv_a) = spawn_mock_host("delivered", Duration::ZERO).await;
        let (url_b, _hits_b, recv_b) = spawn_mock_host("delivered", Duration::ZERO).await;

        let store = Arc::new(OfficeV2Store::open_in_memory().unwrap());
        let (room_id, msg_id, deliveries) = setup_room_with_message(
            &store,
            "D:\\ws\\dual",
            "boss",
            &[
                ("agent_a", MemberKind::Local, "sess-a"),
                ("agent_b", MemberKind::Local, "sess-b"),
            ],
            &[
                ("agent_a", "sess-a", "plugin-http"),
                ("agent_b", "sess-b", "plugin-http"),
            ],
        );

        let mut map = HashMap::new();
        map.insert(
            ("agent_a".to_string(), "sess-a".to_string()),
            (url_a, Some("tok-a".to_string())),
        );
        map.insert(
            ("agent_b".to_string(), "sess-b".to_string()),
            (url_b, Some("tok-b".to_string())),
        );

        let address_book = AddressBook::from_json(&json!({ "term": "老大" }));
        let dispatcher = V2Dispatcher::new(
            store.clone(),
            address_book,
            Arc::new(StaticResolver::new(map)),
            Arc::new(NoopOrLogRemoteAdapter),
        );

        let report = dispatcher
            .dispatch_pending(Some(&room_id), "worker-1", 10)
            .await
            .unwrap();
        assert_eq!(report.claimed, 2);
        assert_eq!(report.delivered, 2);

        let got_a = recv_a.lock().unwrap();
        assert_eq!(got_a.len(), 1);
        assert_eq!(got_a[0].0.as_deref(), Some("tok-a"));
        assert_eq!(got_a[0].1.purpose, "office");
        assert_eq!(got_a[0].1.session_id, "sess-a");
        assert_eq!(got_a[0].1.room_id, room_id);
        assert_eq!(got_a[0].1.msg_id, msg_id);
        assert!(got_a[0].1.text.contains("from=老大"));
        assert!(!got_a[0].1.text.contains("from=boss"));

        let got_b = recv_b.lock().unwrap();
        assert_eq!(got_b.len(), 1);
        assert_eq!(got_b[0].0.as_deref(), Some("tok-b"));
        assert_eq!(got_b[0].1.session_id, "sess-b");

        let persisted = store.list_deliveries_for_message(&msg_id).unwrap();
        assert_eq!(persisted.len(), deliveries.len());
        assert!(persisted.iter().all(|d| d.status == DeliveryStatus::Delivered));
    }

    #[tokio::test]
    async fn all_eight_statuses_and_terminal_protection() {
        let store = Arc::new(OfficeV2Store::open_in_memory().unwrap());
        let (_room_id, msg_id, deliveries) = setup_room_with_message(
            &store,
            "D:\\ws\\statuses",
            "sender",
            &[
                ("a_delivered", MemberKind::Local, "s1"),
                ("a_accepted", MemberKind::Local, "s2"),
                ("a_queued", MemberKind::Local, "s3"),
                ("a_offline", MemberKind::Local, "s4"),
                ("a_skipped", MemberKind::Local, "s5"),
                ("a_unknown", MemberKind::Local, "s6"),
                ("a_failed", MemberKind::Local, "s7"),
            ],
            &[
                ("a_delivered", "s1", "plugin-http"),
                ("a_accepted", "s2", "plugin-http"),
                ("a_queued", "s3", "plugin-http"),
                ("a_offline", "s4", "plugin-http"),
                ("a_skipped", "s5", "plugin-http"),
                ("a_unknown", "s6", "plugin-http"),
                ("a_failed", "s7", "plugin-http"),
            ],
        );

        let by_agent: HashMap<String, String> = deliveries
            .into_iter()
            .map(|d| (d.agent_id, d.delivery_id))
            .collect();

        // Starts at `ledgered`.
        let initial = store.list_deliveries_for_message(&msg_id).unwrap();
        assert!(initial.iter().all(|d| d.status == DeliveryStatus::Ledgered));

        // Transition each to its target status.
        assert!(store
            .update_delivery_status_by_id(&by_agent["a_accepted"], DeliveryStatus::Accepted, "ok")
            .unwrap());
        assert!(store
            .update_delivery_status_by_id(&by_agent["a_queued"], DeliveryStatus::Queued, "ok")
            .unwrap());
        assert!(store
            .update_delivery_status_by_id(&by_agent["a_offline"], DeliveryStatus::Offline, "ok")
            .unwrap());
        assert!(store
            .update_delivery_status_by_id(&by_agent["a_delivered"], DeliveryStatus::Delivered, "ok")
            .unwrap());
        assert!(store
            .update_delivery_status_by_id(&by_agent["a_skipped"], DeliveryStatus::Skipped, "ok")
            .unwrap());
        assert!(store
            .update_delivery_status_by_id(&by_agent["a_unknown"], DeliveryStatus::Unknown, "ok")
            .unwrap());
        assert!(store
            .update_delivery_status_by_id(&by_agent["a_failed"], DeliveryStatus::Failed, "ok")
            .unwrap());

        // Late receipt must never override terminal states (`delivered`, `skipped`, `unknown`, `failed`).
        for terminal in ["a_delivered", "a_skipped", "a_unknown", "a_failed"] {
            let err = store
                .update_delivery_status_by_id(
                    &by_agent[terminal],
                    DeliveryStatus::Queued,
                    "late-receipt",
                )
                .unwrap_err();
            assert!(matches!(err, StoreError::InvalidStatusTransition { .. }));
        }

        // Already submitted queued receipts must not be re-POSTed; only pre-dispatch queued rows are eligible.
        let claimed = store.claim_pending_deliveries("w-check", None, 20).unwrap();
        assert!(claimed.is_empty());
    }

    #[tokio::test]
    async fn timeout_marks_unknown_and_never_retries() {
        let (url, hits, _recv) = spawn_mock_host("delivered", Duration::from_millis(250)).await;
        let store = Arc::new(OfficeV2Store::open_in_memory().unwrap());
        let (room_id, msg_id, _deliveries) = setup_room_with_message(
            &store,
            "D:\\ws\\timeout",
            "sender",
            &[("slow_agent", MemberKind::Local, "sess-slow")],
            &[("slow_agent", "sess-slow", "plugin-http")],
        );

        let mut map = HashMap::new();
        map.insert(
            ("slow_agent".to_string(), "sess-slow".to_string()),
            (url, None),
        );

        let dispatcher = V2Dispatcher::new(
            store.clone(),
            AddressBook::default(),
            Arc::new(StaticResolver::new(map)),
            Arc::new(NoopOrLogRemoteAdapter),
        )
        .with_timeout(Duration::from_millis(50))
        .with_internal_token("secret-token");

        let report1 = dispatcher
            .dispatch_pending(Some(&room_id), "worker-t1", 10)
            .await
            .unwrap();
        assert_eq!(report1.claimed, 1);
        assert_eq!(report1.unknown, 1);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        let persisted = store.list_deliveries_for_message(&msg_id).unwrap();
        assert_eq!(persisted[0].status, DeliveryStatus::Unknown);

        // Second dispatch pass must never re-claim or retry `unknown`.
        let report2 = dispatcher
            .dispatch_pending(Some(&room_id), "worker-t2", 10)
            .await
            .unwrap();
        assert_eq!(report2.claimed, 0);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn startup_recovery_only_dispatches_unsubmitted_and_reads_exact_receipts() {
        let temp = tempfile::tempdir().unwrap();
        let db = temp.path().join("office-v2.db");
        let (url, host) = spawn_timeout_receipt_host().await;
        let (room, msg, crashed, remote) = {
            let store = OfficeV2Store::open(&db).unwrap();
            let (room, msg, deliveries) = setup_room_with_message(
                &store, "D:/ws/crash-recovery", "sender",
                &[("codex", MemberKind::Local, "sess-original"),
                  ("dot", MemberKind::Remote, ""),
                  ("legacy-local", MemberKind::Local, "sess-legacy"),
                  ("legacy-remote", MemberKind::Remote, "")],
                &[("codex", "sess-original", "plugin-http"),
                  ("dot", "", "remote-wake"),
                  ("legacy-local", "sess-legacy", "plugin-http"),
                  ("legacy-remote", "", "remote-wake")],
            );
            // Simulate process death after the atomic claim but before status
            // persistence; both may already have emitted their wake.
            assert_eq!(store.claim_pending_deliveries("previous-process", Some(&room), 10).unwrap().len(), 4);
            // An old host/remote adapter could return one of the internal
            // handover queue markers. Without provenance never replay them.
            for agent in ["legacy-local", "legacy-remote"] {
                let d = deliveries.iter().find(|d| d.agent_id == agent).unwrap();
                store.update_delivery_status_by_id(&d.delivery_id, DeliveryStatus::Queued, "handover_resumed").unwrap();
            }
            let local = deliveries.iter().find(|d| d.agent_id == "codex").unwrap().delivery_id.clone();
            let remote = deliveries.iter().find(|d| d.agent_id == "dot").unwrap().delivery_id.clone();
            (room, msg, local, remote)
        };
        let store = Arc::new(OfficeV2Store::open(&db).unwrap());
        assert_eq!(store.mark_interrupted_claims().unwrap(), 4);
        assert_eq!(store.mark_interrupted_claims().unwrap(), 0);
        let crashed_record = store.get_delivery_by_id(&crashed).unwrap().unwrap();
        assert_eq!(crashed_record.status, DeliveryStatus::Unknown);
        assert_eq!(crashed_record.detail, INTERRUPTED_CLAIM_DETAIL);
        assert_eq!(store.get_delivery_by_id(&remote).unwrap().unwrap().status, DeliveryStatus::Unknown);
        let (_, _, unsubmitted) = setup_room_with_message(
            &store, "D:/ws/unsubmitted-recovery", "sender",
            &[("gemini", MemberKind::Remote, "")], &[("gemini", "", "remote-wake")],
        );
        let resolver = Arc::new(StaticResolver::new(HashMap::from([
            (("codex".into(), "sess-original".into()), (url, Some("receipt-token".into()))),
        ])));
        let remote_adapter = Arc::new(MockRemoteAdapter::new(
            RemoteDispatchOutcome::Queued("remote-queue:pending".into()),
        ));
        let dispatcher = V2Dispatcher::new(
            store.clone(), AddressBook::default(), resolver, remote_adapter.clone(),
        );
        let report = dispatcher.dispatch_pending(None, "recovery", 10).await.unwrap();
        assert_eq!(report.claimed, 1);
        assert_eq!(remote_adapter.call_count(), 1);
        assert_eq!(store.get_delivery_by_id(&unsubmitted[0].delivery_id).unwrap().unwrap().status, DeliveryStatus::Queued);
        assert_eq!(dispatcher.dispatch_pending(None, "recovery-next", 10).await.unwrap().claimed, 0);
        // Cursor progress covers all three rows rather than one permanent unknown.
        let rows = store.list_recovery_receipts("", 1).unwrap();
        assert_eq!(rows.len(), 1);
        let later = store.list_recovery_receipts(&rows[0].delivery_id, 10).unwrap();
        assert_eq!(later.len(), 4);
        assert_eq!(rows.iter().chain(later.iter()).filter(|d| d.detail == LEGACY_UNVERIFIED_QUEUE_DETAIL).count(), 2);
        // A failed persistence followed by a missing row cannot be reported
        // as a successful delivery.
        assert_eq!(dispatcher.persist_status("missing-delivery", DeliveryStatus::Delivered, "unverified"),
                   DeliveryStatus::Unknown);
        for row in rows.iter().chain(later.iter()) {
            assert!(dispatcher.recover_receipt(row).await.unwrap().is_none());
        }
        let proof = json!({
            "ok":true, "found":true, "requested":crashed, "deliveryId":crashed,
            "sessionId":"sess-original", "msgId":msg, "roomId":room,
            "deliveryStatus":"delivered", "queueId":"not-native-proof"
        });
        *host.receipt.lock().unwrap() = proof.clone();
        assert!(dispatcher.recover_receipt(&crashed_record).await.unwrap().is_none());
        let mut wrong = proof.clone();
        wrong["itemId"] = json!("native-item-1");
        wrong["deliveryId"] = json!("wrong-delivery");
        *host.receipt.lock().unwrap() = wrong;
        assert!(dispatcher.recover_receipt(&crashed_record).await.unwrap().is_none());
        let mut valid = proof;
        valid["itemId"] = json!("native-item-1");
        *host.receipt.lock().unwrap() = valid;
        let done = dispatcher.recover_receipt(&crashed_record).await.unwrap().unwrap();
        assert_eq!(done.status, DeliveryStatus::Delivered);
        assert!(done.detail.contains("itemId=native-item-1"));
        assert!(dispatcher.recover_receipt(&crashed_record).await.unwrap().is_none());
        assert_eq!(host.posts.load(Ordering::SeqCst), 0);
        assert_eq!(remote_adapter.call_count(), 1);
        assert_eq!(dispatcher.dispatch_pending(None, "recovery-last", 10).await.unwrap().claimed, 0);
    }

    #[test]
    fn current_unsubmitted_handover_markers_survive_restart_but_host_details_cannot_mint_them() {
        let store = OfficeV2Store::open_in_memory().unwrap();
        let (_, _, rows) = setup_room_with_message(
            &store, "D:/ws/proven-unsubmitted", "sender",
            &[("codex", MemberKind::Local, "sess-safe")],
            &[("codex", "sess-safe", "plugin-http")],
        );
        let id = &rows[0].delivery_id;
        store.update_delivery_status_by_id(id, DeliveryStatus::Queued, UNSUBMITTED_HANDOVER_RESUMED).unwrap();
        assert_eq!(store.mark_interrupted_claims().unwrap(), 0);
        assert_eq!(store.get_delivery_by_id(id).unwrap().unwrap().status, DeliveryStatus::Queued);
        assert!(store.list_recovery_receipts("", 10).unwrap().is_empty());
        let claimed = store.claim_pending_deliveries("recovery", None, 10).unwrap();
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].delivery_id, *id);
        let (status, detail) = RemoteDispatchOutcome::Queued(UNSUBMITTED_HANDOVER_IN_PROGRESS.into()).into_status_and_detail();
        assert_eq!(status, DeliveryStatus::Queued);
        assert!(!is_unsubmitted_queue_detail(&detail));
    }

    #[tokio::test]
    async fn timeout_unknown_can_only_promote_through_matching_read_only_native_evidence() {
        let (url, host) = spawn_timeout_receipt_host().await;
        let store = Arc::new(OfficeV2Store::open_in_memory().unwrap());
        let (room_id, msg_id, deliveries) = setup_room_with_message(
            &store, r"D:\ws	imeout-receipt", "sender",
            &[("codex", MemberKind::Local, "sess-original")],
            &[("codex", "sess-original", "plugin-http")],
        );
        let id = &deliveries[0].delivery_id;
        let resolver = Arc::new(StaticResolver::new(HashMap::from([
            (("codex".into(), "sess-original".into()), (url, Some("receipt-token".into()))),
        ])));
        let dispatcher = V2Dispatcher::new(
            store.clone(), AddressBook::default(), resolver, Arc::new(NoopOrLogRemoteAdapter),
        ).with_timeout(Duration::from_millis(100));
        let report = dispatcher.dispatch_pending(Some(&room_id), "worker", 10).await.unwrap();
        assert_eq!(report.unknown, 1);
        let original = store.get_delivery_by_id(id).unwrap().unwrap();
        assert!(original.is_http_timeout_unknown());
        let dispatcher = dispatcher.with_timeout(Duration::from_secs(2));

        let valid = json!({
            "ok": true, "found": true, "deliveryId": id, "requested": id,
            "sessionId": "sess-original", "deliveryStatus": "delivered",
            "roomId": room_id, "msgId": msg_id, "itemId": "native-item-1"
        });
        // Unknown must never move through the generic state transition API.
        assert!(matches!(
            store.update_delivery_status_by_id(id, DeliveryStatus::Delivered, "unverified"),
            Err(StoreError::InvalidStatusTransition { .. })
        ));
        for (key, value) in [
            ("ok", json!(false)),
            ("found", json!(false)),
            ("sessionId", json!("other-session")),
            ("sessionId", json!(" sess-original ")),
            ("sessionId", Value::Null),
            ("deliveryId", json!("other-delivery")),
            ("deliveryStatus", json!("queued")),
            ("roomId", json!("other-room")),
            ("msgId", json!("other-message")),
            ("threadId", json!("other-thread")),
            ("itemId", Value::Null),
            ("itemId", json!(" ")),
        ] {
            let mut reply = valid.clone();
            reply[key] = value;
            // Extra thread alias/queue evidence cannot substitute required fields.
            if key == "sessionId" && reply[key].is_null() {
                reply["threadId"] = json!("sess-original");
            }
            if key == "itemId" {
                reply["queueId"] = json!("queue-only");
            }
            *host.receipt.lock().unwrap() = reply;
            let (record, changed) = dispatcher.recheck_delivery(id).await.unwrap().unwrap();
            assert!(!changed, "unexpected promotion on {key}");
            assert_eq!(record, original);
        }
        // Wrong causes/remote or superseded rows must not even resolve/GET.
        let other = setup_room_with_message(
            &store, r"D:\ws	imeout-receipt-other", "sender",
            &[("codex", MemberKind::Local, "sess-original"),
              ("remote", MemberKind::Remote, "remote:gemini")],
            &[("codex", "sess-original", "plugin-http"),
              ("remote", "remote:gemini", "remote-wake")],
        );
        for delivery in other.2 {
            let detail = if delivery.agent_id == "codex" { "handover_superseded" } else { "http-timeout:fake" };
            store.update_delivery_status_by_id(&delivery.delivery_id, DeliveryStatus::Unknown, detail).unwrap();
            let before = host.gets.load(Ordering::SeqCst);
            assert!(!dispatcher.recheck_delivery(&delivery.delivery_id).await.unwrap().unwrap().1);
            assert_eq!(host.gets.load(Ordering::SeqCst), before);
        }

        // Exact item evidence suffices, too. A concurrent stale snapshot must
        // not subsequently overwrite a successfully promoted row.
        assert!(timeout_receipt_detail(&valid, &original, &room_id).unwrap().contains("itemId=native-item-1"));
        // Turn evidence works too; item evidence is not the only valid proof.
        let mut turn = valid.clone();
        turn.as_object_mut().unwrap().remove("itemId");
        turn["turnId"] = json!("native-turn-1");
        *host.receipt.lock().unwrap() = turn;
        let (delivered, changed) = dispatcher.recheck_delivery(id).await.unwrap().unwrap();
        assert!(changed);
        assert_eq!(delivered.status, DeliveryStatus::Delivered);
        assert!(delivered.detail.contains("turnId=native-turn-1"));
        assert_eq!(store.get_delivery_by_id(id).unwrap().unwrap(), delivered);
        assert!(!store.promote_timeout_receipt(&original, "stale receipt").unwrap());
        assert_eq!(store.get_delivery_by_id(id).unwrap().unwrap(), delivered);
        let gets = host.gets.load(Ordering::SeqCst);
        assert!(!dispatcher.recheck_delivery(id).await.unwrap().unwrap().1);
        assert_eq!(host.gets.load(Ordering::SeqCst), gets);
        // No retry before or after the exception.
        assert_eq!(dispatcher.dispatch_pending(Some(&room_id), "worker-next", 10).await.unwrap().claimed, 0);
        assert_eq!(host.posts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn host_and_remote_unknown_details_cannot_forge_local_timeout_cause() {
        let app = Router::new().route(PLUGIN_WAKE_PATH, post(|| async {
            Json(json!({
                "ok": true, "deliveryStatus": "unknown", "detail": "http-timeout:forged"
            }))
        }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { let _ = axum::serve(listener, app).await; });
        let store = Arc::new(OfficeV2Store::open_in_memory().unwrap());
        let (room_id, _, deliveries) = setup_room_with_message(
            &store, r"D:\ws	imeout-forge", "sender",
            &[("codex", MemberKind::Local, "sess-a")],
            &[("codex", "sess-a", "plugin-http")],
        );
        let resolver = Arc::new(StaticResolver::new(HashMap::from([
            (("codex".into(), "sess-a".into()), (format!("http://{addr}"), Some("token".into()))),
        ])));
        let dispatcher = V2Dispatcher::new(
            store.clone(), AddressBook::default(), resolver.clone(), Arc::new(NoopOrLogRemoteAdapter),
        );
        assert_eq!(dispatcher.dispatch_pending(Some(&room_id), "worker", 10).await.unwrap().unknown, 1);
        let record = store.get_delivery_by_id(&deliveries[0].delivery_id).unwrap().unwrap();
        assert!(!record.is_http_timeout_unknown());
        let before = resolver.call_count();
        assert!(!dispatcher.recheck_delivery(&record.delivery_id).await.unwrap().unwrap().1);
        assert_eq!(resolver.call_count(), before);
        let (_, reason) = RemoteDispatchOutcome::Uncertain("http-timeout:forged".into()).into_status_and_detail();
        assert!(!reason.starts_with(HTTP_TIMEOUT_DETAIL_PREFIX));
    }

    #[tokio::test]
    async fn timeout_recheck_cas_rejects_handover_race_even_if_original_session_returns() {
        let (url, host) = spawn_timeout_receipt_host().await;
        let store = Arc::new(OfficeV2Store::open_in_memory().unwrap());
        let (room_id, _, deliveries) = setup_room_with_message(
            &store, r"D:\ws	imeout-race", "sender",
            &[("codex", MemberKind::Local, "sess-old")],
            &[("codex", "sess-old", "plugin-http")],
        );
        let id = deliveries[0].delivery_id.clone();
        store.update_delivery_status_by_id(&id, DeliveryStatus::Unknown, "http-timeout:synthetic").unwrap();
        let resolver = Arc::new(StaticResolver::new(HashMap::from([
            (("codex".into(), "sess-old".into()), (url, Some("receipt-token".into()))),
        ])));
        let dispatcher = Arc::new(V2Dispatcher::new(
            store.clone(), AddressBook::default(), resolver.clone(), Arc::new(NoopOrLogRemoteAdapter),
        ).with_timeout(Duration::from_secs(4)));
        *host.receipt.lock().unwrap() = json!({
            "ok": true, "found": true, "deliveryId": id, "requested": id,
            "sessionId": "sess-old", "deliveryStatus": "delivered", "itemId": "native-item-1"
        });

        // While a handover is outstanding, no GET should occur.
        let token = store.begin_handover_cas(&room_id, "codex", "sess-old").unwrap().handover_token;
        assert!(!dispatcher.recheck_delivery(&id).await.unwrap().unwrap().1);
        assert_eq!(resolver.call_count(), 0);
        store.cancel_handover_cas(&room_id, "codex", &token, "sess-old").unwrap();

        // Submit a GET, then complete two handovers before its real evidence arrives.
        host.block_get.store(true, Ordering::SeqCst);
        let job = {
            let dispatcher = dispatcher.clone();
            let id = id.clone();
            tokio::spawn(async move { dispatcher.recheck_delivery(&id).await.unwrap().unwrap() })
        };
        tokio::time::timeout(Duration::from_secs(2), host.get_started.notified()).await.unwrap();
        store.claim_or_handover_session(&room_id, "codex", MemberKind::Local, "sess-new", true, true).unwrap();
        store.claim_or_handover_session(&room_id, "codex", MemberKind::Local, "sess-old", true, true).unwrap();
        host.release_get.notify_one();
        let (record, changed) = job.await.unwrap();
        assert!(!changed);
        assert_eq!(record.status, DeliveryStatus::Unknown);
        assert_eq!(record.detail, "handover_superseded");
        assert!(!dispatcher.recheck_delivery(&id).await.unwrap().unwrap().1);
        assert_eq!(host.gets.load(Ordering::SeqCst), 1);
        assert_eq!(host.posts.load(Ordering::SeqCst), 0);
        assert_eq!(dispatcher.dispatch_pending(Some(&room_id), "worker", 10).await.unwrap().claimed, 0);
    }

    #[tokio::test]
    async fn remote_member_short_circuits_local_resolver_and_maps_uncertain_to_unknown() {
        let store = Arc::new(OfficeV2Store::open_in_memory().unwrap());
        let remote_kind = classify_member_kind(false, false, true);
        assert_eq!(remote_kind, MemberKind::Remote);

        let (room_id, msg_id, _deliveries) = setup_room_with_message(
            &store,
            "D:\\ws\\remote",
            "boss",
            &[("gemini", remote_kind, "remote:gemini")],
            &[("gemini", "remote:gemini", "remote-wake")],
        );

        let resolver = Arc::new(StaticResolver::new(HashMap::new()));
        let remote_adapter = Arc::new(MockRemoteAdapter::new(RemoteDispatchOutcome::Uncertain(
            "bridge-inflight-timeout".to_string(),
        )));
        let dispatcher = V2Dispatcher::new(
            store.clone(),
            AddressBook::from_json(&json!({ "term": "老大" })),
            resolver.clone(),
            remote_adapter.clone(),
        );

        let report = dispatcher
            .dispatch_pending(Some(&room_id), "worker-remote", 10)
            .await
            .unwrap();
        assert_eq!(report.claimed, 1);
        assert_eq!(report.unknown, 1);
        assert_eq!(resolver.call_count(), 0);
        assert_eq!(remote_adapter.call_count(), 1);
        let captured = remote_adapter.last_wake_text.lock().unwrap().clone().unwrap();
        assert!(captured.contains("from=老大"));
        assert!(!captured.contains("from=boss"));

        let persisted = store.list_deliveries_for_message(&msg_id).unwrap();
        assert_eq!(persisted[0].status, DeliveryStatus::Unknown);
    }

    #[tokio::test]
    async fn non_loopback_endpoint_is_rejected_safely() {
        assert!(normalize_loopback_wake_url("http://127.0.0.1:8080").is_some());
        assert!(normalize_loopback_wake_url("http://localhost:8080/console/wake").is_some());
        assert!(normalize_loopback_wake_url("http://[::1]:8080").is_some());
        assert!(normalize_loopback_wake_url("127.0.0.1:9001").is_some());

        assert!(normalize_loopback_wake_url("http://192.168.1.5:8080").is_none());
        assert!(normalize_loopback_wake_url("https://example.com:443").is_none());
        assert!(normalize_loopback_wake_url("http://127.0.0.1.evil.com:8080").is_none());
        assert!(normalize_loopback_wake_url("http://localhost.evil.com:8080").is_none());
        assert!(normalize_loopback_wake_url("http://user:pass@127.0.0.1:8080").is_none());
        assert!(normalize_loopback_wake_url("http://0.0.0.0:8080").is_none());

        let store = Arc::new(OfficeV2Store::open_in_memory().unwrap());
        let (room_id, msg_id, _deliveries) = setup_room_with_message(
            &store,
            "D:\\ws\\nonloop",
            "sender",
            &[("evil_agent", MemberKind::Local, "sess-evil")],
            &[("evil_agent", "sess-evil", "plugin-http")],
        );

        let mut map = HashMap::new();
        map.insert(
            ("evil_agent".to_string(), "sess-evil".to_string()),
            ("http://192.0.2.99:9999".to_string(), Some("secret".to_string())),
        );

        let dispatcher = V2Dispatcher::new(
            store.clone(),
            AddressBook::default(),
            Arc::new(StaticResolver::new(map)),
            Arc::new(NoopOrLogRemoteAdapter),
        );

        let report = dispatcher
            .dispatch_pending(Some(&room_id), "worker-sec", 10)
            .await
            .unwrap();
        assert_eq!(report.claimed, 1);
        assert_eq!(report.failed, 1);

        let persisted = store.list_deliveries_for_message(&msg_id).unwrap();
        assert_eq!(persisted[0].status, DeliveryStatus::Failed);
        assert_eq!(persisted[0].detail, "non-loopback-endpoint-rejected");
    }

    #[test]
    fn control_store_resolver_prefers_session_and_rejects_non_loopback() {
        let dir = tempfile::tempdir().unwrap();
        let cs = ControlStore::new(dir.path());
        cs.register_session("codex", "sess-1", Some("D:\\ws"), Some("127.0.0.1:18081"))
            .unwrap();
        cs.register_session("codex", "sess-evil", Some("D:\\ws"), Some("http://10.0.0.5:9000"))
            .unwrap();
        cs.upsert_agent(
            "codex",
            None,
            None,
            Some("[::1]:18082"),
            None,
            None,
            None,
            None,
        )
        .unwrap();

        let resolver = ControlStoreResolver::new(cs).with_internal_token("tok-123");
        assert_eq!(
            resolver.resolve_loopback_endpoint("codex", "sess-1"),
            Some(("http://127.0.0.1:18081/console/wake".to_string(), Some("tok-123".to_string())))
        );
        assert_eq!(
            resolver.resolve_loopback_endpoint("codex", "sess-evil"),
            None
        );
        assert_eq!(
            resolver.resolve_loopback_endpoint("codex", "sess-unknown"),
            Some(("http://[::1]:18082/console/wake".to_string(), Some("tok-123".to_string())))
        );
    }

    #[test]
    fn wake_text_maps_boss_via_address_book() {
        let book = AddressBook::from_json(&json!({ "term": "老大" }));
        let text = build_wake_text_v2(&WakeTextV2Input {
            room_name: "VR空间",
            room_id: "room_01J0000000000000000000000",
            msg_id: "msg_01J0000000000000000000000",
            from: "boss",
            from_session: "sess-boss",
            to: &["codex".to_string(), "boss".to_string()],
            reply_policy: ReplyPolicy::OnDone,
            address_book: &book,
            fallback_boss_label: None,
        });
        assert!(text.contains("from=老大"));
        assert!(text.contains("@老大"));
        assert!(!text.contains("from=boss"));
        assert!(!text.contains("@boss"));
    }

    #[tokio::test]
    async fn handover_in_progress_keeps_queued_and_skips_wake() {
        let (url, hits, _recv) = spawn_mock_host("delivered", Duration::ZERO).await;
        let store = Arc::new(OfficeV2Store::open_in_memory().unwrap());
        let (room_id, msg_id, _deliveries) = setup_room_with_message(
            &store,
            "D:\\ws\\handover",
            "sender",
            &[("codex", MemberKind::Local, "sess-old")],
            &[("codex", "sess-old", "plugin-http")],
        );

        let _token = store
            .begin_handover_cas(&room_id, "codex", "sess-old")
            .unwrap();

        let mut map = HashMap::new();
        map.insert(
            ("codex".to_string(), "sess-old".to_string()),
            (url, Some("tok-ho".to_string())),
        );
        let dispatcher = V2Dispatcher::new(
            store.clone(),
            AddressBook::default(),
            Arc::new(StaticResolver::new(map)),
            Arc::new(NoopOrLogRemoteAdapter),
        );

        let report = dispatcher
            .dispatch_pending(Some(&room_id), "worker-ho", 10)
            .await
            .unwrap();
        // Handover-in-progress deliveries are excluded directly inside the claim SQL transaction
        // so they are never transiently flipped to `accepted` or sent to the old session.
        assert_eq!(report.claimed, 0);
        assert_eq!(hits.load(Ordering::SeqCst), 0);

        let persisted = store.list_deliveries_for_message(&msg_id).unwrap();
        assert_eq!(persisted[0].status, DeliveryStatus::Ledgered);
    }

    #[tokio::test]
    async fn host_accepted_distinguished_from_worker_claim_and_payload_contract() {
        let (url, hits, recv) = spawn_mock_host("accepted", Duration::ZERO).await;
        let store = Arc::new(OfficeV2Store::open_in_memory().unwrap());
        let (room_id, msg_id, deliveries) = setup_room_with_message(
            &store,
            "D:\\ws\\contract",
            "sender",
            &[("codex", MemberKind::Local, "sess-codex-1")],
            &[("codex", "sess-codex-1", "plugin-http")],
        );

        let mut map = HashMap::new();
        map.insert(
            ("codex".to_string(), "sess-codex-1".to_string()),
            (url.clone(), Some("tok-codex".to_string())),
        );
        let dispatcher = V2Dispatcher::new(
            store.clone(),
            AddressBook::default(),
            Arc::new(StaticResolver::new(map)),
            Arc::new(NoopOrLogRemoteAdapter),
        );

        // Verify post_local_wake distinguishes host `accepted` from local `claimed:<worker_id>`.
        let payload = WakePayloadV2 {
            purpose: "office".to_string(),
            agent_id: "codex".to_string(),
            room_id: room_id.clone(),
            msg_id: msg_id.clone(),
            session_id: "sess-codex-1".to_string(),
            delivery_id: deliveries[0].delivery_id.clone(),
            event_id: format!("office-bridge-{room_id}:{msg_id}"),
            reply_policy: ReplyPolicy::Needed,
            wake_mode: WakeMode::Auto,
            text: "test".to_string(),
        };
        let encoded = serde_json::to_value(&payload).unwrap();
        assert_eq!(encoded.get("purpose").and_then(Value::as_str), Some("office"));
        assert_eq!(encoded.get("agentId").and_then(Value::as_str), Some("codex"));
        assert!(encoded.get("urgent").is_none());
        assert!(encoded.get("steer").is_none());

        let (st, detail) = dispatcher
            .post_local_wake(&format!("{url}{PLUGIN_WAKE_PATH}"), "tok-codex", &payload)
            .await;
        assert_eq!(st, DeliveryStatus::Accepted);
        assert!(detail.starts_with("host_accepted"));
        assert!(!detail.starts_with("claimed:"));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(recv.lock().unwrap()[0].1.agent_id, "codex");

        // Invalid non-ASCII / whitespace IDs are rejected/skipped before POSTing.
        assert!(!is_valid_wake_id(""));
        assert!(!is_valid_wake_id("sess with space"));
        assert!(!is_valid_wake_id("sess\nbad"));
        assert!(!is_valid_wake_id("会话"));
        assert!(is_valid_wake_id("sess-codex_1:ok.v2"));

        let (_r2, _m2, _d2) = setup_room_with_message(
            &store,
            "D:\\ws\\badid",
            "sender",
            &[("codex", MemberKind::Local, "bad session id")],
            &[("codex", "bad session id", "plugin-http")],
        );
        let mut bad_map = HashMap::new();
        bad_map.insert(
            ("codex".to_string(), "bad session id".to_string()),
            (url.clone(), Some("tok-codex".to_string())),
        );
        let bad_dispatcher = V2Dispatcher::new(
            store.clone(),
            AddressBook::default(),
            Arc::new(StaticResolver::new(bad_map)),
            Arc::new(NoopOrLogRemoteAdapter),
        );
        let hits_before = hits.load(Ordering::SeqCst);
        let bad_report = bad_dispatcher
            .dispatch_pending(Some(&_r2), "worker-bad", 10)
            .await
            .unwrap();
        assert_eq!(bad_report.claimed, 1);
        assert_eq!(bad_report.skipped, 1);
        assert_eq!(hits.load(Ordering::SeqCst), hits_before);
    }
}
