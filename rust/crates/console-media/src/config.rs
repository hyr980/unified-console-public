//! 媒体模块的持久化配置（`<data_root>/media/config.json`）。
//!
//! 只保存 UC 自己的设置：模块/平台开关、值班成员、成员×平台权限矩阵。
//! 网页会话凭据不在这里——它们只留在各自的 WebView 用户目录里（`media/<platform>/webview`）。
//!
//! 设计约束（v2 §4/§5/§6）：
//!   - 默认未授权：没有出现在矩阵里的成员 = 全部权限点 `deny`；平台默认未启用、未指定值班员。
//!   - 值班成员按稳定 id 保存，**不硬编码任何名字、没有默认人选、没有兜底人选**；由用户显式设置/取消。
//!   - 权限点三态：`deny`（禁止）/ `ask`（每次询问）/ `allow`（始终允许）。
//!   - 值班身份不带来任何权限（`duty_member` 只影响通知路由，与 `members[id].permissions` 无关）。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const PLATFORMS: &[&str] = &["bili", "douyin"];

/// 权限点（v2 §4）。`public_browse` 管公开只读业务；`page_control` 管页面观察类操作；
/// `interact` 管页面上的动作类操作（点击/输入/按键/拖拽，P1 仅合成页面验证）；
/// 其余为后续阶段预留，P1 没有对应操作，但可在权限矩阵里预先配置（默认 deny）。
pub const PERMISSION_POINTS: &[&str] = &[
    "public_browse",
    "private_content",
    "page_control",
    "interact",
    "send_message",
    "publish",
    "delete",
    "consume",
];

pub fn is_permission_point(p: &str) -> bool {
    PERMISSION_POINTS.contains(&p)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Policy {
    Deny,
    Ask,
    Allow,
}

impl Policy {
    pub fn parse(s: &str) -> Option<Policy> {
        match s {
            "deny" => Some(Policy::Deny),
            "ask" => Some(Policy::Ask),
            "allow" => Some(Policy::Allow),
            _ => None,
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Policy::Deny => "deny",
            Policy::Ask => "ask",
            Policy::Allow => "allow",
        }
    }
}

/// 一个成员在一个平台上的权限点表；缺省 = deny。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MemberPermissions {
    #[serde(default)]
    pub permissions: BTreeMap<String, Policy>,
}

impl MemberPermissions {
    pub fn get(&self, point: &str) -> Policy {
        self.permissions.get(point).copied().unwrap_or(Policy::Deny)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlatformConfig {
    #[serde(default)]
    pub enabled: bool,
    /// 暂停自动化：阻止新任务与未执行的写入，保留登录（v2 §6）。
    #[serde(default)]
    pub paused: bool,
    /// 值班成员稳定 id 或 `null`；不硬编码、无默认。
    #[serde(default, rename = "dutyMember")]
    pub duty_member: Option<String>,
    /// 本人绑定的平台稳定账号（可多个；显示设置里的称呼）。旧的单值字段继续读写兼容。
    #[serde(default, rename = "ownerUid")]
    pub owner_uid: Option<String>,
    /// 本人可绑定多个 B 站 UID / 抖音号（稳定 ID，经平台资料核验后由用户确认绑定）。
    #[serde(default, rename = "ownerUids")]
    pub owner_uids: Vec<String>,
    /// 用户曾亲手确认过的平台当前登录账号 ID（持久化用于重启后同号自动恢复确认；换号则必须重新人工确认）。
    #[serde(default, rename = "confirmedAccount")]
    pub confirmed_account: Option<String>,
    /// B 站投币独立开关（默认关）；仅 B 站生效。
    #[serde(default, rename = "coinEnabled")]
    pub coin_enabled: bool,
    /// 每日投币额度；`-1` 表示不限，`0` 表示不允许，默认 0。
    #[serde(default, rename = "coinDailyLimit")]
    pub coin_daily_limit: i64,
    /// 互动策略等扩展设置（按「策略范围/分类」保存的草稿正本；可落盘回读）。
    #[serde(default)]
    pub interaction: Value,
    /// 成员 id → 权限点表。只体现用户显式配置过的成员。
    #[serde(default)]
    pub members: BTreeMap<String, MemberPermissions>,
}

impl Default for PlatformConfig {
    fn default() -> Self {
        Self { enabled: false, paused: false, duty_member: None, owner_uid: None, owner_uids: Vec::new(), confirmed_account: None, coin_enabled: false, coin_daily_limit: 0, interaction: Value::Object(Default::default()), members: BTreeMap::new() }
    }
}

impl PlatformConfig {
    /// 去重后的全部本人账号（兼容旧的单值 ownerUid）。
    pub fn owner_ids(&self) -> Vec<String> {
        let mut out = self.owner_uids.clone();
        if let Some(single) = &self.owner_uid {
            if !out.contains(single) {
                out.insert(0, single.clone());
            }
        }
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub platforms: BTreeMap<String, PlatformConfig>,
}

fn default_version() -> u32 {
    1
}

impl Default for MediaConfig {
    fn default() -> Self {
        let mut platforms = BTreeMap::new();
        for p in PLATFORMS {
            platforms.insert((*p).to_string(), PlatformConfig::default());
        }
        Self { version: 1, platforms }
    }
}

impl MediaConfig {
    pub fn platform(&self, p: &str) -> Option<&PlatformConfig> {
        self.platforms.get(p)
    }

    pub fn permissions(&self, platform: &str, member: &str, point: &str) -> Policy {
        self.platforms
            .get(platform)
            .and_then(|pc| pc.members.get(member))
            .map(|m| m.get(point))
            .unwrap_or(Policy::Deny)
    }

    /// 把配置保存为便于人读与审计的 JSON：`permissions` 都补齐 8 个权限点（显式 deny）。
    pub fn to_json(&self) -> Value {
        let mut out = json!({ "version": self.version, "platforms": {} });
        for p in PLATFORMS {
            let pc = self.platforms.get(*p).cloned().unwrap_or_default();
            let mut members = serde_json::Map::new();
            for (mid, mp) in &pc.members {
                let mut obj = serde_json::Map::new();
                for point in PERMISSION_POINTS {
                    obj.insert((*point).to_string(), json!(mp.get(point).as_str()));
                }
                // 保留用户写入的未知权限点？未知点不生效，不入正本。
                members.insert(mid.clone(), Value::Object(obj));
            }
            out["platforms"][*p] = json!({
                "enabled": pc.enabled,
                "paused": pc.paused,
                "dutyMember": pc.duty_member,
                "ownerUid": pc.owner_uid,
                "ownerUids": pc.owner_ids(),
                "confirmedAccount": pc.confirmed_account,
                "coinEnabled": pc.coin_enabled,
                "coinDailyLimit": pc.coin_daily_limit,
                "interaction": pc.interaction,
                "members": members,
            });
        }
        out
    }
}

pub fn valid_owner_uid(s: &str) -> bool {
    !s.is_empty() && s.len() <= 20 && !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit())
}

/// 平台相关的本人账号稳定 ID 校验：B 站为纯数字 UID（旧规则）；抖音允许 sec_uid 等字母数字/下划线/连字符（≤200，MS4w… 约 8..185）。
pub fn valid_owner_id_for(platform: &str, s: &str) -> bool {
    if platform == "bili" {
        valid_owner_uid(s)
    } else {
        !s.is_empty() && s.len() <= 200 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    }
}

/// 本人账号 ID 的格式错误提示（按平台给准确的规则描述，避免沿用旧「≤64 位」说法）。
pub fn owner_id_format_hint(platform: &str) -> &'static str {
    if platform == "bili" {
        "B 站本人账号 ID 必须是纯数字 UID（1..20 位、不以 0 开头）"
    } else {
        "抖音本人账号 ID 必须是平台稳定账号 ID（字母数字/下划线/连字符，≤200 位，如 sec_uid）"
    }
}

/// 校验并去重本人账号列表；非法格式返回错误提示（不修改任何状态）。全为空/去重后仍为空返回空列表。
pub fn normalize_owner_ids(platform: &str, raw: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for it in raw {
        let s = it.trim();
        if !valid_owner_id_for(platform, s) {
            return Err(format!("{}：{s}", owner_id_format_hint(platform)));
        }
        if !out.iter().any(|x| x == s) {
            out.push(s.to_string());
        }
    }
    if out.len() > 32 {
        return Err("本人绑定账号过多（上限 32）".into());
    }
    Ok(out)
}

pub fn media_dir(data_root: &Path) -> PathBuf {
    data_root.join("media")
}

pub fn config_path(data_root: &Path) -> PathBuf {
    media_dir(data_root).join("config.json")
}

pub fn load(data_root: &Path) -> Result<MediaConfig, String> {
    let path = config_path(data_root);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Ok(MediaConfig::default());
    };
    let v: Value = serde_json::from_str(&raw).map_err(|e| format!("media/config.json 解析失败：{e}"))?;
    let mut cfg = MediaConfig::default();
    if let Some(plats) = v.get("platforms").and_then(|p| p.as_object()) {
        for p in PLATFORMS {
            let Some(pv) = plats.get(*p) else { continue };
            let pc = cfg.platforms.entry((*p).to_string()).or_default();
            pc.enabled = pv.get("enabled").and_then(|x| x.as_bool()).unwrap_or(false);
            pc.paused = pv.get("paused").and_then(|x| x.as_bool()).unwrap_or(false);
            let mut owner_uids: Vec<String> = Vec::new();
            if let Some(arr) = pv.get("ownerUids").and_then(|x| x.as_array()) {
                for u in arr {
                    if let Some(s) = u.as_str() {
                        if valid_owner_id_for(*p, s) && !owner_uids.iter().any(|x| x == s) {
                            owner_uids.push(s.to_string());
                        }
                    }
                }
            }
            let legacy = pv.get("ownerUid").and_then(Value::as_str).filter(|s| valid_owner_id_for(*p, s)).map(str::to_owned);
            if let Some(single) = &legacy {
                if !owner_uids.iter().any(|x| x == single) {
                    owner_uids.insert(0, single.clone());
                }
            }
            pc.owner_uids = owner_uids;
            pc.owner_uid = legacy.or_else(|| pc.owner_uids.first().cloned());
            pc.confirmed_account = pv
                .get("confirmedAccount")
                .and_then(|x| x.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && s.len() <= 200);
            pc.coin_enabled = pv.get("coinEnabled").and_then(|x| x.as_bool()).unwrap_or(false);
            pc.coin_daily_limit = pv.get("coinDailyLimit").and_then(|x| x.as_i64()).unwrap_or(0).clamp(-1, 100_000);
            pc.interaction = pv.get("interaction").cloned().filter(|v| v.is_object()).unwrap_or_else(|| json!({}));
            pc.duty_member = pv.get("dutyMember").and_then(|x| x.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            pc.members.clear();
            if let Some(ms) = pv.get("members").and_then(|m| m.as_object()) {
                for (mid, mv) in ms {
                    let mut mp = MemberPermissions::default();
                    if let Some(ps) = mv.get("permissions").and_then(|x| x.as_object()).or_else(|| mv.as_object()) {
                        for (point, st) in ps {
                            if let Some(s) = st.as_str() {
                                if let Some(pol) = Policy::parse(s) {
                                    if is_permission_point(point) {
                                        mp.permissions.insert(point.clone(), pol);
                                    }
                                }
                            }
                        }
                    }
                    pc.members.insert(mid.clone(), mp);
                }
            }
        }
    }
    Ok(cfg)
}

pub fn save(data_root: &Path, cfg: &MediaConfig) -> Result<(), String> {
    let dir = media_dir(data_root);
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建 media 目录失败：{e}"))?;
    let path = config_path(data_root);
    let body = serde_json::to_string_pretty(&cfg.to_json()).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!("config.json.tmp-{}", std::process::id()));
    std::fs::write(&tmp, body.as_bytes()).map_err(|e| format!("写临时配置失败：{e}"))?;
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("落盘 media/config.json 失败：{e}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_has_no_duty_and_everything_deny() {
        let cfg = MediaConfig::default();
        assert_eq!(cfg.permissions("bili", "anyone", "public_browse"), Policy::Deny);
        assert_eq!(cfg.platforms["douyin"].duty_member, None);
        assert!(!cfg.platforms["bili"].enabled);
    }

    #[test]
    fn save_then_load_roundtrip_keeps_duty_permissions_and_unknown_points_ignored() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut cfg = MediaConfig::default();
        let b = cfg.platforms.get_mut("bili").unwrap();
        b.duty_member = Some("alpha".into());
        b.owner_uid = Some("123456".into());
        b.confirmed_account = Some("998877".into());
        b.enabled = true;
        let mut mp = MemberPermissions::default();
        mp.permissions.insert("public_browse".into(), Policy::Allow);
        mp.permissions.insert("page_control".into(), Policy::Ask);
        b.members.insert("alpha".into(), mp);
        save(tmp.path(), &cfg).unwrap();
        let loaded = load(tmp.path()).unwrap();
        assert_eq!(loaded.platforms["bili"].owner_uid.as_deref(), Some("123456"));
        assert_eq!(loaded.platforms["bili"].confirmed_account.as_deref(), Some("998877"));
        assert!(loaded.platforms["douyin"].confirmed_account.is_none());
        assert!(loaded.platforms["douyin"].owner_uid.is_none());
        assert_eq!(loaded.platforms["bili"].duty_member.as_deref(), Some("alpha"));
        assert_eq!(loaded.permissions("bili", "alpha", "public_browse"), Policy::Allow);
        assert_eq!(loaded.permissions("bili", "alpha", "page_control"), Policy::Ask);
        assert_eq!(loaded.permissions("bili", "alpha", "publish"), Policy::Deny);
        assert_eq!(loaded.permissions("bili", "beta", "public_browse"), Policy::Deny);
        assert_eq!(loaded.platforms["douyin"].duty_member, None);
    }
}
