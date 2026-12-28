//! 模型子进程监管与推理客户端。
//!
//! 三个可单独开关的子进程（定案，别改）：
//! | 子进程 | 输入 → 输出 | 模型 |
//! | --- | --- | --- |
//! | `speech_output` | 文本 + 音色 → 音频或分段 | MOSS-TTS-Nano ONNX，CPU（单进程共享 Codec + 多车道） |
//! | `motion` | 提示词 + 所需姿态 → 源动作包；源动作 + 映射 → 目标轨道 | ARDY-mini ONNX（共享 CPU text_encoder + CUDA/CPU 10 步 DDIM，单进程多车道） |
//! | `speech_input` | 同一段录音 → 转写 + 语音情绪；可选受话人消歧 | SenseVoiceSmall INT8 + emotion2vec+ Base ONNX + MiniRBT v12（rbt6 ONNX INT8，权重目录 minirbt_addressee_v11）受话人（同一 CPU 子进程） |
//!
//! 纪律：
//! - 每个适配器暴露就绪检查和带 `jobId` 的推理入口，返回资源引用或**结构化错误**。
//! - 监管负责启动、监控、**带上限的重启**和请求超时。
//! - 晚到结果先与本次任务 ID 核对再回填；对不上就丢。
//! - 单个模块关掉不拖死其余模块。

use std::collections::HashMap;
use std::time::{Duration, Instant};

pub mod discovery;
pub mod subprocess;

use crate::protocol::{ErrorCode, VoiceEmotion};

/// 三个子进程的角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModelRole {
    /// 语音合成（输出）。
    SpeechOutput,
    /// 动作生成与重定向。
    Motion,
    /// 语音识别与情绪识别（输入，共用开关）。
    SpeechInput,
}

impl ModelRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SpeechOutput => "speech_output",
            Self::Motion => "motion",
            Self::SpeechInput => "speech_input",
        }
    }

    pub fn all() -> [Self; 3] {
        [Self::SpeechOutput, Self::Motion, Self::SpeechInput]
    }
}

/// 单个子进程的配置。
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerConfig {
    /// 可执行文件与参数。为空表示不启用该模块。
    #[serde(default)]
    pub program: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    /// 工作目录。相对路径以配置目录为基准解析。
    #[serde(default)]
    pub cwd: Option<String>,
    /// 是否启用。关掉的模块保持 `Disabled`，不影响其他模块。
    ///
    /// ⚠️ 缺省值 `false`（见 `default_enabled`）：这个扩展的红线是
    /// 「3 个重型模型子进程默认全部关」。
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// 单次推理超时（毫秒）。0 表示用全局默认。
    #[serde(default)]
    pub timeout_ms: u64,
}

/// TOML/JSON 里没写 `enabled` 时的缺省值：**关**。
///
/// 原工程这里是 `true`。改成 `false` 的理由见 `WorkerConfig::default` 的注释：
/// 这个扩展的 3 个重型模型子进程默认全关，写漏一个 `enabled` 不该等于「开了」。
fn default_enabled() -> bool {
    false
}

/// 三个子进程的配置集合。
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelConfig {
    pub speech_output: WorkerConfig,
    pub motion: WorkerConfig,
    pub speech_input: WorkerConfig,
}

impl Default for WorkerConfig {
    /// ⚠️ **`enabled: false`** ——改造点。
    ///
    /// 原 `pc-console` 这里写的是 `enabled: true`（当时只有 `program` 为空
    /// 才真正不启用）。这个扩展的红线是「3 个重型模型子进程**默认全部关**」，
    /// 所以配置层默认值改成 false。
    ///
    /// 为什么不只靠 `settings::Switches` 那一层：两层各管一件事——
    /// - `settings` 是**运行时**开关，人手动切、可持久化；
    /// - 这里是**配置层**默认值，决定「配置文件里什么都没写时算不算启用」。
    ///
    /// 两层都关着才叫「默认不拉起」。只关一层的话，只要有人写了
    /// `[models.motion] program = "..."` 而忘了 `enabled`，
    /// 配置层就会当成 `true` —— 那正好是「默认全关」失效的那条缝。
    fn default() -> Self {
        Self {
            program: None,
            args: Vec::new(),
            cwd: None,
            enabled: false,
            timeout_ms: 0,
        }
    }
}

impl ModelConfig {
    pub fn get(&self, role: ModelRole) -> &WorkerConfig {
        match role {
            ModelRole::SpeechOutput => &self.speech_output,
            ModelRole::Motion => &self.motion,
            ModelRole::SpeechInput => &self.speech_input,
        }
    }

    /// 可变访问（自动发现回填 WorkerConfig 用）。
    pub fn get_mut(&mut self, role: ModelRole) -> &mut WorkerConfig {
        match role {
            ModelRole::SpeechOutput => &mut self.speech_output,
            ModelRole::Motion => &mut self.motion,
            ModelRole::SpeechInput => &mut self.speech_input,
        }
    }
}

/// 子进程健康状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Health {
    /// 配置里关掉了。
    Disabled,
    /// 还没起。
    Stopped,
    /// 已拉起，等就绪探针。
    Starting,
    /// 就绪，可以接活。
    Ready,
    /// 启动或运行中失败，附可诊断原因。
    Failed { reason: String },
    /// 连续失败达到上限，不再自动重启。需要人来处理。
    GivenUp { reason: String },
}

impl Health {
    /// 能否接活。
    pub fn can_serve(&self) -> bool {
        matches!(self, Self::Ready)
    }
}

/// 一个在飞的推理请求。
#[derive(Debug, Clone)]
pub struct InflightJob {
    pub job_id: String,
    pub role: ModelRole,
    pub started: Instant,
    pub deadline: Instant,
}

/// 推理结果。失败要能说清是谁的问题。
#[derive(Debug, Clone, PartialEq)]
pub enum JobOutcome<T> {
    Ok(T),
    /// 子进程报错。
    WorkerFailed {
        message: String,
    },
    /// 超时。调用方按业务降级（台词照播等）。
    Timeout {
        elapsed_ms: u64,
    },
    /// 结果是更早那个作业的，与当前任务对不上，丢弃。
    StaleJob {
        got: String,
        expected: String,
    },
}

impl<T> JobOutcome<T> {
    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Ok(_))
    }

    /// 翻成对外错误码。
    pub fn error_code(&self) -> Option<ErrorCode> {
        match self {
            Self::Ok(_) => None,
            Self::WorkerFailed { .. } => Some(ErrorCode::Internal),
            Self::Timeout { .. } => Some(ErrorCode::Timeout),
            Self::StaleJob { .. } => Some(ErrorCode::Conflict),
        }
    }
}

/// 各子进程的监管表。
///
/// 只管状态机与重启计数；真正 spawn 与 IPC 由适配器实现。
/// 这样测试可以不拉起任何进程就验证监管逻辑。
#[derive(Debug)]
pub struct Supervisor {
    health: HashMap<ModelRole, Health>,
    /// 连续失败次数（成功一次清零）。
    consecutive_failures: HashMap<ModelRole, u32>,
    max_restarts: u32,
    /// 在飞的请求。
    inflight: HashMap<String, InflightJob>,
}

impl Supervisor {
    pub fn new(max_restarts: u32, cfg: &ModelConfig) -> Self {
        let mut health = HashMap::new();
        for role in ModelRole::all() {
            let h = if !cfg.get(role).enabled || cfg.get(role).program.is_none() {
                Health::Disabled
            } else {
                Health::Stopped
            };
            health.insert(role, h);
        }
        Self {
            health,
            consecutive_failures: HashMap::new(),
            max_restarts,
            inflight: HashMap::new(),
        }
    }

    pub fn health(&self, role: ModelRole) -> &Health {
        self.health.get(&role).unwrap_or(&Health::Stopped)
    }

    /// 标记开始拉起。
    pub fn mark_starting(&mut self, role: ModelRole) {
        if matches!(self.health(role), Health::Disabled) {
            return;
        }
        self.health.insert(role, Health::Starting);
    }

    /// 就绪。清连续失败计数。
    pub fn mark_ready(&mut self, role: ModelRole) {
        if matches!(self.health(role), Health::Disabled) {
            return;
        }
        self.consecutive_failures.insert(role, 0);
        self.health.insert(role, Health::Ready);
    }

    /// 失败。返回是否还允许再重启。
    ///
    /// 达到 `max_restarts` 后转 `GivenUp`，**不再自动重启**——
    /// 无限重试会把整个服务拖死，也让真正的原因被日志噪声埋掉。
    pub fn mark_failed(&mut self, role: ModelRole, reason: impl Into<String>) -> bool {
        if matches!(self.health(role), Health::Disabled) {
            return false;
        }
        let reason = reason.into();
        let n = self.consecutive_failures.entry(role).or_insert(0);
        *n += 1;
        let n = *n;
        if n >= self.max_restarts {
            self.health.insert(role, Health::GivenUp { reason });
            false
        } else {
            self.health.insert(role, Health::Failed { reason });
            true
        }
    }

    /// 关掉某个模块。不影响其他模块。
    pub fn disable(&mut self, role: ModelRole) {
        self.health.insert(role, Health::Disabled);
        // 该模块的在飞请求全部作废
        self.inflight.retain(|_, j| j.role != role);
    }

    /// 重新启用某个模块（热开关把它从 Disabled 拉回 Stopped）。
    ///
    /// 2026-12-17 加：运行期开关热生效后，关掉的模块要能再次打开。
    /// 关掉时如果之前是 `GivenUp`，重新打开也给一次新的机会——清掉连续失败计数，
    /// 否则用户关开一次开关仍然永远起不来，没有任何提示。
    pub fn enable(&mut self, role: ModelRole) {
        let is_disabled = matches!(self.health(role), Health::Disabled);
        let is_given_up = matches!(self.health(role), Health::GivenUp { .. });
        if is_disabled || is_given_up {
            self.health.insert(role, Health::Stopped);
            self.consecutive_failures.insert(role, 0);
        }
    }

    /// 登记一个在飞请求。
    pub fn begin_job(
        &mut self,
        job_id: impl Into<String>,
        role: ModelRole,
        timeout: Duration,
    ) -> InflightJob {
        let now = Instant::now();
        let job = InflightJob {
            job_id: job_id.into(),
            role,
            started: now,
            deadline: now + timeout,
        };
        self.inflight.insert(job.job_id.clone(), job.clone());
        job
    }

    /// 收一个结果：核对 jobId 后移除在飞记录。
    ///
    /// `expected` 是当前业务期望的作业 ID。对不上就判 `StaleJob`，不污染当前任务。
    pub fn settle<T>(&mut self, job_id: &str, expected: &str, value: T) -> JobOutcome<T> {
        let job = self.inflight.remove(job_id);
        if job_id != expected {
            return JobOutcome::StaleJob {
                got: job_id.to_string(),
                expected: expected.to_string(),
            };
        }
        match job {
            Some(j) if j.deadline < Instant::now() => JobOutcome::Timeout {
                elapsed_ms: j.started.elapsed().as_millis() as u64,
            },
            _ => JobOutcome::Ok(value),
        }
    }

    /// 清理超时的在飞请求。返回被超时掉的作业。
    pub fn sweep_timeouts(&mut self) -> Vec<InflightJob> {
        let now = Instant::now();
        let expired: Vec<InflightJob> = self
            .inflight
            .values()
            .filter(|j| j.deadline < now)
            .cloned()
            .collect();
        for j in &expired {
            self.inflight.remove(&j.job_id);
        }
        expired
    }

    pub fn inflight_count(&self) -> usize {
        self.inflight.len()
    }

    /// 是否有任何模块能接活。全关时不阻塞服务启动。
    pub fn any_ready(&self) -> bool {
        self.health.values().any(|h| h.can_serve())
    }
}

/// 一次转写 + 情绪识别的结果。
#[derive(Debug, Clone, PartialEq)]
pub struct Transcription {
    pub text: String,
    /// 情绪可能缺失——有效文字仍可投递，情绪标未知。
    pub emotion: Option<VoiceEmotion>,
    /// 转写耗时（毫秒），联调看延迟用。
    pub elapsed_ms: u64,
    /// 2026-12-17：worker 的 Silero VAD 复核判定「不是人声」而跳过转写时为 true。
    /// 此时 `text` 为空、`emotion` 为空。它和「识别为空」在投递上等价（都不投递），
    /// 只用于日志/去重结果区分原因。
    pub vad_skipped: bool,
}

/// 语音合成落地的结果。
#[derive(Debug, Clone, PartialEq)]
pub struct Synthesis {
    /// 分段音频的字节与时长。
    pub chunks: Vec<SynthesizedChunk>,
    pub elapsed_ms: u64,
    /// 2026-12-17 联调优化：worker 回报的实际音色信息（是否回退、参考文件、实际 voiceId）。
    /// 旧假适配器不填时为空串/false，不视为失败。
    pub voice_info: SynthesisVoiceInfo,
}

/// worker 侧 `voice` 字段的可诊断摘要（给日志/时间线用，不含正文）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SynthesisVoiceInfo {
    /// 参考音色文件路径（worker 解析后的绝对路径；空=没给/内置声线）。
    pub path: String,
    /// 是否回退到了模型内置声线（或默认声线）。
    pub fallback: bool,
    /// 回退/提示原因（人话）。
    pub reason: String,
    /// 实际声线标识。
    pub voice_id: String,
}

impl SynthesisVoiceInfo {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "path": self.path,
            "fallback": self.fallback,
            "reason": self.reason,
            "voiceId": self.voice_id,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SynthesizedChunk {
    pub bytes: Vec<u8>,
    pub duration_ms: u64,
}

/// 动作生成落地的结果。
#[derive(Debug, Clone, PartialEq)]
pub struct GeneratedMotion {
    /// 生成出来的动作包资源 ID（源骨架）。
    pub asset_id: String,
    /// 源骨架名，如 ardy_core27。登记索引时要用。
    pub source_skeleton: String,
    /// 时长（毫秒）。
    pub duration_ms: u64,
    /// 实测耗时，联调看延迟用。
    pub elapsed_ms: u64,
    /// 2026-12-17：动作包字节（BVH 源文本），要落盘为 `AssetKind::MotionSource`。
    pub bytes: Vec<u8>,
}

/// 一次语音合成用的声音参数（2026-12-17 加）。
///
/// 以前 `ModelAdapter::synthesize` 只带一个 `voice_id: Option<&str>`，而真正要
/// 让 worker 合成出角色专属声音，需要的是 `VoiceStore::resolve` 解析后的
/// 参考音色文件路径，外加语速与音量。这个结构体就是把那三样一起带过去。
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceSpec {
    /// 音色标识（仅用于日志与 worker 诊断，可空）。
    pub voice_id: Option<String>,
    /// 解析后的参考音色 WAV 绝对路径（空串/None 表示没有音色文件，让 worker 用默认声线）。
    pub voice_path: Option<String>,
    /// 语速：1.0 原速，>1 更快。VoiceStore 已夹在 0.5..=2.0。
    pub speed: f64,
    /// 音量：0..=1。VoiceStore 已夹好。
    pub volume: f64,
}

impl Default for VoiceSpec {
    fn default() -> Self {
        Self {
            voice_id: None,
            voice_path: None,
            speed: 1.0,
            volume: 1.0,
        }
    }
}

/// 传给受话人模型（MiniRBT v12 ONNX INT8）的成员卡摘要（正式名来自 UC ControlStore）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddresseeMember {
    pub id: String,
    pub display_name: String,
    /// v12 模块 B：可选多称呼（aliases），由 garden 数据目录 aliases.json 配置；缺省空。
    #[serde(default)]
    pub aliases: Vec<String>,
}

/// 受话人消歧请求（走 speech_input 子进程的 `op: "resolve_addressee"`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddresseeRequest {
    pub text: String,
    pub members: Vec<AddresseeMember>,
    pub present: Vec<String>,
    pub audible: Vec<String>,
    pub gaze: Option<String>,
    pub recent: Option<String>,
}

/// 受话人消歧结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddresseeResult {
    pub targets: Vec<String>,
    pub all_execute: bool,
    pub reason: String,
    /// 为 true 时表示模型未就绪/禁用/置信不足，调用方回退到规则引擎。
    pub fallback: bool,
    pub elapsed_ms: u64,
}

/// 模型适配器统一接口。
///
/// 真实实现拉起子进程；测试实现直接返回预设值。
/// 生产路径遇到未接通的能力要明确报错，不伪造成功。
///
/// 用 `Pin<Box<dyn Future>>` 而不是 `async fn in trait`：后者不是 dyn 兼容的，
/// 而 `AppState` 要按 `dyn ModelAdapter` 存适配器。
pub trait ModelAdapter: Send + Sync {
    fn transcribe<'a>(
        &'a self,
        wav: &'a [u8],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = JobOutcome<Transcription>> + Send + 'a>>;

    fn synthesize<'a>(
        &'a self,
        text: &'a str,
        voice_id: Option<&'a str>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = JobOutcome<Synthesis>> + Send + 'a>>;

    /// 带完整声音参数的语音合成（参考音色路径 + 语速 + 音量）。
    ///
    /// 默认实现退回只传 `voice_id` 的旧路径，给测试用假适配器留兼容；
    /// `SubprocessAdapter` 会覆盖它，把 `voicePath` / `speed` / `volume` 放进请求头。
    fn synthesize_with_voice<'a>(
        &'a self,
        text: &'a str,
        voice: &'a VoiceSpec,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = JobOutcome<Synthesis>> + Send + 'a>>
    {
        self.synthesize(text, voice.voice_id.as_deref())
    }

    /// 开关切换通知（2026-12-17 加）：运行期关闭某模块时立即释放子进程通道。
    ///
    /// 默认空实现，测试假适配器无需关心。`SubprocessAdapter` 收到 `false` 会丢掉
    /// 通道（析构杀子进程）并把监管表转 `Disabled`，收到 `true` 则把它恢复为可拉起。
    fn set_role_enabled(&self, _role: ModelRole, _enabled: bool) {}

    /// 预热拉起某角色的常驻 worker（开启 VR 模式时后台调用，不阻塞请求）。
    ///
    /// 默认空实现，测试假适配器无需关心。
    fn prewarm_role(&self, _role: ModelRole) {}

    /// 并发槽位数变化通知（2026-12-17 加）：1 = 只用主槽；2 = 允许第二套生成核。
    ///
    /// 默认空实现（测试假适配器无需关心）。`SubprocessAdapter` 会把 `active_slots`
    /// 记下来，并在请求头里带 lane；槽位回落到 1 时把 lane1 的通道/生成核释放。
    fn set_active_slots(&self, _slots: usize) {}

    /// 当前已拉起的车道列表（供 /v1/status 展示，确认第二套生成核真的起来了）。
    ///
    /// 默认空列表（测试假适配器无需关心）。
    fn lanes_status(&self) -> Vec<(ModelRole, u8)> {
        Vec::new()
    }

    /// 带车道号的语音合成（2026-12-17 加）。
    ///
    /// `lane=0` 是主生成核，`lane=1` 是第二套生成核（共用同一份编解码器）。
    /// 默认退化为 [`Self::synthesize_with_voice`]，测试假适配器无需实现。
    fn synthesize_with_voice_on<'a>(
        &'a self,
        _lane: u8,
        text: &'a str,
        voice: &'a VoiceSpec,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = JobOutcome<Synthesis>> + Send + 'a>>
    {
        self.synthesize_with_voice(text, voice)
    }

    /// 带车道号的动作生成（2026-12-17 加）。默认退化为 [`Self::generate_motion`]。
    fn generate_motion_on<'a>(
        &'a self,
        _lane: u8,
        prompt: &'a str,
        posture: crate::protocol::Posture,
        _frames: u32,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = JobOutcome<GeneratedMotion>> + Send + 'a>>
    {
        self.generate_motion(prompt, posture)
    }

    /// 生成一个动作包。
    ///
    /// `prompt` 是动作词拼成的提示词；`posture` 是起始姿势（站/坐/走），
    /// 模型要按这个姿势起手——坐着的骨架直接套站姿动作会穿模。
    fn generate_motion<'a>(
        &'a self,
        prompt: &'a str,
        posture: crate::protocol::Posture,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = JobOutcome<GeneratedMotion>> + Send + 'a>>;

    /// 受话人判定（跑在 speech_input 常驻 MiniRBT v12 ONNX INT8 上）。
    /// 默认返回 fallback=true，交由调用方安全回退至本地规则引擎。
    fn resolve_addressee<'a>(
        &'a self,
        _req: &'a AddresseeRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = JobOutcome<AddresseeResult>> + Send + 'a>,
    > {
        Box::pin(async {
            JobOutcome::Ok(AddresseeResult {
                targets: Vec::new(),
                all_execute: false,
                reason: "adapter 未启用受话人模型，回退规则".into(),
                fallback: true,
                elapsed_ms: 0,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg_all_enabled() -> ModelConfig {
        let w = WorkerConfig {
            program: Some("worker.exe".into()),
            args: vec![],
            cwd: None,
            enabled: true,
            timeout_ms: 1000,
        };
        ModelConfig {
            speech_output: w.clone(),
            motion: w.clone(),
            speech_input: w,
        }
    }

    #[test]
    fn disabled_module_does_not_block_others() {
        let mut cfg = cfg_all_enabled();
        cfg.motion.enabled = false;
        let sup = Supervisor::new(3, &cfg);
        assert_eq!(*sup.health(ModelRole::Motion), Health::Disabled);
        assert_eq!(*sup.health(ModelRole::SpeechOutput), Health::Stopped);
    }

    #[test]
    fn restart_is_capped_and_then_gives_up() {
        let mut sup = Supervisor::new(3, &cfg_all_enabled());
        sup.mark_starting(ModelRole::SpeechOutput);
        assert!(
            sup.mark_failed(ModelRole::SpeechOutput, "首次崩溃"),
            "第一次还能重启"
        );
        sup.mark_starting(ModelRole::SpeechOutput);
        assert!(
            sup.mark_failed(ModelRole::SpeechOutput, "第二次崩溃"),
            "第二次还能重启"
        );
        sup.mark_starting(ModelRole::SpeechOutput);
        assert!(
            !sup.mark_failed(ModelRole::SpeechOutput, "第三次崩溃"),
            "达到上限就该放弃"
        );
        assert!(matches!(
            sup.health(ModelRole::SpeechOutput),
            Health::GivenUp { .. }
        ));
    }

    #[test]
    fn success_resets_failure_counter() {
        let mut sup = Supervisor::new(2, &cfg_all_enabled());
        sup.mark_starting(ModelRole::Motion);
        sup.mark_failed(ModelRole::Motion, "崩一次");
        sup.mark_starting(ModelRole::Motion);
        sup.mark_ready(ModelRole::Motion);
        // 计数器已清零，再失败一次不该直接放弃
        sup.mark_starting(ModelRole::Motion);
        assert!(sup.mark_failed(ModelRole::Motion, "又崩了"));
    }

    #[test]
    fn stale_job_is_rejected_not_applied() {
        let mut sup = Supervisor::new(3, &cfg_all_enabled());
        sup.begin_job("job-old", ModelRole::SpeechOutput, Duration::from_secs(60));
        let out: JobOutcome<u32> = sup.settle("job-old", "job-new", 42);
        assert!(
            matches!(out, JobOutcome::StaleJob { .. }),
            "旧作业的结果不能算到新任务上"
        );
    }

    #[test]
    fn expired_job_settles_as_timeout() {
        let mut sup = Supervisor::new(3, &cfg_all_enabled());
        sup.begin_job("j1", ModelRole::SpeechOutput, Duration::from_millis(0));
        std::thread::sleep(Duration::from_millis(5));
        let out: JobOutcome<u32> = sup.settle("j1", "j1", 42);
        assert!(matches!(out, JobOutcome::Timeout { .. }));
        assert_eq!(out.error_code(), Some(ErrorCode::Timeout));
    }

    #[test]
    fn disabling_a_role_drops_its_inflight_jobs_only() {
        let mut sup = Supervisor::new(3, &cfg_all_enabled());
        sup.begin_job("a", ModelRole::Motion, Duration::from_secs(60));
        sup.begin_job("b", ModelRole::SpeechOutput, Duration::from_secs(60));
        sup.disable(ModelRole::Motion);
        assert_eq!(sup.inflight_count(), 1, "只该清掉 motion 的");
        assert_eq!(
            *sup.health(ModelRole::SpeechOutput),
            Health::Stopped,
            "别的模块不受影响"
        );
    }

    #[test]
    fn sweep_expires_only_overdue_jobs() {
        let mut sup = Supervisor::new(3, &cfg_all_enabled());
        sup.begin_job("fast", ModelRole::Motion, Duration::from_millis(0));
        sup.begin_job("slow", ModelRole::Motion, Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(5));
        let expired = sup.sweep_timeouts();
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].job_id, "fast");
        assert_eq!(sup.inflight_count(), 1);
    }
}
