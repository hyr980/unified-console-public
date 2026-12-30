//! 授权裁决状态机（与 P0 原型同源，接入持久化配置）。
//!
//! 判决取交集：已认证成员 × 平台 × 实例 × 权限点 × 页面分区 × 当前任务(租约/epoch/批准)。
//!   - 成员身份由调用方（MCP 进程的 CONSOLE_AGENT_ID / 桌面端已认证的管理员）给出，**不接受参数自报**；
//!   - 策略来自 `config.json`（默认 deny；`ask` 需一次性批准；`allow` 直接放行）；
//!   - 每实例同一时刻只有一个页面操作者（无 / 人工 / 某成员 AI）；
//!   - 撤权、接管、归还、切账号 → 租约版本或所有者变化，旧版本命令一律失效；
//!   - 导航/页面变化 → epoch 递增，旧坐标/旧快照/旧批准全部失效。

use crate::config::{MediaConfig, Policy};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Bili,
    Douyin,
}

impl Platform {
    pub fn parse(s: &str) -> Option<Platform> {
        match s {
            "bili" => Some(Platform::Bili),
            "douyin" => Some(Platform::Douyin),
            _ => None,
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Platform::Bili => "bili",
            Platform::Douyin => "douyin",
        }
    }
}

/// 依据用户意图把操作映射到权限点。P1 只实现只读业务 + 受限页面操作。
pub fn required_point(action: &str) -> Option<&'static str> {
    // P4 扩展查询（p4:search / p4:recommend_feed / p4:danmaku …）与主业务操作按名字映射。
    if action.starts_with("p4:") { return Some("public_browse"); }
    match action {
        // 业务只读（网页会话内）
        "account_identity" | "video_detail" | "comments_list" | "current_subtitles" | "media_ops_query"
        | "user_videos" | "comments_replies" | "danmaku" | "messages_list" | "group_list" | "search" => Some("public_browse"),
        // 页面观察类（不改变页面；video_storyboard 采样后自动恢复原播放位置与播放态）
        "snapshot" | "screenshot" | "current_frame" | "current_audio_text" | "video_clip" | "video_storyboard" | "video_watch" | "scroll" | "hover" | "wait" => Some("page_control"),
        // 页面上会产生副作用或输入的（受限浏览器控制；发送/发布/删除/消费另按各自权限点）
        "click" | "type" | "press" | "drag" | "navigate" | "upload" | "video_seek" | "interact_like" | "interact_coin" | "interact_favorite" | "interact_share" => Some("interact"),
        // 受控写操作：必须由更高权限点单独放行（通用点击不能绕过）
        "assigned_tasks" | "dm_read" => Some("private_content"),
        "dm_reply" | "chat_attachment" | "dm_send" | "group_send" | "send_message" | "send_group_message" => Some("send_message"),
        "publish" | "creation_open" | "creation_draft" | "creation_save" | "creation_submit" | "comment_post" | "comment_reply" => Some("publish"),
        "follow"|"unfollow"|"block_user"|"remove_follower"=>Some("interact"),
        "delete_content" => Some("delete"),
        "consume_pay" => Some("consume"),
        _ => None,
    }
}

/// 是否是「写/互动」类动作：平台暂停自动化时一律拒绝（只读观察与读取仍放行）。
pub fn is_write_action(action: &str) -> bool {
    if crate::outbound::OPS.contains(&action) {return true}
    matches!(
        action,
        "click" | "type" | "press" | "drag" | "upload" | "navigate" | "video_seek" | "interact_like" | "interact_coin"
            | "interact_favorite" | "interact_share" | "dm_reply" | "chat_attachment" | "dm_send" | "group_send" | "send_message" | "send_group_message" | "publish"
            | "creation_open" | "creation_draft" | "creation_save" | "creation_submit" | "delete_content" | "consume_pay" | "comment_post" | "comment_reply"
    ) || action.starts_with("p4:")
}

/// 某动作在指定平台上的权限点：p4:* 查 p4 登记表（如 p4:messages_list 属 private_content），其余按动作名映射。
/// 查不到 p4 能力时回退 public_browse（随后由 p4 闸门报 capability-unknown）。
pub fn required_point_on(platform: &str, action: &str) -> &'static str {
    if let Some(cap) = action.strip_prefix("p4:") {
        return crate::p4::find(platform, cap).map(|c| c.permission_point).unwrap_or("public_browse");
    }
    // 直接写操作（interact_like 等）按 authz 的静态映射；未知动作走 required_point 判 None 由调用方处理。
    required_point(action).unwrap_or("public_browse")
}

/// 对外发送 / 发布 / 删除 / 消费：后果不可撤回，必须显式 allow，不能只靠「每次询问」。
pub fn requires_explicit_allow(action: &str) -> bool {
    matches!(
        action,
        "interact_coin" | "interact_share" | "dm_reply" | "chat_attachment" | "dm_send" | "group_send" | "send_message" | "send_group_message" | "publish" | "creation_open" | "creation_draft" | "creation_save"
            | "creation_submit" | "delete_content" | "consume_pay" | "comment_post" | "comment_reply"
    )
}

/// 是否走「业务操作」通路（网页会话内固定脚本，不占页面操作租约）：只读查询 + 受控业务写（send_message / interact_* / publish 等）。
pub fn is_business_op(action: &str) -> bool {
    if crate::outbound::OPS.contains(&action) || matches!(action,"assigned_tasks"|"dm_read") {return true}
    matches!(
        action,
        "account_identity" | "video_detail" | "comments_list" | "current_frame" | "current_audio_text" | "video_clip" | "video_storyboard" | "video_watch" | "current_subtitles" | "media_ops_query"
            | "user_videos" | "comments_replies" | "danmaku" | "messages_list" | "group_list" | "search"
            | "dm_reply" | "chat_attachment" | "dm_send" | "group_send" | "send_message" | "send_group_message" | "interact_like" | "interact_coin" | "interact_favorite" | "interact_share"
            | "comment_post" | "comment_reply" | "publish" | "creation_draft" | "creation_save" | "creation_submit" | "delete_content" | "consume_pay"
    ) || action.starts_with("p4:")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "member", rename_all = "lowercase")]
pub enum Operator {
    None,
    Human,
    Ai(String),
}

impl Operator {
    pub fn label(&self) -> String {
        match self {
            Operator::None => "none".into(),
            Operator::Human => "human".into(),
            Operator::Ai(m) => format!("ai:{m}"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Instance {
    pub id: String,
    pub platform: Platform,
    /// 实例是否已由桌面端管理器创建并在运行。
    pub alive: bool,
    pub operator: Operator,
    pub lease_version: u64,
    pub page_epoch: u64,
    /// 当前网页登录账号（由适配器从页面读到；未知为 None）。
    pub account: Option<String>,
    /// 当前页面所在分区：`public`（公开内容）/ `sensitive`（可能含私信等）。
    pub zone: String,
    pub url: String,
    /// 该实例已知的"已授权账号"（用户确认过的账号 id）。None 表示尚未确认，读到账号后自动绑定。
    pub confirmed_account: Option<String>,
    /// 最近一次被用户确认过的账号（即使之后账号变化/未确认也保留）：用于判断这次确认是否是「换号后重新确认」。
    pub last_confirmed_account: Option<String>,
    /// 账号变化时 report_page 是否刚刚作废过一个 AI 操作租约（供随后的 owner_bind / confirm_account 如实回报「作废会话」数）。
    pub ai_revoked_on_account_change: bool,
}

impl Instance {
    pub fn new(id: &str, platform: Platform) -> Self {
        Self {
            id: id.into(),
            platform,
            alive: false,
            operator: Operator::None,
            lease_version: 0,
            page_epoch: 0,
            account: None,
            zone: "public".into(),
            url: String::new(),
            confirmed_account: None,
            last_confirmed_account: None,
            ai_revoked_on_account_change: false,
        }
    }
    pub fn public_json(&self) -> Value {
        json!({
            "id": self.id, "platform": self.platform.as_str(), "alive": self.alive,
            "operator": self.operator.label(), "leaseVersion": self.lease_version,
            "pageEpoch": self.page_epoch, "account": self.account, "accountConfirmed": self.confirmed_account.is_some(),
            "zone": self.zone, "url": self.url,
        })
    }
}

/// 待批准/已批准的"每次询问"单据。创建即 pending；用户明确点允许才 approved；一次性使用。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Approval {
    #[serde(default)]
    pub quota: bool,
    pub id: String,
    pub member: String,
    pub platform: Platform,
    pub instance: String,
    pub epoch: u64,
    pub action: String,
    pub params_hash: String,
    /// pending / approved / used / revoked
    pub status: String,
    pub created_at: i64,
    pub decided_at: Option<i64>,
    pub used_at: Option<i64>,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditEntry {
    pub ts: i64,
    pub member: String,
    pub platform: String,
    pub instance: String,
    pub action: String,
    pub point: String,
    pub allowed: bool,
    pub code: String,
    pub epoch: u64,
    pub lease_version: u64,
    pub approval_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Command {
    pub member: String,
    pub platform: Platform,
    /// 目标实例：P1 固定等于平台（bili / douyin），禁止跨实例。
    pub instance: String,
    pub action: String,
    /// 目标参数（元素/坐标/文本等）的稳定摘要。
    pub params_hash: String,
    /// 调用方看到的租约版本与页面 epoch；作为"发出时的视图"，服务端据此判陈旧。
    pub lease_version: u64,
    pub page_epoch: u64,
    pub approval_id: Option<String>,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Decision {
    pub allowed: bool,
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
}

impl Decision {
    fn ok() -> Self {
        Self { allowed: true, code: "allowed".into(), message: None, approval_id: None }
    }
    fn no(code: &str, msg: &str) -> Self {
        Self { allowed: false, code: code.into(), message: Some(msg.into()), approval_id: None }
    }
}

pub struct Authz {
    pub instances: BTreeMap<String, Instance>,
    pub approvals: BTreeMap<String, Approval>,
    next_approval: u64,
    pub audit: Vec<AuditEntry>,
    now_ms: fn() -> i64,
}

fn default_now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

impl Default for Authz {
    fn default() -> Self {
        let mut instances = BTreeMap::new();
        for p in [Platform::Bili, Platform::Douyin] {
            instances.insert(p.as_str().to_string(), Instance::new(p.as_str(), p));
        }
        Self { instances, approvals: BTreeMap::new(), next_approval: 0, audit: Vec::new(), now_ms: default_now_ms }
    }
}

impl Authz {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_clock(&mut self, f: fn() -> i64) {
        self.now_ms = f;
    }

    pub fn now(&self) -> i64 {
        (self.now_ms)()
    }

    pub fn instance(&self, id: &str) -> Option<&Instance> {
        self.instances.get(id)
    }

    /// 桌面端报告实例状态/页面状态：导航或分区变化递增 epoch；账号变化撤销 AI 租约并要求重新确认。
    /// 返回 true 表示发生了需要通知调用方注意的变化。
    pub fn report_page(&mut self, id: &str, url: &str, zone: &str, account: Option<&str>, alive: bool) -> bool {
        let Some(inst) = self.instances.get_mut(id) else { return false };
        let mut changed = false;
        if inst.alive != alive {
            inst.alive = alive;
            changed = true;
        }
        let norm_account = account.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let account_changed = inst.account != norm_account;
        if account_changed {
            inst.account = norm_account.clone();
            // 未知/未确认账号：暂停任务并要求重新确认授权
            let confirmed = match (&inst.confirmed_account, &inst.account) {
                (Some(c), Some(a)) if c == a => true,
                _ => false,
            };
            if !confirmed {
                inst.confirmed_account = None;
            }
            // 账号 ID 变化 → 暂停：撤销任何 AI 租约
            if matches!(inst.operator, Operator::Ai(_)) || inst.lease_version > 0 {
                if let Operator::Ai(_) = inst.operator {
                    inst.operator = Operator::None;
                    inst.ai_revoked_on_account_change = true;
                }
                inst.lease_version += 1;
            }
            changed = true;
        }
        let url_changed = inst.url != url;
        let zone_changed = inst.zone != zone;
        if url_changed || zone_changed || account_changed {
            inst.page_epoch += 1;
            inst.url = url.to_string();
            inst.zone = zone.to_string();
            for a in self.approvals.values_mut() {
                if a.quota && a.instance == id && matches!(a.status.as_str(), "pending" | "approved") {
                    a.status = "revoked".into();
                }
            }
            changed = true;
        }
        changed
    }

    /// 用户明确确认"当前这个账号就是该平台要用的账号"（首次启用/换号后）。
    pub fn confirm_account(&mut self, id: &str) -> Result<Option<String>, String> {
        let Some(inst) = self.instances.get_mut(id) else { return Err("instance-missing".into()) };
        if inst.account.is_none() {
            return Err("account-unknown".into());
        }
        inst.confirmed_account = inst.account.clone();
        inst.last_confirmed_account = inst.account.clone();
        inst.operator = Operator::None;
        inst.lease_version += 1;
        Ok(inst.confirmed_account.clone())
    }

    /// 成员在指定平台上是否被"停用/失效"：这里把不在配置矩阵里的成员视为未授权（deny）。
    /// 配置里的成员若被撤去所有权限，也等同失效。

    /// 接管：人工立刻获得唯一操作权，AI 租约作废。
    pub fn take_over(&mut self, id: &str) -> Result<Value, String> {
        let Some(inst) = self.instances.get_mut(id) else { return Err("instance-missing".into()) };
        inst.operator = Operator::Human;
        inst.lease_version += 1;
        Ok(inst.public_json())
    }

    /// 归还：人工释放控制，实例回到无人占用；旧版本号全部失效，AI 需以新版本重新取得。
    pub fn give_back(&mut self, id: &str) -> Result<Value, String> {
        let Some(inst) = self.instances.get_mut(id) else { return Err("instance-missing".into()) };
        inst.operator = Operator::None;
        inst.lease_version += 1;
        Ok(inst.public_json())
    }

    /// 配置变更后调用：任何权限点被降为 deny、或值班被取消都不会自动授予权限；
    /// 这里只负责把因撤权而失效的 AI 租约立即作废（v2："切换和撤权及时生效"）。
    pub fn on_config_changed(&mut self, cfg: &MediaConfig) {
        for a in self.approvals.values_mut().filter(|a| a.quota && matches!(a.status.as_str(), "pending" | "approved")) {
            if cfg.platforms.get(a.platform.as_str()).is_none_or(|pc| pc.interaction["interaction//通用限制/超限处理"] != "申请审批") {
                a.status = "revoked".into();
            }
        }
        for inst in self.instances.values_mut() {
            if let Operator::Ai(member) = inst.operator.clone() {
                let platform = inst.platform.as_str();
                let still_any = crate::config::PERMISSION_POINTS
                    .iter()
                    .any(|p| cfg.permissions(platform, &member, p) != Policy::Deny);
                if !still_any {
                    inst.operator = Operator::None;
                    inst.lease_version += 1;
                    // 该成员的待批准单据一并作废
                    for a in self.approvals.values_mut() {
                        if a.member == member && a.platform == inst.platform && a.status == "pending" {
                            a.status = "revoked".into();
                        }
                    }
                }
            }
        }
    }

    pub fn grant_ai(&mut self, id: &str, member: &str) -> Result<u64, String> {
        let Some(inst) = self.instances.get(id) else { return Err("instance-missing".into()) };
        match &inst.operator {
            Operator::Human => return Err("human-has-control".into()),
            Operator::Ai(m) if m == member => return Ok(inst.lease_version),
            Operator::Ai(_) => return Err("not-operator".into()),
            Operator::None => {}
        }
        let inst = self.instances.get_mut(id).unwrap();
        inst.operator = Operator::Ai(member.to_string());
        inst.lease_version += 1;
        Ok(inst.lease_version)
    }

    /// 发出前登记一次"询问"（ask 策略命中时）。
    pub fn open_approval(&mut self, cmd: &Command, _status: &str) -> Approval {
        self.open_scoped(cmd, false)
    }

    pub fn open_scoped(&mut self, cmd: &Command, quota: bool) -> Approval {
        // 同一 (成员, 实例, 动作, 参数, epoch) 的 pending 单据复用，不刷屏
        if let Some(a) = self.approvals.values().find(|a| {
            a.quota == quota && (a.status == "pending" || (quota && a.status == "approved")) && a.member == cmd.member && a.instance == cmd.instance && a.action == cmd.action && a.params_hash == cmd.params_hash && a.epoch == cmd.page_epoch
        }) {
            return a.clone();
        }
        self.next_approval += 1;
        let a = Approval {
            quota,
            id: format!("apr-{}", self.next_approval),
            member: cmd.member.clone(),
            platform: cmd.platform,
            instance: cmd.instance.clone(),
            epoch: cmd.page_epoch,
            action: cmd.action.clone(),
            params_hash: cmd.params_hash.clone(),
            status: "pending".into(),
            created_at: self.now(),
            decided_at: None,
            used_at: None,
            summary: if quota { format!("超限放行一次 · {} · {}", cmd.action, cmd.summary) } else { cmd.summary.clone() },
        };
        self.approvals.insert(a.id.clone(), a.clone());
        a
    }

    pub fn decide_approval(&mut self, id: &str, allow: bool) -> Result<Approval, String> {
        let now = self.now();
        let Some(a) = self.approvals.get_mut(id) else { return Err("approval-unknown".into()) };
        if a.status != "pending" {
            return Err(format!("approval-not-pending:{}", a.status));
        }
        a.status = if allow { "approved".into() } else { "denied".into() };
        a.decided_at = Some(now);
        Ok(a.clone())
    }

    /// 唯一裁决入口。调用方传入已认证成员与其看到的 (leaseVersion, pageEpoch)。
    pub fn decide(&mut self, cfg: &MediaConfig, cmd: &Command) -> Decision {
        let d = self.decide_inner(cfg, cmd);
        let (point, epoch, lease) = {
            let inst = self.instances.get(&cmd.instance);
            (required_point_on(cmd.platform.as_str(), &cmd.action).to_string(), inst.map(|i| i.page_epoch).unwrap_or(0), inst.map(|i| i.lease_version).unwrap_or(0))
        };
        self.audit.push(AuditEntry {
            ts: self.now(),
            member: cmd.member.clone(),
            platform: cmd.platform.as_str().into(),
            instance: cmd.instance.clone(),
            action: cmd.action.clone(),
            point,
            allowed: d.allowed,
            code: d.code.clone(),
            epoch,
            lease_version: lease,
            approval_id: cmd.approval_id.clone(),
        });
        if self.audit.len() > 2000 {
            let drop = self.audit.len() - 2000;
            self.audit.drain(0..drop);
        }
        d
    }

    fn decide_inner(&mut self, cfg: &MediaConfig, cmd: &Command) -> Decision {
        let mapped_point = if cmd.action.starts_with("p4:") { Some(required_point_on(cmd.platform.as_str(), &cmd.action)) } else { required_point(&cmd.action) };
        let Some(point) = mapped_point else {
            return Decision::no("unsupported-action", "没有这个操作（P1 未定义）");
        };
        // ① 目标实例必须属于所选平台且 id 一致（P1 每平台一个实例，杜绝跨实例）
        let Some(target_id) = self.instances.get(&cmd.instance) else {
            return Decision::no("instance-missing", "实例不存在");
        };
        if target_id.platform != cmd.platform || cmd.instance != cmd.platform.as_str() {
            return Decision::no("instance-mismatch", "目标实例与所选平台不一致（不允许跨实例操作）");
        }
        // ② 平台总开关（关闭模块时除管理接口外全部拒绝）
        let Some(pc) = cfg.platform(&cmd.instance) else {
            return Decision::no("platform-unknown", "平台不存在");
        };
        if !pc.enabled {
            return Decision::no("platform-disabled", "该平台已关闭模块");
        }
        if pc.paused && is_write_action(&cmd.action) {
            // 暂停自动化：阻止新任务与未执行写入，保留登录与只读观察
            return Decision::no("paused", "平台已暂停自动化（保留登录与只读查看）");
        }
        // 「评论发言开关」与「来评唤醒」分开：来评唤醒由 p2 watch.comments 控制（本裁决不介入只读业务），
        // commentEnabled=false 只阻止公开发言/评论类写操作（comment_post/comment_reply 走 publish 权限点，仍需显式 allow）；
        // 不阻止投稿/创建草稿等其它 publish 动作，也不影响只读查看。
        let comment_speaking_off = pc.interaction.get("commentEnabled").and_then(|v| v.as_bool()) == Some(false);
        if comment_speaking_off && matches!(cmd.action.as_str(), "comment_post" | "comment_reply") {
            return Decision::no("comment-disabled", "评论发言开关已关闭（只阻止公开发言，不影响来评唤醒与只读查看）");
        }
        // ③ 平台策略：默认 deny；ask 走一次性批准；allow 直接通过
        let policy = cfg.permissions(cmd.instance.as_str(), &cmd.member, point);
        let mut needs_review = false;
        let fields: &[&str] = match cmd.action.as_str() {
            "follow"=>&["关注与粉丝/关注"],
            "unfollow"=>&["关注与粉丝/取消关注"],
            "block_user"=>&["关注与粉丝/拉黑"],
            "remove_follower"=>&["关注与粉丝/移除粉丝"],
            "interact_like" => &["点赞与收藏/点赞作品"],
            "interact_favorite" => &["点赞与收藏/收藏作品"],
            "interact_share" => &["点赞与收藏/转发作品"],
            "dm_reply" => &["私信互动/回复私信"],
            "dm_send" => &["私信互动/主动发起私信"],
            "group_send" => &["群聊互动/主动发言"],
            "creation_submit" => &["内容发布/发布作品"],
            "upload" => &["内容发布/上传素材"],
            "p4:search" => &["主动行为/搜索视频"],
            "p4:recommend_feed" => &["主动行为/浏览推荐"],
            "p4:danmaku" => &["主动行为/弹幕"],
            _ => &[],
        };
        for field in fields {
            for scope in ["",cmd.member.as_str()] {
                let k=format!("interaction/{scope}/{field}");
                match pc.interaction.get(&k).and_then(serde_json::Value::as_str) {
                    Some("禁止") => return Decision::no("policy-deny","互动策略禁止此操作"),
                    Some("询问") => needs_review=true,
                    _=>{}
                }
            }
        }
        // 成员细分权限（member/<member>/<细分名>）：仅收紧（禁止/询问），不覆盖主权限 Deny。
        let member_sub: Option<&str> = match cmd.action.as_str() {
            "p4:search" | "p4:recommend_feed" => Some("搜索推荐"),
            "video_detail" | "video_seek" | "current_frame" | "current_audio_text" | "video_clip" | "video_storyboard" | "video_watch" | "p4:danmaku" => Some("观看视频"),
            "current_subtitles" => Some("读取字幕"),
            "screenshot" => Some("截图"),
            "click" => Some("点击"),
            "type" | "press" => Some("输入"),
            "drag" => Some("拖动"),
            "upload" | "chat_attachment" => Some("上传素材"),
            "creation_submit" | "publish" => Some("发布作品"),
            "delete_content" => Some("删除作品"),
            _ => None,
        };
        if let Some(sub) = member_sub {
            let mk = format!("member/{}/{sub}", cmd.member);
            match pc.interaction.get(&mk).and_then(serde_json::Value::as_str) {
                Some("禁止") => return Decision::no("policy-deny", "成员细分权限禁止此操作"),
                Some("询问") => needs_review = true,
                _ => {}
            }
        }
        // A caller-supplied authorization flag is not a grant to disclose a local file.
        let policy = if (needs_review || matches!(cmd.action.as_str(),"upload"|"chat_attachment"|"unfollow"|"block_user"|"remove_follower")) && policy == Policy::Allow { Policy::Ask } else { policy };
        let quota = cmd.approval_id.as_ref().and_then(|id| self.approvals.get(id)).is_some_and(|a| a.quota);
        let policy = if quota && policy == Policy::Allow { Policy::Ask } else { policy };
        let mut approval_to_use: Option<String> = None;
        match policy {
            Policy::Deny => return Decision::no("policy-deny", &format!("成员 {}({}) 在 {} 没有「{}」权限", cmd.member, cmd.platform.as_str(), cmd.instance, point)),
            Policy::Ask => {
                let Some(aid) = &cmd.approval_id else {
                    // 同一 (成员, 实例, 动作, 参数, epoch) 已有待批准单 → 复用并告知"等待确认"；否则新建并报 approval-required
                    if let Some(existing) = self.approvals.values().find(|a| {
                        !a.quota && a.status == "pending" && a.member == cmd.member && a.instance == cmd.instance && a.action == cmd.action && a.params_hash == cmd.params_hash && a.epoch == cmd.page_epoch
                    }) {
                        return Decision { allowed: false, code: "approval-pending".into(), message: Some("等待用户在媒体账号页确认".into()), approval_id: Some(existing.id.clone()) };
                    }
                    let a = self.open_approval(cmd, "pending");
                    return Decision { allowed: false, code: "approval-required".into(), message: Some("该操作需要用户每次确认".into()), approval_id: Some(a.id) };
                };
                let Some(a) = self.approvals.get(aid) else {
                    return Decision::no("approval-unknown", "批准单不存在");
                };
                let epoch_now = self.instances.get(&cmd.instance).map(|i| i.page_epoch).unwrap_or(0);
                let matches = a.member == cmd.member && a.platform == cmd.platform && a.instance == cmd.instance && a.action == cmd.action && a.params_hash == cmd.params_hash && a.epoch == epoch_now;
                if a.status == "pending" {
                    return Decision { allowed: false, code: "approval-pending".into(), message: Some("等待用户在媒体账号页确认".into()), approval_id: Some(a.id.clone()) };
                }
                if a.status == "denied" || a.status == "revoked" || a.status == "used" {
                    return Decision::no(&format!("approval-{}", a.status), "批准不可用（已拒绝/已撤销/已用过）");
                }
                if !matches {
                    return Decision::no("approval-mismatch-or-stale", "批准绑定已失效（成员/动作/参数/页面版本不一致）");
                }
                approval_to_use = Some(aid.clone());
            }
            Policy::Allow => {
                if cmd.approval_id.is_some() {
                    return Decision::no("approval-not-required", "该成员此权限为始终允许，不需要批准");
                }
            }
        }
        // 受控写操作里的「对外发送 / 发布 / 删除 / 消费」必须显式 allow：每次询问不足以放行这些后果不可撤回的动作。
        // 点赞/收藏属互动类，允许 ask 走一次性批准（仍需账号已确认、平台未暂停、不在人工接管中）。
        if requires_explicit_allow(&cmd.action) && cfg.permissions(cmd.instance.as_str(), &cmd.member, point) != Policy::Allow {
            return Decision::no("policy-needs-allow", &format!("{} 需要成员在 {} 上明确「允许」，每次询问不足以放行对外发送/发布/删除/消费", cmd.action, cmd.platform.as_str()));
        }
        // ④ 实例必须在线且账号已确认（账号切换/登出 → 暂停并要求重新确认）
        let Some(inst) = self.instances.get(&cmd.instance) else {
            return Decision::no("instance-missing", "实例不存在");
        };
        if !inst.alive {
            return Decision::no("desktop-offline", "媒体实例未运行（桌面端未启动该平台或已退出）");
        }
        if inst.account.is_none() || inst.confirmed_account.is_none() || inst.confirmed_account != inst.account {
            return Decision::no("account-unconfirmed", "当前账号未确认或已变化，需在媒体账号页重新确认授权");
        }
        // ⑤ 页面分区：受限成员不能观察/操作含未授权内容的分区
        if inst.zone != "public" {
            let private_ok = cfg.permissions(cmd.instance.as_str(), &cmd.member, "private_content") == Policy::Allow;
            if !private_ok {
                return Decision::no("zone-restricted", "当前页面属于敏感分区，该成员没有私人内容权限");
            }
        }
        // ⑥ 页面操作者租约：人工接管中一律拒绝 AI（含只读业务）；其他 AI 占用时，页面操作类指令拒绝。
        //    只读业务（public_browse：账号/作品/评论，经网页会话内的固定 fetch 取数）不占用页面操作租约，
        //    也不会改变正在使用的页面——它只受上面的权限/账号/分区检查与平台内串行队列约束。
        let op_lease_action = !is_business_op(&cmd.action);
        // 受控写操作（发送/发布/删除/消费/互动）同样要求当前账号已确认、不在人工接管中，但不占页面观察租约：
        // 它们先经权限点裁决（send_message / publish / delete / consume / interact），再由固定脚本在授权网页会话内执行。
        match &inst.operator {
            Operator::Human => return Decision::no("human-has-control", "实例正由用户接管，AI 指令一律拒绝"),
            Operator::Ai(owner) if owner != &cmd.member && op_lease_action => return Decision::no("not-operator", "实例正由其他成员操作"),
            _ => {}
        }
        // ⑦ 陈旧检查：调用方看到的是发起前的 (leaseVersion, pageEpoch)，必须与当前一致；
        //    空闲时本次会新建租约（版本 +1），所以"用旧版本号再发一次"会因为版本不符被拒。
        if cmd.page_epoch != inst.page_epoch {
            return Decision::no("stale-epoch", "页面已变化，旧坐标/旧快照失效");
        }
        let was_idle = matches!(inst.operator, Operator::None);
        let _ = was_idle;
        if !op_lease_action {
            // 只读业务：不占租约、不改页面；页面 epoch 仍随导航递增（调用方不传视图时服务端用当前 epoch）
            if matches!(&inst.operator, Operator::Ai(owner) if owner == &cmd.member) && cmd.lease_version != inst.lease_version {
                return Decision::no("stale-lease", "租约版本已过期（接管/归还/撤权/换人后旧命令失效）");
            }
            if let Some(aid) = approval_to_use {
                let now = self.now();
                if let Some(a) = self.approvals.get_mut(&aid) {
                    a.status = "used".into();
                    a.used_at = Some(now);
                }
            }
            return Decision::ok();
        }
        if cmd.lease_version != inst.lease_version {
            return Decision::no("stale-lease", "租约版本已过期（接管/归还/撤权/换人后旧命令失效）");
        }
        // ⑧ 取得/续用租约
        if let Err(e) = self.grant_ai(&cmd.instance, &cmd.member) {
            return Decision::no(&e, "无法取得操作租约");
        }
        // ⑨ 消耗一次性批准
        if let Some(aid) = approval_to_use {
            let now = self.now();
            if let Some(a) = self.approvals.get_mut(&aid) {
                a.status = "used".into();
                a.used_at = Some(now);
            }
        }
        Decision::ok()
    }

    pub fn revoke_pending_for(&mut self, member: &str, platform: &str) {
        for a in self.approvals.values_mut() {
            if a.member == member && a.platform.as_str() == platform && a.status == "pending" {
                a.status = "revoked".into();
            }
        }
    }

    /// 作废某平台全部待批准单据（换号/重新确认/绑定本人账号变化时）；返回作废条数。
    pub fn revoke_all_pending(&mut self, platform: &str) -> usize {
        let now = self.now();
        let mut n = 0;
        for a in self.approvals.values_mut() {
            if a.platform.as_str() == platform && (a.status == "pending" || (a.quota && a.status == "approved")) {
                a.status = "revoked".into();
                a.decided_at = Some(now);
                n += 1;
            }
        }
        n
    }

    /// 清空某平台现有 AI 租约（换人或换号后旧会话作废）；返回作废的会话数（0 或 1）。
    pub fn revoke_operator_lease(&mut self, platform: &str) -> usize {
        let Some(inst) = self.instances.get_mut(platform) else { return 0 };
        // 若账号变化时 report_page 已先撤销过 AI 租约，这里仍如实计入「作废会话」数（用户视角来自同一次换号）。
        let had = matches!(inst.operator, Operator::Ai(_)) || inst.ai_revoked_on_account_change;
        inst.ai_revoked_on_account_change = false;
        inst.operator = Operator::None;
        inst.lease_version += 1;
        inst.page_epoch += 1;
        usize::from(had)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::MemberPermissions;

    fn world() -> (MediaConfig, Authz) {
        let mut cfg = MediaConfig::default();
        let p = cfg.platforms.get_mut("bili").unwrap();
        p.enabled = true;
        let mut a = MemberPermissions::default();
        a.permissions.insert("public_browse".into(), Policy::Allow);
        a.permissions.insert("page_control".into(), Policy::Allow);
        a.permissions.insert("interact".into(), Policy::Ask);
        p.members.insert("alpha".into(), a);
        let mut b = MemberPermissions::default();
        b.permissions.insert("public_browse".into(), Policy::Allow);
        cfg.platforms.get_mut("bili").unwrap().members.insert("beta".into(), b);
        let mut az = Authz::new();
        az.report_page("bili", "http://127.0.0.1:18421/", "public", Some("acct-A"), true);
        az.confirm_account("bili").unwrap();
        (cfg, az)
    }

    /// 以"调用方当前看到的版本"发令（模拟 MCP 每次都先读实例状态再调用）。
    fn cmd(az: &Authz, member: &str, action: &str, params: &str) -> Command {
        let inst = az.instance("bili").unwrap();
        Command { member: member.into(), platform: Platform::Bili, instance: "bili".into(), action: action.into(), params_hash: params.into(), lease_version: inst.lease_version, page_epoch: inst.page_epoch, approval_id: None, summary: "测试命令".into() }
    }

    #[test]
    fn default_deny_and_read_works_for_granted_member() {
        let (cfg, mut az) = world();
        let c = cmd(&az, "stranger", "video_detail", "BV1");
        let d = az.decide(&cfg, &c);
        assert!(!d.allowed && d.code == "policy-deny", "{d:?}");
        let c = cmd(&az, "alpha", "video_detail", "BV1");
        assert!(az.decide(&cfg, &c).allowed);
        let c = cmd(&az, "beta", "snapshot", "page");
        assert_eq!(az.decide(&cfg, &c).code, "policy-deny");
    }

    #[test]
    fn ask_flow_is_one_time_and_bound() {
        let (cfg, mut az) = world();
        let mut c = cmd(&az, "alpha", "click", "like#1");
        let d = az.decide(&cfg, &c);
        assert_eq!(d.code, "approval-required", "{d:?}");
        let aid = d.approval_id.clone().unwrap();
        c.approval_id = Some(aid.clone());
        assert_eq!(az.decide(&cfg, &c).code, "approval-pending");
        az.decide_approval(&aid, true).unwrap();
        let d = az.decide(&cfg, &c);
        assert!(d.allowed, "{d:?}");
        let d2 = az.decide(&cfg, &c);
        assert_eq!(d2.code, "approval-used");
        // 新批准换参数 → 不匹配
        let c2 = cmd(&az, "alpha", "click", "like#2");
        let aid2 = az.decide(&cfg, &c2).approval_id.unwrap();
        az.decide_approval(&aid2, true).unwrap();
        let mut c3 = c2.clone();
        c3.params_hash = "like#999".into();
        c3.approval_id = Some(aid2);
        assert_eq!(az.decide(&cfg, &c3).code, "approval-mismatch-or-stale");
        // 拒绝后不可用
        let c4 = cmd(&az, "alpha", "click", "like#3");
        let aid3 = az.decide(&cfg, &c4).approval_id.unwrap();
        az.decide_approval(&aid3, false).unwrap();
        let mut c5 = c4.clone();
        c5.approval_id = Some(aid3);
        assert_eq!(az.decide(&cfg, &c5).code, "approval-denied");
    }

    #[test]
    fn takeover_blocks_ai_and_give_back_requires_new_view() {
        let (cfg, mut az) = world();
        let c = cmd(&az, "alpha", "snapshot", "page");
        assert!(az.decide(&cfg, &c).allowed);
        let lease_after_first = az.instance("bili").unwrap().lease_version;
        az.take_over("bili").unwrap();
        // 接管后即使版本照抄当前，AI 也被拒
        let c2 = cmd(&az, "alpha", "snapshot", "page");
        assert_eq!(az.decide(&cfg, &c2).code, "human-has-control");
        az.give_back("bili").unwrap();
        // 归还后：旧版本号失效
        let stale = az.decide(&cfg, &c);
        assert_eq!(stale.code, "stale-lease", "{stale:?}");
        let fresh = cmd(&az, "alpha", "snapshot", "page");
        assert!(az.decide(&cfg, &fresh).allowed);
        assert!(az.instance("bili").unwrap().lease_version >= lease_after_first + 1);
    }

    #[test]
    fn revoke_all_permissions_kills_lease_and_pending() {
        let (mut cfg, mut az) = world();
        let c = cmd(&az, "alpha", "click", "like#1");
        let d = az.decide(&cfg, &c);
        assert_eq!(d.code, "approval-required");
        let r = cmd(&az, "alpha", "snapshot", "page");
        assert!(az.decide(&cfg, &r).allowed);
        assert_eq!(az.instance("bili").unwrap().operator, Operator::Ai("alpha".into()));
        let before = az.instance("bili").unwrap().lease_version;
        cfg.platforms.get_mut("bili").unwrap().members.remove("alpha");
        az.on_config_changed(&cfg);
        let inst = az.instance("bili").unwrap();
        assert_eq!(inst.operator, Operator::None);
        assert!(inst.lease_version > before);
        let after = cmd(&az, "alpha", "snapshot", "page");
        assert_eq!(az.decide(&cfg, &after).code, "policy-deny");
        assert_eq!(az.approvals.values().find(|a| a.action == "click").unwrap().status, "revoked");
    }

    #[test]
    fn account_switch_and_zone_and_cross_instance() {
        let (cfg, mut az) = world();
        let c = cmd(&az, "alpha", "snapshot", "page");
        assert!(az.decide(&cfg, &c).allowed);
        // 同账号导航：epoch 增，旧命令 stale-epoch，但租约仍在
        az.report_page("bili", "http://127.0.0.1:18421/comments", "public", Some("acct-A"), true);
        let d = az.decide(&cfg, &c);
        assert_eq!(d.code, "stale-epoch", "{d:?}");
        // 进入敏感分区：无 private_content 权限不可观察
        az.report_page("bili", "http://127.0.0.1:18421/messages", "sensitive", Some("acct-A"), true);
        let c2 = cmd(&az, "alpha", "snapshot", "page");
        assert_eq!(az.decide(&cfg, &c2).code, "zone-restricted");
        // 切账号：租约被撤销并要求重新确认
        az.report_page("bili", "http://127.0.0.1:18421/", "public", Some("acct-B"), true);
        let cur = az.instance("bili").unwrap();
        assert_eq!(cur.operator, Operator::None);
        let c3 = cmd(&az, "alpha", "snapshot", "page");
        assert_eq!(az.decide(&cfg, &c3).code, "account-unconfirmed");
        // 跨实例：用 bili 的成员去命令 douyin 实例
        let mut x = cmd(&az, "alpha", "video_detail", "BV1");
        x.instance = "douyin".into();
        assert_eq!(az.decide(&cfg, &x).code, "instance-mismatch");
    }

    #[test]
    fn paused_blocks_writes_but_keeps_readonly() {
        let (mut cfg, mut az) = world();
        cfg.platforms.get_mut("bili").unwrap().paused = true;
        let r = cmd(&az, "alpha", "video_detail", "BV1");
        assert!(az.decide(&cfg, &r).allowed);
        let c = cmd(&az, "alpha", "click", "like#1");
        assert_eq!(az.decide(&cfg, &c).code, "paused");
    }

    #[test]
    fn two_members_same_instance_serialized_by_lease() {
        let (cfg, mut az) = world();
        // alpha 持有页面操作租约（snapshot）期间，beta 的页面操作（若有权）会被 not-operator 拒绝；
        // 只读业务不占页面操作租约：alpha 的 video_detail 成功且不改变 operator。
        let s = cmd(&az, "alpha", "snapshot", "page");
        assert!(az.decide(&cfg, &s).allowed);
        assert_eq!(az.instance("bili").unwrap().operator, Operator::Ai("alpha".into()));
        let r = cmd(&az, "alpha", "video_detail", "BV1");
        assert!(az.decide(&cfg, &r).allowed);
        // beta 没有 page_control → policy-deny 先于租约检查
        let b = cmd(&az, "beta", "snapshot", "page");
        assert_eq!(az.decide(&cfg, &b).code, "policy-deny");
        // 给 beta page_control 后再试：被 alpha 的租约挡住（not-operator）
        let mut cfg2 = cfg.clone();
        cfg2.platforms.get_mut("bili").unwrap().members.get_mut("beta").unwrap().permissions.insert("page_control".into(), Policy::Allow);
        let b2 = cmd(&az, "beta", "snapshot", "page");
        assert_eq!(az.decide(&cfg2, &b2).code, "not-operator");
    }

    #[test]
    fn member_fine_grained_and_proactive_policies_are_enforced() {
        let (mut cfg, mut az) = world();
        let pc = cfg.platforms.get_mut("bili").unwrap();
        pc.members.get_mut("alpha").unwrap().permissions.insert("interact".into(), Policy::Allow);
        pc.interaction = serde_json::json!({
            "member/alpha/截图": "禁止",
            "member/alpha/点击": "询问",
            "interaction//主动行为/搜索视频": "禁止"
        });
        // 细分权限禁止截图，但不影响 snapshot
        assert_eq!(az.decide(&cfg, &cmd(&az, "alpha", "screenshot", "shot")).code, "policy-deny");
        assert!(az.decide(&cfg, &cmd(&az, "alpha", "snapshot", "snap")).allowed);
        // 细分权限询问点击 → 即使 interact=Allow 也降为 approval-required
        assert_eq!(az.decide(&cfg, &cmd(&az, "alpha", "click", "btn")).code, "approval-required");
        // 主动行为禁止搜索视频 → p4:search 被拒，但 video_detail 仍放行
        assert_eq!(az.decide(&cfg, &cmd(&az, "alpha", "p4:search", "kw")).code, "policy-deny");
        assert!(az.decide(&cfg, &cmd(&az, "alpha", "video_detail", "BV1")).allowed);
    }
}
