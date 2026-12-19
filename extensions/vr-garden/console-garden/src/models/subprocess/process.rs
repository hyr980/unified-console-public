//! 真子进程通道：stdin 收帧、stdout 回帧，按 `jobId` 对号。
//!
//! 这里只管传输与生命周期，不判业务。所有「算不算崩溃 / 算不算超时 / 格式对不对」
//! 的判定都在上一层 `subprocess` 模块里，这样除了「真的拉起一个进程」这一步，
//! 其余逻辑都能在进程内测到。
//!
//! 为什么帧里的头部被解析失败就直接判死而不是跳过：stdout 是协议通道，
//! 子进程的日志必须走 stderr。混进一行 Traceback 之后，载荷就跟着错位，
//! 后续每一帧都会以同样的方式错开——继续读只会把脏数据喂给业务层。
//! 不如当场判违规、杀掉进程、下次请求重新拉起。

use std::collections::{HashMap, VecDeque};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard};

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use tokio::sync::{oneshot, Mutex as AsyncMutex};

use super::channel::{
    describe_label, snippet, ChannelError, ChannelSpawner, Frame, RequestFuture, SpawnError,
    WorkerChannel, STDERR_TAIL_LINES,
};
use super::framing::{self, FrameError};
use crate::models::{ModelRole, WorkerConfig};

/// 等待中的请求：jobId → 收帧的那一端。
type Pending = Mutex<HashMap<String, oneshot::Sender<Frame>>>;

/// 拿锁时容忍中毒：临界区只读写几张表，没有能留下半截状态的逻辑，
/// 上一个持锁线程 panic 也不会让这些表自相矛盾。生产路径不 unwrap。
fn lock<T>(source: &Mutex<T>) -> MutexGuard<'_, T> {
    source
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 一个真子进程的通道本体。
struct ChildProcessChannel {
    state: Arc<ChannelState>,
    /// 写请求的管道。
    sink: AsyncMutex<tokio::process::ChildStdin>,
    pending: Arc<Pending>,
}

impl Drop for ChildProcessChannel {
    fn drop(&mut self) {
        // 通道被回收（崩溃、协议违规、连续超时、关停）时把子进程一起带走，
        // 免得留下一个占着 CPU/显存的孤儿。
        self.state.request_kill();
    }
}

impl WorkerChannel for ChildProcessChannel {
    fn request<'a>(&'a self, job_id: &'a str, frame: Frame) -> RequestFuture<'a> {
        Box::pin(async move {
            if let Some(reason) = self.state.reason() {
                return Err(ChannelError::Closed { detail: reason });
            }

            // 先登记再写：子进程有可能在 write 返回前就把响应写回来了。
            let (sender, receiver) = oneshot::channel();
            lock(&self.pending).insert(job_id.to_string(), sender);
            // 这个守卫保证「调用方超时把 future 丢掉」时也清掉登记，
            // 否则每超时一次就漏一条，表里慢慢全是无主条目。
            let _guard = PendingGuard {
                pending: self.pending.clone(),
                job_id: job_id.to_string(),
            };

            {
                let mut sink = self.sink.lock().await;
                if let Err(e) =
                    framing::write_frame(&mut *sink, &frame.header, &frame.payload).await
                {
                    drop(sink);
                    let detail = format!("写子进程 stdin 失败：{e}");
                    self.state.close(detail.clone());
                    self.state.request_kill();
                    return Err(ChannelError::Write { detail });
                }
            }

            match receiver.await {
                Ok(frame) => Ok(frame),
                Err(_) => Err(ChannelError::Closed {
                    // 派发方已经走了：要么进程没了，要么被主动关掉了。
                    detail: self
                        .state
                        .reason()
                        .unwrap_or_else(|| "通道已关闭，但没记下原因".to_string()),
                }),
            }
        })
    }

    fn is_alive(&self) -> bool {
        self.state.reason().is_none()
    }

    fn diagnostics(&self) -> Option<String> {
        self.state.diagnostics()
    }
}

/// future 被丢弃（超时）时把 pending 表里的残留清掉。
struct PendingGuard {
    pending: Arc<Pending>,
    job_id: String,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        lock(&self.pending).remove(&self.job_id);
    }
}

/// 通道的共享状态：关闭原因、stderr 尾巴、杀进程的开关。
struct ChannelState {
    role: ModelRole,
    label: String,
    /// 第一个关闭原因。后来的原因不覆盖——先发生的那个才是根因。
    closed: Mutex<Option<String>>,
    /// stderr 尾巴，出错时附进诊断信息（Python 的 Traceback 就靠它）。
    stderr: Mutex<VecDeque<String>>,
    kill: Mutex<Option<oneshot::Sender<()>>>,
}

impl ChannelState {
    fn new(role: ModelRole, label: String, kill: oneshot::Sender<()>) -> Self {
        Self {
            role,
            label,
            closed: Mutex::new(None),
            stderr: Mutex::new(VecDeque::new()),
            kill: Mutex::new(Some(kill)),
        }
    }

    fn close(&self, reason: impl Into<String>) {
        let mut slot = lock(&self.closed);
        if slot.is_none() {
            let reason = reason.into();
            tracing::warn!(
                "模型子进程 {}（{}）通道关闭：{reason}",
                self.role.as_str(),
                self.label
            );
            *slot = Some(reason);
        }
    }

    fn reason(&self) -> Option<String> {
        lock(&self.closed).clone()
    }

    /// 请求杀掉子进程。重复调用无副作用。
    fn request_kill(&self) {
        let sender = lock(&self.kill).take();
        if let Some(sender) = sender {
            let _ = sender.send(());
        }
    }

    fn push_tail(&self, line: String) {
        let mut tail = lock(&self.stderr);
        tail.push_back(line);
        while tail.len() > STDERR_TAIL_LINES {
            tail.pop_front();
        }
    }

    fn diagnostics(&self) -> Option<String> {
        let tail = lock(&self.stderr);
        if tail.is_empty() {
            return None;
        }
        let joined = tail.iter().cloned().collect::<Vec<String>>().join(" | ");
        Some(format!("子进程最近输出：{joined}"))
    }
}

/// 生产用的通道工厂：真的 `Command::spawn`。
pub(super) struct ProcessSpawner;

impl ChannelSpawner for ProcessSpawner {
    fn spawn(
        &self,
        role: ModelRole,
        cfg: &WorkerConfig,
    ) -> Result<Arc<dyn WorkerChannel>, SpawnError> {
        self.spawn_lane(role, cfg, 0)
    }

    /// 2026-12-17：按车道号拉起。注入 `GARDEN_WORKER_LANE=<lane>`，
    /// worker（尤其 motion 的共享编码器客户端）据此知道自己是第几套。
    fn spawn_lane(
        &self,
        role: ModelRole,
        cfg: &WorkerConfig,
        lane: u8,
    ) -> Result<Arc<dyn WorkerChannel>, SpawnError> {
        let label = describe_label(role, cfg);
        let Some(program) = cfg.program.as_deref() else {
            return Err(SpawnError::new(format!("{label} 的配置里没有 program")));
        };

        let mut command = Command::new(program);
        command
            .args(&cfg.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // 控制台自己挂掉时子进程跟着死，不留孤儿。
            .kill_on_drop(true)
            .env(super::channel::WORKER_LANE_ENV, lane.to_string());
        if role == ModelRole::SpeechInput {
            if let Some(enabled) = super::addressee_onnx_override() {
                command.env("GARDEN_ADDRESSEE_ONNX", if enabled { "1" } else { "0" });
            }
        }
        // 工作目录写错了要当场报出来，而不是让子进程在别的目录里找不到模型。
        //
        // ⚠️ 原工程这里是 let-chain（Rust 2024 语法）。本包 2021 edition，
        //    拆成嵌套 if，行为一致。
        if let Some(dir) = cfg.cwd.as_deref() {
            if !std::path::Path::new(dir).is_dir() {
                return Err(SpawnError::new(format!(
                    "{label} 的 cwd `{dir}` 不是一个存在的目录"
                )));
            }
        }
        if let Some(dir) = cfg.cwd.as_deref() {
            command.current_dir(dir);
        }

        let mut child = command
            .spawn()
            .map_err(|e| SpawnError::new(spawn_detail(program, &e)))?;

        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            // child 在这里被丢掉，kill_on_drop 会把刚拉起的进程收掉。
            return Err(SpawnError::new(format!(
                "{label} 的管道拿不到（stdin / stdout / stderr 有一路是空的）"
            )));
        };

        let (kill_tx, kill_rx) = oneshot::channel::<()>();
        let state = Arc::new(ChannelState::new(role, label, kill_tx));
        let pending: Arc<Pending> = Arc::new(Mutex::new(HashMap::new()));

        tokio::spawn(pump_stdout(stdout, pending.clone(), state.clone()));
        tokio::spawn(pump_stderr(stderr, state.clone()));
        tokio::spawn(supervise_child(child, kill_rx, state.clone()));

        Ok(Arc::new(ChildProcessChannel {
            state,
            sink: AsyncMutex::new(stdin),
            pending,
        }))
    }
}

/// 拉起失败时的诊断文案。找不到可执行文件是最常见的一种，单独给一句提示。
fn spawn_detail(program: &str, error: &std::io::Error) -> String {
    let hint = if error.kind() == std::io::ErrorKind::NotFound {
        "（找不到可执行文件：检查 program 是否在 PATH 里，或 args / cwd 指向的脚本是否存在）"
    } else {
        ""
    };
    format!("启动 `{program}` 失败：{error}{hint}")
}

/// 读 stdout，按 `jobId` 把响应的帧分发给等待方。
async fn pump_stdout(stdout: ChildStdout, pending: Arc<Pending>, state: Arc<ChannelState>) {
    let mut reader = BufReader::new(stdout);
    loop {
        match framing::read_frame(&mut reader).await {
            Ok(frame) => dispatch(frame, &pending),
            Err(FrameError::Eof) => {
                state.close("子进程标准输出关闭（进程已退出或崩溃）");
                fail_all(&pending);
                return;
            }
            Err(e) => {
                state.close(format!("标准输出协议违规：{e}"));
                state.request_kill();
                fail_all(&pending);
                return;
            }
        }
    }
}

/// 把一帧交给它的等待方。对不上号就丢，不污染当前作业。
fn dispatch(frame: Frame, pending: &Pending) {
    let Some(job_id) = frame
        .header
        .get("jobId")
        .and_then(serde_json::Value::as_str)
    else {
        // 缺 jobId 无法归属。留着会让后续每帧都错位，所以让调用方判违规。
        // 这里只记日志：真正的判定在 pump_stdout 的错误路径上，
        // 而「缺 jobId」这一帧本身已经读完了，不会破坏帧边界。
        tracing::warn!("丢弃一帧没有 jobId 的响应");
        return;
    };
    let job_id = job_id.to_string();
    match lock(pending).remove(&job_id) {
        Some(sender) => {
            if sender.send(frame).is_err() {
                // 调用方已经超时走了：晚到结果就地丢掉。
                tracing::debug!("作业 {job_id} 的等待方已离开，丢弃这条响应");
            }
        }
        None => tracing::debug!("丢弃无主响应 {job_id}（已超时或属于旧作业）"),
    }
}

/// 把 stderr 抽干并留个尾巴做诊断。
///
/// 必须抽干：管道缓冲区写满后子进程会卡在 write 上，表现成「推理永远跑不完」。
async fn pump_stderr(stderr: ChildStderr, state: Arc<ChannelState>) {
    let mut lines = BufReader::new(stderr).lines();
    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                if line.trim().is_empty() {
                    continue;
                }
                tracing::debug!("子进程 {} stderr：{line}", state.role.as_str());
                state.push_tail(snippet(&line));
            }
            Ok(None) => return,
            Err(e) => {
                state.push_tail(format!("[读 stderr 失败：{e}]"));
                return;
            }
        }
    }
}

/// 盯着子进程退出：要么它自己结束，要么我们发信号杀掉。
async fn supervise_child(
    mut child: Child,
    kill_rx: oneshot::Receiver<()>,
    state: Arc<ChannelState>,
) {
    tokio::select! {
        status = child.wait() => {
            match status {
                Ok(status) => state.push_tail(format!("[子进程退出：{status}]")),
                Err(e) => state.push_tail(format!("[等待子进程退出失败：{e}]")),
            }
            state.close("子进程已退出");
        }
        _ = kill_rx => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            state.close("子进程被控制台结束");
        }
    }
}

/// 把所有还在等的请求叫醒：sender 一丢，`receiver.await` 立刻拿到 `Err`。
fn fail_all(pending: &Pending) {
    lock(pending).clear();
}
