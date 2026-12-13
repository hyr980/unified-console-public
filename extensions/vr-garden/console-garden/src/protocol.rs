//! 对外协议：所有跨进程 JSON 类型只在这里定义一份。
//!
//! 规则（来自 docs/PC控制台代码架构.md）：
//! - 通用信封固定 `version` / `id` / `type` / `time` / `data`，
//!   花园内消息额外带 `sceneRunId`，结果用 `requestId` 指回原请求。
//! - 重试同一操作沿用原 ID：PC 据此复用已接收的处理记录。
//! - 接单回执只表示「已接收」；实际开播、到达、失败、取消以执行端回报为准。

use serde::{Deserialize, Serialize};

/// 信封版本号。协议不兼容变更时才加。
pub const ENVELOPE_VERSION: u32 = 1;

/// 一次录音按静音断句的阈值（毫秒）。Unity 侧执行，PC 侧只用于校验时间戳。
pub const UTTERANCE_SILENCE_MS: u64 = 1000;

/// 普通发言的可听半径（米）：此内投原话。
pub const HEARING_NEAR_M: f64 = 5.0;

/// 旁听提醒的外半径（米）：近半径外到此外只收简短提醒。
pub const HEARING_FAR_M: f64 = 15.0;

/// 一段对话静默多久后中距离计数清零（秒）。
pub const DIALOGUE_RESET_SECS: u64 = 20;

/// 玩家发言累计多少次触发一次中距离提醒。
pub const NEAR_MISS_NUDGE_AT: u32 = 5;

/// 随机唤醒的候选条件：角色与玩家至少这个距离（米）。
pub const WAKE_MIN_DISTANCE_M: f64 = 5.0;

/// 时间戳统一格式：本地时区的 RFC3339，秒级。
pub fn now_rfc3339() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

// ---------------------------------------------------------------------------
// 通用信封
// ---------------------------------------------------------------------------

/// 通用信封。字段名走 camelCase，与 Unity/宿主侧一致。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Envelope<T> {
    /// 协议版本，固定 [`ENVELOPE_VERSION`]。
    pub version: u32,
    /// 消息稳定 ID。重试沿用同一个。
    pub id: String,
    /// 消息类型，见 [`MessageKind`] 的各个常量。
    #[serde(rename = "type")]
    pub kind: String,
    /// 发生时间，RFC3339。
    pub time: String,
    /// 花园实例 ID。仅花园内消息携带。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scene_run_id: Option<String>,
    /// 指回原请求的 ID。仅结果类消息携带。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub data: T,
}

impl<T> Envelope<T> {
    /// 造一条带场景归属的消息。
    pub fn in_scene(
        id: impl Into<String>,
        kind: impl Into<String>,
        scene_run_id: impl Into<String>,
        data: T,
    ) -> Self {
        Self {
            version: ENVELOPE_VERSION,
            id: id.into(),
            kind: kind.into(),
            time: now_rfc3339(),
            scene_run_id: Some(scene_run_id.into()),
            request_id: None,
            data,
        }
    }

    /// 造一条结果消息。
    pub fn result(
        id: impl Into<String>,
        kind: impl Into<String>,
        scene_run_id: impl Into<String>,
        request_id: impl Into<String>,
        data: T,
    ) -> Self {
        Self {
            version: ENVELOPE_VERSION,
            id: id.into(),
            kind: kind.into(),
            time: now_rfc3339(),
            scene_run_id: Some(scene_run_id.into()),
            request_id: Some(request_id.into()),
            data,
        }
    }

    /// 信封版本校验。宿主和 Unity 都可能报旧版本。
    pub fn check_version(&self) -> Result<(), ProtocolError> {
        if self.version == ENVELOPE_VERSION {
            Ok(())
        } else {
            Err(ProtocolError::UnsupportedVersion { got: self.version })
        }
    }
}

/// 消息类型常量。用常量而非 enum，是因为回执里要原样回显。
pub mod kind {
    pub const SCENE_CONNECT: &str = "scene.connect";
    pub const SCENE_CONNECTED: &str = "scene.connected";
    pub const SCENE_EVENTS: &str = "scene.events";
    pub const SCENE_COMMANDS: &str = "scene.commands";
    pub const INTERACTION_RESULT: &str = "interaction.result";
    pub const ORDER_ACCEPTED: &str = "order.accepted";
    pub const SPEECH_EVENT: &str = "speech.event";
    pub const HOST_BIND: &str = "host.bind";
    pub const HOST_HEARTBEAT: &str = "host.heartbeat";
    pub const HOST_EVENTS: &str = "host.events";
    pub const HOST_ACK: &str = "host.ack";
    pub const TOOL_READ: &str = "tool.read";
    pub const TOOL_WRITE: &str = "tool.write";
    pub const ERROR: &str = "error";
}

// ---------------------------------------------------------------------------
// 错误
// ---------------------------------------------------------------------------

/// 业务错误码。回给调用方时用 snake_case，便于 Unity/宿主按字符串分支。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// 座位在到达前被占用。
    SeatOccupied,
    /// 目标宿主没开，进不了场。
    HostOffline,
    /// 目标宿主在线但进程没起来。
    HostNotReady,
    /// 队列满了，调用方自己决定要不要重试。
    Busy,
    /// 引用的对象不存在。
    NotFound,
    /// 请求本身不合法。
    BadRequest,
    /// 请求 ID 重复且参数不一致。
    Conflict,
    /// 角色无权读取该资源。
    AssetDenied,
    /// 行为超时。
    Timeout,
    /// 内部错误，附可诊断信息。
    Internal,
}

impl ErrorCode {
    /// 稳定的机器可读字符串。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SeatOccupied => "seat_occupied",
            Self::HostOffline => "host_offline",
            Self::HostNotReady => "host_not_ready",
            Self::Busy => "busy",
            Self::NotFound => "not_found",
            Self::BadRequest => "bad_request",
            Self::Conflict => "conflict",
            Self::AssetDenied => "asset_denied",
            Self::Timeout => "timeout",
            Self::Internal => "internal",
        }
    }
}

/// 协议层错误。业务失败走 [`ErrorPayload`]，不走这里。
#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    #[error("信封版本 {got} 不受支持，当前是 {ENVELOPE_VERSION}")]
    UnsupportedVersion { got: u32 },
    #[error("缺少必填字段 {0}")]
    MissingField(&'static str),
    #[error("字段 {field} 取值非法：{reason}")]
    InvalidField { field: &'static str, reason: String },
}

/// 回给调用方的结构化错误。
///
/// `detail` 只放能帮人排查的事实，别塞堆栈。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ErrorPayload {
    pub code: ErrorCode,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl ErrorPayload {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            detail: None,
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

impl From<ProtocolError> for ErrorPayload {
    fn from(e: ProtocolError) -> Self {
        Self::new(ErrorCode::BadRequest, e.to_string())
    }
}

// ---------------------------------------------------------------------------
// 场景：连接、事件、指令
// ---------------------------------------------------------------------------

/// Unity 建立/恢复花园连接的请求。
///
/// 重连时带上原 `sceneRunId`，PC 先同步现场快照和已执行指令，再继续收件。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SceneConnectRequest {
    /// 重连时带原实例 ID；首次连接为空。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scene_run_id: Option<String>,
    /// 客户端自报的玩家位置，用于落点与距离判断。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player: Option<Transform>,
    /// 客户端上次收到的事件游标。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<u64>,
}

/// 连接结果。首次连接给新实例；重连给原实例加状态摘要。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SceneConnectResponse {
    pub scene_run_id: String,
    /// 是否沿用了原实例（重连命中）。
    pub resumed: bool,
    /// 现场状态副本。
    pub snapshot: SceneSnapshot,
    /// 该客户端的收件游标，从此之后继续收。
    pub cursor: u64,
    /// 重连时已下发但尚未确认执行的指令 ID，Unity 用来去重。
    ///
    /// 始终返回（空数组也返回）：客户端要能区分「没有挂起指令」
    /// 和「这个字段不存在」。
    #[serde(default)]
    pub pending_command_ids: Vec<String>,
}

/// 世界坐标。Unity 左手系，米。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3 {
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    /// 水平面距离。判断 5 米/15 米时只看 xz。
    pub fn horizontal_distance(&self, other: &Self) -> f64 {
        let dx = self.x - other.x;
        let dz = self.z - other.z;
        (dx * dx + dz * dz).sqrt()
    }
}

/// 位置与朝向。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Transform {
    pub position: Vec3,
    /// 水平朝向角（度），绕 Y 轴。
    pub yaw: f64,
}

/// 角色姿态。决定动作能否接到当前姿势。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Posture {
    Standing,
    Sitting,
    Walking,
}

/// 单个角色的现场状态。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CharacterState {
    pub character_id: String,
    /// 是否真的在场（Unity 回报入场后才为 true）。
    pub present: bool,
    pub transform: Transform,
    pub posture: Posture,
    /// 正在坐的座位 ID。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seat_id: Option<String>,
    /// 正在播放的语音 replyId。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playing_reply_id: Option<String>,
}

/// 现场状态副本。`scene_seq` 单调递增，用于判断快照新旧。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SceneSnapshot {
    pub scene_seq: u64,
    pub player: Transform,
    pub characters: Vec<CharacterState>,
}

// ---------------------------------------------------------------------------
// 场景事件（Unity → PC）
// ---------------------------------------------------------------------------

/// Unity 上报的一批事件。批量上报减少往返。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SceneEventBatch {
    pub scene_run_id: String,
    /// 上报时客户端的场景序号。
    pub scene_seq: u64,
    pub events: Vec<SceneEvent>,
}

/// 单个现场事件。
///
/// 注意：`body` 用显式字段而不是 `#[serde(flatten)]`。
/// serde 不支持「内部标记枚举 + flatten」——反序列化时标记字段
/// 会被枚举消费掉，外层结构体就读不到自己的字段了。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SceneEvent {
    /// 事件稳定 ID，重复上报同 ID 视为同一条。
    pub id: String,
    pub time: String,
    pub body: SceneEventBody,
}

/// 现场事件的种类。位置更新只保留最新快照，其余按顺序处理。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum SceneEventBody {
    /// 位置/姿态快照。高频，只保留最新。
    State {
        scene_seq: u64,
        player: Transform,
        characters: Vec<CharacterState>,
    },
    /// 玩家或角色的一段发言录音，已在本地断句并上传。
    Utterance {
        speaker_id: String,
        /// 录音资源 ID，先 PUT 上传再报事件。
        audio_asset_id: String,
        /// 发言起止相对时刻（毫秒），用于还原现场。
        start_ms: u64,
        end_ms: u64,
        /// 发言发生那一刻的说话人位置。
        origin: Vec3,
        /// 收听范围内的角色位置快照，供 PC 按当时现场路由。
        listeners: Vec<CharacterSample>,
    },
    /// 玩家触碰了角色。
    Touch { character_id: String },
    /// 角色进出场。
    Presence { character_id: String, present: bool },
    /// 指令执行结果。
    CommandResult {
        request_id: String,
        status: CommandStatus,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<ErrorCode>,
        /// 失败时的可诊断说明。
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// 语音播放进度。停在句中时按实际播放结果记录。
    SpeechProgress {
        reply_id: String,
        chunk_index: u32,
        state: SpeechPlaybackState,
    },
}

/// 事件携带的角色位置采样。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CharacterSample {
    pub character_id: String,
    pub position: Vec3,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub posture: Option<Posture>,
}

/// 指令执行状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandStatus {
    /// 已接收，尚未执行。
    Accepted,
    /// 已开始执行（开播、出发）。
    Started,
    /// 已到达 / 已开播完成。
    Done,
    Failed,
    Cancelled,
    /// 过期未执行，不再补。
    Expired,
}

impl CommandStatus {
    /// 是否是终态。终态之后不该再收到同一 request 的结果。
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Done | Self::Failed | Self::Cancelled | Self::Expired
        )
    }
}

/// 单段语音的播放状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeechPlaybackState {
    Started,
    Completed,
    /// 中途被打断，`chunk_index` 之后的段不再补播。
    Interrupted,
}

// ---------------------------------------------------------------------------
// 指令（PC → Unity）
// ---------------------------------------------------------------------------

/// 下发给 Unity 的一条指令。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SceneCommand {
    /// 指令 ID。Unity 用它在重连后去重。
    pub id: String,
    /// 归属的回复 ID（发言与动作可共用一个）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_id: Option<String>,
    pub time: String,
    /// 同样用显式字段，理由见 [`SceneEvent`]。
    pub body: CommandBody,
}

/// 指令内容。「看向」只传目标，转眼转头转身由 Unity 决定。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum CommandBody {
    /// 走到某点。
    MoveTo { character_id: String, target: Vec3 },
    /// 持续跟随玩家。只在发起时算一次，之后 Unity 自己跟。
    Follow {
        character_id: String,
        keep_distance_m: f64,
    },
    /// 停止跟随。
    StopFollow { character_id: String },
    /// 看向目标。`target` 为角色 ID、玩家或物件 ID。
    LookAt {
        character_id: String,
        target: String,
    },
    /// 坐下。
    Sit {
        character_id: String,
        seat_id: String,
    },
    /// 起立。
    Stand { character_id: String },
    /// 播放一段语音。
    PlaySpeech {
        character_id: String,
        reply_id: String,
        /// 分段音频，按 chunkIndex 排序。
        chunks: Vec<AudioChunk>,
    },
    /// 停止当前语音。
    StopSpeech {
        character_id: String,
        reply_id: String,
    },
    /// 播放动作资源。
    PlayMotion {
        character_id: String,
        motion_asset_id: String,
    },
    /// 进出场。
    SetPresence { character_id: String, present: bool },
    /// 取一帧角色视角。Unity 对准后回传资源 ID。
    CaptureFrame {
        character_id: String,
        purpose: String,
    },
}

/// 一段音频。同一 reply 的段按 chunk_index 排序播放。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AudioChunk {
    pub chunk_index: u32,
    pub asset_id: String,
    pub duration_ms: u64,
}

// ---------------------------------------------------------------------------
// 宿主：绑定、心跳、投递
// ---------------------------------------------------------------------------

/// 宿主把角色与会话绑起来。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HostBindRequest {
    pub host_id: String,
    pub character_id: String,
    /// 宿主侧会话 ID。换会话就换这个值。
    pub session_id: String,
    /// 宿主进程名，用于诊断。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_name: Option<String>,
}

/// 绑定结果。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HostBindResponse {
    pub character_id: String,
    /// 绑定时角色是否已入场。
    pub present: bool,
    /// 该宿主事件流的当前游标。
    pub cursor: u64,
}

/// 宿主心跳。只更新时间戳，不代表有新事件。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HostHeartbeat {
    pub host_id: String,
    pub character_id: String,
    /// 宿主当前是否愿意接活。false 时不投新事件。
    pub ready: bool,
}

/// 投给宿主的一条事件。正文已按该角色的可感知范围裁剪。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HostEvent {
    /// 事件 ID。宿主按它去重后投递。
    pub id: String,
    /// 事件流内的递增序号。
    pub seq: u64,
    pub time: String,
    pub body: HostEventBody,
}

/// 宿主能看到的正文。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum HostEventBody {
    /// 听到了原话（5 米内）。
    Heard {
        speaker_name: String,
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        emotion: Option<VoiceEmotion>,
        /// 说话人当时的动作描述（若可感知）。
        #[serde(skip_serializing_if = "Option::is_none")]
        action: Option<String>,
        /// 是否点名了自己。
        #[serde(default)]
        addressed: bool,
    },
    /// 中距离旁听提醒。只有一句短提醒，不给原话。
    NearMissNudge { text: String },
    /// 别人在说话但听不清具体内容。
    FarSpeaking { speaker_name: String },
    /// 被触碰。
    Touched { by: String },
    /// 有人进场或离场。
    Presence { character_id: String, present: bool },
    /// 被随机唤醒，自己决定想干什么。
    Woke { text: String },
    /// 自己的某个发言已被播放（或已取消）。
    SpeechOutcome {
        reply_id: String,
        state: SpeechPlaybackState,
        /// 实际播出的文字。
        text: String,
    },
    /// 自己提交的某个动作完成或失败。
    MotionOutcome {
        request_id: String,
        ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<ErrorCode>,
    },
}

/// 语音情绪。来自 emotion2vec+ 音频推理，不是语义判断。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VoiceEmotion {
    /// 类别名，如 neutral / happy / angry / sad。
    pub label: String,
    /// 置信度 0..=1。
    pub score: f32,
}

/// 宿主回执。重复收到已完成的事件时也要回执。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HostAck {
    pub host_id: String,
    pub character_id: String,
    /// 已处理的最后一条序号。
    pub acked_seq: u64,
    /// 逐条回执的事件 ID。
    #[serde(default)]
    pub event_ids: Vec<String>,
    /// 投递状态不明的，记录下来供查证，不自动二次唤醒。
    #[serde(default)]
    pub uncertain: Vec<String>,
}

// ---------------------------------------------------------------------------
// 「读」「写」两个工具
// ---------------------------------------------------------------------------

/// 「读」的请求。带上调用者角色——读历史必须按角色隔离，
/// 不能把别人的可感知内容串过来。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReadRequest {
    /// 谁在读。决定能看到哪些历史、自己视角是哪一帧。
    pub character_id: String,
    pub query: ReadQuery,
}

/// 「读」的查询。默认少量返回。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ReadQuery {
    /// 附近有哪些人。
    Nearby { radius_m: f64 },
    /// 已知地点。
    Places {
        #[serde(default)]
        limit: Option<u32>,
    },
    /// 交互点。
    Interactables,
    /// 本角色能感知到的历史。
    History {
        #[serde(default)]
        since_seq: Option<u64>,
        #[serde(default)]
        limit: Option<u32>,
    },
    /// 动作索引。
    MotionIndex {
        #[serde(default)]
        query: Option<String>,
    },
    /// 取一帧自己的视角。
    OtherView,
    /// 看**画板**（那块大家能一起画的板子）。
    ///
    /// ⚠️ 2026-12-14 加（块 4 前置）：原来只有 `OtherView`（自己的视角），
    ///    没有画板。蓝图 §三.4 要求 `garden_read(board)` 当轮直出图片 + SVG 源码，
    ///    这里补上。
    ///
    /// ⚠️ 与 `OtherView` 的区别（别混）：
    ///    · `OtherView` = "我眼睛看到的"（要 Unity 实时取景，现在只回 `FramePending`）
    ///    · `Board`      = "画板上现在画着什么"（是一份**共享的状态**，不需要取景，
    ///                     任何人都能读到同一份内容）
    ///    所以 Board 不依赖 Unity，电脑端就能闭环 —— 块 4 能验的就是这一支。
    Board,
}

/// 「读」的结果。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReadResponse {
    /// 结果里的事实都带上 this->seq，便于日后回溯。
    pub scene_seq: u64,
    pub payload: ReadPayload,
}

/// 「读」的正文。用 enum 而非随意 JSON，逼调用方处理未知情况。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(
    tag = "result",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ReadPayload {
    Nearby {
        people: Vec<PersonNearby>,
    },
    Places {
        places: Vec<Place>,
    },
    Interactables {
        points: Vec<Interactable>,
    },
    History {
        entries: Vec<HostEvent>,
    },
    MotionIndex {
        entries: Vec<MotionIndexEntry>,
    },
    /// 取景请求已发给 Unity，对准后另投一帧。
    FramePending {
        request_id: String,
        /// 交给 Unity 的取景指令 ID。客户端可以用它跟 `CommandResult` 对上。
        command_id: String,
    },
    /// 画板当前内容。
    ///
    /// ⚠️ 2026-12-14 加（块 4 前置）。三个字段一起给，缺一不可：
    ///    · `summary`  —— 一句话说明现在画着什么（空板时给空态提示）。
    ///      **必须有**：AI 先读文字就知道要不要看图，省一轮；也让纯文本宿主可读。
    ///    · `svg`      —— 画板的矢量源码（可编辑的正本）。
    ///    · `image`    —— 预览位图。**可空**：可能还没渲染好，也可能这条链路
    ///      没有渲染器。空的时候 `image = None`，调用方应如实说"目前只有矢量"，
    ///      不许拿旧图或空白图冒充。
    Board {
        summary: String,
        svg: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        image: Option<BoardImage>,
    },
}

/// 画板预览图。
///
/// ⚠️ 字段名 `data` / `mimeType` 是与 `console-mcp` 的**跨仓契约**：
///    `console-mcp/src/garden.rs` 的 `extract_image_blocks` 按这两个名字取值，
///    拼成标准 MCP `{"type":"image","data":...,"mimeType":...}`。
///    改名会静默丢掉图片（不报错、只是没有 image 块），所以这里写死并注明。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BoardImage {
    /// base64 编码的图像数据（不含 `data:` 前缀）。
    pub data: String,
    /// 如 `image/jpeg`、`image/png`。以实际渲染结果为准。
    pub mime_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PersonNearby {
    pub character_id: String,
    pub name: String,
    pub distance_m: f64,
    pub posture: Posture,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Place {
    pub place_id: String,
    pub name: String,
    pub position: Vec3,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Interactable {
    pub point_id: String,
    pub name: String,
    pub position: Vec3,
    #[serde(default)]
    pub occupied_by: Option<String>,
}

/// 「写」的提交。同一次回复可带语音和动作，PC 分配同一个 replyId 分别执行。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WriteRequest {
    pub character_id: String,
    /// 调用方自带的请求 ID，用于去重。重试沿用同一个。
    pub request_id: String,
    #[serde(default)]
    pub speech: Option<SpeechIntent>,
    #[serde(default)]
    pub motion: Option<MotionIntent>,
    #[serde(default)]
    pub expression: Option<String>,
    #[serde(default)]
    pub move_to: Option<Vec3>,
    #[serde(default)]
    pub follow: Option<bool>,
    #[serde(default)]
    pub look_at: Option<String>,
    #[serde(default)]
    pub interaction: Option<InteractionIntent>,
    /// 停止某一条正在播的发言。玩家按手柄键手动打断时走这里。
    ///
    /// 为什么单独一个字段而不是塞进 `interaction`：停播是按 `replyId`
    /// 精确取消播放，和「坐下 / 触碰」不是一类操作，混进那个枚举会让
    /// 它的语义扩散到播放控制上。
    #[serde(default)]
    pub stop_speech: Option<StopSpeechIntent>,
    /// 往**画板**上写内容（块 4 前置，2026-12-14 加）。
    ///
    /// ⚠️ 为什么挂在 `WriteRequest` 上而不是另开端点：
    ///    画板写入需要**知道是谁画的**（`character_id`），且要跟其它写操作一起
    ///    走同一套 `request_id` 去重 —— 重试时不该把同一笔笔画画两遍。
    ///    另开端点就得把这个身份/去重机制再抄一遍。
    /// ⚠️ 但画板**不是**角色动作：所以它不影响 `interaction` 那套语义，
    ///    也不产生 Unity 指令，只更新共享状态。
    #[serde(default)]
    pub board: Option<BoardIntent>,
}

/// 写画板的意图。
///
/// ⚠️ 整块覆盖（不是增量）：调用方给出**完整**的 svg。
///    理由与 `store::save_board` 一致 —— 读的时候要的就是"当前整块是什么"。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BoardIntent {
    /// 画板的矢量源码（正本）。
    pub svg: String,
    /// 一句话说明画着什么。为空时由后端按 svg 长度给个默认描述。
    #[serde(default)]
    pub summary: Option<String>,
    /// 预览位图（可空）。给了就必须是 base64 + mimeType 成对出现。
    #[serde(default)]
    pub image: Option<BoardImage>,
}

/// 手动停播。Unity 立即停当前语音，PC 撤掉这条发言余下的段。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StopSpeechIntent {
    /// 要停的那条发言。为空时停这个角色当前在播的那条。
    #[serde(default)]
    pub reply_id: Option<String>,
}

/// 发言意图。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SpeechIntent {
    pub text: String,
    /// 说话对象。没有明确对象时为空。
    #[serde(default)]
    pub to: Option<String>,
    /// 音色 ID。为空时用角色默认音色。
    #[serde(default)]
    pub voice_id: Option<String>,
}

/// 动作意图。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MotionIntent {
    /// 原始提示词。PC 先查索引，找不到再生成。
    pub prompt: String,
}

/// 交互点操作。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum InteractionIntent {
    Sit { seat_id: String },
    Stand,
    Touch { target: String },
    Enter,
    Leave,
}

/// 「写」的结果：每个子动作一个独立的受理记录。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WriteResponse {
    pub reply_id: String,
    pub accepted: Vec<AcceptedAction>,
}

/// 已受理的一项动作。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AcceptedAction {
    /// 该动作的指令 ID，结果用 `request_id` 指回它。
    pub request_id: String,
    pub what: ActionKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    Speech,
    Motion,
    Move,
    Follow,
    LookAt,
    Expression,
    Interaction,
    /// 写画板（块 4 前置，2026-12-14 加）。
    /// ⚠️ 单独一类而不是并进 `Interaction`：画板没有"到达/触碰"这类时空后果，
    ///    也不下发 Unity 指令，混进去会让 `Interaction` 的语义扩散。
    Board,
}

// ---------------------------------------------------------------------------
// 发言队列状态
// ---------------------------------------------------------------------------

/// 一条发言在队列里的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyState {
    /// 已受理，还没轮到合成。
    Queued,
    /// 正在合成。
    Synthesizing,
    /// 音频就绪，等播放。
    Ready,
    /// 正在播。
    Playing,
    /// 播完。
    Completed,
    /// 暂缓：玩家换题或换人，保留文本待角色以后决定是否补说。
    Held,
    /// 已取消：手动停播或过期。
    Cancelled,
    /// 合成或播放失败。
    Failed,
}

impl ReplyState {
    /// 终态不再流转。
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled | Self::Failed)
    }

    /// 是否还占着「一次播放一位」的位置。
    pub fn is_occupying(self) -> bool {
        matches!(self, Self::Playing)
    }
}

/// 队列里的一条发言。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Reply {
    pub reply_id: String,
    pub character_id: String,
    pub text: String,
    #[serde(default)]
    pub voice_id: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    pub state: ReplyState,
    /// 已合成的音频段。
    #[serde(default)]
    pub chunks: Vec<AudioChunk>,
    /// 受理顺序。
    pub order: u64,
    pub created_at: String,
}

// ---------------------------------------------------------------------------
// 动作索引
// ---------------------------------------------------------------------------

/// 一个已登记的源动作包。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MotionIndexEntry {
    pub motion_asset_id: String,
    /// 原始提示词。
    pub prompt: String,
    /// 提取出的动作词，用于筛选。
    #[serde(default)]
    pub tags: Vec<String>,
    /// 适配的起始姿态。
    pub posture: Posture,
    /// 源骨架标识，如 soma77。
    pub source_skeleton: String,
    pub duration_ms: u64,
    /// 生成时用的模型配置，复现用。
    #[serde(default)]
    pub model_config: Option<String>,
    pub created_at: String,
}

// ---------------------------------------------------------------------------
// 资源
// ---------------------------------------------------------------------------

/// 资源种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    /// 收音上传的 wav。
    Audio,
    /// 语音合成结果。
    Speech,
    /// 角色视角截图。
    Image,
    /// 动作包（源骨架）。
    MotionSource,
    /// 重定向到目标骨骼后的轨道。
    MotionTarget,
}

/// 资源元数据。先写完资源再提交可查的索引记录。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AssetMeta {
    pub asset_id: String,
    pub kind: AssetKind,
    pub bytes: u64,
    /// 归属的花园实例。
    pub scene_run_id: String,
    /// 谁能读。空表示本实例内公开。
    #[serde(default)]
    pub allowed_characters: Vec<String>,
    pub created_at: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_roundtrip_matches_documented_shape() {
        let env = Envelope::result(
            "evt-42",
            kind::INTERACTION_RESULT,
            "garden-01",
            "cmd-17",
            ErrorPayload::new(ErrorCode::SeatOccupied, "座位被占了"),
        );
        let json = serde_json::to_value(&env).unwrap();
        assert_eq!(json["version"], 1);
        assert_eq!(json["id"], "evt-42");
        assert_eq!(json["type"], "interaction.result");
        assert_eq!(json["sceneRunId"], "garden-01");
        assert_eq!(json["requestId"], "cmd-17");
        assert_eq!(json["data"]["code"], "seat_occupied");
        // 文档示例里 time 是本地时区偏移的 RFC3339
        let t = json["time"].as_str().unwrap();
        assert!(
            t.contains('+') || t.ends_with('Z'),
            "time 应为带时区的 RFC3339，实际 {t}"
        );
    }

    #[test]
    fn version_mismatch_is_rejected() {
        let mut env = Envelope::in_scene("e1", kind::SCENE_EVENTS, "garden-01", 1u32);
        env.version = 99;
        assert!(env.check_version().is_err());
    }

    #[test]
    fn horizontal_distance_ignores_height() {
        let a = Vec3::new(0.0, 1.7, 0.0);
        let b = Vec3::new(3.0, 0.0, 4.0);
        assert!((a.horizontal_distance(&b) - 5.0).abs() < 1e-9);
    }

    #[test]
    fn reply_terminal_states() {
        assert!(ReplyState::Completed.is_terminal());
        assert!(ReplyState::Cancelled.is_terminal());
        assert!(ReplyState::Failed.is_terminal());
        assert!(!ReplyState::Playing.is_terminal());
        assert!(ReplyState::Playing.is_occupying());
        assert!(!ReplyState::Ready.is_occupying());
    }

    #[test]
    fn command_status_terminal() {
        assert!(CommandStatus::Done.is_terminal());
        assert!(!CommandStatus::Accepted.is_terminal());
        assert!(!CommandStatus::Started.is_terminal());
    }

    #[test]
    fn scene_command_body_carries_kind_tag_and_roundtrips() {
        let cmd = SceneCommand {
            id: "cmd-1".into(),
            reply_id: None,
            time: now_rfc3339(),
            body: CommandBody::MoveTo {
                character_id: "fish".into(),
                target: Vec3::new(1.0, 0.0, 2.0),
            },
        };
        let v = serde_json::to_value(&cmd).unwrap();
        // 标记在 body 里面，不在最外层：内部标记枚举不能配合 flatten。
        assert_eq!(v["body"]["kind"], "move_to");
        assert_eq!(v["body"]["characterId"], "fish");
        assert_eq!(v["body"]["target"]["z"], 2.0);
        // 反序列化能原样还原
        let back: SceneCommand = serde_json::from_value(v).unwrap();
        assert_eq!(back, cmd);
    }

    #[test]
    fn scene_event_body_roundtrips_without_losing_fields() {
        // 这个用例守的是 flatten 那个坑：曾用 #[serde(flatten)] 装内部标记枚举，
        // 结果反序列化时报 missing field，事件全部 422。
        let json = serde_json::json!({
            "id": "e1",
            "time": "2026-11-26T10:00:00+08:00",
            "body": {
                "kind": "touch",
                "characterId": "fish"
            }
        });
        let ev: SceneEvent = serde_json::from_value(json).unwrap();
        assert_eq!(ev.id, "e1");
        assert!(matches!(ev.body, SceneEventBody::Touch { .. }));
    }
}
