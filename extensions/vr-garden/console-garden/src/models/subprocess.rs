//! 真子进程适配器：把 `ModelAdapter` 落到「拉起一个子进程、按帧通信」上。
//!
//! # 选型
//!
//! 走 **本机子进程 + stdin/stdout 帧**，不用回环 HTTP，也不用命名管道：
//!
//! - 生命周期绑在一起。`kill_on_drop` + 通道析构杀进程，控制台崩了不会留下
//!   占着 CPU / 显存的孤儿 Python；HTTP 方案得自己再写一套端口租约与回收。
//! - 不占端口。三个模块各自独立开关：固定端口冲突就起不来，动态分配又把端口号
//!   传回去，多一层握手和一类失败模式。
//! - 取消是即时的。请求 future 一被丢弃，管道这边的登记立刻清掉；
//!   HTTP 要中断得先断连接，晚到响应还得靠 jobId 兜一道。
//! - 没有鉴权面。回环端口默认对本机所有用户开放，一对套接字没有这个问题。
//!
//! # 帧格式
//!
//! 一行 JSON 头部 + 紧跟的原始载荷字节，载荷长度写在头部的 `payloadBytes`，
//! 详见 [`framing`]。不用纯 JSON Lines 是因为 WAV 与合成音频都是二进制：
//! 文本行会逼着引入 base64，要么多一个依赖，要么自己手搓。
//!
//! # 三种失败要分清
//!
//! [`JobOutcome`] 的变体是既定契约改不得，所以几种失败靠 `message` 里的
//! **稳定前缀**区分，并由 [`failure_kind`] 翻回枚举，供日志与测试断言：
//!
//! | 情形 | `JobOutcome` | message 前缀 | [`FailureKind`] |
//! | --- | --- | --- | --- |
//! | 未配置 program | `WorkerFailed` | `模型能力未接通` | `NotConfigured` |
//! | 配置里关掉 | `WorkerFailed` | `模型模块已停用` | `Disabled` |
//! | 拉起失败 | `WorkerFailed` | `子进程拉起失败` | `SpawnFailed` |
//! | 达到重启上限 | `WorkerFailed` | `模型子进程已停止重启` | `GivenUp` |
//! | 进程死了 / 管道断了 | `WorkerFailed` | `子进程崩溃` | `Crashed` |
//! | 到点没回 | `Timeout` | — | `TimedOut` |
//! | 回了但结构不对 | `WorkerFailed` | `子进程返回格式错误` | `Protocol` |
//! | 子进程自报业务错误 | `WorkerFailed` | `子进程报错` | `WorkerError` |
//!
//! # 超时怎么算数
//!
//! 截止时刻取自 [`Supervisor::begin_job`] 返回的 `deadline`，直接交给
//! `timeout_at`，所以监管表里记的和真正生效的是同一个时刻，不会各说各话。
//! 到点立刻返回 `Timeout`，调用方按业务降级（台词照播）。
//!
//! 单次超时不杀进程：慢不等于坏，一次 TTS 慢了就重启等于白丢模型加载时间。
//! 但连续 [`TIMEOUTS_BEFORE_RESPAWN`] 次超时就认定卡死——多半是死锁或显存
//! 卡住——把通道丢掉（析构即杀进程），下次请求重新拉起。
//!
//! # 拉起失败与重启上限
//!
//! 拉起失败走 [`Supervisor::mark_failed`]；还在 `max_restarts` 之内当场重试，
//! `mark_failed` 返回 `false` 说明到上限了，转 `GivenUp`，本适配器不再拉起，
//! 之后的调用直接回一条可诊断的错误，不再惊动 `spawner`。

pub mod channel;
pub mod framing;
mod process;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};

/// 运行期本机调试覆盖 `GARDEN_ADDRESSEE_ONNX`（0 = 继承环境，1 = "0"，2 = "1"）。
/// 避免在多线程进程里调用不安全的 `std::env::set_var`。
static ADDRESSEE_ONNX_OVERRIDE: AtomicU8 = AtomicU8::new(0);

pub fn set_addressee_onnx_override(enabled: bool) {
    ADDRESSEE_ONNX_OVERRIDE.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
}

pub(crate) fn addressee_onnx_override() -> Option<bool> {
    match ADDRESSEE_ONNX_OVERRIDE.load(Ordering::Relaxed) {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::protocol::VoiceEmotion;

use super::{
    GeneratedMotion, Health, JobOutcome, ModelAdapter, ModelConfig, ModelRole, Supervisor,
    Synthesis, SynthesizedChunk, Transcription, VoiceSpec,
};
pub use channel::{ChannelError, ChannelSpawner, Frame, RequestFuture, SpawnError, WorkerChannel};
pub use framing::FrameError;

/// 请求头里的协议版本。子进程可以据此拒绝不认识的版本，而不是猜。
pub const PROTOCOL_VERSION: u64 = 1;

/// 连续超时多少次就认定进程卡死、丢通道重新拉起。
pub const TIMEOUTS_BEFORE_RESPAWN: u32 = 2;

/// 拿锁时容忍中毒：临界区只读写监管表与通道表，没有会留下半截状态的逻辑，
/// 上一个持锁线程 panic 也不会让这些表自相矛盾。生产路径不 unwrap。
fn lock<T>(source: &Mutex<T>) -> MutexGuard<'_, T> {
    source
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 失败的分类。`JobOutcome` 的变体是既定契约，这里只做「message → 类别」的翻译。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// 配置里关掉了。
    Disabled,
    /// 配置里没有 program，这条能力没接通。
    NotConfigured,
    /// 连续失败到上限，已经不再重启。
    GivenUp,
    /// 进程拉不起来（找不到可执行文件、工作目录不对等）。
    SpawnFailed,
    /// 进程起来过，但中途死了 / 管道断了。
    Crashed,
    /// 到截止时刻没回。
    TimedOut,
    /// 回了，但结构不合协议。
    Protocol,
    /// 子进程自己报的业务错误（模型加载失败、参数非法等）。
    WorkerError,
    /// 调用方给的输入不合法（空录音、空文本）。不是子进程的问题。
    InvalidInput,
    /// 响应里的 jobId 与当前作业对不上。
    Stale,
}

impl FailureKind {
    /// 日志与错误消息里用的稳定前缀。
    pub fn tag(self) -> &'static str {
        match self {
            Self::Disabled => "模型模块已停用",
            Self::NotConfigured => "模型能力未接通",
            Self::GivenUp => "模型子进程已停止重启",
            Self::SpawnFailed => "子进程拉起失败",
            Self::Crashed => "子进程崩溃",
            Self::TimedOut => "推理超时",
            Self::Protocol => "子进程返回格式错误",
            Self::WorkerError => "子进程报错",
            Self::InvalidInput => "调用参数不合法",
            Self::Stale => "响应与当前作业对不上",
        }
    }
}

impl std::fmt::Display for FailureKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.tag())
    }
}

/// 一次调用的内部失败原因。带够细节，转 `JobOutcome` 时前缀 + 细节拼成一句话。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Fault {
    Disabled,
    NotConfigured,
    GivenUp { reason: String },
    SpawnFailed { detail: String },
    Crashed { detail: String },
    Protocol { detail: String },
    WorkerError { code: String, message: String },
    InvalidInput { detail: String },
}

impl Fault {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Disabled => FailureKind::Disabled,
            Self::NotConfigured => FailureKind::NotConfigured,
            Self::GivenUp { .. } => FailureKind::GivenUp,
            Self::SpawnFailed { .. } => FailureKind::SpawnFailed,
            Self::Crashed { .. } => FailureKind::Crashed,
            Self::Protocol { .. } => FailureKind::Protocol,
            Self::WorkerError { .. } => FailureKind::WorkerError,
            Self::InvalidInput { .. } => FailureKind::InvalidInput,
        }
    }

    fn detail(&self) -> String {
        match self {
            Self::Disabled => "该模型模块在配置里是关闭的，没有可用能力".to_string(),
            Self::NotConfigured => "配置里没有 program，这条能力未接通".to_string(),
            Self::GivenUp { reason } => format!("连续失败已达上限，不再自动重启：{reason}"),
            Self::SpawnFailed { detail } => detail.clone(),
            Self::Crashed { detail } => detail.clone(),
            Self::Protocol { detail } => detail.clone(),
            Self::WorkerError { code, message } => format!("[{code}] {message}"),
            Self::InvalidInput { detail } => detail.clone(),
        }
    }

    fn into_outcome<T>(self) -> JobOutcome<T> {
        JobOutcome::WorkerFailed {
            message: format!("{}：{}", self.kind().tag(), self.detail()),
        }
    }
}

/// 交换阶段的失败：要么是可分类的故障，要么是超时。
///
/// 分开装是因为超时在 `JobOutcome` 里是独立变体（调用方按业务降级），
/// 不能被塞进 `WorkerFailed` 里当一个普通错误。
#[derive(Debug, Clone, PartialEq, Eq)]
enum ExchangeError {
    Fault(Fault),
    TimedOut { elapsed_ms: u64 },
}

/// 把一个 `JobOutcome` 的失败原因翻回类别。成功返回 `None`。
pub fn failure_kind<T>(outcome: &JobOutcome<T>) -> Option<FailureKind> {
    match outcome {
        JobOutcome::Ok(_) => None,
        JobOutcome::Timeout { .. } => Some(FailureKind::TimedOut),
        JobOutcome::StaleJob { .. } => Some(FailureKind::Stale),
        JobOutcome::WorkerFailed { message } => Some(classify_message(message)),
    }
}

/// 按稳定前缀认类别。前缀都是本模块写的，所以这里按顺序比对就够。
fn classify_message(message: &str) -> FailureKind {
    let table = [
        (FailureKind::Disabled, FailureKind::Disabled.tag()),
        (FailureKind::NotConfigured, FailureKind::NotConfigured.tag()),
        (FailureKind::GivenUp, FailureKind::GivenUp.tag()),
        (FailureKind::SpawnFailed, FailureKind::SpawnFailed.tag()),
        (FailureKind::Crashed, FailureKind::Crashed.tag()),
        (FailureKind::Protocol, FailureKind::Protocol.tag()),
        (FailureKind::WorkerError, FailureKind::WorkerError.tag()),
        (FailureKind::InvalidInput, FailureKind::InvalidInput.tag()),
    ];
    for (kind, tag) in table {
        if message.starts_with(tag) {
            return kind;
        }
    }
    // 不是本模块写的消息（例如别的适配器）。归到「子进程报错」，不假装能细分。
    FailureKind::WorkerError
}

/// 真子进程适配器。
pub struct SubprocessAdapter {
    cfg: ModelConfig,
    default_timeout: Duration,
    spawner: Arc<dyn ChannelSpawner>,
    /// 监管表：健康、重启计数、在飞作业。
    supervisor: Mutex<Supervisor>,
    /// 每个角色每条车道的通道。进程崩了就把条目摘掉，下次请求重新拉起。
    ///
    /// 2026-12-17：键从 `ModelRole` 扩成 `(ModelRole, u8)`，支持并发模式下的第二套
    /// 生成核（lane=1）。`speech_input` 只有 lane 0，永远单份。
    ///
    /// **锁顺序**：先 [`Self::channels`] 后 [`Self::supervisor`]，反向从不出现。
    channels: Mutex<HashMap<(ModelRole, u8), Arc<dyn WorkerChannel>>>,
    /// 各角色各车道连续超时次数。
    timeout_streak: Mutex<HashMap<(ModelRole, u8), u32>>,
    /// 并发槽位数（1 或 2）。由 `set_active_slots` 更新；1 时所有请求都走 lane 0。
    active_slots: std::sync::atomic::AtomicUsize,
    /// 作业号计数器，进程内唯一。
    job_counter: AtomicU64,
    /// 运行期开关闸门（2026-12-17 加）：每次请求/拉起前问一句「这个角色现在被允许吗」。
    ///
    /// `None` 表示不设闸，只看配置层 `WorkerConfig.enabled`（单元测试用）。
    /// 生产由 `main.rs` 注入一个读 `Arc<Mutex<SwitchStore>>` 的闭包——
    /// 这样开关一关，下一次调用立刻返回 `Disabled` 并丢掉通道（析构杀子进程），
    /// 不需要重启 console-garden。`set_role_enabled` 负责「关的即刻」回收。
    gate: Option<Arc<dyn Fn(ModelRole) -> bool + Send + Sync>>,
}

impl SubprocessAdapter {
    /// 生产构造：真的拉起子进程。
    pub fn new(cfg: ModelConfig, max_restarts: u32, default_timeout: Duration) -> Self {
        Self::with_spawner(
            cfg,
            max_restarts,
            default_timeout,
            Arc::new(process::ProcessSpawner),
        )
    }

    /// 注入运行期闸门（读实时开关）。见 [`Self::gate`]。
    pub fn with_gate(self, gate: Arc<dyn Fn(ModelRole) -> bool + Send + Sync>) -> Self {
        Self {
            gate: Some(gate),
            ..self
        }
    }

    /// 注入通道工厂。测试用它塞假通道，生产用 [`Self::new`]。
    pub fn with_spawner(
        cfg: ModelConfig,
        max_restarts: u32,
        default_timeout: Duration,
        spawner: Arc<dyn ChannelSpawner>,
    ) -> Self {
        let supervisor = Supervisor::new(max_restarts, &cfg);
        Self {
            cfg,
            default_timeout,
            spawner,
            supervisor: Mutex::new(supervisor),
            channels: Mutex::new(HashMap::new()),
            timeout_streak: Mutex::new(HashMap::new()),
            active_slots: std::sync::atomic::AtomicUsize::new(1),
            job_counter: AtomicU64::new(0),
            gate: None,
        }
    }

    /// 当前健康状态，供健康检查入口查。
    pub fn health(&self, role: ModelRole) -> Health {
        lock(&self.supervisor).health(role).clone()
    }

    /// 手动关掉一个模块：放下全部车道的通道（析构即杀进程），监管表转 `Disabled`。
    ///
    /// 关掉后即使再调用，也会明确回「模块已停用」，不会悄悄拉起进程。
    pub fn shutdown(&self, role: ModelRole) {
        lock(&self.channels).retain(|(r, _), _| *r != role);
        lock(&self.timeout_streak).retain(|(r, _), _| *r != role);
        lock(&self.supervisor).disable(role);
    }

    /// 当前生效的并发槽位数（1 或 2）。
    pub fn active_slots(&self) -> usize {
        self.active_slots.load(Ordering::SeqCst)
    }

    /// 单次推理超时：配置里非零就用它，否则用全局默认。
    fn timeout_for(&self, role: ModelRole) -> Duration {
        let ms = self.cfg.get(role).timeout_ms;
        if ms == 0 {
            self.default_timeout
        } else {
            Duration::from_millis(ms)
        }
    }

    fn next_job_id(&self, role: ModelRole) -> String {
        let n = self.job_counter.fetch_add(1, Ordering::Relaxed);
        format!("{}-{n}", role.as_str())
    }

    /// 把在飞记录从监管表里平掉。
    ///
    /// `Supervisor` 只给了 `settle` 这一个公开的移除入口，所以这里借它做账：
    /// 返回值丢弃——超时与否已经在 `exchange` 里由 `timeout_at` 判过了，
    /// 再让 `settle` 判一次只会在边界上出现两套结论。
    fn settle_job(&self, job_id: &str) {
        let _ = lock(&self.supervisor).settle(job_id, job_id, ());
    }

    /// 拿一条可用通道，必要时拉起。
    ///
    /// **一次调用只拉一次**：失败就交给监管表记账并返回可诊断错误，下一次请求
    /// 再试。不在一次调用里连着重启——那样一次故障就能把 `max_restarts`
    /// 的额度瞬间烧光，真正该等的是下一次业务请求。
    ///
    /// 2026-12-18：单进程多车道复用。
    ///
    /// 所有角色物理进程槽统一收敛到 `(role, 0)`，只拉起 1 个 OS 进程；
    /// 并发车道号通过请求头里的逻辑 `"lane": 0|1` 传入进程内线程池，
    /// 让 `speech_output` 共享唯一一份 `MossCodec`、`motion` 共享唯一一份 CUDA context 与 `text_encoder.onnx`。
    ///
    /// 全程同步：不在临界区里 await。
    fn acquire(&self, role: ModelRole, _lane: u8) -> Result<Arc<dyn WorkerChannel>, Fault> {
        let key = (role, 0);
        let mut channels = lock(&self.channels);
        if let Some(existing) = channels.get(&key) {
            if existing.is_alive() {
                return Ok(existing.clone());
            }
            // 通道已死（进程崩了 / 协议违规被关掉）：摘掉，下面重新拉起。
            channels.remove(&key);
        }

        let cfg = self.cfg.get(role).clone();
        if cfg.program.is_none() {
            return Err(Fault::NotConfigured);
        }
        if !cfg.enabled {
            return Err(Fault::Disabled);
        }

        match self.spawner.spawn_lane(role, &cfg, 0) {
            Ok(channel) => {
                channels.insert(key, channel.clone());
                drop(channels);
                lock(&self.supervisor).mark_ready(role);
                // 进程换代：清掉该角色所有逻辑车道的旧超时计数，避免旧进程状态串到新进程。
                lock(&self.timeout_streak).retain(|(r, _), _| *r != role);
                Ok(channel)
            }
            Err(error) => {
                let detail = error.detail().to_string();
                // 先放掉通道表的锁再动监管表，维持「channels → supervisor」的锁序。
                drop(channels);
                let can_retry = lock(&self.supervisor).mark_failed(role, detail.clone());
                if !can_retry {
                    // 到上限：转 GivenUp，从此不再拉起。
                    return Err(Fault::GivenUp { reason: detail });
                }
                Err(Fault::SpawnFailed { detail })
            }
        }
    }

    /// 运行期闸门检查（2026-12-17 加）。
    ///
    /// 闸门说「关」：若还有活通道立刻摘掉（析构杀子进程），监管表转 `Disabled`，
    /// 返回 `true` 表示已停用（调用方应回 `Disabled` 错）。
    /// 闸门说「开」：若监管表还停在 `Disabled`/`GivenUp`（之前被关过或曾放弃），
    /// 恢复为 `Stopped` 并清失败计数，让这次请求可以重新拉起。
    fn gate_blocks(&self, role: ModelRole) -> bool {
        let Some(gate) = &self.gate else {
            return false;
        };
        if !gate(role) {
            // 先摘通道再动监管表，保持 channels → supervisor 锁序。
            lock(&self.channels).retain(|(r, _), _| *r != role);
            lock(&self.timeout_streak).retain(|(r, _), _| *r != role);
            lock(&self.supervisor).disable(role);
            return true;
        }
        // 开关开着：把曾经 Disabled/GivenUp 的角色恢复为可拉起（不动 Ready/Starting）。
        let cfg = self.cfg.get(role);
        if cfg.program.is_some() && cfg.enabled {
            let mut sup = lock(&self.supervisor);
            if matches!(sup.health(role), Health::Disabled | Health::GivenUp { .. }) {
                sup.enable(role);
            }
        }
        false
    }

    /// 把该角色的单物理进程通道标记为不可用：摘掉（析构杀进程）并清掉该角色全部逻辑车道的旧超时计数。
    fn drop_channel(&self, role: ModelRole, _lane: u8) {
        lock(&self.channels).remove(&(role, 0));
        lock(&self.timeout_streak).retain(|(r, _), _| *r != role);
    }

    /// 发一个作业，等回帧。第二个返回值是本端**实测**耗时（毫秒）。
    ///
    /// 不用子进程自报的数：那是它自己看到的，跟调用方感受到的延迟不是一回事。
    async fn exchange(
        &self,
        role: ModelRole,
        lane: u8,
        job_id: &str,
        header: Value,
        payload: Vec<u8>,
    ) -> (Result<Frame, ExchangeError>, u64) {
        let started = Instant::now();
        let elapsed_ms = || started.elapsed().as_millis() as u64;
        // 单物理进程槽位仍是 (role, 0)，但连续超时计数按逻辑车道 (role, lane) 独立统计。
        let streak_key = (role, lane);

        // 2026-12-17：运行期开关闸门先过一道。开关关着立刻回 Disabled（并回收通道），
        // 不会走到下面的拉起逻辑 —— 「关着绝不拉起」在适配器这一层也成立。
        if self.gate_blocks(role) {
            return (Err(ExchangeError::Fault(Fault::Disabled)), elapsed_ms());
        }

        // 先过监管表：关掉的、放弃的模块当场回错，不去拉起进程。
        let deadline = {
            let mut sup = lock(&self.supervisor);
            match sup.health(role) {
                Health::Disabled => {
                    let fault = if self.cfg.get(role).program.is_none() {
                        Fault::NotConfigured
                    } else {
                        Fault::Disabled
                    };
                    return (Err(ExchangeError::Fault(fault)), elapsed_ms());
                }
                Health::GivenUp { reason } => {
                    let fault = Fault::GivenUp {
                        reason: reason.clone(),
                    };
                    return (Err(ExchangeError::Fault(fault)), elapsed_ms());
                }
                // Stopped / Starting / Failed / Ready：没通道就拉起。
                _ => {}
            }
            sup.begin_job(job_id, role, self.timeout_for(role)).deadline
        };

        let channel = match self.acquire(role, 0) {
            Ok(channel) => channel,
            Err(fault) => {
                self.settle_job(job_id);
                return (Err(ExchangeError::Fault(fault)), elapsed_ms());
            }
        };

        let frame = Frame::with_payload(header, payload);
        let deadline = tokio::time::Instant::from_std(deadline);
        match tokio::time::timeout_at(deadline, channel.request(job_id, frame)).await {
            Ok(Ok(response)) => {
                self.settle_job(job_id);
                lock(&self.timeout_streak).remove(&streak_key);
                lock(&self.supervisor).mark_ready(role);
                (Ok(response), elapsed_ms())
            }
            Ok(Err(error)) => {
                // 管道断了 = 进程没了。摘掉物理通道并清理该角色全部逻辑车道旧状态，下次请求重新拉起。
                self.drop_channel(role, lane);
                let mut detail = error.to_string();
                if let Some(diag) = channel.diagnostics() {
                    detail.push('；');
                    detail.push_str(&diag);
                }
                let allowed =
                    lock(&self.supervisor).mark_failed(role, format!("通道中断：{detail}"));
                if !allowed {
                    tracing::error!("{} 连续失败达到上限，停止自动重启", role.as_str());
                }
                self.settle_job(job_id);
                (
                    Err(ExchangeError::Fault(Fault::Crashed { detail })),
                    elapsed_ms(),
                )
            }
            Err(_) => {
                let ms = elapsed_ms();
                let streak = {
                    let mut streaks = lock(&self.timeout_streak);
                    let n = streaks.entry(streak_key).or_insert(0);
                    *n += 1;
                    *n
                };
                if streak >= TIMEOUTS_BEFORE_RESPAWN {
                    // 连续卡这么久，多半是死锁或显存卡住，重启才是出路；drop_channel 会一并清掉全车道旧计数。
                    tracing::warn!("{} 车道 {lane} 连续 {streak} 次超时，丢通道并重新拉起", role.as_str());
                    self.drop_channel(role, lane);
                }
                self.settle_job(job_id);
                (Err(ExchangeError::TimedOut { elapsed_ms: ms }), ms)
            }
        }
    }
}

impl SubprocessAdapter {
    /// 构造带完整声音参数的 synthesize 请求头（`voicePath` / `speed` / `volume` / `voiceId`）。
    fn build_synthesize_header(job_id: String, text: &str, voice: &super::VoiceSpec) -> Value {
        let mut header = json!({
            "v": PROTOCOL_VERSION,
            "jobId": job_id,
            "op": "synthesize",
            "text": text,
            "speed": voice.speed,
            "volume": voice.volume,
        });
        if let Some(id) = voice.voice_id.as_deref() {
            if !id.is_empty() {
                header["voiceId"] = Value::from(id);
            }
        }
        if let Some(p) = voice.voice_path.as_deref() {
            if !p.is_empty() {
                header["voicePath"] = Value::from(p);
            }
        }
        header
    }
}

impl ModelAdapter for SubprocessAdapter {
    /// 2026-12-17：开关热切换时由 `POST /v1/config/switches` 调用。
    /// 关 ⇒ 立刻丢通道（析构杀子进程）并把监管表转 `Disabled`。
    /// 开 ⇒ 若配置层允许，把 `Disabled`/`GivenUp` 恢复为 `Stopped`。
    fn set_role_enabled(&self, role: ModelRole, enabled: bool) {
        if !enabled {
            lock(&self.channels).retain(|(r, _), _| *r != role);
            lock(&self.supervisor).disable(role);
            lock(&self.timeout_streak).retain(|(r, _), _| *r != role);
        } else {
            let cfg = self.cfg.get(role);
            if cfg.program.is_some() && cfg.enabled {
                lock(&self.supervisor).enable(role);
            }
        }
    }

    fn prewarm_role(&self, role: ModelRole) {
        if self.gate_blocks(role) {
            return;
        }
        match self.acquire(role, 0) {
            Ok(_) => tracing::info!("模型 {} 预热进程已拉起", role.as_str()),
            Err(fault) => tracing::warn!("模型 {} 预热拉起失败：{:?}", role.as_str(), fault),
        }
    }

    /// 2026-12-18：并发槽位数变化通知（单进程多车道模式下仅更新逻辑槽位上限，不销毁主进程）。
    fn set_active_slots(&self, slots: usize) {
        let slots = slots.clamp(1, 2);
        self.active_slots.swap(slots, Ordering::SeqCst);
    }

    fn lanes_status(&self) -> Vec<(ModelRole, u8)> {
        let channels = lock(&self.channels);
        let mut lanes: Vec<(ModelRole, u8)> = channels.keys().copied().collect();
        lanes.sort_by_key(|(r, l)| (r.as_str(), *l));
        lanes
    }

    fn transcribe<'a>(
        &'a self,
        wav: &'a [u8],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = JobOutcome<Transcription>> + Send + 'a>>
    {
        Box::pin(async move {
            let role = ModelRole::SpeechInput;
            if wav.is_empty() {
                // 空录音没必要惊动模型。明确报错，别让子进程拿空文件白跑一遍。
                return Fault::InvalidInput {
                    detail: "转写输入是空录音".to_string(),
                }
                .into_outcome();
            }
            let job_id = self.next_job_id(role);
            let header = json!({
                "v": PROTOCOL_VERSION,
                "jobId": job_id,
                "op": "transcribe",
                "format": "wav",
                "payloadBytes": wav.len(),
            });
            // 引擎自己回的错误可能比请求头里写的还准（比如子进程顺手转码了），
            // 所以这里传 wav 的副本，头部里的长度只是给子进程做预分配提示。
            let (result, elapsed_ms) = self.exchange(role, 0, &job_id, header, wav.to_vec()).await;
            finish_transcription(result, elapsed_ms)
        })
    }

    fn synthesize<'a>(
        &'a self,
        text: &'a str,
        voice_id: Option<&'a str>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = JobOutcome<Synthesis>> + Send + 'a>>
    {
        Box::pin(async move {
            let role = ModelRole::SpeechOutput;
            if text.trim().is_empty() {
                return Fault::InvalidInput {
                    detail: "合成文本为空".to_string(),
                }
                .into_outcome();
            }
            let job_id = self.next_job_id(role);
            let mut header = json!({
                "v": PROTOCOL_VERSION,
                "jobId": job_id,
                "op": "synthesize",
                "text": text,
            });
            if let Some(voice) = voice_id {
                header["voiceId"] = Value::from(voice);
            }
            let (result, elapsed_ms) = self.exchange(role, 0, &job_id, header, Vec::new()).await;
            finish_synthesis(result, elapsed_ms)
        })
    }

    /// 带完整声音参数的合成：把 `voicePath`、`speed`、`volume` 与 `voiceId` 一起放进请求头。
    /// 默认走主槽位 lane 0。
    fn synthesize_with_voice<'a>(
        &'a self,
        text: &'a str,
        voice: &'a VoiceSpec,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = JobOutcome<Synthesis>> + Send + 'a>>
    {
        self.synthesize_with_voice_on(0, text, voice)
    }

    /// 2026-12-18：带车道号的合成（单物理进程多车道并发）。
    ///
    /// 物理进程槽位统一收敛到 `(SpeechOutput, 0)`，共享唯一一份 Audio-Tokenizer 编解码器；
    /// 请求头携带逻辑 `"lane": 0|1` 交由 worker 内线程池调度，active_slots=1 时强制 lane=0。
    fn synthesize_with_voice_on<'a>(
        &'a self,
        lane: u8,
        text: &'a str,
        voice: &'a VoiceSpec,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = JobOutcome<Synthesis>> + Send + 'a>>
    {
        Box::pin(async move {
            let role = ModelRole::SpeechOutput;
            if text.trim().is_empty() {
                return Fault::InvalidInput {
                    detail: "合成文本为空".to_string(),
                }
                .into_outcome();
            }
            let lane = if self.active_slots() >= 2 { lane.min(1) } else { 0 };
            let job_id = format!("l{lane}-{}", self.next_job_id(role));
            let mut header = Self::build_synthesize_header(job_id.clone(), text, voice);
            header["lane"] = Value::from(lane);
            let (result, elapsed_ms) = self.exchange(role, lane, &job_id, header, Vec::new()).await;
            finish_synthesis(result, elapsed_ms)
        })
    }
    /// 生成一个动作包。
    ///
    /// 请求头带 `op: "generate_motion"`、动作词提示词和起始姿势；
    /// 响应头回 `assetId` / `sourceSkeleton` / `durationMs`，动作包字节在载荷里。
    /// 默认走主槽位 lane 0。
    fn generate_motion<'a>(
        &'a self,
        prompt: &'a str,
        posture: crate::protocol::Posture,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = JobOutcome<GeneratedMotion>> + Send + 'a>>
    {
        self.generate_motion_on(0, prompt, posture, 80)
    }

    /// 2026-12-18：带车道号的动作生成（ARDY-mini 单进程多车道并发，共享 text_encoder 与 CUDA context）。
    fn generate_motion_on<'a>(
        &'a self,
        lane: u8,
        prompt: &'a str,
        posture: crate::protocol::Posture,
        frames: u32,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = JobOutcome<GeneratedMotion>> + Send + 'a>>
    {
        Box::pin(async move {
            let role = ModelRole::Motion;
            if prompt.trim().is_empty() {
                return Fault::InvalidInput {
                    detail: "动作提示词为空".to_string(),
                }
                .into_outcome();
            }
            let slots = self.active_slots();
            let lane = if slots >= 2 { lane.min(1) } else { 0 };
            let job_id = format!("l{lane}-{}", self.next_job_id(role));
            let header = json!({
                "v": PROTOCOL_VERSION,
                "jobId": job_id,
                "op": "generate_motion",
                "frames": frames,
                "activeSlots": slots,
                "prompt": prompt,
                // 起始姿势必须传：坐着的骨架套站姿动作会穿模。
                "posture": posture_str(posture),
                "lane": lane,
            });
            let (result, elapsed_ms) = self.exchange(role, lane, &job_id, header, Vec::new()).await;
            finish_motion(result, elapsed_ms)
        })
    }

    fn resolve_addressee<'a>(
        &'a self,
        req: &'a crate::models::AddresseeRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = JobOutcome<crate::models::AddresseeResult>> + Send + 'a>,
    > {
        Box::pin(async move {
            let role = ModelRole::SpeechInput;
            let job_id = self.next_job_id(role);
            let header = json!({
                "v": PROTOCOL_VERSION,
                "jobId": job_id,
                "op": "resolve_addressee",
                "text": req.text,
                "members": req.members,
                "present": req.present,
                "audible": req.audible,
                "gaze": req.gaze,
                "recent": req.recent,
                "payloadBytes": 0,
            });
            let (result, elapsed_ms) = self.exchange(role, 0, &job_id, header, Vec::new()).await;
            finish_addressee(result, elapsed_ms)
        })
    }
}

fn finish_addressee(
    result: Result<Frame, ExchangeError>,
    measured_ms: u64,
) -> JobOutcome<crate::models::AddresseeResult> {
    let frame = match result {
        Ok(frame) => frame,
        Err(ExchangeError::TimedOut { elapsed_ms }) => {
            return JobOutcome::Timeout { elapsed_ms };
        }
        Err(ExchangeError::Fault(fault)) => return fault.into_outcome(),
    };
    let h = &frame.header;
    if h.get("ok").and_then(|v| v.as_bool()) == Some(false) {
        if let Some(err_obj) = h.get("error").filter(|v| v.is_object()) {
            let code = err_obj
                .get("code")
                .and_then(|v| v.as_str())
                .or_else(|| h.get("code").and_then(|v| v.as_str()))
                .unwrap_or("addressee_error")
                .to_string();
            let msg = err_obj
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("受话人模型报错")
                .to_string();
            return Fault::WorkerError { code, message: msg }.into_outcome();
        }
        let msg = h
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("受话人模型报错")
            .to_string();
        return Fault::WorkerError {
            code: h
                .get("code")
                .and_then(|v| v.as_str())
                .unwrap_or("addressee_error")
                .to_string(),
            message: msg,
        }
        .into_outcome();
    }
    let targets: Vec<String> = h
        .get("targets")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let all_execute = h
        .get("allExecute")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let fallback = h.get("fallback").and_then(|v| v.as_bool()).unwrap_or(false);
    let reason = h
        .get("reason")
        .and_then(|v| v.as_str())
        .unwrap_or("受话人 ONNX 判定")
        .to_string();
    let elapsed_ms = h.get("ms").and_then(|v| v.as_u64()).unwrap_or(measured_ms);
    JobOutcome::Ok(crate::models::AddresseeResult {
        targets,
        all_execute,
        reason,
        fallback,
        elapsed_ms,
    })
}

/// 姿势的线上写法。跟 `Posture` 的 serde 命名保持一致。
fn posture_str(posture: crate::protocol::Posture) -> &'static str {
    match posture {
        crate::protocol::Posture::Standing => "standing",
        crate::protocol::Posture::Sitting => "sitting",
        crate::protocol::Posture::Walking => "walking",
    }
}

/// 通道结果收尾成转写结果。
fn finish_transcription(
    result: Result<Frame, ExchangeError>,
    measured_ms: u64,
) -> JobOutcome<Transcription> {
    let frame = match result {
        Ok(frame) => frame,
        Err(ExchangeError::TimedOut { elapsed_ms }) => {
            return JobOutcome::Timeout { elapsed_ms };
        }
        Err(ExchangeError::Fault(fault)) => return fault.into_outcome(),
    };
    match parse_transcription(frame, measured_ms) {
        Ok(t) => JobOutcome::Ok(t),
        Err(fault) => fault.into_outcome(),
    }
}

/// 通道结果收尾成合成结果。
fn finish_synthesis(
    result: Result<Frame, ExchangeError>,
    measured_ms: u64,
) -> JobOutcome<Synthesis> {
    let frame = match result {
        Ok(frame) => frame,
        Err(ExchangeError::TimedOut { elapsed_ms }) => {
            return JobOutcome::Timeout { elapsed_ms };
        }
        Err(ExchangeError::Fault(fault)) => return fault.into_outcome(),
    };
    match parse_synthesis(frame, measured_ms) {
        Ok(s) => JobOutcome::Ok(s),
        Err(fault) => fault.into_outcome(),
    }
}

/// 通道结果收尾成动作生成结果。
fn finish_motion(
    result: Result<Frame, ExchangeError>,
    measured_ms: u64,
) -> JobOutcome<GeneratedMotion> {
    let frame = match result {
        Ok(frame) => frame,
        Err(ExchangeError::TimedOut { elapsed_ms }) => {
            return JobOutcome::Timeout { elapsed_ms };
        }
        Err(ExchangeError::Fault(fault)) => return fault.into_outcome(),
    };
    match parse_motion(frame, measured_ms) {
        Ok(m) => JobOutcome::Ok(m),
        Err(fault) => fault.into_outcome(),
    }
}

/// 解析动作生成响应。
fn parse_motion(frame: Frame, measured_ms: u64) -> Result<GeneratedMotion, Fault> {
    let Frame { header, payload } = frame;
    if let Some(fault) = worker_error(&header) {
        return Err(fault);
    }
    let asset_id = header
        .get("assetId")
        .and_then(Value::as_str)
        .ok_or_else(|| Fault::Protocol {
            // 说清「没找到什么」和「可能的原因」：字段嵌错了层是最常见的一种，
            // 只说「缺少 assetId」会让人去翻协议文档猜。
            detail: format!(
                "动作响应缺少字符串字段 assetId（顶层键有：{}）",
                top_level_keys(&header)
            ),
        })?
        .to_string();
    // 工件 ID 会被当文件名用，必须在这里就挡掉穿越写法。
    if !is_safe_asset_id(&asset_id) {
        return Err(Fault::Protocol {
            detail: format!("动作响应的 assetId 含非法字符：{asset_id}"),
        });
    }
    let source_skeleton = header
        .get("sourceSkeleton")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let duration_ms = header
        .get("durationMs")
        .and_then(Value::as_u64)
        .ok_or_else(|| Fault::Protocol {
            detail: format!(
                "动作响应缺少非负整数字段 durationMs（顶层键有：{}）",
                top_level_keys(&header)
            ),
        })?;
    if payload.is_empty() {
        return Err(Fault::Protocol {
            detail: "动作响应载荷为空（应有 BVH 源动作包字节）".to_string(),
        });
    }
    // 也把 durationMs 的来源保持在响应头；载荷是动作包本体（BVH 文本）。
    let _ = &header;
    Ok(GeneratedMotion {
        asset_id,
        source_skeleton,
        duration_ms,
        elapsed_ms: measured_ms,
        bytes: payload,
    })
}

/// 资源 ID 只允许字母、数字、`-`、`_`。
///
/// 跟 `store::safe_file_name` 同一套判据：这个 ID 会被当文件名用，
/// 收到 `../../etc/passwd` 就直接写穿数据目录了。
fn is_safe_asset_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// 头部顶层的键名，拼成一行用于诊断。
///
/// 解析失败时把「对面实际给了什么」带进错误信息：否则只能靠猜是版本不对、
/// 字段嵌错了层、还是子进程根本没按协议回。
fn top_level_keys(header: &Value) -> String {
    const LIMIT: usize = 12;
    let Some(map) = header.as_object() else {
        return "（头部不是对象）".to_string();
    };
    let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let shown = keys.len().min(LIMIT);
    let mut out = keys[..shown].join(", ");
    if keys.len() > shown {
        out.push_str(&format!(" 等 {} 个", keys.len()));
    }
    out
}

/// 看头部是不是 `ok: false`。是就拆出子进程自报的错误码与消息。
fn worker_error(header: &Value) -> Option<Fault> {
    match header.get("ok").and_then(Value::as_bool) {
        Some(true) => None,
        Some(false) => {
            let error = header.get("error");
            let code = error
                .and_then(|e| e.get("code"))
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            let message = error
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("子进程报错但没给消息")
                .to_string();
            Some(Fault::WorkerError { code, message })
        }
        None => Some(Fault::Protocol {
            detail: "响应头部缺少布尔字段 ok".to_string(),
        }),
    }
}

/// 解析转写响应。
fn parse_transcription(frame: Frame, measured_ms: u64) -> Result<Transcription, Fault> {
    if let Some(fault) = worker_error(&frame.header) {
        return Err(fault);
    }
    let text = frame
        .header
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| Fault::Protocol {
            detail: "转写响应缺少字符串字段 text".to_string(),
        })?
        .to_string();

    let emotion = match frame.header.get("emotion") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let label =
                value
                    .get("label")
                    .and_then(Value::as_str)
                    .ok_or_else(|| Fault::Protocol {
                        detail: "emotion 缺少字符串字段 label".to_string(),
                    })?;
            let raw =
                value
                    .get("score")
                    .and_then(Value::as_f64)
                    .ok_or_else(|| Fault::Protocol {
                        detail: "emotion 缺少数值字段 score".to_string(),
                    })?;
            // 语义是 0..=1。浮点偶有 1.0000001，夹到边界比判违规有用；
            // 真正离谱的值也夹住，免得一个越界数让整段有效转写白跑。
            let score = raw.clamp(0.0, 1.0) as f32;
            Some(VoiceEmotion {
                label: label.to_string(),
                score,
            })
        }
    };

    // 2026-12-17：worker 的 Silero VAD 复核判定「不是人声」时会回 vadSkipped=true + text=""。
    let vad_skipped = frame.header.get("vadSkipped").and_then(Value::as_bool).unwrap_or(false);

    Ok(Transcription {
        text,
        emotion,
        elapsed_ms: measured_ms,
        vad_skipped,
    })
}

/// 解析合成响应：分段的字节在载荷里，头部只给偏移与长度。
fn parse_synthesis(frame: Frame, measured_ms: u64) -> Result<Synthesis, Fault> {
    if let Some(fault) = worker_error(&frame.header) {
        return Err(fault);
    }
    let chunks_value = frame
        .header
        .get("chunks")
        .and_then(Value::as_array)
        .ok_or_else(|| Fault::Protocol {
            detail: "合成响应缺少数组字段 chunks".to_string(),
        })?;

    // 空数组是合法的：静音、或者文本被判定为无可合成内容。
    // 不判违规——那会让一条「本来就没声音」的台词变成一个错误。
    let mut chunks = Vec::with_capacity(chunks_value.len());
    let mut covered = 0usize;
    for (index, item) in chunks_value.iter().enumerate() {
        let duration_ms = item
            .get("durationMs")
            .and_then(Value::as_u64)
            .ok_or_else(|| Fault::Protocol {
                detail: format!("chunks[{index}] 缺少非负整数字段 durationMs"),
            })?;
        let offset = item
            .get("offset")
            .and_then(Value::as_u64)
            .ok_or_else(|| Fault::Protocol {
                detail: format!("chunks[{index}] 缺少非负整数字段 offset"),
            })? as usize;
        let len = item
            .get("len")
            .and_then(Value::as_u64)
            .ok_or_else(|| Fault::Protocol {
                detail: format!("chunks[{index}] 缺少非负整数字段 len"),
            })? as usize;
        let end = offset.checked_add(len).ok_or_else(|| Fault::Protocol {
            detail: format!("chunks[{index}] 的 offset + len 溢出"),
        })?;
        if end > frame.payload.len() {
            return Err(Fault::Protocol {
                detail: format!(
                    "chunks[{index}] 声明 {offset}..{end}，但载荷只有 {} 字节",
                    frame.payload.len()
                ),
            });
        }
        covered += len;
        chunks.push(SynthesizedChunk {
            bytes: frame.payload[offset..end].to_vec(),
            duration_ms,
        });
    }

    // 分段没覆盖全部载荷说明偏移算错了，多出来的字节是脏数据。
    if covered != frame.payload.len() {
        return Err(Fault::Protocol {
            detail: format!(
                "分段合计 {covered} 字节，与载荷 {} 字节对不上",
                frame.payload.len()
            ),
        });
    }

    let voice_info = frame
        .header
        .get("voice")
        .map(|v| super::SynthesisVoiceInfo {
            path: v.get("path").and_then(Value::as_str).unwrap_or("").to_string(),
            fallback: v.get("fallback").and_then(Value::as_bool).unwrap_or(false),
            reason: v.get("reason").and_then(Value::as_str).unwrap_or("").to_string(),
            voice_id: v.get("voiceId").and_then(Value::as_str).unwrap_or("").to_string(),
        })
        .unwrap_or_default();

    Ok(Synthesis {
        chunks,
        elapsed_ms: measured_ms,
        voice_info,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::WorkerConfig;
    use std::collections::VecDeque;

    // ── 假件 ────────────────────────────────────────────────────────────
    //
    // 测试一律不拉起外部进程：通道是注入的假件，连「拉起」这一步都被替换掉。

    /// 一次请求要装作什么反应。
    #[derive(Clone)]
    enum Reply {
        /// 正常回这一帧。
        Frame(Frame),
        /// 永远不回（模拟进程卡死 / 死锁）。
        Hang,
        /// 通道断了（模拟进程崩溃）。
        Broken(&'static str),
    }

    /// 假通道。`plan` 按请求顺序取，取完了重复最后一个。
    struct FakeChannel {
        plan: Mutex<VecDeque<Reply>>,
        alive: std::sync::atomic::AtomicBool,
    }

    impl FakeChannel {
        /// 不叫 `new`：它返回的是 trait 对象，`new` 在 clippy 眼里该返回 `Self`。
        fn boxed(plan: Vec<Reply>) -> Arc<dyn WorkerChannel> {
            Arc::new(Self {
                plan: Mutex::new(plan.into()),
                alive: std::sync::atomic::AtomicBool::new(true),
            })
        }
    }

    impl WorkerChannel for FakeChannel {
        fn request<'a>(&'a self, _job_id: &'a str, _frame: Frame) -> RequestFuture<'a> {
            Box::pin(async move {
                let next = {
                    let mut plan = lock(&self.plan);
                    if plan.len() > 1 {
                        plan.pop_front()
                    } else {
                        plan.front().cloned()
                    }
                };
                match next {
                    Some(Reply::Frame(frame)) => Ok(frame),
                    Some(Reply::Broken(detail)) => {
                        self.alive.store(false, Ordering::SeqCst);
                        Err(ChannelError::Closed {
                            detail: detail.to_string(),
                        })
                    }
                    Some(Reply::Hang) | None => {
                        // 永不作答，交给外层的 timeout_at 裁决。
                        std::future::pending::<()>().await;
                        unreachable!("pending 不该返回")
                    }
                }
            })
        }

        fn is_alive(&self) -> bool {
            self.alive.load(Ordering::SeqCst)
        }

        fn diagnostics(&self) -> Option<String> {
            Some("假通道 stderr 尾巴".to_string())
        }
    }

    /// 可编排的通道工厂。按第几次被调用来决定返回什么。
    struct ScriptedSpawner {
        calls: std::sync::atomic::AtomicUsize,
        make: SpawnPlan,
    }

    /// 工厂的决策函数。单独起名，避免 clippy 的 `type_complexity` 报警。
    type SpawnPlan = Box<dyn Fn(usize) -> Result<Arc<dyn WorkerChannel>, SpawnError> + Send + Sync>;

    impl ScriptedSpawner {
        fn new(
            make: impl Fn(usize) -> Result<Arc<dyn WorkerChannel>, SpawnError> + Send + Sync + 'static,
        ) -> Arc<Self> {
            Arc::new(Self {
                calls: std::sync::atomic::AtomicUsize::new(0),
                make: Box::new(make),
            })
        }

        fn call_count(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl ChannelSpawner for ScriptedSpawner {
        fn spawn(
            &self,
            _role: ModelRole,
            _cfg: &WorkerConfig,
        ) -> Result<Arc<dyn WorkerChannel>, SpawnError> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            (self.make)(n)
        }
    }

    // ── 夹具 ────────────────────────────────────────────────────────────

    fn worker(timeout_ms: u64) -> WorkerConfig {
        WorkerConfig {
            program: Some("fake-worker.exe".into()),
            args: vec![],
            cwd: None,
            enabled: true,
            timeout_ms,
        }
    }

    fn cfg_all(timeout_ms: u64) -> ModelConfig {
        let w = worker(timeout_ms);
        ModelConfig {
            speech_output: w.clone(),
            motion: w.clone(),
            speech_input: w,
        }
    }

    fn adapter_with(
        cfg: ModelConfig,
        max_restarts: u32,
        timeout: Duration,
        spawner: Arc<ScriptedSpawner>,
    ) -> SubprocessAdapter {
        SubprocessAdapter::with_spawner(cfg, max_restarts, timeout, spawner)
    }

    /// 一个转写成功的响应帧。
    fn transcribed(text: &str) -> Frame {
        Frame::new(json!({
            "v": PROTOCOL_VERSION,
            "ok": true,
            "text": text,
            "emotion": { "label": "happy", "score": 0.82 },
        }))
    }

    // ── 正常路径 ────────────────────────────────────────────────────────

    #[tokio::test]
    async fn transcribe_parses_text_and_emotion() {
        let spawner = ScriptedSpawner::new(|_| {
            Ok(FakeChannel::boxed(vec![Reply::Frame(transcribed("你好"))]))
        });
        let adapter = adapter_with(cfg_all(0), 3, Duration::from_secs(5), spawner.clone());

        let out = adapter.transcribe(b"RIFF-fake-wav").await;
        match out {
            JobOutcome::Ok(t) => {
                assert_eq!(t.text, "你好");
                let emotion = t.emotion.expect("情绪该被解析出来");
                assert_eq!(emotion.label, "happy");
                assert!(
                    (emotion.score - 0.82).abs() < 1e-6,
                    "实得 {}",
                    emotion.score
                );
            }
            other => panic!("该成功，实得 {other:?}"),
        }
        assert_eq!(spawner.call_count(), 1, "只该拉起一次");
    }

    #[tokio::test]
    async fn missing_emotion_is_none_not_an_error() {
        // 文档明确：情绪缺失时有效文字仍可投递。
        let frame = Frame::new(json!({ "ok": true, "text": "只有文字" }));
        let spawner = ScriptedSpawner::new(move |_| {
            Ok(FakeChannel::boxed(vec![Reply::Frame(frame.clone())]))
        });
        let adapter = adapter_with(cfg_all(0), 3, Duration::from_secs(5), spawner);

        match adapter.transcribe(b"wav").await {
            JobOutcome::Ok(t) => {
                assert_eq!(t.text, "只有文字");
                assert!(t.emotion.is_none(), "没有情绪字段就是 None");
            }
            other => panic!("情绪缺失不该让整段失败，实得 {other:?}"),
        }
    }

    #[tokio::test]
    async fn emotion_score_out_of_range_is_clamped() {
        let frame = Frame::new(json!({
            "ok": true,
            "text": "夹一下",
            "emotion": { "label": "sad", "score": 1.0000001 },
        }));
        let spawner = ScriptedSpawner::new(move |_| {
            Ok(FakeChannel::boxed(vec![Reply::Frame(frame.clone())]))
        });
        let adapter = adapter_with(cfg_all(0), 3, Duration::from_secs(5), spawner);

        match adapter.transcribe(b"wav").await {
            JobOutcome::Ok(t) => assert_eq!(t.emotion.map(|e| e.score), Some(1.0)),
            other => panic!("实得 {other:?}"),
        }
    }

    #[tokio::test]
    async fn synthesize_slices_payload_by_chunk_offsets() {
        let frame = Frame::with_payload(
            json!({
                "ok": true,
                "chunks": [
                    { "offset": 0, "len": 3, "durationMs": 120 },
                    { "offset": 3, "len": 2, "durationMs": 80 },
                ],
            }),
            vec![1, 2, 3, 4, 5],
        );
        let spawner = ScriptedSpawner::new(move |_| {
            Ok(FakeChannel::boxed(vec![Reply::Frame(frame.clone())]))
        });
        let adapter = adapter_with(cfg_all(0), 3, Duration::from_secs(5), spawner);

        match adapter.synthesize("台词", Some("fish")).await {
            JobOutcome::Ok(s) => {
                assert_eq!(s.chunks.len(), 2);
                assert_eq!(s.chunks[0].bytes, vec![1, 2, 3]);
                assert_eq!(s.chunks[0].duration_ms, 120);
                assert_eq!(s.chunks[1].bytes, vec![4, 5]);
                assert_eq!(s.chunks[1].duration_ms, 80);
            }
            other => panic!("该成功，实得 {other:?}"),
        }
    }

    // ── ① 超时 ──────────────────────────────────────────────────────────

    #[tokio::test]
    async fn hang_becomes_timeout_not_generic_error() {
        let spawner = ScriptedSpawner::new(|_| Ok(FakeChannel::boxed(vec![Reply::Hang])));
        let adapter = adapter_with(cfg_all(0), 3, Duration::from_millis(40), spawner);

        let out = adapter.transcribe(b"wav").await;
        assert!(
            matches!(out, JobOutcome::Timeout { .. }),
            "卡死必须走 Timeout 变体，实得 {out:?}"
        );
        assert_eq!(failure_kind(&out), Some(FailureKind::TimedOut));
        assert_eq!(
            out.error_code(),
            Some(crate::protocol::ErrorCode::Timeout),
            "对外错误码要是 Timeout，不能是 Internal"
        );
    }

    #[tokio::test]
    async fn timeout_does_not_kill_the_process_on_first_strike() {
        // 慢一次不等于坏，重启会白丢模型加载时间。
        let spawner = ScriptedSpawner::new(|_| Ok(FakeChannel::boxed(vec![Reply::Hang])));
        let adapter = adapter_with(cfg_all(0), 3, Duration::from_millis(30), spawner.clone());

        let _ = adapter.transcribe(b"wav").await;
        assert_eq!(spawner.call_count(), 1, "第一次超时不该重启");
        assert_eq!(adapter.health(ModelRole::SpeechInput), Health::Ready);
    }

    #[tokio::test]
    async fn consecutive_timeouts_respawn_the_process() {
        let spawner = ScriptedSpawner::new(|_| Ok(FakeChannel::boxed(vec![Reply::Hang])));
        let adapter = adapter_with(cfg_all(0), 3, Duration::from_millis(25), spawner.clone());

        for _ in 0..TIMEOUTS_BEFORE_RESPAWN {
            let out = adapter.transcribe(b"wav").await;
            assert!(matches!(out, JobOutcome::Timeout { .. }));
        }
        assert_eq!(
            spawner.call_count(),
            1,
            "到阈值那一刻只该丢通道，拉起留给下一次请求"
        );

        // 第三次：通道已被丢掉，这次必须重新拉起。
        let _ = adapter.transcribe(b"wav").await;
        assert_eq!(spawner.call_count(), 2, "连续超时到阈值后要重新拉起");
    }

    #[tokio::test]
    async fn timeout_uses_the_deadline_from_the_supervisor() {
        // 配置里写着 25ms，全局默认 10 秒。生效的必须是配置那个。
        let spawner = ScriptedSpawner::new(|_| Ok(FakeChannel::boxed(vec![Reply::Hang])));
        let adapter = adapter_with(cfg_all(25), 3, Duration::from_secs(10), spawner);
        let started = Instant::now();
        let out = adapter.synthesize("台词", None).await;
        let took = started.elapsed();
        assert!(matches!(out, JobOutcome::Timeout { .. }), "实得 {out:?}");
        assert!(
            took < Duration::from_secs(2),
            "该按配置的 25ms 超时，实际等了 {took:?}——说明用了全局默认"
        );
    }

    // ── ② 子进程崩溃 ────────────────────────────────────────────────────

    #[tokio::test]
    async fn broken_pipe_is_reported_as_crash() {
        let spawner =
            ScriptedSpawner::new(|_| Ok(FakeChannel::boxed(vec![Reply::Broken("子进程退出码 1")])));
        let adapter = adapter_with(cfg_all(0), 3, Duration::from_secs(5), spawner);

        let out = adapter.transcribe(b"wav").await;
        assert_eq!(
            failure_kind(&out),
            Some(FailureKind::Crashed),
            "崩溃不能和格式错、超时混成一类，实得 {out:?}"
        );
        match &out {
            JobOutcome::WorkerFailed { message } => {
                assert!(message.contains("子进程崩溃"), "实得 {message}");
                assert!(
                    message.contains("子进程退出码 1"),
                    "要带原因，实得 {message}"
                );
                assert!(
                    message.contains("假通道 stderr 尾巴"),
                    "要把 stderr 尾巴带上，实得 {message}"
                );
            }
            other => panic!("实得 {other:?}"),
        }
        assert!(
            matches!(
                adapter.health(ModelRole::SpeechInput),
                Health::Failed { .. }
            ),
            "崩溃要记进监管表"
        );
    }

    #[tokio::test]
    async fn crash_is_followed_by_a_fresh_spawn() {
        let spawner = ScriptedSpawner::new(|call| {
            Ok(if call == 0 {
                FakeChannel::boxed(vec![Reply::Broken("第一次就崩")])
            } else {
                FakeChannel::boxed(vec![Reply::Frame(transcribed("恢复了"))])
            })
        });
        let adapter = adapter_with(cfg_all(0), 3, Duration::from_secs(5), spawner.clone());

        assert_eq!(
            failure_kind(&adapter.transcribe(b"wav").await),
            Some(FailureKind::Crashed)
        );
        match adapter.transcribe(b"wav").await {
            JobOutcome::Ok(t) => assert_eq!(t.text, "恢复了"),
            other => panic!("崩溃后该重新拉起并成功，实得 {other:?}"),
        }
        assert_eq!(spawner.call_count(), 2);
        assert_eq!(adapter.health(ModelRole::SpeechInput), Health::Ready);
    }

    // ── ③ 返回格式错误 ──────────────────────────────────────────────────

    #[tokio::test]
    async fn missing_text_field_is_a_protocol_error() {
        let frame = Frame::new(json!({ "ok": true }));
        let spawner = ScriptedSpawner::new(move |_| {
            Ok(FakeChannel::boxed(vec![Reply::Frame(frame.clone())]))
        });
        let adapter = adapter_with(cfg_all(0), 3, Duration::from_secs(5), spawner);

        let out = adapter.transcribe(b"wav").await;
        assert_eq!(
            failure_kind(&out),
            Some(FailureKind::Protocol),
            "实得 {out:?}"
        );
        match &out {
            JobOutcome::WorkerFailed { message } => {
                assert!(message.contains("子进程返回格式错误"), "实得 {message}");
                assert!(message.contains("text"), "要说清缺哪个字段，实得 {message}");
            }
            other => panic!("实得 {other:?}"),
        }
    }

    #[tokio::test]
    async fn missing_ok_field_is_a_protocol_error() {
        let frame = Frame::new(json!({ "text": "没说成没成" }));
        let spawner = ScriptedSpawner::new(move |_| {
            Ok(FakeChannel::boxed(vec![Reply::Frame(frame.clone())]))
        });
        let adapter = adapter_with(cfg_all(0), 3, Duration::from_secs(5), spawner);

        let out = adapter.transcribe(b"wav").await;
        assert_eq!(
            failure_kind(&out),
            Some(FailureKind::Protocol),
            "实得 {out:?}"
        );
    }

    #[tokio::test]
    async fn chunk_offset_past_the_payload_is_a_protocol_error() {
        let frame = Frame::with_payload(
            json!({ "ok": true, "chunks": [{ "offset": 0, "len": 99, "durationMs": 10 }] }),
            vec![1, 2, 3],
        );
        let spawner = ScriptedSpawner::new(move |_| {
            Ok(FakeChannel::boxed(vec![Reply::Frame(frame.clone())]))
        });
        let adapter = adapter_with(cfg_all(0), 3, Duration::from_secs(5), spawner);

        let out = adapter.synthesize("台词", None).await;
        assert_eq!(
            failure_kind(&out),
            Some(FailureKind::Protocol),
            "实得 {out:?}"
        );
        match &out {
            JobOutcome::WorkerFailed { message } => {
                assert!(message.contains("载荷只有 3 字节"), "实得 {message}")
            }
            other => panic!("实得 {other:?}"),
        }
    }

    #[tokio::test]
    async fn chunks_not_covering_the_payload_is_a_protocol_error() {
        // 只声明了 2 字节，载荷有 5 字节：多出来的是脏数据。
        let frame = Frame::with_payload(
            json!({ "ok": true, "chunks": [{ "offset": 0, "len": 2, "durationMs": 10 }] }),
            vec![1, 2, 3, 4, 5],
        );
        let spawner = ScriptedSpawner::new(move |_| {
            Ok(FakeChannel::boxed(vec![Reply::Frame(frame.clone())]))
        });
        let adapter = adapter_with(cfg_all(0), 3, Duration::from_secs(5), spawner);
        let out = adapter.synthesize("台词", None).await;
        assert_eq!(
            failure_kind(&out),
            Some(FailureKind::Protocol),
            "实得 {out:?}"
        );
    }

    #[tokio::test]
    async fn worker_reported_error_is_its_own_kind() {
        // 子进程自己说「办不了」，要能和「崩溃」「格式错」分开。
        let frame = Frame::new(json!({
            "ok": false,
            "error": { "code": "model_not_loaded", "message": "模型文件缺失" },
        }));
        let spawner = ScriptedSpawner::new(move |_| {
            Ok(FakeChannel::boxed(vec![Reply::Frame(frame.clone())]))
        });
        let adapter = adapter_with(cfg_all(0), 3, Duration::from_secs(5), spawner);

        let out = adapter.transcribe(b"wav").await;
        assert_eq!(
            failure_kind(&out),
            Some(FailureKind::WorkerError),
            "实得 {out:?}"
        );
        match &out {
            JobOutcome::WorkerFailed { message } => {
                assert!(
                    message.contains("model_not_loaded"),
                    "要带子进程给的错误码，实得 {message}"
                );
                assert!(message.contains("模型文件缺失"), "实得 {message}");
            }
            other => panic!("实得 {other:?}"),
        }
    }

    // ── 拉起失败与重启上限 ──────────────────────────────────────────────

    #[tokio::test]
    async fn spawn_failure_goes_through_the_supervisor_and_gives_up() {
        let spawner = ScriptedSpawner::new(|_| Err(SpawnError::new("找不到 worker.exe")));
        let adapter = adapter_with(cfg_all(0), 2, Duration::from_secs(5), spawner.clone());

        // 第 1 次：记账，还能重启。
        let first = adapter.transcribe(b"wav").await;
        assert_eq!(
            failure_kind(&first),
            Some(FailureKind::SpawnFailed),
            "实得 {first:?}"
        );
        assert!(matches!(
            adapter.health(ModelRole::SpeechInput),
            Health::Failed { .. }
        ));

        // 第 2 次：到达 max_restarts=2，转 GivenUp。
        let second = adapter.transcribe(b"wav").await;
        assert_eq!(
            failure_kind(&second),
            Some(FailureKind::GivenUp),
            "实得 {second:?}"
        );
        assert!(
            matches!(
                adapter.health(ModelRole::SpeechInput),
                Health::GivenUp { .. }
            ),
            "实得 {:?}",
            adapter.health(ModelRole::SpeechInput)
        );

        // 第 3 次：已经放弃，不许再惊动 spawner。
        let third = adapter.transcribe(b"wav").await;
        assert_eq!(failure_kind(&third), Some(FailureKind::GivenUp));
        assert_eq!(spawner.call_count(), 2, "GivenUp 之后不许再拉起");
    }

    #[tokio::test]
    async fn given_up_message_says_why() {
        let spawner = ScriptedSpawner::new(|_| Err(SpawnError::new("cwd 不存在")));
        let adapter = adapter_with(cfg_all(0), 1, Duration::from_secs(5), spawner);
        let out = adapter.transcribe(b"wav").await;
        match &out {
            JobOutcome::WorkerFailed { message } => {
                assert!(message.contains("不再自动重启"), "实得 {message}");
                assert!(message.contains("cwd 不存在"), "要带根因，实得 {message}");
            }
            other => panic!("实得 {other:?}"),
        }
    }

    #[tokio::test]
    async fn success_after_failure_resets_the_restart_budget() {
        let spawner = ScriptedSpawner::new(|call| {
            if call == 0 {
                Err(SpawnError::new("头一次起不来"))
            } else {
                Ok(FakeChannel::boxed(vec![Reply::Frame(transcribed("好了"))]))
            }
        });
        let adapter = adapter_with(cfg_all(0), 2, Duration::from_secs(5), spawner);

        assert_eq!(
            failure_kind(&adapter.transcribe(b"wav").await),
            Some(FailureKind::SpawnFailed)
        );
        assert!(
            matches!(adapter.transcribe(b"wav").await, JobOutcome::Ok(_)),
            "第二次该起来并成功"
        );
        assert_eq!(adapter.health(ModelRole::SpeechInput), Health::Ready);
    }

    // ── 未接通的要明确报错，不能伪造 ────────────────────────────────────

    #[tokio::test]
    async fn missing_program_is_reported_as_not_configured() {
        let cfg = ModelConfig::default(); // 三个都没 program
        let spawner = ScriptedSpawner::new(|_| {
            Ok(FakeChannel::boxed(vec![Reply::Frame(transcribed(
                "不该到这里",
            ))]))
        });
        let adapter = adapter_with(cfg, 3, Duration::from_secs(5), spawner.clone());

        let out = adapter.transcribe(b"wav").await;
        assert_eq!(
            failure_kind(&out),
            Some(FailureKind::NotConfigured),
            "没配 program 要明说，实得 {out:?}"
        );
        assert_eq!(spawner.call_count(), 0, "没配置时一个进程都不该拉");
    }

    #[tokio::test]
    async fn disabled_role_refuses_instead_of_spawning() {
        let mut cfg = cfg_all(0);
        cfg.speech_output.enabled = false;
        let spawner =
            ScriptedSpawner::new(|_| Ok(FakeChannel::boxed(vec![Reply::Frame(transcribed("x"))])));
        let adapter = adapter_with(cfg, 3, Duration::from_secs(5), spawner.clone());

        let out = adapter.synthesize("台词", None).await;
        assert_eq!(
            failure_kind(&out),
            Some(FailureKind::Disabled),
            "实得 {out:?}"
        );
        assert_eq!(spawner.call_count(), 0);
    }

    #[tokio::test]
    async fn shutdown_stops_further_spawns() {
        let spawner =
            ScriptedSpawner::new(|_| Ok(FakeChannel::boxed(vec![Reply::Frame(transcribed("x"))])));
        let adapter = adapter_with(cfg_all(0), 3, Duration::from_secs(5), spawner.clone());

        adapter.shutdown(ModelRole::SpeechInput);
        let out = adapter.transcribe(b"wav").await;
        assert_eq!(
            failure_kind(&out),
            Some(FailureKind::Disabled),
            "实得 {out:?}"
        );
        assert_eq!(spawner.call_count(), 0, "关掉之后不许再拉起");
    }

    #[tokio::test]
    async fn empty_input_is_rejected_without_touching_the_worker() {
        let spawner =
            ScriptedSpawner::new(|_| Ok(FakeChannel::boxed(vec![Reply::Frame(transcribed("x"))])));
        let adapter = adapter_with(cfg_all(0), 3, Duration::from_secs(5), spawner.clone());

        assert_eq!(
            failure_kind(&adapter.transcribe(b"").await),
            Some(FailureKind::InvalidInput)
        );
        assert_eq!(
            failure_kind(&adapter.synthesize("   ", None).await),
            Some(FailureKind::InvalidInput)
        );
        assert_eq!(spawner.call_count(), 0, "空输入不该惊动子进程");
    }

    // ── 只验「真的 Command::spawn 失败时」的报错文案 ────────────────────
    //
    // 这里用真的 ProcessSpawner，但指向一个不存在的可执行文件：
    // spawn 当场返回 ENOENT，不会产生任何进程。

    #[tokio::test]
    async fn real_spawner_reports_a_missing_executable() {
        let mut cfg = cfg_all(0);
        let missing = "pc-console-no-such-worker-xyz".to_string();
        cfg.speech_input.program = Some(missing.clone());
        let adapter = SubprocessAdapter::new(cfg, 3, Duration::from_secs(5));

        let out = adapter.transcribe(b"wav").await;
        assert_eq!(
            failure_kind(&out),
            Some(FailureKind::SpawnFailed),
            "实得 {out:?}"
        );
        match &out {
            JobOutcome::WorkerFailed { message } => {
                assert!(message.contains("找不到可执行文件"), "实得 {message}");
                assert!(message.contains(&missing), "要带程序名，实得 {message}");
            }
            other => panic!("实得 {other:?}"),
        }
    }

    #[tokio::test]
    async fn real_spawner_rejects_a_bad_cwd_before_spawning() {
        let mut cfg = cfg_all(0);
        cfg.speech_input.cwd = Some("绝对不存在的目录-xyz".into());
        let adapter = SubprocessAdapter::new(cfg, 3, Duration::from_secs(5));

        let out = adapter.transcribe(b"wav").await;
        assert_eq!(
            failure_kind(&out),
            Some(FailureKind::SpawnFailed),
            "实得 {out:?}"
        );
        match &out {
            JobOutcome::WorkerFailed { message } => {
                assert!(message.contains("cwd"), "实得 {message}")
            }
            other => panic!("实得 {other:?}"),
        }
    }

    // ── 分类表本身 ──────────────────────────────────────────────────────

    #[test]
    fn every_failure_kind_round_trips_through_its_message() {
        let faults = [
            Fault::Disabled,
            Fault::NotConfigured,
            Fault::GivenUp {
                reason: "连崩三次".into(),
            },
            Fault::SpawnFailed {
                detail: "找不到程序".into(),
            },
            Fault::Crashed {
                detail: "退出码 3".into(),
            },
            Fault::Protocol {
                detail: "缺字段 text".into(),
            },
            Fault::WorkerError {
                code: "OOM".into(),
                message: "显存不够".into(),
            },
            Fault::InvalidInput {
                detail: "空录音".into(),
            },
        ];
        for fault in faults {
            let expected = fault.kind();
            let outcome: JobOutcome<()> = fault.into_outcome();
            assert_eq!(
                failure_kind(&outcome),
                Some(expected),
                "前缀该能翻回原类别，实得 {outcome:?}"
            );
        }
    }

    #[test]
    fn unknown_message_falls_back_to_worker_error_without_panicking() {
        let outcome: JobOutcome<()> = JobOutcome::WorkerFailed {
            message: "某个别的适配器写的消息".into(),
        };
        assert_eq!(failure_kind(&outcome), Some(FailureKind::WorkerError));
    }

    #[test]
    fn successful_outcome_has_no_failure_kind() {
        let outcome: JobOutcome<u8> = JobOutcome::Ok(1);
        assert_eq!(failure_kind(&outcome), None);
    }

    // ── 2026-12-17：热开关闸门 / 语音参数透传 ────────────────────────────

    /// 能记录请求头的假通道（测 synthesize_with_voice 到底发了什么）。
    struct RecordingChannel {
        sent: Arc<Mutex<Vec<Value>>>,
        reply: Frame,
    }

    impl WorkerChannel for RecordingChannel {
        fn request<'a>(&'a self, _job_id: &'a str, frame: Frame) -> RequestFuture<'a> {
            self.sent.lock().unwrap().push(frame.header.clone());
            let reply = self.reply.clone();
            Box::pin(async move { Ok(reply) })
        }
        fn is_alive(&self) -> bool {
            true
        }
        fn diagnostics(&self) -> Option<String> {
            None
        }
    }

    /// 用可变开关驱动的闸门 + 记录式通道装配一个适配器（拉起的计数用原子）。
    fn gated_adapter(
        enabled: Arc<std::sync::atomic::AtomicBool>,
        sent: Arc<Mutex<Vec<Value>>>,
        spawn_calls: Arc<std::sync::atomic::AtomicUsize>,
    ) -> SubprocessAdapter {
        let reply = Frame::with_payload(
            json!({"ok": true, "chunks": [{"offset": 0, "len": 3, "durationMs": 120}]}),
            vec![1, 2, 3],
        );
        let spawner = ScriptedSpawner::new(move |_| {
            spawn_calls.fetch_add(1, Ordering::SeqCst);
            Ok(Arc::new(RecordingChannel {
                sent: sent.clone(),
                reply: reply.clone(),
            }) as Arc<dyn WorkerChannel>)
        });
        let gate_flag = enabled.clone();
        let adapter = SubprocessAdapter::with_spawner(
            cfg_all(0),
            3,
            Duration::from_secs(5),
            spawner,
        );
        adapter.with_gate(Arc::new(move |_role| gate_flag.load(Ordering::SeqCst)))
    }

    #[tokio::test]
    async fn hot_switch_gate_blocks_when_off_and_allows_when_on() {
        let enabled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let sent = Arc::new(Mutex::new(Vec::new()));
        let spawns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let adapter = gated_adapter(enabled.clone(), sent.clone(), spawns.clone());

        // 闸门关：不拉起、返回 Disabled 类错误
        let out = adapter.synthesize("关着不动", None).await;
        assert_eq!(spawns.load(Ordering::SeqCst), 0, "关着绝不拉起子进程");
        assert_eq!(failure_kind(&out), Some(FailureKind::Disabled), "实得 {out:?}");

        // 热打开（不重建适配器）：同一实例立刻能拉起并成功
        enabled.store(true, Ordering::SeqCst);
        let out = adapter.synthesize("开了就能用", None).await;
        assert!(matches!(out, JobOutcome::Ok(_)), "开闸后应成功，实得 {out:?}");
        assert_eq!(spawns.load(Ordering::SeqCst), 1);

        // 再关：第二次调用被闸门挡住且不再拉起（通道被丢、进程由析构回收）
        enabled.store(false, Ordering::SeqCst);
        let out = adapter.synthesize("又关了", None).await;
        assert_eq!(failure_kind(&out), Some(FailureKind::Disabled));
        assert_eq!(spawns.load(Ordering::SeqCst), 1, "关了之后不该再次拉起");
        assert_eq!(sent.lock().unwrap().len(), 1, "关着时请求没发出去");
    }

    #[tokio::test]
    async fn set_role_enabled_closes_channel_immediately() {
        let enabled = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let sent = Arc::new(Mutex::new(Vec::new()));
        let spawns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let adapter = gated_adapter(enabled.clone(), sent.clone(), spawns.clone());

        // 先起一次通道
        let out = adapter.synthesize("第一句", None).await;
        assert!(matches!(out, JobOutcome::Ok(_)));
        assert_eq!(spawns.load(Ordering::SeqCst), 1);

        // 开关切换通知（false）：通道被丢，监管表 Disabled；哪怕闸门还开着（旧值）也不该复用旧通道
        adapter.set_role_enabled(ModelRole::SpeechOutput, false);
        assert_eq!(adapter.health(ModelRole::SpeechOutput), Health::Disabled);
        enabled.store(false, Ordering::SeqCst);

        // 再打开：恢复可拉起（同一实例重新拉起一条新通道）
        adapter.set_role_enabled(ModelRole::SpeechOutput, true);
        enabled.store(true, Ordering::SeqCst);
        let out = adapter.synthesize("第二句", None).await;
        assert!(matches!(out, JobOutcome::Ok(_)), "实得 {out:?}");
        assert_eq!(spawns.load(Ordering::SeqCst), 2, "关掉通道后应重新拉起");
    }

    #[tokio::test]
    async fn synthesize_with_voice_sends_voice_path_speed_volume_in_header() {
        let enabled = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let sent = Arc::new(Mutex::new(Vec::new()));
        let spawns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let adapter = gated_adapter(enabled.clone(), sent.clone(), spawns.clone());

        let spec = VoiceSpec {
            voice_id: Some("deepseek".into()),
            voice_path: Some("D:/garden/data/voices/builtin/deepseek.wav".into()),
            speed: 1.25,
            volume: 0.8,
        };
        let out = adapter.synthesize_with_voice("你好", &spec).await;
        assert!(matches!(out, JobOutcome::Ok(_)), "实得 {out:?}");
        let headers = sent.lock().unwrap();
        assert_eq!(headers.len(), 1);
        let h = &headers[0];
        assert_eq!(h["op"], json!("synthesize"));
        assert_eq!(h["text"], json!("你好"));
        assert_eq!(h["voiceId"], json!("deepseek"));
        assert_eq!(
            h["voicePath"],
            json!("D:/garden/data/voices/builtin/deepseek.wav")
        );
        assert_eq!(h["speed"], json!(1.25));
        assert_eq!(h["volume"], json!(0.8));
    }

    // ── 2026-12-17 并发模式：双槽位（lane0/lane1）────────────────────────

    /// 记住每次 spawn 的 (role, lane)：`ScriptedSpawner` 只数次数，看不出车道。
    struct LaneRecordingSpawner {
        lanes: Arc<Mutex<Vec<(ModelRole, u8)>>>,
        sent: Arc<Mutex<Vec<Value>>>,
    }

    impl ChannelSpawner for LaneRecordingSpawner {
        fn spawn(
            &self,
            role: ModelRole,
            cfg: &WorkerConfig,
        ) -> Result<Arc<dyn WorkerChannel>, SpawnError> {
            self.spawn_lane(role, cfg, 0)
        }

        fn spawn_lane(
            &self,
            role: ModelRole,
            _cfg: &WorkerConfig,
            lane: u8,
        ) -> Result<Arc<dyn WorkerChannel>, SpawnError> {
            self.lanes.lock().unwrap().push((role, lane));
            let reply = Frame::with_payload(
                json!({"ok": true, "chunks": [{"offset": 0, "len": 3, "durationMs": 120}]}),
                vec![1, 2, 3],
            );
            Ok(Arc::new(RecordingChannel {
                sent: self.sent.clone(),
                reply,
            }) as Arc<dyn WorkerChannel>)
        }
    }

    fn lane_adapter() -> (SubprocessAdapter, Arc<LaneRecordingSpawner>, Arc<Mutex<Vec<Value>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let spawner = Arc::new(LaneRecordingSpawner {
            lanes: Arc::new(Mutex::new(Vec::new())),
            sent: sent.clone(),
        });
        let adapter = SubprocessAdapter::with_spawner(
            cfg_all(0),
            3,
            Duration::from_secs(5),
            spawner.clone(),
        );
        (adapter, spawner, sent)
    }

    #[tokio::test]
    async fn concurrent_slots_reuse_single_process_and_tag_headers() {
        let (adapter, spawner, sent) = lane_adapter();
        // 槽位 2 允许请求头带逻辑 lane=1，但物理通道收敛为单个 (SpeechOutput, 0) 进程共享 Codec
        adapter.set_active_slots(2);
        let spec = VoiceSpec::default();
        let a = adapter.synthesize_with_voice_on(0, "甲说话", &spec).await;
        let b = adapter.synthesize_with_voice_on(1, "乙说话", &spec).await;
        assert!(matches!(a, JobOutcome::Ok(_)), "实得 {a:?}");
        assert!(matches!(b, JobOutcome::Ok(_)), "实得 {b:?}");
        assert_eq!(
            spawner.lanes.lock().unwrap().as_slice(),
            &[(ModelRole::SpeechOutput, 0)],
            "双车道应复用同一物理进程以共享 MossCodec"
        );
        let c = adapter.synthesize_with_voice_on(1, "乙再说", &spec).await;
        assert!(matches!(c, JobOutcome::Ok(_)));
        assert_eq!(spawner.lanes.lock().unwrap().len(), 1, "持续复用已起的主进程");
        let headers = sent.lock().unwrap();
        assert_eq!(headers.len(), 3);
        assert_eq!(headers[0]["lane"], json!(0));
        assert_eq!(headers[0]["jobId"], json!("l0-speech_output-0"));
        assert_eq!(headers[1]["lane"], json!(1));
        assert_eq!(headers[1]["jobId"], json!("l1-speech_output-1"));
        assert_eq!(headers[2]["lane"], json!(1));
    }

    #[tokio::test]
    async fn single_slot_forces_lane_zero_even_if_caller_asks_for_one() {
        let (adapter, spawner, sent) = lane_adapter();
        // 默认 active_slots = 1：即便调用方请求 lane=1，也要压回 lane 0
        let out = adapter
            .synthesize_with_voice_on(1, "只能单套", &VoiceSpec::default())
            .await;
        assert!(matches!(out, JobOutcome::Ok(_)), "实得 {out:?}");
        assert_eq!(
            spawner.lanes.lock().unwrap().as_slice(),
            &[(ModelRole::SpeechOutput, 0)],
            "单槽只该起主进程"
        );
        let headers = sent.lock().unwrap();
        assert_eq!(headers[0]["lane"], json!(0));
        assert_eq!(headers[0]["jobId"], json!("l0-speech_output-0"));
    }

    #[tokio::test]
    async fn dropping_slots_keeps_single_main_process() {
        let (adapter, _spawner, _sent) = lane_adapter();
        adapter.set_active_slots(2);
        let spec = VoiceSpec::default();
        let _ = adapter.synthesize_with_voice_on(0, "主", &spec).await;
        let _ = adapter.synthesize_with_voice_on(1, "副", &spec).await;
        let lanes: Vec<(ModelRole, u8)> = adapter.lanes_status();
        assert_eq!(
            lanes,
            vec![(ModelRole::SpeechOutput, 0)],
            "单进程多车道模式下物理通道始终为 (SpeechOutput, 0)"
        );
        adapter.set_active_slots(1);
        assert_eq!(
            adapter.lanes_status(),
            vec![(ModelRole::SpeechOutput, 0)],
            "回落单槽仍保留主进程"
        );
    }

    #[tokio::test]
    async fn motion_generate_motion_on_tags_lane_and_reuses_single_process() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let lanes = Arc::new(Mutex::new(Vec::new()));
        let spawner = Arc::new(LaneRecordingSpawner {
            lanes: lanes.clone(),
            sent: sent.clone(),
        });
        let adapter = SubprocessAdapter::with_spawner(
            cfg_all(0),
            3,
            Duration::from_secs(5),
            spawner,
        );
        adapter.set_active_slots(2);
        let _ = adapter
            .generate_motion_on(1, "A person waves their right hand.", crate::protocol::Posture::Standing, 110)
            .await;
        let headers = sent.lock().unwrap();
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0]["op"], json!("generate_motion"));
        assert_eq!(headers[0]["frames"], 110);
        assert_eq!(headers[0]["activeSlots"], 2);
        assert_eq!(headers[0]["lane"], json!(1));
        assert_eq!(headers[0]["jobId"], json!("l1-motion-0"));
        assert_eq!(
            lanes.lock().unwrap().as_slice(),
            &[(ModelRole::Motion, 0)],
            "动作双车道复用同一物理进程以共享 CUDA context 与 text_encoder"
        );
    }

    /// 按文本决定卡死还是立即返回成功的假通道，用于验证单物理进程下逻辑车道的超时隔离。
    struct ScriptedTimeoutChannel {
        reply: Frame,
    }

    impl WorkerChannel for ScriptedTimeoutChannel {
        fn request<'a>(&'a self, _job_id: &'a str, frame: Frame) -> RequestFuture<'a> {
            let hang = frame.header["text"].as_str() == Some("HANG");
            let reply = self.reply.clone();
            Box::pin(async move {
                if hang {
                    std::future::pending::<()>().await;
                }
                Ok(reply)
            })
        }
        fn is_alive(&self) -> bool {
            true
        }
        fn diagnostics(&self) -> Option<String> {
            None
        }
    }

    #[tokio::test]
    async fn logical_lane_timeout_streaks_are_isolated_and_cleared_on_respawn() {
        let spawns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let spawns_clone = spawns.clone();
        let reply = Frame::with_payload(
            json!({"ok": true, "chunks": [{"offset": 0, "len": 3, "durationMs": 120}]}),
            vec![1, 2, 3],
        );
        let spawner = ScriptedSpawner::new(move |_| {
            spawns_clone.fetch_add(1, Ordering::SeqCst);
            Ok(Arc::new(ScriptedTimeoutChannel {
                reply: reply.clone(),
            }) as Arc<dyn WorkerChannel>)
        });
        let adapter = SubprocessAdapter::with_spawner(
            cfg_all(40),
            3,
            Duration::from_millis(40),
            spawner,
        );
        adapter.set_active_slots(2);
        let spec = VoiceSpec::default();

        // 1. 两个逻辑车道各超时一次：分开计数，不触发连续超时阈值，也不重启物理进程。
        let r0 = adapter.synthesize_with_voice_on(0, "HANG", &spec).await;
        assert!(matches!(r0, JobOutcome::Timeout { .. }), "lane0 首次应超时，实得 {r0:?}");
        let r1 = adapter.synthesize_with_voice_on(1, "HANG", &spec).await;
        assert!(matches!(r1, JobOutcome::Timeout { .. }), "lane1 首次应超时，实得 {r1:?}");
        assert_eq!(spawns.load(Ordering::SeqCst), 1, "双车道各一次超时不得触发换代重启");
        assert_eq!(adapter.lanes_status(), vec![(ModelRole::SpeechOutput, 0)]);

        // 2. lane1 成功只清 lane1，不得串清 lane0 的超时计数。
        let ok1 = adapter.synthesize_with_voice_on(1, "OK", &spec).await;
        assert!(matches!(ok1, JobOutcome::Ok(_)), "lane1 应成功，实得 {ok1:?}");
        assert_eq!(spawns.load(Ordering::SeqCst), 1, "lane1 成功不应重启");

        // 3. lane0 继续超时达到 TIMEOUTS_BEFORE_RESPAWN：丢掉物理通道并清理该角色全部逻辑车道旧状态。
        for _ in 1..TIMEOUTS_BEFORE_RESPAWN {
            let rx = adapter.synthesize_with_voice_on(0, "HANG", &spec).await;
            assert!(matches!(rx, JobOutcome::Timeout { .. }));
        }
        assert!(
            adapter.lanes_status().is_empty(),
            "同车道连续超时达阈值后应丢弃物理通道"
        );

        // 4. 下一次请求（哪怕走 lane1）拉起新一代物理进程，且旧计数已清空：新进程上单次超时不再立刻重启。
        let ok_gen2 = adapter.synthesize_with_voice_on(1, "OK", &spec).await;
        assert!(matches!(ok_gen2, JobOutcome::Ok(_)));
        assert_eq!(spawns.load(Ordering::SeqCst), 2, "应拉起第二代物理进程");

        let gen2_hang = adapter.synthesize_with_voice_on(0, "HANG", &spec).await;
        assert!(matches!(gen2_hang, JobOutcome::Timeout { .. }));
        assert_eq!(
            adapter.lanes_status(),
            vec![(ModelRole::SpeechOutput, 0)],
            "进程换代后旧超时状态已清零，单次超时不应再触发重启"
        );
    }
}
