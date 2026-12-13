//! 共享状态、实例运行态与错误回包。
//!
//! # 与改造前的差别（**删了什么、为什么**）
//!
//! 原 `http/state.rs` 里 `SceneRuntime` 带着一整套「等宿主来拉」的设施：
//!
//! | 删掉的 | 原来干什么 | 为什么删 |
//! | --- | --- | --- |
//! | `host_streams: HashMap<String, HostStream>` | 每个角色的未回执事件内存副本 | 宿主不再来拉，改主动推；这份副本没有消费方了 |
//! | `host_notifies` / `notify_host` / `host_notifier` / `peek_host_notifier` | 长轮询挂起用的 `Notify` | 同上，跟着 `host_streams` 一起废 |
//! | `push_host_event` / `host_event_queue` / `host_event_queue_clamped` | 往那个副本里塞事件 | 同上 |
//! | `last_event_result` / `EventBatchResult` | 给宿主回执核对用的中间值 | 从来没有读方（只有写方），是死字段 |
//!
//! **保留**的：`scene` / `speech` / `motion` / `pending_commands` /
//! `command_notify`（Unity 指令长轮询是**另一件事**，Unity 确实要来拉，
//! 而且 `GET /v1/scene/commands` 是蓝图点名要保留给联调的）。
//!
//! 新增：`brake`（3/8/10 句刹车状态）、`slots`（并发槽位）。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use serde::Deserialize;

use crate::protocol::{CommandBody, ErrorCode, ErrorPayload, SceneCommand, kind};
use crate::routing::DialogueTracker;
use crate::scene::SceneInstance;
use crate::settings::{SwitchStore, Switches};
use crate::speech::SpeechQueue;
use crate::store::Store;

/// 模型适配器。测试注入假实现，生产注入真子进程客户端。
///
/// 用 `Option` 包着表示「还没接」：生产路径上没接时必须明确报不可用，
/// 不能拿假数据顶上去。
pub type SharedAdapter = Arc<dyn crate::models::ModelAdapter>;

/// 服务共享状态。
pub struct AppState {
    pub limits: crate::Limits,
    pub store: Mutex<Store>,
    /// 按 sceneRunId 索引的活跃花园实例。
    pub scenes: Mutex<HashMap<String, SceneRuntime>>,
    /// 按 sceneRunId 索引的对话窗口集合。静默超时独立于实例存活。
    pub dialogues: Mutex<HashMap<String, DialogueTracker>>,
    /// 模型适配器。`None` 表示没接模型，相关能力要明确回报不可用。
    pub adapter: Option<SharedAdapter>,
    /// 真正配置了子进程的模块。
    ///
    /// 为什么不能光看 `adapter.is_some()`：适配器本身总是存在，
    /// 但三个模块可能一个都没配 program。那种情况下「有适配器」
    /// 不等于「动作能力可用」——照 accepted 回就变成假成功了。
    pub configured_roles: Vec<crate::models::ModelRole>,
    /// 四个运行时开关（3 模型 + 并发模式）。
    pub switches: Mutex<SwitchStore>,
    /// UC 控制面：`bindings.json` 的读取入口。
    pub control: console_shared::store::ControlStore,
    /// 内部凭条（唤醒要用）。
    pub internal_token: String,
    /// 三家花园会话共用的工作目录。
    pub workspace_path: String,
    /// 上帝视角事件流。
    pub god: crate::god_view::GodView,
    /// 发唤醒用的 HTTP client。**共用一个**：每次投递新建 client 会
    /// 每次重开连接池、重启 TLS 握手，在高频唤醒下就是纯浪费。
    pub http: reqwest::Client,
}

impl AppState {
    /// 某个模型角色是否**既配了 program、开关又开着**。
    ///
    /// ⚠️ 两个判据都要过，缺一个就是假成功：
    /// - 只看 `configured_roles` ⇒ 用户把开关关掉了，但配置里还有 program，
    ///   于是照常拉起子进程——「默认全关」这条红线当场失效。
    /// - 只看开关 ⇒ 配置里没 program，开关开着也没进程可拉。
    pub fn has_role(&self, role: crate::models::ModelRole) -> bool {
        self.configured_roles.contains(&role) && self.switch_store().model_enabled(role)
    }

    /// 当前开关快照。
    pub fn switch_store(&self) -> std::sync::MutexGuard<'_, SwitchStore> {
        self.switches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn switches_now(&self) -> Switches {
        self.switch_store().get()
    }

    /// 检查某个模块的适配器可用。不可用时给出可诊断的错误。
    ///
    /// 错误包里 `Box<Response>`：`Response` 本身挺大，直接当 Err 变体会被
    /// clippy 判为 result_large_err。
    pub fn require_adapter(
        &self,
        role: crate::models::ModelRole,
        what: &str,
    ) -> Result<&SharedAdapter, Box<Response>> {
        let Some(adapter) = self.adapter.as_ref() else {
            return Err(Box::new(fail(
                StatusCode::SERVICE_UNAVAILABLE,
                ErrorCode::HostNotReady,
                format!("{what} 未接通：没有可用的模型适配器"),
            )));
        };
        // 先判开关，再判配置：用户能理解的是「你把开关关了」，
        // 报「没配 program」会让它去找一个根本不存在的配置文件。
        if !self.switch_store().model_enabled(role) {
            return Err(Box::new(fail(
                StatusCode::SERVICE_UNAVAILABLE,
                ErrorCode::HostNotReady,
                format!(
                    "{what} 未接通：开关 {} 是关的（默认关，需 POST /v1/config/switches 打开）",
                    role.as_str()
                ),
            )));
        }
        if !self.configured_roles.contains(&role) {
            return Err(Box::new(fail(
                StatusCode::SERVICE_UNAVAILABLE,
                ErrorCode::HostNotReady,
                format!(
                    "{what} 未接通：模型子进程 {} 没有配置 program",
                    role.as_str()
                ),
            )));
        }
        Ok(adapter)
    }

    /// 在场 AI 数。判据是「Unity 回报过 present=true 的角色数」。
    pub fn present_ai_count(&self) -> usize {
        let scenes = self.scenes.lock().expect("scenes 锁");
        scenes
            .values()
            .map(|rt| rt.scene.present.values().filter(|p| **p).count())
            .max()
            .unwrap_or(0)
    }

    /// 当前生效的槽位方案。
    pub fn slot_plan(&self) -> crate::settings::SlotPlan {
        let mode = self.switches_now().concurrency_mode;
        crate::settings::plan_slots(self.present_ai_count(), mode)
    }
}

/// 一个实例的运行态：现场 + 发言队列 + 待发指令 + 刹车。
pub struct SceneRuntime {
    pub scene: SceneInstance,
    pub speech: SpeechQueue,
    /// 动作作业调度（索引复用判断 + 在途作业计数）。
    pub motion: crate::motion::MotionScheduler,
    /// Unity 待领的指令，按到达顺序。
    pub pending_commands: Vec<SceneCommand>,
    /// 待领指令的唤醒器。长轮询在这里挂起，有新指令就唤醒。
    ///
    /// 用 `Arc<Notify>` 是因为 `Notify` 本身不能 clone，而长轮询必须在
    /// **释放锁之后**才能 await——要么克隆一个 Arc 出去，要么把锁整个带进 await
    /// （那样一次等待就堵死整个服务）。
    pub command_notify: Arc<tokio::sync::Notify>,
    /// 防 AI 聊没完的 3/8/10 句刹车状态。**按实例各持一份**：
    /// 两场花园并行时计数器不该互相影响。
    pub brake: crate::brake::SpeechBrake,
    /// 这个实例分配到几套运行槽位。
    ///
    /// ⚠️ 存下来而不是每次现算：它是「调度时点」的快照，
    /// 事后要能回答「这句为什么排在第 2 套」。现算会让历史记录随现场漂移。
    pub active_slots: usize,
}

impl SceneRuntime {
    pub fn new(
        scene: SceneInstance,
        speech_capacity: usize,
        active_slots: usize,
    ) -> Self {
        Self {
            scene,
            speech: SpeechQueue::new(speech_capacity),
            motion: crate::motion::MotionScheduler::new(),
            pending_commands: Vec::new(),
            command_notify: Arc::new(tokio::sync::Notify::new()),
            brake: crate::brake::SpeechBrake::new(),
            active_slots,
        }
    }

    /// 下发一条指令给 Unity。**ID 由外部传入**（来自 store 计数器），
    /// 保证重启后不复用。
    pub fn push_command(
        &mut self,
        id: String,
        body: CommandBody,
        reply_id: Option<String>,
    ) -> SceneCommand {
        let cmd = SceneCommand {
            id,
            reply_id,
            time: crate::protocol::now_rfc3339(),
            body,
        };
        self.pending_commands.push(cmd.clone());
        // 叫醒正在长轮询等指令的 Unity。
        self.command_notify.notify_waiters();
        cmd
    }

    /// 直接追加已经建好的指令（来自落库回填、发言泵等路径），并叫醒长轮询。
    pub fn append_command(&mut self, cmd: SceneCommand) {
        self.pending_commands.push(cmd);
        self.command_notify.notify_waiters();
    }

    /// 移除一条已到终态的指令，返回它（供调用方关联发言）。
    pub fn remove_command(&mut self, command_id: &str) -> Option<SceneCommand> {
        let idx = self
            .pending_commands
            .iter()
            .position(|c| c.id == command_id)?;
        Some(self.pending_commands.remove(idx))
    }

    /// 推进一步发言队列：该合成去合成，该播的下发成指令。
    ///
    /// 调用方必须已经持有 store 锁（要分配指令 ID 并落盘）。
    /// 返回 `(已下发的指令, 需要锁外执行的合成任务)`。
    ///
    /// **合成的真正推理不在这里做**：这里只把「要合成哪几条」挑出来，
    /// 调用方解锁后再去 await 模型，否则整个服务会被一次推理堵死。
    pub fn pump_speech(
        &mut self,
        scene_run_id: &str,
        store: &mut Store,
    ) -> (Vec<SceneCommand>, Vec<crate::speech_pump::SynthesisJob>) {
        let mut counter = || match store.next_counter(scene_run_id, "command") {
            Ok(n) => format!("cmd-{n}"),
            Err(e) => {
                tracing::error!("指令计数器不可用（{e}），退回时间戳 ID");
                format!("cmd-{}", uuid_like())
            }
        };
        let mut pump = crate::speech_pump::Pump {
            scene_run_id,
            next_command_id: &mut counter,
        };
        let outcome = pump.tick(&mut self.speech);

        for cmd in &outcome.commands {
            if let Err(e) = store.upsert_command(
                scene_run_id,
                &cmd.id,
                cmd.reply_id.as_deref(),
                &serde_json::to_string(cmd).unwrap_or_default(),
            ) {
                tracing::error!("指令 {} 落库失败：{e}", cmd.id);
            }
        }
        crate::speech_pump::persist_changes(store, &outcome.changed_replies);

        self.pending_commands
            .extend(outcome.commands.iter().cloned());
        if !outcome.commands.is_empty() {
            // 发言泵也会产出播放指令，同样要叫醒长轮询。
            self.command_notify.notify_waiters();
        }
        (outcome.commands, outcome.to_synthesize)
    }
}

/// 统一错误回包：`error` 类型的信封 + 结构化错误。
pub fn fail(status: StatusCode, code: ErrorCode, message: impl Into<String>) -> Response {
    let payload = ErrorPayload::new(code, message);
    let env = crate::protocol::Envelope::in_scene(
        format!("err-{}", uuid_like()),
        kind::ERROR,
        "service",
        payload,
    );
    (status, Json(env)).into_response()
}

pub fn bad_request(msg: impl Into<String>) -> Response {
    fail(StatusCode::BAD_REQUEST, ErrorCode::BadRequest, msg)
}

/// 不引入 uuid 依赖，用时间戳 + 计数器做个够用的唯一串。
pub fn uuid_like() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    format!(
        "{}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_micros())
            .unwrap_or(0),
        n
    )
}

/// 启动 HTTP 服务。
///
/// 地址由调用方给（`Config::listen` 已经强制成 `127.0.0.1`），
/// 这里不再有第二个决定绑哪的入口。
pub async fn serve(state: Arc<AppState>, listen: &str) -> std::io::Result<()> {
    let app = router(state);
    let listener = tokio::net::TcpListener::bind(listen).await?;
    tracing::info!("监听 {listen}");
    axum::serve(listener, app).await
}

use super::{assets, debug, scene, status, tools};

/// 组装路由。测试可直接用它起内存服务。
///
/// # 路由清单（哪些是保留的、哪些是新加的，对照蓝图 §三.5）
///
/// | 路由 | 状态 |
/// | --- | --- |
/// | `POST /v1/scene/connect` | **保留**（Unity 联调） |
/// | `POST /v1/scene/events` | **保留** |
/// | `GET  /v1/scene/commands` | **保留**（Unity 确实要来拉指令） |
/// | `POST /v1/read` `POST /v1/write` | **保留**（块 3 的 garden_read/write） |
/// | `PUT/GET /v1/assets/{id}` | **保留** |
/// | `GET  /healthz` | **保留**（supervisor 靠它判就绪） |
/// | ~~`POST /v1/hosts/bind`~~ | **已删**：宿主绑定归 UC 控制面 |
/// | ~~`POST /v1/hosts/heartbeat`~~ | **已删** |
/// | ~~`GET  /v1/hosts/events`~~ | **已删**：长轮询领事件那套 |
/// | ~~`POST /v1/hosts/ack`~~ | **已删** |
/// | `GET/POST /v1/config/switches` | **新增**（四个开关） |
/// | `GET  /v1/status` | **新增**（回显开关/在场数/槽位/工作区） |
/// | `POST /v1/debug/presence` | **新增**（模拟进出场） |
/// | `POST /v1/debug/player-speech` | **新增**（模拟玩家说话） |
/// | `GET  /v1/debug/events` | **新增**（上帝视角） |
pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/v1/scene/connect", post(scene::scene_connect))
        .route("/v1/scene/events", post(scene::scene_events))
        // ⚠️⚠️ 这条**必须留**。蓝图 §三.5 点名「保留 `/v1/scene/*` 给后续 Unity 联调」，
        //    而且 Unity 确实要靠它来领指令（`MoveTo` / `PlaySpeech` / `SetPresence`…）。
        //
        //    我在重写路由表时漏过它一次，`tests/concurrency_perf.rs` 的
        //    「并发写后能取到 20 条指令」当场 404 —— 那正是这类遗漏应有的表现：
        //    不该静默变成「Unity 永远收不到指令」。
        .route("/v1/scene/commands", get(scene::scene_commands))
        // ⚠️ axum 0.8 的路径参数语法是 `{name}`（0.7 是 `:name`）。
        //    这里沿用原工程的 0.8 写法，无需降版本。
        .route(
            "/v1/assets/{asset_id}",
            put(assets::put_asset).get(assets::get_asset),
        )
        .route("/v1/read", post(tools::tool_read))
        .route("/v1/write", post(tools::tool_write))
        .route(
            "/v1/config/switches",
            get(status::get_switches).post(status::set_switches),
        )
        .route("/v1/status", get(status::get_status))
        .route("/v1/debug/presence", post(debug::debug_presence))
        .route("/v1/debug/player-speech", post(debug::debug_player_speech))
        .route("/v1/debug/events", get(debug::debug_events))
        .route("/healthz", get(status::healthz))
        .with_state(state)
}

/// 查哪个实例最活跃。返回 key 的副本，调用方再自己 get / get_mut。
///
/// 不返回 `(&String, &T)`：key 和值都从同一个 HashMap 借出会打架，
/// 返回 owned key 最省事。
pub fn active_scene_key(scenes: &HashMap<String, SceneRuntime>) -> Option<String> {
    scenes
        .iter()
        .max_by_key(|(_, r)| r.scene.snapshot.scene_seq)
        .map(|(k, _)| k.clone())
}

/// 测试构造一个空状态。
pub fn test_state(data_dir: impl AsRef<std::path::Path>, limits: crate::Limits) -> Arc<AppState> {
    test_state_with(data_dir, limits, None)
}

/// 测试构造：可注入模型适配器。
pub fn test_state_with(
    data_dir: impl AsRef<std::path::Path>,
    limits: crate::Limits,
    adapter: Option<SharedAdapter>,
) -> Arc<AppState> {
    let dir = data_dir.as_ref();
    let store = Store::open(dir).expect("打开测试库");
    // ⚠️ 先取容量再 move：`limits` 被移进字段之后就不能再借了。
    let god_capacity = limits.god_view_capacity;
    Arc::new(AppState {
        limits,
        store: Mutex::new(store),
        scenes: Mutex::new(HashMap::new()),
        dialogues: Mutex::new(HashMap::new()),
        configured_roles: if adapter.is_some() {
            crate::models::ModelRole::all().to_vec()
        } else {
            Vec::new()
        },
        adapter,
        switches: Mutex::new(SwitchStore::open(dir)),
        control: console_shared::store::ControlStore::new(dir),
        internal_token: "test-token".to_string(),
        workspace_path: dir.join("workspace").to_string_lossy().to_string(),
        god: crate::god_view::GodView::new(god_capacity),
        http: reqwest::Client::new(),
    })
}

/// 一个不依赖具体数据库的查询参数。
#[derive(Debug, Deserialize)]
pub struct AfterQuery {
    #[serde(default)]
    pub after: Option<u64>,
    #[serde(default)]
    pub scene_run_id: Option<String>,
}
