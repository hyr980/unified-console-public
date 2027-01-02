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

use crate::hub_modules::{
    builtin_module_catalog, builtin_module_display_name, hub_tools_def, resolve_builtin_tool_def,
    validate_hub_modules, CustomModuleConfig, ExternalModuleManager, HubModulesConfig,
    HUB_TOOLS_NAME, MOD_CONSOLE, MOD_GARDEN, MOD_GIT, MOD_MAINT, MOD_MEDIA, MOD_MEMORY,
    MOD_OFFICE,
};
use crate::server::{McpProfile, McpServer};
use crate::tools::{
    is_allowed_maint_tool, maint_profile_tools_list, PROTOCOL_VERSION, SERVER_VERSION,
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
use std::time::{Duration, Instant, SystemTime};

pub const DEFAULT_REMOTE_MCP_PORT: u16 = 19399;
pub const MAX_AUDIT_ENTRIES: usize = 200;
pub const MAX_OAUTH_CLIENTS: usize = 64;
const MAX_ACCESS_TOKENS: usize = 256;
const MAX_REFRESH_TOKENS: usize = 256;
const MAX_PENDING_CONSENTS: usize = 128;
const MAX_CONSENT_CODE_ATTEMPTS: u8 = 5;
const MAX_AUTH_CODES: usize = 128;
const DCR_WINDOW_SECS: u64 = 60;
const DCR_MAX_PER_WINDOW: usize = 20;
const REVOKED_TOKEN_RETENTION_MS: i64 = 24 * 60 * 60 * 1000;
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
];

/// Strict sub-tool allowlist for `memory_call` over the remote standard toolkit.
/// Only actual native ordinary routes; unsupported legacy and maintenance operations excluded.
pub const REMOTE_MEMORY_CALL_SUBTOOLS: &[&str] = &[
    "resume",
    "recall",
    "remember",
    "schema",
    "memory_search",
    "memory_get",
    "memory_write",
    "memory_list",
    "memory_edit",
    "pool_search",
    "pool_write",
];

const REMOTE_NATIVE_MEMORY_SUBTOOLS: &[&str] = &["transcript_search","episodic_draft"];
/// Strict sub-tool allowlist for `office_call` over the remote standard toolkit.
/// Blocks administrative/session-binding/destructive operations on office-bridge.
pub const REMOTE_OFFICE_CALL_SUBTOOLS: &[&str] = &[
    "send",
    "reply",
    "read",
    "schema",
    "read_message",
    "read_wake",
    "list_messages",
    "list_rooms",
    "get_room",
    "list_members",
    "get_members",
    "mark_read",
    "archive_read",
    "heartbeat",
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
    /// Modular hub configuration. When omitted (legacy config.json), derived automatically
    /// from `enable_standard_toolkit` and `enable_maint_toolkit`.
    #[serde(default)]
    pub modules: Option<HubModulesConfig>,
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
            modules: None,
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

    pub fn owner_consent_key_path(data_root: &Path) -> PathBuf {
        Self::dir(data_root).join("owner-consent.key")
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
        self.effective_base_url_with_proxy(headers, None)
    }

    /// Resolve the canonical public origin for OAuth metadata & `WWW-Authenticate` (M13).
    ///
    /// Security invariants (fail-closed):
    /// 1. Configured `public_base_url` ALWAYS wins and ignores all request headers.
    /// 2. `X-Forwarded-Host` is trusted ONLY when accompanied by a cryptographically verified
    ///    `X-UC-Proxy-Secret` matching the process-local shared secret configured by the supervisor
    ///    (`CONSOLE_TRUSTED_PROXY_SECRET`), and always forces `https://`.
    /// 3. Arbitrary `.ts.net` hosts, self-asserted proxy headers, or spoofed `Host` headers are
    ///    NEVER trusted; without pinned `public_base_url` or verified proxy proof, returns only
    ///    the loopback bind address.
    pub fn effective_base_url_with_proxy(
        &self,
        headers: Option<&HeaderMap>,
        trusted_proxy_secret: Option<&str>,
    ) -> String {
        if let Some(base) = self
            .public_base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return base.trim_end_matches('/').to_string();
        }
        if let Some(h) = headers {
            if let Some(expected_secret) = trusted_proxy_secret.map(str::trim).filter(|s| !s.is_empty()) {
                let presented_secret = h
                    .get("x-uc-proxy-secret")
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .unwrap_or("");
                if !presented_secret.is_empty() && constant_time_eq(presented_secret, expected_secret) {
                    if let Some(host) = h
                        .get("x-forwarded-host")
                        .and_then(|v| v.to_str().ok())
                        .map(|s| s.split(',').next().unwrap_or("").trim())
                        .filter(|host| is_safe_host_header(host))
                    {
                        return format!("https://{host}");
                    }
                }
            }
            // Only allow loopback Host reflection when bound on ephemeral port 0 (e.g. local tests).
            if self.port == 0 {
                if let Some(host) = h
                    .get("host")
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .filter(|host| is_safe_host_header(host) && is_loopback_host_header(host))
                {
                    return format!("http://{host}");
                }
            }
        }
        format!("http://{}:{}", self.bind_host, self.port)
    }

    pub fn supported_scopes_with_maint_ready(&self, maint_ready: bool) -> Vec<&'static str> {
        let mut scopes = Vec::new();
        if self.is_standard_active() {
            scopes.push(SCOPE_STANDARD);
        }
        if self.is_maint_active() && maint_ready {
            scopes.push(SCOPE_MAINT);
        }
        scopes
    }

    pub fn is_standard_active(&self) -> bool {
        self.effective_modules().has_any_non_maint_enabled()
    }

    pub fn is_maint_active(&self) -> bool {
        self.effective_modules().is_maint_enabled()
    }

    pub fn effective_modules(&self) -> HubModulesConfig {
        match &self.modules {
            Some(m) => {
                let mut cloned = m.clone();
                cloned.normalize();
                cloned
            }
            None => HubModulesConfig::default_with_legacy(
                self.enable_standard_toolkit,
                self.enable_maint_toolkit,
            ),
        }
    }

    pub fn sync_legacy_flags_from_modules(&mut self) {
        if let Some(ref mut m) = self.modules {
            m.normalize();
            self.enable_maint_toolkit = m.is_maint_enabled();
            self.enable_standard_toolkit = m.has_any_non_maint_enabled();
        }
    }

    pub fn supported_scopes(&self) -> Vec<&'static str> {
        self.supported_scopes_with_maint_ready(true)
    }
}

fn is_loopback_host_header(host: &str) -> bool {
    let hostname = match host.rsplit_once(':') {
        Some((h, _)) if !h.contains(':') => h,
        _ => host,
    };
    hostname.eq_ignore_ascii_case("localhost") || hostname == "127.0.0.1"
}

fn is_safe_host_header(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    let (hostname, port_opt) = match host.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => (h, Some(p)),
        _ => (host, None),
    };
    if hostname.is_empty()
        || hostname.starts_with('.')
        || hostname.ends_with('.')
        || hostname.contains("..")
        || !hostname
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return false;
    }
    if let Some(p) = port_opt {
        let Ok(num) = p.parse::<u16>() else {
            return false;
        };
        if num == 0 {
            return false;
        }
    }
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BearerTokenEntry {
    pub id: String,
    pub label: String,
    pub token_hash: String,
    #[serde(default = "default_standard_scopes")]
    pub scopes: Vec<String>,
    /// Optional per-token module allowlist (empty = all enabled non-maint modules).
    #[serde(default)]
    pub allowed_modules: Vec<String>,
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
    #[serde(default)]
    pub allowed_modules: Vec<String>,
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
    /// Optional per-client module allowlist (empty = all enabled non-maint modules).
    #[serde(default)]
    pub allowed_modules: Vec<String>,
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
        let mut store: Self = serde_json::from_str(&raw).unwrap_or_default();
        store.prune_expired(now_ms());
        store
    }

    pub fn prune_expired(&mut self, now: i64) {
        self.access_tokens.retain(|t| {
            if t.revoked {
                t.expires_at_ms > now - REVOKED_TOKEN_RETENTION_MS
            } else {
                t.expires_at_ms > now
            }
        });
        self.refresh_tokens.retain(|t| {
            if t.revoked {
                t.expires_at_ms > now - REVOKED_TOKEN_RETENTION_MS
            } else {
                t.expires_at_ms > now
            }
        });
        // M8: Enforce bounded in-memory & persisted token counts (evict revoked/oldest first).
        enforce_token_cap(&mut self.access_tokens, MAX_ACCESS_TOKENS);
        enforce_token_cap(&mut self.refresh_tokens, MAX_REFRESH_TOKENS);
    }

    pub fn save(&self, data_root: &Path) -> Result<(), String> {
        let dir = RemoteGatewayConfig::dir(data_root);
        fs::create_dir_all(&dir).map_err(|e| format!("无法创建 remote-mcp 目录：{e}"))?;
        let path = RemoteGatewayConfig::tokens_path(data_root);
        let mut to_save = self.clone();
        to_save.prune_expired(now_ms());
        let json_bytes = serde_json::to_vec_pretty(&to_save).map_err(|e| e.to_string())?;
        let tmp_path = dir.join(format!(
            "tokens.json.tmp.{}.{}",
            std::process::id(),
            random_token_hex(6)
        ));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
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
        if let Err(e) = fs::rename(&tmp_path, &path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("无法更新令牌文件：{e}"));
        }
        restrict_file_permissions(&path);
        Ok(())
    }
}

fn enforce_token_cap(list: &mut Vec<IssuedToken>, cap: usize) {
    if list.len() <= cap {
        return;
    }
    // Keep newest active tokens first; evict revoked and earliest-expiring entries first.
    let excess = list.len() - cap;
    let mut order: Vec<(usize, bool, i64)> = list
        .iter()
        .enumerate()
        .map(|(i, t)| (i, !t.revoked, t.expires_at_ms))
        .collect();
    order.sort_by_key(|&(_, active, exp)| (active, exp));
    let mut drop_idx: Vec<usize> = order.into_iter().take(excess).map(|(i, _, _)| i).collect();
    drop_idx.sort_unstable_by(|a, b| b.cmp(a));
    for i in drop_idx {
        list.remove(i);
    }
}

/// Cross-process OS exclusive file lock for `<dataRoot>/remote-mcp/tokens.json` (M10).
/// Lock ordering invariant: ALWAYS acquire `TokenFileLock` BEFORE `RemoteGatewayState::store`.
pub struct TokenFileLock {
    file: fs::File,
}

impl TokenFileLock {
    pub fn acquire(data_root: &Path) -> Result<Self, String> {
        let dir = RemoteGatewayConfig::dir(data_root);
        fs::create_dir_all(&dir).map_err(|e| format!("无法创建 remote-mcp 目录：{e}"))?;
        let lock_path = dir.join("tokens.json.lock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| format!("无法打开令牌锁文件：{e}"))?;
        restrict_file_permissions(&lock_path);
        lock_file_exclusive(&file)?;
        Ok(Self { file })
    }
}

impl Drop for TokenFileLock {
    fn drop(&mut self) {
        unlock_file_exclusive(&self.file);
    }
}

#[cfg(target_os = "windows")]
fn lock_file_exclusive(file: &fs::File) -> Result<(), String> {
    use std::os::windows::io::AsRawHandle;
    const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x0000_0002;
    #[repr(C)]
    #[derive(Default)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        h_event: isize,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn LockFileEx(
            h_file: isize,
            dw_flags: u32,
            dw_reserved: u32,
            n_number_of_bytes_to_lock_low: u32,
            n_number_of_bytes_to_lock_high: u32,
            lp_overlapped: *mut Overlapped,
        ) -> i32;
    }
    let mut ov = Overlapped::default();
    let ok = unsafe {
        LockFileEx(
            file.as_raw_handle() as isize,
            LOCKFILE_EXCLUSIVE_LOCK,
            0,
            u32::MAX,
            u32::MAX,
            &mut ov,
        )
    };
    if ok == 0 {
        return Err(format!(
            "获取 tokens.json 跨进程锁失败：{}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn unlock_file_exclusive(file: &fs::File) {
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    #[derive(Default)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        h_event: isize,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn UnlockFileEx(
            h_file: isize,
            dw_reserved: u32,
            n_number_of_bytes_to_unlock_low: u32,
            n_number_of_bytes_to_unlock_high: u32,
            lp_overlapped: *mut Overlapped,
        ) -> i32;
    }
    let mut ov = Overlapped::default();
    unsafe {
        let _ = UnlockFileEx(file.as_raw_handle() as isize, 0, u32::MAX, u32::MAX, &mut ov);
    }
}

#[cfg(unix)]
fn lock_file_exclusive(file: &fs::File) -> Result<(), String> {
    use std::os::unix::io::AsRawFd;
    const LOCK_EX: i32 = 2;
    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX) };
    if rc != 0 {
        return Err(format!(
            "获取 tokens.json 跨进程锁失败：{}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn unlock_file_exclusive(file: &fs::File) {
    use std::os::unix::io::AsRawFd;
    const LOCK_UN: i32 = 8;
    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    unsafe {
        let _ = flock(file.as_raw_fd(), LOCK_UN);
    }
}

/// Authenticated caller context derived from the presented Bearer or OAuth access token.
/// Every `/mcp` tools/list and tools/call check enforces this per-client capability set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthContext {
    pub subject: String,
    pub allow_standard: bool,
    pub allow_maint: bool,
    /// Optional per-client/per-token module allowlist (`None` = all enabled non-maint modules).
    pub allowed_modules: Option<HashSet<String>>,
}

impl AuthContext {
    pub fn standard_only(subject: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            allow_standard: true,
            allow_maint: false,
            allowed_modules: None,
        }
    }

    pub fn from_scopes(subject: impl Into<String>, scopes: &[String]) -> Self {
        Self::from_scopes_and_modules(subject, scopes, &[])
    }

    pub fn from_scopes_and_modules(
        subject: impl Into<String>,
        scopes: &[String],
        allowed_modules: &[String],
    ) -> Self {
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
        let cleaned: HashSet<String> = allowed_modules
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        Self {
            subject: subject.into(),
            allow_standard,
            allow_maint,
            allowed_modules: if cleaned.is_empty() {
                None
            } else {
                Some(cleaned)
            },
        }
    }

    pub fn is_module_allowed(&self, module_id: &str) -> bool {
        match &self.allowed_modules {
            None => true,
            Some(set) => set.contains(module_id),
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
    failed_attempts: u8,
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

fn load_or_create_owner_consent_code(data_root: &Path) -> String {
    let path = RemoteGatewayConfig::owner_consent_key_path(data_root);
    if let Ok(raw) = fs::read_to_string(&path) {
        let trimmed = raw.trim();
        if trimmed.len() >= 16 && trimmed.bytes().all(|b| b.is_ascii_graphic()) {
            return trimmed.to_string();
        }
    }
    let code = random_token_hex(16);
    let dir = RemoteGatewayConfig::dir(data_root);
    if fs::create_dir_all(&dir).is_ok() {
        let tmp = dir.join(format!(
            "owner-consent.key.tmp.{}.{}",
            std::process::id(),
            random_token_hex(4)
        ));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        if let Ok(mut f) = opts.open(&tmp) {
            if f.write_all(code.as_bytes()).is_ok() {
                let _ = f.sync_all();
                drop(f);
                if fs::rename(&tmp, &path).is_ok() {
                    restrict_file_permissions(&path);
                } else {
                    let _ = fs::remove_file(&tmp);
                }
            }
        }
    }
    code
}

#[derive(Clone)]
pub struct RemoteGatewayState {
    standard_server: McpServer,
    maint_server: McpServer,
    data_root: PathBuf,
    owner_consent_code: Arc<String>,
    trusted_proxy_secret: Arc<Option<String>>,
    admin_token: Arc<Option<String>>,
    config: Arc<Mutex<RemoteGatewayConfig>>,
    store: Arc<Mutex<TokenStore>>,
    config_stamp: Arc<Mutex<Option<FileStamp>>>,
    tokens_stamp: Arc<Mutex<Option<FileStamp>>>,
    ephemeral_bearers: Arc<Mutex<Vec<EphemeralBearer>>>,
    pending_consents: Arc<Mutex<HashMap<String, ConsentPending>>>,
    auth_codes: Arc<Mutex<HashMap<String, AuthCodeEntry>>>,
    dcr_timestamps: Arc<Mutex<VecDeque<Instant>>>,
    audit_log: Arc<Mutex<VecDeque<AuditEntry>>>,
    external_manager: Arc<ExternalModuleManager>,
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
            .with_remote_memory_binding()
            .with_maintenance_token(None);
        if let Some(aid) = std_agent {
            standard_server = standard_server.with_agent_id(aid);
        }

        let maint_id_str = maint_agent_id.into();
        let maint_server = server
            .with_profile(McpProfile::Maintenance)
            .with_remote_memory_binding()
            .with_agent_id(maint_id_str)
            .with_maintenance_token(maint_token);

        let store = TokenStore::load(&data_root);
        let cfg_stamp = read_file_stamp(&RemoteGatewayConfig::config_path(&data_root));
        let tok_stamp = read_file_stamp(&RemoteGatewayConfig::tokens_path(&data_root));
        let owner_consent_code = Arc::new(load_or_create_owner_consent_code(&data_root));
        let trusted_proxy_secret = Arc::new(
            std::env::var("CONSOLE_TRUSTED_PROXY_SECRET")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        );
        let admin_token = Arc::new(
            std::env::var("CONSOLE_GATEWAY_ADMIN_TOKEN")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        );

        Self {
            standard_server,
            maint_server,
            data_root,
            owner_consent_code,
            trusted_proxy_secret,
            admin_token,
            config: Arc::new(Mutex::new(config)),
            store: Arc::new(Mutex::new(store)),
            config_stamp: Arc::new(Mutex::new(cfg_stamp)),
            tokens_stamp: Arc::new(Mutex::new(tok_stamp)),
            ephemeral_bearers: Arc::new(Mutex::new(Vec::new())),
            pending_consents: Arc::new(Mutex::new(HashMap::new())),
            auth_codes: Arc::new(Mutex::new(HashMap::new())),
            dcr_timestamps: Arc::new(Mutex::new(VecDeque::new())),
            audit_log: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_AUDIT_ENTRIES))),
            external_manager: Arc::new(ExternalModuleManager::new()),
        }
    }

    pub fn with_admin_token(mut self, token: Option<String>) -> Self {
        self.admin_token = Arc::new(
            token
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        );
        self
    }

    pub async fn sync_external_modules(&self, force_reload: bool) {
        let cfg = self.config();
        let mods = cfg.effective_modules();
        self.external_manager
            .sync_with_config(&mods.custom, force_reload)
            .await;
    }

    pub async fn shutdown_external_modules(&self) {
        self.external_manager.shutdown_all().await;
    }

    pub fn set_modules(&self, mut modules: HubModulesConfig) -> Result<(), String> {
        let port = self
            .config
            .lock()
            .map_err(|_| "remote_gateway config lock poisoned".to_string())?
            .port;
        validate_hub_modules(&mut modules, Some(port))?;
        let mut cfg = self
            .config
            .lock()
            .map_err(|_| "remote_gateway config lock poisoned".to_string())?;
        cfg.modules = Some(modules);
        cfg.sync_legacy_flags_from_modules();
        Ok(())
    }

    /// Local-only owner approval code persisted under `<dataRoot>/remote-mcp/owner-consent.key`.
    /// Required on `POST /oauth/authorize/decision` so remote visitors cannot self-approve OAuth.
    pub fn owner_consent_code(&self) -> &str {
        &self.owner_consent_code
    }

    /// Bind an explicit process-local shared secret used to verify `X-UC-Proxy-Secret` from `uc-tsnet` (M13).
    pub fn with_trusted_proxy_secret(mut self, secret: Option<String>) -> Self {
        self.trusted_proxy_secret = Arc::new(
            secret
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        );
        self
    }

    pub fn effective_base_url(&self, headers: Option<&HeaderMap>) -> String {
        self.config()
            .effective_base_url_with_proxy(headers, self.trusted_proxy_secret.as_deref())
    }

    /// Explicitly authorize a registered OAuth client ID for `mcp:maint` scope.
    pub fn allow_maint_client_id(&self, client_id: impl Into<String>) {
        let cid = client_id.into();
        if cid.trim().is_empty() {
            return;
        }
        let Ok(mut cfg) = self.config.lock() else {
            eprintln!("[remote_gateway] config lock poisoned in allow_maint_client_id");
            return;
        };
        if !cfg.allowed_maint_client_ids.iter().any(|c| c == &cid) {
            cfg.allowed_maint_client_ids.push(cid);
        }
    }

    /// Reload `config.json` and `tokens.json` if modified externally (e.g. via desktop UI).
    /// When a previously observed file is removed on disk, resets to safe defaults instead of
    /// retaining stale credentials/config.
    pub fn sync_from_disk_if_changed(&self) {
        let cfg_path = RemoteGatewayConfig::config_path(&self.data_root);
        let cfg_stamp_now = read_file_stamp(&cfg_path);
        {
            let Ok(mut last) = self.config_stamp.lock() else {
                eprintln!("[remote_gateway] config_stamp lock poisoned in sync_from_disk_if_changed");
                return;
            };
            match cfg_stamp_now {
                Some(stamp) if *last != Some(stamp) => {
                    if let Ok(raw) = fs::read_to_string(&cfg_path) {
                        if let Ok(mut disk_cfg) = serde_json::from_str::<RemoteGatewayConfig>(&raw) {
                            let Ok(mut cur) = self.config.lock() else {
                                eprintln!("[remote_gateway] config lock poisoned in sync_from_disk_if_changed");
                                return;
                            };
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
                None if last.is_some() => {
                    let Ok(mut cur) = self.config.lock() else {
                        eprintln!("[remote_gateway] config lock poisoned in sync_from_disk_if_changed");
                        return;
                    };
                    let keep_host = cur.bind_host.clone();
                    let keep_port = cur.port;
                    *cur = RemoteGatewayConfig {
                        bind_host: keep_host,
                        port: keep_port,
                        ..RemoteGatewayConfig::default()
                    };
                    *last = None;
                }
                _ => {}
            }
        }

        let tok_path = RemoteGatewayConfig::tokens_path(&self.data_root);
        let tok_stamp_now = read_file_stamp(&tok_path);
        {
            let Ok(mut last) = self.tokens_stamp.lock() else {
                eprintln!("[remote_gateway] tokens_stamp lock poisoned in sync_from_disk_if_changed");
                return;
            };
            match tok_stamp_now {
                Some(stamp) if *last != Some(stamp) => {
                    let disk_store = TokenStore::load(&self.data_root);
                    let Ok(mut store) = self.store.lock() else {
                        eprintln!("[remote_gateway] store lock poisoned in sync_from_disk_if_changed");
                        return;
                    };
                    *store = disk_store;
                    *last = Some(stamp);
                }
                None if last.is_some() => {
                    let Ok(mut store) = self.store.lock() else {
                        eprintln!("[remote_gateway] store lock poisoned in sync_from_disk_if_changed");
                        return;
                    };
                    *store = TokenStore::default();
                    *last = None;
                }
                _ => {}
            }
        }
    }

    /// Execute a cross-process locked read-modify-write transaction on `tokens.json` (M10).
    /// Lock order: `TokenFileLock` (OS) -> `self.store` (in-process) -> `self.tokens_stamp`.
    fn mutate_token_store<T, F>(&self, f: F) -> Result<T, String>
    where
        F: FnOnce(&mut TokenStore) -> Result<(T, bool), String>,
    {
        let _file_lock = TokenFileLock::acquire(&self.data_root)?;
        let tok_path = RemoteGatewayConfig::tokens_path(&self.data_root);
        let mut store = self
            .store
            .lock()
            .map_err(|_| "remote_gateway token store lock poisoned".to_string())?;
        if tok_path.is_file() {
            *store = TokenStore::load(&self.data_root);
        } else {
            store.prune_expired(now_ms());
        }
        let (out, dirty) = f(&mut store)?;
        if dirty {
            store.prune_expired(now_ms());
            store.save(&self.data_root)?;
            if let Ok(mut stamp) = self.tokens_stamp.lock() {
                *stamp = read_file_stamp(&tok_path);
            } else {
                return Err("remote_gateway tokens_stamp lock poisoned".to_string());
            }
        }
        Ok(out)
    }

    pub fn config(&self) -> RemoteGatewayConfig {
        self.sync_from_disk_if_changed();
        match self.config.lock() {
            Ok(cfg) => cfg.clone(),
            Err(_) => {
                eprintln!("[remote_gateway] config lock poisoned; failing closed");
                RemoteGatewayConfig {
                    enabled: false,
                    ..RemoteGatewayConfig::default()
                }
            }
        }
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
        let Ok(mut cfg) = self.config.lock() else {
            eprintln!("[remote_gateway] config lock poisoned in update_toolkit");
            return;
        };
        cfg.enable_standard_toolkit = enable_standard;
        cfg.enable_maint_toolkit = enable_maint;
        if let Some(ref mut m) = cfg.modules {
            for mod_id in [MOD_CONSOLE, MOD_MEMORY, MOD_OFFICE] {
                if let Some(b) = m.builtins.get_mut(mod_id) {
                    b.enabled = enable_standard;
                }
            }
            if let Some(b) = m.builtins.get_mut(MOD_MAINT) {
                b.enabled = enable_maint;
            }
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        let Ok(mut cfg) = self.config.lock() else {
            eprintln!("[remote_gateway] config lock poisoned in set_enabled");
            return;
        };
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
        let Ok(mut list) = self.ephemeral_bearers.lock() else {
            eprintln!("[remote_gateway] ephemeral_bearers lock poisoned");
            return;
        };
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
            if !cfg.is_maint_active() || !self.has_valid_maint_identity() {
                return Err("未启用维护工具包或未配置有效维护者专用身份/凭据，拒绝签发维护令牌".into());
            }
        }
        let id = format!("bt_{}", random_token_hex(6));
        let raw_token = format!("ucm_{}", random_token_hex(32));
        let entry = BearerTokenEntry {
            id: id.clone(),
            label: label.into(),
            token_hash: sha256_hex(raw_token.as_bytes()),
            scopes: norm_scopes,
            allowed_modules: Vec::new(),
            created_at_ms: now_ms(),
            revoked_at_ms: None,
        };
        self.mutate_token_store(|store| {
            store.bearer_tokens.push(entry);
            Ok(((), true))
        })?;
        Ok((id, raw_token))
    }

    /// Revoke an existing static Bearer token by ID.
    pub fn revoke_bearer_token(&self, id: &str) -> Result<bool, String> {
        self.mutate_token_store(|store| {
            let mut found = false;
            for entry in &mut store.bearer_tokens {
                if entry.id == id && entry.revoked_at_ms.is_none() {
                    entry.revoked_at_ms = Some(now_ms());
                    found = true;
                }
            }
            Ok((found, found))
        })
    }

    /// Revoke all OAuth access & refresh tokens issued to a given `client_id`.
    pub fn revoke_oauth_client_tokens(&self, client_id: &str) -> Result<usize, String> {
        self.mutate_token_store(|store| {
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
            Ok((count, count > 0))
        })
    }

    /// Rotate an existing static Bearer token atomically under `TokenFileLock`:
    /// revokes the old token and mints a replacement with the same label & scopes.
    pub fn rotate_bearer_token(&self, id: &str) -> Result<(String, String), String> {
        let cfg = self.config();
        let maint_ready = self.has_valid_maint_identity();
        self.mutate_token_store(|store| {
            let Some(entry) = store.bearer_tokens.iter_mut().find(|e| e.id == id) else {
                return Err(format!("未找到令牌 `{id}`"));
            };
            let label = entry.label.clone();
            let scopes = if entry.scopes.is_empty() {
                default_standard_scopes()
            } else {
                entry.scopes.clone()
            };
            if scopes.iter().any(|s| s == SCOPE_MAINT) && (!cfg.is_maint_active() || !maint_ready)
            {
                return Err("未启用维护工具包或未配置有效维护者专用身份/凭据，拒绝轮换为维护令牌".into());
            }
            let allowed_modules = entry.allowed_modules.clone();
            entry.revoked_at_ms = Some(now_ms());
            let new_id = format!("bt_{}", random_token_hex(6));
            let raw_token = format!("ucm_{}", random_token_hex(32));
            store.bearer_tokens.push(BearerTokenEntry {
                id: new_id.clone(),
                label,
                token_hash: sha256_hex(raw_token.as_bytes()),
                scopes,
                allowed_modules,
                created_at_ms: now_ms(),
                revoked_at_ms: None,
            });
            Ok(((new_id, raw_token), true))
        })
    }

    pub fn list_bearer_tokens(&self) -> Vec<BearerTokenSummary> {
        self.sync_from_disk_if_changed();
        let Ok(store) = self.store.lock() else {
            eprintln!("[remote_gateway] store lock poisoned in list_bearer_tokens");
            return Vec::new();
        };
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
                allowed_modules: e.allowed_modules.clone(),
                created_at_ms: e.created_at_ms,
                revoked: e.revoked_at_ms.is_some(),
                revoked_at_ms: e.revoked_at_ms,
            })
            .collect()
    }

    pub fn audit_entries(&self) -> Vec<AuditEntry> {
        self.audit_log
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn record_audit(
        &self,
        method: &Method,
        path: &str,
        status: StatusCode,
        started: Instant,
        auth_result: &'static str,
    ) {
        let Ok(mut log) = self.audit_log.lock() else {
            eprintln!("[remote_gateway] audit_log lock poisoned");
            return;
        };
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
            let Ok(eph) = self.ephemeral_bearers.lock() else {
                eprintln!("[remote_gateway] ephemeral_bearers lock poisoned; denying auth");
                return None;
            };
            if let Some(entry) = eph.iter().find(|e| constant_time_eq(&e.token_hash, &hash)) {
                return Some(AuthContext::from_scopes("ephemeral", &entry.scopes));
            }
        }

        let Ok(store) = self.store.lock() else {
            eprintln!("[remote_gateway] store lock poisoned; denying auth");
            return None;
        };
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
            return Some(AuthContext::from_scopes_and_modules(
                format!("bearer:{}", entry.id),
                &scopes,
                &entry.allowed_modules,
            ));
        }

        if let Some(tok) = store.access_tokens.iter().find(|t| {
            !t.revoked && t.expires_at_ms > now && constant_time_eq(&t.token_hash, &hash)
        }) {
            let Some(client) = store
                .oauth_clients
                .iter()
                .find(|c| c.client_id == tok.client_id)
            else {
                return None;
            };
            return Some(AuthContext::from_scopes_and_modules(
                format!("oauth:{}", tok.client_id),
                &[tok.scope.clone()],
                client.allowed_modules.as_slice(),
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
        if !cfg.is_maint_active() || !self.has_valid_maint_identity() {
            return false;
        }
        // Fail closed: maintenance OAuth clients MUST be explicitly allowlisted.
        if cfg.allowed_maint_client_ids.is_empty() {
            return false;
        }
        cfg.allowed_maint_client_ids.iter().any(|id| id == client_id)
    }

    fn check_dcr_rate_limit(&self) -> bool {
        let now = Instant::now();
        let window = Duration::from_secs(DCR_WINDOW_SECS);
        let Ok(mut times) = self.dcr_timestamps.lock() else {
            eprintln!("[remote_gateway] dcr_timestamps lock poisoned; denying DCR");
            return false;
        };
        while let Some(&front) = times.front() {
            if now.duration_since(front) > window {
                times.pop_front();
            } else {
                break;
            }
        }
        if times.len() >= DCR_MAX_PER_WINDOW {
            return false;
        }
        times.push_back(now);
        true
    }

    fn unauthorized_response(&self, headers: &HeaderMap, message: &str) -> Response {
        let base = self.effective_base_url(Some(headers));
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

    async fn collect_authorized_tools(
        &self,
        auth: &AuthContext,
    ) -> Vec<(String, String, bool, Value)> {
        let cfg = self.config();
        if !cfg.enabled {
            return Vec::new();
        }
        let modules = cfg.effective_modules();
        let garden_ctx = crate::garden::scan_cached();
        let mut out: Vec<(String, String, bool, Value)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        if auth.allow_standard {
            let builtin_order: &[&str] = &[
                MOD_CONSOLE,
                MOD_MEMORY,
                MOD_OFFICE,
                MOD_GIT,
                MOD_MEDIA,
                MOD_GARDEN,
            ];
            for &mod_id in builtin_order {
                if mod_id == MOD_GARDEN && !garden_ctx.installed {
                    continue;
                }
                if !auth.is_module_allowed(mod_id) {
                    continue;
                }
                let Some(mcfg) = modules.builtin(mod_id) else {
                    continue;
                };
                if !mcfg.enabled {
                    continue;
                }
                let mod_name = builtin_module_display_name(mod_id).to_string();
                for name in &mcfg.enabled_tools {
                    if mod_id == MOD_MEMORY && !remote_memory_direct_tool(name) { continue; }
                    if seen.contains(name) {
                        continue;
                    }
                    if let Some(mut def) = resolve_builtin_tool_def(
                        &self.standard_server.agent_id,
                        &self.standard_server.layout.data_root,
                        name,
                        &garden_ctx,
                    ) {
                        if def.get("name").and_then(Value::as_str) == Some(name.as_str()) {
                            if mod_id == MOD_MEMORY { def=self.remote_memory_direct_def(name,def,&modules); }
                            if name == "office_call" {
                                // The folded catalog only shows the first 120 characters.
                                def["description"] = json!(format!(
                                    "办公室 v2：{} 远程省略 sessionId。发送填 roomId、body，回复另填 replyTo。read_message 按 msgId 读，read_wake 按 wakeId 读。用 schema 查参数。",
                                    crate::tools::OFFICE_REPLY_POLICY_DESC
                                ));
                                let props = &mut def["inputSchema"]["properties"];
                                props["tool"]["enum"] = json!(REMOTE_OFFICE_CALL_SUBTOOLS);
                                props["tool"]["description"] = json!("远程办公室子操作");
                                props["args"]["description"] = json!("send/reply: {roomId,body,mentions,replyPolicy,replyTo?,requestId?}；reply 必填 replyTo");
                            }
                            seen.insert(name.clone());
                            out.push((mod_id.to_string(), mod_name.clone(), mcfg.lazy, def));
                        }
                    }
                }
            }

            // Append enabled custom external module tools
            let ext_tools = self
                .external_manager
                .exposed_tools_with_meta(&modules.custom, auth.allowed_modules.as_ref())
                .await;
            for (mod_id, mod_name, lazy, def) in ext_tools {
                if let Some(name) = def.get("name").and_then(Value::as_str) {
                    if seen.insert(name.to_string()) {
                        out.push((mod_id, mod_name, lazy, def));
                    }
                }
            }
        }

        if cfg.is_maint_active()
            && modules.is_maint_enabled()
            && auth.allow_maint
            && self.has_valid_maint_identity()
        {
            let maint_lazy = modules.builtin(MOD_MAINT).map(|m| m.lazy).unwrap_or(false);
            let mod_name = builtin_module_display_name(MOD_MAINT).to_string();
            for def in maint_profile_tools_list(
                &self.maint_server.agent_id,
                &self.maint_server.layout.data_root,
                true,
            ) {
                if let Some(name) = def.get("name").and_then(Value::as_str) {
                    if modules.is_builtin_tool_enabled(MOD_MAINT, name)
                        && seen.insert(name.to_string())
                    {
                        out.push((MOD_MAINT.to_string(), mod_name.clone(), maint_lazy, def));
                    }
                }
            }
        }

        out
    }

    async fn remote_tools_list(&self, auth: &AuthContext) -> Vec<Value> {
        let all = self.collect_authorized_tools(auth).await;
        let mut out: Vec<Value> = Vec::new();
        let mut folded_counts: Vec<(String, String, usize)> = Vec::new();
        let mut folded_index: HashMap<String, usize> = HashMap::new();

        for (mod_id, mod_name, lazy, def) in all {
            if !lazy {
                out.push(def);
            } else if let Some(&idx) = folded_index.get(&mod_id) {
                folded_counts[idx].2 += 1;
            } else {
                folded_index.insert(mod_id.clone(), folded_counts.len());
                folded_counts.push((mod_id, mod_name, 1));
            }
        }

        if !folded_counts.is_empty() {
            out.push(hub_tools_def(&folded_counts));
        }

        out
    }

    /// Only the dedicated Gemini web standard gateway (actual Google OAuth
    /// principal, not API bearer, maintenance or local stdio) gets continuations.
    async fn bridge_gemini_images(&self, auth: &AuthContext, name: &str, mut response: Value) -> Value {
        use console_shared::gemini_bridge as bridge;
        if self.standard_agent_id() != "gemini" || !auth.allow_standard || auth.allow_maint {
            return response;
        }
        let Some(client_id) = auth.subject.strip_prefix("oauth:") else { return response };
        let google_client = match self.store.lock() {
            Ok(store) => store.oauth_clients.iter().any(|c|
                c.client_id == client_id && c.redirect_uris.iter().any(|uri|
                    reqwest::Url::parse(uri).ok().is_some_and(|u|
                        u.scheme()=="https" && u.host_str()==Some("oauth-redirect.googleusercontent.com")))),
            Err(_) => {
                eprintln!("[remote_gateway] store lock poisoned in bridge_gemini_images");
                return response;
            }
        };
        if !google_client { return response; }
        let Some(result)=response.get_mut("result") else { return response };
        if result.get("isError").and_then(Value::as_bool)==Some(true) { return response; }
        let Some(content)=result.get_mut("content").and_then(Value::as_array_mut) else { return response; };
        if !content.iter().any(|v|v["type"]=="image"){return response;}
        let mut images=Vec::new();
        // All original non-image blocks stay intact. No reading of arbitrary paths,
        // dereferencing URLs, or converting text into images.
        content.retain(|v|{
            if v["type"]!="image"{true}else{
                images.push(bridge::Attachment{
                    data:v["data"].as_str().unwrap_or_default().to_string(),
                    mime_type:v["mimeType"].as_str().unwrap_or_default().to_string(),
                });
                false
            }
        });
        let id=format!("image:{}",random_token_hex(12));
        let has_av = images.iter().any(|a| a.mime_type.starts_with("video/") || a.mime_type.starts_with("audio/"));
        let label = if has_av { "音视频片段" } else { "图片" };
        let prompt=format!("[UC 媒体续接 {id}] 这是刚才工具 {name} 返回的{label}。请结合上一轮文本继续原任务。");
        let runtime=bridge::read_runtime(&self.data_root);
        let status=if bridge::valid_images(&images) {
            if let Some(runtime)=runtime {
                let request_id=id.clone();
                tokio::task::spawn_blocking(move||bridge::request(&runtime,request_id,"image",prompt,images))
                    .await.unwrap_or(bridge::Outcome::Uncertain)
            }else{bridge::Outcome::Unavailable}
        }else{bridge::Outcome::Dropped};
        let text=match status {
            bridge::Outcome::Pending|bridge::Outcome::Sent=>format!("[UC 图片桥接 {id}] {label}已交给当前 Gemini Agent 的临时续接队列。请先结束本轮，等待下一轮原生附件；不要在未看到内容时猜测或重复调用。"),
            bridge::Outcome::Uncertain=>format!("[UC 图片桥接 {id}] 投递状态不确定，本轮不要依据该{label}操作；确认会话后按需重新捕获。"),
            _=>format!("[UC 图片桥接 {id}] 未投递（Gemini Agent 页面未打开、忙满或格式不支持）；临时数据不保留。需要时重新调用工具。"),
        };
        content.push(json!({"type":"text","text":text}));
        response
    }


    async fn dispatch_single_tool(
        &self,
        req_id: &Value,
        name: &str,
        arguments: Value,
        auth: &AuthContext,
    ) -> Option<Value> {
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

        let rpc_msg = json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "tools/call",
            "params": {
                "name": name,
                "arguments": arguments
            }
        });
        let modules = cfg.effective_modules();
        if cfg.is_maint_active()
            && modules.is_maint_enabled()
            && auth.allow_maint
            && self.has_valid_maint_identity()
            && is_allowed_maint_tool(name, true)
            && modules.is_builtin_tool_enabled(MOD_MAINT, name)
        {
            return self.maint_server.handle_rpc(&rpc_msg).await;
        }
        if auth.allow_standard {
            let garden_installed = crate::garden::scan_cached().installed;
            if let Some(mod_id) = modules.resolve_enabled_builtin_owner(name, garden_installed) {
                if !auth.is_module_allowed(mod_id) {
                    return Some(json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": {
                            "code": -32602,
                            "message": format!("当前凭据无权调用模块 `{mod_id}` 的工具：{name}")
                        }
                    }));
                }
                if mod_id == MOD_MEMORY && !remote_memory_direct_tool(name) { return Some(remote_memory_denied(req_id,name)); }
                if name == "memory_call" {
                    let sub = rpc_msg["params"]["arguments"]
                        .get("tool")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("");
                    if !self.remote_memory_allowed_subtools(&modules).contains(&sub) {
                        return Some(json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": {
                                "code": -32602,
                                "message": format!("远程标准工具包不允许 memory_call 子工具：{sub}")
                            }
                        }));
                    }
                    if sub=="schema" {return Some(self.remote_memory_schema_reply(req_id,&rpc_msg["params"]["arguments"],&modules));}
                } else if name == "office_call" {
                    let sub = rpc_msg["params"]["arguments"]
                        .get("tool")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("");
                    if !REMOTE_OFFICE_CALL_SUBTOOLS.contains(&sub) {
                        return Some(json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": {
                                "code": -32602,
                                "message": format!("远程标准工具包不允许 office_call 子工具：{sub}")
                            }
                        }));
                    }
                } else if matches!(name, "git_call" | "media_call" | "browser_control") {
                    // 远程网关的只读粗闸：browser_control 严格校验 action，git_call/media_call 严格校验 op；
                    // 若同时传了冲突的 op 与 action 则直接拒绝，防止绕过只读检查。
                    // 真正的成员×平台权限仍由 console-media 依据被认证成员身份裁决（网关不绕过）。
                    let args_obj = &rpc_msg["params"]["arguments"];
                    let op_arg = args_obj.get("op").and_then(Value::as_str).map(str::trim);
                    let action_arg = args_obj.get("action").and_then(Value::as_str).map(str::trim);
                    let op = if name == "browser_control" {
                        if let (Some(o), Some(a)) = (op_arg, action_arg) {
                            if !o.is_empty() && !a.is_empty() && o != a {
                                return Some(json!({
                                    "jsonrpc": "2.0",
                                    "id": req_id,
                                    "error": {
                                        "code": -32602,
                                        "message": "browser_control 的 op 与 action 参数冲突"
                                    }
                                }));
                            }
                        }
                        action_arg.unwrap_or("")
                    } else {
                        if let (Some(o), Some(a)) = (op_arg, action_arg) {
                            if !o.is_empty() && !a.is_empty() && o != a {
                                return Some(json!({
                                    "jsonrpc": "2.0",
                                    "id": req_id,
                                    "error": {
                                        "code": -32602,
                                        "message": format!("{name} 的 op 与 action 参数冲突")
                                    }
                                }));
                            }
                        }
                        op_arg.unwrap_or("")
                    };
                    if let Err(err_msg) = modules.check_builtin_op_allowed(mod_id, op) {
                        return Some(json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": {
                                "code": -32602,
                                "message": err_msg
                            }
                        }));
                    }
                }
                let out=self.standard_server.handle_rpc(&rpc_msg).await;
                return match out { Some(v)=>{ let v=if mod_id==MOD_MEMORY{annotate_remote_memory_read(name,&rpc_msg["params"]["arguments"],v)}else{v}; Some(self.bridge_gemini_images(auth,name,v).await) },None=>None };
            }

            let args_val = rpc_msg["params"]["arguments"].clone();
            match self
                .external_manager
                .call_tool(&modules.custom, name, args_val, auth.allowed_modules.as_ref())
                .await
            {
                Ok(Some(res)) => {
                    // All ordinary clients retain the exact external MCP result.
                    let response=json!({"jsonrpc":"2.0","id":req_id,"result":res});
                    return Some(self.bridge_gemini_images(auth,name,response).await);
                }
                Err(err_msg) => {
                    return Some(json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": {
                            "code": -32001,
                            "message": err_msg
                        }
                    }));
                }
                Ok(None) => {}
            }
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

    async fn handle_hub_tools_meta(
        &self,
        req_id: &Value,
        arguments: &Value,
        auth: &AuthContext,
    ) -> Value {
        let all = self.collect_authorized_tools(auth).await;
        let has_folded = all.iter().any(|(_, _, lazy, _)| *lazy);
        if !has_folded {
            return json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {
                    "code": -32602,
                    "message": "当前凭据没有已折叠的模块工具，无需调用 hub_tools"
                }
            });
        }

        let action = arguments
            .get("action")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("list");

        match action {
            "list" => {
                let mod_filter = arguments
                    .get("module")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty());
                let query_filter = arguments
                    .get("query")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty());

                let mut modules_map: Vec<(String, String, bool, usize)> = Vec::new();
                let mut mod_idx: HashMap<String, usize> = HashMap::new();
                let mut tools_list: Vec<Value> = Vec::new();

                for (mod_id, mod_name, lazy, def) in &all {
                    if let Some(&idx) = mod_idx.get(mod_id) {
                        modules_map[idx].3 += 1;
                    } else {
                        mod_idx.insert(mod_id.clone(), modules_map.len());
                        modules_map.push((mod_id.clone(), mod_name.clone(), *lazy, 1));
                    }

                    // By default list folded tools unless a specific module/query filter is given
                    if mod_filter.is_none() && query_filter.is_none() && !*lazy {
                        continue;
                    }
                    if let Some(ref mf) = mod_filter {
                        if !mod_id.to_ascii_lowercase().contains(mf)
                            && !mod_name.to_ascii_lowercase().contains(mf)
                        {
                            continue;
                        }
                    }
                    let tname = def.get("name").and_then(Value::as_str).unwrap_or("");
                    let tdesc = def.get("description").and_then(Value::as_str).unwrap_or("");
                    if let Some(ref qf) = query_filter {
                        if !tname.to_ascii_lowercase().contains(qf)
                            && !tdesc.to_ascii_lowercase().contains(qf)
                        {
                            continue;
                        }
                    }
                    let brief: String = tdesc.chars().take(120).collect();
                    tools_list.push(json!({
                        "module": mod_id,
                        "name": tname,
                        "summary": brief,
                        "folded": lazy,
                    }));
                }

                let payload = json!({
                    "modules": modules_map
                        .into_iter()
                        .map(|(id, name, folded, count)| json!({ "id": id, "name": name, "folded": folded, "count": count }))
                        .collect::<Vec<_>>(),
                    "tools": tools_list,
                });
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{ "type": "text", "text": serde_json::to_string_pretty(&payload).unwrap_or_default() }]
                    }
                })
            }
            "schema" => {
                let target = arguments
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if target.is_empty() {
                    return json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": { "code": -32602, "message": "action=schema 必须提供工具 name" }
                    });
                }
                if let Some((mod_id, _, _, def)) = all
                    .iter()
                    .find(|(_, _, _, d)| d.get("name").and_then(Value::as_str) == Some(target))
                {
                    let payload = json!({ "module": mod_id, "tool": def });
                    json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [{ "type": "text", "text": serde_json::to_string_pretty(&payload).unwrap_or_default() }]
                        }
                    })
                } else {
                    json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": { "code": -32602, "message": format!("未找到或无权查看工具 schema：{target}") }
                    })
                }
            }
            "call" => {
                let target = arguments
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if target.is_empty() || target == HUB_TOOLS_NAME {
                    return json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": { "code": -32602, "message": "action=call 必须提供合法的目标工具 name" }
                    });
                }
                let call_args = arguments
                    .get("args")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                self.dispatch_single_tool(req_id, target, call_args, auth)
                    .await
                    .unwrap_or_else(|| json!({ "jsonrpc": "2.0", "id": req_id, "result": {} }))
            }
            other => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": { "code": -32602, "message": format!("不支持的 hub_tools action：{other}") }
            }),
        }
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
                let args_val = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                if name == HUB_TOOLS_NAME {
                    return Some(self.handle_hub_tools_meta(&req_id, &args_val, auth).await);
                }
                self.dispatch_single_tool(&req_id, name, args_val, auth).await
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
        .route("/_admin/modules/status", get(handle_admin_modules_status))
        .route("/_admin/modules/reload", post(handle_admin_modules_reload))
        .route("/_admin/modules/probe", post(handle_admin_modules_probe))
        .fallback(handle_not_found)
        .with_state(state)
}

fn check_admin_token(state: &RemoteGatewayState, headers: &HeaderMap) -> bool {
    let Some(expected) = state.admin_token.as_deref() else {
        return false;
    };
    let presented = headers
        .get("x-uc-admin-token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    !presented.is_empty() && constant_time_eq(presented, expected)
}

async fn build_admin_modules_snapshot(state: &RemoteGatewayState) -> Value {
    let cfg = state.config();
    let modules = cfg.effective_modules();
    let builtin_catalog = builtin_module_catalog(&state.data_root);
    let ordered_ids: Vec<String> = modules.custom.iter().map(|c| c.id.clone()).collect();
    let external_statuses = state.external_manager.statuses(&ordered_ids).await;
    let std_all = state
        .collect_authorized_tools(&AuthContext::standard_only("admin-preview"))
        .await;
    let resident_tools_count = std_all.iter().filter(|(_, _, lazy, _)| !*lazy).count();
    let folded_tools_count = std_all.iter().filter(|(_, _, lazy, _)| *lazy).count();
    let maint_tools_count = if modules.is_maint_enabled() && state.has_valid_maint_identity() {
        modules
            .builtin(MOD_MAINT)
            .map(|b| b.enabled_tools.len())
            .unwrap_or(0)
    } else {
        0
    };
    json!({
        "ok": true,
        "enabled": cfg.enabled,
        "maintAuthReady": state.has_valid_maint_identity(),
        "builtinCatalog": builtin_catalog,
        "modules": modules,
        "externalStatuses": external_statuses,
        "standardToolsCount": std_all.len(),
        "residentToolsCount": resident_tools_count,
        "foldedToolsCount": folded_tools_count,
        "maintToolsCount": maint_tools_count,
    })
}

async fn handle_admin_modules_status(
    State(state): State<RemoteGatewayState>,
    headers: HeaderMap,
) -> Response {
    if !check_admin_token(&state, &headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "forbidden" })),
        )
            .into_response();
    }
    Json(build_admin_modules_snapshot(&state).await).into_response()
}

async fn handle_admin_modules_reload(
    State(state): State<RemoteGatewayState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !check_admin_token(&state, &headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "forbidden" })),
        )
            .into_response();
    }
    let force = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v.get("force").and_then(Value::as_bool))
        .unwrap_or(false);
    state.sync_from_disk_if_changed();
    state.sync_external_modules(force).await;
    Json(build_admin_modules_snapshot(&state).await).into_response()
}

async fn handle_admin_modules_probe(
    State(state): State<RemoteGatewayState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !check_admin_token(&state, &headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "forbidden" })),
        )
            .into_response();
    }
    let cfg: CustomModuleConfig = match serde_json::from_slice(&body) {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": format!("模块配置 JSON 无效：{e}") })),
            )
                .into_response();
        }
    };
    let res = state.external_manager.probe_module(&cfg).await;
    Json(res).into_response()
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
    Json(json!({
        "ok": true,
        "service": "console-mcp-gateway",
        "enabled": cfg.enabled,
    }))
}

async fn handle_protected_resource_metadata(
    State(state): State<RemoteGatewayState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let cfg = state.config();
    let base = state.effective_base_url(Some(&headers));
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
    let base = state.effective_base_url(Some(&headers));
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
    if !state.check_dcr_rate_limit() {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "rate_limited", "error_description": "客户端注册过于频繁，请稍后重试" })),
        )
            .into_response();
    }
    if req.redirect_uris.is_empty() || !req.redirect_uris.iter().all(|u| is_valid_redirect_uri(u)) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "invalid_redirect_uri",
                "error_description": "redirect_uris 必须是非空数组且仅允许合法 https 或 localhost/127.0.0.1 URL（禁止片段、凭据或路径穿越）"
            })),
        )
            .into_response();
    }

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
        allowed_modules: Vec::new(),
        created_at_ms,
    };
    let reg_res = state.mutate_token_store(|store| {
        if store.oauth_clients.len() >= MAX_OAUTH_CLIENTS {
            return Ok((false, false));
        }
        store.oauth_clients.push(client);
        Ok((true, true))
    });
    match reg_res {
        Ok(false) => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({
                    "error": "too_many_clients",
                    "error_description": "已注册 OAuth 客户端数量达到上限，请先清理旧客户端"
                })),
            )
                .into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "server_error", "error_description": e })),
            )
                .into_response();
        }
        Ok(true) => {}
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
        let Ok(store) = state.store.lock() else {
            return (StatusCode::INTERNAL_SERVER_ERROR, "internal lock poisoned").into_response();
        };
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

    if requested_standard && !cfg.is_standard_active() && !requested_maint {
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
        let Ok(mut pending) = state.pending_consents.lock() else {
            return (StatusCode::INTERNAL_SERVER_ERROR, "internal lock poisoned").into_response();
        };
        let now = now_ms();
        pending.retain(|_, v| v.expires_at_ms > now);
        if pending.len() >= MAX_PENDING_CONSENTS {
            if let Some(oldest_key) = pending
                .iter()
                .min_by_key(|(_, v)| v.expires_at_ms)
                .map(|(k, _)| k.clone())
            {
                pending.remove(&oldest_key);
            }
        }
        pending.insert(
            nonce.clone(),
            ConsentPending {
                client_id: client.client_id.clone(),
                redirect_uri: q.redirect_uri,
                state: q.state,
                requested_standard: requested_standard && cfg.is_standard_active(),
                requested_maint,
                code_challenge: q.code_challenge.trim().to_string(),
                expires_at_ms: now + AUTH_CODE_TTL_MS,
                failed_attempts: 0,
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
<style>body{{font-family:system-ui,sans-serif;max-width:480px;margin:60px auto;padding:24px;border:1px solid #e2e8f0;border-radius:12px}}button{{padding:8px 16px;margin-right:8px;cursor:pointer}}input[type=password]{{width:100%;box-sizing:border-box;padding:8px 10px;margin:8px 0 14px;border:1px solid #cbd5e1;border-radius:6px}}</style>
</head>
<body>
  <h2>授权连接 UC 远程 MCP</h2>
  <p>客户端：<strong>{safe_name}</strong></p>
  <p>请求权限：<code>{safe_scope}</code></p>
  <form method="post" action="/oauth/authorize/decision">
    <input type="hidden" name="nonce" value="{safe_nonce}" />
    <label for="owner_code">本机审批码（查看本机 <code>remote-mcp/owner-consent.key</code>）：</label>
    <input id="owner_code" type="password" name="owner_code" autocomplete="off" required />
    {maint_checkbox}
    <button type="submit" name="decision" value="approve">允许连接</button>
    <button type="submit" name="decision" value="deny">拒绝</button>
  </form>
</body>
</html>"#
    );
    let mut resp = Html(html).into_response();
    resp.headers_mut().insert(
        header::HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static("DENY"),
    );
    // Omit `form-action` intentionally: Chromium enforces `form-action` across the ENTIRE
    // post-redirect chain (e.g. oauth-redirect.googleusercontent.com -> gemini.google.com),
    // which blocks legitimate OAuth 2.1 multi-hop callbacks. `default-src 'none'` +
    // `frame-ancestors 'none'` + `X-Frame-Options: DENY` still prevent XSS and clickjacking.
    resp.headers_mut().insert(
        header::HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'"),
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    resp
}

async fn handle_oauth_authorize_decision(
    State(state): State<RemoteGatewayState>,
    body: Bytes,
) -> Response {
    let params = parse_kv_body(&body);
    let nonce = params.get("nonce").map(String::as_str).unwrap_or("");
    let decision = params.get("decision").map(String::as_str).unwrap_or("deny");
    let owner_code = params.get("owner_code").map(String::as_str).unwrap_or("").trim();
    let approve_maint = params
        .get("approve_maint")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes"))
        .unwrap_or(false);

    let pending = {
        let Ok(mut map) = state.pending_consents.lock() else {
            return (StatusCode::INTERNAL_SERVER_ERROR, "internal lock poisoned").into_response();
        };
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

    // H1: Require local owner approval code so remote visitors over Funnel cannot self-approve.
    // Allow a small bounded number of retries per nonce for typos, then invalidate the nonce.
    let mut entry = entry;
    if owner_code.is_empty() || !constant_time_eq(owner_code, state.owner_consent_code()) {
        entry.failed_attempts = entry.failed_attempts.saturating_add(1);
        if entry.failed_attempts >= MAX_CONSENT_CODE_ATTEMPTS {
            return (
                StatusCode::FORBIDDEN,
                "owner_approval_required: too many invalid attempts; consent nonce invalidated",
            )
                .into_response();
        }
        let Ok(mut map) = state.pending_consents.lock() else {
            return (StatusCode::INTERNAL_SERVER_ERROR, "internal lock poisoned").into_response();
        };
        map.insert(nonce.to_string(), entry);
        return (
            StatusCode::FORBIDDEN,
            "owner_approval_required: invalid or missing local owner consent code",
        )
            .into_response();
    }

    if !state.config().enabled {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "gateway_disabled: remote MCP gateway is currently disabled",
        )
            .into_response();
    }
    if !state.is_client_allowed(&entry.client_id) {
        let mut loc = format!("{}{sep}error=access_denied", entry.redirect_uri);
        if !entry.state.is_empty() {
            loc.push_str(&format!("&state={}", urlencoding::encode(&entry.state)));
        }
        return Redirect::to(&loc).into_response();
    }

    let cfg = state.config();
    let mut granted = Vec::new();
    if entry.requested_standard && cfg.is_standard_active() {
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
        let Ok(mut codes) = state.auth_codes.lock() else {
            return (StatusCode::INTERNAL_SERVER_ERROR, "internal lock poisoned").into_response();
        };
        let now = now_ms();
        codes.retain(|_, v| v.expires_at_ms > now);
        if codes.len() >= MAX_AUTH_CODES {
            if let Some(oldest_key) = codes
                .iter()
                .min_by_key(|(_, v)| v.expires_at_ms)
                .map(|(k, _)| k.clone())
            {
                codes.remove(&oldest_key);
            }
        }
        codes.insert(
            code.clone(),
            AuthCodeEntry {
                client_id: entry.client_id,
                redirect_uri: entry.redirect_uri.clone(),
                scope: granted_scope,
                code_challenge: entry.code_challenge,
                expires_at_ms: now + AUTH_CODE_TTL_MS,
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

fn extract_basic_auth_client_id(headers: &HeaderMap) -> Option<String> {
    let raw = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())?;
    let b64 = raw
        .strip_prefix("Basic ")
        .or_else(|| raw.strip_prefix("basic "))?
        .trim();
    use base64::engine::general_purpose::STANDARD;
    let decoded = STANDARD.decode(b64).ok()?;
    let text = String::from_utf8(decoded).ok()?;
    let (cid_enc, _) = text.split_once(':')?;
    let cid = urlencoding::decode(cid_enc)
        .map(|c| c.into_owned())
        .unwrap_or_else(|_| cid_enc.to_string());
    let trimmed = cid.trim().to_string();
    if trimmed.is_empty() { None } else { Some(trimmed) }
}

async fn handle_oauth_token(
    State(state): State<RemoteGatewayState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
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
    let header_client_id = extract_basic_auth_client_id(&headers);

    match grant_type {
        "authorization_code" => {
            let code = params.get("code").map(String::as_str).unwrap_or("");
            let redirect_uri = params.get("redirect_uri").map(String::as_str).unwrap_or("");
            let body_client_id = params.get("client_id").map(String::as_str).unwrap_or("").trim();
            let client_id = if !body_client_id.is_empty() {
                body_client_id.to_string()
            } else {
                header_client_id.unwrap_or_default()
            };
            let code_verifier = params.get("code_verifier").map(String::as_str).unwrap_or("");

            if client_id.is_empty() {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid_request", "error_description": "缺少 client_id" })),
                )
                    .into_response();
            }

            let auth_entry = {
                let Ok(mut codes) = state.auth_codes.lock() else {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "error": "server_error", "error_description": "内部锁状态异常" })),
                    )
                        .into_response();
                };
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
                || entry.client_id != client_id
                || !verify_pkce_s256(code_verifier, &entry.code_challenge)
            {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid_grant", "error_description": "授权码校验、client_id 或 PKCE S256 验证失败" })),
                )
                    .into_response();
            }

            let cfg = state.config();
            if !cfg.enabled {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "error": "gateway_disabled", "error_description": "远程 MCP 网关当前已关闭" })),
                )
                    .into_response();
            }
            if !state.is_client_allowed(&entry.client_id) {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({ "error": "access_denied", "error_description": "客户端不在允许列表中" })),
                )
                    .into_response();
            }
            let granted_scopes = normalize_scopes(&[entry.scope.clone()]);
            let wants_maint = granted_scopes.iter().any(|s| s == SCOPE_MAINT);
            let wants_std = granted_scopes.iter().any(|s| s == SCOPE_STANDARD);
            if wants_maint && !state.is_maint_client_allowed(&entry.client_id) {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({ "error": "access_denied", "error_description": "维护权限已关闭或当前客户端不再具备维护白名单资格" })),
                )
                    .into_response();
            }
            if wants_std && !wants_maint && !cfg.is_standard_active() {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({ "error": "access_denied", "error_description": "标准工具包已关闭" })),
                )
                    .into_response();
            }

            let access_token = format!("uc_at_{}", random_token_hex(32));
            let refresh_token = format!("uc_rt_{}", random_token_hex(32));
            let at_hash = sha256_hex(access_token.as_bytes());
            let rt_hash = sha256_hex(refresh_token.as_bytes());
            let scope_out = granted_scopes.join(" ");
            let cid = entry.client_id;
            match state.mutate_token_store(|store| {
                if !store.oauth_clients.iter().any(|c| c.client_id == cid) {
                    return Ok((false, false));
                }
                store.access_tokens.push(IssuedToken {
                    token_hash: at_hash,
                    client_id: cid.clone(),
                    scope: scope_out.clone(),
                    expires_at_ms: now + ACCESS_TOKEN_TTL_MS,
                    revoked: false,
                });
                store.refresh_tokens.push(IssuedToken {
                    token_hash: rt_hash,
                    client_id: cid,
                    scope: scope_out.clone(),
                    expires_at_ms: now + REFRESH_TOKEN_TTL_MS,
                    revoked: false,
                });
                Ok((true, true))
            }) {
                Ok(true) => {}
                Ok(false) => {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(json!({ "error": "access_denied", "error_description": "客户端已被移除" })),
                    )
                        .into_response();
                }
                Err(e) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "error": "server_error", "error_description": e })),
                    )
                        .into_response();
                }
            }

            let mut resp = Json(json!({
                "access_token": access_token,
                "token_type": "Bearer",
                "expires_in": ACCESS_TOKEN_TTL_MS / 1000,
                "refresh_token": refresh_token,
                "scope": scope_out,
            }))
            .into_response();
            resp.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            resp.headers_mut()
                .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
            resp
        }
        "refresh_token" => {
            let rt = params.get("refresh_token").map(String::as_str).unwrap_or("");
            let body_client_id = params.get("client_id").map(String::as_str).unwrap_or("").trim();
            let client_id = if !body_client_id.is_empty() {
                body_client_id.to_string()
            } else {
                header_client_id.unwrap_or_default()
            };
            let requested_scope = params.get("scope").map(String::as_str).unwrap_or("");
            if rt.is_empty() || client_id.is_empty() {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid_request", "error_description": "refresh_token 与 client_id 均不可为空" })),
                )
                    .into_response();
            }
            let rt_hash = sha256_hex(rt.as_bytes());

            enum RefreshOutcome {
                Issued(String, String, String),
                InvalidGrant(&'static str),
                InvalidScope(&'static str),
                AccessDenied(&'static str),
            }

            let cfg = state.config();
            let outcome = state.mutate_token_store(|store| {
                let Some(idx) = store
                    .refresh_tokens
                    .iter()
                    .position(|t| constant_time_eq(&t.token_hash, &rt_hash))
                else {
                    return Ok((RefreshOutcome::InvalidGrant("refresh_token 无效或已过期"), false));
                };

                // Detect reuse of an already-revoked refresh token and revoke all tokens for that client.
                if store.refresh_tokens[idx].revoked {
                    let compromised_cid = store.refresh_tokens[idx].client_id.clone();
                    for t in &mut store.access_tokens {
                        if t.client_id == compromised_cid {
                            t.revoked = true;
                        }
                    }
                    for t in &mut store.refresh_tokens {
                        if t.client_id == compromised_cid {
                            t.revoked = true;
                        }
                    }
                    return Ok((
                        RefreshOutcome::InvalidGrant("检测到 refresh_token 重复使用，已吊销该客户端全部令牌"),
                        true,
                    ));
                }

                if store.refresh_tokens[idx].expires_at_ms <= now
                    || store.refresh_tokens[idx].client_id != client_id
                {
                    return Ok((RefreshOutcome::InvalidGrant("refresh_token 无效、已过期或 client_id 不匹配"), false));
                }

                let cid = store.refresh_tokens[idx].client_id.clone();
                // Re-verify client registration & allowlist on every refresh.
                if !store.oauth_clients.iter().any(|c| c.client_id == cid)
                    || !state.is_client_allowed(&cid)
                {
                    return Ok((
                        RefreshOutcome::AccessDenied("客户端已被移除或不在允许列表中"),
                        false,
                    ));
                }

                let orig_scopes = normalize_scopes(&[store.refresh_tokens[idx].scope.clone()]);
                let next_scopes = if requested_scope.trim().is_empty() {
                    orig_scopes.clone()
                } else {
                    let req = normalize_scopes(&[requested_scope.to_string()]);
                    if req.is_empty() || req.iter().any(|s| !orig_scopes.contains(s)) {
                        return Ok((
                            RefreshOutcome::InvalidScope("刷新令牌不可超出原授权范围"),
                            false,
                        ));
                    }
                    req
                };

                let wants_maint = next_scopes.iter().any(|s| s == SCOPE_MAINT);
                let wants_std = next_scopes.iter().any(|s| s == SCOPE_STANDARD);
                if wants_maint && !state.is_maint_client_allowed(&cid) {
                    return Ok((
                        RefreshOutcome::AccessDenied("维护权限已关闭或当前客户端不再具备维护白名单资格"),
                        false,
                    ));
                }
                if wants_std && !wants_maint && !cfg.is_standard_active() {
                    return Ok((
                        RefreshOutcome::AccessDenied("标准工具包已关闭"),
                        false,
                    ));
                }

                store.refresh_tokens[idx].revoked = true;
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
                Ok((RefreshOutcome::Issued(new_at, new_rt, scope), true))
            });

            let (new_at, new_rt, scope) = match outcome {
                Ok(RefreshOutcome::Issued(a, r, s)) => (a, r, s),
                Ok(RefreshOutcome::InvalidGrant(msg)) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": "invalid_grant", "error_description": msg })),
                    )
                        .into_response();
                }
                Ok(RefreshOutcome::InvalidScope(msg)) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": "invalid_scope", "error_description": msg })),
                    )
                        .into_response();
                }
                Ok(RefreshOutcome::AccessDenied(msg)) => {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(json!({ "error": "access_denied", "error_description": msg })),
                    )
                        .into_response();
                }
                Err(e) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "error": "server_error", "error_description": e })),
                    )
                        .into_response();
                }
            };

            let mut resp = Json(json!({
                "access_token": new_at,
                "token_type": "Bearer",
                "expires_in": ACCESS_TOKEN_TTL_MS / 1000,
                "refresh_token": new_rt,
                "scope": scope,
            }))
            .into_response();
            resp.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            resp.headers_mut()
                .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
            resp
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

    const MAX_BATCH_SIZE: usize = 64;
    if let Some(batch) = msg.as_array() {
        if batch.len() > MAX_BATCH_SIZE {
            state.record_audit(&Method::POST, "/mcp", StatusCode::BAD_REQUEST, started, "passed");
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32600, "message": format!("批处理请求数超过上限（最多 {MAX_BATCH_SIZE}）") } })),
            )
                .into_response();
        }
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
    if trimmed.is_empty()
        || trimmed.len() > 2048
        || trimmed.contains('#')
        || trimmed.contains('\\')
        || trimmed.bytes().any(|b| b.is_ascii_control() || b == b' ')
    {
        return false;
    }
    let (is_https, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r)
    } else {
        return false;
    };
    let authority_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let path_and_query = &rest[authority_end..];
    if authority.is_empty() || authority.contains('@') || !is_safe_host_header(authority) {
        return false;
    }
    let host_only = authority.split(':').next().unwrap_or("");
    if !is_https && host_only != "127.0.0.1" && host_only != "localhost" {
        return false;
    }
    let path_only = path_and_query.split('?').next().unwrap_or("");
    if path_only.split('/').any(|seg| seg == "..") {
        return false;
    }
    true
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
    #[cfg(target_os = "windows")]
    {
        restrict_windows_dacl_owner_only(path);
    }
    let _ = path;
}

/// Apply a protected Windows DACL (`D:P(A;;FA;;;<current_user_sid>)(A;;FA;;;SY)`) to sensitive
/// credential files so other local users on the host cannot read `tokens.json` / `owner-consent.key`.
#[cfg(target_os = "windows")]
fn restrict_windows_dacl_owner_only(path: &Path) {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_USER_CLASS: u32 = 1;
    const SDDL_REVISION_1: u32 = 1;
    const SE_FILE_OBJECT: u32 = 1;
    const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
    const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;

    #[repr(C)]
    struct SidAndAttributes {
        sid: *mut c_void,
        attributes: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn CloseHandle(h: isize) -> i32;
        fn LocalFree(h: *mut c_void) -> *mut c_void;
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(proc_h: isize, access: u32, token: *mut isize) -> i32;
        fn GetTokenInformation(
            token: isize,
            class: u32,
            info: *mut c_void,
            len: u32,
            ret_len: *mut u32,
        ) -> i32;
        fn ConvertSidToStringSidW(sid: *mut c_void, out_str: *mut *mut u16) -> i32;
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl: *const u16,
            rev: u32,
            sd: *mut *mut c_void,
            sd_size: *mut u32,
        ) -> i32;
        fn GetSecurityDescriptorDacl(
            sd: *mut c_void,
            dacl_present: *mut i32,
            dacl: *mut *mut c_void,
            dacl_defaulted: *mut i32,
        ) -> i32;
        fn SetNamedSecurityInfoW(
            obj_name: *mut u16,
            obj_type: u32,
            sec_info: u32,
            owner: *mut c_void,
            group: *mut c_void,
            dacl: *mut c_void,
            sacl: *mut c_void,
        ) -> u32;
    }

    unsafe {
        let mut token: isize = 0;
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return;
        }
        let mut needed: u32 = 0;
        let _ = GetTokenInformation(token, TOKEN_USER_CLASS, std::ptr::null_mut(), 0, &mut needed);
        if needed == 0 {
            let _ = CloseHandle(token);
            return;
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = GetTokenInformation(
            token,
            TOKEN_USER_CLASS,
            buf.as_mut_ptr().cast(),
            needed,
            &mut needed,
        );
        let _ = CloseHandle(token);
        if ok == 0 || (needed as usize) < std::mem::size_of::<SidAndAttributes>() || buf.len() < std::mem::size_of::<SidAndAttributes>() {
            return;
        }
        let user_sid = std::ptr::read_unaligned(buf.as_ptr() as *const SidAndAttributes).sid;
        if user_sid.is_null() {
            return;
        }
        let mut sid_wptr: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(user_sid, &mut sid_wptr) == 0 || sid_wptr.is_null() {
            return;
        }
        let mut sid_len = 0usize;
        while *sid_wptr.add(sid_len) != 0 {
            sid_len += 1;
        }
        let sid_str = String::from_utf16_lossy(std::slice::from_raw_parts(sid_wptr, sid_len));
        let _ = LocalFree(sid_wptr.cast());

        let sddl = format!("D:P(A;;FA;;;{sid_str})(A;;FA;;;SY)");
        let sddl_w: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
        let mut sd: *mut c_void = std::ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl_w.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            std::ptr::null_mut(),
        ) == 0
            || sd.is_null()
        {
            return;
        }
        let mut dacl_present: i32 = 0;
        let mut dacl: *mut c_void = std::ptr::null_mut();
        let mut dacl_defaulted: i32 = 0;
        if GetSecurityDescriptorDacl(sd, &mut dacl_present, &mut dacl, &mut dacl_defaulted) != 0
            && dacl_present != 0
            && !dacl.is_null()
        {
            let mut path_w: Vec<u16> = path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let _ = SetNamedSecurityInfoW(
                path_w.as_mut_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null_mut(),
            );
        }
        let _ = LocalFree(sd);
    }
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

include!("remote_memory_catalog.inc.rs");
