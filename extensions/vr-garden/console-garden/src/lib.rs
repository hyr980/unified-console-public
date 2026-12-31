//! 花园后端：把 VR 花园的现场事件送进各角色的宿主会话，
//! 再把角色的发言和动作变成 Unity 能执行的指令与资源。
//!
//! 模块归属（每个业务规则只有一个归属地）：
//! - [`protocol`] 对外类型，唯一正本，别人只读不改
//! - [`scene`] 花园实例、角色进出、状态副本与取景
//! - [`routing`] 听觉范围、中距离提醒、读权限与会话投递
//! - [`brake`] 防 AI 聊没完的 3/8/10 句刹车
//! - [`speech`] 转写、情绪、发言队列、合成与停播
//! - [`motion`] 动作索引、生成、重定向与播放资源
//! - [`models`] 子进程监管、健康检查与推理客户端
//! - [`store`] SQLite 状态与文件资源
//! - [`settings`] 四个运行时开关（3 个模型开关 + 并发模式）与持久化
//! - [`brief`] 事件 → 3～4 行人话简报
//! - [`utterance`] 一段发言的完整投递链（路由 → 刹车 → 简报 → 唤醒）
//! - [`wake_bridge`] `purpose="garden"` 唤醒直塞（走 console-shared 通用投递器）
//! - [`god_view`] 上帝视角事件流（与各 AI 自己的听觉视图分开）
//! - [`http`] 请求校验、转交业务、回包
//!
//! 并发模型：每个花园实例由一个状态循环串行接收现场事件、计时事件和后台任务结果。
//! 模型、重定向和磁盘大文件传输在循环外执行，完成后把结果投回。
//! 位置更新只保留最新快照，发言和执行结果按顺序处理。
//!
//! # 与改造前（`_fixa/pc-console`）的差别
//!
//! 这个包是 UC 4.0 的可选扩展，物理上独立于主仓 `rust/`：
//! - **没有**独立宿主绑定表、**没有** `/v1/hosts/*` 长轮询领事件那套机制。
//!   宿主不再主动来拉，改成花园**主动推** `purpose="garden"` 唤醒
//!   （见 [`wake_bridge`]）。绑定关系归 UC 控制面（`bindings.json`），
//!   这个进程只读不写。
//! - `/v1/scene/*` **保留**（Unity 联调用），`store.rs` **保留**，
//!   扁平读写端点 **保留**（供 console-mcp 的 `garden_read` / `garden_write`）。
//! - 四个运行时开关可查可切可持久化（见 [`settings`]）。

pub mod atomic_file;
pub mod audio_dedup;
pub mod auth;
pub mod brake;
pub mod board_svg;
pub mod brief;
pub mod cards;
pub mod god_view;
pub mod http;
pub mod map_render;
pub mod members;
pub mod models;
pub mod motion;
pub mod protocol;
pub mod random_wake;
pub mod retarget;
pub mod routing;
pub mod scene;
pub mod settings;
pub mod speech;
pub mod speech_pump;
pub mod store;
pub mod address;
pub mod ops;
pub mod timeline;
pub mod utterance;
pub mod voices;
pub mod wake_bridge;

use std::path::{Path, PathBuf};

/// 默认端口。蓝图 §二 定的，`GARDEN_PORT` 可覆盖。
pub const DEFAULT_PORT: u16 = 19390;

/// 默认监听地址：**只允许回环**。
///
/// ⚠️ 这不是洁癖：改造前这个进程没有任何鉴权面（`/v1/write` 谁调都能让角色开口、
///    `/v1/debug/*` 还能伪造玩家在场）。绑 `0.0.0.0` 等于把花园的控制权
///    交给整个局域网。
///
/// **阶段 B（2026-12-14）起有例外**：supervisor 读到 `switches.json` 的
/// `lanEnabled = true` 时会注入 `GARDEN_LISTEN_HOST=0.0.0.0`，让 VR 头显能连。
/// 那条路径的前提是 [`crate::auth`] 那套「本机 / 局域网未握手 / 局域网已握手」
/// 三层分级已经建起来了 —— 没有鉴权面时**绝不能**这么绑。
pub const BIND_HOST: &str = "127.0.0.1";

/// 监听地址来源：环境变量 `GARDEN_LISTEN_HOST`，缺省 [`BIND_HOST`]。
///
/// ⚠️ 只认 `127.0.0.1` 与 `0.0.0.0` 两个值，别的一律落回环并 warn。
///    为什么不做"认任意 IP"：绑到某个具体网卡地址在换网络后会静默连不上，
///    而那种故障表现为"VR 连不上"，排查时会先怀疑防火墙、再怀疑端口，
///    最后才发现是个写死的 IP。要么回环、要么全网卡，两个选项够了。
fn env_listen_host() -> String {
    match std::env::var("GARDEN_LISTEN_HOST") {
        Ok(v) => {
            let v = v.trim().to_string();
            match v.as_str() {
                "0.0.0.0" => v,
                "" | "127.0.0.1" => BIND_HOST.to_string(),
                other => {
                    tracing::warn!(
                        "GARDEN_LISTEN_HOST={other} 不认识（只认 127.0.0.1 / 0.0.0.0），\
                         按回环处理"
                    );
                    BIND_HOST.to_string()
                }
            }
        }
        Err(_) => BIND_HOST.to_string(),
    }
}

/// 服务启动所需的全部配置。**已解析完**：环境变量优先，其次 TOML，最后是
/// 相对扩展目录推导出来的缺省值。
#[derive(Debug, Clone)]
pub struct Config {
    /// HTTP 监听地址，如 127.0.0.1:19390。
    pub listen: String,
    /// SQLite 与资源目录的根（`garden.db` 落在这里）。
    pub data_dir: PathBuf,
    /// 三家花园长会话共用的工作目录（`purpose="garden"` 绑定的 workspace）。
    pub workspace_dir: PathBuf,
    /// 模型权重目录。本项目只把它传下去，不自己读文件。
    pub models_dir: PathBuf,
    /// 三个 Python worker 所在目录。
    pub workers_dir: PathBuf,
    /// UC 数据根（里面是 `control/bindings.json` 与 `control/internal.token`）。
    pub console_data_root: PathBuf,
    /// 各模型子进程的启动参数。
    pub models: models::ModelConfig,
    /// 队列容量与超时。
    pub limits: Limits,
}

impl Config {
    /// 从「环境变量 + 可选 TOML + 扩展目录」合并出配置。
    ///
    /// 优先级：**环境变量 > TOML > 推导缺省值**。
    ///
    /// 为什么环境变量最高：`console-supervisor` 拉起这个进程时会把
    /// `GARDEN_PORT` / `GARDEN_DATA_DIR` / `CONSOLE_DATA_ROOT` 注进来，
    /// 那几个值是 UC 侧算好的权威值。TOML 是给人手改的回退，
    /// 不该盖掉 supervisor 的注入。
    pub fn resolve(file_cfg: Option<FileConfig>, extension_root: &Path) -> Self {
        let f = file_cfg.unwrap_or_default();

        let port = env_port().unwrap_or_else(|| {
            // 兜底顺序：TOML 里的 listen 端口 → 默认 19390。
            f.listen
                .as_deref()
                .and_then(parse_port)
                .unwrap_or(DEFAULT_PORT)
        });

        let data_dir = env_path("GARDEN_DATA_DIR")
            .or_else(|| {
                f.data_dir
                    .as_ref()
                    .map(|p| resolve_relative(p, extension_root))
            })
            .unwrap_or_else(|| extension_root.join("data"));
        let workspace_dir = env_path("GARDEN_WORKSPACE_DIR")
            .or_else(|| {
                f.workspace_dir
                    .as_ref()
                    .map(|p| resolve_relative(p, extension_root))
            })
            .unwrap_or_else(|| extension_root.join("workspace"));
        let models_dir = env_path("GARDEN_MODELS_DIR")
            .or_else(|| {
                f.models_dir
                    .as_ref()
                    .map(|p| resolve_relative(p, extension_root))
            })
            .unwrap_or_else(|| extension_root.join("models"));
        let workers_dir = env_path("GARDEN_WORKERS_DIR")
            .or_else(|| {
                f.workers_dir
                    .as_ref()
                    .map(|p| resolve_relative(p, extension_root))
            })
            .unwrap_or_else(|| extension_root.join("workers"));
        let console_data_root = env_path("CONSOLE_DATA_ROOT")
            .unwrap_or_else(|| guess_console_data_root(extension_root));

        // 2026-12-16（任务 3.2）：**未开 VR 模式时只绑本机 127.0.0.1**。
        // 即便 GARDEN_LISTEN_HOST=0.0.0.0（例如上一次开过 VR 留下的环境变量），
        // 只要 `data/switches.json` 里 vrMode 不是 true，就强制回环，不对外开局域网端口。
        let listen_host = effective_listen_host(&env_listen_host(), &data_dir);

        // ⚠️ 先把子进程配置算出来：`into_model_config` 要借用这两个目录，
        //    而它们在下面的结构体字面量里已经被移进字段了。
        let models = f.models.into_model_config(&workers_dir, &models_dir);

        Self {
            listen: format!("{}:{port}", listen_host),
            data_dir,
            workspace_dir,
            models_dir,
            workers_dir,
            console_data_root,
            models,
            limits: f.limits,
        }
    }

    /// `bindings.json` 所在目录（UC 控制面）。
    pub fn control_dir(&self) -> PathBuf {
        self.console_data_root.join("control")
    }

    /// 内部凭条。
    ///
    /// 取值顺序：**`CONSOLE_INTERNAL_TOKEN` 环境变量 > `CONSOLE_DATA_ROOT/control/internal.token` 文件**。
    ///
    /// ⚠️ 两条路都要认，而且环境变量优先。`console-supervisor/src/extensions.rs:655`
    /// 拉起本进程时会把凭条**直接注进来**（`CONSOLE_INTERNAL_TOKEN`），
    /// 那边不一定同时在同一个 data_root 落下 token 文件；
    /// 只读文件就会拿空串，于是**所有花园唤醒都静默记 silent**——
    /// 表现是「AI 从来不醒」，但一点报错都没有。这类故障最难查。
    ///
    /// 读不到就返回空串，由调用方如实报 silent（不假装送达）。
    pub fn internal_token(&self) -> String {
        std::env::var("CONSOLE_INTERNAL_TOKEN")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| console_shared::env::read_internal_token(&self.console_data_root))
    }
}

/// 队列上限与超时。满载时回业务忙碌，由调用方决定是否重试。
///
/// **每个字段都必须有真实消费点。** 配了不生效比没配更坏：调了配置、
/// 行为没变，排查时第一个被排除的恰恰是配置本身。
///
/// 字段名是 camelCase，跟 `config.example.toml` 里的写法一致。
/// 同时接受 snake_case 别名——踩过的坑：这个结构体起初没写
/// `rename_all`，而示例配置写的是 `longPollMs`，于是整个 `[limits]` 段
/// 被当成未知字段**静默忽略**，全都用默认值。表现是「配了 300ms 长轮询，
/// 实际等了 25 秒」，而且要翻好几层代码才看得出是配置根本没读进去。
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Limits {
    /// 发言队列容量。消费点：`/v1/write` 受理前判满。
    #[serde(alias = "speech_queue")]
    pub speech_queue: usize,
    /// 动作生成队列容量。
    ///
    /// 消费点：`/v1/write` 里的动作受理，在途作业数达到上限回 `busy`。
    #[serde(alias = "motion_queue")]
    pub motion_queue: usize,
    /// 长轮询单次等待上限（毫秒）。
    ///
    /// 消费点：`GET /v1/scene/commands` —— Unity 没有新指令时挂起到这个上限。
    /// 设为 0 表示不挂起（立即返回）。
    ///
    /// ⚠️ 改造前这个字段同时管宿主事件流的长轮询；那套机制已拆，
    ///    现在只剩 Unity 指令这一条消费点。
    #[serde(alias = "long_poll_ms")]
    pub long_poll_ms: u64,
    /// 单次模型推理超时（毫秒）。消费点：子进程适配器的默认超时。
    #[serde(alias = "model_timeout_ms")]
    pub model_timeout_ms: u64,
    /// 子进程连续失败多少次后停止重启。消费点：`Supervisor::mark_failed`。
    #[serde(alias = "max_restarts")]
    pub max_restarts: u32,
    /// 去重表保留多少条。
    ///
    /// 消费点：`Store::prune` 的定时任务。去重只对「刚刚发生、可能重发」
    /// 的事件有意义；留几万条足够覆盖任何合理的重试窗口。
    #[serde(alias = "event_retention")]
    pub event_retention: usize,
    /// 每个角色保留多少条已回执的历史。
    ///
    /// 消费点同上。未回执的一条都不清——那是还没送到宿主手里的。
    #[serde(alias = "history_retention")]
    pub history_retention: usize,
    /// 多久清一次旧数据（秒）。0 表示不清。
    #[serde(alias = "prune_interval_secs")]
    pub prune_interval_secs: u64,
    /// 上帝视角事件流在内存里保留多少条。
    ///
    /// 消费点：[`god_view::GodView::push`] 的环形缓冲容量。
    ///
    /// ⚠️ 为什么只放内存不落库：这条流是**调试视图**，给老板看「刚才那几分钟
    ///    到底发生了什么」。真正需要长期留存的是「某个 AI 当时感知到了什么」，
    ///    那在 `host_history` 表里（逐角色、按 seq、重启后仍在）。
    ///    两件事混成一张表会让「调试」和「证据」都变糊。
    #[serde(alias = "god_view_capacity")]
    pub god_view_capacity: usize,
    /// 允许同时保留的活跃花园实例上限（0 = 不限）。不删除现有实例。
    #[serde(alias = "max_scenes")]
    pub max_scenes: usize,
    /// 每分钟允许新建花园实例上限（0 = 不限）。
    #[serde(alias = "max_scene_creates_per_minute")]
    pub max_scene_creates_per_minute: usize,
    /// 待确认指令在内存队列中的过期时间（秒；0 = 不过期）。
    #[serde(alias = "pending_command_ttl_secs")]
    pub pending_command_ttl_secs: u64,
    /// 待确认指令队列软上限（0 = 不限；满载时不丢弃仍有效命令）。
    #[serde(alias = "pending_command_capacity")]
    pub pending_command_capacity: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            speech_queue: 256,
            motion_queue: 64,
            long_poll_ms: 25_000,
            model_timeout_ms: 60_000,
            max_restarts: 3,
            event_retention: 20_000,
            history_retention: 2_000,
            prune_interval_secs: 600,
            god_view_capacity: 2_000,
            max_scenes: 16,
            max_scene_creates_per_minute: 20,
            pending_command_ttl_secs: 300,
            pending_command_capacity: 256,
        }
    }
}

impl Limits {
    /// 长轮询实际等待时长。0 与过大值都夹到合理区间：
    /// 0 会让客户端疯狂空转，太长会让断线迟迟发现不了。
    pub fn long_poll_duration(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.long_poll_ms.min(60_000))
    }
}

/// TOML 文件的形状（跟 `config.example.toml` 一一对应）。
///
/// 单独一个结构体的理由：`Config` 里那几个路径字段是**已解析的绝对路径**，
/// 不能直接拿来 `Deserialize`——否则「TOML 里写相对路径」这件事就没地方
/// 相对谁了。这里只装文件里原样写的东西，解析留到 [`Config::resolve`]。
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FileConfig {
    /// 兼容旧写法：`listen = "127.0.0.1:19390"`。只取其中的端口。
    #[serde(alias = "listen")]
    pub listen: Option<String>,
    #[serde(alias = "data_dir")]
    pub data_dir: Option<PathBuf>,
    #[serde(alias = "workspace_dir")]
    pub workspace_dir: Option<PathBuf>,
    #[serde(alias = "models_dir")]
    pub models_dir: Option<PathBuf>,
    #[serde(alias = "workers_dir")]
    pub workers_dir: Option<PathBuf>,
    pub models: FileModelConfig,
    pub limits: Limits,
}

/// TOML 里的 `[models.*]` 段。
///
/// 跟 [`models::ModelConfig`] 的区别：这里 `program` 允许写**相对 workers 目录**
/// 的名字（如 `"speech_input/main.py"`），也允许写绝对路径，解析时才定。
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FileModelConfig {
    pub speech_output: FileWorkerConfig,
    pub motion: FileWorkerConfig,
    pub speech_input: FileWorkerConfig,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FileWorkerConfig {
    #[serde(alias = "program")]
    pub program: Option<String>,
    #[serde(alias = "args")]
    pub args: Vec<String>,
    #[serde(alias = "cwd")]
    pub cwd: Option<String>,
    #[serde(alias = "enabled")]
    pub enabled: Option<bool>,
    #[serde(alias = "timeout_ms")]
    pub timeout_ms: u64,
}

impl FileModelConfig {
    fn into_model_config(self, workers_dir: &Path, models_dir: &Path) -> models::ModelConfig {
        let conv = |w: FileWorkerConfig| models::WorkerConfig {
            program: w.program.map(|p| {
                // 相对路径一律按 workers 目录解析：配置里写 `speech_input/main.py`
                // 比写死一整条绝对路径更能随包搬。
                let cand = workers_dir.join(&p);
                if Path::new(&p).is_absolute() || cand.exists() {
                    cand.to_string_lossy().to_string()
                } else {
                    p
                }
            }),
            args: w
                .args
                .into_iter()
                // 参数里的 `{models}` 占位符换成真实模型目录：权重是用户自己放的，
                // 路径不可能在仓库里写死。
                .map(|a| a.replace("{models}", &models_dir.to_string_lossy()))
                .collect(),
            cwd: w.cwd,
            // ⚠️ 这里**故意把默认值写成 false**，不是 `default_enabled()`。
            //    原 pc-console 的 `WorkerConfig::default().enabled` 是 true。
            //    但这个扩展的红线是「3 个重型模型子进程默认全部关」，
            //    而且真正的开关在下游 [`settings::Switches`] 又过一道
            //    （见 `http::state::AppState::new`）。两道都关着才叫「默认不拉起」。
            enabled: w.enabled.unwrap_or(false),
            timeout_ms: w.timeout_ms,
        };
        models::ModelConfig {
            speech_output: conv(self.speech_output),
            motion: conv(self.motion),
            speech_input: conv(self.speech_input),
        }
    }
}

/// 实际监听主机：请求了 `0.0.0.0` 但 vrMode 未开 ⇒ 强制回环（2026-12-16，任务 3.2）。
///
/// 规则：
///   · raw_host != "0.0.0.0" ⇒ 原样（只可能 127.0.0.1 或非法值已被 env_listen_host 收成回环）；
///   · raw_host == "0.0.0.0" 且 `switches.json` 的 `vrMode == true` ⇒ "0.0.0.0"（允许局域网）；
///   · 否则 ⇒ 127.0.0.1（不开放局域网端口）。
pub fn effective_listen_host(raw_host: &str, data_dir: &Path) -> String {
    if raw_host == "0.0.0.0" && !switches_vr_mode_in(data_dir) {
        tracing::warn!(
            "GARDEN_LISTEN_HOST=0.0.0.0 但 vrMode 未开启：按开关只绑本机 {BIND_HOST}（不开放局域网）"
        );
        BIND_HOST.to_string()
    } else if raw_host == "0.0.0.0" {
        "0.0.0.0".to_string()
    } else {
        BIND_HOST.to_string()
    }
}

/// 读 `<data_dir>/switches.json` 的 `vrMode`（读不到/坏文件按 false = 只回环）。
///
/// 2026-12-16：与 [`Config::resolve`] 的监听地址判定配套，供单测直接验证。
pub fn switches_vr_mode_in(data_dir: &Path) -> bool {
    let path = data_dir.join("switches.json");
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("vrMode").and_then(|b| b.as_bool()))
        .unwrap_or(false)
}

/// 找扩展根目录：从 exe 往上找带 `extension.json` 的那一层。
///
/// 三种常见位置都要能认（蓝图 §二 的目录布局 + 开发态）：
/// ```text
/// <uc>/extensions/vr-garden/console-garden.exe                    ← 分发形态
/// <uc>/extensions/vr-garden/console-garden/target/release/xx.exe  ← cargo 构建
/// <uc>/extensions/vr-garden/console-garden/target/debug/xx.exe
/// ```
/// 判据是「哪一层有 `extension.json`」，不是数层数——数层数在第三种位置上
/// 会因为 profiles 之类的中间目录而错位。
pub fn find_extension_root() -> PathBuf {
    let start = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));

    let mut cur = start.as_path();
    for _ in 0..6 {
        if cur.join("extension.json").exists() {
            return cur.to_path_buf();
        }
        match cur.parent() {
            Some(p) => cur = p,
            None => break,
        }
    }
    // 一个都没找到（比如二进制被拷到别处单独跑）：退回 exe 同级，
    // 这样至少 data/ 会落在「用户以为的那个地方」，而不是仓根深处。
    start
}

/// 猜 UC 数据根。**只在没有 `CONSOLE_DATA_ROOT` 时才走这里**。
///
/// 顺序：
/// 1. `<扩展根>/../../local/data`（仓检出形态）——`../..` 就是 UC 根；
/// 2. `console_shared::env::LocalLayout::from_env()`（安装包/便携包的判据在那边）；
/// 3. 相对扩展根兜一个 `<扩展根>/uc-data`，保证「啥也没配」也能起来。
fn guess_console_data_root(extension_root: &Path) -> PathBuf {
    let uc_root = extension_root
        .parent()
        .and_then(|p| p.parent())
        .map(Path::to_path_buf);
    if let Some(root) = uc_root.as_ref() {
        let local = root.join("local");
        // 认两种证据：已经有 local/，或者这是一份源码仓（rust/Cargo.toml 在）。
        if local.is_dir() || root.join("rust").join("Cargo.toml").exists() {
            return local.join("data");
        }
    }
    let layout = console_shared::env::LocalLayout::from_env();
    if layout.data_root.is_dir() {
        return layout.data_root;
    }
    extension_root.join("uc-data")
}

/// 读环境变量里的端口。非法值直接忽略（**不 panic**：一个拼错的环境变量
/// 不该让整个服务起不来），落到默认端口。
fn env_port() -> Option<u16> {
    std::env::var("GARDEN_PORT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .and_then(|s| parse_port(&s))
}

fn parse_port(s: &str) -> Option<u16> {
    // 接受 `"19390"` 也接受 `"127.0.0.1:19390"`。
    let tail = s.rsplit(':').next().unwrap_or(s);
    tail.trim().parse::<u16>().ok().filter(|p| *p > 0)
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn resolve_relative(p: &Path, base: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

/// 读 TOML 配置。文件不存在返回 `None`（**不是错误**：supervisor 拉起时
/// 通常一个配置文件都不给，全靠环境变量）。
pub fn load_file_config(path: &Path) -> Result<Option<FileConfig>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}：{e}", path.display()))?;
    toml::from_str(&text)
        .map(Some)
        .map_err(|e| format!("{} 解析失败：{e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 任务 3.2（2026-12-16）：未开 VR 模式时，即使要求 0.0.0.0 也只能绑回环；
    /// vrMode=true 时才允许局域网监听；普通回环原样。
    #[test]
    fn effective_listen_host_requires_vr_mode_for_lan() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path();
        // 没有 switches.json ⇒ 只回环
        assert_eq!(effective_listen_host("0.0.0.0", dir), "127.0.0.1");
        // vrMode=false ⇒ 只回环
        std::fs::write(dir.join("switches.json"), r#"{"lanEnabled":true,"vrMode":false}"#).unwrap();
        assert_eq!(effective_listen_host("0.0.0.0", dir), "127.0.0.1");
        // vrMode=true ⇒ 允许 0.0.0.0
        std::fs::write(dir.join("switches.json"), r#"{"lanEnabled":true,"vrMode":true}"#).unwrap();
        assert_eq!(effective_listen_host("0.0.0.0", dir), "0.0.0.0");
        // 任何时候给 127.0.0.1 都只是回环
        assert_eq!(effective_listen_host("127.0.0.1", dir), "127.0.0.1");
        // 坏文件按 vrMode=false
        std::fs::write(dir.join("switches.json"), "{ bad").unwrap();
        assert_eq!(effective_listen_host("0.0.0.0", dir), "127.0.0.1");
    }

    /// 示例配置必须能解析，且每个 `[limits]` 字段都真的落到对应字段上。
    ///
    /// 守的正是「配了不生效」那个坑：`Limits` 起初没写 `rename_all`，
    /// 而示例配置写的是 `longPollMs` 这种 camelCase，于是整段被静默忽略、
    /// 全用默认值。
    ///
    /// **这条不够狠**：示例里的值和默认值恰好相同，所以「没读进去」也照样过。
    /// 真正的区分力在下一条 `changed_limit_values_flow_through`——那条用非默认值。
    #[test]
    fn example_config_parses_and_covers_every_limit() {
        let text = include_str!("../config.example.toml");
        let cfg: FileConfig = toml::from_str(text).expect("示例配置必须能解析");

        // 示例文件本身要覆盖到每个开关名，否则「翻配置发现没有这一项」。
        for key in [
            "speechQueue",
            "motionQueue",
            "longPollMs",
            "modelTimeoutMs",
            "maxRestarts",
            "eventRetention",
            "historyRetention",
            "pruneIntervalSecs",
            "godViewCapacity",
            "maxScenes",
            "maxSceneCreatesPerMinute",
            "pendingCommandTtlSecs",
            "pendingCommandCapacity",
        ] {
            assert!(
                text.contains(key),
                "config.example.toml 少了 {key}，示例和正本脱节了"
            );
        }
        let _ = (
            cfg.limits.speech_queue,
            cfg.limits.motion_queue,
            cfg.limits.long_poll_ms,
            cfg.limits.model_timeout_ms,
            cfg.limits.max_restarts,
            cfg.limits.event_retention,
            cfg.limits.history_retention,
            cfg.limits.prune_interval_secs,
            cfg.limits.god_view_capacity,
            cfg.limits.max_scenes,
            cfg.limits.max_scene_creates_per_minute,
            cfg.limits.pending_command_ttl_secs,
            cfg.limits.pending_command_capacity,
        );
    }

    /// 示例配置的 `[limits]` 换成非默认值后，读出来必须跟着变。
    ///
    /// 上一条只证明「能解析」，这条证明「真映射到字段上」——
    /// 两个字段名写串了、或者写了 `#[serde(skip)]`，只有这条能抓到。
    #[test]
    fn changed_limit_values_flow_through() {
        let text = r#"
[limits]
longPollMs = 300
motionQueue = 7
eventRetention = 123
historyRetention = 45
pruneIntervalSecs = 9
godViewCapacity = 77
"#;
        let cfg: FileConfig = toml::from_str(text).expect("该能解析");
        assert_eq!(cfg.limits.long_poll_ms, 300, "longPollMs 没读进来");
        assert_eq!(cfg.limits.motion_queue, 7, "motionQueue 没读进来");
        assert_eq!(cfg.limits.event_retention, 123);
        assert_eq!(cfg.limits.history_retention, 45);
        assert_eq!(cfg.limits.prune_interval_secs, 9);
        assert_eq!(cfg.limits.god_view_capacity, 77);
        // 没写的用默认值，不是 0。
        assert_eq!(cfg.limits.speech_queue, 256);
        assert_eq!(cfg.limits.max_scenes, 16);
        assert_eq!(cfg.limits.max_scene_creates_per_minute, 20);
        assert_eq!(cfg.limits.pending_command_ttl_secs, 300);
        assert_eq!(cfg.limits.pending_command_capacity, 256);
    }

    /// snake_case 写法也要能用（`#[serde(alias)]` 的效果）。
    #[test]
    fn snake_case_limit_names_still_work() {
        let text = r#"
[limits]
long_poll_ms = 42
max_restarts = 9
"#;
        let cfg: FileConfig = toml::from_str(text).expect("该能解析");
        assert_eq!(cfg.limits.long_poll_ms, 42);
        assert_eq!(cfg.limits.max_restarts, 9);
    }

    /// 长轮询时长要夹上限：配置成一天就等于永不返回，断线也发现不了。
    #[test]
    fn long_poll_duration_is_clamped() {
        let zero = Limits {
            long_poll_ms: 0,
            ..Limits::default()
        };
        assert_eq!(
            zero.long_poll_duration(),
            std::time::Duration::from_millis(0)
        );

        let huge = Limits {
            long_poll_ms: 86_400_000,
            ..Limits::default()
        };
        assert_eq!(
            huge.long_poll_duration(),
            std::time::Duration::from_millis(60_000),
            "超大值该被夹到 60 秒"
        );
    }

    /// 端口解析：裸端口与 `host:port` 都认，0 和不合法值都不认。
    #[test]
    fn port_parsing_accepts_both_forms_and_rejects_junk() {
        assert_eq!(parse_port("19390"), Some(19390));
        assert_eq!(parse_port("127.0.0.1:19390"), Some(19390));
        assert_eq!(parse_port(" 19390 "), Some(19390));
        assert_eq!(parse_port("0"), None, "端口 0 视为没配");
        assert_eq!(parse_port("abc"), None);
        assert_eq!(parse_port(""), None);
    }

    /// **绑死回环**：不管 TOML 里写 0.0.0.0 还是 ::，最终 listen 必须是 127.0.0.1。
    ///
    /// 这条是安全判据，不能只当注释。改造前的 `listen` 是原样从 TOML 用的，
    /// 照搬过来就等于允许把无鉴权接口暴露到局域网。
    #[test]
    fn listen_is_always_loopback_even_if_config_says_otherwise() {
        let cfg: FileConfig = toml::from_str(
            r#"
listen = "0.0.0.0:12345"
"#,
        )
        .unwrap();
        let resolved = Config::resolve(Some(cfg), Path::new("X:/ext"));
        assert_eq!(resolved.listen, format!("{BIND_HOST}:12345"));
        assert!(
            resolved.listen.starts_with("127.0.0.1:"),
            "实际：{}",
            resolved.listen
        );
    }

    /// 一个配置文件都不给时也要能起来，且目录落在扩展目录下。
    #[test]
    fn missing_config_falls_back_to_extension_relative_dirs() {
        let ext = Path::new("X:/uc/extensions/vr-garden");
        let resolved = Config::resolve(None, ext);
        assert_eq!(resolved.data_dir, ext.join("data"));
        assert_eq!(resolved.workspace_dir, ext.join("workspace"));
        assert_eq!(resolved.models_dir, ext.join("models"));
        assert_eq!(resolved.workers_dir, ext.join("workers"));
        assert!(resolved.listen.starts_with("127.0.0.1:"));
        // 三个模型模块的缺省 enabled 必须是 false —— 这是「默认不拉起 worker」的第一道闸。
        assert!(
            !resolved.models.speech_output.enabled,
            "speech_output 默认必须关"
        );
        assert!(!resolved.models.motion.enabled, "motion 默认必须关");
        assert!(
            !resolved.models.speech_input.enabled,
            "speech_input 默认必须关"
        );
    }

    /// `{models}` 占位符要换成真实模型目录，否则用户没法把权重放别处。
    ///
    /// ⚠️ 断言不能直接比字符串：`Path::join` 在 Windows 上产出 `X:/ext\models`，
    ///    而配置里占位符后面紧跟的是 `/speech_input`，于是最终串是混合分隔符
    ///    （`X:/ext\models/speech_input`）。Windows API 两种都认，但按字面比
    ///    字符串会让这条测试在 Windows 上假失败、在 Linux 上假通过——
    ///    那种「换台机器就绿」的测试比没有更糟。这里按路径分段比。
    #[test]
    fn model_args_expand_the_models_placeholder() {
        let cfg: FileConfig = toml::from_str(
            r#"
[models.speechInput]
program = "speech_input/main.py"
args = ["--model", "{models}/speech_input"]
"#,
        )
        .unwrap();
        let ext = Path::new("X:/ext");
        let resolved = Config::resolve(Some(cfg), ext);
        assert_eq!(resolved.models.speech_input.args.len(), 2);
        assert_eq!(resolved.models.speech_input.args[0], "--model");
        // 展开后的路径必须指向 <ext>/models/speech_input，分隔符不管。
        let got = &resolved.models.speech_input.args[1];
        let segs: Vec<&str> = got.split(['/', '\\']).filter(|s| !s.is_empty()).collect();
        assert_eq!(
            segs,
            vec!["X:", "ext", "models", "speech_input"],
            "实际展开成：{got}"
        );
        assert!(!got.contains("{models}"), "占位符必须被替换掉");
    }
}
