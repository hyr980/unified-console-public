use chrono::Utc;
use console_shared::store::write_json_atomic;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BiliConfig {
    pub enabled: bool,
    pub recommend: bool,
    pub search: bool,
    pub watch: bool,
    pub im: bool,
    pub login: bool,
    pub updated_at: Option<String>,
}

impl Default for BiliConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            recommend: true,
            search: true,
            watch: true,
            im: true,
            login: true,
            updated_at: None,
        }
    }
}

pub fn switches_meta() -> Value {
    json!({
        "enabled": { "label": "B 站总开关", "what": "关掉之后除 status 外全部不可用" },
        "recommend": { "label": "刷首页推荐", "what": "首页推荐流（耗 B 站风控额度最多的一个）" },
        "search": { "label": "搜索视频", "what": "按关键词搜" },
        "watch": { "label": "看视频", "what": "详情/字幕/评论/弹幕/抽帧（只读，不耗风控）" },
        "im": { "label": "读私信", "what": "看别人发给我的私信（只读；不会替你把消息标成已读）" },
        "login": { "label": "扫码登录", "what": "重新登录同一个 B 站号" },
    })
}

fn cfg_path(data_dir: &Path) -> PathBuf {
    data_dir.join("config.json")
}

/// Lenient config load for UI/HTTP display (falls back to defaults if missing/corrupt).
pub fn load_config(data_dir: &Path) -> BiliConfig {
    let Ok(raw) = fs::read_to_string(cfg_path(data_dir)) else {
        return BiliConfig::default();
    };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else {
        return BiliConfig::default();
    };
    let Some(obj) = v.as_object() else {
        return BiliConfig::default();
    };
    let mut cfg = BiliConfig::default();
    if let Some(b) = obj.get("enabled").and_then(|x| x.as_bool()) { cfg.enabled = b; }
    if let Some(b) = obj.get("recommend").and_then(|x| x.as_bool()) { cfg.recommend = b; }
    if let Some(b) = obj.get("search").and_then(|x| x.as_bool()) { cfg.search = b; }
    if let Some(b) = obj.get("watch").and_then(|x| x.as_bool()) { cfg.watch = b; }
    if let Some(b) = obj.get("im").and_then(|x| x.as_bool()) { cfg.im = b; }
    if let Some(b) = obj.get("login").and_then(|x| x.as_bool()) { cfg.login = b; }
    cfg.updated_at = obj.get("updatedAt").and_then(|x| x.as_str()).map(String::from);
    cfg
}

/// Strict config load for background IM polling: missing or corrupt file => denied!
pub fn load_config_strict(data_dir: &Path) -> Result<BiliConfig, String> {
    let raw = fs::read_to_string(cfg_path(data_dir)).map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let Some(obj) = v.as_object() else {
        return Err("配置不是对象".into());
    };
    let mut cfg = BiliConfig::default();
    if let Some(b) = obj.get("enabled").and_then(|x| x.as_bool()) { cfg.enabled = b; }
    if let Some(b) = obj.get("recommend").and_then(|x| x.as_bool()) { cfg.recommend = b; }
    if let Some(b) = obj.get("search").and_then(|x| x.as_bool()) { cfg.search = b; }
    if let Some(b) = obj.get("watch").and_then(|x| x.as_bool()) { cfg.watch = b; }
    if let Some(b) = obj.get("im").and_then(|x| x.as_bool()) { cfg.im = b; }
    if let Some(b) = obj.get("login").and_then(|x| x.as_bool()) { cfg.login = b; }
    Ok(cfg)
}

pub fn save_config(data_dir: &Path, patch: &Value) -> Value {
    let Some(obj) = patch.as_object() else {
        return json!({ "ok": false, "error": "配置补丁必须是对象" });
    };
    let valid_keys = ["enabled", "recommend", "search", "watch", "im", "login"];
    let unknown: Vec<&String> = obj.keys().filter(|k| !valid_keys.contains(&k.as_str())).collect();
    if !unknown.is_empty() {
        return json!({
            "ok": false,
            "error": format!("没有这些开关：{:?}", unknown)
        });
    }
    for (k, v) in obj {
        if !v.is_boolean() {
            return json!({
                "ok": false,
                "error": format!("开关 {k} 的值不是布尔（只能是 true/false）")
            });
        }
    }

    let mut cur = load_config(data_dir);
    let mut changed = Vec::new();
    for (k, v) in obj {
        let b = v.as_bool().unwrap();
        let slot = match k.as_str() {
            "enabled" => &mut cur.enabled,
            "recommend" => &mut cur.recommend,
            "search" => &mut cur.search,
            "watch" => &mut cur.watch,
            "im" => &mut cur.im,
            "login" => &mut cur.login,
            _ => continue,
        };
        if *slot != b {
            changed.push(k.clone());
            *slot = b;
        }
    }
    cur.updated_at = Some(Utc::now().to_rfc3339());
    if let Err(e) = write_json_atomic(&cfg_path(data_dir), &cur) {
        return json!({ "ok": false, "error": format!("写不进去：{e}") });
    }
    json!({
        "ok": true,
        "config": cur,
        "changed": changed,
        "switches": switches_meta(),
    })
}

pub fn op_switch(op: &str) -> Option<&'static str> {
    match op {
        "video" | "subtitle" | "subtitle_has" | "comments" | "danmaku" | "frames" => Some("watch"),
        "recommend" => Some("recommend"),
        "search" => Some("search"),
        "im_sessions" | "im_messages" | "im_unread" | "im_inbox" | "im_send" | "im_check" | "im_watch" => Some("im"),
        // ⚠️ 2026-12-11 复审（M1）：`login` 这个独立开关已从界面撤掉，不再当闸门 ——
        //    否则历史配置里关过它的人，界面上再没有任何入口能打开，扫码会永久禁用。
        //    能不能扫码只看 `enabled`（下面 check_op_allowed 先查了）与服务就绪态。
        //    字段本身保留，老配置仍然能存能读，只是不再拦路。
        "login_qr" | "login_poll" => Some("enabled"),
        "seen_mark" | "seen_list" | "seen_has" | "profile_get" | "profile_update"
        | "digest_write" | "digest_list" | "pick" | "status" => Some("enabled"),
        _ => None,
    }
}

pub fn check_op_allowed(cfg: &BiliConfig, op: &str) -> Result<&'static str, (&'static str, String)> {
    if op == "status" {
        return Ok("enabled");
    }
    if !cfg.enabled {
        return Err(("enabled", "B 站总开关是关的".to_string()));
    }
    let Some(sw) = op_switch(op) else {
        return Err(("unknown", format!("内部错误：操作 {op} 没归到任何开关")));
    };
    let on = match sw {
        "enabled" => cfg.enabled,
        "recommend" => cfg.recommend,
        "search" => cfg.search,
        "watch" => cfg.watch,
        "im" => cfg.im,
        "login" => cfg.login,
        _ => false,
    };
    if !on {
        return Err((sw, format!("开关「{sw}」是关的")));
    }
    Ok(sw)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ⚠️ 2026-12-11 复审（M1）回归：`login` 开关界面上已经撤掉，就不能再拿它当闸门 ——
    /// 否则历史配置里关过它的人，扫码按钮会永久禁用且界面无法恢复。
    #[test]
    fn login_ops_are_gated_by_enabled_not_by_login_switch() {
        let mut cfg = BiliConfig::default();
        cfg.login = false;
        for op in ["login_qr", "login_poll"] {
            assert!(check_op_allowed(&cfg, op).is_ok(), "login=false 不该挡住 {op}");
        }
        // 总开关仍然是闸门
        cfg.enabled = false;
        let err = check_op_allowed(&cfg, "login_qr").unwrap_err();
        assert_eq!(err.0, "enabled", "{err:?}");
    }
}
