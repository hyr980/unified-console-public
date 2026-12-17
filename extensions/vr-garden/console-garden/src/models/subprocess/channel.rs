//! 子进程通道的抽象层。
//!
//! 把「怎么跟一个子进程说话」抽成 trait，是为了让超时、崩溃、返回格式错
//! 这三条判定能在进程内测到——测试注入假通道，不真的拉起外部进程。

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;

use crate::models::{ModelRole, WorkerConfig};

/// stderr 尾巴保留几行。出错时附进诊断信息，Python 的 Traceback 就靠它。
pub const STDERR_TAIL_LINES: usize = 24;

/// 一帧：JSON 头部 + 原始载荷。载荷长度在头部里，二进制不经编码。
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub header: Value,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn new(header: Value) -> Self {
        Self {
            header,
            payload: Vec::new(),
        }
    }

    pub fn with_payload(header: Value, payload: Vec<u8>) -> Self {
        Self { header, payload }
    }
}

/// 一条通道上等一个响应的 future。
pub type RequestFuture<'a> = Pin<Box<dyn Future<Output = Result<Frame, ChannelError>> + Send + 'a>>;

/// 通道层面的失败：管道没了，或者写不进去。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelError {
    /// 进程已退出、输出端关闭，或被我们主动关掉。
    Closed { detail: String },
    /// 请求写不进管道（EPIPE 之类），基本等价于进程已经死了。
    Write { detail: String },
}

impl fmt::Display for ChannelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed { detail } => write!(f, "通道已关闭：{detail}"),
            Self::Write { detail } => write!(f, "写通道失败：{detail}"),
        }
    }
}

impl std::error::Error for ChannelError {}

/// 拉起子进程失败。`detail` 里要能看出是哪一步、为什么。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnError {
    detail: String,
}

impl SpawnError {
    pub fn new(detail: impl Into<String>) -> Self {
        Self {
            detail: detail.into(),
        }
    }

    pub fn detail(&self) -> &str {
        &self.detail
    }
}

impl fmt::Display for SpawnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for SpawnError {}

/// 一条子进程通道：一次接一个作业，按 `jobId` 对号。
pub trait WorkerChannel: Send + Sync {
    /// 发一个作业，等它的响应。响应头部里的 `jobId` 必须原样带回。
    fn request<'a>(&'a self, job_id: &'a str, frame: Frame) -> RequestFuture<'a>;

    /// 进程还在不在。`false` 之后不该再往这条通道上发东西。
    fn is_alive(&self) -> bool;

    /// 出错时能给人类看的补充信息（stderr 尾巴之类）。
    fn diagnostics(&self) -> Option<String>;
}

/// 通道工厂。生产用真的 `Command::spawn`，测试注入假的。
pub trait ChannelSpawner: Send + Sync {
    fn spawn(
        &self,
        role: ModelRole,
        cfg: &WorkerConfig,
    ) -> Result<Arc<dyn WorkerChannel>, SpawnError>;

    /// 2026-12-17：按车道号拉起（并发模式第二套生成核用 lane=1）。
    ///
    /// 默认退化为 [`Self::spawn`]（测试假工厂无需实现）。生产实现会注入
    /// `GARDEN_WORKER_LANE=<lane>` 环境变量，让 worker 知道自己是第几套。
    fn spawn_lane(
        &self,
        role: ModelRole,
        cfg: &WorkerConfig,
        _lane: u8,
    ) -> Result<Arc<dyn WorkerChannel>, SpawnError> {
        self.spawn(role, cfg)
    }
}

/// 子进程能看到的车道号环境变量名。
pub const WORKER_LANE_ENV: &str = "GARDEN_WORKER_LANE";

/// 截断一行文本，给日志和错误消息用（按字符算，不按字节）。
pub fn snippet(text: &str) -> String {
    const MAX_CHARS: usize = 200;
    let mut out: String = text.chars().take(MAX_CHARS).collect();
    if text.chars().count() > MAX_CHARS {
        out.push('…');
    }
    out
}

/// 子进程在日志与错误里的名字：角色 + 可执行文件。
pub fn describe_label(role: ModelRole, cfg: &WorkerConfig) -> String {
    let program = cfg.program.as_deref().unwrap_or("<未配置>");
    if cfg.args.is_empty() {
        format!("{} `{program}`", role.as_str())
    } else {
        let args: Vec<String> = cfg.args.iter().take(3).cloned().collect();
        format!("{} `{program} {}`", role.as_str(), args.join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippet_truncates_on_char_boundary_not_bytes() {
        let long = "汉".repeat(500);
        let cut = snippet(&long);
        // 500 个汉字是 1500 字节；按字节截会切出半个字符。
        assert_eq!(cut.chars().count(), 201, "200 个字符 + 省略号");
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn snippet_keeps_short_text_intact() {
        assert_eq!(snippet("短文本"), "短文本");
    }

    #[test]
    fn label_shows_role_and_program() {
        let cfg = WorkerConfig {
            program: Some("python".into()),
            args: vec!["worker.py".into(), "--port".into(), "1".into()],
            ..Default::default()
        };
        let label = describe_label(ModelRole::SpeechInput, &cfg);
        assert!(label.contains("speech_input"), "实得 {label}");
        assert!(label.contains("python worker.py"), "实得 {label}");
    }
}
