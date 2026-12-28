//! P4 扩展能力登记表与授权闸门（诚实声明：真实站点未验证的能力一律不标为可用）。
//!
//! 主库设计 §7 P4：「推荐、搜索、动态、直播、收藏、互动、创作、平台特有功能——每项列明支持范围、
//! 权限、失败处理与验证记录，未验证能力不标为可用」。
//!
//! 本模块只做**登记与闸门**：
//!   - 每项能力写明平台、权限点、支持范围说明、失败时返回的原因码、验证状态（`unverified` = 尚未在真实站点验证）。
//!   - B 站视频搜索与首页推荐已通过真实网页会话验证，只有 public_browse=allow 时可直接调用。
//!   - 当前实例是否在线、账号是否确认和页面分区等运行时条件由 media_call 另行校验。

use serde::Serialize;
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verification {
    /// 未在真实站点验证：不标为可用，不据此发起任何动作。
    Unverified,
    /// 已在真实站点验证。
    Verified,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Capability {
    pub platform: &'static str,
    /// 能力标识（工具/前端用它查询与授权）。
    pub id: &'static str,
    /// 所属权限点（media/config.json 的 8 个点之一，作为粗粒度闸门）。
    pub permission_point: &'static str,
    /// 支持范围（中文，逐项写清；未验证前只是范围描述）。
    pub scope: &'static str,
    /// 失败时的原因码（统一风格 capability-*）。
    pub failure_code: &'static str,
    pub verification: Verification,
}

/// P4 扩展能力登记表（B 站 + 抖音）。每项都有权限点、范围、失败码与验证状态。
/// 覆盖七页签涉及的只读查询与受限写能力；所有未实测项一律 `Unverified` + `capability-unverified`。
/// 权限点取 media/config.json 的 8 点：public_browse / private_content / interact / send_message /
/// publish / delete / consume / page_control。
pub const CAPABILITIES: &[Capability] = &[
    // ── B 站：只读查询（工具与能力 / 创作与投稿 / 互动策略 / 消息与值班）──
    Capability { platform: "bili", id: "recommend_feed", permission_point: "public_browse", scope: "首页推荐视频流（只读）", failure_code: "adapter-failed", verification: Verification::Verified },
    Capability { platform: "bili", id: "search", permission_point: "public_browse", scope: "关键词搜索视频（只读）", failure_code: "adapter-failed", verification: Verification::Verified },
    Capability { platform: "bili", id: "user_videos", permission_point: "public_browse", scope: "指定用户主页投稿作品列表（只读，分页；mid）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "bili", id: "comments_replies", permission_point: "public_browse", scope: "评论楼中楼回复列表（只读，按 bvid+rootId 分页）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "bili", id: "danmaku", permission_point: "public_browse", scope: "视频弹幕（只读，按 cid 取 XML；不发送弹幕）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "bili", id: "video_seek", permission_point: "interact", scope: "当前作品页播放器按秒定位（受控交互，不下载/不取流地址）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "bili", id: "subtitles", permission_point: "public_browse", scope: "当前页面已加载的原生字幕轨（只读；自定义字幕/ASR 不含）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "bili", id: "transcript", permission_point: "public_browse", scope: "音频转录正文（真实站点未提供来源；仅本地合成/本地视频引擎）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "bili", id: "messages_list", permission_point: "private_content", scope: "私信会话列表只读（只含会话引用，不含正文，绝不实现发送）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "bili", id: "group_list", permission_point: "private_content", scope: "群聊会话列表只读（只含群引用，不含正文，绝不实现发送）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "bili", id: "moments", permission_point: "public_browse", scope: "关注动态流（只读）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "bili", id: "live", permission_point: "public_browse", scope: "直播间状态与列表（只读；不发送弹幕）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "bili", id: "favorites", permission_point: "public_browse", scope: "收藏夹列表与内容（只读）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "bili", id: "watch_later", permission_point: "public_browse", scope: "稍后再看列表（只读）", failure_code: "capability-unverified", verification: Verification::Unverified },
    // ── B 站：写/受控能力（互动策略 / 消息与值班 / 创作与投稿）──
    Capability { platform: "bili", id: "interact_like", permission_point: "interact", scope: "给视频点赞/取消（会改变账号状态；写模板不入 media_call 枚举）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "bili", id: "interact_coin", permission_point: "interact", scope: "给视频投币（消耗账号资产）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "bili", id: "interact_favorite", permission_point: "interact", scope: "收藏/取消收藏视频（写模板不入 media_call 枚举）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "bili", id: "send_message", permission_point: "send_message", scope: "私信/群聊发送（仅 P2 受控状态机路径，禁止通用点击补发）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "bili", id: "creation", permission_point: "publish", scope: "投稿/发布稿件（仅受限 browser_control 创作中心，不另造编辑器/API）", failure_code: "capability-unverified", verification: Verification::Unverified },
    // ── 抖音：只读查询 ──
    Capability { platform: "douyin", id: "recommend_feed", permission_point: "public_browse", scope: "推荐视频流（只读；DOM 模板）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "douyin", id: "search", permission_point: "public_browse", scope: "关键词搜索视频（只读；DOM 模板）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "douyin", id: "user_videos", permission_point: "public_browse", scope: "指定用户主页作品列表（只读，分页；userId）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "douyin", id: "comments_replies", permission_point: "public_browse", scope: "评论楼中楼回复列表（只读，按 itemId+rootId 分页）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "douyin", id: "video_seek", permission_point: "interact", scope: "当前作品页播放器按秒定位（受控交互，不下载/不取流地址）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "douyin", id: "subtitles", permission_point: "public_browse", scope: "当前页面已加载的原生字幕轨（只读；自定义字幕/ASR 不含）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "douyin", id: "transcript", permission_point: "public_browse", scope: "音频转录正文（真实站点未提供来源；仅本地合成/本地视频引擎）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "douyin", id: "messages_list", permission_point: "private_content", scope: "私信会话列表只读（只含会话引用，不含正文，绝不实现发送）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "douyin", id: "group_list", permission_point: "private_content", scope: "群聊会话列表只读（只含群引用，不含正文，绝不实现发送）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "douyin", id: "moments", permission_point: "public_browse", scope: "关注动态流（只读）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "douyin", id: "live", permission_point: "public_browse", scope: "直播状态与列表（只读）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "douyin", id: "favorites", permission_point: "public_browse", scope: "收藏列表（只读）", failure_code: "capability-unverified", verification: Verification::Unverified },
    // ── 抖音：写/受控能力（无弹幕能力）──
    Capability { platform: "douyin", id: "interact_like", permission_point: "interact", scope: "点赞/取消（会改变账号状态；写模板不入 media_call 枚举）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "douyin", id: "interact_favorite", permission_point: "interact", scope: "收藏/取消收藏（写模板不入 media_call 枚举）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "douyin", id: "interact_share", permission_point: "interact", scope: "分享（仅生成站内分享动作，不外发）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "douyin", id: "send_message", permission_point: "send_message", scope: "私信/群聊发送（仅 P2 受控状态机路径，禁止通用点击补发）", failure_code: "capability-unverified", verification: Verification::Unverified },
    Capability { platform: "douyin", id: "creation", permission_point: "publish", scope: "发布作品（仅受限 browser_control 创作中心，不另造编辑器/API）", failure_code: "capability-unverified", verification: Verification::Unverified },
];

/// 已经写好固定只读脚本模板、可在**隔离合成环境**回归的 P4 查询（与真实站点验证状态分开）。
pub const SYNTHETIC_READY_OPS: &[(&str, &str)] = &[
    ("bili", "search"), ("bili", "recommend_feed"), ("bili", "danmaku"),
    ("bili", "user_videos"), ("bili", "comments_replies"), ("bili", "messages_list"), ("bili", "group_list"),
    ("douyin", "search"), ("douyin", "recommend_feed"),
    ("douyin", "user_videos"), ("douyin", "comments_replies"), ("douyin", "messages_list"), ("douyin", "group_list"),
];

/// 隔离开关：环境变量 MEDIA_P4_SYNTHETIC_QUERIES=1 时，允许对「已实现只读脚本」的能力在**合成/本地页面**上执行回归；
/// 默认关闭。该开关不改变真实站点验证状态。
pub fn synthetic_queries_enabled() -> bool {
    std::env::var("MEDIA_P4_SYNTHETIC_QUERIES").ok().as_deref() == Some("1")
}

pub fn synthetic_ready(platform: &str, id: &str) -> bool {
    SYNTHETIC_READY_OPS.iter().any(|(p, c)| *p == platform && *c == id)
}

pub fn for_platform(platform: &str) -> Vec<Capability> {
    CAPABILITIES.iter().copied().filter(|c| c.platform == platform).collect()
}

pub fn find(platform: &str, id: &str) -> Option<Capability> {
    CAPABILITIES.iter().copied().find(|c| c.platform == platform && c.id == id)
}

/// 某成员在某平台的 P4 能力目录（严格如实：未在真实站点验证的项 available 恒为 false）。
pub fn catalog_json(platform: &str, member_policy: &dyn Fn(&str) -> &'static str) -> Vec<Value> {
    for_platform(platform).into_iter().map(|c| {
        let policy = member_policy(c.permission_point);
        let verified = matches!(c.verification, Verification::Verified);
        let mut reasons = Vec::new();
        if !verified { reasons.push("capability-unverified"); }
        match policy {
            "allow" => (),
            "ask" => reasons.push("approval-required"),
            _ => reasons.push("policy-deny"),
        }
        let note = match (verified, policy) {
            (false, _) => "尚未通过真实站点验证",
            (true, "allow") => "已通过真实站点验证，可经 media_call 只读查询",
            (true, "ask") => "已通过真实站点验证，需要用户确认",
            (true, _) => "已通过真实站点验证，当前成员没有该权限",
        };
        json!({
            "platform": c.platform, "id": c.id, "permissionPoint": c.permission_point, "policy": policy,
            "scope": c.scope, "failureCode": c.failure_code,
            "verification": c.verification, "verifiedOnRealSite": verified,
            "available": reasons.is_empty(), "syntheticReady": synthetic_ready(platform, c.id),
            "unavailableReasons": reasons, "note": note,
        })
    }).collect()
}

/// 目录授权闸门：只判定成员是否有直接调用资格，不执行实际操作。
/// 未知能力 → `capability-unknown`；策略 deny → `policy-deny`（先看成员权限）；未验证 → 能力自己的 failure_code。
pub fn check_capability(platform: &str, id: &str, policy: &str) -> Result<(), Value> {
    let Some(c) = find(platform, id) else {
        return Err(json!({"ok": false, "code": "capability-unknown", "missing_reason": format!("{platform} 没有登记这个扩展能力：{id}")}));
    };
    if !matches!(policy, "allow" | "ask") {
        return Err(json!({"ok": false, "code": "policy-deny", "missing_reason": format!("成员在 {platform} 没有「{}」权限", c.permission_point), "capability": c.id}));
    }
    match c.verification {
        Verification::Unverified => Err(json!({"ok": false, "code": c.failure_code, "missing_reason": format!("能力 {}（{}）尚未通过真实站点验证，不能使用；范围仅登记为：{}", c.id, platform, c.scope), "capability": c.id, "verification": "unverified"})),
        Verification::Verified if policy == "ask" => Err(json!({"ok":false, "code":"approval-required", "missing_reason":"该操作需要用户确认", "capability":c.id})),
        Verification::Verified => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    // ── 额外：真实站点结果来源说明与闸门细节 ──
    #[test]
    fn verified_requires_explicit_grant_and_ask_is_not_allow() {
        let c = find("bili", "search").unwrap();
        assert_eq!(c.verification, Verification::Verified, "B 站搜索已实测，标 Verified");
        assert!(check_capability("bili", "search", "allow").is_ok(), "有明确 allow 才放行");
        assert_eq!(check_capability("bili", "search", "ask").unwrap_err()["code"], "approval-required", "ask 不等于 allow，需用户确认");
        assert_eq!(check_capability("bili", "search", "deny").unwrap_err()["code"], "policy-deny");
        // 其他仍未验证的能力一律 capability-unverified
        for (p, id) in [("bili", "danmaku"), ("bili", "live"), ("bili", "interact_like"), ("douyin", "search"), ("douyin", "recommend_feed"), ("douyin", "interact_like"), ("douyin", "creation")] {
            assert_eq!(check_capability(p, id, "allow").unwrap_err()["code"], "capability-unverified", "{p}/{id} 未实测必须拒绝");
        }
    }

    use super::*;

    #[test]
    fn catalog_only_exposes_verified_bili_video_queries() {
        let mut total = 0;
        for p in ["bili", "douyin"] {
            let list = catalog_json(p, &|_| "allow");
            total += list.len();
            for c in &list {
                if p == "bili" && (c["id"] == "search" || c["id"] == "recommend_feed") {
                    assert_eq!(c["available"], true);
                    assert_eq!(c["verifiedOnRealSite"], true);
                    assert_eq!(c["verification"], "verified");
                    assert_eq!(c["unavailableReasons"], json!([]));
                    assert_eq!(c["permissionPoint"], "public_browse");
                    continue;
                }
                assert_eq!(c["available"], false, "未验证的能力不得标为可用：{c}");
                assert_eq!(c["verifiedOnRealSite"], false);
                assert_eq!(c["verification"], "unverified");
                assert!(c["unavailableReasons"].as_array().unwrap().iter().any(|x| x == "capability-unverified"));
                assert!(!c["scope"].as_str().unwrap().is_empty());
                assert!(!c["failureCode"].as_str().unwrap().is_empty());
                assert!(["public_browse", "page_control", "interact", "send_message", "publish", "delete", "consume", "private_content"].contains(&c["permissionPoint"].as_str().unwrap()), "权限点必须是 8 个已定义点之一：{c}");
            }
        }
        assert!(total >= 16, "两个平台都要有实质条目：{total}");
        // 设计里点名的类别两个平台都登记到了
        for p in ["bili", "douyin"] {
            let ids: Vec<String> = for_platform(p).iter().map(|c| c.id.to_string()).collect();
            for want in ["recommend_feed", "search", "moments", "live", "favorites", "interact_like", "interact_favorite", "creation", "user_videos", "comments_replies", "video_seek", "subtitles", "transcript", "messages_list", "group_list", "send_message"] {
                assert!(ids.iter().any(|i| i == want), "{p} 缺少 {want}：{ids:?}");
            }
        }
        assert!(for_platform("bili").iter().any(|c| c.id == "danmaku"));
        assert!(!for_platform("douyin").iter().any(|c| c.id == "danmaku"), "抖音无弹幕能力");
        assert!(for_platform("douyin").iter().any(|c| c.id == "interact_share"));
        assert_eq!(CAPABILITIES.iter().filter(|c| c.verification == Verification::Verified).count(), 2);
    }

    #[test]
    fn gate_requires_verified_capability_and_explicit_grant() {
        // 即使成员权限是 allow，未验证能力也一律拒绝，原因码明确
        for p in ["bili", "douyin"] {
            for c in for_platform(p) {
                if c.verification == Verification::Verified {
                    assert!(check_capability(p, c.id, "allow").is_ok());
                    for (policy, reason) in [("ask","approval-required"), ("deny","policy-deny"), ("bogus","policy-deny")] {
                        assert_eq!(check_capability(p, c.id, policy).unwrap_err()["code"], reason);
                        let items = catalog_json(p, &|_| policy);
                        let entry = items.iter().find(|v| v["id"] == c.id).unwrap();
                        assert_eq!(entry["available"], false);
                        assert_eq!(entry["unavailableReasons"], json!([reason]));
                        assert_eq!(entry["verifiedOnRealSite"], true);
                    }
                    continue;
                }
                let err = check_capability(p, c.id, "allow").unwrap_err();
                assert_eq!(err["ok"], false);
                assert_eq!(err["code"], "capability-unverified", "{p}/{} → {err}", c.id);
                assert_eq!(err["verification"], "unverified");
                assert!(!err["missing_reason"].as_str().unwrap().is_empty());
                // ask 也不放行（不是放行条件，仍是未验证）
                assert_eq!(check_capability(p, c.id, "ask").unwrap_err()["code"], "capability-unverified");
                // deny → policy-deny 在前（先看权限）
                assert_eq!(check_capability(p, c.id, "deny").unwrap_err()["code"], "policy-deny");
            }
        }
        // 未知能力、跨平台能力（bili 的 danmaku 拿去 douyin）都拒绝
        assert_eq!(check_capability("bili", "no_such_cap", "allow").unwrap_err()["code"], "capability-unknown");
        assert_eq!(check_capability("douyin", "danmaku", "allow").unwrap_err()["code"], "capability-unknown");
        assert_eq!(check_capability("weibo", "search", "allow").unwrap_err()["code"], "capability-unknown");
        // 目录中禁止的能力不可用
        let denied = catalog_json("bili", &|_| "deny");
        assert!(denied.iter().all(|c| c["policy"] == "deny" && c["available"] == false));
        let allowed = catalog_json("bili", &|pt| if pt == "interact" { "ask" } else { "allow" });
        let like = allowed.iter().find(|c| c["id"] == "interact_like").unwrap();
        assert_eq!(like["policy"], "ask");
        assert_eq!(like["available"], false);
    }
}
