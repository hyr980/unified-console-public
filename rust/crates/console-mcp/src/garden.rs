//! 「VR 花园」扩展的探测、缓存与图片抽取。
//!
//! 蓝图：《共在之境接入UC开工蓝图-2026-12-13.md》§一.6 / §二.1 / §三.4。
//! 这个文件只管**认路**（装没装、工作区是不是花园、后端在哪个端口），
//! 真正转发 HTTP 的逻辑在 `server.rs` 的 `garden_*` 分支里，工具定义在 `tools.rs`。
//!
//! ## 三条硬要求（改这个文件前先读）
//!
//! 1. **没装扩展就零痕迹**。`extensions/vr-garden/extension.json` 不在，
//!    `tools/list` 里就一个花园工具都不能出现，也不能报错、不能变慢、不能留副作用。
//!    所以扫描失败一律当成「没装」静默处理，不 eprintln、不写日志。
//!
//! 2. **`tools/list` 是高频调用**，不能每次都 readdir + 解析 JSON。
//!    扫描结果带 **1 秒 TTL 缓存**（口径与 `console-supervisor` 的
//!    `SCAN_CACHE_TTL_MS` 一致）：用户刚把扩展目录放进去，1 秒内就能在工具表里看到，
//!    而同一秒内的 N 次 `tools/list` 只扫一次盘。
//!
//! 3. **路径判据必须与 `host/plugin/lib/reminder.js` 的 `isGardenWorkspace` 同口径**：
//!    统一正斜杠 + 小写后做**子串**匹配。两边判的是同一件事（这句提醒该用哪套口径、
//!    这个会话该不该换收尾工具），口径一旦漂开就会出现「提醒让用花园工具，
//!    工具表里却没有」这种最难受的错位。
//!
//! ## ⚠️ 为什么这里有一份 `resolve_extension_roots()` 的副本
//!
//! 正本在 `console-supervisor/src/extensions.rs`。supervisor 是**独立 crate**，
//! 而 `console-mcp` 只在 `[dev-dependencies]` 里有它（生产代码 import 不到），
//! `console-shared` 里也没有这段（只有它依赖的两个判据函数）。
//!
//! 摆在面前的两条路：
//!   · 往 `console-shared` 加一份公用实现 —— 那要动共享 crate，本轮明确不许碰；
//!   · 在 `console-mcp` 里复制这段**壳**，但**复用 `console-shared::env` 里的判据函数**
//!     （`looks_like_install_root` / `try_find_repo_root` / `normalize_path_for_compare`）。
//!
//! 选了后者。关键在于：真正容易漂的不是这 30 行壳，而是「什么目录算 UC 根」
//! 那个判据 —— 它仍然只有一处正本（`console_shared::env`），两边都调它。
//! 所以这里复制的是壳不是口径。**改动时请与 supervisor 那份同步**，
//! 两边的差别只允许是「supervisor 要做去重排序 + 兜底候选」这种无行为差异的部分。

use console_shared::env::{looks_like_install_root, normalize_path_for_compare, try_find_repo_root};
use serde_json::Value;
use std::path::PathBuf;

// ---------------------------------------------------------------------------
// 契约常量
// ---------------------------------------------------------------------------

/// 扩展 id（清单里的 `id` 字段，也是目录名）。
pub const GARDEN_EXT_ID: &str = "vr-garden";
/// 清单文件名（与 supervisor 的 `EXT_MANIFEST_FILE` 同一契约）。
pub const EXT_MANIFEST_FILE: &str = "extension.json";
/// 扩展根目录覆盖变量（与 supervisor 的 `EXT_DIR_ENV` 同一个名字）。
pub const EXT_DIR_ENV: &str = "UC_EXTENSIONS_DIR";
/// 花园端口覆盖变量（garden 自己读这个）。
pub const GARDEN_PORT_ENV: &str = "GARDEN_PORT";
/// 清单里没写 `defaultPort` 时的缺省端口。
pub const GARDEN_DEFAULT_PORT: u16 = 19390;
/// 清单里没写 `workspaceRel` 时的缺省目录名。
pub const DEFAULT_WORKSPACE_REL: &str = "workspace";
/// 工作区路径特征片段。**必须与 `reminder.js` 的 `GARDEN_WORKSPACE_MARKER` 一致**。
pub const GARDEN_WORKSPACE_MARKER: &str = "extensions/vr-garden/workspace";
/// 当前工作区来源（优先于进程 cwd）。
pub const WORKSPACE_ENV: &str = "CONSOLE_WORKSPACE";
/// 扫描缓存 TTL（毫秒）。与 supervisor 的 `SCAN_CACHE_TTL_MS` 一致。
pub const SCAN_CACHE_TTL_MS: u128 = 1_000;
/// 健康检查路径（清单读不到时用）。
pub const GARDEN_HEALTH_PATH: &str = "/healthz";

// ---------------------------------------------------------------------------
// ⚠️⚠️ VR 来源标记 —— 唯一的正本，改这里就够
// ---------------------------------------------------------------------------

/// 花园收尾写入时自动附带的「来自 VR 空间」标签值。
///
/// ⚠️⚠️ **这里必须与 `console-memory` 的契约保持一致**。
/// 另一个 agent 正在 `console-memory` 里加这个字段，本轮约定是
/// **字段名 `sourceSpace`、值 `"vr-garden"`**。
/// 如果那边最后改了字段名（比如 `spaceTag`）或改了值，**只改下面这两行**，
/// 全仓只有这一处引用它 —— `tools.rs` 的 `garden_pool_write` 定义和
/// `server.rs` 的注入点都从这里取值，不许在别处再写字面量。
pub const VR_SOURCE_SPACE_FIELD: &str = "sourceSpace";
/// 见上。
pub const VR_SOURCE_SPACE: &str = "vr-garden";

/// 生成注入到 `console-memory` 请求体里的来源标记。
///
/// 单独抽一个函数而不是在调用点拼 JSON：合并时若字段名变了，
/// 编译期只有这一个地方要改，而且测试能直接断言字段名。
pub fn vr_source_patch() -> Value {
    serde_json::json!({ VR_SOURCE_SPACE_FIELD: VR_SOURCE_SPACE })
}

// ---------------------------------------------------------------------------
// 扩展根推导（与 supervisor 同步的壳）
// ---------------------------------------------------------------------------

/// 扩展根目录候选（按优先级）。
///
/// 顺序与 supervisor 的 `resolve_extension_roots()` 完全一致：
///   1. `UC_EXTENSIONS_DIR`（显式指定，唯一候选）；
///   2. `<UC 根目录>/extensions`（UC 根由安装形态判据推出）；
///   3. 推不出来时：`<exe 同级>/extensions`、`<仓库根>/extensions`。
///
/// ⚠️ 判据函数全部来自 `console_shared::env`，不是这里另写的 —— 见文件头说明。
pub fn resolve_extension_roots() -> Vec<PathBuf> {
    if let Some(explicit) = std::env::var_os(EXT_DIR_ENV) {
        let trimmed = explicit.to_string_lossy().trim().to_string();
        if !trimmed.is_empty() {
            return vec![PathBuf::from(trimmed)];
        }
    }

    let mut roots: Vec<PathBuf> = Vec::new();
    match uc_root_from_launch() {
        Some(root) => roots.push(root.join("extensions")),
        None => {
            // 推导不出 UC 根 ⇒ 按蓝图退回两个固定候选，exe 同级在前。
            if let Ok(exe) = std::env::current_exe() {
                if let Some(dir) = exe.parent() {
                    roots.push(dir.join("extensions"));
                }
            }
            if let Some(repo) = try_find_repo_root() {
                roots.push(repo.join("extensions"));
            }
        }
    }
    dedupe_roots(roots)
}

/// 从「本进程是怎么被拉起的」推 UC 根目录。
///
/// ⚠️ 安装包里后端 exe 在 `<安装根>\bin\`，直接取 exe 同级会得到
/// `<安装根>\bin\extensions`（2026-12-12 实撞过的同一个坑，见
/// `default_app_data_root`）。所以目录名叫 `bin` 时要上提一级。
/// ⚠️ 源码仓库的 `rust/target/{debug,release}` 不是安装根，哪怕长得像。
fn uc_root_from_launch() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?.to_path_buf();
    let is_bin_dir = exe_dir
        .file_name()
        .map(|n| n.eq_ignore_ascii_case("bin"))
        .unwrap_or(false);
    let candidate = if is_bin_dir {
        exe_dir.parent()?.to_path_buf()
    } else {
        exe_dir
    };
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
// 探测结果
// ---------------------------------------------------------------------------

/// 一次扫描的结论。**只读快照**，不持有任何句柄。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GardenCtx {
    /// 清单在盘上 = 已安装。false ⇒ 花园工具**完全隐藏**。
    pub installed: bool,
    /// `<扩展根>/vr-garden`。
    pub ext_dir: Option<PathBuf>,
    /// 花园专用工作区绝对路径（`<扩展根>/vr-garden/<workspaceRel>`）。
    pub workspace: Option<PathBuf>,
    /// 当前会话的工作区（`CONSOLE_WORKSPACE` → 进程 cwd）。
    ///
    /// ⚠️ 在扫描时就**取一次定下来**，不在判定时再读环境变量：
    /// 判定会被 `tools/list`、`console_catalog`、dispatch 多处调用，
    /// 每次重读一遍既浪费又可能出现「同一个请求里前后判定不一致」。
    pub current_workspace: String,
    /// 是否「借绑放行」：已装扩展，且本 agent 有 `purpose="garden"` 绑定指向当前工作区
    /// （测试工作区用，见任务 1 第 4 条）。由 `McpServer::garden_ctx` 在扫盘后补上。
    ///
    /// ⚠️ 与 `in_garden_workspace()` 的区别：借绑只放行 `garden_presence/read/write`
    ///    常驻，**不**替换 `pool_write` 为 `garden_pool_write`（那条严格只在正式
    ///    花园工作区 `extensions/vr-garden/workspace` 生效）。
    pub garden_bound: bool,
    /// 这次扫描用的扫描根（排障用：「我放了目录为什么没显示」）。
    pub roots: Vec<PathBuf>,
}

impl GardenCtx {
    /// 没装扩展时的空快照。
    pub fn absent() -> Self {
        Self {
            installed: false,
            ext_dir: None,
            workspace: None,
            current_workspace: current_workspace(),
            garden_bound: false,
            roots: Vec::new(),
        }
    }

    /// 给测试用的显式快照（不读盘、不读环境变量）。
    ///
    /// `marker_workspace` 是要拿来比对的「当前工作区」，把花园工作区路径传进去
    /// 就等于「这个会话在花园里」。
    pub fn for_tests(ext_dir: PathBuf, workspace: PathBuf, marker_workspace: impl Into<String>) -> Self {
        Self {
            installed: true,
            ext_dir: Some(ext_dir),
            workspace: Some(workspace),
            current_workspace: marker_workspace.into(),
            garden_bound: false,
            roots: Vec::new(),
        }
    }

    /// 某个工作区路径是不是花园专用工作区。
    ///
    /// 判据（与 `reminder.js` 的 `isGardenWorkspace` 同口径）：
    /// 统一正斜杠 + 小写 + trim，然后**子串**匹配。
    /// 除了固定的 `extensions/vr-garden/workspace` 片段，还额外认
    /// 「扫到的实际 workspace 路径」—— 因为 `UC_EXTENSIONS_DIR` 可以把扩展根
    /// 指到任意位置（测试 / 便携包），那时固定片段就不在路径里了。
    pub fn workspace_matches(&self, workspace: &str) -> bool {
        let ws = normalize_ws(workspace);
        if ws.is_empty() {
            return false;
        }
        if ws.contains(GARDEN_WORKSPACE_MARKER) {
            return true;
        }
        match &self.workspace {
            Some(p) => {
                let want = normalize_ws(&p.to_string_lossy());
                !want.is_empty() && ws.contains(&want)
            }
            None => false,
        }
    }

    /// 当前会话是否处于「已装花园 + 在花园工作区」。
    ///
    /// 只有它为 true 时才会加载 `garden_pool_write` 并屏蔽 `pool_write`。
    /// **未安装时必须恒为 false** —— 否则没装 DLC 的公开版会莫名其妙地
    /// 把办公室的收尾工具挡掉，那是灾难级回归。
    pub fn in_garden_workspace(&self) -> bool {
        self.installed && self.workspace_matches(&self.current_workspace)
    }
}

/// 与 `reminder.js` 完全一致的规范化：反斜杠换正斜杠、小写、trim。
pub fn normalize_ws(s: &str) -> String {
    s.trim().replace('\\', "/").to_lowercase()
}

/// 当前工作区：`CONSOLE_WORKSPACE` 优先，其次进程 cwd。
///
/// 为什么先看环境变量：宿主的会话工作区和「进程从哪儿启动」不一定是同一个东西
/// （桌面端拉起时 cwd 往往是安装根）。取不到就是空串，空串一律判「不在花园」。
pub fn current_workspace() -> String {
    if let Ok(v) = std::env::var(WORKSPACE_ENV) {
        let t = v.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// 扫描 + 缓存
// ---------------------------------------------------------------------------

/// 按给定扫描根探测（**纯函数，不碰环境变量、不碰缓存**，方便测试）。
pub fn scan_roots(roots: &[PathBuf]) -> GardenCtx {
    let current = current_workspace();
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
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&manifest_path) else {
                continue;
            };
            // ⚠️ 坏清单只跳过它自己，不吵闹也不拖累其它扩展（同 supervisor 口径）。
            let Ok(manifest) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let dir_name = dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string();
            let id = manifest
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| dir_name.clone());
            if id != GARDEN_EXT_ID && !dir_name.eq_ignore_ascii_case(GARDEN_EXT_ID) {
                continue;
            }
            let workspace_rel = manifest
                .get("workspaceRel")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| {
                    !s.is_empty()
                        && *s != "."
                        && *s != ".."
                        && !s.contains("..")
                        && !s.contains('/')
                        && !s.contains('\\')
                        && !s.contains(':')
                })
                .unwrap_or(DEFAULT_WORKSPACE_REL);
            return GardenCtx {
                installed: true,
                workspace: Some(dir.join(workspace_rel)),
                ext_dir: Some(dir),
                current_workspace: current,
                garden_bound: false,
                roots: roots.to_vec(),
            };
        }
    }
    GardenCtx {
        installed: false,
        ext_dir: None,
        workspace: None,
        current_workspace: current,
        garden_bound: false,
        roots: roots.to_vec(),
    }
}

/// 缓存条目：扫描根指纹 + 时间戳 + 结果。
struct Cached {
    fingerprint: String,
    at_ms: u128,
    ctx: GardenCtx,
}

fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// 带 TTL 的探测（`tools/list` 走这条）。
///
/// 指纹 = 规范化后的扫描根列表。指纹一变（比如设了 `UC_EXTENSIONS_DIR`）
/// 就立刻重扫，不受 TTL 约束 —— 测试和便携场景都靠这条，不然会出现
/// 「上一次在 A 目录扫到的结果，被下一次的 B 目录查询复用」。
pub fn scan_cached() -> GardenCtx {
    let roots = resolve_extension_roots();
    let fingerprint = roots
        .iter()
        .map(|r| normalize_path_for_compare(&r.to_string_lossy()))
        .collect::<Vec<_>>()
        .join("|");

    let lock = cache_lock();
    if let Ok(mut g) = lock.lock() {
        if let Some(c) = g.as_ref() {
            if c.fingerprint == fingerprint && now_ms().saturating_sub(c.at_ms) < SCAN_CACHE_TTL_MS {
                // 唯一的例外：当前工作区可能在同一进程里变（换会话/换目录），
                // 那个不涉及 IO，直接刷新，免得 1 秒内判错「在不在花园」。
                let mut hit = c.ctx.clone();
                hit.current_workspace = current_workspace();
                return hit;
            }
        }
        let ctx = scan_roots(&roots);
        *g = Some(Cached {
            fingerprint,
            at_ms: now_ms(),
            ctx: ctx.clone(),
        });
        return ctx;
    }
    // 锁中毒：宁可多扫一次盘也不要 panic（这是热路径，崩了整台 MCP 就没了）。
    scan_roots(&roots)
}

fn cache_lock() -> &'static std::sync::Mutex<Option<Cached>> {
    static CELL: std::sync::OnceLock<std::sync::Mutex<Option<Cached>>> = std::sync::OnceLock::new();
    CELL.get_or_init(|| std::sync::Mutex::new(None))
}

/// 清掉扫描缓存（**只给测试用**）。
///
/// ⚠️ 生产路径永远不该调它：缓存的意义就是"1 秒内不重复扫盘"，
///    手动清等于把它废掉。这里存在是因为测试要在一个进程里构造
///    「先看 A 目录、再看 B 目录」的场景，留着上一条用例的结果会串。
#[cfg(test)]
fn clear_cache_for_tests() {
    if let Ok(mut g) = cache_lock().lock() {
        *g = None;
    }
}

// ---------------------------------------------------------------------------
// MCP `image` content block：从花园回包里抽图片
// ---------------------------------------------------------------------------

/// 一个待输出的图片块（已用花园给的 mimeType）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageBlock {
    pub mime: String,
    pub data: String,
}

/// 单张图的上限。与 `server.rs` 的 `MAX_IMAGE_BYTES` 同量级：
/// 花园自己的眼部相机是 512×512 JPEG（30–60KB），放得下；
/// 而一旦有异常大的 base64，塞进 `tools/call` 的返回会直接把宿主上下文撑爆。
pub const MAX_IMAGE_BASE64_LEN: usize = 24 * 1024 * 1024;

/// 从花园 `garden_read` 的回包里抽出图片块。
///
/// ## 契约状态（2026-12-14 更新：画板那一条已经钉死了）
///
/// **画板 `board` 现在是固定契约**，不再是"猜"：
///   `console-garden` 的 `ReadPayload::Board` 序列化成**扁平**结构
///   （`{"payload":{"result":"board","summary":"…","svg":"…","image":{"data":"…","mimeType":"…"}}}`），
///   其中 `image.data` + `image.mimeType` 是两侧共同认的名字
///   （花园侧见 `protocol.rs` 的 `BoardImage`，那边有 `board_payload_uses_the_field_names_console_mcp_expects`
///   守门测试；这边见 `garden_image_contract` 测试）。
///
/// **`view`（自己视角）仍是宽容抽取**：花园侧只有 `FramePending`，真正的取帧是
/// 异步回来再落资源表，字段名还没定。MCP 这层如果写死一个字段名，那边一改就整块哑掉，
/// 而且**哑掉时模型只会看到一段文字**，根本不知道自己少看了图。
///
/// 所以整体仍然认几种常见形状，全部落空就当「没图」，文字照常返回：
///   · `{ "image": { "data"|"base64": "...", "mimeType": "image/jpeg" } }` ← **画板用这个**
///   · `{ "image": "data:image/jpeg;base64,..." }`
///   · `{ "imageBase64": "...", "imageMimeType": "image/jpeg" }`
///   · `{ "images": [ {base64|data, mimeType}, ... ] }`
///   · 以上任意一种挂在 `payload` 下面
///   · `boardImage` / `jpegBase64` / `pngBase64`（画板光栅化图）
///
/// **mimeType 一律以花园返回的为准**；它不给才按文件头猜（`sniff_image_ext`）。
/// 猜不出来就丢掉这张图 —— 宁可少一块，也不要给宿主一个 `mimeType: ""` 的坏块
/// （有的宿主会因此整条工具结果都不渲染）。
pub fn extract_image_blocks(v: &Value) -> Vec<ImageBlock> {
    let mut out: Vec<ImageBlock> = Vec::new();
    collect_from(v, &mut out);
    if let Some(payload) = v.get("payload") {
        collect_from(payload, &mut out);
    }
    // 去重：`payload` 里抽到的和顶层可能重复（有的实现两处都放一份）。
    out.dedup();
    out
}

fn collect_from(node: &Value, out: &mut Vec<ImageBlock>) {
    let Some(map) = node.as_object() else {
        // 顶层直接是字符串（`image` 挂在被调用方当值用了）
        if let Some(s) = node.as_str() {
            push_b64(s, None, out);
        }
        return;
    };

    // 1) `imageBase64` + `imageMimeType` / `mimeType`
    for key in ["imageBase64", "jpegBase64", "pngBase64", "boardImage"] {
        if let Some(s) = map.get(key).and_then(Value::as_str) {
            let hint = map
                .get("imageMimeType")
                .or_else(|| map.get("mimeType"))
                .and_then(Value::as_str);
            push_b64(s, hint, out);
        }
    }

    // 2) `image` / `board`
    for key in ["image", "board", "boardImageData"] {
        let Some(sub) = map.get(key) else { continue };
        match sub {
            Value::String(s) => push_b64(s, map.get("mimeType").and_then(Value::as_str), out),
            Value::Object(o) => push_object(o, out),
            _ => {}
        }
    }

    // 2.5) 合并单查询（2026-12-16）回包里的组合图：`images` 可能是数组，
    //      也可能是 `{ "view": {data,mimeType}, "map": {…}, "board": {…} }` 这样的命名对象。
    match map.get("images") {
        Some(Value::Array(arr)) => {
            for item in arr {
                match item {
                    Value::String(s) => push_b64(s, None, out),
                    Value::Object(o) => push_object(o, out),
                    _ => {}
                }
            }
        }
        Some(Value::Object(named)) => {
            // 单图对象（带 data/base64/b64/content）还是「按名字命名的多图」？
            let is_single = named.get("data").or_else(|| named.get("base64")).is_some();
            if is_single {
                push_object(named, out);
            } else {
                for (_, item) in named {
                    match item {
                        Value::String(s) => push_b64(s, None, out),
                        Value::Object(o) => push_object(o, out),
                        _ => {}
                    }
                }
            }
        }
        _ => {}
    }
}

fn push_object(o: &serde_json::Map<String, Value>, out: &mut Vec<ImageBlock>) {
    let data = o
        .get("base64")
        .or_else(|| o.get("data"))
        .or_else(|| o.get("b64"))
        .or_else(|| o.get("content"))
        .and_then(Value::as_str);
    let hint = o
        .get("mimeType")
        .or_else(|| o.get("mime"))
        .or_else(|| o.get("contentType"))
        .and_then(Value::as_str);
    if let Some(d) = data {
        push_b64(d, hint, out);
    }
}

/// 收一段 base64（或 data URI），校验得像图才收。
fn push_b64(raw: &str, hint: Option<&str>, out: &mut Vec<ImageBlock>) {
    let s = raw.trim();
    if s.is_empty() || s.len() > MAX_IMAGE_BASE64_LEN {
        return;
    }
    let mut mime = hint.map(str::trim).filter(|m| !m.is_empty());
    let mut payload = s;

    // `data:image/jpeg;base64,xxx` —— 顺手把里头的 mime 也当线索（花园若直接给 data URI）
    if let Some(rest) = s.strip_prefix("data:") {
        let Some((meta, body)) = rest.split_once(',') else { return };
        if !meta.contains("base64") {
            return;
        }
        if let Some(m) = meta.split(';').next().map(str::trim).filter(|m| m.starts_with("image/")) {
            mime = Some(m);
        }
        payload = body.trim();
    }

    // 只认图片 mime：花园也可能在这一层回音频（`speech`），音频不能当 image 块发。
    if let Some(m) = mime {
        if !m.to_ascii_lowercase().starts_with("image/") {
            return;
        }
    }

    // 校验 base64 可解码，并据此判「这真是图吗」。
    use base64::Engine;
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(payload) else {
        return;
    };
    if bytes.is_empty() {
        return;
    }
    let sniffed = crate::tools::sniff_image_ext(&bytes);
    let mime = match (mime, sniffed) {
        // 花园给了 mime ⇒ 以它为准（契约要求）
        (Some(m), _) => m.to_string(),
        (None, Some(ext)) => ext_to_mime(ext).to_string(),
        // 既没给 mime 又不像任何已知图片格式 ⇒ 丢掉，不给宿主坏块
        (None, None) => return,
    };
    let block = ImageBlock {
        mime,
        data: payload.to_string(),
    };
    if !out.contains(&block) {
        out.push(block);
    }
}

fn ext_to_mime(ext: &str) -> &'static str {
    match ext {
        ".png" => "image/png",
        ".gif" => "image/gif",
        ".bmp" => "image/bmp",
        ".webp" => "image/webp",
        // `.jpg` 以及将来任何新格式都按 JPEG 报：花园的取景口径就是 JPEG，
        // 猜错成别的会导致宿主解码失败。
        _ => "image/jpeg",
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use serde_json::json;
    use std::path::Path;
    use tempfile::TempDir;

    fn write_manifest(dir: &Path, body: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(EXT_MANIFEST_FILE), body).unwrap();
    }

    /// **画板 image 契约的守门测试**（2026-12-14，块 4）。
    ///
    /// 这个 JSON 是照 `console-garden` 的 `ReadPayload::Board` **真实序列化形状**抄的
    /// （扁平结构 + `result` 标类型 + `image.{data,mimeType}`）。
    /// 花园侧有对称的一条 `board_payload_uses_the_field_names_console_mcp_expects`
    /// 钉字段名，两侧合起来才算把这条契约锁住。
    ///
    /// 为什么值得单独一条：字段名改错时**不会报错**，模型只会看到一段文字、
    /// 不知道自己少看了图 —— 这种失败必须靠测试拦。
    #[test]
    fn garden_image_contract_board_flat_payload_yields_one_image_block() {
        let payload = json!({
            "sceneSeq": 0,
            "payload": {
                "result": "board",
                "summary": "画了一朵蓝色的小花",
                "svg": r##"<svg width="8" height="8"><rect width="8" height="8" fill="#abc"/></svg>"##,
                "image": {
                    "data": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==",
                    "mimeType": "image/png"
                }
            }
        });
        let blocks = extract_image_blocks(&payload);
        assert_eq!(blocks.len(), 1, "画板回包应当抽出恰好一张图：{blocks:?}");
        assert_eq!(blocks[0].mime, "image/png", "mimeType 要以花园返回的为准");
        assert!(!blocks[0].data.is_empty(), "base64 不该是空的");
    }

    /// 反向判据：空板（没有 image 字段）不该凭空造出一张图。
    #[test]
    fn garden_image_contract_empty_board_yields_no_image_block() {
        let payload = json!({
            "payload": {
                "result": "board",
                "summary": "画板还是空的，还没有人往上画东西。",
                "svg": ""
            }
        });
        let blocks = extract_image_blocks(&payload);
        assert!(
            blocks.is_empty(),
            "空板不该抽出图，否则模型会以为板上真有一张画：{blocks:?}"
        );
    }

    /// **地图 image 契约的守门测试**（2026-12-14，阶段 B）。
    ///
    /// 形状照 `console-garden` 的 `ReadPayload::Map` 真实序列化结果抄：
    /// `{ result:"map", summary, bounds, image:{data,mimeType} }`。
    ///
    /// ⚠️ 这条和 `board` 那条差一点、很容易想歪：地图的 `image` **不是**顶层的，
    ///    它和 `summary` / `bounds` 是**兄弟**，一起挂在 `payload` 下面。
    ///    `extract_image_blocks` 不是递归遍历，它只认几个固定 key
    ///    （顶层与 `payload` 下的 `image` / `board` / `images` / `imageBase64` …）。
    ///    这一支能抽到，靠的正是「`payload.image` 在 `collect_from` 第二步的白名单里」。
    ///    谁要是把抽取改成别的形状，`map` 会**静默不出图** —— 模型只看到一行 summary，
    ///    不知道自己没拿到地图，也就没法据此挑坐标走过去。所以这条必须留着。
    #[test]
    fn garden_image_contract_map_payload_yields_one_image_block() {
        let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
        let payload = json!({
            "sceneSeq": 11,
            "payload": {
                "result": "map",
                "summary": "玩家在 (3.0, -1.5)，活动范围 X[-12,12] Z[-12,12]",
                "bounds": {
                    "minX": -12.0, "maxX": 12.0,
                    "minZ": -12.0, "maxZ": 12.0,
                    "gridStepM": 2.0
                },
                "image": { "data": png, "mimeType": "image/png" }
            }
        });
        let blocks = extract_image_blocks(&payload);
        assert_eq!(blocks.len(), 1, "地图回包应当抽出恰好一张图：{blocks:?}");
        assert_eq!(blocks[0].mime, "image/png", "mimeType 以花园返回的为准");
        assert_eq!(blocks[0].data, png, "base64 要原样带上，不能截断");
    }

    /// 反向判据：`cards`（纯文本牌桌状态）不该凭空抽出图。
    ///
    /// ⚠️ 这条不是凑数：牌桌状态里有一堆字符串，抽取逻辑哪天放宽成
    ///    「见到长串就当 base64」，它就会开始给宿主发假图块。
    #[test]
    fn garden_image_contract_cards_payload_yields_no_image_block() {
        let payload = json!({
            "sceneSeq": 12,
            "payload": {
                "result": "cards",
                "phase": "playing",
                "myHand": ["3S", "10H"],
            }
        });
        assert!(
            extract_image_blocks(&payload).is_empty(),
            "牌桌状态是纯文本，不该抽出图块"
        );
    }

    #[test]
    fn no_extensions_dir_means_not_installed_and_no_panic() {
        let tmp = TempDir::new().unwrap();
        let ctx = scan_roots(&[tmp.path().join("nope").join("extensions")]);
        assert!(!ctx.installed);
        assert!(ctx.ext_dir.is_none());
        assert!(!ctx.in_garden_workspace());
    }

    #[test]
    fn empty_extensions_dir_is_not_installed() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("extensions");
        std::fs::create_dir_all(root.join("not-an-extension")).unwrap();
        std::fs::write(root.join("README.txt"), b"hi").unwrap();
        assert!(!scan_roots(&[root]).installed);
    }

    #[test]
    fn detects_installed_garden_and_derives_workspace() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("extensions");
        write_manifest(&root.join("vr-garden"), r#"{"id":"vr-garden","workspaceRel":"workspace"}"#);
        let ctx = scan_roots(&[root.clone()]);
        assert!(ctx.installed);
        assert_eq!(ctx.ext_dir.as_deref(), Some(root.join("vr-garden").as_path()));
        assert_eq!(ctx.workspace.as_deref(), Some(root.join("vr-garden").join("workspace").as_path()));
    }

    #[test]
    fn ignores_broken_manifest_and_other_extensions() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("extensions");
        write_manifest(&root.join("vr-garden"), "{ not json");
        write_manifest(&root.join("other-ext"), r#"{"id":"other-ext"}"#);
        assert!(!scan_roots(&[root]).installed, "坏清单不能当已安装");
    }

    #[test]
    fn workspace_rel_escape_is_rejected() {
        // 清单是外部文件，不能让它把工作区指到扩展目录外面去（同 supervisor 的 safe_rel）。
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("extensions");
        write_manifest(
            &root.join("vr-garden"),
            r#"{"id":"vr-garden","workspaceRel":"../../Windows"}"#,
        );
        let ctx = scan_roots(&[root.clone()]);
        assert_eq!(
            ctx.workspace.as_deref(),
            Some(root.join("vr-garden").join("workspace").as_path()),
            "越界路径要回落到缺省 workspace"
        );
    }

    #[test]
    fn marker_match_is_slash_and_case_insensitive() {
        let ctx = GardenCtx::absent();
        // 即便没装，`workspace_matches` 也会按固定片段认；但 `in_garden_workspace`
        // 有 installed 守卫，所以未装时恒 false。
        assert!(ctx.workspace_matches(r"D:\UC\extensions\vr-garden\workspace"));
        assert!(ctx.workspace_matches("/home/x/Extensions/VR-Garden/Workspace/proj"));
        assert!(!ctx.workspace_matches(r"D:\unity\unity项目\dsh-vrchatwork"));
        assert!(!ctx.workspace_matches(""));
        assert!(!ctx.in_garden_workspace(), "未安装时必须恒 false");
    }

    #[test]
    fn garden_workspace_detection_requires_installed() {
        let ws = PathBuf::from(r"D:\UC\extensions\vr-garden\workspace");
        let ctx = GardenCtx::for_tests(
            PathBuf::from(r"D:\UC\extensions\vr-garden"),
            ws.clone(),
            r"D:\UC\extensions\vr-garden\workspace",
        );
        assert!(ctx.in_garden_workspace());

        // 同一个 ctx、当前会话换到办公室目录 ⇒ 不加载花园工具
        let mut office = ctx.clone();
        office.current_workspace = r"D:\unified-console-public".to_string();
        assert!(!office.in_garden_workspace());

        // 未安装 ⇒ 即便路径命中也不许
        let mut not_installed = ctx.clone();
        not_installed.installed = false;
        assert!(!not_installed.in_garden_workspace());
    }

    #[test]
    fn workspace_match_also_accepts_relocated_extension_root() {
        // UC_EXTENSIONS_DIR 指到别处时，路径里没有 `extensions/vr-garden/workspace` 片段，
        // 只能靠「扫到的实际 workspace 路径」判。
        let tmp = TempDir::new().unwrap();
        let ext = tmp.path().join("dlc").join("vr-garden");
        let ws = ext.join("workspace");
        let ctx = GardenCtx::for_tests(ext.clone(), ws.clone(), ws.to_string_lossy().to_string());
        assert!(ctx.in_garden_workspace(), "重定位扩展根后仍要认得出花园工作区");
    }

    #[test]
    fn image_block_from_nested_image_object() {
        let b64 = base64::engine::general_purpose::STANDARD.encode(b"\xff\xd8\xff\xe0fakejpeg");
        let v = json!({ "payload": { "image": { "base64": b64, "mimeType": "image/jpeg" } } });
        let got = extract_image_blocks(&v);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].mime, "image/jpeg");
        assert_eq!(got[0].data, b64);
    }

    #[test]
    fn image_block_honours_garden_mime_over_sniff() {
        // 字节是 PNG，但花园说是 image/jpeg ⇒ 听花园的（契约：mimeType 以花园为准）
        let png = base64::engine::general_purpose::STANDARD
            .encode(b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR");
        let v = json!({ "imageBase64": png, "imageMimeType": "image/jpeg" });
        let got = extract_image_blocks(&v);
        assert_eq!(got[0].mime, "image/jpeg");
    }

    #[test]
    fn image_block_sniffs_mime_when_missing() {
        let png = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\n\x00\x00");
        let v = json!({ "payload": { "image": { "data": png } } });
        let got = extract_image_blocks(&v);
        assert_eq!(got[0].mime, "image/png");
    }

    #[test]
    fn image_block_from_data_uri() {
        let v = json!({ "image": "data:image/png;base64,iVBORw0KGgoAAAANSUhEUg==" });
        let got = extract_image_blocks(&v);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].mime, "image/png");
        assert!(got[0].data.starts_with("iVBORw0KGgo"));
    }

    #[test]
    fn non_image_payloads_yield_no_block() {
        // 1) 音频不能被当图片发
        let wav = base64::engine::general_purpose::STANDARD.encode(b"RIFF....WAVE");
        assert!(extract_image_blocks(&json!({ "imageBase64": wav, "imageMimeType": "audio/wav" })).is_empty());
        // 2) 不是 base64
        assert!(extract_image_blocks(&json!({ "image": { "base64": "这不是base64" } })).is_empty());
        // 3) 纯文字回包
        assert!(extract_image_blocks(&json!({ "ok": true, "payload": { "result": "nearby", "people": [] } })).is_empty());
    }

    #[test]
    fn duplicate_image_in_both_places_yields_one_block() {
        let b64 = base64::engine::general_purpose::STANDARD.encode(b"\xff\xd8\xff\xe0aaa");
        let v = json!({
            "imageBase64": b64,
            "payload": { "image": { "base64": b64, "mimeType": "image/jpeg" } }
        });
        assert_eq!(extract_image_blocks(&v).len(), 1, "同一张图不能重复成两块");
    }

    #[test]
    fn source_space_patch_shape_is_stable() {
        // ⚠️ 合并时这一条要与 console-memory 的契约核对：字段名 sourceSpace、值 vr-garden。
        let patch = vr_source_patch();
        assert_eq!(patch["sourceSpace"], "vr-garden");
        assert_eq!(VR_SOURCE_SPACE_FIELD, "sourceSpace");
        assert_eq!(VR_SOURCE_SPACE, "vr-garden");
    }

    /// 「当前工作区」读法与扫描缓存的行为，**合成一条测试**。
    ///
    /// ⚠️ 为什么这两件事必须放在同一个 `#[test]` 里：`CONSOLE_WORKSPACE` 与
    ///    `UC_EXTENSIONS_DIR` 都是**进程级**环境变量，而 Rust 的 lib 测试默认
    ///    在同一个进程里多线程并发跑。拆成两条会互相踩（谁先设、谁后清全看调度），
    ///    表现是"有时绿有时红"——那种测试比没有测试更糟，因为它会训练人忽略红灯。
    ///    同进程内的其它用例都不读这两个变量（`GardenCtx::absent()` 的
    ///    `in_garden_workspace` 有 installed 守卫），所以这里独占是安全的。
    ///
    /// 验三件事：
    ///   1. `current_workspace()` 优先读环境变量，空白值要被忽略；
    ///   2. 扫到清单 ⇒ installed；
    ///   3. TTL 缓存**不能**把「当前工作区」冻住：同一秒内换进花园工作区要立刻生效。
    #[test]
    fn current_workspace_and_scan_cache_behave() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("extensions");
        write_manifest(&root.join("vr-garden"), r#"{"id":"vr-garden"}"#);
        let garden_ws = root.join("vr-garden").join("workspace");

        let prev_root = std::env::var(EXT_DIR_ENV).ok();
        let prev_ws = std::env::var(WORKSPACE_ENV).ok();
        // 缓存是进程级静态的：先清掉，免得拿到上一条用例留下的结论。
        clear_cache_for_tests();
        std::env::set_var(EXT_DIR_ENV, &root);

        // 1) 环境变量优先
        std::env::set_var(WORKSPACE_ENV, r"D:\UC\extensions\vr-garden\workspace");
        assert_eq!(current_workspace(), r"D:\UC\extensions\vr-garden\workspace");
        //    空白值要回落到 cwd（cwd 一定非空），不能把空串当工作区
        std::env::set_var(WORKSPACE_ENV, "   ");
        assert!(!current_workspace().trim().is_empty());

        // 2) 非花园目录 ⇒ 装了也不算"在花园里"
        std::env::set_var(WORKSPACE_ENV, r"D:\elsewhere\office");
        let a = scan_cached();
        assert!(a.installed, "扫到清单就是已安装");
        assert!(!a.in_garden_workspace(), "办公室目录不该判成花园");

        // 3) TTL 内换到花园工作区 ⇒ 必须立刻反映（这条不涉及 IO，冻住就是 bug）
        std::env::set_var(WORKSPACE_ENV, &garden_ws);
        let b = scan_cached();
        assert!(b.in_garden_workspace(), "同一 TTL 内换到花园工作区要立刻生效");

        // 收尾：把环境还原，别污染同进程后面的用例
        match prev_root {
            Some(v) => std::env::set_var(EXT_DIR_ENV, v),
            None => std::env::remove_var(EXT_DIR_ENV),
        }
        match prev_ws {
            Some(v) => std::env::set_var(WORKSPACE_ENV, v),
            None => std::env::remove_var(WORKSPACE_ENV),
        }
    }
}
