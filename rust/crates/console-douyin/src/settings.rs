use chrono::Utc;
use console_shared::store::write_json_atomic;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

/// New Douyin configs default to `enabled: false`, `write: false`, `avatar: false` (2026-12-05 isolation).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DouyinConfig {
    pub enabled: bool,
    pub login: bool,
    pub read: bool,
    pub write: bool,
    pub avatar: bool,
    pub updated_at: Option<String>,
}

impl Default for DouyinConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            login: true,
            read: true,
            write: false,
            avatar: false,
            updated_at: None,
        }
    }
}

pub fn switches_meta() -> Value {
    json!({
        "enabled": { "label": "抖音总开关", "what": "关掉之后除 status / config 外全部不可用" },
        "login": { "label": "扫码登录", "what": "发起扫码、轮询登录状态、退出登录" },
        "read": { "label": "只读调研", "what": "搜索、查作品/评论/资料/历史、查登录状态与版本" },
        "write": { "label": "对外写入", "what": "上传视频/封面、投稿发布、发表与回复评论（默认关闭防误发）" },
        "avatar": { "label": "AI 分身", "what": "管理抖音 AI 分身人设、音色、场景与自建代码部署（默认关闭）" },
    })
}

fn cfg_path(data_dir: &Path) -> PathBuf {
    data_dir.join("config.json")
}

pub fn load_config(data_dir: &Path) -> DouyinConfig {
    let Ok(raw) = fs::read_to_string(cfg_path(data_dir)) else {
        return DouyinConfig::default();
    };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else {
        return DouyinConfig::default();
    };
    let Some(obj) = v.as_object() else {
        return DouyinConfig::default();
    };
    let mut cfg = DouyinConfig::default();
    if let Some(b) = obj.get("enabled").and_then(|x| x.as_bool()) { cfg.enabled = b; }
    if let Some(b) = obj.get("login").and_then(|x| x.as_bool()) { cfg.login = b; }
    if let Some(b) = obj.get("read").and_then(|x| x.as_bool()) { cfg.read = b; }
    if let Some(b) = obj.get("write").and_then(|x| x.as_bool()) { cfg.write = b; }
    if let Some(b) = obj.get("avatar").and_then(|x| x.as_bool()) { cfg.avatar = b; }
    cfg.updated_at = obj.get("updatedAt").and_then(|x| x.as_str()).map(String::from);
    cfg
}

pub fn save_config(data_dir: &Path, patch: &Value) -> Value {
    let Some(obj) = patch.as_object() else {
        return json!({ "ok": false, "error": "配置补丁必须是对象" });
    };
    let valid = ["enabled", "login", "read", "write", "avatar"];
    let unknown: Vec<&String> = obj.keys().filter(|k| !valid.contains(&k.as_str())).collect();
    if !unknown.is_empty() {
        return json!({ "ok": false, "error": format!("没有这些开关：{:?}", unknown) });
    }
    for (k, v) in obj {
        if !v.is_boolean() {
            return json!({ "ok": false, "error": format!("开关 {k} 必须是 true/false") });
        }
    }
    let mut cur = load_config(data_dir);
    let mut changed = Vec::new();
    for (k, v) in obj {
        let b = v.as_bool().unwrap();
        let slot = match k.as_str() {
            "enabled" => &mut cur.enabled,
            "login" => &mut cur.login,
            "read" => &mut cur.read,
            "write" => &mut cur.write,
            "avatar" => &mut cur.avatar,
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
    json!({ "ok": true, "config": cur, "changed": changed, "switches": switches_meta() })
}

pub fn path_to_op(rel: &str) -> Option<&'static str> {
    match rel {
        "auth/status" => Some("auth_status"),
        "auth/login/begin" => Some("auth_login_begin"),
        "auth/login/complete" => Some("auth_login_complete"),
        "auth/logout" => Some("auth_logout"),
        "search/all" => Some("search_all"),
        "search/video" => Some("search_video"),
        "search/image-text" => Some("search_image_text"),
        "search/users" => Some("search_users"),
        "video/list" => Some("video_list"),
        "video/get" => Some("video_get"),
        "video/text" => Some("video_text"),
        "video/upload" => Some("video_upload"),
        "video/upload-image" => Some("video_upload_image"),
        "video/publish" => Some("video_publish"),
        "comment/list" => Some("comment_list"),
        "comment/reply-list" => Some("comment_reply_list"),
        "comment/create" => Some("comment_create"),
        "comment/reply" => Some("comment_reply"),
        "user/profile" => Some("user_profile"),
        "user/follower-count" => Some("user_follower_count"),
        "user/likes" => Some("user_likes"),
        "user/favorites" => Some("user_favorites"),
        "user/following" => Some("user_following"),
        "user/mutuals" => Some("user_mutuals"),
        "history/video" => Some("history_video"),
        "history/live" => Some("history_live"),
        "history/comment" => Some("history_comment"),
        "history/search" => Some("history_search"),
        "avatar/call" => Some("avatar_call"),
        "cli/version" => Some("cli_version"),
        "cli/check-update" => Some("cli_check_update"),
        _ => None,
    }
}

pub fn op_switch(op: &str) -> Option<&'static str> {
    match op {
        "auth_status" | "search_all" | "search_video" | "search_image_text" | "search_users"
        | "video_list" | "video_get" | "video_text" | "comment_list" | "comment_reply_list"
        | "user_profile" | "user_follower_count" | "user_likes" | "user_favorites"
        | "user_following" | "user_mutuals" | "history_video" | "history_live"
        | "history_comment" | "history_search" | "cli_version" | "cli_check_update" => Some("read"),
        // ⚠️ 2026-12-11 复审（M1）：`login` 独立开关已从界面撤掉，不再当闸门
        //    （老配置关过它的人界面上没有入口能再打开，扫码会永久禁用）。
        //    登录/登出只看总开关 `enabled`，字段保留兼容旧配置。
        "auth_login_begin" | "auth_login_complete" | "auth_logout" => Some("enabled"),
        "video_upload" | "video_upload_image" | "video_publish" | "comment_create"
        | "comment_reply" => Some("write"),
        "avatar_call" => Some("avatar"),
        _ => None,
    }
}

pub fn check_op_allowed(data_dir: &Path, op: &str) -> Result<DouyinConfig, (&'static str, String)> {
    let cfg = load_config(data_dir);
    if !cfg.enabled {
        return Err(("enabled", "抖音模块总开关已关闭（enabled=false）".into()));
    }
    let Some(sw) = op_switch(op) else {
        return Err(("unknown", format!("未登记的操作：{op}")));
    };
    let on = match sw {
        "enabled" => cfg.enabled,
        "login" => cfg.login,
        "read" => cfg.read,
        "write" => cfg.write,
        "avatar" => cfg.avatar,
        _ => false,
    };
    if !on {
        return Err((sw, format!("抖音「{sw}」开关已关闭（{sw}=false），请先经用户确认后开启")));
    }
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ⚠️ 2026-12-11 复审（M1）回归：`login` 开关界面上已经没了，就不能再拿它当闸门 ——
    /// 否则历史配置里关过它的人，扫码按钮会永久禁用且无法恢复。
    #[test]
    fn login_ops_are_gated_by_enabled_not_by_login_switch() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("config.json"),
            json!({ "enabled": true, "login": false, "read": false }).to_string(),
        )
        .unwrap();
        for op in ["auth_login_begin", "auth_login_complete", "auth_logout"] {
            assert!(
                check_op_allowed(tmp.path(), op).is_ok(),
                "login=false 不该挡住 {op}"
            );
        }
        // 总开关仍然是闸门：关了全拒
        std::fs::write(
            tmp.path().join("config.json"),
            json!({ "enabled": false, "login": true }).to_string(),
        )
        .unwrap();
        let err = check_op_allowed(tmp.path(), "auth_login_begin").unwrap_err();
        assert_eq!(err.0, "enabled", "{err:?}");
    }
}
