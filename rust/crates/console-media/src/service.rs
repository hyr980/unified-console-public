//! 媒体服务的业务核心：配置 + 授权状态机 + 桌面控制通道。

#[path = "assigned.rs"]
mod assigned;
use crate::adapters;
use crate::authz::{required_point, required_point_on, Authz, Command, Decision, Platform};
use crate::config::{self, MediaConfig};
use crate::desktop::{self, DesktopLink};
use serde_json::{json, Value};
use std::collections::BTreeMap;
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
    /// 本地语音转写（SenseVoice）独立可选组件安装状态。
    pub asr_state: Arc<Mutex<crate::online::local_asr::AsrInstallState>>,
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
            client: reqwest::Client::builder().timeout(Duration::from_secs(45)).build().unwrap_or_else(|_| reqwest::Client::new()),
            started_at: chrono::Utc::now().timestamp_millis(),
            op_locks: [Arc::new(tokio::sync::Mutex::new(())), Arc::new(tokio::sync::Mutex::new(()))],
            shots: Mutex::new(std::collections::HashMap::new()),
            shot_seq: Mutex::new(0),
            p2: Mutex::new({
                let mut engine = crate::p2::P2Engine::open(&data_root_clone);
                if let Err(e) = engine.recover_startup(chrono::Utc::now().timestamp_millis()) {
                    eprintln!("media recovery persistence failed: {e}");
                }
                engine
            }),
            p3: Mutex::new(crate::p3::Understanding::new()),
            asr_state: Arc::new(Mutex::new(crate::online::local_asr::AsrInstallState::default())),
        }
    }

    pub async fn asr_status(&self, verify_imports: bool) -> Value {
        crate::online::local_asr::inspect_status(&self.data_root, &self.asr_state, verify_imports).await
    }

    pub fn asr_install(&self, custom_model_url: Option<String>) -> Result<Value, (&'static str, String)> {
        crate::online::local_asr::start_install(self.data_root.clone(), self.asr_state.clone(), custom_model_url)
    }

    pub fn asr_uninstall(&self) -> Result<Value, (&'static str, String)> {
        crate::online::local_asr::uninstall(&self.data_root, &self.asr_state)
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
    ///   - **本人账号（ownerUid/ownerUids）不能经通用配置直接改**：新增或替换本人 ID 必须经 `/api/owner/bind`（服务端核验平台稳定 ID 一致）
    ///     或服务端内部核验后写入；这里只允许「纯移除」（清空）或原样回传，避免绕过核验与换号清理。
    pub fn update_config(&self, patch: &Value, roster: Option<&[String]>) -> Result<Value, String> {
        self.apply_config(patch, roster, None)
    }

    /// 内部实现：`verified_owner_ids` 为服务端已核验通过的本人账号（仅 `/api/owner/bind` 传入）。
    fn apply_config(&self, patch: &Value, roster: Option<&[String]>, verified_owner_ids: Option<&Value>) -> Result<Value, String> {
        self.apply_config_with_invalidation(patch, roster, verified_owner_ids).map(|(v, _)| v)
    }

    /// 同 apply_config，但把本人账号变化引发的作废计数如实返回（供 owner_bind 回报）。
    fn apply_config_with_invalidation(&self, patch: &Value, roster: Option<&[String]>, verified_owner_ids: Option<&Value>) -> Result<(Value, Value), String> {
        let _g = self.cfg_lock.lock().map_err(|_| "config lock poisoned".to_string())?;
        // 记录补丁前的本人账号快照：通用配置「纯移除」也算绑定变化，需要走换号清理。
        let owner_before: BTreeMap<String, Vec<String>> = {
            let c = self.cfg.lock().unwrap();
            c.platforms.iter().map(|(k, pc)| (k.clone(), pc.owner_ids())).collect()
        };
        let (out, resets) = self.apply_config_inner(patch, roster, verified_owner_ids)?;
        // 本人账号集合发生变化（绑定 / 纯移除）→ 作废旧待发任务、待审批单、AI 会话与群 @ 保持；投稿旧批准退回 planned。
        let owner_after: BTreeMap<String, Vec<String>> = {
            let c = self.cfg.lock().unwrap();
            c.platforms.iter().map(|(k, pc)| (k.clone(), pc.owner_ids())).collect()
        };
        let now = chrono::Utc::now().timestamp_millis();
        let mut invalidation = serde_json::Map::new();
        for (p, before) in &owner_before {
            let after = owner_after.get(p).cloned().unwrap_or_default();
            let mut a = before.clone(); a.sort(); a.dedup();
            let mut b = after.clone(); b.sort(); b.dedup();
            if a != b {
                let pending = { let mut eng = self.p2.lock().unwrap(); eng.invalidate_for_account_change(p, "owner-changed", now) };
                let (approvals, sessions) = { let mut az = self.authz.lock().unwrap(); (az.revoke_all_pending(p), az.revoke_operator_lease(p)) };
                let creation_reset = resets[p];
                invalidation.insert(p.clone(), json!({"pendingTasks": pending, "approvals": approvals, "sessions": sessions, "creationApprovals": creation_reset}));
            }
        }
        Ok((out, Value::Object(invalidation)))
    }

    fn apply_config_inner(&self, patch: &Value, roster: Option<&[String]>, verified_owner_ids: Option<&Value>) -> Result<(Value, BTreeMap<String,usize>), String> {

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
            // 通用配置入口不允许新增/替换本人账号：只放行「原样不变」或「纯移除」（null/空数组/只删不增）。
            let current_owner_ids = pc.owner_ids();
            let verified_for_platform = verified_owner_ids
                .and_then(|v| v.as_array())
                .and_then(|a| a.iter().find(|x| x.get("platform").and_then(|v| v.as_str()) == Some(pname.as_str())))
                .and_then(|x| x.get("ids").and_then(|v| v.as_array()))
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect::<Vec<_>>());
            if verified_for_platform.is_none() {
                if let Some(uid) = pv.get("ownerUid") {
                    let requested: Option<String> = match uid {
                        Value::Null => None,
                        Value::String(s) if s.trim().is_empty() => None,
                        Value::String(s) if crate::config::valid_owner_id_for(pname, s) => Some(s.clone()),
                        _ => return Err(format!("{}", crate::config::owner_id_format_hint(pname))),
                    };
                    match requested {
                        Some(id) if current_owner_ids.iter().any(|x| x == &id) => {} // 原样回传：无变化，允许
                        Some(_) => return Err(format!("本人账号新增或替换必须经平台核验后绑定（POST /api/owner/bind），不能通过通用配置直接设置：{pname}")),
                        None => {
                            // 纯移除：清空单个 ownerUid；若 ownerUids 里还有其它账号，则移除第一个（ownerUid 对应的那个）。
                            if let Some(removed) = pc.owner_ids().first().cloned() {
                                pc.owner_uids.retain(|x| x != &removed);
                            }
                            pc.owner_uid = pc.owner_uids.first().cloned();
                        }
                    }
                }
                if let Some(arr) = pv.get("ownerUids") {
                    let requested: Vec<String> = match arr {
                        Value::Null => Vec::new(),
                        Value::Array(items) => {
                            let mut out = Vec::new();
                            for it in items {
                                let Some(s) = it.as_str() else { return Err("ownerUids 必须是字符串数组".into()) };
                                let s = s.trim();
                                if !crate::config::valid_owner_id_for(pname, s) {
                                    return Err(crate::config::owner_id_format_hint(pname).to_string());
                                }
                                if !out.iter().any(|x| x == s) {
                                    out.push(s.to_string());
                                }
                            }
                            out
                        }
                        _ => return Err("ownerUids 必须是字符串数组".into()),
                    };
                    let adds = requested.iter().any(|x| !current_owner_ids.iter().any(|c| c == x));
                    if adds {
                        return Err(format!("本人账号新增或替换必须经平台核验后绑定（POST /api/owner/bind），不能通过通用配置直接设置：{pname}"));
                    }
                    // 纯移除（只删不增）：生效，并按「绑定变化」作废旧待发/审批/会话/群保持。
                    pc.owner_uids = requested;
                    pc.owner_uid = pc.owner_uids.first().cloned();
                }
            } else {
                // 仅 /api/owner/bind：服务端已核验新增/替换 ID（平台稳定 ID 一致），写入完整列表。
                let list = verified_for_platform.unwrap();
                pc.owner_uids = list.clone();
                pc.owner_uid = list.first().cloned();
            }
            if let Some(b) = pv.get("coinEnabled").and_then(|v| v.as_bool()) {
                if pname != "bili" && b {
                    return Err("投币只支持 B 站平台".into());
                }
                pc.coin_enabled = b;
            }
            if let Some(n) = pv.get("coinDailyLimit") {
                let Some(v) = n.as_i64() else { return Err("coinDailyLimit 必须是整数（-1=不限，0=不允许）".into()) };
                pc.coin_daily_limit = v.clamp(-1, 100_000);
            }
            if let Some(ix) = pv.get("interaction").and_then(|v| v.as_object()) {
                // 互动策略：按策略范围/分类保存的键值正本（布尔/数值/字符串）；只接受可序列化标量，避免塞入任意结构。
                for (k, v) in ix {
                    if k.len() > 120 { return Err("interaction 键过长".into()); }
                    if !(v.is_boolean() || v.is_number() || v.is_string() || v.is_null()) {
                        return Err(format!("interaction[{k}] 必须是标量值"));
                    }
                }
                pc.interaction = Value::Object(ix.clone());
            } else if let Some(ix) = pv.get("interactionPatch").and_then(|v| v.as_object()) {
                // 增量补丁：null 表示删除该键。
                let mut cur = pc.interaction.as_object().cloned().unwrap_or_default();
                for (k, v) in ix {
                    if k.len() > 120 { return Err("interaction 键过长".into()); }
                    if v.is_null() {
                        cur.remove(k);
                    } else if v.is_boolean() || v.is_number() || v.is_string() {
                        cur.insert(k.clone(), v.clone());
                    } else {
                        return Err(format!("interactionPatch[{k}] 必须是标量值或 null"));
                    }
                }
                pc.interaction = Value::Object(cur);
            }
            if let Some(mode) = pc.interaction.get("interaction//通用限制/超限处理") {
                if !matches!(mode.as_str(), Some("拦截" | "通知" | "申请审批")) {
                    return Err("超限处理须为拦截、通知或申请审批".into());
                }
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
        // Persist revocations before committing a new identity. Failed I/O leaves the old identity intact.
        let mut resets = BTreeMap::new();
        let previous = self.cfg.lock().unwrap().clone();
        for (p, next) in &cfg.platforms {
            let mut before = previous.platforms[p].owner_ids();
            let mut after = next.owner_ids();
            before.sort(); after.sort();
            if before != after {
                let n = crate::creation::invalidate_approvals_on_owner_change(&self.data_root, p, chrono::Utc::now().timestamp_millis())?;
                resets.insert(p.clone(), n);
            }
        }
        config::save(&self.data_root, &cfg)?;
        *self.cfg.lock().unwrap() = cfg.clone();
        let mut az = self.authz.lock().unwrap();
        az.on_config_changed(&cfg);
        Ok((self.config_json(), resets))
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
    /// 账号变化由 authz::report_page 撤销确认与 AI 租约（等待用户重新确认）；真正的作废旧待发/审批/投稿批准/群保持
    /// 在用户「确认当前账号」时统一执行（confirm_account），避免在轮询里重复清理与计数失真。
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
        let mut need_auto_probe: Vec<&'static str> = Vec::new();
        {
            let saved_confirmed: BTreeMap<String, Option<String>> = {
                let cfg = self.cfg.lock().unwrap();
                cfg.platforms.iter().map(|(k, v)| (k.clone(), v.confirmed_account.clone())).collect()
            };
            let mut az = self.authz.lock().unwrap();
            for p in ["bili", "douyin"] {
                let found = alive_platforms.iter().find(|(name, _)| name == p).map(|(_, v)| v.clone()).unwrap_or(Value::Null);
                let alive = found.get("alive").and_then(|v| v.as_bool()).unwrap_or(false);
                let url = found.get("url").and_then(|v| v.as_str()).unwrap_or("");
                let zone = found.get("zone").and_then(|v| v.as_str()).unwrap_or("public");
                let reported = found.get("accountId").and_then(|v| v.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
                let account_owned: Option<String> = match reported {
                    Some(a) => Some(a),
                    None => az.instances.get(p).and_then(|i| i.account.clone()),
                };
                az.report_page(p, url, zone, account_owned.as_deref(), alive);
                let saved = saved_confirmed.get(p).and_then(|o| o.as_deref());
                if let Some(inst) = az.instances.get_mut(p) {
                    if inst.confirmed_account.is_none() && saved.is_some() && inst.account.as_deref() == saved {
                        inst.confirmed_account = inst.account.clone();
                        inst.last_confirmed_account = inst.account.clone();
                    }
                    if alive && inst.account.is_none() && saved.is_some() && !url.is_empty() && url != "about:blank" {
                        need_auto_probe.push(p);
                    }
                }
            }
        }
        // 重启后若页面在线且此前用户已确认过该平台账号，自动静默探测一次（同号自动恢复确认，换号仍需人工确认）
        for p in need_auto_probe {
            let _ = self.probe_account(p).await;
        }
        let az = self.authz.lock().unwrap();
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
        let _g = self.cfg_lock.lock().map_err(|_| "config lock poisoned".to_string())?;
        let now = chrono::Utc::now().timestamp_millis();
        let account = {
            let az = self.authz.lock().unwrap();
            let inst = az.instance(platform).ok_or_else(|| "instance-missing".to_string())?;
            if inst.account.is_none() {
                return Err("account-unknown".into());
            }
            inst.account.clone()
        };
        // 首次确认（从未确认过）不算「换号」：不标 changed、不作废任何东西；与此前确认过的账号不同才是换号后重新确认。
        let last_confirmed = { self.authz.lock().unwrap().instance(platform).and_then(|i| i.last_confirmed_account.clone()) };
        let changed = matches!(&last_confirmed, Some(prev) if prev != account.as_deref().unwrap_or(""));
        let creation_reset = if changed {
            crate::creation::invalidate_approvals_on_owner_change(&self.data_root, platform, now)?
        } else { 0 };
        let acc = {
            let mut az = self.authz.lock().unwrap();
            if az.instance(platform).and_then(|i| i.account.as_ref()) != account.as_ref() { return Err("account-changed".into()); }
            az.confirm_account(platform)?
        };
        // 持久化已确认的稳定账号 ID，便于服务/UC 重启后同号自动恢复确认（换号仍会拦截要求重新确认）
        {
            let mut cfg = self.cfg.lock().unwrap();
            if let Some(pc) = cfg.platforms.get_mut(platform) {
                if pc.confirmed_account != acc {
                    pc.confirmed_account = acc.clone();
                    let _ = config::save(&self.data_root, &cfg);
                }
            }
        }
        let mut invalidated = json!({"pendingTasks": 0u64, "approvals": 0u64, "sessions": 0u64, "creationApprovals": 0u64});
        if changed {
            // 账号确实变化后重新确认：作废旧待发任务与群 @ 保持（invalidate_for_account_change 同时清群保持）、
            // 待批准单据、旧 AI 会话（confirm_account 已递增租约），并退回未提交的旧投稿批准。
            let pending = { let mut eng = self.p2.lock().unwrap(); eng.invalidate_for_account_change(platform, "account-reconfirm", now) };
            let approvals = { let mut az = self.authz.lock().unwrap(); az.revoke_all_pending(platform) };

            invalidated = json!({"pendingTasks": pending, "approvals": approvals, "sessions": 1u64, "creationApprovals": creation_reset});
        }
        let mut out = json!({ "ok": true, "platform": platform, "accountId": acc });
        if changed {
            out["changed"] = json!(true);
            out["previousAccount"] = json!(last_confirmed);
            out["account"] = json!(account);
            out["invalidated"] = invalidated;
        }
        Ok(out)
    }

    /// 读取设置里的称呼（<data_root>/office/address.json 的 term）；没有则「用户」。
    pub fn owner_label(&self) -> String {
        std::fs::read_to_string(self.data_root.join("office").join("address.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v.get("term").and_then(|t| t.as_str()).map(|s| s.trim().to_string()))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "用户".to_string())
    }

    /// 用平台可靠资料核验一个账号 ID 是否是本人：只认平台资料接口/DOM 给出的稳定 ID，不凭昵称或正文。
    /// B 站：固定只读脚本读取账号名片（mid）；抖音：页面当前账号 DOM 的 data-uid。任何不确定都返回 verified:false。
    pub async fn owner_verify(&self, platform: &str, account_id: &str) -> Value {
        let id = account_id.trim();
        // 平台账号稳定 ID：B 站为纯数字 UID；抖音账号 ID 可能是 sec_uid（字母数字下划线连字符）或纯数字，统一走字符白名单（≤200）。
        if !crate::config::valid_owner_id_for(platform, id) {
            return json!({"ok": false, "code": "bad-args", "missing_reason": crate::config::owner_id_format_hint(platform)});
        }
        let label = self.owner_label();
        let live = match self.platform_current_account(platform).await {
            Ok(v) => v,
            Err((code, msg)) => return json!({"ok": false, "code": code, "missing_reason": msg, "verified": false, "source": "none"}),
        };
        let Some(reported) = live else {
            return json!({"ok": true, "platform": platform, "accountId": id, "verified": false, "source": "none", "reason": "当前实例未登录或平台没有返回稳定账号 ID，无法核验，按外部处理"});
        };
        if reported != id {
            return json!({"ok": true, "platform": platform, "accountId": id, "verified": false, "source": "none", "reason": "当前登录账号的稳定 ID 与该 ID 不一致，核验不通过"});
        }
        json!({"ok": true, "platform": platform, "accountId": id, "verified": true, "source": "platform-profile", "label": label})
    }

    /// 读取平台当前登录账号的稳定 ID（平台可靠资料：B 站 nav 接口 / 抖音本人页 DOM 的稳定标识）。
    /// 返回 Ok(None) 表示未登录或平台没有给出稳定 ID；Err((code,msg)) 表示桌面离线/脚本失败等无法核验的情形。
    async fn platform_current_account(&self, platform: &str) -> Result<Option<String>, (String, String)> {
        if desktop::call_desktop(&self.client, &self.link, "instances", json!({})).await.is_err() {
            return Err(("desktop-offline".into(), "桌面端媒体实例管理器未注册（桌面端离线）".into()));
        }
        let script = adapters::build_script(platform, "account_identity", &json!({})).map_err(|e| ("unsupported-op".to_string(), e))?;
        let res = match desktop::call_desktop(&self.client, &self.link, "eval", json!({"platform": platform, "script": script})).await {
            Ok(v) => adapters::parse_eval_result(v.get("result").and_then(|x| x.as_str()).unwrap_or("")),
            Err((code, msg)) => return Err((code, msg)),
        };
        if res.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            return Ok(None);
        }
        let reported = res.get("data").and_then(|d| d.get("accountId")).and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        if reported.is_empty() { Ok(None) } else { Ok(Some(reported)) }
    }

    /// 绑定本人账号列表（可多个）：保存平台稳定 ID 到 platforms.<p>.ownerUids。
    /// 规则（仅本机内部凭条可调）：
    ///   - 严格校验平台稳定 ID 格式（B 站为纯数字 UID，抖音为合法稳定 ID，拒绝昵称/正文/非法字符）；
    ///   - 允许直接绑定用户的私人号 UID（不必与当前浏览器登录的运营号相同）；
    ///   - 绑定变更时作废旧待发任务（含投稿审批）/待审批单/AI 会话，并清空群 @ 保持，避免串号。
    pub async fn owner_bind(&self, platform: &str, owner_uids: &[String]) -> Result<Value, String> {
        let requested = crate::config::normalize_owner_ids(platform, owner_uids).map_err(|e| format!("bad-args：{e}"))?;
        let previous: Vec<String> = { self.cfg.lock().unwrap().platforms.get(platform).map(|p| p.owner_ids()).unwrap_or_default() };
        let verified = json!([{"platform": platform, "ids": requested}]);
        let (res, invalidation) = self.apply_config_with_invalidation(&json!({"platforms": {platform: {"ownerUids": requested}}}), None, Some(&verified))
            .map_err(|e| format!("config-rejected：{e}"))?;
        let _ = res;
        let after: Vec<String> = { self.cfg.lock().unwrap().platforms.get(platform).map(|p| p.owner_ids()).unwrap_or_default() };
        let mut a = previous.clone(); a.sort(); a.dedup();
        let mut b = after.clone(); b.sort(); b.dedup();
        let changed = a != b;
        let invalidated = invalidation.get(platform).cloned().unwrap_or_else(|| json!({"pendingTasks": 0u64, "approvals": 0u64, "sessions": 0u64, "creationApprovals": 0u64}));
        Ok(json!({"ok": true, "platform": platform, "ownerUids": after, "previousOwnerUids": previous, "changed": changed, "invalidated": invalidated}))
    }

    pub fn creation_list(&self, platform: Option<&str>) -> Value {
        let mut result = crate::creation::list(&self.data_root, platform);
        if let Some(items) = result["items"].as_array_mut() {
            for p in ["bili","douyin"] {
                if platform.is_some_and(|wanted|wanted!=p) {continue}
                let pending=match crate::outbound::pending_submissions(&self.data_root,p) {
                    Ok(ids)=>ids, Err(e)=>return json!({"ok":false,"code":e,"items":[]})
                };
                for t in items.iter_mut().filter(|t| t["platform"] == p &&
                    matches!(t["stage"].as_str(), Some("planned" | "uc-approved" | "upload-precheck"))) {
                    if t["id"].as_str().is_some_and(|id|pending.contains(id)) {
                        t["resultCode"]=json!("platform-receipt-unknown");
                        t["note"]=json!("提交结果未知，请在原账号创作中心核实，请勿重复提交");
                    }
                }
            }
        }
        result
    }
    pub fn creation_create(&self, platform: &str, title: &str, kind: &str, member: Option<&str>) -> Result<Value, String> {
        let _g = self.cfg_lock.lock().map_err(|_| "config lock poisoned".to_string())?;
        let now = chrono::Utc::now().timestamp_millis();
        crate::creation::create(&self.data_root, platform, title, kind, member, now)
    }
    pub fn creation_approve(&self, platform: &str, id: &str, allow: bool, member: Option<&str>) -> Result<Value, String> {
        let _g = self.cfg_lock.lock().map_err(|_| "config lock poisoned".to_string())?;
        crate::creation::approve(&self.data_root, platform, id, allow, member, chrono::Utc::now().timestamp_millis())
    }
    pub fn creation_submit(&self, platform: &str, id: &str) -> Result<Value, String> {
        let _g = self.cfg_lock.lock().map_err(|_| "config lock poisoned".to_string())?;
        crate::creation::submit(&self.data_root, platform, id, chrono::Utc::now().timestamp_millis())
    }
    pub fn creation_advance(&self, platform: &str, id: &str, to: &str, note: Option<&str>) -> Result<Value, String> {
        let _g = self.cfg_lock.lock().map_err(|_| "config lock poisoned".to_string())?;
        crate::creation::advance(&self.data_root, platform, id, to, note, chrono::Utc::now().timestamp_millis())
    }
    pub fn creation_sync(&self, platform: &str, id: &str) -> Result<Value, String> {
        // 回读平台审核状态需要受控浏览器进入创作中心读取实际页面；本模块不伪造回读结果，返回当前阶段与说明。
        let all = self.creation_list(Some(platform));
        if all["ok"]!=true {return Err(all["code"].to_string());}
        let Some(task) = all["items"].as_array().and_then(|a| a.iter().find(|t| t["id"] == id)).cloned() else {
            return Err("task-unknown：投稿任务不存在".into());
        };
        Ok(json!({"ok": true, "task": task, "synced": false, "code": "platform-readback-not-automated", "missing_reason": "平台审核状态回读需在创作中心页面人工/受控浏览器查看确认；此处只返回 UC 内记录"}))
    }
    pub fn creation_remove(&self, platform: &str, id: &str) -> Result<Value, String> {
        let _g = self.cfg_lock.lock().map_err(|_| "config lock poisoned".to_string())?;
        crate::creation::remove(&self.data_root, platform, id)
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
            let saved = self.cfg.lock().unwrap().platforms.get(platform).and_then(|pc| pc.confirmed_account.clone());
            let mut az = self.authz.lock().unwrap();
            if let Some(inst) = az.instances.get_mut(platform) {
                let confirmed_now = inst.confirmed_account.as_deref() == Some(reported.as_str());
                inst.account = Some(reported.clone());
                if inst.confirmed_account.is_none() && saved.as_deref() == Some(reported.as_str()) {
                    inst.confirmed_account = Some(reported.clone());
                    inst.last_confirmed_account = Some(reported.clone());
                } else if !confirmed_now && inst.confirmed_account.is_some() && inst.confirmed_account.as_deref() != Some(reported.as_str()) {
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

    fn outbound_refused(&self, cmd: &Command, reason: &str) -> Value {
        let p = cmd.platform.as_str();
        let cfg = self.cfg.lock().unwrap();
        let mode = cfg.platforms[p].interaction["interaction//通用限制/超限处理"].as_str().unwrap_or("拦截");
        let mut az = self.authz.lock().unwrap();
        let limit = matches!(reason, "daily-or-window-limit" | "hard-limit" | "cooldown" | "reply-limit-reached" | "reply-limit-paused" | "reply-cooldown" | "reply-limit-not-configured");
        let notify = limit && matches!(mode, "通知" | "申请审批");
        let mut result = json!({"ok":false, "code":"outbound-denied", "missing_reason": if reason=="hard-limit" {"daily-or-window-limit"} else {reason}});
        let mut audit_code = if notify { "quota-notified" } else { reason };
        if limit { result["retry"] = json!(false); }
        if reason == "daily-or-window-limit" && mode == "申请审批"
            && az.instance(p).is_some_and(|i| i.page_epoch == cmd.page_epoch) {
            let a = az.open_scoped(cmd, true);
            audit_code = "quota-approval";
            result["code"] = json!("approval-required");
            result["approvalId"] = json!(a.id);
            result["leaseVersion"] = json!(az.instance(p).map(|i| i.lease_version));
            result["pageEpoch"] = json!(cmd.page_epoch);
            result["quotaExceeded"] = json!(true);
        }
        if let Some(row) = az.audit.iter_mut().rev().find(|r| r.allowed && r.member == cmd.member && r.platform == p && r.action == cmd.action) {
            row.allowed = false;
            row.code = audit_code.into();
            if let Some(id) = result["approvalId"].as_str() { row.approval_id = Some(id.into()); }
        }
        result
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
        if let Err((code,msg))=self.sync_instances().await {
            if crate::authz::is_write_action(op) {return json!({"ok":false,"code":code,"missing_reason":msg});}
        }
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
        // B 站当前视频/分集操作（已获授权后）：只读核对作品详情与分集 cid（view 接口的 pages），
        // 把该分集的 cid 并入参数，后续播放器选择与取帧/片段都按同一 cid 校验。失败直接返回明确原因，不假成功。
        let mut params_for_auth = params_for_auth;
        if p == "bili" && matches!(op, "current_frame" | "current_subtitles" | "current_audio_text" | "video_seek" | "video_watch" | "video_clip" | "video_storyboard") {
            match self.hydrate_bili_segment(&mut params_for_auth).await {
                Ok(()) => {}
                Err((code, msg)) => return json!({ "ok": false, "code": code, "missing_reason": msg, "platform": p, "op": op }),
            }
        }
        // 执行固定脚本
        if op == "video_watch" {
            return self.run_video_watch(p, member, &params_for_auth, lease_now, epoch_now).await;
        }
        if op=="current_audio_text" && !crate::online::local_asr::ready(&self.data_root) {
            return json!({"ok":false,"code":"asr-unconfigured","missing_reason":"本机未安装或未配置离线语音转写组件（可在设置页一键安装）"});
        }
        let mut dispatch = params_for_auth.clone();
        if matches!(op,"assigned_tasks"|"dm_read"|"dm_reply") {
            match self.member_inbox(p,member,op,&mut dispatch){
                Ok(Some(result))=>return result,
                Err(code)=>return json!({"ok":false,"code":code}),
                Ok(None)=>{}
            }
        }
        // Only an approval already consumed by this successful decision can lift a soft cap.
        let quota_once = cmd.approval_id.as_ref().is_some_and(|id| self.authz.lock().unwrap()
            .approvals.get(id).is_some_and(|a| a.quota && a.status == "used"));
        let toggle=matches!(op,"interact_like"|"interact_favorite");
        if toggle {
            dispatch["requestId"]=json!(format!("toggle:{op}:{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()));
            if let Err(reason)=self.reserve_outbound(p,op,member,&mut dispatch,quota_once){
                return self.outbound_refused(&cmd, &reason);
            }
        }
        let script = if op=="dm_read" {
            crate::outbound::script(p,op,&dispatch)
        } else if crate::outbound::OPS.contains(&op) {
            let mut v=dispatch.clone();
            if let Err(reason)=self.reserve_outbound(p,op,member,&mut v,quota_once) {
                return self.outbound_refused(&cmd, &reason);
            }
            if op=="dm_reply"{
                if let Err(code)=self.begin_reply(p,member,&v){
                    let _=crate::outbound::release_refused(&self.data_root,p,op,&v,"task-not-sent");
                    let mut error = self.outbound_refused(&cmd, &code);
                    error["code"] = json!(code);
                    return error;
                }
                if v["synthetic"]==true {
                    return json!({"ok":true,"platform":p,"op":op,"source":"synthetic-source",
                        "data":{"taskId":v["taskId"],"synthetic":true,"sent":false,"state":"sending","receipt":"pending"}});
                }
            }
            if p=="douyin" && v["targetType"]=="dm" && v["account"].is_null() {
                v["account"]=json!(self.authz.lock().unwrap().instance(p).and_then(|i|i.confirmed_account.clone()));
            }
            if op=="chat_attachment"{
                let att_path = v["path"].as_str().unwrap_or("");
                let att_kind = v["kind"].as_str().unwrap_or("");
                if let Err(reason) = crate::outbound::validate_attachment_file(std::path::Path::new(att_path), att_kind) {
                    return json!({"ok":false,"code":"attachment-invalid","missing_reason":reason,"retry":false});
                }


                return match desktop::call_desktop(&self.client,&self.link,"page_action",json!({"platform":p,"action":op,"params":v,"leaseVersion":lease_now,"pageEpoch":epoch_now})).await {
                    Ok(data)=>json!({"ok":true,"platform":p,"op":op,"source":"page-dom","data":data,"unverified":true}),
                    Err((code,msg))=>json!({"ok":false,"code":code,"missing_reason":msg,"retry":false})
                };
            }
            crate::outbound::script(p,op,&v)
        } else if matches!(op, "interact_like" | "interact_favorite") {
            // 互动写：必须走 build_interact_script（不进只读模板 build_script），且只有授权裁决放行后才会到这一步。
            match adapters::build_interact_script(p, op, &params_for_auth) {
                Ok(s) => s,
                Err(e) => return json!({ "ok": false, "code": "unsupported-op", "missing_reason": e }),
            }
        } else {
            match adapters::build_script(p, op, &params_for_auth) {
                Ok(s) => s,
                Err(e) => return json!({ "ok": false, "code": "unsupported-op", "missing_reason": e }),
            }
        };
        let (eval_timeout_ms, http_timeout) = eval_timeouts_for(op, &params_for_auth);
        let mut eval_args = json!({ "platform": p, "script": script });
        if let Some(ms) = eval_timeout_ms {
            eval_args["timeoutMs"] = json!(ms);
        }
        let res = match desktop::call_desktop_with_timeout(&self.client, &self.link, "eval", eval_args, http_timeout).await {
            Ok(v) => {
                let raw = v.get("result").and_then(|x| x.as_str()).unwrap_or("");
                adapters::parse_eval_result(raw)
            }
            Err((code, msg)) => return json!({ "ok": false, "code": code, "missing_reason": msg }),
        };
        let ok = res.get("ok").and_then(|v| v.as_bool()) == Some(true);
        let data = res.get("data").cloned().unwrap_or(Value::Null);
        if op=="current_audio_text" {
            if !ok {return json!({"ok":false,"code":res["code"],"missing_reason":res["missing_reason"]})}
            let text=match crate::online::local_asr::transcribe(&self.data_root,&params_for_auth,&data).await {
                Ok(v)=>v,
                Err(code)=>return json!({"ok":false,"code":code,"missing_reason":"本地转写未完成，未返回音频"})
            };
            let still_valid=self.authz.lock().unwrap().instance(p).is_some_and(|i| i.alive && i.lease_version==lease_now && i.page_epoch==epoch_now && i.account.is_some() && i.confirmed_account==i.account);
            if !still_valid {return json!({"ok":false,"code":"stale-page"})}
            return json!({"ok":true,"platform":p,"op":op,"source":"local-sensevoice","data":text,"leaseVersion":lease_now,"pageEpoch":epoch_now});
        }
        let unchanged=toggle && data["alreadyActive"]==true;
        if unchanged || (!ok && (toggle || crate::outbound::OPS.contains(&op))) {
            let code=if unchanged{"already-active"}else{res["code"].as_str().unwrap_or("")};
            if let Err(e)=crate::outbound::release_refused(&self.data_root,p,op,&dispatch,code) {
                return json!({"ok":false,"code":"reservation-retained","missing_reason":e,"originalCode":code});
            }
        }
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
            if matches!(op, "current_frame" | "video_storyboard") {
                let mut frame = out["data"].take();
                let Some(bytes) = frame.get_mut("dataBase64").map(Value::take) else {
                    return json!({"ok":false,"code":"frame-missing"});
                };
                let target = if op == "video_storyboard" { format!("{p}:video-storyboard") } else { format!("{p}:video") };
                let bind = crate::shots::ShotBind {
                    member:member.to_owned(),session:"default".into(),target,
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
            } else if op == "video_clip" {
                let mut clip = out["data"].take();
                let mime = clip.get("mimeType").and_then(Value::as_str).unwrap_or("video/webm").to_string();
                let Some(b64) = clip.get_mut("dataBase64").map(Value::take).and_then(|v| v.as_str().map(str::to_string)) else {
                    return json!({"ok":false,"code":"clip-empty"});
                };
                let bind = crate::shots::ShotBind {
                    member: member.to_owned(), session: "default".into(), target: format!("{p}:video-clip"),
                    view: json!({}),
                };
                match self.issue_clip(&bind, &mime, &b64) {
                    Ok((cid, expires, byte_len)) => {
                        if let Some(obj) = clip.as_object_mut() {
                            obj.remove("dataBase64");
                            obj.insert("clipId".into(), json!(cid));
                            obj.insert("expiresAt".into(), json!(expires));
                            obj.insert("mimeType".into(), json!(mime));
                            obj.insert("bytes".into(), json!(byte_len));
                        }
                        out["data"] = clip;
                    }
                    Err((code, msg)) => return json!({"ok": false, "code": code, "missing_reason": msg}),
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

    /// 连续分段观看（循环取帧 + 可选本地语音转写），页面切换/换号/接管/出错时立即安全停止并返回已采集段。
    async fn run_video_watch(&self, p: &str, member: &str, params: &Value, lease_now: u64, epoch_now: u64) -> Value {
        let key = if p == "bili" { "bvid" } else { "itemId" };
        let content_id = params[key].as_str().unwrap_or("").to_string();
        let total_segments = params["segments"].as_u64().unwrap_or(2).clamp(1, 6);
        let seconds = params["seconds"].as_u64().unwrap_or(5).clamp(2, 8);
        let max_width = params["maxWidth"].as_u64().unwrap_or(480).clamp(160, 1280);
        let include_audio = params["includeAudio"].as_bool().unwrap_or(true);
        let composite = params["composite"].as_bool().unwrap_or(true);
        let asr_ready = crate::online::local_asr::ready(&self.data_root);
        let source = if p == "bili" { "bili-web-session" } else { "douyin-page-dom" };

        let mut segments = Vec::new();
        let mut raw_frames: Vec<(u64, f64, String, Value, Value)> = Vec::new();
        let mut stopped_reason: Option<String> = None;
        let mut prev_end_sec = -1.0_f64;

        for idx in 0..total_segments {
            if idx > 0 {
                let _ = self.sync_instances().await;
            }
            let still_valid = {
                let az = self.authz.lock().unwrap();
                let cfg = self.cfg.lock().unwrap();
                let paused = cfg.platforms.get(p).map(|x| x.paused).unwrap_or(false);
                !paused && az.instance(p).is_some_and(|i| {
                    i.alive
                        && i.lease_version == lease_now
                        && i.page_epoch == epoch_now
                        && i.account.is_some()
                        && i.confirmed_account == i.account
                        && !matches!(i.operator, crate::authz::Operator::Human)
                })
            };
            if !still_valid {
                stopped_reason = Some("page-or-state-changed".into());
                break;
            }

            // 1) 取当前视频帧（带上分集与 cid，逐段复核页面仍是同一作品同一分集）
            let mut frame_args = json!({ (key): content_id, "maxWidth": max_width });
            for k in ["page", "cid", "aid", "pageCount"] {
                if let Some(v) = params.get(k) { frame_args[k] = v.clone(); }
            }
            let frame_script = match crate::online::build_script(p, "current_frame", &frame_args) {
                Ok(s) => s,
                Err(e) => {
                    stopped_reason = Some(e);
                    break;
                }
            };
            let frame_res = match desktop::call_desktop(&self.client, &self.link, "eval", json!({ "platform": p, "script": frame_script })).await {
                Ok(v) => adapters::parse_eval_result(v.get("result").and_then(|x| x.as_str()).unwrap_or("")),
                Err((code, _)) => {
                    stopped_reason = Some(code);
                    break;
                }
            };
            if frame_res.get("ok").and_then(Value::as_bool) != Some(true) {
                let code = frame_res.get("code").and_then(Value::as_str).unwrap_or("frame-missing");
                stopped_reason = Some(code.to_string());
                break;
            }
            let mut frame = frame_res.get("data").cloned().unwrap_or(Value::Null);
            if frame.get("contentId").and_then(Value::as_str) != Some(content_id.as_str()) {
                stopped_reason = Some("wrong-video".into());
                break;
            }
            let Some(bytes_str) = frame.get_mut("dataBase64").map(Value::take).and_then(|v| v.as_str().map(str::to_string)) else {
                stopped_reason = Some("frame-missing".into());
                break;
            };
            let frame_at = frame["atSec"].as_f64().unwrap_or(0.0);
            let fw = frame["width"].clone();
            let fh = frame["height"].clone();
            raw_frames.push((idx + 1, frame_at, bytes_str, fw.clone(), fh.clone()));
            let mut seg = json!({
                "index": idx + 1,
                "atSec": frame_at,
                "width": fw,
                "height": fh,
            });

            // 2) 可选本地语音转写
            if include_audio && asr_ready {
                let mut audio_args = json!({ (key): content_id, "seconds": seconds });
                for k in ["page", "cid", "aid", "pageCount"] {
                    if let Some(v) = params.get(k) { audio_args[k] = v.clone(); }
                }
                let audio_script = match crate::online::build_script(p, "current_audio_text", &audio_args) {
                    Ok(s) => s,
                    Err(e) => {
                        seg["audioError"] = json!(e);
                        segments.push(seg);
                        stopped_reason = Some("audio-script-failed".into());
                        break;
                    }
                };
                let (audio_timeout_ms, audio_http_timeout) = eval_timeouts_for("current_audio_text", &audio_args);
                let mut audio_eval_args = json!({ "platform": p, "script": audio_script });
                if let Some(ms) = audio_timeout_ms {
                    audio_eval_args["timeoutMs"] = json!(ms);
                }
                let audio_res = match desktop::call_desktop_with_timeout(&self.client, &self.link, "eval", audio_eval_args, audio_http_timeout).await {
                    Ok(v) => adapters::parse_eval_result(v.get("result").and_then(|x| x.as_str()).unwrap_or("")),
                    Err((code, _)) => {
                        seg["audioError"] = json!(code);
                        segments.push(seg);
                        stopped_reason = Some("audio-eval-failed".into());
                        break;
                    }
                };
                if audio_res.get("ok").and_then(Value::as_bool) == Some(true) {
                    let audio_data = audio_res.get("data").cloned().unwrap_or(Value::Null);
                    match crate::online::local_asr::transcribe(&self.data_root, &audio_args, &audio_data).await {
                        Ok(tr) => {
                            let at = tr["atSec"].as_f64().unwrap_or(frame_at);
                            let end = tr["endSec"].as_f64().unwrap_or(at);
                            if prev_end_sec >= 0.0 && at + 0.25 < prev_end_sec {
                                seg["audioWarning"] = json!("timeline-rewound");
                                segments.push(seg);
                                stopped_reason = Some("timeline-changed".into());
                                break;
                            }
                            prev_end_sec = end;
                            seg["atSec"] = json!(at);
                            seg["endSec"] = json!(end);
                            seg["text"] = tr["text"].clone();
                            seg["language"] = tr["language"].clone();
                            seg["audioSource"] = json!("local-sensevoice");
                        }
                        Err(code) => {
                            seg["audioError"] = json!(code);
                        }
                    }
                } else {
                    let code = audio_res.get("code").and_then(Value::as_str).unwrap_or("audio-capture-failed");
                    seg["audioError"] = json!(code);
                }
            } else if include_audio && !asr_ready {
                seg["audioSkipped"] = json!("asr-unconfigured");
                if idx + 1 < total_segments {
                    tokio::time::sleep(Duration::from_secs(seconds)).await;
                }
            } else if idx + 1 < total_segments {
                tokio::time::sleep(Duration::from_secs(seconds)).await;
            }

            segments.push(seg);
        }

        if segments.is_empty() {
            return json!({
                "ok": false,
                "code": stopped_reason.unwrap_or_else(|| "video-watch-failed".into()),
                "missing_reason": "未能采集到有效视频片段（请确认当前页正在播放目标作品）",
                "platform": p,
                "op": "video_watch",
                "source": source,
            });
        }

        let completed = stopped_reason.is_none() && segments.len() as u64 == total_segments;
        // 默认（composite=true 且 ≥2 帧）把已采帧拼成 1 张带时间戳的网格总览图一次返回；
        // 若拼图不可用（如页面中途切走）、单帧或显式 composite=false，则自动回退逐段独立 screenshotId。
        let mut composite_shot: Option<(String, i64, Value)> = None;
        if composite && raw_frames.len() >= 2 {
            let stitch_input: Vec<(u64, f64, String)> = raw_frames
                .iter()
                .map(|(i, at, b64, _, _)| (*i, *at, b64.clone()))
                .collect();
            let stitch_width = (max_width * 2).clamp(960, 1440);
            let stitch_script = crate::online::build_stitch_script(&content_id, stitch_width, &stitch_input);
            if let Ok(v) = desktop::call_desktop(&self.client, &self.link, "eval", json!({ "platform": p, "script": stitch_script })).await {
                let parsed = adapters::parse_eval_result(v.get("result").and_then(|x| x.as_str()).unwrap_or(""));
                if parsed.get("ok").and_then(Value::as_bool) == Some(true) {
                    if let Some(d) = parsed.get("data") {
                        if let Some(b64) = d.get("dataBase64").and_then(Value::as_str) {
                            let bind = crate::shots::ShotBind {
                                member: member.to_owned(),
                                session: "default".into(),
                                target: format!("{p}:video-watch-grid"),
                                view: json!({ "width": d["width"], "height": d["height"] }),
                            };
                            if let Ok((sid, expires)) = self.issue_shot(&bind, &json!({ "dataBase64": b64 })) {
                                composite_shot = Some((
                                    sid,
                                    expires,
                                    json!({
                                        "cols": d["cols"],
                                        "rows": d["rows"],
                                        "width": d["width"],
                                        "height": d["height"],
                                    }),
                                ));
                            }
                        }
                    }
                }
            }
        }
        if composite_shot.is_none() {
            for (seg, (_, _, b64, fw, fh)) in segments.iter_mut().zip(raw_frames.iter()) {
                let bind = crate::shots::ShotBind {
                    member: member.to_owned(),
                    session: "default".into(),
                    target: format!("{p}:video"),
                    view: json!({ "width": fw, "height": fh }),
                };
                if let Ok((sid, expires)) = self.issue_shot(&bind, &json!({ "dataBase64": b64 })) {
                    if let Some(o) = seg.as_object_mut() {
                        o.insert("screenshotId".into(), json!(sid));
                        o.insert("expiresAt".into(), json!(expires));
                    }
                }
            }
        }
        let mut data = json!({
            "contentId": content_id,
            "segments": segments,
            "completed": completed,
            "stoppedReason": stopped_reason,
            "asrReady": asr_ready,
            "includeAudio": include_audio,
            "composite": composite_shot.is_some(),
        });
        if let Some((sid, expires, grid)) = composite_shot {
            data["screenshotId"] = json!(sid);
            data["expiresAt"] = json!(expires);
            data["grid"] = grid;
        }
        json!({
            "ok": true,
            "platform": p,
            "op": "video_watch",
            "source": source,
            "observedAt": chrono::Utc::now().to_rfc3339(),
            "data": data,
            "leaseVersion": lease_now,
            "pageEpoch": epoch_now,
        })
    }

    /// 参数白名单与稳定摘要（用于授权与批准绑定）。
    fn prepare_op(&self, platform: &str, op: &str, args: &Value) -> Result<(&'static str, Value, String), String> {
        if op.starts_with("p4:") {
            // P4 扩展查询：走独立闸门（默认全部 unverified → 拒绝），权限点按 p4 登记表（messages_list 属 private_content）。
            return self.prepare_p4_op(platform, op, args);
        }
        let Some(point) = required_point(op) else { return Err(format!("未知操作 {op}")) };
        if op == "video_watch" {
            let params = crate::online::prepare_watch(platform, args)?;
            return Ok((point, params, format!("{platform} video_watch")));
        }
        if op == "video_clip" {
            let params = crate::online::prepare_clip(platform, args)?;
            return Ok((point, params, format!("{platform} video_clip")));
        }
        if op == "video_storyboard" {
            let params = crate::online::prepare_storyboard(platform, args)?;
            return Ok((point, params, format!("{platform} video_storyboard")));
        }
        if matches!(op, "current_frame" | "current_subtitles" | "current_audio_text" | "video_seek") {
            let params = crate::online::prepare(platform, op, args)?;
            return Ok((point, params, format!("{platform} {op}")));
        }
        if matches!(op,"assigned_tasks"|"dm_read"|"dm_reply"){
            let v=assigned::prepare(op,args)?;
            return Ok((point,v.clone(),format!("{} {} {}",platform,op,v["taskId"].as_str().unwrap_or(""))));
        }
        if crate::outbound::OPS.contains(&op) {
            let v=crate::outbound::prepare(platform,op,args)?;
            let summary=format!("{platform} {op} · {}",v["targetId"].as_str().or(v["creationId"].as_str()).or(v["bvid"].as_str()).or(v["itemId"].as_str()).unwrap_or(""));
            let summary=if op=="chat_attachment" {
                format!("允许向 {platform} 的 {} {} 发送此文件？{}",if v["targetType"]=="group"{"群聊"}else{"私信"},v["targetId"].as_str().unwrap_or(""),v["path"].as_str().unwrap_or(""))
            }else{summary};
            return Ok((point,v,summary));
        }
        // 互动写模板（点赞/收藏）：不在只读模板表里，但参数仍需按白名单规范化后交给授权裁决（ask 批准 / allow 直接）。
        if matches!(op, "interact_like" | "interact_favorite") {
            let key = if platform == "bili" { "bvid" } else { "itemId" };
            let id = match args.get(key) {
                Some(Value::String(s)) => adapters::clean_param(s).ok_or_else(|| format!("参数 {key} 含非法字符或为空"))?,
                None | Some(Value::Null) => return Err(format!("缺少 {key}")),
                _ => return Err(format!("参数 {key} 必须是字符串")),
            };
            let norm = if platform == "bili" {
                if !(id.starts_with("BV") && id.len() == 12) { return Err("bvid 不合法（应为 BV+10 位）".into()); }
                json!({ "bvid": id })
            } else {
                if !(id.len() >= 8 && id.chars().all(|c| c.is_ascii_digit())) { return Err("itemId 不合法（应为纯数字作品 id）".into()); }
                json!({ "itemId": id })
            };
            let what = if op == "interact_like" { "点赞" } else { "收藏" };
            return Ok((point, norm, format!("{}作品 {}（会改变账号状态）", what, id)));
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
                    // B 站：BV1+9 位字母数字，或裸 av+数字（离线转 BV）；可选 page 分集号（≥1）。
                    let page = match args.get("page") {
                        None | Some(Value::Null) => None,
                        Some(v) => Some(v.as_u64().filter(|p| (1..=100_000).contains(p)).ok_or("page 须为 1..100000 的整数")? as u32),
                    };
                    let (bvid, _aid, page) = crate::online::normalize_bili_video(&id, page)?;
                    let mut n = json!({ "bvid": bvid });
                    if let Some(p) = page { n["page"] = json!(p); }
                    n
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
                    // B 站：作品 ID 接受 BV 或裸 av（离线转 BV）；评论按 aid 取，分集由作品整体评论共享。
                    let (bvid, _aid, _page) = crate::online::normalize_bili_video(&id, None)?;
                    json!({ "bvid": bvid, "limit": limit, "cursor": cursor })
                } else {
                    if !(id.len() >= 8 && id.chars().all(|c| c.is_ascii_digit())) { return Err("itemId 不合法（应为纯数字作品 id）".into()); }
                    json!({ "itemId": id, "limit": limit, "cursor": cursor })
                };
                let sum = format!("读取 {} 的一级评论（limit={}）", id, limit);
                Ok((point, norm, sum))
            }
            "user_videos" => {
                // 主页作品列表：B 站用 mid（数字 UID），抖音用 userId（sec_uid 或数字 uid，字符白名单）。
                let key = if platform == "bili" { "mid" } else { "userId" };
                let id = clean(key)?.ok_or_else(|| format!("缺少 {key}"))?;
                if platform == "bili" && !(id.len() <= 20 && id.chars().all(|c| c.is_ascii_digit())) {
                    return Err("mid 不合法（应为数字 UID）".into());
                }
                let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20).clamp(1, 50);
                let cursor = args.get("cursor").and_then(|v| v.as_u64()).unwrap_or(0);
                let norm = if platform == "bili" { json!({ "mid": id, "limit": limit, "cursor": cursor }) } else { json!({ "userId": id, "limit": limit, "cursor": cursor }) };
                let sum = format!("读取 {} {} 的主页作品（limit={}）", if platform == "bili" { "B 站用户" } else { "抖音用户" }, id, limit);
                Ok((point, norm, sum))
            }
            "comments_replies" => {
                // 评论楼中楼（回复列表）：B 站需 bvid+rootId，抖音需 itemId+rootId（可选）。
                let root = clean("rootId")?.ok_or("缺少 rootId（一级评论 ID）")?;
                let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20).clamp(1, 50);
                let cursor = args.get("cursor").and_then(|v| v.as_u64()).unwrap_or(0);
                let norm = if platform == "bili" {
                    let bvid = clean("bvid")?.ok_or("缺少 bvid")?;
                    let (bvid, _aid, _page) = crate::online::normalize_bili_video(&bvid, None)?;
                    json!({ "bvid": bvid, "rootId": root, "limit": limit, "cursor": cursor })
                } else {
                    let item = clean("itemId")?.ok_or("缺少 itemId")?;
                    if !(item.len() >= 8 && item.chars().all(|c| c.is_ascii_digit())) { return Err("itemId 不合法（应为纯数字作品 id）".into()); }
                    json!({ "itemId": item, "rootId": root, "limit": limit, "cursor": cursor })
                };
                let sum = format!("读取 {} 下评论 {} 的回复（limit={}）", norm.get("bvid").or(norm.get("itemId")).and_then(|v| v.as_str()).unwrap_or(""), root, limit);
                Ok((point, norm, sum))
            }
            "interact_like" | "interact_favorite" => {
                // 互动类受控写：必须显式参数；权限点 interact 由 authz 裁决（ask 需一次性批准，allow 直接，不自动执行）。
                let key = if platform == "bili" { "bvid" } else { "itemId" };
                let id = clean(key)?.ok_or_else(|| format!("缺少 {key}"))?;
                let norm = if platform == "bili" {
                    if !(id.starts_with("BV") && id.len() == 12) { return Err("bvid 不合法（应为 BV+10 位）".into()); }
                    json!({ "bvid": id })
                } else {
                    if !(id.len() >= 8 && id.chars().all(|c| c.is_ascii_digit())) { return Err("itemId 不合法（应为纯数字作品 id）".into()); }
                    json!({ "itemId": id })
                };
                let what = if op == "interact_like" { "点赞" } else { "收藏" };
                let sum = format!("{}作品 {}（会改变账号状态）", what, id);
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
            "user_videos" => {
                let key = if platform == "bili" { "mid" } else { "userId" };
                let id = clean(key)?.ok_or_else(|| format!("缺少 {key}"))?;
                (json!({ key: id, "limit": args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20).clamp(1, 50), "cursor": args.get("cursor").and_then(|v| v.as_u64()).unwrap_or(0) }), format!("{platform} 主页作品：{id}"))
            }
            "comments_replies" => {
                let root = clean("rootId")?.ok_or("缺少 rootId")?;
                let mut m = serde_json::Map::new();
                m.insert("rootId".into(), json!(root));
                m.insert("limit".into(), json!(args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20).clamp(1, 50)));
                m.insert("cursor".into(), json!(args.get("cursor").and_then(|v| v.as_u64()).unwrap_or(0)));
                if platform == "bili" { m.insert("bvid".into(), json!(clean("bvid")?.ok_or("缺少 bvid")?)); } else { m.insert("itemId".into(), json!(clean("itemId")?.ok_or("缺少 itemId")?)); }
                (Value::Object(m), format!("{platform} 评论楼中楼：{root}"))
            }
            "messages_list" | "group_list" => {
                (json!({ "limit": args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20).clamp(1, 50), "cursor": args.get("cursor").and_then(|v| v.as_u64()).unwrap_or(0) }), format!("{platform} {cap}"))
            }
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
        let s = crate::p4::find(p, cap);
        // 先按能力登记分流：未登记 → capability-unknown；互动/发布/发送类 → p4-not-readonly（不属于只读查询通路，不看权限点）。
        let Some(c) = s else { return json!({"ok": false, "code": "capability-unknown", "missing_reason": format!("{p} 没有登记 {cap}")}) };
        if !matches!(c.permission_point, "public_browse" | "private_content") {
            return json!({"ok": false, "code": "p4-not-readonly", "missing_reason": "互动/发布类能力不提供只读查询通路", "capability": cap});
        }
        // 权限点按 p4 登记表：public_browse 类（搜索/推荐/弹幕/主页/楼中楼）看 public_browse；private_content 类（私信/群列表）看 private_content。
        let policy = { let cc = self.cfg.lock().unwrap(); cc.permissions(p, member, c.permission_point).as_str().to_string() };
        if policy != "allow" { return json!({"ok": false, "code": "policy-deny", "missing_reason": format!("成员 {member} 在 {p} 没有该能力所需权限"), "capability": cap}); }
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
                // 只把「有模板的」能力放进 ops；未实测的 p4 模板保留 unavailable（policy/verification 原因齐全），
                // 让调用方先 media_ops 能看到它存在但当前不可用（真实站点未验证 → capability-unverified）。
                // BILI_OPS/DOUYIN_OPS 之外，互动写模板（interact_like / interact_favorite）也可经 media_call 受控调用（需 interact 权限）。
                let extra: &[&str] = &["interact_like", "interact_favorite","assigned_tasks","dm_read"];
                let all_ops: Vec<&str> = (if p == "douyin" { adapters::DOUYIN_OPS } else { adapters::BILI_OPS }).iter().copied().chain(extra.iter().copied()).chain(crate::outbound::OPS.iter().copied().filter(|op|p=="bili"||*op!="interact_coin")).collect();
                for op in all_ops.iter() {
                    // p4:* 的权限点查登记表（messages_list/group_list 属 private_content），不能一律用静态 public_browse。
                    let Some(point) = (if op.starts_with("p4:") { Some(required_point_on(p, op)) } else { required_point(op) }) else { continue };
                    let policy = policy_for(point);
                    let mut available = true;
                    let mut reasons: Vec<&'static str> = Vec::new();
                    if crate::authz::requires_explicit_allow(op) && policy!="allow" {available=false; reasons.push("explicit-allow-required");}
                    if matches!(*op,"interact_share"|"dm_reply"|"dm_send"|"group_send"|"chat_attachment") && (policy_for("private_content")!="allow" || policy_for("send_message")!="allow") {available=false; reasons.push("message-permission-required");}
                    if *op=="current_audio_text" && !crate::online::local_asr::ready(&self.data_root){available=false; reasons.push("asr-unconfigured");}
                    if *op=="interact_coin" && (!pc.coin_enabled || pc.coin_daily_limit==0) {available=false; reasons.push("coin-disabled");}
                    if matches!(*op,"comment_post"|"comment_reply") && pc.interaction["commentEnabled"]==false {available=false; reasons.push("comment-disabled");}
                    if pc.paused && crate::authz::is_write_action(op) {available=false; reasons.push("paused");}
                    if policy == "deny" { available = false; reasons.push("policy-deny"); }
                    // 未在真实站点验证的能力（p4 只读模板）：默认不可用；仅隔离回归模式且已实现模板时标 syntheticReady
                    if op.starts_with("p4:") {
                        let cap = op.trim_start_matches("p4:");
                        let verified = crate::p4::find(p, cap).map(|c| matches!(c.verification, crate::p4::Verification::Verified)).unwrap_or(false);
                        if !verified { available = false; reasons.push("capability-unverified"); }
                    }
                    if !inst.as_ref().map(|i| i.alive).unwrap_or(false) { available = false; reasons.push("desktop-offline"); }
                    if !inst.as_ref().map(|i| i.account_confirmed()).unwrap_or(false) { available = false; reasons.push("account-unconfirmed"); }
                    let args_desc: Value = match *op {
                        "p4:search" => json!({"keyword":"搜索词","page?":"1..50"}),
                        "p4:user_videos" => if p=="bili" { json!({"mid":"用户 UID","limit?":"1..50","cursor?":"0.."}) } else { json!({"userId":"用户 ID","limit?":"1..50","cursor?":"0.."}) },
                        "p4:comments_replies" => if p=="bili" { json!({"bvid":"BV...","rootId":"一级评论 ID","limit?":"1..50"}) } else { json!({"itemId":"纯数字作品 id","rootId":"一级评论 ID","limit?":"1..50"}) },
                        "user_videos" => if p=="bili" { json!({"mid":"用户 UID","limit?":"1..50","cursor?":"0.."}) } else { json!({"userId":"用户 ID","limit?":"1..50","cursor?":"0.."}) },
                        "comments_replies" => if p=="bili" { json!({"bvid":"BV...","rootId":"一级评论 ID","limit?":"1..50"}) } else { json!({"itemId":"纯数字作品 id","rootId":"一级评论 ID","limit?":"1..50"}) },
                        "current_audio_text" => json!({"作品":if p=="bili"{"bvid"}else{"itemId"},"seconds?":"2..8"}),
                        "video_watch" => json!({"作品":if p=="bili"{"bvid"}else{"itemId"},"segments?":"1..6（默认2）","seconds?":"2..8（默认5）","maxWidth?":"160..1280（默认480）","includeAudio?":"bool（默认true，未装ASR时自动只取帧）","composite?":"bool（默认true，多帧合成一张带时间戳网格图）"}),
                        "video_clip" => json!({"作品":if p=="bili"{"bvid"}else{"itemId"},"seconds?":"2..15（默认6）","audioOnly?":"bool（默认false，录原生音画 .webm，阅后即焚）"}),
                        "video_storyboard" => json!({"作品":if p=="bili"{"bvid"}else{"itemId"},"frames?":"4..16（默认9）","startSec?":"0..86400（可选，局部放大起点）","endSec?":"0..86400（可选，局部放大终点）","maxWidth?":"640..1600（默认1280）"}),
                        "video_seek" => json!({"作品":if p=="bili" {"bvid"} else {"itemId"},"atSec":"0..86400"}),
                        "follow"|"unfollow"|"remove_follower"|"block_user"=>json!({"targetId":"平台稳定 ID","requestId":"唯一请求号"}),
                        "chat_attachment"=>json!({"targetType":"dm/group","targetId":"稳定 ID","path":"逐文件审批的本机路径","authorized":true,"requestId":"唯一请求号"}),
                        "dm_read"|"dm_reply"=>json!({"taskId":"本人获派任务","lastMessageId":"最后消息 ID","text":"仅 dm_reply 必填"}),
                        "dm_send"|"group_send"=>json!({"targetId":"稳定 ID","text":"正文","requestId":"唯一请求号"}),
                        "comment_post"|"comment_reply"=>json!({"bvid|itemId":"作品","rootId":"回复必填","text":"正文","requestId":"唯一请求号"}),
                        "interact_share"=>json!({"bvid|itemId":"作品","targetType":"dm/group","targetId":"稳定 ID","requestId":"唯一请求号"}),
                        "interact_coin"=>json!({"bvid":"作品","amount":"1 或 2","requestId":"唯一请求号"}),
                        "creation_submit"=>json!({"creationId":"已批准、已预检的任务","requestId":"唯一请求号"}),
                        "interact_like" | "interact_favorite" => json!({"作品":if p=="bili" {"bvid"} else {"itemId"}}),
                        "p4:messages_list" | "p4:group_list" => json!({"limit?":"1..50","cursor?":"0.."}),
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
                        "note": if pc.paused && crate::authz::is_write_action(op) { "平台暂停中" } else if crate::outbound::OPS.contains(op) || extra.contains(op) { "需核对当前页面，未实测，动作执行不代表平台成功。结果不明请勿重发。" } else if op.starts_with("p4:") && !crate::p4::find(p, op.trim_start_matches("p4:")).map(|c| matches!(c.verification, crate::p4::Verification::Verified)).unwrap_or(false) { "已实现固定只读模板，未在真实站点验证；默认 capability-unverified（隔离回归模式可执行合成端点）" } else { "" },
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
                "structured_read": ["account_identity", "video_detail", "comments_list", "user_videos", "comments_replies", "current_subtitles", "current_frame", "current_audio_text", "video_clip", "video_storyboard", "video_watch"],
                "page_control": {"observe": ["snapshot", "screenshot", "scroll", "hover", "wait"], "act": ["click", "type", "press", "drag", "navigate", "upload"]},
                "verified_readonly_queries": ["p4:search", "p4:recommend_feed"],
                "template_only_unverified": ["p4:user_videos", "p4:comments_replies", "p4:danmaku", "p4:messages_list", "p4:group_list", "video_seek", "interact_like", "interact_favorite", "interact_coin", "interact_share", "comment_post", "comment_reply", "dm_send", "group_send", "creation_submit"],
                // 未接入或受控写：不提供通用 media_call 入口
                "not_available_as_media_call_ops": ["messages", "send_message", "publish", "delete", "p4:interact_like", "p4:creation"],
            },
            "stages": {
                "P1": {"status": "real-site-partial", "note": "B 站登录/作品详情/一级评论已用真实 WebView2 只读实测（脱敏记录在主库 local/data/media/bili-readcheck.json）；推荐/搜索实测；主页作品/楼中楼/弹幕为固定模板未实测；抖音仅合成 DOM 验证，/user/self 本人标记与 canonical 稳定 ID 实测"},
                "P2": {"status": crate::inbound::mode().as_str(), "note": "逐条查看任务来源。真实页面采集和真实唤醒分别受开关控制，发送结果未知时不自动重发。"},
                "P3": {"status": "local-browser-verified", "note": "合成素材字幕/取帧/转录+本地视频 ffmpeg 提帧通过；online.rs current_frame/current_subtitles/video_seek（当前页面已加载媒体/原生字幕/按秒定位；本地 Chromium 实测像素与字幕；线上自定义字幕、受限画面、ASR 未验）"},
                "P4": {"status": "readonly-partial-verified", "note": "B 站 search/recommend_feed 已实测并接入 media_call（p4:*）；其余能力（user_videos/comments_replies/danmaku/messages_list/group_list）有只读模板但未在真实站点验证，默认拒绝；仅 MEDIA_P4_SYNTHETIC_QUERIES=1 隔离回归在合成端点执行并标 syntheticRegression。互动（点赞/收藏）为受控写模板，投稿走受限 browser_control 创作中心，均未实测"},
            },
            "notes": ["已实测的只读查询经 media_call（p4:search/p4:recommend_feed）走常规权限/审计/会话检查；未验证能力仍 capability-unverified", "B 站账号/详情/评论已在真实网页会话实测；抖音仅合成页验证（/user/self 实测不限），写操作需单独授权，真实唤醒默认关闭", "本人：可绑定多个稳定账号（ownerUids），由本机用户手动确认稳定 ID，未核验归属；本人私信免外部提示、不占普通额度；群聊本人也须明确 @ 本账号"] })
    }

    /// B 站作品/分集参数补全（只读核对，在授权裁决与脚本执行前做）：
    /// - av 号已在 online::prepare* 离线转成 BV；
    /// - page（≥1，缺省 1）对 view 接口的 data.pages 定位该分集 cid；
    /// - 把 cid、aid 并入参数，供当前视频脚本按同一分集校验；单集作品无 page 字段也注入 cid=首集 cid。
    /// 失败返回 (code, missing_reason)，不假成功、不回退到未校验的分集。
    async fn hydrate_bili_segment(&self, params: &mut Value) -> Result<(), (String, String)> {
        let bvid = params.get("bvid").and_then(Value::as_str).unwrap_or("").to_string();
        if bvid.is_empty() { return Err(("bad-args".into(), "缺少 bvid".into())); }
        let page = params.get("page").and_then(Value::as_u64).unwrap_or(1);
        let script = adapters::build_script("bili", "video_detail", &json!({ "bvid": bvid, "page": page }))
            .map_err(|e| ("bad-args".to_string(), e))?;
        let res = desktop::call_desktop(&self.client, &self.link, "eval", json!({ "platform": "bili", "script": script })).await
            .map_err(|(code, msg)| (code, msg))?;
        let parsed = adapters::parse_eval_result(res.get("result").and_then(|x| x.as_str()).unwrap_or(""));
        if parsed.get("ok").and_then(Value::as_bool) != Some(true) {
            let code = parsed.get("code").and_then(Value::as_str).unwrap_or("video-detail-unavailable").to_string();
            let msg = parsed.get("missing_reason").and_then(Value::as_str).unwrap_or("无法核对作品分集详情").to_string();
            return Err((code, msg));
        }
        let data = parsed.get("data").cloned().unwrap_or(Value::Null);
        if data.get("contentId").and_then(Value::as_str) != Some(bvid.as_str()) {
            return Err(("video-id-mismatch".into(), "作品详情与请求的作品 ID 不一致".into()));
        }
        let obj = params.as_object_mut().ok_or(("bad-args".to_string(), "参数必须是对象".to_string()))?;
        if let Some(cid) = data.get("cid").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            obj.insert("cid".into(), json!(cid));
        }
        if let Some(pc) = data.get("pageCount").and_then(Value::as_u64) { obj.insert("pageCount".into(), json!(pc)); }
        // 注意：aid 只用于审计/展示，不注入页面脚本（脚本只认 BV+分集 cid）。
        Ok(())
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
            // 只有「已在真实站点实测（Verified）」的 p4 查询才走常规授权通路（business_call → prepare_p4_op → p4 闸门）。
            // 其余 p4 能力（含已写模板的 user_videos/comments_replies/danmaku/messages_list/group_list 等）一律交给
            // p4_readonly_call 的验证闸门：默认 capability-unverified 拒绝；仅 MEDIA_P4_SYNTHETIC_QUERIES=1 的隔离回归模式
            // 才在合成端点执行并标 syntheticRegression=true。
            let verified = crate::p4::find(platform_s, cap).map(|c| matches!(c.verification, crate::p4::Verification::Verified)).unwrap_or(false);
            if verified && !crate::p4::synthetic_queries_enabled() {
                let args = body.get("args").cloned().unwrap_or_else(|| json!({}));
                if !args.is_object() {
                    return json!({ "ok": false, "code": "bad-args", "missing_reason": "args 必须是对象" });
                }
                let view = match (body.get("leaseVersion").and_then(|v| v.as_u64()), body.get("pageEpoch").and_then(|v| v.as_u64())) {
                    (Some(l), Some(e)) => Some((l, e)),
                    _ => None,
                };
                let approval = body.get("approvalId").and_then(|v| v.as_str());
                return self.business_call(member, platform, op, &args, view, approval, None).await;
            }
            let args = body.get("args").cloned().unwrap_or_else(|| json!({}));
            return self.p4_readonly_call(member, platform, cap, &args).await;
        }
        let is_interact_write = matches!(op,"assigned_tasks"|"dm_read") || crate::outbound::OPS.contains(&op) || matches!(op, "interact_like" | "interact_favorite");
        if !adapters::supports(platform_s, op) && !is_interact_write && op != "video_seek" {
            let mut out = json!({ "ok": false, "code": "unsupported-op", "missing_reason": format!("{platform_s} 适配器在 P1 不支持 {op}") });
            // 未实现的能力要如实说明不在 P1，而不是含糊失败
            if matches!(op, "messages" | "send_message" | "publish" | "delete" | "search") {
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
        if required_point(action).is_none() || matches!(action, "account_identity" | "video_detail" | "comments_list" | "current_frame" | "current_subtitles" | "media_ops_query" | "user_videos" | "comments_replies" | "p4:search" | "p4:recommend_feed" | "p4:danmaku") {
            return json!({ "ok": false, "code": "unsupported-action", "missing_reason": format!("browser_control 不接受动作 {action}；提交/发送/发布不在通用页面控制里") });
        }
        // 只能走页面控制（page_control / interact / upload）通路的动作；业务写（send_message/publish/delete/consume/creation_*）不经浏览器通用点击。
        if !matches!(action, "snapshot" | "screenshot" | "scroll" | "hover" | "click" | "type" | "press" | "drag" | "wait" | "navigate" | "upload") {
            return json!({ "ok": false, "code": "unsupported-action", "missing_reason": format!("browser_control 只接受页面观察与受限页面动作（snapshot/screenshot/scroll/hover/click/type/press/drag/wait/navigate/upload）；{action} 属受控业务写，不在通用页面控制里") });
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
            "hover" => match args.get("backendNodeId").and_then(|v| v.as_u64()).filter(|n| *n > 0) {
                Some(id) => format!("将指针悬停到控件 #{id}"),
                None => match args.get("selector").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
                    Some(s) => format!("将指针悬停到 {s}"),
                    None => format!("将指针悬停到坐标 ({}, {})", args.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0).round(), args.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0).round()),
                },
            },
            "click" => match args.get("backendNodeId").and_then(|v| v.as_u64()).filter(|n| *n > 0) {
                Some(id) => format!("点击控件 #{id}"),
                None => match args.get("selector").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
                    Some(s) => format!("点击 {s}"),
                    None => format!("点击坐标 ({}, {})", args.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0).round(), args.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0).round()),
                },
            },
            "type" => match args.get("backendNodeId").and_then(|v| v.as_u64()).filter(|n| *n > 0) {
                Some(id) => format!("向控件 #{id} 输入文本"),
                None => match args.get("selector").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
                    Some(s) => format!("向 {s} 输入文本"),
                    None => "向当前焦点输入文本".to_string(),
                },
            },
            "press" => format!("按键 {}", args.get("key").and_then(|v| v.as_str()).unwrap_or("?")),
            "drag" => "拖拽".to_string(),
            "wait" => format!("等待页面（{} ms）", args.get("ms").and_then(|v| v.as_u64()).unwrap_or(500)),
            "navigate" => format!("导航到 {}", args.get("url").and_then(|v| v.as_str()).unwrap_or("?")),
            "upload" => format!("允许向 {platform_s} 创作中心上传此文件？{}", args.get("path").and_then(|v| v.as_str()).unwrap_or("?")),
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
            "snapshot" => desktop::call_desktop(&self.client, &self.link, "snapshot", json!({"platform": platform_s, "axLimit": params.get("axLimit").and_then(|v| v.as_u64()).unwrap_or(120)})).await,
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
                let single_normal = {
                    let mut comps = std::path::Path::new(file).components();
                    matches!((comps.next(), comps.next()), (Some(std::path::Component::Normal(_)), None))
                };
                if file.is_empty()
                    || !single_normal
                    || file.contains('/')
                    || file.contains('\\')
                    || file.contains(':')
                    || file.contains("..")
                    || file.chars().any(char::is_control)
                {
                    return Err(("capture-failed".into(), "桌面端没有返回截图字节".into()));
                }
                { {

                }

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

    /// 签发一条音视频片段记录（仅存服务内存，阅后即焚或 TTL 过期自动清理）。
    fn issue_clip(&self, bind: &crate::shots::ShotBind, mime_type: &str, data_b64: &str) -> Result<(String, i64, usize), (String, String)> {
        let bytes = crate::shots::b64_decode(data_b64).ok_or_else(|| ("clip-invalid".to_string(), "音视频数据不是合法 Base64".to_string()))?;
        crate::shots::validate_media_clip(mime_type, &bytes).map_err(|e| ("clip-invalid".to_string(), e))?;
        let seq = { let mut g = self.shot_seq.lock().unwrap(); *g += 1; *g };
        let now = chrono::Utc::now().timestamp_millis();
        let ttl_ms: i64 = std::env::var("MEDIA_CLIP_TTL_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(180_000);
        let id = format!("clip-{}-{}", seq, stable_hash(&format!("{}:{}:{}", bind.member, now, bytes.len())));
        let rec = crate::shots::ShotRecord::new_with_mime(id.clone(), bind, now + ttl_ms, 0, 0, mime_type, &bytes);
        let byte_len = bytes.len();
        {
            let mut g = self.shots.lock().unwrap();
            g.retain(|_, r| r.expires_at_ms >= now);
            if g.len() >= 64 {
                if let Some(k) = g.keys().min_by_key(|k| g[*k].created_at_ms).cloned() { g.remove(&k); }
            }
            g.insert(id.clone(), rec);
        }
        Ok((id, now + ttl_ms, byte_len))
    }

    /// 取回本人刚签发的截图或音视频片段（clip- 前缀取走后立即从内存销毁，阅后即焚）。
    pub fn fetch_shot(&self, member: &str, id: &str) -> Value {
        let now = chrono::Utc::now().timestamp_millis();
        let mut g = self.shots.lock().unwrap();
        let Some(rec) = g.get(id).cloned() else { return json!({"ok": false, "code": "screenshot-unknown", "missing_reason": "没有这张截图或片段记录（可能已过期、已使用或从未签发）"}); };
        if rec.member != member { return json!({"ok": false, "code": "cross-member", "missing_reason": "这条媒体记录不是签发给当前成员的"}); }
        if now > rec.expires_at_ms { g.remove(id); return json!({"ok": false, "code": "screenshot-expired", "missing_reason": "记录已过期，请重新捕获"}); }
        if id.starts_with("clip-") {
            g.remove(id);
        }
        let bytes = match crate::shots::b64_decode(&rec.data_b64) { Some(b) => b, None => return json!({"ok": false, "code": "bad-image-data", "missing_reason": "媒体记录损坏"}) };
        json!({"ok": true, "id": rec.id, "member": rec.member, "session": rec.session, "target": rec.target, "width": rec.width, "height": rec.height,
               "viewportWidth": rec.viewport.width, "viewportHeight": rec.viewport.height, "scale": rec.viewport.scale, "dpi": rec.viewport.dpi,
               "offsetX": rec.viewport.offset_x, "offsetY": rec.viewport.offset_y, "expiresAt": rec.expires_at_ms, "mimeType": rec.mime_type, "bytes": bytes.len(), "dataBase64": rec.data_b64})
    }

    /// 将内存中的音视频片段一次性落盘到短期临时目录（供本地原生多模态宿主直接读取），立即释放内存并顺手清理超 5 分钟旧文件。
    pub fn materialize_clip(&self, member: &str, id: &str) -> Value {
        if !id.starts_with("clip-") || id.contains('/') || id.contains('\\') || id.contains("..") {
            return json!({"ok": false, "code": "bad-clip-id", "missing_reason": "无效的片段 ID"});
        }
        let now = chrono::Utc::now().timestamp_millis();
        let rec = {
            let mut g = self.shots.lock().unwrap();
            let Some(r) = g.get(id).cloned() else {
                return json!({"ok": false, "code": "clip-unknown", "missing_reason": "片段不存在、已取走或已过期"});
            };
            if r.member != member {
                return json!({"ok": false, "code": "cross-member", "missing_reason": "该片段不是签发给当前成员的"});
            }
            g.remove(id);
            if now > r.expires_at_ms {
                return json!({"ok": false, "code": "clip-expired", "missing_reason": "片段已过期，请重新捕获"});
            }
            r
        };
        let Some(bytes) = crate::shots::b64_decode(&rec.data_b64) else {
            return json!({"ok": false, "code": "clip-corrupt", "missing_reason": "片段解码失败"});
        };
        let dir = self.data_root.join("media").join("cache").join("clips");
        if let Err(e) = std::fs::create_dir_all(&dir) {
            return json!({"ok": false, "code": "clip-io-failed", "missing_reason": format!("创建临时目录失败：{e}")});
        }
        // 清理超过 5 分钟的旧临时片段
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for entry in rd.flatten() {
                if let Ok(meta) = entry.metadata() {
                    if let Ok(modified) = meta.modified() {
                        if modified.elapsed().map(|d| d.as_secs() > 300).unwrap_or(false) {
                            let _ = std::fs::remove_file(entry.path());
                        }
                    }
                }
            }
        }
        let ext = match rec.mime_type.as_str() {
            "video/mp4" => "mp4",
            "audio/wav" => "wav",
            _ => "webm",
        };
        let file_path = dir.join(format!("{id}.{ext}"));
        if let Err(e) = std::fs::write(&file_path, &bytes) {
            return json!({"ok": false, "code": "clip-io-failed", "missing_reason": format!("写入临时片段失败：{e}")});
        }
        json!({
            "ok": true,
            "id": id,
            "path": file_path.to_string_lossy().to_string(),
            "mimeType": rec.mime_type,
            "bytes": bytes.len(),
            "expiresInSec": 300,
        })
    }
}

impl crate::authz::Instance {
    pub fn account_confirmed(&self) -> bool {
        self.account.is_some() && self.confirmed_account == self.account
    }
}

pub(crate) fn stable_hash(s: &str) -> String {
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
    let backend_id = || -> Result<Option<u64>, String> {
        match args.get("backendNodeId") {
            None | Some(Value::Null) => Ok(None),
            Some(v) => match v.as_u64() {
                Some(n) if n > 0 => Ok(Some(n)),
                _ => Err("backendNodeId 必须为正整数".into()),
            },
        }
    };
    match action {
        "snapshot" => {
            let lim = args.get("axLimit").and_then(|v| v.as_u64()).unwrap_or(120).clamp(1, 200);
            Ok(json!({ "axLimit": lim }))
        }
        "screenshot" => Ok(json!({})),
        "scroll" => Ok(json!({ "deltaY": args.get("deltaY").and_then(|v| v.as_i64()).unwrap_or(0).clamp(-4000, 4000) })),
        "hover" | "click" => {
            if let Some(id) = backend_id()? {
                Ok(json!({ "backendNodeId": id }))
            } else if let Some(s) = sel(false)? {
                Ok(json!({ "selector": s }))
            } else {
                let x = args.get("x").and_then(|v| v.as_f64()).ok_or("缺少 backendNodeId、selector 或坐标 (x, y)")?;
                let y = args.get("y").and_then(|v| v.as_f64()).ok_or("缺少 backendNodeId、selector 或坐标 (x, y)")?;
                if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 || x > 10_000.0 || y > 10_000.0 {
                    return Err("坐标 (x, y) 必须为 0..=10000 的有限视口像素值".into());
                }
                Ok(json!({ "x": x.round(), "y": y.round() }))
            }
        }
        "type" => {
            let bid = backend_id()?;
            let s = sel(false)?;
            let text = args.get("text").and_then(|v| v.as_str()).ok_or("缺少 text")?;
            if text.chars().count() > 5000 {
                return Err("text 过长（上限 5000 字）".into());
            }
            let clear = args.get("clear").and_then(|v| v.as_bool()).unwrap_or(false);
            let mut out = json!({ "text": text, "clear": clear });
            if let Some(id) = bid { out["backendNodeId"] = json!(id); }
            else if let Some(sel_s) = s { out["selector"] = json!(sel_s); }
            Ok(out)
        }
        "press" => {
            let key = args.get("key").and_then(|v| v.as_str()).unwrap_or("");
            if !["Enter", "Escape", "Tab", "Backspace", "Delete", "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight"].contains(&key) {
                return Err("只允许 Enter/Escape/Tab/Backspace/Delete/ArrowUp/ArrowDown/ArrowLeft/ArrowRight".into());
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
        "wait" => Ok(json!({ "ms": args.get("ms").and_then(|v| v.as_u64()).unwrap_or(500).min(10_000) })),
        "navigate" => {
            let url = args.get("url").and_then(|v| v.as_str()).ok_or("缺少 url")?;
            let u = tauri_url_check(url)?;
            Ok(json!({ "url": u }))
        }
        "upload" => {
            // 上传只接受经控制通道/批准单给出的本机授权文件路径；不读取文件内容，仅做路径与存在性校验后交给桌面端。
            let path = args.get("path").and_then(|v| v.as_str()).ok_or("缺少 path（本机授权文件路径）")?;
            let p = path.trim();
            if p.is_empty() || p.len() > 1024 { return Err("path 不能为空或过长".into()); }
            if args.get("authorized").and_then(Value::as_bool)!=Some(true) || p.chars().any(char::is_control) {return Err("需要明确选定文件并提供 authorized:true".into());}
            if !std::path::Path::new(p).is_absolute() { return Err("path 必须是绝对路径".into()); }
            let mut out = json!({ "path": p, "authorized": true, "selector": sel(false)? });
            if let Some(id) = backend_id()? { out["backendNodeId"] = json!(id); }
            Ok(out)
        }
        // 真实页 type：在兼容旧 `text`（≤200 字）之外允许更长的受控输入（≤5000 字），并可清空后再输入。
        _ => Err(format!("未知页面动作：{action}")),
    }
}

/// 受限浏览器控制里的导航目标校验：只允许该平台的 https 域名（与桌面端导航白名单一致）。
fn tauri_url_check(url: &str) -> Result<String, String> {
    let u = url.trim();
    let rest = u.strip_prefix("https://").ok_or("只允许 https 地址")?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("").to_ascii_lowercase();
    if host.contains('@') || host.contains(':') { return Err("地址不允许携带端口或用户信息".into()); }
    let ok = matches!(host.as_str(), "www.bilibili.com" | "space.bilibili.com" | "message.bilibili.com" | "passport.bilibili.com" | "m.bilibili.com" | "member.bilibili.com" | "b23.tv" | "www.douyin.com" | "creator.douyin.com" | "v.douyin.com");
    if !ok { return Err(format!("导航只允许平台 https 域名：{host}")); }
    if u.len() > 1024 || u.chars().any(|c| c.is_control() || c.is_whitespace()) { return Err("地址过长或含非法字符".into()); }
    Ok(u.to_string())
}

/// 按媒体操作决定桌面端 `eval` 的 CDP 等待超时与 HTTP 请求超时。
/// 普通操作保持默认（桌面端 10s / HTTP 20s）；实时录制类按 `seconds` 放宽，避免 15s `video_clip` 被 10s 拦腰截断。
fn eval_timeouts_for(op: &str, params: &Value) -> (Option<u64>, Duration) {
    match op {
        "video_clip" => {
            let secs = params.get("seconds").and_then(Value::as_u64).unwrap_or(6).clamp(2, 15);
            let cdp_ms = (secs + 18) * 1000;
            (Some(cdp_ms), Duration::from_millis(cdp_ms + 7_000))
        }
        "video_storyboard" => (Some(28_000), Duration::from_secs(35)),
        "current_audio_text" => {
            let secs = params.get("seconds").and_then(Value::as_u64).unwrap_or(5).clamp(2, 8);
            let cdp_ms = (secs + 10) * 1000;
            (Some(cdp_ms), Duration::from_millis(cdp_ms + 7_000))
        }
        _ => (None, Duration::from_secs(20)),
    }
}

#[cfg(test)]
mod eval_timeout_tests {
    use super::*;

    #[test]
    fn video_clip_and_audio_text_get_scaled_eval_timeouts() {
        assert_eq!(eval_timeouts_for("video_clip", &json!({"seconds": 6})), (Some(24_000), Duration::from_secs(31)));
        assert_eq!(eval_timeouts_for("video_clip", &json!({"seconds": 15})), (Some(33_000), Duration::from_secs(40)));
        assert_eq!(eval_timeouts_for("video_storyboard", &json!({"frames": 9})), (Some(28_000), Duration::from_secs(35)));
        assert_eq!(eval_timeouts_for("current_audio_text", &json!({"seconds": 8})), (Some(18_000), Duration::from_secs(25)));
        assert_eq!(eval_timeouts_for("video_seek", &json!({"atSec": 10})), (None, Duration::from_secs(20)));
        assert_eq!(eval_timeouts_for("current_frame", &json!({})), (None, Duration::from_secs(20)));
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