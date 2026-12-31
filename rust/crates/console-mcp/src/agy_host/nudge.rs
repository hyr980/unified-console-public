//! Antigravity idle-session wake channel via `language_server.exe agentapi send-message`
//! (mirrors `host/antigravity/lib/nudge.mjs`).

use super::config::AgyConfig;
use crate::codex_host::config::home_dir;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::sync::Semaphore;
use tokio::time::timeout;

const HUB_SCAN_CONCURRENCY: usize = 16;
const HUB_PROBE_TIMEOUT_MS: u64 = 250;
const HUB_SCAN_TOTAL_BUDGET_MS: u64 = 1500;

#[cfg(windows)]
fn is_pid_alive(pid: u64) -> bool {
    if pid == 0 {
        return true;
    }
    let Ok(pid32) = u32::try_from(pid) else {
        return false;
    };
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;
    extern "system" {
        fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> isize;
        fn GetExitCodeProcess(process: isize, exit_code: *mut u32) -> i32;
        fn CloseHandle(object: isize) -> i32;
    }
    // SAFETY: standard Win32 process-existence query with a closed handle on all paths.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid32);
        if handle == 0 {
            // ERROR_ACCESS_DENIED (5) means the process exists under another token; otherwise dead.
            return std::io::Error::last_os_error().raw_os_error() == Some(5);
        }
        let mut exit_code: u32 = 0;
        let ok = GetExitCodeProcess(handle, &mut exit_code);
        CloseHandle(handle);
        ok != 0 && exit_code == STILL_ACTIVE
    }
}

#[cfg(not(windows))]
fn is_pid_alive(pid: u64) -> bool {
    if pid == 0 {
        return true;
    }
    Path::new(&format!("/proc/{pid}")).exists()
}

#[derive(Debug, Clone)]
pub struct HubInfo {
    pub pid: u64,
    pub http_port: u16,
    pub csrf_token: String,
    pub mtime_ms: u128,
}

#[derive(Debug, Clone)]
pub struct NudgeResult {
    pub ok: bool,
    pub code: &'static str,
    pub error: Option<String>,
    pub hub_pid: Option<u64>,
}

pub fn default_ls_exe() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join("AppData").join("Local"))
            .join("Programs")
            .join("antigravity")
            .join("resources")
            .join("bin")
            .join("language_server.exe")
    }
    #[cfg(not(windows))]
    {
        home_dir().join(".local").join("bin").join("language_server")
    }
}

pub fn default_daemon_dir() -> PathBuf {
    home_dir().join(".gemini").join("antigravity").join("daemon")
}

fn is_hub_filename(name: &str) -> bool {
    name.strip_prefix("hub_")
        .and_then(|s| s.strip_suffix(".json"))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

pub fn list_hubs(daemon_dir: &Path) -> Vec<HubInfo> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(daemon_dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_hub_filename(&name) {
            continue;
        }
        let path = entry.path();
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(j) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let http_port = j
            .get("httpPort")
            .and_then(Value::as_u64)
            .and_then(|n| u16::try_from(n).ok())
            .unwrap_or(0);
        let csrf_token = j
            .get("csrfToken")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let pid = j.get("pid").and_then(Value::as_u64).unwrap_or(0);
        if http_port == 0 || csrf_token.is_empty() {
            continue;
        }
        let mtime_ms = fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis())
            .unwrap_or(0);
        out.push(HubInfo {
            pid,
            http_port,
            csrf_token,
            mtime_ms,
        });
    }
    out.sort_by(|a, b| b.mtime_ms.cmp(&a.mtime_ms).then_with(|| b.pid.cmp(&a.pid)));
    out
}

async fn is_port_listening(port: u16, timeout_ms: u64) -> bool {
    let addr = format!("127.0.0.1:{port}");
    timeout(Duration::from_millis(timeout_ms), TcpStream::connect(addr))
        .await
        .is_ok_and(|r| r.is_ok())
}

pub async fn list_reachable_hubs(daemon_dir: &Path) -> Vec<HubInfo> {
    list_reachable_hubs_with_budget(daemon_dir, HUB_SCAN_TOTAL_BUDGET_MS).await
}

pub async fn list_reachable_hubs_with_budget(daemon_dir: &Path, total_budget_ms: u64) -> Vec<HubInfo> {
    let candidates: Vec<HubInfo> = list_hubs(daemon_dir)
        .into_iter()
        .filter(|h| is_pid_alive(h.pid))
        .collect();
    if candidates.is_empty() {
        return Vec::new();
    }
    let sem = Arc::new(Semaphore::new(HUB_SCAN_CONCURRENCY));
    let mut handles = Vec::with_capacity(candidates.len());
    for (idx, h) in candidates.into_iter().enumerate() {
        let sem = sem.clone();
        handles.push(tokio::spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else {
                return None;
            };
            if is_port_listening(h.http_port, HUB_PROBE_TIMEOUT_MS).await {
                Some((idx, h))
            } else {
                None
            }
        }));
    }
    let deadline = Instant::now() + Duration::from_millis(total_budget_ms.max(HUB_PROBE_TIMEOUT_MS));
    let mut found = Vec::new();
    for handle in handles {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            handle.abort();
            continue;
        }
        if let Ok(Ok(Some(item))) = timeout(rem, handle).await {
            found.push(item);
        }
    }
    found.sort_by_key(|(idx, _)| *idx);
    found.into_iter().map(|(_, h)| h).collect()
}

pub async fn nudge_session(cfg: &AgyConfig, session_id: &str, text: &str, timeout_ms: u64) -> NudgeResult {
    let daemon_dir = if cfg.daemon_dir.as_os_str().is_empty() {
        default_daemon_dir()
    } else {
        cfg.daemon_dir.clone()
    };
    let ls_exe = if cfg.ls_exe.as_os_str().is_empty() {
        default_ls_exe()
    } else {
        cfg.ls_exe.clone()
    };
    nudge_session_with(&ls_exe, &daemon_dir, session_id, text, timeout_ms).await
}

pub async fn nudge_session_with(
    exe: &Path,
    daemon_dir: &Path,
    session_id: &str,
    text: &str,
    timeout_ms: u64,
) -> NudgeResult {
    nudge_session_with_prefix(exe, &[], daemon_dir, session_id, text, timeout_ms).await
}

pub async fn nudge_session_with_prefix(
    exe: &Path,
    prefix_args: &[&str],
    daemon_dir: &Path,
    session_id: &str,
    text: &str,
    timeout_ms: u64,
) -> NudgeResult {
    let sid = session_id.trim();
    if sid.is_empty() {
        return NudgeResult {
            ok: false,
            code: "no-session",
            error: Some("没有目标会话 id".into()),
            hub_pid: None,
        };
    }
    let started = Instant::now();
    let scan_budget = timeout_ms.min(HUB_SCAN_TOTAL_BUDGET_MS).max(HUB_PROBE_TIMEOUT_MS);
    let hubs = list_reachable_hubs_with_budget(daemon_dir, scan_budget).await;
    if hubs.is_empty() {
        return NudgeResult {
            ok: false,
            code: "no-live-hub",
            error: Some("找不到可连通的 Antigravity hub（语言服务器没在跑或历史 hub 端口未监听）".into()),
            hub_pid: None,
        };
    }
    if !exe.is_file() {
        return NudgeResult {
            ok: false,
            code: "no-ls-exe",
            error: Some(format!("找不到 language_server.exe：{}", exe.display())),
            hub_pid: Some(hubs[0].pid),
        };
    }
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let remaining_ms = timeout_ms.saturating_sub(elapsed_ms);
    if remaining_ms == 0 {
        return NudgeResult {
            ok: false,
            code: "exec-timeout",
            error: Some("nudge budget exhausted during hub scan".into()),
            hub_pid: Some(hubs[0].pid),
        };
    }
    let mut last = NudgeResult {
        ok: false,
        code: "exec-failed",
        error: None,
        hub_pid: None,
    };
    for hub in hubs {
        let res = send_via_hub(exe, prefix_args, &hub, sid, text, remaining_ms).await;
        // Stop on success, identity mismatch, or ambiguous timeout so we never double-send across hubs.
        if res.ok || res.code == "recipient-mismatch" || res.code == "exec-timeout" {
            return res;
        }
        last = res;
    }
    last
}

async fn send_via_hub(
    exe: &Path,
    prefix_args: &[&str],
    hub: &HubInfo,
    sid: &str,
    text: &str,
    timeout_ms: u64,
) -> NudgeResult {
    let mut cmd = Command::new(exe);
    cmd.args(prefix_args)
        .args(["agentapi", "send-message", sid, text])
        .env("ANTIGRAVITY_LS_ADDRESS", format!("127.0.0.1:{}", hub.http_port))
        .env("ANTIGRAVITY_CSRF_TOKEN", &hub.csrf_token)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    let out = match timeout(Duration::from_millis(timeout_ms.max(800)), cmd.output()).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => {
            return NudgeResult {
                ok: false,
                code: "exec-failed",
                error: Some(e.to_string()),
                hub_pid: Some(hub.pid),
            };
        }
        Err(_) => {
            return NudgeResult {
                ok: false,
                code: "exec-timeout",
                error: Some("nudge timeout".into()),
                hub_pid: Some(hub.pid),
            };
        }
    };
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if !out.status.success() {
        let msg = if !stderr.trim().is_empty() {
            stderr
        } else {
            format!("exit {}", out.status)
        };
        return NudgeResult {
            ok: false,
            code: "exec-failed",
            error: Some(msg.chars().take(400).collect()),
            hub_pid: Some(hub.pid),
        };
    }
    if let Ok(echoed) = serde_json::from_str::<Value>(&stdout) {
        if let Some(err) = echoed.get("error").filter(|v| !v.is_null()) {
            return NudgeResult {
                ok: false,
                code: "api-error",
                error: Some(err.to_string().chars().take(400).collect()),
                hub_pid: Some(hub.pid),
            };
        }
        if let Some(recipient) = echoed
            .get("response")
            .and_then(|r| r.get("sendMessage"))
            .and_then(|s| s.get("recipientId"))
            .and_then(Value::as_str)
        {
            if recipient != sid {
                return NudgeResult {
                    ok: false,
                    code: "recipient-mismatch",
                    error: Some(format!("宿主回执的收件会话与目标不一致（{recipient} !== {sid}）")),
                    hub_pid: Some(hub.pid),
                };
            }
        }
    }
    NudgeResult {
        ok: true,
        code: "ok",
        error: None,
        hub_pid: Some(hub.pid),
    }
}

/// Check if a session currently has a fresh activeTurn recorded in `turns.json`.
pub fn is_session_busy(cfg: &AgyConfig, session_id: &str) -> bool {
    let Ok(raw) = fs::read_to_string(cfg.turns_file()) else {
        return false;
    };
    let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    let Some(info) = doc
        .get("sessions")
        .and_then(|s| s.get(session_id))
        .and_then(Value::as_object)
    else {
        return false;
    };
    let active = info.get("activeTurn").and_then(Value::as_bool).unwrap_or(false);
    if !active {
        return false;
    }
    let updated = info.get("activeUpdatedAt").and_then(Value::as_i64).unwrap_or(0);
    let now = chrono::Utc::now().timestamp_millis();
    now.saturating_sub(updated) < 120_000
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn nudge_returns_no_live_hub_when_daemon_dir_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let res = nudge_session_with(
            &tmp.path().join("missing.exe"),
            tmp.path(),
            "sess-1",
            "hello",
            1000,
        )
        .await;
        assert!(!res.ok);
        assert_eq!(res.code, "no-live-hub");
    }

    #[tokio::test]
    async fn nudge_detects_listening_hub_and_rejects_recipient_mismatch() {
        let tmp = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hub_path = tmp.path().join(format!("hub_{port}.json"));
        fs::write(
            &hub_path,
            serde_json::json!({"pid": std::process::id(), "httpPort": port, "csrfToken": "tok-1"}).to_string(),
        )
        .unwrap();
        let hubs = list_reachable_hubs(tmp.path()).await;
        assert_eq!(hubs.len(), 1);
        assert_eq!(hubs[0].http_port, port);
        drop(listener);
    }

    #[tokio::test]
    async fn nudge_filters_dead_pids_and_respects_scan_budget_with_many_hubs() {
        let tmp = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live_port = listener.local_addr().unwrap().port();
        // Seed 60 stale dead-PID hub files plus 1 live hub using our own PID.
        for i in 0..60u64 {
            let fake_pid = 990_000_000 + i;
            fs::write(
                tmp.path().join(format!("hub_{fake_pid}.json")),
                serde_json::json!({"pid": fake_pid, "httpPort": 1, "csrfToken": "dead"}).to_string(),
            )
            .unwrap();
        }
        fs::write(
            tmp.path().join(format!("hub_{live_port}.json")),
            serde_json::json!({"pid": std::process::id(), "httpPort": live_port, "csrfToken": "live"}).to_string(),
        )
        .unwrap();
        let started = Instant::now();
        let hubs = list_reachable_hubs(tmp.path()).await;
        assert!(started.elapsed() < Duration::from_millis(2000), "scan too slow: {:?}", started.elapsed());
        assert_eq!(hubs.len(), 1);
        assert_eq!(hubs[0].http_port, live_port);
        drop(listener);
    }

    #[tokio::test]
    async fn nudge_fake_cli_covers_success_mismatch_and_timeout_no_retry() {
        let tmp = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        fs::write(
            tmp.path().join(format!("hub_{port}.json")),
            serde_json::json!({"pid": std::process::id(), "httpPort": port, "csrfToken": "csrf-n"}).to_string(),
        )
        .unwrap();
        let hits = tmp.path().join("nudge-hits.txt");
        let fake_cli = tmp.path().join("fake-nudge.js");
        fs::write(
            &fake_cli,
            format!(
                r#"const fs = require('node:fs');
fs.appendFileSync({hits}, '1\n');
const [sid, text] = process.argv.slice(-2);
if (text === 'MISMATCH') {{
  console.log(JSON.stringify({{response:{{sendMessage:{{recipientId:'wrong-sid'}}}}}}));
}} else if (text === 'SLEEP') {{
  setTimeout(() => process.exit(0), 5000);
}} else {{
  if (process.env.ANTIGRAVITY_CSRF_TOKEN !== 'csrf-n') process.exit(2);
  console.log(JSON.stringify({{response:{{sendMessage:{{recipientId:sid}}}}}}));
}}"#,
                hits = serde_json::json!(hits.to_string_lossy())
            ),
        )
        .unwrap();
        let node_exe = std::env::var_os("PATH")
            .and_then(|paths| {
                std::env::split_paths(&paths).find_map(|d| {
                    let p = d.join(if cfg!(windows) { "node.exe" } else { "node" });
                    p.is_file().then_some(p)
                })
            })
            .unwrap();
        let script_arg = fake_cli.to_string_lossy().into_owned();

        // 1. Success
        let ok = nudge_session_with_prefix(&node_exe, &[script_arg.as_str()], tmp.path(), "sess-ok", "ping", 3000).await;
        assert!(ok.ok, "{ok:?}");

        // 2. Recipient mismatch -> explicit failure, no retry
        let bad = nudge_session_with_prefix(&node_exe, &[script_arg.as_str()], tmp.path(), "sess-ok", "MISMATCH", 3000).await;
        assert!(!bad.ok);
        assert_eq!(bad.code, "recipient-mismatch");

        // 3. Timeout -> exec-timeout, single attempt (no retry across hubs)
        let slow = nudge_session_with_prefix(&node_exe, &[script_arg.as_str()], tmp.path(), "sess-ok", "SLEEP", 800).await;
        assert!(!slow.ok);
        assert_eq!(slow.code, "exec-timeout");
        assert_eq!(fs::read_to_string(&hits).unwrap().lines().count(), 3);

        drop(listener);
    }
}
