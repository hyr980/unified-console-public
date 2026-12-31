//! 可选扩展（DLC）的**发现**与**托管**。
//!
//! 设计口径来自《共在之境接入UC开工蓝图-2026-12-13.md》§2、§3.3：
//! 把「VR 花园」做成**可整删的 DLC** —— 扩展放 `<UC 根目录>/extensions/<id>/`，
//! 删掉整个目录就等于彻底卸载，主仓零残留。supervisor 只负责两件事：
//!
//!   1. **扫描** `extensions/*/extension.json`，扫到就登记成「已安装但未启动」；
//!   2. **托管**：用户手动点了才拉起子进程，再点一次停掉。
//!
//! ⚠️ 三条铁律（这次实现的全部意义都在这三条上，改动时别破坏）：
//!
//!   · **扫描绝不启进程、绝不占端口**。没装 DLC 是公开版的常态，
//!     扫不到就是静默跳过 —— 不报错、不写 lastError、不留任何副作用。
//!   · **`autostart` 字段当前一律忽略**。清单里虽然有 `"autostart": false`，
//!     但蓝图明确写了「默认绝不自动拉起进程」。这个字段是给将来留的位置，
//!     现在即使有人手改成 `true` 也**不会**被自动拉起（下面 `ExtensionEntry`
//!     里连读取它的代码都没有，只有 `ExtensionManifest` 为了反序列化不报错保留字段）。
//!     真要做自启动，必须是显式改这一层（连同 watchdog / ensureRunning 一起设计），
//!     不能靠一个 JSON 开关悄悄生效。
//!   · **清单只读不写**。清单是扩展作者的东西（另一个 agent / 用户手写），
//!     supervisor 只按字段名读，不改、不补、不迁移。

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use console_shared::env::{
    looks_like_install_root, normalize_path_for_compare, try_find_repo_root,
};

/// 清单文件名（接口契约，扩展作者按这个名字放）。
pub const EXT_MANIFEST_FILE: &str = "extension.json";
/// 扩展根目录覆盖变量。给测试 / 便携场景一个口子，避免去猜安装根。
pub const EXT_DIR_ENV: &str = "UC_EXTENSIONS_DIR";
/// 清单缺 `defaultPort` 时的缺省端口（与 vr-garden 的 19390 对齐）。
pub const DEFAULT_EXT_PORT: u16 = 19390;
/// 清单缺 `healthPath` 时的缺省健康路径。
pub const DEFAULT_HEALTH_PATH: &str = "/healthz";
/// 扫描缓存 TTL。`/status` 与 `/health` 会被桌面端高频轮询，
/// 每次都快照都去 readdir + 读一遍 JSON 属于白烧 IO；1 秒足够让用户「刚放进目录」
/// 的扩展在界面上几乎立刻出现。`GET /extensions` 自己会强制重扫，不受这个 TTL 影响。
pub const SCAN_CACHE_TTL_MS: i64 = 1_000;
/// 拉起后等 `/healthz` 就绪的上限。garden 首次启动要加载模型时可能慢，
/// 但超过 15 秒还不健康基本就是配置错了，再等只是拖住 HTTP 请求。
pub const READY_TIMEOUT: Duration = Duration::from_secs(15);
/// 停止后等端口释放的上限。
pub const STOP_TIMEOUT: Duration = Duration::from_secs(6);

// ---------------------------------------------------------------------------
// 清单（接口契约）
// ---------------------------------------------------------------------------

/// `extension.json` 的结构化视图。
///
/// ⚠️ 字段名是**接口契约**，全部按 vr-garden 现有的 camelCase 清单读
/// （`defaultPort` / `healthPath` / `workspaceRel` …），不要改成 snake_case。
///
/// ⚠️ 缺字段一律给缺省值（`#[serde(default)]`）而不是报错：
/// 扩展是第三方 DLC，作者少写一个 `version` 不该导致整个扩展「装不上」。
/// 未知字段也**不拒绝**（serde 默认忽略未知键），方便清单向前演进。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionManifest {
    /// 扩展 id。缺省时回落到目录名（见 `scan_roots`）。
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub description: String,
    /// 入口可执行文件名，例如 `console-garden.exe`。
    #[serde(default)]
    pub entry: String,
    /// 默认端口。缺省 19390。
    #[serde(default)]
    pub default_port: Option<u16>,
    /// 健康检查路径。缺省 `/healthz`。
    #[serde(default)]
    pub health_path: Option<String>,
    #[serde(default)]
    pub workspace_rel: Option<String>,
    #[serde(default)]
    pub data_rel: Option<String>,
    #[serde(default)]
    pub models_rel: Option<String>,
    #[serde(default)]
    pub workers_rel: Option<String>,
    /// 清单里的启用标记。**当前只作为对外如实展示的字段，不驱动任何行为**。
    #[serde(default)]
    pub enabled: bool,
    /// ⚠️ 预留字段，**当前代码显式忽略**（宁可留一个显式的反序列化字段，
    /// 也不要让它变成「意外的自动启动开关」，理由见文件头铁律第 2 条）。
    #[serde(default)]
    pub autostart: bool,
}

impl ExtensionManifest {
    pub fn port(&self) -> u16 {
        self.default_port.unwrap_or(DEFAULT_EXT_PORT)
    }

    pub fn health_path(&self) -> String {
        self.health_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                if s.starts_with('/') {
                    s.to_string()
                } else {
                    format!("/{s}")
                }
            })
            .unwrap_or_else(|| DEFAULT_HEALTH_PATH.to_string())
    }

    /// 把清单里的相对目录名解析成扩展目录下的绝对路径集合。
    pub fn dirs(&self, ext_dir: &Path) -> ExtensionDirs {
        ExtensionDirs {
            ext_dir: ext_dir.to_path_buf(),
            workspace: ext_dir.join(safe_rel(self.workspace_rel.as_deref(), "workspace")),
            data: ext_dir.join(safe_rel(self.data_rel.as_deref(), "data")),
            models: ext_dir.join(safe_rel(self.models_rel.as_deref(), "models")),
            workers: ext_dir.join(safe_rel(self.workers_rel.as_deref(), "workers")),
        }
    }
}

/// 扩展的四个目录。前两个由 supervisor 在启动时 `create_dir_all`，
/// 后两个只把路径通过环境变量交给扩展自己（模型可能几个 GB，不该由托管器代建）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionDirs {
    pub ext_dir: PathBuf,
    pub workspace: PathBuf,
    pub data: PathBuf,
    pub models: PathBuf,
    pub workers: PathBuf,
}

/// 校验清单里的相对目录名。
///
/// ⚠️ 只接受**单段目录名**（`workspace`、`data` 这种）。带分隔符、绝对路径、
/// `..` 一律回落到缺省值 —— 清单是外部文件，不能让它把数据目录指到 UC 外面去
/// （比如 `"dataRel": "../../../../Windows/System32"`）。这个校验不影响 vr-garden
/// 现有清单（全是单段名），所以属于纯防御。
fn safe_rel(rel: Option<&str>, fallback: &str) -> String {
    let Some(raw) = rel.map(str::trim).filter(|s| !s.is_empty()) else {
        return fallback.to_string();
    };
    if raw.contains('/') || raw.contains('\\') || raw.contains(':') || raw.starts_with('.') {
        return fallback.to_string();
    }
    raw.to_string()
}

// ---------------------------------------------------------------------------
// 登记项
// ---------------------------------------------------------------------------

/// 一个扫到的扩展。`installed` 来自磁盘，`running` 来自运行时。
#[derive(Debug, Clone)]
pub struct ExtensionEntry {
    pub id: String,
    pub manifest: ExtensionManifest,
    /// `<扩展根>/<目录名>`
    pub dir: PathBuf,
    pub manifest_path: PathBuf,
    /// 清单还在磁盘上 = true。目录被删但进程仍在跑时会是 false（留给界面停孤儿进程）。
    pub installed: bool,
    pub running: bool,
    /// 最近一次健康探测是否通过。
    pub ready: bool,
    pub pid: Option<u32>,
    pub started_at: Option<String>,
    pub last_error: String,
    /// **实际**在跑的端口。`None` ⇒ 还没起过，此时用清单里的 `defaultPort`。
    ///
    /// ⚠️ 2026-12-13 加（块 3 分组 A）：因为默认端口被占时会自动递推，
    ///    「清单写的端口」和「真在跑的端口」从这一刻起可能不一样。
    ///    ⇒ 分开存。`port()` 给的是**真实**那个（调用方要连它），
    ///      `default_port()` 给的是清单那个（界面显示"默认 19390"用）。
    ///    混成一个字段就会出现「显示 19390、实际连 19410」这种最难查的错。
    pub actual_port: Option<u16>,
}

impl ExtensionEntry {
    /// **当前生效**的端口：跑起来了就是实际端口，没跑就是清单里的默认端口。
    pub fn port(&self) -> u16 {
        self.actual_port.unwrap_or_else(|| self.manifest.port())
    }

    /// 清单里写的默认端口（恒不变，供界面展示）。
    pub fn default_port(&self) -> u16 {
        self.manifest.port()
    }

    pub fn health_path(&self) -> String {
        self.manifest.health_path()
    }

    pub fn dirs(&self) -> ExtensionDirs {
        self.manifest.dirs(&self.dir)
    }

    /// 规范化后的绝对 workspace 路径（给前端「首次点开弹窗一键复制」用）。
    pub fn workspace_path(&self) -> PathBuf {
        normalize_abs_path(&self.dirs().workspace)
    }

    /// 标记为已拉起。
    ///
    /// `port` 是**实际**选中的端口（可能因默认被占而递推过）。
    pub fn mark_running(&mut self, pid: Option<u32>, port: u16) {
        self.running = true;
        self.pid = pid;
        self.actual_port = Some(port);
        self.started_at = Some(Utc::now().to_rfc3339());
        self.last_error.clear();
    }

    /// 标记为已停止（保留 `last_error` 供排查）。
    pub fn mark_stopped(&mut self) {
        self.running = false;
        self.ready = false;
        self.pid = None;
        // ⚠️ 停了就把实际端口清掉：下次启动会重新选（默认端口那时可能已经空了，
        //    没理由继续用上一次递推出来的那个）。
        self.actual_port = None;
    }
}

// ---------------------------------------------------------------------------
// 根目录推导
// ---------------------------------------------------------------------------

/// 扩展根目录候选列表（按优先级）。
///
/// 顺序：
///   1. `UC_EXTENSIONS_DIR`（显式指定，唯一候选，测试和便携场景都靠它）；
///   2. `<UC 根目录>/extensions`，UC 根目录由安装形态判据推出来；
///   3. 推不出来时退回两个候选：`<exe 同级>/extensions`、`<仓库根>/extensions`。
///
/// ⚠️ 判据**复用** `console_shared::env` 里现成的两样东西，不另写一套：
///   · `looks_like_install_root()` —— 安装包 / 便携包的形态判据（`.uc-portable`、
///     `bin/console-supervisor(.exe)`、`host/`、`tools/install-host-plugin.mjs`）；
///   · `try_find_repo_root()` —— 源码 checkout 判据（`docs/rust-local-layout.md`
///     或 `package.json` + `rust/Cargo.toml`）。
///
///    为什么必须复用：桌面端 `desktop/src-tauri/src/lib.rs`、后端 `LocalLayout`
///    和这里的「UC 根目录」必须是同一个口径。各判一套的结果就是
///    「桌面端指向便携包、后端指向仓库」那类 2026-12-12 撞过的错位。
pub fn resolve_extension_roots() -> Vec<PathBuf> {
    if let Ok(explicit) = std::env::var(EXT_DIR_ENV) {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return vec![PathBuf::from(trimmed)];
        }
    }

    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(root) = uc_root_from_launch() {
        roots.push(root.join("extensions"));
    } else {
        // 推导不出「UC 根目录」⇒ 按蓝图退回到两个固定候选。
        // 顺序：exe 同级在前（分发形态更常见），仓库根在后。
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                roots.push(dir.join("extensions"));
            }
        }
        if let Some(repo) = try_find_repo_root() {
            roots.push(repo.join("extensions"));
        }
    }
    dedupe_roots(roots)
}

/// 从「本进程是从哪儿启动的」推出 UC 根目录。推不出来返回 `None`（交给候选兜底）。
fn uc_root_from_launch() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?.to_path_buf();

    // ⚠️ 安装包里后端 exe 在 `<安装根>\bin\`（与 `default_app_data_root` 同一个坑，
    //    2026-12-12 实撞过：直接用 exe 同级会得到 `<安装根>\bin\extensions`）。
    let is_bin_dir = exe_dir
        .file_name()
        .map(|n| n.eq_ignore_ascii_case("bin"))
        .unwrap_or(false);
    let candidate = if is_bin_dir {
        exe_dir.parent()?.to_path_buf()
    } else {
        exe_dir
    };

    // 源码仓库的开发构建（`rust/target/{release,debug}`）不是安装根，
    // 哪怕碰巧长得像。跟 `LocalLayout::from_env` 里同一条守卫。
    if candidate.join("rust").join("Cargo.toml").exists() {
        return None;
    }

    looks_like_install_root(&candidate).then_some(candidate)
}

/// 按 `normalize_path_for_compare` 去重（Windows 上大小写不敏感、`\` 与 `/` 等价）。
fn dedupe_roots(roots: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for r in roots {
        let key = normalize_path_for_compare(&r.to_string_lossy());
        if key.is_empty() || seen.contains(&key) {
            continue;
        }
        seen.push(key);
        out.push(r);
    }
    out
}

// ---------------------------------------------------------------------------
// 扫描
// ---------------------------------------------------------------------------

fn scan_roots(roots: &[PathBuf]) -> BTreeMap<String, ExtensionEntry> {
    let mut out: BTreeMap<String, ExtensionEntry> = BTreeMap::new();
    for root in roots {
        // 目录不存在 / 没权限 ⇒ 静默跳过。没装 DLC 是常态，不是错误。
        let Ok(rd) = std::fs::read_dir(root) else {
            continue;
        };
        for ent in rd.flatten() {
            let dir = ent.path();
            if !dir.is_dir() {
                continue;
            }
            let manifest_path = dir.join(EXT_MANIFEST_FILE);
            if !manifest_path.is_file() {
                // 不是扩展目录（`extensions/` 里放个 README 也只算没东西）。静默。
                continue;
            }
            let text = match std::fs::read_to_string(&manifest_path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("[extensions] 清单读不出来 {}: {e}", manifest_path.display());
                    continue;
                }
            };
            let manifest: ExtensionManifest = match serde_json::from_str(&text) {
                Ok(m) => m,
                Err(e) => {
                    // 坏清单只跳过它自己，不拖累其它扩展。
                    eprintln!(
                        "[extensions] 清单不是合法 JSON {}: {e}",
                        manifest_path.display()
                    );
                    continue;
                }
            };
            let dir_name = dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string();
            let id = {
                let from_manifest = manifest.id.trim().to_string();
                if from_manifest.is_empty() {
                    dir_name.clone()
                } else {
                    from_manifest
                }
            };
            if id.is_empty() {
                continue;
            }
            if out.contains_key(&id) {
                // 多个 root 里同名 id：先到先得（roots 顺序就是优先级）。
                continue;
            }
            out.insert(
                id.clone(),
                ExtensionEntry {
                    id,
                    manifest,
                    dir,
                    manifest_path,
                    // 扫到 = 已安装。但 running 恒为 false：扫描阶段绝不启进程。
                    installed: true,
                    running: false,
                    ready: false,
                    pid: None,
                    started_at: None,
                    last_error: String::new(),
                    // 扫描阶段没有"实际端口"——还没起过，用清单的 defaultPort。
                    actual_port: None,
                },
            );
        }
    }
    out
}

/// 扩展登记表。
#[derive(Debug)]
pub struct ExtensionRegistry {
    pub roots: Vec<PathBuf>,
    pub entries: BTreeMap<String, ExtensionEntry>,
    last_scan_ms: Option<i64>,
}

impl ExtensionRegistry {
    pub fn new(roots: Vec<PathBuf>) -> Self {
        let mut reg = Self {
            roots: dedupe_roots(roots),
            entries: BTreeMap::new(),
            last_scan_ms: None,
        };
        reg.scan();
        reg
    }

    /// 强制重扫（`GET /extensions`、每次 start/stop 之前都走这条）。
    pub fn scan(&mut self) {
        let scanned = scan_roots(&self.roots);
        let mut next: BTreeMap<String, ExtensionEntry> = BTreeMap::new();
        for (id, mut entry) in scanned {
            // 磁盘信息刷新，运行时状态沿用旧值（否则一次重扫就会把 running 抹成 false，
            // 而进程其实还在跑 —— 界面会显示「已停止」却占着端口）。
            if let Some(old) = self.entries.get(&id) {
                entry.running = old.running;
                entry.ready = old.ready;
                entry.pid = old.pid;
                entry.started_at = old.started_at.clone();
                entry.last_error = old.last_error.clone();
                // ⚠️⚠️ 2026-12-13 修（块 3 分组 A 实测抓到的 bug）：
                //    `actual_port` 也必须沿用！漏了这一行，每次强制重扫（`GET /extensions`、
                //    每次 start/stop 之前都会扫）都会把它清成 None ⇒ `port()` 退回到
                //    清单里的 defaultPort(19390)。于是：
                //      · 实际在 19410 跑，列表却显示 19390
                //      · 健康探测也去打 19390 ⇒ 必然 ready:false
                //      · 停止时按 19390 去等端口释放 ⇒ 永远等不到（占着的是 19410）
                //    这三个症状全都看着像"服务没起来"，而它其实跑得好好的。
                //    测试 `auto_falls_back_to_free_port_when_default_port_is_taken` 抓到的就是它。
                entry.actual_port = old.actual_port;
            }
            next.insert(id, entry);
        }
        // 目录被删掉了、但子进程还在跑：保留条目并标 installed=false，
        // 好让用户能从界面把孤儿进程停掉（顺带告诉用户「扩展本体已卸载」）。
        for (id, old) in self.entries.iter() {
            if old.running && !next.contains_key(id) {
                let mut kept = old.clone();
                kept.installed = false;
                kept.ready = false;
                next.insert(id.clone(), kept);
            }
        }
        self.entries = next;
        self.last_scan_ms = Some(Utc::now().timestamp_millis());
    }

    /// 带 TTL 的刷新，给高频快照用。
    pub fn refresh(&mut self, force: bool) {
        if !force {
            if let Some(ts) = self.last_scan_ms {
                if Utc::now().timestamp_millis() - ts < SCAN_CACHE_TTL_MS {
                    return;
                }
            }
        }
        self.scan();
    }

    pub fn get(&self, id: &str) -> Option<&ExtensionEntry> {
        self.entries.get(id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut ExtensionEntry> {
        self.entries.get_mut(id)
    }

    /// 已安装（清单在盘上）的扩展数量。
    pub fn installed_count(&self) -> usize {
        self.entries.values().filter(|e| e.installed).count()
    }

    pub fn running_count(&self) -> usize {
        self.entries.values().filter(|e| e.running).count()
    }
}

// ---------------------------------------------------------------------------
// 路径规范化
// ---------------------------------------------------------------------------

/// 生成「规范化的绝对路径」。
///
/// ⚠️ Windows 上 `fs::canonicalize` 返回的是 **verbatim 路径** `\\?\D:\...`，
///    直接丢给前端会变成一键复制里最难看的那种字符串，也容易被别的程序当畸形路径。
///    这里把 `\\?\` / `\\?\UNC\` 前缀剥掉，保留 canonicalize 带来的两件好事：
///    绝对化 + 真实大小写 + 盘符大写（`d:` → `D:`）。
///
/// ⚠️ 目标可能还不存在（`workspace/` 是点「启动」时才建的），
///    所以 canonicalize 失败要能优雅退化成「拿 current_dir 拼成绝对路径」，
///    不能返回相对路径（前端拿到相对路径就没法复制粘贴）。
pub fn normalize_abs_path(p: &Path) -> PathBuf {
    let absolute = match std::fs::canonicalize(p) {
        Ok(c) => c,
        Err(_) => {
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                std::env::current_dir()
                    .map(|cwd| cwd.join(p))
                    .unwrap_or_else(|_| p.to_path_buf())
            }
        }
    };
    strip_verbatim_prefix(absolute)
}

#[cfg(windows)]
fn strip_verbatim_prefix(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy().to_string();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        return PathBuf::from(rest.to_string());
    }
    p
}

#[cfg(not(windows))]
fn strip_verbatim_prefix(p: PathBuf) -> PathBuf {
    p
}

// ---------------------------------------------------------------------------
// 可执行文件查找
// ---------------------------------------------------------------------------

/// 按顺序找扩展入口可执行文件：
///   1. `<extDir>/<entry>`（分发形态：整个 extensions 目录被打包进来）
///   2. `<extDir>/<stem>/target/release/<exe>`（开发态 release）
///   3. `<extDir>/<stem>/target/debug/<exe>`（开发态 debug）
///
/// 第 2、3 条的 `<stem>` 由 `entry` 去掉扩展名得到（`console-garden.exe` → `console-garden`），
/// 这样清单里换个名字也不用改代码；对 vr-garden 现有清单来说就是蓝图写的那两条路径。
///
/// 返回的 `Err` 里带上所有找过的路径 —— 报错时说清楚「我找过哪儿」，
/// 比只说「找不到 console-garden.exe」有用得多。
pub fn resolve_entry_exe(dir: &Path, entry: &str) -> Result<PathBuf, String> {
    let entry = entry.trim();
    if entry.is_empty() {
        return Err("清单缺少 entry 字段，不知道该拉起哪个可执行文件".to_string());
    }
    // ⚠️ 2026-12-15 评审 M2：`entry` 来自 extension.json，是不可信输入。
    //    对 workspace 已做防逃逸（禁止 / \ : . 开头），但 `entry` 原先是直接
    //    `dir.join(entry_path)`。若写成绝对路径或含 `..`，Path::join 会指向扩展目录之外
    //    的任意可执行文件并被 spawn_extension 拉起。这里拒绝逃逸，命中候选后再用
    //    normalize_abs_path 校验确实落在扩展目录内。
    let entry_path = Path::new(entry);
    if entry_path.is_absolute() {
        return Err(format!(
            "清单 entry 不能写绝对路径：{entry}（必须是扩展目录内的相对路径）"
        ));
    }
    if entry_path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::RootDir | std::path::Component::Prefix(_)))
    {
        return Err(format!(
            "清单 entry 不能含上级目录跳转（..）或根/盘符前缀：{entry}"
        ));
    }
    let stem = entry_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(entry)
        .to_string();

    let mut candidates: Vec<PathBuf> = vec![dir.join(entry_path)];
    // Windows 上清单若漏写 .exe，补一个同名带后缀的候选（只补一次，不改清单）。
    if cfg!(windows) && !entry.to_ascii_lowercase().ends_with(".exe") {
        candidates.push(dir.join(format!("{entry}.exe")));
    }
    for profile in ["release", "debug"] {
        let exe_name = if cfg!(windows) {
            format!("{stem}.exe")
        } else {
            stem.clone()
        };
        candidates.push(dir.join(&stem).join("target").join(profile).join(exe_name));
    }

    // ⚠️ 2026-12-15 评审 M2：命中候选后还要再核一次真的落在 dir 内。
    //    （前面已拒绝绝对路径/..，这里兜底符号链接或其它路径形态造成的逃逸。）
    let dir_norm = normalize_abs_path(dir);
    for c in &candidates {
        if c.is_file() {
            let c_norm = normalize_abs_path(c);
            if !c_norm.starts_with(&dir_norm) {
                return Err(format!(
                    "扩展入口 {} 不在扩展目录 {} 内，拒绝拉起",
                    c_norm.display(),
                    dir_norm.display()
                ));
            }
            return Ok(c.clone());
        }
    }
    Err(format!(
        "找不到扩展入口可执行文件，已查找：{}",
        candidates
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(" | ")
    ))
}

// ---------------------------------------------------------------------------
// 端口 / 健康探测
// ---------------------------------------------------------------------------

/// 端口上有没有东西在 listen。
///
/// ⚠️ 用「能连上就算占用」而不是去 bind：超级用户身份下 bind 到同端口会失败，
///    但普通用户身份下 bind 也可能成功（SO_REUSEADDR 语义差异），
///    只有 connect 的结果是「对面到底有没有人」的直接答案。
///    这里只对 127.0.0.1 做 150ms 连接尝试，不会真的占用端口。
pub fn is_port_listening(port: u16) -> bool {
    if port == 0 {
        return false;
    }
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(150)).is_ok()
}

/// 扩展端口自动递推的候选区间（**排除 UC 保留段**）。
///
/// ⚠️ 2026-12-13 加（猫猫拍板，块 3 分组 A）。
///
///    **为什么需要递推**：实测 19390 会被 UC 桌面端自己占走 —— 它连控制面 19395 时，
///    系统分配的**本地出站端口**可能落在 19390，而且是常驻连接（20 秒后仍不退）。
///    蓝图 §2「19390 不与现有端口冲突」只考虑了监听端口，漏了出站临时端口。
///    ⇒ 死守 19390 会让「开启花园」随机撞 409，而用户看不出原因。
///
///    **为什么跳过 19391..=19409**：这一段是 UC 自己的服务端口区间的邻域 ——
///    memory 19391、bili 19394、控制面 19395、douyin 19396、DSH 门牌 19397、
///    git 19398。就算当下空着，将来也可能被新服务占上；递推撞进这一段等于
///    给未来埋一个「谁占谁」的悬案。所以从 19410 起跳。
///
///    **为什么只到 19430**：20 个候选，对本机跑一两个扩展足够了；
///    再往后就比较接近系统临时端口区（Windows 默认 49152 起，但 Linux 更早），
///    撞上出站连接的概率上升。找不到就如实报错，不无限递推 ——
///    「悄悄换到第 80 个端口」那种行为没人能排查。
pub const EXT_PORT_FALLBACK_RANGE: std::ops::RangeInclusive<u16> = 19410..=19430;

/// 在候选区间里找第一个**本机空闲**的端口。
///
/// ⚠️ 判据用 connect（`is_port_listening`），不用 bind —— 理由同那个函数。
/// ⚠️ 这里**不回头再看 preferred**：调用方已经确认它被占了才会来问，
///    再判一次既多余又容易让人误会"这个函数会尊重首选值"。
/// ⚠️ 这只是"此刻没人监听"，不保证拿到后再 bind 不冲突（TOCTOU）。
///    但对本场景够用：真正的监听方是随后的 console-garden，它 bind 失败会自己报错，
///    托管器那边会看到「起了但没 ready」并收掉进程，不会假装成功。
pub fn pick_extension_port() -> Option<u16> {
    EXT_PORT_FALLBACK_RANGE
        .into_iter()
        .find(|p| !is_port_listening(*p))
}

/// 探测扩展健康。
///
/// 判据：2xx 即就绪；若响应是 JSON 且 `ok:false` 则判未就绪（沿用本项目
/// `/health` 里 `ok` 是总闸的约定）；非 JSON 的 2xx 也认（扩展可以自定健康页格式）。
pub async fn probe_health(
    client: &reqwest::Client,
    port: u16,
    health_path: &str,
) -> (bool, String) {
    let path = if health_path.starts_with('/') {
        health_path.to_string()
    } else {
        format!("/{health_path}")
    };
    let url = format!("http://127.0.0.1:{port}{path}");
    match client
        .get(&url)
        .timeout(Duration::from_millis(800))
        .send()
        .await
    {
        Ok(resp) => {
            let code = resp.status().as_u16();
            if !(200..300).contains(&code) {
                return (false, format!("HTTP {code}"));
            }
            match resp.json::<Value>().await {
                Ok(v) => {
                    if v.get("ok").and_then(|x| x.as_bool()) == Some(false) {
                        (false, "健康检查返回 ok:false".to_string())
                    } else {
                        (true, String::new())
                    }
                }
                Err(_) => (true, String::new()),
            }
        }
        Err(e) => (false, e.to_string()),
    }
}

// ---------------------------------------------------------------------------
// 外部只读查询（端口 → PID → exe 路径 / 防火墙规则）
// ---------------------------------------------------------------------------

/// 单次外部命令查询的超时。
///
/// ⚠️ 这是**只读查询**的超时，不是"操作"的超时：超时的处理一律是
///    「当作查不到」，绝不留任何副作用。宁可查不出来退化成旧行为，
///    也不能因为一次慢查询把启动流程卡死在半路。
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(2);

/// 跑一个命令、把 stdout 收回来（带超时）。
///
/// ⚠️⚠️ 这里**不能**用 `Command::output()`，也不能自己 `try_wait` 轮询后
///    再 `wait_with_output()`。两个坑都是实测出来的：
///
///   1. `output()` 没有超时 —— `netsh` / `powershell` 在某些机器上会挂很久
///      （防火墙有海量规则时尤其明显），而这是个 HTTP 请求路径里的同步调用，
///      卡住就是把 `/extensions` 一起卡住。
///   2. **管道缓冲会死锁**：`netsh ... show rule name=all dir=in verbose`
///      在不同机器上实测 8600+ 行（≈800KB），远超管道缓冲（Windows 64KB）。
///      子进程写满缓冲就阻塞在 write 上，父进程却在等它退出 ⇒ 双方互等，
///      只能等超时，而且超时那一刻输出还没读，等于白跑一趟。
///      ⇒ 必须**另起一个线程专门读 stdout**，父线程只管计时。
///
/// 超时 / 拉不起来 / 读不出来一律返回 `None`（调用方按「查不到」处理）。
fn run_capture(program: &str, args: &[&str], timeout: Duration) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};

    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        // stderr 一律丢弃：这些查询的报错文本对我们没用，混进 stdout 反而污染解析。
        .stderr(Stdio::null());
    // 与 `kill_tree_by_pid` 同一条理由：supervisor 是 console 子系统编的，
    // 每查一次就闪一个黑窗口，用户会以为中病毒了。
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().ok()?;
    let stdout = child.stdout.take()?;
    const MAX_CAPTURE_BYTES: u64 = 2 * 1024 * 1024;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut s = stdout.take(MAX_CAPTURE_BYTES);
        let _ = s.read_to_end(&mut buf);
        buf
    });

    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    // 读线程会因为写端关闭而退出，join 一下别让它悬着。
                    let _ = reader.join();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = reader.join();
                return None;
            }
        }
    }
    let bytes = reader.join().ok()?;
    // ⚠️ 用 lossy 而不是 `from_utf8().ok()?`：路径里出现非 UTF-8 字节时
    //    整条查询就废掉太亏。解错的路径自然对不上预期路径 ⇒ 后面的判据会
    //    「不杀」，是安全方向。
    Some(String::from_utf8_lossy(&bytes).to_string())
}

/// 端口上的监听进程：`pid` 与它的 exe 路径，查不到就是 `None`。
#[derive(Debug, Clone, Default)]
pub struct PortListener {
    pub pid: Option<u32>,
    pub exe: Option<PathBuf>,
}

/// 从 `netstat -ano -p TCP` 的输出里解析出监听指定端口的 PID。
///
/// ⚠️ 为什么不用 `GetExtendedTcpTable`：那要走 IPHLPAPI 的 FFI + 手写结构体布局，
///    一旦 MIB_TCPROW 的字段对齐猜错就是读到垃圾 PID —— 而我们拿到 PID 是要
///    **杀进程**的，猜错 = 杀错人。netstat 的列格式（协议/本地地址/外部地址/状态/PID）
///    十几年没变过，反而更可靠。
///
/// ⚠️ 解析只按**空白切割 + 取最后一列**当 PID，不看列宽、不数前导空格。
///    原来那种按字符偏移切列的做法，换个 Windows 版本/换个地址长度（`[::]` vs `0.0.0.0`）
///    就整体错位。也绝不解析表头文字（中文系统表头是「活动连接」）。
pub fn listener_pid_from_netstat(text: &str, port: u16) -> Option<u32> {
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        // 协议 本地地址 外部地址 状态 PID —— 固定 5 列，少一列就是表头/垃圾行。
        if cols.len() < 5 || !cols[0].eq_ignore_ascii_case("TCP") {
            continue;
        }
        // ⚠️ 状态那一列在中文 Windows 上仍是 `LISTENING`（netstat 的状态串不本地化），
        //    但真本地化过就会变成「侦听」。用前缀匹配两种都能覆盖。
        if !cols[3].to_ascii_uppercase().starts_with("LISTEN") && !cols[3].starts_with("侦听") {
            continue;
        }
        // 本地地址形如 `0.0.0.0:19390` / `[::]:19390` —— 用 rsplit 取最后一段当端口，
        // 不要按位置切（IPv6 带方括号，位置不固定）。
        let local_port = cols[1]
            .rsplit(':')
            .next()
            .and_then(|p| p.parse::<u16>().ok());
        if local_port != Some(port) {
            continue;
        }
        // 同一个端口理论上只会有一个 LISTENING；取第一条即可。
        if let Ok(pid) = cols[cols.len() - 1].parse::<u32>() {
            return Some(pid);
        }
    }
    None
}

/// 查 PID 对应的可执行文件绝对路径。
///
/// ⚠️ 走 `powershell` 而不是 P/Invoke：`QueryFullProcessImageNameW` 要多一个
///    windows-sys 依赖，而本 crate 现在的依赖表里一个 Windows API crate 都没有，
///    为一次只读查询引一整套 FFI 不划算。
///
/// ⚠️ 输出编码必须显式设 UTF-8。不设的话中文 Windows 上 powershell 按 GBK 输出，
///    用户目录含中文（`C:\Users\张三\...`）时路径会解成乱码 ⇒ 和预期路径永远对不上
///    ⇒ 孤儿永远清不掉。这个方向虽然"安全"（不会误杀），但等于功能静默失效。
///
/// ⚠️ 查不到 / 超时 / 没权限一律 `None`，调用方按「不杀」处理。
pub fn process_exe_path(pid: u32) -> Option<PathBuf> {
    if pid == 0 {
        return None;
    }
    // 把编码设置和取值放在同一条 -Command 里：分两次执行会开两个 powershell，
    // 而编码设置是**那个进程**的状态，没法跨进程继承。
    let script = format!(
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8; (Get-Process -Id {pid} -ErrorAction SilentlyContinue).Path"
    );
    let out = run_capture(
        "powershell",
        &["-NoProfile", "-NonInteractive", "-Command", &script],
        QUERY_TIMEOUT,
    )?;
    let path = out.trim();
    if path.is_empty() {
        return None;
    }
    Some(PathBuf::from(path))
}

/// 查「谁在监听这个端口」。
///
/// 两步：netstat 拿 PID → 拿 PID 查 exe。任何一步失败都只是让结论变弱
/// （`exe` 为 `None`），绝不猜测。
pub fn inspect_port_listener(port: u16) -> PortListener {
    if port == 0 {
        return PortListener::default();
    }
    let Some(text) = run_capture("netstat", &["-ano", "-p", "TCP"], QUERY_TIMEOUT) else {
        return PortListener::default();
    };
    let Some(pid) = listener_pid_from_netstat(&text, port) else {
        return PortListener::default();
    };
    PortListener {
        pid: Some(pid),
        exe: process_exe_path(pid),
    }
}

/// **孤儿判据**（纯函数，不碰系统）。
///
/// 只有三件事同时成立才认定为「本扩展上一次遗留的进程」：
///   1. 端口上确实有监听者，且拿到了 PID；
///   2. 这个 PID 不在我们手上的 `owned_pids` 里 —— 有句柄的是本代拉起的进程，
///      它正在被托管，**绝不能**当孤儿杀（杀它等于把用户刚启动的实例干掉）；
///   3. 监听者的 exe 绝对路径 == 预期 entry exe 的绝对路径（规范化后比较）。
///
/// ⚠️ 查不到 exe 路径 ⇒ 返回 false。这是本条需求唯一能接受的方向：
///    宁可清不掉孤儿（会退化成自动递推端口，行为与改动前一致），
///    也绝不能凭「端口号差不多」去杀一个来路不明的进程 ——
///    那个 PID 可能是用户自己的调试进程、可能是别的软件。
///
/// ⚠️ 路径比较走 `normalize_path_for_compare`：Windows 上大小写不敏感、
///    `\` 与 `/` 等价、且 netsh/powershell 回来的路径大小写常与磁盘不一致。
pub fn orphan_is_ours(
    listener_pid: Option<u32>,
    listener_exe: Option<&Path>,
    expected_exe: &Path,
    owned_pids: &[u32],
) -> bool {
    let Some(pid) = listener_pid else {
        return false;
    };
    if owned_pids.contains(&pid) {
        return false;
    }
    let Some(got) = listener_exe else {
        return false;
    };
    let got = normalize_path_for_compare(&got.to_string_lossy());
    let want = normalize_path_for_compare(&expected_exe.to_string_lossy());
    !got.is_empty() && got == want
}

// ---------------------------------------------------------------------------
// 防火墙：只读检测专用网络入站放行
// ---------------------------------------------------------------------------

/// 防火墙规则查询结果缓存 TTL。
///
/// 与 `SCAN_CACHE_TTL_MS` 同一个思路：`GET /extensions` 会被界面反复拉，
/// 而一次全量查询实测要 0.5 秒上下（规则多的机器更慢）。1 秒足够让
/// 「刚加完规则刷新一下就能看到」成立，又不会把 CPU 烧在重复查询上。
pub const FIREWALL_CACHE_TTL_MS: i64 = 1_000;

/// 一条入站防火墙规则里我们关心的几个字段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirewallRule {
    pub name: String,
    pub enabled: bool,
    pub inbound: bool,
    pub private_profile: bool,
    pub allow: bool,
    pub program: Option<String>,
}

/// `netsh` 输出的「标签: 值」切分。
///
/// ⚠️ 必须按**第一个冒号**切，不能用 `rsplit_once`：`Program` 的值是
///    Windows 绝对路径（`C:\...`），本身带冒号，从右边切会把标签切碎。
///
/// ⚠️ 中文 Windows 上 `netsh` 的标签会变成本地化的，值也变（`Yes` → `是`）。
///    而且全角冒号「：」也出现过。这里两种冒号都认，标签/值的比对见
///    `parse_firewall_rules` —— **不认中文就等于中文机器上永远检测不到**。
fn split_firewall_label(line: &str) -> Option<(&str, &str)> {
    let (idx, ch) = line.char_indices().find(|(_, c)| *c == ':' || *c == '：')?;
    let label = line[..idx].trim();
    if label.is_empty() {
        return None;
    }
    Some((label, line[idx + ch.len_utf8()..].trim()))
}

fn label_is(key: &str, english: &str, chinese: &[&str]) -> bool {
    key == english || chinese.contains(&key)
}

fn value_is_yes(value: &str) -> bool {
    value.eq_ignore_ascii_case("yes") || value == "是" || value == "啟用" || value == "启用"
}

fn value_is_in(value: &str) -> bool {
    value.eq_ignore_ascii_case("in") || value.starts_with('入')
}

fn value_is_allow(value: &str) -> bool {
    value.eq_ignore_ascii_case("allow")
        || value.contains("允许")
        || value.contains("允許")
        || value.contains("是")
}

fn value_has_private(value: &str) -> bool {
    value.to_ascii_lowercase().contains("private")
        || value.contains("专用")
        || value.contains("專用")
}

/// 解析 `netsh advfirewall firewall show rule name=all dir=in verbose` 的输出。
///
/// ⚠️ 一定要带 `verbose`：不带的话 `Program` 字段**根本不输出**
///    （2026-12-14 实测，同一台机器不 verbose 时全文没有一处 `Program:`），
///    于是"按程序找规则"这件事永远返回空集 —— 表现为"防火墙明明放行了却报未放行"。
pub fn parse_firewall_rules(text: &str) -> Vec<FirewallRule> {
    let mut out: Vec<FirewallRule> = Vec::new();
    let mut cur: Option<FirewallRule> = None;
    for line in text.lines() {
        let Some((label, value)) = split_firewall_label(line) else {
            continue;
        };
        let key = label.to_ascii_lowercase();
        if label_is(&key, "rule name", &["规则名称", "規則名稱", "规则名"]) {
            if let Some(rule) = cur.take() {
                out.push(rule);
            }
            cur = Some(FirewallRule {
                name: value.to_string(),
                enabled: false,
                inbound: false,
                private_profile: false,
                allow: false,
                program: None,
            });
            continue;
        }
        let Some(rule) = cur.as_mut() else {
            continue;
        };
        if label_is(&key, "enabled", &["已启用", "已啟用", "启用", "啟用"]) {
            rule.enabled = value_is_yes(value);
        } else if label_is(&key, "direction", &["方向"]) {
            rule.inbound = value_is_in(value);
        } else if label_is(&key, "profiles", &["配置文件", "設定檔", "配置文件类型"]) {
            rule.private_profile = value_has_private(value);
        } else if label_is(&key, "action", &["操作", "動作"]) {
            rule.allow = value_is_allow(value);
        } else if label_is(&key, "program", &["程序", "程式"]) {
            rule.program = Some(value.to_string());
        }
    }
    if let Some(rule) = cur {
        out.push(rule);
    }
    out
}

/// 防火墙检测结果缓存。键是同一次查询的整份规则表 —— 因为一次 `netsh`
/// 查询就能回答所有扩展的问题，按扩展缓存会让 N 个扩展跑 N 次 netsh。
static FIREWALL_RULES_CACHE: std::sync::Mutex<Option<(i64, Option<Vec<FirewallRule>>)>> =
    std::sync::Mutex::new(None);

/// 取规则表（带 1 秒 TTL）。`None` ⇒ 查询没跑成功（不是"没有规则"）。
fn firewall_rules_cached() -> Option<Vec<FirewallRule>> {
    let now = Utc::now().timestamp_millis();
    if let Ok(g) = FIREWALL_RULES_CACHE.lock() {
        if let Some((ts, cached)) = g.as_ref() {
            if now - *ts < FIREWALL_CACHE_TTL_MS {
                return cached.clone();
            }
        }
    }
    let fresh = run_capture(
        "netsh",
        &[
            "advfirewall",
            "firewall",
            "show",
            "rule",
            "name=all",
            "dir=in",
            "verbose",
        ],
        QUERY_TIMEOUT,
    )
    .map(|t| parse_firewall_rules(&t));
    if let Ok(mut g) = FIREWALL_RULES_CACHE.lock() {
        *g = Some((now, fresh.clone()));
    }
    fresh
}

/// 一个扩展的防火墙检测结论。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FirewallStatus {
    /// 查询是否真的跑成功。跑不动就是 `false` —— **绝不假装查过**
    /// （假装查过会变成"系统说没放行，其实是我们没查"，比不知道更误导）。
    pub checked: bool,
    /// 有没有「已启用 + 入站 + 含 Private + Allow + 程序路径 == 本扩展 exe」的规则。
    pub allowed: bool,
    pub program: String,
    pub hint: String,
}

/// 生成给用户看的提示文本。
///
/// ⚠️⚠️ 这里生成的只是**一行命令文本**，给人看、让人自己决定跑不跑。
///    本程序**绝不执行它**：改防火墙要提权，而 supervisor 是普通用户身份跑的
///    常驻进程，"悄悄提权改系统配置"这种事绝不该由一个后台服务做主。
pub fn firewall_hint(program: Option<&Path>, allowed: bool, checked: bool) -> String {
    if allowed {
        return "已检测到专用网络入站放行规则".to_string();
    }
    let Some(program) = program else {
        return "找不到扩展入口可执行文件，无法检测防火墙放行规则".to_string();
    };
    let exe = normalize_abs_path(program).to_string_lossy().to_string();
    let cmd = format!(
        "netsh advfirewall firewall add rule name=\"UC VR Garden\" dir=in action=allow program=\"{exe}\" enable=yes profile=private"
    );
    if checked {
        format!("未检测到专用网络入站放行。若需被局域网访问，请自行执行（本程序不会执行）：{cmd}")
    } else {
        // 查询没跑成功也要给命令文本：用户凭这一行就能自己补上，
        // 比只回一句「查不了」有用。
        format!("防火墙规则查询未成功（netsh 超时或不可用）。若需被局域网访问，请自行执行（本程序不会执行）：{cmd}")
    }
}

/// 批量算多个程序的防火墙状态，键是 `normalize_path_for_compare(program)`。
///
/// 返回 `(查询是否成功, 各程序的结论)`。
/// ⚠️ 两个值分开给：程序列表为空时（比如 exe 还没编译出来）仍然要能如实回答
///    「检查跑过了但没东西可判」还是「检查没跑成」，否则界面上 `checked` 会撒谎。
///
/// ⚠️ 同步阻塞函数（要跑 netsh），调用方必须用 `spawn_blocking` 包起来，
///    否则卡住的是 tokio worker。
pub fn firewall_statuses(programs: &[PathBuf]) -> (bool, BTreeMap<String, FirewallStatus>) {
    let rules = firewall_rules_cached();
    let checked = rules.is_some();
    let mut out = BTreeMap::new();
    for program in programs {
        let normalized = normalize_abs_path(program);
        let key = normalize_path_for_compare(&normalized.to_string_lossy());
        // 判据严格按需求：Enabled + 入站 + 含 Private + Allow + Program 路径相等。
        // 少任何一条都不算放行 —— 例如「任何程序、端口覆盖」那种宽规则不算，
        // 因为用户关心的是"我这个 exe 放行了没有"。
        let allowed = rules
            .as_ref()
            .map(|rules| {
                rules.iter().any(|r| {
                    r.enabled
                        && r.inbound
                        && r.private_profile
                        && r.allow
                        && r.program
                            .as_deref()
                            .map(|p| normalize_path_for_compare(p) == key)
                            .unwrap_or(false)
                })
            })
            .unwrap_or(false);
        out.insert(
            key,
            FirewallStatus {
                checked,
                allowed,
                program: normalized.to_string_lossy().to_string(),
                hint: firewall_hint(Some(&normalized), allowed, checked),
            },
        );
    }
    (checked, out)
}

// ---------------------------------------------------------------------------
// 局域网候选地址 / 开关
// ---------------------------------------------------------------------------

/// 本机局域网候选 IP。
///
/// ⚠️ 用 UDP socket trick 而不是枚举网卡：枚举网卡要么引 `if-addrs` 这类 crate
///    （本 crate 依赖表刻意保持精简），要么手写 `GetAdaptersAddresses` 的 FFI。
///    trick 的语义是「操作系统决定从哪个本地地址出网」，那正是"局域网里别人
///    该用哪个地址连我"的答案，比枚举再挑还准。
///
/// ⚠️ `connect` 到 8.8.8.8:80 **不会真的发包**（UDP connect 只设对端、不握手），
///    所以没网也不会卡住，只是会**失败**。失败返回 `None`，不 panic。
///
/// ⚠️ 回环 / `0.0.0.0` / APIPA（169.254.x.x）都不算候选：
///    · 回环是"本机自己"，给前端显示 `127.0.0.1:19390` 毫无意义；
///    · APIPA 是 DHCP 拿不到地址时的自分配段，那个地址在局域网里根本不可达。
pub fn local_lan_ip() -> Option<std::net::IpAddr> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    let ip = sock.local_addr().ok()?.ip();
    if ip.is_loopback() || ip.is_unspecified() {
        return None;
    }
    if let std::net::IpAddr::V4(v4) = ip {
        let o = v4.octets();
        if o[0] == 169 && o[1] == 254 {
            return None;
        }
    }
    Some(ip)
}

/// 局域网候选地址 `<ip>:<port>`。取不到 IP 就是 `None`（不是错误）。
pub fn lan_address(port: u16) -> Option<String> {
    let ip = local_lan_ip()?;
    Some(match ip {
        std::net::IpAddr::V6(v6) => format!("[{v6}]:{port}"),
        std::net::IpAddr::V4(v4) => format!("{v4}:{port}"),
    })
}

/// 开关文件名（扩展数据目录下，前端自己写）。
pub const EXT_SWITCHES_FILE: &str = "switches.json";
/// 局域网开关的清单键名。
pub const LAN_ENABLED_KEY: &str = "lanEnabled";

/// 读扩展数据目录下 `switches.json` 的 `lanEnabled`。
///
/// ⚠️ 文件不存在 / 不是 JSON / 类型不对一律按 `false`（回环），**不报错**：
///    这个文件是前端「设置页」的可选产物，绝大多数用户根本没开过局域网，
///    没有它才是常态。为了一个可选开关让启动流程报错是本末倒置。
///
/// ⚠️ 只读 `<data>/switches.json`，不在扫描阶段建目录 ——
///    与「扫描绝不产生副作用」那条铁律一致。
pub fn read_lan_enabled(dirs: &ExtensionDirs) -> bool {
    read_lan_effective_from_dir(&dirs.data)
}

/// 从 `<data_dir>/switches.json` 判「实际是否允许局域网监听」（2026-12-16）。
///
/// ⚠️ 任务 3.2：**未开 VR 模式（`vrMode != true`）时保持不对外开放局域网端口**——
///    即使 `lanEnabled=true`，也只注入 `127.0.0.1`。开关文件里带 `vrMode: false`
///    也必须照此；`vrMode: true` 时才看 `lanEnabled`。缺文件/坏文件/类型不对 ⇒ false。
///
/// 消费点：[`spawn_extension`] 的 `GARDEN_LISTEN_HOST` 注入，以及 `/extensions`、
/// `/status` 的 `lanEnabled` 回显（回显 = 实际是否会开放局域网）。
pub fn read_lan_effective_from_dir(data: &Path) -> bool {
    let path = data.join(EXT_SWITCHES_FILE);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    let lan = value
        .get(LAN_ENABLED_KEY)
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let vr_mode = value
        .get("vrMode")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    lan && vr_mode
}

// ---------------------------------------------------------------------------
// 拉起 / 终止
// ---------------------------------------------------------------------------

/// 拉起扩展子进程并注入环境变量。
///
/// ⚠️ 环境变量**全部显式钉死**：`Command::env()` 只追加/覆盖，不清除父进程同名变量。
///    这正是 2026-12-06 记忆库那次事故的同款坑（父环境残留 `MEM3_DATA_DIR`，
///    记忆库整个写到旧目录，日志还照报 ready）。对扩展同理：残留一个 `GARDEN_PORT`
///    或 `GARDEN_DATA_DIR`，garden 就会绑到别的端口/写到别的目录，
///    而 supervisor 还在 19390 上等它就绪，用户只看到「启动超时」。
///
/// `lan_enabled` 来自扩展数据目录下 `switches.json` 的 `lanEnabled`
/// （见 `read_lan_enabled`）：true ⇒ 监听 `0.0.0.0`（让局域网能连），
/// false ⇒ 只听 `127.0.0.1`。
///
/// ⚠️ **两种值都显式注入**，不能"只在开启时注入"：父环境里若残留一个
///    `GARDEN_LISTEN_HOST=0.0.0.0`（用户上次手动开过），只注入 true 的情况就
///    会让"关掉局域网"这件事静默失效 —— 与上一条注释同一个坑。
pub fn spawn_extension(
    exe: &Path,
    dirs: &ExtensionDirs,
    port: u16,
    console_data_root: &Path,
    internal_token: &str,
    lan_enabled: bool,
) -> io::Result<tokio::process::Child> {
    use std::process::Stdio;
    let mut cmd = tokio::process::Command::new(exe);

    // ⚠️ 与 `start_service` 同一条理由（2026-12-07 老大实撞桌面冒黑窗口）：
    //    supervisor 是 console 子系统编的，子进程默认各分配一个控制台窗口。
    //    注：`tokio::process::Command` 在 Windows 上自带 `creation_flags` 方法，
    //    不需要 `std::os::windows::process::CommandExt`（那是 `std::process::Command` 的）。
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    // 工作目录跟着可执行文件走（开发态就是 target/release）。
    // 所有真实路径都通过下面的环境变量给，cwd 只是兜底。
    cmd.current_dir(
        exe.parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| dirs.ext_dir.clone()),
    );

    cmd.env("GARDEN_PORT", port.to_string())
        .env("GARDEN_DATA_DIR", &dirs.data)
        .env("GARDEN_WORKSPACE_DIR", &dirs.workspace)
        .env("GARDEN_MODELS_DIR", &dirs.models)
        .env("GARDEN_WORKERS_DIR", &dirs.workers)
        // 监听地址由 switches.json 的 lanEnabled 决定（见 `read_lan_enabled`）。
        // 默认只回环：局域网放行是个需要用户明确打开的决定（还要配防火墙规则），
        // 不能因为"扩展装上了"就默认对局域网敞开。
        .env(
            "GARDEN_LISTEN_HOST",
            if lan_enabled { "0.0.0.0" } else { "127.0.0.1" },
        )
        // console-shared 靠 CONSOLE_DATA_ROOT 找 `bindings.json` / `control/internal.token`，
        // garden 若要用统一控制台的凭据就得拿到同一个根。
        .env("CONSOLE_DATA_ROOT", console_data_root)
        .env("CONSOLE_INTERNAL_TOKEN", internal_token);

    // ⚠️ 标准输出/错误一律丢弃。不读管道的话，子进程写满管道缓冲会**卡死**；
    //    而为了收日志去起读线程，又会把「托管」变成「日志中转」，超出这轮范围。
    //    garden 自己应该把日志写进 `<extDir>/data`。
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // 显式写出来：进程生命周期由 stop 接口管理，不靠 drop 时隐式杀。
    cmd.kill_on_drop(false);

    cmd.spawn()
}

/// 杀掉一棵进程树。
///
/// ⚠️ 比 `kill_by_pid` 多一个 `/T`：garden 会再拉 worker 子进程
///    （蓝图里 `workers/` 就是干这个的）。只杀父进程会留下一堆孤儿 worker
///    继续占着端口和显存，下次启动直接「端口被占用」。
///    没有 `/T` 时（非 Windows）退化成杀单个进程，与 `kill_by_pid` 一致。
pub fn kill_tree_by_pid(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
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

/// 等端口彻底释放（停止之后要确认「19390 真的没人听了」）。
/// 返回是否在期限内释放。
pub async fn wait_port_released(port: u16, deadline: Duration) -> bool {
    if port == 0 {
        return true;
    }
    let start = std::time::Instant::now();
    loop {
        if !is_port_listening(port) {
            return true;
        }
        if start.elapsed() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// 契约清单：字段名一个字都不许改（改了就读不到）。
    const CONTRACT_JSON: &str = r#"{
        "id": "vr-garden",
        "name": "《共在之境》VR 花园",
        "version": "0.1.0",
        "description": "可选扩展",
        "entry": "console-garden.exe",
        "defaultPort": 19390,
        "healthPath": "/healthz",
        "workspaceRel": "workspace",
        "dataRel": "data",
        "modelsRel": "models",
        "workersRel": "workers",
        "enabled": false,
        "autostart": false
    }"#;

    #[test]
    fn manifest_reads_camel_case_contract() {
        let m: ExtensionManifest = serde_json::from_str(CONTRACT_JSON).unwrap();
        assert_eq!(m.id, "vr-garden");
        assert_eq!(m.entry, "console-garden.exe");
        assert_eq!(m.port(), 19390);
        assert_eq!(m.health_path(), "/healthz");
        let dirs = m.dirs(Path::new("D:\\uc\\extensions\\vr-garden"));
        assert_eq!(
            dirs.workspace,
            Path::new("D:\\uc\\extensions\\vr-garden").join("workspace")
        );
        assert_eq!(
            dirs.data,
            Path::new("D:\\uc\\extensions\\vr-garden").join("data")
        );
        assert_eq!(
            dirs.models,
            Path::new("D:\\uc\\extensions\\vr-garden").join("models")
        );
        assert_eq!(
            dirs.workers,
            Path::new("D:\\uc\\extensions\\vr-garden").join("workers")
        );
    }

    #[test]
    fn manifest_defaults_when_fields_missing() {
        // 第三方清单少写字段不该「装不上」。
        let m: ExtensionManifest = serde_json::from_str(r#"{"id":"mini"}"#).unwrap();
        assert_eq!(m.port(), DEFAULT_EXT_PORT);
        assert_eq!(m.health_path(), DEFAULT_HEALTH_PATH);
        assert!(m.entry.is_empty());
        let dirs = m.dirs(Path::new("/x/mini"));
        assert_eq!(dirs.workspace, Path::new("/x/mini/workspace"));
        assert_eq!(dirs.data, Path::new("/x/mini/data"));
    }

    #[test]
    fn safe_rel_rejects_escape_attempts() {
        assert_eq!(safe_rel(Some("workspace"), "data"), "workspace");
        assert_eq!(safe_rel(Some("  "), "data"), "data");
        assert_eq!(safe_rel(None, "data"), "data");
        // 绝对路径 / 上级穿越 / 多级路径一律回落
        assert_eq!(safe_rel(Some("../../Windows"), "data"), "data");
        assert_eq!(safe_rel(Some("C:\\Windows"), "data"), "data");
        assert_eq!(safe_rel(Some("a\\b"), "data"), "data");
        assert_eq!(safe_rel(Some(".hidden"), "data"), "data");
    }

    #[test]
    fn entry_exe_search_order_is_dist_then_release_then_debug() {
        let tmp = TempDir::new().unwrap();
        let ext = tmp.path().join("vr-garden");
        std::fs::create_dir_all(&ext).unwrap();
        let entry = if cfg!(windows) {
            "console-garden.exe"
        } else {
            "console-garden"
        };

        // 都没有 ⇒ Err 且报出找过的路径
        let err = resolve_entry_exe(&ext, entry).unwrap_err();
        assert!(
            err.contains("entry") || err.contains("可执行文件"),
            "err={err}"
        );

        // debug 最弱
        let debug = ext.join("console-garden").join("target").join("debug");
        std::fs::create_dir_all(&debug).unwrap();
        std::fs::write(debug.join(entry), b"x").unwrap();
        assert_eq!(resolve_entry_exe(&ext, entry).unwrap(), debug.join(entry));

        // release 压过 debug
        let release = ext.join("console-garden").join("target").join("release");
        std::fs::create_dir_all(&release).unwrap();
        std::fs::write(release.join(entry), b"x").unwrap();
        assert_eq!(resolve_entry_exe(&ext, entry).unwrap(), release.join(entry));

        // 分发形态（扩展根下的 entry）压过一切
        std::fs::write(ext.join(entry), b"x").unwrap();
        assert_eq!(resolve_entry_exe(&ext, entry).unwrap(), ext.join(entry));
    }

    /// **M2（2026-12-15 评审）**：`entry` 是不可信输入，不得用绝对路径或 `..` 逃出扩展目录。
    ///
    /// 旧实现直接 `dir.join(entry_path)`：写 `..\\..\\Windows\\System32\\calc.exe`
    /// 或绝对路径就会指向目录外任意可执行文件并被 spawn。改回旧实现本测试必红。
    #[test]
    fn resolve_entry_exe_rejects_escape_attempts() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("extensions");
        let ext = root.join("vr-garden");
        std::fs::create_dir_all(&ext).unwrap();

        // 在扩展目录之外真放一个「可执行文件」，证明逃逸路径确实存在
        let outside = tmp.path().join("evil.exe");
        std::fs::write(&outside, b"x").unwrap();

        let win_esc = if cfg!(windows) {
            "..\\..\\evil.exe"
        } else {
            "../../evil.exe"
        };
        for bad in [
            win_esc,
            "../../evil.exe",
            "..\\evil.exe",
            &outside.to_string_lossy().to_string() as &str,
        ] {
            let err = resolve_entry_exe(&ext, bad)
                .expect_err(&format!("entry={bad:?} 是逃逸路径，必须被拒绝"));
            assert!(
                err.contains("entry") || err.contains("扩展目录") || err.contains("绝对路径"),
                "报错要能看懂：{err}"
            );
        }

        // 正例：目录内正常的相对 entry 仍能找到（不能把合法路径也拦了）
        let good = if cfg!(windows) {
            "console-garden.exe"
        } else {
            "console-garden"
        };
        std::fs::write(ext.join(good), b"x").unwrap();
        assert_eq!(resolve_entry_exe(&ext, good).unwrap(), ext.join(good));

        // 带子目录但不出界的相对 entry 仍允许
        let sub = ext.join("bin");
        std::fs::create_dir_all(&sub).unwrap();
        let sub_exe = if cfg!(windows) { "tool.exe" } else { "tool" };
        std::fs::write(sub.join(sub_exe), b"x").unwrap();
        let sub_rel = if cfg!(windows) { "bin\\tool.exe" } else { "bin/tool.exe" };
        assert_eq!(resolve_entry_exe(&ext, sub_rel).unwrap(), sub.join(sub_exe));
    }

    #[test]
    fn scan_registers_installed_but_never_running() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("extensions");
        let ext = root.join("vr-garden");
        std::fs::create_dir_all(&ext).unwrap();
        std::fs::write(ext.join(EXT_MANIFEST_FILE), CONTRACT_JSON).unwrap();

        let reg = ExtensionRegistry::new(vec![root.clone()]);
        assert_eq!(reg.entries.len(), 1);
        let e = reg.get("vr-garden").unwrap();
        assert!(e.installed, "扫到清单就是已安装");
        assert!(!e.running, "扫描阶段绝不拉起进程");
        assert_eq!(e.pid, None);
        assert!(e.last_error.is_empty());
        assert_eq!(reg.installed_count(), 1);
        assert_eq!(reg.running_count(), 0);
        // 扫描不该顺手建目录（那是 start 的职责）
        assert!(!ext.join("workspace").exists());
        assert!(!ext.join("data").exists());
    }

    #[test]
    fn scan_ignores_autostart_true() {
        // ⚠️ 核心断言：清单写 autostart=true 也不许自动拉起。
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("extensions");
        let ext = root.join("vr-garden");
        std::fs::create_dir_all(&ext).unwrap();
        let json = CONTRACT_JSON.replace("\"autostart\": false", "\"autostart\": true");
        std::fs::write(ext.join(EXT_MANIFEST_FILE), json).unwrap();

        let reg = ExtensionRegistry::new(vec![root]);
        let e = reg.get("vr-garden").unwrap();
        assert!(e.manifest.autostart, "字段照样能读出来");
        assert!(!e.running, "但绝不允许因此自动启动");
        assert_eq!(e.pid, None);
    }

    #[test]
    fn scan_without_extensions_dir_is_empty_and_quiet() {
        let tmp = TempDir::new().unwrap();
        // 目录压根不存在
        let reg = ExtensionRegistry::new(vec![tmp.path().join("nope").join("extensions")]);
        assert!(reg.entries.is_empty());
        // 目录存在但里面没有 extension.json
        let root = tmp.path().join("extensions");
        std::fs::create_dir_all(root.join("not-an-extension")).unwrap();
        std::fs::write(root.join("README.txt"), b"hi").unwrap();
        let reg = ExtensionRegistry::new(vec![root]);
        assert!(reg.entries.is_empty());
    }

    #[test]
    fn scan_skips_broken_manifest_but_keeps_others() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("extensions");
        let bad = root.join("bad");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(bad.join(EXT_MANIFEST_FILE), b"{ not json").unwrap();
        let good = root.join("vr-garden");
        std::fs::create_dir_all(&good).unwrap();
        std::fs::write(good.join(EXT_MANIFEST_FILE), CONTRACT_JSON).unwrap();

        let reg = ExtensionRegistry::new(vec![root]);
        assert_eq!(reg.entries.len(), 1);
        assert!(reg.get("vr-garden").is_some());
    }

    #[test]
    fn scan_falls_back_to_dir_name_when_id_missing() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("extensions");
        let ext = root.join("hello-ext");
        std::fs::create_dir_all(&ext).unwrap();
        std::fs::write(ext.join(EXT_MANIFEST_FILE), r#"{"name":"Hello"}"#).unwrap();
        let reg = ExtensionRegistry::new(vec![root]);
        assert!(reg.get("hello-ext").is_some());
    }

    #[test]
    fn rescan_keeps_running_state() {
        // 重扫不能把 running 抹成 false（否则界面显示已停止、端口却还占着）
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("extensions");
        let ext = root.join("vr-garden");
        std::fs::create_dir_all(&ext).unwrap();
        std::fs::write(ext.join(EXT_MANIFEST_FILE), CONTRACT_JSON).unwrap();
        let mut reg = ExtensionRegistry::new(vec![root]);
        reg.get_mut("vr-garden")
            .unwrap()
            .mark_running(Some(4242), 19390);
        reg.scan();
        let e = reg.get("vr-garden").unwrap();
        assert!(e.running);
        assert_eq!(e.pid, Some(4242));
        // 重扫也不能把"实际端口"抹掉（否则列表会退回显示 19390 而实际在 19410）
        assert_eq!(e.port(), 19390);
    }

    #[test]
    fn rescan_keeps_orphan_entry_when_dir_deleted_while_running() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("extensions");
        let ext = root.join("vr-garden");
        std::fs::create_dir_all(&ext).unwrap();
        std::fs::write(ext.join(EXT_MANIFEST_FILE), CONTRACT_JSON).unwrap();
        let mut reg = ExtensionRegistry::new(vec![root]);
        reg.get_mut("vr-garden")
            .unwrap()
            .mark_running(Some(4242), 19410);
        std::fs::remove_dir_all(&ext).unwrap();
        reg.scan();
        let e = reg
            .get("vr-garden")
            .expect("孤儿进程条目要留着，否则停不掉");
        assert!(!e.installed);
        assert!(e.running);
    }

    #[test]
    fn workspace_path_is_normalized_absolute() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("extensions");
        let ext = root.join("vr-garden");
        std::fs::create_dir_all(&ext).unwrap();
        std::fs::write(ext.join(EXT_MANIFEST_FILE), CONTRACT_JSON).unwrap();
        let reg = ExtensionRegistry::new(vec![root]);
        let ws = reg.get("vr-garden").unwrap().workspace_path();

        assert!(ws.is_absolute(), "必须是绝对路径：{}", ws.display());
        assert!(ws.ends_with("workspace"));
        let shown = ws.to_string_lossy().to_string();
        assert!(!shown.contains(r"\\?\"), "不能带 verbatim 前缀：{shown}");
        #[cfg(windows)]
        {
            // 盘符要大写（canonicalize 会给出真实盘符大小写）
            let drive = &shown[..1];
            assert_eq!(drive, drive.to_uppercase(), "盘符要大写：{shown}");
        }
    }

    #[test]
    fn port_zero_is_never_listening() {
        assert!(!is_port_listening(0));
    }

    /// 防火墙规则解析：英文与中文标签**都必须认**。
    ///
    /// ⚠️ 这条不是为了覆盖率写的：中文 Windows 上 `netsh` 的标签会是
    ///    「已启用 / 方向 / 配置文件 / 操作 / 程序」，只认英文的实现到了中文机器上
    ///    会把每一条规则都解析成"未启用、非入站"，表现为「明明放行了却报未放行」，
    ///    而且不报错、没有日志 —— 最难查的那一类。
    ///
    /// 样本取自本机真实的 `netsh advfirewall firewall show rule name=all dir=in verbose`
    /// 输出（2026-12-14 实测）。
    #[test]
    fn firewall_rules_parse_english_and_chinese_labels() {
        let english = "\
Rule Name:                            chrome.exe
----------------------------------------------------------------------
Enabled:                              Yes
Direction:                            In
Profiles:                             Private,Public
Protocol:                             TCP
Program:                              C:\\Users\\1\\app\\chrome.exe
Action:                               Allow

Rule Name:                            ChatGPT
----------------------------------------------------------------------
Enabled:                              Yes
Direction:                            In
Profiles:                             Domain,Private,Public
Program:                              C:\\other\\chatgpt.exe
Action:                               Allow
";
        let rules = parse_firewall_rules(english);
        assert_eq!(rules.len(), 2, "{rules:?}");
        assert_eq!(rules[0].name, "chrome.exe");
        assert!(rules[0].enabled && rules[0].inbound && rules[0].private_profile && rules[0].allow);
        assert_eq!(
            rules[0].program.as_deref(),
            Some(r"C:\Users\1\app\chrome.exe")
        );
        // 程序路径带冒号（`C:\`）必须整段保留 —— 按第一个冒号切标签，
        // 用 rsplit 会把 Program 的值切成 `\Users\1\...`。
        assert!(
            rules[0].program.as_deref().unwrap().starts_with("C:\\"),
            "路径不能被冒号切坏：{:?}",
            rules[0].program
        );

        let chinese = "\
规则名称:                             chrome.exe
----------------------------------------------------------------------
已启用:                               是
方向:                                 入
配置文件:                             专用,公用
程序:                                 C:\\Users\\张三\\chrome.exe
操作:                                 允许
";
        let rules = parse_firewall_rules(chinese);
        assert_eq!(rules.len(), 1, "{rules:?}");
        assert_eq!(rules[0].name, "chrome.exe");
        assert!(rules[0].enabled, "「是」= 已启用");
        assert!(rules[0].inbound, "「入」= 入站");
        assert!(rules[0].private_profile, "「专用」= Private");
        assert!(rules[0].allow, "「允许」= Allow");
        assert_eq!(
            rules[0].program.as_deref(),
            Some(r"C:\Users\张三\chrome.exe"),
            "中文路径也要原样保留"
        );

        // 反向判据：缺 Private / Action 是 Block / 未启用，都不构成放行
        let not_allowed = "\
Rule Name:                            other.exe
Enabled:                              Yes
Direction:                            In
Profiles:                             Domain,Public
Program:                              C:\\other\\other.exe
Action:                               Allow

Rule Name:                            blocked.exe
Enabled:                              Yes
Direction:                            In
Profiles:                             Private
Program:                              C:\\other\\blocked.exe
Action:                               Block

Rule Name:                            disabled.exe
Enabled:                              No
Direction:                            In
Profiles:                             Private
Program:                              C:\\other\\disabled.exe
Action:                               Allow
";
        let rules = parse_firewall_rules(not_allowed);
        assert_eq!(rules.len(), 3, "{rules:?}");
        assert!(!rules[0].private_profile, "Domain,Public 不含 Private");
        assert!(!rules[1].allow, "Block 不是放行");
        assert!(!rules[2].enabled, "Enabled:No 的规则不算");
    }

    /// 局域网地址：回环/APIPA/未指定一律不算候选。
    ///
    /// ⚠️ 这条只能断言"取值合法"而不能断言具体 IP（那取决于跑测试的机器有没有网）。
    ///    `None`（完全没网）也是合法结果，不许 panic。
    #[test]
    fn lan_ip_is_never_loopback_or_apipa() {
        if let Some(ip) = local_lan_ip() {
            assert!(!ip.is_loopback(), "回环不是局域网候选：{ip}");
            assert!(!ip.is_unspecified(), "0.0.0.0 不是候选：{ip}");
            if let std::net::IpAddr::V4(v4) = ip {
                let o = v4.octets();
                assert!(!(o[0] == 169 && o[1] == 254), "APIPA 不是候选：{ip}");
            }
        }
        // 有 IP ⇒ 拼出来的地址里带端口；没 IP ⇒ None。两种都不许 panic。
        match lan_address(19390) {
            Some(addr) => assert!(addr.ends_with(":19390"), "{addr}"),
            None => {}
        }
    }

    /// 孤儿判据在 extensions 模块层面也留一条（e2e 里那条是主证据，这条守住纯函数本身）。
    #[test]
    fn orphan_judgement_requires_exact_exe_path() {
        let want = Path::new(r"D:\uc\extensions\vr-garden\console-garden.exe");
        assert!(orphan_is_ours(
            Some(11),
            Some(&want.to_path_buf()),
            want,
            &[]
        ));
        assert!(!orphan_is_ours(None, None, want, &[]));
        assert!(!orphan_is_ours(
            Some(11),
            Some(Path::new(r"D:\elsewhere\console-garden.exe")),
            want,
            &[]
        ));
    }

    /// 根目录推导：在源码 checkout 里跑测试时，必须能推出 `<仓库根>/extensions`。
    ///
    /// 这条守的是「扫描根推导」这条链：`current_exe` 在 `rust/target/debug/deps/`，
    /// 不是安装根 ⇒ 走退路候选 ⇒ `try_find_repo_root()` 命中仓库根。
    ///
    /// ⚠️ 唯一跳过条件：外面显式设了 `UC_EXTENSIONS_DIR`（那时只有它一个候选，
    ///    属测试环境被覆盖，不是代码错）。
    #[test]
    fn resolve_roots_finds_repo_extensions_in_checkout() {
        if std::env::var(EXT_DIR_ENV)
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false)
        {
            eprintln!("[test] 跳过：{EXT_DIR_ENV} 已显式设置");
            return;
        }
        let Some(repo) = try_find_repo_root() else {
            eprintln!("[test] 跳过：当前不在源码 checkout 里，推不出仓库根");
            return;
        };
        let roots = resolve_extension_roots();
        let want = normalize_path_for_compare(&repo.join("extensions").to_string_lossy());
        let got: Vec<String> = roots
            .iter()
            .map(|r| normalize_path_for_compare(&r.to_string_lossy()))
            .collect();
        assert!(got.contains(&want), "候选里必须有 {want}，实际：{got:?}");
        // 去重后不该出现重复项
        let mut uniq = got.clone();
        uniq.sort();
        uniq.dedup();
        assert_eq!(uniq.len(), got.len(), "候选不该有重复：{got:?}");
    }
}
