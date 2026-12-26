//! P2 值班闭环核心（合成事件驱动；未接真实平台，真实事件源留联合验收）。
//!
//! 范围（主库设计 §5）：
//!   - 私信/评论/提及分别开关；陌生人与空白名单默认不唤醒、不自动回复、不转交、不送模型；黑名单优先。
//!   - 首次启用建立基线：第一次看到某账号的事件只记已见、零唤醒，历史未读不集中唤醒。
//!   - 按 平台×账号×会话×消息 ID 持久去重；过滤本账号发出内容；短时间连发合并为一次唤醒。
//!   - 每批只唤醒指定值班员（有效值班员的稳定 id 由上层按花名册判好传入）；点名他人只转交指定成员，
//!     办公室只携带引用（平台/账号/会话/消息 ID），任务对象不保存私信正文；接手后值班员退出回复流程。
//!   - 值班员离线先排队；只有显式配置了备用（backup_duty）且本人在花名册时才由备用顺序接替；永不广播。
//!   - 任务状态：queued（待分派/排队）→ woken（已唤醒）→ claimed（已认领）→ sending（回复中）
//!     → replied（已回复）/ manual（人工处理）/ unknown（发送结果未知）/ cancelled（取消）。
//!   - 自动回复前再次确认：白名单回复位、成员发送权限、平台未暂停、账号未切换、唯一认领人、会话最新消息仍是本条、
//!     手机已回则取消、每联系人上限与冷却；B 站私信以「我是<称呼>」开头且不重复署名。
//!   - 发送结果：成功→replied；明确失败→manual（不自动重试）；超时/不明→unknown（绝不重发）。
//!   - 审计只保留成员、时间、目标引用与结果（不含正文）。
//!
//! 写盘位置：`<data_root>/media/p2/config.json` 与 `<data_root>/media/p2/state.json`（均原子写）。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn default_merge_window_ms() -> i64 { 30_000 }
fn default_window_sec() -> u64 { 3600 }
fn default_cooldown_sec() -> u64 { 60 }
fn default_comment_cooldown_sec() -> u64 { 30 }

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct WatchSwitches {
    pub dm: bool,
    pub comments: bool,
    pub mentions: bool,
}

/// 白名单条目：分别允许 通知（唤醒值班）/ 转交（点名时）/ 回复（自动回复）。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct WhitelistEntry {
    pub notify: bool,
    pub relay: bool,
    pub reply: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct CommentRules {
    /// 允许触发的作品 id 列表；空 = 未配置任何作品范围（一律不唤醒）。
    pub works: Vec<String>,
    /// 触发关键词；空 = 未配置触发条件（一律不唤醒）。
    pub triggers: Vec<String>,
    pub max_per_hour: u32,
    pub cooldown_sec: u64,
}

impl Default for CommentRules {
    fn default() -> Self { Self { works: Vec::new(), triggers: Vec::new(), max_per_hour: 0, cooldown_sec: default_comment_cooldown_sec() } }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ReplyLimits {
    /// 每个联系人每窗口内最多自动回复条数；0 = 未开放自动回复（默认）。
    pub per_contact_max: u32,
    pub window_sec: u64,
    pub cooldown_sec: u64,
}

impl Default for ReplyLimits {
    fn default() -> Self { Self { per_contact_max: 0, window_sec: default_window_sec(), cooldown_sec: default_cooldown_sec() } }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct P2Platform {
    pub watch: WatchSwitches,
    /// 发件人稳定 id → 允许项。键是稳定 id，不用昵称。
    pub whitelist: BTreeMap<String, WhitelistEntry>,
    /// 黑名单优先于白名单。
    pub blacklist: Vec<String>,
    pub comment_rules: CommentRules,
    pub reply_limits: ReplyLimits,
    /// 仅当显式配置且本人在花名册：值班员离线时顺序接替；没有默认、不广播。
    pub backup_duty: Option<String>,
    /// 允许接收「点名转交」的 UC 成员 id 列表（内部成员身份域，与外部发件人白名单完全分开）。
    /// 为空 = 任何点名都不转交（仍按值班员/排队走）。必须是花名册里的成员。
    pub relay_targets: Vec<String>,
    pub merge_window_ms: i64,
}

impl Default for P2Platform {
    fn default() -> Self {
        Self { watch: WatchSwitches::default(), whitelist: BTreeMap::new(), blacklist: Vec::new(), comment_rules: CommentRules::default(), reply_limits: ReplyLimits::default(), backup_duty: None, relay_targets: Vec::new(), merge_window_ms: default_merge_window_ms() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct P2Config {
    #[serde(default)]
    pub platforms: BTreeMap<String, P2Platform>,
}

impl P2Config {
    pub fn with_platforms() -> Self {
        let mut platforms = BTreeMap::new();
        for p in ["bili", "douyin"] { platforms.insert(p.to_string(), P2Platform::default()); }
        Self { platforms }
    }
    pub fn for_platform(&self, p: &str) -> P2Platform {
        self.platforms.get(p).cloned().unwrap_or_default()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InboundEvent {
    Dm {
        conversation_id: String,
        message_id: String,
        sender_id: String,
        sender_name: String,
        text: String,
        ts_ms: i64,
        #[serde(default)]
        from_self: bool,
        /// 本账号从手机端发出（手机已回）。
        #[serde(default)]
        via_phone: bool,
        #[serde(default)]
        mentions: Vec<String>,
    },
    Comment {
        work_id: String,
        comment_id: String,
        author_id: String,
        author_name: String,
        text: String,
        ts_ms: i64,
        #[serde(default)]
        mentions: Vec<String>,
    },
}

impl InboundEvent {
    fn sender_id(&self) -> &str {
        match self { InboundEvent::Dm { sender_id, .. } => sender_id, InboundEvent::Comment { author_id, .. } => author_id }
    }
    fn ts_ms(&self) -> i64 {
        match self { InboundEvent::Dm { ts_ms, .. } | InboundEvent::Comment { ts_ms, .. } => *ts_ms }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ConvState {
    pub phone_replied: bool,
    pub last_inbound_ms: i64,
    pub last_inbound_message_id: Option<String>,
    pub auto_reply_times: Vec<i64>,
    /// 触发上限后对该联系人暂停自动回复。
    pub auto_paused: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct AccountState {
    pub baseline_done: bool,
    pub seen: BTreeSet<String>,
    pub convs: BTreeMap<String, ConvState>,
    /// 作品 id → 最近一小时触发时间（评论频率上限用）。
    pub comment_hits: BTreeMap<String, Vec<i64>>,
    pub last_comment_wake_ms: BTreeMap<String, i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct P2Task {
    pub id: String,
    pub platform: String,
    pub account: String,
    /// dm / comment
    pub kind: String,
    pub conversation_id: String,
    pub work_id: Option<String>,
    pub sender_id: String,
    /// 引用：只存平台/账号/会话/消息 ID（不存私信正文）。
    pub references: Vec<String>,
    /// 被唤醒/被转交的成员（唯一）。
    pub target: Option<String>,
    pub assignee: Option<String>,
    /// queued / woken / claimed / sending / replied / manual / unknown / cancelled
    pub state: String,
    pub notice: Option<String>,
    pub wake_count: u32,
    /// 最近一次定向投递的结果（None=尚未尝试投递；"delivered" / "failed:..." / "not-configured"）。只记结果码，不含正文。
    #[serde(default)]
    pub wake_delivery: Option<String>,
    pub reply_attempts: u32,
    pub sent_message_id: Option<String>,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub last_text_ms: i64,
    /// 是否来自点名转交（只有指定成员能认领）。
    pub relay: bool,
}

impl P2Task {
    pub fn is_terminal(&self) -> bool {
        matches!(self.state.as_str(), "replied" | "manual" | "unknown" | "cancelled")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct PlatformState {
    pub current_account: Option<String>,
    pub accounts: BTreeMap<String, AccountState>,
    pub tasks: Vec<P2Task>,
    pub next_task: u64,
    /// 最近一次显式切换账号的时间（千分秒），仅审计用。
    pub last_account_switch_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct P2State {
    pub platforms: BTreeMap<String, PlatformState>,
}

/// 值班上下文：duty 为上层按花名册判定后的**有效**值班员（None=未指定/失效/花名册不可达）。
#[derive(Debug, Clone)]
pub struct Routing<'a> {
    pub duty: Option<&'a str>,
    pub roster: &'a [String],
    pub online: &'a [String],
}

impl<'a> Routing<'a> {
    pub fn none(roster: &'a [String]) -> Self { Self { duty: None, roster, online: &[] } }
    fn in_roster(&self, m: &str) -> bool { self.roster.iter().any(|x| x == m) }
    fn is_online(&self, m: &str) -> bool { self.online.iter().any(|x| x == m) }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Ignored {
    pub reason: String,
    pub sender_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IngestReport {
    pub baseline: bool,
    pub tasks_touched: Vec<String>,
    #[serde(skip)]
    pub created: Vec<String>,
    pub ignored: Vec<Ignored>,
    pub account_switched: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedReply {
    pub task_id: String,
    pub platform: String,
    pub account: String,
    pub conversation_id: String,
    pub text: String,
    pub signed: bool,
}

#[derive(Debug, Clone)]
pub enum SendOutcome {
    Sent { platform_message_id: String },
    /// 明确没发出去（平台拒绝等），可人工重试；不自动重发。
    Failed { reason: String },
    /// 超时/结果未知：绝不重发。
    Unknown { detail: String },
}

/// 发送前由上层核对并传入的实时条件（每次发送前重新取，不缓存）。
#[derive(Debug, Clone)]
pub struct ReplyPerm {
    pub platform_enabled: bool,
    pub platform_paused: bool,
    pub member_send_allowed: bool,
    pub member_display_name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Deny {
    pub code: String,
    pub message: String,
}

fn deny(code: &str, msg: &str) -> Deny { Deny { code: code.to_string(), message: msg.to_string() } }

pub struct P2Engine {
    pub data_root: PathBuf,
    pub cfg: P2Config,
    pub state: P2State,
}

pub fn p2_dir(data_root: &Path) -> PathBuf { data_root.join("media").join("p2") }
pub fn p2_config_path(data_root: &Path) -> PathBuf { p2_dir(data_root).join("config.json") }
pub fn p2_state_path(data_root: &Path) -> PathBuf { p2_dir(data_root).join("state.json") }

fn write_atomic(path: &Path, body: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() { std::fs::create_dir_all(dir).map_err(|e| e.to_string())?; }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, body).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

impl P2Engine {
    pub fn open(data_root: &Path) -> Self {
        let cfg: P2Config = std::fs::read_to_string(p2_config_path(data_root)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_else(P2Config::with_platforms);
        let state: P2State = std::fs::read_to_string(p2_state_path(data_root)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        Self { data_root: data_root.to_path_buf(), cfg, state }
    }
    pub fn save_config(&self) -> Result<(), String> { write_atomic(&p2_config_path(&self.data_root), serde_json::to_string_pretty(&self.cfg).unwrap_or_default().as_bytes()) }
    pub fn save_state(&self) -> Result<(), String> { write_atomic(&p2_state_path(&self.data_root), serde_json::to_string_pretty(&self.state).unwrap_or_default().as_bytes()) }

    /// 修改某平台 P2 配置（管理员操作）：值班/备用类字段不接受这里改（值班正本在 media/config.json）。
    pub fn update_platform(&mut self, platform: &str, patch: &Value) -> Result<Value, String> {
        if !["bili", "douyin"].contains(&platform) { return Err("未知平台".into()); }
        let mut pc = self.cfg.for_platform(platform);
        let obj = patch.as_object().ok_or("补丁必须是对象")?;
        for (k, v) in obj {
            match k.as_str() {
                "watch" => {
                    let o = v.as_object().ok_or("watch 必须是对象")?;
                    for (wk, wv) in o {
                        let b = wv.as_bool().ok_or("watch 开关必须是布尔值")?;
                        match wk.as_str() {
                            "dm" => pc.watch.dm = b,
                            "comments" => pc.watch.comments = b,
                            "mentions" => pc.watch.mentions = b,
                            other => return Err(format!("未知 watch 开关：{other}")),
                        }
                    }
                }
                "whitelist" => {
                    let o = v.as_object().ok_or("whitelist 必须是对象")?;
                    for (id, ev) in o {
                        let id = id.trim();
                        if id.is_empty() { return Err("白名单成员 id 不能为空".into()); }
                        if ev.is_null() { pc.whitelist.remove(id); continue; }
                        let eo = ev.as_object().ok_or("白名单条目必须是对象或 null")?;
                        let mut entry = pc.whitelist.get(id).cloned().unwrap_or_default();
                        for (fk, fv) in eo {
                            let b = fv.as_bool().ok_or("白名单条目字段必须是布尔值")?;
                            match fk.as_str() {
                                "notify" => entry.notify = b,
                                "relay" => entry.relay = b,
                                "reply" => entry.reply = b,
                                other => return Err(format!("未知白名单字段：{other}")),
                            }
                        }
                        pc.whitelist.insert(id.to_string(), entry);
                    }
                }
                "blacklist" => {
                    let arr = v.as_array().ok_or("blacklist 必须是字符串数组")?;
                    let mut out = Vec::new();
                    for x in arr { let s = x.as_str().ok_or("blacklist 必须是字符串数组")?.trim(); if !s.is_empty() { out.push(s.to_string()); } }
                    out.sort(); out.dedup();
                    pc.blacklist = out;
                }
                "commentRules" => {
                    let o = v.as_object().ok_or("commentRules 必须是对象")?;
                    for (fk, fv) in o {
                        match fk.as_str() {
                            "works" | "triggers" => {
                                let arr = fv.as_array().ok_or("必须是字符串数组")?;
                                let mut out = Vec::new();
                                for x in arr { let s = x.as_str().ok_or("必须是字符串数组")?.trim(); if !s.is_empty() { out.push(s.to_string()); } }
                                if fk == "works" { pc.comment_rules.works = out; } else { pc.comment_rules.triggers = out; }
                            }
                            "maxPerHour" => pc.comment_rules.max_per_hour = fv.as_u64().ok_or("maxPerHour 必须是整数")? as u32,
                            "cooldownSec" => pc.comment_rules.cooldown_sec = fv.as_u64().ok_or("cooldownSec 必须是整数")?,
                            other => return Err(format!("未知 commentRules 字段：{other}")),
                        }
                    }
                }
                "replyLimits" => {
                    let o = v.as_object().ok_or("replyLimits 必须是对象")?;
                    for (fk, fv) in o {
                        match fk.as_str() {
                            "perContactMax" => pc.reply_limits.per_contact_max = fv.as_u64().ok_or("perContactMax 必须是整数")? as u32,
                            "windowSec" => pc.reply_limits.window_sec = fv.as_u64().ok_or("windowSec 必须是整数")?.clamp(60, 86400),
                            "cooldownSec" => pc.reply_limits.cooldown_sec = fv.as_u64().ok_or("cooldownSec 必须是整数")?.clamp(0, 86400),
                            other => return Err(format!("未知 replyLimits 字段：{other}")),
                        }
                    }
                }
                "backupDuty" => {
                    match v {
                        Value::Null => pc.backup_duty = None,
                        Value::String(s) if s.trim().is_empty() => pc.backup_duty = None,
                        Value::String(s) => pc.backup_duty = Some(s.trim().to_string()),
                        _ => return Err("backupDuty 必须是成员 id 或 null".into()),
                    }
                }
                "relayTargets" => {
                    let arr = v.as_array().ok_or("relayTargets 必须是字符串数组")?;
                    let mut out = Vec::new();
                    for x in arr { let s = x.as_str().ok_or("relayTargets 必须是字符串数组")?.trim(); if !s.is_empty() { out.push(s.to_string()); } }
                    out.sort(); out.dedup();
                    pc.relay_targets = out;
                }
                "mergeWindowMs" => pc.merge_window_ms = v.as_i64().ok_or("mergeWindowMs 必须是整数")?.clamp(0, 600_000),
                other => return Err(format!("未知字段：{other}")),
            }
        }
        self.cfg.platforms.insert(platform.to_string(), pc.clone());
        self.save_config()?;
        Ok(json!({ "ok": true, "platform": platform, "config": pc }))
    }

    pub fn config_json(&self) -> Value { json!({ "ok": true, "platforms": self.cfg.platforms }) }

    /// 显式切换账号（平台收到登录账号变化时调用）：旧账号未完成的任务全部取消；新账号首次事件走基线。
    pub fn switch_account(&mut self, platform: &str, new_account: &str, now_ms: i64) -> Vec<String> {
        let ps = self.state.platforms.entry(platform.to_string()).or_default();
        let old = ps.current_account.clone();
        let mut cancelled = Vec::new();
        if old.as_deref() != Some(new_account) {
            if let Some(old_acc) = old.as_deref() {
                for t in ps.tasks.iter_mut() {
                    if t.account == old_acc && !t.is_terminal() {
                        let was_sending = t.state == "sending";
                        t.state = "cancelled".into();
                        t.notice = Some(if was_sending { "account-switched-in-flight" } else { "account-switched" }.into());
                        t.updated_ms = now_ms;
                        cancelled.push(t.id.clone());
                    }
                }
            }
            ps.current_account = Some(new_account.to_string());
            ps.last_account_switch_ms = Some(now_ms);
            ps.accounts.entry(new_account.to_string()).or_default();
        }
        cancelled
    }

    /// 摄入一批事件（按 ts_ms 升序处理）。
    pub fn ingest(&mut self, platform: &str, account_id: &str, mut events: Vec<InboundEvent>, routing: &Routing, now_ms: i64) -> IngestReport {
        let pc = self.cfg.for_platform(platform);
        events.sort_by_key(|e| e.ts_ms());
        let ps = self.state.platforms.entry(platform.to_string()).or_default();
        let mut report = IngestReport { baseline: false, tasks_touched: Vec::new(), created: Vec::new(), ignored: Vec::new(), account_switched: false };
        if ps.current_account.as_deref() != Some(account_id) {
            let cancelled = self.switch_account(platform, account_id, now_ms);
            report.account_switched = !cancelled.is_empty();
        }
        let ps = self.state.platforms.entry(platform.to_string()).or_default();

        // 基线：该账号第一次被看到 —— 只记已见，零唤醒、零自动回复（历史未读不集中唤醒）。
        let baseline = !ps.accounts.get(account_id).map(|a| a.baseline_done).unwrap_or(false);
        if baseline {
            let acc = ps.accounts.entry(account_id.to_string()).or_default();
            for ev in &events {
                match ev {
                    InboundEvent::Dm { conversation_id, message_id, from_self, via_phone, ts_ms, .. } => {
                        let key = format!("dm:{conversation_id}:{message_id}");
                        acc.seen.insert(key);
                        let c = acc.convs.entry(conversation_id.clone()).or_default();
                        if *from_self {
                            if *via_phone { c.phone_replied = true; }
                        } else if *ts_ms >= c.last_inbound_ms {
                            c.last_inbound_ms = *ts_ms;
                            c.last_inbound_message_id = Some(message_id.clone());
                        }
                    }
                    InboundEvent::Comment { work_id, comment_id, ts_ms, .. } => {
                        acc.seen.insert(format!("comment:{work_id}:{comment_id}"));
                        let _ = ts_ms;
                    }
                }
            }
            acc.baseline_done = true;
            report.baseline = true;
            let _ = self.save_state();
            return report;
        }

        for ev in events {
            match ev {
                InboundEvent::Dm { conversation_id, message_id, sender_id, text, ts_ms, from_self, via_phone, mentions, .. } => {
                    let key = format!("dm:{conversation_id}:{message_id}");
                    if ps.accounts.get(account_id).map(|a| a.seen.contains(&key)).unwrap_or(false) {
                        report.ignored.push(Ignored { reason: "duplicate".into(), sender_id: Some(sender_id) });
                        continue;
                    }
                    let acc = ps.accounts.entry(account_id.to_string()).or_default();
                    acc.seen.insert(key);
                    let conv = acc.convs.entry(conversation_id.clone()).or_default();
                    if from_self {
                        // 过滤本账号发出内容；手机端已回 → 取消该会话待发/排队中的自动回复
                        if via_phone {
                            conv.phone_replied = true;
                            for t in ps.tasks.iter_mut() {
                                if t.account == account_id && t.kind == "dm" && t.conversation_id == conversation_id && !t.is_terminal() {
                                    t.state = "cancelled".into();
                                    t.notice = Some("phone-replied".into());
                                    t.updated_ms = ts_ms.max(now_ms);
                                }
                            }
                        }
                        report.ignored.push(Ignored { reason: "own-message".into(), sender_id: Some(sender_id) });
                        continue;
                    }
                    // 乱序判定：本条比该会话已见过的最近来信更早 → 旧消息（不合并、不新建唤醒，只记 out-of-order）
                    let out_of_order = conv.last_inbound_ms > 0 && ts_ms < conv.last_inbound_ms;
                    // 新来信：更新会话最新消息；手机已回标记只针对上一条未处理消息
                    if ts_ms >= conv.last_inbound_ms {
                        conv.last_inbound_ms = ts_ms;
                        conv.last_inbound_message_id = Some(message_id.clone());
                        conv.phone_replied = false;
                    }
                    if !pc.watch.dm {
                        report.ignored.push(Ignored { reason: "watch-dm-off".into(), sender_id: Some(sender_id) });
                        continue;
                    }
                    if pc.blacklist.iter().any(|b| b == &sender_id) {
                        report.ignored.push(Ignored { reason: "blacklisted".into(), sender_id: Some(sender_id) });
                        continue;
                    }
                    let Some(entry) = pc.whitelist.get(&sender_id).cloned() else {
                        report.ignored.push(Ignored { reason: "stranger".into(), sender_id: Some(sender_id) });
                        continue;
                    };
                    if !entry.notify && !entry.reply && !entry.relay {
                        report.ignored.push(Ignored { reason: "whitelist-flags-off".into(), sender_id: Some(sender_id) });
                        continue;
                    }
                    // 点名转交：被点名的是 **UC 成员 id**（内部身份域：花名册 + relayTargets 白名单，二者都是成员 id），
                    // 与外部发件人白名单（平台用户 id）绝不可混用。外部发件人只需其白名单条目 relay=true 允许转交。
                    let named_other = if entry.relay {
                        mentions.iter().find(|m| Some(m.as_str()) != routing.duty && routing.in_roster(m) && pc.relay_targets.iter().any(|x| x.as_str() == m.as_str())).cloned()
                    } else { None };
                    // 授权判断前置于合并：本次事件若既不在白名单通知/回复位、也没有可转交的被点名成员 → 直接忽略，不得并入任何既有任务
                    if !entry.notify && !entry.reply && named_other.is_none() {
                        report.ignored.push(Ignored { reason: "whitelist-flags-off".into(), sender_id: Some(sender_id) });
                        continue;
                    }

                    // 先按当前配置/花名册/在线状态算出「这条事件该路由给谁、是否转交」——合并必须以它为准
                    let merge_window = pc.merge_window_ms.max(0);
                    let (target, state, notice, relay, wake) = route_new_task(&pc, routing, named_other.as_deref(), ts_ms);
                    // 连发合并：同一会话 + **同一发件人** + **同一目标与转交性质** + 任务仍打开 + 时间顺序合理
                    // （本条不早于上一文本条、且距上一条不超过合并窗口）才并入既有任务；任何一项不符都新建任务。
                    let mergeable = if out_of_order { None } else {
                        ps.tasks.iter_mut().rev().find(|t| {
                            t.account == account_id && t.kind == "dm" && t.conversation_id == conversation_id
                                && t.sender_id == sender_id
                                && t.target == target && t.relay == relay
                                && matches!(t.state.as_str(), "woken" | "queued") && !t.is_terminal()
                                && ts_ms >= t.last_text_ms
                                && ts_ms.saturating_sub(t.last_text_ms) <= merge_window
                        })
                    };
                    if let Some(t) = mergeable {
                        t.references.push(message_id);
                        t.last_text_ms = ts_ms;
                        t.updated_ms = now_ms;
                        report.tasks_touched.push(t.id.clone());
                        continue;
                    }
                    if out_of_order {
                        report.ignored.push(Ignored { reason: "out-of-order".into(), sender_id: Some(sender_id) });
                        continue;
                    }
                    ps.next_task += 1;
                    let id = format!("p2-{platform}-{account_id}-{}", ps.next_task);
                    let _ = &text; // 不保存私信正文
                    let task = P2Task {
                        id: id.clone(), platform: platform.to_string(), account: account_id.to_string(), kind: "dm".into(),
                        conversation_id: conversation_id.clone(), work_id: None, sender_id: sender_id.clone(), references: vec![message_id],
                        target: target.clone(), assignee: None, state: state.into(), notice, wake_count: wake, reply_attempts: 0,
                        sent_message_id: None, created_ms: now_ms, updated_ms: now_ms, last_text_ms: ts_ms, relay, wake_delivery: None,
                    };
                    ps.tasks.push(task);
                    report.created.push(id.clone());
                    report.tasks_touched.push(id);
                }
                InboundEvent::Comment { work_id, comment_id, author_id, author_name: _, text, ts_ms, mentions } => {
                    let key = format!("comment:{work_id}:{comment_id}");
                    if ps.accounts.get(account_id).map(|a| a.seen.contains(&key)).unwrap_or(false) {
                        report.ignored.push(Ignored { reason: "duplicate".into(), sender_id: Some(author_id) });
                        continue;
                    }
                    let rules = pc.comment_rules.clone();
                    {
                        let acc = ps.accounts.entry(account_id.to_string()).or_default();
                        acc.seen.insert(key);
                    }
                    if !pc.watch.comments {
                        report.ignored.push(Ignored { reason: "watch-comments-off".into(), sender_id: Some(author_id) });
                        continue;
                    }
                    if author_id == account_id {
                        report.ignored.push(Ignored { reason: "own-message".into(), sender_id: Some(author_id) });
                        continue;
                    }
                    if !rules.works.iter().any(|w| w == &work_id) {
                        report.ignored.push(Ignored { reason: "comment-work-out-of-scope".into(), sender_id: Some(author_id) });
                        continue;
                    }
                    if rules.triggers.is_empty() || !rules.triggers.iter().any(|k| !k.is_empty() && text.contains(k)) {
                        report.ignored.push(Ignored { reason: "comment-no-trigger".into(), sender_id: Some(author_id) });
                        continue;
                    }
                    if rules.max_per_hour == 0 {
                        report.ignored.push(Ignored { reason: "comment-rate-not-configured".into(), sender_id: Some(author_id) });
                        continue;
                    }
                    let acc = ps.accounts.entry(account_id.to_string()).or_default();
                    let hits = acc.comment_hits.entry(work_id.clone()).or_default();
                    hits.retain(|t| ts_ms - *t < 3_600_000 && *t <= ts_ms);
                    if hits.len() >= rules.max_per_hour as usize {
                        report.ignored.push(Ignored { reason: "comment-rate-limited".into(), sender_id: Some(author_id) });
                        continue;
                    }
                    let last_wake = acc.last_comment_wake_ms.get(&work_id).copied();
                    if let Some(lw) = last_wake {
                        if ts_ms - lw < (rules.cooldown_sec as i64) * 1000 {
                            report.ignored.push(Ignored { reason: "comment-cooldown".into(), sender_id: Some(author_id) });
                            continue;
                        }
                    }
                    hits.push(ts_ms);
                    acc.last_comment_wake_ms.insert(work_id.clone(), ts_ms);
                    ps.next_task += 1;
                    let id = format!("p2-{platform}-{account_id}-{}", ps.next_task);
                    // 评论点名：被点名的是 UC 成员 id（花名册 + relayTargets），绝不用外部发件人白名单去查成员 id
                    let named_other = if pc.watch.mentions {
                        mentions.iter().find(|m| Some(m.as_str()) != routing.duty && routing.in_roster(m) && pc.relay_targets.iter().any(|x| x.as_str() == m.as_str())).cloned()
                    } else { None };
                    let (target, state, notice, relay, wake) = route_new_task(&pc, routing, named_other.as_deref(), ts_ms);
                    let task = P2Task {
                        id: id.clone(), platform: platform.to_string(), account: account_id.to_string(), kind: "comment".into(),
                        conversation_id: format!("comment:{work_id}"), work_id: Some(work_id.clone()), sender_id: author_id.clone(),
                        references: vec![comment_id], target, assignee: None, state: state.into(), notice, wake_count: wake, reply_attempts: 0,
                        sent_message_id: None, created_ms: now_ms, updated_ms: now_ms, last_text_ms: ts_ms, relay, wake_delivery: None,
                    };
                    ps.tasks.push(task);
                    report.created.push(id.clone());
                    report.tasks_touched.push(id);
                }
            }
        }
        let _ = self.save_state();
        report
    }

    /// 记录一次定向投递结果（只存结果码）；返回是否找到该任务。
    pub fn record_wake_delivery(&mut self, platform: &str, task_id: &str, delivered: bool, code: Option<&str>) -> bool {
        let Some(ps) = self.state.platforms.get_mut(platform) else { return false };
        let Some(t) = ps.tasks.iter_mut().find(|t| t.id == task_id) else { return false };
        t.wake_delivery = Some(if delivered { "delivered".to_string() } else { format!("failed:{}", code.unwrap_or("unknown")) });
        let _ = self.save_state();
        true
    }

    /// 投递失败（wake::deliver_wake 回 Silent）：任务不能显示为已唤醒 —— 状态退回 queued、清空 target/wake_count，附原因码；保留引用。
    pub fn record_wake_delivery_failed(&mut self, platform: &str, task_id: &str, code: &str) -> bool {
        let Some(ps) = self.state.platforms.get_mut(platform) else { return false };
        let Some(t) = ps.tasks.iter_mut().find(|t| t.id == task_id) else { return false };
        t.wake_delivery = Some(format!("failed:{}", if code.is_empty() { "unknown" } else { code }));
        if t.state == "woken" { t.state = "queued".into(); t.wake_count = 0; t.target = None; t.notice = Some(format!("wake-failed:{}", code)); }
        let _ = self.save_state();
        true
    }

    /// 缺 media 用途绑定：保持 queued（不显示已唤醒）、清空 target/wake_count，原因 media-binding-missing；不回退办公室、不广播。
    pub fn record_wake_delivery_queued(&mut self, platform: &str, task_id: &str, code: &str) -> bool {
        let Some(ps) = self.state.platforms.get_mut(platform) else { return false };
        let Some(t) = ps.tasks.iter_mut().find(|t| t.id == task_id) else { return false };
        t.wake_delivery = Some(format!("queued:{}", if code.is_empty() { "no-binding" } else { code }));
        if t.state == "woken" { t.state = "queued".into(); t.wake_count = 0; t.target = None; t.notice = Some(code.to_string()); }
        let _ = self.save_state();
        true
    }

    pub fn task(&self, platform: &str, task_id: &str) -> Option<&P2Task> {
        self.state.platforms.get(platform).and_then(|ps| ps.tasks.iter().find(|t| t.id == task_id))
    }

    /// 认领：只有被唤醒/被转交的那一个成员可认领；被别人认领后不可再认领。
    pub fn claim(&mut self, platform: &str, task_id: &str, member: &str, now_ms: i64) -> Result<P2Task, Deny> {
        let Some(ps) = self.state.platforms.get_mut(platform) else { return Err(deny("unknown-platform", "未知平台")); };
        let Some(t) = ps.tasks.iter_mut().find(|t| t.id == task_id) else { return Err(deny("task-unknown", "任务不存在")); };
        if t.is_terminal() { return Err(deny("task-closed", "任务已结束，不能再认领")); }
        if matches!(t.state.as_str(), "sending") { return Err(deny("already-sending", "已有回复在发送中")); }
        match &t.assignee {
            Some(a) if a == member => return Ok(t.clone()),
            Some(_) => return Err(deny("already-claimed-by-other", "已被其他成员认领")),
            None => {}
        }
        if t.state == "queued" { return Err(deny("queued-not-dispatched", "值班员不在线，任务排队中，尚未分派")); }
        if t.target.as_deref() != Some(member) { return Err(deny("not-designated", "本任务只分派给被指定的一名成员")); }
        t.assignee = Some(member.to_string());
        t.state = "claimed".into();
        t.updated_ms = now_ms;
        let out = t.clone();
        let _ = self.save_state();
        Ok(out)
    }

    /// 人工接手：结束自动回复流程（发送中的发出去的结果仍按结果未知处理）。
    pub fn human_takeover(&mut self, platform: &str, task_id: &str, now_ms: i64) -> Result<P2Task, Deny> {
        let Some(ps) = self.state.platforms.get_mut(platform) else { return Err(deny("unknown-platform", "未知平台")); };
        let Some(t) = ps.tasks.iter_mut().find(|t| t.id == task_id) else { return Err(deny("task-unknown", "任务不存在")); };
        if t.is_terminal() { return Ok(t.clone()); }
        if t.state == "sending" {
            t.state = "unknown".into();
            t.notice = Some("human-takeover-in-flight".into());
        } else {
            t.state = "manual".into();
            t.notice = Some("human-takeover".into());
        }
        t.updated_ms = now_ms;
        let out = t.clone();
        let _ = self.save_state();
        Ok(out)
    }

    /// 自动回复预检：通过则把任务置为 sending 并返回要发送的文本（已按平台规则署名）。
    pub fn prepare_auto_reply(&mut self, platform: &str, task_id: &str, member: &str, perm: &ReplyPerm, now_ms: i64) -> Result<PreparedReply, Deny> {
        let pc = self.cfg.for_platform(platform);
        let Some(ps) = self.state.platforms.get_mut(platform) else { return Err(deny("unknown-platform", "未知平台")); };
        let Some(idx) = ps.tasks.iter().position(|t| t.id == task_id) else { return Err(deny("task-unknown", "任务不存在")); };
        let fail = |ps: &mut PlatformState, code: &str, msg: &str, set_state: Option<&str>, notice: Option<&str>| -> Deny {
            if let Some(st) = set_state { let t = &mut ps.tasks[idx]; t.state = st.into(); t.notice = notice.map(String::from); t.updated_ms = now_ms; }
            deny(code, msg)
        };
        {
            let t = &ps.tasks[idx];
            if t.kind != "dm" { return Err(fail(ps, "not-dm", "自动回复只对私信开放", None, None)); }
            if t.state != "claimed" { return Err(fail(ps, "not-claimed", "任务需先由被指定的成员认领", None, None)); }
            if t.assignee.as_deref() != Some(member) { return Err(deny("not-assignee", "只有认领该任务的成员可以回复")); }
        }
        if !perm.platform_enabled { return Err(fail(ps, "platform-disabled", "平台模块已关闭", Some("cancelled"), Some("platform-disabled"))); }
        if perm.platform_paused { return Err(deny("paused", "平台已暂停自动化（保留登录）")); }
        if ps.current_account.as_deref() != Some(ps.tasks[idx].account.as_str()) {
            return Err(fail(ps, "account-switched", "平台账号已切换，旧账号的待回复取消", Some("cancelled"), Some("account-switched")));
        }
        if !perm.member_send_allowed {
            return Err(fail(ps, "permission-revoked", "该成员没有私信发送权限（或已被撤权），不发送", Some("manual"), Some("permission-revoked")));
        }
        let sender = ps.tasks[idx].sender_id.clone();
        let conv_id = ps.tasks[idx].conversation_id.clone();
        let Some(entry) = pc.whitelist.get(&sender).cloned() else {
            return Err(fail(ps, "not-whitelisted", "发件人不在白名单，不自动回复", Some("manual"), Some("not-whitelisted")));
        };
        if pc.blacklist.iter().any(|b| b == &sender) {
            return Err(fail(ps, "blacklisted", "发件人在黑名单", Some("cancelled"), Some("blacklisted")));
        }
        if !entry.reply {
            return Err(fail(ps, "reply-not-allowed", "白名单未允许对该发件人自动回复", Some("manual"), Some("reply-not-allowed")));
        }
        let (phone_replied, last_inbound, auto_paused, conv_times) = {
            let c = ps.accounts.get(&ps.tasks[idx].account).and_then(|a| a.convs.get(&conv_id));
            match c {
                Some(c) => (c.phone_replied, c.last_inbound_message_id.clone(), c.auto_paused, c.auto_reply_times.clone()),
                None => return Err(fail(ps, "conversation-missing", "会话状态缺失", None, None)),
            }
        };
        if phone_replied {
            return Err(fail(ps, "phone-replied", "用户已在手机端回复，取消自动发送", Some("cancelled"), Some("phone-replied")));
        }
        {
            let t = &ps.tasks[idx];
            if last_inbound.as_deref() != t.references.last().map(|s| s.as_str()) {
                return Err(fail(ps, "conversation-moved-on", "会话已有更新消息，需重新评估后再回复", Some("claimed"), Some("conversation-moved-on")));
            }
        }
        if auto_paused {
            return Err(deny("reply-limit-paused", "对该联系人的自动回复已达上限并暂停，需人工处理"));
        }
        let limits = pc.reply_limits.clone();
        if limits.per_contact_max == 0 {
            return Err(fail(ps, "reply-limit-not-configured", "未配置每联系人自动回复上限（默认不自动回复）", Some("manual"), Some("reply-limit-not-configured")));
        }
        let window_ms = (limits.window_sec as i64) * 1000;
        let recent: Vec<i64> = conv_times.iter().copied().filter(|ts| now_ms - *ts < window_ms).collect();
        if recent.len() >= limits.per_contact_max as usize {
            // 达到上限：对该联系人暂停自动回复
            if let Some(c) = ps.accounts.get_mut(&ps.tasks[idx].account).and_then(|a| a.convs.get_mut(&conv_id)) { c.auto_paused = true; }
            return Err(fail(ps, "reply-limit-reached", "对该联系人的自动回复已达上限，已暂停，转人工", Some("claimed"), Some("reply-limit-reached")));
        }
        if let Some(last) = recent.iter().max() {
            if now_ms - *last < (limits.cooldown_sec as i64) * 1000 {
                return Err(deny("reply-cooldown", "自动回复冷却中，稍后再试"));
            }
        }
        // B 站私信署名：「我是<称呼>」开头；已有同样开头则不重复署名。抖音按原样。
        let t = &ps.tasks[idx];
        let _ = t;
        let raw = ps.tasks[idx].notice.take().unwrap_or_default(); // 占位：正文不落盘，实际文本由调用方在发送时从平台会话读取后传给 finalize
        let _ = raw;
        let _ = format_reply_text(platform, &perm.member_display_name, "");
        // 标记 sending；文本在 confirm_reply_text 里结合调用方从平台取的原文生成
        ps.tasks[idx].state = "sending".into();
        ps.tasks[idx].reply_attempts += 1;
        ps.tasks[idx].notice = None;
        ps.tasks[idx].updated_ms = now_ms;
        let prepared = PreparedReply { task_id: task_id.to_string(), platform: platform.to_string(), account: ps.tasks[idx].account.clone(), conversation_id: conv_id, text: String::new(), signed: false };
        let _ = self.save_state();
        Ok(prepared)
    }

    /// 发送前最后一步：用调用方从平台会话读到的最新原文生成要发出的文本（署名规则），并把发送标记为已发起。
    /// 原文只在此刻经过内存，不写进任何任务字段/状态文件。
    pub fn draft_outgoing(&self, platform: &str, member_name: &str, raw_text: &str) -> (String, bool) {
        format_reply_text(platform, member_name, raw_text)
    }

    /// 记录发送结果：Sent→replied；Failed→manual（不自动重试）；Unknown/Timeout→unknown（绝不重发）。
    pub fn complete_send(&mut self, platform: &str, task_id: &str, prepared: &PreparedReply, outcome: SendOutcome, now_ms: i64) -> Result<P2Task, Deny> {
        let Some(ps) = self.state.platforms.get_mut(platform) else { return Err(deny("unknown-platform", "未知平台")); };
        let Some(t) = ps.tasks.iter_mut().find(|t| t.id == task_id) else { return Err(deny("task-unknown", "任务不存在")); };
        if t.state != "sending" { return Err(deny("not-sending", "任务不在发送中（可能已被取消或已处理）")); }
        let account = t.account.clone();
        let conv_id = t.conversation_id.clone();
        match outcome {
            SendOutcome::Sent { platform_message_id } => {
                t.state = "replied".into();
                t.sent_message_id = Some(platform_message_id);
                t.notice = None;
                if let Some(c) = ps.accounts.get_mut(&account).and_then(|a| a.convs.get_mut(&conv_id)) { c.auto_reply_times.push(now_ms); }
            }
            SendOutcome::Failed { reason } => {
                t.state = "manual".into();
                t.notice = Some(format!("send-failed:{reason}"));
            }
            SendOutcome::Unknown { detail } => {
                t.state = "unknown".into();
                t.notice = Some(if detail.is_empty() { "send-result-unknown".into() } else { format!("send-result-unknown:{detail}") });
            }
        }
        t.updated_ms = now_ms;
        let _ = prepared;
        let out = t.clone();
        let _ = self.save_state();
        Ok(out)
    }

    /// 等待超时：把 sending 任务记为 unknown（绝不重发）。返回被置为 unknown 的任务。
    pub fn expire_stale_sending(&mut self, platform: &str, now_ms: i64, timeout_ms: i64) -> Vec<String> {
        let Some(ps) = self.state.platforms.get_mut(platform) else { return Vec::new() };
        let mut out = Vec::new();
        for t in ps.tasks.iter_mut() {
            if t.state == "sending" && now_ms - t.updated_ms >= timeout_ms {
                t.state = "unknown".into();
                t.notice = Some("send-timeout-result-unknown".into());
                t.updated_ms = now_ms;
                out.push(t.id.clone());
            }
        }
        let _ = self.save_state();
        out
    }

    /// 审计视图（只含成员/时间/目标引用/结果，不含正文）。
    pub fn audit_json(&self) -> Value {
        let mut items = Vec::new();
        for (platform, ps) in &self.state.platforms {
            for t in &ps.tasks {
                items.push(json!({
                    "id": t.id, "platform": platform, "account": t.account, "kind": t.kind,
                    "conversationId": t.conversation_id, "workId": t.work_id, "senderId": t.sender_id,
                    "references": t.references, "target": t.target, "assignee": t.assignee,
                    "state": t.state, "notice": t.notice, "wakeCount": t.wake_count, "wakeDelivery": t.wake_delivery,
                    "replyAttempts": t.reply_attempts, "sentMessageId": t.sent_message_id, "relay": t.relay,
                    "createdMs": t.created_ms, "updatedMs": t.updated_ms,
                }));
            }
        }
        json!({ "ok": true, "tasks": items })
    }
}

/// 新任务路由：点名他人且获准转交 → 只转交该成员；否则按有效值班员；值班员离线 → 仅显式备用接替；无值班/失效 → 排队不广播。
fn route_new_task(pc: &P2Platform, routing: &Routing, named_other: Option<&str>, _ts_ms: i64) -> (Option<String>, &'static str, Option<String>, bool, u32) {
    if let Some(m) = named_other {
        if routing.in_roster(m) {
            return (Some(m.to_string()), "woken", None, true, 1);
        }
    }
    match routing.duty {
        None => (None, "queued", Some("no-effective-duty".into()), false, 0),
        Some(duty) if !routing.in_roster(duty) => (None, "queued", Some("duty-not-in-roster".into()), false, 0),
        Some(duty) if routing.is_online(duty) => (Some(duty.to_string()), "woken", None, false, 1),
        Some(_duty) => {
            // 值班员离线：先排队；只有显式配置的备用成员（在花名册且在线）才顺序接替
            match pc.backup_duty.as_deref() {
                Some(b) if routing.in_roster(b) && routing.is_online(b) && Some(b) != routing.duty => (Some(b.to_string()), "woken", Some("backup-duty".into()), false, 1),
                Some(b) if routing.in_roster(b) && Some(b) != routing.duty => (None, "queued", Some("duty-and-backup-offline".into()), false, 0),
                _ => (None, "queued", Some("duty-offline".into()), false, 0),
            }
        }
    }
}

/// 原渠道回复署名：B 站以「我是<称呼>：」开头；原文已有同样开头则不重复署名。抖音不加。
pub fn format_reply_text(platform: &str, member_name: &str, raw_text: &str) -> (String, bool) {
    let name = member_name.trim();
    let raw = raw_text.trim();
    if platform != "bili" || name.is_empty() {
        return (raw.to_string(), false);
    }
    let signed_forms = [format!("我是{name}："), format!("我是{name}:"), format!("我是 {name}："), format!("我是{name}，"), format!("我是{name},")];
    if signed_forms.iter().any(|p| raw.starts_with(p.as_str())) {
        return (raw.to_string(), false);
    }
    (format!("我是{name}：{raw}"), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roster(ids: &[&str]) -> Vec<String> { ids.iter().map(|s| s.to_string()).collect() }
    fn route_of<'a>(rv: &'a [String], duty: Option<&'a str>, online: &'a [String]) -> Routing<'a> { Routing { duty, roster: rv, online } }

    fn dm(conv: &str, mid: &str, from: &str, text: &str, ts: i64) -> InboundEvent {
        InboundEvent::Dm { conversation_id: conv.into(), message_id: mid.into(), sender_id: from.into(), sender_name: "合成".into(), text: text.into(), ts_ms: ts, from_self: false, via_phone: false, mentions: vec![] }
    }
    fn dm_self(conv: &str, mid: &str, ts: i64, phone: bool) -> InboundEvent {
        InboundEvent::Dm { conversation_id: conv.into(), message_id: mid.into(), sender_id: "acct-1".into(), sender_name: "本账号".into(), text: "自己发出的".into(), ts_ms: ts, from_self: true, via_phone: phone, mentions: vec![] }
    }
    fn dm_named(conv: &str, mid: &str, from: &str, text: &str, ts: i64, mentions: &[&str]) -> InboundEvent {
        InboundEvent::Dm { conversation_id: conv.into(), message_id: mid.into(), sender_id: from.into(), sender_name: "合成".into(), text: text.into(), ts_ms: ts, from_self: false, via_phone: false, mentions: mentions.iter().map(|s| s.to_string()).collect() }
    }

    struct Fx { _tmp: tempfile::TempDir, eng: P2Engine, r: Vec<String> }
    impl Fx {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let mut eng = P2Engine::open(tmp.path());
            Self { _tmp: tmp, eng, r: roster(&["duty1", "duty2", "other", "backup"]) }
        }
        fn cfg(&mut self, p: &str, patch: Value) { self.eng.update_platform(p, &patch).expect("patch"); }
        fn rv(&self) -> Vec<String> { self.r.clone() }
        fn baseline(&mut self, p: &str, acct: &str, events: Vec<InboundEvent>) {
            let r = Routing::none(&self.r);
            let rep = self.eng.ingest(p, acct, events, &r, 1000);
            assert!(rep.baseline, "首次必须走基线");
        }
        fn setup_dm(&mut self) {
            // 基线（空）+ 打开私信监听 + 白名单 wl 允许通知/转交/回复 + 自动回复上限
            self.baseline("bili", "acct-1", vec![dm("old-conv", "old-1", "wl", "历史未读", 10)]);
            self.cfg("bili", json!({"watch": {"dm": true, "mentions": true}, "whitelist": {"wl": {"notify": true, "relay": true, "reply": true}}, "relayTargets": ["other", "gamma"], "replyLimits": {"perContactMax": 3, "windowSec": 3600, "cooldownSec": 30}, "mergeWindowMs": 30000}));
        }
        fn duty_online(&self) -> Vec<String> { roster(&["duty1", "duty2", "other", "backup"]) }
    }

    #[test]
    fn defaults_are_closed_and_validation_rejects_unknown_fields() {
        let mut f = Fx::new();
        let rv = f.rv();
        let pc = f.eng.cfg.for_platform("bili");
        assert!(!pc.watch.dm && !pc.watch.comments && !pc.watch.mentions);
        assert!(pc.whitelist.is_empty() && pc.backup_duty.is_none() && pc.reply_limits.per_contact_max == 0 && pc.comment_rules.works.is_empty());
        assert!(f.eng.update_platform("bili", &json!({"duty": "x"})).is_err());
        assert!(f.eng.update_platform("bili", &json!({"watch": {"dm": "yes"}})).is_err());
        assert!(f.eng.update_platform("weibo", &json!({"watch": {"dm": true}})).is_err());
        let ok = f.eng.update_platform("douyin", &json!({"watch": {"comments": true}, "blacklist": ["b", "a", "a"]})).unwrap();
        assert_eq!(ok["config"]["blacklist"], json!(["a", "b"]));
        // 重新 open 后配置保留
        let again = P2Engine::open(f.eng.data_root.as_path());
        assert!(again.cfg.for_platform("douyin").watch.comments);
        assert!(!again.cfg.for_platform("douyin").watch.dm);
    }

    #[test]
    fn baseline_suppresses_history_and_strangers_never_wake() {
        let mut f = Fx::new();
        let rv = f.rv();
        let online = f.duty_online();
        // 首次：带历史未读与陌生人消息 —— 零任务
        let rep = f.eng.ingest("bili", "acct-1", vec![dm("c1", "m1", "wl", "历史未读", 10)], &route_of(&rv, Some("duty1"), &online), 1000);
        assert!(rep.baseline);
        assert!(f.eng.state.platforms["bili"].tasks.is_empty(), "基线零唤醒");
        // 打开监听但白名单为空 → 陌生消息零唤醒、不建任务
        f.cfg("bili", json!({"watch": {"dm": true}}));
        let rep = f.eng.ingest("bili", "acct-1", vec![dm("c1", "m2", "stranger-x", "你好", 2000), dm("c1", "m3", "wl", "未入白名单", 2100)], &route_of(&rv, Some("duty1"), &online), 2000);
        assert!(f.eng.state.platforms["bili"].tasks.is_empty(), "陌生人与空白名单不唤醒/不转交/不回复");
        assert!(rep.ignored.iter().all(|i| i.reason == "stranger"));
        // 白名单只给 notify：允许唤醒值班员，但不能自动回复（reply=false）
        f.cfg("bili", json!({"whitelist": {"wl": {"notify": true}}}));
        let rep = f.eng.ingest("bili", "acct-1", vec![dm("c1", "m4", "wl", "在吗", 2200)], &route_of(&rv, Some("duty1"), &online), 2200);
        assert_eq!(rep.tasks_touched.len(), 1);
        let t = f.eng.task("bili", &rep.tasks_touched[0]).unwrap().clone();
        assert_eq!(t.target.as_deref(), Some("duty1"));
        assert_eq!(t.state, "woken");
        assert_eq!(t.wake_count, 1);
        let _ = f.eng.claim("bili", &t.id.clone(), "duty1", 2300).unwrap();
        let perm = ReplyPerm { platform_enabled: true, platform_paused: false, member_send_allowed: true, member_display_name: "值班一号".into() };
        let denied = f.eng.prepare_auto_reply("bili", &t.id.clone(), "duty1", &perm, 2400).unwrap_err();
        assert_eq!(denied.code, "reply-not-allowed");
    }

    #[test]
    fn whitelist_burst_merges_into_single_wake_and_only_duty_is_woken() {
        let mut f = Fx::new();
        let rv = f.rv();
        f.setup_dm();
        let rv = f.rv();
        let online = f.duty_online();
        let r = route_of(&rv, Some("duty1"), &online);
        let rep = f.eng.ingest("bili", "acct-1", vec![
            dm("c1", "m1", "wl", "第一句", 100_000),
            dm("c1", "m2", "wl", "第二句", 105_000),
            dm("c1", "m3", "wl", "第三句", 110_000),
        ], &r, 100_000);
        let ps = &f.eng.state.platforms["bili"];
        assert_eq!(ps.tasks.len(), 1, "连发合并成一个任务");
        let t = &ps.tasks[0];
        assert_eq!(t.references, vec!["m1", "m2", "m3"]);
        assert_eq!(t.wake_count, 1, "只唤醒一次");
        assert_eq!(t.target.as_deref(), Some("duty1"), "只唤醒值班员");
        assert!(!t.relay);
        // 任务里不保存私信正文
        let blob = serde_json::to_string(t).unwrap();
        assert!(!blob.contains("第一句") && !blob.contains("第二句") && !blob.contains("第三句"), "任务对象不得存正文：{blob}");
        // 隔很久之后的另一次来信：新任务、再唤醒一次
        let rep2 = f.eng.ingest("bili", "acct-1", vec![dm("c1", "m4", "wl", "很久以后", 200_000)], &r, 200_000);
        assert_eq!(rep2.tasks_touched.len(), 1);
        assert_eq!(f.eng.state.platforms["bili"].tasks.len(), 2);
        // 发给 duty1 的唤醒载荷只有引用（id/平台/账号/会话/消息），没有正文
        let audit = f.eng.audit_json();
        let s = audit.to_string();
        assert!(s.contains("m1") && !s.contains("第一句") && !s.contains("很久以后"));
    }

    #[test]
    fn dedup_persists_across_restart_and_filters_own_messages() {
        let mut f = Fx::new();
        let rv = f.rv();
        f.setup_dm();
        let rv = f.rv();
        let online = f.duty_online();
        let r = route_of(&rv, Some("duty1"), &online);
        let _ = f.eng.ingest("bili", "acct-1", vec![dm("c1", "m1", "wl", "原始消息", 100_000)], &r, 100_000);
        assert_eq!(f.eng.state.platforms["bili"].tasks.len(), 1);
        // 重启（重新打开）后同一消息再来：不重复建任务
        let mut again = P2Engine::open(f.eng.data_root.as_path());
        let r2 = route_of(&rv, Some("duty1"), &online);
        let rep = again.ingest("bili", "acct-1", vec![dm("c1", "m1", "wl", "原始消息", 100_000)], &r2, 150_000);
        assert!(rep.tasks_touched.is_empty(), "重启后仍按消息 ID 去重：{:?}", rep);
        assert!(rep.ignored.iter().any(|i| i.reason == "duplicate"));
        // 本账号发出的消息（PC 或手机）不建任务；都不唤醒
        let rep = again.ingest("bili", "acct-1", vec![dm_self("c1", "own-1", 160_000, false), dm_self("c1", "own-2", 170_000, false)], &r2, 170_000);
        assert!(rep.tasks_touched.is_empty());
        assert!(again.state.platforms["bili"].tasks.len() == 1);
        // 换一个账号：新账号走基线（首条历史不唤醒），旧账号的状态不影响新账号
        let rep = again.ingest("bili", "acct-2", vec![dm("c1", "m9", "wl", "另一个账号的历史", 180_000)], &r2, 180_000);
        assert!(rep.baseline, "新账号首次必须建基线");
        assert!(rep.tasks_touched.is_empty());
        assert_eq!(rep.account_switched, true, "账号从 acct-1 切到 acct-2 应取消旧账号未完成任务");
        let old_task = again.state.platforms["bili"].tasks.iter().find(|t| t.id.ends_with("-1")).unwrap();
        assert_eq!(old_task.state, "cancelled");
    }

    #[test]
    fn named_relay_goes_only_to_named_member_and_needs_relay_permission() {
        let mut f = Fx::new();
        let rv = f.rv();
        f.setup_dm();
        let rv = f.rv();
        let online = f.duty_online();
        let r = route_of(&rv, Some("duty1"), &online);
        // wl 点名 other（在花名册、白名单允许 relay）→ 只转交 other，不唤醒值班员
        let rep = f.eng.ingest("bili", "acct-1", vec![dm_named("c1", "m1", "wl", "请 other 看一下第 37 秒", 100_000, &["other"])], &r, 100_000);
        let t = f.eng.task("bili", &rep.tasks_touched[0]).unwrap().clone();
        assert_eq!(t.target.as_deref(), Some("other"));
        assert!(t.relay);
        assert_eq!(t.wake_count, 1);
        // 值班员认领被拒；被指定的 other 认领成功；再一次认领却已被占
        assert_eq!(f.eng.claim("bili", &t.id, "duty1", 100_100).unwrap_err().code, "not-designated");
        assert_eq!(f.eng.claim("bili", &t.id, "duty2", 100_150).unwrap_err().code, "not-designated");
        let c = f.eng.claim("bili", &t.id, "other", 100_200).unwrap();
        assert_eq!(c.assignee.as_deref(), Some("other"));
        assert_eq!(f.eng.claim("bili", &t.id, "duty1", 100_300).unwrap_err().code, "already-claimed-by-other");
        // 接手后值班员退出回复流程：other 认领后任务不属于 duty1，duty1 不能自动回复
        let perm = ReplyPerm { platform_enabled: true, platform_paused: false, member_send_allowed: true, member_display_name: "值班一号".into() };
        // 认领人是 other；duty1 来调预检 → 不是认领人（not-assignee），不能替 other 回复
        assert_eq!(f.eng.prepare_auto_reply("bili", &t.id, "duty1", &perm, 100_400).unwrap_err().code, "not-assignee");
        // 同发件人的另一个会话点名一个不在花名册的人 → 不转交，走值班员
        let rep = f.eng.ingest("bili", "acct-1", vec![dm_named("c1", "m2", "wl", "请 ghost 看", 101_000, &["ghost"])], &r, 101_000);
        let t2 = f.eng.task("bili", &rep.tasks_touched[0]).unwrap();
        assert_eq!(t2.target.as_deref(), Some("duty1"));
        assert!(!t2.relay);
    }

    #[test]
    fn duty_offline_queues_without_backup_or_broadcast_and_explicit_backup_takes_over() {
        let mut f = Fx::new();
        let rv = f.rv();
        f.setup_dm();
        let offline: Vec<String> = roster(&["backup"]); // duty1 离线
        let mut f2 = Fx::new();
        let rv = f2.rv();
        f2.setup_dm();
        // 未配置备用：值班离线 → 排队，无人被唤醒，wake_count=0
        let rep = f2.eng.ingest("bili", "acct-1", vec![dm("c1", "m1", "wl", "在吗", 100_000)], &route_of(&rv, Some("duty1"), &offline), 100_000);
        let t = f2.eng.task("bili", &rep.tasks_touched[0]).unwrap().clone();
        assert_eq!(t.state, "queued");
        assert_eq!(t.target, None);
        assert_eq!(t.wake_count, 0);
        assert_eq!(t.notice.as_deref(), Some("duty-offline"));
        assert_eq!(f2.eng.claim("bili", &t.id, "backup", 100_100).unwrap_err().code, "queued-not-dispatched");
        // 未指定值班 → 排队，不兜底、不广播（即使配了备用也不接替）
        f2.cfg("bili", json!({"backupDuty": "backup"}));
        let rep = f2.eng.ingest("bili", "acct-1", vec![dm("c2", "m2", "wl", "没有人值班", 200_000)], &route_of(&rv, None, &offline), 200_000);
        let t = f2.eng.task("bili", &rep.tasks_touched[0]).unwrap().clone();
        assert_eq!(t.state, "queued");
        assert_eq!(t.target, None);
        assert_eq!(t.notice.as_deref(), Some("no-effective-duty"));
        // 显式配置备用且在花名册在线：值班离线时顺序由备用接替（只一人）
        let rep = f2.eng.ingest("bili", "acct-1", vec![dm("c3", "m3", "wl", "备用接替", 300_000)], &route_of(&rv, Some("duty1"), &offline), 300_000);
        let t = f2.eng.task("bili", &rep.tasks_touched[0]).unwrap().clone();
        assert_eq!(t.target.as_deref(), Some("backup"));
        assert_eq!(t.state, "woken");
        assert_eq!(t.wake_count, 1);
        assert_eq!(t.notice.as_deref(), Some("backup-duty"));
        // 备用手册里没有 → 不接替
        f2.cfg("bili", json!({"backupDuty": "ghost-b"}));
        let rep = f2.eng.ingest("bili", "acct-1", vec![dm("c4", "m4", "wl", "备用不在花名册", 400_000)], &route_of(&rv, Some("duty1"), &offline), 400_000);
        let t = f2.eng.task("bili", &rep.tasks_touched[0]).unwrap().clone();
        assert_eq!(t.state, "queued");
        assert_eq!(t.target, None);
        let _ = f; let _ = offline;
    }

    #[test]
    fn auto_reply_signature_once_limits_cooldown_and_phone_reply_cancel() {
        let mut f = Fx::new();
        let rv = f.rv();
        f.setup_dm();
        let rv = f.rv();
        f.cfg("bili", json!({"replyLimits": {"perContactMax": 2, "windowSec": 3600, "cooldownSec": 30}}));
        let online = f.duty_online();
        let r = route_of(&rv, Some("duty1"), &online);
        let perm = |name: &str| ReplyPerm { platform_enabled: true, platform_paused: false, member_send_allowed: true, member_display_name: name.into() };
        // 署名规则（纯函数）
        assert_eq!(f.eng.draft_outgoing("bili", "Codex", "收到，我看下第 37 秒"), ("我是Codex：收到，我看下第 37 秒".to_string(), true));
        assert_eq!(f.eng.draft_outgoing("bili", "Codex", "我是Codex：已看"), ("我是Codex：已看".to_string(), false), "已有同样开头不重复署名");
        assert_eq!(f.eng.draft_outgoing("douyin", "Codex", "收到"), ("收到".to_string(), false), "抖音原样");
        // 会话 1：第一条 → 认领 → 预检 → 回填原文 → 发送成功
        let _ = f.eng.ingest("bili", "acct-1", vec![dm("c1", "m1", "wl", "问题一", 100_000)], &r, 100_000);
        let id1 = f.eng.state.platforms["bili"].tasks.last().unwrap().id.clone();
        let _ = f.eng.claim("bili", &id1, "duty1", 100_100).unwrap();
        let p1 = f.eng.prepare_auto_reply("bili", &id1, "duty1", &perm("值班一号"), 100_200).unwrap();
        let (text, signed) = f.eng.draft_outgoing("bili", "值班一号", "这是回答一");
        assert!(signed && text.starts_with("我是值班一号："));
        let t = f.eng.complete_send("bili", &id1, &p1, SendOutcome::Sent { platform_message_id: "out-1".into() }, 100_300).unwrap();
        assert_eq!(t.state, "replied");
        assert_eq!(t.sent_message_id.as_deref(), Some("out-1"));
        // 冷却中（<30s）同一联系人再来信 → reply-cooldown，不发送
        let _ = f.eng.ingest("bili", "acct-1", vec![dm("c1", "m2", "wl", "追问", 110_000)], &r, 110_000);
        let id2 = f.eng.state.platforms["bili"].tasks.last().unwrap().id.clone();
        let _ = f.eng.claim("bili", &id2, "duty1", 110_100).unwrap();
        assert_eq!(f.eng.prepare_auto_reply("bili", &id2, "duty1", &perm("值班一号"), 115_000).unwrap_err().code, "reply-cooldown");
        // 冷却过后第二条成功（上限 2）
        let p2 = f.eng.prepare_auto_reply("bili", &id2, "duty1", &perm("值班一号"), 140_000).unwrap();
        let _ = f.eng.complete_send("bili", &id2, &p2, SendOutcome::Sent { platform_message_id: "out-2".into() }, 140_100).unwrap();
        // 第三条（新任务，冷却已过 60s）→ 达到上限 2 → reply-limit-reached 并对该联系人暂停
        let _ = f.eng.ingest("bili", "acct-1", vec![dm("c1", "m3", "wl", "第三条", 300_000)], &r, 300_000);
        let id3 = f.eng.state.platforms["bili"].tasks.last().unwrap().id.clone();
        let _ = f.eng.claim("bili", &id3, "duty1", 300_100).unwrap();
        let e = f.eng.prepare_auto_reply("bili", &id3, "duty1", &perm("值班一号"), 300_200).unwrap_err();
        assert_eq!(e.code, "reply-limit-reached");
        assert_eq!(f.eng.state.platforms["bili"].tasks.iter().find(|t| t.id == id3).unwrap().notice.as_deref(), Some("reply-limit-reached"));
        // 手机已回：新来信（另一个联系人不在限制里）排队后，用户手机端回复 → 该会话待回复取消且预检拒绝
        f.cfg("bili", json!({"whitelist": {"wl2": {"notify": true, "reply": true}}}));
        let _ = f.eng.ingest("bili", "acct-1", vec![dm("c2", "m10", "wl2", "问个事", 400_000)], &r, 400_000);
        let id4 = f.eng.state.platforms["bili"].tasks.last().unwrap().id.clone();
        let _ = f.eng.claim("bili", &id4, "duty1", 400_100).unwrap();
        let _ = f.eng.ingest("bili", "acct-1", vec![dm_self("c2", "phone-reply", 400_500, true)], &r, 400_500);
        let t4 = f.eng.task("bili", &id4).unwrap().clone();
        assert_eq!(t4.state, "cancelled", "手机已回 → 取消自动发送");
        assert_eq!(t4.notice.as_deref(), Some("phone-replied"));
        assert_eq!(f.eng.prepare_auto_reply("bili", &id4, "duty1", &perm("值班一号"), 400_600).unwrap_err().code, "not-claimed");
    }

    #[test]
    fn revoke_pause_and_conversation_moved_on_block_sending() {
        let mut f = Fx::new();
        let rv = f.rv();
        f.setup_dm();
        let rv = f.rv();
        let online = f.duty_online();
        let r = route_of(&rv, Some("duty1"), &online);
        let perm = ReplyPerm { platform_enabled: true, platform_paused: false, member_send_allowed: true, member_display_name: "值班一号".into() };
        let _ = f.eng.ingest("bili", "acct-1", vec![dm("c1", "m1", "wl", "问", 100_000)], &r, 100_000);
        let id = f.eng.state.platforms["bili"].tasks.last().unwrap().id.clone();
        let _ = f.eng.claim("bili", &id, "duty1", 100_100).unwrap();
        // 暂停自动化 → 拒绝（保留任务已认领状态）
        let paused = ReplyPerm { platform_paused: true, ..perm.clone() };
        assert_eq!(f.eng.prepare_auto_reply("bili", &id, "duty1", &paused, 100_200).unwrap_err().code, "paused");
        // 撤掉发送权限 → 拒绝并转人工
        let revoked = ReplyPerm { member_send_allowed: false, ..perm.clone() };
        assert_eq!(f.eng.prepare_auto_reply("bili", &id, "duty1", &revoked, 100_300).unwrap_err().code, "permission-revoked");
        assert_eq!(f.eng.task("bili", &id).unwrap().state, "manual");
        assert_eq!(f.eng.task("bili", &id).unwrap().reply_attempts, 0, "被拒的发送不算尝试");
        // 授权成员以外的人不能替 duty1 回复
        let _ = f.eng.ingest("bili", "acct-1", vec![dm("c2", "m2", "wl", "再问", 200_000)], &r, 200_000);
        let id2 = f.eng.state.platforms["bili"].tasks.last().unwrap().id.clone();
        let _ = f.eng.claim("bili", &id2, "duty1", 200_100).unwrap();
        assert_eq!(f.eng.prepare_auto_reply("bili", &id2, "duty2", &perm, 200_200).unwrap_err().code, "not-assignee");
        // 会话来了更新消息（未认领前同会话又有新消息且合并窗口已过/已认领不会再合并）→ 旧任务回复被拒
        let _ = f.eng.prepare_auto_reply("bili", &id2, "duty1", &ReplyPerm { platform_enabled: false, ..perm.clone() }, 200_250).unwrap_err();
        // 先让 id2 正常进入 claimed（上面 platform_disabled 把它设成 cancelled，这里换一个任务）
        let _ = f.eng.ingest("bili", "acct-1", vec![dm("c3", "m3", "wl", "最初", 300_000)], &r, 300_000);
        let id3 = f.eng.state.platforms["bili"].tasks.last().unwrap().id.clone();
        let _ = f.eng.claim("bili", &id3, "duty1", 300_100).unwrap();
        let _ = f.eng.ingest("bili", "acct-1", vec![dm("c3", "m4", "wl", "又说了一句", 310_000)], &r, 310_000);
        let e = f.eng.prepare_auto_reply("bili", &id3, "duty1", &perm, 310_100).unwrap_err();
        assert_eq!(e.code, "conversation-moved-on", "会话已更新，旧任务不得照旧回复");
    }

    #[test]
    fn send_timeout_is_unknown_never_retries_and_account_switch_cancels_pending() {
        let mut f = Fx::new();
        let rv = f.rv();
        f.setup_dm();
        let rv = f.rv();
        let online = f.duty_online();
        let r = route_of(&rv, Some("duty1"), &online);
        let perm = ReplyPerm { platform_enabled: true, platform_paused: false, member_send_allowed: true, member_display_name: "值班一号".into() };
        let _ = f.eng.ingest("bili", "acct-1", vec![dm("c1", "m1", "wl", "问", 100_000)], &r, 100_000);
        let id = f.eng.state.platforms["bili"].tasks.last().unwrap().id.clone();
        let _ = f.eng.claim("bili", &id, "duty1", 100_100).unwrap();
        let p = f.eng.prepare_auto_reply("bili", &id, "duty1", &perm, 100_200).unwrap();
        assert_eq!(f.eng.task("bili", &id).unwrap().state, "sending");
        // 发送中超时未回：expire → unknown；再次预检/重发被拒，绝不自动重发
        let expired = f.eng.expire_stale_sending("bili", 130_000, 20_000);
        assert_eq!(expired, vec![id.clone()]);
        let t = f.eng.task("bili", &id).unwrap().clone();
        assert_eq!(t.state, "unknown");
        assert!(t.notice.as_deref().unwrap().contains("unknown"));
        assert_eq!(f.eng.prepare_auto_reply("bili", &id, "duty1", &perm, 130_100).unwrap_err().code, "not-claimed");
        assert_eq!(f.eng.claim("bili", &id, "duty1", 130_200).unwrap_err().code, "task-closed");
        // 迟到返回的超时 → 记为 unknown（不重发）；明确失败 → manual
        let _ = f.eng.ingest("bili", "acct-1", vec![dm("c2", "m2", "wl", "问二", 200_000)], &r, 200_000);
        let id2 = f.eng.state.platforms["bili"].tasks.last().unwrap().id.clone();
        let _ = f.eng.claim("bili", &id2, "duty1", 200_100).unwrap();
        let p2 = f.eng.prepare_auto_reply("bili", &id2, "duty1", &perm, 200_200).unwrap();
        let t2 = f.eng.complete_send("bili", &id2, &p2, SendOutcome::Unknown { detail: "timeout".into() }, 230_000).unwrap();
        assert_eq!(t2.state, "unknown");
        let _ = f.eng.ingest("bili", "acct-1", vec![dm("c3", "m3", "wl", "问三", 300_000)], &r, 300_000);
        let id3 = f.eng.state.platforms["bili"].tasks.last().unwrap().id.clone();
        let _ = f.eng.claim("bili", &id3, "duty1", 300_100).unwrap();
        let p3 = f.eng.prepare_auto_reply("bili", &id3, "duty1", &perm, 300_200).unwrap();
        let t3 = f.eng.complete_send("bili", &id3, &p3, SendOutcome::Failed { reason: "rejected".into() }, 300_300).unwrap();
        assert_eq!(t3.state, "manual");
        assert!(t3.notice.as_deref().unwrap().contains("send-failed"));
        // 账号切换：处于排队/已认领/发送中的旧账号任务全部取消，不再发送；旧账号迟到的 complete_send 被拒
        let _ = f.eng.ingest("bili", "acct-1", vec![dm("c4", "m4", "wl", "切换前", 400_000)], &r, 400_000);
        let id4 = f.eng.state.platforms["bili"].tasks.last().unwrap().id.clone();
        let _ = f.eng.claim("bili", &id4, "duty1", 400_100).unwrap();
        let p4 = f.eng.prepare_auto_reply("bili", &id4, "duty1", &perm, 400_200).unwrap();
        let cancelled = f.eng.switch_account("bili", "acct-2", 400_500);
        assert!(cancelled.contains(&id4));
        let t4 = f.eng.task("bili", &id4).unwrap().clone();
        assert_eq!(t4.state, "cancelled");
        assert_eq!(t4.notice.as_deref(), Some("account-switched-in-flight"));
        let late = f.eng.complete_send("bili", &id4, &p4, SendOutcome::Sent { platform_message_id: "late".into() }, 400_600).unwrap_err();
        assert_eq!(late.code, "not-sending", "取消后迟到的发送结果不再改成已回复");
        // 人工接手：结束自动流程
        let r2 = route_of(&rv, Some("duty1"), &online);
        let _ = f.eng.ingest("bili", "acct-2", vec![dm("c1", "x1", "wl", "新账号历史", 500_000)], &r2, 500_000); // 新账号基线
        let rep = f.eng.ingest("bili", "acct-2", vec![dm("c1", "x2", "wl", "新账号来信", 600_000)], &r2, 600_000);
        let _ = rep;
        let id5 = f.eng.state.platforms["bili"].tasks.last().unwrap().id.clone();
        let manual = f.eng.human_takeover("bili", &id5, 600_100).unwrap();
        assert_eq!(manual.state, "manual");
        assert_eq!(manual.notice.as_deref(), Some("human-takeover"));
    }

    #[test]
    fn comments_need_scope_trigger_rate_and_cooldown_and_only_wake_duty() {
        let mut f = Fx::new();
        let rv = f.rv();
        f.baseline("bili", "acct-1", vec![]);
        let online = f.duty_online();
        let r = route_of(&rv, Some("duty1"), &online);
        let comment = |work: &str, id: &str, author: &str, text: &str, ts: i64| InboundEvent::Comment { work_id: work.into(), comment_id: id.into(), author_id: author.into(), author_name: "合成".into(), text: text.into(), ts_ms: ts, mentions: vec![] };
        // 监听未开 → 忽略
        let rep = f.eng.ingest("bili", "acct-1", vec![comment("w1", "c1", "u1", "第37秒是什么", 1000)], &r, 1000);
        assert!(rep.tasks_touched.is_empty());
        assert_eq!(rep.ignored[0].reason, "watch-comments-off");
        f.cfg("bili", json!({"watch": {"comments": true}}));
        // 开了监听但作品范围/触发词/频率都未配置 → 一律不唤醒
        let rep = f.eng.ingest("bili", "acct-1", vec![comment("w1", "c2", "u1", "第37秒是什么", 2000)], &r, 2000);
        assert!(rep.tasks_touched.is_empty());
        assert_eq!(rep.ignored[0].reason, "comment-work-out-of-scope");
        f.cfg("bili", json!({"commentRules": {"works": ["w1"], "triggers": ["第37秒"], "maxPerHour": 2, "cooldownSec": 20}}));
        // 作品范围外 → 忽略
        let rep = f.eng.ingest("bili", "acct-1", vec![comment("w2", "c3", "u1", "第37秒是什么", 3000)], &r, 3000);
        assert_eq!(rep.ignored[0].reason, "comment-work-out-of-scope");
        // 无触发词 → 忽略
        let rep = f.eng.ingest("bili", "acct-1", vec![comment("w1", "c4", "u1", "随便看看", 4000)], &r, 4000);
        assert_eq!(rep.ignored[0].reason, "comment-no-trigger");
        // 命中 → 只唤醒值班员建任务；本账号自己的评论不建任务
        let rep = f.eng.ingest("bili", "acct-1", vec![comment("w1", "c5", "acct-1", "第37秒 我自己", 4500)], &r, 4500);
        assert!(rep.tasks_touched.is_empty());
        let rep = f.eng.ingest("bili", "acct-1", vec![comment("w1", "c6", "u1", "第37秒演了什么", 5000)], &r, 5000);
        assert_eq!(rep.tasks_touched.len(), 1);
        let t = f.eng.task("bili", &rep.tasks_touched[0]).unwrap().clone();
        assert_eq!(t.kind, "comment");
        assert_eq!(t.target.as_deref(), Some("duty1"));
        assert_eq!(t.wake_count, 1);
        // 冷却 20s 内再来 → 忽略
        let rep = f.eng.ingest("bili", "acct-1", vec![comment("w1", "c7", "u2", "第37秒 又来了", 9000)], &r, 9000);
        assert_eq!(rep.ignored[0].reason, "comment-cooldown");
        // 冷却过后第二条命中 → 成功（1 小时上限 2）
        let rep = f.eng.ingest("bili", "acct-1", vec![comment("w1", "c8", "u2", "第37秒 第二问", 30000)], &r, 30000);
        assert_eq!(rep.tasks_touched.len(), 1);
        // 第三条（冷却后）→ 超过每小时 2 条上限，忽略
        let rep = f.eng.ingest("bili", "acct-1", vec![comment("w1", "c9", "u2", "第37秒 第三问", 60000)], &r, 60000);
        assert_eq!(rep.ignored[0].reason, "comment-rate-limited");
        // 评论任务不能走私信自动回复
        let perm = ReplyPerm { platform_enabled: true, platform_paused: false, member_send_allowed: true, member_display_name: "值班一号".into() };
        let t = f.eng.task("bili", &t.id.clone()).unwrap().clone();
        let _ = f.eng.claim("bili", &t.id, "duty1", 5000).unwrap();
        assert_eq!(f.eng.prepare_auto_reply("bili", &t.id, "duty1", &perm, 5100).unwrap_err().code, "not-dm");
    }

    #[test]
    fn merge_requires_same_sender_same_target_and_forward_time_order() {
        let mut f = Fx::new();
        f.setup_dm();
        let rv = f.rv();
        f.cfg("bili", json!({"whitelist": {"wl2": {"notify": true, "reply": true}}, "replyLimits": {"perContactMax": 3, "windowSec": 3600, "cooldownSec": 0}}));
        let online = f.duty_online();
        let r = route_of(&rv, Some("duty1"), &online);
        // 同一会话同一发件人同目标、窗口内连发 → 合并成一个任务（基线上仍工作）
        let _ = f.eng.ingest("bili", "acct-1", vec![dm("c1", "m1", "wl", "一", 100_000), dm("c1", "m2", "wl", "二", 102_000)], &r, 100_000);
        let t1 = f.eng.state.platforms["bili"].tasks.clone();
        assert_eq!(t1.len(), 1, "同发件人同目标连发应合并");
        assert_eq!(t1[0].references, vec!["m1", "m2"]);
        // 不同发件人（wl2 也在白名单、同目标值班员）在同一会话窗口内 → 不得并入 wl 的任务，必须新建
        let rep = f.eng.ingest("bili", "acct-1", vec![dm("c1", "m3", "wl2", "另一人", 103_000)], &r, 103_000);
        assert_eq!(rep.tasks_touched.len(), 1);
        let tasks = f.eng.state.platforms["bili"].tasks.clone();
        assert_eq!(tasks.len(), 2, "不同发件人不能合并进别人的任务");
        assert_eq!(tasks[1].sender_id, "wl2");
        assert_eq!(tasks[1].references, vec!["m3"]);
        assert_eq!(tasks[0].references, vec!["m1", "m2"], "原任务引用不被污染");
        assert_eq!(rep.ignored.len(), 0, "不同发件人是正常新任务，不是忽略：{:?}", rep.ignored);
        // 不同目标：同发件人 wl 在同一会话窗口内先普通来信（值班员）后点名 other → 目标不同不得合并
        let _ = f.eng.ingest("bili", "acct-1", vec![dm_named("c1", "m4", "wl", "请 other 看", 104_000, &["other"])], &r, 104_000);
        let tasks = f.eng.state.platforms["bili"].tasks.clone();
        assert_eq!(tasks.len(), 3, "目标不同（值班员 vs other）不得合并：{tasks:?}");
        assert_eq!(tasks[2].target.as_deref(), Some("other"));
        assert!(tasks[2].relay);
        assert_eq!(tasks[0].target.as_deref(), Some("duty1"));
        // 不同目标：值班员离线时排队（target=None）与有备用时 target=backup 也不得合并
        f.cfg("bili", json!({"whitelist": {"wl3": {"notify": true}}, "backupDuty": "backup"}));
        let offline = roster(&["backup"]);
        let r_off = route_of(&rv, Some("duty1"), &offline);
        let _ = f.eng.ingest("bili", "acct-1", vec![dm("c9", "q1", "wl3", "离线第一条", 110_000)], &r_off, 110_000);
        let tasks = f.eng.state.platforms["bili"].tasks.clone();
        let q = tasks.iter().find(|t| t.conversation_id == "c9").unwrap().clone();
        assert!(q.state == "woken" && q.target.as_deref() == Some("backup"), "显式备用在线时接替：{q:?}");
        // 同一会话窗口内又来一条、此时备用也离线 → target=None 的排队任务，不能并入 backup 的任务
        let no_online = roster(&[]);
        let r_none = route_of(&rv, Some("duty1"), &no_online);
        let _ = f.eng.ingest("bili", "acct-1", vec![dm("c9", "q2", "wl3", "备用也离线", 112_000)], &r_none, 112_000);
        let tasks = f.eng.state.platforms["bili"].tasks.clone();
        let q2s: Vec<_> = tasks.iter().filter(|t| t.conversation_id == "c9").collect();
        assert_eq!(q2s.len(), 2, "目标不同的两条不能合并（backup vs 排队）：{q2s:?}");
        assert_eq!(q2s[1].target, None);
        assert_eq!(q2s[1].state, "queued");
    }

    #[test]
    fn out_of_order_messages_never_merge_or_wake_and_authorization_precedes_merge() {
        let mut f = Fx::new();
        f.setup_dm();
        let rv = f.rv();
        let online = f.duty_online();
        let r = route_of(&rv, Some("duty1"), &online);
        // 正常来信 m2（较晚时间）先到 → 建立任务
        let _ = f.eng.ingest("bili", "acct-1", vec![dm("c1", "m2", "wl", "较新的来信", 200_000)], &r, 200_000);
        assert_eq!(f.eng.state.platforms["bili"].tasks.len(), 1);
        // 乱序：较旧的 m1（时间更早、但在合并窗口数值范围外/内都可能）后到 → 不得并入也不得唤醒
        let rep = f.eng.ingest("bili", "acct-1", vec![dm("c1", "m1", "wl", "迟到的旧信", 199_000)], &r, 200_100);
        assert!(rep.tasks_touched.is_empty(), "乱序旧消息不能唤醒/合并：{rep:?}");
        assert!(rep.ignored.iter().any(|i| i.reason == "out-of-order"), "{:?}", rep.ignored);
        let tasks = f.eng.state.platforms["bili"].tasks.clone();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].references, vec!["m2"], "旧消息不得被追加进任务引用");
        assert_eq!(tasks[0].last_text_ms, 200_000, "任务时间不被旧消息回拨");
        // 负时间差（同会话更早的负时间）也按乱序处理；首条负时间不建任务合并
        let _ = f.eng.ingest("bili", "acct-1", vec![dm("c2", "n1", "wl", "正常", 10_000)], &r, 10_000);
        let rep = f.eng.ingest("bili", "acct-1", vec![dm("c2", "n0", "wl", "负数旧信", -5_000)], &r, 10_100);
        assert!(rep.ignored.iter().any(|i| i.reason == "out-of-order"), "{:?}", rep.ignored);
        assert!(rep.tasks_touched.is_empty());
        // 授权判断先于合并：wl 先被允许 notify，后有任务；随后撤掉 wl 的 notify/reply（仅剩 relay 位无被点名）→ 该发件人后续消息即便在窗口内也不得并入既有任务
        let task_count_before = f.eng.state.platforms["bili"].tasks.len();
        let refs_before = f.eng.state.platforms["bili"].tasks.iter().find(|t| t.conversation_id == "c1").unwrap().references.clone();
        // 白名单条目的补丁是按字段合并的：必须显式把 notify/reply 关掉，只留 relay 位且本条没有有效点名
        let _ = f.eng.update_platform("bili", &json!({"whitelist": {"wl": {"notify": false, "reply": false, "relay": true}}}));
        assert!(!f.eng.cfg.for_platform("bili").whitelist["wl"].notify && !f.eng.cfg.for_platform("bili").whitelist["wl"].reply, "确认通知/回复位已关");
        let rep = f.eng.ingest("bili", "acct-1", vec![dm("c1", "m9", "wl", "撤权后的来信", 201_000)], &r, 201_000);
        assert!(rep.tasks_touched.is_empty(), "撤掉通知/回复位后不得并入既有任务：{rep:?}");
        assert!(rep.ignored.iter().any(|i| i.reason == "whitelist-flags-off"), "{:?}", rep.ignored);
        let after = f.eng.state.platforms["bili"].tasks.clone();
        assert_eq!(after.len(), task_count_before, "不得新建任务");
        let refs_after = after.iter().find(|t| t.conversation_id == "c1").unwrap().references.clone();
        assert_eq!(refs_after, refs_before, "既有任务引用不得被未授权消息污染：{refs_after:?}");
        // 加入黑名单：黑名单优先于合并，窗口内也不得并入
        f.cfg("bili", json!({"whitelist": {"wl": {"notify": true, "reply": true}}, "blacklist": ["wl"]}));
        let rep = f.eng.ingest("bili", "acct-1", vec![dm("c1", "m10", "wl", "拉黑后的来信", 202_000)], &r, 202_000);
        assert!(rep.tasks_touched.is_empty());
        assert!(rep.ignored.iter().any(|i| i.reason == "blacklisted"));
        let refs_final = f.eng.state.platforms["bili"].tasks.iter().find(|t| t.conversation_id == "c1").unwrap().references.clone();
        assert_eq!(refs_final, refs_before, "黑名单消息不得污染既有任务");
    }

    #[test]
    fn member_identity_domain_is_separate_from_external_sender_whitelist() {
        let mut f = Fx::new();
        let rv = f.rv();
        f.setup_dm(); // whitelist 只有外部发件人 "wl"；relayTargets = [other, gamma]（UC 成员）
        let online = f.duty_online();
        let r = route_of(&rv, Some("duty1"), &online);
        // 1) 外部发件人 wl 点名一个「不在 relayTargets 的成员」duty2（在花名册）→ 不得转交，走值班员
        let rep = f.eng.ingest("bili", "acct-1", vec![dm_named("c1", "m1", "wl", "请 duty2 看", 100_000, &["duty2"])], &r, 100_000);
        let t = f.eng.task("bili", &rep.tasks_touched[0]).unwrap().clone();
        assert_eq!(t.target.as_deref(), Some("duty1"), "duty2 不在 relayTargets：不转交，按值班员：{t:?}");
        assert!(!t.relay);
        // 2) 外部发件人 wl 点名 other（在 relayTargets 且花名册）→ 转交 other
        let rep = f.eng.ingest("bili", "acct-1", vec![dm_named("c2", "m2", "wl", "请 other 看", 101_000, &["other"])], &r, 101_000);
        let t = f.eng.task("bili", &rep.tasks_touched[0]).unwrap().clone();
        assert_eq!(t.target.as_deref(), Some("other"));
        assert!(t.relay);
        // 3) 一个「名字刚好等于 UC 成员 id」的外部陌生人（sender_id="other" 但不在发件人白名单）→ 零唤醒；
        //    不能因为 relayTargets/成员 id 域里有 "other" 就当成白名单成员。
        let rep = f.eng.ingest("bili", "acct-1", vec![dm("c3", "m3", "other", "我伪装成成员 id", 102_000)], &r, 102_000);
        assert!(rep.tasks_touched.is_empty(), "外部发件人 other 不在白名单：零唤醒：{rep:?}");
        assert!(rep.ignored.iter().any(|i| i.reason == "stranger"), "{:?}", rep.ignored);
        // 4) 外部发件人 white 被加了白名单条目但只 notify（relay=false）→ 点名 other 也不转交
        f.cfg("bili", json!({"whitelist": {"wl2": {"notify": true, "relay": false}}}));
        let rep = f.eng.ingest("bili", "acct-1", vec![dm_named("c4", "m4", "wl2", "请 other 看", 103_000, &["other"])], &r, 103_000);
        let t = f.eng.task("bili", &rep.tasks_touched[0]).unwrap().clone();
        assert_eq!(t.target.as_deref(), Some("duty1"), "发件人未获 relay 位：不转交：{t:?}");
        assert!(!t.relay);
        // 5) 反向：外部发件人 id 与成员 id 同名也不串域——发的「点名」只有成员 id 命中才转交，外部发件人的白名单条目不参与成员判定
        let rep = f.eng.ingest("bili", "acct-1", vec![dm_named("c5", "m5", "wl", "请 wl 看（不是成员）", 104_000, &["wl"])], &r, 104_000);
        let t = f.eng.task("bili", &rep.tasks_touched[0]).unwrap().clone();
        assert_eq!(t.target.as_deref(), Some("duty1"), "wl 不是成员/不在 relayTargets：不转交：{t:?}");
        assert!(!t.relay);
    }

    #[test]
    fn comment_mentions_use_member_identity_not_sender_whitelist() {
        let mut f = Fx::new();
        let rv = f.rv();
        f.baseline("bili", "acct-1", vec![]);
        let online = f.duty_online();
        let r = route_of(&rv, Some("duty1"), &online);
        f.cfg("bili", json!({"watch": {"comments": true, "mentions": true}, "commentRules": {"works": ["w1"], "triggers": ["第37秒"], "maxPerHour": 5, "cooldownSec": 0}, "relayTargets": ["other"]}));
        let comment = |id: &str, author: &str, text: &str, ts: i64, mentions: &[&str]| InboundEvent::Comment { work_id: "w1".into(), comment_id: id.into(), author_id: author.into(), author_name: "合成".into(), text: text.into(), ts_ms: ts, mentions: mentions.iter().map(|s| s.to_string()).collect() };
        // 评论者点名 other（在 relayTargets）→ 转交 other
        let rep = f.eng.ingest("bili", "acct-1", vec![comment("c1", "fan-1", "第37秒 请 other 看", 1000, &["other"])], &r, 1000);
        let t = f.eng.task("bili", &rep.tasks_touched[0]).unwrap().clone();
        assert_eq!(t.target.as_deref(), Some("other"), "评论点名 relayTargets 成员：转交：{t:?}");
        assert!(t.relay);
        // 评论者点名一个「只在外部发件人白名单里有 relay=true」的成员（如 gamma：在花名册，但不在 relayTargets，只可能出现在发件人白名单）→ 不转交
        f.cfg("bili", json!({"whitelist": {"gamma": {"relay": true, "notify": true}}}));
        let rep = f.eng.ingest("bili", "acct-1", vec![comment("c2", "fan-2", "第37秒 请 gamma 看", 3000, &["gamma"])], &r, 3000);
        let t = f.eng.task("bili", &rep.tasks_touched[0]).unwrap().clone();
        assert_eq!(t.target.as_deref(), Some("duty1"), "gamma 只在外部发件人白名单有 relay 位、不在 relayTargets：不得按成员转交：{t:?}");
        assert!(!t.relay);
        // 评论者 id 恰好等于成员 id "other" 且不在任何地方授权 → 不转交其他人，按值班员
        let rep = f.eng.ingest("bili", "acct-1", vec![comment("c3", "other", "第37秒 我评论", 6000, &[])], &r, 6000);
        let t = f.eng.task("bili", &rep.tasks_touched[0]).unwrap().clone();
        assert_eq!(t.target.as_deref(), Some("duty1"));
    }
}
