//! 模型子进程监管与推理客户端。
//!
//! 三个可单独开关的子进程（定案，别改）：
//! | 子进程 | 输入 → 输出 | 模型 |
//! | --- | --- | --- |
//! | `speech_output` | 文本 + 音色 → 音频或分段 | MOSS-TTS-Nano ONNX，CPU |
//! | `motion` | 提示词 + 所需姿态 → 源动作包；源动作 + 映射 → 目标轨道 | Kimodo-SOMA-RP-v1.2，CPU 编码 + GPU 30 步扩散 |
//! | `speech_input` | 同一段录音 → 转写 + 语音情绪 | SenseVoiceSmall INT8 + emotion2vec+ Base，同一个 CPU 子进程共用开关 |
//!
//! 纪律：
//! - 每个适配器暴露就绪检查和带 `jobId` 的推理入口，返回资源引用或**结构化错误**。
//! - 监管负责启动、监控、**带上限的重启**和请求超时。
//! - 晚到结果先与本次任务 ID 核对再回填；对不上就丢。
//! - 单个模块关掉不拖死其余模块。

use std::collections::HashMap;
use std::time::{Duration, Instant};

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
}

/// 语音合成落地的结果。
#[derive(Debug, Clone, PartialEq)]
pub struct Synthesis {
    /// 分段音频的字节与时长。
    pub chunks: Vec<SynthesizedChunk>,
    pub elapsed_ms: u64,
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
    /// 源骨架名，如 soma77。登记索引时要用。
    pub source_skeleton: String,
    /// 时长（毫秒）。
    pub duration_ms: u64,
    /// 实测耗时，联调看延迟用。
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

    /// 生成一个动作包。
    ///
    /// `prompt` 是动作词拼成的提示词；`posture` 是起始姿势（站/坐/走），
    /// 模型要按这个姿势起手——坐着的骨架直接套站姿动作会穿模。
    fn generate_motion<'a>(
        &'a self,
        prompt: &'a str,
        posture: crate::protocol::Posture,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = JobOutcome<GeneratedMotion>> + Send + 'a>>;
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
