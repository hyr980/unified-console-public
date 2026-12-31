//! Office v2 SQLite ledger store (`office_v2.db`), multi-workspace rooms,
//! session handover CAS locking, atomic message+delivery commits, delivery status
//! state machine, pending delivery recovery, and read-only legacy v1 archive access.

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::ulid::{
    is_valid_prefixed_ulid, new_msg_id, new_room_id, new_ulid, new_workspace_id, LOBBY_ROOM_ID,
    LOBBY_WORKSPACE_ID,
};

const LOBBY_NAME: &str = "Lobby";
const LOBBY_PATH: &str = "lobby://";
const LOBBY_TOPIC: &str = "Default Office lobby";

/// Maximum rows returned by `list_messages_page`, `list_pending_deliveries`, and `claim_pending_deliveries`.
pub const MAX_PAGE_LIMIT: usize = 200;

/// Legacy v1 ledger/state files explicitly moved during archiving.
const LEGACY_EXACT_FILES: &[&str] = &[
    "board.jsonl",
    "messages.jsonl",
    "ledger.jsonl",
    "dot-wake-queue.json",
    "members.json",
    "bridge-state.json",
];

/// Items that must strictly remain in place during `archive_legacy_v1`.
const PRESERVED_ENTRIES: &[&str] = &[
    "address.json",
    "usage",
    "context",
    "attachments",
    "md",
    "archive",
    "office_v2.db",
    "office_v2.db-wal",
    "office_v2.db-shm",
];

/// JSONL ledger filenames inspected by `read_legacy_archive`.
const LEGACY_LEDGER_CANDIDATES: &[&str] = &["board.jsonl", "messages.jsonl", "ledger.jsonl"];

#[derive(Debug, Clone)]
pub enum StoreError {
    Db(String),
    Io(String),
    Json(String),
    LockPoisoned,
    InvalidInput(String),
    NotFound(String),
    RoomArchived {
        room_id: String,
    },
    SessionStillActive {
        room_id: String,
        agent_id: String,
        active_session_id: String,
        requested_session_id: String,
    },
    HandoverInProgress {
        room_id: String,
        agent_id: String,
    },
    HandoverMismatch {
        room_id: String,
        agent_id: String,
        reason: String,
    },
    InvalidStatusTransition {
        delivery_id: String,
        from: DeliveryStatus,
        to: DeliveryStatus,
    },
    /// Same `(from_agent, request_id)` reused with a different room or different
    /// message content. Never returns the old message under the new room id.
    RequestIdConflict {
        request_id: String,
        existing_msg_id: String,
        existing_room_id: String,
    },
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Db(msg) => write!(f, "database error: {msg}"),
            Self::Io(msg) => write!(f, "io error: {msg}"),
            Self::Json(msg) => write!(f, "json error: {msg}"),
            Self::LockPoisoned => write!(f, "store mutex poisoned"),
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
            Self::NotFound(msg) => write!(f, "not found: {msg}"),
            Self::RoomArchived { room_id } => write!(f, "room is archived: {room_id}"),
            Self::SessionStillActive {
                room_id,
                agent_id,
                active_session_id,
                requested_session_id,
            } => write!(
                f,
                "session still active for {agent_id} in {room_id}: active={active_session_id}, requested={requested_session_id}"
            ),
            Self::HandoverInProgress { room_id, agent_id } => {
                write!(f, "handover already in progress for {agent_id} in {room_id}")
            }
            Self::HandoverMismatch {
                room_id,
                agent_id,
                reason,
            } => write!(
                f,
                "handover CAS mismatch for {agent_id} in {room_id}: {reason}"
            ),
            Self::InvalidStatusTransition {
                delivery_id,
                from,
                to,
            } => write!(
                f,
                "invalid delivery status transition for {delivery_id}: {} -> {}",
                from.as_str(),
                to.as_str()
            ),
            Self::RequestIdConflict {
                request_id,
                existing_msg_id,
                existing_room_id,
            } => write!(
                f,
                "request_id `{request_id}` was already used for message {existing_msg_id} in room {existing_room_id} with different room/content; generate a new request_id"
            ),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Db(err.to_string())
    }
}

impl From<std::io::Error> for StoreError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

impl From<serde_json::Error> for StoreError {
    fn from(err: serde_json::Error) -> Self {
        Self::Json(err.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberKind {
    Local,
    Remote,
}

impl MemberKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Remote => "remote",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "local" => Some(Self::Local),
            "remote" => Some(Self::Remote),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeMode {
    Auto,
    Queue,
    Steer,
    Mute,
}

impl WakeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Queue => "queue",
            Self::Steer => "steer",
            Self::Mute => "mute",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "queue" => Some(Self::Queue),
            "steer" => Some(Self::Steer),
            "mute" => Some(Self::Mute),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyPolicy {
    Silent,
    None,
    OnDone,
    Needed,
}

impl ReplyPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Silent => "silent",
            Self::OnDone => "on_done",
            Self::Needed => "needed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "silent" => Some(Self::Silent),
            "on_done" => Some(Self::OnDone),
            "needed" => Some(Self::Needed),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStatus {
    Ledgered,
    Accepted,
    Delivered,
    Queued,
    Offline,
    Skipped,
    Unknown,
    Failed,
}

impl DeliveryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ledgered => "ledgered",
            Self::Accepted => "accepted",
            Self::Delivered => "delivered",
            Self::Queued => "queued",
            Self::Offline => "offline",
            Self::Skipped => "skipped",
            Self::Unknown => "unknown",
            Self::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ledgered" => Some(Self::Ledgered),
            "accepted" => Some(Self::Accepted),
            "delivered" => Some(Self::Delivered),
            "queued" => Some(Self::Queued),
            "offline" => Some(Self::Offline),
            "skipped" => Some(Self::Skipped),
            "unknown" => Some(Self::Unknown),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }

    /// Returns true for terminal dispatch states (never re-claimed or updated by
    /// the general state machine). A separately verified HTTP timeout receipt may
    /// promote only its exact unknown row via the dedicated CAS method.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Delivered | Self::Skipped | Self::Failed | Self::Unknown
        )
    }

    /// Legal state transitions enforced by `update_delivery_status_by_id` and `update_delivery_status`.
    pub fn can_transition_to(self, next: Self) -> bool {
        if self.is_terminal() {
            return false;
        }
        match self {
            Self::Ledgered => matches!(
                next,
                Self::Accepted
                    | Self::Queued
                    | Self::Delivered
                    | Self::Offline
                    | Self::Skipped
                    | Self::Unknown
                    | Self::Failed
            ),
            Self::Accepted => matches!(
                next,
                Self::Queued
                    | Self::Delivered
                    | Self::Offline
                    | Self::Skipped
                    | Self::Unknown
                    | Self::Failed
            ),
            Self::Queued => matches!(
                next,
                Self::Accepted
                    | Self::Delivered
                    | Self::Offline
                    | Self::Skipped
                    | Self::Unknown
                    | Self::Failed
            ),
            Self::Offline => matches!(
                next,
                Self::Queued
                    | Self::Accepted
                    | Self::Delivered
                    | Self::Skipped
                    | Self::Unknown
                    | Self::Failed
            ),
            Self::Delivered | Self::Skipped | Self::Failed | Self::Unknown => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceRecord {
    pub id: String,
    pub name: String,
    pub path: String,
    pub room_id: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomRecord {
    pub id: String,
    pub workspace_id: String,
    pub name: String,
    pub topic: String,
    pub archived: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomMemberRecord {
    pub room_id: String,
    pub agent_id: String,
    pub kind: MemberKind,
    pub active_session_id: String,
    pub handover_in_progress: bool,
    #[serde(default)]
    pub handover_token: String,
    #[serde(default)]
    pub handover_started_at: String,
    pub wake_mode: WakeMode,
    pub last_read_cursor: u64,
    pub last_read_msg_id: String,
    pub joined_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MessageRecord {
    pub cursor: u64,
    pub id: String,
    #[serde(default)]
    pub request_id: String,
    pub room_id: String,
    pub from_agent: String,
    pub from_session: String,
    pub mentions: Vec<String>,
    pub reply_to: String,
    pub reply_policy: ReplyPolicy,
    pub body: String,
    pub attachments: Vec<Value>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryRecord {
    pub msg_id: String,
    pub agent_id: String,
    pub delivery_id: String,
    pub target_session_snapshot: String,
    pub driver: String,
    pub status: DeliveryStatus,
    pub detail: String,
    pub updated_at: String,
}

/// A timeout emitted by the local HTTP dispatcher (never a remote or host-supplied status).
pub(crate) const HTTP_TIMEOUT_DETAIL_PREFIX: &str = "http-timeout:";
/// Persisted on startup for claims left by an interrupted dispatcher. Never claim these again.
pub(crate) const INTERRUPTED_CLAIM_DETAIL: &str = "recovery:interrupted-claim";
pub(crate) const LEGACY_UNVERIFIED_QUEUE_DETAIL: &str = "recovery:legacy-queued-unverified";
pub(crate) const UNSUBMITTED_HANDOVER_RESUMED: &str = "unsubmitted:handover-resumed-v2";
pub(crate) const UNSUBMITTED_HANDOVER_IN_PROGRESS: &str = "unsubmitted:handover-in-progress-v2";

impl DeliveryRecord {
    pub(crate) fn is_http_timeout_unknown(&self) -> bool {
        self.status == DeliveryStatus::Unknown
            && self.driver == "plugin-http"
            && self.detail.strip_prefix(HTTP_TIMEOUT_DETAIL_PREFIX)
                .is_some_and(|reason| !reason.trim().is_empty())
            && !self.target_session_snapshot.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewMessageInput {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub request_id: String,
    pub room_id: String,
    pub from_agent: String,
    #[serde(default)]
    pub from_session: String,
    #[serde(default)]
    pub mentions: Vec<String>,
    #[serde(default)]
    pub reply_to: String,
    #[serde(default = "default_reply_policy")]
    pub reply_policy: ReplyPolicy,
    pub body: String,
    #[serde(default)]
    pub attachments: Vec<Value>,
}

fn default_reply_policy() -> ReplyPolicy {
    ReplyPolicy::None
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewDeliveryIntent {
    pub agent_id: String,
    pub delivery_id: String,
    #[serde(default)]
    pub target_session_snapshot: String,
    #[serde(default)]
    pub driver: String,
    #[serde(default = "default_delivery_status")]
    pub status: DeliveryStatus,
    #[serde(default)]
    pub detail: String,
}

fn default_delivery_status() -> DeliveryStatus {
    DeliveryStatus::Ledgered
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageResult<T> {
    pub items: Vec<T>,
    pub has_more: bool,
    pub next_cursor: Option<u64>,
    pub prev_cursor: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveReport {
    pub archive_dir: PathBuf,
    pub moved: Vec<String>,
    pub skipped_missing: Vec<String>,
    pub preserved: Vec<String>,
}

pub struct OfficeV2Store {
    conn: Mutex<Connection>,
}

impl OfficeV2Store {
    /// Opens (or creates) `office_v2.db` at `path`, applies WAL/FK/busy pragmas,
    /// creates/migrates tables idempotently, and seeds the default lobby workspace & room.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path)?;
        let store = Self {
            conn: Mutex::new(conn),
        };
        store.init_schema()?;
        Ok(store)
    }

    /// Opens an isolated in-memory SQLite store for unit tests.
    pub fn open_in_memory() -> Result<Self, StoreError> {
        let conn = Connection::open_in_memory()?;
        let store = Self {
            conn: Mutex::new(conn),
        };
        store.init_schema()?;
        Ok(store)
    }

    fn init_schema(&self) -> Result<(), StoreError> {
        let conn = self.lock()?;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 5000;

            CREATE TABLE IF NOT EXISTS workspaces (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                path TEXT NOT NULL UNIQUE,
                room_id TEXT NOT NULL UNIQUE,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS rooms (
                id TEXT PRIMARY KEY,
                workspace_id TEXT NOT NULL UNIQUE,
                name TEXT NOT NULL,
                topic TEXT NOT NULL DEFAULT '',
                archived INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS room_members (
                room_id TEXT NOT NULL,
                agent_id TEXT NOT NULL,
                kind TEXT NOT NULL CHECK(kind IN ('local','remote')),
                active_session_id TEXT NOT NULL DEFAULT '',
                handover_in_progress INTEGER NOT NULL DEFAULT 0,
                handover_token TEXT NOT NULL DEFAULT '',
                handover_started_at TEXT NOT NULL DEFAULT '',
                wake_mode TEXT NOT NULL DEFAULT 'auto' CHECK(wake_mode IN ('auto','queue','steer','mute')),
                last_read_cursor INTEGER NOT NULL DEFAULT 0,
                last_read_msg_id TEXT NOT NULL DEFAULT '',
                joined_at TEXT NOT NULL,
                PRIMARY KEY (room_id, agent_id),
                FOREIGN KEY (room_id) REFERENCES rooms(id) ON DELETE CASCADE
            );

            CREATE TABLE IF NOT EXISTS messages (
                cursor INTEGER PRIMARY KEY AUTOINCREMENT,
                id TEXT NOT NULL UNIQUE,
                request_id TEXT NOT NULL DEFAULT '',
                room_id TEXT NOT NULL,
                from_agent TEXT NOT NULL,
                from_session TEXT NOT NULL DEFAULT '',
                mentions_json TEXT NOT NULL DEFAULT '[]',
                reply_to TEXT NOT NULL DEFAULT '',
                reply_policy TEXT NOT NULL DEFAULT 'none' CHECK(reply_policy IN ('none','on_done','needed')),
                body TEXT NOT NULL,
                attachments_json TEXT NOT NULL DEFAULT '[]',
                created_at TEXT NOT NULL,
                FOREIGN KEY (room_id) REFERENCES rooms(id) ON DELETE CASCADE
            );

            CREATE TABLE IF NOT EXISTS silent_mentions (
                msg_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
                agent_id TEXT NOT NULL,
                wake_id TEXT,
                PRIMARY KEY(msg_id, agent_id)
            );
            CREATE INDEX IF NOT EXISTS silent_inbox ON silent_mentions(agent_id, wake_id);

            CREATE TABLE IF NOT EXISTS deliveries (
                msg_id TEXT NOT NULL,
                agent_id TEXT NOT NULL,
                delivery_id TEXT NOT NULL,
                target_session_snapshot TEXT NOT NULL DEFAULT '',
                driver TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL CHECK(status IN ('ledgered','accepted','delivered','queued','offline','skipped','unknown','failed')),
                detail TEXT NOT NULL DEFAULT '',
                updated_at TEXT NOT NULL,
                PRIMARY KEY (msg_id, agent_id),
                FOREIGN KEY (msg_id) REFERENCES messages(id) ON DELETE CASCADE
            );
            ",
        )?;

        // Safe migrations for existing v2 databases created before these columns existed.
        ensure_column_exists(
            &conn,
            "room_members",
            "handover_token",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        ensure_column_exists(
            &conn,
            "room_members",
            "handover_started_at",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        ensure_column_exists(
            &conn,
            "messages",
            "request_id",
            "TEXT NOT NULL DEFAULT ''",
        )?;

        conn.execute_batch(
            "
            CREATE INDEX IF NOT EXISTS idx_messages_room_cursor
                ON messages(room_id, cursor);
            CREATE UNIQUE INDEX IF NOT EXISTS idx_messages_request_id
                ON messages(from_agent, request_id)
                WHERE request_id != '';
            CREATE INDEX IF NOT EXISTS idx_deliveries_agent_status
                ON deliveries(agent_id, status);
            CREATE INDEX IF NOT EXISTS idx_deliveries_delivery_id
                ON deliveries(delivery_id);
            ",
        )?;

        let now = now_rfc3339();
        conn.execute(
            "INSERT OR IGNORE INTO workspaces (id, name, path, room_id, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![LOBBY_WORKSPACE_ID, LOBBY_NAME, LOBBY_PATH, LOBBY_ROOM_ID, now],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO rooms (id, workspace_id, name, topic, archived, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 0, ?5, ?5)",
            params![LOBBY_ROOM_ID, LOBBY_WORKSPACE_ID, LOBBY_NAME, LOBBY_TOPIC, now],
        )?;
        Ok(())
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, StoreError> {
        self.conn.lock().map_err(|_| StoreError::LockPoisoned)
    }

    /// Normalizes a Windows path for case-insensitive deduplication:
    /// - trims surrounding whitespace
    /// - converts `/` to `\`
    /// - collapses redundant consecutive backslashes (preserving a leading UNC `\\`)
    /// - resolves `.` and `..` path segments lexically without escaping drive or share root
    /// - lowercases the drive letter and all directory components
    /// - trims trailing backslashes (preserving bare drive root `d:\`)
    pub fn normalize_windows_path(path: &str) -> String {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        let replaced = trimmed.replace('/', "\\");
        let is_unc = replaced.starts_with("\\\\");

        let mut collapsed = String::with_capacity(replaced.len());
        let mut prev_slash = false;
        for (idx, ch) in replaced.chars().enumerate() {
            if ch == '\\' {
                if is_unc && idx < 2 {
                    collapsed.push('\\');
                    prev_slash = true;
                } else if !prev_slash {
                    collapsed.push('\\');
                    prev_slash = true;
                }
            } else {
                collapsed.push(ch);
                prev_slash = false;
            }
        }

        let lowered = collapsed.to_lowercase();
        let bytes = lowered.as_bytes();
        let has_drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';

        if has_drive {
            let prefix = &lowered[..2]; // e.g. "d:"
            let rest = &lowered[2..];
            let has_root_slash = rest.starts_with('\\');
            let segs = resolve_lexical_segments(rest, has_root_slash);
            if has_root_slash {
                if segs.is_empty() {
                    return format!("{prefix}\\");
                }
                return format!("{prefix}\\{}", segs.join("\\"));
            }
            if segs.is_empty() {
                return prefix.to_string();
            }
            return format!("{prefix}{}", segs.join("\\"));
        }

        if is_unc {
            let rest = lowered.trim_start_matches('\\');
            let raw_parts: Vec<&str> = rest.split('\\').filter(|s| !s.is_empty()).collect();
            if raw_parts.len() <= 2 {
                if raw_parts.is_empty() {
                    return "\\\\".to_string();
                }
                return format!("\\\\{}", raw_parts.join("\\"));
            }
            let root = format!("\\\\{}\\{}", raw_parts[0], raw_parts[1]);
            let tail = raw_parts[2..].join("\\");
            let segs = resolve_lexical_segments(&tail, true);
            if segs.is_empty() {
                return root;
            }
            return format!("{root}\\{}", segs.join("\\"));
        }

        let is_abs_slash = lowered.starts_with('\\');
        let segs = resolve_lexical_segments(&lowered, is_abs_slash);
        if is_abs_slash {
            if segs.is_empty() {
                return "\\".to_string();
            }
            format!("\\{}", segs.join("\\"))
        } else {
            segs.join("\\")
        }
    }

    /// Ensures a workspace and its 1:1 room exist for `raw_path`, deduplicated by
    /// `normalize_windows_path(raw_path)`.
    pub fn ensure_workspace_and_room(
        &self,
        name: &str,
        raw_path: &str,
    ) -> Result<(WorkspaceRecord, RoomRecord), StoreError> {
        let norm_path = Self::normalize_windows_path(raw_path);
        if norm_path.is_empty() {
            return Err(StoreError::InvalidInput("workspace path cannot be empty".into()));
        }
        let ws_name = if name.trim().is_empty() {
            norm_path.clone()
        } else {
            name.trim().to_string()
        };

        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        if let Some(ws) = query_workspace_by_norm_path(&tx, &norm_path)? {
            let room = query_room_by_id(&tx, &ws.room_id)?
                .ok_or_else(|| StoreError::NotFound(format!("room {} for workspace {}", ws.room_id, ws.id)))?;
            tx.commit()?;
            return Ok((ws, room));
        }

        let ws_id = new_workspace_id();
        let room_id = new_room_id();
        let now = now_rfc3339();

        tx.execute(
            "INSERT INTO workspaces (id, name, path, room_id, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![ws_id, ws_name, norm_path, room_id, now],
        )?;
        tx.execute(
            "INSERT INTO rooms (id, workspace_id, name, topic, archived, created_at, updated_at)
             VALUES (?1, ?2, ?3, '', 0, ?4, ?4)",
            params![room_id, ws_id, ws_name, now],
        )?;

        let ws = WorkspaceRecord {
            id: ws_id.clone(),
            name: ws_name.to_string(),
            path: norm_path,
            room_id: room_id.clone(),
            created_at: now.clone(),
            updated_at: now.clone(),
        };
        let room = RoomRecord {
            id: room_id,
            workspace_id: ws_id,
            name: ws_name.to_string(),
            topic: String::new(),
            archived: false,
            created_at: now.clone(),
            updated_at: now,
        };
        tx.commit()?;
        Ok((ws, room))
    }

    pub fn get_workspace_by_id(&self, ws_id: &str) -> Result<Option<WorkspaceRecord>, StoreError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT id, name, path, room_id, created_at, updated_at FROM workspaces WHERE id = ?1",
            params![ws_id],
            row_to_workspace,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn get_workspace_by_path(&self, raw_path: &str) -> Result<Option<WorkspaceRecord>, StoreError> {
        let norm_path = Self::normalize_windows_path(raw_path);
        let conn = self.lock()?;
        conn.query_row(
            "SELECT id, name, path, room_id, created_at, updated_at FROM workspaces WHERE path = ?1",
            params![norm_path],
            row_to_workspace,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn get_room(&self, room_id: &str) -> Result<Option<RoomRecord>, StoreError> {
        let conn = self.lock()?;
        query_room_by_id(&conn, room_id)
    }

    pub fn list_rooms(&self, include_archived: bool) -> Result<Vec<RoomRecord>, StoreError> {
        let conn = self.lock()?;
        let sql = if include_archived {
            "SELECT id, workspace_id, name, topic, archived, created_at, updated_at
             FROM rooms ORDER BY CASE WHEN id = ?1 THEN 0 ELSE 1 END, created_at ASC"
        } else {
            "SELECT id, workspace_id, name, topic, archived, created_at, updated_at
             FROM rooms WHERE archived = 0 ORDER BY CASE WHEN id = ?1 THEN 0 ELSE 1 END, created_at ASC"
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt
            .query_map(params![LOBBY_ROOM_ID], row_to_room)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn upsert_room_member(
        &self,
        room_id: &str,
        agent_id: &str,
        kind: MemberKind,
        wake_mode: WakeMode,
    ) -> Result<RoomMemberRecord, StoreError> {
        if room_id.trim().is_empty() || agent_id.trim().is_empty() {
            return Err(StoreError::InvalidInput("room_id and agent_id are required".into()));
        }
        let now = now_rfc3339();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO room_members (room_id, agent_id, kind, wake_mode, joined_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(room_id, agent_id) DO UPDATE SET
                 kind = excluded.kind,
                 wake_mode = excluded.wake_mode",
            params![room_id, agent_id, kind.as_str(), wake_mode.as_str(), now],
        )?;
        query_room_member(&conn, room_id, agent_id)?
            .ok_or_else(|| StoreError::NotFound(format!("room member {agent_id} in {room_id}")))
    }

    pub fn get_room_member(
        &self,
        room_id: &str,
        agent_id: &str,
    ) -> Result<Option<RoomMemberRecord>, StoreError> {
        let conn = self.lock()?;
        query_room_member(&conn, room_id, agent_id)
    }

    /// Atomic "join if absent + CAS bind session" for a local member slot.
    ///
    /// - Member absent: inserted with `(kind, wake_mode)` inside the SAME IMMEDIATE
    ///   transaction and bound to `new_session_id` iff `expected_old_session == ""`;
    ///   any failure rolls back so no orphan member record remains.
    /// - Member already present: its `kind` / `wake_mode` are **preserved** (a muted
    ///   member is never silently switched back to `auto`); the slot is bound iff
    ///   `active_session_id == expected_old_session` (and no handover is in progress).
    /// - Never used to change an existing member's settings.
    ///
    /// On success the slot is left with the new session and any parked local
    /// deliveries are resumed onto it (handover flags cleared).
    pub fn bind_local_session_atomic(
        &self,
        room_id: &str,
        agent_id: &str,
        kind: MemberKind,
        wake_mode: WakeMode,
        expected_old_session: &str,
        new_session_id: &str,
    ) -> Result<RoomMemberRecord, StoreError> {
        let new_session = new_session_id.trim();
        let expected_old = expected_old_session.trim();
        if room_id.trim().is_empty() || agent_id.trim().is_empty() {
            return Err(StoreError::InvalidInput("room_id and agent_id are required".into()));
        }
        if new_session.is_empty() {
            return Err(StoreError::InvalidInput("new_session_id cannot be empty".into()));
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now_rfc3339();
        let existing = query_room_member(&tx, room_id, agent_id)?;
        match existing {
            None => {
                if !expected_old.is_empty() {
                    return Err(StoreError::HandoverMismatch {
                        room_id: room_id.to_string(),
                        agent_id: agent_id.to_string(),
                        reason: format!(
                            "member does not exist yet; expected_old_session must be empty (got {expected_old})"
                        ),
                    });
                }
                tx.execute(
                    "INSERT INTO room_members (room_id, agent_id, kind, active_session_id, handover_in_progress,
                        handover_token, handover_started_at, wake_mode, last_read_cursor, last_read_msg_id, joined_at)
                     VALUES (?1, ?2, ?3, ?4, 0, '', '', ?5, 0, '', ?6)",
                    params![room_id, agent_id, kind.as_str(), new_session, wake_mode.as_str(), now],
                )?;
                backfill_parked_deliveries(&tx, room_id, agent_id, new_session, &now)?;
            }
            Some(member) => {
                if member.handover_in_progress {
                    return Err(StoreError::HandoverInProgress {
                        room_id: room_id.to_string(),
                        agent_id: agent_id.to_string(),
                    });
                }
                if member.active_session_id != expected_old {
                    return Err(StoreError::HandoverMismatch {
                        room_id: room_id.to_string(),
                        agent_id: agent_id.to_string(),
                        reason: format!(
                            "expected active_session_id={expected_old}, found {}",
                            member.active_session_id
                        ),
                    });
                }
                if !member.active_session_id.is_empty() && member.active_session_id != new_session {
                    supersede_unverified_deliveries(&tx, room_id, agent_id, &member.active_session_id, &now)?;
                }
                // Only the session endpoint changes; kind/wake_mode stay as configured.
                tx.execute(
                    "UPDATE room_members
                     SET active_session_id = ?3, handover_in_progress = 0,
                         handover_token = '', handover_started_at = ''
                     WHERE room_id = ?1 AND agent_id = ?2",
                    params![room_id, agent_id, new_session],
                )?;
                backfill_parked_deliveries(&tx, room_id, agent_id, new_session, &now)?;
            }
        }
        let updated = query_room_member(&tx, room_id, agent_id)?
            .ok_or_else(|| StoreError::NotFound(format!("room member {agent_id} in {room_id}")))?;
        tx.commit()?;
        Ok(updated)
    }

    pub fn list_room_members(&self, room_id: &str) -> Result<Vec<RoomMemberRecord>, StoreError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT room_id, agent_id, kind, active_session_id, handover_in_progress,
                    handover_token, handover_started_at, wake_mode, last_read_cursor,
                    last_read_msg_id, joined_at
             FROM room_members
             WHERE room_id = ?1
             ORDER BY agent_id ASC",
        )?;
        let rows = stmt
            .query_map(params![room_id], row_to_room_member)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Atomically claims or hands over an agent's session slot in a room.
    ///
    /// - Empty slot or `!old_session_alive`: claims cleanly, clears handover flags,
    ///   and preserves `last_read_cursor` & `last_read_msg_id`.
    /// - Live old session (`old_session_alive && !active_session_id.is_empty() && active_session_id != new_session_id`)
    ///   without `force_handover`: returns `StoreError::SessionStillActive` without modifying the slot.
    /// - With `force_handover`: marks unverified delivery receipts targeting the old session as
    ///   `unknown` (`handover_superseded`), claims the slot cleanly, and preserves unread cursor.
    pub fn claim_or_handover_session(
        &self,
        room_id: &str,
        agent_id: &str,
        kind: MemberKind,
        new_session_id: &str,
        old_session_alive: bool,
        force_handover: bool,
    ) -> Result<RoomMemberRecord, StoreError> {
        let new_session = new_session_id.trim();
        if room_id.trim().is_empty() || agent_id.trim().is_empty() || new_session.is_empty() {
            return Err(StoreError::InvalidInput(
                "room_id, agent_id, and new_session_id are required".into(),
            ));
        }

        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now_rfc3339();

        let existing = query_room_member(&tx, room_id, agent_id)?;
        let Some(member) = existing else {
            tx.execute(
                "INSERT INTO room_members (
                    room_id, agent_id, kind, active_session_id, handover_in_progress,
                    handover_token, handover_started_at, wake_mode, last_read_cursor,
                    last_read_msg_id, joined_at
                ) VALUES (?1, ?2, ?3, ?4, 0, '', '', 'auto', 0, '', ?5)",
                params![room_id, agent_id, kind.as_str(), new_session, now],
            )?;
            let created = query_room_member(&tx, room_id, agent_id)?
                .ok_or_else(|| StoreError::NotFound(format!("room member {agent_id} in {room_id}")))?;
            tx.commit()?;
            return Ok(created);
        };

        let same_session = member.active_session_id == new_session;
        let slot_empty_or_dead = member.active_session_id.is_empty() || !old_session_alive;

        if !slot_empty_or_dead && !same_session && !force_handover {
            return Err(StoreError::SessionStillActive {
                room_id: room_id.to_string(),
                agent_id: agent_id.to_string(),
                active_session_id: member.active_session_id,
                requested_session_id: new_session.to_string(),
            });
        }

        if !member.active_session_id.is_empty() && !same_session {
            supersede_unverified_deliveries(
                &tx,
                room_id,
                agent_id,
                &member.active_session_id,
                &now,
            )?;
        }

        tx.execute(
            "UPDATE room_members
             SET kind = ?3, active_session_id = ?4, handover_in_progress = 0,
                 handover_token = '', handover_started_at = ''
             WHERE room_id = ?1 AND agent_id = ?2",
            params![room_id, agent_id, kind.as_str(), new_session],
        )?;
        // If the slot was empty/dead (first bind or replacing a dead session), any
        // deliveries parked without a target session now resume on the new session.
        // A forced live handover supersedes the old session's deliveries above instead.
        if slot_empty_or_dead {
            backfill_parked_deliveries(&tx, room_id, agent_id, new_session, &now)?;
        }
        let updated = query_room_member(&tx, room_id, agent_id)?
            .ok_or_else(|| StoreError::NotFound(format!("room member {agent_id} in {room_id}")))?;
        tx.commit()?;
        Ok(updated)
    }

    /// Starts a CAS-protected handover, verifying `active_session_id == expected_old_session`
    /// and `handover_in_progress == 0`. Returns the updated member containing `handover_token`.
    pub fn begin_handover_cas(
        &self,
        room_id: &str,
        agent_id: &str,
        expected_old_session: &str,
    ) -> Result<RoomMemberRecord, StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let member = query_room_member(&tx, room_id, agent_id)?
            .ok_or_else(|| StoreError::NotFound(format!("room member {agent_id} in {room_id}")))?;
        if member.handover_in_progress {
            return Err(StoreError::HandoverInProgress {
                room_id: room_id.to_string(),
                agent_id: agent_id.to_string(),
            });
        }
        if member.active_session_id != expected_old_session {
            return Err(StoreError::HandoverMismatch {
                room_id: room_id.to_string(),
                agent_id: agent_id.to_string(),
                reason: format!(
                    "expected active_session_id={expected_old_session}, found {}",
                    member.active_session_id
                ),
            });
        }
        let token = format!("hov_{}", new_ulid());
        let now = now_rfc3339();
        tx.execute(
            "UPDATE room_members
             SET handover_in_progress = 1, handover_token = ?3, handover_started_at = ?4
             WHERE room_id = ?1 AND agent_id = ?2",
            params![room_id, agent_id, token, now],
        )?;
        let updated = query_room_member(&tx, room_id, agent_id)?
            .ok_or_else(|| StoreError::NotFound(format!("room member {agent_id} in {room_id}")))?;
        tx.commit()?;
        Ok(updated)
    }

    /// Completes a CAS-protected handover, verifying `handover_in_progress == 1`,
    /// `handover_token == token`, and `active_session_id == expected_old_session`.
    /// Marks unverified `ledgered`/`accepted`/`queued` deliveries for the old session as
    /// `unknown` (`handover_superseded`) and preserves `last_read_cursor`/`last_read_msg_id`.
    pub fn finish_handover_cas(
        &self,
        room_id: &str,
        agent_id: &str,
        token: &str,
        expected_old_session: &str,
        new_session_id: &str,
    ) -> Result<RoomMemberRecord, StoreError> {
        let new_session = new_session_id.trim();
        if new_session.is_empty() || token.trim().is_empty() {
            return Err(StoreError::InvalidInput(
                "token and new_session_id cannot be empty".into(),
            ));
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now_rfc3339();
        let member = query_room_member(&tx, room_id, agent_id)?
            .ok_or_else(|| StoreError::NotFound(format!("room member {agent_id} in {room_id}")))?;
        if !member.handover_in_progress {
            return Err(StoreError::HandoverMismatch {
                room_id: room_id.to_string(),
                agent_id: agent_id.to_string(),
                reason: "no handover in progress".into(),
            });
        }
        if member.handover_token != token {
            return Err(StoreError::HandoverMismatch {
                room_id: room_id.to_string(),
                agent_id: agent_id.to_string(),
                reason: "handover token mismatch".into(),
            });
        }
        if member.active_session_id != expected_old_session {
            return Err(StoreError::HandoverMismatch {
                room_id: room_id.to_string(),
                agent_id: agent_id.to_string(),
                reason: format!(
                    "expected active_session_id={expected_old_session}, found {}",
                    member.active_session_id
                ),
            });
        }

        if !expected_old_session.is_empty() && expected_old_session != new_session {
            supersede_unverified_deliveries(
                &tx,
                room_id,
                agent_id,
                expected_old_session,
                &now,
            )?;
        }

        // Backfill any queued deliveries parked during handover with the new session endpoint
        // so background dispatch immediately resumes them once handover finishes.
        backfill_parked_deliveries(&tx, room_id, agent_id, new_session, &now)?;

        tx.execute(
            "UPDATE room_members
             SET active_session_id = ?3, handover_in_progress = 0,
                 handover_token = '', handover_started_at = ''
             WHERE room_id = ?1 AND agent_id = ?2",
            params![room_id, agent_id, new_session],
        )?;
        let updated = query_room_member(&tx, room_id, agent_id)?
            .ok_or_else(|| StoreError::NotFound(format!("room member {agent_id} in {room_id}")))?;
        tx.commit()?;
        Ok(updated)
    }

    /// Cancels a CAS-protected handover without altering `active_session_id`.
    pub fn cancel_handover_cas(
        &self,
        room_id: &str,
        agent_id: &str,
        token: &str,
        expected_old_session: &str,
    ) -> Result<RoomMemberRecord, StoreError> {
        if token.trim().is_empty() {
            return Err(StoreError::InvalidInput("token cannot be empty".into()));
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let member = query_room_member(&tx, room_id, agent_id)?
            .ok_or_else(|| StoreError::NotFound(format!("room member {agent_id} in {room_id}")))?;
        if !member.handover_in_progress {
            return Err(StoreError::HandoverMismatch {
                room_id: room_id.to_string(),
                agent_id: agent_id.to_string(),
                reason: "no handover in progress".into(),
            });
        }
        if member.handover_token != token {
            return Err(StoreError::HandoverMismatch {
                room_id: room_id.to_string(),
                agent_id: agent_id.to_string(),
                reason: "handover token mismatch".into(),
            });
        }
        if member.active_session_id != expected_old_session {
            return Err(StoreError::HandoverMismatch {
                room_id: room_id.to_string(),
                agent_id: agent_id.to_string(),
                reason: format!(
                    "expected active_session_id={expected_old_session}, found {}",
                    member.active_session_id
                ),
            });
        }
        let now = now_rfc3339();
        tx.execute(
            "UPDATE room_members
             SET handover_in_progress = 0, handover_token = '', handover_started_at = ''
             WHERE room_id = ?1 AND agent_id = ?2",
            params![room_id, agent_id],
        )?;
        // Cancelled handover keeps the old active session: restore parked local
        // deliveries to that session in the SAME transaction so they can be claimed.
        // An empty active session (empty slot / pending first bind) stays parked
        // until a session is actually bound (claim_or_handover_session backfills it).
        backfill_parked_deliveries(&tx, room_id, agent_id, &member.active_session_id, &now)?;
        let updated = query_room_member(&tx, room_id, agent_id)?
            .ok_or_else(|| StoreError::NotFound(format!("room member {agent_id} in {room_id}")))?;
        tx.commit()?;
        Ok(updated)
    }

    /// Crash recovery / timeout unlock: clears a stale handover lock when
    /// `handover_in_progress == 1` and `handover_started_at` is missing/invalid or
    /// older than `max_age_secs`. Returns `Ok(None)` if no stale lock was cleared.
    pub fn recover_stale_handover(
        &self,
        room_id: &str,
        agent_id: &str,
        max_age_secs: i64,
    ) -> Result<Option<RoomMemberRecord>, StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(member) = query_room_member(&tx, room_id, agent_id)? else {
            return Ok(None);
        };
        if !member.handover_in_progress {
            return Ok(None);
        }

        let is_stale = if member.handover_started_at.trim().is_empty() {
            true
        } else {
            match DateTime::parse_from_rfc3339(&member.handover_started_at) {
                Ok(started) => {
                    let age = Utc::now()
                        .signed_duration_since(started.with_timezone(&Utc))
                        .num_seconds();
                    age >= max_age_secs
                }
                Err(_) => true,
            }
        };

        if !is_stale {
            return Ok(None);
        }

        let now = now_rfc3339();
        tx.execute(
            "UPDATE room_members
             SET handover_in_progress = 0, handover_token = '', handover_started_at = ''
             WHERE room_id = ?1 AND agent_id = ?2",
            params![room_id, agent_id],
        )?;
        // A recovered stale lock keeps the original session: restore parked local
        // deliveries to it in the SAME transaction so the next dispatch can claim them.
        backfill_parked_deliveries(&tx, room_id, agent_id, &member.active_session_id, &now)?;
        let updated = query_room_member(&tx, room_id, agent_id)?
            .ok_or_else(|| StoreError::NotFound(format!("room member {agent_id} in {room_id}")))?;
        tx.commit()?;
        Ok(Some(updated))
    }

    /// Marks an agent slot as undergoing a controlled handover.
    /// Prefer `begin_handover_cas` when coordinating concurrent handovers.
    pub fn begin_handover(
        &self,
        room_id: &str,
        agent_id: &str,
    ) -> Result<RoomMemberRecord, StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let member = query_room_member(&tx, room_id, agent_id)?
            .ok_or_else(|| StoreError::NotFound(format!("room member {agent_id} in {room_id}")))?;
        if member.handover_in_progress {
            return Err(StoreError::HandoverInProgress {
                room_id: room_id.to_string(),
                agent_id: agent_id.to_string(),
            });
        }
        let token = format!("hov_{}", new_ulid());
        let now = now_rfc3339();
        tx.execute(
            "UPDATE room_members
             SET handover_in_progress = 1, handover_token = ?3, handover_started_at = ?4
             WHERE room_id = ?1 AND agent_id = ?2",
            params![room_id, agent_id, token, now],
        )?;
        let updated = query_room_member(&tx, room_id, agent_id)?
            .ok_or_else(|| StoreError::NotFound(format!("room member {agent_id} in {room_id}")))?;
        tx.commit()?;
        Ok(updated)
    }

    /// Completes a handover by superseding unverified receipts for the old session,
    /// installing `new_session_id`, clearing handover flags, and preserving
    /// `last_read_cursor` & `last_read_msg_id`.
    /// Prefer `finish_handover_cas` when coordinating concurrent handovers.
    pub fn finish_handover(
        &self,
        room_id: &str,
        agent_id: &str,
        new_session_id: &str,
    ) -> Result<RoomMemberRecord, StoreError> {
        let new_session = new_session_id.trim();
        if new_session.is_empty() {
            return Err(StoreError::InvalidInput("new_session_id cannot be empty".into()));
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now_rfc3339();
        let member = query_room_member(&tx, room_id, agent_id)?
            .ok_or_else(|| StoreError::NotFound(format!("room member {agent_id} in {room_id}")))?;
        if !member.active_session_id.is_empty() && member.active_session_id != new_session {
            supersede_unverified_deliveries(
                &tx,
                room_id,
                agent_id,
                &member.active_session_id,
                &now,
            )?;
        }
        tx.execute(
            "UPDATE room_members
             SET active_session_id = ?3, handover_in_progress = 0,
                 handover_token = '', handover_started_at = ''
             WHERE room_id = ?1 AND agent_id = ?2",
            params![room_id, agent_id, new_session],
        )?;
        // Resume local deliveries parked during handover onto the newly finished session.
        backfill_parked_deliveries(&tx, room_id, agent_id, new_session, &now)?;
        let updated = query_room_member(&tx, room_id, agent_id)?
            .ok_or_else(|| StoreError::NotFound(format!("room member {agent_id} in {room_id}")))?;
        tx.commit()?;
        Ok(updated)
    }

    /// Atomically checks request idempotency, validates the room is not archived,
    /// resolves target member slots **inside the same `IMMEDIATE` transaction**,
    /// forces `Queued` status (without snapping to the old session) when a target
    /// has `handover_in_progress == 1`, and writes the message + delivery rows.
    ///
    /// Returns `(message, deliveries, is_duplicate)`.
    pub fn send_message_atomic(
        &self,
        input: &NewMessageInput,
        mention_targets: &[String],
        build_delivery: impl Fn(&RoomMemberRecord) -> Option<NewDeliveryIntent>,
    ) -> Result<(MessageRecord, Vec<DeliveryRecord>, bool), StoreError> {
        if input.room_id.trim().is_empty() || input.from_agent.trim().is_empty() {
            return Err(StoreError::InvalidInput(
                "room_id and from_agent are required".into(),
            ));
        }

        let req_id = input.request_id.trim();
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        // 1. Request idempotency check by (from_agent, request_id)
        if !req_id.is_empty() {
            if let Some(existing_msg) = query_message_by_request_id(&tx, &input.from_agent, req_id)? {
                ensure_request_id_matches(&existing_msg, input)?;
                let existing_deliveries = query_deliveries_for_message(&tx, &existing_msg.id)?;
                tx.commit()?;
                return Ok((existing_msg, existing_deliveries, true));
            }
        }

        // 2. Room check (must exist and not be archived)
        let room = query_room_by_id(&tx, &input.room_id)?
            .ok_or_else(|| StoreError::NotFound(format!("room {}", input.room_id)))?;
        if room.archived {
            return Err(StoreError::RoomArchived {
                room_id: room.id,
            });
        }

        // 3. Resolve each unique mention target slot in the SAME transaction
        let mut seen = HashSet::new();
        let mut resolved_deliveries = Vec::new();
        for target in mention_targets {
            let agent_id = target.trim();
            if agent_id.is_empty() || !seen.insert(agent_id.to_string()) {
                continue;
            }
            if let Some(member) = query_room_member(&tx, &input.room_id, agent_id)? {
                if let Some(mut intent) = build_delivery(&member) {
                    if member.handover_in_progress {
                        intent.status = DeliveryStatus::Queued;
                        intent.target_session_snapshot.clear();
                        if intent.detail.is_empty() {
                            intent.detail = "handover_in_progress".to_string();
                        }
                    }
                    resolved_deliveries.push(intent);
                }
            }
        }

        // 4. Insert message + deliveries atomically
        let (msg, delivery_records) =
            insert_msg_and_deliveries_tx(&tx, input, &resolved_deliveries)?;
        tx.commit()?;
        Ok((msg, delivery_records, false))
    }

    /// Inserts a message and all of its delivery intents atomically in a single SQLite transaction.
    /// If `input.request_id` is non-empty and already exists for `input.from_agent`,
    /// returns the existing message and deliveries without minting a new `msgId`.
    pub fn insert_message_with_deliveries(
        &self,
        input: &NewMessageInput,
        deliveries: &[NewDeliveryIntent],
    ) -> Result<(MessageRecord, Vec<DeliveryRecord>), StoreError> {
        if input.room_id.trim().is_empty() || input.from_agent.trim().is_empty() {
            return Err(StoreError::InvalidInput(
                "room_id and from_agent are required".into(),
            ));
        }

        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let req_id = input.request_id.trim();
        if !req_id.is_empty() {
            if let Some(existing_msg) = query_message_by_request_id(&tx, &input.from_agent, req_id)? {
                ensure_request_id_matches(&existing_msg, input)?;
                let existing_deliveries = query_deliveries_for_message(&tx, &existing_msg.id)?;
                tx.commit()?;
                return Ok((existing_msg, existing_deliveries));
            }
        }

        let (msg, delivery_records) = insert_msg_and_deliveries_tx(&tx, input, deliveries)?;
        tx.commit()?;
        Ok((msg, delivery_records))
    }

    /// Attach each pending mention to the first later directed wake actually read.
    /// Re-reading that wake returns the same batch, including after a lost response.
    pub fn silent_for_wake(&self, wake: &MessageRecord, agent: &str) -> Result<Vec<MessageRecord>, StoreError> {
        if wake.reply_policy == ReplyPolicy::Silent || !wake.mentions.iter().any(|a| a == agent) {
            return Ok(Vec::new());
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE silent_mentions SET wake_id=?1 WHERE agent_id=?2 AND wake_id IS NULL
             AND msg_id IN (SELECT id FROM messages WHERE room_id=?3 AND cursor<?4)
             AND EXISTS (SELECT 1 FROM deliveries WHERE msg_id=?1 AND agent_id=?2)",
            params![wake.id,agent,wake.room_id,wake.cursor],
        )?;
        let messages = tx.prepare(
            "SELECT cursor,id,request_id,room_id,from_agent,from_session,mentions_json,
                    reply_to,'silent',body,attachments_json,created_at FROM messages
             WHERE room_id=?1 AND id IN (SELECT msg_id FROM silent_mentions
                 WHERE agent_id=?2 AND wake_id=?3) ORDER BY cursor"
        )?.query_map(params![wake.room_id,agent,wake.id], row_to_message)?
            .collect::<Result<Vec<_>,_>>()?;
        tx.commit()?;
        Ok(messages)
    }

    pub fn get_message_by_id(&self, msg_id: &str) -> Result<Option<MessageRecord>, StoreError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT cursor, id, request_id, room_id, from_agent, from_session, mentions_json,
                    reply_to, CASE WHEN EXISTS(SELECT 1 FROM silent_mentions WHERE msg_id=messages.id)
                    THEN 'silent' ELSE reply_policy END, body, attachments_json, created_at
             FROM messages WHERE id = ?1",
            params![msg_id],
            row_to_message,
        )
        .optional()
        .map_err(Into::into)
    }

    /// Exact lookup for the namespaced email-wake transport reference only.
    pub(crate) fn get_message_by_cursor(&self, cursor:u64)->Result<Option<MessageRecord>,StoreError> {
        let cursor=u64_to_i64_checked(cursor,"cursor")?;
        let conn=self.lock()?;
        conn.query_row("SELECT cursor,id,request_id,room_id,from_agent,from_session,mentions_json,
            reply_to, CASE WHEN EXISTS(SELECT 1 FROM silent_mentions WHERE msg_id=messages.id)
                    THEN 'silent' ELSE reply_policy END, body, attachments_json, created_at FROM messages WHERE cursor=?1",
            params![cursor],row_to_message).optional().map_err(Into::into)
    }

    /// Returns a cursor-paginated slice of messages in ascending `cursor` order.
    ///
    /// - `after_cursor: Some(c)` fetches messages with `cursor > c` (forward).
    /// - `before_cursor: Some(c)` fetches messages with `cursor < c` (backward, reversed to ASC).
    /// - Both `None` fetches the latest `limit` messages (reversed to ASC).
    /// - Rejects cursors `> i64::MAX as u64` with `StoreError::InvalidInput`.
    /// - Clamps `limit` strictly to `1..=MAX_PAGE_LIMIT` (`1..=200`).
    pub fn list_messages_page(
        &self,
        room_id: &str,
        after_cursor: Option<u64>,
        before_cursor: Option<u64>,
        limit: usize,
    ) -> Result<PageResult<MessageRecord>, StoreError> {
        let after_i64 = match after_cursor {
            Some(c) => Some(u64_to_i64_checked(c, "after_cursor")?),
            None => None,
        };
        let before_i64 = match before_cursor {
            Some(c) => Some(u64_to_i64_checked(c, "before_cursor")?),
            None => None,
        };
        let eff_limit = limit.clamp(1, MAX_PAGE_LIMIT);
        let fetch_limit = (eff_limit as i64).saturating_add(1);
        let conn = self.lock()?;

        let (mut items, reverse_after) = if let Some(after) = after_i64 {
            let mut stmt = conn.prepare(
                "SELECT cursor, id, request_id, room_id, from_agent, from_session, mentions_json,
                        reply_to, CASE WHEN EXISTS(SELECT 1 FROM silent_mentions WHERE msg_id=messages.id)
                    THEN 'silent' ELSE reply_policy END, body, attachments_json, created_at
                 FROM messages
                 WHERE room_id = ?1 AND cursor > ?2
                 ORDER BY cursor ASC
                 LIMIT ?3",
            )?;
            let rows = stmt
                .query_map(params![room_id, after, fetch_limit], row_to_message)?
                .collect::<Result<Vec<_>, _>>()?;
            (rows, false)
        } else if let Some(before) = before_i64 {
            let mut stmt = conn.prepare(
                "SELECT cursor, id, request_id, room_id, from_agent, from_session, mentions_json,
                        reply_to, CASE WHEN EXISTS(SELECT 1 FROM silent_mentions WHERE msg_id=messages.id)
                    THEN 'silent' ELSE reply_policy END, body, attachments_json, created_at
                 FROM messages
                 WHERE room_id = ?1 AND cursor < ?2
                 ORDER BY cursor DESC
                 LIMIT ?3",
            )?;
            let rows = stmt
                .query_map(params![room_id, before, fetch_limit], row_to_message)?
                .collect::<Result<Vec<_>, _>>()?;
            (rows, true)
        } else {
            let mut stmt = conn.prepare(
                "SELECT cursor, id, request_id, room_id, from_agent, from_session, mentions_json,
                        reply_to, CASE WHEN EXISTS(SELECT 1 FROM silent_mentions WHERE msg_id=messages.id)
                    THEN 'silent' ELSE reply_policy END, body, attachments_json, created_at
                 FROM messages
                 WHERE room_id = ?1
                 ORDER BY cursor DESC
                 LIMIT ?2",
            )?;
            let rows = stmt
                .query_map(params![room_id, fetch_limit], row_to_message)?
                .collect::<Result<Vec<_>, _>>()?;
            (rows, true)
        };

        let has_more = items.len() > eff_limit;
        if has_more {
            items.truncate(eff_limit);
        }
        if reverse_after {
            items.reverse();
        }
        let prev_cursor = items.first().map(|m| m.cursor);
        let next_cursor = items.last().map(|m| m.cursor);

        Ok(PageResult {
            items,
            has_more,
            next_cursor,
            prev_cursor,
        })
    }

    pub fn list_deliveries_for_message(
        &self,
        msg_id: &str,
    ) -> Result<Vec<DeliveryRecord>, StoreError> {
        let conn = self.lock()?;
        query_deliveries_for_message(&conn, msg_id)
    }

    /// Returns non-terminal pending deliveries (`ledgered`, `accepted`, `queued`),
    /// strictly **excluding** `unknown` and terminal states (`delivered`, `skipped`, `failed`).
    pub fn list_pending_deliveries(
        &self,
        room_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<DeliveryRecord>, StoreError> {
        let eff_limit = limit.clamp(1, MAX_PAGE_LIMIT) as i64;
        let conn = self.lock()?;
        let rows = if let Some(rid) = room_id {
            let mut stmt = conn.prepare(
                "SELECT d.msg_id, d.agent_id, d.delivery_id, d.target_session_snapshot,
                        d.driver, d.status, d.detail, d.updated_at
                 FROM deliveries d
                 INNER JOIN messages m ON m.id = d.msg_id
                 WHERE m.room_id = ?1
                   AND d.status IN ('ledgered','accepted','queued')
                 ORDER BY d.updated_at ASC, d.msg_id ASC, d.agent_id ASC
                 LIMIT ?2",
            )?;
            let mapped = stmt
                .query_map(params![rid, eff_limit], row_to_delivery)?
                .collect::<Result<Vec<_>, _>>()?;
            mapped
        } else {
            let mut stmt = conn.prepare(
                "SELECT msg_id, agent_id, delivery_id, target_session_snapshot,
                        driver, status, detail, updated_at
                 FROM deliveries
                 WHERE status IN ('ledgered','accepted','queued')
                 ORDER BY updated_at ASC, msg_id ASC, agent_id ASC
                 LIMIT ?1",
            )?;
            let mapped = stmt
                .query_map(params![eff_limit], row_to_delivery)?
                .collect::<Result<Vec<_>, _>>()?;
            mapped
        };
        Ok(rows)
    }

    /// Only the process that has acquired the Office listener calls this at startup,
    /// before serving requests/starting new dispatch workers. Prior worker claims
    /// may already have emitted a wake, so record uncertainty instead of requeuing.
    pub(crate) fn mark_interrupted_claims(&self) -> Result<usize, StoreError> {
        let conn = self.lock()?;
        // Old releases allowed host/remote queue detail to overlap with our
        // internal handover markers. Once a target was resolved, there is no
        // durable proof that a queued row never crossed the submission boundary.
        // Park these rows as unknown too. Truly parked local rows with an empty
        // session have never been claimable and remain queued until an explicit bind.
        Ok(conn.execute(
            "UPDATE deliveries SET status = 'unknown',
               detail = CASE WHEN status = 'accepted' THEN ?1 ELSE ?2 END,
               updated_at = ?3
             WHERE (status = 'accepted' AND detail LIKE 'claimed:%')
               OR (status = 'queued' AND detail IN ('','handover_resumed','handover_in_progress','skipped_handover_in_progress')
                   AND (target_session_snapshot != '' OR driver = 'remote-wake'))",
            params![INTERRUPTED_CLAIM_DETAIL, LEGACY_UNVERIFIED_QUEUE_DETAIL, now_rfc3339()],
        )?)
    }

    /// A bounded, cursor-based sweep of receipt-check candidates. Ledgered and
    /// never-submitted queued rows are dispatched separately by the existing CAS
    /// claim path. Cursor pagination avoids starving later rows behind permanent
    /// uncertainty or offline hosts.
    pub(crate) fn list_recovery_receipts(
        &self,
        after_id: &str,
        limit: usize,
    ) -> Result<Vec<DeliveryRecord>, StoreError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT d.msg_id, d.agent_id, d.delivery_id, d.target_session_snapshot,
                    d.driver, d.status, d.detail, d.updated_at
             FROM deliveries d
             JOIN messages m ON m.id = d.msg_id
             JOIN rooms r ON r.id = m.room_id
             JOIN room_members rm ON rm.room_id = m.room_id AND rm.agent_id = d.agent_id
             WHERE d.delivery_id > ?1 AND r.archived = 0 AND rm.handover_in_progress = 0
               AND ((d.driver = 'plugin-http' AND rm.kind = 'local'
                     AND d.target_session_snapshot != ''
                     AND rm.active_session_id = d.target_session_snapshot)
                    OR (d.driver = 'remote-wake' AND rm.kind = 'remote'))
               AND (d.status = 'accepted'
                    OR (d.status = 'queued' AND d.detail NOT IN ('unsubmitted:handover-resumed-v2','unsubmitted:handover-in-progress-v2'))
                    OR (d.status = 'unknown' AND (d.detail IN (?3, ?4)
                        OR (d.driver = 'plugin-http' AND d.detail GLOB 'http-timeout:?*'))))
             ORDER BY d.delivery_id ASC LIMIT ?2",
        )?;
        let rows = stmt.query_map(
            params![after_id, limit.clamp(1, MAX_PAGE_LIMIT) as i64, INTERRUPTED_CLAIM_DETAIL, LEGACY_UNVERIFIED_QUEUE_DETAIL],
            row_to_delivery,
        )?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub(crate) fn recovery_receipt_room(
        &self, expected: &DeliveryRecord,
    ) -> Result<Option<String>, StoreError> {
        let conn = self.lock()?;
        query_recovery_receipt_room(&conn, expected)
    }

    /// Receipt-only transition against the exact selected snapshot. Local
    /// callers must first verify authenticated native item/turn evidence.
    /// A remote queue receipt is keyed by target, message and delivery ID;
    /// it can restore a queued/accepted receipt, but cannot create a new wake.
    pub(crate) fn apply_recovery_receipt(
        &self, expected: &DeliveryRecord, status: DeliveryStatus, detail: &str,
    ) -> Result<bool, StoreError> {
        let safe = if expected.driver == "plugin-http" {
            status == DeliveryStatus::Delivered
        } else if expected.driver == "remote-wake" {
            match status {
                DeliveryStatus::Delivered => detail == "gemini-bridge:sent",
                DeliveryStatus::Accepted => detail == "remote-mail:sent",
                DeliveryStatus::Queued => detail == "remote-queue:pending",
                _ => false,
            }
        } else { false };
        if !safe || (status == expected.status && detail == expected.detail) {
            return Ok(false);
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if query_recovery_receipt_room(&tx, expected)?.is_none() {
            return Ok(false);
        }
        let changed = tx.execute(
            "UPDATE deliveries SET status = ?2, detail = ?3, updated_at = ?4
             WHERE delivery_id = ?1",
            params![expected.delivery_id, status.as_str(), detail, now_rfc3339()],
        )?;
        tx.commit()?;
        Ok(changed == 1)
    }

    pub fn list_workspaces(&self) -> Result<Vec<WorkspaceRecord>, StoreError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, name, path, room_id, created_at, updated_at
             FROM workspaces
             ORDER BY (id = ?1) DESC, updated_at DESC, id ASC",
        )?;
        let rows = stmt
            .query_map(params![LOBBY_WORKSPACE_ID], |r| {
                Ok(WorkspaceRecord {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    path: r.get(2)?,
                    room_id: r.get(3)?,
                    created_at: r.get(4)?,
                    updated_at: r.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn archive_room(&self, room_id: &str, archived: bool) -> Result<RoomRecord, StoreError> {
        if room_id == LOBBY_ROOM_ID && archived {
            return Err(StoreError::InvalidInput(
                "default lobby room cannot be archived".into(),
            ));
        }
        let now = now_rfc3339();
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE rooms SET archived = ?2, updated_at = ?3 WHERE id = ?1",
            params![room_id, if archived { 1 } else { 0 }, now],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound(format!("room {room_id}")));
        }
        let room = query_room_by_id(&tx, room_id)?
            .ok_or_else(|| StoreError::NotFound(format!("room {room_id}")))?;
        tx.commit()?;
        Ok(room)
    }

    pub fn remove_room_member(&self, room_id: &str, agent_id: &str) -> Result<bool, StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "DELETE FROM room_members WHERE room_id = ?1 AND agent_id = ?2",
            params![room_id, agent_id],
        )?;
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Atomically claims eligible `ledgered` / `queued` deliveries for `worker_id` by
    /// transitioning them to `accepted` with `detail = format!("claimed:{worker_id}")`.
    /// Strictly **excludes** `unknown`, `accepted`, `offline`, terminal states, and any member
    /// currently in `handover_in_progress = 1` or local queued rows lacking a resolved session.
    pub fn claim_pending_deliveries(
        &self,
        worker_id: &str,
        room_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<DeliveryRecord>, StoreError> {
        let worker = worker_id.trim();
        if worker.is_empty() {
            return Err(StoreError::InvalidInput("worker_id cannot be empty".into()));
        }
        let eff_limit = limit.clamp(1, MAX_PAGE_LIMIT) as i64;
        let now = now_rfc3339();
        let detail = format!("claimed:{worker}");

        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let mut candidates = if let Some(rid) = room_id {
            let mut stmt = tx.prepare(
                "SELECT d.msg_id, d.agent_id, d.delivery_id, d.target_session_snapshot,
                        d.driver, d.status, d.detail, d.updated_at
                 FROM deliveries d
                 INNER JOIN messages m ON m.id = d.msg_id
                 LEFT JOIN room_members rm ON rm.room_id = m.room_id AND rm.agent_id = d.agent_id
                 WHERE m.room_id = ?1
                   AND (d.status = 'ledgered' OR (d.status = 'queued' AND d.detail IN ('unsubmitted:handover-resumed-v2','unsubmitted:handover-in-progress-v2')))
                   AND COALESCE(rm.handover_in_progress, 0) = 0
                   AND (COALESCE(rm.kind, 'local') = 'remote' OR d.target_session_snapshot != '')
                 ORDER BY d.updated_at ASC, d.msg_id ASC, d.agent_id ASC
                 LIMIT ?2",
            )?;
            let mapped = stmt
                .query_map(params![rid, eff_limit], row_to_delivery)?
                .collect::<Result<Vec<_>, _>>()?;
            mapped
        } else {
            let mut stmt = tx.prepare(
                "SELECT d.msg_id, d.agent_id, d.delivery_id, d.target_session_snapshot,
                        d.driver, d.status, d.detail, d.updated_at
                 FROM deliveries d
                 INNER JOIN messages m ON m.id = d.msg_id
                 LEFT JOIN room_members rm ON rm.room_id = m.room_id AND rm.agent_id = d.agent_id
                 WHERE (d.status = 'ledgered' OR (d.status = 'queued' AND d.detail IN ('unsubmitted:handover-resumed-v2','unsubmitted:handover-in-progress-v2')))
                   AND COALESCE(rm.handover_in_progress, 0) = 0
                   AND (COALESCE(rm.kind, 'local') = 'remote' OR d.target_session_snapshot != '')
                 ORDER BY d.updated_at ASC, d.msg_id ASC, d.agent_id ASC
                 LIMIT ?1",
            )?;
            let mapped = stmt
                .query_map(params![eff_limit], row_to_delivery)?
                .collect::<Result<Vec<_>, _>>()?;
            mapped
        };

        for rec in &mut candidates {
            let changed = tx.execute(
                "UPDATE deliveries
                 SET status = 'accepted', detail = ?2, updated_at = ?3
                 WHERE delivery_id = ?1 AND status IN ('ledgered','queued')",
                params![rec.delivery_id, detail, now],
            )?;
            if changed > 0 {
                rec.status = DeliveryStatus::Accepted;
                rec.detail = detail.clone();
                rec.updated_at = now.clone();
            }
        }
        tx.commit()?;
        Ok(candidates)
    }

    /// Fetches a single delivery record by its `delivery_id`.
    pub fn get_delivery_by_id(
        &self,
        delivery_id: &str,
    ) -> Result<Option<DeliveryRecord>, StoreError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT msg_id, agent_id, delivery_id, target_session_snapshot, driver, status, detail, updated_at
             FROM deliveries
             WHERE delivery_id = ?1",
            params![delivery_id],
            row_to_delivery,
        )
        .optional()
        .map_err(StoreError::from)
    }

    /// Preflight the one terminal-state exception: a local HTTP timeout whose
    /// original room/session is still current. No host I/O is allowed if stale.
    pub(crate) fn timeout_receipt_room(
        &self,
        expected: &DeliveryRecord,
    ) -> Result<Option<String>, StoreError> {
        let conn = self.lock()?;
        query_timeout_receipt_room(&conn, expected)
    }

    /// Apply verified host evidence ONLY to the exact unknown timeout snapshot.
    /// Check again inside an IMMEDIATE transaction so a concurrent handover,
    /// archive, reclassification or receipt cannot be overwritten.
    pub(crate) fn promote_timeout_receipt(
        &self,
        expected: &DeliveryRecord,
        detail: &str,
    ) -> Result<bool, StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if query_timeout_receipt_room(&tx, expected)?.is_none() {
            return Ok(false);
        }
        let changed = tx.execute(
            "UPDATE deliveries SET status = 'delivered', detail = ?2, updated_at = ?3
             WHERE delivery_id = ?1 AND msg_id = ?4 AND agent_id = ?5",
            params![expected.delivery_id, detail, now_rfc3339(), expected.msg_id, expected.agent_id],
        )?;
        tx.commit()?;
        Ok(changed == 1)
    }

    /// Updates a delivery row matched by `delivery_id`, enforcing the legal
    /// `DeliveryStatus` state machine. Terminal states (`delivered`, `skipped`,
    /// `failed`, `unknown`) cannot be overwritten by this general method.
    ///
    /// Returns `Ok(true)` if the row changed, `Ok(false)` if already at `next_status`.
    pub fn update_delivery_status_by_id(
        &self,
        delivery_id: &str,
        next_status: DeliveryStatus,
        detail: &str,
    ) -> Result<bool, StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (current_str, current_detail): (String, String) = tx
            .query_row(
                "SELECT status, detail FROM deliveries WHERE delivery_id = ?1",
                params![delivery_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("delivery {delivery_id}")))?;
        let current = DeliveryStatus::parse(&current_str).unwrap_or(DeliveryStatus::Unknown);
        if current == next_status {
            // Allow upgrading local worker claim detail ("claimed:...") to host acceptance detail ("host_accepted...").
            if current == DeliveryStatus::Accepted
                && current_detail.starts_with("claimed:")
                && detail.starts_with("host_accepted")
            {
                let now = now_rfc3339();
                tx.execute(
                    "UPDATE deliveries SET detail = ?2, updated_at = ?3 WHERE delivery_id = ?1",
                    params![delivery_id, detail, now],
                )?;
                tx.commit()?;
                return Ok(true);
            }
            return Ok(false);
        }
        if !current.can_transition_to(next_status) {
            return Err(StoreError::InvalidStatusTransition {
                delivery_id: delivery_id.to_string(),
                from: current,
                to: next_status,
            });
        }
        let now = now_rfc3339();
        tx.execute(
            "UPDATE deliveries
             SET status = ?2, detail = ?3, updated_at = ?4
             WHERE delivery_id = ?1",
            params![delivery_id, next_status.as_str(), detail, now],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Updates a delivery row matched by `(msg_id, agent_id)`, enforcing the legal
    /// `DeliveryStatus` state machine.
    pub fn update_delivery_status(
        &self,
        msg_id: &str,
        agent_id: &str,
        status: DeliveryStatus,
        detail: &str,
    ) -> Result<(), StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(String, String)> = tx
            .query_row(
                "SELECT delivery_id, status FROM deliveries WHERE msg_id = ?1 AND agent_id = ?2",
                params![msg_id, agent_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((delivery_id, current_str)) = row else {
            return Err(StoreError::NotFound(format!(
                "delivery ({msg_id}, {agent_id})"
            )));
        };
        let current = DeliveryStatus::parse(&current_str).unwrap_or(DeliveryStatus::Unknown);
        if current == status {
            return Ok(());
        }
        if !current.can_transition_to(status) {
            return Err(StoreError::InvalidStatusTransition {
                delivery_id,
                from: current,
                to: status,
            });
        }
        let now = now_rfc3339();
        tx.execute(
            "UPDATE deliveries
             SET status = ?3, detail = ?4, updated_at = ?5
             WHERE msg_id = ?1 AND agent_id = ?2",
            params![msg_id, agent_id, status.as_str(), detail, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Monotonically advances a member's read cursor after verifying `up_to_cursor`
    /// is within `i64::MAX` and that a message actually exists in `room_id` with
    /// `(cursor, id) == (up_to_cursor, msg_id)`. Never regresses `last_read_cursor`.
    pub fn mark_read(
        &self,
        room_id: &str,
        agent_id: &str,
        up_to_cursor: u64,
        msg_id: &str,
    ) -> Result<RoomMemberRecord, StoreError> {
        let cursor_i64 = u64_to_i64_checked(up_to_cursor, "up_to_cursor")?;
        if msg_id.trim().is_empty() {
            return Err(StoreError::InvalidInput("msg_id cannot be empty".into()));
        }

        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM messages WHERE room_id = ?1 AND cursor = ?2 AND id = ?3",
                params![room_id, cursor_i64, msg_id],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(StoreError::NotFound(format!(
                "message ({room_id}, cursor={up_to_cursor}, id={msg_id})"
            )));
        }

        tx.execute(
            "UPDATE room_members
             SET last_read_cursor = ?3, last_read_msg_id = ?4
             WHERE room_id = ?1 AND agent_id = ?2 AND ?3 > last_read_cursor",
            params![room_id, agent_id, cursor_i64, msg_id],
        )?;
        let member = query_room_member(&tx, room_id, agent_id)?
            .ok_or_else(|| StoreError::NotFound(format!("room member {agent_id} in {room_id}")))?;
        tx.commit()?;
        Ok(member)
    }

    pub fn unread_count(&self, room_id: &str, agent_id: &str) -> Result<u64, StoreError> {
        let conn = self.lock()?;
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM messages
             WHERE room_id = ?1 AND cursor > COALESCE((
                 SELECT last_read_cursor FROM room_members WHERE room_id = ?1 AND agent_id = ?2
             ), 0)",
            params![room_id, agent_id],
            |row| row.get(0),
        )?;
        Ok(count.max(0) as u64)
    }

    /// Moves legacy v1 ledger files from `data_root` into `<data_root>/archive/office-v1-<stamp>/`.
    ///
    /// Strictly preserves `address.json`, `usage`, `context`, `attachments/`, `md/`, and
    /// any existing `office_v2.db*` files in place.
    pub fn archive_legacy_v1(data_root: &Path, stamp: &str) -> Result<ArchiveReport, StoreError> {
        validate_single_segment(stamp)?;
        let archive_dir = data_root.join("archive").join(format!("office-v1-{stamp}"));
        fs::create_dir_all(&archive_dir)?;

        let mut moved = Vec::new();
        let mut skipped_missing = Vec::new();
        let mut preserved = Vec::new();

        for name in PRESERVED_ENTRIES {
            if data_root.join(name).exists() {
                preserved.push((*name).to_string());
            }
        }

        let entries = fs::read_dir(data_root)?;
        for entry in entries {
            let entry = entry?;
            let file_name_os = entry.file_name();
            let Some(name) = file_name_os.to_str() else {
                continue;
            };
            if PRESERVED_ENTRIES.contains(&name) {
                continue;
            }
            if !is_legacy_archive_target(name) {
                continue;
            }
            let src = entry.path();
            if !src.is_file() {
                continue;
            }
            let dst = archive_dir.join(name);
            fs::rename(&src, &dst)?;
            moved.push(name.to_string());
        }

        for expected in LEGACY_EXACT_FILES {
            if !moved.iter().any(|m| m == expected) {
                skipped_missing.push((*expected).to_string());
            }
        }
        moved.sort();
        skipped_missing.sort();
        preserved.sort();

        Ok(ArchiveReport {
            archive_dir,
            moved,
            skipped_missing,
            preserved,
        })
    }

    /// Strictly read-only reader for archived legacy v1 JSONL ledger files.
    pub fn read_legacy_archive(
        archive_dir: &Path,
        legacy_seq: Option<u64>,
        legacy_msg_id: Option<&str>,
        after_seq: Option<u64>,
        limit: usize,
    ) -> Result<Vec<Value>, StoreError> {
        if limit == 0 || !archive_dir.is_dir() {
            return Ok(Vec::new());
        }

        let mut results = Vec::new();
        for name in LEGACY_LEDGER_CANDIDATES {
            let path = archive_dir.join(name);
            if !path.is_file() {
                continue;
            }
            let file = OpenOptions::new().read(true).open(&path)?;
            let reader = BufReader::new(file);
            for line in reader.lines() {
                let line = line?;
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                if let Some(want_seq) = legacy_seq {
                    if val.get("seq").and_then(Value::as_u64) != Some(want_seq) {
                        continue;
                    }
                }
                if let Some(want_id) = legacy_msg_id {
                    if val.get("id").and_then(Value::as_str) != Some(want_id) {
                        continue;
                    }
                }
                if let Some(min_seq) = after_seq {
                    match val.get("seq").and_then(Value::as_u64) {
                        Some(s) if s > min_seq => {}
                        _ => continue,
                    }
                }
                results.push(val);
                if results.len() >= limit {
                    return Ok(results);
                }
            }
        }
        Ok(results)
    }
}

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

fn u64_to_i64_checked(val: u64, field: &str) -> Result<i64, StoreError> {
    if val > i64::MAX as u64 {
        return Err(StoreError::InvalidInput(format!(
            "{field} exceeds i64::MAX: {val}"
        )));
    }
    Ok(val as i64)
}

fn ensure_column_exists(
    conn: &Connection,
    table: &str,
    column: &str,
    sql_type_default: &str,
) -> Result<(), StoreError> {
    let pragma = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&pragma)?;
    let cols: Vec<String> = stmt
        .query_map([], |row| row.get(1))?
        .collect::<Result<Vec<_>, _>>()?;
    if !cols.iter().any(|c| c == column) {
        let alter = format!("ALTER TABLE {table} ADD COLUMN {column} {sql_type_default}");
        conn.execute(&alter, [])?;
    }
    Ok(())
}

fn resolve_lexical_segments(path: &str, anchored_at_root: bool) -> Vec<&str> {
    let mut stack: Vec<&str> = Vec::new();
    for seg in path.split('\\') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if let Some(top) = stack.last() {
                if *top != ".." {
                    stack.pop();
                    continue;
                }
            }
            if !anchored_at_root {
                stack.push(seg);
            }
            continue;
        }
        stack.push(seg);
    }
    stack
}

fn insert_msg_and_deliveries_tx(
    tx: &Transaction<'_>,
    input: &NewMessageInput,
    deliveries: &[NewDeliveryIntent],
) -> Result<(MessageRecord, Vec<DeliveryRecord>), StoreError> {
    let msg_id = match input.id.as_deref() {
        Some(id) if !id.trim().is_empty() => {
            if !is_valid_prefixed_ulid("msg", id) {
                return Err(StoreError::InvalidInput(format!(
                    "invalid message id (expected msg_<ulid>): {id}"
                )));
            }
            id.to_string()
        }
        _ => new_msg_id(),
    };

    let req_id = input.request_id.trim().to_string();
    let mentions_json = serde_json::to_string(&input.mentions)?;
    let attachments_json = serde_json::to_string(&input.attachments)?;
    let now = now_rfc3339();

    tx.execute(
        "INSERT INTO messages (
            id, request_id, room_id, from_agent, from_session, mentions_json,
            reply_to, reply_policy, body, attachments_json, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            msg_id,
            req_id,
            input.room_id,
            input.from_agent,
            input.from_session,
            mentions_json,
            input.reply_to,
            // Older databases constrain reply_policy to the original three values.
            if input.reply_policy == ReplyPolicy::Silent { "none" } else { input.reply_policy.as_str() },
            input.body,
            attachments_json,
            now,
        ],
    )?;
    let cursor = tx.last_insert_rowid() as u64;

    if input.reply_policy == ReplyPolicy::Silent {
        if input.mentions.is_empty() || !deliveries.is_empty() {
            return Err(StoreError::InvalidInput("silent requires recipients and no wakes".into()));
        }
        for agent in &input.mentions {
            tx.execute("INSERT INTO silent_mentions(msg_id,agent_id) VALUES(?1,?2)", params![msg_id,agent])?;
        }
    }
    let mut delivery_records = Vec::with_capacity(deliveries.len());
    for intent in deliveries {
        tx.execute(
            "INSERT INTO deliveries (
                msg_id, agent_id, delivery_id, target_session_snapshot,
                driver, status, detail, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                msg_id,
                intent.agent_id,
                intent.delivery_id,
                intent.target_session_snapshot,
                intent.driver,
                intent.status.as_str(),
                intent.detail,
                now,
            ],
        )?;
        delivery_records.push(DeliveryRecord {
            msg_id: msg_id.clone(),
            agent_id: intent.agent_id.clone(),
            delivery_id: intent.delivery_id.clone(),
            target_session_snapshot: intent.target_session_snapshot.clone(),
            driver: intent.driver.clone(),
            status: intent.status,
            detail: intent.detail.clone(),
            updated_at: now.clone(),
        });
    }

    let msg = MessageRecord {
        cursor,
        id: msg_id,
        request_id: req_id,
        room_id: input.room_id.clone(),
        from_agent: input.from_agent.clone(),
        from_session: input.from_session.clone(),
        mentions: input.mentions.clone(),
        reply_to: input.reply_to.clone(),
        reply_policy: input.reply_policy,
        body: input.body.clone(),
        attachments: input.attachments.clone(),
        created_at: now,
    };
    Ok((msg, delivery_records))
}

fn is_legacy_archive_target(name: &str) -> bool {
    if LEGACY_EXACT_FILES.contains(&name) {
        return true;
    }
    if name.starts_with("tasks") && name.contains(".json") {
        return true;
    }
    if name.starts_with("seq") {
        return true;
    }
    false
}

fn validate_single_segment(seg: &str) -> Result<(), StoreError> {
    let s = seg.trim();
    if s.is_empty()
        || s == "."
        || s == ".."
        || s.contains("..")
        || s.contains('/')
        || s.contains('\\')
        || s.contains(':')
        || s.chars().any(|c| c.is_control())
    {
        return Err(StoreError::InvalidInput(format!(
            "invalid archive stamp: {seg}"
        )));
    }
    Ok(())
}

// Shared preflight/CAS predicate; compare the full delivery snapshot and
// current member binding under the calling connection/transaction.
fn query_timeout_receipt_room(
    conn: &Connection,
    expected: &DeliveryRecord,
) -> Result<Option<String>, StoreError> {
    if !expected.is_http_timeout_unknown() {
        return Ok(None);
    }
    conn.query_row(
        "SELECT m.room_id FROM deliveries d
         JOIN messages m ON m.id = d.msg_id
         JOIN rooms r ON r.id = m.room_id
         JOIN room_members rm ON rm.room_id = m.room_id AND rm.agent_id = d.agent_id
         WHERE d.delivery_id = ?1 AND d.msg_id = ?2 AND d.agent_id = ?3
           AND d.target_session_snapshot = ?4 AND d.driver = 'plugin-http'
           AND d.status = 'unknown' AND d.detail = ?5 AND d.updated_at = ?6
           AND r.archived = 0 AND rm.kind = 'local' AND rm.handover_in_progress = 0
           AND rm.active_session_id = d.target_session_snapshot",
        params![
            expected.delivery_id, expected.msg_id, expected.agent_id,
            expected.target_session_snapshot, expected.detail, expected.updated_at
        ],
        |row| row.get(0),
    )
    .optional()
    .map_err(StoreError::from)
}

fn query_recovery_receipt_room(
    conn: &Connection, expected: &DeliveryRecord,
) -> Result<Option<String>, StoreError> {
    conn.query_row(
        "SELECT m.room_id FROM deliveries d
         JOIN messages m ON m.id = d.msg_id
         JOIN rooms r ON r.id = m.room_id
         JOIN room_members rm ON rm.room_id = m.room_id AND rm.agent_id = d.agent_id
         WHERE d.delivery_id = ?1 AND d.msg_id = ?2 AND d.agent_id = ?3
           AND d.target_session_snapshot = ?4 AND d.driver = ?5
           AND d.status = ?6 AND d.detail = ?7 AND d.updated_at = ?8
           AND r.archived = 0 AND rm.handover_in_progress = 0
           AND ((d.driver = 'plugin-http' AND rm.kind = 'local'
                 AND d.target_session_snapshot != '' AND rm.active_session_id = d.target_session_snapshot)
                OR (d.driver = 'remote-wake' AND rm.kind = 'remote'))
           AND (d.status = 'accepted'
                OR (d.status = 'queued' AND d.detail NOT IN ('unsubmitted:handover-resumed-v2','unsubmitted:handover-in-progress-v2'))
                OR (d.status = 'unknown' AND (d.detail IN (?9, ?10)
                    OR (d.driver = 'plugin-http' AND d.detail GLOB 'http-timeout:?*'))))",
        params![
            expected.delivery_id, expected.msg_id, expected.agent_id, expected.target_session_snapshot,
            expected.driver, expected.status.as_str(), expected.detail, expected.updated_at,
            INTERRUPTED_CLAIM_DETAIL, LEGACY_UNVERIFIED_QUEUE_DETAIL,
        ], |row| row.get(0),
    ).optional().map_err(StoreError::from)
}

fn supersede_unverified_deliveries(
    tx: &Transaction<'_>,
    room_id: &str,
    agent_id: &str,
    old_session_id: &str,
    now: &str,
) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE deliveries
         SET status = 'unknown', detail = 'handover_superseded', updated_at = ?4
         WHERE agent_id = ?2
           AND target_session_snapshot = ?3
           AND (status IN ('ledgered','accepted','queued')
                OR (status = 'unknown' AND driver = 'plugin-http'
                    AND (detail GLOB 'http-timeout:?*' OR detail IN ('recovery:interrupted-claim','recovery:legacy-queued-unverified'))))
           AND msg_id IN (SELECT id FROM messages WHERE room_id = ?1)",
        params![room_id, agent_id, old_session_id, now],
    )?;
    Ok(())
}

/// Restores local deliveries that were parked without a target session
/// (`target_session_snapshot = ''`, status `queued` during handover or a still
/// unclaimed `ledgered` row for a slot with no session yet) back to the member's
/// live session, inside the caller's transaction.
///
/// - Cancel / stale-lock recovery: the original session is still active, so
///   pass it here together with clearing `handover_in_progress`.
/// - First bind of an empty slot: pass the newly bound session so parked
///   deliveries for that agent are resumed once the slot has a session.
/// - Empty `session_id` (no session bound yet) keeps them parked for a later bind.
/// Only `local` members are backfilled (remote wake never targets a session).
pub(crate) fn backfill_parked_deliveries(
    tx: &Transaction<'_>,
    room_id: &str,
    agent_id: &str,
    session_id: &str,
    now: &str,
) -> Result<u64, StoreError> {
    let session = session_id.trim();
    if session.is_empty() {
        return Ok(0);
    }
    let changed = tx.execute(
        "UPDATE deliveries
         SET target_session_snapshot = ?3, detail = ?5, updated_at = ?4
         WHERE agent_id = ?2
           AND status IN ('ledgered','queued')
           AND target_session_snapshot = ''
           AND msg_id IN (SELECT id FROM messages WHERE room_id = ?1)
           AND EXISTS (
               SELECT 1 FROM room_members rm
               WHERE rm.room_id = ?1 AND rm.agent_id = ?2 AND rm.kind = 'local'
           )",
        params![room_id, agent_id, session, now, UNSUBMITTED_HANDOVER_RESUMED],
    )?;
    Ok(changed as u64)
}

fn query_workspace_by_norm_path(
    conn: &Connection,
    norm_path: &str,
) -> Result<Option<WorkspaceRecord>, StoreError> {
    conn.query_row(
        "SELECT id, name, path, room_id, created_at, updated_at FROM workspaces WHERE path = ?1",
        params![norm_path],
        row_to_workspace,
    )
    .optional()
    .map_err(Into::into)
}

fn query_room_by_id(conn: &Connection, room_id: &str) -> Result<Option<RoomRecord>, StoreError> {
    conn.query_row(
        "SELECT id, workspace_id, name, topic, archived, created_at, updated_at FROM rooms WHERE id = ?1",
        params![room_id],
        row_to_room,
    )
    .optional()
    .map_err(Into::into)
}

fn query_room_member(
    conn: &Connection,
    room_id: &str,
    agent_id: &str,
) -> Result<Option<RoomMemberRecord>, StoreError> {
    conn.query_row(
        "SELECT room_id, agent_id, kind, active_session_id, handover_in_progress,
                handover_token, handover_started_at, wake_mode, last_read_cursor,
                last_read_msg_id, joined_at
         FROM room_members WHERE room_id = ?1 AND agent_id = ?2",
        params![room_id, agent_id],
        row_to_room_member,
    )
    .optional()
    .map_err(Into::into)
}

fn query_message_by_request_id(
    conn: &Connection,
    from_agent: &str,
    request_id: &str,
) -> Result<Option<MessageRecord>, StoreError> {
    conn.query_row(
        "SELECT cursor, id, request_id, room_id, from_agent, from_session, mentions_json,
                reply_to, CASE WHEN EXISTS(SELECT 1 FROM silent_mentions WHERE msg_id=messages.id)
                    THEN 'silent' ELSE reply_policy END, body, attachments_json, created_at
         FROM messages WHERE from_agent = ?1 AND request_id = ?2",
        params![from_agent, request_id],
        row_to_message,
    )
    .optional()
    .map_err(Into::into)
}

/// A replay with the same `(from_agent, request_id)` is only idempotent when it
/// refers to the same room and the same logical message (reply target, reply
/// policy, body, mentions, attachments). Otherwise it is a conflict (409), never
/// a silent success returning the old message under a new room id.
fn ensure_request_id_matches(
    existing: &MessageRecord,
    incoming: &NewMessageInput,
) -> Result<(), StoreError> {
    let same_room = existing.room_id == incoming.room_id;
    let same_content = existing.body == incoming.body
        && existing.reply_to == incoming.reply_to
        && existing.reply_policy == incoming.reply_policy
        && existing.attachments == incoming.attachments
        && same_string_set(&existing.mentions, &incoming.mentions);
    if same_room && same_content {
        return Ok(());
    }
    Err(StoreError::RequestIdConflict {
        request_id: existing.request_id.clone(),
        existing_msg_id: existing.id.clone(),
        existing_room_id: existing.room_id.clone(),
    })
}

fn same_string_set(a: &[String], b: &[String]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut x: Vec<&str> = a.iter().map(String::as_str).collect();
    let mut y: Vec<&str> = b.iter().map(String::as_str).collect();
    x.sort_unstable();
    y.sort_unstable();
    x == y
}

fn query_deliveries_for_message(
    conn: &Connection,
    msg_id: &str,
) -> Result<Vec<DeliveryRecord>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT msg_id, agent_id, delivery_id, target_session_snapshot,
                driver, status, detail, updated_at
         FROM deliveries
         WHERE msg_id = ?1
         ORDER BY agent_id ASC",
    )?;
    let rows = stmt
        .query_map(params![msg_id], row_to_delivery)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn row_to_workspace(row: &Row<'_>) -> rusqlite::Result<WorkspaceRecord> {
    Ok(WorkspaceRecord {
        id: row.get(0)?,
        name: row.get(1)?,
        path: row.get(2)?,
        room_id: row.get(3)?,
        created_at: row.get(4)?,
        updated_at: row.get(5)?,
    })
}

fn row_to_room(row: &Row<'_>) -> rusqlite::Result<RoomRecord> {
    let archived_int: i64 = row.get(4)?;
    Ok(RoomRecord {
        id: row.get(0)?,
        workspace_id: row.get(1)?,
        name: row.get(2)?,
        topic: row.get(3)?,
        archived: archived_int != 0,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
    })
}

fn row_to_room_member(row: &Row<'_>) -> rusqlite::Result<RoomMemberRecord> {
    let kind_str: String = row.get(2)?;
    let handover_int: i64 = row.get(4)?;
    let wake_str: String = row.get(7)?;
    let cursor_int: i64 = row.get(8)?;
    Ok(RoomMemberRecord {
        room_id: row.get(0)?,
        agent_id: row.get(1)?,
        kind: MemberKind::parse(&kind_str).unwrap_or(MemberKind::Local),
        active_session_id: row.get(3)?,
        handover_in_progress: handover_int != 0,
        handover_token: row.get(5)?,
        handover_started_at: row.get(6)?,
        wake_mode: WakeMode::parse(&wake_str).unwrap_or(WakeMode::Auto),
        last_read_cursor: cursor_int.max(0) as u64,
        last_read_msg_id: row.get(9)?,
        joined_at: row.get(10)?,
    })
}

fn row_to_message(row: &Row<'_>) -> rusqlite::Result<MessageRecord> {
    let cursor_int: i64 = row.get(0)?;
    let mentions_json: String = row.get(6)?;
    let reply_policy_str: String = row.get(8)?;
    let attachments_json: String = row.get(10)?;
    let mentions: Vec<String> = serde_json::from_str(&mentions_json).unwrap_or_default();
    let attachments: Vec<Value> = serde_json::from_str(&attachments_json).unwrap_or_default();
    Ok(MessageRecord {
        cursor: cursor_int.max(0) as u64,
        id: row.get(1)?,
        request_id: row.get(2)?,
        room_id: row.get(3)?,
        from_agent: row.get(4)?,
        from_session: row.get(5)?,
        mentions,
        reply_to: row.get(7)?,
        reply_policy: ReplyPolicy::parse(&reply_policy_str).unwrap_or(ReplyPolicy::None),
        body: row.get(9)?,
        attachments,
        created_at: row.get(11)?,
    })
}

fn row_to_delivery(row: &Row<'_>) -> rusqlite::Result<DeliveryRecord> {
    let status_str: String = row.get(5)?;
    Ok(DeliveryRecord {
        msg_id: row.get(0)?,
        agent_id: row.get(1)?,
        delivery_id: row.get(2)?,
        target_session_snapshot: row.get(3)?,
        driver: row.get(4)?,
        status: DeliveryStatus::parse(&status_str).unwrap_or(DeliveryStatus::Unknown),
        detail: row.get(6)?,
        updated_at: row.get(7)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashSet;
    use std::sync::Arc;
    use std::thread;
    use tempfile::tempdir;

    #[test]
    fn windows_path_normalization_and_workspace_dedup() {
        assert_eq!(
            OfficeV2Store::normalize_windows_path(r"D:\a\b\"),
            r"d:\a\b"
        );
        assert_eq!(
            OfficeV2Store::normalize_windows_path("d:/a/b"),
            r"d:\a\b"
        );
        assert_eq!(
            OfficeV2Store::normalize_windows_path("  D:/a//b/c/  "),
            r"d:\a\b\c"
        );
        assert_eq!(OfficeV2Store::normalize_windows_path("D:\\"), r"d:\");
        assert_eq!(OfficeV2Store::normalize_windows_path("d:/"), r"d:\");
        assert_eq!(
            OfficeV2Store::normalize_windows_path(r"D:\Foo\Bar"),
            r"d:\foo\bar"
        );
        assert_eq!(
            OfficeV2Store::normalize_windows_path(r"d:\foo\x\..\.\bar\"),
            r"d:\foo\bar"
        );
        assert_eq!(
            OfficeV2Store::normalize_windows_path(r"d:\..\..\a"),
            r"d:\a"
        );

        let store = OfficeV2Store::open_in_memory().unwrap();
        let lobby = store.get_room(LOBBY_ROOM_ID).unwrap().unwrap();
        assert_eq!(lobby.workspace_id, LOBBY_WORKSPACE_ID);

        let (ws1, room1) = store.ensure_workspace_and_room("Proj A", r"D:\Foo\Bar\").unwrap();
        let (ws2, room2) = store.ensure_workspace_and_room("Proj A Dup", "d:/foo/x/../bar").unwrap();
        assert_eq!(ws1.id, ws2.id);
        assert_eq!(room1.id, room2.id);
        assert_eq!(ws1.path, r"d:\foo\bar");

        let (ws3, room3) = store.ensure_workspace_and_room("Proj B", r"D:\x\y").unwrap();
        assert_ne!(ws1.id, ws3.id);
        assert_ne!(room1.id, room3.id);

        let rooms = store.list_rooms(false).unwrap();
        assert_eq!(rooms.len(), 3);
        assert_eq!(rooms[0].id, LOBBY_ROOM_ID);
    }

    #[test]
    fn concurrent_writes_and_cursor_pagination_no_gaps_or_dups() {
        let store = Arc::new(OfficeV2Store::open_in_memory().unwrap());
        let (_ws, room) = store.ensure_workspace_and_room("Load", r"D:\load").unwrap();

        let threads = 4;
        let per_thread = 15;
        let mut handles = Vec::new();
        for t in 0..threads {
            let s = Arc::clone(&store);
            let room_id = room.id.clone();
            handles.push(thread::spawn(move || {
                for i in 0..per_thread {
                    let input = NewMessageInput {
                        id: None,
                        request_id: String::new(),
                        room_id: room_id.clone(),
                        from_agent: format!("agent_{t}"),
                        from_session: format!("sess_{t}"),
                        mentions: vec!["maomao".to_string()],
                        reply_to: String::new(),
                        reply_policy: ReplyPolicy::None,
                        body: format!("msg {t}-{i}"),
                        attachments: vec![],
                    };
                    let deliveries = vec![NewDeliveryIntent {
                        agent_id: "maomao".to_string(),
                        delivery_id: format!("del_{t}_{i}"),
                        target_session_snapshot: "snap_1".to_string(),
                        driver: "local".to_string(),
                        status: DeliveryStatus::Ledgered,
                        detail: String::new(),
                    }];
                    let (msg, dels) = s.insert_message_with_deliveries(&input, &deliveries).unwrap();
                    assert!(is_valid_prefixed_ulid("msg", &msg.id));
                    assert_eq!(dels.len(), 1);
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        let total = threads * per_thread;
        let mut seen_ids = HashSet::new();
        let mut seen_cursors = Vec::new();
        let mut after = Some(0);
        loop {
            let page = store.list_messages_page(&room.id, after, None, 13).unwrap();
            for m in &page.items {
                assert!(seen_ids.insert(m.id.clone()), "duplicate msg id {}", m.id);
                seen_cursors.push(m.cursor);
            }
            if !page.has_more {
                break;
            }
            after = page.next_cursor;
        }
        assert_eq!(seen_ids.len(), total);
        let mut sorted = seen_cursors.clone();
        sorted.sort();
        assert_eq!(seen_cursors, sorted);

        let mut back_ids = HashSet::new();
        let mut before = None;
        loop {
            let page = store.list_messages_page(&room.id, None, before, 17).unwrap();
            for m in &page.items {
                assert!(back_ids.insert(m.id.clone()), "duplicate back msg id {}", m.id);
            }
            if !page.has_more {
                break;
            }
            before = page.prev_cursor;
        }
        assert_eq!(back_ids, seen_ids);

        // u64::MAX cursor bound check
        assert!(matches!(
            store.list_messages_page(&room.id, Some(u64::MAX), None, 10),
            Err(StoreError::InvalidInput(_))
        ));
        assert!(matches!(
            store.list_messages_page(&room.id, None, Some(u64::MAX), 10),
            Err(StoreError::InvalidInput(_))
        ));
    }

    #[test]
    fn send_message_atomic_idempotency_and_handover_queueing() {
        let store = OfficeV2Store::open_in_memory().unwrap();
        let (_ws, room) = store.ensure_workspace_and_room("Atom", r"D:\atom").unwrap();

        store
            .claim_or_handover_session(&room.id, "codex", MemberKind::Local, "sess_old", false, false)
            .unwrap();
        let began = store.begin_handover_cas(&room.id, "codex", "sess_old").unwrap();
        assert!(began.handover_in_progress);
        assert!(began.handover_token.starts_with("hov_"));

        let input = NewMessageInput {
            id: None,
            request_id: "req-123".into(),
            room_id: room.id.clone(),
            from_agent: "boss".into(),
            from_session: "s_boss".into(),
            mentions: vec!["codex".into()],
            reply_to: String::new(),
            reply_policy: ReplyPolicy::OnDone,
            body: "hello during handover".into(),
            attachments: vec![],
        };

        let (m1, d1, dup1) = store
            .send_message_atomic(&input, &["codex".to_string()], |member| {
                Some(NewDeliveryIntent {
                    agent_id: member.agent_id.clone(),
                    delivery_id: "del_req_123".into(),
                    target_session_snapshot: member.active_session_id.clone(),
                    driver: "local".into(),
                    status: DeliveryStatus::Ledgered,
                    detail: String::new(),
                })
            })
            .unwrap();
        assert!(!dup1);
        assert_eq!(d1.len(), 1);
        // Must be forced to Queued and NOT snap to sess_old during handover
        assert_eq!(d1[0].status, DeliveryStatus::Queued);
        assert_eq!(d1[0].target_session_snapshot, "");

        // Replay with same (from_agent, request_id) returns identical record & dup=true
        let (m2, d2, dup2) = store
            .send_message_atomic(&input, &["codex".to_string()], |_| {
                panic!("builder must not run on idempotent replay");
            })
            .unwrap();
        assert!(dup2);
        assert_eq!(m1.id, m2.id);
        assert_eq!(m1.cursor, m2.cursor);
        assert_eq!(d1, d2);
    }

    #[test]
    fn handover_cas_mismatch_cancel_and_stale_recovery() {
        let store = OfficeV2Store::open_in_memory().unwrap();
        let (_ws, room) = store.ensure_workspace_and_room("Cas", r"D:\cas").unwrap();

        store
            .claim_or_handover_session(&room.id, "gemini", MemberKind::Remote, "s1", false, false)
            .unwrap();

        // Wrong expected_old_session rejected
        assert!(matches!(
            store.begin_handover_cas(&room.id, "gemini", "s_wrong"),
            Err(StoreError::HandoverMismatch { .. })
        ));

        let started = store.begin_handover_cas(&room.id, "gemini", "s1").unwrap();
        let token = started.handover_token.clone();

        // Wrong token rejected on finish and cancel
        assert!(matches!(
            store.finish_handover_cas(&room.id, "gemini", "hov_bad", "s1", "s2"),
            Err(StoreError::HandoverMismatch { .. })
        ));
        assert!(matches!(
            store.cancel_handover_cas(&room.id, "gemini", "hov_bad", "s1"),
            Err(StoreError::HandoverMismatch { .. })
        ));

        // Valid cancel clears flag without changing active_session_id
        let cancelled = store
            .cancel_handover_cas(&room.id, "gemini", &token, "s1")
            .unwrap();
        assert!(!cancelled.handover_in_progress);
        assert_eq!(cancelled.active_session_id, "s1");

        // Re-begin and recover stale (backdate handover_started_at)
        let started2 = store.begin_handover_cas(&room.id, "gemini", "s1").unwrap();
        assert!(started2.handover_in_progress);
        // Fresh lock is NOT cleared when max_age_secs=60
        assert!(store
            .recover_stale_handover(&room.id, "gemini", 60)
            .unwrap()
            .is_none());
        // With max_age_secs=0 it recovers cleanly
        let recovered = store
            .recover_stale_handover(&room.id, "gemini", 0)
            .unwrap()
            .unwrap();
        assert!(!recovered.handover_in_progress);
        assert_eq!(recovered.handover_token, "");
        assert_eq!(recovered.active_session_id, "s1");
    }

    #[test]
    fn delivery_status_machine_and_pending_excludes_unknown() {
        let store = OfficeV2Store::open_in_memory().unwrap();
        let (_ws, room) = store.ensure_workspace_and_room("Del", r"D:\del").unwrap();

        let (msg, _) = store
            .insert_message_with_deliveries(
                &NewMessageInput {
                    id: None,
                    request_id: String::new(),
                    room_id: room.id.clone(),
                    from_agent: "boss".into(),
                    from_session: String::new(),
                    mentions: vec!["a".into(), "b".into(), "c".into()],
                    reply_to: String::new(),
                    reply_policy: ReplyPolicy::None,
                    body: "dispatch".into(),
                    attachments: vec![],
                },
                &[
                    NewDeliveryIntent {
                        agent_id: "a".into(),
                        delivery_id: "del_a".into(),
                        target_session_snapshot: "s1".into(),
                        driver: "local".into(),
                        status: DeliveryStatus::Ledgered,
                        detail: String::new(),
                    },
                    NewDeliveryIntent {
                        agent_id: "b".into(),
                        delivery_id: "del_b".into(),
                        target_session_snapshot: "s1".into(),
                        driver: "local".into(),
                        status: DeliveryStatus::Queued,
                        detail: UNSUBMITTED_HANDOVER_RESUMED.into(),
                    },
                    NewDeliveryIntent {
                        agent_id: "c".into(),
                        delivery_id: "del_c".into(),
                        target_session_snapshot: "s1".into(),
                        driver: "local".into(),
                        status: DeliveryStatus::Unknown,
                        detail: "handover_superseded".into(),
                    },
                ],
            )
            .unwrap();

        // Terminal state `unknown` cannot be overwritten
        assert!(matches!(
            store.update_delivery_status_by_id("del_c", DeliveryStatus::Delivered, "late"),
            Err(StoreError::InvalidStatusTransition { .. })
        ));
        // Legal transition ledgered -> delivered, then terminal immutability
        assert!(store
            .update_delivery_status_by_id("del_a", DeliveryStatus::Delivered, "ok")
            .unwrap());
        assert!(matches!(
            store.update_delivery_status_by_id("del_a", DeliveryStatus::Failed, "stale"),
            Err(StoreError::InvalidStatusTransition { .. })
        ));

        // Pending list & claim include only non-terminal non-unknown (del_b)
        let pending = store.list_pending_deliveries(Some(&room.id), 50).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].delivery_id, "del_b");

        let claimed = store
            .claim_pending_deliveries("worker-1", Some(&room.id), 50)
            .unwrap();
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].delivery_id, "del_b");
        assert_eq!(claimed[0].status, DeliveryStatus::Accepted);
        assert_eq!(claimed[0].detail, "claimed:worker-1");

        // Second claim yields empty since del_b is now accepted and del_c is unknown
        let claimed2 = store
            .claim_pending_deliveries("worker-2", Some(&room.id), 50)
            .unwrap();
        assert!(claimed2.is_empty());

        // Verify persisted statuses
        let all = store.list_deliveries_for_message(&msg.id).unwrap();
        assert_eq!(all[0].status, DeliveryStatus::Delivered);
        assert_eq!(all[1].status, DeliveryStatus::Accepted);
        assert_eq!(all[2].status, DeliveryStatus::Unknown);
    }

    #[test]
    fn archive_legacy_v1_preserves_required_entries_and_reads_readonly() {
        let dir = tempdir().unwrap();
        let root = dir.path();

        fs::write(root.join("address.json"), r#"{"label":"Laoda"}"#).unwrap();
        fs::create_dir_all(root.join("usage")).unwrap();
        fs::write(root.join("usage").join("u.json"), "{}").unwrap();
        fs::create_dir_all(root.join("context")).unwrap();
        fs::write(root.join("context").join("c.json"), "{}").unwrap();
        fs::create_dir_all(root.join("attachments")).unwrap();
        fs::write(root.join("attachments").join("a.txt"), "att").unwrap();
        fs::create_dir_all(root.join("md")).unwrap();
        fs::write(root.join("md").join("note.md"), "# hi").unwrap();

        let board = [
            json!({"seq": 1, "id": "legacy-1", "body": "first"}).to_string(),
            json!({"seq": 2, "id": "legacy-2", "body": "second"}).to_string(),
            json!({"seq": 3, "id": "legacy-3", "body": "third"}).to_string(),
        ]
        .join("\n");
        fs::write(root.join("board.jsonl"), board).unwrap();
        fs::write(root.join("tasks.json"), r#"{"tasks":[]}"#).unwrap();
        fs::write(root.join("tasks.json.bak"), r#"{}"#).unwrap();
        fs::write(root.join("dot-wake-queue.json"), "[]").unwrap();
        fs::write(root.join("seq.txt"), "3").unwrap();

        let report = OfficeV2Store::archive_legacy_v1(root, "20261229-01").unwrap();
        assert!(report.archive_dir.is_dir());

        assert!(root.join("address.json").is_file());
        assert!(root.join("usage").join("u.json").is_file());
        assert!(root.join("context").join("c.json").is_file());
        assert!(root.join("attachments").join("a.txt").is_file());
        assert!(root.join("md").join("note.md").is_file());

        assert!(!root.join("board.jsonl").exists());
        assert!(!root.join("tasks.json").exists());
        assert!(!root.join("tasks.json.bak").exists());
        assert!(!root.join("dot-wake-queue.json").exists());
        assert!(!root.join("seq.txt").exists());
        assert!(report.archive_dir.join("board.jsonl").is_file());

        let by_seq =
            OfficeV2Store::read_legacy_archive(&report.archive_dir, Some(2), None, None, 10)
                .unwrap();
        assert_eq!(by_seq.len(), 1);
        assert_eq!(by_seq[0]["id"], "legacy-2");

        let by_id =
            OfficeV2Store::read_legacy_archive(&report.archive_dir, None, Some("legacy-3"), None, 10)
                .unwrap();
        assert_eq!(by_id.len(), 1);
        assert_eq!(by_id[0]["seq"], 3);

        let after =
            OfficeV2Store::read_legacy_archive(&report.archive_dir, None, None, Some(1), 10)
                .unwrap();
        assert_eq!(after.len(), 2);
    }

    #[test]
    fn session_handover_lock_mark_read_validation_and_unread_preservation() {
        let store = OfficeV2Store::open_in_memory().unwrap();
        let (_ws, room) = store.ensure_workspace_and_room("Lock", r"D:\lock").unwrap();

        let m1 = store
            .claim_or_handover_session(&room.id, "gemini", MemberKind::Remote, "sess_a", false, false)
            .unwrap();
        assert_eq!(m1.active_session_id, "sess_a");
        assert!(!m1.handover_in_progress);

        let (msg1, _) = store
            .insert_message_with_deliveries(
                &NewMessageInput {
                    id: None,
                    request_id: String::new(),
                    room_id: room.id.clone(),
                    from_agent: "boss".into(),
                    from_session: String::new(),
                    mentions: vec!["gemini".into()],
                    reply_to: String::new(),
                    reply_policy: ReplyPolicy::OnDone,
                    body: "one".into(),
                    attachments: vec![],
                },
                &[NewDeliveryIntent {
                    agent_id: "gemini".into(),
                    delivery_id: "d1".into(),
                    target_session_snapshot: "sess_a".into(),
                    driver: "remote".into(),
                    status: DeliveryStatus::Accepted,
                    detail: String::new(),
                }],
            )
            .unwrap();
        let (msg2, _) = store
            .insert_message_with_deliveries(
                &NewMessageInput {
                    id: None,
                    request_id: String::new(),
                    room_id: room.id.clone(),
                    from_agent: "boss".into(),
                    from_session: String::new(),
                    mentions: vec!["gemini".into()],
                    reply_to: String::new(),
                    reply_policy: ReplyPolicy::OnDone,
                    body: "two".into(),
                    attachments: vec![],
                },
                &[],
            )
            .unwrap();

        // Future cursor & mismatched msg_id rejected
        assert!(matches!(
            store.mark_read(&room.id, "gemini", msg2.cursor + 99, &msg2.id),
            Err(StoreError::NotFound(_))
        ));
        assert!(matches!(
            store.mark_read(&room.id, "gemini", msg1.cursor, &msg2.id),
            Err(StoreError::NotFound(_))
        ));
        assert!(matches!(
            store.mark_read(&room.id, "gemini", u64::MAX, &msg1.id),
            Err(StoreError::InvalidInput(_))
        ));

        store.mark_read(&room.id, "gemini", msg1.cursor, &msg1.id).unwrap();
        // Regression attempt with valid earlier cursor is ignored; still at msg1.cursor
        assert_eq!(store.unread_count(&room.id, "gemini").unwrap(), 1);

        // Refuse silently overriding a live session
        let err = store
            .claim_or_handover_session(&room.id, "gemini", MemberKind::Remote, "sess_b", true, false)
            .unwrap_err();
        assert!(matches!(err, StoreError::SessionStillActive { .. }));
        let still_a = store.get_room_member(&room.id, "gemini").unwrap().unwrap();
        assert_eq!(still_a.active_session_id, "sess_a");

        // Force handover supersedes unverified receipt and preserves cursor & unread count
        let m2 = store
            .claim_or_handover_session(&room.id, "gemini", MemberKind::Remote, "sess_b", true, true)
            .unwrap();
        assert_eq!(m2.active_session_id, "sess_b");
        assert_eq!(m2.last_read_cursor, msg1.cursor);
        assert_eq!(m2.last_read_msg_id, msg1.id);
        assert_eq!(store.unread_count(&room.id, "gemini").unwrap(), 1);

        let dels = store.list_deliveries_for_message(&msg1.id).unwrap();
        assert_eq!(dels[0].status, DeliveryStatus::Unknown);
        assert_eq!(dels[0].detail, "handover_superseded");

        // Offline claim also preserves cursor
        let m3 = store
            .claim_or_handover_session(&room.id, "gemini", MemberKind::Remote, "sess_c", false, false)
            .unwrap();
        assert_eq!(m3.active_session_id, "sess_c");
        assert_eq!(m3.last_read_cursor, msg1.cursor);
        assert_eq!(store.unread_count(&room.id, "gemini").unwrap(), 1);
    }

    fn local_delivery_input(room_id: &str, request_id: &str, mention: &str) -> NewMessageInput {
        NewMessageInput {
            id: None,
            request_id: request_id.into(),
            room_id: room_id.to_string(),
            from_agent: "boss".into(),
            from_session: String::new(),
            mentions: vec![mention.into()],
            reply_to: String::new(),
            reply_policy: ReplyPolicy::OnDone,
            body: "parked during handover".into(),
            attachments: vec![],
        }
    }

    /// Sends `count` messages to `agent` with unique request ids (`tag` disambiguates
    /// batches); returns the created delivery ids. Callers assert the parked status.
    fn send_during_handover(
        store: &OfficeV2Store,
        room_id: &str,
        agent: &str,
        tag: &str,
        count: usize,
    ) -> Vec<String> {
        let mut ids = Vec::new();
        for i in 0..count {
            let input = local_delivery_input(room_id, &format!("req-{tag}-{agent}-{i}"), agent);
            let (_m, deliveries, _dup) = store
                .send_message_atomic(&input, &[agent.to_string()], |member| {
                    Some(NewDeliveryIntent {
                        agent_id: member.agent_id.clone(),
                        delivery_id: format!("dlv-{tag}-{agent}-{i}"),
                        target_session_snapshot: member.active_session_id.clone(),
                        driver: "plugin-http".into(),
                        status: DeliveryStatus::Ledgered,
                        detail: String::new(),
                    })
                })
                .unwrap();
            assert_eq!(deliveries.len(), 1);
            assert_eq!(deliveries[0].target_session_snapshot, "");
            ids.push(deliveries[0].delivery_id.clone());
        }
        ids
    }

    #[test]
    fn cancel_and_stale_recovery_backfill_parked_local_deliveries_and_claim_them() {
        let store = OfficeV2Store::open_in_memory().unwrap();
        let (_ws, room) = store.ensure_workspace_and_room("Park", r"D:\park").unwrap();
        store
            .claim_or_handover_session(&room.id, "codex", MemberKind::Local, "sess-old", false, false)
            .unwrap();

        // --- cancel path ---
        let began = store.begin_handover_cas(&room.id, "codex", "sess-old").unwrap();
        let token = began.handover_token.clone();
        let ids = send_during_handover(&store, &room.id, "codex", "cancel", 3);
        // still parked while handover is in progress
        for id in &ids {
            let d = store.get_delivery_by_id(id).unwrap().unwrap();
            assert_eq!(d.status, DeliveryStatus::Queued);
            assert_eq!(d.target_session_snapshot, "");
        }
        let cancelled = store
            .cancel_handover_cas(&room.id, "codex", &token, "sess-old")
            .unwrap();
        assert!(!cancelled.handover_in_progress);
        assert_eq!(cancelled.active_session_id, "sess-old");
        for id in &ids {
            let d = store.get_delivery_by_id(id).unwrap().unwrap();
            assert_eq!(d.target_session_snapshot, "sess-old", "cancel must backfill original session");
            assert_eq!(d.status, DeliveryStatus::Queued);
        }
        let claimed = store.claim_pending_deliveries("w-cancel", Some(&room.id), 32).unwrap();
        assert_eq!(claimed.len(), 3, "all parked deliveries must be claimable after cancel");
        for d in &claimed {
            assert_eq!(d.target_session_snapshot, "sess-old");
        }

        // --- stale recovery path ---
        let began = store.begin_handover_cas(&room.id, "codex", "sess-old").unwrap();
        let ids2 = send_during_handover(&store, &room.id, "codex", "recover", 2);
        for id in &ids2 {
            assert_eq!(store.get_delivery_by_id(id).unwrap().unwrap().status, DeliveryStatus::Queued);
        }
        let _ = began;
        let recovered = store
            .recover_stale_handover(&room.id, "codex", 0)
            .unwrap()
            .expect("stale lock should be cleared");
        assert!(!recovered.handover_in_progress);
        for id in &ids2 {
            let d = store.get_delivery_by_id(id).unwrap().unwrap();
            assert_eq!(d.target_session_snapshot, "sess-old", "recovery must backfill original session");
        }
        let claimed2 = store.claim_pending_deliveries("w-recover", Some(&room.id), 32).unwrap();
        // cancelled ones were already claimed to Accepted; only the 2 newly parked ones remain
        assert_eq!(claimed2.len(), 2);
    }

    #[test]
    fn first_bind_after_handover_with_empty_slot_backfills_parked_deliveries() {
        let store = OfficeV2Store::open_in_memory().unwrap();
        let (_ws, room) = store.ensure_workspace_and_room("EmptySlot", r"D:\empty-slot").unwrap();
        // Empty slot: an empty active session can begin handover ("") and park deliveries.
        store
            .upsert_room_member(&room.id, "codex", MemberKind::Local, WakeMode::Auto)
            .unwrap();
        let began = store.begin_handover_cas(&room.id, "codex", "").unwrap();
        assert!(began.handover_in_progress);
        let ids = send_during_handover(&store, &room.id, "codex", "first", 2);

        // First bind of the empty slot via finish: the new session must get the parked ones.
        store
            .finish_handover_cas(&room.id, "codex", &began.handover_token, "", "sess-first")
            .unwrap();
        for id in &ids {
            let d = store.get_delivery_by_id(id).unwrap().unwrap();
            assert_eq!(d.target_session_snapshot, "sess-first");
        }
        let claimed = store.claim_pending_deliveries("w-first", Some(&room.id), 32).unwrap();
        assert_eq!(claimed.len(), 2);
    }

    #[test]
    fn reuse_request_id_in_other_room_or_with_different_content_conflicts() {
        let store = OfficeV2Store::open_in_memory().unwrap();
        let (_ws_a, room_a) = store.ensure_workspace_and_room("RoomA", r"D:\room-a").unwrap();
        let (_ws_b, room_b) = store.ensure_workspace_and_room("RoomB", r"D:\room-b").unwrap();
        for room in [&room_a, &room_b] {
            store
                .claim_or_handover_session(&room.id, "fish", MemberKind::Local, "sess-fish", false, false)
                .unwrap();
        }
        let mut input = local_delivery_input(&room_a.id, "same-req-id", "fish");
        input.from_agent = "fish".into();
        input.from_session = "sess-fish".into();
        input.mentions = vec![];
        let (_msg_a, dels_a, dup_a) = store
            .send_message_atomic(&input, &[], |_| None)
            .unwrap();
        assert!(!dup_a);
        assert_eq!(dels_a.len(), 0);

        // Same requestId in a DIFFERENT room must conflict (409), not return old message.
        let mut cross = input.clone();
        cross.room_id = room_b.id.clone();
        let err = store
            .send_message_atomic(&cross, &[], |_| None)
            .unwrap_err();
        assert!(matches!(err, StoreError::RequestIdConflict { .. }), "got {err:?}");
        assert_eq!(
            store
                .list_messages_page(&room_b.id, None, None, 50)
                .unwrap()
                .items
                .len(),
            0,
            "conflicting request must not be inserted into room B"
        );

        // Same requestId + same room but DIFFERENT content must also conflict.
        let mut diff_body = input.clone();
        diff_body.body = "changed body".into();
        let err = store
            .send_message_atomic(&diff_body, &[], |_| None)
            .unwrap_err();
        assert!(matches!(err, StoreError::RequestIdConflict { .. }), "got {err:?}");

        // Same requestId + same room + same content is a true idempotent replay.
        let (msg_replay, _dels, dup_replay) = store
            .send_message_atomic(&input, &[], |_| None)
            .unwrap();
        assert!(dup_replay);
        assert_eq!(msg_replay.id, _msg_a.id);
        assert_eq!(msg_replay.room_id, room_a.id);

        // insert_message_with_deliveries path also rejects cross-room reuse.
        let err2 = store
            .insert_message_with_deliveries(&cross, &[])
            .unwrap_err();
        assert!(matches!(err2, StoreError::RequestIdConflict { .. }), "got {err2:?}");
    }

    #[test]
    fn bind_local_session_atomic_preserves_existing_settings_and_rolls_back_new_member_on_conflict() {
        let store = OfficeV2Store::open_in_memory().unwrap();
        let (_ws, room) = store.ensure_workspace_and_room("BindAtomic", r"D:\bind-atomic").unwrap();

        // 1) Absent member + non-empty expected_old_session -> conflict, NO member row left.
        let err = store
            .bind_local_session_atomic(&room.id, "newbie", MemberKind::Local, WakeMode::Auto, "ghost", "sess-1")
            .unwrap_err();
        assert!(matches!(err, StoreError::HandoverMismatch { .. }), "got {err:?}");
        assert!(store.get_room_member(&room.id, "newbie").unwrap().is_none(), "failed bind must not leave a member row");

        // 2) Absent member + empty expected_old_session -> atomic join+bind in one go.
        let joined = store
            .bind_local_session_atomic(&room.id, "newbie", MemberKind::Local, WakeMode::Auto, "", "sess-1")
            .unwrap();
        assert_eq!(joined.agent_id, "newbie");
        assert_eq!(joined.active_session_id, "sess-1");
        assert_eq!(joined.wake_mode, WakeMode::Auto);
        assert!(!joined.handover_in_progress);

        // 3) Existing muted member: bind with a stale expected_old_session must fail AND
        //    must not flip wake_mode back to auto.
        let muted = store
            .upsert_room_member(&room.id, "quiet", MemberKind::Local, WakeMode::Mute)
            .unwrap();
        let err = store
            .bind_local_session_atomic(&room.id, "quiet", MemberKind::Local, WakeMode::Auto, "stale-old", "sess-q1")
            .unwrap_err();
        assert!(matches!(err, StoreError::HandoverMismatch { .. }), "got {err:?}");
        let after_fail = store.get_room_member(&room.id, "quiet").unwrap().unwrap();
        assert_eq!(after_fail.wake_mode, WakeMode::Mute, "failed bind must preserve mute setting");
        assert_eq!(after_fail.active_session_id, "");
        assert_eq!(after_fail.room_id, muted.room_id);

        // 4) Correct CAS on the muted member: session binds, wake_mode stays Mute.
        let rebound = store
            .bind_local_session_atomic(&room.id, "quiet", MemberKind::Local, WakeMode::Auto, "", "sess-q1")
            .unwrap();
        assert_eq!(rebound.active_session_id, "sess-q1");
        assert_eq!(rebound.wake_mode, WakeMode::Mute, "existing muted setting must never be overwritten to auto");

        // 5) Active handover blocks binding (no silent steal).
        store.begin_handover_cas(&room.id, "quiet", "sess-q1").unwrap();
        let err = store
            .bind_local_session_atomic(&room.id, "quiet", MemberKind::Local, WakeMode::Auto, "sess-q1", "sess-q2")
            .unwrap_err();
        assert!(matches!(err, StoreError::HandoverInProgress { .. }), "got {err:?}");
        let still = store.get_room_member(&room.id, "quiet").unwrap().unwrap();
        assert_eq!(still.active_session_id, "sess-q1");
        assert!(still.handover_in_progress);
    }

    #[test]
    fn first_bind_via_claim_or_handover_backfills_deliveries_parked_without_session() {
        let store = OfficeV2Store::open_in_memory().unwrap();
        let (_ws, room) = store.ensure_workspace_and_room("NoSessionPark", r"D:\no-session-park").unwrap();
        store
            .upsert_room_member(&room.id, "codex", MemberKind::Local, WakeMode::Auto)
            .unwrap();
        // Slot has no active session; a message arrives before any session is bound
        // (ledgered, empty target snapshot).
        let ids = send_during_handover(&store, &room.id, "codex", "nosess", 2);
        for id in &ids {
            let d = store.get_delivery_by_id(id).unwrap().unwrap();
            assert_eq!(d.status, DeliveryStatus::Ledgered);
            assert_eq!(d.target_session_snapshot, "");
        }
        // First bind of the empty slot must backfill the pending deliveries.
        store
            .claim_or_handover_session(&room.id, "codex", MemberKind::Local, "sess-new", false, false)
            .unwrap();
        for id in &ids {
            let d = store.get_delivery_by_id(id).unwrap().unwrap();
            assert_eq!(d.target_session_snapshot, "sess-new");
            assert_eq!(d.detail, UNSUBMITTED_HANDOVER_RESUMED);
        }
        let claimed = store.claim_pending_deliveries("w-claim-bind", Some(&room.id), 32).unwrap();
        assert_eq!(claimed.len(), 2);
    }
}
