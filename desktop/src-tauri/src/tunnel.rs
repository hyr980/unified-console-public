//! UC Tunnel (`uc-tsnet`) & Remote MCP Gateway (`console-mcp --http`) supervision.
//!
//! - Spawns and supervises `uc-tsnet[.exe]` bound strictly to localhost with a random Bearer token.
//! - Passes `--state-dir <dataRoot>/tsnet-state` and `--blocked-ports <control>,<office>,<memory>`.
//! - Exposes localhost control-API proxy commands and safe `<dataRoot>/remote-mcp/` config/token management.
//! - Cleanly shuts down managed child processes on window close / app quit.

use crate::{resolve_local_service_bin, BackendState, InstanceConfig};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const DEFAULT_REMOTE_MCP_PORT: u16 = 19399;
const DEFAULT_TSNET_READY_TIMEOUT: Duration = Duration::from_secs(6);

struct TsnetProcess {
    child: Child,
    control_addr: String,
    control_token: String,
}

impl TsnetProcess {
    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.control_addr)
    }

    fn stop_blocking(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct RemoteMcpProcess {
    child: Child,
    bind_addr: String,
    exe_path: String,
    started_at_ms: i64,
}

impl RemoteMcpProcess {
    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn stop_blocking(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct TunnelState {
    tsnet: Mutex<Option<TsnetProcess>>,
    remote_mcp: Mutex<Option<RemoteMcpProcess>>,
    lifecycle_lock: tokio::sync::Mutex<()>,
}

impl TunnelState {
    pub fn new() -> Self {
        Self {
            tsnet: Mutex::new(None),
            remote_mcp: Mutex::new(None),
            lifecycle_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Graceful async shutdown for `win_quit`.
    pub async fn stop_all(&self, client: &reqwest::Client) {
        let tsnet_info = {
            let guard = self.tsnet.lock().ok();
            guard
                .as_ref()
                .and_then(|g| g.as_ref())
                .map(|p| (p.base_url(), p.control_token.clone()))
        };
        if let Some((base, token)) = tsnet_info {
            let _ = client
                .post(format!("{base}/v1/shutdown"))
                .bearer_auth(token)
                .timeout(Duration::from_millis(800))
                .send()
                .await;
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
        self.stop_all_blocking();
    }

    /// Non-blocking shutdown trigger for UI-thread `CloseRequested`.
    pub fn signal_stop_detached(&self) {
        let tsnet = self.tsnet.lock().ok().and_then(|mut g| g.take());
        let remote = self.remote_mcp.lock().ok().and_then(|mut g| g.take());
        if tsnet.is_none() && remote.is_none() {
            return;
        }
        std::thread::spawn(move || {
            if let Some(mut p) = tsnet {
                p.stop_blocking();
            }
            if let Some(mut r) = remote {
                r.stop_blocking();
            }
        });
    }

    fn stop_all_blocking(&self) {
        if let Ok(mut g) = self.tsnet.lock() {
            if let Some(mut p) = g.take() {
                p.stop_blocking();
            }
        }
        if let Ok(mut g) = self.remote_mcp.lock() {
            if let Some(mut r) = g.take() {
                r.stop_blocking();
            }
        }
    }
}

impl Drop for TunnelState {
    fn drop(&mut self) {
        self.stop_all_blocking();
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Cryptographically strong random hex string using OS CSPRNG (zero extra crates).
fn random_hex(num_bytes: usize) -> String {
    let mut buf = vec![0u8; num_bytes];
    if !fill_os_random(&mut buf) {
        // Fallback only if OS CSPRNG fails unexpectedly.
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};
        for (i, chunk) in buf.chunks_mut(8).enumerate() {
            let mut h = RandomState::new().build_hasher();
            h.write_usize(i);
            h.write_u32(std::process::id());
            h.write_i64(now_ms());
            let bytes = h.finish().to_le_bytes();
            let n = chunk.len();
            chunk.copy_from_slice(&bytes[..n]);
        }
    }
    let mut out = String::with_capacity(num_bytes * 2);
    for b in buf {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

#[cfg(target_os = "windows")]
fn fill_os_random(buf: &mut [u8]) -> bool {
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
    #[link(name = "bcrypt")]
    extern "system" {
        fn BCryptGenRandom(
            h_algorithm: *mut std::ffi::c_void,
            pb_buffer: *mut u8,
            cb_buffer: u32,
            dw_flags: u32,
        ) -> i32;
    }
    let Ok(len) = u32::try_from(buf.len()) else {
        return false;
    };
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            buf.as_mut_ptr(),
            len,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    status == 0
}

#[cfg(not(target_os = "windows"))]
fn fill_os_random(buf: &mut [u8]) -> bool {
    use std::io::Read;
    let Ok(mut f) = fs::File::open("/dev/urandom") else {
        return false;
    };
    f.read_exact(buf).is_ok()
}

/// Pure-Rust SHA-256 lowercase hex digest (matches `console-mcp::remote_gateway::sha256_hex`).
fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut padded = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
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
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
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
    let mut out = String::with_capacity(64);
    for word in h {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

fn resolve_tsnet_bin(workspace_root: &Path) -> (PathBuf, bool) {
    let exe_name = if cfg!(windows) {
        "uc-tsnet.exe"
    } else {
        "uc-tsnet"
    };
    if let Ok(explicit) = std::env::var("UC_TSNET_BIN") {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return (p, true);
        }
    }
    if let Ok(cur) = std::env::current_exe() {
        if let Some(dir) = cur.parent() {
            for rel in [
                PathBuf::from(exe_name),
                PathBuf::from("bin").join(exe_name),
                PathBuf::from("resources").join("bin").join(exe_name),
                PathBuf::from("resources").join(exe_name),
            ] {
                let candidate = dir.join(rel);
                if candidate.is_file() {
                    return (candidate, true);
                }
            }
        }
    }
    let dev_candidate = workspace_root.join("tools").join("uc-tsnet").join(exe_name);
    if dev_candidate.is_file() {
        return (dev_candidate, true);
    }
    let bin_candidate = workspace_root
        .join("desktop")
        .join("src-tauri")
        .join("bin")
        .join(exe_name);
    if bin_candidate.is_file() {
        return (bin_candidate, true);
    }
    (dev_candidate, false)
}

fn blocked_ports_for(cfg: &InstanceConfig) -> Vec<u16> {
    let mut ports = vec![cfg.control_port, cfg.office_port, cfg.memory_port];
    ports.sort_unstable();
    ports.dedup();
    ports
}

fn spawn_tsnet_daemon(
    workspace_root: &Path,
    cfg: &InstanceConfig,
    hostname: Option<&str>,
) -> Result<TsnetProcess, String> {
    let (exe_path, found) = resolve_tsnet_bin(workspace_root);
    if !found {
        return Err(format!(
            "找不到 uc-tsnet 可执行文件（期望位置：{}）",
            exe_path.display()
        ));
    }

    let state_dir = PathBuf::from(&cfg.data_root).join("tsnet-state");
    fs::create_dir_all(&state_dir)
        .map_err(|e| format!("无法创建 tsnet-state 目录（{}）：{e}", state_dir.display()))?;

    let blocked = blocked_ports_for(cfg);
    let blocked_arg = blocked
        .iter()
        .map(|p| p.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let token = random_hex(32);

    let mut cmd = Command::new(&exe_path);
    cmd.arg("--state-dir")
        .arg(&state_dir)
        .arg("--control-addr")
        .arg("127.0.0.1:0")
        .arg("--control-token")
        .arg(&token)
        .arg("--blocked-ports")
        .arg(&blocked_arg)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .stdin(Stdio::null());

    if let Some(h) = hostname.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.arg("--hostname").arg(h);
    }

    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动 uc-tsnet 失败（{}）：{e}", exe_path.display()))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "无法读取 uc-tsnet 标准输出".to_string())?;

    let (tx, rx) = mpsc::channel::<Result<String, String>>();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => {
                let _ = tx.send(Err("uc-tsnet 在输出 ready 事件前已退出".into()));
            }
            Ok(_) => {
                let _ = tx.send(Ok(line));
            }
            Err(e) => {
                let _ = tx.send(Err(format!("读取 uc-tsnet 启动事件失败：{e}")));
            }
        }
    });

    let ready_line = match rx.recv_timeout(DEFAULT_TSNET_READY_TIMEOUT) {
        Ok(Ok(line)) => line,
        Ok(Err(e)) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err("等待 uc-tsnet 启动超时".into());
        }
    };

    let parsed: Value = serde_json::from_str(ready_line.trim()).map_err(|e| {
        let _ = child.kill();
        let _ = child.wait();
        format!("解析 uc-tsnet 启动输出失败：{e}")
    })?;

    let control_addr = parsed
        .get("controlAddr")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            let _ = child.kill();
            let _ = child.wait();
            "uc-tsnet ready 事件缺少 controlAddr".to_string()
        })?
        .to_string();

    Ok(TsnetProcess {
        child,
        control_addr,
        control_token: token,
    })
}

fn current_daemon_endpoint(state: &TunnelState) -> Option<(String, String)> {
    let mut guard = state.tsnet.lock().ok()?;
    if let Some(proc) = guard.as_mut() {
        if proc.is_alive() {
            return Some((proc.base_url(), proc.control_token.clone()));
        }
        *guard = None;
    }
    None
}

async fn ensure_daemon(
    state: &TunnelState,
    backend: &BackendState,
    hostname: Option<&str>,
) -> Result<(String, String), String> {
    let _guard = state.lifecycle_lock.lock().await;
    if let Some(ep) = current_daemon_endpoint(state) {
        return Ok(ep);
    }
    let cfg = backend.config.lock().map_err(|e| e.to_string())?.clone();
    let workspace_root = backend.workspace_root.clone();
    let host_owned = hostname.map(str::to_string);
    let proc = tauri::async_runtime::spawn_blocking(move || {
        spawn_tsnet_daemon(&workspace_root, &cfg, host_owned.as_deref())
    })
    .await
    .map_err(|e| format!("启动 uc-tsnet 线程异常：{e}"))??;
    let endpoint = (proc.base_url(), proc.control_token.clone());
    *state.tsnet.lock().map_err(|e| e.to_string())? = Some(proc);
    Ok(endpoint)
}

async fn call_tsnet_json(
    client: &reqwest::Client,
    method: reqwest::Method,
    base_url: &str,
    token: &str,
    path: &str,
    body: Option<Value>,
) -> Result<Value, String> {
    let url = format!("{base_url}{path}");
    let mut req = client
        .request(method, &url)
        .bearer_auth(token)
        .timeout(Duration::from_secs(15));
    if let Some(b) = body {
        req = req.json(&b);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("请求 uc-tsnet 控制接口失败：{e}"))?;
    let status = resp.status();
    let val: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析 uc-tsnet 响应失败：{e}"))?;
    if !status.is_success() {
        let msg = val
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("控制接口返回错误");
        return Err(format!("uc-tsnet ({}): {msg}", status.as_u16()));
    }
    Ok(val)
}

#[tauri::command]
pub async fn tunnel_status(
    state: tauri::State<'_, TunnelState>,
    backend: tauri::State<'_, BackendState>,
) -> Result<Value, String> {
    let (exe_path, available) = resolve_tsnet_bin(&backend.workspace_root);
    let cfg = backend.config.lock().map_err(|e| e.to_string())?.clone();
    let blocked = blocked_ports_for(&cfg);
    let state_dir = PathBuf::from(&cfg.data_root)
        .join("tsnet-state")
        .to_string_lossy()
        .to_string();

    let ep = current_daemon_endpoint(&state);
    if let Some((base, token)) = ep {
        let status = call_tsnet_json(
            &backend.client,
            reqwest::Method::GET,
            &base,
            &token,
            "/v1/status",
            None,
        )
        .await?;
        Ok(json!({
            "available": available,
            "binaryPath": exe_path.to_string_lossy().to_string(),
            "daemonRunning": true,
            "stateDir": state_dir,
            "blockedPorts": blocked,
            "status": status,
        }))
    } else {
        Ok(json!({
            "available": available,
            "binaryPath": exe_path.to_string_lossy().to_string(),
            "daemonRunning": false,
            "stateDir": state_dir,
            "blockedPorts": blocked,
            "status": Value::Null,
        }))
    }
}

#[tauri::command]
pub async fn tunnel_start(
    state: tauri::State<'_, TunnelState>,
    backend: tauri::State<'_, BackendState>,
    hostname: Option<String>,
) -> Result<Value, String> {
    let (base, token) = ensure_daemon(&state, &backend, hostname.as_deref()).await?;
    call_tsnet_json(
        &backend.client,
        reqwest::Method::POST,
        &base,
        &token,
        "/v1/start",
        None,
    )
    .await
}

#[tauri::command]
pub async fn tunnel_stop(
    state: tauri::State<'_, TunnelState>,
    backend: tauri::State<'_, BackendState>,
) -> Result<Value, String> {
    let Some((base, token)) = current_daemon_endpoint(&state) else {
        return Ok(json!({ "running": false, "daemonRunning": false }));
    };
    call_tsnet_json(
        &backend.client,
        reqwest::Method::POST,
        &base,
        &token,
        "/v1/stop",
        None,
    )
    .await
}

#[tauri::command]
pub async fn tunnel_emergency_stop(
    state: tauri::State<'_, TunnelState>,
    backend: tauri::State<'_, BackendState>,
) -> Result<Value, String> {
    let _guard = state.lifecycle_lock.lock().await;
    if let Some((base, token)) = current_daemon_endpoint(&state) {
        let _ = call_tsnet_json(
            &backend.client,
            reqwest::Method::POST,
            &base,
            &token,
            "/v1/stop",
            None,
        )
        .await;
        let _ = call_tsnet_json(
            &backend.client,
            reqwest::Method::POST,
            &base,
            &token,
            "/v1/shutdown",
            None,
        )
        .await;
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    state.stop_all_blocking();
    Ok(json!({ "ok": true, "running": false, "daemonRunning": false, "remoteMcpRunning": false }))
}

#[tauri::command]
pub async fn tunnel_routes_get(
    state: tauri::State<'_, TunnelState>,
    backend: tauri::State<'_, BackendState>,
) -> Result<Value, String> {
    let Some((base, token)) = current_daemon_endpoint(&state) else {
        return Ok(json!({ "routes": [] }));
    };
    call_tsnet_json(
        &backend.client,
        reqwest::Method::GET,
        &base,
        &token,
        "/v1/routes",
        None,
    )
    .await
}

#[tauri::command]
pub async fn tunnel_routes_set(
    state: tauri::State<'_, TunnelState>,
    backend: tauri::State<'_, BackendState>,
    routes: Value,
) -> Result<Value, String> {
    let (base, token) = ensure_daemon(&state, &backend, None).await?;
    call_tsnet_json(
        &backend.client,
        reqwest::Method::PUT,
        &base,
        &token,
        "/v1/routes",
        Some(json!({ "routes": routes })),
    )
    .await
}

#[tauri::command]
pub async fn tunnel_logs_list(
    state: tauri::State<'_, TunnelState>,
    backend: tauri::State<'_, BackendState>,
    limit: Option<usize>,
) -> Result<Value, String> {
    let Some((base, token)) = current_daemon_endpoint(&state) else {
        return Ok(json!({ "entries": [] }));
    };
    let path = match limit {
        Some(n) if n > 0 => format!("/v1/logs?limit={n}"),
        _ => "/v1/logs".to_string(),
    };
    call_tsnet_json(
        &backend.client,
        reqwest::Method::GET,
        &base,
        &token,
        &path,
        None,
    )
    .await
}

#[tauri::command]
pub async fn tunnel_logs_clear(
    state: tauri::State<'_, TunnelState>,
    backend: tauri::State<'_, BackendState>,
) -> Result<Value, String> {
    let Some((base, token)) = current_daemon_endpoint(&state) else {
        return Ok(json!({ "ok": true }));
    };
    call_tsnet_json(
        &backend.client,
        reqwest::Method::POST,
        &base,
        &token,
        "/v1/logs/clear",
        None,
    )
    .await
}

// ── Remote MCP Gateway (`console-mcp --http`) config, tokens & supervision ────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteGatewayConfigDto {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_bind_host")]
    pub bind_host: String,
    #[serde(default = "default_remote_mcp_port")]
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

fn default_remote_mcp_port() -> u16 {
    DEFAULT_REMOTE_MCP_PORT
}

fn default_true() -> bool {
    true
}

fn default_standard_scopes() -> Vec<String> {
    vec!["mcp:standard".to_string()]
}

impl Default for RemoteGatewayConfigDto {
    fn default() -> Self {
        Self {
            enabled: false,
            bind_host: default_bind_host(),
            port: default_remote_mcp_port(),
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
pub struct BearerTokenSummaryDto {
    pub id: String,
    pub label: String,
    pub scopes: Vec<String>,
    pub created_at_ms: i64,
    pub revoked: bool,
    pub revoked_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedBearerTokenDto {
    pub id: String,
    pub label: String,
    pub scopes: Vec<String>,
    pub token: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenStoreFile {
    #[serde(default)]
    bearer_tokens: Vec<BearerTokenEntry>,
    #[serde(default)]
    oauth_clients: Vec<Value>,
    #[serde(default)]
    access_tokens: Vec<Value>,
    #[serde(default)]
    refresh_tokens: Vec<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteMcpStatusDto {
    pub available: bool,
    pub binary_path: String,
    pub running: bool,
    pub bind_addr: Option<String>,
    pub started_at_ms: Option<i64>,
    pub maint_auth_configured: bool,
    pub maint_owner_agent_id: Option<String>,
    pub config: RemoteGatewayConfigDto,
}

fn remote_mcp_dir(data_root: &str) -> PathBuf {
    PathBuf::from(data_root).join("remote-mcp")
}

fn remote_mcp_config_path(data_root: &str) -> PathBuf {
    remote_mcp_dir(data_root).join("config.json")
}

fn remote_mcp_tokens_path(data_root: &str) -> PathBuf {
    remote_mcp_dir(data_root).join("tokens.json")
}

fn write_json_atomic_private(path: &Path, val: &impl Serialize) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "目标路径缺少父目录".to_string())?;
    fs::create_dir_all(parent).map_err(|e| format!("无法创建目录（{}）：{e}", parent.display()))?;
    let bytes = serde_json::to_vec_pretty(val).map_err(|e| e.to_string())?;
    let tmp = parent.join(format!(
        "{}.tmp.{}",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
        std::process::id()
    ));
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&tmp)
        .map_err(|e| format!("无法写入临时文件（{}）：{e}", tmp.display()))?;
    file.write_all(&bytes)
        .map_err(|e| format!("无法写入文件内容：{e}"))?;
    let _ = file.sync_all();
    drop(file);
    fs::rename(&tmp, path).map_err(|e| format!("无法原子更新文件（{}）：{e}", path.display()))?;
    Ok(())
}

fn load_remote_config(data_root: &str) -> RemoteGatewayConfigDto {
    let Ok(raw) = fs::read_to_string(remote_mcp_config_path(data_root)) else {
        return RemoteGatewayConfigDto::default();
    };
    let mut cfg: RemoteGatewayConfigDto = serde_json::from_str(&raw).unwrap_or_default();
    let is_loopback = cfg
        .bind_host
        .parse::<IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false);
    if !is_loopback {
        cfg.bind_host = default_bind_host();
    }
    if cfg.port == 0 {
        cfg.port = default_remote_mcp_port();
    }
    cfg
}

fn load_token_store(data_root: &str) -> TokenStoreFile {
    let Ok(raw) = fs::read_to_string(remote_mcp_tokens_path(data_root)) else {
        return TokenStoreFile::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

fn validate_remote_config(cfg: &mut RemoteGatewayConfigDto) -> Result<(), String> {
    let host = cfg.bind_host.trim().to_string();
    let ip: IpAddr = host
        .parse()
        .map_err(|_| format!("bindHost 非法（仅允许 127.0.0.1 或 ::1）：{host}"))?;
    if !ip.is_loopback() {
        return Err(format!("远程 MCP 网关仅允许绑定回环地址，拒绝 {host}"));
    }
    cfg.bind_host = ip.to_string();
    if cfg.port == 0 {
        return Err("port 必须在 1..=65535 之间".into());
    }
    if let Some(url) = cfg.public_base_url.as_ref() {
        let trimmed = url.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            cfg.public_base_url = None;
        } else if !trimmed.starts_with("https://") && !trimmed.starts_with("http://") {
            return Err("publicBaseUrl 必须以 https:// 或 http:// 开头".into());
        } else {
            cfg.public_base_url = Some(trimmed.to_string());
        }
    }
    Ok(())
}

struct LocalMaintAuth {
    agent_id: String,
    token: String,
}

fn is_valid_agent_id_local(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

/// Read本机 `<dataRoot>/maintenance-auth.json` strictly for local supervisor injection
/// into the trusted `console-mcp --http` child process. Never returned to UI/web/logs.
fn read_local_maint_auth(data_root: &str) -> Option<LocalMaintAuth> {
    let path = PathBuf::from(data_root).join("maintenance-auth.json");
    let raw = fs::read(&path).ok()?;
    let v: Value = serde_json::from_slice(&raw).ok()?;
    let id = v.get("agentId").and_then(Value::as_str)?.trim();
    let token = v.get("token").and_then(Value::as_str)?;
    if !is_valid_agent_id_local(id)
        || token.len() < 32
        || !token.bytes().all(|b| b.is_ascii_graphic())
    {
        return None;
    }
    Some(LocalMaintAuth {
        agent_id: id.to_string(),
        token: token.to_string(),
    })
}

fn normalize_requested_scopes(scope: Option<String>) -> Result<Vec<String>, String> {
    let raw = scope.unwrap_or_else(|| "mcp:standard".to_string());
    let mut out = Vec::new();
    for part in raw.split_whitespace() {
        match part.trim() {
            "mcp:standard" | "mcp:maint" => {
                if !out.iter().any(|s| s == part.trim()) {
                    out.push(part.trim().to_string());
                }
            }
            "" => {}
            other => return Err(format!("不支持的令牌 scope：`{other}`")),
        }
    }
    if out.is_empty() {
        out.push("mcp:standard".to_string());
    }
    Ok(out)
}

async fn wait_remote_mcp_healthz(
    client: &reqwest::Client,
    state: &TunnelState,
    bind_addr: &str,
) -> Result<(), String> {
    let url = format!("http://{bind_addr}/healthz");
    for _ in 0..30 {
        {
            let mut guard = state.remote_mcp.lock().map_err(|e| e.to_string())?;
            if let Some(proc) = guard.as_mut() {
                if !proc.is_alive() {
                    *guard = None;
                    return Err(format!(
                        "远程 MCP 网关进程已提前退出（端口 {bind_addr} 可能被占用或配置有误）"
                    ));
                }
            } else {
                return Err("远程 MCP 网关进程句柄已失效".into());
            }
        }
        if let Ok(resp) = client
            .get(&url)
            .timeout(Duration::from_millis(250))
            .send()
            .await
        {
            if resp.status().is_success() {
                return Ok(());
            }
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    if let Ok(mut guard) = state.remote_mcp.lock() {
        if let Some(mut proc) = guard.take() {
            proc.stop_blocking();
        }
    }
    Err(format!("等待远程 MCP 网关就绪超时（http://{bind_addr}/healthz）"))
}

async fn start_remote_mcp_locked(
    state: &TunnelState,
    backend: &BackendState,
    force_restart: bool,
) -> Result<RemoteMcpStatusDto, String> {
    let (exe_path, available) = resolve_local_service_bin(&backend.workspace_root, "console-mcp");
    if !available {
        return Err(format!("找不到 console-mcp 可执行文件（{exe_path}）"));
    }
    let inst = backend.config.lock().map_err(|e| e.to_string())?.clone();
    let mut cfg = load_remote_config(&inst.data_root);
    let maint_auth = read_local_maint_auth(&inst.data_root);

    if force_restart {
        if let Ok(mut guard) = state.remote_mcp.lock() {
            if let Some(mut proc) = guard.take() {
                proc.stop_blocking();
            }
        }
    } else if let Ok(mut guard) = state.remote_mcp.lock() {
        if let Some(proc) = guard.as_mut() {
            if proc.is_alive() {
                return Ok(RemoteMcpStatusDto {
                    available: true,
                    binary_path: proc.exe_path.clone(),
                    running: true,
                    bind_addr: Some(proc.bind_addr.clone()),
                    started_at_ms: Some(proc.started_at_ms),
                    maint_auth_configured: maint_auth.is_some(),
                    maint_owner_agent_id: maint_auth.as_ref().map(|a| a.agent_id.clone()),
                    config: cfg,
                });
            }
            *guard = None;
        }
    }

    cfg.enabled = true;
    write_json_atomic_private(&remote_mcp_config_path(&inst.data_root), &cfg)?;

    let bind_addr = format!("{}:{}", cfg.bind_host, cfg.port);
    let std_agent = cfg
        .standard_agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("remote");

    let mut cmd = Command::new(&exe_path);
    cmd.arg("--http")
        .arg("--bind")
        .arg(&bind_addr)
        .env("CONSOLE_DATA_ROOT", &inst.data_root)
        .env("CONSOLE_MODELS_ROOT", &inst.models_root)
        .env("CONSOLE_PORT", inst.control_port.to_string())
        .env("OFFICE_PORT", inst.office_port.to_string())
        .env("MEM3_PORT", inst.memory_port.to_string())
        .env("BILI_PORT", inst.bili_port.to_string())
        .env("DOUYIN_PORT", inst.douyin_port.to_string())
        .env("GIT_PORT", inst.git_port.to_string())
        .env("CONSOLE_AGENT_ID", std_agent)
        .env_remove("CONSOLE_MAINTENANCE_TOKEN")
        .env_remove("CONSOLE_MAINT_AGENT_ID")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    if let Some(pub_url) = cfg
        .public_base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        cmd.arg("--public-url").arg(pub_url);
    }
    if cfg.enable_maint_toolkit {
        cmd.arg("--enable-maint");
        // Only inject the dedicated maintainer identity and credential into the trusted child process
        // when the maintenance toolkit is explicitly enabled AND local maintenance-auth.json is valid.
        if let Some(auth) = maint_auth.as_ref() {
            cmd.arg("--maint-agent-id")
                .arg(&auth.agent_id)
                .env("CONSOLE_MAINT_AGENT_ID", &auth.agent_id)
                .env("CONSOLE_MAINTENANCE_TOKEN", &auth.token);
        }
    }
    if !cfg.enable_standard_toolkit {
        cmd.arg("--disable-standard");
    }

    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let child = cmd
        .spawn()
        .map_err(|e| format!("启动 console-mcp --http 失败：{e}"))?;
    let started_at_ms = now_ms();
    *state.remote_mcp.lock().map_err(|e| e.to_string())? = Some(RemoteMcpProcess {
        child,
        bind_addr: bind_addr.clone(),
        exe_path: exe_path.clone(),
        started_at_ms,
    });

    wait_remote_mcp_healthz(&backend.client, state, &bind_addr).await?;

    Ok(RemoteMcpStatusDto {
        available: true,
        binary_path: exe_path,
        running: true,
        bind_addr: Some(bind_addr),
        started_at_ms: Some(started_at_ms),
        maint_auth_configured: maint_auth.is_some(),
        maint_owner_agent_id: maint_auth.map(|a| a.agent_id),
        config: cfg,
    })
}

#[tauri::command]
pub fn remote_mcp_config_get(
    backend: tauri::State<'_, BackendState>,
) -> Result<RemoteGatewayConfigDto, String> {
    let cfg = backend.config.lock().map_err(|e| e.to_string())?;
    Ok(load_remote_config(&cfg.data_root))
}

#[tauri::command]
pub async fn remote_mcp_config_set(
    state: tauri::State<'_, TunnelState>,
    backend: tauri::State<'_, BackendState>,
    mut config: RemoteGatewayConfigDto,
) -> Result<RemoteGatewayConfigDto, String> {
    let _guard = state.lifecycle_lock.lock().await;
    validate_remote_config(&mut config)?;
    let data_root = backend
        .config
        .lock()
        .map_err(|e| e.to_string())?
        .data_root
        .clone();

    let is_running = state
        .remote_mcp
        .lock()
        .ok()
        .and_then(|mut g| g.as_mut().map(|p| p.is_alive()))
        .unwrap_or(false);
    config.enabled = is_running;

    write_json_atomic_private(&remote_mcp_config_path(&data_root), &config)?;
    if is_running {
        // Restart child process so maintenance token injection/removal and toolkit flags take effect immediately.
        let status = start_remote_mcp_locked(&state, &backend, true).await?;
        return Ok(status.config);
    }
    Ok(config)
}

#[tauri::command]
pub fn remote_mcp_status(
    state: tauri::State<'_, TunnelState>,
    backend: tauri::State<'_, BackendState>,
) -> Result<RemoteMcpStatusDto, String> {
    let (exe_path, available) = resolve_local_service_bin(&backend.workspace_root, "console-mcp");
    let data_root = backend
        .config
        .lock()
        .map_err(|e| e.to_string())?
        .data_root
        .clone();
    let cfg = load_remote_config(&data_root);
    let maint_auth = read_local_maint_auth(&data_root);
    let mut running = false;
    let mut bind_addr = None;
    let mut started_at_ms = None;
    if let Ok(mut guard) = state.remote_mcp.lock() {
        if let Some(proc) = guard.as_mut() {
            if proc.is_alive() {
                running = true;
                bind_addr = Some(proc.bind_addr.clone());
                started_at_ms = Some(proc.started_at_ms);
            } else {
                *guard = None;
            }
        }
    }
    Ok(RemoteMcpStatusDto {
        available,
        binary_path: exe_path,
        running,
        bind_addr,
        started_at_ms,
        maint_auth_configured: maint_auth.is_some(),
        maint_owner_agent_id: maint_auth.map(|a| a.agent_id),
        config: cfg,
    })
}

#[tauri::command]
pub async fn remote_mcp_start(
    state: tauri::State<'_, TunnelState>,
    backend: tauri::State<'_, BackendState>,
) -> Result<RemoteMcpStatusDto, String> {
    let _guard = state.lifecycle_lock.lock().await;
    start_remote_mcp_locked(&state, &backend, false).await
}

#[tauri::command]
pub async fn remote_mcp_stop(
    state: tauri::State<'_, TunnelState>,
    backend: tauri::State<'_, BackendState>,
) -> Result<RemoteMcpStatusDto, String> {
    let _guard = state.lifecycle_lock.lock().await;
    let data_root = backend
        .config
        .lock()
        .map_err(|e| e.to_string())?
        .data_root
        .clone();
    let mut cfg = load_remote_config(&data_root);
    cfg.enabled = false;
    let _ = write_json_atomic_private(&remote_mcp_config_path(&data_root), &cfg);

    if let Ok(mut guard) = state.remote_mcp.lock() {
        if let Some(mut proc) = guard.take() {
            proc.stop_blocking();
        }
    }
    let (exe_path, available) = resolve_local_service_bin(&backend.workspace_root, "console-mcp");
    let maint_auth = read_local_maint_auth(&data_root);
    Ok(RemoteMcpStatusDto {
        available,
        binary_path: exe_path,
        running: false,
        bind_addr: None,
        started_at_ms: None,
        maint_auth_configured: maint_auth.is_some(),
        maint_owner_agent_id: maint_auth.map(|a| a.agent_id),
        config: cfg,
    })
}

#[tauri::command]
pub fn remote_mcp_tokens_list(
    backend: tauri::State<'_, BackendState>,
) -> Result<Vec<BearerTokenSummaryDto>, String> {
    let data_root = backend
        .config
        .lock()
        .map_err(|e| e.to_string())?
        .data_root
        .clone();
    let store = load_token_store(&data_root);
    Ok(store
        .bearer_tokens
        .into_iter()
        .map(|e| BearerTokenSummaryDto {
            id: e.id,
            label: e.label,
            scopes: if e.scopes.is_empty() {
                default_standard_scopes()
            } else {
                e.scopes
            },
            created_at_ms: e.created_at_ms,
            revoked: e.revoked_at_ms.is_some(),
            revoked_at_ms: e.revoked_at_ms,
        })
        .collect())
}

#[tauri::command]
pub fn remote_mcp_token_create(
    backend: tauri::State<'_, BackendState>,
    label: String,
    scope: Option<String>,
) -> Result<CreatedBearerTokenDto, String> {
    let clean_label = label.trim();
    let clean_label = if clean_label.is_empty() {
        "默认令牌"
    } else {
        clean_label
    };
    let scopes = normalize_requested_scopes(scope)?;
    let data_root = backend
        .config
        .lock()
        .map_err(|e| e.to_string())?
        .data_root
        .clone();
    if scopes.iter().any(|s| s == "mcp:maint") {
        let cfg = load_remote_config(&data_root);
        if !cfg.enable_maint_toolkit || read_local_maint_auth(&data_root).is_none() {
            return Err("未启用维护工具包或未配置本机 maintenance-auth.json，拒绝签发维护专用令牌".into());
        }
    }
    let mut store = load_token_store(&data_root);
    let id = format!("bt_{}", random_hex(6));
    let raw_token = format!("ucm_{}", random_hex(32));
    let created_at_ms = now_ms();
    store.bearer_tokens.push(BearerTokenEntry {
        id: id.clone(),
        label: clean_label.to_string(),
        token_hash: sha256_hex(raw_token.as_bytes()),
        scopes: scopes.clone(),
        created_at_ms,
        revoked_at_ms: None,
    });
    write_json_atomic_private(&remote_mcp_tokens_path(&data_root), &store)?;
    Ok(CreatedBearerTokenDto {
        id,
        label: clean_label.to_string(),
        scopes,
        token: raw_token,
        created_at_ms,
    })
}

#[tauri::command]
pub fn remote_mcp_token_revoke(
    backend: tauri::State<'_, BackendState>,
    id: String,
) -> Result<bool, String> {
    let target = id.trim();
    if target.is_empty() {
        return Err("令牌 ID 不能为空".into());
    }
    let data_root = backend
        .config
        .lock()
        .map_err(|e| e.to_string())?
        .data_root
        .clone();
    let mut store = load_token_store(&data_root);
    let mut found = false;
    for entry in &mut store.bearer_tokens {
        if entry.id == target && entry.revoked_at_ms.is_none() {
            entry.revoked_at_ms = Some(now_ms());
            found = true;
        }
    }
    if found {
        write_json_atomic_private(&remote_mcp_tokens_path(&data_root), &store)?;
    }
    Ok(found)
}

#[tauri::command]
pub fn remote_mcp_token_rotate(
    backend: tauri::State<'_, BackendState>,
    id: String,
) -> Result<CreatedBearerTokenDto, String> {
    let target = id.trim();
    if target.is_empty() {
        return Err("令牌 ID 不能为空".into());
    }
    let data_root = backend
        .config
        .lock()
        .map_err(|e| e.to_string())?
        .data_root
        .clone();
    let mut store = load_token_store(&data_root);
    let Some(old) = store.bearer_tokens.iter_mut().find(|e| e.id == target) else {
        return Err(format!("未找到令牌 `{target}`"));
    };
    let scopes = if old.scopes.is_empty() {
        default_standard_scopes()
    } else {
        old.scopes.clone()
    };
    if scopes.iter().any(|s| s == "mcp:maint") {
        let cfg = load_remote_config(&data_root);
        if !cfg.enable_maint_toolkit || read_local_maint_auth(&data_root).is_none() {
            return Err("未启用维护工具包或未配置本机 maintenance-auth.json，无法轮换为维护令牌".into());
        }
    }
    old.revoked_at_ms = Some(now_ms());
    let label = old.label.clone();

    let new_id = format!("bt_{}", random_hex(6));
    let raw_token = format!("ucm_{}", random_hex(32));
    let created_at_ms = now_ms();
    store.bearer_tokens.push(BearerTokenEntry {
        id: new_id.clone(),
        label: label.clone(),
        token_hash: sha256_hex(raw_token.as_bytes()),
        scopes: scopes.clone(),
        created_at_ms,
        revoked_at_ms: None,
    });
    write_json_atomic_private(&remote_mcp_tokens_path(&data_root), &store)?;
    Ok(CreatedBearerTokenDto {
        id: new_id,
        label,
        scopes,
        token: raw_token,
        created_at_ms,
    })
}
