mod audio_reactive;
mod browser;
mod gemini_bridge;
mod media;
mod tunnel;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x08000000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceConfig {
    pub control_port: u16,
    pub office_port: u16,
    pub memory_port: u16,
    /// 媒体模块单一服务（console-media）端口；P1 起取代旧 bili/douyin 两端口。老配置缺此字段时回落到默认 19394。
    #[serde(default = "default_media_port")]
    pub media_port: u16,
    /// Git 板块端口（2026-12-09 新增，默认 19398）。
    /// ⚠️ 用 `#[serde(default)]`：老版本写下的 instance 配置里没有这个字段，
    /// 反序列化时不能因为缺字段就整个失败。
    #[serde(default = "default_git_port")]
    pub git_port: u16,
    pub data_root: String,
    pub models_root: String,
}

fn default_git_port() -> u16 {
    19398
}

fn default_media_port() -> u16 {
    19394
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePaths {
    pub workspace_root: String,
    pub data_dir: String,
    pub models_dir: String,
    pub logs_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyResponse {
    pub ok: bool,
    pub status: u16,
    pub data: Option<Value>,
    pub text: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellResult {
    pub ok: bool,
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub struct BackendState {
    pub config: Mutex<InstanceConfig>,
    pub client: reqwest::Client,
    /// 记忆库专用客户端：禁代理 + 禁重定向，复用连接池并按请求单独设超时。
    pub memory_client: reqwest::Client,
    pub workspace_root: PathBuf,
    /// 拉起控制面的串行锁：开屏阶段可能被并发触发两次（开发态 StrictMode 双挂载、
    /// 用户快速重播开屏），没锁就会同时 spawn 两个 supervisor。
    pub ensure_lock: tokio::sync::Mutex<()>,
    /// `probe_supervisor` 的短 TTL 缓存。
    ///
    /// ⚠️ 2026-12-12 审查（H2）：`backend_request` 原来**每个请求**都先打一次
    ///    `GET /identity`。Git 画布 + 办公室轮询一起跑时，本机 HTTP 短连接数量
    ///    直接翻倍（Windows 环回端口 TIME_WAIT 压力），而且控制面瞬时繁忙或重启时，
    ///    即便目标业务服务本身健康，所有请求也会被前置探活一刀切拦死。
    ///
    ///    TTL 2 秒：足够把同一批并发请求（一次渲染里十几个）合成一次探测，
    ///    又短到控制面换了数据根/实例时能及时发现。
    pub probe_cache: Mutex<Option<ProbeCacheEntry>>,
    /// 可选扩展动态端口缓存：键是扩展 id，值是 `(port, cached_at)`。
    pub ext_port_cache: Mutex<HashMap<String, (u16, std::time::Instant)>>,
}

/// `probe_supervisor` 的缓存条目：记住「哪个端口 + 哪个数据根 + 哪个实例」验过了。
#[derive(Clone)]
pub struct ProbeCacheEntry {
    pub control_port: u16,
    pub data_root: String,
    pub instance_id: String,
    pub at: std::time::Instant,
}

impl ProbeCacheEntry {
    /// 缓存还新不新。按 (端口, 数据根) 判是不是同一套配置，避免配置改了还吃旧结论。
    fn fresh_for(&self, cfg: &InstanceConfig, ttl: Duration) -> bool {
        self.control_port == cfg.control_port
            && self.data_root == cfg.data_root
            && self.at.elapsed() < ttl
    }
}

fn find_workspace_root() -> PathBuf {
    // ⚠️ 2026-12-12：先看「这是不是安装形态」，再看「是不是源码仓库」。
    //
    //    原来只按 workspace 特征往上找，找不到就退到 exe 目录。但安装版有个坑：
    //    若 `current_dir()` 恰好落在源码仓库里（有人从仓库目录启动安装版 exe），
    //    会被判成 dev checkout，数据根跟着跑到仓库 local 去。
    //
    //    ⚠️ 2026-12-12 审查（M1）：这份判据必须与后端
    //    `console_shared::env::looks_like_install_root` **逐条一致**
    //    （桌面壳没有依赖 console-shared，只能各写一份；改一边就得改另一边）。
    //    之前两边不一致：桌面端只认 bin/ 与 tools/，后端只认 host/ 与 tools/，
    //    便携包（有 .uc-portable + bin/，没有 host/ 和 tools/）就出现
    //    「桌面端指向包内 local、后端落回仓库 local」，被 check_supervisor_root 拒连。
    //
    //    三处特征都要认：`.uc-portable` 标记、`bin/console-supervisor[.exe]`、
    //    `host/` 或 `tools/install-host-plugin.mjs`。
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let supervisor = if cfg!(windows) {
                "console-supervisor.exe"
            } else {
                "console-supervisor"
            };
            let looks_installed = dir.join(".uc-portable").exists()
                || dir.join("bin").join(supervisor).exists()
                || dir.join("host").exists()
                || dir.join("tools").join("install-host-plugin.mjs").exists();
            if looks_installed {
                return dir.to_path_buf();
            }
        }
    }

    let candidates = [
        std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)),
        std::env::current_dir().ok(),
    ];
    for start in candidates.into_iter().flatten() {
        let mut cur = Some(start.as_path());
        while let Some(dir) = cur {
            if dir.join("rust").join("Cargo.toml").exists()
                || (dir.join("desktop").exists() && dir.join("CHANGELOG.md").exists())
            {
                return dir.to_path_buf();
            }
            cur = dir.parent();
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn default_user_data_base(workspace_root: &Path) -> PathBuf {
    // 数据一律跟着程序目录走：`<程序目录>\local`（数据 `local\data`、模型 `local\models`）。
    //
    // ⚠️ 2026-12-12 用户定：**别往 %LOCALAPPDATA% 塞**。
    //
    //    原来安装包场景回落到 `%LOCALAPPDATA%\UnifiedConsole`，等于把用户数据放到
    //    C 盘一个隐蔽位置：装到 D 盘、数据却还在 C 盘；要整体搬走也不方便。
    //    现在源码仓库、便携包、安装包**同一个口径**——都是程序目录下的 `local`。
    //    卸载/搬迁/备份都只是处理一个目录的事。
    //
    //    首次启动时 `local` 可能还不存在，不影响：后续 create_dir_all 会建。
    workspace_root.join("local")
}

/// WebView2 的浏览器数据目录（localStorage / IndexedDB / cache）放哪。
///
/// ⚠️ 2026-12-12 用户定：**跟着程序目录走**，别留 `%LOCALAPPDATA%\com.hyr980.uc`。
///
///    那个目录由 Tauri 按 identifier 命名，后果有两个：
///    ① 开发版和新装的发行版**共用同一份**。用户在开发版点过「快速开始」，
///       它的 `uc.quickstart.seen.v8` 已置 1；发行版首次启动读到同一份 localStorage，
///       判定「看过」⇒ 不弹快速开始。（2026-12-12 实撞：装完第一次打开没向导）
///    ② 装到 D 盘，浏览器数据却留在 C 盘，跟「数据都归安装目录」的口径不一致。
///
///    这里返回 `None` 表示「用默认」（源码仓库开发时照旧），
///    返回 `Some(dir)` 时由调用方塞进 `WebviewWindowBuilder::data_directory`。
///
///    注意：`dataDirectory` 的**配置项**只接受相对 localDataDir 的路径，
///    绝对路径必须走 builder，所以这个值只能在代码里用（见 setup 里重建主窗口那段）。
fn webview_data_dir(workspace_root: &Path) -> Option<PathBuf> {
    // 源码仓库：维持原来的默认行为，开发时不打乱现有 localStorage。
    if workspace_root.join("rust").join("Cargo.toml").exists() {
        return None;
    }
    Some(workspace_root.join("local").join("webview"))
}

fn env_port(name: &str, default: u16) -> u16 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|&p| p > 0)
        .unwrap_or(default)
}

fn default_instance_config(workspace_root: &Path) -> InstanceConfig {
    let default_base = default_user_data_base(workspace_root);
    let data_root = std::env::var("CONSOLE_DATA_ROOT")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| default_base.join("data").to_string_lossy().to_string());
    let models_root = std::env::var("CONSOLE_MODELS_ROOT")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| default_base.join("models").to_string_lossy().to_string());

    InstanceConfig {
        control_port: env_port("CONSOLE_PORT", 19395),
        office_port: env_port("OFFICE_PORT", 8787),
        memory_port: env_port("UC_MEMORY_V2_PORT", 19411),
        media_port: env_port("MEDIA_PORT", 19394),
        git_port: env_port("GIT_PORT", 19398),
        data_root,
        models_root,
    }
}

fn read_internal_token(data_root: &str) -> Option<String> {
    if let Ok(env_tok) = std::env::var("CONSOLE_INTERNAL_TOKEN") {
        let trimmed = env_tok.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let candidates = [
        PathBuf::from(data_root).join("control").join("internal.token"),
        PathBuf::from(data_root).join("internal.token"),
    ];
    for path in candidates {
        if let Ok(raw) = std::fs::read_to_string(path) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn resolve_service_port(cfg: &InstanceConfig, service: &str) -> Result<u16, String> {
    match service {
        "control" | "supervisor" => Ok(cfg.control_port),
        "office" => Ok(cfg.office_port),
        "memory" => Ok(cfg.memory_port),
        "media" => Ok(cfg.media_port),
        "git" => Ok(cfg.git_port),
        _ => Err(format!("未知服务：{service}")),
    }
}

#[tauri::command]
fn get_instance_config(state: tauri::State<'_, BackendState>) -> Result<InstanceConfig, String> {
    state
        .config
        .lock()
        .map(|g| g.clone())
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn set_instance_config(
    state: tauri::State<'_, BackendState>,
    config: InstanceConfig,
) -> Result<InstanceConfig, String> {
    validate_instance_config(&config)?;
    let mut g = state.config.lock().map_err(|e| e.to_string())?;
    *g = config.clone();
    drop(g);
    invalidate_probe_cache(&state.probe_cache);
    if let Ok(mut ext) = state.ext_port_cache.lock() {
        ext.clear();
    }
    Ok(config)
}

fn validate_instance_config(config: &InstanceConfig) -> Result<(), String> {
    let data_root = config.data_root.trim();
    if data_root.is_empty() || data_root.chars().any(|c| c.is_control()) {
        return Err("data_root 不能为空且不能包含控制字符".into());
    }
    let ports = [
        ("control", config.control_port),
        ("office", config.office_port),
        ("memory", config.memory_port),
        ("media", config.media_port),
        ("git", config.git_port),
    ];
    let mut seen = std::collections::HashSet::new();
    for (name, p) in ports {
        if p == 0 {
            return Err(format!("无效端口：{name} 不能为 0"));
        }
        if !seen.insert(p) {
            return Err(format!("端口冲突：{name} 端口 {p} 与其他服务重复"));
        }
    }
    Ok(())
}

#[tauri::command]
fn resolve_workspace_paths(state: tauri::State<'_, BackendState>) -> Result<WorkspacePaths, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let data_dir = PathBuf::from(&cfg.data_root);
    let models_dir = PathBuf::from(&cfg.models_root);
    let logs_dir = data_dir.join("logs");
    Ok(WorkspacePaths {
        workspace_root: state.workspace_root.to_string_lossy().to_string(),
        data_dir: data_dir.to_string_lossy().to_string(),
        models_dir: models_dir.to_string_lossy().to_string(),
        logs_dir: logs_dir.to_string_lossy().to_string(),
    })
}

/// 两个数据根是不是同一个。
///
/// ⚠️ 2026-12-12 审查（H2）：`canonicalize()` 在路径还不存在时（首次启动
/// `local/data` 尚未建完）会失败，原来直接回退成 `Path::eq`。而 Windows 上
/// 路径比较区分大小写、也不归一 `\` 与 `/` ⇒ `d:\UC\local\data` 与
/// `D:\UC\local\data` 会被判成两个目录，报「端口 19395 上的后台不属于当前数据目录」。
///
/// 现在回退分支统一做字符串规范化（斜杠归一、去末尾斜杠、Windows 下转小写），
/// 与 `console-git` 的 `normalize_path_key` 同一口径。
fn same_data_root(expected: &str, reported: &str) -> bool {
    if expected.trim().is_empty() || reported.trim().is_empty() {
        return false;
    }
    let (expected_path, reported_path) = (Path::new(expected), Path::new(reported));
    if let (Ok(a), Ok(b)) = (expected_path.canonicalize(), reported_path.canonicalize()) {
        return a == b;
    }
    normalize_path_key(expected) == normalize_path_key(reported)
}

fn normalize_path_key(raw: &str) -> String {
    let mut s = raw.trim().replace('/', "\\");
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    if cfg!(windows) {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

fn check_supervisor_root(cfg: &InstanceConfig, status: &Value) -> Result<(), String> {
    let reported = status.get("dataRoot").and_then(Value::as_str).unwrap_or_default();
    if same_data_root(&cfg.data_root, reported) {
        return Ok(());
    }
    Err(format!(
        "端口 {} 上的 UC 后台不属于当前数据目录。请先退出另一套 UC 并停止其后台，再重试。",
        cfg.control_port,
    ))
}

/// 探活缓存 TTL。见 `BackendState::probe_cache` 的注释。
const PROBE_TTL: Duration = Duration::from_secs(2);

// 严格按当前配置认领后台，不随探测结果切换数据目录。
// /identity 不探测各服务；为还没更新的开发版后台保留 /status 兼容。
//
// ⚠️ 2026-12-12 审查（H2）：本函数被 `backend_request` **每请求**调用一次。
//    加 TTL 缓存后，同一批并发请求只探一次；连不上时立即返回 false（不入缓存，
//    下次仍然真探，保证控制面刚起来能被发现）。
async fn probe_supervisor(
    client: &reqwest::Client,
    cfg: &InstanceConfig,
    cache: &Mutex<Option<ProbeCacheEntry>>,
) -> Result<bool, String> {
    // 命中缓存：这套配置刚验过，直接放行，不再打 HTTP。
    if let Ok(guard) = cache.lock() {
        if let Some(entry) = guard.as_ref() {
            if entry.fresh_for(cfg, PROBE_TTL) {
                return Ok(true);
            }
        }
    }

    let base = format!("http://127.0.0.1:{}", cfg.control_port);
    let unknown = || format!("无法确认端口 {} 上的 UC 后台身份", cfg.control_port);
    let mut response = match client.get(format!("{base}/identity"))
        .timeout(Duration::from_millis(3200)).send().await
    {
        Ok(r) => r,
        Err(e) if e.is_connect() && !e.is_timeout() => return Ok(false),
        Err(_) => return Err(unknown()),
    };
    let legacy = response.status() == reqwest::StatusCode::NOT_FOUND;
    if legacy {
        response = client.get(format!("{base}/status"))
            .timeout(Duration::from_millis(3200)).send().await.map_err(|_| unknown())?;
    }
    let status: Value = response.error_for_status().map_err(|_| unknown())?
        .json().await.map_err(|_| unknown())?;
    let known = status.get("service").and_then(Value::as_str) == Some("console-supervisor")
        || (legacy && status.get("service").is_none() && status.get("services").is_some_and(Value::is_object));
    if !known || status.get("instanceId").and_then(Value::as_str).is_none() {
        return Err(unknown());
    }
    check_supervisor_root(cfg, &status)?;
    // 验过了：记进缓存，2 秒内的后续请求不再重复探活。
    if let Ok(mut guard) = cache.lock() {
        *guard = Some(ProbeCacheEntry {
            control_port: cfg.control_port,
            data_root: cfg.data_root.clone(),
            instance_id: status
                .get("instanceId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            at: std::time::Instant::now(),
        });
    }
    Ok(true)
}

/// 让缓存失效：连接失败、配置改了、控制面重启时都要清掉，避免拿旧结论放行。
fn invalidate_probe_cache(cache: &Mutex<Option<ProbeCacheEntry>>) {
    if let Ok(mut guard) = cache.lock() {
        *guard = None;
    }
}

/// 发送失败时按需清缓存（`backend_request` 的 `Err(e)` 分支只调这一个函数）。
///
/// ⚠️ 2026-12-13 修 M3 时定的口径（原审查 L689 只写「Err(e) 要清」，粒度太粗）：
///    `req.send()` 返回 `Err` 的**只有传输层**问题。HTTP 404/500 这类「后端活着但报错」
///    压根不会进 `Err` 分支 —— 这里没调 `error_for_status()`，非 2xx 是正常的
///    `Ok(resp)`，在 `Ok` 分支里按 status 回给前端。所以按「连不上」判不会误伤活着的后端。
///
/// 真要清缓存的是两类 `Err`：
///   · `is_connect()`：连接被拒 / 连接超时 / TLS 握手失败 ⇒ 端口上很可能已经没人了；
///   · `is_timeout()`：连接连上了但迟迟不回 ⇒ 已经不算「刚验过的健康状态」，按可疑处理。
/// 其余 `Err`（请求构造错误、非法 header、URL 拼错）跟控制面死活无关，清了纯属白清，
/// 所以不做「只要是 Err 就清」。
///
/// 代价（明说，不假装没成本）：这条规则只认「传输层失败」，**分不出**是哪一方没了。
///   · 控制面活着、只是某个子服务（office/memory/git…）被 `/stop` 停了或崩了 ⇒ 也会白清。
///     缓存语义是「控制面还认这个数据根」，子服务死活本来不该影响它，所以这属于误清。
///     代价有限：清掉以后下一次请求多打一次 `/identity`（本机环回、毫秒级、控制面还在就立刻
///     重新命中缓存），且只在有服务处于下跌状态时才会发生 —— 正是最该拿新结论的时刻。
///     所以**不做**「只清控制服务那条」：控制面一死，子服务全跟着死，若只在控制请求上清，
///     打到 office/memory 的并发请求还得白耗完这 2 秒才回到「后台尚未启动」。
///   · 控制面活着但被别的请求拖到 `timeout_ms` 超时 ⇒ 同样白清一次，理由同上，可接受。
/// 换来的是「控制面在 2 秒窗口内退出」时，下一个请求立刻回到「后台尚未启动」，
/// 而不是继续各自去打业务端口、刷一串底层连接失败。
///
/// 单独抽成函数是为了能对着**真实** `reqwest::Error` 做单测（见
/// `probe_cache_invalidation_tests`），不用为了测这一行去构造 Tauri 状态。
fn invalidate_probe_cache_on_send_error(
    cache: &Mutex<Option<ProbeCacheEntry>>,
    e: &reqwest::Error,
) {
    if e.is_connect() || e.is_timeout() {
        invalidate_probe_cache(cache);
    }
}

/// 2026-12-17 M2：`write_dot_wake_config_to_dir` 的原子写与语义单测。
#[cfg(test)]
mod dot_wake_atomic_tests {
    use super::*;

    fn tmpdir() -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "uc-dotwake-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&base).unwrap();
        base
    }

    #[test]
    fn writes_into_office_subdir_and_preserves_unknown_fields_and_oauth_sync() {
        let dir = tmpdir();
        // 先写一份带未知字段与 oauth 的旧配置
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("dot-wake-config.json"),
            r#"{"customField":"keep-me","oauth":{"clientId":"old","clientSecret":"old-sec","refreshToken":"old-rt","extra":"x"}}"#,
        )
        .unwrap();
        let payload = serde_json::json!({
            "enabled": true, "from": "a@b.test", "to": "",
            "clientId": "new-id", "clientSecret": "new-sec", "refreshToken": "new-rt",
            "targets": []
        });
        write_dot_wake_config_to_dir(&dir, payload).unwrap();
        let written: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("dot-wake-config.json")).unwrap()).unwrap();
        assert_eq!(written["customField"], "keep-me", "未知字段必须保留");
        assert_eq!(written["oauth"]["clientId"], "new-id");
        assert_eq!(written["oauth"]["clientSecret"], "new-sec");
        assert_eq!(written["oauth"]["refreshToken"], "new-rt");
        assert_eq!(written["oauth"]["extra"], "x", "oauth 里既有未知键也要保留");
        assert_eq!(written["targets"], serde_json::json!([]));
        assert_eq!(written["to"], "");
        // 测试临时文件不留残余
        let leftovers: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.contains(".tmp-") || n.contains(".old-")).collect();
        assert!(leftovers.is_empty(), "不应留下临时/备份文件：{leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn redacted_save_preserves_effective_credentials_and_can_explicitly_clear() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dot-wake-config.json");
        let old = serde_json::json!({"enabled":true,"clientSecret":"older-flat",
            "oauth":{"clientId":"id","clientSecret":"nested-secret","refreshToken":"nested-refresh","extra":"keep"}});
        std::fs::write(&path, old.to_string()).unwrap();
        let redacted = redact_dot_wake_value(old);
        assert_eq!(redacted["oauth"]["clientSecret"], "");
        assert_eq!(redacted["clientSecretConfigured"], true);
        write_dot_wake_config_to_dir(dir.path(), serde_json::json!({
            "enabled":false,"clientId":"id","clientSecret":"","refreshToken":"","targets":[]
        })).unwrap();
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["enabled"], false);
        assert_eq!(saved["oauth"]["clientSecret"], "nested-secret");
        assert_eq!(saved["clientSecret"], "nested-secret");
        assert_eq!(saved["oauth"]["refreshToken"], "nested-refresh");
        assert_eq!(saved["oauth"]["extra"], "keep");
        write_dot_wake_config_to_dir(dir.path(), serde_json::json!({"clearClientSecret":true})).unwrap();
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["clientSecret"], "");
        assert_eq!(saved["oauth"]["clientSecret"], "");
        assert_eq!(saved["oauth"]["refreshToken"], "nested-refresh");
        assert!(saved.get("clearClientSecret").is_none());
    }

    #[test]
    fn malformed_existing_config_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dot-wake-config.json");
        std::fs::write(&path, "{broken").unwrap();
        assert!(write_dot_wake_config_to_dir(dir.path(), serde_json::json!({"enabled":false})).is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "{broken");
    }

    #[test]
    fn repeated_writes_replace_atomically_without_leaving_temp_files() {
        let dir = tmpdir();
        for i in 0..20 {
            let payload = serde_json::json!({"enabled": true, "targets": [{"id": "dot", "to": format!("t{i}@x.test")}], "to": format!("t{i}@x.test")});
            write_dot_wake_config_to_dir(&dir, payload).unwrap();
            let raw = std::fs::read_to_string(dir.join("dot-wake-config.json")).unwrap();
            let v: Value = serde_json::from_str(&raw).expect("每次写入后文件必须是完整合法 JSON");
            assert_eq!(v["targets"][0]["to"], format!("t{i}@x.test"));
        }
        let leftovers: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n != "dot-wake-config.json").collect();
        assert!(leftovers.is_empty(), "反复写后只应剩主文件，实际：{leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_reader_never_sees_partial_json_while_writer_is_replacing() {
        // 模拟 console-office（每秒热读）与设置页保存并发：读者反复读该文件，任意时刻读到的
        // 必须要么是完整合法 JSON，要么（替换瞬间）文件不存在——绝不能是半截非法 JSON。
        let dir = tmpdir();
        write_dot_wake_config_to_dir(&dir, serde_json::json!({"enabled": true, "targets": [{"id":"dot","to":"seed@example.test"}]})).unwrap();
        let path = dir.join("dot-wake-config.json");
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop2 = stop.clone();
        let p2 = path.clone();
        let reader = std::thread::spawn(move || {
            let mut bad = 0usize;
            let mut reads = 0usize;
            while !stop2.load(std::sync::atomic::Ordering::Relaxed) {
                match std::fs::read_to_string(&p2) {
                    Ok(s) => {
                        reads += 1;
                        if serde_json::from_str::<Value>(&s).is_err() {
                            bad += 1;
                        }
                    }
                    Err(_) => { /* 替换窗口瞬时不存在可接受；关键是不能读到半截 JSON */ }
                }
            }
            (reads, bad)
        });
        for i in 0..120 {
            let payload = serde_json::json!({
                "enabled": true,
                "targets": [{"id":"dot","to":format!("t{i}@example.test")}],
                "to": format!("t{i}@example.test")
            });
            write_dot_wake_config_to_dir(&dir, payload).unwrap();
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let (reads, bad) = reader.join().unwrap();
        assert!(reads > 0, "读者应至少成功读到若干次");
        assert_eq!(bad, 0, "并发替换期间读到过 {bad} 次半截/非法 JSON（原子写失效）");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_messages_do_not_leak_config_content() {
        // 写入失败路径（目标是目录）：错误信息应只含原因，不应把 payload 或文件内容带出来
        let dir = tmpdir();
        std::fs::create_dir_all(dir.join("dot-wake-config.json")).unwrap(); // 让目标是目录 ⇒ 必失败
        let payload = serde_json::json!({"enabled": true, "clientSecret": "SUPER-SECRET-VALUE"});
        let err = write_dot_wake_config_to_dir(&dir, payload).unwrap_err();
        assert!(!err.contains("SUPER-SECRET-VALUE"), "错误信息不得泄露配置内容：{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod supervisor_identity_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn fixture(replies: Vec<(&'static str, String)>) -> (u16, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let worker = std::thread::spawn(move || {
            for (code, body) in replies {
                let (mut socket, _) = listener.accept().unwrap();
                socket.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") && request.len() < 8192 {
                    let mut next = [0];
                    socket.read_exact(&mut next).unwrap();
                    request.push(next[0]);
                }
                write!(socket, "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        (port, worker)
    }

    #[test]
    fn accepts_own_data_rejects_other_data_and_handles_old_supervisor() {
        let mut cfg = default_instance_config(Path::new("uc-fixture"));
        cfg.data_root = Path::new("uc-fixture").join("own").to_string_lossy().into_owned();
        let own = serde_json::json!({"service":"console-supervisor","instanceId":"fixture","dataRoot":cfg.data_root});
        let foreign = serde_json::json!({"service":"console-supervisor","instanceId":"fixture","dataRoot":"another-data-root"});
        let legacy = serde_json::json!({"services":{},"instanceId":"fixture","dataRoot":cfg.data_root});
        for (replies, expected) in [
            (vec![("200 OK", own.to_string())], true),
            (vec![("200 OK", foreign.to_string())], false),
            (vec![("404 Not Found", String::new()), ("200 OK", legacy.to_string())], true),
        ] {
            let (port, worker) = fixture(replies);
            cfg.control_port = port;
            let result = tauri::async_runtime::block_on(async {
                let client = reqwest::Client::builder().no_proxy().build().unwrap();
                probe_supervisor(&client, &cfg, &Mutex::new(None)).await
            });
            worker.join().unwrap();
            if expected {
                assert_eq!(result, Ok(true));
            } else {
                assert!(result.unwrap_err().contains("不属于当前数据目录"));
            }
        }
    }
}

/// `same_data_root` 的规范化比较。
///
/// 反判据（2026-12-12 审查 H2）：原来回退分支用的是 `Path::eq`，Windows 上
/// 区分大小写、也不归一 `\` 与 `/`。首次启动时 `local/data` 可能还没建完，
/// `canonicalize()` 会失败并走这条回退 ⇒ 同一个目录被判成两个，
/// 报「端口 19395 上的后台不属于当前数据目录」，界面直接连不上。
///
/// 这些用例都刻意用**不存在**的路径，保证走的是回退分支（canonicalize 必失败）。
#[cfg(test)]
mod same_data_root_tests {
    use super::same_data_root;

    const BASE: &str = r"D:\uc-same-root-test\local\data";

    #[test]
    fn trailing_separator_and_slash_style_do_not_matter() {
        assert!(same_data_root(BASE, &format!("{BASE}\\")));
        assert!(same_data_root(BASE, r"D:/uc-same-root-test/local/data"));
        assert!(same_data_root(&format!("{BASE}\\"), r"D:\uc-same-root-test\local\data"));
    }

    #[cfg(windows)]
    #[test]
    fn drive_letter_and_path_case_do_not_matter_on_windows() {
        assert!(same_data_root(BASE, r"d:\uc-same-root-test\local\data"));
        assert!(same_data_root(BASE, r"D:\UC-SAME-ROOT-TEST\LOCAL\DATA"));
    }

    #[test]
    fn different_roots_still_differ() {
        assert!(!same_data_root(BASE, r"D:\other\local\data"));
        // 只差最后一段也必须判不同，别把规范化做成"前缀匹配"
        assert!(!same_data_root(BASE, r"D:\uc-same-root-test\local\data2"));
    }

    #[test]
    fn empty_side_is_never_a_match() {
        assert!(!same_data_root("", BASE));
        assert!(!same_data_root(BASE, "   "));
    }
}

/// 「探活缓存在连接失败时被清掉」的单测。
///
/// 为什么这些能测：缓存本身是 `Mutex<Option<ProbeCacheEntry>>`，判失效的那一步被抽成了
/// `invalidate_probe_cache_on_send_error(cache, &reqwest::Error)` —— 只要手上有
/// **真实的** `reqwest::Error` 就能验，不用起 Tauri app、不用 `tauri::State`。
/// 这里全部用真 TCP 服务/真空端口造错误，不 mock 错误结构体。
///
/// ⚠️ 测不到的边界（老实说）：`backend_request` / `ensure_desktop_services` 两个命令本身
///    拿的是 `tauri::State<'_, BackendState>`，脱离 Tauri 运行时构造不出来，所以
///    「命令行里有没有调对函数」只能靠代码审查；能机械验证的是**判据**本身
///    （哪种错误清、哪种不清）和「清完以后探活真的回头报未启动」。
#[cfg(test)]
mod probe_cache_invalidation_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn seeded_cache(port: u16, data_root: &str) -> Mutex<Option<ProbeCacheEntry>> {
        Mutex::new(Some(ProbeCacheEntry {
            control_port: port,
            data_root: data_root.to_string(),
            instance_id: "already-dead-instance".to_string(),
            at: std::time::Instant::now(),
        }))
    }

    fn seeded(cache: &Mutex<Option<ProbeCacheEntry>>) -> bool {
        cache.lock().unwrap().is_some()
    }

    /// 拿一个**确实没人监听**的端口：绑一下拿到系统分配，然后立刻放掉。
    fn closed_port() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        port
    }

    fn test_client() -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().unwrap()
    }

    /// 极简 HTTP 应答器：按给定 (状态行, body) 顺序各回一次，然后线程退出。
    fn http_fixture(replies: Vec<(&'static str, &'static str)>) -> (u16, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let worker = std::thread::spawn(move || {
            for (status, body) in replies {
                let (mut socket, _) = match listener.accept() {
                    Ok(pair) => pair,
                    Err(_) => return,
                };
                let _ = socket.set_read_timeout(Some(Duration::from_secs(4)));
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") && request.len() < 8192 {
                    let mut one = [0];
                    if socket.read_exact(&mut one).is_err() {
                        break;
                    }
                    request.push(one[0]);
                }
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes());
                let _ = socket.write_all(body.as_bytes());
                let _ = socket.flush();
            }
        });
        (port, worker)
    }

    /// 连接被拒 ⇒ 清缓存。这是 M3 的主场景：控制面在 TTL 窗口内退出去了。
    #[test]
    fn connect_refused_clears_cache() {
        let port = closed_port();
        let cache = seeded_cache(port, "uc-fixture-m3-connect");
        let err = tauri::async_runtime::block_on(async {
            test_client()
                .get(format!("http://127.0.0.1:{port}/identity"))
                .send()
                .await
                .expect_err("端口没人监听，必须发不出去")
        });
        assert!(err.is_connect(), "预期是连接类错误，实际：{err}");
        invalidate_probe_cache_on_send_error(&cache, &err);
        assert!(!seeded(&cache), "连不上必须清掉探活缓存");
    }

    /// 连上了但迟迟不回、被 `timeout_ms` 打断 ⇒ 也清（健康状态已经不可信）。
    #[test]
    fn request_timeout_clears_cache() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let worker = std::thread::spawn(move || {
            // 只 accept、不应答：把连接挂着，等客户端自己超时。
            if let Ok((socket, _)) = listener.accept() {
                std::thread::sleep(Duration::from_secs(2));
                drop(socket);
            }
        });
        let cache = seeded_cache(port, "uc-fixture-m3-timeout");
        let err = tauri::async_runtime::block_on(async {
            test_client()
                .get(format!("http://127.0.0.1:{port}/identity"))
                .timeout(Duration::from_millis(200))
                .send()
                .await
                .expect_err("对端不应答，必须超时")
        });
        assert!(err.is_timeout(), "预期是超时类错误，实际：{err}");
        invalidate_probe_cache_on_send_error(&cache, &err);
        assert!(!seeded(&cache), "超时同样意味着「不再确定它还活着」");
        worker.join().unwrap();
    }

    /// 跟控制面死活无关的 `Err`（URL 都拼不对）⇒ **不许**清缓存，
    /// 否则前端某次参数写错就能把整个探活缓存打掉。
    #[test]
    fn unrelated_send_error_keeps_cache() {
        let cache = seeded_cache(19395, "uc-fixture-m3-url");
        let err = tauri::async_runtime::block_on(async {
            test_client().get("这不是一个 URL").send().await.expect_err("URL 非法，必须失败")
        });
        assert!(!err.is_connect() && !err.is_timeout(), "构造期错误不该被当成连接类：{err}");
        invalidate_probe_cache_on_send_error(&cache, &err);
        assert!(seeded(&cache), "非连接类错误不该清缓存");
    }

    /// HTTP 500 根本进不了 `Err` 分支（这个函数没调 `error_for_status`，非 2xx 是 `Ok`），
    /// 所以「404/500 会不会误清缓存」这个问题从根上不存在。这里把这句结论钉死。
    #[test]
    fn http_500_arrives_as_ok_and_keeps_cache() {
        let (port, worker) = http_fixture(vec![("500 Internal Server Error", r#"{"error":"boom"}"#)]);
        let cache = seeded_cache(port, "uc-fixture-m3-500");
        let resp = tauri::async_runtime::block_on(async {
            test_client()
                .get(format!("http://127.0.0.1:{port}/status"))
                .send()
                .await
        })
        .expect("HTTP 500 是 Ok(Response)，不是 Err");
        assert_eq!(resp.status().as_u16(), 500);
        // 这条路径压根没调清缓存函数 —— 后端活着只是报错，缓存该留着。
        assert!(seeded(&cache), "后端活着只是报错，不该清缓存");
        worker.join().unwrap();
    }

    /// 端到端一点：同一份缓存、同一个死端口 —— 清之前仍然「放行」，清之后立刻「未启动」。
    /// 这就是 M3 里那 2 秒的表现，以及修完之后应有的表现。
    #[test]
    fn stale_cache_masks_dead_control_plane_until_invalidated() {
        let port = closed_port();
        let mut cfg = default_instance_config(Path::new("uc-fixture-m3-flow"));
        cfg.control_port = port;
        let cache = seeded_cache(port, &cfg.data_root);
        let client = test_client();

        let before = tauri::async_runtime::block_on(probe_supervisor(&client, &cfg, &cache))
            .expect("命中缓存不该报错");
        assert!(before, "2 秒窗口内还在拿旧结论放行（M3 的现象）");

        // 模拟 `backend_request` 真的去发请求、撞上连接失败。
        let err = tauri::async_runtime::block_on(async {
            client
                .get(format!("http://127.0.0.1:{port}/status"))
                .send()
                .await
                .expect_err("端口没人监听")
        });
        invalidate_probe_cache_on_send_error(&cache, &err);

        let after = tauri::async_runtime::block_on(probe_supervisor(&client, &cfg, &cache))
            .expect("探活本身不该报错");
        assert!(!after, "清缓存后必须立刻回到「后台尚未启动」");
    }
}

#[tauri::command]
async fn ensure_desktop_services(state: tauri::State<'_, BackendState>) -> Result<(), String> {
    // ⚠️ 2026-12-11 复审（M3）：先拿串行锁 —— 没锁时两次并发进来都会看到「没在跑」，
    //    各 spawn 一个 supervisor（第二个端口抢占失败，日志里只剩看不懂的错）。
    let _serial = state.ensure_lock.lock().await;
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let base = format!("http://127.0.0.1:{}", cfg.control_port);
    let already_running = probe_supervisor(&state.client, &cfg, &state.probe_cache).await?;
    if !already_running {
        let (path, exists) = resolve_local_service_bin(&state.workspace_root, "console-supervisor");
        if !exists {
            return Err("找不到控制面程序 console-supervisor".into());
        }
        let log_dir = PathBuf::from(&cfg.data_root).join("control").join("logs");
        let _ = std::fs::create_dir_all(&log_dir);
        let mut cmd = Command::new(path);
        cmd.current_dir(&state.workspace_root)
            .stdin(std::process::Stdio::null())
            .env("CONSOLE_DATA_ROOT", &cfg.data_root)
            .env("CONSOLE_MODELS_ROOT", &cfg.models_root)
            .env("CONSOLE_PORT", cfg.control_port.to_string())
            .env("OFFICE_PORT", cfg.office_port.to_string())
            .env("UC_MEMORY_V2_PORT", cfg.memory_port.to_string())
            .env("MEDIA_PORT", cfg.media_port.to_string())
            .env("GIT_PORT", cfg.git_port.to_string());
        if let Ok(out) = std::fs::OpenOptions::new().create(true).append(true).open(log_dir.join("supervisor.log")) {
            if let Ok(err) = out.try_clone() { cmd.stderr(err); }
            cmd.stdout(out);
        } else {
            cmd.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        }
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW | 0x0000_0008);
        cmd.spawn().map_err(|e| format!("控制面无法启动：{e}"))?;
        // ⚠️ 2026-12-13 修（M3）：刚拉起的控制面是**新进程**，`instanceId` 必然跟缓存里
        //    记着的那个不同；缓存里若有旧条目，它描述的是已经死掉的那一个。这里清一次，
        //    下面的轮询从第一拍就真打 `/identity`，不会拿旧结论放行。
        invalidate_probe_cache(&state.probe_cache);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if probe_supervisor(&state.client, &cfg, &state.probe_cache).await? { break; }
            if std::time::Instant::now() >= deadline {
                return Err("控制面启动后未能连通".into());
            }
            // ⚠️ 2026-12-11 复审（M3）：`async fn` 里不能 `std::thread::sleep` ——
            //    那会把 Tokio worker 线程整段堵住（最多 5 秒的等待窗口）。
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }
    // The new Supervisor starts the core services itself. Re-ensure a running
    // instance to support reopening UC after its services have been stopped.
    if already_running {
        // ⚠️ 2026-12-13 修（M3）：这里判「已在跑」用的是 `probe_supervisor` ——
        //    也就是说这一支大概率是**吃 2 秒缓存**进来的。控制面若正好在窗口里死掉，
        //    `/ensure` 就会撞连接失败；不清缓存的话，调用者重试的下一拍还是吃旧缓存，
        //    继续报底层连接错误而不是「后台尚未启动」。传输层失败才清，口径同上。
        match state.client.post(format!("{base}/ensure")).timeout(Duration::from_secs(16)).send().await {
            Ok(resp) => {
                resp.error_for_status().map_err(|e| format!("启动核心服务失败：{e}"))?;
            }
            Err(e) => {
                invalidate_probe_cache_on_send_error(&state.probe_cache, &e);
                return Err(format!("启动核心服务失败：{e}"));
            }
        }
    }
    Ok(())
}

#[tauri::command]
async fn backend_request(
    state: tauri::State<'_, BackendState>,
    service: String,
    method: Option<String>,
    path: String,
    body: Option<Value>,
    headers: Option<HashMap<String, String>>,
    with_internal_token: Option<bool>,
    binary_base64: Option<bool>,
    timeout_ms: Option<u64>,
) -> Result<ProxyResponse, String> {
    backend_request_inner(
        state,
        service,
        method,
        path,
        body,
        headers,
        with_internal_token,
        binary_base64,
        timeout_ms,
    )
    .await
}

fn validate_proxy_path_and_method(
    path: &str,
    method: &str,
) -> Result<(String, reqwest::Method), String> {
    if path.chars().any(|c| c.is_control()) || path.contains('\\') {
        return Err("请求路径包含非法字符".into());
    }
    let normalized_path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    if normalized_path.starts_with("//") {
        return Err("请求路径不能以双斜杠开头".into());
    }
    let path_only = normalized_path.split(['?', '#']).next().unwrap_or("");
    if path_only.split('/').any(|seg| matches!(seg.to_ascii_lowercase().as_str(), ".." | "%2e." | ".%2e" | "%2e%2e")) {
        return Err("请求路径不允许包含 ..".into());
    }
    let method_str = method.to_uppercase();
    if !matches!(
        method_str.as_str(),
        "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS"
    ) {
        return Err(format!("不支持的 HTTP 方法：{method_str}"));
    }
    let req_method = reqwest::Method::from_bytes(method_str.as_bytes())
        .map_err(|e| format!("无效 HTTP 方法: {e}"))?;
    Ok((normalized_path, req_method))
}

fn is_forbidden_proxy_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "x-console-internal" | "host" | "content-length" | "transfer-encoding" | "connection"
    )
}

async fn backend_request_inner(
    state: tauri::State<'_, BackendState>,
    service: String,
    method: Option<String>,
    path: String,
    body: Option<Value>,
    headers: Option<HashMap<String, String>>,
    with_internal_token: Option<bool>,
    binary_base64: Option<bool>,
    timeout_ms: Option<u64>,
) -> Result<ProxyResponse, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let port = resolve_service_port(&cfg, &service)?;
    if !probe_supervisor(&state.client, &cfg, &state.probe_cache).await? {
        return Err("当前 UC 的后台尚未启动".into());
    }
    let (normalized_path, req_method) = validate_proxy_path_and_method(
        &path,
        method.as_deref().unwrap_or("GET"),
    )?;
    let url = format!("http://127.0.0.1:{port}{normalized_path}");

    let mut req = state
        .client
        .request(req_method, &url)
        .timeout(Duration::from_millis(timeout_ms.unwrap_or(10_000).clamp(500, 120_000)));

    if with_internal_token.unwrap_or(false) {
        if let Some(tok) = read_internal_token(&cfg.data_root) {
            req = req.header("x-console-internal", tok);
        }
    }

    if let Some(hdrs) = headers {
        for (k, v) in hdrs {
            if is_forbidden_proxy_header(&k) {
                continue;
            }
            req = req.header(k, v);
        }
    }

    if let Some(b) = body {
        req = req.json(&b);
    }

    match req.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let is_ok = resp.status().is_success();
            if binary_base64.unwrap_or(false) {
                let content_type = resp
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("application/octet-stream")
                    .to_string();
                match resp.bytes().await {
                    Ok(bytes) => {
                        if is_ok {
                            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
                            let data_url = format!("data:{content_type};base64,{encoded}");
                            Ok(ProxyResponse {
                                ok: true,
                                status,
                                data: Some(serde_json::json!({ "dataUrl": data_url, "contentType": content_type })),
                                text: None,
                                error: None,
                            })
                        } else {
                            let txt = String::from_utf8_lossy(&bytes).to_string();
                            let parsed = serde_json::from_str::<Value>(&txt).ok();
                            Ok(ProxyResponse {
                                ok: false,
                                status,
                                data: parsed,
                                text: Some(txt),
                                error: Some(format!("HTTP {status}")),
                            })
                        }
                    }
                    Err(e) => Ok(ProxyResponse {
                        ok: false,
                        status,
                        data: None,
                        text: None,
                        error: Some(e.to_string()),
                    }),
                }
            } else {
                match resp.text().await {
                    Ok(txt) => {
                        let parsed = serde_json::from_str::<Value>(&txt).ok();
                        if is_ok && matches!(service.as_str(), "control" | "supervisor")
                            && normalized_path.split('?').next() == Some("/status")
                        {
                            check_supervisor_root(&cfg, parsed.as_ref().unwrap_or(&Value::Null))?;
                        }
                        let err_msg = if !is_ok {
                            parsed
                                .as_ref()
                                .and_then(|v| {
                                    v.get("error")
                                        .and_then(|e| e.as_str())
                                        .filter(|s| !s.trim().is_empty())
                                        .or_else(|| {
                                            v.get("message")
                                                .and_then(|m| m.as_str())
                                                .filter(|s| !s.trim().is_empty())
                                        })
                                })
                                .map(String::from)
                                .or_else(|| Some(format!("HTTP {status}")))
                        } else {
                            None
                        };
                        Ok(ProxyResponse {
                            ok: is_ok,
                            status,
                            data: parsed,
                            text: Some(txt),
                            error: err_msg,
                        })
                    }
                    Err(e) => Ok(ProxyResponse {
                        ok: false,
                        status,
                        data: None,
                        text: None,
                        error: Some(e.to_string()),
                    }),
                }
            }
        }
        Err(e) => {
            // ⚠️ 2026-12-13 修（M3）：这条路原来只甩个错误回去，`probe_cache` 原样留着
            //    上一轮的「验过了」。控制面若在 2 秒 TTL 内退出/重启，接下来最长 2 秒里
            //    所有并发请求都继续命中旧缓存、各自去打业务端口，刷出一串底层连接失败，
            //    而不是立刻切回「当前 UC 的后台尚未启动」。
            //
            //    只有「连不上」（连接被拒 / 超时）才清，见
            //    `invalidate_probe_cache_on_send_error` 的注释；HTTP 404/500 不会走到这里。
            invalidate_probe_cache_on_send_error(&state.probe_cache, &e);
            Ok(ProxyResponse {
                ok: false,
                status: 0,
                data: None,
                text: None,
                error: Some(format!("连接 {service} (127.0.0.1:{port}) 失败：{e}")),
            })
        }
    }
}

const EXT_PORT_TTL: Duration = Duration::from_secs(4);

fn is_valid_extension_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

async fn resolve_extension_port(
    state: &BackendState,
    cfg: &InstanceConfig,
    extension_id: &str,
) -> Result<u16, String> {
    if !is_valid_extension_id(extension_id) {
        return Err(format!("非法扩展标识：{extension_id}"));
    }
    if let Ok(guard) = state.ext_port_cache.lock() {
        if let Some((port, at)) = guard.get(extension_id) {
            if *port > 0 && at.elapsed() < EXT_PORT_TTL {
                return Ok(*port);
            }
        }
    }
    let url = format!("http://127.0.0.1:{}/status", cfg.control_port);
    let resp = state
        .client
        .get(&url)
        .timeout(Duration::from_millis(2500))
        .send()
        .await
        .map_err(|e| format!("查询扩展 {extension_id} 端口失败：{e}"))?;
    let status: Value = resp
        .error_for_status()
        .map_err(|e| format!("查询扩展 {extension_id} 端口失败：{e}"))?
        .json()
        .await
        .map_err(|e| format!("解析控制面状态失败：{e}"))?;
    let items = status
        .get("extensions")
        .and_then(|e| e.get("items"))
        .and_then(Value::as_array);
    if let Some(list) = items {
        for item in list {
            if item.get("id").and_then(Value::as_str) == Some(extension_id) {
                let port = item
                    .get("port")
                    .and_then(Value::as_u64)
                    .and_then(|p| u16::try_from(p).ok())
                    .filter(|&p| p > 0)
                    .ok_or_else(|| format!("扩展 {extension_id} 未分配有效端口"))?;
                if let Ok(mut guard) = state.ext_port_cache.lock() {
                    guard.insert(extension_id.to_string(), (port, std::time::Instant::now()));
                }
                return Ok(port);
            }
        }
    }
    Err(format!("未安装扩展：{extension_id}"))
}

#[tauri::command]
async fn extension_request(
    state: tauri::State<'_, BackendState>,
    extension_id: String,
    method: Option<String>,
    path: String,
    body: Option<Value>,
    headers: Option<HashMap<String, String>>,
    binary_base64: Option<bool>,
    timeout_ms: Option<u64>,
) -> Result<ProxyResponse, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    if !probe_supervisor(&state.client, &cfg, &state.probe_cache).await? {
        return Err("当前 UC 的后台尚未启动".into());
    }
    let port = resolve_extension_port(&state, &cfg, &extension_id).await?;
    let (normalized_path, req_method) = validate_proxy_path_and_method(
        &path,
        method.as_deref().unwrap_or("GET"),
    )?;
    let url = format!("http://127.0.0.1:{port}{normalized_path}");

    let mut req = state
        .client
        .request(req_method, &url)
        .timeout(Duration::from_millis(timeout_ms.unwrap_or(10_000).clamp(500, 120_000)));

    if let Some(hdrs) = headers {
        for (k, v) in hdrs {
            if is_forbidden_proxy_header(&k) {
                continue;
            }
            req = req.header(k, v);
        }
    }
    if let Some(b) = body {
        req = req.json(&b);
    }

    match req.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let is_ok = resp.status().is_success();
            if binary_base64.unwrap_or(false) {
                let content_type = resp
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("application/octet-stream")
                    .to_string();
                match resp.bytes().await {
                    Ok(bytes) => {
                        if is_ok {
                            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
                            let data_url = format!("data:{content_type};base64,{encoded}");
                            Ok(ProxyResponse {
                                ok: true,
                                status,
                                data: Some(serde_json::json!({ "dataUrl": data_url, "contentType": content_type })),
                                text: None,
                                error: None,
                            })
                        } else {
                            let txt = String::from_utf8_lossy(&bytes).to_string();
                            let parsed = serde_json::from_str::<Value>(&txt).ok();
                            Ok(ProxyResponse {
                                ok: false,
                                status,
                                data: parsed,
                                text: Some(txt),
                                error: Some(format!("HTTP {status}")),
                            })
                        }
                    }
                    Err(e) => Ok(ProxyResponse {
                        ok: false,
                        status,
                        data: None,
                        text: None,
                        error: Some(e.to_string()),
                    }),
                }
            } else {
                match resp.text().await {
                    Ok(txt) => {
                        let parsed = serde_json::from_str::<Value>(&txt).ok();
                        let err_msg = if !is_ok {
                            parsed
                                .as_ref()
                                .and_then(|v| {
                                    v.get("error")
                                        .and_then(|e| e.as_str())
                                        .or_else(|| {
                                            v.get("payload")
                                                .and_then(|p| p.get("message"))
                                                .and_then(|m| m.as_str())
                                        })
                                })
                                .map(String::from)
                                .or_else(|| Some(format!("HTTP {status}")))
                        } else {
                            None
                        };
                        Ok(ProxyResponse {
                            ok: is_ok,
                            status,
                            data: parsed,
                            text: Some(txt),
                            error: err_msg,
                        })
                    }
                    Err(e) => Ok(ProxyResponse {
                        ok: false,
                        status,
                        data: None,
                        text: None,
                        error: Some(e.to_string()),
                    }),
                }
            }
        }
        Err(e) => {
            if let Ok(mut guard) = state.ext_port_cache.lock() {
                guard.remove(&extension_id);
            }
            invalidate_probe_cache_on_send_error(&state.probe_cache, &e);
            Ok(ProxyResponse {
                ok: false,
                status: 0,
                data: None,
                text: None,
                error: Some(format!("连接扩展 {extension_id} (127.0.0.1:{port}) 失败：{e}")),
            })
        }
    }
}

#[tauri::command]
fn read_dot_wake_config(window: tauri::WebviewWindow, state: tauri::State<'_, BackendState>) -> Result<Value, String> {
    verify_main_window_origin(&window, "读取 Dot 唤醒配置")?;
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let path = PathBuf::from(&cfg.data_root)
        .join("office")
        .join("dot-wake-config.json");
    if !path.exists() {
        return Ok(serde_json::json!({
            "enabled": false,
            "from": "",
            "to": "",
            "clientId": "",
            "clientSecret": "",
            "refreshToken": "",
            "clientSecretConfigured": false,
            "refreshTokenConfigured": false
        }));
    }
    let raw = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let parsed = serde_json::from_str::<Value>(&raw).map_err(|e| e.to_string())?;
    Ok(redact_dot_wake_value(parsed))
}
#[tauri::command]
fn write_dot_wake_config(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, BackendState>,
    payload: Value,
) -> Result<(), String> {
    verify_main_window_origin(&window, "写入 Dot 唤醒配置")?;
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let dir = PathBuf::from(&cfg.data_root).join("office");
    write_dot_wake_config_to_dir(&dir, payload)
}

/// `write_dot_wake_config` 的落盘实现（拆出来便于单测，不依赖 Tauri State）。
///
/// 2026-12-17 M2：原来是 `std::fs::write` 直接截断覆写。console-office 的 dot_wake 后台
/// 每秒热读 `dot-wake-config.json`，Windows 上撞到半截写入会 JSON 解析失败 ⇒ `load_targets`
/// 得空 ⇒ 邮件唤醒静默停掉；异常中断还可能写坏含 OAuth 凭据的文件。
/// 改为**同目录唯一临时文件 + rename** 的原子替换（对齐 console-shared::store::write_json_atomic
/// 的 Windows 安全做法），任何时刻磁盘上都有一份完整 JSON。
fn write_dot_wake_config_to_dir(dir: &Path, payload: Value) -> Result<(), String> {
    let _guard = DOT_WAKE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let path = dir.join("dot-wake-config.json");
    // A redacted read returns blank secret fields: blanks mean retain, not clear.
    // Never replace a malformed/unreadable existing config with a partial draft.
    let existing = match std::fs::read_to_string(&path) {
        Ok(raw) => serde_json::from_str::<Value>(&raw)
            .map_err(|_| "现有唤醒配置不是合法 JSON，未覆盖".to_string())?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(e) => return Err(format!("无法读取现有唤醒配置，未覆盖: {e}")),
    };
    let existing_obj = existing.as_object().ok_or("现有唤醒配置不是对象，未覆盖")?;
    let incoming = payload.as_object().ok_or("唤醒配置必须是对象")?;
    let mut obj = existing_obj.clone();
    for (key, value) in incoming {
        if !matches!(key.as_str(), "clientSecret" | "refreshToken" | "oauth" |
            "clearClientSecret" | "clearRefreshToken" | "clientSecretConfigured" | "refreshTokenConfigured") {
            obj.insert(key.clone(), value.clone());
        }
    }
    let old_oauth = existing_obj.get("oauth").and_then(Value::as_object);
    let new_oauth = incoming.get("oauth").and_then(Value::as_object);
    let mut oauth = old_oauth.cloned().unwrap_or_default();
    if let Some(fields) = new_oauth {
        oauth.extend(fields.clone());
    }
    for key in ["clientId", "clientSecret", "refreshToken"] {
        let secret = key != "clientId";
        let clear = match key {
            "clientSecret" => incoming.get("clearClientSecret").and_then(Value::as_bool).unwrap_or(false),
            "refreshToken" => incoming.get("clearRefreshToken").and_then(Value::as_bool).unwrap_or(false),
            _ => false,
        };
        let provided = incoming.get(key).or_else(|| new_oauth.and_then(|v| v.get(key)));
        let old_effective = old_oauth.and_then(|v| v.get(key))
            .filter(|v| v.as_str().is_some_and(|s| !s.trim().is_empty()))
            .or_else(|| existing_obj.get(key));
        let selected = if clear {
            Some(Value::String(String::new()))
        } else if secret && provided.is_none_or(|v| v.as_str().is_none_or(|s| s.trim().is_empty())) {
            old_effective.cloned().or_else(|| provided.cloned())
        } else {
            provided.cloned().or_else(|| old_effective.cloned())
        };
        if let Some(value) = selected {
            obj.insert(key.to_string(), value.clone());
            if old_oauth.is_some() || new_oauth.is_some() {
                oauth.insert(key.to_string(), value);
            }
        }
    }
    if old_oauth.is_some() || new_oauth.is_some() {
        obj.insert("oauth".to_string(), Value::Object(oauth));
    }
    for key in ["clearClientSecret", "clearRefreshToken", "clientSecretConfigured", "refreshTokenConfigured"] {
        obj.remove(key);
    }
    let merged = Value::Object(obj);
    let serialized = serde_json::to_string_pretty(&merged).map_err(|e| e.to_string())?;
    write_text_atomic(&path, &serialized)?;
    Ok(())
}

/// 原子写文本文件（M2）：同目录唯一临时文件 → 写满并 `sync_all` → rename 到位。
///
/// Windows 使用 MoveFileExW 原子替换，失败保留原有配置；写入前限制临时文件的权限。
/// 失败时清掉临时文件；错误信息只含路径/系统错误，**不含文件内容**（不能把配置里的凭据输出出去）。
fn write_text_atomic(path: &Path, content: &str) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("目标没有父目录：{}", path.display()))?;
    std::fs::create_dir_all(parent).map_err(|e| format!("建目录失败：{e}"))?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("dot-wake-config.json");
    // 唯一临时文件名：pid + 纳秒时间戳，同目录保证 rename 不跨卷
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(".{name}.tmp-{}-{nanos}", std::process::id()));
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)
            .map_err(|e| format!("创建临时文件失败：{e}"))?;
        if let Err(e) = restrict_config_file_permissions(&tmp) {
            drop(f);
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("保护临时配置失败，未覆盖旧文件：{e}"));
        }
        if let Err(e) = f.write_all(content.as_bytes()).and_then(|_| f.sync_all()) {
            drop(f);
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("写入或同步临时文件失败：{e}"));
        }
    }
    #[cfg(windows)]
    let replaced = {
        use std::os::windows::ffi::OsStrExt;
        #[link(name="kernel32")]
        extern "system" { fn MoveFileExW(src: *const u16, dst: *const u16, flags: u32) -> i32; }
        let src: Vec<u16> = tmp.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let dst: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let mut result = Err(std::io::Error::other("atomic replace failed"));
        for _ in 0..10 {
            if unsafe { MoveFileExW(src.as_ptr(), dst.as_ptr(), 0x1 | 0x8) } != 0 {
                result = Ok(());
                break;
            }
            result = Err(std::io::Error::last_os_error());
            std::thread::sleep(Duration::from_millis(20));
        }
        result
    };
    #[cfg(not(windows))]
    let replaced = std::fs::rename(&tmp, path);
    match replaced {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(format!("替换配置文件失败，旧文件保留：{e}"))
        }
    }
}

#[tauri::command]
fn read_member_profiles(state: tauri::State<'_, BackendState>) -> Result<Value, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let path = PathBuf::from(&cfg.data_root)
        .join("desktop")
        .join("member-profiles.json");
    if !path.exists() {
        return Ok(serde_json::json!({}));
    }
    let raw = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    serde_json::from_str::<Value>(&raw).map_err(|e| e.to_string())
}

fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = path.with_file_name(format!(
        "{}.tmp-{}-{}",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
        std::process::id(),
        ts
    ));
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        f.write_all(bytes).map_err(|e| e.to_string())?;
        let _ = f.sync_all();
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        #[cfg(target_os = "windows")]
        {
            if path.exists() {
                let bak = path.with_file_name(format!(
                    "{}.old-{}-{}",
                    path.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
                    std::process::id(),
                    ts
                ));
                let _ = std::fs::remove_file(&bak);
                if std::fs::rename(path, &bak).is_ok() {
                    match std::fs::rename(&tmp, path) {
                        Ok(()) => {
                            let _ = std::fs::remove_file(&bak);
                            return Ok(());
                        }
                        Err(e2) => {
                            let _ = std::fs::rename(&bak, path);
                            let _ = std::fs::remove_file(&tmp);
                            return Err(e2.to_string());
                        }
                    }
                }
            }
        }
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    Ok(())
}

#[tauri::command]
fn write_member_profiles(
    state: tauri::State<'_, BackendState>,
    payload: Value,
) -> Result<(), String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let dir = PathBuf::from(&cfg.data_root).join("desktop");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join("member-profiles.json");
    let serialized = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
    write_bytes_atomic(&path, serialized.as_bytes())
}

/// 窗口偏好（目前只有「关闭窗口最小化到托盘」）。
///
/// 2026-12-09：设置页那个开关原先只存在前端 state 里，重启就回默认值，
/// 而 Rust 侧 `CloseRequested` 和 `win_close` 无条件 hide() ⇒ 开关形同虚设。
/// 现在落盘到 `desktop/window-prefs.json`，Rust 关窗口时读它决定 hide 还是真关。
/// 读不到 / 解析失败一律按 true（最小化到托盘）处理 —— 托盘图标一直在，
/// 退化成默认行为不会把用户丢在「点了没反应」上。
#[cfg(desktop)]
fn window_prefs_path(state: &tauri::State<'_, BackendState>) -> Result<PathBuf, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    Ok(PathBuf::from(&cfg.data_root)
        .join("desktop")
        .join("window-prefs.json"))
}

#[cfg(desktop)]
fn minimize_to_tray_enabled(state: &tauri::State<'_, BackendState>) -> bool {
    let Ok(path) = window_prefs_path(state) else {
        return true;
    };
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return true;
    };
    serde_json::from_str::<Value>(&raw)
        .ok()
        .and_then(|v| v.get("minimizeToTray").and_then(|b| b.as_bool()))
        .unwrap_or(true)
}

#[tauri::command]
fn read_window_prefs(state: tauri::State<'_, BackendState>) -> Result<Value, String> {
    #[cfg(desktop)]
    {
        let path = window_prefs_path(&state)?;
        if !path.exists() {
            return Ok(serde_json::json!({ "minimizeToTray": true }));
        }
        let raw = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let parsed = serde_json::from_str::<Value>(&raw).map_err(|e| e.to_string())?;
        let enabled = parsed
            .get("minimizeToTray")
            .and_then(|b| b.as_bool())
            .unwrap_or(true);
        return Ok(serde_json::json!({ "minimizeToTray": enabled }));
    }
    #[cfg(not(desktop))]
    {
        let _ = state;
        Ok(serde_json::json!({ "minimizeToTray": true }))
    }
}

#[tauri::command]
fn write_window_prefs(
    state: tauri::State<'_, BackendState>,
    payload: Value,
) -> Result<(), String> {
    #[cfg(desktop)]
    {
        let dir = window_prefs_path(&state)?
            .parent()
            .map(|p| p.to_path_buf())
            .ok_or_else(|| "window-prefs 路径没有父目录".to_string())?;
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let enabled = payload
            .get("minimizeToTray")
            .and_then(|b| b.as_bool())
            .unwrap_or(true);
        let body = serde_json::to_string_pretty(&serde_json::json!({ "minimizeToTray": enabled }))
            .map_err(|e| e.to_string())?;
        return write_bytes_atomic(&dir.join("window-prefs.json"), body.as_bytes());
    }
    #[cfg(not(desktop))]
    {
        let _ = (state, payload);
        Ok(())
    }
}

#[tauri::command]
fn save_member_avatar(
    state: tauri::State<'_, BackendState>,
    member_id: String,
    data_base64: String,
) -> Result<Value, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let safe_id: String = member_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if safe_id.is_empty() {
        return Err("无效成员 ID".into());
    }
    let avatars_dir = PathBuf::from(&cfg.data_root).join("desktop").join("avatars");
    std::fs::create_dir_all(&avatars_dir).map_err(|e| e.to_string())?;

    let raw_b64 = data_base64
        .split_once(',')
        .map(|(_, b)| b)
        .unwrap_or(&data_base64);
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw_b64.trim())
        .map_err(|e| format!("头像解码失败：{e}"))?;

    let avatar_path = avatars_dir.join(format!("{safe_id}.png"));
    std::fs::write(&avatar_path, &bytes).map_err(|e| format!("保存头像失败：{e}"))?;

    let normalized_data_url = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&bytes)
    );
    Ok(serde_json::json!({
        "ok": true,
        "path": avatar_path.to_string_lossy().to_string(),
        "dataUrl": normalized_data_url,
    }))
}

#[tauri::command]
fn clear_member_avatar(
    state: tauri::State<'_, BackendState>,
    member_id: String,
) -> Result<(), String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let safe_id: String = member_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if safe_id.is_empty() {
        return Ok(());
    }
    let avatar_path = PathBuf::from(&cfg.data_root)
        .join("desktop")
        .join("avatars")
        .join(format!("{safe_id}.png"));
    if avatar_path.exists() {
        let _ = std::fs::remove_file(avatar_path);
    }
    Ok(())
}

#[tauri::command]
fn save_office_md(
    state: tauri::State<'_, BackendState>,
    filename: String,
    content: String,
) -> Result<Value, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let dir = PathBuf::from(&cfg.data_root).join("office").join("md");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let safe_name: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let base_name = if is_windows_reserved_name(&safe_name) {
        format!("_{safe_name}")
    } else {
        safe_name.clone()
    };
    let base_name = if base_name.ends_with(".md") {
        safe_name
    } else if safe_name.is_empty() {
        "message.md".to_string()
    } else {
        format!("{safe_name}.md")
    };
    let stem = base_name.strip_suffix(".md").unwrap_or(&base_name);
    let mut final_name = base_name.clone();
    let mut full_path = dir.join(&final_name);
    if full_path.exists() {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        for attempt in 0u32..1000 {
            let candidate = if attempt == 0 {
                format!("{stem}-{ts}.md")
            } else {
                format!("{stem}-{ts}-{attempt}.md")
            };
            let p = dir.join(&candidate);
            if !p.exists() {
                final_name = candidate;
                full_path = p;
                break;
            }
        }
    }
    write_bytes_atomic(&full_path, content.as_bytes()).map_err(|e| format!("写入 md 失败：{e}"))?;
    Ok(serde_json::json!({
        "ok": true,
        "path": full_path.to_string_lossy().to_string(),
        "name": final_name,
    }))
}

fn is_within_allowed_roots(canon: &std::path::Path, roots: &[PathBuf]) -> bool {
    roots
        .iter()
        .filter_map(|r| std::fs::canonicalize(r).ok())
        .any(|root| canon.starts_with(&root))
}

#[tauri::command]
fn read_office_md(state: tauri::State<'_, BackendState>, path: String) -> Result<String, String> {
    let p = PathBuf::from(path.trim());
    let ext = p
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(ext.as_str(), "md" | "markdown" | "txt") {
        return Err("只允许读取 Markdown/文本附件（.md / .markdown / .txt）".into());
    }
    let sym = std::fs::symlink_metadata(&p).map_err(|e| format!("读取 md 失败：{e}"))?;
    if sym.file_type().is_symlink() || !sym.is_file() {
        return Err("不允许读取符号链接或非文件目标".into());
    }
    let canon = std::fs::canonicalize(&p).map_err(|e| format!("读取 md 失败：{e}"))?;
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let allowed = [PathBuf::from(&cfg.data_root), state.workspace_root.clone()];
    if !is_within_allowed_roots(&canon, &allowed) {
        return Err("读取路径超出允许范围（仅限当前工作区或 UC 数据目录）".into());
    }
    std::fs::read_to_string(&canon).map_err(|e| format!("读取 md 失败：{e}"))
}

#[tauri::command]
fn save_office_image(
    state: tauri::State<'_, BackendState>,
    data_base64: String,
    filename: Option<String>,
) -> Result<Value, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let dir = PathBuf::from(&cfg.data_root)
        .join("office")
        .join("attachments");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let raw_b64 = data_base64
        .split_once(',')
        .map(|(_, b)| b)
        .unwrap_or(&data_base64);
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw_b64.trim())
        .map_err(|e| format!("图片解码失败：{e}"))?;

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let raw_name = filename.unwrap_or_else(|| "image.png".to_string());
    let safe_name: String = raw_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe_name = if is_windows_reserved_name(&safe_name) {
        format!("_{safe_name}")
    } else {
        safe_name
    };
    let final_name = if safe_name.is_empty() {
        format!("img-{ts}.png")
    } else {
        format!("{ts}-{safe_name}")
    };
    let full_path = dir.join(&final_name);
    std::fs::write(&full_path, &bytes).map_err(|e| format!("写入图片失败：{e}"))?;

    Ok(serde_json::json!({
        "path": full_path.to_string_lossy().to_string(),
        "name": raw_name,
        "size": bytes.len(),
    }))
}

#[tauri::command]
fn read_image_data_url(state: tauri::State<'_, BackendState>, path: String) -> Result<String, String> {
    let p = PathBuf::from(path.trim());
    let ext = p
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        _ => return Err("不支持的图片格式".into()),
    };
    let sym = std::fs::symlink_metadata(&p).map_err(|e| format!("读取图片失败：{e}"))?;
    if sym.file_type().is_symlink() || !sym.is_file() {
        return Err("不允许读取符号链接或非文件目标".into());
    }
    if sym.len() > 20 * 1024 * 1024 {
        return Err("图片超过 20MB 上限".into());
    }
    let canon = std::fs::canonicalize(&p).map_err(|e| format!("读取图片失败：{e}"))?;
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let allowed = [
        PathBuf::from(&cfg.data_root),
        state.workspace_root.clone(),
        std::env::temp_dir(),
    ];
    if !is_within_allowed_roots(&canon, &allowed) {
        return Err("图片路径超出允许范围（仅限当前工作区、UC 数据目录或临时目录）".into());
    }
    let bytes = std::fs::read(&canon).map_err(|e| format!("读取图片失败：{e}"))?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(format!("data:{mime};base64,{b64}"))
}

static DOT_WAKE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn verify_main_window_origin(window: &tauri::WebviewWindow, action: &str) -> Result<(), String> {
    if window.label() != "main" {
        return Err(format!("仅主窗口允许{action}"));
    }
    let current_url = window
        .url()
        .map_err(|e| format!("无法校验窗口来源：{e}"))?;
    if !is_trusted_shell_origin(&current_url) {
        return Err(format!("未受信任的窗口来源，拒绝{action}：{current_url}"));
    }
    Ok(())
}

fn redact_dot_wake_value(mut val: Value) -> Value {
    let mut secret_configured = false;
    let mut refresh_configured = false;
    if let Some(obj) = val.as_object_mut() {
        for key in ["clientSecret", "refreshToken"] {
            if let Some(s) = obj.get(key).and_then(|v| v.as_str()) {
                if !s.trim().is_empty() {
                    if key == "clientSecret" {
                        secret_configured = true;
                    } else {
                        refresh_configured = true;
                    }
                }
            }
            if obj.contains_key(key) {
                obj.insert(key.to_string(), Value::String(String::new()));
            }
        }
        if let Some(Value::Object(oauth_obj)) = obj.get_mut("oauth") {
            for key in ["clientSecret", "refreshToken"] {
                if let Some(s) = oauth_obj.get(key).and_then(|v| v.as_str()) {
                    if !s.trim().is_empty() {
                        if key == "clientSecret" {
                            secret_configured = true;
                        } else {
                            refresh_configured = true;
                        }
                    }
                }
                if oauth_obj.contains_key(key) {
                    oauth_obj.insert(key.to_string(), Value::String(String::new()));
                }
            }
        }
        obj.insert("clientSecretConfigured".to_string(), Value::Bool(secret_configured));
        obj.insert("refreshTokenConfigured".to_string(), Value::Bool(refresh_configured));
    }
    val
}

fn restrict_config_file_permissions(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(windows)]
    {
        // Resolve the current account SID rather than an ambiguous local/domain user name.
        let system = PathBuf::from(std::env::var_os("SystemRoot").ok_or("missing SystemRoot")
            .map_err(std::io::Error::other)?).join("System32");
        let who = Command::new(system.join("whoami.exe")).args(["/user","/fo","csv","/nh"])
            .creation_flags(CREATE_NO_WINDOW).output()?;
        if !who.status.success() { return Err(std::io::Error::other("cannot determine current account")); }
        let text = String::from_utf8_lossy(&who.stdout);
        let sid = text.split(',').next_back().unwrap_or("").trim().trim_matches('"');
        if !sid.starts_with("S-1-") || !sid.bytes().all(|b| b.is_ascii_digit() || b == b'S' || b == b'-') {
            return Err(std::io::Error::other("invalid account SID"));
        }
        let grant = format!("*{sid}:F");
        let status = Command::new(system.join("icacls.exe")).arg(path)
            .args(["/inheritance:r","/grant:r", &grant, "*S-1-5-18:F"])
            .creation_flags(CREATE_NO_WINDOW).output()?;
        if !status.status.success() { return Err(std::io::Error::other("cannot restrict configuration ACL")); }
    }
    Ok(())
}


fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches([' ', '.'])
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn is_trusted_shell_origin(url: &tauri::Url) -> bool {
    let scheme = url.scheme();
    let host = url.host_str().unwrap_or("");
    if scheme == "tauri" && host == "localhost" {
        return true;
    }
    if (scheme == "http" || scheme == "https") && host == "tauri.localhost" {
        return true;
    }
    // Vite dev server origin (matches tauri.conf.json build.devUrl)
    if scheme == "http" && (host == "127.0.0.1" || host == "localhost") && url.port() == Some(1420) {
        return true;
    }
    false
}

#[tauri::command]
async fn run_shell_command(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, BackendState>,
    command: String,
    cwd: Option<String>,
) -> Result<ShellResult, String> {
    // 调用方授权校验：仅允许主窗口（main）且来自受信任应用源（拦截 tray-menu 或任何非应用页面）
    if window.label() != "main" {
        return Err("仅主窗口允许执行受管终端命令".into());
    }
    let current_url = window
        .url()
        .map_err(|e| format!("无法校验窗口来源：{e}"))?;
    if !is_trusted_shell_origin(&current_url) {
        return Err(format!("未受信任的窗口来源，拒绝执行命令：{current_url}"));
    }
    if command.trim().is_empty() || command.contains('\0') {
        return Err("命令不能为空且不能包含非法空字符".into());
    }
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let allowed_roots = [
        state.workspace_root.clone(),
        PathBuf::from(&cfg.data_root),
    ];
    let workdir = if let Some(raw_cwd) = cwd.filter(|s| !s.trim().is_empty()) {
        if raw_cwd.contains('\0') {
            return Err("工作目录包含非法字符".into());
        }
        let canon = std::fs::canonicalize(raw_cwd.trim()).map_err(|e| format!("工作目录无效：{e}"))?;
        if !canon.is_dir() {
            return Err("工作目录不是有效文件夹".into());
        }
        if !is_within_allowed_roots(&canon, &allowed_roots) {
            return Err("工作目录超出允许范围（仅限当前工作区或 UC 数据目录）".into());
        }
        canon
    } else {
        state.workspace_root.clone()
    };

    let output = tauri::async_runtime::spawn_blocking(move || -> std::io::Result<(bool, i32, String, String)> {
        let mut cmd = {
            #[cfg(target_os = "windows")]
            {
                let mut c = Command::new("powershell.exe");
                c.args(["-NoProfile", "-NonInteractive", "-Command", &command])
                    .current_dir(&workdir)
                    .creation_flags(CREATE_NO_WINDOW);
                c
            }
            #[cfg(not(target_os = "windows"))]
            {
                let mut c = Command::new("sh");
                c.args(["-c", &command]).current_dir(&workdir);
                c
            }
        };
        run_shell_bounded(cmd, Duration::from_secs(60))
    })
    .await
    .map_err(|e| e.to_string())?;
    return match output {
        Ok((ok, code, stdout, stderr)) => Ok(ShellResult { ok, code, stdout, stderr }),
        Err(e) => Ok(ShellResult { ok: false, code: -1, stdout: String::new(), stderr: format!("执行失败：{e}") }),
    };

}

const MAX_SHELL_OUTPUT_BYTES: usize = 1024 * 1024;

fn read_stream_capped<R: std::io::Read>(mut reader: R, cap: usize) -> (Vec<u8>, bool) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut truncated = false;
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if buf.len() < cap {
                    let remain = cap - buf.len();
                    let take = n.min(remain);
                    buf.extend_from_slice(&chunk[..take]);
                    if n > remain {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
            Err(_) => break,
        }
    }
    (buf, truncated)
}

#[cfg(windows)]
struct ShellJob(windows::Win32::Foundation::HANDLE);
#[cfg(windows)]
impl ShellJob {
    fn attach(child: &std::process::Child) -> std::io::Result<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::{Foundation::HANDLE, System::JobObjects::*};
        let job = unsafe { CreateJobObjectW(None, windows::core::PCWSTR::null()) }
            .map_err(std::io::Error::other)?;
        let result = Self(job);
        unsafe { AssignProcessToJobObject(result.0, HANDLE(child.as_raw_handle())) }
            .map_err(std::io::Error::other)?;
        Ok(result)
    }
    fn terminate(&self) {
        let _ = unsafe { windows::Win32::System::JobObjects::TerminateJobObject(self.0, 1) };
    }
}
#[cfg(windows)]
impl Drop for ShellJob {
    fn drop(&mut self) {
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(self.0) };
    }
}

fn run_shell_bounded(mut cmd: Command, timeout: Duration) -> std::io::Result<(bool, i32, String, String)> {
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn()?;
    #[cfg(windows)]
    let job = match ShellJob::attach(&child) {
        Ok(job) => job,
        Err(err) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
    };
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let (stdout_tx, stdout_rx) = std::sync::mpsc::sync_channel(1);
    let (stderr_tx, stderr_rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = stdout_tx.send(stdout_pipe.map(|r| read_stream_capped(r, MAX_SHELL_OUTPUT_BYTES)).unwrap_or_default());
    });
    std::thread::spawn(move || {
        let _ = stderr_tx.send(stderr_pipe.map(|r| read_stream_capped(r, MAX_SHELL_OUTPUT_BYTES)).unwrap_or_default());
    });

    let start = std::time::Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    timed_out = true;
                    #[cfg(windows)]
                    job.terminate();
                    let _ = child.kill();
                    break child.try_wait().ok().flatten();
                }
                std::thread::sleep(Duration::from_millis(50).min(timeout.saturating_sub(start.elapsed())));
            }
            Err(e) => {
                #[cfg(windows)]
                job.terminate();
                let _ = child.kill();
                return Err(e);
            }
        }
    };
    // Descendants may inherit output handles even after the shell exits.
    // Use the same overall deadline; never join a reader indefinitely.
    let remaining = || timeout.saturating_sub(start.elapsed());
    let out = stdout_rx.recv_timeout(remaining());
    let err = stderr_rx.recv_timeout(remaining());
    if out.is_err() || err.is_err() {
        timed_out = true;
        #[cfg(windows)]
        job.terminate();
        let _ = child.kill();
    }
    let (out_bytes, out_trunc) = out.unwrap_or_default();
    let (err_bytes, err_trunc) = err.unwrap_or_default();
    let mut stdout_str = String::from_utf8_lossy(&out_bytes).to_string();
    if out_trunc {
        stdout_str.push_str("\n... [stdout truncated at 1 MB]");
    }
    let mut stderr_str = String::from_utf8_lossy(&err_bytes).to_string();
    if err_trunc {
        stderr_str.push_str("\n... [stderr truncated at 1 MB]");
    }
    if timed_out {
        if !stderr_str.is_empty() {
            stderr_str.push('\n');
        }
        stderr_str.push_str(&format!("命令执行超时（{}ms），已请求终止进程", timeout.as_millis()));
        return Ok((false, -1, stdout_str, stderr_str));
    }
    let exit_ok = status.as_ref().map(|s| s.success()).unwrap_or(false);
    let code = status.and_then(|s| s.code()).unwrap_or(-1);
    Ok((exit_ok, code, stdout_str, stderr_str))
}

#[cfg(test)]
mod bounded_shell_tests {
    use super::*;

    #[test]
    fn reader_caps_output_and_drains_the_rest() {
        let (out, truncated) = read_stream_capped(std::io::Cursor::new(vec![b'x'; 4096]), 64);
        assert_eq!(out.len(), 64);
        assert!(truncated);
    }

    #[cfg(windows)]
    #[test]
    fn command_with_child_cannot_hold_request_past_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/D", "/C", "ping -n 10 127.0.0.1"]).current_dir(dir.path()).creation_flags(CREATE_NO_WINDOW);
        let start = std::time::Instant::now();
        let result = run_shell_bounded(cmd, Duration::from_millis(300)).unwrap();
        assert!(!result.0);
        assert!(result.3.contains("超时"));
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[cfg(windows)]
    #[test]
    fn regular_shell_output_remains_available() {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/D", "/C", "echo UC_TEST"]).current_dir(dir.path()).creation_flags(CREATE_NO_WINDOW);
        let result = run_shell_bounded(cmd, Duration::from_secs(3)).unwrap();
        assert!(result.0);
        assert!(result.2.contains("UC_TEST"));
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct QuickStartStatus {
    models_dir: String,
    data_dir: String,
    control_port: u16,
    is_portable: bool,
    onnx_model_exists: bool,
    tokenizer_exists: bool,
    model_ready: bool,
    onnx_runtime_path: Option<String>,
    mcp_bin_path: String,
    mcp_bin_exists: bool,
    control_live: bool,
    connected_hosts: u64,
    registered_agents: Vec<String>,
    host_connected: bool,
    /// 媒体模块是否就绪（console-media 在跑；可选能力）
    media_ready: bool,
}

fn resolve_mcp_bin_for_ui(workspace_root: &Path) -> (String, bool) {
    resolve_local_service_bin(workspace_root, "console-mcp")
}

fn resolve_local_service_bin(workspace_root: &Path, name: &str) -> (String, bool) {
    let exe_name = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    for var in ["UC_BIN_DIR", "CONSOLE_BIN_DIR"] {
        if let Ok(dir) = std::env::var(var) {
            let trimmed = dir.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed).join(&exe_name);
                if p.is_file() {
                    return (p.to_string_lossy().to_string(), true);
                }
            }
        }
    }
    if let Ok(cur) = std::env::current_exe() {
        if let Some(dir) = cur.parent() {
            let p = dir.join(&exe_name);
            if p.is_file() {
                return (p.to_string_lossy().to_string(), true);
            }
            // ⚠️ 便携包/安装包的布局：后端在 UC.exe 旁边的 bin\ 里（或 resources/bin）。
            // 少了这一档，向导会去指仓库里的 rust/target —— 换台机器就是一条废路径。
            for sub in ["bin", "resources/bin", "resources"] {
                let q = dir.join(sub).join(&exe_name);
                if q.is_file() {
                    return (q.to_string_lossy().to_string(), true);
                }
            }
        }
    }
    for profile in ["release", "debug"] {
        let p = workspace_root.join("rust").join("target").join(profile).join(&exe_name);
        if p.is_file() {
            return (p.to_string_lossy().to_string(), true);
        }
    }
    let fallback = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(&exe_name)))
        .unwrap_or_else(|| workspace_root.join(&exe_name));
    let exists = fallback.is_file();
    (fallback.to_string_lossy().to_string(), exists)
}

fn find_onnxruntime_for_ui(workspace_root: &Path, models_dir: &Path) -> Option<String> {
    if let Ok(p) = std::env::var("ORT_DYLIB_PATH") {
        let trimmed = p.trim();
        if !trimmed.is_empty() && Path::new(trimmed).is_file() {
            return Some(trimmed.to_string());
        }
    }
    let dll_name = if cfg!(windows) { "onnxruntime.dll" } else { "libonnxruntime.so" };
    if let Ok(cur) = std::env::current_exe() {
        if let Some(dir) = cur.parent() {
            let p = dir.join(dll_name);
            if p.is_file() {
                return Some(p.to_string_lossy().to_string());
            }
        }
    }
    let in_models = models_dir.join(dll_name);
    if in_models.is_file() {
        return Some(in_models.to_string_lossy().to_string());
    }
    let node_dll = workspace_root
        .join("backend")
        .join("memory")
        .join("node_modules")
        .join("onnxruntime-node")
        .join("bin")
        .join("napi-v6")
        .join("win32")
        .join("x64")
        .join(dll_name);
    if node_dll.is_file() {
        return Some(node_dll.to_string_lossy().to_string());
    }
    None
}

#[tauri::command]
async fn get_quick_start_status(state: tauri::State<'_, BackendState>) -> Result<QuickStartStatus, String> {
    let cfg = state.config.lock().map_err(|_| "config lock poisoned".to_string())?.clone();
    let base_url = format!("http://127.0.0.1:{}", cfg.control_port);

    let mut control_live = false;
    let mut connected_hosts: u64 = 0;
    if matches!(probe_supervisor(&state.client, &cfg, &state.probe_cache).await, Ok(true)) {
        if let Ok(resp) = state.client.get(format!("{base_url}/status"))
            .timeout(Duration::from_millis(1200)).send().await
        {
            if let Ok(resp) = resp.error_for_status() {
                if let Ok(v) = resp.json::<Value>().await {
                    if check_supervisor_root(&cfg, &v).is_ok() {
                        control_live = true;
                        connected_hosts = v.pointer("/leases/hosts").and_then(Value::as_u64).unwrap_or(0);
                    }
                }
            }
        }
    }

    let mut registered_agents: Vec<String> = Vec::new();
    if control_live {
        if let Ok(resp) = state
            .client
            .get(format!("{base_url}/overview"))
            .timeout(Duration::from_millis(1200))
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    if let Some(arr) = v.get("agents").and_then(|a| a.as_array()) {
                        for item in arr {
                            if let Some(id) = item.get("id").and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                                registered_agents.push(id.to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    let models_dir = PathBuf::from(&cfg.models_root);
    let model_dir = models_dir.join("bge-small-zh-v1.5");
    let onnx_model_exists = model_dir.join("onnx").join("model_quantized.onnx").is_file();
    let tokenizer_exists = model_dir.join("tokenizer.json").is_file();
    let mut onnx_runtime_path = find_onnxruntime_for_ui(&state.workspace_root, &models_dir);
    if onnx_runtime_path.is_none() {
        let dll_name = if cfg!(windows) { "onnxruntime.dll" } else { "libonnxruntime.so" };
        let nested = model_dir.join(dll_name);
        if nested.is_file() {
            onnx_runtime_path = Some(nested.to_string_lossy().to_string());
        }
    }
    let (mcp_bin_path, mcp_bin_exists) = resolve_mcp_bin_for_ui(&state.workspace_root);
    let is_portable = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(".uc-portable").exists() || d.join("local").join("data").exists()))
        .unwrap_or(false);
    let host_connected = connected_hosts > 0 || !registered_agents.is_empty();

    let media_ready = state.client.get(format!("http://127.0.0.1:{}/health", cfg.media_port)).timeout(Duration::from_millis(300)).send().await.map(|r| r.status().is_success()).unwrap_or(false);

    Ok(QuickStartStatus {
        models_dir: cfg.models_root,
        data_dir: cfg.data_root,
        control_port: cfg.control_port,
        is_portable,
        onnx_model_exists,
        tokenizer_exists,
        model_ready: onnx_model_exists && tokenizer_exists,
        onnx_runtime_path,
        mcp_bin_path,
        mcp_bin_exists,
        control_live,
        connected_hosts,
        registered_agents,
        host_connected,
        media_ready,
    })
}

#[tauri::command]
fn open_models_dir(state: tauri::State<'_, BackendState>) -> Result<String, String> {
    let cfg = state.config.lock().map_err(|_| "config lock poisoned".to_string())?.clone();
    let models_dir = PathBuf::from(&cfg.models_root);
    std::fs::create_dir_all(&models_dir).map_err(|e| format!("创建模型目录失败: {e}"))?;
    let target = models_dir.to_string_lossy().to_string();
    #[cfg(target_os = "windows")]
    {
        Command::new("explorer.exe")
            .arg(&target)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("打开模型目录失败: {e}"))?;
    }
    Ok(target)
}

#[tauri::command]
fn open_external_path(state: tauri::State<'_, BackendState>, path: String) -> Result<(), String> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) || trimmed.starts_with(r"\\") || trimmed.starts_with("//") {
        return Err("路径不合法（不允许控制字符或 UNC 网络路径）".into());
    }
    let resolved = {
        let p = PathBuf::from(trimmed);
        if p.is_absolute() {
            p
        } else {
            state.workspace_root.join(p)
        }
    };
    let canon = std::fs::canonicalize(&resolved).map_err(|e| format!("目标路径不存在或不可访问：{e}"))?;
    if canon.is_file() {
        let ext = canon
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(
            ext.as_str(),
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg"
            | "md" | "markdown" | "txt" | "json" | "yaml" | "yml" | "toml" | "log" | "csv"
            | "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "html" | "htm"
            | "mp4" | "mov" | "mkv" | "avi" | "webm" | "mp3" | "wav" | "flac" | "ogg" | "m4a"
            | "zip" | "7z" | "tar" | "gz"
            | "rs" | "ts" | "tsx" | "jsx" | "css" | "go" | "xml" | "ini" | "conf"
        ) {
            return Err(format!("安全限制：不允许通过外部打开此类文件（.{ext}）"));
        }
        #[cfg(target_os = "windows")]
        {
            Command::new("explorer.exe")
                .arg(canon.to_string_lossy().to_string())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| format!("failed to open path: {e}"))?;
            return Ok(());
        }
    }
    let target = canon.to_string_lossy().to_string();
    #[cfg(target_os = "windows")]
    {
        Command::new("explorer.exe")
            .arg(&target)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("failed to open path: {e}"))?;
        return Ok(());
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = target;
        Err("unsupported platform".into())
    }
}

/// 用系统默认浏览器打开链接（GitHub 设备授权页用）。
///
/// ⚠️ 跟 `open_external_path` 分开是有原因的：那个会把相对路径拼到工作区下面，
///    传 URL 进来会拼成 `工作区\https:\github.com\...` —— 必须在拼路径之前就分流。
/// ⚠️ 只放行 http/https：别的协议（file:、自定义 scheme）不该由这里打开。
#[tauri::command]
fn open_external_url(url: String) -> Result<(), String> {
    let u = url.trim();
    let low = u.to_lowercase();
    if !(low.starts_with("http://") || low.starts_with("https://")) {
        return Err("只放行 http/https 链接".into());
    }
    if u.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("链接包含非法空白或控制字符".into());
    }
    #[cfg(target_os = "windows")]
    {
        Command::new("explorer.exe")
            .arg(u)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("failed to open url: {e}"))?;
        return Ok(());
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = u;
        Err("unsupported platform".into())
    }
}

#[tauri::command]
fn win_start_drag(window: tauri::Window) -> Result<(), String> {
    window.start_dragging().map_err(|e| e.to_string())
}

#[tauri::command]
fn win_minimize(window: tauri::Window) -> Result<(), String> {
    window.minimize().map_err(|e| e.to_string())
}

#[tauri::command]
fn win_toggle_maximize(window: tauri::Window) -> Result<(), String> {
    if window.is_maximized().unwrap_or(false) {
        window.unmaximize().map_err(|e| e.to_string())
    } else {
        window.maximize().map_err(|e| e.to_string())
    }
}

/// 关闭按钮：主窗口按「关闭窗口最小化到托盘」偏好决定隐藏还是真关；其他子窗口正常关闭。
/// 真正退出整个应用请走托盘菜单的 `win_quit`。
#[tauri::command]
fn win_close(window: tauri::Window, state: tauri::State<'_, BackendState>) -> Result<(), String> {
    if window.label() == "main" {
        #[cfg(desktop)]
        {
            if minimize_to_tray_enabled(&state) {
                return window.hide().map_err(|e| e.to_string());
            }
        }
        window.close().map_err(|e| e.to_string())
    } else {
        window.close().map_err(|e| e.to_string())
    }
}

/// 托盘自绘菜单用：把主窗口叫回前台（还原 → 显示 → 聚焦）。
/// 与托盘左键点击走同一套逻辑，保证两条入口表现一致。
/// ⚠️ 必须通过 `AppHandle::get_webview_window("main")` 取主窗口，
///    不能收 `tauri::Window` 参数（否则从 tray-menu 调进来操作的是菜单窗口自己）。
#[tauri::command]
fn win_show(app: tauri::AppHandle) -> Result<(), String> {
    #[cfg(desktop)]
    if let Some(win) = app.get_webview_window("main") {
        if win.is_minimized().unwrap_or(false) {
            win.unminimize().map_err(|e| e.to_string())?;
        }
        win.show().map_err(|e| e.to_string())?;
        win.set_focus().map_err(|e| e.to_string())?;
        let _ = win.emit("uc-window-restored", ());
    }
    let _ = &app;
    Ok(())
}

/// 统一异步清理桌面端托管资源（H5/H7）：释放桌面租约、关闭隧道/远程网关、停音频采样、关子 WebView 与托盘菜单。
async fn teardown_desktop_resources(app: &tauri::AppHandle) {
    let state = app.state::<BackendState>();
    let cfg = state.config.lock().ok().map(|g| g.clone());
    if let Some(cfg) = cfg {
        if matches!(probe_supervisor(&state.client, &cfg, &state.probe_cache).await, Ok(true)) {
            let lease_id = format!("desktop:{}", std::process::id());
            let url = format!("http://127.0.0.1:{}/lease/release", cfg.control_port);
            let _ = state
                .client
                .post(&url)
                .timeout(Duration::from_millis(800))
                .json(&serde_json::json!({ "id": lease_id }))
                .send()
                .await;
        }
    }
    app.state::<tunnel::TunnelState>().stop_all(&state.client).await;
    app.state::<audio_reactive::AudioReactiveState>().stop_detached();
    // P1：桌面端完全退出前销毁媒体子 WebView（后端保留待处理记录，不另起浏览器）；Gemini 照旧关闭。
    media::shutdown(app);
    browser::close_child_webview(app);
    #[cfg(desktop)]
    if let Some(tray_win) = app.get_webview_window("tray-menu") {
        let _ = tray_win.close();
    }
}

/// 最小化主窗口（从主窗口标题栏或托盘菜单调用都统一作用于 `main`）。
#[tauri::command]
fn win_minimize_main(app: tauri::AppHandle) -> Result<(), String> {
    #[cfg(desktop)]
    if let Some(win) = app.get_webview_window("main") {
        win.minimize().map_err(|e| e.to_string())?;
    }
    let _ = &app;
    Ok(())
}

/// 托盘自绘菜单用：退出整个应用（不是关窗口）。
/// 退出前释放前端托管租约；若此时也无宿主在线，控制面会在宽限期后自动停服。
#[tauri::command]
async fn win_quit(
    app: tauri::AppHandle,
    _state: tauri::State<'_, BackendState>,
) -> Result<(), String> {
    teardown_desktop_resources(&app).await;
    app.exit(0);
    Ok(())
}

/// 收起托盘菜单窗口（菜单里点完一项、按 Esc、或窗口失焦时调用）。
#[tauri::command]
fn win_hide_tray_menu(app: tauri::AppHandle) {
    #[cfg(desktop)]
    if let Some(win) = app.get_webview_window("tray-menu") {
        let _ = win.hide();
    }
    let _ = &app;
}

// 托盘菜单改成独立的置顶小窗口后，不再需要 `app.emit` 把位置发给主窗口。
use tauri::{Emitter, Manager};

/// 托盘图标：任务栏右下角的常驻入口。
///
/// 老大要求「前端没有托盘图标，加一下」「右键菜单要跟前端风格统一」
/// 「托盘图标也得根据浅色还是深色主题去变」。
///
/// ⚠️ 为什么右键菜单要开**独立窗口**（而不是画在主窗口里）：
///    第一版是把菜单画在主窗口 DOM 里。实测两个问题：
///      ① 右键时会先 `show_main_window`，于是托盘右键把整个主界面拽出来了；
///      ② Windows 的托盘弹出层（点 ^ 展开的那个）是**系统置顶窗口**，
///         主窗口里的菜单必然被它盖住，只剩一条边露在外面。
///    ⇒ 菜单改成独立的无边框置顶窗口：不碰主窗口、`always_on_top` 压过托盘弹层。
#[cfg(desktop)]
fn setup_tray(app: &tauri::AppHandle) -> tauri::Result<()> {
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    TrayIconBuilder::with_id("uc-tray")
        .icon(tray_icon_for("dark"))
        .tooltip("UC — 统一控制台")
        .on_tray_icon_event(|tray, event| {
            let app = tray.app_handle();
            match event {
                // 左键抬起 ⇒ 把主窗口叫出来
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } => show_main_window(app),

                // 右键抬起 ⇒ 在光标处弹一个独立的小窗口画菜单。
                // **只认 Up**（不能写 Down | Up，否则按一次右键 Down 弹出、Up 立刻又收起）。
                // **不碰主窗口**：主界面保持原样，不抢焦点、不弹出来。
                TrayIconEvent::Click {
                    button: MouseButton::Right,
                    button_state: MouseButtonState::Up,
                    position,
                    ..
                } => toggle_tray_menu(app, position.x, position.y),
                _ => {}
            }
        })
        .build(app)?;

    Ok(())
}

/// 托盘菜单窗口的逻辑尺寸（CSS 像素）。Rust 侧和前端共用这个尺寸，
/// 免得窗口大小和内容对不上露出背景。
#[cfg(desktop)]
const TRAY_MENU_W: f64 = 168.0;
#[cfg(desktop)]
const TRAY_MENU_H: f64 = 132.0;

#[cfg(desktop)]
static LAST_TRAY_MENU_SHOW_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(desktop)]
fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 显示 / 隐藏托盘菜单窗口。
///
/// `x`/`y` 是托盘事件给的**物理像素**；窗口定位要用逻辑像素，这里自己除缩放比。
#[cfg(desktop)]
fn toggle_tray_menu(app: &tauri::AppHandle, x: f64, y: f64) {
    use std::sync::atomic::Ordering;
    use tauri::{LogicalPosition, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};

    // 已经有窗口：再按一次右键就收起来（跟系统托盘菜单的行为一致）
    if let Some(win) = app.get_webview_window("tray-menu") {
        if win.is_visible().unwrap_or(false) {
            let _ = win.hide();
            return;
        }
    }

    // 优先取光标所在显示器（多屏/不同 DPI 下坐标才准），找不到再退回主显示器
    let target_monitor = app
        .available_monitors()
        .ok()
        .and_then(|list| {
            list.into_iter().find(|m| {
                let pos = m.position();
                let size = m.size();
                x >= pos.x as f64
                    && x < (pos.x + size.width as i32) as f64
                    && y >= pos.y as f64
                    && y < (pos.y + size.height as i32) as f64
            })
        })
        .or_else(|| app.primary_monitor().ok().flatten());

    let scale = target_monitor.as_ref().map(|m| m.scale_factor()).unwrap_or(1.0);

    let lx = x / scale;
    let ly = y / scale;

    let win = match app.get_webview_window("tray-menu") {
        Some(w) => w,
        None => {
            match WebviewWindowBuilder::new(app, "tray-menu", WebviewUrl::App("index.html?view=tray-menu".into()))
                .title("UC 托盘菜单")
                .inner_size(TRAY_MENU_W, TRAY_MENU_H)
                .decorations(false)
                .transparent(true)
                .resizable(false)
                .maximizable(false)
                .minimizable(false)
                .closable(false)
                .skip_taskbar(true)
                .always_on_top(true)
                .focused(true)
                .visible(false)
                .shadow(false)
                .build()
            {
                Ok(w) => {
                    let w_for_event = w.clone();
                    w.on_window_event(move |event| {
                        if let WindowEvent::Focused(false) = event {
                            // 避开刚 show() 后 60ms set_focus 落稳前的瞬时失焦抖动
                            let elapsed = now_millis().saturating_sub(LAST_TRAY_MENU_SHOW_MS.load(Ordering::Relaxed));
                            if elapsed > 220 {
                                let _ = w_for_event.hide();
                            }
                        }
                    });
                    w
                }
                Err(e) => {
                    eprintln!("[uc-desktop] 托盘菜单窗口创建失败：{e}");
                    return;
                }
            }
        }
    };

    // 贴着光标往上往左展开，做出"从托盘长出来"的感觉；再夹到目标显示器内。
    let (mx, my, mw, mh) = target_monitor
        .as_ref()
        .map(|m| {
            let s = m.scale_factor();
            let pos = m.position();
            let size = m.size();
            (pos.x as f64 / s, pos.y as f64 / s, size.width as f64 / s, size.height as f64 / s)
        })
        .unwrap_or((0.0, 0.0, 1920.0, 1080.0));

    let left = (lx - TRAY_MENU_W).clamp(mx + 8.0, (mx + mw - TRAY_MENU_W - 8.0).max(mx + 8.0));
    let top = (ly - TRAY_MENU_H).clamp(my + 8.0, (my + mh - TRAY_MENU_H - 8.0).max(my + 8.0));

    let _ = win.set_position(LogicalPosition::new(left, top));
    LAST_TRAY_MENU_SHOW_MS.store(now_millis(), Ordering::Relaxed);

    // ⚠️ 顺序很重要（老大实撞「菜单一闪而过」）：
    //    之前是 `show()` 紧接 `set_focus()`，但窗口刚 show 时焦点还没落稳，
    //    `set_focus()` 反而打断了这次聚焦；前端若监听 blur 就会立刻把菜单收起来。
    //    现在：先 show → 稍等一拍（让窗口真正就绪）→ 再 set_focus。
    //    这里不引 tokio（Tauri 侧没直接依赖它），用一个短命线程睡一下即可。
    let _ = win.show();
    let win_for_focus = win.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(60));
        let _ = win_for_focus.set_focus();
    });
}

/// 按主题取托盘图：深色主题用亮图标，浅色主题用暗图标。
///
/// 两份 .ico 都编进二进制，避免运行时还要去磁盘找资源文件（打包后路径不一定在）。
/// `Image::from_bytes` 解出来的 `Image` 借用入参字节，而 `include_bytes!` 本来就是
/// `&'static [u8]`，所以这里能安全地返回 `Image<'static>`。
#[cfg(desktop)]
fn tray_icon_for(theme: &str) -> tauri::image::Image<'static> {
    use tauri::image::Image;

    const DARK_ICO: &[u8] = include_bytes!("../icons/icon.ico");
    const LIGHT_ICO: &[u8] = include_bytes!("../icons/icon-light.ico");

    let bytes = if theme == "light" { LIGHT_ICO } else { DARK_ICO };
    Image::from_bytes(bytes).expect("bundled tray icon must decode")
}

/// 纯 `std` 流式 SHA-256（FIPS 180-4），零新增 Cargo 依赖，用于校验更新安装包完整性。
fn sha256_hex_file(path: &std::path::Path) -> Result<String, String> {
    use std::io::Read;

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

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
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
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    let mut file = std::fs::File::open(path).map_err(|e| format!("打开安装包校验失败：{e}"))?;
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let mut total_len: u64 = 0;
    let mut buf = [0u8; 64];
    let mut buf_len = 0usize;
    let mut read_buf = [0u8; 65536];

    loop {
        let n = file.read(&mut read_buf).map_err(|e| format!("读取安装包校验失败：{e}"))?;
        if n == 0 {
            break;
        }
        total_len += n as u64;
        let mut offset = 0usize;
        if buf_len > 0 {
            let take = (64 - buf_len).min(n);
            buf[buf_len..buf_len + take].copy_from_slice(&read_buf[..take]);
            buf_len += take;
            offset += take;
            if buf_len == 64 {
                compress(&mut state, &buf);
                buf_len = 0;
            }
        }
        while offset + 64 <= n {
            let block: &[u8; 64] = read_buf[offset..offset + 64].try_into().unwrap();
            compress(&mut state, block);
            offset += 64;
        }
        if offset < n {
            let rem = n - offset;
            buf[..rem].copy_from_slice(&read_buf[offset..n]);
            buf_len = rem;
        }
    }

    buf[buf_len] = 0x80;
    buf_len += 1;
    if buf_len > 56 {
        buf[buf_len..64].fill(0);
        compress(&mut state, &buf);
        buf_len = 0;
    }
    buf[buf_len..56].fill(0);
    let bit_len = (total_len.wrapping_mul(8)).to_be_bytes();
    buf[56..64].copy_from_slice(&bit_len);
    compress(&mut state, &buf);

    let mut hex = String::with_capacity(64);
    for word in state {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{word:08x}");
    }
    Ok(hex)
}

/// 路子 A 更新能力：通过系统内置 curl 下载 HTTPS 安装包到临时目录 `uc-update/`（零新增 Cargo 依赖）。
#[tauri::command]
async fn download_update_installer(
    url: String,
    file_name: String,
    expected_sha256: Option<String>,
) -> Result<String, String> {
    let trimmed_url = url.trim().to_string();
    if !trimmed_url.starts_with("https://") {
        return Err("仅允许从 HTTPS 地址下载更新包".into());
    }
    let safe_name: String = file_name
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    if safe_name.is_empty() || safe_name.starts_with('.') || safe_name.contains("..") {
        return Err("更新包文件名非法".into());
    }
    let lower_name = safe_name.to_ascii_lowercase();
    if !(lower_name.ends_with(".exe") || lower_name.ends_with(".msi") || lower_name.ends_with(".zip")) {
        return Err("仅允许下载 .exe、.msi 或 .zip 格式的安装包".into());
    }
    let normalized_sha256 = match expected_sha256 {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                let hex = trimmed
                    .strip_prefix("sha256:")
                    .or_else(|| trimmed.strip_prefix("SHA256:"))
                    .unwrap_or(trimmed);
                if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err("更新包 SHA-256 校验值格式非法".into());
                }
                Some(hex.to_ascii_lowercase())
            }
        }
        None => None,
    };

    if normalized_sha256.is_none() {
        return Err("缺少可信 SHA-256 校验值，请通过官方发布页手动下载".into());
    }

    let update_dir = std::env::temp_dir().join("uc-update");
    std::fs::create_dir_all(&update_dir).map_err(|e| format!("创建临时目录失败：{e}"))?;
    let dest_path = update_dir.join(&safe_name);
    let dest_str = dest_path.to_string_lossy().to_string();
    let dest_for_task = dest_path.clone();

    let status = tauri::async_runtime::spawn_blocking(move || {
        #[cfg(windows)]
        let mut cmd = {
            use std::os::windows::process::CommandExt;
            let mut c = std::process::Command::new("curl.exe");
            c.creation_flags(0x0800_0000);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = std::process::Command::new("curl");

        cmd.args([
            "-fL",
            "--proto", "=https",
            "--proto-redir", "=https",
            "--silent",
            "--show-error",
            "--connect-timeout",
            "15",
            "--max-time",
            "600",
            "-o",
        ])
        .arg(&dest_for_task)
        .arg(&trimmed_url)
        .output()
    })
    .await
    .map_err(|e| format!("下载线程异常：{e}"))?
    .map_err(|e| format!("调用 curl 下载失败：{e}"))?;

    if !status.status.success() {
        let _ = std::fs::remove_file(&dest_path);
        let stderr = String::from_utf8_lossy(&status.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("下载失败（退出码 {:?}）", status.status.code())
        } else {
            format!("下载失败：{stderr}")
        });
    }

    let meta = std::fs::metadata(&dest_path).map_err(|e| format!("校验下载文件失败：{e}"))?;
    if meta.len() == 0 {
        let _ = std::fs::remove_file(&dest_path);
        return Err("下载到的安装包为空文件".into());
    }

    if let Some(expected) = normalized_sha256 {
        let verify_path = dest_path.clone();
        let actual = tauri::async_runtime::spawn_blocking(move || sha256_hex_file(&verify_path))
            .await
            .map_err(|e| format!("SHA-256 校验线程异常：{e}"))??;
        if actual != expected {
            let _ = std::fs::remove_file(&dest_path);
            return Err(format!(
                "安装包 SHA-256 校验失败（期望 {expected}，实际 {actual}），已删除文件"
            ));
        }
    }
    Ok(dest_str)
}

/// 路子 A 安装更新：先通知 console-supervisor 优雅停掉托管子进程（释放 Windows .exe 锁），
/// 再拉起安装包并退出当前桌面端进程，不动 local/data 用户数据。
#[tauri::command]
async fn install_update_and_quit(
    installer_path: String,
    app: tauri::AppHandle,
    state: tauri::State<'_, BackendState>,
) -> Result<(), String> {
    let target = std::path::PathBuf::from(installer_path.trim());
    let update_dir = std::env::temp_dir().join("uc-update");
    let canon_dir = std::fs::canonicalize(&update_dir).map_err(|e| format!("临时目录无效：{e}"))?;
    let canon_target = std::fs::canonicalize(&target).map_err(|e| format!("找不到安装包：{e}"))?;
    if !canon_target.starts_with(&canon_dir) || !canon_target.is_file() {
        return Err("仅允许拉起临时更新目录中的安装包".into());
    }
    let ext = canon_target
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    if !matches!(ext.as_deref(), Some("exe") | Some("msi")) {
        return Err("仅允许拉起 .exe 或 .msi 安装包".into());
    }

    // 1. 先清理桌面端托管子进程与租约（H5：释放 uc-tsnet.exe / console-mcp.exe / browser-view / 音频采样锁）
    teardown_desktop_resources(&app).await;

    // 2. 优雅停掉 supervisor 托管子进程，避免 Windows 文件占用导致覆盖安装失败
    let cfg = state.config.lock().ok().map(|g| g.clone());
    if let Some(cfg) = cfg {
        let stop_url = format!("http://127.0.0.1:{}/stop", cfg.control_port);
        let _ = state
            .client
            .post(&stop_url)
            .timeout(Duration::from_millis(2500))
            .json(&serde_json::json!({ "force": true }))
            .send()
            .await;
        tokio::time::sleep(Duration::from_millis(900)).await;
    }

    // 2. 拉起安装包
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("cmd")
            .args(["/C", "start", ""])
            .arg(&canon_target)
            .creation_flags(0x0800_0000)
            .spawn()
            .map_err(|e| format!("启动安装程序失败：{e}"))?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&canon_target)
            .spawn()
            .map_err(|e| format!("启动安装程序失败：{e}"))?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(&canon_target)
            .spawn()
            .map_err(|e| format!("启动安装程序失败：{e}"))?;
    }

    // 3. 延迟退出当前桌面端，让安装包顺利覆盖
    let app_handle = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(350));
        app_handle.exit(0);
    });
    Ok(())
}

/// 切换托盘图标主题。前端在 `applyThemeToDom` 之后调用。
///
/// 用 `set_icon` 热替换，不需要重建托盘、也不会丢 tooltip。
#[tauri::command]
fn win_set_tray_theme(app: tauri::AppHandle, theme: String) -> Result<(), String> {
    #[cfg(desktop)]
    {
        let icon = tray_icon_for(&theme);
        if let Some(tray) = app.tray_by_id("uc-tray") {
            tray.set_icon(Some(icon)).map_err(|e| e.to_string())?;
        }
    }
    let _ = theme;
    Ok(())
}

#[tauri::command]
fn set_audio_reactive(
    app: tauri::AppHandle,
    state: tauri::State<'_, audio_reactive::AudioReactiveState>,
    enabled: bool,
) -> Result<bool, String> {
    state.set_enabled(&app, enabled)
}

#[tauri::command]
fn get_audio_spectrum(
    state: tauri::State<'_, audio_reactive::AudioReactiveState>,
) -> audio_reactive::AudioSpectrumFrame {
    state.latest_frame()
}

/// 把主窗口叫到前台：还原 → 显示 → 聚焦。任一环节失败都不抛出（托盘不该因此崩）。
#[cfg(desktop)]
fn show_main_window(app: &tauri::AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        if win.is_minimized().unwrap_or(false) {
            let _ = win.unminimize();
        }
        let _ = win.show();
        let _ = win.set_focus();
        let _ = win.emit("uc-window-restored", ());
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let workspace_root = find_workspace_root();
    let cfg = default_instance_config(&workspace_root);
    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("failed to build reqwest client");
    let memory_client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("failed to build memory_r2 reqwest client");

    let mut builder = tauri::Builder::default();
    #[cfg(desktop)]
    {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main_window(app);
        }));
        // 原生文件夹选择器（Git 板块「选择文件夹」按钮，dot #4701）。
        // 前端调 `plugin:dialog|open` 传 directory:true；权限只放行 dialog:allow-open
        // （见 capabilities/default.json），save / message 不开。
        builder = builder.plugin(tauri_plugin_dialog::init());
    }

    // 先算好 WebView2 数据目录（要在 workspace_root 被 move 进 BackendState 之前取）。
    let webview_dir = webview_data_dir(&workspace_root);
    // P1：媒体实例管理器需要 data_root（在 cfg 被 move 进 BackendState 之前留一份）。
    let cfg_for_media = cfg.clone();

    builder
        .manage(BackendState {
            config: Mutex::new(cfg),
            client,
            memory_client,
            workspace_root,
            ensure_lock: tokio::sync::Mutex::new(()),
            probe_cache: Mutex::new(None),
            ext_port_cache: Mutex::new(HashMap::new()),
        })
        .manage(audio_reactive::AudioReactiveState::new())
        .manage(browser::BrowserState::new())
        .manage(tunnel::TunnelState::new())
        .on_window_event(|window, event| {
            if window.label() == "main" {
                if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                    // ⚠️ 2026-12-09：原先无条件 prevent_close + hide，
                    //    设置页「关闭窗口最小化到托盘」关掉后点关闭依然只是隐藏。
                    //    现在按偏好走：开 ⇒ 拦下来隐藏；关 ⇒ 不拦，窗口真关（托盘图标还在，
                    //    进程因租约线程仍在跑，点托盘图标能叫回来）。
                    let state = window.state::<BackendState>();
                    #[cfg(desktop)]
                    let keep = minimize_to_tray_enabled(&state);
                    #[cfg(not(desktop))]
                    let keep = true;
                    if keep {
                        api.prevent_close();
                        browser::hide_child_webview(window.app_handle());
                        let _ = window.hide();
                    } else {
                        // H7: 拦截同步关闭，走统一异步清理（停 uc-tsnet/console-mcp、释放 desktop:<pid> 租约、关子 WebView）后再退出，
                        // 既不阻塞 UI 线程，又确保子进程与租约不会泄漏。
                        api.prevent_close();
                        let _ = window.hide();
                        let app_handle = window.app_handle().clone();
                        tauri::async_runtime::spawn(async move {
                            teardown_desktop_resources(&app_handle).await;
                            app_handle.exit(0);
                        });
                    }
                }
            }
        })
        .setup(move |app| {
            // ── 建主窗口 ─────────────────────────────────────────────────────────
            //
            // ⚠️ 2026-12-12 改法：tauri.conf.json 里主窗口设了 `"create": false`，
            //    Tauri **不再自动建**它，由这里统一建一次。
            //
            //    为什么绕这一圈：WebView2 的数据目录（localStorage / 缓存）要跟着
            //    安装目录走（`<安装目录>\local\webview`），而
            //    `WebviewWindowBuilder::data_directory` 只能在**建窗口时**给，
            //    建好以后没有接口能改。
            //
            //    先后试过两种更绕的写法，都实测失败：
            //    ① 配置里照旧自动建，setup 里 destroy 再 build
            //       → `a webview with label 'main' already exists`
            //          （destroy 是异步的，label 没立刻释放；而在 setup 里同步轮询等它
            //           又会堵住事件循环，等到的概率极低）
            //    ② 只给安装形态重建 → 同样撞上面的 label 冲突
            //
            //    所以现在：`create: false` ⇒ 没有竞争，建一次就成。
            #[cfg(desktop)]
            {
                use tauri::WebviewWindowBuilder;
                let wc = app.config().app.windows.first().cloned();
                let built = match wc {
                    Some(cfg) => WebviewWindowBuilder::from_config(app.handle(), &cfg).and_then(|b| {
                        let b = if let Some(dir) = webview_dir.clone() {
                            let _ = std::fs::create_dir_all(&dir);
                            b.data_directory(dir)
                        } else {
                            b
                        };
                        b.build()
                    }),
                    None => Err(tauri::Error::UnknownPath),
                };
                match built {
                    Ok(win) => {
                        let _ = win.unminimize();
                        let _ = win.center();
                        let _ = win.show();
                        let _ = win.set_focus();
                    }
                    Err(e) => {
                        // 兜底：配置读不出来时至少别让程序没窗口。
                        eprintln!("[uc-desktop] 按配置建主窗口失败，用内置默认参数重试：{e}");
                        let mut b = WebviewWindowBuilder::new(
                            app,
                            "main",
                            tauri::WebviewUrl::App("index.html".into()),
                        )
                        .title("UC")
                        .inner_size(1380.0, 860.0)
                        .min_inner_size(1180.0, 720.0)
                        .decorations(false)
                        .shadow(true);
                        if let Some(dir) = webview_dir.clone() {
                            b = b.data_directory(dir);
                        }
                        match b.build() {
                            Ok(win) => {
                                let _ = win.show();
                                let _ = win.set_focus();
                            }
                            Err(e2) => eprintln!("[uc-desktop] 兜底建窗也失败：{e2}"),
                        }
                    }
                }
            }
            #[cfg(not(desktop))]
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.show();
            }
            // 托盘挂了不该拦住主窗口 —— 记一笔错误但继续跑。
            #[cfg(desktop)]
            if let Err(e) = setup_tray(app.handle()) {
                eprintln!("[uc-desktop] 托盘图标创建失败：{e}");
            }
            // 前端托管租约心跳：只要 UC.exe 活着（含最小化到托盘），控制面就不会因宿主全退而停服。
            let lease_app = app.handle().clone();
            std::thread::spawn(move || {
                let lease_id = format!("desktop:{}", std::process::id());
                loop {
                    let st = lease_app.state::<BackendState>();
                    let cfg = st.config.lock().ok().map(|g| g.clone());
                    tauri::async_runtime::block_on(async {
                        let Some(cfg) = cfg else { return };
                        if !matches!(probe_supervisor(&st.client, &cfg, &st.probe_cache).await, Ok(true)) {
                            return;
                        }
                        let url = format!("http://127.0.0.1:{}/lease/acquire", cfg.control_port);
                        let _ = st.client
                            .post(&url)
                            .timeout(Duration::from_millis(1200))
                            .json(&serde_json::json!({
                                "id": lease_id,
                                "kind": "desktop",
                                "pid": std::process::id(),
                                "ttlMs": 60_000,
                            }))
                            .send().await;
                    });
                    std::thread::sleep(Duration::from_secs(15));
                }
            });
            // P1：媒体实例管理器（控制通道 + 运行时状态）。不主动创建任何媒体 WebView（启用后才按需创建）。
            media::start(app.handle().clone(), cfg_for_media.data_root.clone());
            gemini_bridge::start(app.handle().clone(), PathBuf::from(&cfg_for_media.data_root));
            // §9：Gemini 数据目录迁移（独立于媒体开关；此时 Gemini 实例尚未创建，可安全复制）。
            let gemini_mig = media::gemini_migration::run_migration_api(app.handle(), std::path::Path::new(&cfg_for_media.data_root));
            eprintln!("[uc-media] 媒体实例管理器已启动；Gemini 目录迁移结果：{}", serde_json::to_string(&gemini_mig).unwrap_or_default());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_instance_config,
            set_instance_config,
            resolve_workspace_paths,
            memory_r2::memory_r2,
            backend_request,
            extension_request,
            ensure_desktop_services,
            read_dot_wake_config,
            write_dot_wake_config,
            read_window_prefs,
            write_window_prefs,
            read_member_profiles,
            write_member_profiles,
            save_member_avatar,
            clear_member_avatar,
            save_office_md,
            read_office_md,
            save_office_image,
            read_image_data_url,
            run_shell_command,
            open_external_path,
            open_external_url,
            get_quick_start_status,
            open_models_dir,
            win_start_drag,
            win_minimize,
            win_toggle_maximize,
            win_close,
            win_show,
            win_minimize_main,
            win_quit,
            win_set_tray_theme,
            win_hide_tray_menu,
            download_update_installer,
            install_update_and_quit,
            set_audio_reactive,
            get_audio_spectrum,
            media::media_status,
            media::media_ensure,
            media::media_destroy,
            media::media_set_bounds,
            media::media_set_muted,
            media::media_notice,
            media::media_navigate,
            media::media_gemini_migrate,
            media::media_gemini_rollback,
            media::media_register_bridge,
            browser::browser_open_url,
            browser::browser_get_state,
            gemini_bridge::gemini_wake_mode_get,
            gemini_bridge::gemini_wake_mode_set,
            gemini_bridge::gemini_auto_allow_get,
            gemini_bridge::gemini_auto_allow_set,
            browser::browser_navigate,
            browser::browser_set_bounds,
            browser::browser_set_visible,
            browser::browser_apply_proxy,
            browser::browser_close,
            browser::browser_history_list,
            browser::browser_history_clear,
            browser::browser_downloads_list,
            browser::browser_downloads_clear,
            browser::browser_open_download,
            browser::browser_open_downloads_dir,
            tunnel::tunnel_status,
            tunnel::tunnel_start,
            tunnel::tunnel_stop,
            tunnel::tunnel_emergency_stop,
            tunnel::tunnel_routes_get,
            tunnel::tunnel_routes_set,
            tunnel::tunnel_logs_list,
            tunnel::tunnel_logs_clear,
            tunnel::remote_mcp_config_get,
            tunnel::remote_mcp_config_set,
            tunnel::remote_mcp_status,
            tunnel::remote_mcp_start,
            tunnel::remote_mcp_stop,
            tunnel::remote_mcp_tokens_list,
            tunnel::remote_mcp_token_create,
            tunnel::remote_mcp_token_revoke,
            tunnel::remote_mcp_token_rotate,
            tunnel::remote_mcp_hub_snapshot,
            tunnel::remote_mcp_hub_apply,
            tunnel::remote_mcp_hub_probe,
            tunnel::remote_mcp_token_set_modules,
            tunnel::remote_mcp_oauth_client_set_modules,
            tunnel::remote_mcp_oauth_client_revoke
        ])
        .run(tauri::generate_context!())
        .expect("error while running UC desktop application");
}

mod memory_r2;
