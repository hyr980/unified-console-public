use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chrono::Utc;
use console_shared::douyin_cli::resolve_douyin_cli;
use console_shared::env::{constant_time_eq, mint_internal_token, resolve_binary, service_id, LocalLayout, Ports, HOST};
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
const MEDIA_SERVICES: &[&str] = &["bili", "douyin"];
pub const ALL_SERVICES: &[&str] = &["office", "memory", "bili", "douyin", "git"];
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
    pub workspaces_cache: Arc<Mutex<BTreeMap<String, Value>>>,
    pub leases: Arc<Mutex<LeaseTracker>>,
    pub bin_dir: Option<PathBuf>,
}

impl SupervisorState {
    pub fn new(layout: LocalLayout, ports: Ports, bin_dir: Option<PathBuf>) -> Self {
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
        let workspaces_file = layout.data_root.join("control").join("agent-workspaces.json");
        let initial_ws: BTreeMap<String, Value> = console_shared::store::read_json_value(&workspaces_file)
            .and_then(|v| v.as_object().cloned())
            .map(|m| m.into_iter().collect())
            .unwrap_or_default();
        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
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
            workspaces_cache: Arc::new(Mutex::new(initial_ws)),
            leases: Arc::new(Mutex::new(LeaseTracker::default())),
            bin_dir,
        }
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
        let ttl = ttl_ms.unwrap_or(DEFAULT_LEASE_TTL_MS).clamp(10_000, 300_000);
        let norm_kind = if kind == "desktop" { "desktop" } else { "host" };
        let entry = LeaseEntry {
            id: id.to_string(),
            kind: norm_kind.to_string(),
            pid,
            host_name: host_name.filter(|s| !s.trim().is_empty()),
            expires_at_ms: now + ttl,
            updated_at_ms: now,
        };
        let mut g = self.leases.lock().unwrap();
        g.entries.insert(id.to_string(), entry.clone());
        g.ever_had_lease = true;
        g.empty_since_ms = None;
        entry
    }

    pub fn release_lease(&self, id: &str) -> bool {
        let now = Utc::now().timestamp_millis();
        let mut g = self.leases.lock().unwrap();
        let existed = g.entries.remove(id).is_some();
        if g.ever_had_lease && g.entries.is_empty() && g.empty_since_ms.is_none() {
            g.empty_since_ms = Some(now);
        }
        existed
    }

    pub fn prune_expired_leases(&self) -> (usize, usize, Option<i64>) {
        let now = Utc::now().timestamp_millis();
        let mut g = self.leases.lock().unwrap();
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

    fn resolve_service_bin(&self, name: &str) -> Option<PathBuf> {
        let bin_name = format!("console-{name}");
        let exe_name = if cfg!(windows) {
            format!("{bin_name}.exe")
        } else {
            bin_name
        };
        if let Some(dir) = &self.bin_dir {
            let p = dir.join(&exe_name);
            if p.exists() {
                return Some(p);
            }
        }
        resolve_binary(&format!("console-{name}"))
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
                    let port = state.ports.for_service(name).unwrap_or(0);
                    let expect = match service_id(name) {
                        Some(e) => e,
                        None => continue,
                    };

                    // 人为停下的不管
                    let manual_stop = {
                        let g = state.services.lock().unwrap();
                        g.get(name).map(|s| !s.enabled || s.phase == "stopped").unwrap_or(true)
                    };
                    if manual_stop {
                        continue;
                    }

                    let probe = identify(&state.client, port, expect, 800, Some(&state.layout.data_root)).await;
                    if matches!(probe.state, ProbeState::Ready) {
                        let mut g = state.services.lock().unwrap();
                        if let Some(s) = g.get_mut(name) {
                            if !s.enabled || s.phase == "stopped" { continue; }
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
                        let mut g = state.services.lock().unwrap();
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
                            format!("巡检未就绪（{}/{}），再观察一轮", miss, RECONCILE_MISS_LIMIT),
                        );
                        continue;
                    }

                    state.logs.info(
                        name,
                        format!("连续 {} 轮未就绪，开始重拉", miss),
                    );
                    // 计数先清零，免得重拉途中又被判一次
                    {
                        let mut g = state.services.lock().unwrap();
                        if let Some(s) = g.get_mut(name) {
                            s.reconcile_miss = 0;
                        }
                    }
                    // ⚠️ `force_restart=false`：优先认领已经活着的实例，认领不到才新建；
                    //    认领不到时会走 spawn，那就是真的拉一个新进程。
                    state.start_service(name, false).await;
                    state
                        .services
                        .lock()
                        .unwrap()
                        .get_mut(name)
                        .map(|s| s.total_restarts += 1);
                }

                // 清理过期租约；若所有宿主与前端都已退出超过宽限期，自动停服
                let (host_count, desktop_count, idle_ms) = state.prune_expired_leases();
                if idle_shutdown_enabled() && host_count == 0 && desktop_count == 0 {
                    if let Some(elapsed) = idle_ms {
                        if elapsed >= idle_grace_ms() {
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
            let enabled = self.services.lock().unwrap()[name].enabled;
            let probe = if do_probe && enabled {
                if let Some(expect) = service_id(name) {
                    Some(identify(&self.client, port, expect, 800, Some(&self.layout.data_root)).await)
                } else {
                    None
                }
            } else {
                None
            };

            let g = self.services.lock().unwrap();
            let s = &g[name];
            let phase = if !s.enabled { "stopped".to_string() } else { match probe.as_ref().map(|p| &p.state) {
                Some(ProbeState::Ready) => "ready".to_string(),
                Some(_) if s.phase == "ready" => "stale".to_string(),
                _ => s.phase.clone(),
            }};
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
        json!({
            "instanceId": self.instance_id,
            "service": "console-supervisor",
            "startedAt": self.started_at_iso,
            "uptimeMs": Utc::now().timestamp_millis() - self.started_at_ms,
            "dataRoot": self.layout.data_root.to_string_lossy(),
            "services": out,
            "required": REQUIRED_SERVICES,
            "allReady": all_ready,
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
        // ⚠️ 2026-12-06 改（复审发现，阻断 C5）：先**摘出要杀的 pid 再清状态**。
        //    原顺序是"清状态 → 杀 children"，于是在没有句柄（= 认领来的进程）时
        //    状态已置 stopped、进程却没人杀，下次探活又报 ready —— 虚假就绪。
        let (handle_pid, claimed_pid) = {
            let mut g = self.services.lock().unwrap();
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
                kill_by_pid(pid);
                self.logs
                    .info(name, format!("没有进程句柄，按 pid {pid} 强制结束"));
            }
        }
    }

    pub async fn start_service(&self, name: &str, force_restart: bool) {
        if MEDIA_SERVICES.contains(&name) {
            let _gate = self.media_gate.lock().await;
            if !self.services.lock().unwrap()[name].enabled {
                return;
            }
            return self.start_service_inner(name, force_restart).await;
        }
        self.start_service_inner(name, force_restart).await;
    }

    async fn start_service_inner(&self, name: &str, force_restart: bool) {
        let Some(port) = self.ports.for_service(name) else {
            return;
        };
        let Some(expect) = service_id(name) else {
            return;
        };

        if force_restart {
            self.logs.info(name, "强制重启：先停掉旧实例");
            self.stop_service(name).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        } else {
            let p = identify(&self.client, port, expect, 800, Some(&self.layout.data_root)).await;
            match p.state {
                ProbeState::Ready => {
                    let mut g = self.services.lock().unwrap();
                    if let Some(s) = g.get_mut(name) {
                        s.phase = "ready".to_string();
                        s.ready_at = Some(Utc::now().to_rfc3339());
                        s.last_error.clear();
                        s.failures = 0;
                        let claimed_pid = p.body.and_then(|b| b.get("pid").and_then(|v| v.as_u64()));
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
                    self.logs.info(name, format!("端口 {port} 上已是本服务，直接认领"));
                    return;
                }
                ProbeState::Foreign => {
                    let mut g = self.services.lock().unwrap();
                    if let Some(s) = g.get_mut(name) {
                        s.phase = "failed".to_string();
                        s.last_error = format!("端口 {port} 被占用：{}", p.detail);
                    }
                    self.logs.error(name, format!("端口 {port} 被占用：{}", p.detail));
                    return;
                }
                ProbeState::Down => {}
            }
        }

        let Some(bin) = self.resolve_service_bin(name) else {
            let mut g = self.services.lock().unwrap();
            if let Some(s) = g.get_mut(name) {
                s.phase = "failed".to_string();
                s.last_error = format!("找不到 Rust 可执行文件 console-{name}");
            }
            self.logs.error(name, format!("找不到 Rust 可执行文件 console-{name}"));
            return;
        };

        let my_epoch = {
            let mut g = self.services.lock().unwrap();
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
            .env("MEM3_PORT", self.ports.memory.to_string())
            .env("BILI_PORT", self.ports.bili.to_string())
            .env("DOUYIN_PORT", self.ports.douyin.to_string())
            .env("GIT_PORT", self.ports.git.to_string())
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
            .env("MEM3_DATA_DIR", self.layout.data_root.join("memory"))
            .env("BILI_DATA_DIR", self.layout.data_root.join("bili"))
            .env("DOUYIN_DATA_DIR", self.layout.data_root.join("douyin"))
            .env("GIT_DATA_DIR", self.layout.data_root.join("git"));

        match cmd.spawn() {
            Ok(child) => {
                let cpid = child.id();
                self.services.lock().unwrap().get_mut(name).unwrap().pid = cpid;
                self.children.lock().await.insert(name.to_string(), child);
            }
            Err(e) => {
                let mut g = self.services.lock().unwrap();
                let s = g.get_mut(name).unwrap();
                s.phase = "failed".to_string();
                s.last_error = format!("拉起失败：{e}");
                self.logs.error(name, s.last_error.clone());
                return;
            }
        }

        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while tokio::time::Instant::now() < deadline {
            if self.services.lock().unwrap()[name].epoch != my_epoch {
                return;
            }
            let r = identify(&self.client, port, expect, 600, Some(&self.layout.data_root)).await;
            if r.state == ProbeState::Ready {
                let mut g = self.services.lock().unwrap();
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

        let mut g = self.services.lock().unwrap();
        if let Some(s) = g.get_mut(name) {
            if s.epoch == my_epoch {
                s.phase = "failed".to_string();
                s.last_error = format!("启动超时：127.0.0.1:{port} 未就绪");
            }
        }
    }

    pub async fn ensure_running(&self) -> Value {
        let _gate = self.ensure_gate.lock().await;
        self.logs.info("supervisor", format!("ensureRunning 开始（实例 {}）", self.instance_id));
        tokio::join!(
            self.start_service("office", false),
            self.start_service("memory", false),
            self.start_service("git", false),
        );
        self.snapshot(true).await
    }

    pub async fn stop_all(&self, reason: &str) {
        self.logs.info("supervisor", format!("停止整套服务（{reason}）"));
        let _core = self.ensure_gate.lock().await;
        let _media = self.media_gate.lock().await;
        for &name in MEDIA_SERVICES {
            self.services.lock().unwrap().get_mut(name).unwrap().enabled = false;
        }
        for &name in ALL_SERVICES {
            self.stop_service(name).await;
        }
    }
}

pub fn build_router(state: SupervisorState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/identity", get(identity))
        .route("/status", get(status))
        .route("/ensure", get(ensure).post(ensure))
        .route("/retry", post(retry))
        .route("/media/service", post(set_media_service))
        .route("/stop", post(stop))
        .route("/logs", get(logs_poll))
        .route("/logs/stream", get(logs_stream))
        .route("/overview", get(overview))
        .route("/agents", get(agents_list).post(agents_upsert))
        .route("/agents/:id", delete(agents_delete))
        .route("/agents/:id/workspaces", get(agent_workspaces_get).post(agent_workspaces_post))
        .route("/sessions", get(sessions_list).post(sessions_register))
        .route("/bindings", get(bindings_list).post(bindings_set).delete(bindings_clear))
        .route("/leases", get(leases_list))
        .route("/lease/acquire", post(lease_acquire))
        .route("/lease/heartbeat", post(lease_acquire))
        .route("/lease/release", post(lease_release))
        .with_state(state)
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

async fn set_media_service(
    State(st): State<SupervisorState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let supplied = headers.get("x-console-internal").and_then(|v| v.to_str().ok()).unwrap_or("");
    if st.internal_token.is_empty() || !constant_time_eq(&st.internal_token, supplied) {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "需要本机授权" }))).into_response();
    }
    let name = body.get("service").and_then(Value::as_str).unwrap_or("");
    let Some(enabled) = body.get("enabled").and_then(Value::as_bool).filter(|_| MEDIA_SERVICES.contains(&name)) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "需要指定 B 站或抖音服务及开关状态" }))).into_response();
    };
    let _gate = st.media_gate.lock().await;
    if enabled && name == "douyin" && resolve_douyin_cli(&st.layout.data_root).is_none() {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({
            "error": "找不到抖音 CLI。请按「快速开始」检查文件位置；如果改了环境变量，需要退出 UC 并重启控制面。"
        }))).into_response();
    }
    st.services.lock().unwrap().get_mut(name).unwrap().enabled = enabled;
    if enabled {
        st.start_service_inner(name, false).await;
        let error = {
            let g = st.services.lock().unwrap();
            (g[name].phase != "ready").then(|| g[name].last_error.clone())
        };
        if let Some(error) = error {
            st.services.lock().unwrap().get_mut(name).unwrap().enabled = false;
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
        let mut g = st.services.lock().unwrap();
        let s = g.get_mut(svc).unwrap();
        if !s.enabled {
            return (StatusCode::CONFLICT, Json(json!({ "error": "请先在媒体账号页启用服务" }))).into_response();
        }
        s.epoch += 1;
        s.failures = 0;
    }
    st.start_service(svc, true).await;
    let mut snap = st.snapshot(true).await;
    if snap["services"][svc]["phase"].as_str() == Some("ready") {
        let mut g = st.services.lock().unwrap();
        let s = g.get_mut(svc).unwrap();
        s.total_restarts += 1;
        snap["services"][svc]["totalRestarts"] = json!(s.total_restarts);
    }
    Json(snap).into_response()
}

async fn stop(State(st): State<SupervisorState>) -> Json<Value> {
    st.stop_all("api").await;
    Json(st.snapshot(false).await)
}

async fn logs_poll(State(st): State<SupervisorState>, Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    let since_seq = q.get("sinceSeq").and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let service = q.get("service").map(String::as_str);
    let level = q.get("level").map(String::as_str);
    let limit = q.get("limit").and_then(|s| s.parse::<usize>().ok()).unwrap_or(500);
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
    let dropped = (last_seq - since_seq).saturating_sub(rows.len() as u64);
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
    let from_seq = q.get("sinceSeq").and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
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
    let backlog = st.logs.since(from_seq, service.as_deref(), level.as_deref(), 500);
    let rx = st.logs.subscribe();

    let stream = futures::stream::iter(std::iter::once(Ok(hello)).chain(backlog.into_iter().map(|r| {
        Ok(Event::default()
            .event("log")
            .data(serde_json::to_string(&r).unwrap_or_default()))
    })))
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

    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(25)).text("ping"))
}

async fn probe_backend_health(client: &reqwest::Client, port: u16) -> Value {
    let url = format!("http://{HOST}:{port}/health");
    match client.get(&url).timeout(Duration::from_millis(1500)).send().await {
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
        any_bind.entry(b.agent_id.clone()).or_insert_with(|| b.clone());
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

    // Probe all 5 backends concurrently
    let (office, memory, bili, douyin, git) = tokio::join!(
        probe_backend_health(&st.client, st.ports.office),
        probe_backend_health(&st.client, st.ports.memory),
        probe_backend_health(&st.client, st.ports.bili),
        probe_backend_health(&st.client, st.ports.douyin),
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
    if bili.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        hints.push("B 站后端不可达（可选能力，不影响另两路）");
    }
    if douyin.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        hints.push("抖音后端不可达（可选能力，不影响另两路）");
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
            "bili": bili,
            "douyin": douyin,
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
    let mut g = st.workspaces_cache.lock().unwrap();
    g.insert(aid.to_string(), entry);
    let obj: serde_json::Map<String, Value> = g.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let file = st.layout.data_root.join("control").join("agent-workspaces.json");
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
        if let Some(b) = bindings.into_iter().find(|b| b.agent_id == aid && !b.host.trim().is_empty()) {
            host = b.host;
        }
    }

    // 2. Try live pull from host plugin GET /console/workspaces
    let host_clean = host.trim().trim_start_matches("http://").trim_start_matches("https://").trim_end_matches('/');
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
    if let Some(cached) = st.workspaces_cache.lock().unwrap().get(&aid).cloned() {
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
                b.get("updatedAt").and_then(|v| v.as_i64()).unwrap_or(0)
                    .cmp(&a.get("updatedAt").and_then(|v| v.as_i64()).unwrap_or(0))
            });
            let name = std::path::Path::new(&ws)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&ws)
                .to_string();
            let max_ts = list.first().and_then(|x| x.get("updatedAt")).and_then(|v| v.as_i64()).unwrap_or(0);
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
    let mut id = body.get("id").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if id.is_empty() {
        if let Some(hn) = body.get("hostName").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
            id = normalize_agent_id(hn);
        }
    }
    if id.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "id 必填" }))).into_response();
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
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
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

async fn sessions_list(State(st): State<SupervisorState>, Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    let all = st.store.load_sessions();
    let list: Vec<_> = match q.get("agentId") {
        Some(aid) => all.into_iter().filter(|s| &s.agent_id == aid).collect(),
        None => all,
    };
    Json(json!({ "sessions": list }))
}

async fn sessions_register(State(st): State<SupervisorState>, Json(body): Json<Value>) -> Response {
    let mut agent_id = body.get("agentId").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if agent_id.is_empty() {
        if let Some(hn) = body.get("hostName").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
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
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
    }
}

async fn bindings_list(State(st): State<SupervisorState>) -> Json<Value> {
    Json(json!({ "bindings": st.store.load_bindings() }))
}

async fn bindings_set(State(st): State<SupervisorState>, Json(body): Json<Value>) -> Response {
    let Some(obj) = body.as_object() else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "请求体必须是对象" }))).into_response();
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

    match st.store.set_binding(agent_id, purpose, session_id, host_patch, ws_patch, exp_ver) {
        Ok(Ok(binding)) => Json(json!({ "ok": true, "binding": binding })).into_response(),
        Ok(Err(current)) => (
            StatusCode::CONFLICT,
            Json(json!({ "ok": false, "code": "version-conflict", "current": current })),
        )
            .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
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
    match st.store.clear_binding(agent_id, purpose, exp_ver) {
        Ok(Ok(cleared)) => Json(json!({ "ok": true, "cleared": cleared })).into_response(),
        Ok(Err(current)) => (
            StatusCode::CONFLICT,
            Json(json!({ "ok": false, "code": "version-conflict", "current": current })),
        )
            .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
    }
}

async fn leases_list(State(st): State<SupervisorState>) -> Json<Value> {
    let (host_count, desktop_count, idle_ms) = st.prune_expired_leases();
    let list: Vec<LeaseEntry> = {
        let g = st.leases.lock().unwrap();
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
    let host_name = body.get("hostName").and_then(|v| v.as_str()).map(String::from);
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
