//! 入站采集与回执对账（私信 / 评论 / 群聊 / 投稿审核回读）。
//!
//! 边界（#2075 / #2077）：
//!   - **默认关闭**：`MEDIA_INBOUND_SYNTHETIC=1` 才开「隔离合成源」（不触网、不调桌面端）；`MEDIA_INBOUND_REAL=1` 是真实页面适配
//!     的启用入口（固定只读脚本，经桌面端 eval 读取已打开页面，**未在真实站点验收**，不接生产实例）。两个都未设 = Disabled。
//!   - 本模块只做「采集结果 → 规范化 → P2 事件 / 观察证据」；不写日志、不回传原文与昵称；
//!     正文只在内存里用于触发词匹配，P2 任务不落盘正文。响应里只出现稳定 ID 与计数，不返回 `sender_name`/`text`。
//!   - 稳定 ID（会话/消息/评论/群/账号）必须由平台给出；缺失或不合法的记录整条拒绝，不按昵称/正文猜测。

use crate::p2::InboundEvent;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};

pub const SYNTHETIC_ENV: &str = "MEDIA_INBOUND_SYNTHETIC";
pub const REAL_ENV: &str = "MEDIA_INBOUND_REAL";
pub const SEND_TIMEOUT_ENV: &str = "MEDIA_INBOUND_SEND_TIMEOUT_MS";
pub const POLL_INTERVAL_ENV: &str = "MEDIA_INBOUND_POLL_MS";
/// 真实模式下「值班唤醒投递」的显式开关：默认关闭（不设 = 不投递，只记 queued）。只有设为 1 才调用真实 deliver_media_wake。
/// 本阶段隔离测试**从不设置它**；真实投递路径未在此验收。
pub const REAL_WAKE_ENV: &str = "MEDIA_INBOUND_REAL_WAKE";
pub const DEFAULT_SEND_TIMEOUT_MS: i64 = 30_000;
pub const MAX_RECORDS_PER_POLL: usize = 200;
pub const MAX_TEXT_CHARS: usize = 2000;
pub const MAX_ID_LEN: usize = 160;
/// 审计/测试用脚本标识（真实采集脚本内同名常量）。
pub const SCRIPT_ID: &str = "uc-inbound-collect-v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Disabled,
    Synthetic,
    Real,
}

impl Mode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Mode::Disabled => "disabled",
            Mode::Synthetic => "synthetic",
            Mode::Real => "real",
        }
    }
    /// 是否开启监听（合成或真实入口）。
    pub fn listening(&self) -> bool {
        !matches!(self, Mode::Disabled)
    }
}

/// 当前入站模式：默认 Disabled；合成优先于真实（测试只设合成）。
pub fn mode() -> Mode {
    let flag = |k: &str| std::env::var(k).map(|v| v.trim() == "1").unwrap_or(false);
    if flag(SYNTHETIC_ENV) {
        Mode::Synthetic
    } else if flag(REAL_ENV) {
        Mode::Real
    } else {
        Mode::Disabled
    }
}

/// 发送回执超时（毫秒）：`MEDIA_INBOUND_SEND_TIMEOUT_MS`，默认 30s；到点未见平台确认 → unknown，绝不自动重发。
pub fn send_timeout_ms() -> i64 {
    std::env::var(SEND_TIMEOUT_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|n| *n >= 0)
        .map(|n| n.min(600_000))
        .unwrap_or(DEFAULT_SEND_TIMEOUT_MS)
}

/// 真实模式的值班唤醒是否显式开启（默认关闭；本阶段隔离测试不开启、不执行真实投递）。
pub fn real_wake_enabled() -> bool {
    std::env::var(REAL_WAKE_ENV).map(|v| v.trim() == "1").unwrap_or(false)
}

/// 轮询间隔（毫秒）：`MEDIA_INBOUND_POLL_MS`（≥200 才启用；默认不轮询）。仅 mode 已开启时才有人调用。
pub fn poll_interval_ms() -> Option<u64> {
    std::env::var(POLL_INTERVAL_ENV).ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|n| *n >= 200).map(|n| n.min(600_000))
}

/// 平台稳定 ID 白名单：字母数字与 `_ - .`，1..=160。用于会话/消息/评论/群/作者/账号 ID。
pub fn valid_stable_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_ID_LEN && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn clean_mentions(raw: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for m in raw {
        let t = m.trim();
        if valid_stable_id(t) && !out.iter().any(|x| x == t) {
            out.push(t.to_string());
        }
        if out.len() >= 8 {
            break;
        }
    }
    out
}

fn clean_optional_text(v: &Option<String>, cap: usize) -> Option<String> {
    let t = v.as_deref().unwrap_or("").trim();
    if t.is_empty() {
        return None;
    }
    Some(t.chars().take(cap).collect())
}

fn de_ts_ms<'de, D>(de: D) -> Result<i64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = Value::deserialize(de)?;
    match v {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(i)
            } else if let Some(u) = n.as_u64() {
                i64::try_from(u).map_err(serde::de::Error::custom)
            } else if let Some(f) = n.as_f64() {
                if f.is_finite() && f.fract() == 0.0 && f >= i64::MIN as f64 && f <= i64::MAX as f64 {
                    Ok(f as i64)
                } else {
                    Err(serde::de::Error::custom(format!("expected integer timestamp, got {f}")))
                }
            } else {
                Err(serde::de::Error::custom("expected integer timestamp"))
            }
        }
        _ => Err(serde::de::Error::custom("expected numeric timestamp")),
    }
}

fn de_opt_ts_ms<'de, D>(de: D) -> Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = Option::<Value>::deserialize(de)?;
    let Some(v) = v else { return Ok(None) };
    if v.is_null() {
        return Ok(None);
    }
    de_ts_ms(v).map(Some).map_err(serde::de::Error::custom)
}

/// 平台页面/合成源给出的原始入站记录（未信任数据：逐条校验稳定 ID 与时间）。
/// 字段 snake_case，与 `p2::InboundEvent` 对齐，便于直接转事件。`sender_name`/`author_name` 仅为脚本同形状占位，**不被使用也不回传**。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RawAttachment {
    /// 平台原生字段给出的类型：image / sticker / voice / video-cover / unsupported
    #[serde(default)]
    pub kind: String,
    /// 识别状态：metadata-only（本层只识别、不下载不解密）
    #[serde(default)]
    pub status: String,
    /// 失败/降级原因码（不含 URL/密钥）
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "record", rename_all = "snake_case")]
pub enum RawRecord {
    Dm {
        conversation_id: String,
        message_id: String,
        #[serde(default)]
        sender_id: String,
        #[serde(default)]
        sender_name: String,
        #[serde(default)]
        text: String,
        #[serde(deserialize_with = "de_ts_ms")]
        ts_ms: i64,
        #[serde(default)]
        from_self: bool,
        #[serde(default)]
        via_phone: bool,
        #[serde(default)]
        mentions: Vec<String>,
        /// 无正文的图片/表情包等媒体消息也带类型提示；只保留类型与原因，不含 URL/密钥/字节。
        #[serde(default)]
        attachments: Vec<RawAttachment>,
    },
    Comment {
        work_id: String,
        comment_id: String,
        #[serde(default)]
        author_id: String,
        #[serde(default)]
        author_name: String,
        #[serde(default)]
        text: String,
        #[serde(deserialize_with = "de_ts_ms")]
        ts_ms: i64,
        #[serde(default)]
        mentions: Vec<String>,
    },
    Group {
        group_id: String,
        message_id: String,
        #[serde(default)]
        sender_id: String,
        #[serde(default)]
        sender_name: String,
        #[serde(default)]
        text: String,
        #[serde(deserialize_with = "de_ts_ms")]
        ts_ms: i64,
        #[serde(default)]
        mentions_account: bool,
        #[serde(default)]
        from_self: bool,
        #[serde(default)]
        mentions: Vec<String>,
    },
    /// 投稿审核状态回读（只来自平台页面/合成源；不是调用方自报）。
    Review {
        task_id: String,
        #[serde(default)]
        title: String,
        status: String,
        #[serde(default)]
        reason: Option<String>,
        #[serde(default)]
        platform_url: Option<String>,
        #[serde(default, deserialize_with = "de_opt_ts_ms")]
        published_at: Option<i64>,
        #[serde(deserialize_with = "de_ts_ms")]
        ts_ms: i64,
    },
}

/// 解析固定只读采集脚本的返回（`adapters::parse_eval_result` 之后的对象）。
/// 成功仅当 `ok:true` 且 `data.records` 是数组；单条形状不认识 → malformed 计数（不当作有效记录）。
#[derive(Debug, Clone, Default)]
pub struct ParsedRecords {
    pub records: Vec<RawRecord>,
    pub malformed: usize,
    pub malformed_errors: Vec<String>,
}

pub fn parse_collect_result(parsed: &Value) -> Result<ParsedRecords, String> {
    if parsed.get("ok").and_then(Value::as_bool) != Some(true) {
        let code = parsed.get("code").and_then(Value::as_str).unwrap_or("inbound-collect-failed");
        let msg = parsed.get("missing_reason").and_then(Value::as_str).unwrap_or("");
        return Err(if msg.is_empty() { code.to_string() } else { format!("{code}：{msg}") });
    }
    let Some(arr) = parsed.pointer("/data/records").and_then(Value::as_array) else {
        return Err("inbound-collect-malformed：采集结果缺少 data.records 数组".into());
    };
    let mut out = ParsedRecords::default();
    for (i, v) in arr.iter().enumerate() {
        if i >= MAX_RECORDS_PER_POLL {
            out.malformed += 1;
            continue;
        }
        match serde_json::from_value::<RawRecord>(v.clone()) {
            Ok(r) => out.records.push(r),
            Err(e) => {
                if out.malformed_errors.len() < 5 {
                    out.malformed_errors.push(format!("#{i}: {e}"));
                }
                out.malformed += 1;
            }
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rejected {
    pub index: usize,
    pub code: &'static str,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Counts {
    pub records: usize,
    pub events: usize,
    pub reviews: usize,
    pub self_observed: usize,
    pub rejected: usize,
}

/// 平台回读到的投稿审核状态（仅当任务 ID 与标题与 UC 记录一致才用于推进）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewObservation {
    pub platform: String,
    pub task_id: String,
    pub title: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_at: Option<i64>,
    pub observed_at_ms: i64,
    pub source: String,
    /// 采集时的当前账号（观察归属）：换号后旧账号的审核观察不得用来推进新账号的任务。
    pub account: String,
}

/// 观察到「本账号发出」的消息（仅作回执证据用；从不作为唤醒来源、不当作外部来信）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelfSentObservation {
    pub sent_ms: i64,
    pub source: String,
    pub platform: String,
    pub account: String,
    pub kind: String,
    pub conversation_id: String,
    pub message_id: String,
    pub via_phone: bool,
    pub observed_at_ms: i64,
}

pub struct Normalized {
    pub events: Vec<InboundEvent>,
    pub reviews: Vec<ReviewObservation>,
    pub self_sent: Vec<SelfSentObservation>,
    pub rejected: Vec<Rejected>,
    pub counts: Counts,
}

fn ts_ok(ts_ms: i64, now_ms: i64) -> bool {
    ts_ms > 0 && ts_ms <= now_ms + 300_000
}

/// 把原始记录规范化为 P2 事件 + 审核观察 + 自发消息证据；不合法的记录整条拒绝并只回结果码（不回原文）。
pub fn normalize(platform: &str, account: &str, records: &[RawRecord], malformed: usize, now_ms: i64, source: &str) -> Normalized {
    let mut out = Normalized { events: Vec::new(), reviews: Vec::new(), self_sent: Vec::new(), rejected: Vec::new(), counts: Counts::default() };
    let mut reject = |out: &mut Normalized, index: usize, code: &'static str| out.rejected.push(Rejected { index, code });
    for (i, rec) in records.iter().enumerate() {
        match rec {
            RawRecord::Dm { conversation_id, message_id, sender_id, sender_name: _, text, ts_ms, from_self, via_phone, mentions, attachments } => {
                let sender = if *from_self && sender_id.trim().is_empty() { account.to_string() } else { sender_id.trim().to_string() };
                if !valid_stable_id(conversation_id.trim()) || !valid_stable_id(message_id.trim()) { reject(&mut out, i, "invalid-stable-id"); continue; }
                if !valid_stable_id(&sender) || !valid_stable_id(account) { reject(&mut out, i, "invalid-stable-id"); continue; }
                if !ts_ok(*ts_ms, now_ms) { reject(&mut out, i, "invalid-timestamp"); continue; }
                if text.chars().count() > MAX_TEXT_CHARS { reject(&mut out, i, "text-too-long"); continue; }
                if text.trim().is_empty() && attachments.is_empty() && !*from_self { reject(&mut out, i, "empty-message"); continue; }
                let msg = message_id.trim().to_string();
                let conv = conversation_id.trim().to_string();
                let hints: Vec<crate::p2::AttachmentHint> = attachments.iter().take(8).map(|a| crate::p2::AttachmentHint {
                    kind: a.kind.trim().to_string(),
                    status: a.status.trim().to_string(),
                    reason: a.reason.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
                }).collect();
                out.events.push(InboundEvent::Dm {
                    conversation_id: conv.clone(),
                    message_id: msg.clone(),
                    sender_id: sender.clone(),
                    sender_name: String::new(),
                    text: text.clone(),
                    ts_ms: *ts_ms,
                    from_self: *from_self,
                    via_phone: *from_self && *via_phone,
                    mentions: clean_mentions(mentions),
                    attachments: hints,
                });
                if *from_self {
                    out.self_sent.push(SelfSentObservation { sent_ms: *ts_ms, source: source.into(), platform: platform.to_string(), account: account.to_string(), kind: "dm".into(), conversation_id: conv, message_id: msg, via_phone: *via_phone, observed_at_ms: now_ms });
                }
            }
            RawRecord::Comment { work_id, comment_id, author_id, author_name: _, text, ts_ms, mentions } => {
                if !valid_stable_id(work_id.trim()) || !valid_stable_id(comment_id.trim()) || !valid_stable_id(author_id.trim()) { reject(&mut out, i, "invalid-stable-id"); continue; }
                if !ts_ok(*ts_ms, now_ms) { reject(&mut out, i, "invalid-timestamp"); continue; }
                if text.chars().count() > MAX_TEXT_CHARS { reject(&mut out, i, "text-too-long"); continue; }
                out.events.push(InboundEvent::Comment {
                    work_id: work_id.trim().to_string(),
                    comment_id: comment_id.trim().to_string(),
                    author_id: author_id.trim().to_string(),
                    author_name: String::new(),
                    text: text.clone(),
                    ts_ms: *ts_ms,
                    mentions: clean_mentions(mentions),
                });
            }
            RawRecord::Group { group_id, message_id, sender_id, sender_name: _, text, ts_ms, mentions_account, from_self, mentions } => {
                let sender = if *from_self && sender_id.trim().is_empty() { account.to_string() } else { sender_id.trim().to_string() };
                if !valid_stable_id(group_id.trim()) || !valid_stable_id(message_id.trim()) { reject(&mut out, i, "invalid-stable-id"); continue; }
                if !valid_stable_id(&sender) || !valid_stable_id(account) { reject(&mut out, i, "invalid-stable-id"); continue; }
                if !ts_ok(*ts_ms, now_ms) { reject(&mut out, i, "invalid-timestamp"); continue; }
                if text.chars().count() > MAX_TEXT_CHARS { reject(&mut out, i, "text-too-long"); continue; }
                let gid = group_id.trim().to_string();
                let msg = message_id.trim().to_string();
                out.events.push(InboundEvent::Group {
                    group_id: gid.clone(),
                    message_id: msg.clone(),
                    sender_id: sender.clone(),
                    sender_name: String::new(),
                    text: text.clone(),
                    ts_ms: *ts_ms,
                    // 只有平台明确标记「@ 本账号」才为真；本账号自己发出的消息不可能是对自身的有效 @。
                    mentions_account: *mentions_account && !*from_self,
                    from_self: *from_self,
                    mentions: clean_mentions(mentions),
                });
                if *from_self {
                    out.self_sent.push(SelfSentObservation { sent_ms: *ts_ms, source: source.into(), platform: platform.to_string(), account: account.to_string(), kind: "group".into(), conversation_id: gid, message_id: msg, via_phone: false, observed_at_ms: now_ms });
                }
            }
            RawRecord::Review { task_id, title, status, reason, platform_url, published_at, ts_ms } => {
                if !valid_stable_id(task_id.trim()) { reject(&mut out, i, "invalid-stable-id"); continue; }
                if !ts_ok(*ts_ms, now_ms) { reject(&mut out, i, "invalid-timestamp"); continue; }
                let st = status.trim();
                if !matches!(st, "submitted" | "reviewing" | "approved" | "returned" | "rejected") { reject(&mut out, i, "review-status-unknown"); continue; }
                // platform_url 只保留 https 且无空白/控制字符、≤300 的值；不合法直接丢弃该字段（不影响状态）。
                let url = platform_url.as_deref().map(|u| u.trim().to_string()).filter(|u| u.starts_with("https://") && u.len() <= 300 && !u.chars().any(|c| c.is_whitespace() || c.is_control()));
                out.reviews.push(ReviewObservation {
                    platform: platform.to_string(),
                    task_id: task_id.trim().to_string(),
                    title: title.trim().chars().take(200).collect(),
                    status: st.to_string(),
                    reason: clean_optional_text(reason, 500),
                    platform_url: url,
                    published_at: published_at.filter(|t| *t > 0),
                    observed_at_ms: now_ms,
                    source: source.to_string(),
                    account: account.to_string(),
                });
            }
        }
    }
    out.counts.records = records.len() + malformed;
    out.counts.events = out.events.len();
    out.counts.reviews = out.reviews.len();
    out.counts.self_observed = out.self_sent.len();
    out.counts.rejected = out.rejected.len() + malformed;
    out
}

#[derive(Debug, Clone, PartialEq)]
pub enum SyntheticSink {
    Accept,
    Fail(String),
}

/// 入站运行时（进程内）：合成源待采集队列、平台观察到的审核状态与自发消息证据、可替换的合成唤醒投递器。
pub struct Runtime {
    feed: VecDeque<(String, RawRecord)>,
    pub reviews: BTreeMap<String, ReviewObservation>,
    pub self_sent: Vec<SelfSentObservation>,
    pub sink: SyntheticSink,
}

impl Default for Runtime {
    fn default() -> Self {
        Self { feed: VecDeque::new(), reviews: BTreeMap::new(), self_sent: Vec::new(), sink: SyntheticSink::Accept }
    }
}

fn review_key(platform: &str, account: &str, task_id: &str) -> String {
    format!("{platform}\u{1f}{account}\u{1f}{task_id}")
}

impl Runtime {
    /// 仅合成模式：把测试/模拟器给的平台观察记录排进待采集队列。返回当前队列长度。
    pub fn enqueue(&mut self, platform: &str, records: Vec<RawRecord>) -> usize {
        for r in records {
            if self.feed.len() >= 5000 {
                self.feed.pop_front();
            }
            self.feed.push_back((platform.to_string(), r));
        }
        self.feed.len()
    }
    pub fn pending(&self, platform: Option<&str>) -> usize {
        self.feed.iter().filter(|(p, _)| platform.map(|w| w == p).unwrap_or(true)).count()
    }
    /// 取走某平台的待采集记录（按入队顺序；其他平台保留）。
    pub fn take_feed(&mut self, platform: &str) -> Vec<RawRecord> {
        let mut keep = VecDeque::new();
        let mut out = Vec::new();
        while let Some((p, r)) = self.feed.pop_front() {
            if p == platform {
                out.push(r);
            } else {
                keep.push_back((p, r));
            }
        }
        self.feed = keep;
        out
    }
    /// 把一次采集得到的观察证据记入（审核状态按任务覆盖为最新；自发消息证据有上限）。
    pub fn record_observations(&mut self, norm: &Normalized) {
        if self.reviews.len() > 500 {
            self.reviews.clear();
        }
        for r in &norm.reviews {
            self.reviews.insert(review_key(&r.platform, &r.account, &r.task_id), r.clone());
        }
        for s in &norm.self_sent {
            self.self_sent.push(s.clone());
        }
        if self.self_sent.len() > 2000 {
            let drop = self.self_sent.len() - 2000;
            self.self_sent.drain(0..drop);
        }
    }
    /// 取某平台某账号下对某任务的审核观察（按账号隔离：换号后旧账号的观察不会拿来推进新账号的任务）。
    pub fn review(&self, platform: &str, account: &str, task_id: &str) -> Option<&ReviewObservation> {
        self.reviews.get(&review_key(platform, account, task_id))
    }
    /// 回执证据：平台侧确实观察到「本账号在该会话发出的同一消息 ID」，且观察时间不早于任务进入 sending 的时间。
    pub fn receipt_evidence(&self, platform: &str, account: &str, conversation_id: &str, message_id: &str, sent_after_ms: i64) -> Option<&SelfSentObservation> {
        self.self_sent.iter().rev().find(|s| {
            !s.via_phone && s.sent_ms >= sent_after_ms && s.kind == "dm" && s.platform == platform && s.account == account && s.conversation_id == conversation_id && s.message_id == message_id && s.observed_at_ms >= sent_after_ms
        })
    }
}

/// 固定只读入站采集脚本（消息/评论/群聊）。真实模式入口（`MEDIA_INBOUND_REAL=1`）才会被调用；未在真实站点验收。
pub fn build_collect_script(platform: &str, account: &str, self_account: Option<&str>) -> Result<String, String> {
    build_script(platform, "messages", account, self_account)
}

/// 固定只读审核回读脚本（创作中心稿件列表）。真实模式入口才会被调用；未在真实站点验收。
pub fn build_review_script(platform: &str) -> Result<String, String> {
    build_script(platform, "reviews", "creator", None)
}

fn build_script(platform: &str, scope: &str, account: &str, self_account: Option<&str>) -> Result<String, String> {
    if !["bili", "douyin"].contains(&platform) {
        return Err("platform-unknown".into());
    }
    if !valid_stable_id(account) {
        return Err("account 非法".into());
    }
    let sa = self_account.filter(|s| valid_stable_id(s)).map(|s| json!(s)).unwrap_or(Value::Null);
    Ok(format!(
        "(async (platform, scope, account, selfAccount) => {{ {} }})({},{},{},{})",
        include_str!("inbound.js"),
        json!(platform),
        json!(scope),
        json!(account),
        sa
    ))
}

/// 给回执/审核回读用的状态摘要（不含原文与昵称）。
pub fn sanitized_task(t: &crate::p2::P2Task) -> Value {
    json!({
        "id": t.id, "platform": t.platform, "kind": t.kind, "state": t.state, "target": t.target,
        "assignee": t.assignee, "relay": t.relay, "owner": t.owner,
        "references": t.references, "wakeCount": t.wake_count, "wakeDelivery": t.wake_delivery,
        "replyAttempts": t.reply_attempts, "sentMessageId": t.sent_message_id, "notice": t.notice,
        "taskSource": t.source,
        "attachments": t.attachments,
        "createdMs": t.created_ms, "updatedMs": t.updated_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> i64 {
        1_800_000_000_000
    }

    #[test]
    fn douyin_media_dm_without_text_normalizes_to_attachment_hint_only() {
        // 无正文的图片/表情包私信：有类型提示即可进入事件；空正文且无类型仍拒绝。
        let recs: Vec<RawRecord> = serde_json::from_value(json!([
            {"record":"dm","conversation_id":"346203020","message_id":"m-img-1","sender_id":"346203020","ts_ms": now() - 1000, "attachments":[{"kind":"image","status":"metadata-only","reason":"media-fetch-unavailable"}]},
            {"record":"dm","conversation_id":"346203020","message_id":"m-sticker-1","sender_id":"346203020","ts_ms": now() - 500, "attachments":[{"kind":"sticker","status":"metadata-only","reason":"media-url-missing"}]},
            {"record":"dm","conversation_id":"346203020","message_id":"m-empty-1","sender_id":"346203020","ts_ms": now() - 100, "text":""},
            {"record":"dm","conversation_id":"346203020","message_id":"m-text-1","sender_id":"346203020","ts_ms": now() - 50, "text":"纯文本"}
        ])).unwrap();
        let n = normalize("douyin", "346203020", &recs, 0, now(), "unit");
        assert_eq!(n.events.len(), 3, "图片/表情包/纯文本进入；空文本无类型拒绝：{:?}", n.rejected);
        assert_eq!(n.rejected.len(), 1);
        assert_eq!(n.rejected[0].code, "empty-message");
        match &n.events[0] {
            InboundEvent::Dm { attachments, text, .. } => {
                assert_eq!(text, "");
                assert_eq!(attachments.len(), 1);
                assert_eq!(attachments[0].kind, "image");
                assert_eq!(attachments[0].status, "metadata-only");
            }
            _ => panic!(),
        }
        // RawAttachment 只认 kind/status/reason 三个白名单字段：夹带 url/skey 的记录整条不接收（deny_unknown_fields）。
        let bad: Result<RawRecord, _> = serde_json::from_value(json!({
            "record":"dm","conversation_id":"346203020","message_id":"m-leak","sender_id":"346203020","ts_ms": now(),
            "attachments":[{"kind":"image","status":"metadata-only","reason":"media-fetch-unavailable","url":"https://leak.invalid/x","skey":"deadbeef"}]
        }));
        assert!(bad.is_err(), "附件提示不得携带 URL/密钥等额外字段");
    }

    #[test]
    fn stable_ids_and_normalize_reject_bad_records_without_echoing_text() {
        assert!(valid_stable_id("conv_1"));
        assert!(valid_stable_id("MS4wLjAB-x_1.2"));
        assert!(!valid_stable_id(""));
        assert!(!valid_stable_id("has space"));
        assert!(!valid_stable_id("x'.y"));
        assert!(!valid_stable_id(&"a".repeat(MAX_ID_LEN + 1)));
        let recs = vec![
            RawRecord::Dm { conversation_id: "c1".into(), message_id: "m1".into(), sender_id: "wl".into(), sender_name: "合成昵称".into(), text: "很私密的原文".into(), ts_ms: now() - 1000, from_self: false, via_phone: false, mentions: vec!["alpha".into(), "bad mention".into()], attachments: vec![] },
            RawRecord::Dm { conversation_id: "c 2".into(), message_id: "m2".into(), sender_id: "wl".into(), sender_name: String::new(), text: String::new(), ts_ms: now(), from_self: false, via_phone: false, mentions: vec![], attachments: vec![] },
            RawRecord::Dm { conversation_id: "c1".into(), message_id: "m3".into(), sender_id: "".into(), sender_name: String::new(), text: String::new(), ts_ms: now(), from_self: true, via_phone: true, mentions: vec![], attachments: vec![] },
            RawRecord::Comment { work_id: "BV1xx411c7mD".into(), comment_id: "cm1".into(), author_id: "u2".into(), author_name: "合成".into(), text: "评论".into(), ts_ms: now() + 1, mentions: vec![] },
            RawRecord::Group { group_id: "g1".into(), message_id: "gm1".into(), sender_id: "u1".into(), sender_name: "合成".into(), text: "@本账号".into(), ts_ms: now(), mentions_account: true, from_self: false, mentions: vec![] },
            RawRecord::Review { task_id: "ct-bili-1".into(), title: "合成".into(), status: "approved".into(), reason: None, platform_url: Some("https://www.bilibili.com/video/BV1xx411c7mD".into()), published_at: Some(1), ts_ms: now() },
        ];
        let n = normalize("bili", "acct-1", &recs, 2, now(), "unit");
        assert_eq!(n.events.len(), 4, "dm(c1)+自发dm+comment+group；坏 ID 拒 1 条");
        assert_eq!(n.reviews.len(), 1);
        assert_eq!(n.self_sent.len(), 1, "仅自发 DM（m3）记观察证据；群消息 from_self=false 不算");
        assert_eq!(n.rejected.len(), 1);
        assert_eq!(n.rejected[0].code, "invalid-stable-id");
        assert_eq!(n.counts.rejected, 3, "坏记录 1 + malformed 2");
        assert_eq!(n.counts.records, recs.len() + 2);
        let s = serde_json::to_string(&n.counts).unwrap() + &serde_json::to_string(&n.rejected).unwrap();
        assert!(!s.contains("私密") && !s.contains("合成昵称"), "计数/拒绝信息不得带原文或昵称：{s}");
        // 自发消息的 via_phone 只有 from_self 才有效
        match &n.events[0] {
            InboundEvent::Dm { mentions, sender_name, .. } => { assert_eq!(mentions, &vec!["alpha".to_string()]); assert!(sender_name.is_empty()); }
            _ => panic!(),
        }
    }

    #[test]
    fn parse_collect_result_counts_malformed_and_never_fakes_success() {
        assert!(parse_collect_result(&json!({"ok": false, "code": "inbox-page-required", "missing_reason": "未打开"})).unwrap_err().starts_with("inbox-page-required"));
        assert!(parse_collect_result(&json!({"ok": true, "data": {}})).is_err(), "缺 records 数组不得当成功");
        let p = parse_collect_result(&json!({"ok": true, "data": {"records": [
            {"record": "dm", "conversation_id": "c1", "message_id": "m1", "sender_id": "wl", "ts_ms": now()},
            {"record": "unknown_kind"},
            {"record": "comment", "work_id": "BV1", "comment_id": "cm", "author_id": "u", "ts_ms": now()}
        ]}})).unwrap();
        assert_eq!(p.records.len(), 2);
        assert_eq!(p.malformed, 1);
    }

    #[test]
    fn parse_collect_result_accepts_integral_float_timestamps() {
        let p = parse_collect_result(&json!({"ok": true, "data": {"records": [
            {"record": "dm", "conversation_id": "346203020", "message_id": "m1", "sender_id": "346203020", "ts_ms": 1798418172000.0},
            {"record": "review", "task_id": "t1", "status": "approved", "published_at": 1798418172000.0, "ts_ms": 1798418172000.0},
            {"record": "dm", "conversation_id": "346203020", "message_id": "m2", "sender_id": "346203020", "ts_ms": 1798418172000.5}
        ]}})).unwrap();
        assert_eq!(p.records.len(), 2);
        assert_eq!(p.malformed, 1);
    }

    #[test]
    fn receipt_evidence_requires_same_account_conversation_message_and_time() {
        let mut rt = Runtime::default();
        let recs = vec![RawRecord::Dm { conversation_id: "c1".into(), message_id: "out-1".into(), sender_id: "".into(), sender_name: String::new(), text: "回".into(), ts_ms: 1500, from_self: true, via_phone: false, mentions: vec![], attachments: vec![] }];
        let n = normalize("bili", "acct-1", &recs, 0, 2000, "unit");
        assert_eq!(n.events.len(), 1, "自发记录应被接受并进入观察：{:?}", n.rejected);
        rt.record_observations(&n);
        assert!(rt.receipt_evidence("bili", "acct-1", "c1", "out-1", 1500).is_some());
        assert!(rt.receipt_evidence("bili", "acct-1", "c1", "out-1", 1501).is_none());
        rt.self_sent[0].via_phone = true;
        assert!(rt.receipt_evidence("bili", "acct-1", "c1", "out-1", 0).is_none());
        rt.self_sent[0].via_phone = false;
        assert!(rt.receipt_evidence("bili", "acct-1", "c1", "out-1", 2001).is_none(), "观察早于发送时不算");
        assert!(rt.receipt_evidence("bili", "acct-2", "c1", "out-1", 0).is_none(), "账号不同不算");
        assert!(rt.receipt_evidence("bili", "acct-1", "c2", "out-1", 0).is_none(), "会话不同不算");
        assert!(rt.receipt_evidence("bili", "acct-1", "c1", "out-2", 0).is_none(), "消息 ID 不同不算");
        assert!(rt.receipt_evidence("douyin", "acct-1", "c1", "out-1", 0).is_none());
    }

    #[test]
    fn group_self_message_never_counts_as_mention_and_sink_feed_is_per_platform() {
        let mut rt = Runtime::default();
        rt.enqueue("bili", vec![RawRecord::Group { group_id: "g1".into(), message_id: "gm1".into(), sender_id: "".into(), sender_name: String::new(), text: "@自己".into(), ts_ms: now(), mentions_account: true, from_self: true, mentions: vec![] }]);
        rt.enqueue("douyin", vec![]);
        assert_eq!(rt.pending(Some("bili")), 1);
        let recs = rt.take_feed("bili");
        assert_eq!(rt.pending(None), 0);
        let n = normalize("bili", "acct-1", &recs, 0, now(), "unit");
        match &n.events[0] {
            InboundEvent::Group { mentions_account, from_self, sender_id, .. } => { assert!(!*mentions_account, "自发消息不得当 @ 本账号"); assert!(*from_self); assert_eq!(sender_id, "acct-1"); }
            _ => panic!(),
        }
    }
}
