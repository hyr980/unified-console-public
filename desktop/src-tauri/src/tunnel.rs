//! UC Tunnel (`uc-tsnet`) & Remote MCP Gateway (`console-mcp --http`) supervision.
//!
//! - Spawns and supervises `uc-tsnet[.exe]` bound strictly to localhost with a random Bearer token.
//! - Passes `--state-dir <dataRoot>/tsnet-state` and `--blocked-ports <control>,<office>,<memory>`.
//! - Exposes localhost control-API proxy commands and safe `<dataRoot>/remote-mcp/` config/token management.
//! - Cleanly shuts down managed child processes on window close / app quit.

use crate::{resolve_local_service_bin, BackendState, InstanceConfig};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(target_os = "windows")]
use std::os::windows::io::AsRawHandle;
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Windows Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` (M21).
/// Ensures managed `uc-tsnet.exe` and `console-mcp.exe` children never survive an abrupt host crash.
#[cfg(target_os = "windows")]
struct KillOnCloseJob(isize);

#[cfg(target_os = "windows")]
impl KillOnCloseJob {
    fn new() -> Option<Self> {
        const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
        const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

        #[repr(C)]
        #[derive(Default)]
        struct IoCounters {
            read_operation_count: u64,
            write_operation_count: u64,
            other_operation_count: u64,
            read_transfer_count: u64,
            write_transfer_count: u64,
            other_transfer_count: u64,
        }

        #[repr(C)]
        #[derive(Default)]
        struct JobObjectBasicLimitInformation {
            per_process_user_time_limit: i64,
            per_job_user_time_limit: i64,
            limit_flags: u32,
            minimum_working_set_size: usize,
            maximum_working_set_size: usize,
            active_process_limit: u32,
            affinity: usize,
            priority_class: u32,
            scheduling_class: u32,
        }

        #[repr(C)]
        #[derive(Default)]
        struct JobObjectExtendedLimitInformation {
            basic_limit_information: JobObjectBasicLimitInformation,
            io_info: IoCounters,
            process_memory_limit: usize,
            job_memory_limit: usize,
            peak_process_memory_used: usize,
            peak_job_memory_used: usize,
        }

        #[link(name = "kernel32")]
        extern "system" {
            fn CreateJobObjectW(attrs: *mut std::ffi::c_void, name: *const u16) -> isize;
            fn SetInformationJobObject(
                job: isize,
                class: u32,
                info: *const std::ffi::c_void,
                len: u32,
            ) -> i32;
            fn CloseHandle(handle: isize) -> i32;
        }

        unsafe {
            let h = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
            if h == 0 {
                return None;
            }
            let mut info = JobObjectExtendedLimitInformation::default();
            info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                h,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                (&info as *const JobObjectExtendedLimitInformation).cast(),
                std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
            );
            if ok == 0 {
                let _ = CloseHandle(h);
                return None;
            }
            Some(Self(h))
        }
    }

    fn assign(&self, child: &Child) -> Result<(), String> {
        #[link(name = "kernel32")]
        extern "system" {
            fn AssignProcessToJobObject(job: isize, process: isize) -> i32;
        }
        let proc_handle = child.as_raw_handle() as isize;
        if self.0 == 0 || proc_handle == 0 {
            return Err("无效的 Job Object 或子进程句柄".into());
        }
        let ok = unsafe { AssignProcessToJobObject(self.0, proc_handle) };
        if ok == 0 {
            return Err(format!(
                "AssignProcessToJobObject 失败：{}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }
}

#[cfg(target_os = "windows")]
impl Drop for KillOnCloseJob {
    fn drop(&mut self) {
        #[link(name = "kernel32")]
        extern "system" {
            fn CloseHandle(handle: isize) -> i32;
        }
        if self.0 != 0 {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

const DEFAULT_REMOTE_MCP_PORT: u16 = 19399;
const DEFAULT_TSNET_READY_TIMEOUT: Duration = Duration::from_secs(6);
const STDERR_RING_MAX_LINES: usize = 32;
const STDERR_LINE_MAX_CHARS: usize = 240;

#[derive(Clone, Default)]
struct StderrRing {
    lines: Arc<Mutex<VecDeque<String>>>,
}

impl StderrRing {
    fn clear(&self) {
        if let Ok(mut g) = self.lines.lock() {
            g.clear();
        }
    }

    fn push_raw(&self, raw: &str) {
        let clean = sanitize_stderr_line(raw);
        if clean.is_empty() {
            return;
        }
        if let Ok(mut g) = self.lines.lock() {
            while g.len() >= STDERR_RING_MAX_LINES {
                g.pop_front();
            }
            g.push_back(clean);
        }
    }

    fn recent_summary(&self, max_lines: usize) -> String {
        let Ok(g) = self.lines.lock() else {
            return String::new();
        };
        let n = max_lines.min(g.len());
        if n == 0 {
            return String::new();
        }
        g.iter()
            .skip(g.len() - n)
            .cloned()
            .collect::<Vec<_>>()
            .join(" | ")
    }
}

/// Sanitize a subprocess stderr line: strip control chars, redact Bearer/UC tokens/secrets
/// and Windows user profile paths, and cap length to prevent pipe/log bloat or secret leaks.
fn sanitize_stderr_line(raw: &str) -> String {
    let stripped: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let mut tokens: Vec<String> = Vec::new();
    let mut redact_next = false;
    for part in trimmed.split_whitespace() {
        if redact_next {
            tokens.push("[REDACTED]".to_string());
            redact_next = false;
            continue;
        }
        let lower = part.to_ascii_lowercase();
        if lower == "bearer" || lower == "authorization:" {
            tokens.push(part.to_string());
            redact_next = true;
            continue;
        }
        if lower.starts_with("ucm_")
            || lower.starts_with("uc_at_")
            || lower.starts_with("uc_rt_")
            || lower.starts_with("uc_code_")
        {
            tokens.push("[REDACTED_TOKEN]".to_string());
            continue;
        }
        if let Some((k, _)) = part.split_once('=') {
            let kl = k.to_ascii_lowercase();
            if kl.contains("token")
                || kl.contains("secret")
                || kl.contains("password")
                || kl.contains("passwd")
                || kl.contains("apikey")
                || kl.ends_with("key")
            {
                tokens.push(format!("{k}=[REDACTED]"));
                continue;
            }
        }
        // Redact Windows user profile paths like C:\Users\Alice\...
        if let Some(pos) = lower.find(":\\users\\") {
            let prefix = &part[..pos + ":\\users\\".len()];
            tokens.push(format!("{prefix}[USER]"));
            continue;
        }
        tokens.push(part.to_string());
    }

    let joined = tokens.join(" ");
    let mut out: String = joined.chars().take(STDERR_LINE_MAX_CHARS).collect();
    if joined.chars().count() > STDERR_LINE_MAX_CHARS {
        out.push('…');
    }
    out
}

fn spawn_bounded_stderr_drainer(stderr: std::process::ChildStderr, ring: StderrRing) {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => ring.push_raw(&line),
            }
        }
    });
}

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
    /// Monotonically incremented whenever `stop_all` or `tunnel_emergency_stop` begins (H6/M12).
    /// Any in-flight start/probe checks this epoch and immediately self-terminates its own child.
    stop_epoch: AtomicU64,
    /// Per-session CSPRNG shared secret injected into both `uc-tsnet` (`UC_TSNET_PROXY_SECRET`)
    /// and `console-mcp --http` (`CONSOLE_TRUSTED_PROXY_SECRET`) to authenticate forwarded origin (M13).
    proxy_secret: String,
    /// Per-session CSPRNG admin token injected into `console-mcp --http` (`CONSOLE_GATEWAY_ADMIN_TOKEN`)
    /// for loopback-only `/_admin/modules/*` hot-reload and probe calls. Never exposed to web/public.
    gateway_admin_token: String,
    tsnet_stderr: StderrRing,
    remote_mcp_stderr: StderrRing,
    #[cfg(target_os = "windows")]
    job: Option<KillOnCloseJob>,
}

impl TunnelState {
    pub fn new() -> Self {
        Self {
            tsnet: Mutex::new(None),
            remote_mcp: Mutex::new(None),
            lifecycle_lock: tokio::sync::Mutex::new(()),
            stop_epoch: AtomicU64::new(0),
            proxy_secret: random_hex(32),
            gateway_admin_token: random_hex(32),
            tsnet_stderr: StderrRing::default(),
            remote_mcp_stderr: StderrRing::default(),
            #[cfg(target_os = "windows")]
            job: KillOnCloseJob::new(),
        }
    }

    pub fn current_stop_epoch(&self) -> u64 {
        self.stop_epoch.load(Ordering::SeqCst)
    }

    pub fn bump_stop_epoch(&self) -> u64 {
        self.stop_epoch.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn attach_job(&self, child: &Child) -> Result<(), String> {
        #[cfg(target_os = "windows")]
        {
            let job = self
                .job
                .as_ref()
                .ok_or_else(|| "Windows KillOnClose Job Object 未就绪，拒绝放行无托管子进程".to_string())?;
            job.assign(child)
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = child;
            Ok(())
        }
    }

    /// Graceful async shutdown for `win_quit`, `install_update_and_quit`, and real close (H6).
    /// Bumps `stop_epoch` immediately so in-flight starts abort, stops existing children, then
    /// acquires `lifecycle_lock` to serialize with any unwinding start and performs a final sweep.
    pub async fn stop_all(&self, client: &reqwest::Client) {
        self.bump_stop_epoch();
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
                .timeout(Duration::from_millis(600))
                .send()
                .await;
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        self.stop_all_blocking();

        // Wait for any in-flight start (which now observes bumped stop_epoch and unwinds promptly)
        // so we can perform a guaranteed serialized final sweep under `lifecycle_lock`.
        if let Ok(_guard) =
            tokio::time::timeout(Duration::from_millis(2500), self.lifecycle_lock.lock()).await
        {
            self.stop_all_blocking();
        }
    }

    /// Non-blocking shutdown trigger for fallback teardown paths.
    #[allow(dead_code)]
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
    let mut ports = vec![
        cfg.control_port,
        cfg.office_port,
        cfg.memory_port,
        cfg.git_port,
        cfg.media_port,
    ];
    ports.retain(|&p| p > 0);
    ports.sort_unstable();
    ports.dedup();
    ports
}

fn current_remote_mcp_target_url(state: &TunnelState) -> Option<String> {
    let mut guard = state.remote_mcp.lock().ok()?;
    if let Some(proc) = guard.as_mut() {
        if proc.is_alive() {
            return Some(format!("http://{}", proc.bind_addr));
        }
        *guard = None;
    }
    None
}

fn normalize_expected_proof_target(target_url: Option<&str>) -> String {
    let raw = target_url.map(str::trim).unwrap_or("");
    if raw.is_empty() {
        return String::new();
    }
    // Mirror `uc-tsnet` NormalizeLoopbackTargetOrigin (`localhost` -> `127.0.0.1`).
    if let Some(rest) = raw.strip_prefix("http://localhost:") {
        return format!("http://127.0.0.1:{rest}");
    }
    raw.to_string()
}

/// Strictly call `PUT /v1/proxy-proof-target` on a live `uc-tsnet` control endpoint and verify:
/// 1) transport succeeds within `timeout`;
/// 2) HTTP status is 2xx;
/// 3) JSON response confirms `ok == true` and `targetUrl` matches the exact expected target/clear state.
async fn sync_tsnet_proxy_proof_target_strict(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    target_url: Option<&str>,
    timeout: Duration,
) -> Result<(), String> {
    let expected = normalize_expected_proof_target(target_url);
    let resp = client
        .put(format!("{base}/v1/proxy-proof-target"))
        .bearer_auth(token)
        .timeout(timeout)
        .json(&json!({ "targetUrl": expected }))
        .send()
        .await
        .map_err(|e| format!("请求 uc-tsnet 受信目标接口失败：{e}"))?;
    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析 uc-tsnet 受信目标响应失败（HTTP {}）：{e}", status.as_u16()))?;
    if !status.is_success() {
        let msg = body
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("控制接口拒绝请求");
        return Err(format!("uc-tsnet 同步受信目标失败（HTTP {}）：{msg}", status.as_u16()));
    }
    let ok = body.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let confirmed = body
        .get("targetUrl")
        .and_then(Value::as_str)
        .unwrap_or("__missing__");
    if !ok || confirmed != expected {
        return Err(format!(
            "uc-tsnet 受信目标回执不匹配（ok={ok}, expected={expected:?}, got={confirmed:?}）"
        ));
    }
    Ok(())
}

/// Force-isolate and stop the currently running `uc-tsnet` child process when a fail-closed
/// clear cannot be confirmed, ensuring no Funnel listener can forward `X-UC-Proxy-Secret` to
/// a reused port.
async fn isolate_tsnet_daemon(state: &TunnelState, client: &reqwest::Client) {
    if let Some((base, token)) = current_daemon_endpoint(state) {
        let _ = client
            .post(format!("{base}/v1/stop"))
            .bearer_auth(&token)
            .timeout(Duration::from_millis(350))
            .send()
            .await;
        let _ = client
            .post(format!("{base}/v1/shutdown"))
            .bearer_auth(&token)
            .timeout(Duration::from_millis(350))
            .send()
            .await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if let Ok(mut g) = state.tsnet.lock() {
        if let Some(mut p) = g.take() {
            p.stop_blocking();
        }
    }
}

/// Confirm that `uc-tsnet` has cleared its trusted proxy proof target (fail-closed).
/// If `uc-tsnet` is not running, returns `Ok(())`.
/// If `isolate_on_failure` is true and clearing cannot be confirmed, forcefully terminates
/// `uc-tsnet` so the old port can be safely stopped without risk of proof-header leakage, and
/// still returns `Err(...)` so the failure is observable.
async fn clear_tsnet_proof_target_checked(
    state: &TunnelState,
    client: &reqwest::Client,
    isolate_on_failure: bool,
) -> Result<(), String> {
    let Some((base, token)) = current_daemon_endpoint(state) else {
        return Ok(());
    };
    match sync_tsnet_proxy_proof_target_strict(
        client,
        &base,
        &token,
        None,
        Duration::from_millis(1200),
    )
    .await
    {
        Ok(()) => Ok(()),
        Err(e) => {
            if isolate_on_failure {
                isolate_tsnet_daemon(state, client).await;
                Err(format!(
                    "无法确认清空 uc-tsnet 受信目标（{e}），已强制停止隧道进程以防端口复用"
                ))
            } else {
                Err(format!(
                    "无法确认清空 uc-tsnet 受信目标（{e}），已拒绝替换并保留原网关"
                ))
            }
        }
    }
}

/// Bind `uc-tsnet` to a newly ready `remote_mcp` target.
/// If binding fails, rolls back the newly started `child_pid` (when provided), persists
/// `enabled = false`, and ensures `uc-tsnet` is cleared (or isolated if clear also fails).
async fn bind_tsnet_proof_target_or_rollback(
    state: &TunnelState,
    client: &reqwest::Client,
    target_url: &str,
    rollback_pid: Option<u32>,
    config_path: Option<(&Path, &mut RemoteGatewayConfigDto)>,
) -> Result<(), String> {
    let Some((base, token)) = current_daemon_endpoint(state) else {
        return Ok(());
    };
    if let Err(bind_err) = sync_tsnet_proxy_proof_target_strict(
        client,
        &base,
        &token,
        Some(target_url),
        Duration::from_millis(1200),
    )
    .await
    {
        if let Some(pid) = rollback_pid {
            remove_remote_mcp_by_pid(state, pid);
        }
        if let Some((path, cfg)) = config_path {
            cfg.enabled = false;
            let _ = write_json_atomic_private(path, cfg);
        }
        // Ensure fail-closed: clear or isolate uc-tsnet so no stale binding remains.
        let clear_note = match clear_tsnet_proof_target_checked(state, client, true).await {
            Ok(()) => String::new(),
            Err(ce) => format!("；{ce}"),
        };
        return Err(format!(
            "绑定 uc-tsnet 受信目标失败（{bind_err}），已回滚且未置就绪{clear_note}"
        ));
    }
    Ok(())
}

fn spawn_tsnet_daemon(
    workspace_root: &Path,
    cfg: &InstanceConfig,
    hostname: Option<&str>,
    proxy_secret: &str,
    initial_proof_target: Option<&str>,
    stderr_ring: StderrRing,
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
    stderr_ring.clear();

    let mut cmd = Command::new(&exe_path);
    cmd.arg("--state-dir")
        .arg(&state_dir)
        .arg("--control-addr")
        .arg("127.0.0.1:0")
        .arg("--blocked-ports")
        .arg(&blocked_arg)
        .env("UC_TSNET_CONTROL_TOKEN", &token)
        .env("UC_TSNET_PROXY_SECRET", proxy_secret)
        .env_remove("UC_TSNET_PROXY_PROOF_TARGET")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());

    if let Some(target) = initial_proof_target.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.env("UC_TSNET_PROXY_PROOF_TARGET", target);
    }

    if let Some(h) = hostname.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.arg("--hostname").arg(h);
    }

    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动 uc-tsnet 失败（{}）：{e}", exe_path.display()))?;

    if let Some(stderr) = child.stderr.take() {
        spawn_bounded_stderr_drainer(stderr, stderr_ring.clone());
    }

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
            std::thread::sleep(Duration::from_millis(30));
            let tail = stderr_ring.recent_summary(2);
            return Err(if tail.is_empty() {
                e
            } else {
                format!("{e}（stderr：{tail}）")
            });
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            let tail = stderr_ring.recent_summary(2);
            return Err(if tail.is_empty() {
                "等待 uc-tsnet 启动超时".into()
            } else {
                format!("等待 uc-tsnet 启动超时（stderr：{tail}）")
            });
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

async fn ensure_daemon_locked(
    state: &TunnelState,
    backend: &BackendState,
    hostname: Option<&str>,
    start_epoch: u64,
) -> Result<(String, String), String> {
    if state.current_stop_epoch() != start_epoch {
        return Err("隧道启动已被停止/急停取消".into());
    }
    if let Some(ep) = current_daemon_endpoint(state) {
        return Ok(ep);
    }
    let cfg = backend.config.lock().map_err(|e| e.to_string())?.clone();
    let workspace_root = backend.workspace_root.clone();
    let host_owned = hostname.map(str::to_string);
    let proxy_secret = state.proxy_secret.clone();
    let initial_proof_target = current_remote_mcp_target_url(state);
    let stderr_ring = state.tsnet_stderr.clone();
    let mut proc = tauri::async_runtime::spawn_blocking(move || {
        spawn_tsnet_daemon(
            &workspace_root,
            &cfg,
            host_owned.as_deref(),
            &proxy_secret,
            initial_proof_target.as_deref(),
            stderr_ring,
        )
    })
    .await
    .map_err(|e| format!("启动 uc-tsnet 线程异常：{e}"))??;
    if state.current_stop_epoch() != start_epoch {
        proc.stop_blocking();
        return Err("隧道启动已被停止/急停取消".into());
    }
    if let Err(e) = state.attach_job(&proc.child) {
        proc.stop_blocking();
        return Err(format!("绑定 uc-tsnet 到托管 Job Object 失败，已回滚停止：{e}"));
    }
    let endpoint = (proc.base_url(), proc.control_token.clone());
    *state.tsnet.lock().map_err(|e| e.to_string())? = Some(proc);
    Ok(endpoint)
}

async fn ensure_daemon(
    state: &TunnelState,
    backend: &BackendState,
    hostname: Option<&str>,
) -> Result<(String, String), String> {
    let _guard = state.lifecycle_lock.lock().await;
    let start_epoch = state.current_stop_epoch();
    ensure_daemon_locked(state, backend, hostname, start_epoch).await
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
    let _guard = state.lifecycle_lock.lock().await;
    let start_epoch = state.current_stop_epoch();
    let (base, token) = ensure_daemon_locked(&state, &backend, hostname.as_deref(), start_epoch).await?;
    let res = call_tsnet_json(
        &backend.client,
        reqwest::Method::POST,
        &base,
        &token,
        "/v1/start",
        None,
    )
    .await;
    if state.current_stop_epoch() != start_epoch {
        let _ = backend
            .client
            .post(format!("{base}/v1/stop"))
            .bearer_auth(&token)
            .timeout(Duration::from_millis(400))
            .send()
            .await;
        state.stop_all_blocking();
        return Err("隧道启动已被停止/急停取消".into());
    }
    res
}

#[tauri::command]
pub async fn tunnel_stop(
    state: tauri::State<'_, TunnelState>,
    backend: tauri::State<'_, BackendState>,
) -> Result<Value, String> {
    let _guard = state.lifecycle_lock.lock().await;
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
    // H6/M12: Bump stop_epoch immediately so any in-flight start/probe aborts and self-cleans;
    // immediately cut active listeners/processes, then serialize under `lifecycle_lock` for a
    // guaranteed final sweep and `enabled = false` persistence.
    state.bump_stop_epoch();
    if let Ok(cfg) = backend.config.lock() {
        let mut rcfg = load_remote_config(&cfg.data_root);
        rcfg.enabled = false;
        let _ = write_json_atomic_private(&remote_mcp_config_path(&cfg.data_root), &rcfg);
    }
    if let Some((base, token)) = current_daemon_endpoint(&state) {
        let _ = backend
            .client
            .post(format!("{base}/v1/stop"))
            .bearer_auth(&token)
            .timeout(Duration::from_millis(400))
            .send()
            .await;
        let _ = backend
            .client
            .post(format!("{base}/v1/shutdown"))
            .bearer_auth(&token)
            .timeout(Duration::from_millis(400))
            .send()
            .await;
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    state.stop_all_blocking();

    if let Ok(_guard) =
        tokio::time::timeout(Duration::from_millis(2500), state.lifecycle_lock.lock()).await
    {
        state.stop_all_blocking();
        if let Ok(cfg) = backend.config.lock() {
            let mut rcfg = load_remote_config(&cfg.data_root);
            rcfg.enabled = false;
            let _ = write_json_atomic_private(&remote_mcp_config_path(&cfg.data_root), &rcfg);
        }
    }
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
    #[serde(default)]
    pub modules: Option<Value>,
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
            modules: None,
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
    #[serde(default)]
    pub allowed_modules: Vec<String>,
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
    #[serde(default)]
    pub allowed_modules: Vec<String>,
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
        "{}.tmp.{}.{}",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
        std::process::id(),
        random_hex(6),
    ));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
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
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("无法原子更新文件（{}）：{e}", path.display()));
    }
    restrict_file_permissions(path);
    Ok(())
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
        if ok == 0 {
            return;
        }
        let user_sid = (*(buf.as_ptr() as *const SidAndAttributes)).sid;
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

/// Cross-process OS exclusive file lock shared with `console-mcp::remote_gateway::TokenFileLock` (M10).
/// Uses `<dataRoot>/remote-mcp/tokens.json.lock` so desktop UI and gateway RMW operations strictly serialize.
struct TokenFileLock {
    file: fs::File,
}

impl TokenFileLock {
    fn acquire(data_root: &str) -> Result<Self, String> {
        let dir = remote_mcp_dir(data_root);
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

fn with_tokens_file_lock<T, F>(data_root: &str, f: F) -> Result<T, String>
where
    F: FnOnce(&mut TokenStoreFile) -> Result<(T, bool), String>,
{
    let _lock = TokenFileLock::acquire(data_root)?;
    let mut store = load_token_store(data_root);
    let (res, dirty) = f(&mut store)?;
    if dirty {
        write_json_atomic_private(&remote_mcp_tokens_path(data_root), &store)?;
    }
    Ok(res)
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

/// Stop and remove `state.remote_mcp` ONLY if it still holds the exact `expected_pid` we spawned.
fn remove_remote_mcp_by_pid(state: &TunnelState, expected_pid: u32) -> bool {
    if let Ok(mut guard) = state.remote_mcp.lock() {
        let matches = guard
            .as_ref()
            .map(|p| p.child.id() == expected_pid)
            .unwrap_or(false);
        if matches {
            if let Some(mut proc) = guard.take() {
                proc.stop_blocking();
            }
            return true;
        }
    }
    false
}

async fn wait_remote_mcp_healthz(
    client: &reqwest::Client,
    state: &TunnelState,
    bind_addr: &str,
    expected_pid: u32,
    start_epoch: u64,
) -> Result<(), String> {
    let url = format!("http://{bind_addr}/healthz");
    for _ in 0..30 {
        if state.current_stop_epoch() != start_epoch {
            remove_remote_mcp_by_pid(state, expected_pid);
            return Err("远程 MCP 网关启动已被停止/急停取消".into());
        }
        {
            let mut guard = state.remote_mcp.lock().map_err(|e| e.to_string())?;
            if let Some(proc) = guard.as_mut() {
                if proc.child.id() != expected_pid {
                    return Err("远程 MCP 网关进程句柄已被替换，中止本次探活".into());
                }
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
                if state.current_stop_epoch() != start_epoch {
                    remove_remote_mcp_by_pid(state, expected_pid);
                    return Err("远程 MCP 网关启动已被停止/急停取消".into());
                }
                return Ok(());
            }
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    remove_remote_mcp_by_pid(state, expected_pid);
    Err(format!("等待远程 MCP 网关就绪超时（http://{bind_addr}/healthz）"))
}

async fn start_remote_mcp_locked(
    state: &TunnelState,
    backend: &BackendState,
    force_restart: bool,
) -> Result<RemoteMcpStatusDto, String> {
    let start_epoch = state.current_stop_epoch();
    let (exe_path, available) = resolve_local_service_bin(&backend.workspace_root, "console-mcp");
    if !available {
        return Err(format!("找不到 console-mcp 可执行文件（{exe_path}）"));
    }
    let inst = backend.config.lock().map_err(|e| e.to_string())?.clone();
    let mut cfg = load_remote_config(&inst.data_root);
    let maint_auth = read_local_maint_auth(&inst.data_root);

    if force_restart {
        // Fail-closed: MUST confirm uc-tsnet cleared the old proof target BEFORE stopping/replacing
        // the old gateway; if clear cannot be confirmed, keep the old gateway intact and fail visibly.
        clear_tsnet_proof_target_checked(state, &backend.client, false).await?;
        if let Ok(mut guard) = state.remote_mcp.lock() {
            if let Some(mut proc) = guard.take() {
                proc.stop_blocking();
            }
        }
    } else {
        let existing_live = {
            let mut found = None;
            if let Ok(mut guard) = state.remote_mcp.lock() {
                if let Some(proc) = guard.as_mut() {
                    if proc.is_alive() {
                        found = Some((
                            proc.bind_addr.clone(),
                            proc.exe_path.clone(),
                            proc.started_at_ms,
                        ));
                    } else {
                        *guard = None;
                    }
                }
            }
            found
        };
        if let Some((live_bind, live_exe, live_started)) = existing_live {
            let target_url = format!("http://{live_bind}");
            bind_tsnet_proof_target_or_rollback(state, &backend.client, &target_url, None, None)
                .await?;
            return Ok(RemoteMcpStatusDto {
                available: true,
                binary_path: live_exe,
                running: true,
                bind_addr: Some(live_bind),
                started_at_ms: Some(live_started),
                maint_auth_configured: maint_auth.is_some(),
                maint_owner_agent_id: maint_auth.as_ref().map(|a| a.agent_id.clone()),
                config: cfg,
            });
        }
    }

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
        .env("UC_MEMORY_V2_PORT", inst.memory_port.to_string())
        .env("MEDIA_PORT", inst.media_port.to_string())
        .env("GIT_PORT", inst.git_port.to_string())
        .env("CONSOLE_AGENT_ID", std_agent)
        .env("CONSOLE_TRUSTED_PROXY_SECRET", &state.proxy_secret)
        .env("CONSOLE_GATEWAY_ADMIN_TOKEN", &state.gateway_admin_token)
        .env_remove("CONSOLE_MAINTENANCE_TOKEN")
        .env_remove("CONSOLE_MAINT_AGENT_ID")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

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

    if state.current_stop_epoch() != start_epoch {
        return Err("远程 MCP 网关启动已被停止/急停取消".into());
    }

    state.remote_mcp_stderr.clear();
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动 console-mcp --http 失败：{e}"))?;
    if let Some(stderr) = child.stderr.take() {
        spawn_bounded_stderr_drainer(stderr, state.remote_mcp_stderr.clone());
    }
    let child_pid = child.id();
    if state.current_stop_epoch() != start_epoch {
        let _ = child.kill();
        let _ = child.wait();
        return Err("远程 MCP 网关启动已被停止/急停取消".into());
    }
    if let Err(e) = state.attach_job(&child) {
        let _ = child.kill();
        let _ = child.wait();
        cfg.enabled = false;
        let _ = write_json_atomic_private(&remote_mcp_config_path(&inst.data_root), &cfg);
        return Err(format!("绑定 console-mcp 到托管 Job Object 失败，已回滚停止：{e}"));
    }
    let started_at_ms = now_ms();
    *state.remote_mcp.lock().map_err(|e| e.to_string())? = Some(RemoteMcpProcess {
        child,
        bind_addr: bind_addr.clone(),
        exe_path: exe_path.clone(),
        started_at_ms,
    });

    if let Err(e) =
        wait_remote_mcp_healthz(&backend.client, state, &bind_addr, child_pid, start_epoch).await
    {
        remove_remote_mcp_by_pid(state, child_pid);
        cfg.enabled = false;
        let _ = write_json_atomic_private(&remote_mcp_config_path(&inst.data_root), &cfg);
        let tail = state.remote_mcp_stderr.recent_summary(2);
        return Err(if tail.is_empty() {
            e
        } else {
            format!("{e}（stderr：{tail}）")
        });
    }

    if state.current_stop_epoch() != start_epoch {
        remove_remote_mcp_by_pid(state, child_pid);
        cfg.enabled = false;
        let _ = write_json_atomic_private(&remote_mcp_config_path(&inst.data_root), &cfg);
        return Err("远程 MCP 网关启动已被停止/急停取消".into());
    }

    // M12: Bind uc-tsnet proof target FIRST (verifying exact 2xx confirmation) before marking ready;
    // if binding fails, rolls back the newly spawned gateway and persists enabled=false.
    let cfg_path = remote_mcp_config_path(&inst.data_root);
    let target_url = format!("http://{bind_addr}");
    bind_tsnet_proof_target_or_rollback(
        state,
        &backend.client,
        &target_url,
        Some(child_pid),
        Some((&cfg_path, &mut cfg)),
    )
    .await?;

    cfg.enabled = true;
    write_json_atomic_private(&cfg_path, &cfg)?;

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

    let prev_cfg = load_remote_config(&data_root);
    let cfg_path = remote_mcp_config_path(&data_root);
    let is_running = state
        .remote_mcp
        .lock()
        .ok()
        .and_then(|mut g| g.as_mut().map(|p| p.is_alive()))
        .unwrap_or(false);
    config.enabled = is_running;

    write_json_atomic_private(&cfg_path, &config)?;
    if is_running {
        // Restart child process so maintenance token injection/removal and toolkit flags take effect immediately.
        // If fail-closed clear fails before stopping old gateway, restore previous config on disk.
        match start_remote_mcp_locked(&state, &backend, true).await {
            Ok(status) => return Ok(status.config),
            Err(e) => {
                let still_running = state
                    .remote_mcp
                    .lock()
                    .ok()
                    .and_then(|mut g| g.as_mut().map(|p| p.is_alive()))
                    .unwrap_or(false);
                if still_running {
                    let _ = write_json_atomic_private(&cfg_path, &prev_cfg);
                }
                return Err(e);
            }
        }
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
    // Fail-closed: MUST confirm uc-tsnet cleared the proof target BEFORE releasing the gateway port;
    // if uc-tsnet cannot confirm clear, forcefully isolate/stop uc-tsnet first, then stop the gateway
    // and surface the error visibly.
    let clear_err = clear_tsnet_proof_target_checked(&state, &backend.client, true)
        .await
        .err();

    cfg.enabled = false;
    let _ = write_json_atomic_private(&remote_mcp_config_path(&data_root), &cfg);

    if let Ok(mut guard) = state.remote_mcp.lock() {
        if let Some(mut proc) = guard.take() {
            proc.stop_blocking();
        }
    }
    if let Some(err) = clear_err {
        return Err(err);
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
    with_tokens_file_lock(&data_root, |store| {
        let list = store
            .bearer_tokens
            .iter()
            .cloned()
            .map(|e| BearerTokenSummaryDto {
                id: e.id,
                label: e.label,
                scopes: if e.scopes.is_empty() {
                    default_standard_scopes()
                } else {
                    e.scopes
                },
                allowed_modules: e.allowed_modules,
                created_at_ms: e.created_at_ms,
                revoked: e.revoked_at_ms.is_some(),
                revoked_at_ms: e.revoked_at_ms,
            })
            .collect();
        Ok((list, false))
    })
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
    with_tokens_file_lock(&data_root, |store| {
        let id = format!("bt_{}", random_hex(6));
        let raw_token = format!("ucm_{}", random_hex(32));
        let created_at_ms = now_ms();
        store.bearer_tokens.push(BearerTokenEntry {
            id: id.clone(),
            label: clean_label.to_string(),
            token_hash: sha256_hex(raw_token.as_bytes()),
            scopes: scopes.clone(),
            allowed_modules: Vec::new(),
            created_at_ms,
            revoked_at_ms: None,
        });
        Ok((
            CreatedBearerTokenDto {
                id,
                label: clean_label.to_string(),
                scopes,
                token: raw_token,
                created_at_ms,
            },
            true,
        ))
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
    with_tokens_file_lock(&data_root, |store| {
        let mut found = false;
        for entry in &mut store.bearer_tokens {
            if entry.id == target && entry.revoked_at_ms.is_none() {
                entry.revoked_at_ms = Some(now_ms());
                found = true;
            }
        }
        Ok((found, found))
    })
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
    with_tokens_file_lock(&data_root, |store| {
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
        let allowed_modules = old.allowed_modules.clone();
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
            allowed_modules,
            created_at_ms,
            revoked_at_ms: None,
        });
        Ok((
            CreatedBearerTokenDto {
                id: new_id,
                label,
                scopes,
                token: raw_token,
                created_at_ms,
            },
            true,
        ))
    })
}

// ── Modular Remote MCP Hub Commands (Catalog, Apply/Reload, Probe, Client Permissions) ──

fn default_modules_value(enable_standard: bool, enable_maint: bool) -> Value {
    json!({
        "builtins": {
            "uc.console": {
                "enabled": enable_standard,
                "enabledTools": ["now", "console_status", "console_whoami"],
                "readOnly": false,
                "lazy": false
            },
            "uc.memory": {
                "enabled": enable_standard,
                "enabledTools": ["memory_search", "memory_get", "memory_list", "memory_write", "memory_edit", "pool_search", "pool_write", "memory_call"],
                "readOnly": false,
                "lazy": false
            },
            "uc.office": {
                "enabled": enable_standard,
                "enabledTools": ["office_call"],
                "readOnly": false,
                "lazy": false
            },
            "uc.maint": {
                "enabled": enable_maint,
                "enabledTools": ["maint_status", "maint_claim", "maint_apply", "maint_category_register", "maint_static_reclassify", "maint_static_merge", "transcript_search", "transcript_context", "memory_get", "memory_search"],
                "readOnly": false,
                "lazy": false
            },
            "uc.git": {
                "enabled": false,
                "enabledTools": ["git_ops", "git_call"],
                "readOnly": true,
                "lazy": true
            },
            "uc.media": {
                "enabled": false,
                "enabledTools": ["media_ops", "media_call", "browser_control"],
                "readOnly": true,
                "lazy": true
            },
            "uc.garden": {
                "enabled": false,
                "enabledTools": ["garden_read", "garden_write", "garden_presence"],
                "readOnly": false,
                "lazy": true
            }
        },
        "custom": []
    })
}

fn is_garden_extension_installed(workspace_root: &Path) -> bool {
    let mut candidates = Vec::new();
    if let Ok(env_dir) = std::env::var("UC_EXTENSIONS_DIR") {
        let t = env_dir.trim();
        if !t.is_empty() {
            candidates.push(PathBuf::from(t).join("vr-garden").join("extension.json"));
        }
    }
    candidates.push(
        workspace_root
            .join("extensions")
            .join("vr-garden")
            .join("extension.json"),
    );
    candidates.iter().any(|p| p.is_file())
}

fn offline_builtin_catalog(workspace_root: &Path) -> Value {
    let mut items = vec![
        json!({
            "id": "uc.console",
            "name": "控制台与身份",
            "requiresMaintAuth": false,
            "supportsReadOnly": false,
            "tools": [
                { "name": "now", "defaultEnabled": true, "highRisk": false, "summary": "当前时间" },
                { "name": "console_status", "defaultEnabled": true, "highRisk": false, "summary": "控制台与子服务状态" },
                { "name": "console_whoami", "defaultEnabled": true, "highRisk": false, "summary": "当前成员身份与绑定" },
                { "name": "console_list_agents", "defaultEnabled": false, "highRisk": false, "summary": "列出已注册成员" },
                { "name": "console_list_sessions", "defaultEnabled": false, "highRisk": false, "summary": "列出已登记会话" },
                { "name": "console_ensure", "defaultEnabled": false, "highRisk": true, "summary": "拉起控制台后端服务" },
                { "name": "open_account", "defaultEnabled": false, "highRisk": true, "summary": "创建新成员账号与记忆层" },
                { "name": "console_register_session", "defaultEnabled": false, "highRisk": true, "summary": "登记宿主会话" },
                { "name": "console_bind_session", "defaultEnabled": false, "highRisk": true, "summary": "绑定会话到办公室/扩展" },
                { "name": "console_unbind_session", "defaultEnabled": false, "highRisk": true, "summary": "解除会话绑定" },
                { "name": "console_switch_session", "defaultEnabled": false, "highRisk": true, "summary": "请求宿主切换会话" },
                { "name": "console_remove_agent", "defaultEnabled": false, "highRisk": true, "summary": "删除成员身份卡与绑定" }
            ]
        }),
        json!({
            "id": "uc.memory",
            "name": "记忆库",
            "requiresMaintAuth": false,
            "supportsReadOnly": false,
            "tools": [
                { "name": "memory_search", "defaultEnabled": true, "highRisk": false, "summary": "语义与关键词检索记忆" },
                { "name": "memory_get", "defaultEnabled": true, "highRisk": false, "summary": "读取单条记忆全文" },
                { "name": "memory_list", "defaultEnabled": true, "highRisk": false, "summary": "列举类目或记忆清单" },
                { "name": "memory_write", "defaultEnabled": true, "highRisk": false, "summary": "写入新记忆条目" },
                { "name": "memory_edit", "defaultEnabled": true, "highRisk": false, "summary": "编辑已有记忆条目" },
                { "name": "pool_search", "defaultEnabled": true, "highRisk": false, "summary": "检索短期竞争档" },
                { "name": "pool_write", "defaultEnabled": true, "highRisk": false, "summary": "写入短期竞争档" },
                { "name": "memory_call", "defaultEnabled": true, "highRisk": false, "summary": "记忆快捷操作（白名单）" },
                { "name": "transcript_search", "defaultEnabled": false, "highRisk": true, "summary": "检索对话原话记录" },
                { "name": "transcript_context", "defaultEnabled": false, "highRisk": true, "summary": "读取原话前后文" },
                { "name": "episodic_draft", "defaultEnabled": false, "highRisk": false, "summary": "写入私有情景草稿" },
                { "name": "memory_budget", "defaultEnabled": false, "highRisk": false, "summary": "查看或调整注入预算" },
                { "name": "feel", "defaultEnabled": false, "highRisk": false, "summary": "上报成员情绪事件" }
            ]
        }),
        json!({
            "id": "uc.office",
            "name": "办公室",
            "requiresMaintAuth": false,
            "supportsReadOnly": false,
            "tools": [
                { "name": "office_call", "defaultEnabled": true, "highRisk": false, "summary": "办公室 v2 统一入口（白名单）" }
            ]
        }),
        json!({
            "id": "uc.maint",
            "name": "记忆维护（专用）",
            "requiresMaintAuth": true,
            "supportsReadOnly": false,
            "tools": [
                { "name": "maint_status", "defaultEnabled": true, "highRisk": false, "summary": "巡检维护队列与闸门" },
                { "name": "maint_claim", "defaultEnabled": true, "highRisk": true, "summary": "领取维护任务租约" },
                { "name": "maint_apply", "defaultEnabled": true, "highRisk": true, "summary": "提交维护整理结果" },
                { "name": "maint_category_register", "defaultEnabled": true, "highRisk": true, "summary": "登记正式静态记忆类目" },
                { "name": "maint_static_reclassify", "defaultEnabled": true, "highRisk": true, "summary": "批量调整静态记忆分类" },
                { "name": "maint_static_merge", "defaultEnabled": true, "highRisk": true, "summary": "同范围原子合并静态记忆" },
                { "name": "transcript_search", "defaultEnabled": true, "highRisk": true, "summary": "检索对话原话记录" },
                { "name": "transcript_context", "defaultEnabled": true, "highRisk": true, "summary": "读取原话前后文" },
                { "name": "memory_get", "defaultEnabled": true, "highRisk": false, "summary": "读取单条记忆全文" },
                { "name": "memory_search", "defaultEnabled": true, "highRisk": false, "summary": "语义与关键词检索记忆" }
            ]
        }),
        json!({
            "id": "uc.git",
            "name": "Git 仓库",
            "requiresMaintAuth": false,
            "supportsReadOnly": true,
            "tools": [
                { "name": "git_ops", "defaultEnabled": true, "highRisk": false, "summary": "查看 Git 支持的操作表" },
                { "name": "git_call", "defaultEnabled": true, "highRisk": true, "summary": "执行 Git 查询或提交推送" }
            ]
        }),
        json!({
            "id": "uc.media",
            "name": "媒体账号（B 站/抖音）",
            "requiresMaintAuth": false,
            "supportsReadOnly": true,
            "tools": [
                { "name": "media_ops", "defaultEnabled": true, "highRisk": false, "summary": "查询媒体模块在某平台的能力与限制" },
                { "name": "media_call", "defaultEnabled": true, "highRisk": true, "summary": "调用媒体模块只读业务操作" },
                { "name": "browser_control", "defaultEnabled": true, "highRisk": true, "summary": "媒体实例受限页面控制" }
            ]
        }),
    ];
    if is_garden_extension_installed(workspace_root) {
        items.push(json!({
            "id": "uc.garden",
            "name": "场景扩展",
            "requiresMaintAuth": false,
            "supportsReadOnly": false,
            "tools": [
                { "name": "garden_read", "defaultEnabled": true, "highRisk": false, "summary": "读取场景状态" },
                { "name": "garden_write", "defaultEnabled": true, "highRisk": false, "summary": "执行场景动作" },
                { "name": "garden_presence", "defaultEnabled": true, "highRisk": false, "summary": "进入或离开场景" }
            ]
        }));
    }
    Value::Array(items)
}

fn read_owner_consent_key(data_root: &str) -> Option<String> {
    let path = remote_mcp_dir(data_root).join("owner-consent.key");
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.len() >= 16 {
        Some(trimmed.to_string())
    } else {
        None
    }
}

const RESERVED_TOOL_PREFIXES: &[&str] = &[
    "uc.", "uc_", "uc-", "console_", "memory_", "office_", "maint_", "git_", "media_", "browser_control",
    "garden_", "pool_", "hub_",
];

fn validate_single_custom_module(m: &mut serde_json::Map<String, Value>, self_port: u16, blocked_ports: &[u16]) -> Result<(String, String), String> {
    let id = m
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if id.is_empty()
        || id.len() > 32
        || id == "uc"
        || id.starts_with("uc.")
        || !id
            .bytes()
            .enumerate()
            .all(|(i, b)| {
                b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || (i > 0 && (b == b'-' || b == b'_'))
            })
    {
        return Err(format!("自定义模块 ID `{id}` 非法（仅允许小写字母/数字/-/_，且不可用 uc 前缀）"));
    }
    m.insert("id".into(), json!(id));

    let prefix = m
        .get("toolPrefix")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{id}__"));
    if prefix.len() > 40
        || !prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
    {
        return Err(format!("工具前缀 `{prefix}` 包含非法字符或过长"));
    }
    let lower_prefix = prefix.to_ascii_lowercase();
    if RESERVED_TOOL_PREFIXES
        .iter()
        .any(|res| lower_prefix.starts_with(res) || lower_prefix == res.trim_end_matches(&['_', '-', '.'][..]))
    {
        return Err(format!("工具前缀 `{prefix}` 与内置保留前缀冲突"));
    }
    m.insert("toolPrefix".into(), json!(prefix));

    let transport = m
        .get("transport")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match transport.as_str() {
        "stdio" => {
            let cmd = m
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if cmd.is_empty() {
                return Err(format!("Stdio 模块 `{id}` 必须填写启动命令"));
            }
        }
        "http" => {
            let url_str = m.get("url").and_then(Value::as_str).unwrap_or("").trim();
            let parsed = reqwest::Url::parse(url_str)
                .map_err(|e| format!("HTTP 模块 `{id}` URL 无效：{e}"))?;
            if parsed.scheme() != "http" && parsed.scheme() != "https" {
                return Err(format!("HTTP 模块 `{id}` 仅支持 http/https"));
            }
            let host = parsed.host_str().unwrap_or("");
            let loopback = host.eq_ignore_ascii_case("localhost")
                || host == "127.0.0.1"
                || host == "[::1]"
                || host == "::1";
            if !loopback {
                return Err(format!(
                    "HTTP 外部模块 `{id}` 仅允许连接本机回环地址，拒绝 `{host}`"
                ));
            }
            let target_port = parsed.port_or_known_default().unwrap_or(80);
            if self_port != 0 && target_port == self_port {
                return Err(format!(
                    "HTTP 外部模块 `{id}` 不能指向网关自身端口 {self_port}"
                ));
            }
            if blocked_ports.contains(&target_port) {
                return Err(format!(
                    "HTTP 外部模块 `{id}` 不能指向受保护的内部服务端口 {target_port}"
                ));
            }
        }
        other => return Err(format!("模块 `{id}` 传输协议无效：`{other}`")),
    }
    Ok((id, prefix))
}

fn known_builtin_tools(mod_id: &str) -> &'static [&'static str] {
    match mod_id {
        "uc.console" => &[
            "now",
            "console_status",
            "console_whoami",
            "console_list_agents",
            "console_list_sessions",
            "console_ensure",
            "open_account",
            "console_register_session",
            "console_bind_session",
            "console_unbind_session",
            "console_switch_session",
            "console_remove_agent",
        ],
        "uc.memory" => &[
            "memory_search",
            "memory_get",
            "memory_list",
            "memory_write",
            "memory_edit",
            "pool_search",
            "pool_write",
            "memory_call",
            "transcript_search",
            "transcript_context",
            "episodic_draft",
            "memory_budget",
            "feel",
        ],
        "uc.office" => &["office_call"],
        "uc.maint" => &[
            "maint_status",
            "maint_claim",
            "maint_apply",
            "maint_category_register",
            "maint_static_reclassify",
            "maint_static_merge",
            "transcript_search",
            "transcript_context",
            "memory_get",
            "memory_search",
        ],
        "uc.git" => &["git_ops", "git_call"],
        "uc.media" => &["media_ops", "media_call", "browser_control"],
        "uc.garden" => &["garden_read", "garden_write", "garden_presence"],
        _ => &[],
    }
}

/// Mirror `console_mcp::hub_modules::HubModulesConfig::normalize` on the desktop side
/// so legacy modules (e.g. `uc.bili`/`uc.douyin`) and removed tools (e.g. v1 `office_*`)
/// are stripped from both UI snapshots and persisted `remote-mcp/config.json`.
fn normalize_builtin_modules_value(
    mods: &mut Value,
    enable_standard: bool,
    enable_maint: bool,
) {
    let Some(obj) = mods.as_object_mut() else {
        return;
    };
    let defaults = default_modules_value(enable_standard, enable_maint);
    let Some(default_builtins) = defaults.get("builtins").and_then(Value::as_object) else {
        return;
    };
    if !obj.get("builtins").is_some_and(Value::is_object) {
        obj.insert("builtins".into(), Value::Object(default_builtins.clone()));
    }
    let Some(builtins) = obj.get_mut("builtins").and_then(Value::as_object_mut) else {
        return;
    };
    builtins.retain(|k, _| default_builtins.contains_key(k));
    for (mod_id, def_val) in default_builtins {
        let entry = builtins
            .entry(mod_id.clone())
            .or_insert_with(|| def_val.clone());
        let allowed = known_builtin_tools(mod_id);
        if let Some(entry_obj) = entry.as_object_mut() {
            let enabled_set: std::collections::HashSet<String> = entry_obj
                .get("enabledTools")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let filtered: Vec<Value> = allowed
                .iter()
                .filter(|t| enabled_set.contains(**t))
                .map(|t| Value::String((*t).to_string()))
                .collect();
            entry_obj.insert("enabledTools".into(), Value::Array(filtered));
        }
    }
}

fn validate_and_sync_modules(
    cfg: &mut RemoteGatewayConfigDto,
    blocked_ports: &[u16],
) -> Result<(), String> {
    let enable_standard = cfg.enable_standard_toolkit;
    let enable_maint = cfg.enable_maint_toolkit;
    let Some(mods) = cfg.modules.as_mut() else {
        return Ok(());
    };
    if !mods.is_object() {
        return Err("modules 配置必须是 JSON 对象".into());
    }
    normalize_builtin_modules_value(mods, enable_standard, enable_maint);
    let Some(obj) = mods.as_object_mut() else {
        return Err("modules 配置必须是 JSON 对象".into());
    };
    let mut maint_enabled = false;
    let mut non_maint_enabled = false;

    if let Some(builtins) = obj.get("builtins").and_then(Value::as_object) {
        for (id, entry) in builtins {
            let enabled = entry
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let tools_non_empty = entry
                .get("enabledTools")
                .and_then(Value::as_array)
                .map(|a| !a.is_empty())
                .unwrap_or(false);
            if id == "uc.maint" {
                maint_enabled = enabled;
            } else if enabled && tools_non_empty {
                non_maint_enabled = true;
            }
        }
    }

    if let Some(custom_arr) = obj.get_mut("custom").and_then(Value::as_array_mut) {
        if custom_arr.len() > 32 {
            return Err("自定义外部模块数量不能超过 32 个".into());
        }
        let mut seen_ids = std::collections::HashSet::new();
        let mut seen_prefixes = std::collections::HashSet::new();
        for item in custom_arr.iter_mut() {
            let Some(m) = item.as_object_mut() else {
                return Err("自定义模块项格式无效".into());
            };
            let (id, prefix) = validate_single_custom_module(m, cfg.port, blocked_ports)?;
            if !seen_ids.insert(id.clone()) {
                return Err(format!("存在重复的自定义模块 ID：`{id}`"));
            }
            if !seen_prefixes.insert(prefix.clone()) {
                return Err(format!("工具前缀 `{prefix}` 重复"));
            }

            if m.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
                non_maint_enabled = true;
            }
        }
    }

    cfg.enable_maint_toolkit = maint_enabled;
    cfg.enable_standard_toolkit = non_maint_enabled;
    Ok(())
}

fn summarize_oauth_clients(data_root: &str, cfg: &RemoteGatewayConfigDto) -> Vec<Value> {
    let store = load_token_store(data_root);
    let now = now_ms();
    store
        .oauth_clients
        .iter()
        .filter_map(|c| {
            let cid = c.get("clientId").and_then(Value::as_str)?;
            let name = c
                .get("clientName")
                .and_then(Value::as_str)
                .unwrap_or("Remote MCP Client");
            let created_at_ms = c.get("createdAtMs").and_then(Value::as_i64).unwrap_or(0);
            let allowed_modules = c
                .get("allowedModules")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let active_tokens = store
                .access_tokens
                .iter()
                .filter(|t| {
                    t.get("clientId").and_then(Value::as_str) == Some(cid)
                        && !t.get("revoked").and_then(Value::as_bool).unwrap_or(false)
                        && t.get("expiresAtMs").and_then(Value::as_i64).unwrap_or(0) > now
                })
                .count();
            let active_refresh = store
                .refresh_tokens
                .iter()
                .filter(|t| {
                    t.get("clientId").and_then(Value::as_str) == Some(cid)
                        && !t.get("revoked").and_then(Value::as_bool).unwrap_or(false)
                        && t.get("expiresAtMs").and_then(Value::as_i64).unwrap_or(0) > now
                })
                .count();
            let allow_maint = cfg.allowed_maint_client_ids.iter().any(|x| x == cid);
            Some(json!({
                "clientId": cid,
                "clientName": name,
                "createdAtMs": created_at_ms,
                "allowedModules": allowed_modules,
                "allowMaint": allow_maint,
                "activeAccessTokens": active_tokens,
                "activeRefreshTokens": active_refresh,
            }))
        })
        .collect()
}

fn list_bearer_summaries(data_root: &str) -> Vec<BearerTokenSummaryDto> {
    let store = load_token_store(data_root);
    store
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
            allowed_modules: e.allowed_modules,
            created_at_ms: e.created_at_ms,
            revoked: e.revoked_at_ms.is_some(),
            revoked_at_ms: e.revoked_at_ms,
        })
        .collect()
}

async fn fetch_gateway_admin_json(
    client: &reqwest::Client,
    bind_addr: &str,
    admin_token: &str,
    method: reqwest::Method,
    path: &str,
    body: Option<Value>,
) -> Result<Value, String> {
    let url = format!("http://{bind_addr}{path}");
    let mut req = client
        .request(method, &url)
        .timeout(Duration::from_secs(35))
        .header("X-UC-Admin-Token", admin_token);
    if let Some(b) = body {
        req = req.json(&b);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("连接远程网关管理接口失败：{e}"))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("网关管理接口返回 {}：{text}", status.as_u16()));
    }
    serde_json::from_str(&text).map_err(|e| format!("解析网关管理响应失败：{e}"))
}

async fn build_hub_snapshot(
    state: &TunnelState,
    backend: &BackendState,
) -> Result<Value, String> {
    let (exe_path, available) = resolve_local_service_bin(&backend.workspace_root, "console-mcp");
    let data_root = backend
        .config
        .lock()
        .map_err(|e| e.to_string())?
        .data_root
        .clone();
    let mut cfg = load_remote_config(&data_root);
    if cfg.modules.is_none() {
        cfg.modules = Some(default_modules_value(
            cfg.enable_standard_toolkit,
            cfg.enable_maint_toolkit,
        ));
    }
    if let Some(ref mut mods) = cfg.modules {
        normalize_builtin_modules_value(mods, cfg.enable_standard_toolkit, cfg.enable_maint_toolkit);
    }
    let maint_auth = read_local_maint_auth(&data_root);

    let (running, bind_addr, started_at_ms) = {
        let mut r = false;
        let mut addr = None;
        let mut started = None;
        if let Ok(mut guard) = state.remote_mcp.lock() {
            if let Some(proc) = guard.as_mut() {
                if proc.is_alive() {
                    r = true;
                    addr = Some(proc.bind_addr.clone());
                    started = Some(proc.started_at_ms);
                } else {
                    *guard = None;
                }
            }
        }
        (r, addr, started)
    };

    let live_admin = if let Some(ref addr) = bind_addr {
        fetch_gateway_admin_json(
            &backend.client,
            addr,
            &state.gateway_admin_token,
            reqwest::Method::GET,
            "/_admin/modules/status",
            None,
        )
        .await
        .ok()
    } else {
        None
    };

    let builtin_catalog = live_admin
        .as_ref()
        .and_then(|v| v.get("builtinCatalog").cloned())
        .unwrap_or_else(|| offline_builtin_catalog(&backend.workspace_root));

    let external_statuses = live_admin
        .as_ref()
        .and_then(|v| v.get("externalStatuses").cloned())
        .unwrap_or_else(|| {
            let custom = cfg
                .modules
                .as_ref()
                .and_then(|m| m.get("custom"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let list: Vec<Value> = custom
                .into_iter()
                .map(|c| {
                    let id = c.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                    let prefix = c
                        .get("toolPrefix")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("{id}__"));
                    json!({
                        "id": id,
                        "name": c.get("name").and_then(Value::as_str).unwrap_or(""),
                        "enabled": c.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                        "transport": c.get("transport").and_then(Value::as_str).unwrap_or("stdio"),
                        "status": "stopped",
                        "error": Value::Null,
                        "toolPrefix": prefix,
                        "totalTools": 0,
                        "enabledTools": 0,
                        "tools": [],
                        "lastSyncMs": 0
                    })
                })
                .collect();
            Value::Array(list)
        });

    let (resident_tools_count, folded_tools_count) = match (
        live_admin
            .as_ref()
            .and_then(|v| v.get("residentToolsCount").and_then(Value::as_u64)),
        live_admin
            .as_ref()
            .and_then(|v| v.get("foldedToolsCount").and_then(Value::as_u64)),
    ) {
        (Some(r), Some(f)) => (r, f),
        _ => {
            let mut r = 0u64;
            let mut f = 0u64;
            if let Some(builtins) = cfg
                .modules
                .as_ref()
                .and_then(|m| m.get("builtins"))
                .and_then(Value::as_object)
            {
                for (id, b) in builtins {
                    if id != "uc.maint"
                        && b.get("enabled").and_then(Value::as_bool).unwrap_or(false)
                    {
                        let cnt = b
                            .get("enabledTools")
                            .and_then(Value::as_array)
                            .map(|a| a.len() as u64)
                            .unwrap_or(0);
                        if b.get("lazy").and_then(Value::as_bool).unwrap_or(false) {
                            f += cnt;
                        } else {
                            r += cnt;
                        }
                    }
                }
            }
            (r, f)
        }
    };
    let std_tools_count = live_admin
        .as_ref()
        .and_then(|v| v.get("standardToolsCount").and_then(Value::as_u64))
        .unwrap_or(resident_tools_count + folded_tools_count);

    let maint_tools_count = live_admin
        .as_ref()
        .and_then(|v| v.get("maintToolsCount").and_then(Value::as_u64))
        .unwrap_or_else(|| {
            if cfg.enable_maint_toolkit && maint_auth.is_some() {
                cfg.modules
                    .as_ref()
                    .and_then(|m| m.get("builtins"))
                    .and_then(|b| b.get("uc.maint"))
                    .and_then(|m| m.get("enabledTools"))
                    .and_then(Value::as_array)
                    .map(|a| a.len() as u64)
                    .unwrap_or(0)
            } else {
                0
            }
        });

    let bearer_tokens = list_bearer_summaries(&data_root);
    let oauth_clients = summarize_oauth_clients(&data_root, &cfg);
    let owner_consent_code = read_owner_consent_key(&data_root);

    Ok(json!({
        "available": available,
        "binaryPath": exe_path,
        "running": running,
        "bindAddr": bind_addr,
        "startedAtMs": started_at_ms,
        "maintAuthConfigured": maint_auth.is_some(),
        "maintOwnerAgentId": maint_auth.map(|a| a.agent_id),
        "ownerConsentCode": owner_consent_code,
        "config": cfg,
        "builtinCatalog": builtin_catalog,
        "externalStatuses": external_statuses,
        "standardToolsCount": std_tools_count,
        "residentToolsCount": resident_tools_count,
        "foldedToolsCount": folded_tools_count,
        "maintToolsCount": maint_tools_count,
        "bearerTokens": bearer_tokens,
        "oauthClients": oauth_clients,
    }))
}

#[tauri::command]
pub async fn remote_mcp_hub_snapshot(
    state: tauri::State<'_, TunnelState>,
    backend: tauri::State<'_, BackendState>,
) -> Result<Value, String> {
    build_hub_snapshot(&state, &backend).await
}

#[tauri::command]
pub async fn remote_mcp_hub_apply(
    state: tauri::State<'_, TunnelState>,
    backend: tauri::State<'_, BackendState>,
    mut config: RemoteGatewayConfigDto,
    force_reload: Option<bool>,
) -> Result<Value, String> {
    let _guard = state.lifecycle_lock.lock().await;
    validate_remote_config(&mut config)?;
    let (data_root, blocked_ports) = {
        let inst = backend.config.lock().map_err(|e| e.to_string())?;
        (inst.data_root.clone(), blocked_ports_for(&inst))
    };
    validate_and_sync_modules(&mut config, &blocked_ports)?;
    let prev_cfg = load_remote_config(&data_root);
    let cfg_path = remote_mcp_config_path(&data_root);

    let live_bind = state
        .remote_mcp
        .lock()
        .ok()
        .and_then(|mut g| {
            g.as_mut()
                .and_then(|p| if p.is_alive() { Some(p.bind_addr.clone()) } else { None })
        });
    let is_running = live_bind.is_some();
    config.enabled = is_running;
    write_json_atomic_private(&cfg_path, &config)?;

    if let Some(bind_addr) = live_bind {
        let needs_restart = prev_cfg.enable_maint_toolkit != config.enable_maint_toolkit
            || prev_cfg.bind_host != config.bind_host
            || prev_cfg.port != config.port
            || prev_cfg.public_base_url != config.public_base_url
            || prev_cfg.standard_agent_id != config.standard_agent_id
            || prev_cfg.maint_agent_id != config.maint_agent_id;

        if needs_restart {
            if let Err(e) = start_remote_mcp_locked(&state, &backend, true).await {
                let still_running = state
                    .remote_mcp
                    .lock()
                    .ok()
                    .and_then(|mut g| g.as_mut().map(|p| p.is_alive()))
                    .unwrap_or(false);
                if still_running {
                    let _ = write_json_atomic_private(&cfg_path, &prev_cfg);
                }
                return Err(e);
            }
        } else {
            let _ = fetch_gateway_admin_json(
                &backend.client,
                &bind_addr,
                &state.gateway_admin_token,
                reqwest::Method::POST,
                "/_admin/modules/reload",
                Some(json!({ "force": force_reload.unwrap_or(false) })),
            )
            .await?;
        }
    }

    drop(_guard);
    build_hub_snapshot(&state, &backend).await
}

#[tauri::command]
pub async fn remote_mcp_hub_probe(
    state: tauri::State<'_, TunnelState>,
    backend: tauri::State<'_, BackendState>,
    mut module: Value,
) -> Result<Value, String> {
    let blocked_ports = {
        let inst = backend.config.lock().map_err(|e| e.to_string())?;
        blocked_ports_for(&inst)
    };
    let Some(obj) = module.as_object_mut() else {
        return Err("module 配置必须是 JSON 对象".into());
    };
    validate_single_custom_module(obj, 0, &blocked_ports)?;

    let live_bind = state
        .remote_mcp
        .lock()
        .ok()
        .and_then(|mut g| {
            g.as_mut()
                .and_then(|p| if p.is_alive() { Some(p.bind_addr.clone()) } else { None })
        });
    if let Some(bind_addr) = live_bind {
        return fetch_gateway_admin_json(
            &backend.client,
            &bind_addr,
            &state.gateway_admin_token,
            reqwest::Method::POST,
            "/_admin/modules/probe",
            Some(module),
        )
        .await;
    }

    // Offline fallback: run `console-mcp --probe-module` directly so users can probe before starting gateway.
    let (exe_path, available) = resolve_local_service_bin(&backend.workspace_root, "console-mcp");
    if !available {
        return Err(format!("找不到 console-mcp 可执行文件（{exe_path}）"));
    }
    let payload = serde_json::to_vec(&module).map_err(|e| e.to_string())?;
    let out = tokio::task::spawn_blocking(move || -> Result<Value, String> {
        let mut cmd = Command::new(&exe_path);
        cmd.arg("--probe-module")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(target_os = "windows")]
        cmd.creation_flags(CREATE_NO_WINDOW);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("启动探测进程失败：{e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(&payload);
        }
        let stdout_pipe = child.stdout.take();
        let reader_handle = std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut s) = stdout_pipe {
                use std::io::Read;
                let _ = s.read_to_end(&mut buf);
            }
            buf
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            match child.try_wait() {
                Ok(Some(_status)) => break,
                Ok(None) => {
                    if std::time::Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        let _ = reader_handle.join();
                        return Err("探测子进程超时（30s）".to_string());
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader_handle.join();
                    return Err(format!("等待探测结果失败：{e}"));
                }
            }
        }
        let stdout_bytes = reader_handle.join().unwrap_or_default();
        let text = String::from_utf8_lossy(&stdout_bytes);
        serde_json::from_str::<Value>(text.trim())
            .map_err(|e| format!("解析探测结果失败：{e}"))
    })
    .await
    .map_err(|e| format!("探测任务异常：{e}"))??;
    Ok(out)
}

#[tauri::command]
pub fn remote_mcp_token_set_modules(
    backend: tauri::State<'_, BackendState>,
    id: String,
    allowed_modules: Vec<String>,
) -> Result<bool, String> {
    let target = id.trim();
    if target.is_empty() {
        return Err("令牌 ID 不能为空".into());
    }
    let cleaned: Vec<String> = allowed_modules
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let data_root = backend
        .config
        .lock()
        .map_err(|e| e.to_string())?
        .data_root
        .clone();
    with_tokens_file_lock(&data_root, |store| {
        if let Some(entry) = store.bearer_tokens.iter_mut().find(|e| e.id == target) {
            entry.allowed_modules = cleaned;
            Ok((true, true))
        } else {
            Ok((false, false))
        }
    })
}

#[tauri::command]
pub async fn remote_mcp_oauth_client_set_modules(
    state: tauri::State<'_, TunnelState>,
    backend: tauri::State<'_, BackendState>,
    client_id: String,
    allowed_modules: Vec<String>,
    allow_maint: Option<bool>,
) -> Result<bool, String> {
    let target = client_id.trim().to_string();
    if target.is_empty() {
        return Err("客户端 ID 不能为空".into());
    }
    let cleaned: Vec<String> = allowed_modules
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let _guard = state.lifecycle_lock.lock().await;
    let data_root = backend
        .config
        .lock()
        .map_err(|e| e.to_string())?
        .data_root
        .clone();

    let updated = with_tokens_file_lock(&data_root, |store| {
        let mut found = false;
        for c in &mut store.oauth_clients {
            if c.get("clientId").and_then(Value::as_str) == Some(target.as_str()) {
                if let Some(obj) = c.as_object_mut() {
                    obj.insert("allowedModules".into(), json!(cleaned));
                    found = true;
                }
            }
        }
        Ok((found, found))
    })?;

    if let Some(allow_m) = allow_maint {
        let mut cfg = load_remote_config(&data_root);
        let exists = cfg.allowed_maint_client_ids.iter().any(|x| x == &target);
        if allow_m && !exists {
            cfg.allowed_maint_client_ids.push(target);
            write_json_atomic_private(&remote_mcp_config_path(&data_root), &cfg)?;
        } else if !allow_m && exists {
            cfg.allowed_maint_client_ids.retain(|x| x != &target);
            write_json_atomic_private(&remote_mcp_config_path(&data_root), &cfg)?;
        }
    }

    Ok(updated)
}

#[tauri::command]
pub async fn remote_mcp_oauth_client_revoke(
    state: tauri::State<'_, TunnelState>,
    backend: tauri::State<'_, BackendState>,
    client_id: String,
    remove_client: Option<bool>,
) -> Result<usize, String> {
    let target = client_id.trim().to_string();
    if target.is_empty() {
        return Err("客户端 ID 不能为空".into());
    }
    let _guard = state.lifecycle_lock.lock().await;
    let data_root = backend
        .config
        .lock()
        .map_err(|e| e.to_string())?
        .data_root
        .clone();
    let remove = remove_client.unwrap_or(false);
    let revoked_cnt = with_tokens_file_lock(&data_root, |store| {
        let mut cnt = 0usize;
        for t in &mut store.access_tokens {
            if t.get("clientId").and_then(Value::as_str) == Some(target.as_str())
                && !t.get("revoked").and_then(Value::as_bool).unwrap_or(false)
            {
                if let Some(obj) = t.as_object_mut() {
                    obj.insert("revoked".into(), json!(true));
                    cnt += 1;
                }
            }
        }
        for t in &mut store.refresh_tokens {
            if t.get("clientId").and_then(Value::as_str) == Some(target.as_str())
                && !t.get("revoked").and_then(Value::as_bool).unwrap_or(false)
            {
                if let Some(obj) = t.as_object_mut() {
                    obj.insert("revoked".into(), json!(true));
                    cnt += 1;
                }
            }
        }
        let mut changed = cnt > 0;
        if remove {
            let before = store.oauth_clients.len();
            store
                .oauth_clients
                .retain(|c| c.get("clientId").and_then(Value::as_str) != Some(target.as_str()));
            if store.oauth_clients.len() != before {
                changed = true;
            }
        }
        Ok((cnt, changed))
    })?;
    if remove {
        let mut cfg = load_remote_config(&data_root);
        let before = cfg.allowed_maint_client_ids.len();
        cfg.allowed_maint_client_ids.retain(|x| x != &target);
        if cfg.allowed_maint_client_ids.len() != before {
            let _ = write_json_atomic_private(&remote_mcp_config_path(&data_root), &cfg);
        }
    }
    Ok(revoked_cnt)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "uc_tunnel_test_{tag}_{}_{}",
            std::process::id(),
            random_hex(6)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn blocked_ports_covers_all_internal_services() {
        let cfg = InstanceConfig {
            data_root: String::new(),
            models_root: String::new(),
            control_port: 19395,
            office_port: 8787,
            memory_port: 19391,
            media_port: 19394,
            git_port: 19394,
        };
        let blocked = blocked_ports_for(&cfg);
        assert_eq!(blocked, vec![8787, 19391, 19394, 19395]);
    }

    #[test]
    fn tokens_file_lock_serializes_concurrent_create_and_revoke() {
        let dir = test_temp_dir("m10_lock");
        let root = dir.to_string_lossy().to_string();

        // Seed one token to revoke concurrently while other threads create tokens.
        let seed_id = with_tokens_file_lock(&root, |store| {
            store.bearer_tokens.push(BearerTokenEntry {
                id: "bt_seed".into(),
                label: "seed".into(),
                token_hash: sha256_hex(b"seed-tok"),
                scopes: default_standard_scopes(),
                allowed_modules: Vec::new(),
                created_at_ms: 1,
                revoked_at_ms: None,
            });
            Ok(("bt_seed".to_string(), true))
        })
        .unwrap();

        let mut handles = Vec::new();
        for i in 0..8 {
            let r = root.clone();
            handles.push(std::thread::spawn(move || {
                with_tokens_file_lock(&r, |store| {
                    store.bearer_tokens.push(BearerTokenEntry {
                        id: format!("bt_w_{i}"),
                        label: format!("w{i}"),
                        token_hash: sha256_hex(format!("tok-{i}").as_bytes()),
                        scopes: default_standard_scopes(),
                        allowed_modules: Vec::new(),
                        created_at_ms: 10 + i,
                        revoked_at_ms: None,
                    });
                    Ok(((), true))
                })
                .unwrap();
            }));
        }
        {
            let r = root.clone();
            let sid = seed_id.clone();
            handles.push(std::thread::spawn(move || {
                with_tokens_file_lock(&r, |store| {
                    for e in &mut store.bearer_tokens {
                        if e.id == sid {
                            e.revoked_at_ms = Some(999);
                        }
                    }
                    Ok(((), true))
                })
                .unwrap();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        let final_store = load_token_store(&root);
        assert_eq!(final_store.bearer_tokens.len(), 9, "no concurrent create may be lost");
        let seed = final_store
            .bearer_tokens
            .iter()
            .find(|e| e.id == "bt_seed")
            .unwrap();
        assert_eq!(seed.revoked_at_ms, Some(999), "revocation must not be resurrected");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn healthz_abort_and_pid_scoped_rollback() {
        tauri::async_runtime::block_on(async {
            let state = TunnelState::new();
            let initial_epoch = state.current_stop_epoch();

            // Spawn a benign short-lived child process that will NOT serve /healthz.
            #[cfg(target_os = "windows")]
            let child = Command::new("cmd")
                .args(["/C", "ping -n 6 127.0.0.1 >NUL"])
                .creation_flags(CREATE_NO_WINDOW)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            #[cfg(not(target_os = "windows"))]
            let child = Command::new("sleep").arg("5").spawn().unwrap();

            let pid = child.id();
            *state.remote_mcp.lock().unwrap() = Some(RemoteMcpProcess {
                child,
                bind_addr: "127.0.0.1:1".into(),
                exe_path: "dummy".into(),
                started_at_ms: now_ms(),
            });

            // Wrong PID must NOT remove our active process.
            assert!(!remove_remote_mcp_by_pid(&state, pid.wrapping_add(1)));
            assert!(state.remote_mcp.lock().unwrap().is_some());

            // Bumping stop_epoch immediately cancels wait_remote_mcp_healthz and cleans up our exact PID.
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            state.bump_stop_epoch();
            let res =
                wait_remote_mcp_healthz(&client, &state, "127.0.0.1:1", pid, initial_epoch).await;
            assert!(res.is_err());
            assert!(
                state.remote_mcp.lock().unwrap().is_none(),
                "cancelled probe must clean up its own child handle"
            );
        });
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn kill_on_close_job_terminates_child_on_drop() {
        let job = KillOnCloseJob::new().expect("CreateJobObjectW must succeed");
        let mut child = Command::new("cmd")
            .args(["/C", "ping -n 30 127.0.0.1 >NUL"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        job.assign(&child).expect("AssignProcessToJobObject must succeed");

        // Simulate abrupt parent termination by closing the Job Object handle.
        drop(job);

        let mut exited = false;
        for _ in 0..40 {
            if matches!(child.try_wait(), Ok(Some(_))) {
                exited = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if !exited {
            let _ = child.kill();
            let _ = child.wait();
        }
        assert!(exited, "OS must terminate child when KillOnCloseJob handle closes");
    }

    #[test]
    fn stderr_ring_sanitizes_secrets_and_stays_bounded() {
        let ring = StderrRing::default();
        for i in 0..50 {
            ring.push_raw(&format!(
                "line {i} Bearer supersecret123 ucm_abc999 token=xyz789 secret=topsecret C:\\Users\\Alice\\secret {}",
                "a".repeat(300)
            ));
        }
        let summary = ring.recent_summary(50);
        assert!(!summary.contains("supersecret123"));
        assert!(!summary.contains("ucm_abc999"));
        assert!(!summary.contains("xyz789"));
        assert!(!summary.contains("topsecret"));
        assert!(!summary.contains("Alice"));
        assert!(summary.contains("[REDACTED]"));
        assert!(summary.contains("[REDACTED_TOKEN]"));
        let count = ring.lines.lock().unwrap().len();
        assert_eq!(count, STDERR_RING_MAX_LINES);
        for line in ring.lines.lock().unwrap().iter() {
            assert!(line.chars().count() <= STDERR_LINE_MAX_CHARS + 1);
        }
    }

    fn spawn_mock_http_once(
        status_line: &'static str,
        body: &'static str,
        delay: Duration,
        max_conns: usize,
    ) -> String {
        use std::io::Read;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            for _ in 0..max_conns {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                if !delay.is_zero() {
                    std::thread::sleep(delay);
                }
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        addr
    }

    fn spawn_dummy_sleeper() -> Child {
        #[cfg(target_os = "windows")]
        {
            Command::new("cmd")
                .args(["/C", "ping -n 15 127.0.0.1 >NUL"])
                .creation_flags(CREATE_NO_WINDOW)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap()
        }
        #[cfg(not(target_os = "windows"))]
        {
            Command::new("sleep").arg("15").spawn().unwrap()
        }
    }

    #[test]
    fn sync_proof_target_strict_checks_2xx_echo_non2xx_and_timeout() {
        tauri::async_runtime::block_on(async {
            let client = reqwest::Client::builder().no_proxy().build().unwrap();

            // 1) 200 OK with exact confirmed targetUrl succeeds
            let ok_addr = spawn_mock_http_once(
                "200 OK",
                r#"{"ok":true,"targetUrl":"http://127.0.0.1:19399"}"#,
                Duration::ZERO,
                1,
            );
            assert!(sync_tsnet_proxy_proof_target_strict(
                &client,
                &format!("http://{ok_addr}"),
                "tok",
                Some("http://127.0.0.1:19399"),
                Duration::from_millis(800),
            )
            .await
            .is_ok());

            // 2) 200 OK with mismatched targetUrl MUST fail
            let mismatch_addr = spawn_mock_http_once(
                "200 OK",
                r#"{"ok":true,"targetUrl":"http://127.0.0.1:18888"}"#,
                Duration::ZERO,
                1,
            );
            assert!(sync_tsnet_proxy_proof_target_strict(
                &client,
                &format!("http://{mismatch_addr}"),
                "tok",
                Some("http://127.0.0.1:19399"),
                Duration::from_millis(800),
            )
            .await
            .is_err());

            // 3) Non-2xx (500 / 401) MUST fail
            let err500_addr = spawn_mock_http_once(
                "500 Internal Server Error",
                r#"{"ok":false,"error":"reload failed"}"#,
                Duration::ZERO,
                1,
            );
            assert!(sync_tsnet_proxy_proof_target_strict(
                &client,
                &format!("http://{err500_addr}"),
                "tok",
                None,
                Duration::from_millis(800),
            )
            .await
            .is_err());

            // 4) Timeout MUST fail
            let slow_addr = spawn_mock_http_once(
                "200 OK",
                r#"{"ok":true,"targetUrl":""}"#,
                Duration::from_millis(600),
                1,
            );
            assert!(sync_tsnet_proxy_proof_target_strict(
                &client,
                &format!("http://{slow_addr}"),
                "tok",
                None,
                Duration::from_millis(120),
            )
            .await
            .is_err());
        });
    }

    #[test]
    fn clear_failure_isolates_or_preserves_and_bind_failure_rolls_back_gateway() {
        tauri::async_runtime::block_on(async {
            let client = reqwest::Client::builder().no_proxy().build().unwrap();

            // A) force_restart mode (isolate_on_failure=false): clear failure returns Err and keeps tsnet intact
            //    so caller refuses replacement and preserves the running old gateway.
            let err_addr1 = spawn_mock_http_once(
                "500 Internal Server Error",
                r#"{"ok":false,"error":"busy"}"#,
                Duration::ZERO,
                1,
            );
            let state1 = TunnelState::new();
            *state1.tsnet.lock().unwrap() = Some(TsnetProcess {
                child: spawn_dummy_sleeper(),
                control_addr: err_addr1,
                control_token: "tok".into(),
            });
            let res1 = clear_tsnet_proof_target_checked(&state1, &client, false).await;
            assert!(res1.is_err());
            assert!(
                state1.tsnet.lock().unwrap().is_some(),
                "preserve-old-gateway path must not silently destroy tunnel when caller aborts replace"
            );
            state1.stop_all_blocking();

            // B) remote_mcp_stop mode (isolate_on_failure=true): clear failure forcefully terminates tsnet (fail-closed)
            //    AND returns an observable Err so the freed port can never receive leaked proof headers.
            let err_addr2 = spawn_mock_http_once(
                "500 Internal Server Error",
                r#"{"ok":false,"error":"stuck"}"#,
                Duration::ZERO,
                3,
            );
            let state2 = TunnelState::new();
            *state2.tsnet.lock().unwrap() = Some(TsnetProcess {
                child: spawn_dummy_sleeper(),
                control_addr: err_addr2,
                control_token: "tok".into(),
            });
            let res2 = clear_tsnet_proof_target_checked(&state2, &client, true).await;
            assert!(res2.is_err());
            assert!(
                state2.tsnet.lock().unwrap().is_none(),
                "unconfirmable clear on stop MUST isolate and kill tsnet daemon"
            );

            // C) bind failure rolls back newly started gateway PID, persists enabled=false, and isolates tsnet
            let dir = test_temp_dir("bind_rollback");
            let cfg_path = dir.join("config.json");
            let mut cfg = RemoteGatewayConfigDto {
                enabled: true,
                ..RemoteGatewayConfigDto::default()
            };
            let err_addr3 = spawn_mock_http_once(
                "500 Internal Server Error",
                r#"{"ok":false,"error":"bind rejected"}"#,
                Duration::ZERO,
                4,
            );
            let state3 = TunnelState::new();
            *state3.tsnet.lock().unwrap() = Some(TsnetProcess {
                child: spawn_dummy_sleeper(),
                control_addr: err_addr3,
                control_token: "tok".into(),
            });
            let gw_child = spawn_dummy_sleeper();
            let gw_pid = gw_child.id();
            *state3.remote_mcp.lock().unwrap() = Some(RemoteMcpProcess {
                child: gw_child,
                bind_addr: "127.0.0.1:19399".into(),
                exe_path: "dummy".into(),
                started_at_ms: now_ms(),
            });

            let res3 = bind_tsnet_proof_target_or_rollback(
                &state3,
                &client,
                "http://127.0.0.1:19399",
                Some(gw_pid),
                Some((&cfg_path, &mut cfg)),
            )
            .await;
            assert!(res3.is_err());
            assert!(
                state3.remote_mcp.lock().unwrap().is_none(),
                "bind failure must roll back newly spawned gateway"
            );
            assert!(
                state3.tsnet.lock().unwrap().is_none(),
                "bind failure with failed fallback clear must isolate tsnet"
            );
            assert!(!cfg.enabled);
            let saved: RemoteGatewayConfigDto =
                serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
            assert!(!saved.enabled, "persisted config must record enabled=false on rollback");
            let _ = fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn offline_catalog_and_normalization_drop_legacy_office_and_media_modules() {
        let defs = default_modules_value(true, false);
        let office_tools = defs["builtins"]["uc.office"]["enabledTools"]
            .as_array()
            .unwrap();
        assert_eq!(office_tools, &vec![json!("office_call")]);

        let catalog = offline_builtin_catalog(Path::new("."));
        let office_cat = catalog
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == "uc.office")
            .unwrap();
        let cat_names: Vec<&str> = office_cat["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(cat_names, vec!["office_call"]);

        let mut cfg = RemoteGatewayConfigDto {
            enable_standard_toolkit: true,
            enable_maint_toolkit: false,
            modules: Some(json!({
                "builtins": {
                    "uc.bili": { "enabled": true, "enabledTools": ["bili_call"], "readOnly": true },
                    "uc.douyin": { "enabled": false, "enabledTools": ["douyin_call"], "readOnly": true },
                    "uc.office": {
                        "enabled": true,
                        "enabledTools": ["office_call", "office_members", "office_send", "office_tools"],
                        "lazy": true,
                        "readOnly": false
                    }
                },
                "custom": []
            })),
            ..RemoteGatewayConfigDto::default()
        };
        validate_and_sync_modules(&mut cfg, &[]).unwrap();
        let builtins = cfg.modules.as_ref().unwrap()["builtins"].as_object().unwrap();
        assert!(!builtins.contains_key("uc.bili"));
        assert!(!builtins.contains_key("uc.douyin"));
        assert!(builtins.contains_key("uc.media"));
        assert_eq!(
            builtins["uc.office"]["enabledTools"],
            json!(["office_call"])
        );
        assert_eq!(builtins["uc.office"]["lazy"], json!(true));
    }
}
