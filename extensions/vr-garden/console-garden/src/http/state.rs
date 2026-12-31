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
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use serde::Deserialize;

use crate::protocol::{kind, CommandBody, ErrorCode, ErrorPayload, SceneCommand};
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
    /// 最近新建花园实例的时间戳（毫秒），用于创建频率节流（M8-P3-1）。
    pub scene_create_times: Mutex<std::collections::VecDeque<u64>>,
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
    /// 八个运行时开关（2026-12-17 改：包进 Arc 以便与 SubprocessAdapter 的闸门共享）。
    pub switches: Arc<Mutex<SwitchStore>>,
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
    /// 局域网接入鉴权（阶段 B，2026-12-14 加）。
    ///
    /// ⚠️ 这里面全是**内存态**，刻意不落盘：详见 [`crate::auth::LanAuth`] 的注释。
    ///    进程重启 ⇒ 所有 VR 客户端重新握手，这是正确行为。
    pub auth: crate::auth::LanAuth,
    /// 角色音色双目录配置（阶段 B，2026-12-14 加）。
    pub voices: Mutex<crate::voices::VoiceStore>,
    /// 牌桌状态（阶段 B，2026-12-14 加），按 `scene_run_id` 索引。
    ///
    /// ⚠️ 现在**只放内存**。落盘交给 `cards::CardTable::to_json` + store，
    ///    接入点在 `http/tools.rs`。注释写在这里是为了让"为什么内存里有一份"
    ///    有据可查：读牌桌是高频操作（每次轮到谁都要看），走库反而慢。
    pub cards: Mutex<HashMap<String, crate::cards::CardTable>>,
    /// 数据目录（`garden.db`、`voices/`、`scene-map.json` 都在这下面）。
    ///
    /// ⚠️ 2026-12-14 加（猫猫二审 P1-7）：原来 `ReadQuery::Map` 那支去调
    ///    `load_scene_map_from_env()` 读**进程环境变量**，而不是用实例自己的目录。
    ///    后果是：① 测试各自起隔离目录时，地图读的是全局 `GARDEN_DATA_DIR`，
    ///    互相串；② 没设那个环境变量的场景（比如单测、或 supervisor 换了注入方式）
    ///    会静默回落到内置地图，而调用方以为自己看的是自定义花园。
    ///
    ///    这类"绕过状态读全局"最坏的地方是**测试之间互相污染**：A 用例写了
    ///    scene-map.json，B 用例读到它，而 B 什么都没做。
    pub data_dir: std::path::PathBuf,
    /// 成员卡 ↔ Unity 模型名 的动态绑定（`members.json`，2026-12-16）。
    pub members: Mutex<crate::members::MemberStore>,
    /// 每个角色的「步骤序列」待执行上下文（2026-12-16：steps 保序、遇错中止、新写覆盖）。
    /// key = `(scene_run_id, character_id)`。
    pub step_ctx: Mutex<HashMap<(String, String), crate::http::steps::CharStepCtx>>,
    /// 上行录音（wav 字节）的内容去重（2026-12-17：从旧 vr-backend/hear.js 迁来）。
    /// 跨重试、跨场景共享：同一份音频在窗口内重复到达直接复用第一次结果。
    pub audio_dedup: Arc<crate::audio_dedup::AudioDedup>,
    /// 动作重定向规格（每角色一份：jointMap / sourceRest / targetRest / basis）。
    /// 空表 = 没有任何角色可重定向，动作生成成功后要明确失败，不能把 BVH 源包当目标轨道下发。
    pub retarget: crate::retarget::RetargetConfig,
    /// 联调优化运行态：独立开关 + 唤醒去重表 + 耗时时间线（2026-12-17）。
    pub ops: crate::ops::OpsState,
    /// 仅回环隔离 QA 用的内存态成员卡覆盖（id -> displayName）；默认 None 走 `st.control.load_agents()`，绝不落盘修改 UC `agents.json`。
    pub debug_agents: Mutex<Option<std::collections::BTreeMap<String, String>>>,
}

impl AppState {
    /// 联调优化开关快照（每项独立、缺省新行为开启）。
    pub fn link_opt(&self) -> crate::ops::LinkOpt {
        self.ops.opt_now()
    }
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
            .map(|rt| rt.scene.present.iter().filter(|(id, p)| id.as_str() != "player" && **p).count())
            .max()
            .unwrap_or(0)
    }

    /// 当前生效的槽位方案。
    pub fn slot_plan(&self) -> crate::settings::SlotPlan {
        let mode = self.switches_now().concurrency_mode;
        crate::settings::plan_slots(self.present_ai_count(), mode)
    }

    /// 2026-12-17：把当前槽位方案同步给模型适配器 + 所有活跃场景实例。
    ///
    /// - `active_slots >= 2`：适配器放行 lane=1（第二套生成核），`speech_output` / `motion`
    ///   的第二套在首次请求时懒拉起；`speech_input` 永远 lane 0。
    /// - `active_slots == 1`：所有合成/动作请求回到 lane 0。
    ///   ARDY 在下一次生成请求时等在途任务完成，再释放第二套生成核。
    ///
    /// 调用时机：在场数变化（debug_presence / scene_events 的 State·presence 事件）、
    /// 并发开关切换（set_switches）、新实例建立（scene_connect）。
    pub fn sync_active_slots(&self) {
        let plan = self.slot_plan();
        {
            let mut scenes = self.scenes.lock().expect("scenes 锁");
            for rt in scenes.values_mut() {
                rt.active_slots = plan.active_slots;
            }
        }
        if let Some(adapter) = self.adapter.as_ref() {
            adapter.set_active_slots(plan.active_slots);
        }
    }
}

/// 一个实例的运行态：现场 + 发言队列 + 待发指令 + 刹车。
pub struct SceneRuntime {
    pub scene: SceneInstance,
    pub speech: SpeechQueue,
    /// The audio start reported by Unity for the current playback slot.
    pub audible_speech_reply: Option<String>,
    /// 动作作业调度（索引复用判断 + 在途作业计数）。
    pub motion: crate::motion::MotionScheduler,
    /// Unity 待领的指令，按到达顺序。
    pub pending_commands: Vec<SceneCommand>,
    /// 待领指令的入队时间戳（command_id -> ms），用于 TTL 过期清理（M8-P3-2）。
    pub pending_command_times: HashMap<String, u64>,
    /// 待领指令过期时长（毫秒；0 = 不过期）。
    pub pending_command_ttl_ms: u64,
    /// 待领指令队列软上限（0 = 不限；满载时不丢弃仍有效命令）。
    pub pending_command_capacity: usize,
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
    /// 正在呼叫中的角色（阶段 B，2026-12-14 加）。
    ///
    /// 键是角色 ID，值是呼叫时刻与事件 ID。三态里的 `calling` 就靠它。
    /// ⚠️ 超时回退是**惰性求值**（读的时候比一次当前时间），
    ///    不靠后台定时器 —— 定时器在进程被挂起后会补跑一串，惰性不会。
    ///    详见 [`crate::http::call`] 的模块注释。
    pub calling: HashMap<String, crate::http::call::CallingEntry>,
    /// 角色当前的「主动注视」目标（2026-12-16）。
    ///
    /// 键是角色 id（agentId），值是最近一次 `garden_write` 里主动 `lookAt` 的
    /// 非空目标（`"none"` 视为已取消、不留在表里）。
    /// 规矩：角色收到新一轮 `garden_write` 时，如果这一轮**没有带任何 lookAt**，
    /// 而这里记着它正处于主动注视状态 ⇒ 自动先下发一条 `look_at { target: "none" }`
    /// 停掉旧注视（「下一批行为工具调用之后就停止看向，除非再加一次看向字段」）。
    /// 带 lookAt 的轮次直接把目标覆盖成新的；角色离场/断开时清掉记录。
    /// 仅内存态：与 calling 一样是运行期控制状态，进程重启后由下一次写入重建。
    pub active_look_at: HashMap<String, String>,
    /// 2026-12-17 联调退修：本场景「近期对话对象」（角色 id, 记录时刻 ms）。
    /// 未点名时在注视对象之后、最近空闲之前沿用；超过 TTL 视为过期。由 `utterance` 在玩家发言时维护。
    pub recent_partner: Option<(String, u64)>,
    /// 随机唤醒运行态（`seq=2162` 第 2 项）：重连保留，新会话重置。
    pub random_wake: crate::random_wake::RandomWakeState,
}

impl SceneRuntime {
    pub fn new(scene: SceneInstance, speech_capacity: usize, active_slots: usize) -> Self {
        Self {
            scene,
            speech: SpeechQueue::new(speech_capacity),
            audible_speech_reply: None,
            motion: crate::motion::MotionScheduler::new(),
            pending_commands: Vec::new(),
            pending_command_times: HashMap::new(),
            pending_command_ttl_ms: crate::Limits::default().pending_command_ttl_secs.saturating_mul(1000),
            pending_command_capacity: crate::Limits::default().pending_command_capacity,
            command_notify: Arc::new(tokio::sync::Notify::new()),
            brake: crate::brake::SpeechBrake::new(),
            active_slots,
            calling: HashMap::new(),
            active_look_at: HashMap::new(),
            recent_partner: None,
            random_wake: crate::random_wake::RandomWakeState::new(crate::timeline::now_ms()),
        }
    }

    /// 下发一条指令给 Unity。**ID 由外部传入**（来自 store 计数器），
    /// 保证重启后不复用。
    /// 同步待确认指令的 TTL 与容量配置（源自 `Limits`）。
    pub fn apply_command_limits(&mut self, limits: &crate::Limits) {
        self.pending_command_ttl_ms = limits.pending_command_ttl_secs.saturating_mul(1000);
        self.pending_command_capacity = limits.pending_command_capacity;
    }

    /// 清理超过 TTL 的待确认指令，返回被移除的过期指令以便调用方落盘为 `expired` 并保留状态/回执。
    /// 不会丢弃仍在有效期内的命令。
    pub fn prune_expired_commands(&mut self, now_ms: u64) -> Vec<SceneCommand> {
        if self.pending_command_ttl_ms == 0 || self.pending_commands.is_empty() {
            return Vec::new();
        }
        let ttl = self.pending_command_ttl_ms;
        let mut expired = Vec::new();
        let mut kept = Vec::with_capacity(self.pending_commands.len());
        for cmd in self.pending_commands.drain(..) {
            let enqueued_ms = self
                .pending_command_times
                .get(&cmd.id)
                .copied()
                .or_else(|| {
                    chrono::DateTime::parse_from_rfc3339(&cmd.time)
                        .ok()
                        .map(|dt| dt.timestamp_millis().max(0) as u64)
                });
            if let Some(ts) = enqueued_ms {
                if now_ms.saturating_sub(ts) >= ttl {
                    self.pending_command_times.remove(&cmd.id);
                    expired.push(cmd);
                    continue;
                }
                self.pending_command_times.entry(cmd.id.clone()).or_insert(ts);
            }
            kept.push(cmd);
        }
        self.pending_commands = kept;
        expired
    }

    /// 清理过期指令并把状态同步到 SQLite（`expired`）以及语音队列，保留完整状态/回执。
    pub fn prune_expired_commands_with_store(
        &mut self,
        scene_run_id: &str,
        store: &Store,
        now_ms: u64,
    ) -> usize {
        let expired = self.prune_expired_commands(now_ms);
        let count = expired.len();
        for cmd in expired {
            if let Err(e) = store.set_command_status(scene_run_id, &cmd.id, "expired") {
                tracing::warn!("指令 {} 过期状态落库失败：{e}", cmd.id);
            }
            if let Some(ref reply_id) = cmd.reply_id {
                self.speech.cancel(reply_id);
            }
        }
        if count > 0 {
            tracing::info!("实例 {scene_run_id} 清理过期未确认指令 {count} 条（已标为 expired）");
        }
        count
    }

    /// 在先清理过期指令后，判断待确认队列是否已达上限。
    pub fn pending_commands_full(&mut self, now_ms: u64) -> bool {
        if self.pending_command_capacity == 0 {
            return false;
        }
        let _ = self.prune_expired_commands(now_ms);
        self.pending_commands.len() >= self.pending_command_capacity
    }

    /// 尝试入队一条指令：先清理过期指令；若仍达上限则拒绝并返回原指令（绝不丢弃仍有效的旧指令）。
    pub fn try_append_command(&mut self, cmd: SceneCommand) -> Result<(), SceneCommand> {
        let now_ms = crate::timeline::now_ms();
        let _ = self.prune_expired_commands(now_ms);
        if self.pending_command_capacity > 0
            && self.pending_commands.len() >= self.pending_command_capacity
        {
            return Err(cmd);
        }
        self.pending_command_times.insert(cmd.id.clone(), now_ms);
        self.pending_commands.push(cmd);
        self.command_notify.notify_waiters();
        Ok(())
    }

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
        let now_ms = crate::timeline::now_ms();
        let _ = self.prune_expired_commands(now_ms);
        if self.pending_command_capacity > 0
            && self.pending_commands.len() >= self.pending_command_capacity
        {
            tracing::warn!(
                "待确认指令队列已达上限 {}（当前 {} 条均未过期），保留现有有效指令并继续受理 {}",
                self.pending_command_capacity,
                self.pending_commands.len(),
                cmd.id
            );
        }
        self.pending_command_times.insert(cmd.id.clone(), now_ms);
        self.pending_commands.push(cmd.clone());
        // 叫醒正在长轮询等指令的 Unity。
        self.command_notify.notify_waiters();
        cmd
    }

    /// 直接追加已经建好的指令（来自落库回填、发言泵等路径），并叫醒长轮询。
    pub fn append_command(&mut self, cmd: SceneCommand) {
        let now_ms = crate::timeline::now_ms();
        let _ = self.prune_expired_commands(now_ms);
        if self.pending_command_capacity > 0
            && self.pending_commands.len() >= self.pending_command_capacity
        {
            tracing::warn!(
                "待确认指令队列已达上限 {}（当前 {} 条均未过期），保留现有有效指令并继续受理 {}",
                self.pending_command_capacity,
                self.pending_commands.len(),
                cmd.id
            );
        }
        self.pending_command_times.insert(cmd.id.clone(), now_ms);
        self.pending_commands.push(cmd);
        self.command_notify.notify_waiters();
    }

    /// 移除一条已到终态的指令，返回它（供调用方关联发言）。
    pub fn remove_command(&mut self, command_id: &str) -> Option<SceneCommand> {
        self.pending_command_times.remove(command_id);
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
        let now_ms = crate::timeline::now_ms();
        self.prune_expired_commands_with_store(scene_run_id, store, now_ms);
        for cmd in &outcome.commands {
            self.pending_command_times.insert(cmd.id.clone(), now_ms);
        }

        self.pending_commands
            .extend(outcome.commands.iter().cloned());
        if !outcome.commands.is_empty() {
            self.audible_speech_reply = None;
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
/// 地址由调用方给（`Config::listen`）。**绑哪个地址是 `Config` 的事**，
/// 这里不再有第二个决定入口。
///
/// # ⚠️ 必须用 `into_make_service_with_connect_info`
///
/// 阶段 B 起 `/v1/scene/connect` 与 `POST /v1/config/switches` 用
/// `ConnectInfo<SocketAddr>` 判「本机还是局域网」。用普通的
/// `axum::serve(listener, app)` 的话，那个提取器拿不到连接信息，
/// **每个请求都 500**，而且报错是「missing extension」——
/// 看起来像业务代码坏了。
///
/// 实撞过：先写了提取器、忘了改这一行，`tests/board.rs` 十条全挂，
/// 报「建实例失败：null」。
///
/// # 绑非回环时自动上鉴权
///
/// 这个函数**不**自己判断要不要鉴权：鉴权在 handler 里按 `Origin` 分级。
/// 但绑非回环这件事必须在日志里喊一声，因为它是「这个进程现在对整个局域网
/// 可见」的唯一提示。
pub async fn serve(state: Arc<AppState>, listen: &str) -> std::io::Result<()> {
    let app = router(state);
    let listener = tokio::net::TcpListener::bind(listen).await?;
    let local = listener
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| listen.to_string());
    let is_loopback = listener
        .local_addr()
        .map(|a| a.ip().is_loopback())
        .unwrap_or(true);
    if is_loopback {
        tracing::info!("监听 {local}（仅本机）");
    } else {
        tracing::warn!(
            "监听 {local}（**局域网可达**）：未握手的局域网请求只能访问 /healthz，\
             其余必须先 POST /v1/scene/connect 取 vrToken；/v1/debug/* 与改 lanEnabled 仍仅限本机"
        );
    }
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
}

use super::{admin, assets, call, debug, scene, status, tools};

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
/// | `POST /v1/scene/call` | **阶段 B 新增**（呼叫进房，三态） |
/// | `GET/POST /v1/config/voices` | **阶段 B 新增**（音色双目录） |
///
/// # 监听从哪来
///
/// 地址由 `Config::listen` 给：默认 `127.0.0.1:<port>`，`GARDEN_LISTEN_HOST`
/// 被 supervisor 设成 `0.0.0.0` 时才是局域网可达。**这里不决定绑哪**，
/// 但一旦绑到非回环，[`crate::auth`] 那套鉴权就生效了（见 `serve`）。
pub fn router(state: Arc<AppState>) -> Router {
    let guard_state = state.clone();
    Router::new()
        .route("/v1/scene/connect", post(scene::scene_connect))
        .route("/v1/scene/events", post(scene::scene_events))
        // 呼叫进房（阶段 B）。三态 + 30 秒超时，见 `call` 模块。
        .route("/v1/scene/call", post(call::scene_call))
        // VR 断开：释放独占绑定并把位置权威切回沙盘（阶段 B 二审 P0-3）。
        .route("/v1/scene/disconnect", post(scene::scene_disconnect))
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
        // 音色双目录（阶段 B）：列可用音色 + 读写每角色配置。
        .route(
            "/v1/config/voices",
            get(status::get_voices).post(status::set_voices),
        )
        .route(
            "/v1/config/members",
            get(admin::get_members).post(admin::set_members),
        )
        .route("/v1/status", get(status::get_status))
        .route("/v1/sandbox/state", get(status::get_sandbox_state))
        .route("/v1/debug/presence", post(debug::debug_presence))
        .route("/v1/debug/player-speech", post(debug::debug_player_speech))
        .route("/v1/debug/events", get(debug::debug_events))
        .route("/v1/debug/timeline", get(debug::debug_timeline))
        .route("/v1/debug/link-opt", post(debug::debug_set_link_opt))
        .route("/v1/debug/addressee-onnx", post(debug::debug_set_addressee_onnx))
        .route("/v1/debug/agents", post(debug::debug_set_agents))
        .route("/healthz", get(status::healthz))
        // ⚠️ 鉴权中间件必须**最后**加：`middleware::from_fn_with_state` 作用在
        //    已经组装好的整个 Router 上，加在某个 route 中间只覆盖那一条。
        //
        //    这里不用 `route_layer`：那个只作用在**已匹配**的路由上，
        //    404 的路径会绕过鉴权 —— 于是"探测有哪些接口存在"变成免费信息。
        //    `layer` 覆盖全部请求，包括未匹配的。
        .layer(axum::middleware::from_fn_with_state(
            guard_state,
            auth_guard,
        ))
        .with_state(state)
}

/// 鉴权中间件：按 [`crate::auth::policy_for`] 判每条请求。
///
/// # 为什么做成中间件而不是在 8 个 handler 里各判一次
///
/// 散在 handler 里的判断，加第 9 条路由时必然漏 —— 而漏掉的后果是那条路由
/// **对局域网裸奔**，且没有任何征兆（原本的接口照常工作）。做成中间件之后，
/// 新路由默认落到「回环 or 已握手」（见 `policy_for` 的白名单式默认），
/// 忘了配也只是"更严"，不会"更松"。
///
/// # ⚠️ 取不到 ConnectInfo 时按什么处理
///
/// 走 `oneshot` 的内存路由、或者测试没塞扩展时，`ConnectInfo` 拿不到。
/// 这里**按局域网处理**（也就是更严格）：拿不到来源就无法证明是本机，
/// 而"证明不了"不该被当成"是本机"。实测代价是测试夹具要手动塞一次，
/// 但那是一次性的，而按回环放行的后果是真实的越权。
async fn auth_guard(
    State(st): State<Arc<AppState>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let (origin, ip) = match req.extensions().get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
    {
        Some(axum::extract::ConnectInfo(addr)) => {
            (crate::auth::LanAuth::origin_of(addr), addr.ip())
        }
        None => (
            crate::auth::Origin::Lan,
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        ),
    };
    let policy = crate::auth::policy_for(req.method().as_str(), req.uri().path());
    if origin == crate::auth::Origin::Loopback && policy != crate::auth::RoutePolicy::Public {
        let host = req.headers().get("host").and_then(|v| v.to_str().ok());
        let req_origin = req.headers().get("origin").and_then(|v| v.to_str().ok());
        if let Err(msg) = crate::auth::check_loopback_browser_headers(host, req_origin) {
            return fail(StatusCode::FORBIDDEN, ErrorCode::BadRequest, msg);
        }
    }
    let scene_run_id: Option<String> = req
        .headers()
        .get("x-scene-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            req.uri().query().and_then(|q| {
                q.split('&').find_map(|pair| {
                    let (k, v) = pair.split_once('=')?;
                    if (k == "sceneRunId" || k == "scene_run_id") && !v.trim().is_empty() {
                        Some(v.trim().to_owned())
                    } else {
                        None
                    }
                })
            })
        });
    let token = crate::auth::token_from_headers(
        req.headers()
            .get("x-vr-token")
            .and_then(|v| v.to_str().ok()),
        req.headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok()),
    );
    match crate::auth::judge_for_scene(
        &st.auth,
        policy,
        origin,
        ip,
        req.uri().path(),
        &token, scene_run_id.as_deref(),
    ) {
        crate::auth::Verdict::Allow => next.run(req).await,
        crate::auth::Verdict::Deny { status, message } => {
            let code = if status == 401 {
                StatusCode::UNAUTHORIZED
            } else {
                StatusCode::FORBIDDEN
            };
            fail(code, ErrorCode::BadRequest, message)
        }
    }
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
        scene_create_times: Mutex::new(std::collections::VecDeque::new()),
        dialogues: Mutex::new(HashMap::new()),
        configured_roles: if adapter.is_some() {
            crate::models::ModelRole::all().to_vec()
        } else {
            Vec::new()
        },
        adapter,
        switches: Arc::new(Mutex::new(SwitchStore::open(dir))),
        control: console_shared::store::ControlStore::new(dir),
        internal_token: "test-token".to_string(),
        workspace_path: dir.join("workspace").to_string_lossy().to_string(),
        god: crate::god_view::GodView::new(god_capacity),
        http: reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("build console-garden test http client"),
        auth: crate::auth::LanAuth::new(),
        voices: Mutex::new(crate::voices::VoiceStore::open(dir)),
        cards: Mutex::new(HashMap::new()),
        data_dir: dir.to_path_buf(),
        members: Mutex::new(crate::members::MemberStore::open(dir)),
        step_ctx: Mutex::new(HashMap::new()),
        audio_dedup: Arc::new(crate::audio_dedup::AudioDedup::new()),
        // 测试默认不加载真实规格：需要重定向链路的测试用 test_state_with_retarget。
        retarget: crate::retarget::RetargetConfig::default(),
        ops: crate::ops::OpsState::new(dir),
        debug_agents: Mutex::new(None),
    })
}

/// 测试构造：带重定向规格（读自真实 `retarget.json` 或内联 JSON）。
///
/// 与 `state_with_roles` 同口径：注入 adapter 时顺手打开 motion 开关，
/// 否则 `has_role` 判 false，动作会回「未接通」而不是走重定向链路。
pub fn test_state_with_retarget(
    data_dir: impl AsRef<std::path::Path>,
    limits: crate::Limits,
    adapter: Option<SharedAdapter>,
    retarget: crate::retarget::RetargetConfig,
) -> Arc<AppState> {
    let st = test_state_with(data_dir, limits, adapter.clone());
    if adapter.is_some() {
        let _ = st.switch_store().patch(&crate::settings::SwitchPatch {
            motion: Some(true),
            ..Default::default()
        });
    }
    // Arc 已构造完，独占时才能改字段；调用方刚建完，没人共享。
    let mut owned = st;
    Arc::get_mut(&mut owned)
        .expect("刚建好没人共享")
        .retarget = retarget;
    owned
}

/// 一个不依赖具体数据库的查询参数。
#[derive(Debug, Deserialize)]
pub struct AfterQuery {
    #[serde(default)]
    pub after: Option<u64>,
    #[serde(default)]
    pub scene_run_id: Option<String>,
}
