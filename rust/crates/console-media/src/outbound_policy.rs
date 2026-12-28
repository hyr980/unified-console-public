use super::*;
use chrono::Timelike;

/// Account limits and member limits are cumulative. A member setting can only tighten
/// a shared limit. A missing member override does not create a second default quota.
pub(super) struct Limit {
    pub bucket: String,
    pub max: i64,
    pub window: i64,
    pub cooldown: i64,
}
fn limit_value(cfg: &Value, key: &str, default: i64) -> Result<i64, String> {
    match cfg.get(key) {
        None => Ok(default),
        Some(v) => v
            .as_i64()
            .filter(|n| (-1..=1_000_000).contains(n))
            .ok_or_else(|| format!("invalid-policy:{key}")),
    }
}
fn time_of_day(cfg: &Value, k: &str, default: &str) -> Result<u32, String> {
    let raw = cfg
        .get(k)
        .map_or(Some(default), Value::as_str)
        .ok_or("invalid-quiet-hours")?;
    let time =
        chrono::NaiveTime::parse_from_str(raw, "%H:%M").map_err(|_| "invalid-quiet-hours")?;
    Ok(time.num_seconds_from_midnight() / 60)
}
pub(super) fn quiet(cfg: &Value, member: &str, owner: bool, minute: u32) -> Result<(), String> {
    for scope in ["", member] {
        let k = format!("interaction/{scope}/安静时段/");
        if cfg[format!("{k}启用免打扰")] != true
            || (owner && cfg[format!("{k}本人消息例外")] == true)
        {
            continue;
        }
        let start = time_of_day(cfg, &format!("{k}开始"), "23:00")?;
        let end = time_of_day(cfg, &format!("{k}结束"), "08:00")?;
        if if start < end {
            (start..end).contains(&minute)
        } else {
            minute >= start || minute < end
        } {
            return Err("quiet-hours".into());
        }
    }
    Ok(())
}
pub(super) fn streak(cfg: &Value, member: &str, account: &str, peer: &str, last_peer_ms: i64, now: i64) -> Result<Vec<Limit>, String> {
    // Include sends in the same second. An ambiguous timestamp cannot free quota.
    let start = (last_peer_ms / 1000).clamp(0, now);
    let window = (now - start).max(1);
    let pair = crate::service::stable_hash(&json!([account, peer]).to_string());
    ["", member].into_iter().map(|scope| {
        let key = format!("interaction/{scope}/私信互动/无回复连发上限");
        Ok(Limit {
            bucket: format!("streak/{pair}/{}", crate::service::stable_hash(scope)),
            max: limit_value(cfg, &key, if scope.is_empty() { 3 } else { -1 })?,
            window,
            cooldown: 0,
        })
    }).collect()
}

pub(super) fn limits(
    cfg: &Value,
    member: &str,
    op: &str,
    target: &Value,
    owner: bool,
) -> Result<Vec<Limit>, String> {
    let mut out = Vec::new();
    for scope in ["", member] {
        let shared = scope.is_empty();
        let prefix = format!("interaction/{scope}/");
        let bucket = if shared {
            "shared".into()
        } else {
            format!("member:{}", crate::service::stable_hash(scope))
        };
        let read = |k: &str, default: i64| {
            limit_value(
                cfg,
                &format!("{prefix}{k}"),
                if shared { default } else { -1 },
            )
        };
        let mut daily =
            |k: &str, n: i64, gap: &str, mult: i64, default: i64| -> Result<(), String> {
                let max = read(k, n)?;
                let gap = if gap.is_empty() {
                    0
                } else {
                    read(gap, default)?.max(0) * mult
                };
                out.push(Limit {
                    bucket: format!("{bucket}/{k}"),
                    max,
                    window: 0,
                    cooldown: gap,
                });
                Ok(())
            };
        match op {
            "interact_like" => daily("点赞与收藏/每日作品点赞", 30, "点赞与收藏/最短间隔", 1, 10)?,
            "interact_favorite" => daily("点赞与收藏/每日收藏", 10, "点赞与收藏/最短间隔", 1, 10)?,
            "interact_share" => daily("点赞与收藏/每日转发", 3, "点赞与收藏/最短间隔", 1, 10)?,
            "creation_submit" => daily("内容发布/每日投稿", 2, "内容发布/最短间隔", 60, 30)?,
            "comment_post" | "comment_reply" => daily("评论与回复/每日评论", 20, "", 1, 0)?,
            "follow" => daily("关注与粉丝/每日关注", 3, "关注与粉丝/间隔", 60, 5)?,
            "unfollow" => daily("关注与粉丝/每日取关", 0, "关注与粉丝/间隔", 60, 5)?,
            _ => {}
        }
        if matches!(
            op,
            "dm_reply" | "dm_send" | "group_send" | "interact_share" | "chat_attachment"
        ) && !owner
        {
            let contact =
                crate::service::stable_hash(target["targetId"].as_str().ok_or("missing-target")?);
            if target["targetType"] == "dm" {
                daily("通用限制/每日私信", 50, "", 1, 0)?;
                if op == "dm_reply" {
                    daily("私信互动/每日回复", 50, "", 1, 0)?;
                } else {
                    daily("通用限制/每日主动联系", 5, "", 1, 0)?;
                    daily("私信互动/每日主动私信", 5, "", 1, 0)?;
                }
                out.push(Limit {
                    bucket: format!("{bucket}/dm/{contact}"),
                    max: read("私信互动/每人每小时", 10)?,
                    window: 3600,
                    cooldown: read("私信互动/冷却", 30)?
                        .max(read("通用限制/对话冷却", 15)?)
                        .max(0)
                        * 60,
                });
            } else {
                daily("群聊互动/每日发言", 30, "", 1, 0)?;
                let unit = match cfg
                    .get(format!("{prefix}群聊互动/unit"))
                    .and_then(Value::as_str)
                    .unwrap_or("分钟")
                {
                    "秒" => 1,
                    "分钟" => 60,
                    "小时" => 3600,
                    "天" => 86400,
                    _ => return Err("invalid-group-unit".into()),
                };
                out.push(Limit {
                    bucket: format!("{bucket}/group/{contact}"),
                    max: read("群聊互动/max", 5)?,
                    window: limit_value(cfg, &format!("{prefix}群聊互动/gap"), 30)?.max(1) * unit,
                    cooldown: 0,
                });
            }
        }
    }
    Ok(out)
}
#[test]
fn overnight_owner_exception_and_member_override() {
    let mut cfg =
        json!({"interaction//安静时段/启用免打扰":true,"interaction//安静时段/本人消息例外":true});
    for minute in [0, 479, 1380, 1439] {
        assert!(quiet(&cfg, "a", false, minute).is_err());
        assert!(quiet(&cfg, "a", true, minute).is_ok())
    }
    for minute in [480, 1379] {
        assert!(quiet(&cfg, "a", false, minute).is_ok())
    }
    cfg["interaction/a/安静时段/启用免打扰"] = json!(true);
    assert!(quiet(&cfg, "a", true, 10).is_err());
    assert!(quiet(&cfg, "b", true, 10).is_ok());
}
