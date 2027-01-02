use crate::extensions::{
    firewall_statuses, inspect_port_listener, is_port_listening, kill_tree_by_pid, lan_address,
    normalize_abs_path, orphan_is_ours, pick_extension_port, probe_health, read_lan_enabled,
    resolve_entry_exe, resolve_extension_roots, spawn_extension, wait_port_released,
    ExtensionRegistry, FirewallStatus, EXT_PORT_FALLBACK_RANGE, READY_TIMEOUT, STOP_TIMEOUT,
};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chrono::Utc;
use console_shared::env::{
    constant_time_eq, mint_internal_token, normalize_path_for_compare, resolve_binary, service_id,
    LocalLayout, Ports, HOST,
};
use console_shared::identity::{is_valid_agent_id, normalize_agent_id};
use console_shared::logs::LogHub;
use console_shared::probe::{identify, ProbeState};
use console_shared::store::{write_json_atomic, ControlStore, FieldPatch};
use futures::stream::{Stream, StreamExt};
use rand::Rng;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::path::PathBuf;

/**
 * 按 pid 强杀一个进程（**没有 `Child` 句柄时用**）。
 *
 * ⚠️ 2026-12-06 加（复审发现，阻断 C5 的配套）：
 *    "认领"来的后端进程不是本代 supervisor 拉起的，手上没有 `Child` 句柄，
 *    原来 `stop_service` 对它完全无能为力 —— `/stop` 改完状态就返回，
 *    进程继续占着端口，下次探活又把它报成 `ready`。
 *
 * 平台分支：
 *   · Windows：`taskkill /F /PID <pid>`（`Child::kill` 在句柄缺失时用不了）
 *   · 其它：`kill -9 <pid>`
 *
 * ⚠️ 失败只记日志、不 panic：要停的进程可能已经自己退了，那不是错。
 */
fn kill_by_pid(pid: u64) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::sync::Mutex as AsyncMutex;

pub const REQUIRED_SERVICES: &[&str] = &["office", "memory", "git"];
/// 媒体模块：单一服务 `media`（console-media）。默认不启用；由桌面端启用后才启动。
const MEDIA_SERVICES: &[&str] = &["media"];
pub const ALL_SERVICES: &[&str] = &["office", "memory", "media", "git"];
pub const MAX_CONSECUTIVE_FAILURES: u32 = 3;
pub const RECONCILE_MISS_LIMIT: u32 = 3;
pub const DEFAULT_LEASE_TTL_MS: i64 = 60_000;
pub const DEFAULT_IDLE_GRACE_MS: i64 = 45_000;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeaseEntry {
    pub id: String,
    pub kind: String,
    pub pid: Option<u64>,
    pub host_name: Option<String>,
    pub expires_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Default)]
pub struct LeaseTracker {
    pub entries: HashMap<String, LeaseEntry>,
    pub ever_had_lease: bool,
    pub empty_since_ms: Option<i64>,
}

fn idle_shutdown_enabled() -> bool {
    !matches!(
        std::env::var("CONSOLE_IDLE_SHUTDOWN")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "0" | "false" | "no" | "off"
    )
}

fn idle_grace_ms() -> i64 {
    std::env::var("CONSOLE_IDLE_GRACE_MS")
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|&v| v >= 5_000)
        .unwrap_or(DEFAULT_IDLE_GRACE_MS)
}

#[derive(Debug)]
pub struct ServiceRuntime {
    pub name: String,
    pub phase: String,
    pub pid: Option<u32>,
    pub backend_pid: Option<u64>,
    pub started_at: Option<String>,
    pub ready_at: Option<String>,
    pub failures: u32,
    pub total_restarts: u32,
    pub enabled: bool,
    pub last_error: String,
    pub epoch: u64,
    pub reconcile_miss: u32,
}

impl ServiceRuntime {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            phase: "idle".to_string(),
            pid: None,
            backend_pid: None,
            started_at: None,
            ready_at: None,
            failures: 0,
            total_restarts: 0,
            enabled: true,
            last_error: String::new(),
            epoch: 0,
            reconcile_miss: 0,
        }
    }
}

#[derive(Clone)]
pub struct SupervisorState {
    pub instance_id: String,
    pub started_at_ms: i64,
    pub started_at_iso: String,
    pub layout: LocalLayout,
    pub ports: Ports,
    pub internal_token: String,
    pub store: ControlStore,
    pub logs: LogHub,
    pub client: reqwest::Client,
    pub services: Arc<Mutex<BTreeMap<String, ServiceRuntime>>>,
    pub children: Arc<AsyncMutex<HashMap<String, Child>>>,
    media_gate: Arc<AsyncMutex<()>>,
    ensure_gate: Arc<AsyncMutex<()>>,
    service_gates: Arc<Mutex<HashMap<String, Arc<AsyncMutex<()>>>>>,
    pub workspaces_cache: Arc<Mutex<BTreeMap<String, Value>>>,
    pub leases: Arc<Mutex<LeaseTracker>>,
    pub bin_dir: Option<PathBuf>,
    /**
     * 可选扩展（DLC）登记表。
     *
     * ⚠️ 2026-12-13 加：只做「扫描 + 手动托管」，**不参与 ensureRunning / watchdog**。
     *    扩展默认 installed 但 stopped；进程句柄单独放 `ext_children`，
     *    与内置服务的 `services` / `children` 完全隔离 ——
     *    这样 office/memory/bili/douyin/git 的启停行为不会因为多了 DLC 而变一丝。
     *
     * 锁口径：`Mutex`（std，非 async）。所有持锁段都是纯内存读写、无 `.await`，
     * 跟 `services` 一致；真需要跨 await 的地方（拉起/等就绪）都在**放锁之后**做。
     */
    pub extensions: Arc<Mutex<ExtensionRegistry>>,
    /** 扩展子进程句柄，键是扩展 id。 */
    pub ext_children: Arc<AsyncMutex<HashMap<String, Child>>>,
    /**
     * 扩展端口的**显式覆盖**（对应运维手动指定 `GARDEN_PORT` 的语义）。
     *
     * ⚠️⚠️ 2026-12-13 加（块 3 分组 A 的测试暴露出来的设计问题）：
     *
     *    端口递推的规则是「**没显式指定**才递推，指定了被占就报错」。一开始我直接
     *    `std::env::var("GARDEN_PORT")` 去读环境变量判断"有没有显式指定"——
     *    这在真实进程里能用，但在**测试里是灾难**：
     *      · `set_var` 改的是整个进程的全局状态，测试是并行跑的
     *      · 一个测试设了 `GARDEN_PORT`，另一个测试就会看到它，从而"以为自己被显式指定了"
     *      · 实测就是这个症状：期望递推到 19410，实际用了别的端口，而且残留进程不退出
     *    ⇒ 改成**显式字段**：生产路径由 `main.rs` 从环境变量初始化一次，
     *      测试直接构造这个字段（每个 `SupervisorState` 各带一份，天然隔离）。
     *
     *    `None` ⇒ 没指定，允许递推；`Some(p)` ⇒ 用户指定了 p，被占就报错。
     */
    pub ext_port_override: Option<u16>,
}

impl SupervisorState {
    pub fn new(layout: LocalLayout, ports: Ports, bin_dir: Option<PathBuf>) -> Self {
        // ⚠️ 2026-12-13：生产路径下从环境变量读一次「用户显式指定的扩展端口」，
        //    之后所有判断只看 `ext_port_override` 字段（不反复读环境变量）——
        //    理由见那个字段的注释（主要是为了让测试能隔离）。
        let ext_port_override = std::env::var("GARDEN_PORT")
            .ok()
            .and_then(|s| s.trim().parse::<u16>().ok());
        Self::new_with_ext_port(layout, ports, bin_dir, ext_port_override)
    }

    /// 带显式扩展端口的构造（测试用；也供将来配置化调用）。
    ///
    /// `ext_port_override = Some(p)` ⇒ 等价于「用户指定了 GARDEN_PORT=p」：被占就报错。
    /// `None` ⇒ 允许自动递推。
    pub fn new_with_ext_port(
        layout: LocalLayout,
        ports: Ports,
        bin_dir: Option<PathBuf>,
        ext_port_override: Option<u16>,
    ) -> Self {
        let _ = layout.ensure_dirs();
        let internal_token = mint_internal_token(&layout.data_root);
        let now = Utc::now();
        let rnd: u32 = rand::thread_rng().gen();
        let instance_id = format!("{}-{:06x}", now.format("%Y%m%d%H%M%S"), rnd & 0xffffff);
        let mut services = BTreeMap::new();
        for &name in ALL_SERVICES {
            services.insert(name.to_string(), ServiceRuntime::new(name));
        }
        for &name in MEDIA_SERVICES {
            let svc = services.get_mut(name).expect("known media service");
            svc.enabled = false;
            svc.phase = "stopped".to_string();
        }
        let logs = LogHub::new(Some(&layout.data_root));
        let store = ControlStore::new(&layout.data_root);
        let _ = write_json_atomic(
            &store.instance_file(),
            &json!({
                "instanceId": instance_id,
                "pid": std::process::id(),
                "startedAt": now.to_rfc3339(),
                "port": ports.control,
                "dataRoot": layout.data_root.to_string_lossy(),
            }),
        );
        let workspaces_file = layout
            .data_root
            .join("control")
            .join("agent-workspaces.json");
        let initial_ws: BTreeMap<String, Value> =
            console_shared::store::read_json_value(&workspaces_file)
                .and_then(|v| v.as_object().cloned())
                .map(|m| m.into_iter().collect())
                .unwrap_or_default();
        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        // ⚠️ 扩展只在**这里**扫一次（构造时）。扫描是纯读盘：不启进程、不占端口、
        //    找不到就空表。公开版没有 `extensions/` 是常态，绝不能因此报错或变慢。
        let ext_registry = ExtensionRegistry::new(resolve_extension_roots());
        if !ext_registry.roots.is_empty() {
            let names: Vec<String> = ext_registry
                .roots
                .iter()
                .map(|r| r.display().to_string())
                .collect();
            // 只在「真有扩展」时打一行 info，避免每次启动都刷一条无关日志。
            if ext_registry.installed_count() > 0 {
                logs.info(
                    "extensions",
                    format!(
                        "扫到 {} 个可选扩展（默认不启动）：{}",
                        ext_registry.installed_count(),
                        ext_registry
                            .entries
                            .keys()
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                );
            } else {
                eprintln!("[extensions] 未扫到扩展（扫描根：{}）", names.join(" | "));
            }
        }

        Self {
            instance_id,
            started_at_ms: now.timestamp_millis(),
            started_at_iso: now.to_rfc3339(),
            layout,
            ports,
            internal_token,
            store,
            logs,
            client,
            services: Arc::new(Mutex::new(services)),
            children: Arc::new(AsyncMutex::new(HashMap::new())),
            media_gate: Arc::new(AsyncMutex::new(())),
            ensure_gate: Arc::new(AsyncMutex::new(())),
            service_gates: Arc::new(Mutex::new(HashMap::new())),
            workspaces_cache: Arc::new(Mutex::new(initial_ws)),
            leases: Arc::new(Mutex::new(LeaseTracker::default())),
            extensions: Arc::new(Mutex::new(ext_registry)),
            ext_children: Arc::new(AsyncMutex::new(HashMap::new())),
            ext_port_override,
            bin_dir,
        }
    }

    /// 换掉扩展扫描根并立即重扫（只改内存里的登记表，没有任何磁盘副作用）。
    ///
    /// 用途：
    ///   · **测试**：不依赖机器上真实存在 `extensions/`（公开版本就没有），
    ///     也不必设进程级环境变量（`UC_EXTENSIONS_DIR` 是进程全局的，
    ///     同进程里多个测试并行会互相踩），直接给临时目录最干净。
    ///   · 运维：将来若要支持「运行时切换扩展目录」也走这条，不用重启控制面。
    ///
    /// ⚠️ 不处理「换根时旧扩展还在跑」的情况 —— 调用方自己负责先停。
    pub fn set_extension_roots(&self, roots: Vec<PathBuf>) {
        let fresh = ExtensionRegistry::new(roots);
        let Ok(mut reg) = self.extensions.lock() else {
            self.logs.error("supervisor", "extensions 锁异常，跳过 set_extension_roots");
            return;
        };
        *reg = fresh;
    }

    pub fn acquire_lease(
        &self,
        id: &str,
        kind: &str,
        pid: Option<u64>,
        host_name: Option<String>,
        ttl_ms: Option<i64>,
    ) -> LeaseEntry {
        let now = Utc::now().timestamp_millis();
        let ttl = ttl_ms
            .unwrap_or(DEFAULT_LEASE_TTL_MS)
            .clamp(10_000, 300_000);
        let norm_kind = if kind == "desktop" { "desktop" } else { "host" };
        let entry = LeaseEntry {
            id: id.to_string(),
            kind: norm_kind.to_string(),
            pid,
            host_name: host_name.filter(|s| !s.trim().is_empty()),
            expires_at_ms: now + ttl,
            updated_at_ms: now,
        };
        let Ok(mut g) = self.leases.lock() else {
            self.logs.error("supervisor", "leases 锁异常，acquire_lease 拒绝写入");
            return entry;
        };
        g.entries.insert(id.to_string(), entry.clone());
        g.ever_had_lease = true;
        g.empty_since_ms = None;
        entry
    }

    pub fn release_lease(&self, id: &str) -> bool {
        let now = Utc::now().timestamp_millis();
        let Ok(mut g) = self.leases.lock() else {
            self.logs.error("supervisor", "leases 锁异常，release_lease 拒绝写入");
            return false;
        };
        let existed = g.entries.remove(id).is_some();
        if g.ever_had_lease && g.entries.is_empty() && g.empty_since_ms.is_none() {
            g.empty_since_ms = Some(now);
        }
        existed
    }

    pub fn prune_expired_leases(&self) -> (usize, usize, Option<i64>) {
        let now = Utc::now().timestamp_millis();
        let Ok(mut g) = self.leases.lock() else {
            self.logs.error("supervisor", "leases 锁异常，prune_expired_leases 跳过");
            return (0, 0, None);
        };
        g.entries.retain(|_, v| v.expires_at_ms > now);
        if g.ever_had_lease && g.entries.is_empty() && g.empty_since_ms.is_none() {
            g.empty_since_ms = Some(now);
        } else if !g.entries.is_empty() {
            g.empty_since_ms = None;
        }
        let desktop_count = g.entries.values().filter(|v| v.kind == "desktop").count();
        let host_count = g.entries.len().saturating_sub(desktop_count);
        let idle_ms = g.empty_since_ms.map(|since| now.saturating_sub(since));
        (host_count, desktop_count, idle_ms)
    }

    fn memory_v2_config(&self) -> Result<(PathBuf, PathBuf, PathBuf, String), String> {
        let data = self.layout.data_root.join("memory-v2");
        let anchor = self.layout.data_root.join("memory-v2-anchor");
        let principals = self.layout.control_dir().join("memory-v2-principals.json");
        let token_file = self.layout.control_dir().join("memory-v2-supervisor.token");
        let port = self.ports.memory;
        if [0, 1420, 8787, 19391, 19392, 19393, 19394, 19395, 19396, 19398, 19399, 29391,
            self.ports.control, self.ports.office, self.ports.media, self.ports.git].contains(&port) {
            return Err("memory-v2 port is reserved or collides with a UC service".into());
        }
        for file in [data.join("core.db"), data.join("transcript.db"), data.join("runtime.db"),
            data.join("id-highwater.db"), data.join("id-witness.db"), principals.clone(), token_file.clone()] {
            if !file.is_file() { return Err("memory-v2 required staged data/anchor/private configuration missing".into()); }
        }
        let data = data.canonicalize().map_err(|_| "memory-v2 data root unavailable")?;
        let anchor = anchor.canonicalize().map_err(|_| "memory-v2 anchor root unavailable")?;
        if data.starts_with(&anchor) || anchor.starts_with(&data) {
            return Err("memory-v2 data and anchor roots must be separate".into());
        }
        // MemoryStore derives the exact anchor filename from the core store ID and
        // validates its SQLite identity/integrity. Only check the native file layout here.
        let has_anchor = std::fs::read_dir(&anchor).map_err(|_| "memory-v2 anchor directory unavailable")?
            .filter_map(Result::ok).any(|entry| {
                entry.file_type().is_ok_and(|kind| kind.is_file())
                    && entry.file_name().to_str().and_then(|name| name.strip_prefix("ucm2-"))
                        .and_then(|name| name.strip_suffix(".anchor.db"))
                        .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
            });
        if !has_anchor { return Err("memory-v2 external anchor file missing".into()); }
        let token = std::fs::read_to_string(&token_file).map_err(|_| "memory-v2 supervisor credential unavailable")?;
        let token = token.trim().to_string();
        if token.len() < 32 || token.chars().any(char::is_whitespace) {
            return Err("memory-v2 supervisor credential invalid".into());
        }
        Ok((data, anchor, principals, token))
    }

    async fn service_probe(&self, name: &str, timeout_ms: u64) -> console_shared::probe::ProbeResult {
        use console_shared::probe::ProbeResult;
        let port = self.ports.for_service(name).unwrap_or(0);
        if name != "memory" {
            return identify(&self.client, port, service_id(name).unwrap_or(""), timeout_ms,
                Some(&self.layout.data_root)).await;
        }
        let failure = |state, detail: &str| ProbeResult {state, detail: detail.into(), body: None};
        let Ok((data, anchor, _, token)) = self.memory_v2_config() else {
            return match tokio::time::timeout(Duration::from_secs(3), tokio::net::TcpStream::connect((HOST, port))).await {
                Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => failure(ProbeState::Down, "memory-v2 not listening; startup configuration incomplete"),
                _ => failure(ProbeState::Foreign, "memory-v2 private startup configuration incomplete"),
            };
        };
        let client = match reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build() {
            Ok(c) => c, Err(_) => return failure(ProbeState::Foreign, "memory-v2 health client unavailable"),
        };
        let response = match client.get(format!("http://{HOST}:{port}/internal/supervisor/health"))
            .bearer_auth(token).timeout(Duration::from_millis(timeout_ms)).send().await {
            Ok(r) => r,
            Err(_) => return match tokio::time::timeout(Duration::from_secs(3), tokio::net::TcpStream::connect((HOST, port))).await {
                Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => failure(ProbeState::Down, "memory-v2 not listening"),
                _ => failure(ProbeState::Foreign, "memory-v2 authenticated health unavailable"),
            },
        };
        if !response.status().is_success() {
            return failure(ProbeState::Foreign, "memory-v2 authenticated health rejected");
        }
        let Ok(body) = response.json::<Value>().await else {
            return failure(ProbeState::Foreign, "memory-v2 invalid health");
        };
        let root_matches = |key: &str, expected: &std::path::Path| {
            body[key].as_str().and_then(|s| std::path::Path::new(s).canonicalize().ok())
                .is_some_and(|p| p == expected)
        };
        if body["ok"].as_bool() != Some(true) || body["service"].as_str() != Some("memory-v2")
            || !body["pid"].as_u64().is_some_and(|p| p > 0 && p <= u32::MAX as u64)
            || !root_matches("dataRoot", &data) || !root_matches("anchorRoot", &anchor)
            || body["maintenanceActive"].as_bool().is_none() {
            return failure(ProbeState::Foreign, "memory-v2 health identity mismatch");
        }
        ProbeResult { state: ProbeState::Ready, detail: String::new(), body: Some(body) }
    }

    async fn memory_shutdown(&self) -> bool {
        let probe = self.service_probe("memory", 1500).await;
        if probe.state == ProbeState::Down { return true; }
        if probe.state != ProbeState::Ready { return false; }
        if probe.body.as_ref().and_then(|b| b["maintenanceActive"].as_bool()) != Some(false) { return false; }
        let Ok((_, _, _, token)) = self.memory_v2_config() else { return false; };
        let Ok(client) = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build() else { return false; };
        let Ok(response) = client.post(format!("http://{HOST}:{}/internal/supervisor/shutdown", self.ports.memory))
            .bearer_auth(token).timeout(Duration::from_secs(5)).send().await else { return false; };
        if !response.status().is_success() { return false; }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            if self.service_probe("memory", 600).await.state == ProbeState::Down { return true; }
            if tokio::time::Instant::now() >= deadline { return false; }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    fn resolve_service_bin(&self, name: &str) -> Option<PathBuf> {
        let bin_name = if name == "memory" { "console-memory-v2-http".to_string() } else { format!("console-{name}") };
        let exe_name = if cfg!(windows) {
            format!("{bin_name}.exe")
        } else {
            bin_name.clone()
        };
        if let Some(dir) = &self.bin_dir {
            let p = dir.join(&exe_name);
            if p.exists() {
                return Some(p);
            }
        }
        resolve_binary(&bin_name)
    }

    /**
     * 后台巡检 + 自愈（**崩溃后自己拉回来**）。
     *
     * ⚠️⚠️ 2026-12-06 加（复审发现，阻断 C7）。
     *
     *    原来的情况：托管层**只在启动时拉一次**，之后没有任何循环。
     *    `snapshot()` 里虽然也探活，但那要**有人来查**才跑；
     *    没人查的时候服务挂了就挂着。实测：杀掉 office 后端，
     *    100 秒 / 15 次采样全是 `port=down, phase=stale`，一次都没拉回来。
     *    而 `RECONCILE_MISS_LIMIT` 这个常量早早定义在那儿、**零引用** ——
     *    说明本来就要做这件事，只是没写。
     *
     * 设计口径（对齐旧 Node 的 reconcile）：
     *   · 每 15 秒扫一遍四路；
     *   · 探到不 ready 且不是人为 stopped ⇒ `reconcile_miss += 1`；
     *   · 连续 miss 达到 `RECONCILE_MISS_LIMIT` 才重拉（**防抖**：一次网络抖动不重启）；
     *   · 重拉后计数清零；探到 ready 也清零；
     *   · ⚠️ **人为 stopped 的不碰**（`/stop` 之后必须让它保持停着，
     *     原来那个"被定时器偷偷拉回"的坑就是这么来的）。
     *   · ⚠️ 重拉失败**不清 `failures`**，让限流正常生效（旧版另一个坑）。
     */
    pub async fn start_watchdog(state: std::sync::Arc<Self>) {
        tokio::spawn(async move {
            // 启动后先等一会儿，别和 ensure_running 抢
            tokio::time::sleep(Duration::from_secs(8)).await;
            loop {
                tokio::time::sleep(Duration::from_secs(15)).await;
                for &name in ALL_SERVICES {
                    let _port = state.ports.for_service(name).unwrap_or(0);
                    let _expect = match service_id(name) {
                        Some(e) => e,
                        None => continue,
                    };

                    // 人为停下的不管
                    let manual_stop = {
                        let Ok(g) = state.services.lock() else {
                            state.logs.error(name, "services 锁异常，跳过本轮巡检");
                            continue;
                        };
                        g.get(name)
                            .map(|s| !s.enabled || s.phase == "stopped" || s.phase == "starting" || s.failures >= MAX_CONSECUTIVE_FAILURES)
                            .unwrap_or(true)
                    };
                    if manual_stop {
                        continue;
                    }

                    let probe = state.service_probe(name, 800)
                    .await;
                    if matches!(probe.state, ProbeState::Ready) {
                        let Ok(mut g) = state.services.lock() else {
                            state.logs.error(name, "services 锁异常，跳过状态更新");
                            continue;
                        };
                        if let Some(s) = g.get_mut(name) {
                            if !s.enabled || s.phase == "stopped" {
                                continue;
                            }
                            s.reconcile_miss = 0;
                            s.failures = 0;
                            if s.phase != "ready" {
                                s.phase = "ready".to_string();
                                s.last_error.clear();
                            }
                        }
                        continue;
                    }

                    // 不 ready ⇒ 记一次 miss
                    let miss = {
                        let Ok(mut g) = state.services.lock() else {
                            state.logs.error(name, "services 锁异常，跳过 miss 计数");
                            continue;
                        };
                        match g.get_mut(name) {
                            Some(s) => {
                                s.reconcile_miss = s.reconcile_miss.saturating_add(1);
                                s.reconcile_miss
                            }
                            None => 0,
                        }
                    };
                    if miss < RECONCILE_MISS_LIMIT {
                        state.logs.info(
                            name,
                            format!(
                                "巡检未就绪（{}/{}），再观察一轮",
                                miss, RECONCILE_MISS_LIMIT
                            ),
                        );
                        continue;
                    }

                    state
                        .logs
                        .info(name, format!("连续 {} 轮未就绪，开始重拉", miss));
                    // 计数先清零，免得重拉途中又被判一次
                    {
                        let Ok(mut g) = state.services.lock() else {
                            state.logs.error(name, "services 锁异常，跳过重拉计数清零");
                            continue;
                        };
                        if let Some(s) = g.get_mut(name) {
                            s.reconcile_miss = 0;
                        }
                    }
                    // ⚠️ `force_restart=false`：优先认领已经活着的实例，认领不到才新建；
                    //    认领不到时会走 spawn，那就是真的拉一个新进程。
                    state.start_service(name, false).await;
                    if let Ok(mut g) = state.services.lock() {
                        if let Some(s) = g.get_mut(name) {
                            s.total_restarts += 1;
                        }
                    }
                }

                // 清理过期租约；若所有宿主与前端都已退出超过宽限期，自动停服
                let (host_count, desktop_count, idle_ms) = state.prune_expired_leases();
                if idle_shutdown_enabled() && host_count == 0 && desktop_count == 0 {
                    if let Some(elapsed) = idle_ms {
                        if elapsed >= idle_grace_ms() && !has_active_maintenance_work(&state).await {
                            state.logs.info(
                                "supervisor",
                                format!("无活跃宿主与前端租约已达 {}ms，自动停服退出", elapsed),
                            );
                            state.stop_all("无活跃宿主与前端租约，自动停服").await;
                            std::process::exit(0);
                        }
                    }
                }
            }
        });
    }

    pub async fn snapshot(&self, do_probe: bool) -> Value {
        let mut out = serde_json::Map::new();
        for &name in ALL_SERVICES {
            let port = self.ports.for_service(name).unwrap_or(0);
            let enabled = match self.services.lock() {
                Ok(g) => g.get(name).map(|s| s.enabled).unwrap_or(false),
                Err(_) => {
                    self.logs.error(name, "services 锁异常，snapshot 跳过该服务");
                    continue;
                }
            };
            let probe = if do_probe && enabled {
                if let Some(_expect) = service_id(name) {
                    Some(
                        self.service_probe(name, 800)
                        .await,
                    )
                } else {
                    None
                }
            } else {
                None
            };

            let Ok(g) = self.services.lock() else {
                self.logs.error(name, "services 锁异常，snapshot 跳过该服务");
                continue;
            };
            let s = &g[name];
            let phase = if !s.enabled {
                "stopped".to_string()
            } else {
                match probe.as_ref().map(|p| &p.state) {
                    Some(ProbeState::Ready) => "ready".to_string(),
                    Some(_) if s.phase == "ready" => "stale".to_string(),
                    _ => s.phase.clone(),
                }
            };
            let backend_pid = probe
                .as_ref()
                .and_then(|p| p.body.as_ref())
                .and_then(|b| b.get("pid"))
                .and_then(|v| v.as_u64())
                .or(s.backend_pid);

            out.insert(
                name.to_string(),
                json!({
                    "phase": phase,
                    "enabled": s.enabled,
                    "port": port,
                    "pid": s.pid,
                    "backendPid": backend_pid,
                    "startedAt": s.started_at,
                    "readyAt": s.ready_at,
                    "failures": s.failures,
                    "totalRestarts": s.total_restarts,
                    "lastError": s.last_error,
                    "semanticStatus": if name == "memory" { probe.as_ref().and_then(|p| p.body.as_ref()).and_then(|b| b.get("semanticStatus").or_else(|| b.get("vectorBackend"))) } else { None },
                }),
            );
        }

        let all_ready = REQUIRED_SERVICES.iter().all(|&req| {
            out.get(req)
                .and_then(|v| v.get("phase"))
                .and_then(|p| p.as_str())
                == Some("ready")
        });

        let (host_count, desktop_count, idle_ms) = self.prune_expired_leases();
        // ⚠️ 2026-12-13 加：`extensions` 摘要（只加字段，现有字段一个不动）。
        //    单独取一次是为了先放掉 `services` 的锁再去做扫盘，避免锁序纠缠。
        let extensions = self.extensions_summary();
        json!({
            "instanceId": self.instance_id,
            "service": "console-supervisor",
            "startedAt": self.started_at_iso,
            "uptimeMs": Utc::now().timestamp_millis() - self.started_at_ms,
            "dataRoot": self.layout.data_root.to_string_lossy(),
            "services": out,
            "required": REQUIRED_SERVICES,
            "allReady": all_ready,
            // 可选扩展：`count` 是扫到的数量，`runningCount` 是真正在跑的。
            // 公开版没装 DLC 时这里是 `{"count":0,"runningCount":0,"items":[]}`。
            "extensions": extensions,
            "leases": {
                "hosts": host_count,
                "desktops": desktop_count,
                "total": host_count + desktop_count,
                "managedByDesktop": desktop_count > 0,
                "idleMs": idle_ms,
            },
        })
    }

    pub async fn stop_service(&self, name: &str) {
        if name == "memory" {
            if !self.memory_shutdown().await {
                self.logs.error(name, "memory-v2 graceful shutdown refused or not confirmed");
                if let Ok(mut g) = self.services.lock() {
                    if let Some(s) = g.get_mut(name) { s.last_error = "memory-v2 shutdown not confirmed".into(); }
                }
                return;
            }
            let child_handle = { self.children.lock().await.remove(name) };
            if let Some(mut child) = child_handle {
                if tokio::time::timeout(Duration::from_secs(5), child.wait()).await.is_err() {
                    self.children.lock().await.insert(name.to_string(), child);
                    self.logs.error(name, "memory-v2 process exit not confirmed");
                    return;
                }
            }
            if let Ok(mut g) = self.services.lock() {
                if let Some(s) = g.get_mut(name) {
                    s.phase = "stopped".into(); s.pid = None; s.backend_pid = None; s.epoch += 1;
                }
            }
            return;
        }
        // ⚠️ 2026-12-06 改（复审发现，阻断 C5）：先**摘出要杀的 pid 再清状态**。
        //    原顺序是"清状态 → 杀 children"，于是在没有句柄（= 认领来的进程）时
        //    状态已置 stopped、进程却没人杀，下次探活又报 ready —— 虚假就绪。
        let (handle_pid, claimed_pid) = {
            let Ok(mut g) = self.services.lock() else {
                self.logs.error(name, "services 锁异常，stop_service 无法读取 pid");
                return;
            };
            let mut hp = None;
            let mut cp = None;
            if let Some(s) = g.get_mut(name) {
                hp = s.pid;
                cp = s.backend_pid;
                s.phase = "stopped".to_string();
                s.epoch += 1;
                s.pid = None;
                s.backend_pid = None;
            }
            (hp, cp)
        };

        let mut ch = self.children.lock().await;
        if let Some(mut child) = ch.remove(name) {
            let _ = child.kill().await;
        } else {
            // 没有句柄：说明这个进程不是本代拉起的（认领来的孤儿）。
            // 按 pid 强杀，否则 `/stop` 只是改了状态，进程还在监听。
            // ⚠️ `s.pid` 是 u32、`backend_pid` 是 u64，这里统一成 u64 再杀。
            let pid = handle_pid.map(|p| p as u64).or(claimed_pid);
            if let Some(pid) = pid {
                let _ = tokio::task::spawn_blocking(move || kill_by_pid(pid)).await;
                self.logs
                    .info(name, format!("没有进程句柄，按 pid {pid} 强制结束"));
            }
        }
    }

    // =======================================================================
    // 可选扩展（DLC）托管
    //
    // ⚠️ 这一块与内置服务（office/memory/bili/douyin/git）**完全隔离**：
    //    独立的登记表 `extensions`、独立的子进程表 `ext_children`、
    //    独立的 gate。不进 ensureRunning、不进 watchdog、不进 stop_all 的
    //    「服务循环」（只在最后单独收一次扩展）。
    //    理由：内置服务是「有没有都得就绪」的硬要求，扩展是「装了才可选启动」的
    //    软能力。混在一起必然会出现「巡检把没启的扩展当故障反复重拉」这类坏行为。
    // =======================================================================

    /// `GET /extensions` 与 `/status.extensions` 用的序列化。
    ///
    /// 字段口径按蓝图：`id` / `installed` / `running` / `port` / `workspacePath`。
    /// `workspacePath` 是**规范化的绝对路径**（`<UC 根>\extensions\vr-garden\workspace`），
    /// 前端「首次点开弹窗一键复制」直接用它，所以这里不能给相对路径、不能带 `\\?\` 前缀。
    pub async fn extensions_json(&self, force_scan: bool, do_probe: bool) -> Value {
        // ⚠️ 先把「扫盘结果」整份抄出来、**放锁**，再做 http 探测。
        //    绝不能拿着 `std::sync::MutexGuard` 去 `.await` —— 那个 guard 不是 `Send`，
        //    整个 handler 的 future 就不再 `Send`，axum 直接编不过
        //    （报的是「Handler trait bound 不满足」，很容易误导人）。
        let (roots, snapshots) = {
            let Ok(mut reg) = self.extensions.lock() else {
                self.logs.error("extensions", "extensions 锁异常，extensions_json 返回空");
                return json!({
                    "count": 0,
                    "runningCount": 0,
                    "extensions": [],
                    "error": "extensions-lock-poisoned",
                });
            };
            reg.refresh(force_scan);
            let roots: Vec<String> = reg.roots.iter().map(|r| r.display().to_string()).collect();
            let snaps: Vec<crate::extensions::ExtensionEntry> =
                reg.entries.values().cloned().collect();
            (roots, snaps)
        };

        let mut list: Vec<Value> = Vec::new();

        // ⚠️ 防火墙检测要在**放锁之后、拼 JSON 之前**跑，而且要挪到 blocking 线程池：
        //    netsh 全量查询实测 0.5 秒上下，规则多的机器更慢，直接在 async 里跑
        //    会把 tokio worker 占死。查询本身带 1 秒 TTL 缓存（`firewall_statuses`），
        //    N 个扩展也只查一次 netsh。
        //
        // ⚠️ 只在 `GET /extensions` 里查，`/status` 里**不查**：
        //    桌面端每秒轮询一次 `/status`，每次去跑 netsh（0.5s + 8600 行输出）
        //    等于让用户的风扇一直转。`extensions_json(force_scan, do_probe)` 的
        //    `do_probe` 已经在区分这两种调用方，这里复用同一个开关。
        let (firewall_checked, firewall_map) = if do_probe {
            let programs: Vec<PathBuf> = snapshots
                .iter()
                .filter_map(|e| resolve_entry_exe(&e.dir, &e.manifest.entry).ok())
                .collect();
            let (checked, map) = tokio::task::spawn_blocking(move || firewall_statuses(&programs))
                .await
                .unwrap_or((false, BTreeMap::new()));
            (checked, Some(map))
        } else {
            (false, None)
        };

        for e in snapshots {
            let (health_ok, health_detail) = if do_probe && e.running {
                probe_health(&self.client, e.port(), &e.health_path()).await
            } else {
                (false, String::new())
            };
            // ⚠️ 探测结果只用于展示，**不回写登记表** —— 读接口不该有副作用。
            let ws = e.workspace_path();
            let dirs = e.dirs();

            // 防火墙：查到就给结论文本；exe 还没编译出来时**照样给键**，
            // 只是 `checked`/`allowed` 为 false、`program` 为空、`hint` 说明找不到 exe。
            // 键必须存在 —— 前端按 DTO 反序列化，缺键会让整个列表项解析失败。
            let firewall = match resolve_entry_exe(&e.dir, &e.manifest.entry) {
                Ok(exe_path) => {
                    let key = normalize_path_for_compare(
                        &normalize_abs_path(&exe_path).to_string_lossy(),
                    );
                    match firewall_map.as_ref().and_then(|m| m.get(&key)) {
                        Some(st) => serde_json::to_value(st).unwrap_or(Value::Null),
                        None => serde_json::to_value(FirewallStatus {
                            checked: firewall_checked,
                            allowed: false,
                            program: normalize_abs_path(&exe_path).to_string_lossy().to_string(),
                            hint: crate::extensions::firewall_hint(
                                Some(&exe_path),
                                false,
                                firewall_checked,
                            ),
                        })
                        .unwrap_or(Value::Null),
                    }
                }
                Err(_) => serde_json::to_value(FirewallStatus {
                    checked: false,
                    allowed: false,
                    program: String::new(),
                    hint: crate::extensions::firewall_hint(None, false, false),
                })
                .unwrap_or(Value::Null),
            };
            // 局域网候选地址：端口用**当前生效**那个（递推过的也要给对）。
            // 没网 ⇒ `null`，不是错误。
            let lan = lan_address(e.port());
            let lan_enabled = read_lan_enabled(&dirs);

            list.push(json!({
                "id": e.id,
                "name": if e.manifest.name.is_empty() { e.id.clone() } else { e.manifest.name.clone() },
                "version": e.manifest.version,
                "description": e.manifest.description,
                "installed": e.installed,
                "running": e.running,
                "ready": if e.running { health_ok } else { false },
                // `port` = 当前**生效**的端口（跑起来后可能是自动递推出来的那个），
                // `defaultPort` = 清单里写的那个（19390）。
                // ⚠️ 两个必须都给：调用方要连的是 `port`；界面展示"默认 19390"用 `defaultPort`。
                //    只给一个就会出现"显示 19390、实际连 19410"这种最难查的错。
                "port": e.port(),
                "defaultPort": e.default_port(),
                "portFallback": e.port() != e.default_port(),
                "pid": e.pid,
                "startedAt": e.started_at,
                "healthPath": e.health_path(),
                "healthError": health_detail,
                // 规范化绝对路径（前端一键复制用）
                "workspacePath": ws.to_string_lossy(),
                "dataPath": normalize_abs_path(&dirs.data).to_string_lossy(),
                "modelsPath": normalize_abs_path(&dirs.models).to_string_lossy(),
                "workersPath": normalize_abs_path(&dirs.workers).to_string_lossy(),
                "entry": e.manifest.entry,
                "dir": e.dir.to_string_lossy(),
                "lastError": e.last_error,
                // ---- 2026-12-14 加：三个只读字段，现有字段一个不动 ----
                // 局域网候选地址 `<ip>:<port>`，取不到就是 null（完全没网时）。
                "lanAddress": lan,
                // switches.json 里那个开关的值，免得前端去读文件。
                "lanEnabled": lan_enabled,
                // 防火墙专用网络入站放行的只读检测结论。
                "firewall": firewall,
            }));
        }
        let running = list
            .iter()
            .filter(|v| v.get("running").and_then(Value::as_bool) == Some(true))
            .count();
        json!({
            "ok": true,
            // `roots` 同时给出扫描根，便于排障（「为什么我放了目录没显示」）。
            "roots": roots,
            "count": list.len(),
            "runningCount": running,
            "extensions": list,
        })
    }

    /// `/status` 里的扩展摘要。**只读、不探测**（高频轮询，别每次都打 http）。
    /// 扫盘走 1 秒 TTL 缓存，避免桌面端每秒一次 `/status` 时反复 readdir。
    pub fn extensions_summary(&self) -> Value {
        let Ok(mut reg) = self.extensions.lock() else {
            self.logs.error("extensions", "extensions 锁异常，extensions_summary 返回空");
            return json!({
                "count": 0,
                "runningCount": 0,
                "items": [],
                "error": "extensions-lock-poisoned",
            });
        };
        reg.refresh(false);
        let list: Vec<Value> = reg
            .entries
            .values()
            .map(|e| {
                json!({
                    "id": e.id,
                    "name": if e.manifest.name.is_empty() { e.id.clone() } else { e.manifest.name.clone() },
                    "installed": e.installed,
                    "running": e.running,
                    // `port` = 当前生效（可能是递推后的），`defaultPort` = 清单那个
                    "port": e.port(),
                    "defaultPort": e.default_port(),
                    "workspacePath": e.workspace_path().to_string_lossy(),
                    // 需求规定 `/status.extensions.items` 也要带这两个。
                    // ⚠️ `firewall` **不在这里** —— 那个要跑 netsh，高频轮询扛不住。
                    "lanAddress": lan_address(e.port()),
                    "lanEnabled": read_lan_enabled(&e.dirs()),
                })
            })
            .collect();
        json!({
            "count": list.len(),
            "runningCount": reg.running_count(),
            "items": list,
        })
    }

    /// 停掉一个扩展。
    ///
    /// 返回 `(是否真的停过, 备注)`。`stopped=false` 表示本来就没在跑（幂等）。
    ///
    /// ⚠️ 两条路径：
    ///   · 有 `Child` 句柄 ⇒ 先 `kill()`（本代拉起的）；
    ///   · 没有句柄（认领来的孤儿 / 上一代 supervisor 遗留）⇒ 按 pid 杀进程树。
    ///     与 `stop_service` 里 2026-12-06 那个坑同一个道理：只清状态不杀进程，
    ///     下次界面还是「已停止」而 19390 一直有人听着。
    ///
    /// ⚠️ 杀完必须**确认端口真的空了**再返回。否则前端「启动 → 停止 → 立刻再启动」
    ///    会撞上「端口被占用」，用户以为是启动坏了。
    pub async fn stop_extension(&self, id: &str) -> (bool, String) {
        let (was_running, pid, port) = {
            let Ok(mut reg) = self.extensions.lock() else {
                self.logs.error("extensions", format!("{id}: extensions 锁异常，无法停止"));
                return (false, "extensions-lock-poisoned".to_string());
            };
            match reg.get_mut(id) {
                Some(e) => {
                    let snap = (e.running, e.pid, e.port());
                    e.mark_stopped();
                    snap
                }
                None => return (false, format!("未登记的扩展：{id}")),
            }
        };

        let mut ch = self.ext_children.lock().await;
        let removed = ch.remove(id);
        drop(ch);

        if let Some(mut child) = removed {
            // ⚠️ 顺序很重要：**先按 pid 杀进程树，再 `kill()` 收割句柄**。
            //    反过来的话 `kill()` 会 `wait()` 掉子进程，pid 立刻可能被系统复用，
            //    这时再 `taskkill /PID` 就有杀错进程的风险（虽然窗口极小，但没必要赌）。
            //    garden 会再拉 worker，所以必须整棵树带走，不能只杀父进程。
            if let Some(p) = child.id() {
                kill_tree_by_pid(p);
            }
            let _ = child.kill().await;
            let released = wait_port_released(port, STOP_TIMEOUT).await;
            let detail = if released {
                format!("已停止（端口 {port} 已释放）")
            } else {
                format!("已发出停止，但端口 {port} 仍被占用（可能有别的进程）")
            };
            self.logs.info("extensions", format!("{id}: {detail}"));
            return (true, detail);
        }

        if let Some(p) = pid {
            kill_tree_by_pid(p);
            let released = wait_port_released(port, STOP_TIMEOUT).await;
            let detail = if released {
                format!("没有进程句柄，按 pid {p} 结束进程树（端口 {port} 已释放）")
            } else {
                format!("按 pid {p} 结束进程树后端口 {port} 仍被占用")
            };
            self.logs.info("extensions", format!("{id}: {detail}"));
            return (true, detail);
        }

        if was_running {
            return (
                true,
                "已标记停止（未找到对应进程，可能已自行退出）".to_string(),
            );
        }
        (false, format!("{id} 本来就没在运行"))
    }

    /// 拉起一个扩展。
    ///
    /// 流程（每一步失败都要把原因写进 `lastError` 并保持 `running=false`）：
    ///   1. 重扫 + 取登记项（必须 `installed`，否则明确报「未安装」）；
    ///   2. 已经在跑 ⇒ 幂等返回；
    ///   3. 端口被别人占着 ⇒ 拒绝启动（**绝不**抢端口、绝不杀别人的进程）；
    ///   4. `create_dir_all` 出 workspace/data；
    ///   5. 按 dist → release → debug 找可执行文件；
    ///   6. 拉起并注入 GARDEN_* / CONSOLE_* 环境变量；
    ///   7. 等 `/healthz` 就绪（上限 `READY_TIMEOUT`），超时则杀进程并报错。
    pub async fn start_extension(&self, id: &str) -> Result<Value, (StatusCode, Value)> {
        // 1. 重扫后取项。`/extensions/:id/start` 之前先强制重扫，保证
        //    「刚编译出来的 exe」立刻能被找到（开发态最常见的一个坑）。
        let (dir, entry, port, health_path, dirs, workspace_shown) = {
            let Ok(mut reg) = self.extensions.lock() else {
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    json!({ "ok": false, "code": "extensions-lock-poisoned", "error": "扩展状态锁异常" }),
                ));
            };
            reg.scan();
            let Some(e) = reg.get(id).cloned() else {
                return Err((
                    StatusCode::NOT_FOUND,
                    json!({ "ok": false, "code": "unknown-extension", "error": format!("没有这个扩展：{id}") }),
                ));
            };
            if !e.installed {
                return Err((
                    StatusCode::CONFLICT,
                    json!({ "ok": false, "code": "not-installed", "error": format!("{id} 的清单已不在磁盘上（可能已被卸载）") }),
                ));
            }
            if e.running {
                return Ok(json!({
                    "ok": true,
                    "alreadyRunning": true,
                    "id": e.id,
                    "port": e.port(),
                    "pid": e.pid,
                }));
            }
            (
                e.dir.clone(),
                e.manifest.entry.clone(),
                e.port(),
                e.health_path(),
                e.dirs(),
                e.workspace_path(),
            )
        };

        // 2b. ⚠️⚠️ **孤儿清理必须在这里做**，也就是在下面「端口被占就递推」**之前**。
        //
        //    为什么顺序不能反：上一代 supervisor 被杀（或崩了）时，garden 子进程会
        //    变成孤儿继续占着默认端口。如果先走递推逻辑，它只会看到"19390 被占"
        //    然后换到 19410 —— 孤儿永远没人清、端口永远回不来，而且每重启一次
        //    supervisor 就往后再挪一格。实测（Cargo.lock 那种"看起来起了其实没起"）
        //    正是这类症状。
        //
        //    判据必须是**精确**的（见 `orphan_is_ours`）：只认「端口监听者的 exe 路径
        //    == 本扩展的 entry exe 路径」。查不到路径、路径对不上、或者是本代已经
        //    握有句柄的 PID ⇒ 一律不杀，退化回原来的递推行为。
        //    端口号相近绝不构成杀人的理由。
        let exe_result = resolve_entry_exe(&dir, &entry);
        let expected_exe = exe_result.as_ref().ok().cloned();
        // 清单里的默认端口（下文也可能被递推换成别的，所以先留一份原始值）。
        let preferred_port = port;
        if is_port_listening(preferred_port) {
            if let Some(expected) = expected_exe.as_ref() {
                let owned: Vec<u32> = {
                    let g = self.ext_children.lock().await;
                    g.values().filter_map(|c| c.id()).collect()
                };
                // netstat + powershell 是同步阻塞调用，挪到 blocking 线程池里跑，
                // 别占着 tokio worker。
                let port_for_probe = preferred_port;
                let listener =
                    tokio::task::spawn_blocking(move || inspect_port_listener(port_for_probe))
                        .await
                        .unwrap_or_default();
                let orphan =
                    orphan_is_ours(listener.pid, listener.exe.as_deref(), expected, &owned);
                if orphan {
                    let pid = listener.pid.unwrap_or_default();
                    self.logs.info(
                        "extensions",
                        format!(
                            "{id}: 端口 {preferred_port} 上的 pid {pid} 的可执行文件正是 {} —— 判定为上次遗留的孤儿进程，先清掉再拉起",
                            expected.display()
                        ),
                    );
                    kill_tree_by_pid(pid);
                    if wait_port_released(preferred_port, STOP_TIMEOUT).await {
                        self.logs.info(
                            "extensions",
                            format!("{id}: 孤儿进程 {pid} 已清理，端口 {preferred_port} 已释放"),
                        );
                    } else {
                        // 清不掉也要说清，然后照旧走递推 —— 不能因为清不掉就不启动。
                        let msg = format!(
                            "端口 {preferred_port} 上的孤儿进程 {pid} 清理后仍占用端口，将改用其它端口"
                        );
                        self.logs.warn("extensions", format!("{id}: {msg}"));
                    }
                } else {
                    // 不是孤儿：把「为什么不杀」写进 lastError，省得用户看着
                    // 「端口被占却自动换了端口」一头雾水。这条不是失败，
                    // 所以只记 warn 日志 + 不覆盖真正的错误。
                    let why = match (listener.pid, listener.exe.as_deref()) {
                        (None, _) => "查不到占用端口的进程".to_string(),
                        (Some(pid), None) => format!("pid {pid} 的可执行文件路径查不到"),
                        (Some(pid), Some(got)) => format!(
                            "pid {pid} 的可执行文件是 {}，与本扩展的 {} 不一致",
                            got.display(),
                            expected.display()
                        ),
                    };
                    self.logs.warn(
                        "extensions",
                        format!(
                            "{id}: 端口 {preferred_port} 被占用但不认定为孤儿（{why}），按原规则递推"
                        ),
                    );
                }
            }
        }

        // 3. 端口选择：先用清单的 defaultPort；被占就**自动递推**找空闲端口。
        //
        // ⚠️⚠️ 2026-12-13 改（猫猫拍板，块 3 分组 A）：原来这里是「被占就 409 拒绝」。
        //    实测 19390 会被 UC 桌面端自己占走 —— 它连接控制面 19395 时，系统给它分配
        //    的**本地出站端口**可能正好落在 19390，而且这条连接是常驻的（20 秒后仍不退）。
        //    蓝图 §2 那句「19390 不与现有端口冲突」只考虑了监听端口，漏了出站临时端口。
        //    ⇒ 死守 19390 的结果是：用户点「开启花园」时随机撞上一次 409 卡死，
        //      而他完全看不出为什么（那是 UC 自己的连接占的）。
        //
        //    规则（猫猫定）：
        //      · 未显式覆盖端口时，defaultPort 被占就往后递推；
        //      · **跳过 UC 保留段 `19391..=19409`**（里面有 memory 19391、bili 19394、
        //        控制面 19395、douyin 19396、DSH 门牌 19397、git 19398…）；
        //      · 在 `19410..=19430` 里取第一个本机空闲端口；
        //      · 递推出来的端口要**如实回显**（`port` 是实际跑的，`defaultPort` 是清单那个）。
        //
        //    ⚠️ 仍然不抢：递推只找**没人监听**的端口，绝不 kill 别人进程。
        //    ⚠️ 显式 GARDEN_PORT 时不递推：用户明确指定的端口被占，就该报错让他知道，
        //       而不是偷偷换一个 —— 那种"看起来起了、其实在别的端口"最难查。
        //    （`preferred_port` 在上面孤儿清理那一段开头就取好了，见那里的注释。）
        let port = match self.ext_port_override {
            // 显式指定了端口 ⇒ 不递推，被占就报错（见字段注释）
            Some(_) => preferred_port,
            None => {
                if is_port_listening(preferred_port) {
                    match pick_extension_port() {
                        Some(p) => {
                            self.logs.info(
                                "extensions",
                                format!(
                                    "{id}: 默认端口 {preferred_port} 已被占用（可能是 UC 桌面的出站临时端口），自动改用 {p}"
                                ),
                            );
                            p
                        }
                        None => {
                            let msg = format!(
                                "端口 {preferred_port} 已被占用，且在 {:?} 里也没找到空闲端口",
                                EXT_PORT_FALLBACK_RANGE
                            );
                            self.set_extension_error(id, msg.clone());
                            self.logs.error("extensions", format!("{id}: {msg}"));
                            return Err((
                                StatusCode::CONFLICT,
                                json!({ "ok": false, "code": "no-free-port", "error": msg, "port": preferred_port }),
                            ));
                        }
                    }
                } else {
                    preferred_port
                }
            }
        };

        if is_port_listening(port) {
            let msg = format!("端口 {port} 已被占用，不是本托管器拉起的进程，拒绝启动");
            self.set_extension_error(id, msg.clone());
            self.logs.error("extensions", format!("{id}: {msg}"));
            return Err((
                StatusCode::CONFLICT,
                json!({ "ok": false, "code": "port-in-use", "error": msg, "port": port }),
            ));
        }

        // 4. 点「启动」才建目录（扫描阶段绝不建，保持「只读清单」的语义）。
        for d in [&dirs.workspace, &dirs.data] {
            if let Err(e) = std::fs::create_dir_all(d) {
                let msg = format!("创建目录失败 {}：{e}", d.display());
                self.set_extension_error(id, msg.clone());
                self.logs.error("extensions", format!("{id}: {msg}"));
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    json!({ "ok": false, "code": "mkdir-failed", "error": msg }),
                ));
            }
        }

        // 5. 找可执行文件（dist → release → debug）。
        //    上面孤儿判据已经解析过一次，这里直接复用结果（中间没有任何代码动过磁盘）。
        let exe = match exe_result {
            Ok(p) => p,
            Err(msg) => {
                self.set_extension_error(id, msg.clone());
                self.logs.error("extensions", format!("{id}: {msg}"));
                return Err((
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({ "ok": false, "code": "entry-not-found", "error": msg }),
                ));
            }
        };

        // 6. 拉起。监听地址由数据目录下 switches.json 的 lanEnabled 决定
        //    （缺文件/读不出来按 false = 只听回环，见 `read_lan_enabled`）。
        let lan_enabled = read_lan_enabled(&dirs);
        if lan_enabled {
            self.logs.info(
                "extensions",
                format!("{id}: switches.json 里 lanEnabled=true，garden 将监听 0.0.0.0"),
            );
        }
        let child = match spawn_extension(
            &exe,
            &dirs,
            port,
            &self.layout.data_root,
            &self.internal_token,
            lan_enabled,
        ) {
            Ok(c) => c,
            Err(e) => {
                let msg = format!("拉起失败（{}）：{e}", exe.display());
                self.set_extension_error(id, msg.clone());
                self.logs.error("extensions", format!("{id}: {msg}"));
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    json!({ "ok": false, "code": "spawn-failed", "error": msg }),
                ));
            }
        };
        let child_pid = child.id();
        {
            let Ok(mut reg) = self.extensions.lock() else {
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    json!({ "ok": false, "code": "extensions-lock-poisoned", "error": "扩展状态锁异常" }),
                ));
            };
            if let Some(e) = reg.get_mut(id) {
                e.mark_running(child_pid, port);
            }
        }
        self.ext_children.lock().await.insert(id.to_string(), child);
        self.logs.info(
            "extensions",
            format!(
                "{id}: 已拉起 {}（pid {:?}，端口 {port}），等待 {health_path} 就绪",
                exe.display(),
                child_pid
            ),
        );

        // 7. 等就绪。
        //
        // ⚠️ 这个循环里**不持任何锁**等。每轮重新取锁只做「状态没被别人停掉吧」的检查，
        //    否则 `stop_extension` 会被卡在这 15 秒里，用户点「停止」会像死了一样。
        let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
        let mut last_detail = String::new();
        while tokio::time::Instant::now() < deadline {
            {
                // 被 stop 了（running 变 false）⇒ 立刻退出，别再把状态改回 running。
                let Ok(reg) = self.extensions.lock() else {
                    return Err((
                        StatusCode::INTERNAL_SERVER_ERROR,
                        json!({ "ok": false, "code": "extensions-lock-poisoned", "error": "扩展状态锁异常" }),
                    ));
                };
                match reg.get(id) {
                    Some(e) if e.running => {}
                    _ => {
                        return Ok(json!({
                            "ok": true,
                            "id": id,
                            "stoppedDuringStart": true,
                        }));
                    }
                }
            }
            // 子进程自己退了（比如缺 dll、参数不对）⇒ 别干等到 15 秒。
            let exited = {
                let mut ch = self.ext_children.lock().await;
                match ch.get_mut(id) {
                    Some(c) => matches!(c.try_wait(), Ok(Some(_))),
                    None => true,
                }
            };
            if exited {
                let msg = format!("子进程启动后立刻退出（{}）", exe.display());
                self.set_extension_error(id, msg.clone());
                let mut ch = self.ext_children.lock().await;
                ch.remove(id);
                {
                    let Ok(mut reg) = self.extensions.lock() else {
                        return Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            json!({ "ok": false, "code": "extensions-lock-poisoned", "error": "扩展状态锁异常" }),
                        ));
                    };
                    if let Some(e) = reg.get_mut(id) {
                        e.mark_stopped();
                    }
                }
                self.logs.error("extensions", format!("{id}: {msg}"));
                return Err((
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({ "ok": false, "code": "exited-early", "error": msg }),
                ));
            }

            let (ok, detail) = probe_health(&self.client, port, &health_path).await;
            if ok {
                {
                    let Ok(mut reg) = self.extensions.lock() else {
                        return Err((
                            StatusCode::INTERNAL_SERVER_ERROR,
                            json!({ "ok": false, "code": "extensions-lock-poisoned", "error": "扩展状态锁异常" }),
                        ));
                    };
                    if let Some(e) = reg.get_mut(id) {
                        e.ready = true;
                        e.last_error.clear();
                    }
                }
                self.logs.info(
                    "extensions",
                    format!("{id}: 就绪（端口 {port}{health_path}）"),
                );
                return Ok(json!({
                    "ok": true,
                    "id": id,
                    "port": port,
                    // 与 port 不同 ⇒ 说明默认端口被占、自动递推过了。
                    // 两个都给，界面/调用方能一眼看出"为什么不是 19390"。
                    "defaultPort": preferred_port,
                    "portFallback": port != preferred_port,
                    "pid": child_pid,
                    "workspacePath": workspace_shown.to_string_lossy(),
                }));
            }
            if !detail.is_empty() {
                last_detail = detail;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        // 超时：把进程收掉，状态归零，报错。
        // ⚠️ 超时**不能留着进程不管** —— 否则界面上「启动失败」，端口却被占着，
        //    用户再点启动会撞 port-in-use，怎么试都起不来。
        let msg = format!(
            "启动超时：{} 秒内 {health_path} 未就绪{}",
            READY_TIMEOUT.as_secs(),
            if last_detail.is_empty() {
                String::new()
            } else {
                format!("（最后错误：{last_detail}）")
            }
        );
        let _ = self.stop_extension(id).await;
        self.set_extension_error(id, msg.clone());
        self.logs.error("extensions", format!("{id}: {msg}"));
        Err((
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "ok": false, "code": "not-ready", "error": msg }),
        ))
    }

    /// 平滑重启一个扩展：停（如果在跑）→ 等端口释放 → 重新拉起 → 等就绪 → 回包。
    ///
    /// **幂等语义**：本来没在跑时等价于 `start_extension`，回包 `wasRunning: false`。
    ///
    /// ⚠️ 复用 `stop_extension` / `start_extension`，**不另抄一遍拉起流程**：
    ///    拉起流程里有端口递推、孤儿清理、环境变量注入、等就绪、失败收尸这一串，
    ///    抄一份的结果必然是"两份代码各修一半"——那种偏差最后都表现为
    ///    "start 能用 restart 不能"这类谁也说不清的问题。
    ///
    /// ⚠️ 停和起之间**什么都不用额外等**：`stop_extension` 内部已经
    ///    `wait_port_released(port, STOP_TIMEOUT)` 确认端口真空了才返回。
    ///    这里再补一次 200ms 的睡眠只会让"重启"变慢，不解决任何问题。
    ///
    /// ⚠️ 回包字段与 `/extensions/:id/start` **同构**，另外加两个：
    ///    `restarted: true`（这是个重启，不是手工启动）与 `wasRunning`（重启前在不在跑）。
    ///    前端两处共用同一个 DTO，多出来的字段不影响解析。
    pub async fn restart_extension(&self, id: &str) -> Result<Value, (StatusCode, Value)> {
        // 先重扫，确保「刚编译出来的 exe」立刻能被找到（与 start 的第一个动作一致）。
        let was_running = {
            let Ok(mut reg) = self.extensions.lock() else {
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    json!({ "ok": false, "code": "extensions-lock-poisoned", "error": "扩展状态锁异常" }),
                ));
            };
            reg.scan();
            match reg.get(id) {
                None => {
                    return Err((
                        StatusCode::NOT_FOUND,
                        json!({ "ok": false, "code": "unknown-extension", "error": format!("没有这个扩展：{id}") }),
                    ));
                }
                Some(e) => e.running,
            }
        };

        // 没在跑就跳过停止：`stop_extension` 在这种情况下也会走到登记表里把
        // last_error 留着、并把 pid 清一遍，虽然幂等，但会白写一次日志。
        let stop_detail = if was_running {
            let (stopped, detail) = self.stop_extension(id).await;
            self.logs.info(
                "extensions",
                format!("{id}: 重启前先停止（stopped={stopped}）：{detail}"),
            );
            Some(detail)
        } else {
            None
        };

        match self.start_extension(id).await {
            Ok(mut body) => {
                // 只加字段，不改 start 原有的任何字段（同构是硬要求）。
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("restarted".to_string(), json!(true));
                    obj.insert("wasRunning".to_string(), json!(was_running));
                    if let Some(d) = stop_detail {
                        obj.insert("stopDetail".to_string(), json!(d));
                    }
                }
                self.logs.info(
                    "extensions",
                    format!("{id}: 重启完成（重启前 running={was_running}）"),
                );
                Ok(body)
            }
            Err((code, mut body)) => {
                // ⚠️ 失败时 `start_extension` 已经把原因写进 lastError 并记了 error 日志，
                //    这里只补 `restarted`/`wasRunning`，让前端能区分"这次是重启失败"
                //    而不是"用户点启动失败"。**不覆盖**它的 error 文本。
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("restarted".to_string(), json!(true));
                    obj.insert("wasRunning".to_string(), json!(was_running));
                    obj.insert("stopDetail".to_string(), json!(stop_detail));
                }
                Err((code, body))
            }
        }
    }

    fn set_extension_error(&self, id: &str, msg: String) {
        let Ok(mut reg) = self.extensions.lock() else {
            self.logs.error("extensions", format!("{id}: extensions 锁异常，无法记录错误：{msg}"));
            return;
        };
        if let Some(e) = reg.get_mut(id) {
            e.last_error = msg;
        }
    }

    /// supervisor 退出时收掉所有扩展子进程。
    ///
    /// ⚠️ 与 `stop_all` 的关系：`stop_all` 收的是内置服务，扩展单独收
    ///    （见 `stop_all` 末尾那次 `stop_all_extensions`）。
    ///    预留成独立函数是为了将来「只停扩展不停服务」之类的场景能复用。
    pub async fn stop_all_extensions(&self, reason: &str) {
        let ids: Vec<String> = {
            let Ok(reg) = self.extensions.lock() else {
                self.logs.error("extensions", "extensions 锁异常，跳过 stop_all_extensions");
                return;
            };
            reg.entries
                .values()
                .filter(|e| e.running)
                .map(|e| e.id.clone())
                .collect()
        };
        if ids.is_empty() {
            return;
        }
        self.logs.info(
            "extensions",
            format!("停止全部扩展（{reason}）：{}", ids.join(", ")),
        );
        for id in ids {
            let _ = self.stop_extension(&id).await;
        }
    }

    fn service_gate(&self, name: &str) -> Arc<AsyncMutex<()>> {
        let Ok(mut gates) = self.service_gates.lock() else {
            self.logs.error("supervisor", "service_gates 锁异常，使用独立临时锁");
            return Arc::new(AsyncMutex::new(()));
        };
        gates
            .entry(name.to_string())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    pub async fn start_service(&self, name: &str, force_restart: bool) {
        if MEDIA_SERVICES.contains(&name) {
            let _gate = self.media_gate.lock().await;
            let enabled = match self.services.lock() {
                Ok(g) => g.get(name).map(|s| s.enabled).unwrap_or(false),
                Err(_) => {
                    self.logs.error(name, "services 锁异常，拒绝启动媒体服务");
                    return;
                }
            };
            if !enabled {
                return;
            }
            return self.start_service_inner(name, force_restart).await;
        }
        let svc_gate = self.service_gate(name);
        let _guard = svc_gate.lock().await;
        self.start_service_inner(name, force_restart).await;
    }

    async fn start_service_inner(&self, name: &str, force_restart: bool) {
        let Some(port) = self.ports.for_service(name) else {
            return;
        };
        let Some(_expect) = service_id(name) else {
            return;
        };

        if force_restart {
            self.logs.info(name, "强制重启：先停掉旧实例");
            self.stop_service(name).await;
            if name == "memory" && self.service_probe(name, 800).await.state != ProbeState::Down { return; }
            tokio::time::sleep(Duration::from_millis(200)).await;
        } else {
            let p = self.service_probe(name, 800)
            .await;
            match p.state {
                ProbeState::Ready => {
                    let Ok(mut g) = self.services.lock() else {
                        self.logs.error(name, "services 锁异常，无法更新认领状态");
                        return;
                    };
                    if let Some(s) = g.get_mut(name) {
                        s.phase = "ready".to_string();
                        s.ready_at = Some(Utc::now().to_rfc3339());
                        s.last_error.clear();
                        s.failures = 0;
                        let claimed_pid =
                            p.body.and_then(|b| b.get("pid").and_then(|v| v.as_u64()));
                        s.backend_pid = claimed_pid;
                        // ⚠️⚠️ 2026-12-06 修（复审发现，阻断 C5）：
                        //    原来只写 `backend_pid`，**不写 `s.pid`、也不放进 `children`**。
                        //    而 `stop_service` 只杀 `children` 里的句柄 ⇒ `/stop` 把 phase 改成
                        //    "stopped" 就返回了，进程实际还在跑；下次探活又把它报回 `ready`。
                        //    实测：控制面单独死掉后 office 成孤儿仍在监听，第二代启动认领它，
                        //    `/stop` 返回 stopped 但孤儿 alive=true，再查 `/status` 却是 ready。
                        //    ⇒ 认领时把 pid 也记进 `s.pid`，并在 `stop_service` 里对没有句柄的
                        //      `backend_pid` 走系统杀进程（按 pid 杀，Windows 上是 taskkill /F）。
                        if s.pid.is_none() {
                            // `s.pid` 是 u32（`Child::id()` 的类型），这里收敛一下
                            s.pid = claimed_pid.map(|p| p as u32);
                        }
                    }
                    self.logs
                        .info(name, format!("端口 {port} 上已是本服务，直接认领"));
                    return;
                }
                ProbeState::Foreign => {
                    let Ok(mut g) = self.services.lock() else {
                        self.logs.error(name, "services 锁异常，无法记录端口占用");
                        return;
                    };
                    if let Some(s) = g.get_mut(name) {
                        s.phase = "failed".to_string();
                        s.last_error = format!("端口 {port} 被占用：{}", p.detail);
                    }
                    self.logs
                        .error(name, format!("端口 {port} 被占用：{}", p.detail));
                    return;
                }
                ProbeState::Down => {}
            }
        }

        let Some(bin) = self.resolve_service_bin(name) else {
            let Ok(mut g) = self.services.lock() else {
                self.logs.error(name, "services 锁异常，无法记录缺二进制");
                return;
            };
            if let Some(s) = g.get_mut(name) {
                s.phase = "failed".to_string();
                s.last_error = format!("找不到 Rust 可执行文件 console-{name}");
            }
            self.logs
                .error(name, format!("找不到 Rust 可执行文件 console-{name}"));
            return;
        };

        let my_epoch = {
            let Ok(mut g) = self.services.lock() else {
                self.logs.error(name, "services 锁异常，无法推进启动 epoch");
                return;
            };
            let s = g.get_mut(name).unwrap();
            s.epoch += 1;
            s.phase = "starting".to_string();
            s.started_at = Some(Utc::now().to_rfc3339());
            s.last_error.clear();
            s.epoch
        };

        let mut cmd = Command::new(&bin);

        // ⚠️⚠️ 2026-12-07 加（老大实撞：桌面上冒出三个黑窗口，关掉就把 office/bili 停了）：
        //    supervisor 是用 `console-subsystem` 编的，但它 `spawn` 出来的子进程默认会
        //    **各分配一个控制台窗口**。Windows 上表现为前台弹出一个个黑色 cmd 框，
        //    而用户很自然会去关掉它们 —— 一关，对应的服务就没了。
        //    旧 Node 版是 `detached: true` + 不占终端，所以从来没有这个问题。
        //    ⇒ 子进程一律用 `CREATE_NO_WINDOW`（0x0800_0000）启动，完全不建窗口。
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        cmd.env("CONSOLE_DATA_ROOT", &self.layout.data_root)
            .env("CONSOLE_MODELS_ROOT", &self.layout.models_root)
            .env("CONSOLE_PORT", self.ports.control.to_string())
            .env("OFFICE_PORT", self.ports.office.to_string())
            .env("UC_MEMORY_V2_PORT", self.ports.memory.to_string())
            .env("MEDIA_PORT", self.ports.media.to_string())
            .env("GIT_PORT", self.ports.git.to_string())
            .env_remove("UC_MEMORY_V2_SUPERVISOR_TOKEN")
            .env_remove("UC_MEMORY_V2_SUPERVISOR_TOKEN_FILE")
            .env_remove("UC_MEMORY_V2_PRINCIPALS_FILE")
            .env("CONSOLE_INTERNAL_TOKEN", &self.internal_token)
            .env("OFFICE_INTERNAL_TOKEN", &self.internal_token)
            // ⚠️⚠️ 2026-12-06 加（复审发现，阻断 C3）：
            //    `Command::env()` 只是**追加/覆盖**，**不会清除**父进程已有的同名变量。
            //    而各服务的目录推导优先级是「自己的 *_DATA_DIR > CONSOLE_DATA_ROOT」。
            //    于是父环境里只要残留一个陈旧的 `MEM3_DATA_DIR`（调试时设过、忘了清），
            //    记忆库就会整个写到那个旧目录 —— 日志照打 ready、`/status` 照报 allReady:true，
            //    整套服务"看起来正常"，实际库在别处。
            //    旧 Node 的 `env.mjs:170` 是**显式覆盖** `MEM3_DATA_DIR` 的，Rust 版漏了这步。
            //    ⇒ 四个服务目录变量全部显式钉死，父环境残留一律无效。
            .env("OFFICE_DATA_DIR", self.layout.data_root.join("office"))
            .env_remove("MEM3_DATA_DIR")
            // console-media 以 UC 的 data_root 为根，自身再拼 media/<platform>/webview 与 media/config.json（§9）
            .env("MEDIA_DATA_DIR", &self.layout.data_root)
            .env("GIT_DATA_DIR", self.layout.data_root.join("git"));
        if name == "media" && std::env::var_os("MEDIA_INBOUND_SYNTHETIC").is_none() && std::env::var_os("MEDIA_INBOUND_REAL").is_none() {
            cmd.env("MEDIA_INBOUND_REAL", "1")
                .env("MEDIA_INBOUND_REAL_WAKE", "1")
                .env("MEDIA_INBOUND_POLL_MS", "8000");
        }

        if name == "memory" {
            let config = self.memory_v2_config().and_then(|(data, anchor, principals, _)| {
                if let Err(err) = crate::desktop_identity::ensure_desktop_identity(&self.layout.data_root, &principals) {
                    // Owner identity is optional for ordinary host availability. Fail closed
                    // for desktop access, without stopping existing Agent services.
                    self.logs.error("memory", err);
                }
                let worker = bin.with_file_name(if cfg!(windows) { "console-memory-v2-onnx.exe" } else { "console-memory-v2-onnx" });
                let worker = worker.canonicalize().map_err(|_| "memory-v2 ONNX worker unavailable")?;
                let models = self.layout.models_root.canonicalize().map_err(|_| "memory-v2 models root unavailable")?;
                let credential = self.layout.control_dir().join("memory-v2-supervisor.token").canonicalize()
                    .map_err(|_| "memory-v2 supervisor credential unavailable")?;
                let principals = principals.canonicalize().map_err(|_| "memory-v2 principals file unavailable")?;
                cmd.arg("--data-dir").arg(data).arg("--anchor-dir").arg(anchor)
                    .arg("--bind").arg(format!("{HOST}:{port}"))
                    .env_remove("MEM3_DATA_DIR").env_remove("MEM3_PORT")
                    .env_remove("UC_MEMORY_V2_AUTH_TOKEN").env_remove("UC_MEMORY_V2_SUPERVISOR_TOKEN")
                    .env("UC_MEMORY_V2_PRINCIPALS_FILE", principals)
                    .env("UC_MEMORY_V2_SUPERVISOR_TOKEN_FILE", credential)
                    .env("UC_MEMORY_V2_ENABLE_ISOLATED_HOST_CAPTURE", "1")
                    .env("UC_MEMORY_V2_ONNX_MODELS_ROOT", models)
                    .env("UC_MEMORY_V2_ONNX_WORKER", worker)
                    .env("UC_MEMORY_V2_ONNX_PROVIDER", "directml")
                    .env("UC_MEMORY_V2_ONNX_TIMEOUT_MS", "60000");
                Ok(())
            });
            if let Err(err) = config {
                if let Ok(mut g) = self.services.lock() {
                    if let Some(s) = g.get_mut(name) { s.phase = "failed".into(); s.last_error = err; }
                }
                return;
            }
        }

        match cmd.spawn() {
            Ok(child) => {
                let cpid = child.id();
                if let Ok(mut g) = self.services.lock() {
                    if let Some(s) = g.get_mut(name) { s.pid = cpid; }
                } else {
                    self.logs.error(name, "services 锁异常，无法记录子进程 pid");
                }
                self.children.lock().await.insert(name.to_string(), child);
            }
            Err(e) => {
                let Ok(mut g) = self.services.lock() else {
                    self.logs.error(name, format!("services 锁异常，拉起失败：{e}"));
                    return;
                };
                let s = g.get_mut(name).unwrap();
                s.phase = "failed".to_string();
                s.last_error = format!("拉起失败：{e}");
                s.failures = s.failures.saturating_add(1);
                self.logs.error(name, s.last_error.clone());
                return;
            }
        }

        let deadline = tokio::time::Instant::now() + Duration::from_secs(if name == "memory" { 100 } else { 15 });
        while tokio::time::Instant::now() < deadline {
            let epoch_changed = self.services.lock().map(|g| g[name].epoch != my_epoch).unwrap_or(true);
            if epoch_changed {
                return;
            }
            let r = self.service_probe(name, 600)
            .await;
            if r.state == ProbeState::Ready {
                if name == "memory" {
                    let expected_pid = self.services.lock().ok().and_then(|g| g[name].pid).map(u64::from);
                    if r.body.as_ref().and_then(|b| b["pid"].as_u64()) != expected_pid {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        continue;
                    }
                }
                let Ok(mut g) = self.services.lock() else {
                    self.logs.error(name, "services 锁异常，无法标记 ready");
                    return;
                };
                if let Some(s) = g.get_mut(name) {
                    if s.epoch == my_epoch {
                        s.phase = "ready".to_string();
                        s.ready_at = Some(Utc::now().to_rfc3339());
                        s.failures = 0;
                        s.backend_pid = r.body.and_then(|b| b.get("pid").and_then(|v| v.as_u64()));
                    }
                }
                self.logs.info(name, format!("就绪（端口 {port}）"));
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        let Ok(mut g) = self.services.lock() else {
            self.logs.error(name, "services 锁异常，无法记录启动超时");
            return;
        };
        if let Some(s) = g.get_mut(name) {
            if s.epoch == my_epoch {
                s.phase = "failed".to_string();
                s.last_error = format!("启动超时：127.0.0.1:{port} 未就绪");
                s.failures = s.failures.saturating_add(1);
                s.pid = None;
                s.backend_pid = None;
                drop(g);
                let _ = self.children.try_lock().ok().and_then(|mut m| m.remove(name)).map(|mut child| {
                    tokio::spawn(async move {
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                    });
                });
                return;
            }
        }
    }

    pub async fn ensure_running(&self) -> Value {
        let _gate = self.ensure_gate.lock().await;
        self.logs.info(
            "supervisor",
            format!("ensureRunning 开始（实例 {}）", self.instance_id),
        );
        tokio::join!(
            self.start_service("office", false),
            self.start_service("memory", false),
            self.start_service("git", false),
        );
        self.snapshot(true).await
    }

    pub async fn stop_all(&self, reason: &str) {
        self.logs
            .info("supervisor", format!("停止整套服务（{reason}）"));
        let _core = self.ensure_gate.lock().await;
        let _media = self.media_gate.lock().await;
        for &name in MEDIA_SERVICES {
            if let Ok(mut g) = self.services.lock() {
                if let Some(s) = g.get_mut(name) { s.enabled = false; }
            }
        }
        for &name in ALL_SERVICES {
            self.stop_service(name).await;
        }
        // ⚠️ 2026-12-13 加：扩展子进程也要收。
        //    ⚠️ 放在内置服务循环**之后**、且用独立函数：内置服务的停止逻辑一个字不改
        //    （零回归要求），扩展在它们停完之后再多收一次。
        //    ⚠️ 这里**不能**把扩展塞进 `ALL_SERVICES` —— watchdog 会把「没启的扩展」
        //    当成掉线的内置服务反复重拉，那就直接违背「默认绝不自动拉起」。
        self.stop_all_extensions(reason).await;
    }
}

pub fn build_router(state: SupervisorState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/identity", get(identity))
        .route("/status", get(status))
        .route("/ensure", post(ensure))
        .route("/retry", post(retry))
        .route("/media/service", post(set_media_service))
        .route("/stop", post(stop))
        .route("/logs", get(logs_poll))
        .route("/logs/stream", get(logs_stream))
        .route("/overview", get(overview))
        .route("/agents", get(agents_list).post(agents_upsert))
        .route("/agents/:id", delete(agents_delete))
        .route(
            "/agents/:id/workspaces",
            get(agent_workspaces_get).post(agent_workspaces_post),
        )
        .route("/sessions", get(sessions_list).post(sessions_register))
        .route(
            "/bindings",
            get(bindings_list).post(bindings_set).delete(bindings_clear),
        )
        .route("/bindings/sync", post(bindings_sync_set))
        .route("/leases", get(leases_list))
        .route("/lease/acquire", post(lease_acquire))
        .route("/lease/heartbeat", post(lease_acquire))
        .route("/lease/release", post(lease_release))
        // ⚠️ 2026-12-13 加：可选扩展（DLC）的发现与手动托管。
        //    放在最后、独立前缀 `/extensions`，不碰任何现有路由。
        .route("/extensions", get(extensions_list))
        .route("/extensions/:id/start", post(extensions_start))
        .route("/extensions/:id/stop", post(extensions_stop))
        .route("/extensions/:id/restart", post(extensions_restart))
        .layer(axum::middleware::from_fn(local_origin_guard))
        .with_state(state)
}

fn is_loopback_host_header(raw: &str) -> bool {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return false;
    }
    let host = if let Some(rest) = trimmed.strip_prefix('[') {
        match rest.split_once(']') {
            Some((ipv6, suffix)) => {
                if !suffix.is_empty()
                    && !(suffix.starts_with(':') && suffix[1..].bytes().all(|b| b.is_ascii_digit()))
                {
                    return false;
                }
                ipv6
            }
            None => return false,
        }
    } else if let Some((h, p)) = trimmed.rsplit_once(':') {
        if !p.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        h
    } else {
        trimmed.as_str()
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

fn is_allowed_origin_header(raw: &str) -> bool {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed == "null" {
        return false;
    }
    if matches!(
        trimmed.as_str(),
        "tauri://localhost" | "http://tauri.localhost" | "https://tauri.localhost"
    ) {
        return true;
    }
    let Some(rest) = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
    else {
        return false;
    };
    if rest.contains('/') || rest.contains('?') || rest.contains('#') || rest.contains('@') {
        return false;
    }
    is_loopback_host_header(rest)
}

async fn local_origin_guard(
    req: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> Response {
    let headers = req.headers();
    if let Some(host) = headers.get("host").and_then(|v| v.to_str().ok()) {
        if !is_loopback_host_header(host) {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "code": "invalid-host", "error": "拒绝非本机 Host 请求" })),
            )
                .into_response();
        }
    }
    if let Some(origin) = headers.get("origin").and_then(|v| v.to_str().ok()) {
        if !is_allowed_origin_header(origin) {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "code": "invalid-origin", "error": "拒绝跨站 Origin 请求" })),
            )
                .into_response();
        }
    }
    let is_mutating = matches!(
        *req.method(),
        axum::http::Method::POST
            | axum::http::Method::PUT
            | axum::http::Method::PATCH
            | axum::http::Method::DELETE
    );
    if is_mutating {
        if let Some(ct) = headers.get("content-type").and_then(|v| v.to_str().ok()) {
            let media = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            if !media.is_empty() && media != "application/json" {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({ "ok": false, "code": "invalid-content-type", "error": "写接口仅接受 application/json" })),
                )
                    .into_response();
            }
        }
    }
    next.run(req).await
}

async fn identity(State(st): State<SupervisorState>) -> Json<Value> {
    Json(json!({
        "service": "console-supervisor",
        "instanceId": st.instance_id,
        "dataRoot": st.layout.data_root.to_string_lossy(),
    }))
}

async fn health(State(st): State<SupervisorState>) -> Json<Value> {
    let snap = st.snapshot(true).await;
    Json(json!({
        "ok": true,
        "service": "console-supervisor",
        "instanceId": st.instance_id,
        "uptimeMs": Utc::now().timestamp_millis() - st.started_at_ms,
        "allReady": snap["allReady"],
    }))
}

async fn status(State(st): State<SupervisorState>) -> Json<Value> {
    Json(st.snapshot(true).await)
}

async fn ensure(State(st): State<SupervisorState>) -> Json<Value> {
    Json(st.ensure_running().await)
}

/// 校验 `x-console-internal` 内部凭条。与 `set_media_service` 同一守则：
/// 凭条为空或不等 ⇒ 403。**新加的写接口必须走这里**。
///
/// ⚠️ 2026-12-15 评审 M1：`POST /extensions/:id/start|stop|restart` 之前没有任何鉴权。
///    `start` 可按 switches.json 启动监听 `0.0.0.0` 的子进程，`stop` 会做进程树强杀
///    （taskkill /T）—— 本机任何未授权进程或本地页面都能直接操纵扩展生命周期。
fn require_internal_token(st: &SupervisorState, headers: &HeaderMap) -> Option<Response> {
    let supplied = headers
        .get("x-console-internal")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if st.internal_token.is_empty() || !constant_time_eq(&st.internal_token, supplied) {
        return Some(
            (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "error": "需要本机授权" })),
            )
                .into_response(),
        );
    }
    None
}

async fn set_media_service(
    State(st): State<SupervisorState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Some(resp) = require_internal_token(&st, &headers) {
        return resp;
    }
    let name = body.get("service").and_then(Value::as_str).unwrap_or("");
    let Some(enabled) = body
        .get("enabled")
        .and_then(Value::as_bool)
        .filter(|_| MEDIA_SERVICES.contains(&name))
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "需要指定媒体服务名（media）及开关状态" })),
        )
            .into_response();
    };
    let _gate = st.media_gate.lock().await;
    if let Ok(mut g) = st.services.lock() {
        if let Some(s) = g.get_mut(name) { s.enabled = enabled; }
    } else {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "services-lock-poisoned" }))).into_response();
    }
    if enabled {
        st.start_service_inner(name, false).await;
        let error = {
            let Ok(g) = st.services.lock() else {
                return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "services-lock-poisoned" }))).into_response();
            };
            (g[name].phase != "ready").then(|| g[name].last_error.clone())
        };
        if let Some(error) = error {
            if let Ok(mut g) = st.services.lock() {
                if let Some(s) = g.get_mut(name) { s.enabled = false; }
            }
            st.stop_service(name).await;
            return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "error": if error.is_empty() { "服务没有就绪".to_string() } else { error } }))).into_response();
        }
    } else {
        st.stop_service(name).await;
    }
    Json(json!({ "ok": true, "enabled": enabled })).into_response()
}

async fn retry(State(st): State<SupervisorState>, Json(body): Json<Value>) -> Response {
    let svc = body.get("service").and_then(|v| v.as_str()).unwrap_or("");
    if !ALL_SERVICES.contains(&svc) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": format!("未知服务：{svc}") })),
        )
            .into_response();
    }
    {
        let Ok(mut g) = st.services.lock() else {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": "services-lock-poisoned" }))).into_response();
        };
        let s = g.get_mut(svc).unwrap();
        if !s.enabled {
            return (
                StatusCode::CONFLICT,
                Json(json!({ "error": "请先在媒体账号页启用服务" })),
            )
                .into_response();
        }
        s.epoch += 1;
        s.failures = 0;
    }
    st.start_service(svc, true).await;
    let mut snap = st.snapshot(true).await;
    if snap["services"][svc]["phase"].as_str() == Some("ready") {
        let Ok(mut g) = st.services.lock() else {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": "services-lock-poisoned" }))).into_response();
        };
        let s = g.get_mut(svc).unwrap();
        s.total_restarts += 1;
        snap["services"][svc]["totalRestarts"] = json!(s.total_restarts);
    }
    Json(snap).into_response()
}

async fn has_active_maintenance_work(st: &SupervisorState) -> bool {
    let probe = st.service_probe("memory", 1500).await;
    match probe.state {
        ProbeState::Ready => probe.body.as_ref().and_then(|b| b["maintenanceActive"].as_bool()) != Some(false),
        ProbeState::Down => false,
        ProbeState::Foreign => true,
    }
}

async fn stop(State(st): State<SupervisorState>, body: axum::body::Bytes) -> Response {
    if !body.is_empty() {
        if let Ok(val) = serde_json::from_slice::<Value>(&body) {
            if let Some(svc) = val.get("service").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                if !ALL_SERVICES.contains(&svc) {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "ok": false, "error": format!("未知服务：{svc}") })),
                    )
                        .into_response();
                }
                if svc == "memory" && has_active_maintenance_work(&st).await {
                    return (
                        StatusCode::CONFLICT,
                        Json(json!({
                            "ok": false,
                            "code": "active-maintenance",
                            "error": "记忆库当前存在活动维护任务，请待任务结束后再关闭"
                        })),
                    )
                        .into_response();
                }
                st.logs.info(svc, "收到单服务停止请求");
                let stop_gate = st.service_gate(svc);
                let _guard = stop_gate.lock().await;
                st.stop_service(svc).await;
                if svc == "memory" && st.service_probe("memory", 800).await.state != ProbeState::Down {
                    return (StatusCode::CONFLICT, Json(json!({"ok":false,"error":"memory-v2 shutdown not confirmed"}))).into_response();
                }
                return Json(st.snapshot(false).await).into_response();
            }
        }
    }
    if has_active_maintenance_work(&st).await {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "ok": false,
                "code": "active-maintenance",
                "error": "记忆库当前存在活动维护任务，请待任务结束后再关闭"
            })),
        )
            .into_response();
    }
    st.stop_all("api").await;
    if st.service_probe("memory", 800).await.state != ProbeState::Down {
        return (StatusCode::CONFLICT, Json(json!({"ok":false,"error":"memory-v2 shutdown not confirmed"}))).into_response();
    }
    Json(st.snapshot(false).await).into_response()
}

/**
 * `GET /extensions` —— 列出所有扩展。
 *
 * ⚠️ 每次都**强制重扫**（`force_scan=true`）：用户可能刚把目录拷进来 / 刚编译出 exe，
 *    这个接口本来就是「我现在到底装了啥」的答案，给缓存只会让人怀疑人生。
 *    `/status` 里那份摘要才走 TTL 缓存（它被高频轮询）。
 *
 * ⚠️ 没装任何扩展时返回 `count: 0` + 空数组，**不是 404、不是错误**。
 */
async fn extensions_list(State(st): State<SupervisorState>) -> Json<Value> {
    Json(st.extensions_json(true, true).await)
}

/// `POST /extensions/:id/start` —— 手动拉起。成功 200，失败带 `code` 便于前端分支。
async fn extensions_start(
    State(st): State<SupervisorState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Some(resp) = require_internal_token(&st, &headers) {
        return resp;
    }
    match st.start_extension(&id).await {
        Ok(body) => Json(body).into_response(),
        Err((code, body)) => (code, Json(body)).into_response(),
    }
}

/// `POST /extensions/:id/stop` —— 手动停止。
///
/// ⚠️ 幂等：本来就没在跑也返回 200（`stopped: false`），
///    前端「点停止」不该因为「已经停了」而弹红框。
async fn extensions_stop(
    State(st): State<SupervisorState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Some(resp) = require_internal_token(&st, &headers) {
        return resp;
    }
    {
        // 先确认这个 id 至少是我们登记过的（否则 404 比静默 200 更有用）。
        let Ok(mut reg) = st.extensions.lock() else {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "code": "extensions-lock-poisoned", "error": "扩展状态锁异常" }))).into_response();
        };
        reg.refresh(true);
        if reg.get(&id).is_none() {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "ok": false, "code": "unknown-extension", "error": format!("没有这个扩展：{id}") })),
            )
                .into_response();
        }
    }
    let (stopped, detail) = st.stop_extension(&id).await;
    let port_free = {
        let Ok(reg) = st.extensions.lock() else {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "code": "extensions-lock-poisoned", "error": "扩展状态锁异常" }))).into_response();
        };
        reg.get(&id)
            .map(|e| !is_port_listening(e.port()))
            .unwrap_or(true)
    };
    Json(json!({
        "ok": true,
        "id": id,
        "stopped": stopped,
        "portFree": port_free,
        "detail": detail,
    }))
    .into_response()
}

/// `POST /extensions/:id/restart` —— 平滑重启（停 → 等端口释放 → 起 → 等就绪）。
///
/// 回包与 `start` 同构，外加 `restarted: true` / `wasRunning`。
/// 未安装 ⇒ 404（与 start 同一套 `code`，前端可直接复用错误分支）。
async fn extensions_restart(
    State(st): State<SupervisorState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Some(resp) = require_internal_token(&st, &headers) {
        return resp;
    }
    match st.restart_extension(&id).await {
        Ok(body) => Json(body).into_response(),
        Err((code, body)) => (code, Json(body)).into_response(),
    }
}

async fn logs_poll(
    State(st): State<SupervisorState>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let since_seq = q
        .get("sinceSeq")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let service = q.get("service").map(String::as_str);
    let level = q.get("level").map(String::as_str);
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(500);
    let rows = st.logs.since(since_seq, service, level, limit);
    let last_seq = st.logs.current_seq();
    // ⚠️⚠️ 2026-12-06 修（复审发现，阻断 C1）：字段名与旧版对齐。
    //
    //    旧 Node（`supervisor/logs.mjs:99`）返回的是
    //      `{ lines, lastSeq, dropped }`，每行里正文那格叫 `message`
    //      （`logs.mjs:54` 的 `message: String(message)`）。
    //
    //    Rust 原来发的是 `{ logs, lastSeq, oldestSeq }`，行内是 `msg`。
    //    消费方是桌面端 `desktop/Models/ControlDtos.cs:225-232` 与同文件的 `LogLine`（247 行），
    //    `System.Text.Json` 按 `JsonPropertyName` **精确匹配** ⇒ `Lines` 永远是空数组、
    //    `Dropped` 恒 0 —— 桌面日志页整页空白，而且不报错。
    //
    //    ⇒ 同时给两套键名（新名 + 旧名），既不破坏已有调用方，也让旧桌面端立刻能用。
    let dropped = last_seq.saturating_sub(since_seq).saturating_sub(rows.len() as u64);
    let lines: Vec<Value> = rows
        .iter()
        .map(|r| {
            // `LogRow` 是结构体（字段 `msg`），先转成 JSON 再补一份旧名 `message`
            let mut o = serde_json::to_value(r).unwrap_or(Value::Null);
            if let Some(obj) = o.as_object_mut() {
                if !obj.contains_key("message") {
                    if let Some(m) = obj.get("msg").cloned() {
                        obj.insert("message".to_string(), m);
                    }
                }
            }
            o
        })
        .collect();
    Json(json!({
        "ok": true,
        "lines": lines,
        "lastSeq": last_seq,
        "dropped": dropped,
        // 兼容：新名字也继续给，避免刚写好的调用方反而坏掉
        "logs": lines,
        "oldestSeq": st.logs.oldest_seq(),
    }))
}

async fn logs_stream(
    State(st): State<SupervisorState>,
    Query(q): Query<HashMap<String, String>>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let from_seq = q
        .get("sinceSeq")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let service = q.get("service").cloned();
    let level = q.get("level").cloned();

    let hello = Event::default().event("hello").data(
        json!({
            "lastSeq": st.logs.current_seq(),
            "oldestSeq": st.logs.oldest_seq(),
            "sinceSeq": from_seq,
        })
        .to_string(),
    );
    let backlog = st
        .logs
        .since(from_seq, service.as_deref(), level.as_deref(), 500);
    let rx = st.logs.subscribe();

    let stream = futures::stream::iter(std::iter::once(Ok(hello)).chain(backlog.into_iter().map(
        |r| {
            Ok(Event::default()
                .event("log")
                .data(serde_json::to_string(&r).unwrap_or_default()))
        },
    )))
    .chain(futures::stream::unfold(
        (rx, service, level),
        |(mut rx, svc, lvl)| async move {
            loop {
                match rx.recv().await {
                    Ok(row) => {
                        if let Some(ref s) = svc {
                            if &row.service != s {
                                continue;
                            }
                        }
                        if let Some(ref l) = lvl {
                            if &row.level != l {
                                continue;
                            }
                        }
                        let ev = Event::default()
                            .event("log")
                            .data(serde_json::to_string(&row).unwrap_or_default());
                        return Some((Ok(ev), (rx, svc, lvl)));
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => return None,
                }
            }
        },
    ));

    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(25))
            .text("ping"),
    )
}

async fn probe_backend_health(client: &reqwest::Client, port: u16) -> Value {
    let url = format!("http://{HOST}:{port}/health");
    match client
        .get(&url)
        .timeout(Duration::from_millis(1500))
        .send()
        .await
    {
        Ok(r) => match r.json::<Value>().await {
            Ok(b) => json!({
                "ok": b.get("ok").and_then(|v| v.as_bool()).unwrap_or(false),
                "service": b.get("service"),
                "pid": b.get("pid"),
                "dataRoot": b.get("dataRoot"),
            }),
            Err(e) => json!({ "ok": false, "error": e.to_string() }),
        },
        Err(e) => json!({ "ok": false, "error": e.to_string() }),
    }
}

async fn overview(State(st): State<SupervisorState>) -> Json<Value> {
    let snap = st.snapshot(true).await;
    let map = st.store.load_agents();
    let binds = st.store.load_bindings();
    let sessions = st.store.load_sessions();

    let mut office_bind: BTreeMap<String, console_shared::store::BindingRecord> = BTreeMap::new();
    let mut any_bind: BTreeMap<String, console_shared::store::BindingRecord> = BTreeMap::new();
    for b in &binds {
        any_bind
            .entry(b.agent_id.clone())
            .or_insert_with(|| b.clone());
        if b.purpose == "office" {
            let replace = office_bind
                .get(&b.agent_id)
                .map(|prev| b.version > prev.version)
                .unwrap_or(true);
            if replace {
                office_bind.insert(b.agent_id.clone(), b.clone());
            }
        }
    }

    let agents: Vec<Value> = map
        .values()
        .map(|a| {
            let b = office_bind.get(&a.id).or_else(|| any_bind.get(&a.id));
            let m = binds.iter().find(|x| x.agent_id == a.id && x.purpose == "maintenance");
            let disp = if a.nick.is_empty() { a.id.as_str() } else { a.nick.as_str() };
            json!({
                "id": a.id,
                "displayName": disp,
                "nick": a.nick,
                "model": a.model,
                "hosts": a.hosts,
                "hostName": a.host_name,
                "sessions": sessions.iter().filter(|s| s.agent_id == a.id).count(),
                "officeBinding": b.map(|x| json!({ "sessionId": x.session_id, "version": x.version, "purpose": x.purpose })),
                "maintenanceBinding": m.map(|x| json!({ "sessionId": x.session_id, "version": x.version })),
            })
        })
        .collect();

    // Probe the 4 built-in backends concurrently（媒体模块是可选单一服务，未启用时不启动、不探活）
    let (office, memory, media, git) = tokio::join!(
        probe_backend_health(&st.client, st.ports.office),
        async { let p = st.service_probe("memory", 1500).await; p.body.unwrap_or_else(|| json!({"ok":false,"error":p.detail})) },
        probe_backend_health(&st.client, st.ports.media),
        probe_backend_health(&st.client, st.ports.git),
    );

    let mut hints: Vec<&'static str> = Vec::new();
    if snap.get("allReady").and_then(|v| v.as_bool()) != Some(true) {
        hints.push("有服务没就绪（看 status.services 里各自的 lastError）");
    }
    if office.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        hints.push("办公室后端不可达");
    }
    if memory.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        hints.push("记忆库后端不可达");
    }
    if media.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        hints.push("媒体服务不可达（可选能力，不影响另三路；默认未启用时属正常）");
    }
    if git.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        hints.push("Git 后端不可达");
    }

    Json(json!({
        "ok": true,
        "at": Utc::now().timestamp_millis(),
        "instanceId": st.instance_id,
        "dataRoot": st.layout.data_root.to_string_lossy(),
        "status": snap,
        "agents": agents,
        "backends": {
            "office": office,
            "memory": memory,
            "media": media,
            "git": git,
        },
        "hints": hints,
    }))
}

async fn agents_list(State(st): State<SupervisorState>) -> Json<Value> {
    let list: Vec<_> = st.store.load_agents().into_values().collect();
    Json(json!({ "agents": list }))
}

fn save_workspaces_cache(st: &SupervisorState, aid: &str, entry: Value) {
    let Ok(mut g) = st.workspaces_cache.lock() else {
        st.logs.error("supervisor", "workspaces_cache 锁异常，跳过保存");
        return;
    };
    g.insert(aid.to_string(), entry);
    let obj: serde_json::Map<String, Value> =
        g.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let file = st
        .layout
        .data_root
        .join("control")
        .join("agent-workspaces.json");
    let _ = write_json_atomic(&file, &Value::Object(obj));
}

async fn agent_workspaces_post(
    State(st): State<SupervisorState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let aid = console_shared::identity::normalize_agent_id(&id);
    if aid.is_empty() {
        return Json(json!({ "ok": false, "error": "agentId 不能为空" }));
    }
    let workspaces = body
        .get("workspaces")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let updated_at = body
        .get("updatedAt")
        .and_then(|v| v.as_i64())
        .unwrap_or_else(|| Utc::now().timestamp_millis());
    let count = workspaces.len();
    let entry = json!({
        "agentId": aid,
        "updatedAt": updated_at,
        "workspaces": workspaces,
    });
    save_workspaces_cache(&st, &aid, entry);
    Json(json!({ "ok": true, "agentId": aid, "workspaceCount": count, "updatedAt": updated_at }))
}

async fn agent_workspaces_get(
    State(st): State<SupervisorState>,
    AxumPath(id): AxumPath<String>,
) -> Json<Value> {
    let aid = console_shared::identity::normalize_agent_id(&id);
    if aid.is_empty() {
        return Json(json!({ "ok": false, "error": "agentId 不能为空", "workspaces": [] }));
    }

    // 1. Resolve plugin host callback address from agents (latest last_seen_at) or office binding
    let agents = st.store.load_agents();
    let mut host = agents
        .get(&aid)
        .and_then(|a| {
            a.hosts
                .iter()
                .max_by(|(_, h1), (_, h2)| h1.last_seen_at.cmp(&h2.last_seen_at))
                .map(|(k, _)| k.clone())
        })
        .unwrap_or_default();
    if host.trim().is_empty() {
        let bindings = st.store.load_bindings();
        if let Some(b) = bindings
            .into_iter()
            .find(|b| b.agent_id == aid && !b.host.trim().is_empty())
        {
            host = b.host;
        }
    }

    // 2. Try live pull from host plugin GET /console/workspaces
    let host_clean = host
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .trim_end_matches('/');
    if !host_clean.is_empty() {
        let url = format!("http://{host_clean}/console/workspaces");
        if let Ok(resp) = st
            .client
            .get(&url)
            .timeout(Duration::from_millis(2500))
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<Value>().await {
                    if let Some(ws_arr) = val.get("workspaces").and_then(|v| v.as_array()) {
                        let now_ms = Utc::now().timestamp_millis();
                        let entry = json!({
                            "agentId": aid,
                            "updatedAt": now_ms,
                            "workspaces": ws_arr,
                        });
                        save_workspaces_cache(&st, &aid, entry);
                        return Json(json!({
                            "ok": true,
                            "agentId": aid,
                            "source": "plugin-live",
                            "updatedAt": now_ms,
                            "workspaces": ws_arr,
                        }));
                    }
                }
            }
        }
    }

    // 3. Fallback to latest non-empty plugin-reported cache
    if let Some(cached) = st.workspaces_cache.lock().ok().and_then(|g| g.get(&aid).cloned()) {
        let non_empty = cached
            .get("workspaces")
            .and_then(|v| v.as_array())
            .map(|a| !a.is_empty())
            .unwrap_or(false);
        if non_empty {
            return Json(json!({
                "ok": true,
                "agentId": aid,
                "source": "plugin-cache",
                "updatedAt": cached.get("updatedAt").cloned().unwrap_or(json!(0)),
                "workspaces": cached.get("workspaces").cloned().unwrap_or(json!([])),
            }));
        }
    }

    // 4. Final fallback: group registered sessions by workspace
    let sessions = st.store.load_sessions();
    let mut grouped: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for s in sessions.into_iter() {
        if s.agent_id != aid {
            continue;
        }
        let ws = if s.workspace.trim().is_empty() {
            "未分组工作区".to_string()
        } else {
            s.workspace.clone()
        };
        grouped.entry(ws).or_default().push(json!({
            "sessionId": s.session_id,
            "title": s.session_id,
            "updatedAt": chrono::DateTime::parse_from_rfc3339(&s.last_seen_at).ok().map(|dt| dt.timestamp_millis()).unwrap_or(0),
            "createdAt": chrono::DateTime::parse_from_rfc3339(&s.first_seen_at).ok().map(|dt| dt.timestamp_millis()).unwrap_or(0),
        }));
    }
    let workspaces: Vec<Value> = grouped
        .into_iter()
        .map(|(ws, mut list)| {
            list.sort_by(|a, b| {
                b.get("updatedAt")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0)
                    .cmp(&a.get("updatedAt").and_then(|v| v.as_i64()).unwrap_or(0))
            });
            let name = std::path::Path::new(&ws)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&ws)
                .to_string();
            let max_ts = list
                .first()
                .and_then(|x| x.get("updatedAt"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            json!({
                "path": ws,
                "name": name,
                "updatedAt": max_ts,
                "sessions": list,
            })
        })
        .collect();
    Json(json!({
        "ok": true,
        "agentId": aid,
        "source": "sessions-fallback",
        "updatedAt": Utc::now().timestamp_millis(),
        "workspaces": workspaces,
    }))
}

async fn agents_upsert(State(st): State<SupervisorState>, Json(body): Json<Value>) -> Response {
    let mut id = body
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if id.is_empty() {
        if let Some(hn) = body
            .get("hostName")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
        {
            id = normalize_agent_id(hn);
        }
    }
    if id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "id 必填" })),
        )
            .into_response();
    }
    if !is_valid_agent_id(&id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "code": "invalid-agent-id",
                "error": format!("agent id 不合法：{id:?}（要求小写字母开头，含小写字母/数字/短横/下划线，≤48 位）")
            })),
        )
            .into_response();
    }
    match st.store.upsert_agent(
        &id,
        body.get("nick").and_then(|v| v.as_str()),
        body.get("model").and_then(|v| v.as_str()),
        body.get("host").and_then(|v| v.as_str()),
        body.get("hostName").and_then(|v| v.as_str()),
        body.get("hostPid").and_then(|v| v.as_u64()),
        body.get("profile").and_then(|v| v.as_str()),
        body.get("wakeQueueDb").and_then(|v| v.as_str()),
    ) {
        Ok(agent) => Json(json!({ "ok": true, "agent": agent })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn agents_delete(
    State(st): State<SupervisorState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    body: Option<Json<Value>>,
) -> Response {
    let b = body.map(|j| j.0).unwrap_or_else(|| json!({}));
    let force = b.get("force").and_then(|v| v.as_bool()).unwrap_or(false)
        || matches!(q.get("force").map(String::as_str), Some("1" | "true"));
    let r = st.store.remove_agent(&id, force);
    if r["ok"].as_bool() == Some(true) {
        return Json(r).into_response();
    }
    let code = match r["code"].as_str() {
        Some("unknown-agent") => StatusCode::NOT_FOUND,
        Some("has-live-state") => StatusCode::CONFLICT,
        _ => StatusCode::BAD_REQUEST,
    };
    (code, Json(r)).into_response()
}

async fn sessions_list(
    State(st): State<SupervisorState>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let all = st.store.load_sessions();
    let list: Vec<_> = match q.get("agentId") {
        Some(aid) => all.into_iter().filter(|s| &s.agent_id == aid).collect(),
        None => all,
    };
    Json(json!({ "sessions": list }))
}

async fn sessions_register(State(st): State<SupervisorState>, Json(body): Json<Value>) -> Response {
    let mut agent_id = body
        .get("agentId")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if agent_id.is_empty() {
        if let Some(hn) = body
            .get("hostName")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
        {
            agent_id = normalize_agent_id(hn);
        }
    }
    let session_id = body.get("sessionId").and_then(|v| v.as_str()).unwrap_or("");
    if agent_id.is_empty() || session_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "agentId 与 sessionId 必填" })),
        )
            .into_response();
    }
    if !is_valid_agent_id(&agent_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "code": "invalid-agent-id", "error": format!("agentId 不合法：{agent_id:?}") })),
        )
            .into_response();
    }
    if st.store.get_agent(&agent_id).is_none() {
        let _ = st.store.upsert_agent(
            &agent_id,
            body.get("nick").and_then(|v| v.as_str()),
            body.get("model").and_then(|v| v.as_str()),
            body.get("host").and_then(|v| v.as_str()),
            None,
            None,
            None,
            None,
        );
    }
    match st.store.register_session(
        &agent_id,
        session_id,
        body.get("workspace").and_then(|v| v.as_str()),
        body.get("host").and_then(|v| v.as_str()),
    ) {
        Ok(row) => Json(json!({ "ok": true, "session": row })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn bindings_list(State(st): State<SupervisorState>) -> Json<Value> {
    let (bindings, sync_purposes) = st.store.load_bindings_doc();
    Json(json!({ "bindings": bindings, "syncPurposes": sync_purposes, "defaultSync": true }))
}

async fn bindings_sync_set(State(st): State<SupervisorState>, Json(body): Json<Value>) -> Response {
    let Some(obj) = body.as_object() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "请求体必须是对象" })),
        )
            .into_response();
    };
    let agent_id = obj.get("agentId").and_then(|v| v.as_str()).unwrap_or("").trim();
    let Some(enabled) = obj.get("enabled").and_then(|v| v.as_bool()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "enabled 必须是布尔值" })),
        )
            .into_response();
    };
    if agent_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "agentId 必填" })),
        )
            .into_response();
    }
    if st.store.get_agent(agent_id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "code": "unknown-agent", "error": format!("未注册的 agent：{agent_id}") })),
        )
            .into_response();
    }
    match st.store.set_wake_sync(agent_id, enabled) {
        Ok(val) => Json(json!({ "ok": true, "agentId": agent_id, "enabled": val })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn bindings_set(State(st): State<SupervisorState>, Json(body): Json<Value>) -> Response {
    let Some(obj) = body.as_object() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "请求体必须是对象" })),
        )
            .into_response();
    };
    let agent_id = obj.get("agentId").and_then(|v| v.as_str()).unwrap_or("");
    let purpose = obj.get("purpose").and_then(|v| v.as_str()).unwrap_or("");
    let session_id = obj.get("sessionId").and_then(|v| v.as_str()).unwrap_or("");
    if agent_id.is_empty() || purpose.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "agentId 与 purpose 必填" })),
        )
            .into_response();
    }
    if st.store.get_agent(agent_id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "code": "unknown-agent", "error": format!("未注册的 agent：{agent_id}") })),
        )
            .into_response();
    }
    if !session_id.is_empty() && !st.store.has_session(agent_id, session_id) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "ok": false,
                "code": "unknown-session",
                "error": format!("这个会话没有登记过：{session_id}（先让宿主插件报到，或从已登记会话里选）")
            })),
        )
            .into_response();
    }
    let host_patch = FieldPatch::from_json_field(obj, "host");
    let ws_patch = FieldPatch::from_json_field(obj, "workspace");
    let exp_ver = obj.get("expectedVersion").and_then(|v| v.as_i64());

    match st
        .store
        .set_binding_with_sync(agent_id, purpose, session_id, host_patch, ws_patch, exp_ver, true)
    {
        Ok(Ok((binding, synced_purposes))) => Json(json!({
            "ok": true,
            "binding": binding,
            "syncedPurposes": synced_purposes,
            "syncEnabled": st.store.is_wake_sync_enabled(agent_id),
        }))
        .into_response(),
        Ok(Err(current)) => (
            StatusCode::CONFLICT,
            Json(json!({ "ok": false, "code": "version-conflict", "current": current })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn bindings_clear(
    State(st): State<SupervisorState>,
    Query(q): Query<HashMap<String, String>>,
    body: Option<Json<Value>>,
) -> Response {
    let b = body.map(|j| j.0).unwrap_or_else(|| json!({}));
    let agent_id = q
        .get("agentId")
        .map(String::as_str)
        .or_else(|| b.get("agentId").and_then(|v| v.as_str()))
        .unwrap_or("");
    let purpose = q
        .get("purpose")
        .map(String::as_str)
        .or_else(|| b.get("purpose").and_then(|v| v.as_str()))
        .unwrap_or("");
    if agent_id.trim().is_empty() || purpose.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "agentId 与 purpose 必填" })),
        )
            .into_response();
    }
    let exp_ver = q
        .get("expectedVersion")
        .and_then(|s| s.parse::<i64>().ok())
        .or_else(|| b.get("expectedVersion").and_then(|v| v.as_i64()));
    match st.store.clear_binding_with_sync(agent_id, purpose, exp_ver, true) {
        Ok(Ok((cleared, synced_purposes))) => Json(json!({
            "ok": true,
            "cleared": cleared,
            "syncedPurposes": synced_purposes,
        }))
        .into_response(),
        Ok(Err(current)) => (
            StatusCode::CONFLICT,
            Json(json!({ "ok": false, "code": "version-conflict", "current": current })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn leases_list(State(st): State<SupervisorState>) -> Json<Value> {
    let (host_count, desktop_count, idle_ms) = st.prune_expired_leases();
    let list: Vec<LeaseEntry> = {
        let Ok(g) = st.leases.lock() else {
            st.logs.error("supervisor", "leases 锁异常，leases_list 返回空");
            return Json(json!({ "ok": false, "error": "leases-lock-poisoned", "leases": [] }));
        };
        g.entries.values().cloned().collect()
    };
    Json(json!({
        "ok": true,
        "count": list.len(),
        "hosts": host_count,
        "desktops": desktop_count,
        "managedByDesktop": desktop_count > 0,
        "idleMs": idle_ms,
        "idleShutdownEnabled": idle_shutdown_enabled(),
        "idleGraceMs": idle_grace_ms(),
        "leases": list,
    }))
}

async fn lease_acquire(State(st): State<SupervisorState>, Json(body): Json<Value>) -> Response {
    let id = body.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
    if id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "lease id 必填" })),
        )
            .into_response();
    }
    let kind = body.get("kind").and_then(|v| v.as_str()).unwrap_or("host");
    let pid = body.get("pid").and_then(|v| v.as_u64());
    let host_name = body
        .get("hostName")
        .and_then(|v| v.as_str())
        .map(String::from);
    let ttl_ms = body.get("ttlMs").and_then(|v| v.as_i64());
    let entry = st.acquire_lease(id, kind, pid, host_name, ttl_ms);
    let (host_count, desktop_count, _) = st.prune_expired_leases();
    Json(json!({
        "ok": true,
        "lease": entry,
        "hosts": host_count,
        "desktops": desktop_count,
        "managedByDesktop": desktop_count > 0,
    }))
    .into_response()
}

async fn lease_release(State(st): State<SupervisorState>, Json(body): Json<Value>) -> Response {
    let id = body.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
    if id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "lease id 必填" })),
        )
            .into_response();
    }
    let released = st.release_lease(id);
    let (host_count, desktop_count, idle_ms) = st.prune_expired_leases();
    Json(json!({
        "ok": true,
        "released": released,
        "hosts": host_count,
        "desktops": desktop_count,
        "idleMs": idle_ms,
    }))
    .into_response()
}
