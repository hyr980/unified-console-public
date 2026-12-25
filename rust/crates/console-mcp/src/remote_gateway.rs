//! UC Remote MCP Streamable HTTP Gateway (Phase 3).
//!
//! Exposes a single loopback-bound `/mcp` endpoint with:
//! - Default-off persisted configuration under `<dataRoot>/remote-mcp/config.json`
//!   (hot-synced on disk changes so disabling the gateway or revoking tokens takes effect immediately)
//! - Mandatory Bearer authentication (OAuth 2.1 PKCE `S256` access tokens + static Bearer tokens)
//! - OAuth 2.1 discovery metadata (`/.well-known/oauth-protected-resource`, `/.well-known/oauth-authorization-server`)
//! - Dynamic Client Registration (`POST /oauth/register`), local consent (`GET /oauth/authorize` + `POST /oauth/authorize/decision`),
//!   and token exchange (`POST /oauth/token`)
//! - Strict per-client scope gating & maintenance identity isolation:
//!   - Standard toolkit (`mcp:standard`): core/memory/office read/write subset only, runs without maintenance credential
//!   - Maintenance toolkit (`mcp:maint`, default off): requires BOTH dedicated maintainer identity + process-only
//!     `CONSOLE_MAINTENANCE_TOKEN` AND explicit per-client `mcp:maint` grant; ordinary clients cannot discover or call
//!     maintenance tools even when the maintenance toolkit is enabled.
//! - In-memory audit ring buffer (never stores Authorization headers, cookies, or request bodies)

use crate::garden::GardenCtx;
use crate::server::{McpProfile, McpServer};
use crate::tools::{
    extended_memory_tool_def, is_allowed_maint_tool, maint_profile_tools_list,
    visible_tools_with_garden, CATALOG_OFFICE_BRIEFS, PROTOCOL_VERSION, SERVER_VERSION,
};
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::Utc;
use console_shared::env::constant_time_eq;
use console_shared::store::write_json_atomic;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

pub const DEFAULT_REMOTE_MCP_PORT: u16 = 19399;
pub const MAX_AUDIT_ENTRIES: usize = 200;
pub const SCOPE_STANDARD: &str = "mcp:standard";
pub const SCOPE_MAINT: &str = "mcp:maint";

const AUTH_CODE_TTL_MS: i64 = 5 * 60 * 1000;
const ACCESS_TOKEN_TTL_MS: i64 = 60 * 60 * 1000;
const REFRESH_TOKEN_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

/// Core/memory/office allowlist exposed by the remote gateway's standard toolkit.
/// Explicitly excludes git, bili, douyin, garden, session binding, and agent removal tools.
pub const REMOTE_STANDARD_TOOLS: &[&str] = &[
    "now",
    "console_status",
    "console_whoami",
    "memory_search",
    "memory_get",
    "memory_write",
    "memory_list",
    "memory_edit",
    "memory_call",
    "pool_search",
    "pool_write",
    "office_call",
    "office_members",
    "office_send",
    "office_tools",
];

/// Validate that a bind address is strictly loopback (`127.0.0.1` or `::1`).
pub fn parse_loopback_bind(raw: &str) -> Result<SocketAddr, String> {
    let trimmed = raw.trim();
    let addr: SocketAddr = trimmed
        .parse()
        .map_err(|e| format!("无效监听地址 `{trimmed}`：{e}"))?;
    if !addr.ip().is_loopback() {
        return Err(format!(
            "远程 MCP 网关只允许监听本机回环地址（127.0.0.1 / ::1），拒绝 `{}`",
            addr.ip()
        ));
    }
    Ok(addr)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteGatewayConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_bind_host")]
    pub bind_host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub public_base_url: Option<String>,
    #[serde(default = "default_true")]
    pub enable_standard_toolkit: bool,
    #[serde(default)]
    pub enable_maint_toolkit: bool,
    #[serde(default)]
    pub standard_agent_id: Option<String>,
    #[serde(default)]
    pub maint_agent_id: Option<String>,
    #[serde(default)]
    pub allowed_client_ids: Vec<String>,
    #[serde(default)]
    pub allowed_maint_client_ids: Vec<String>,
}

fn default_bind_host() -> String {
    "127.0.0.1".to_string()
}

fn default_port() -> u16 {
    DEFAULT_REMOTE_MCP_PORT
}

fn default_true() -> bool {
    true
}

fn default_standard_scopes() -> Vec<String> {
    vec![SCOPE_STANDARD.to_string()]
}

impl Default for RemoteGatewayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind_host: default_bind_host(),
            port: default_port(),
            public_base_url: None,
            enable_standard_toolkit: true,
            enable_maint_toolkit: false,
            standard_agent_id: None,
            maint_agent_id: None,
            allowed_client_ids: Vec::new(),
            allowed_maint_client_ids: Vec::new(),
        }
    }
}

impl RemoteGatewayConfig {
    pub fn dir(data_root: &Path) -> PathBuf {
        data_root.join("remote-mcp")
    }

    pub fn config_path(data_root: &Path) -> PathBuf {
        Self::dir(data_root).join("config.json")
    }

    pub fn tokens_path(data_root: &Path) -> PathBuf {
        Self::dir(data_root).join("tokens.json")
    }

    pub fn load_or_default(data_root: &Path) -> Self {
        let path = Self::config_path(data_root);
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        let mut cfg: Self = serde_json::from_str(&raw).unwrap_or_default();
        if let Ok(ip) = cfg.bind_host.parse::<IpAddr>() {
            if !ip.is_loopback() {
                cfg.bind_host = default_bind_host();
            }
        } else {
            cfg.bind_host = default_bind_host();
        }
        if cfg.port == 0 {
            cfg.port = default_port();
        }
        cfg
    }

    pub fn save(&self, data_root: &Path) -> Result<(), String> {
        let dir = Self::dir(data_root);
        fs::create_dir_all(&dir).map_err(|e| format!("无法创建 remote-mcp 目录：{e}"))?;
        let val = serde_json::to_value(self).map_err(|e| e.to_string())?;
        write_json_atomic(&Self::config_path(data_root), &val).map_err(|e| e.to_string())?;
        restrict_file_permissions(&Self::config_path(data_root));
        Ok(())
    }

    pub fn effective_base_url(&self, headers: Option<&HeaderMap>) -> String {
        if let Some(base) = self
            .public_base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return base.trim_end_matches('/').to_string();
        }
        if let Some(h) = headers {
            let fwd_host = h
                .get("x-forwarded-host")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.split(',').next().unwrap_or("").trim())
                .filter(|host| is_safe_host_header(host));
            let direct_host = h
                .get("host")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|host| is_safe_host_header(host));
            if let Some(host) = fwd_host.or(direct_host) {
                let proto = h
                    .get("x-forwarded-proto")
                    .and_then(|v| v.to_str().ok())
                    .map(|s| s.split(',').next().unwrap_or("").trim())
                    .filter(|s| *s == "https" || *s == "http")
                    .unwrap_or(if fwd_host.is_some() { "https" } else { "http" });
                return format!("{proto}://{host}");
            }
        }
        format!("http://{}:{}", self.bind_host, self.port)
    }

    pub fn supported_scopes_with_maint_ready(&self, maint_ready: bool) -> Vec<&'static str> {
        let mut scopes = Vec::new();
        if self.enable_standard_toolkit {
            scopes.push(SCOPE_STANDARD);
        }
        if self.enable_maint_toolkit && maint_ready {
            scopes.push(SCOPE_MAINT);
        }
        scopes
    }

    pub fn supported_scopes(&self) -> Vec<&'static str> {
        self.supported_scopes_with_maint_ready(true)
    }
}

fn is_safe_host_header(host: &str) -> bool {
    !host.is_empty()
        && !host.contains('/')
        && !host.contains('\\')
        && !host.contains('\r')
        && !host.contains('\n')
        && !host.contains(' ')
        && !host.contains('@')
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BearerTokenEntry {
    pub id: String,
    pub label: String,
    pub token_hash: String,
    #[serde(default = "default_standard_scopes")]
    pub scopes: Vec<String>,
    pub created_at_ms: i64,
    #[serde(default)]
    pub revoked_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BearerTokenSummary {
    pub id: String,
    pub label: String,
    pub scopes: Vec<String>,
    pub created_at_ms: i64,
    pub revoked: bool,
    pub revoked_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthClient {
    pub client_id: String,
    #[serde(default)]
    pub client_name: String,
    #[serde(default)]
    pub redirect_uris: Vec<String>,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssuedToken {
    pub token_hash: String,
    pub client_id: String,
    #[serde(default)]
    pub scope: String,
    pub expires_at_ms: i64,
    #[serde(default)]
    pub revoked: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenStore {
    #[serde(default)]
    pub bearer_tokens: Vec<BearerTokenEntry>,
    #[serde(default)]
    pub oauth_clients: Vec<OAuthClient>,
    #[serde(default)]
    pub access_tokens: Vec<IssuedToken>,
    #[serde(default)]
    pub refresh_tokens: Vec<IssuedToken>,
}

impl TokenStore {
    pub fn load(data_root: &Path) -> Self {
        let path = RemoteGatewayConfig::tokens_path(data_root);
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn save(&self, data_root: &Path) -> Result<(), String> {
        let dir = RemoteGatewayConfig::dir(data_root);
        fs::create_dir_all(&dir).map_err(|e| format!("无法创建 remote-mcp 目录：{e}"))?;
        let path = RemoteGatewayConfig::tokens_path(data_root);
        let json_bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        let tmp_path = dir.join(format!("tokens.json.tmp.{}", std::process::id()));
        let mut opts = OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp_path)
            .map_err(|e| format!("无法写入令牌文件：{e}"))?;
        file.write_all(&json_bytes)
            .map_err(|e| format!("无法写入令牌文件：{e}"))?;
        let _ = file.sync_all();
        drop(file);
        fs::rename(&tmp_path, &path).map_err(|e| format!("无法更新令牌文件：{e}"))?;
        restrict_file_permissions(&path);
        Ok(())
    }
}

/// Authenticated caller context derived from the presented Bearer or OAuth access token.
/// Every `/mcp` tools/list and tools/call check enforces this per-client capability set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthContext {
    pub subject: String,
    pub allow_standard: bool,
    pub allow_maint: bool,
}

impl AuthContext {
    pub fn standard_only(subject: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            allow_standard: true,
            allow_maint: false,
        }
    }

    pub fn from_scopes(subject: impl Into<String>, scopes: &[String]) -> Self {
        let mut allow_standard = false;
        let mut allow_maint = false;
        for raw in scopes {
            for part in raw.split_whitespace() {
                match part.trim() {
                    SCOPE_STANDARD => allow_standard = true,
                    SCOPE_MAINT => allow_maint = true,
                    _ => {}
                }
            }
        }
        Self {
            subject: subject.into(),
            allow_standard,
            allow_maint,
        }
    }
}

#[derive(Debug, Clone)]
struct EphemeralBearer {
    token_hash: String,
    scopes: Vec<String>,
}

#[derive(Debug, Clone)]
struct AuthCodeEntry {
    client_id: String,
    redirect_uri: String,
    scope: String,
    code_challenge: String,
    expires_at_ms: i64,
}

#[derive(Debug, Clone)]
struct ConsentPending {
    client_id: String,
    redirect_uri: String,
    state: String,
    requested_standard: bool,
    requested_maint: bool,
    code_challenge: String,
    expires_at_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditEntry {
    pub ts_ms: i64,
    pub method: String,
    pub path: String,
    pub status: u16,
    pub duration_ms: u64,
    pub auth_result: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

fn read_file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    Some(FileStamp {
        modified: meta.modified().ok(),
        len: meta.len(),
    })
}

fn normalize_scopes(scopes: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in scopes {
        for part in raw.split_whitespace() {
            let trimmed = part.trim();
            if (trimmed == SCOPE_STANDARD || trimmed == SCOPE_MAINT)
                && !out.iter().any(|s| s == trimmed)
            {
                out.push(trimmed.to_string());
            }
        }
    }
    out
}

#[derive(Clone)]
pub struct RemoteGatewayState {
    standard_server: McpServer,
    maint_server: McpServer,
    data_root: PathBuf,
    config: Arc<Mutex<RemoteGatewayConfig>>,
    store: Arc<Mutex<TokenStore>>,
    config_stamp: Arc<Mutex<Option<FileStamp>>>,
    tokens_stamp: Arc<Mutex<Option<FileStamp>>>,
    ephemeral_bearers: Arc<Mutex<Vec<EphemeralBearer>>>,
    pending_consents: Arc<Mutex<HashMap<String, ConsentPending>>>,
    auth_codes: Arc<Mutex<HashMap<String, AuthCodeEntry>>>,
    audit_log: Arc<Mutex<VecDeque<AuditEntry>>>,
}

impl RemoteGatewayState {
    /// Construct a gateway state from a base `McpServer`.
    ///
    /// - `standard_server` ALWAYS strips any maintenance credential so standard tool calls
    ///   can never accidentally carry `x-console-maintenance-token`.
    /// - `maint_server` uses dedicated maintainer identity (`CONSOLE_MAINT_AGENT_ID` or
    ///   `config.maint_agent_id` or `server.agent_id`) and process-only `CONSOLE_MAINTENANCE_TOKEN`.
    pub fn new(server: McpServer, config: RemoteGatewayConfig) -> Self {
        let env_maint_agent = std::env::var("CONSOLE_MAINT_AGENT_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let maint_agent_id = env_maint_agent
            .or_else(|| {
                config
                    .maint_agent_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| server.agent_id.clone());
        let maint_token = server.effective_maintenance_token();
        Self::with_maint_identity(server, config, maint_agent_id, maint_token)
    }

    /// Construct a gateway state with an explicit dedicated maintainer identity and
    /// in-memory maintenance credential (never persisted to disk or shared with standard calls).
    pub fn with_maint_identity(
        server: McpServer,
        config: RemoteGatewayConfig,
        maint_agent_id: impl Into<String>,
        maint_token: Option<String>,
    ) -> Self {
        let data_root = server.layout.data_root.clone();
        let std_agent = config
            .standard_agent_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let mut standard_server = server
            .clone()
            .with_profile(McpProfile::Standard)
            .with_maintenance_token(None);
        if let Some(aid) = std_agent {
            standard_server = standard_server.with_agent_id(aid);
        }

        let maint_id_str = maint_agent_id.into();
        let maint_server = server
            .with_profile(McpProfile::Maintenance)
            .with_agent_id(maint_id_str)
            .with_maintenance_token(maint_token);

        let store = TokenStore::load(&data_root);
        let cfg_stamp = read_file_stamp(&RemoteGatewayConfig::config_path(&data_root));
        let tok_stamp = read_file_stamp(&RemoteGatewayConfig::tokens_path(&data_root));

        Self {
            standard_server,
            maint_server,
            data_root,
            config: Arc::new(Mutex::new(config)),
            store: Arc::new(Mutex::new(store)),
            config_stamp: Arc::new(Mutex::new(cfg_stamp)),
            tokens_stamp: Arc::new(Mutex::new(tok_stamp)),
            ephemeral_bearers: Arc::new(Mutex::new(Vec::new())),
            pending_consents: Arc::new(Mutex::new(HashMap::new())),
            auth_codes: Arc::new(Mutex::new(HashMap::new())),
            audit_log: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_AUDIT_ENTRIES))),
        }
    }

    /// Reload `config.json` and `tokens.json` if modified externally (e.g. via desktop UI).
    /// When files do not exist on disk (pure in-memory tests), keeps existing in-memory state.
    pub fn sync_from_disk_if_changed(&self) {
        let cfg_path = RemoteGatewayConfig::config_path(&self.data_root);
        if let Some(stamp) = read_file_stamp(&cfg_path) {
            let mut last = self.config_stamp.lock().unwrap();
            if *last != Some(stamp) {
                if let Ok(raw) = fs::read_to_string(&cfg_path) {
                    if let Ok(mut disk_cfg) = serde_json::from_str::<RemoteGatewayConfig>(&raw) {
                        let mut cur = self.config.lock().unwrap();
                        // Preserve active runtime bind host/port when disk omits them.
                        if disk_cfg.port == 0 {
                            disk_cfg.port = cur.port;
                        }
                        if disk_cfg
                            .bind_host
                            .parse::<IpAddr>()
                            .map(|ip| !ip.is_loopback())
                            .unwrap_or(true)
                        {
                            disk_cfg.bind_host = cur.bind_host.clone();
                        }
                        *cur = disk_cfg;
                        *last = Some(stamp);
                    }
                }
            }
        }

        let tok_path = RemoteGatewayConfig::tokens_path(&self.data_root);
        if let Some(stamp) = read_file_stamp(&tok_path) {
            let mut last = self.tokens_stamp.lock().unwrap();
            if *last != Some(stamp) {
                let disk_store = TokenStore::load(&self.data_root);
                *self.store.lock().unwrap() = disk_store;
                *last = Some(stamp);
            }
        }
    }

    fn save_store_and_stamp(&self, store: &TokenStore) -> Result<(), String> {
        store.save(&self.data_root)?;
        let tok_path = RemoteGatewayConfig::tokens_path(&self.data_root);
        *self.tokens_stamp.lock().unwrap() = read_file_stamp(&tok_path);
        Ok(())
    }

    pub fn config(&self) -> RemoteGatewayConfig {
        self.sync_from_disk_if_changed();
        self.config.lock().unwrap().clone()
    }

    pub fn standard_agent_id(&self) -> &str {
        &self.standard_server.agent_id
    }

    pub fn maint_agent_id(&self) -> &str {
        &self.maint_server.agent_id
    }

    /// True only when this gateway process was started with a dedicated maintainer identity
    /// AND a non-empty maintenance credential (`CONSOLE_MAINTENANCE_TOKEN`).
    /// The memory service additionally performs independent backend verification against
    /// `<dataRoot>/maintenance-auth.json`.
    pub fn has_valid_maint_identity(&self) -> bool {
        self.maint_server.has_private_maintenance_capability()
    }

    pub fn update_toolkit(&self, enable_standard: bool, enable_maint: bool) {
        let mut cfg = self.config.lock().unwrap();
        cfg.enable_standard_toolkit = enable_standard;
        cfg.enable_maint_toolkit = enable_maint;
    }

    pub fn set_enabled(&self, enabled: bool) {
        let mut cfg = self.config.lock().unwrap();
        cfg.enabled = enabled;
    }

    /// Register an in-memory static Bearer token scoped to `mcp:standard` only.
    pub fn register_ephemeral_bearer_token(&self, raw_token: &str) {
        self.register_ephemeral_bearer_token_with_scopes(
            raw_token,
            vec![SCOPE_STANDARD.to_string()],
        );
    }

    /// Register an in-memory static Bearer token with explicit scopes.
    pub fn register_ephemeral_bearer_token_with_scopes(
        &self,
        raw_token: &str,
        scopes: Vec<String>,
    ) {
        let trimmed = raw_token.trim();
        let norm_scopes = normalize_scopes(&scopes);
        if trimmed.is_empty() || norm_scopes.is_empty() {
            return;
        }
        let hash = sha256_hex(trimmed.as_bytes());
        let mut list = self.ephemeral_bearers.lock().unwrap();
        if let Some(existing) = list.iter_mut().find(|e| constant_time_eq(&e.token_hash, &hash)) {
            existing.scopes = norm_scopes;
        } else {
            list.push(EphemeralBearer {
                token_hash: hash,
                scopes: norm_scopes,
            });
        }
    }

    /// Generate and persist a new static Bearer token scoped strictly to `mcp:standard`.
    /// Returns `(id, raw_token_shown_once)`.
    pub fn generate_bearer_token(&self, label: impl Into<String>) -> Result<(String, String), String> {
        self.generate_bearer_token_with_scopes(label, vec![SCOPE_STANDARD.to_string()])
    }

    /// Generate and persist a new static Bearer token with explicit scopes (`mcp:standard` / `mcp:maint`).
    /// Minting a `mcp:maint` token requires `enable_maint_toolkit` AND a valid dedicated maintainer identity.
    pub fn generate_bearer_token_with_scopes(
        &self,
        label: impl Into<String>,
        scopes: Vec<String>,
    ) -> Result<(String, String), String> {
        let norm_scopes = normalize_scopes(&scopes);
        if norm_scopes.is_empty() {
            return Err("令牌至少需要一个有效 scope（mcp:standard 或 mcp:maint）".into());
        }
        let wants_maint = norm_scopes.iter().any(|s| s == SCOPE_MAINT);
        if wants_maint {
            let cfg = self.config();
            if !cfg.enable_maint_toolkit || !self.has_valid_maint_identity() {
                return Err("未启用维护工具包或未配置有效维护者专用身份/凭据，拒绝签发维护令牌".into());
            }
        }
        self.sync_from_disk_if_changed();
        let id = format!("bt_{}", random_token_hex(6));
        let raw_token = format!("ucm_{}", random_token_hex(32));
        let entry = BearerTokenEntry {
            id: id.clone(),
            label: label.into(),
            token_hash: sha256_hex(raw_token.as_bytes()),
            scopes: norm_scopes,
            created_at_ms: now_ms(),
            revoked_at_ms: None,
        };
        let mut store = self.store.lock().unwrap();
        store.bearer_tokens.push(entry);
        self.save_store_and_stamp(&store)?;
        Ok((id, raw_token))
    }

    /// Revoke an existing static Bearer token by ID.
    pub fn revoke_bearer_token(&self, id: &str) -> Result<bool, String> {
        self.sync_from_disk_if_changed();
        let mut store = self.store.lock().unwrap();
        let mut found = false;
        for entry in &mut store.bearer_tokens {
            if entry.id == id && entry.revoked_at_ms.is_none() {
                entry.revoked_at_ms = Some(now_ms());
                found = true;
            }
        }
        if found {
            self.save_store_and_stamp(&store)?;
        }
        Ok(found)
    }

    /// Revoke all OAuth access & refresh tokens issued to a given `client_id`.
    pub fn revoke_oauth_client_tokens(&self, client_id: &str) -> Result<usize, String> {
        self.sync_from_disk_if_changed();
        let mut store = self.store.lock().unwrap();
        let mut count = 0usize;
        for t in &mut store.access_tokens {
            if t.client_id == client_id && !t.revoked {
                t.revoked = true;
                count += 1;
            }
        }
        for t in &mut store.refresh_tokens {
            if t.client_id == client_id && !t.revoked {
                t.revoked = true;
                count += 1;
            }
        }
        if count > 0 {
            self.save_store_and_stamp(&store)?;
        }
        Ok(count)
    }

    /// Rotate an existing static Bearer token: revokes the old one and mints a replacement with the same label & scopes.
    pub fn rotate_bearer_token(&self, id: &str) -> Result<(String, String), String> {
        self.sync_from_disk_if_changed();
        let (label, scopes) = {
            let mut store = self.store.lock().unwrap();
            let Some(entry) = store.bearer_tokens.iter_mut().find(|e| e.id == id) else {
                return Err(format!("未找到令牌 `{id}`"));
            };
            entry.revoked_at_ms = Some(now_ms());
            let label = entry.label.clone();
            let scopes = if entry.scopes.is_empty() {
                default_standard_scopes()
            } else {
                entry.scopes.clone()
            };
            self.save_store_and_stamp(&store)?;
            (label, scopes)
        };
        self.generate_bearer_token_with_scopes(label, scopes)
    }

    pub fn list_bearer_tokens(&self) -> Vec<BearerTokenSummary> {
        self.sync_from_disk_if_changed();
        let store = self.store.lock().unwrap();
        store
            .bearer_tokens
            .iter()
            .map(|e| BearerTokenSummary {
                id: e.id.clone(),
                label: e.label.clone(),
                scopes: if e.scopes.is_empty() {
                    default_standard_scopes()
                } else {
                    e.scopes.clone()
                },
                created_at_ms: e.created_at_ms,
                revoked: e.revoked_at_ms.is_some(),
                revoked_at_ms: e.revoked_at_ms,
            })
            .collect()
    }

    pub fn audit_entries(&self) -> Vec<AuditEntry> {
        self.audit_log.lock().unwrap().iter().cloned().collect()
    }

    fn record_audit(
        &self,
        method: &Method,
        path: &str,
        status: StatusCode,
        started: Instant,
        auth_result: &'static str,
    ) {
        let mut log = self.audit_log.lock().unwrap();
        if log.len() >= MAX_AUDIT_ENTRIES {
            log.pop_front();
        }
        log.push_back(AuditEntry {
            ts_ms: now_ms(),
            method: method.as_str().to_string(),
            path: path.to_string(),
            status: status.as_u16(),
            duration_ms: started.elapsed().as_millis() as u64,
            auth_result,
        });
    }

    fn authenticate_bearer_header(&self, headers: &HeaderMap) -> Option<AuthContext> {
        self.sync_from_disk_if_changed();
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())?;
        let token = auth
            .strip_prefix("Bearer ")
            .or_else(|| auth.strip_prefix("bearer "))
            .map(str::trim)
            .filter(|t| !t.is_empty())?;
        let hash = sha256_hex(token.as_bytes());
        let now = now_ms();

        {
            let eph = self.ephemeral_bearers.lock().unwrap();
            if let Some(entry) = eph.iter().find(|e| constant_time_eq(&e.token_hash, &hash)) {
                return Some(AuthContext::from_scopes("ephemeral", &entry.scopes));
            }
        }

        let store = self.store.lock().unwrap();
        if let Some(entry) = store
            .bearer_tokens
            .iter()
            .find(|e| e.revoked_at_ms.is_none() && constant_time_eq(&e.token_hash, &hash))
        {
            let scopes = if entry.scopes.is_empty() {
                default_standard_scopes()
            } else {
                entry.scopes.clone()
            };
            return Some(AuthContext::from_scopes(format!("bearer:{}", entry.id), &scopes));
        }

        if let Some(tok) = store.access_tokens.iter().find(|t| {
            !t.revoked && t.expires_at_ms > now && constant_time_eq(&t.token_hash, &hash)
        }) {
            return Some(AuthContext::from_scopes(
                format!("oauth:{}", tok.client_id),
                &[tok.scope.clone()],
            ));
        }

        None
    }

    fn is_client_allowed(&self, client_id: &str) -> bool {
        let cfg = self.config();
        if cfg.allowed_client_ids.is_empty() {
            return true;
        }
        cfg.allowed_client_ids.iter().any(|id| id == client_id)
    }

    fn is_maint_client_allowed(&self, client_id: &str) -> bool {
        let cfg = self.config();
        if !cfg.enable_maint_toolkit || !self.has_valid_maint_identity() {
            return false;
        }
        if cfg.allowed_maint_client_ids.is_empty() {
            return true;
        }
        cfg.allowed_maint_client_ids.iter().any(|id| id == client_id)
    }

    fn unauthorized_response(&self, headers: &HeaderMap, message: &str) -> Response {
        let base = self.config().effective_base_url(Some(headers));
        let challenge = format!(
            "Bearer realm=\"uc-remote-mcp\", resource_metadata=\"{base}/.well-known/oauth-protected-resource\""
        );
        let mut resp = (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized", "error_description": message })),
        )
            .into_response();
        if let Ok(val) = HeaderValue::from_str(&challenge) {
            resp.headers_mut().insert(header::WWW_AUTHENTICATE, val);
        }
        resp
    }

    async fn remote_tools_list(&self, auth: &AuthContext) -> Vec<Value> {
        let cfg = self.config();
        if !cfg.enabled {
            return Vec::new();
        }
        let mut out: Vec<Value> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        if cfg.enable_standard_toolkit && auth.allow_standard {
            let gctx = GardenCtx::absent();
            let visible = visible_tools_with_garden(
                &self.standard_server.agent_id,
                &self.standard_server.layout.data_root,
                &gctx,
            );
            for &name in REMOTE_STANDARD_TOOLS {
                if seen.contains(name) {
                    continue;
                }
                let def = visible
                    .iter()
                    .find(|d| d.get("name").and_then(Value::as_str) == Some(name))
                    .cloned()
                    .or_else(|| extended_memory_tool_def(name))
                    .or_else(|| {
                        CATALOG_OFFICE_BRIEFS
                            .iter()
                            .find(|b| b.name == name)
                            .map(|b| {
                                json!({
                                    "name": b.name,
                                    "description": b.what,
                                    "inputSchema": { "type": "object", "properties": {} }
                                })
                            })
                    });
                if let Some(d) = def {
                    if d.get("name").and_then(Value::as_str) == Some(name) {
                        seen.insert(name.to_string());
                        out.push(d);
                    }
                }
            }
        }

        if cfg.enable_maint_toolkit && auth.allow_maint && self.has_valid_maint_identity() {
            for def in maint_profile_tools_list(
                &self.maint_server.agent_id,
                &self.maint_server.layout.data_root,
                true,
            ) {
                if let Some(name) = def.get("name").and_then(Value::as_str) {
                    if seen.insert(name.to_string()) {
                        out.push(def);
                    }
                }
            }
        }

        out
    }

    /// Backwards-compatible RPC entry (least privilege: standard scope only, never grants maint).
    pub async fn handle_rpc_msg(&self, msg: &Value) -> Option<Value> {
        self.handle_rpc_msg_for(msg, &AuthContext::standard_only("direct"))
            .await
    }

    pub async fn handle_rpc_msg_for(&self, msg: &Value, auth: &AuthContext) -> Option<Value> {
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        if method == "notifications/initialized" || method == "initialized" {
            return None;
        }
        let req_id = id?;

        match method {
            "initialize" => Some(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": { "tools": { "listChanged": true } },
                    "serverInfo": {
                        "name": "unified-console-remote-mcp",
                        "version": SERVER_VERSION,
                    },
                }
            })),
            "ping" => Some(json!({ "jsonrpc": "2.0", "id": req_id, "result": {} })),
            "tools/list" => {
                let tools = self.remote_tools_list(auth).await;
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": { "tools": tools }
                }))
            }
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let cfg = self.config();
                if !cfg.enabled {
                    return Some(json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": {
                            "code": -32000,
                            "message": "远程 MCP 网关当前已关闭"
                        }
                    }));
                }

                if cfg.enable_maint_toolkit
                    && auth.allow_maint
                    && self.has_valid_maint_identity()
                    && is_allowed_maint_tool(name, true)
                {
                    return self.maint_server.handle_rpc(msg).await;
                }
                if cfg.enable_standard_toolkit
                    && auth.allow_standard
                    && REMOTE_STANDARD_TOOLS.contains(&name)
                {
                    return self.standard_server.handle_rpc(msg).await;
                }
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {
                        "code": -32602,
                        "message": format!("远程 MCP 网关未启用或当前凭据无权调用此工具：{name}")
                    }
                }))
            }
            _ => Some(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": { "code": -32601, "message": format!("不支持的方法：{method}") }
            })),
        }
    }
}

pub fn build_router(state: RemoteGatewayState) -> Router {
    Router::new()
        .route("/healthz", get(handle_healthz))
        .route(
            "/.well-known/oauth-protected-resource",
            get(handle_protected_resource_metadata),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(handle_protected_resource_metadata),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(handle_auth_server_metadata),
        )
        .route(
            "/.well-known/oauth-authorization-server/mcp",
            get(handle_auth_server_metadata),
        )
        .route("/oauth/register", post(handle_oauth_register))
        .route("/oauth/authorize", get(handle_oauth_authorize_get))
        .route(
            "/oauth/authorize/decision",
            post(handle_oauth_authorize_decision),
        )
        .route("/oauth/token", post(handle_oauth_token))
        .route(
            "/mcp",
            post(handle_mcp_post)
                .get(handle_mcp_get)
                .delete(handle_mcp_delete),
        )
        .fallback(handle_not_found)
        .with_state(state)
}

pub async fn serve_remote_gateway(
    addr: SocketAddr,
    state: RemoteGatewayState,
) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, build_router(state)).await
}

async fn handle_healthz(State(state): State<RemoteGatewayState>) -> impl IntoResponse {
    let cfg = state.config();
    let maint_ready = state.has_valid_maint_identity();
    Json(json!({
        "ok": true,
        "service": "console-mcp-gateway",
        "version": SERVER_VERSION,
        "enabled": cfg.enabled,
        "standardToolkit": cfg.enable_standard_toolkit,
        "maintToolkit": cfg.enable_maint_toolkit,
        "maintAuthorized": maint_ready,
        "standardAgentId": state.standard_agent_id(),
        "maintAgentId": if maint_ready { Value::String(state.maint_agent_id().to_string()) } else { Value::Null },
    }))
}

async fn handle_protected_resource_metadata(
    State(state): State<RemoteGatewayState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let cfg = state.config();
    let base = cfg.effective_base_url(Some(&headers));
    let scopes = cfg.supported_scopes_with_maint_ready(state.has_valid_maint_identity());
    Json(json!({
        "resource": format!("{base}/mcp"),
        "authorization_servers": [base],
        "bearer_methods_supported": ["header"],
        "scopes_supported": scopes,
    }))
}

async fn handle_auth_server_metadata(
    State(state): State<RemoteGatewayState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let cfg = state.config();
    let base = cfg.effective_base_url(Some(&headers));
    let scopes = cfg.supported_scopes_with_maint_ready(state.has_valid_maint_identity());
    Json(json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/oauth/authorize"),
        "token_endpoint": format!("{base}/oauth/token"),
        "registration_endpoint": format!("{base}/oauth/register"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none", "client_secret_post"],
        "scopes_supported": scopes,
    }))
}

#[derive(Debug, Deserialize)]
struct RegisterRequest {
    #[serde(default)]
    client_name: String,
    #[serde(default)]
    redirect_uris: Vec<String>,
}

async fn handle_oauth_register(
    State(state): State<RemoteGatewayState>,
    Json(req): Json<RegisterRequest>,
) -> Response {
    if !state.config().enabled {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "gateway_disabled", "error_description": "远程 MCP 网关当前已关闭" })),
        )
            .into_response();
    }
    if req.redirect_uris.is_empty() || !req.redirect_uris.iter().all(|u| is_valid_redirect_uri(u)) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "invalid_redirect_uri",
                "error_description": "redirect_uris 必须是非空数组且仅允许 https 或 localhost/127.0.0.1"
            })),
        )
            .into_response();
    }

    state.sync_from_disk_if_changed();
    let client_id = format!("uc_client_{}", random_token_hex(12));
    let client_name = if req.client_name.trim().is_empty() {
        "Remote MCP Client".to_string()
    } else {
        req.client_name.trim().chars().take(120).collect()
    };
    let created_at_ms = now_ms();
    let client = OAuthClient {
        client_id: client_id.clone(),
        client_name: client_name.clone(),
        redirect_uris: req.redirect_uris.clone(),
        created_at_ms,
    };
    {
        let mut store = state.store.lock().unwrap();
        store.oauth_clients.push(client);
        if let Err(e) = state.save_store_and_stamp(&store) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "server_error", "error_description": e })),
            )
                .into_response();
        }
    }

    (
        StatusCode::CREATED,
        Json(json!({
            "client_id": client_id,
            "client_name": client_name,
            "redirect_uris": req.redirect_uris,
            "token_endpoint_auth_method": "none",
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
        })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
struct AuthorizeQuery {
    #[serde(default)]
    response_type: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    redirect_uri: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    code_challenge: String,
    #[serde(default)]
    code_challenge_method: String,
}

async fn handle_oauth_authorize_get(
    State(state): State<RemoteGatewayState>,
    Query(q): Query<AuthorizeQuery>,
) -> Response {
    let cfg = state.config();
    if !cfg.enabled {
        return (StatusCode::SERVICE_UNAVAILABLE, "gateway_disabled").into_response();
    }
    if q.response_type != "code" {
        return (StatusCode::BAD_REQUEST, "unsupported_response_type").into_response();
    }
    if q.code_challenge.trim().is_empty() || q.code_challenge_method != "S256" {
        return (
            StatusCode::BAD_REQUEST,
            "PKCE S256 code_challenge is required",
        )
            .into_response();
    }
    if !state.is_client_allowed(&q.client_id) {
        return (StatusCode::FORBIDDEN, "client_id is not allowed").into_response();
    }

    state.sync_from_disk_if_changed();
    let client = {
        let store = state.store.lock().unwrap();
        store
            .oauth_clients
            .iter()
            .find(|c| c.client_id == q.client_id)
            .cloned()
    };
    let Some(client) = client else {
        return (StatusCode::BAD_REQUEST, "unknown client_id").into_response();
    };
    if !client.redirect_uris.iter().any(|u| u == &q.redirect_uri) {
        return (StatusCode::BAD_REQUEST, "redirect_uri mismatch").into_response();
    }

    // Least privilege: omitted scope defaults STRICTLY to `mcp:standard` (never auto-grants `mcp:maint`).
    let requested_tokens: Vec<String> = if q.scope.trim().is_empty() {
        vec![SCOPE_STANDARD.to_string()]
    } else {
        normalize_scopes(&[q.scope.clone()])
    };
    if requested_tokens.is_empty() {
        return (StatusCode::BAD_REQUEST, "invalid_scope").into_response();
    }

    let requested_standard = requested_tokens.iter().any(|s| s == SCOPE_STANDARD);
    let requested_maint = requested_tokens.iter().any(|s| s == SCOPE_MAINT);

    if requested_standard && !cfg.enable_standard_toolkit && !requested_maint {
        return (StatusCode::FORBIDDEN, "standard_toolkit_disabled").into_response();
    }
    if requested_maint && !state.is_maint_client_allowed(&client.client_id) {
        return (
            StatusCode::FORBIDDEN,
            "maintenance scope is not enabled or client is not authorized",
        )
            .into_response();
    }

    let nonce = random_token_hex(16);
    {
        let mut pending = state.pending_consents.lock().unwrap();
        pending.retain(|_, v| v.expires_at_ms > now_ms());
        pending.insert(
            nonce.clone(),
            ConsentPending {
                client_id: client.client_id.clone(),
                redirect_uri: q.redirect_uri,
                state: q.state,
                requested_standard: requested_standard && cfg.enable_standard_toolkit,
                requested_maint,
                code_challenge: q.code_challenge.trim().to_string(),
                expires_at_ms: now_ms() + AUTH_CODE_TTL_MS,
            },
        );
    }

    let safe_name = html_escape(&client.client_name);
    let safe_scope = html_escape(&requested_tokens.join(" "));
    let safe_nonce = html_escape(&nonce);
    let maint_checkbox = if requested_maint {
        let safe_owner = html_escape(state.maint_agent_id());
        format!(
            r#"<div style="margin:12px 0;padding:10px;border:1px solid #d97706;border-radius:8px;background:#fffbeb">
    <label style="display:flex;gap:8px;align-items:flex-start;cursor:pointer">
      <input type="checkbox" name="approve_maint" value="1" />
      <span><strong>高危：显式授予维护权限 (<code>mcp:maint</code>)</strong><br/>维护身份：<code>{safe_owner}</code>（仅应授予专用维护连接，切勿授予普通聊天客户端）</span>
    </label>
  </div>"#
        )
    } else {
        String::new()
    };

    let html = format!(
        r#"<!doctype html>
<html lang="zh-CN">
<head><meta charset="utf-8"><title>授权 UC 远程 MCP</title>
<style>body{{font-family:system-ui,sans-serif;max-width:480px;margin:60px auto;padding:24px;border:1px solid #e2e8f0;border-radius:12px}}button{{padding:8px 16px;margin-right:8px;cursor:pointer}}</style>
</head>
<body>
  <h2>授权连接 UC 远程 MCP</h2>
  <p>客户端：<strong>{safe_name}</strong></p>
  <p>请求权限：<code>{safe_scope}</code></p>
  <form method="post" action="/oauth/authorize/decision">
    <input type="hidden" name="nonce" value="{safe_nonce}" />
    {maint_checkbox}
    <button type="submit" name="decision" value="approve">允许连接</button>
    <button type="submit" name="decision" value="deny">拒绝</button>
  </form>
</body>
</html>"#
    );
    Html(html).into_response()
}

async fn handle_oauth_authorize_decision(
    State(state): State<RemoteGatewayState>,
    body: Bytes,
) -> Response {
    let params = parse_kv_body(&body);
    let nonce = params.get("nonce").map(String::as_str).unwrap_or("");
    let decision = params.get("decision").map(String::as_str).unwrap_or("deny");
    let approve_maint = params
        .get("approve_maint")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes"))
        .unwrap_or(false);

    let pending = {
        let mut map = state.pending_consents.lock().unwrap();
        map.remove(nonce)
    };
    let Some(entry) = pending else {
        return (StatusCode::BAD_REQUEST, "invalid or expired consent nonce").into_response();
    };
    if entry.expires_at_ms <= now_ms() {
        return (StatusCode::BAD_REQUEST, "consent session expired").into_response();
    }

    let sep = if entry.redirect_uri.contains('?') { "&" } else { "?" };
    if decision != "approve" {
        let mut loc = format!("{}{sep}error=access_denied", entry.redirect_uri);
        if !entry.state.is_empty() {
            loc.push_str(&format!("&state={}", urlencoding::encode(&entry.state)));
        }
        return Redirect::to(&loc).into_response();
    }

    let mut granted = Vec::new();
    if entry.requested_standard {
        granted.push(SCOPE_STANDARD);
    }
    if entry.requested_maint && approve_maint && state.is_maint_client_allowed(&entry.client_id) {
        granted.push(SCOPE_MAINT);
    }
    if granted.is_empty() {
        let mut loc = format!("{}{sep}error=access_denied", entry.redirect_uri);
        if !entry.state.is_empty() {
            loc.push_str(&format!("&state={}", urlencoding::encode(&entry.state)));
        }
        return Redirect::to(&loc).into_response();
    }

    let granted_scope = granted.join(" ");
    let code = format!("uc_code_{}", random_token_hex(24));
    {
        let mut codes = state.auth_codes.lock().unwrap();
        codes.retain(|_, v| v.expires_at_ms > now_ms());
        codes.insert(
            code.clone(),
            AuthCodeEntry {
                client_id: entry.client_id,
                redirect_uri: entry.redirect_uri.clone(),
                scope: granted_scope,
                code_challenge: entry.code_challenge,
                expires_at_ms: now_ms() + AUTH_CODE_TTL_MS,
            },
        );
    }

    let mut loc = format!(
        "{}{sep}code={}",
        entry.redirect_uri,
        urlencoding::encode(&code)
    );
    if !entry.state.is_empty() {
        loc.push_str(&format!("&state={}", urlencoding::encode(&entry.state)));
    }
    Redirect::to(&loc).into_response()
}

async fn handle_oauth_token(State(state): State<RemoteGatewayState>, body: Bytes) -> Response {
    if !state.config().enabled {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "gateway_disabled", "error_description": "远程 MCP 网关当前已关闭" })),
        )
            .into_response();
    }
    let params = parse_kv_body(&body);
    let grant_type = params.get("grant_type").map(String::as_str).unwrap_or("");
    let now = now_ms();

    match grant_type {
        "authorization_code" => {
            let code = params.get("code").map(String::as_str).unwrap_or("");
            let redirect_uri = params.get("redirect_uri").map(String::as_str).unwrap_or("");
            let client_id = params.get("client_id").map(String::as_str).unwrap_or("");
            let code_verifier = params.get("code_verifier").map(String::as_str).unwrap_or("");

            let auth_entry = {
                let mut codes = state.auth_codes.lock().unwrap();
                codes.remove(code)
            };
            let Some(entry) = auth_entry else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid_grant", "error_description": "授权码无效或已使用" })),
                )
                    .into_response();
            };
            if entry.expires_at_ms <= now
                || entry.redirect_uri != redirect_uri
                || (!client_id.is_empty() && entry.client_id != client_id)
                || !verify_pkce_s256(code_verifier, &entry.code_challenge)
            {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid_grant", "error_description": "授权码校验或 PKCE S256 验证失败" })),
                )
                    .into_response();
            }

            state.sync_from_disk_if_changed();
            let access_token = format!("uc_at_{}", random_token_hex(32));
            let refresh_token = format!("uc_rt_{}", random_token_hex(32));
            {
                let mut store = state.store.lock().unwrap();
                store.access_tokens.push(IssuedToken {
                    token_hash: sha256_hex(access_token.as_bytes()),
                    client_id: entry.client_id.clone(),
                    scope: entry.scope.clone(),
                    expires_at_ms: now + ACCESS_TOKEN_TTL_MS,
                    revoked: false,
                });
                store.refresh_tokens.push(IssuedToken {
                    token_hash: sha256_hex(refresh_token.as_bytes()),
                    client_id: entry.client_id,
                    scope: entry.scope.clone(),
                    expires_at_ms: now + REFRESH_TOKEN_TTL_MS,
                    revoked: false,
                });
                if let Err(e) = state.save_store_and_stamp(&store) {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "error": "server_error", "error_description": e })),
                    )
                        .into_response();
                }
            }

            Json(json!({
                "access_token": access_token,
                "token_type": "Bearer",
                "expires_in": ACCESS_TOKEN_TTL_MS / 1000,
                "refresh_token": refresh_token,
                "scope": entry.scope,
            }))
            .into_response()
        }
        "refresh_token" => {
            let rt = params.get("refresh_token").map(String::as_str).unwrap_or("");
            let client_id = params.get("client_id").map(String::as_str).unwrap_or("");
            let requested_scope = params.get("scope").map(String::as_str).unwrap_or("");
            let rt_hash = sha256_hex(rt.as_bytes());

            state.sync_from_disk_if_changed();
            let (new_at, new_rt, scope) = {
                let mut store = state.store.lock().unwrap();
                let Some(idx) = store.refresh_tokens.iter().position(|t| {
                    !t.revoked
                        && t.expires_at_ms > now
                        && constant_time_eq(&t.token_hash, &rt_hash)
                        && (client_id.is_empty() || t.client_id == client_id)
                }) else {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": "invalid_grant", "error_description": "refresh_token 无效或已过期" })),
                    )
                        .into_response();
                };
                let orig_scopes = normalize_scopes(&[store.refresh_tokens[idx].scope.clone()]);
                let next_scopes = if requested_scope.trim().is_empty() {
                    orig_scopes.clone()
                } else {
                    let req = normalize_scopes(&[requested_scope.to_string()]);
                    // Refresh may only narrow scope, never escalate beyond originally granted scopes.
                    if req.is_empty() || req.iter().any(|s| !orig_scopes.contains(s)) {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": "invalid_scope", "error_description": "刷新令牌不可超出原授权范围" })),
                        )
                            .into_response();
                    }
                    req
                };

                store.refresh_tokens[idx].revoked = true;
                let cid = store.refresh_tokens[idx].client_id.clone();
                let scope = next_scopes.join(" ");
                let new_at = format!("uc_at_{}", random_token_hex(32));
                let new_rt = format!("uc_rt_{}", random_token_hex(32));
                store.access_tokens.push(IssuedToken {
                    token_hash: sha256_hex(new_at.as_bytes()),
                    client_id: cid.clone(),
                    scope: scope.clone(),
                    expires_at_ms: now + ACCESS_TOKEN_TTL_MS,
                    revoked: false,
                });
                store.refresh_tokens.push(IssuedToken {
                    token_hash: sha256_hex(new_rt.as_bytes()),
                    client_id: cid,
                    scope: scope.clone(),
                    expires_at_ms: now + REFRESH_TOKEN_TTL_MS,
                    revoked: false,
                });
                if let Err(e) = state.save_store_and_stamp(&store) {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "error": "server_error", "error_description": e })),
                    )
                        .into_response();
                }
                (new_at, new_rt, scope)
            };

            Json(json!({
                "access_token": new_at,
                "token_type": "Bearer",
                "expires_in": ACCESS_TOKEN_TTL_MS / 1000,
                "refresh_token": new_rt,
                "scope": scope,
            }))
            .into_response()
        }
        _ => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "unsupported_grant_type" })),
        )
            .into_response(),
    }
}

async fn handle_mcp_post(
    State(state): State<RemoteGatewayState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let started = Instant::now();
    if !state.config().enabled {
        state.record_audit(&Method::POST, "/mcp", StatusCode::SERVICE_UNAVAILABLE, started, "disabled");
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "gateway_disabled", "error_description": "远程 MCP 网关当前已关闭" })),
        )
            .into_response();
    }
    let Some(auth) = state.authenticate_bearer_header(&headers) else {
        state.record_audit(&Method::POST, "/mcp", StatusCode::UNAUTHORIZED, started, "rejected");
        return state.unauthorized_response(&headers, "需要有效的 Bearer Token 或 OAuth 2.1 Access Token");
    };
    if body.len() > MAX_BODY_BYTES {
        state.record_audit(&Method::POST, "/mcp", StatusCode::PAYLOAD_TOO_LARGE, started, "passed");
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32600, "message": "请求体超过上限" } })),
        )
            .into_response();
    }
    let msg: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            state.record_audit(&Method::POST, "/mcp", StatusCode::BAD_REQUEST, started, "passed");
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "不是合法 JSON" } })),
            )
                .into_response();
        }
    };

    if let Some(batch) = msg.as_array() {
        let mut replies = Vec::with_capacity(batch.len());
        for item in batch {
            if let Some(r) = state.handle_rpc_msg_for(item, &auth).await {
                replies.push(r);
            }
        }
        state.record_audit(&Method::POST, "/mcp", StatusCode::OK, started, "passed");
        return Json(Value::Array(replies)).into_response();
    }

    match state.handle_rpc_msg_for(&msg, &auth).await {
        Some(resp) => {
            state.record_audit(&Method::POST, "/mcp", StatusCode::OK, started, "passed");
            Json(resp).into_response()
        }
        None => {
            state.record_audit(&Method::POST, "/mcp", StatusCode::ACCEPTED, started, "passed");
            StatusCode::ACCEPTED.into_response()
        }
    }
}

async fn handle_mcp_get(State(state): State<RemoteGatewayState>, headers: HeaderMap) -> Response {
    let started = Instant::now();
    if !state.config().enabled {
        state.record_audit(&Method::GET, "/mcp", StatusCode::SERVICE_UNAVAILABLE, started, "disabled");
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "gateway_disabled" })),
        )
            .into_response();
    }
    if state.authenticate_bearer_header(&headers).is_none() {
        state.record_audit(&Method::GET, "/mcp", StatusCode::UNAUTHORIZED, started, "rejected");
        return state.unauthorized_response(&headers, "需要有效的 Bearer Token 或 OAuth 2.1 Access Token");
    }
    state.record_audit(&Method::GET, "/mcp", StatusCode::OK, started, "passed");
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .header(header::CONNECTION, "keep-alive")
        .body(axum::body::Body::from("event: endpoint\ndata: /mcp\n\n"))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn handle_mcp_delete(
    State(state): State<RemoteGatewayState>,
    headers: HeaderMap,
) -> Response {
    let started = Instant::now();
    if !state.config().enabled {
        state.record_audit(&Method::DELETE, "/mcp", StatusCode::SERVICE_UNAVAILABLE, started, "disabled");
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "gateway_disabled" })),
        )
            .into_response();
    }
    if state.authenticate_bearer_header(&headers).is_none() {
        state.record_audit(&Method::DELETE, "/mcp", StatusCode::UNAUTHORIZED, started, "rejected");
        return state.unauthorized_response(&headers, "需要有效的 Bearer Token 或 OAuth 2.1 Access Token");
    }
    state.record_audit(&Method::DELETE, "/mcp", StatusCode::NO_CONTENT, started, "passed");
    StatusCode::NO_CONTENT.into_response()
}

async fn handle_not_found(
    State(state): State<RemoteGatewayState>,
    method: Method,
    uri: axum::http::Uri,
) -> Response {
    let started = Instant::now();
    state.record_audit(&method, uri.path(), StatusCode::NOT_FOUND, started, "denied");
    (StatusCode::NOT_FOUND, Json(json!({ "error": "not_found" }))).into_response()
}

// ---------------------------------------------------------------------------
// Helpers: PKCE S256, form/JSON body parsing, pure-Rust SHA-256, permissions
// ---------------------------------------------------------------------------

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

fn random_token_hex(num_bytes: usize) -> String {
    let mut buf = vec![0u8; num_bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    hex_encode(&buf)
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn verify_pkce_s256(verifier: &str, challenge: &str) -> bool {
    if verifier.len() < 43 || verifier.len() > 128 || challenge.is_empty() {
        return false;
    }
    let digest = sha256_bytes(verifier.as_bytes());
    let computed = URL_SAFE_NO_PAD.encode(digest);
    constant_time_eq(&computed, challenge)
}

fn is_valid_redirect_uri(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.starts_with("https://")
        || trimmed.starts_with("http://127.0.0.1:")
        || trimmed.starts_with("http://127.0.0.1/")
        || trimmed.starts_with("http://localhost:")
        || trimmed.starts_with("http://localhost/")
}

fn parse_kv_body(body: &[u8]) -> HashMap<String, String> {
    if let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(body) {
        return map
            .into_iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (k, s.to_string())))
            .collect();
    }
    let s = String::from_utf8_lossy(body);
    let mut out = HashMap::new();
    for pair in s.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            let dk = urlencoding::decode(k)
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| k.to_string());
            let dv = urlencoding::decode(&v.replace('+', " "))
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| v.to_string());
            out.insert(dk, dv);
        }
    }
    out
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn restrict_file_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(path) {
            let mut perms = meta.permissions();
            perms.set_mode(0o600);
            let _ = fs::set_permissions(path, perms);
        }
    }
    let _ = path;
}

/// SHA-256 (FIPS 180-4) — self-contained to avoid adding `sha2` to `rust/Cargo.lock`.
const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

const H0: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

pub fn sha256_hex(data: &[u8]) -> String {
    hex_encode(&sha256_bytes(data))
}

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut h = H0;
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in msg.chunks_exact(64) {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}
