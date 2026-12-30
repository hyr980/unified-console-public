//! Office v2 P1-A router, guardrails, classification, error envelope, and wake text builder.
//!
//! Strictly mirrors:
//! - `desktop/src/utils/memberClassification.ts` (pure runtime-evidence classification)
//! - `rust/crates/console-shared/src/address.rs` (`address.json` `term` custom addressing)
//! - `#2296` structured error codes (all 12 codes)
//! - `#2292` wake text template with `gemini_bridge` `<= 1600` UTF-8 bytes limit
//!
//! Uses only existing workspace crates: `chrono`, `serde`, `serde_json`, `rusqlite`,
//! `console_shared`, plus sibling modules `crate::ulid` and `crate::v2_store`.

use crate::ulid::{is_valid_prefixed_ulid, new_msg_id, LOBBY_ROOM_ID, LOBBY_WORKSPACE_ID};
use crate::v2_store::{
    DeliveryRecord, DeliveryStatus, MemberKind, MessageRecord, NewDeliveryIntent, NewMessageInput,
    OfficeV2Store, ReplyPolicy, RoomMemberRecord, RoomRecord, StoreError, WakeMode,
    WorkspaceRecord,
};
use console_shared::address::{normalize_term, DEFAULT_TERM};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// 1. Constants
// ---------------------------------------------------------------------------

/// Maximum UTF-8 byte length allowed for `gemini_bridge` wake payloads.
pub const MAX_WAKE_TEXT_BYTES: usize = 1600;

/// JSON-RPC invalid-params code associated with `OFFICE_SUBTOOL_NOT_ALLOWED`.
pub const RPC_INVALID_PARAMS: i32 = -32602;

/// All 12 structured Office v2 error codes (`#2296`).
pub const ERR_SESSION_ID_REQUIRED: &str = "OFFICE_SESSION_ID_REQUIRED";
pub const ERR_WORKSPACE_REQUIRED: &str = "OFFICE_WORKSPACE_REQUIRED";
pub const ERR_ROOM_NOT_FOUND: &str = "OFFICE_ROOM_NOT_FOUND";
pub const ERR_WORKSPACE_NOT_FOUND: &str = "OFFICE_WORKSPACE_NOT_FOUND";
pub const ERR_REPLY_TARGET_NOT_FOUND: &str = "OFFICE_REPLY_TARGET_NOT_FOUND";
pub const ERR_REPLY_ROOM_MISMATCH: &str = "OFFICE_REPLY_ROOM_MISMATCH";
pub const ERR_LEGACY_PARAM_REJECTED: &str = "OFFICE_LEGACY_PARAM_REJECTED";
pub const ERR_ARCHIVE_READ_ONLY: &str = "OFFICE_ARCHIVE_READ_ONLY";
pub const ERR_OP_DEPRECATED: &str = "OFFICE_OP_DEPRECATED";
pub const ERR_INVALID_ID_FORMAT: &str = "OFFICE_INVALID_ID_FORMAT";
pub const ERR_IDENTITY_OVERRIDE_FORBIDDEN: &str = "OFFICE_IDENTITY_OVERRIDE_FORBIDDEN";
pub const ERR_SUBTOOL_NOT_ALLOWED: &str = "OFFICE_SUBTOOL_NOT_ALLOWED";

/// Legacy v1 pagination/concurrency parameter names rejected on non-archive v2 calls.
pub const LEGACY_PARAMS: &[&str] = &["expectedVersion", "seq", "afterSeq", "sinceSeq"];

/// Removed v1 task operations rejected with `OFFICE_OP_DEPRECATED` (410).
pub const DEPRECATED_TASK_OPS: &[&str] = &[
    "next_task_id",
    "reassign",
    "refuse",
    "over",
    "ack_refuse_dead",
    "ack_task",
    "update_task_status",
];

// ---------------------------------------------------------------------------
// 2. Pure runtime-evidence member classification
// ---------------------------------------------------------------------------

/// Classify a member strictly from runtime evidence (zero hardcoded member names).
///
/// Mirrors `desktop/src/utils/memberClassification.ts`:
/// - `has_hosts || has_plugin_wake` -> `MemberKind::Local`
/// - else if `is_dot_wake_target` -> `MemberKind::Remote`
/// - else -> `MemberKind::Local`
///
/// Note: heartbeat `online == true` alone is intentionally NOT accepted as local evidence,
/// because remote members can also report heartbeats over remote MCP / email wake.
pub fn classify_member_kind(
    has_hosts: bool,
    has_plugin_wake: bool,
    is_dot_wake_target: bool,
) -> MemberKind {
    if has_hosts || has_plugin_wake {
        MemberKind::Local
    } else if is_dot_wake_target {
        MemberKind::Remote
    } else {
        MemberKind::Local
    }
}

/// Optional helper matching `memberClassification.ts` `hasPluginMethod`.
pub fn wake_methods_include_plugin(wake_methods: &[String]) -> bool {
    wake_methods
        .iter()
        .any(|m| m.trim().eq_ignore_ascii_case("plugin"))
}

// ---------------------------------------------------------------------------
// 3. Structured API error envelope (all 12 codes matching #2296)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct V2ApiError {
    pub code: &'static str,
    pub http_status: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    pub message: String,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

impl V2ApiError {
    pub fn new(
        code: &'static str,
        http_status: u16,
        field: Option<impl Into<String>>,
        message: impl Into<String>,
        retryable: bool,
        details: Option<Value>,
    ) -> Self {
        Self {
            code,
            http_status,
            field: field.map(Into::into),
            message: message.into(),
            retryable,
            details,
        }
    }

    pub fn session_id_required(message: impl Into<String>) -> Self {
        Self::new(
            ERR_SESSION_ID_REQUIRED,
            400,
            Some("session_id"),
            message,
            false,
            None,
        )
    }

    pub fn workspace_required(message: impl Into<String>) -> Self {
        Self::new(
            ERR_WORKSPACE_REQUIRED,
            400,
            Some("workspace_id"),
            message,
            false,
            None,
        )
    }

    pub fn room_not_found(room_id: &str) -> Self {
        Self::new(
            ERR_ROOM_NOT_FOUND,
            404,
            Some("room_id"),
            format!("room not found: {room_id}"),
            false,
            Some(json!({ "roomId": room_id })),
        )
    }

    pub fn workspace_not_found(workspace_id: &str) -> Self {
        Self::new(
            ERR_WORKSPACE_NOT_FOUND,
            404,
            Some("workspace_id"),
            format!("workspace not found: {workspace_id}"),
            false,
            Some(json!({ "workspaceId": workspace_id })),
        )
    }

    pub fn reply_target_not_found(reply_to: &str) -> Self {
        Self::new(
            ERR_REPLY_TARGET_NOT_FOUND,
            404,
            Some("reply_to"),
            format!("reply target message not found: {reply_to}"),
            false,
            Some(json!({ "replyTo": reply_to })),
        )
    }

    pub fn reply_room_mismatch(
        requested_room_id: &str,
        target_room_id: &str,
        reply_to: &str,
    ) -> Self {
        Self::new(
            ERR_REPLY_ROOM_MISMATCH,
            409,
            Some("room_id"),
            format!(
                "reply target {reply_to} belongs to room {target_room_id}, not {requested_room_id}"
            ),
            false,
            Some(json!({
                "replyTo": reply_to,
                "requestedRoomId": requested_room_id,
                "targetRoomId": target_room_id,
            })),
        )
    }

    pub fn legacy_param_rejected(param: &str) -> Self {
        Self::new(
            ERR_LEGACY_PARAM_REJECTED,
            400,
            Some(param),
            format!("legacy v1 parameter `{param}` is rejected on non-archive v2 calls"),
            false,
            Some(json!({ "rejectedParam": param })),
        )
    }

    pub fn archive_read_only(op: &str) -> Self {
        Self::new(
            ERR_ARCHIVE_READ_ONLY,
            403,
            Some("archive"),
            format!("archive mode is read-only; write op `{op}` is forbidden"),
            false,
            Some(json!({ "op": op })),
        )
    }

    pub fn op_deprecated(op: &str) -> Self {
        Self::new(
            ERR_OP_DEPRECATED,
            410,
            Some("op"),
            format!("v1 task op `{op}` has been deprecated and removed in Office v2"),
            false,
            Some(json!({ "op": op })),
        )
    }

    pub fn invalid_id_format(field: &str, value: &str) -> Self {
        Self::new(
            ERR_INVALID_ID_FORMAT,
            400,
            Some(field),
            format!("invalid prefixed ULID format for `{field}`: {value}"),
            false,
            Some(json!({ "field": field, "value": value })),
        )
    }

    pub fn identity_override_forbidden(field: &str, caller_id: &str, attempted: &str) -> Self {
        Self::new(
            ERR_IDENTITY_OVERRIDE_FORBIDDEN,
            403,
            Some(field),
            format!("caller `{caller_id}` cannot override `{field}` to `{attempted}`"),
            false,
            Some(json!({
                "field": field,
                "callerAgentId": caller_id,
                "attempted": attempted,
            })),
        )
    }

    pub fn subtool_not_allowed(subtool: &str) -> Self {
        Self::new(
            ERR_SUBTOOL_NOT_ALLOWED,
            403,
            Some("subtool"),
            format!("subtool `{subtool}` is not allowed in this Office v2 scope"),
            false,
            Some(json!({ "subtool": subtool, "rpcCode": RPC_INVALID_PARAMS })),
        )
    }

    /// Serialize this error into the standard JSON envelope.
    pub fn to_json(&self) -> Value {
        let mut obj = json!({
            "ok": false,
            "code": self.code,
            "httpStatus": self.http_status,
            "message": self.message,
            "retryable": self.retryable,
        });
        if let Some(map) = obj.as_object_mut() {
            if let Some(field) = &self.field {
                map.insert("field".to_string(), Value::String(field.clone()));
            }
            if let Some(details) = &self.details {
                map.insert("details".to_string(), details.clone());
            }
        }
        obj
    }
}

impl fmt::Display for V2ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}): {}", self.code, self.http_status, self.message)
    }
}

impl std::error::Error for V2ApiError {}

impl From<StoreError> for V2ApiError {
    fn from(err: StoreError) -> Self {
        match err {
            StoreError::RoomArchived { room_id } => Self::new(
                ERR_ARCHIVE_READ_ONLY,
                403,
                Some("room_id"),
                format!("room is archived and read-only: {room_id}"),
                false,
                Some(json!({ "roomId": room_id })),
            ),
            StoreError::NotFound(msg) => Self::new(
                ERR_ROOM_NOT_FOUND,
                404,
                Some("room_id"),
                msg,
                false,
                None,
            ),
            StoreError::InvalidInput(msg) => Self::new(
                ERR_INVALID_ID_FORMAT,
                400,
                None::<String>,
                msg,
                false,
                None,
            ),
            StoreError::SessionStillActive {
                room_id,
                agent_id,
                active_session_id,
                requested_session_id,
            } => Self::new(
                "OFFICE_SESSION_CONFLICT",
                409,
                Some("session_id"),
                format!(
                    "session still active for {agent_id} in {room_id}: active={active_session_id}, requested={requested_session_id}"
                ),
                false,
                None,
            ),
            StoreError::HandoverInProgress { room_id, agent_id } => Self::new(
                "OFFICE_HANDOVER_IN_PROGRESS",
                409,
                Some("room_id"),
                format!("handover already in progress for {agent_id} in {room_id}"),
                true,
                None,
            ),
            StoreError::HandoverMismatch {
                room_id,
                agent_id,
                reason,
            } => Self::new(
                "OFFICE_HANDOVER_MISMATCH",
                409,
                Some("handover_token"),
                format!("handover mismatch for {agent_id} in {room_id}: {reason}"),
                false,
                None,
            ),
            StoreError::InvalidStatusTransition {
                delivery_id,
                from,
                to,
            } => Self::new(
                "OFFICE_INVALID_STATUS_TRANSITION",
                409,
                Some("status"),
                format!(
                    "invalid delivery status transition for {delivery_id}: {} -> {}",
                    from.as_str(),
                    to.as_str()
                ),
                false,
                None,
            ),
            StoreError::RequestIdConflict {
                request_id,
                existing_msg_id,
                existing_room_id,
            } => Self::new(
                "OFFICE_REQUEST_ID_CONFLICT",
                409,
                Some("requestId"),
                format!(
                    "request_id `{request_id}` already belongs to message {existing_msg_id} in room {existing_room_id} with different room/content"
                ),
                false,
                Some(json!({
                    "requestId": request_id,
                    "existingMsgId": existing_msg_id,
                    "existingRoomId": existing_room_id,
                })),
            ),
            other => Self::new(
                "OFFICE_STORE_ERROR",
                500,
                None::<String>,
                other.to_string(),
                true,
                None,
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// 4. Legacy / deprecated / identity / archive guardrails
// ---------------------------------------------------------------------------

/// Reject `expectedVersion`, `seq`, `afterSeq`, and `sinceSeq` on non-archive v2 calls.
pub fn reject_legacy_params(params: &Value, is_archive: bool) -> Result<(), V2ApiError> {
    if is_archive {
        return Ok(());
    }
    let Some(obj) = params.as_object() else {
        return Ok(());
    };
    for &key in LEGACY_PARAMS {
        if let Some(val) = obj.get(key) {
            if !val.is_null() {
                return Err(V2ApiError::legacy_param_rejected(key));
            }
        }
    }
    Ok(())
}

/// Reject removed v1 task operations with `OFFICE_OP_DEPRECATED` (410).
pub fn reject_deprecated_op(op: &str) -> Result<(), V2ApiError> {
    let normalized = op.trim();
    if DEPRECATED_TASK_OPS.contains(&normalized) {
        return Err(V2ApiError::op_deprecated(normalized));
    }
    Ok(())
}

/// Reject write operations when `archive == true`.
pub fn reject_archive_write(archive: bool, op: &str) -> Result<(), V2ApiError> {
    if archive {
        return Err(V2ApiError::archive_read_only(op));
    }
    Ok(())
}

/// Reject spoofed `source` or `agentId` overrides that do not match the authenticated caller.
pub fn reject_identity_override(
    caller_agent_id: &str,
    requested_source: Option<&str>,
    requested_agent_id: Option<&str>,
) -> Result<(), V2ApiError> {
    let caller = caller_agent_id.trim();
    if let Some(src) = requested_source.map(str::trim).filter(|s| !s.is_empty()) {
        if !src.eq_ignore_ascii_case(caller) {
            return Err(V2ApiError::identity_override_forbidden("source", caller, src));
        }
    }
    if let Some(aid) = requested_agent_id.map(str::trim).filter(|s| !s.is_empty()) {
        if !aid.eq_ignore_ascii_case(caller) {
            return Err(V2ApiError::identity_override_forbidden("agentId", caller, aid));
        }
    }
    Ok(())
}

/// Validate a prefixed ULID field, allowing the canonical Lobby room/workspace constants.
/// Matches `crate::ulid::is_valid_prefixed_ulid(prefix, id)` argument order verbatim.
pub fn validate_id_or_lobby(field: &str, id: &str, expected_prefix: &str) -> Result<(), V2ApiError> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Err(V2ApiError::invalid_id_format(field, id));
    }
    if (expected_prefix == "room" && trimmed == LOBBY_ROOM_ID)
        || (expected_prefix == "ws" && trimmed == LOBBY_WORKSPACE_ID)
    {
        return Ok(());
    }
    if !is_valid_prefixed_ulid(expected_prefix, trimmed) {
        return Err(V2ApiError::invalid_id_format(field, trimmed));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 5. Caller / request / response types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallerContext {
    pub agent_id: String,
    pub member_kind: MemberKind,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub archive: bool,
    /// Optional explicit `source` passed by client for anti-spoofing check.
    #[serde(default)]
    pub requested_source: Option<String>,
    /// Optional explicit `agentId` passed by client for anti-spoofing check.
    #[serde(default)]
    pub requested_agent_id: Option<String>,
    /// True ONLY when authenticated as the desktop/UI human owner (`boss`) by the HTTP layer.
    #[serde(default)]
    pub human_ui_caller: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteSendRequest {
    pub op: String,
    #[serde(default)]
    pub request_id: String,
    #[serde(default)]
    pub room_id: Option<String>,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub reply_to: Option<String>,
    pub body: String,
    #[serde(default)]
    pub mentions: Option<Vec<String>>,
    #[serde(default)]
    pub reply_policy: Option<ReplyPolicy>,
    #[serde(default)]
    pub attachments: Vec<Value>,
    #[serde(default)]
    pub raw_params: Value,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedWake {
    pub target_agent_id: String,
    pub target_session_id: Option<String>,
    pub wake_mode: WakeMode,
    pub delivery_id: String,
    pub event_id: String,
    pub wake_text: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteSendOutcome {
    pub message: MessageRecord,
    pub duplicate: bool,
    pub room_id: String,
    pub room_name: String,
    pub resolved_from_session: String,
    pub resolved_reply_target_agent: Option<String>,
    pub resolved_reply_target_session: Option<String>,
    pub deliveries: Vec<DeliveryRecord>,
    pub planned_wakes: Vec<PlannedWake>,
    pub unread_incremented_for: Vec<String>,
}

// ---------------------------------------------------------------------------
// 6. `address.json` loader & `build_wake_text_v2` (#2292)
// ---------------------------------------------------------------------------

/// Parsed custom addressing book from `address.json`.
///
/// Mirrors `console_shared::address::address_label` (`{ "term": "老大" }`) and also accepts
/// optional per-agent display name maps (`"agents": { ... }` or `"names": { ... }`).
#[derive(Debug, Clone, Default)]
pub struct AddressBook {
    pub boss_term: Option<String>,
    pub agent_names: BTreeMap<String, String>,
}

impl AddressBook {
    /// Load `address.json` from `<data_root>/office/address.json`, respecting
    /// `OFFICE_ADDRESS_CONFIG` and `OFFICE_DATA_DIR` in the same priority order as
    /// `console_shared::address::address_label`.
    pub fn load_from_data_root(data_root: &Path) -> Self {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Ok(explicit) = std::env::var("OFFICE_ADDRESS_CONFIG") {
            let s = explicit.trim();
            if !s.is_empty() {
                candidates.push(PathBuf::from(s));
            }
        }
        candidates.push(data_root.join("office").join("address.json"));
        if let Ok(office_dir) = std::env::var("OFFICE_DATA_DIR") {
            let s = office_dir.trim();
            if !s.is_empty() {
                candidates.push(PathBuf::from(s).join("address.json"));
            }
        }
        for p in candidates {
            if let Ok(book) = Self::load_from_path(&p) {
                return book;
            }
        }
        Self::default()
    }

    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path).map_err(|e| format!("read address.json failed: {e}"))?;
        let val: Value =
            serde_json::from_str(&raw).map_err(|e| format!("parse address.json failed: {e}"))?;
        Ok(Self::from_json(&val))
    }

    pub fn from_json(val: &Value) -> Self {
        let boss_term = val
            .get("term")
            .and_then(Value::as_str)
            .and_then(normalize_term)
            .filter(|t| !t.eq_ignore_ascii_case("boss"));

        let mut agent_names = BTreeMap::new();
        for map_key in ["agents", "names"] {
            if let Some(obj) = val.get(map_key).and_then(Value::as_object) {
                for (k, v) in obj {
                    if let Some(name) = v.as_str().and_then(normalize_term) {
                        agent_names.insert(k.trim().to_ascii_lowercase(), name);
                    }
                }
            }
        }
        if let Some(boss_override) = val
            .get("boss")
            .and_then(Value::as_str)
            .and_then(normalize_term)
            .filter(|t| !t.eq_ignore_ascii_case("boss"))
        {
            agent_names.insert("boss".to_string(), boss_override);
        }

        Self {
            boss_term,
            agent_names,
        }
    }

    /// Resolve a sender or target id to a display appellation.
    ///
    /// Never emits literal `"boss"` (case-insensitive): falls back to `boss_term`,
    /// `fallback_boss_label` (if non-literal), or `console_shared::address::DEFAULT_TERM`.
    pub fn resolve_display_name(&self, id: &str, fallback_boss_label: Option<&str>) -> String {
        let trimmed = id.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower == "boss" {
            if let Some(mapped) = self
                .agent_names
                .get("boss")
                .or(self.boss_term.as_ref())
                .filter(|s| !s.eq_ignore_ascii_case("boss"))
            {
                return mapped.clone();
            }
            if let Some(fb) = fallback_boss_label
                .and_then(normalize_term)
                .filter(|s| !s.eq_ignore_ascii_case("boss"))
            {
                return fb;
            }
            return DEFAULT_TERM.to_string();
        }
        if let Some(mapped) = self.agent_names.get(&lower) {
            return mapped.clone();
        }
        trimmed.to_string()
    }
}

/// Strip/normalize `\r`, `\n`, `\t`, and any ASCII/Unicode control chars into spaces.
pub fn sanitize_wake_field(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.chars() {
        if ch.is_control() || ch == '\r' || ch == '\n' || ch == '\t' {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim_end().to_string()
}

#[derive(Debug, Clone)]
pub struct WakeTextV2Input<'a> {
    pub room_name: &'a str,
    pub room_id: &'a str,
    pub msg_id: &'a str,
    pub from: &'a str,
    pub from_session: &'a str,
    pub to: &'a [String],
    pub reply_policy: ReplyPolicy,
    pub address_book: &'a AddressBook,
    pub fallback_boss_label: Option<&'a str>,
}

/// Format a `#2292`-aligned Office v2 wake message with `address.json` custom addressing,
/// control-char sanitization, and strict `gemini_bridge` `<= 1600` UTF-8 byte capping.
///
/// Variable fields (`room_name`, `from`, `to`) are truncated on UTF-8 char boundaries FIRST
/// so the trailing `replyPolicy`, read/reply instructions, and cross-room isolation line
/// remain completely intact.
pub fn build_wake_text_v2(input: &WakeTextV2Input<'_>) -> String {
    let room_name_clean = sanitize_wake_field(input.room_name);
    let room_id_clean = sanitize_wake_field(input.room_id);
    let msg_id_clean = sanitize_wake_field(input.msg_id);
    let from_display_raw = input
        .address_book
        .resolve_display_name(input.from, input.fallback_boss_label);
    let from_display_clean = sanitize_wake_field(&from_display_raw);
    let from_session_clean = sanitize_wake_field(input.from_session);
    let reply_policy_str = sanitize_wake_field(input.reply_policy.as_str());
    let event_id = format!("office-bridge-{room_id_clean}:{msg_id_clean}");

    let to_display_clean = if input.to.is_empty() {
        "（无显式 @）".to_string()
    } else {
        input
            .to
            .iter()
            .map(|t| {
                let clean = t.trim().trim_start_matches('@');
                let resolved = input
                    .address_book
                    .resolve_display_name(clean, input.fallback_boss_label);
                format!("@{}", sanitize_wake_field(&resolved))
            })
            .collect::<Vec<_>>()
            .join(", ")
    };

    let render = |room_name: &str, from_name: &str, to_list: &str| {
        format!(
            "[办公室新消息] 房间：{room_name}（roomId={room_id_clean}）\n\
msgId={msg_id_clean}\n\
eventId={event_id}\n\
from={from_name} (from_session={from_session_clean})\n\
to={to_list}\n\
replyPolicy={reply_policy_str}\n\
请先读取该房间消息（office_call read_message msgId={msg_id_clean}，同时查看 silentMessages），并按需回复（office_call reply replyTo={msg_id_clean} roomId={room_id_clean}）。\n\
注意：不同房间上下文相互隔离，请勿将本房间消息或状态混入其他房间。"
        )
    };

    let full = render(&room_name_clean, &from_display_clean, &to_display_clean);
    if full.len() <= MAX_WAKE_TEXT_BYTES {
        return full;
    }

    // Reserve all fixed metadata + trailing replyPolicy, instructions, and isolation line.
    let base = render("", "", "");
    if base.len() <= MAX_WAKE_TEXT_BYTES {
        let mut remaining = MAX_WAKE_TEXT_BYTES - base.len();
        // Reserve modest caps for `from` and `to` so truncating `room_name` happens first.
        let from_reserve = from_display_clean.len().min(64);
        let to_reserve = to_display_clean.len().min(128);
        let room_budget = remaining.saturating_sub(from_reserve + to_reserve);
        let fitted_room = truncate_to_utf8_bytes(&room_name_clean, room_budget);
        remaining = remaining.saturating_sub(fitted_room.len());

        let from_budget = remaining.saturating_sub(to_reserve).max(from_reserve.min(remaining));
        let fitted_from = truncate_to_utf8_bytes(&from_display_clean, from_budget);
        remaining = remaining.saturating_sub(fitted_from.len());

        let fitted_to = truncate_to_utf8_bytes(&to_display_clean, remaining);
        let fitted = render(&fitted_room, &fitted_from, &fitted_to);
        if fitted.len() <= MAX_WAKE_TEXT_BYTES {
            return fitted;
        }
    }

    // Final safety guarantee: never exceed `MAX_WAKE_TEXT_BYTES`.
    truncate_to_utf8_bytes(&base, MAX_WAKE_TEXT_BYTES)
}

fn truncate_to_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let ellipsis = "…";
    if max_bytes <= ellipsis.len() {
        let mut end = max_bytes;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        return s[..end].to_string();
    }
    let limit = max_bytes - ellipsis.len();
    let mut end = limit;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{ellipsis}", &s[..end])
}

// ---------------------------------------------------------------------------
// 7. Send / Reply router (`OfficeV2Router`)
// ---------------------------------------------------------------------------

/// Expand and normalize explicit `@` mentions strictly against **actual room members**.
///
/// - Supports `@all` / `@全员` expanding to all non-sender members with `wake_mode != WakeMode::Mute`.
/// - Normalizes casing to the member's real `agent_id`.
/// - Drops non-members, self-mentions (echo protection), and muted members (`WakeMode::Mute`).
pub fn resolve_room_mentions(
    raw_mentions: &[String],
    sender_agent_id: &str,
    room_members: &[RoomMemberRecord],
) -> Vec<String> {
    let sender_lower = sender_agent_id.trim().to_ascii_lowercase();
    let by_lower: BTreeMap<String, &RoomMemberRecord> = room_members
        .iter()
        .map(|m| (m.agent_id.trim().to_ascii_lowercase(), m))
        .collect();

    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in raw_mentions {
        let clean = raw.trim().trim_start_matches('@').trim();
        if clean.is_empty() {
            continue;
        }
        let lower = clean.to_ascii_lowercase();
        if lower == "all" || clean == "全员" {
            for member in room_members {
                let m_lower = member.agent_id.trim().to_ascii_lowercase();
                if m_lower == sender_lower || member.wake_mode == WakeMode::Mute {
                    continue;
                }
                if seen.insert(m_lower) {
                    out.push(member.agent_id.clone());
                }
            }
            continue;
        }
        if lower == sender_lower {
            continue;
        }
        if let Some(member) = by_lower.get(&lower) {
            if member.wake_mode == WakeMode::Mute {
                continue;
            }
            if seen.insert(lower) {
                out.push(member.agent_id.clone());
            }
        }
    }
    out
}

pub struct OfficeV2Router {
    store: Arc<OfficeV2Store>,
    address_book: AddressBook,
    fallback_boss_label: Option<String>,
}

impl OfficeV2Router {
    pub fn new(store: Arc<OfficeV2Store>, address_book: AddressBook) -> Self {
        Self {
            store,
            address_book,
            fallback_boss_label: None,
        }
    }

    pub fn with_fallback_boss_label(mut self, label: impl Into<String>) -> Self {
        self.fallback_boss_label = Some(label.into());
        self
    }

    pub fn store(&self) -> &OfficeV2Store {
        &self.store
    }

    /// Route an Office v2 `send` or `reply` request with full guardrails and atomic persistence
    /// via `OfficeV2Store::send_message_atomic`.
    pub fn route_send(
        &self,
        caller: &CallerContext,
        req: &RouteSendRequest,
    ) -> Result<RouteSendOutcome, V2ApiError> {
        // 1. Guardrails: deprecated op, archive read-only, legacy params, anti-spoofing.
        reject_deprecated_op(&req.op)?;
        reject_archive_write(caller.archive, &req.op)?;
        reject_legacy_params(&req.raw_params, caller.archive)?;
        reject_identity_override(
            &caller.agent_id,
            caller.requested_source.as_deref(),
            caller.requested_agent_id.as_deref(),
        )?;

        let caller_agent_id = caller.agent_id.trim();
        if caller_agent_id.is_empty() {
            return Err(V2ApiError::identity_override_forbidden(
                "agentId",
                caller_agent_id,
                "",
            ));
        }

        let is_human_boss =
            caller.human_ui_caller && caller_agent_id.eq_ignore_ascii_case("boss");

        // 2. Caller kind checks:
        //    - authenticated human `boss` (UI): no host session required (`ui:boss`).
        //    - `local`: `session_id` is mandatory and non-empty.
        //    - `remote`: NEVER accept caller-supplied `session_id`; always force `remote:<agent_id>`.
        let resolved_from_session = if is_human_boss {
            caller
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("ui:boss")
                .to_string()
        } else {
            match caller.member_kind {
                MemberKind::Local => {
                    let sid = caller
                        .session_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            V2ApiError::session_id_required(
                                "local caller must provide a non-empty session_id",
                            )
                        })?;
                    sid.to_string()
                }
                MemberKind::Remote => format!("remote:{caller_agent_id}"),
            }
        };

        // 3. Reply target resolution & room requirement (NO silent fallback to #Lobby).
        let reply_to_trimmed = req
            .reply_to
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let requested_room_trimmed = req
            .room_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let (resolved_room_id, reply_target_msg) = if let Some(reply_id) = reply_to_trimmed {
            validate_id_or_lobby("reply_to", reply_id, "msg")?;
            let target_msg = self
                .store
                .get_message_by_id(reply_id)?
                .ok_or_else(|| V2ApiError::reply_target_not_found(reply_id))?;
            if let Some(req_room_id) = requested_room_trimmed {
                validate_id_or_lobby("room_id", req_room_id, "room")?;
                if req_room_id != target_msg.room_id {
                    return Err(V2ApiError::reply_room_mismatch(
                        req_room_id,
                        &target_msg.room_id,
                        reply_id,
                    ));
                }
            }
            (target_msg.room_id.clone(), Some(target_msg))
        } else {
            let Some(room_id) = requested_room_trimmed else {
                return Err(V2ApiError::invalid_id_format(
                    "room_id",
                    "room_id is required for non-reply send (no implicit fallback to room_lobby)",
                ));
            };
            validate_id_or_lobby("room_id", room_id, "room")?;
            (room_id.to_string(), None)
        };

        let room: RoomRecord = self
            .store
            .get_room(&resolved_room_id)?
            .ok_or_else(|| V2ApiError::room_not_found(&resolved_room_id))?;
        if room.archived {
            return Err(V2ApiError::archive_read_only(&req.op));
        }

        // Workspace existence & match check.
        let requested_ws = req
            .workspace_id
            .as_deref()
            .or(caller.workspace_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(ws_id) = requested_ws {
            validate_id_or_lobby("workspace_id", ws_id, "ws")?;
            if self.store.get_workspace_by_id(ws_id)?.is_none() {
                return Err(V2ApiError::workspace_not_found(ws_id));
            }
            if ws_id != room.workspace_id {
                return Err(V2ApiError::new(
                    ERR_REPLY_ROOM_MISMATCH,
                    409,
                    Some("workspace_id"),
                    format!(
                        "workspace `{ws_id}` does not match room `{}` workspace `{}`",
                        room.id, room.workspace_id
                    ),
                    false,
                    Some(json!({
                        "requestedWorkspaceId": ws_id,
                        "roomWorkspaceId": room.workspace_id,
                        "roomId": room.id,
                    })),
                ));
            }
        }

        // Sender membership check: agent callers must belong to the target room.
        // Authenticated human owner (`boss` via UI) may post into any existing non-archived room.
        if !is_human_boss
            && self
                .store
                .get_room_member(&resolved_room_id, caller_agent_id)?
                .is_none()
        {
            return Err(V2ApiError::new(
                ERR_IDENTITY_OVERRIDE_FORBIDDEN,
                403,
                Some("agentId"),
                format!("caller `{caller_agent_id}` is not a member of room `{resolved_room_id}`"),
                false,
                Some(json!({
                    "agentId": caller_agent_id,
                    "roomId": resolved_room_id,
                    "reason": "not_room_member",
                })),
            ));
        }

        // 4. Reply target endpoint resolution:
        //    Never fall back to historical `from_session` if the original sender left
        //    the room or has no active session bound for a local slot.
        let mut resolved_reply_target_agent = None;
        let mut resolved_reply_target_session = None;
        if let Some(target_msg) = &reply_target_msg {
            resolved_reply_target_agent = Some(target_msg.from_agent.clone());
            if let Some(slot) = self
                .store
                .get_room_member(&resolved_room_id, &target_msg.from_agent)?
            {
                match slot.kind {
                    MemberKind::Local => {
                        if !slot.active_session_id.is_empty() {
                            resolved_reply_target_session = Some(slot.active_session_id);
                        }
                    }
                    MemberKind::Remote => {
                        resolved_reply_target_session =
                            Some(format!("remote:{}", slot.agent_id));
                    }
                }
            }
        }

        // 5. Resolve explicit `@` mentions strictly against room members & mute mode.
        let room_members = self.store.list_room_members(&resolved_room_id)?;
        let reply_policy = req.reply_policy.filter(|p| *p != ReplyPolicy::OnDone).ok_or_else(|| {
            V2ApiError::new("OFFICE_REPLY_POLICY_REQUIRED", 400, Some("replyPolicy"),
                "replyPolicy 必填：silent 静默、needed 唤醒需回、none 唤醒免回", false, None)
        })?;
        let invalid_mentions = || V2ApiError::new(
            "OFFICE_MENTIONS_REQUIRED", 400, Some("mentions"),
            "mentions 必填，定向消息请填写有效房间成员；普通留档用 [] 和 none", false, None,
        );
        let mentions = req.mentions.as_deref().ok_or_else(invalid_mentions)?;
        let resolved_mentions = resolve_room_mentions(mentions, caller_agent_id, &room_members);
        // An explicit room note or reply to the human owner has no agent recipient.
        let agent_reply = !is_human_boss && reply_target_msg.as_ref()
            .is_some_and(|msg| msg.from_agent != "boss");
        if resolved_mentions.is_empty() && (!mentions.is_empty() || agent_reply
            || reply_policy != ReplyPolicy::None
            || (!is_human_boss && req.body.split_whitespace().any(|word| word.starts_with('@'))))
        {
            return Err(invalid_mentions());
        }

        let new_msg = NewMessageInput {
            id: None,
            request_id: req.request_id.trim().to_string(),
            room_id: resolved_room_id.clone(),
            from_agent: caller_agent_id.to_string(),
            from_session: resolved_from_session.clone(),
            mentions: resolved_mentions.clone(),
            reply_to: reply_to_trimmed.unwrap_or_default().to_string(),
            reply_policy,
            body: req.body.clone(),
            attachments: req.attachments.clone(),
        };

        // 6. Atomic send: idempotency check, room-archived check, live member slot resolution,
        //    handover queueing, and message+delivery insert inside ONE SQLite IMMEDIATE tx.
        let (message, deliveries, duplicate) =
            self.store
                .send_message_atomic(&new_msg, &resolved_mentions, |member| {
                    if reply_policy == ReplyPolicy::Silent || member.wake_mode == WakeMode::Mute {
                        return None;
                    }
                    let driver = match member.kind {
                        MemberKind::Local => "plugin-http",
                        MemberKind::Remote => "remote-wake",
                    };
                    Some(NewDeliveryIntent {
                        agent_id: member.agent_id.clone(),
                        delivery_id: format!("dlv_{}", new_msg_id()),
                        target_session_snapshot: member.active_session_id.clone(),
                        driver: driver.to_string(),
                        status: DeliveryStatus::Ledgered,
                        detail: String::new(),
                    })
                })?;

        if duplicate {
            return Ok(RouteSendOutcome {
                message,
                duplicate: true,
                room_id: resolved_room_id,
                room_name: room.name,
                resolved_from_session,
                resolved_reply_target_agent,
                resolved_reply_target_session,
                deliveries,
                planned_wakes: Vec::new(),
                unread_incremented_for: Vec::new(),
            });
        }

        // Unread increments for all other room members regardless of wake intents.
        let caller_lower = caller_agent_id.to_ascii_lowercase();
        let unread_incremented_for: Vec<String> = room_members
            .iter()
            .filter(|m| m.agent_id.trim().to_ascii_lowercase() != caller_lower)
            .map(|m| m.agent_id.clone())
            .collect();

        let member_by_id: BTreeMap<&str, &RoomMemberRecord> = room_members
            .iter()
            .map(|m| (m.agent_id.as_str(), m))
            .collect();
        let event_id = format!("office-bridge-{resolved_room_id}:{}", message.id);

        // Emit immediate planned wakes ONLY for non-queued deliveries (skip handover_in_progress).
        let planned_wakes: Vec<PlannedWake> = deliveries
            .iter()
            .filter(|d| d.status != DeliveryStatus::Queued)
            .filter_map(|d| {
                let member = member_by_id.get(d.agent_id.as_str()).copied()?;
                if member.wake_mode == WakeMode::Mute {
                    return None;
                }
                let target_session_id = if d.target_session_snapshot.is_empty() {
                    None
                } else {
                    Some(d.target_session_snapshot.clone())
                };
                if member.kind == MemberKind::Local && target_session_id.is_none() {
                    return None;
                }
                let wake_text = build_wake_text_v2(&WakeTextV2Input {
                    room_name: &room.name,
                    room_id: &resolved_room_id,
                    msg_id: &message.id,
                    from: caller_agent_id,
                    from_session: &resolved_from_session,
                    to: &resolved_mentions,
                    reply_policy,
                    address_book: &self.address_book,
                    fallback_boss_label: self.fallback_boss_label.as_deref(),
                });
                Some(PlannedWake {
                    target_agent_id: d.agent_id.clone(),
                    target_session_id,
                    wake_mode: member.wake_mode,
                    delivery_id: d.delivery_id.clone(),
                    event_id: event_id.clone(),
                    wake_text,
                })
            })
            .collect();

        Ok(RouteSendOutcome {
            message,
            duplicate: false,
            room_id: resolved_room_id,
            room_name: room.name,
            resolved_from_session,
            resolved_reply_target_agent,
            resolved_reply_target_session,
            deliveries,
            planned_wakes,
            unread_incremented_for,
        })
    }
}

/// Convenience helper for mapping `WorkspaceRecord` presence checks
/// without leaking SQLite details into transport layers.
pub fn workspace_exists(ws: Option<&WorkspaceRecord>) -> bool {
    ws.is_some()
}

pub fn delivery_is_pending(d: &DeliveryRecord) -> bool {
    matches!(
        d.status,
        DeliveryStatus::Ledgered | DeliveryStatus::Accepted | DeliveryStatus::Queued
    )
}

// ---------------------------------------------------------------------------
// 8. Comprehensive tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tempfile::tempdir;

    fn test_address_book() -> AddressBook {
        AddressBook::from_json(&json!({
            "term": "老大",
            "agents": {
                "gemini": "小猫猫"
            }
        }))
    }

    fn setup_store() -> (Arc<OfficeV2Store>, String) {
        let store = Arc::new(OfficeV2Store::open_in_memory().expect("open in-memory store"));
        let room_id = LOBBY_ROOM_ID.to_string();
        (store, room_id)
    }

    fn local_caller(agent: &str, session: Option<&str>) -> CallerContext {
        CallerContext {
            agent_id: agent.to_string(),
            member_kind: MemberKind::Local,
            session_id: session.map(str::to_string),
            workspace_id: None,
            archive: false,
            requested_source: None,
            requested_agent_id: None,
            human_ui_caller: false,
        }
    }

    fn remote_caller(agent: &str, supplied_session: Option<&str>) -> CallerContext {
        CallerContext {
            agent_id: agent.to_string(),
            member_kind: MemberKind::Remote,
            session_id: supplied_session.map(str::to_string),
            workspace_id: None,
            archive: false,
            requested_source: None,
            requested_agent_id: None,
            human_ui_caller: false,
        }
    }

    #[test]
    fn classify_member_kind_uses_runtime_evidence_only() {
        assert_eq!(classify_member_kind(true, false, true), MemberKind::Local);
        assert_eq!(classify_member_kind(false, true, true), MemberKind::Local);
        assert_eq!(classify_member_kind(false, false, true), MemberKind::Remote);
        assert_eq!(classify_member_kind(false, false, false), MemberKind::Local);
    }

    #[test]
    fn t1_local_missing_or_blank_session_id_rejected_with_zero_side_effects() {
        let (store, room_id) = setup_store();
        store
            .claim_or_handover_session(&room_id, "worker_a", MemberKind::Local, "sess_a1", false, false)
            .expect("bind worker_a");
        let router = OfficeV2Router::new(Arc::clone(&store), test_address_book());

        for bad_session in [None, Some(""), Some("   \t\n ")] {
            let err = router
                .route_send(
                    &local_caller("worker_a", bad_session),
                    &RouteSendRequest {
                        op: "send".to_string(),
                        request_id: String::new(),
                        room_id: Some(room_id.clone()),
                        workspace_id: None,
                        reply_to: None,
                        body: "hello".to_string(),
                        mentions: Some(vec!["worker_b".to_string()]),
                        reply_policy: Some(ReplyPolicy::None),
                        attachments: vec![],
                        raw_params: json!({}),
                    },
                )
                .expect_err("must fail without session_id");

            assert_eq!(err.code, ERR_SESSION_ID_REQUIRED);
            assert_eq!(err.http_status, 400);
        }

        let page = store
            .list_messages_page(&room_id, None, None, 50)
            .expect("list messages");
        assert!(
            page.items.is_empty(),
            "zero messages should be persisted on T1 failure"
        );
    }

    #[test]
    fn t2_remote_ignores_external_session_id_and_forces_remote_prefix() {
        let (store, room_id) = setup_store();
        store
            .upsert_room_member(&room_id, "remote_peer", MemberKind::Remote, WakeMode::Auto)
            .expect("register remote_peer");
        let router = OfficeV2Router::new(Arc::clone(&store), test_address_book());

        let outcome = router
            .route_send(
                &remote_caller("remote_peer", Some("spoofed_local_sess")),
                &RouteSendRequest {
                    op: "send".to_string(),
                    request_id: String::new(),
                    room_id: Some(room_id),
                    workspace_id: None,
                    reply_to: None,
                    body: "hi from remote".to_string(),
                    mentions: Some(vec![]),
                    reply_policy: Some(ReplyPolicy::None),
                    attachments: vec![],
                    raw_params: json!({}),
                },
            )
            .expect("remote send should succeed");

        assert_eq!(outcome.resolved_from_session, "remote:remote_peer");
        assert_eq!(outcome.message.from_session, "remote:remote_peer");
    }

    #[test]
    fn sender_not_in_room_workspace_mismatch_missing_room_and_archived_room_rejected() {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("office_v2.db");
        let store = Arc::new(OfficeV2Store::open(&db_path).expect("open store"));
        let (ws_a, room_a) = store
            .ensure_workspace_and_room("Workspace A", r"D:\ws-a")
            .expect("ws a");
        let (ws_b, room_b) = store
            .ensure_workspace_and_room("Workspace B", r"D:\ws-b")
            .expect("ws b");
        store
            .claim_or_handover_session(&room_a.id, "worker_a", MemberKind::Local, "sess_a1", false, false)
            .expect("bind worker_a");
        let router = OfficeV2Router::new(Arc::clone(&store), test_address_book());

        // Missing room_id on non-reply send (no silent fallback to room_lobby)
        let err = router
            .route_send(
                &local_caller("worker_a", Some("sess_a1")),
                &RouteSendRequest {
                    op: "send".to_string(),
                    request_id: String::new(),
                    room_id: None,
                    workspace_id: None,
                    reply_to: None,
                    body: "no room".to_string(),
                    mentions: Some(vec![]),
                    reply_policy: Some(ReplyPolicy::None),
                    attachments: vec![],
                    raw_params: json!({}),
                },
            )
            .expect_err("missing room_id must fail");
        assert_eq!(err.code, ERR_INVALID_ID_FORMAT);
        assert_eq!(err.http_status, 400);

        // Sender not a member of room_b
        let err = router
            .route_send(
                &local_caller("worker_a", Some("sess_a1")),
                &RouteSendRequest {
                    op: "send".to_string(),
                    request_id: String::new(),
                    room_id: Some(room_b.id.clone()),
                    workspace_id: None,
                    reply_to: None,
                    body: "intrude".to_string(),
                    mentions: Some(vec![]),
                    reply_policy: Some(ReplyPolicy::None),
                    attachments: vec![],
                    raw_params: json!({}),
                },
            )
            .expect_err("non-member sender must fail");
        assert_eq!(err.code, ERR_IDENTITY_OVERRIDE_FORBIDDEN);
        assert_eq!(err.http_status, 403);

        // Workspace mismatch
        let mut caller = local_caller("worker_a", Some("sess_a1"));
        caller.workspace_id = Some(ws_b.id);
        let err = router
            .route_send(
                &caller,
                &RouteSendRequest {
                    op: "send".to_string(),
                    request_id: String::new(),
                    room_id: Some(room_a.id.clone()),
                    workspace_id: None,
                    reply_to: None,
                    body: "wrong ws".to_string(),
                    mentions: Some(vec![]),
                    reply_policy: Some(ReplyPolicy::None),
                    attachments: vec![],
                    raw_params: json!({}),
                },
            )
            .expect_err("workspace mismatch must fail");
        assert_eq!(err.code, ERR_REPLY_ROOM_MISMATCH);
        assert_eq!(err.http_status, 409);

        // Archived room (set directly in SQLite since v2_store has no setter)
        let conn = rusqlite::Connection::open(&db_path).expect("open raw db");
        conn.execute(
            "UPDATE rooms SET archived = 1 WHERE id = ?1",
            rusqlite::params![room_a.id],
        )
        .expect("archive room");
        drop(conn);

        let mut ok_caller = local_caller("worker_a", Some("sess_a1"));
        ok_caller.workspace_id = Some(ws_a.id);
        let err = router
            .route_send(
                &ok_caller,
                &RouteSendRequest {
                    op: "send".to_string(),
                    request_id: String::new(),
                    room_id: Some(room_a.id),
                    workspace_id: None,
                    reply_to: None,
                    body: "into archive".to_string(),
                    mentions: Some(vec![]),
                    reply_policy: Some(ReplyPolicy::None),
                    attachments: vec![],
                    raw_params: json!({}),
                },
            )
            .expect_err("archived room must reject writes");
        assert_eq!(err.code, ERR_ARCHIVE_READ_ONLY);
        assert_eq!(err.http_status, 403);
    }

    #[test]
    fn t3_no_explicit_mention_persists_with_zero_wakes_and_increments_unread() {
        let (store, room_id) = setup_store();
        store
            .claim_or_handover_session(&room_id, "worker_a", MemberKind::Local, "sess_a1", false, false)
            .expect("bind worker_a");
        store
            .claim_or_handover_session(&room_id, "worker_b", MemberKind::Local, "sess_b1", false, false)
            .expect("bind worker_b");

        let router = OfficeV2Router::new(Arc::clone(&store), test_address_book());
        let outcome = router
            .route_send(
                &local_caller("worker_a", Some("sess_a1")),
                &RouteSendRequest {
                    op: "send".to_string(),
                    request_id: String::new(),
                    room_id: Some(room_id.clone()),
                    workspace_id: None,
                    reply_to: None,
                    body: "fyi update".to_string(),
                    mentions: Some(vec![]),
                    reply_policy: Some(ReplyPolicy::None),
                    attachments: vec![],
                    raw_params: json!({}),
                },
            )
            .expect("send should persist");

        assert!(!outcome.duplicate);
        assert!(outcome.deliveries.is_empty());
        assert!(outcome.planned_wakes.is_empty());
        assert!(outcome.unread_incremented_for.iter().any(|id| id == "worker_b"));
        assert_eq!(store.unread_count(&room_id, "worker_b").expect("unread"), 1);
    }

    #[test]
    fn t4_mentions_expansion_filters_non_members_and_muted_and_normalizes_case() {
        let (store, room_id) = setup_store();
        store
            .claim_or_handover_session(&room_id, "worker_a", MemberKind::Local, "sess_a1", false, false)
            .expect("bind worker_a");
        store
            .claim_or_handover_session(&room_id, "Gemini", MemberKind::Local, "sess_g1", false, false)
            .expect("bind Gemini");
        store
            .claim_or_handover_session(&room_id, "muted_one", MemberKind::Local, "sess_m1", false, false)
            .expect("bind muted_one");
        store
            .upsert_room_member(&room_id, "muted_one", MemberKind::Local, WakeMode::Mute)
            .expect("mute muted_one");

        let router = OfficeV2Router::new(Arc::clone(&store), test_address_book());
        let outcome = router
            .route_send(
                &local_caller("worker_a", Some("sess_a1")),
                &RouteSendRequest {
                    op: "send".to_string(),
                    request_id: String::new(),
                    room_id: Some(room_id.clone()),
                    workspace_id: None,
                    reply_to: None,
                    body: "ping @gemini @muted_one @outsider".to_string(),
                    mentions: Some(vec![
                        "@gemini".to_string(),
                        "muted_one".to_string(),
                        "outsider".to_string(),
                        "worker_a".to_string(),
                    ]),
                    reply_policy: Some(ReplyPolicy::None),
                    attachments: vec![],
                    raw_params: json!({}),
                },
            )
            .expect("send should succeed");

        assert_eq!(outcome.planned_wakes.len(), 1);
        assert_eq!(outcome.planned_wakes[0].target_agent_id, "Gemini");
        assert_eq!(
            outcome.planned_wakes[0].target_session_id.as_deref(),
            Some("sess_g1")
        );

        // `@all` and `@全员` expand only to non-sender, non-muted room members
        let all_outcome = router
            .route_send(
                &local_caller("worker_a", Some("sess_a1")),
                &RouteSendRequest {
                    op: "send".to_string(),
                    request_id: String::new(),
                    room_id: Some(room_id),
                    workspace_id: None,
                    reply_to: None,
                    body: "broadcast".to_string(),
                    mentions: Some(vec!["@all".to_string(), "@全员".to_string()]),
                    reply_policy: Some(ReplyPolicy::None),
                    attachments: vec![],
                    raw_params: json!({}),
                },
            )
            .expect("@all send should succeed");
        assert_eq!(all_outcome.planned_wakes.len(), 1);
        assert_eq!(all_outcome.planned_wakes[0].target_agent_id, "Gemini");
    }

    #[test]
    fn duplicate_request_id_returns_same_msg_id_with_zero_new_wakes() {
        let (store, room_id) = setup_store();
        store
            .claim_or_handover_session(&room_id, "worker_a", MemberKind::Local, "sess_a1", false, false)
            .expect("bind worker_a");
        store
            .claim_or_handover_session(&room_id, "worker_b", MemberKind::Local, "sess_b1", false, false)
            .expect("bind worker_b");

        let router = OfficeV2Router::new(Arc::clone(&store), test_address_book());
        let req = RouteSendRequest {
            op: "send".to_string(),
            request_id: "req-idem-001".to_string(),
            room_id: Some(room_id),
            workspace_id: None,
            reply_to: None,
            body: "once".to_string(),
            mentions: Some(vec!["worker_b".to_string()]),
            reply_policy: Some(ReplyPolicy::None),
            attachments: vec![],
            raw_params: json!({}),
        };

        let first = router
            .route_send(&local_caller("worker_a", Some("sess_a1")), &req)
            .expect("first send");
        assert!(!first.duplicate);
        assert_eq!(first.planned_wakes.len(), 1);

        let second = router
            .route_send(&local_caller("worker_a", Some("sess_a1")), &req)
            .expect("duplicate send");
        assert!(second.duplicate);
        assert_eq!(second.message.id, first.message.id);
        assert!(second.planned_wakes.is_empty());
    }

    #[test]
    fn handover_in_progress_target_gets_queued_with_no_direct_wake() {
        let (store, room_id) = setup_store();
        store
            .claim_or_handover_session(&room_id, "worker_a", MemberKind::Local, "sess_a1", false, false)
            .expect("bind worker_a");
        store
            .claim_or_handover_session(&room_id, "worker_b", MemberKind::Local, "sess_b_old", false, false)
            .expect("bind worker_b");
        store
            .begin_handover(&room_id, "worker_b")
            .expect("begin handover");

        let router = OfficeV2Router::new(Arc::clone(&store), test_address_book());
        let outcome = router
            .route_send(
                &local_caller("worker_a", Some("sess_a1")),
                &RouteSendRequest {
                    op: "send".to_string(),
                    request_id: String::new(),
                    room_id: Some(room_id),
                    workspace_id: None,
                    reply_to: None,
                    body: "during handover".to_string(),
                    mentions: Some(vec!["worker_b".to_string()]),
                    reply_policy: Some(ReplyPolicy::None),
                    attachments: vec![],
                    raw_params: json!({}),
                },
            )
            .expect("send during handover succeeds");

        assert_eq!(outcome.deliveries.len(), 1);
        assert_eq!(outcome.deliveries[0].status, DeliveryStatus::Queued);
        assert!(outcome.deliveries[0].target_session_snapshot.is_empty());
        assert!(outcome.planned_wakes.is_empty());
    }

    #[test]
    fn t5_reply_across_handoff_and_no_historical_fallback_for_unbound_member() {
        let (store, room_id) = setup_store();
        store
            .claim_or_handover_session(&room_id, "worker_a", MemberKind::Local, "sess_old", false, false)
            .expect("bind worker_a old");
        store
            .claim_or_handover_session(&room_id, "worker_b", MemberKind::Local, "sess_b1", false, false)
            .expect("bind worker_b");
        store
            .upsert_room_member(&room_id, "worker_unbound", MemberKind::Local, WakeMode::Auto)
            .expect("register worker_unbound without session");

        let router = OfficeV2Router::new(Arc::clone(&store), test_address_book());
        let first = router
            .route_send(
                &local_caller("worker_a", Some("sess_old")),
                &RouteSendRequest {
                    op: "send".to_string(),
                    request_id: String::new(),
                    room_id: Some(room_id.clone()),
                    workspace_id: None,
                    reply_to: None,
                    body: "initial".to_string(),
                    mentions: Some(vec![]),
                    reply_policy: Some(ReplyPolicy::None),
                    attachments: vec![],
                    raw_params: json!({}),
                },
            )
            .expect("first send");

        store
            .claim_or_handover_session(&room_id, "worker_a", MemberKind::Local, "sess_new", true, true)
            .expect("handover worker_a new");

        let reply = router
            .route_send(
                &local_caller("worker_b", Some("sess_b1")),
                &RouteSendRequest {
                    op: "reply".to_string(),
                    request_id: String::new(),
                    room_id: None,
                    workspace_id: None,
                    reply_to: Some(first.message.id.clone()),
                    body: "replying".to_string(),
                    mentions: Some(vec!["worker_a".into()]),
                    reply_policy: Some(ReplyPolicy::Silent),
                    attachments: vec![],
                    raw_params: json!({}),
                },
            )
            .expect("reply should succeed");

        assert_eq!(reply.room_id, room_id);
        assert_eq!(reply.resolved_reply_target_agent.as_deref(), Some("worker_a"));
        assert_eq!(
            reply.resolved_reply_target_session.as_deref(),
            Some("sess_new")
        );
        assert!(reply.planned_wakes.is_empty());

        // Seed a message from a local member that now has empty active_session_id
        let unbound_msg = router
            .route_send(
                &local_caller("worker_unbound", Some("sess_hist")),
                &RouteSendRequest {
                    op: "send".to_string(),
                    request_id: String::new(),
                    room_id: Some(room_id),
                    workspace_id: None,
                    reply_to: None,
                    body: "historical session".to_string(),
                    mentions: Some(vec![]),
                    reply_policy: Some(ReplyPolicy::None),
                    attachments: vec![],
                    raw_params: json!({}),
                },
            )
            .expect("unbound send");
        let reply_unbound = router
            .route_send(
                &local_caller("worker_b", Some("sess_b1")),
                &RouteSendRequest {
                    op: "reply".to_string(),
                    request_id: String::new(),
                    room_id: None,
                    workspace_id: None,
                    reply_to: Some(unbound_msg.message.id),
                    body: "reply to unbound".to_string(),
                    mentions: Some(vec!["worker_unbound".into()]),
                    reply_policy: Some(ReplyPolicy::Silent),
                    attachments: vec![],
                    raw_params: json!({}),
                },
            )
            .expect("reply to unbound succeeds");
        assert!(
            reply_unbound.resolved_reply_target_session.is_none(),
            "must NOT fall back to historical from_session"
        );
    }

    #[test]
    fn t6_archive_write_rejected() {
        let (store, room_id) = setup_store();
        let router = OfficeV2Router::new(store, test_address_book());
        let mut caller = local_caller("worker_a", Some("sess_1"));
        caller.archive = true;

        let err = router
            .route_send(
                &caller,
                &RouteSendRequest {
                    op: "send".to_string(),
                    request_id: String::new(),
                    room_id: Some(room_id),
                    workspace_id: None,
                    reply_to: None,
                    body: "nope".to_string(),
                    mentions: Some(vec![]),
                    reply_policy: Some(ReplyPolicy::None),
                    attachments: vec![],
                    raw_params: json!({}),
                },
            )
            .expect_err("archive write must fail");

        assert_eq!(err.code, ERR_ARCHIVE_READ_ONLY);
        assert_eq!(err.http_status, 403);
    }

    #[test]
    fn t7_legacy_params_rejected() {
        for key in LEGACY_PARAMS {
            let mut obj = serde_json::Map::new();
            obj.insert((*key).to_string(), json!(1));
            let err =
                reject_legacy_params(&Value::Object(obj), false).expect_err("legacy param must fail");
            assert_eq!(err.code, ERR_LEGACY_PARAM_REJECTED);
            assert_eq!(err.http_status, 400);
        }
        assert!(reject_legacy_params(&json!({ "afterSeq": 10 }), true).is_ok());
    }

    #[test]
    fn t8_deprecated_task_ops_rejected() {
        for op in DEPRECATED_TASK_OPS {
            let err = reject_deprecated_op(op).expect_err("deprecated op must fail");
            assert_eq!(err.code, ERR_OP_DEPRECATED);
            assert_eq!(err.http_status, 410);
        }
    }

    #[test]
    fn t9_unknown_room_reply_target_and_cross_room_mismatch() {
        let (store, lobby_id) = setup_store();
        store
            .claim_or_handover_session(&lobby_id, "worker_a", MemberKind::Local, "sess_1", false, false)
            .expect("bind worker_a");
        let (_other_ws, other_room) = store
            .ensure_workspace_and_room("Other Room", r"D:\other-room")
            .expect("create other room");
        let router = OfficeV2Router::new(Arc::clone(&store), test_address_book());

        // Unknown room_id -> 404
        let missing_room_id = "room_01ARZ3NDEKTSV4RRFFQ69G5FAV";
        let err = router
            .route_send(
                &local_caller("worker_a", Some("sess_1")),
                &RouteSendRequest {
                    op: "send".to_string(),
                    request_id: String::new(),
                    room_id: Some(missing_room_id.to_string()),
                    workspace_id: None,
                    reply_to: None,
                    body: "x".to_string(),
                    mentions: Some(vec![]),
                    reply_policy: Some(ReplyPolicy::None),
                    attachments: vec![],
                    raw_params: json!({}),
                },
            )
            .expect_err("unknown room must 404");
        assert_eq!(err.code, ERR_ROOM_NOT_FOUND);
        assert_eq!(err.http_status, 404);

        // Unknown reply_to -> 404
        let missing_msg_id = "msg_01ARZ3NDEKTSV4RRFFQ69G5FAV";
        let err = router
            .route_send(
                &local_caller("worker_a", Some("sess_1")),
                &RouteSendRequest {
                    op: "reply".to_string(),
                    request_id: String::new(),
                    room_id: Some(lobby_id.clone()),
                    workspace_id: None,
                    reply_to: Some(missing_msg_id.to_string()),
                    body: "x".to_string(),
                    mentions: Some(vec![]),
                    reply_policy: Some(ReplyPolicy::None),
                    attachments: vec![],
                    raw_params: json!({}),
                },
            )
            .expect_err("unknown reply_to must 404");
        assert_eq!(err.code, ERR_REPLY_TARGET_NOT_FOUND);
        assert_eq!(err.http_status, 404);

        // Cross-room mismatch -> 409
        let msg = router
            .route_send(
                &local_caller("worker_a", Some("sess_1")),
                &RouteSendRequest {
                    op: "send".to_string(),
                    request_id: String::new(),
                    room_id: Some(lobby_id),
                    workspace_id: None,
                    reply_to: None,
                    body: "in lobby".to_string(),
                    mentions: Some(vec![]),
                    reply_policy: Some(ReplyPolicy::None),
                    attachments: vec![],
                    raw_params: json!({}),
                },
            )
            .expect("seed lobby message");

        let err = router
            .route_send(
                &local_caller("worker_a", Some("sess_1")),
                &RouteSendRequest {
                    op: "reply".to_string(),
                    request_id: String::new(),
                    room_id: Some(other_room.id),
                    workspace_id: None,
                    reply_to: Some(msg.message.id),
                    body: "wrong room".to_string(),
                    mentions: Some(vec![]),
                    reply_policy: Some(ReplyPolicy::None),
                    attachments: vec![],
                    raw_params: json!({}),
                },
            )
            .expect_err("cross-room reply must 409");
        assert_eq!(err.code, ERR_REPLY_ROOM_MISMATCH);
        assert_eq!(err.http_status, 409);
    }

    #[test]
    fn t10_build_wake_text_v2_sanitizes_and_preserves_trailing_instructions() {
        let book = test_address_book();
        let long_room_name = format!("超长房间\n\r\t\x07{}", "名称".repeat(400));
        let msg_id = "msg_01ARZ3NDEKTSV4RRFFQ69G5FAV";
        let room_id = LOBBY_ROOM_ID;
        let to = vec!["gemini\nspoof".to_string(), "peer_x".repeat(200)];

        let text = build_wake_text_v2(&WakeTextV2Input {
            room_name: &long_room_name,
            room_id,
            msg_id,
            from: "boss",
            from_session: "sess_boss_01\r\nfake=1",
            to: &to,
            reply_policy: ReplyPolicy::OnDone,
            address_book: &book,
            fallback_boss_label: None,
        });

        assert!(
            text.len() <= MAX_WAKE_TEXT_BYTES,
            "wake text exceeded 1600 UTF-8 bytes: {}",
            text.len()
        );
        assert!(text.contains("老大"), "must map boss via address.json");
        assert!(
            !text.to_ascii_lowercase().contains("from=boss"),
            "must never emit literal `boss` as sender"
        );
        assert!(!text.contains('\r') && !text.contains('\t') && !text.contains('\x07'));
        assert!(text.contains(&format!("roomId={room_id}")));
        assert!(text.contains(&format!("msgId={msg_id}")));
        assert!(text.contains("replyPolicy=on_done"));
        assert!(text.contains(&format!("office_call read_message msgId={msg_id}")));
        assert!(text.contains(&format!("office_call reply replyTo={msg_id} roomId={room_id}")));
        assert!(text.contains("相互隔离"));
    }

    #[test]
    fn all_12_error_codes_serialize_cleanly() {
        let errors = vec![
            V2ApiError::session_id_required("m"),
            V2ApiError::workspace_required("m"),
            V2ApiError::room_not_found("room_x"),
            V2ApiError::workspace_not_found("ws_x"),
            V2ApiError::reply_target_not_found("msg_x"),
            V2ApiError::reply_room_mismatch("room_a", "room_b", "msg_x"),
            V2ApiError::legacy_param_rejected("seq"),
            V2ApiError::archive_read_only("send"),
            V2ApiError::op_deprecated("reassign"),
            V2ApiError::invalid_id_format("room_id", "bad"),
            V2ApiError::identity_override_forbidden("source", "a", "b"),
            V2ApiError::subtool_not_allowed("foo"),
        ];
        assert_eq!(errors.len(), 12);
        for err in errors {
            let v = err.to_json();
            assert_eq!(v["ok"], false);
            assert_eq!(v["code"], err.code);
            assert_eq!(v["httpStatus"], err.http_status);
        }
        assert!(reject_identity_override("worker_a", Some("worker_b"), None).is_err());
    }
}
