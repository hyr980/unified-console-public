//! 媒体服务的业务核心：配置 + 授权状态机 + 桌面控制通道。

use crate::adapters;
use crate::authz::{required_point, Authz, Command, Decision, Platform};
use crate::config::{self, MediaConfig};
use crate::desktop::{self, DesktopLink};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct MediaService {
    pub data_root: PathBuf,
    /// 写权限码串（测试不需要；HTTP 层的写接口另由内部凭条保护）。
    pub cfg: Mutex<MediaConfig>,
    pub cfg_lock: Mutex<()>,
    pub authz: Mutex<Authz>,
    pub link: Arc<DesktopLink>,
    pub client: reqwest::Client,
    pub started_at: i64,
    /// 同一实例的页面操作串行队列（不同平台互不阻塞）。
    pub op_locks: [Arc<tokio::sync::Mutex<()>>; 2],
    /// 已签发截图的绑定与字节（仅内存；过期或取走后失效；不落盘、不进日志）。
    pub shots: Mutex<std::collections::HashMap<String, crate::shots::ShotRecord>>,
    /// 截图 ID 序号。
    pub shot_seq: Mutex<u64>,
    /// P2 值班闭环引擎（监听状态机；事件来自合成/后续真实适配器，真实平台未接入）。
    pub p2: Mutex<crate::p2::P2Engine>,
    /// P3 媒体理解（合成素材/缓存；真实平台适配器未接入）。
    pub p3: Mutex<crate::p3::Understanding>,
}

impl MediaService {
    pub fn new(data_root: PathBuf) -> Self {
        let data_root_clone = data_root.clone();
        let cfg = config::load(&data_root).unwrap_or_else(|e| {
            eprintln!("[console-media] 读取配置失败，使用默认（全部拒绝）：{e}");
            MediaConfig::default()
        });
        Self {
            data_root,
            cfg: Mutex::new(cfg),
            cfg_lock: Mutex::new(()),
            authz: Mutex::new(Authz::new()),
            link: Arc::new(DesktopLink::default()),
            client: reqwest::Client::builder().timeout(Duration::from_secs(25)).build().unwrap_or_else(|_| reqwest::Client::new()),
            started_at: chrono::Utc::now().timestamp_millis(),
            op_locks: [Arc::new(tokio::sync::Mutex::new(())), Arc::new(tokio::sync::Mutex::new(()))],
            shots: Mutex::new(std::collections::HashMap::new()),
            shot_seq: Mutex::new(0),
            p2: Mutex::new(crate::p2::P2Engine::open(&data_root_clone)),
            p3: Mutex::new(crate::p3::Understanding::new()),
        }
    }

    fn lock_for(&self, platform: &str) -> Arc<tokio::sync::Mutex<()>> {
        match platform {
            "douyin" => self.op_locks[1].clone(),
            _ => self.op_locks[0].clone(),
        }
    }

    pub fn config_json(&self) -> Value {
        let cfg = self.cfg.lock().unwrap();
        cfg.to_json()
    }

    /// 修改配置（桌面端管理员操作）：只接受整份 platforms 补丁里已定义的字段。
    /// 规则：
    ///   - 值班成员必须是 UC 成员列表里存在的 id（由调用方传入当前花名册校验结果 `roster`）；
    ///   - 不允许把未在花名册里的成员设为值班；`null` = 取消值班；
    ///   - 不改变任何人的默认权限（新成员不会因为当值班获得权限）；
    ///   - 任何撤权（权限点 → deny 或整成员移除）立即触发现有 AI 租约回收。
    pub fn update_config(&self, patch: &Value, roster: Option<&[String]>) -> Result<Value, String> {
        let _g = self.cfg_lock.lock().map_err(|_| "config lock poisoned".to_string())?;
        let mut cfg = self.cfg.lock().unwrap().clone();
        let plats = patch.get("platforms").and_then(|p| p.as_object()).ok_or("补丁缺少 platforms 对象")?;
        for (pname, pv) in plats {
            let Some(pc) = cfg.platforms.get_mut(pname) else {
                return Err(format!("未知平台：{pname}"));
            };
            if let Some(b) = pv.get("enabled").and_then(|v| v.as_bool()) {
                pc.enabled = b;
            }
            if let Some(b) = pv.get("paused").and_then(|v| v.as_bool()) {
                pc.paused = b;
            }
            if let Some(d) = pv.get("dutyMember") {
                if d.is_null() {
                    pc.duty_member = None;
                } else if let Some(id) = d.as_str() {
                    let id = id.trim();
                    if id.is_empty() {
                        pc.duty_member = None;
                    } else {
                        match roster {
                            Some(list) if list.iter().any(|m| m == id) => pc.duty_member = Some(id.to_string()),
                            Some(_) => return Err(format!("值班成员 {id} 不在当前 UC 成员列表中")),
                            None => return Err("无法校验成员花名册（桌面端办公室不可达），拒绝变更值班成员".into()),
                        }
                    }
                } else {
                    return Err("dutyMember 必须是成员 id 或 null".into());
                }
            }
            if let Some(members) = pv.get("members") {
                let Some(mobj) = members.as_object() else { return Err("members 必须是对象".into()) };
                for (mid, mv) in mobj {
                    if mid.trim().is_empty() {
                        return Err("成员 id 不能为空".into());
                    }
                    if mv.is_null() {
                        pc.members.remove(mid);
                        continue;
                    }
                    let mut mp = pc.members.get(mid).cloned().unwrap_or_default();
                    let inner = mv.get("permissions").unwrap_or(mv);
                    let Some(obj) = inner.as_object() else { return Err("成员权限必须是对象".into()) };
                    for (point, val) in obj {
                        // 允许通过 "permissions" 包裹；其它未知键拒绝
                        if point == "permissions" && mv.get("permissions").is_some() && inner == mv {
                            continue;
                        }
                        if !config::is_permission_point(point) {
                            return Err(format!("未知权限点：{point}"));
                        }
                        let Some(s) = val.as_str() else { return Err(format!("权限点 {point} 必须是 deny/ask/allow")) };
                        let Some(pol) = config::Policy::parse(s) else { return Err(format!("权限点 {point} 的值不合法：{s}")) };
                        mp.permissions.insert(point.clone(), pol);
                    }
                    pc.members.insert(mid.clone(), mp);
                }
            }
        }
        // 值班成员被从花名册以外置空的情形已在上面校验；成员失效由调用方在读取时判定（见 effective_duty）。
        config::save(&self.data_root, &cfg)?;
        *self.cfg.lock().unwrap() = cfg.clone();
        let mut az = self.authz.lock().unwrap();
        az.on_config_changed(&cfg);
        Ok(self.config_json())
    }

    /// 读取时再核一次值班成员是否仍在花名册：失效成员不参与路由（返回 null 与原因）。
    pub fn effective_duty(&self, platform: &str, roster: Option<&[String]>) -> Value {
        let cfg = self.cfg.lock().unwrap();
        let duty = cfg.platforms.get(platform).and_then(|p| p.duty_member.clone());
        match (&duty, roster) {
            (None, _) => json!({"member": null, "reason": "未指定值班成员"}),
            (Some(id), Some(list)) if list.iter().any(|m| m == id) => json!({"member": id, "reason": null}),
            (Some(id), Some(_)) => json!({"member": null, "configured": id, "reason": "配置的值班成员已不在 UC 成员列表中，自动分派暂停"}),
            (Some(id), None) => json!({"member": null, "configured": id, "reason": "成员花名册不可达，无法确认值班成员"}),
        }
    }

    // ---------- 桌面端通道 ----------

    pub fn register_desktop(&self, url: &str, token: &str) -> Result<(), String> {
        let u = url.trim();
        if !(u.starts_with("http://127.0.0.1:") || u.starts_with("http://localhost:")) {
            return Err("桌面通道必须是本机回环地址".into());
        }
        if token.trim().len() < 16 {
            return Err("桌面通道令牌缺失或过短".into());
        }
        self.link.set(u.to_string(), token.to_string());
        Ok(())
    }

    pub fn unregister_desktop(&self) {
        self.link.clear();
        let mut az = self.authz.lock().unwrap();
        for inst in az.instances.values_mut() {
            inst.alive = false;
            if matches!(inst.operator, crate::authz::Operator::Ai(_)) {
                inst.operator = crate::authz::Operator::None;
                inst.lease_version += 1;
            }
        }
    }

    /// 同步实例状态：从桌面端取每个平台的实例快照（是否运行、URL、账号、分区），更新授权状态机。
    pub async fn sync_instances(&self) -> Result<Value, (String, String)> {
        let alive_platforms: Vec<(String, Value)> = match desktop::call_desktop(&self.client, &self.link, "instances", json!({})).await {
            Ok(v) => {
                let mut out = Vec::new();
                for p in ["bili", "douyin"] {
                    if let Some(inst) = v.get(p) {
                        out.push((p.to_string(), inst.clone()));
                    }
                }
                out
            }
            Err(e) => {
                // 桌面离线：把所有实例标为不在线
                let mut az = self.authz.lock().unwrap();
                for inst in az.instances.values_mut() {
                    inst.alive = false;
                }
                return Err(e);
            }
        };
        let mut az = self.authz.lock().unwrap();
        for p in ["bili", "douyin"] {
            let found = alive_platforms.iter().find(|(name, _)| name == p).map(|(_, v)| v.clone()).unwrap_or(Value::Null);
            let alive = found.get("alive").and_then(|v| v.as_bool()).unwrap_or(false);
            let url = found.get("url").and_then(|v| v.as_str()).unwrap_or("");
            let zone = found.get("zone").and_then(|v| v.as_str()).unwrap_or("public");
            // 桌面端 instances 快照可能不带 accountId（真实桌面运行时如此）：此时保留服务端已知的账号
            // （由 probe_account / 业务回包 account_identity 得到），不能因为快照缺字段就把已确认账号抹掉。
            let reported = found.get("accountId").and_then(|v| v.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            let account_owned: Option<String> = match reported {
                Some(a) => Some(a),
                None => az.instances.get(p).and_then(|i| i.account.clone()),
            };
            az.report_page(p, url, zone, account_owned.as_deref(), alive);
        }
        let mut out = serde_json::Map::new();
        for (id, inst) in &az.instances {
            out.insert(id.clone(), inst.public_json());
        }
        Ok(Value::Object(out))
    }

    /// 让桌面端按平台独立启动/停止实例（启用才启动；关闭只销毁实例，保留数据目录与登录）。
    pub async fn set_instance_running(&self, platform: &str, run: bool) -> Result<Value, (String, String)> {
        let cmd = if run { "ensure" } else { "destroy" };
        let v = desktop::call_desktop(&self.client, &self.link, cmd, json!({ "platform": platform })).await?;
        let _ = self.sync_instances().await;
        Ok(v)
    }

    /// 人工接管 / 归还（桌面端页面点击）。
    pub fn take_over(&self, platform: &str) -> Result<Value, String> {
        let mut az = self.authz.lock().unwrap();
        let v = az.take_over(platform)?;
        Ok(v)
    }
    pub fn give_back(&self, platform: &str) -> Result<Value, String> {
        let mut az = self.authz.lock().unwrap();
        let v = az.give_back(platform)?;
        Ok(v)
    }
    pub fn confirm_account(&self, platform: &str) -> Result<Value, String> {
        let mut az = self.authz.lock().unwrap();
        let acc = az.confirm_account(platform)?;
        Ok(json!({ "ok": true, "platform": platform, "accountId": acc }))
    }

    /// 账号探测（系统管理员操作，不经成员权限）：在指定平台实例内执行固定只读脚本 account_identity，
    /// 让服务端知道当前页面上登录的是哪个账号，供「确认当前账号」按钮使用。绝不授予成员任何业务能力。
    pub async fn probe_account(&self, platform: &str) -> Value {
        if !crate::config::PLATFORMS.contains(&platform) {
            return json!({ "ok": false, "code": "platform-unknown", "missing_reason": "platform 只能是 bili 或 douyin" });
        }
        if desktop::call_desktop(&self.client, &self.link, "instances", json!({})).await.is_err() {
            return json!({ "ok": false, "code": "desktop-offline", "missing_reason": "桌面端媒体实例管理器未注册（桌面端离线）" });
        }
        let script = match adapters::build_script(platform, "account_identity", &json!({})) {
            Ok(s) => s,
            Err(e) => return json!({ "ok": false, "code": "unsupported-op", "missing_reason": e }),
        };
        let res = match desktop::call_desktop(&self.client, &self.link, "eval", json!({ "platform": platform, "script": script })).await {
            Ok(v) => {
                let raw = v.get("result").and_then(|x| x.as_str()).unwrap_or("");
                adapters::parse_eval_result(raw)
            }
            Err((code, msg)) => return json!({ "ok": false, "code": code, "missing_reason": msg }),
        };
        if res.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            return json!({
                "ok": false,
                "code": res.get("code").cloned().unwrap_or(json!("adapter-failed")),
                "missing_reason": res.get("missing_reason").cloned().unwrap_or(json!("没能从当前页面读到账号")),
            });
        }
        let data = res.get("data").cloned().unwrap_or(Value::Null);
        let reported = data.get("accountId").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if reported.is_empty() {
            return json!({ "ok": false, "code": "not-logged-in", "missing_reason": "页面没有返回稳定账号 ID" });
        }
        {
            let mut az = self.authz.lock().unwrap();
            if let Some(inst) = az.instances.get_mut(platform) {
                let confirmed_now = inst.confirmed_account.as_deref() == Some(reported.as_str());
                inst.account = Some(reported.clone());
                if !confirmed_now && inst.confirmed_account.is_some() && inst.confirmed_account.as_deref() != Some(reported.as_str()) {
                    // 账号确实变了：撤销确认与任何 AI 租约，等待重新确认
                    inst.confirmed_account = None;
                    inst.operator = crate::authz::Operator::None;
                    inst.lease_version += 1;
                    inst.page_epoch += 1;
                }
            }
        }
        json!({ "ok": true, "platform": platform, "accountId": reported, "name": data.get("name").cloned().unwrap_or(json!("")) })
    }

    pub fn decide(&self, cmd: &Command) -> Decision {
        let cfg = self.cfg.lock().unwrap().clone();
        let mut az = self.authz.lock().unwrap();
        az.decide(&cfg, cmd)
    }

    pub fn approvals_json(&self) -> Value {
        let az = self.authz.lock().unwrap();
        let list: Vec<Value> = az.approvals.values().map(|a| json!({
            "id": a.id, "member": a.member, "platform": a.platform.as_str(), "instance": a.instance,
            "epoch": a.epoch, "action": a.action, "summary": a.summary, "status": a.status,
            "createdAt": a.created_at, "decidedAt": a.decided_at,
        })).collect();
        json!({ "ok": true, "approvals": list })
    }

    pub fn decide_approval(&self, id: &str, allow: bool) -> Result<Value, String> {
        let mut az = self.authz.lock().unwrap();
        // 仅 pending 可决定；拒绝后同动作再要求 → open_approval 会新建
        let a = az.decide_approval(id, allow)?;
        Ok(json!({ "ok": true, "approval": { "id": a.id, "status": a.status, "decidedAt": a.decided_at } }))
    }

    pub fn audit_json(&self, limit: usize) -> Value {
        let az = self.authz.lock().unwrap();
        let n = az.audit.len();
        let start = n.saturating_sub(limit.max(1).min(500));
        json!({ "ok": true, "count": n, "items": az.audit[start..].to_vec() })
    }

    // ---------- 业务操作（media_call 的核心） ----------

    /// 统一的业务调用：授权裁决 → 桌面端执行固定脚本 → 归一化结果。
    /// `view` 是调用方当前看到的 (leaseVersion, pageEpoch)；批准请求允许它先于实际授权。
    pub async fn business_call(&self, member: &str, platform: Platform, op: &str, args: &Value, view: Option<(u64, u64)>, approval_id: Option<&str>, task: Option<&str>) -> Value {
        let p = platform.as_str();
        let queue = self.lock_for(p);
        let _queue = queue.lock().await;
        // 先同步一次实例快照（账号/URL/分区/在线），保证裁决基于最新状态
        let _ = self.sync_instances().await;
        let (point, params_for_auth, summary) = match self.prepare_op(p, op, args) {
            Ok(v) => v,
            Err(reason) => return json!({ "ok": false, "code": "bad-args", "missing_reason": reason }),
        };
        let params_hash = stable_hash(&params_for_auth.to_string());
        let _ = point;
        if let Some(task_id) = task {
            // 任务令牌属后续阶段：P1 拒绝显式任务，避免误以为已实现
            if !task_id.trim().is_empty() {
                return json!({ "ok": false, "code": "task-unsupported", "missing_reason": "P1 不支持任务令牌" });
            }
        }
        let (lease, epoch) = match view {
            Some((l, e)) => (l, e),
            None => {
                let cur = { let az = self.authz.lock().unwrap(); az.instance(p).map(|i| (i.lease_version, i.page_epoch)) };
                match cur {
                    Some(x) => x,
                    None => return json!({ "ok": false, "code": "instance-missing" }),
                }
            }
        };
        let cmd = Command { member: member.to_string(), platform, instance: p.to_string(), action: op.to_string(), params_hash, lease_version: lease, page_epoch: epoch, approval_id: approval_id.map(String::from), summary };
        let decision = self.decide(&cmd);
        if !decision.allowed {
            let mut out = json!({ "ok": false, "code": decision.code, "missing_reason": decision.message, "platform": p, "op": op });
            if let Some(a) = decision.approval_id {
                out["approvalId"] = json!(a);
            }
            let snap = { let az = self.authz.lock().unwrap(); az.instance(p).map(|i| (i.lease_version, i.page_epoch)) };
            if let Some((l, e)) = snap {
                out["leaseVersion"] = json!(l);
                out["pageEpoch"] = json!(e);
            }
            return out;
        }
        let (lease_now, epoch_now) = { let az = self.authz.lock().unwrap(); az.instance(p).map(|i| (i.lease_version, i.page_epoch)).unwrap_or((0, 0)) };
        // 执行固定脚本
        let script = match adapters::build_script(p, op, &params_for_auth) {
            Ok(s) => s,
            Err(e) => return json!({ "ok": false, "code": "unsupported-op", "missing_reason": e }),
        };
        let res = match desktop::call_desktop(&self.client, &self.link, "eval", json!({ "platform": p, "script": script })).await {
            Ok(v) => {
                let raw = v.get("result").and_then(|x| x.as_str()).unwrap_or("");
                adapters::parse_eval_result(raw)
            }
            Err((code, msg)) => return json!({ "ok": false, "code": code, "missing_reason": msg }),
        };
        let ok = res.get("ok").and_then(|v| v.as_bool()) == Some(true);
        let data = res.get("data").cloned().unwrap_or(Value::Null);
        // 账号核验：业务回包若带 accountId，必须与当前已确认账号一致
        if ok && (op == "account_identity") {
            let reported = data.get("accountId").and_then(|v| v.as_str()).unwrap_or("");
            let mut az = self.authz.lock().unwrap();
            if let Some(inst) = az.instances.get_mut(p) {
                if inst.account.as_deref() != Some(reported) {
                    let same_as_confirmed = inst.confirmed_account.as_deref() == Some(reported);
                    inst.account = if reported.is_empty() { None } else { Some(reported.to_string()) };
                    inst.page_epoch += 1;
                    if !same_as_confirmed {
                        if matches!(inst.operator, crate::authz::Operator::Ai(_)) {
                            inst.operator = crate::authz::Operator::None;
                            inst.lease_version += 1;
                        }
                    }
                }
            }
        }
        if ok {
            let mut out = json!({
                "ok": true, "platform": p, "op": op,
                "source": "bili-web-session" ,
                "observedAt": chrono::Utc::now().to_rfc3339(),
                "data": data,
                "leaseVersion": lease_now, "pageEpoch": epoch_now,
            });
            if p == "douyin" { out["source"] = json!("douyin-page-dom"); }
            if op == "current_frame" {
                let mut frame = out["data"].take();
                let Some(bytes) = frame.get_mut("dataBase64").map(Value::take) else {
                    return json!({"ok":false,"code":"frame-missing"});
                };
                let bind = crate::shots::ShotBind {
                    member:member.to_owned(),session:"default".into(),target:format!("{p}:video"),
                    view:json!({"width":frame["width"],"height":frame["height"]}),
                };
                match self.issue_shot(&bind, &json!({"dataBase64":bytes})) {
                    Ok((sid,expires)) => {
                        frame.as_object_mut().unwrap().remove("dataBase64");
                        frame["screenshotId"]=json!(sid);
                        frame["expiresAt"]=json!(expires);
                        out["action"]=json!("screenshot");
                        out["data"]=frame;
                    }
                    Err((code,msg))=>return json!({"ok":false,"code":code,"missing_reason":msg}),
                }
            }
            if let Some(cur) = res.get("cursor") { out["cursor"] = cur.clone(); }
            if let Some(par) = res.get("partial") { out["partial"] = par.clone(); }
            if let Some(d) = out.get("data").cloned() {
                if let Some(c) = d.get("cursor").cloned() { out["cursor"] = c; }
                if let Some(c) = d.get("contentId").cloned() { out["contentId"] = c; }
            }
            out
        } else {
            json!({
                "ok": false,
                "code": res.get("code").cloned().unwrap_or(json!("adapter-failed")),
                "missing_reason": res.get("missing_reason").cloned().unwrap_or(json!("页面适配器没有拿到数据")),
                "platform": p, "op": op,
                "source": if p == "bili" { "bili-web-session" } else { "douyin-page-dom" },
            })
        }
    }

    /// 参数白名单与稳定摘要（用于授权与批准绑定）。
    fn prepare_op(&self, platform: &str, op: &str, args: &Value) -> Result<(&'static str, Value, String), String> {
        let Some(point) = required_point(op) else { return Err(format!("未知操作 {op}")) };
        if op.starts_with("p4:") {
            // P4 扩展只读查询：走独立闸门（默认全部 unverified → 拒绝），不经 P1 的 3 个只读白名单。
            return self.prepare_p4_op(platform, op, args);
        }
        if matches!(op, "current_frame" | "current_subtitles") {
            let params = crate::online::prepare(platform, op, args)?;
            return Ok((point, params, format!("{platform} {op}")));
        }
        if !adapters::supports(platform, op) {
            return Err(format!("{platform} 适配器在 P1 不支持 {op}"));
        }
        let clean = |k: &str| -> Result<Option<String>, String> {
            match args.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s)) => match adapters::clean_param(s) {
                    Some(c) => Ok(Some(c)),
                    None => Err(format!("参数 {k} 含非法字符或为空")),
                },
                _ => Err(format!("参数 {k} 必须是字符串")),
            }
        };
        match op {
            "account_identity" => Ok((point, json!({}), "读取当前平台账号身份".into())),
            "video_detail" => {
                let key = if platform == "bili" { "bvid" } else { "itemId" };
                let id = clean(key)?.ok_or_else(|| format!("缺少 {key}"))?;
                let norm = if platform == "bili" {
                    // 只接受 BV 号开头的标准形式
                    if !(id.starts_with("BV") && id.len() == 12) { return Err("bvid 不合法（应为 BV+10 位）".into()); }
                    json!({ "bvid": id })
                } else {
                    if !(id.len() >= 8 && id.chars().all(|c| c.is_ascii_digit())) { return Err("itemId 不合法（应为纯数字作品 id）".into()); }
                    json!({ "itemId": id })
                };
                let sum = format!("查看{} {} 的作品详情", if platform == "bili" { "B 站" } else { "抖音" }, id);
                Ok((point, norm, sum))
            }
            "comments_list" => {
                let key = if platform == "bili" { "bvid" } else { "itemId" };
                let id = clean(key)?.ok_or_else(|| format!("缺少 {key}"))?;
                let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(10).clamp(1, 50);
                let cursor = match args.get("cursor") {
                    None | Some(Value::Null) => 0u64,
                    Some(Value::String(s)) => s.parse::<u64>().map_err(|_| "cursor 不合法")?,
                    Some(Value::Number(n)) => n.as_u64().ok_or("cursor 不合法")?,
                    _ => return Err("cursor 不合法".into()),
                };
                let norm = if platform == "bili" {
                    if !(id.starts_with("BV") && id.len() == 12) { return Err("bvid 不合法（应为 BV+10 位）".into()); }
                    json!({ "bvid": id, "limit": limit, "cursor": cursor })
                } else {
                    if !(id.len() >= 8 && id.chars().all(|c| c.is_ascii_digit())) { return Err("itemId 不合法（应为纯数字作品 id）".into()); }
                    json!({ "itemId": id, "limit": limit, "cursor": cursor })
                };
                let sum = format!("读取 {} 的一级评论（limit={}）", id, limit);
                Ok((point, norm, sum))
            }
            _ => Err(format!("未知操作 {op}")),
        }
    }

    /// P4 查询的参数规范化（与 P1 同一套白名单）。op 形如 "p4:search"。
    fn prepare_p4_op(&self, platform: &str, op: &str, args: &Value) -> Result<(&'static str, Value, String), String> {
        let cap = op.strip_prefix("p4:").unwrap_or("");
        let Some(point) = crate::p4::find(platform, cap).map(|c| c.permission_point) else { return Err(format!("{platform} 没有登记扩展能力 {cap}")) };
        // 只接受只读查询类（recommend_feed/search/danmaku 等 public_browse 点的）；写/互动类归 interact/publish，不在 P1 只读通路里
        if point != "public_browse" { return Err(format!("扩展能力 {cap} 不是只读查询，不属于只读通路")); }
        let clean = |k: &str| -> Result<Option<String>, String> {
            match args.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s)) => (if k == "keyword" { adapters::clean_keyword(s) } else { adapters::clean_param(s) }).map(Some).ok_or(format!("参数 {k} 含非法字符或为空")),
                _ => Err(format!("参数 {k} 必须是字符串")),
            }
        };
        let (norm, sum) = match cap {
            "search" => { let kw = clean("keyword")?.ok_or("缺少 keyword")?; (json!({"keyword": kw,"page":args["page"].as_u64().unwrap_or(1).clamp(1,50)}), format!("{platform} 搜索：{kw}")) }
            "recommend_feed" => (json!({}), format!("{platform} 推荐流")),
            "danmaku" if platform == "bili" => { let cid = clean("cid")?.ok_or("缺少 cid")?; (json!({"cid": cid}), "B 站弹幕".to_string()) }
            other => return Err(format!("扩展能力 {other} 的只读查询脚本尚未实现（p4-not-implemented）")),
        };
        Ok((point, norm, sum))
    }

    /// P4 只读扩展查询：权限（public_browse allow）→ 能力登记 → 只读范围 → 验证状态闸门。
    /// 默认（真实站点未验证）一律 capability-unverified，不发起任何页面脚本/网络请求。
    /// 仅当设置隔离环境变量 MEDIA_P4_SYNTHETIC_QUERIES=1 时，才在已实现固定只读脚本的能力上、
    /// 对**当前页面**执行同源只读查询（用于合成端点隔离回归）；结果显式标 syntheticRegression=true。
    pub async fn p4_readonly_call(&self, member: &str, platform: Platform, cap: &str, args: &Value) -> Value {
        let p = platform.as_str();
        let (enabled, paused) = { let c = self.cfg.lock().unwrap(); c.platforms.get(p).map(|x| (x.enabled, x.paused)).unwrap_or((false, false)) };
        let policy = { let c = self.cfg.lock().unwrap(); c.permissions(p, member, "public_browse").as_str().to_string() };
        if policy != "allow" { return json!({"ok": false, "code": "policy-deny", "missing_reason": format!("成员 {member} 在 {p} 没有公开内容浏览权限"), "capability": cap}); }
        let Some(c) = crate::p4::find(p, cap) else { return json!({"ok": false, "code": "capability-unknown", "missing_reason": format!("{p} 没有登记 {cap}")}) };
        if c.permission_point != "public_browse" { return json!({"ok": false, "code": "p4-not-readonly", "missing_reason": "互动/发布类能力不提供只读查询通路", "capability": cap}); }
        if !enabled { return json!({"ok": false, "code": "platform-disabled", "missing_reason": "该平台已关闭模块"}); }
        if paused { return json!({"ok": false, "code": "paused", "missing_reason": "平台已暂停自动化"}); }
        // 脚本模板存在 = 可实现；但真实可用仍需验证闸门
        let script = match adapters::build_p4_script(p, cap, args) {
            Ok(s) => s,
            Err(e) if e == "p4-not-implemented" => return json!({"ok": false, "code": "p4-not-implemented", "missing_reason": format!("能力 {cap} 的只读查询脚本尚未实现"), "capability": cap}),
            Err(e) => return json!({"ok": false, "code": "bad-args", "missing_reason": e, "capability": cap}),
        };
        let synthetic = crate::p4::synthetic_queries_enabled() && crate::p4::synthetic_ready(p, cap);
        if !synthetic {
            return json!({"ok": false, "code": c.failure_code, "missing_reason": format!("能力 {cap}（{p}）尚未在真实站点验证：只读脚本已实现模板，但默认不发起真实调用；未取得可信结果前不返回数据"), "capability": cap, "verification": "unverified"});
        }
        // 合成隔离回归：只对已确认账号、在线实例执行固定脚本（同 P1 的安全前置）
        let _ = self.sync_instances().await;
        let ok_pre = { let az = self.authz.lock().unwrap(); az.instances.get(p).map(|i| i.alive && i.account_confirmed()).unwrap_or(false) };
        if !ok_pre { return json!({"ok": false, "code": "account-or-instance-not-ready", "missing_reason": "需要实例在线且账号已确认", "capability": cap}); }
        let res = match desktop::call_desktop(&self.client, &self.link, "eval", json!({ "platform": p, "script": script })).await {
            Ok(v) => { let raw = v.get("result").and_then(|x| x.as_str()).unwrap_or(""); adapters::parse_eval_result(raw) }
            Err((code, msg)) => return json!({"ok": false, "code": code, "missing_reason": msg, "capability": cap}),
        };
        if res.get("ok").and_then(|v| v.as_bool()) == Some(true) {
            json!({"ok": true, "platform": p, "capability": cap, "syntheticRegression": true, "verifiedOnRealSite": false, "source": "synthetic-p4-script", "data": res.get("data").cloned().unwrap_or(Value::Null), "observedAt": chrono::Utc::now().to_rfc3339()})
        } else {
            json!({"ok": false, "code": res.get("code").cloned().unwrap_or(json!("p4-query-failed")), "missing_reason": res.get("missing_reason").cloned().unwrap_or(json!("页面没有返回可解析数据")), "platform": p, "capability": cap})
        }
    }

    /// media_ops：返回当前成员在指定平台的能力、参数、限制与不可用原因（动态，基于当前配置与实例状态）。
    pub async fn ops_for(&self, member: &str, platform: Option<&str>) -> Value {
        let _ = self.sync_instances().await;
        let cfg = self.cfg.lock().unwrap().clone();
        let az = self.authz.lock().unwrap();
        let platforms: Vec<&str> = match platform {
            Some(p) if config::PLATFORMS.contains(&p) => vec![p],
            Some(_) => return json!({ "ok": false, "code": "platform-unknown", "missing_reason": "平台只能是 bili 或 douyin" }),
            None => config::PLATFORMS.to_vec(),
        };
        let mut out = serde_json::Map::new();
        for p in platforms {
            let pc = cfg.platforms.get(p).cloned().unwrap_or_default();
            let inst = az.instances.get(p).cloned();
            let policy_for = |point: &str| cfg.permissions(p, member, point).as_str();
            let mut ops = Vec::new();
            if pc.enabled {
                for op in (if p == "douyin" { adapters::DOUYIN_OPS } else { adapters::BILI_OPS }).iter() {
                    let Some(point) = required_point(op) else { continue };
                    let policy = policy_for(point);
                    let mut available = true;
                    let mut reasons: Vec<&'static str> = Vec::new();
                    if pc.paused && op.starts_with("p4:") {available=false; reasons.push("paused");}
                    if policy == "deny" { available = false; reasons.push("policy-deny"); }
                    if !inst.as_ref().map(|i| i.alive).unwrap_or(false) { available = false; reasons.push("desktop-offline"); }
                    if !inst.as_ref().map(|i| i.account_confirmed()).unwrap_or(false) { available = false; reasons.push("account-unconfirmed"); }
                    let args_desc: Value = match *op {
                        "p4:search" => json!({"keyword":"搜索词","page?":"1..50"}),
                        "current_frame" => json!({"作品":if p=="bili" {"bvid"} else {"itemId"},"maxWidth?":"160..1280"}),
                        "current_subtitles" => json!({"作品":if p=="bili" {"bvid"} else {"itemId"},"language?":"语言代码"}),
                        "video_detail" | "comments_list" if p == "bili" => json!({"bvid": "BV...", "limit?": "1..50", "cursor?": "字符串游标"}),
                        "video_detail" | "comments_list" => json!({"itemId": "纯数字作品 id", "limit?": "1..50", "cursor?": "字符串游标"}),
                        _ => json!({}),
                    };
                    ops.push(json!({
                        "op": op, "permissionPoint": point, "policy": policy,
                        "available": available, "unavailableReasons": reasons,
                        "args": if *op == "account_identity" { json!({}) } else { args_desc },
                        "note": if pc.paused && *op != "account_identity" && *op != "video_detail" && *op != "comments_list" { "平台暂停中" } else { "" },
                    }));
                }
            }
            let mut unavailable: Vec<&'static str> = Vec::new();
            if !pc.enabled { unavailable.push("platform-disabled"); }
            if !inst.as_ref().map(|i| i.alive).unwrap_or(false) { unavailable.push("desktop-offline"); }
            if !inst.as_ref().map(|i| i.account.is_some()).unwrap_or(false) { unavailable.push("not-logged-in-or-unknown"); }
            if inst.as_ref().map(|i| i.account.is_some() && !i.account_confirmed()).unwrap_or(false) { unavailable.push("account-unconfirmed"); }
            out.insert(p.to_string(), json!({
                "enabled": pc.enabled, "paused": pc.paused,
                "policy": {
                    "public_browse": policy_for("public_browse"),
                    "page_control": policy_for("page_control"),
                    "interact": policy_for("interact"),
                    "private_content": policy_for("private_content"),
                },
                "ops": ops,
                "account": {"accountId": inst.as_ref().and_then(|i| i.account.clone()), "confirmed": inst.as_ref().map(|i| i.account_confirmed()).unwrap_or(false)},
                "instance": inst.as_ref().map(|i| i.public_json()),
                "unavailableReasons": unavailable,
            }));
        }
        json!({ "ok": true, "member": member, "platforms": out, "phase": "P1+P4-readonly-verified(+P2/P3 engines)",
            "capabilities": {
                "structured_read": ["account_identity", "video_detail", "comments_list", "current_subtitles"],
                "page_control": {"observe": ["snapshot", "screenshot", "current_frame", "scroll", "hover"], "act": ["click", "type", "press", "drag"]},
                // 已并入 media_call：B 站 p4:search / p4:recommend_feed（真实网页会话实测通过）、两平台 current_subtitles / current_frame（本地 Chromium 实测通过；线上未验）。
                // 其余扩展能力只在 p4 登记表里标未验证、默认拒绝；私信/评论事件源与发送仍未接入。
                "not_available_as_media_call_ops": ["messages", "send_message", "video_watch", "publish", "delete", "recommend_dynamic_live_favorite_interact_creation", "p4:danmaku", "p4:douyin:search", "p4:douyin:recommend_feed", "p4:interact_like", "p4:creation"],
            },
            "stages": {
                "P1": {"status": "real-site-partial", "note": "B 站登录/作品详情/一级评论已用真实 WebView2 只读实测（脱敏记录在主库 local/data/media/bili-readcheck.json）；推荐/搜索实测；弹幕脚本已修（XML/毫秒）未实测；抖音仅合成 DOM 验证，/user/self 本人标记与 canonical 稳定 ID 实测"},
                "P2": {"status": "engine-only-synthetic", "note": "值班闭环状态机+HTTP /api/p2/*；唤醒经 shared wake::deliver_wake purpose=media 投给唯一成员，无绑定排队、不回退办公室；真实私信/评论事件源与发送回执未接，禁真实收发"},
                "P3": {"status": "local-browser-verified", "note": "合成素材字幕/取帧/转录+本地视频 ffmpeg 提帧通过；新增 online.rs current_frame/current_subtitles（当前页面已加载媒体/原生字幕，本地 Chromium 实测像素与字幕；线上自定义字幕、受限画面、ASR 未验）"},
                "P4": {"status": "readonly-partial-verified", "note": "B 站 search/recommend_feed 已实测并接入 media_call（p4:*）；其余能力未验证默认拒绝；仅 MEDIA_P4_SYNTHETIC_QUERIES=1 隔离回归在合成端点执行并标 syntheticRegression"},
            },
            "notes": ["已实测的只读查询经 media_call（p4:search/p4:recommend_feed）走常规权限/审计/会话检查；未验证能力仍 capability-unverified", "B 站账号/详情/评论已在真实网页会话实测；抖音仅合成页验证（/user/self 实测不限），严格只读、不改账号、不触发真实唤醒"] })
    }

    /// 业务操作的默认入口（供 HTTP 层调用）：通过 media_call 的 op 集合校验。
    pub async fn media_call(&self, member: &str, body: &Value) -> Value {
        let Some(platform_s) = body.get("platform").and_then(|v| v.as_str()) else {
            return json!({ "ok": false, "code": "bad-args", "missing_reason": "缺少 platform（bili 或 douyin）" });
        };
        let Some(platform) = Platform::parse(platform_s) else {
            return json!({ "ok": false, "code": "platform-unknown", "missing_reason": "platform 只能是 bili 或 douyin" });
        };
        let Some(op) = body.get("op").and_then(|v| v.as_str()) else {
            return json!({ "ok": false, "code": "bad-args", "missing_reason": "缺少 op" });
        };
        if let Some(cap) = op.strip_prefix("p4:") {
            // 已实测的只读查询进入常规授权、审计与会话版本检查。
            if !adapters::supports(platform_s,op) || crate::p4::synthetic_queries_enabled() {
                let args = body.get("args").cloned().unwrap_or_else(|| json!({}));
                return self.p4_readonly_call(member, platform, cap, &args).await;
            }
        }
        if !adapters::supports(platform_s, op) {
            let mut out = json!({ "ok": false, "code": "unsupported-op", "missing_reason": format!("{platform_s} 适配器在 P1 不支持 {op}") });
            // 未实现的能力要如实说明不在 P1，而不是含糊失败
            if matches!(op, "messages" | "send_message" | "video_watch" | "publish" | "delete" | "search") {
                out["phase"] = json!("P2+ 未实现");
            }
            return out;
        }
        let args = body.get("args").cloned().unwrap_or_else(|| json!({}));
        if !args.is_object() {
            return json!({ "ok": false, "code": "bad-args", "missing_reason": "args 必须是对象" });
        }
        let view = match (body.get("leaseVersion").and_then(|v| v.as_u64()), body.get("pageEpoch").and_then(|v| v.as_u64())) {
            (Some(l), Some(e)) => Some((l, e)),
            _ => None,
        };
        let approval = body.get("approvalId").and_then(|v| v.as_str());
        let task = body.get("taskId").and_then(|v| v.as_str());
        self.business_call(member, platform, op, &args, view, approval, task).await
    }

    pub async fn browser_control(&self, member: &str, body: &Value) -> Value {
        let Some(platform_s) = body.get("platform").and_then(|v| v.as_str()) else {
            return json!({ "ok": false, "code": "bad-args", "missing_reason": "缺少 platform（bili 或 douyin）" });
        };
        let Some(platform) = Platform::parse(platform_s) else {
            return json!({ "ok": false, "code": "platform-unknown", "missing_reason": "platform 只能是 bili 或 douyin" });
        };
        let Some(action) = body.get("action").and_then(|v| v.as_str()) else {
            return json!({ "ok": false, "code": "bad-args", "missing_reason": "缺少 action" });
        };
        if required_point(action).is_none() || matches!(action, "account_identity" | "video_detail" | "comments_list" | "current_frame" | "current_subtitles" | "media_ops_query") {
            return json!({ "ok": false, "code": "unsupported-action", "missing_reason": format!("browser_control 不接受动作 {action}；提交/发送/发布不在通用页面控制里") });
        }
        // 目标实例：必须是该平台自己的实例（参数里的 instance 只能等于平台名）
        if let Some(inst) = body.get("instance").and_then(|v| v.as_str()) {
            if inst != platform_s {
                return json!({ "ok": false, "code": "instance-mismatch", "missing_reason": "只允许操作所选平台自己的实例，不能跨实例" });
            }
        }
        let args = body.get("args").cloned().unwrap_or_else(|| json!({}));
        let params_norm = normalize_page_args(action, &args);
        let params_hash = match &params_norm {
            Ok(v) => stable_hash(&v.to_string()),
            Err(reason) => return json!({ "ok": false, "code": "bad-args", "missing_reason": reason }),
        };
        let queue = self.lock_for(platform_s);
        let _queue = queue.lock().await;
        let _ = self.sync_instances().await;
        let (lease, epoch) = match (body.get("leaseVersion").and_then(|v| v.as_u64()), body.get("pageEpoch").and_then(|v| v.as_u64())) {
            (Some(l), Some(e)) => (l, e),
            _ => {
                let cur = { let az = self.authz.lock().unwrap(); az.instance(platform_s).map(|i| (i.lease_version, i.page_epoch)) };
                match cur {
                    Some(x) => x,
                    None => return json!({ "ok": false, "code": "instance-missing" }),
                }
            }
        };
        let summary = match action {
            "snapshot" => "读取当前页面的可访问元素快照（只读）".to_string(),
            "screenshot" => "截取当前页面画面（只读）".to_string(),
            "scroll" => format!("滚动当前页面（{}）", args.get("deltaY").and_then(|v| v.as_i64()).unwrap_or(0)),
            "hover" => format!("将指针悬停到 {}", args.get("selector").and_then(|v| v.as_str()).unwrap_or("?")),
            "click" => format!("点击 {}", args.get("selector").and_then(|v| v.as_str()).unwrap_or("?")),
            "type" => format!("向 {} 输入文本", args.get("selector").and_then(|v| v.as_str()).unwrap_or("?")),
            "press" => format!("按键 {}", args.get("key").and_then(|v| v.as_str()).unwrap_or("?")),
            "drag" => "拖拽".to_string(),
            _ => action.to_string(),
        };
        let cmd = Command {
            member: member.to_string(), platform, instance: platform_s.to_string(),
            action: action.to_string(), params_hash, lease_version: lease, page_epoch: epoch,
            approval_id: body.get("approvalId").and_then(|v| v.as_str()).map(String::from), summary,
        };
        let decision = self.decide(&cmd);
        if !decision.allowed {
            let mut out = json!({ "ok": false, "code": decision.code, "missing_reason": decision.message, "platform": platform_s, "action": action });
            if let Some(a) = decision.approval_id {
                out["approvalId"] = json!(a);
            }
            let snap = { let az = self.authz.lock().unwrap(); az.instance(platform_s).map(|i| (i.lease_version, i.page_epoch)) };
            if let Some((l, e)) = snap {
                out["leaseVersion"] = json!(l);
                out["pageEpoch"] = json!(e);
            }
            return out;
        }
        let (lease_now, epoch_now) = { let az = self.authz.lock().unwrap(); az.instance(platform_s).map(|i| (i.lease_version, i.page_epoch)).unwrap_or((0, 0)) };
        let params = params_norm.unwrap();
        let res = match action {
            "snapshot" => desktop::call_desktop(&self.client, &self.link, "snapshot", json!({"platform": platform_s})).await,
            "screenshot" => desktop::call_desktop(&self.client, &self.link, "screenshot", json!({"platform": platform_s})).await,
            other => {
                // click / type / press / scroll / hover / drag：只有决策已放行（策略 allow，或 ask 且已消耗一次性批准）才会到这里；
                // 页面分区、平台暂停、人工接管、租约与 epoch 已在 decide 里取交集判定。
                // 只允许作用在当前已确认账号的 public 分区（桌面端再校验一次页面分区与目标存在），动作后回读实际结果。
                let human = { let az = self.authz.lock().unwrap(); az.instance(platform_s).map(|i| matches!(i.operator, crate::authz::Operator::Human)).unwrap_or(false) };
                let _ = human;
                desktop::call_desktop(&self.client, &self.link, "page_action", json!({"platform": platform_s, "action": other, "params": params, "zone": "public", "leaseVersion": lease_now, "pageEpoch": epoch_now})).await
            }
        };
        match res {
            Ok(v) => {
                if action == "screenshot" {
                    // 签发截图记录：绑定成员/会话/目标/视口/缩放/DPI/偏移/有效期；字节只留在服务内存供本人取回。
                    let bind = crate::shots::ShotBind {
                        member: member.to_string(),
                        session: body.get("session").and_then(|x| x.as_str()).map(String::from).unwrap_or_else(|| "default".to_string()),
                        target: format!("{platform_s}:{platform_s}"),
                        view: body.get("viewport").cloned().unwrap_or(json!({})),
                    };
                    match self.issue_shot(&bind, &v) {
                        Ok((sid, expires_at)) => {
                            let mut data = v.clone();
                            // 截图字节只留在服务内存里按 ID 取回，绝不随 browser_control 结果原样回给模型（避免重复返回/撑爆上下文）
                            if let Some(o) = data.as_object_mut() { o.remove("dataBase64"); o.remove("sha256"); }
                            data["screenshotId"] = json!(sid);
                            data["expiresAt"] = json!(expires_at);
                            json!({ "ok": true, "platform": platform_s, "action": action, "observedAt": chrono::Utc::now().to_rfc3339(), "leaseVersion": lease_now, "pageEpoch": epoch_now, "data": data })
                        }
                        Err((code, msg)) => json!({ "ok": false, "code": code, "missing_reason": msg, "platform": platform_s, "action": action }),
                    }
                } else {
                    json!({ "ok": true, "platform": platform_s, "action": action, "observedAt": chrono::Utc::now().to_rfc3339(), "leaseVersion": lease_now, "pageEpoch": epoch_now, "data": v })
                }
            }
            Err((code, msg)) => json!({ "ok": false, "code": code, "missing_reason": msg, "platform": platform_s, "action": action }),
        }
    }

    /// 签发一条截图记录（内部）：校验字节是合法 PNG、未超上限，绑定归属后只存在内存里。
    fn issue_shot(&self, bind: &crate::shots::ShotBind, desktop_data: &Value) -> Result<(String, i64), (String, String)> {
        let raw = match desktop_data.get("dataBase64").and_then(|v| v.as_str()) {
            Some(b64) if !b64.is_empty() => b64.to_string(),
            _ => {
                // 兼容只回文件名的桌面实现：仅允许读服务数据根下 media/cache/shots/<纯文件名>
                let file = desktop_data.get("file").and_then(|v| v.as_str()).unwrap_or("");
                if file.is_empty() || file.contains('/') || file.contains('\\') || file.contains("..") {
                    return Err(("capture-failed".into(), "桌面端没有返回截图字节".into()));
                }
                let p = self.data_root.join("media").join("cache").join("shots").join(file);
                match std::fs::read(&p) {
                    Ok(b) if !b.is_empty() => crate::shots::b64_encode(&b),
                    _ => return Err(("capture-failed".into(), "桌面端没有返回截图字节".into())),
                }
            }
        };
        let bytes = crate::shots::b64_decode(&raw).ok_or_else(|| ("capture-failed".to_string(), "截图数据不是合法 Base64".to_string()))?;
        crate::shots::validate_png(&bytes).map_err(|e| ("capture-failed".to_string(), e))?;
        let (w, h) = crate::shots::png_size(&bytes).unwrap_or((0, 0));
        let seq = { let mut g = self.shot_seq.lock().unwrap(); *g += 1; *g };
        let now = chrono::Utc::now().timestamp_millis();
        let ttl_ms: i64 = std::env::var("MEDIA_SHOT_TTL_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(120_000);
        let id = format!("shot-{}-{}", seq, stable_hash(&format!("{}:{}:{}", bind.member, now, raw.len())));
        let rec = crate::shots::ShotRecord::new(id.clone(), bind, now + ttl_ms, w, h, &bytes);
        {
            let mut g = self.shots.lock().unwrap();
            // 只保留最近 64 条；顺手清掉过期的
            g.retain(|_, r| r.expires_at_ms >= now);
            if g.len() >= 64 {
                if let Some(k) = g.keys().min_by_key(|k| g[*k].created_at_ms).cloned() { g.remove(&k); }
            }
            g.insert(id.clone(), rec);
        }
        Ok((id, now + ttl_ms))
    }

    /// 取回本人刚签发的截图（内部；供 MCP 层按策略生成图片块 / JPEG 文本回退）。
    pub fn fetch_shot(&self, member: &str, id: &str) -> Value {
        let now = chrono::Utc::now().timestamp_millis();
        let mut g = self.shots.lock().unwrap();
        let Some(rec) = g.get(id) else { return json!({"ok": false, "code": "screenshot-unknown", "missing_reason": "没有这张截图记录（可能已过期、已使用或从未签发）"}); };
        if rec.member != member { return json!({"ok": false, "code": "cross-member", "missing_reason": "这张截图不是签发给当前成员的"}); }
        if now > rec.expires_at_ms { g.remove(id); return json!({"ok": false, "code": "screenshot-expired", "missing_reason": "截图记录已过期，请重新截图"}); }
        let bytes = match crate::shots::b64_decode(&rec.data_b64) { Some(b) => b, None => return json!({"ok": false, "code": "bad-image-data", "missing_reason": "截图记录损坏"}) };
        json!({"ok": true, "id": rec.id, "member": rec.member, "session": rec.session, "target": rec.target, "width": rec.width, "height": rec.height,
               "viewportWidth": rec.viewport.width, "viewportHeight": rec.viewport.height, "scale": rec.viewport.scale, "dpi": rec.viewport.dpi,
               "offsetX": rec.viewport.offset_x, "offsetY": rec.viewport.offset_y, "expiresAt": rec.expires_at_ms, "mimeType": "image/png", "bytes": bytes.len(), "dataBase64": rec.data_b64})
    }
}

impl crate::authz::Instance {
    pub fn account_confirmed(&self) -> bool {
        self.account.is_some() && self.confirmed_account == self.account
    }
}

fn stable_hash(s: &str) -> String {
    // FNV-1a 64-bit：稳定、无外部依赖，仅用于把动作参数绑定到批准单
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

/// 页面动作参数的规范化与校验（P1 只对合成页面开放读取类动作；动作类仅人工接管时由桌面端执行）。
fn normalize_page_args(action: &str, args: &Value) -> Result<Value, String> {
    let sel = |required: bool| -> Result<Option<String>, String> {
        match args.get("selector") {
            None | Some(Value::Null) if !required => Ok(None),
            Some(Value::String(s)) => {
                let t = s.trim();
                if t.is_empty() || t.len() > 120 {
                    return Err("selector 不能为空或过长".into());
                }
                Ok(Some(t.to_string()))
            }
            _ => Err("缺少 selector".into()),
        }
    };
    match action {
        "snapshot" | "screenshot" => Ok(json!({})),
        "scroll" => Ok(json!({ "deltaY": args.get("deltaY").and_then(|v| v.as_i64()).unwrap_or(0).clamp(-4000, 4000) })),
        "hover" | "click" => Ok(json!({ "selector": sel(true)? })),
        "type" => {
            let s = sel(true)?.unwrap();
            let text = args.get("text").and_then(|v| v.as_str()).ok_or("缺少 text")?;
            if text.chars().count() > 200 {
                return Err("text 过长（上限 200 字）".into());
            }
            Ok(json!({ "selector": s, "text": text }))
        }
        "press" => {
            let key = args.get("key").and_then(|v| v.as_str()).unwrap_or("");
            if !["Enter", "Escape", "Tab", "Backspace"].contains(&key) {
                return Err("P1 只允许 Enter/Escape/Tab/Backspace".into());
            }
            Ok(json!({ "key": key }))
        }
        "drag" => {
            let x1 = args.get("fromX").and_then(|v| v.as_f64()).ok_or("缺少 fromX")?;
            let y1 = args.get("fromY").and_then(|v| v.as_f64()).ok_or("缺少 fromY")?;
            let x2 = args.get("toX").and_then(|v| v.as_f64()).ok_or("缺少 toX")?;
            let y2 = args.get("toY").and_then(|v| v.as_f64()).ok_or("缺少 toY")?;
            Ok(json!({ "fromX": x1, "fromY": y1, "toX": x2, "toY": y2 }))
        }
        _ => Err(format!("未知页面动作：{action}")),
    }
}

#[allow(dead_code)]
fn _assert_send_futures(svc: &Arc<MediaService>, body: &Value) {
    fn is_send<T: Send>(_: &T) {}
    is_send(&svc.business_call("m", Platform::Bili, "account_identity", &json!({}), None, None, None));
    is_send(&svc.browser_control("m", body));
    is_send(&svc.media_call("m", body));
    is_send(&svc.ops_for("m", None));
    is_send(&svc.sync_instances());
    is_send(&svc.set_instance_running("bili", true));
}