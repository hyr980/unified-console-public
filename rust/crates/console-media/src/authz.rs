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
    // P4 只读扩展查询（p4:search / p4:recommend_feed / p4:danmaku …）：同属公开内容浏览；是否放行另由 p4 闸门决定
    if action.starts_with("p4:") { return Some("public_browse"); }
    match action {
        // 业务只读（网页会话内）
        "account_identity" | "video_detail" | "comments_list" | "current_subtitles" | "media_ops_query" => Some("public_browse"),
        // 页面观察类（不改变页面）
        "snapshot" | "screenshot" | "current_frame" | "scroll" | "hover" => Some("page_control"),
        // 页面上会产生副作用或输入的
        "click" | "type" | "press" | "drag" => Some("interact"),
        _ => None,
    }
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
    pub fn open_approval(&mut self, cmd: &Command, status: &str) -> Approval {
        // 同一 (成员, 实例, 动作, 参数, epoch) 的 pending 单据复用，不刷屏
        if let Some(a) = self.approvals.values().find(|a| {
            a.status == "pending" && a.member == cmd.member && a.instance == cmd.instance && a.action == cmd.action && a.params_hash == cmd.params_hash && a.epoch == cmd.page_epoch
        }) {
            return a.clone();
        }
        self.next_approval += 1;
        let a = Approval {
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
            summary: cmd.summary.clone(),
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
            (required_point(&cmd.action).unwrap_or("unknown").to_string(), inst.map(|i| i.page_epoch).unwrap_or(0), inst.map(|i| i.lease_version).unwrap_or(0))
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
        let Some(point) = required_point(&cmd.action) else {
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
        if pc.paused && (cmd.action.starts_with("p4:") || matches!(cmd.action.as_str(), "click" | "type" | "press" | "drag")) {
            // 暂停自动化：阻止新任务与未执行写入，保留登录与只读观察
            return Decision::no("paused", "平台已暂停自动化（保留登录与只读查看）");
        }
        // ③ 平台策略：默认 deny；ask 走一次性批准；allow 直接通过
        let policy = cfg.permissions(cmd.instance.as_str(), &cmd.member, point);
        let mut approval_to_use: Option<String> = None;
        match policy {
            Policy::Deny => return Decision::no("policy-deny", &format!("成员 {}({}) 在 {} 没有「{}」权限", cmd.member, cmd.platform.as_str(), cmd.instance, point)),
            Policy::Ask => {
                let Some(aid) = &cmd.approval_id else {
                    // 同一 (成员, 实例, 动作, 参数, epoch) 已有待批准单 → 复用并告知"等待确认"；否则新建并报 approval-required
                    if let Some(existing) = self.approvals.values().find(|a| {
                        a.status == "pending" && a.member == cmd.member && a.instance == cmd.instance && a.action == cmd.action && a.params_hash == cmd.params_hash && a.epoch == cmd.page_epoch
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
        let op_lease_action = cmd.action != "current_frame" && !(matches!(cmd.action.as_str(), "account_identity" | "video_detail" | "comments_list" | "current_subtitles" | "media_ops_query") || cmd.action.starts_with("p4:"));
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
}