//! Explicit media writes. Fixed actions only. Attachment paths require per-file approval.
use crate::{MediaService, Policy};
#[path = "outbound_policy.rs"]
mod policy;
use policy::Limit;
use serde_json::{json, Value};
use std::path::Path;
pub const OPS: &[&str] = &[
    "comment_post",
    "comment_reply",
    "dm_send",
    "dm_reply",
    "group_send",
    "interact_coin",
    "interact_share",
    "creation_submit",
    "follow",
    "unfollow",
    "block_user",
    "remove_follower",
    "chat_attachment",
];
fn id(args: &Value, k: &str) -> Result<String, String> {
    let s = args[k].as_str().unwrap_or("");
    if s.is_empty()
        || s.len() > 200
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    {
        return Err(format!("{k} 需要稳定 ID"));
    }
    Ok(s.to_owned())
}
pub fn prepare(p: &str, op: &str, a: &Value) -> Result<Value, String> {
    let mut v = json!({"requestId":id(a,"requestId")?});
    if matches!(
        op,
        "interact_coin" | "comment_post" | "comment_reply" | "interact_share"
    ) {
        let k = if p == "bili" { "bvid" } else { "itemId" };
        let x = id(a, k)?;
        if if p == "bili" {
            !(x.starts_with("BV") && x.len() == 12 && x.bytes().all(|b| b.is_ascii_alphanumeric()))
        } else {
            x.len() < 8 || !x.bytes().all(|b| b.is_ascii_digit())
        } {
            return Err("作品 ID 不合法".into());
        }
        v[k] = json!(x);
    }
    if matches!(
        op,
        "comment_post" | "comment_reply" | "dm_send" | "group_send"
    ) {
        let t = a["text"].as_str().unwrap_or("").trim();
        if t.is_empty() || t.chars().count() > 500 || t.chars().any(|c| c.is_control() && c != '\n')
        {
            return Err("正文须为 1 至 500 字".into());
        }
        v["text"] = json!(t);
    }
    match op {
        "comment_reply" => v["rootId"] = json!(id(a, "rootId")?),
        "interact_coin" => {
            if p != "bili" || !matches!(a["amount"].as_u64(), Some(1 | 2)) {
                return Err("仅 B 站可投 1 或 2 枚硬币".into());
            }
            v["amount"] = a["amount"].clone();
        }
        "follow" | "unfollow" | "block_user" | "remove_follower" => {
            let target = id(a, "targetId")?;
            if !crate::config::valid_owner_id_for(p, &target) {
                return Err("请提供平台稳定账号 ID".into());
            }
            v["targetId"] = json!(target);
        }
        "dm_send" | "group_send" | "interact_share" | "chat_attachment" => {
            v["targetId"] = json!(id(a, "targetId")?);
            v["targetType"] = match op {
                "dm_send" => json!("dm"),
                "group_send" => json!("group"),
                _ => match a["targetType"].as_str() {
                    Some("dm" | "group") => a["targetType"].clone(),
                    _ => return Err("targetType 须为 dm 或 group".into()),
                },
            };
            if op == "chat_attachment" {
                let path = a["path"].as_str().ok_or("缺少附件路径")?;
                let f = Path::new(path);
                if !f.is_absolute()
                    || path.len() > 1024
                    || path.chars().any(char::is_control)
                    || a["authorized"] != true
                {
                    return Err("附件需要用户指定本地绝对路径和 authorized:true".into());
                }
                let kind = match f
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase()
                    .as_str()
                {
                    "png" | "jpg" | "jpeg" | "webp" => "image",
                    "mov" | "mp4" | "webm" => "video",
                    "pdf" | "txt" => "file",
                    _ => return Err("仅支持图片、视频、PDF 与纯文本附件".into()),
                };
                v["path"] = json!(path);
                v["authorized"] = json!(true);
                v["kind"] = json!(kind);
            }
            if op == "interact_share" {
                v["text"] = if p == "bili" {
                    json!(format!(
                        "https://www.bilibili.com/video/{}/",
                        v["bvid"].as_str().unwrap()
                    ))
                } else {
                    json!(format!(
                        "https://www.douyin.com/video/{}",
                        v["itemId"].as_str().unwrap()
                    ))
                };
            }
        }
        "creation_submit" => v["creationId"] = json!(id(a, "creationId")?),
        "comment_post" => {}
        _ => return Err("unsupported-op".into()),
    }
    Ok(v)
}
/// 校验聊天附件的真实文件存在性、大小上限与内容魔数，防止仅凭扩展名伪造上传。
pub fn validate_attachment_file(path: &Path, kind: &str) -> Result<(), String> {
    use std::io::Read;
    let meta = std::fs::metadata(path).map_err(|_| "附件文件不存在或无法读取".to_string())?;
    if !meta.is_file() || meta.len() == 0 {
        return Err("附件不是有效的非空文件".into());
    }
    let max_bytes: u64 = match kind {
        "image" => 20 * 1024 * 1024,
        "video" => 500 * 1024 * 1024,
        "file" => 50 * 1024 * 1024,
        _ => return Err("不支持的附件类型".into()),
    };
    if meta.len() > max_bytes {
        return Err(format!("附件大小（{} 字节）超过上限（{max_bytes} 字节）", meta.len()));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut file = std::fs::File::open(path).map_err(|_| "附件文件无法打开".to_string())?;
    let mut head = [0u8; 512];
    let n = file.read(&mut head).map_err(|_| "附件文件头读取失败".to_string())?;
    let b = &head[..n];
    let magic_ok = match ext.as_str() {
        "png" => b.starts_with(b"\x89PNG\r\n\x1a\n"),
        "jpg" | "jpeg" => b.starts_with(&[0xFF, 0xD8, 0xFF]),
        "webp" => b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP",
        "mp4" | "mov" => {
            b.len() >= 8 && matches!(&b[4..8], b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free" | b"skip")
        }
        "webm" => b.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]),
        "pdf" => b.starts_with(b"%PDF-"),
        "txt" => !b.contains(&0),
        _ => false,
    };
    if !magic_ok {
        return Err(format!("附件内容格式与扩展名 .{ext} 不匹配"));
    }
    Ok(())
}

pub fn script(p: &str, op: &str, v: &Value) -> String {
    format!(
        "(async (p, op, a) => {{ {} }})({},{},{})",
        include_str!("outbound.js"),
        json!(p),
        json!(op),
        v
    )
}

pub fn pending_submissions(
    root: &Path,
    p: &str,
) -> Result<std::collections::HashSet<String>, String> {
    let file = crate::creation::dir(root).join(p).join("outbound.json");
    let rows: Vec<(String, String, i64, i64)> = match std::fs::read(file) {
        Ok(b) => serde_json::from_slice(&b).map_err(|_| "outbound-ledger-corrupt")?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(_) => return Err("outbound-ledger-unreadable".into()),
    };
    Ok(rows
        .into_iter()
        .filter_map(|r| r.0.strip_prefix("creation:").map(String::from))
        .collect())
}

// Keep only request keys and timestamps. A failed/unknown dispatch is never retried automatically.
#[cfg(test)]
fn reserve(
    dir: &Path,
    key: &str,
    kind: &str,
    units: i64,
    max: i64,
    period: i64,
    cooldown: i64,
) -> Result<(), String> {
    reserve_all(
        dir,
        key,
        kind,
        units,
        vec![Limit {
            bucket: kind.into(),
            max,
            window: period,
            cooldown,
        }],
        chrono::Utc::now().timestamp(),
    )
}
#[cfg(test)]
fn reserve_all(dir: &Path, key: &str, kind: &str, units: i64, limits: Vec<Limit>, now: i64) -> Result<(), String> {
    reserve_checked(dir, key, kind, units, limits, now, false)
}

fn reserve_checked(
    dir: &Path,
    key: &str,
    kind: &str,
    units: i64,
    limits: Vec<Limit>,
    now: i64,
    approved: bool,
) -> Result<(), String> {
    let file = dir.join("outbound.json");
    let mut rows: Vec<(String, String, i64, i64)> = match std::fs::read(&file) {
        Ok(b) => serde_json::from_slice(&b).map_err(|_| "outbound-ledger-corrupt")?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(_) => return Err("outbound-ledger-unreadable".into()),
    };
    if rows.iter().any(|r| r.0 == key) {
        return Err("duplicate-or-unknown".into());
    }
    let mut over = false;
    for Limit {
        bucket,
        max,
        window: period,
        cooldown,
    } in &limits
    {
        let start = if *period == 0 {
            (now + 28800).div_euclid(86400) * 86400 - 28800
        } else {
            now - period
        };
        let mut used = 0i64;
        for r in rows.iter().filter(|r| &r.1 == bucket) {
            if r.2 >= start {
                used += r.3
            }
            if *cooldown > 0 && now.saturating_sub(r.2) < *cooldown {
                return Err("cooldown".into());
            }
        }
        if *max == 0 || (kind == "interact_coin" && *max > 0 && used + units > *max) {
            return Err("hard-limit".into());
        }
        over |= *max > 0 && used + units > *max;
    }
    if over && !approved { return Err("daily-or-window-limit".into()); }
    for lim in limits {
        rows.push((key.into(), lim.bucket, now, units));
    }
    debug_assert!(rows.last().is_some_and(|x| x.1 == kind));
    std::fs::create_dir_all(dir).map_err(|_| "outbound-storage")?;
    let tmp = file.with_extension("pending");
    std::fs::write(&tmp, serde_json::to_vec(&rows).unwrap())
        .and_then(|_| std::fs::rename(&tmp, &file))
        .map_err(|_| "outbound-storage".to_string())
}
// Only roll back the most recent reservation on a definitive pre-click refusal.
// Transport errors, timeouts, malformed returns and post-click ambiguity stay reserved.
pub fn release_refused(
    root: &Path,
    p: &str,
    op: &str,
    v: &Value,
    code: &str,
) -> Result<(), String> {
    if !matches!(
        code,
        "wrong-page-origin"
            | "wrong-work"
            | "interact-target-missing"
            | "interaction-state-unknown"
            | "already-active"
            | "task-not-sent"
            | "profile-target-mismatch"
            | "profile-state-unconfirmed"
            | "target-not-confirmed"
            | "editor-not-empty-or-missing"
            | "reply-context-active"
            | "reply-unavailable"
            | "coin-unavailable"
            | "coin-dialog-unconfirmed"
            | "coin-amount-unavailable"
            | "coin-options-unconfirmed"
            | "coin-confirm-unavailable"
            | "creation-title-mismatch"
            | "upload-not-ready"
            | "publish-button-unconfirmed"
            | "control-unavailable"
    ) {
        return Ok(());
    }
    let key = if op == "creation_submit" {
        format!("creation:{}", v["creationId"].as_str().ok_or("missing-id")?)
    } else {
        v["requestId"].as_str().ok_or("missing-id")?.to_string()
    };
    let file = crate::creation::dir(root).join(p).join("outbound.json");
    let mut rows: Vec<(String, String, i64, i64)> =
        serde_json::from_slice(&std::fs::read(&file).map_err(|_| "ledger-read")?)
            .map_err(|_| "ledger-format")?;
    if rows.last().is_none_or(|r| r.0 != key) {
        return Err("reservation-mismatch".into());
    }
    while rows.last().is_some_and(|r| r.0 == key) {
        rows.pop();
    }
    let tmp = file.with_extension("pending");
    std::fs::write(&tmp, serde_json::to_vec(&rows).unwrap())
        .and_then(|_| std::fs::rename(&tmp, &file))
        .map_err(|_| "ledger-write".to_string())
}

impl MediaService {
    pub(crate) fn reserve_outbound(
        &self,
        p: &str,
        op: &str,
        member: &str,
        v: &mut Value,
        approved: bool,
    ) -> Result<(), String> {
        let _g = self.cfg_lock.lock().map_err(|_| "config-lock")?;
        let cfg = self.cfg.lock().unwrap().clone();
        let pc = &cfg.platforms[p];
        let policy = self
            .p2
            .lock()
            .unwrap()
            .cfg
            .platforms
            .get(p)
            .cloned()
            .unwrap_or_default();
        let owner = v["targetType"] == "dm" && pc.owner_ids().iter().any(|x| x == &v["targetId"]);
        let now = chrono::Utc::now().timestamp();
        policy::quiet(
            &pc.interaction,
            member,
            owner,
            ((now + 28800).rem_euclid(86400) / 60) as u32,
        )?;
        let mut kind = op.to_string();
        let (mut max, mut units, mut period, mut cooldown) = (-1, 1, 0, 0);
        let mut key = v["requestId"].as_str().ok_or("request-id")?.to_string();
        match op {
            "interact_like" | "interact_favorite" => {}
            "creation_submit" => {
                crate::creation::ensure_ready(&self.data_root, p)?;
                let store =
                    crate::creation::load_checked(&self.data_root)?.ok_or("creation-missing")?;
                let t = store
                    .tasks
                    .iter()
                    .find(|t| t.platform == p && t.id == v["creationId"])
                    .ok_or("creation-missing")?;
                if t.stage != "upload-precheck"
                    || t.approval_id.is_none()
                    || t.submitted
                    || t.member.as_deref().is_some_and(|m| m != member)
                {
                    return Err("creation-not-approved".into());
                }
                key = format!("creation:{}", t.id);
                v["title"] = json!(t.title);
            }
            "interact_coin" => {
                if !pc.coin_enabled {
                    return Err("coin-disabled".into());
                }
                max = pc.coin_daily_limit;
                units = v["amount"].as_i64().ok_or("invalid-amount")?;
            }
            "comment_post" | "comment_reply" => {
                kind = "comments".into();
                max = policy.comment_rules.max_per_day.into();
                cooldown = policy.comment_rules.cooldown_sec as i64;
            }
            "follow" | "unfollow" | "block_user" | "remove_follower" => {
                let target = v["targetId"].as_str().ok_or("missing-target")?;
                if pc.owner_ids().iter().any(|x| x == target)
                    || self
                        .authz
                        .lock()
                        .unwrap()
                        .instance(p)
                        .and_then(|i| i.account.as_deref())
                        == Some(target)
                {
                    return Err("owner-target-protected".into());
                }
                if op == "unfollow"
                    && ["", member].iter().any(|scope| {
                        pc.interaction[format!("interaction/{scope}/关注与粉丝/保护原有关注")]
                            == true
                    })
                {
                    return Err("protected-follow".into());
                }
            }
            "dm_reply" | "dm_send" | "group_send" | "interact_share" | "chat_attachment" => {
                if cfg.permissions(p, member, "send_message") != Policy::Allow
                    || cfg.permissions(p, member, "private_content") != Policy::Allow
                {
                    return Err("message-permission-required".into());
                }
                let target = v["targetId"].as_str().ok_or("missing-target")?;
                if policy.blacklist.iter().any(|s| s == target) {
                    return Err("blocked-target".into());
                }
                let group = v["targetType"] == "group";
                if op == "chat_attachment" {
                    let cat = if group {
                        "群聊互动"
                    } else {
                        "私信互动"
                    };
                    let label = match v["kind"].as_str() {
                        Some("image") => "发送图片",
                        Some("video") => "发送视频",
                        _ => "发送文件",
                    };
                    for scope in ["", member] {
                        if pc.interaction[format!("interaction/{scope}/{cat}/{label}")] == "禁止"
                        {
                            return Err("attachment-disabled".into());
                        }
                    }
                }
                if op == "interact_share" {
                    let field = if group {
                        "群聊互动/分享作品"
                    } else {
                        "私信互动/分享链接"
                    };
                    for scope in ["", member] {
                        if matches!(
                            pc.interaction
                                .get(format!("interaction/{scope}/{field}"))
                                .and_then(Value::as_str),
                            Some("禁止" | "询问")
                        ) {
                            return Err("share-target-policy-restricted".into());
                        }
                    }
                }
                kind = format!(
                    "{}:{}",
                    if group { "group" } else { "dm" },
                    crate::service::stable_hash(target)
                );
                let entry = policy.whitelist.get(target).filter(|_| !group);
                if group {
                    if !policy
                        .groups
                        .get(target)
                        .is_some_and(|g| g.enabled && g.reply)
                    {
                        return Err("group-disabled".into());
                    }
                } else if !pc.owner_ids().iter().any(|x| x == target)
                    && !entry.is_some_and(|e| e.reply)
                {
                    return Err("contact-disabled".into());
                }
                if group || !pc.owner_ids().iter().any(|x| x == target) {
                    max = entry
                        .and_then(|e| e.per_window_max)
                        .unwrap_or(policy.reply_limits.per_contact_max)
                        .into();
                    period = entry
                        .and_then(|e| e.window_sec)
                        .unwrap_or(policy.reply_limits.window_sec)
                        .max(1) as i64;
                    cooldown = entry
                        .and_then(|e| e.cooldown_sec)
                        .unwrap_or(policy.reply_limits.cooldown_sec)
                        as i64;
                }
            }
            _ => return Err("unsupported-op".into()),
        }
        let mut limits = policy::limits(&pc.interaction, member, op, v, owner)?;
        if !owner && kind.starts_with("dm:") {
            let peer = v["targetId"].as_str().ok_or("missing-target")?;
            let account = self.authz.lock().unwrap().instance(p)
                .and_then(|i| i.confirmed_account.clone()).ok_or("account-unconfirmed")?;
            let last = self.p2.lock().unwrap().state.platforms.get(p)
                .and_then(|ps| ps.accounts.get(&account))
                .and_then(|a| a.convs.get(peer))
                .map_or(0, |c| c.last_real_peer_ms);
            limits.extend(policy::streak(&pc.interaction, member, &account, peer, last, now)?);
        }
        limits.push(Limit {
            bucket: kind.clone(),
            max,
            window: period,
            cooldown,
        });
        reserve_checked(
            &crate::creation::dir(&self.data_root).join(p),
            &key,
            &kind,
            units,
            limits,
            now,
            approved && pc.interaction["interaction//通用限制/超限处理"] == "申请审批",
        )
    }
}

#[test]
fn limits_and_duplicate_requests_survive_reopen() {
    let tmp = tempfile::tempdir().unwrap();
    let run = |k, n| reserve(tmp.path(), k, "interact_coin", n, 2, 0, 0);
    run("one", 1).unwrap();
    assert_eq!(run("one", 1).unwrap_err(), "duplicate-or-unknown");
    assert!(run("two", 2).is_err());
    run("two", 1).unwrap();
    assert!(run("three", 1).is_err());
}
#[test]
fn share_uses_platform_links_only() {
    let mut a = json!({"bvid":"BV1xx411c7mD","targetId":"99","targetType":"dm","requestId":"abc","text":"other"});
    let x = prepare("bili", "interact_share", &a).unwrap();
    assert_eq!(x["text"], "https://www.bilibili.com/video/BV1xx411c7mD/");
    a["targetId"] = json!("bad-id']");
    assert!(prepare("bili", "interact_share", &a).is_err());
    assert!(prepare("bili", "comment_reply", &a).is_err());
    assert!(prepare("douyin", "interact_coin", &a).is_err());
}

#[test]
fn only_definitive_refusals_release_coin_quota() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = crate::creation::dir(tmp.path()).join("bili");
    let send = || reserve(&dir, "r1", "interact_coin", 1, 1, 0, 0);
    let release = |code| {
        release_refused(
            tmp.path(),
            "bili",
            "interact_coin",
            &json!({"requestId":"r1"}),
            code,
        )
    };
    send().unwrap();
    release("timeout").unwrap();
    assert!(send().is_err());
    release("wrong-work").unwrap();
    send().unwrap();
}

#[test]
fn shared_member_caps_rollover_and_atomic_release() {
    let temp = tempfile::tempdir().unwrap();
    let dir = crate::creation::dir(temp.path()).join("bili");
    let cfg = json!({"interaction//点赞与收藏/每日作品点赞":2,"interaction/a/点赞与收藏/每日作品点赞":1,
        "interaction//点赞与收藏/最短间隔":0,"interaction//点赞与收藏/每日收藏":0});
    let reserve_action = |member: &str, op: &str, k: &str, now: i64| {
        let mut ls = policy::limits(&cfg, member, op, &json!({}), false).unwrap();
        ls.push(Limit {
            bucket: op.into(),
            max: -1,
            window: 0,
            cooldown: 0,
        });
        reserve_all(&dir, k, op, 1, ls, now)
    };
    let midnight = 86400 - 28800;
    reserve_action("a", "interact_like", "one", midnight - 5).unwrap();
    assert!(reserve_action("a", "interact_like", "two", midnight - 4).is_err());
    reserve_action("b", "interact_like", "two", midnight - 3).unwrap();
    assert!(reserve_action("c", "interact_like", "three", midnight - 2).is_err());
    release_refused(
        temp.path(),
        "bili",
        "interact_like",
        &json!({"requestId":"two"}),
        "already-active",
    )
    .unwrap();
    reserve_action("c", "interact_like", "three", midnight - 1).unwrap();
    assert!(reserve_action("b", "interact_favorite", "four", midnight).is_err());
    reserve_action("a", "interact_like", "five", midnight).unwrap();
}

#[test]
fn unanswered_streak_survives_midnight_and_member_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = json!({"interaction//私信互动/无回复连发上限":2,"interaction/a/私信互动/无回复连发上限":1});
    let send = |key: &str, member: &str, account: &str, last, now| {
        let mut ls = policy::streak(&cfg, member, account, "peer", last, now).unwrap();
        ls.push(Limit { bucket:"dm:test".into(), max:-1, window:0, cooldown:0 });
        reserve_all(tmp.path(), key, "dm:test", 1, ls, now)
    };
    send("1","a","acct",0,50000).unwrap();
    assert!(send("2","a","acct",0,150000).is_err());
    send("2","b","acct",0,150000).unwrap();
    assert!(send("3","c","acct",0,250000).is_err());
    send("4","c","other",0,250000).unwrap();
    send("3","c","acct",160000000,250000).unwrap();
    assert!(send("3","c","acct",260000000,270000).is_err());
}

#[test]
fn quota_exception_counts_usage_but_never_unlocks_hard_caps() {
    let tmp = tempfile::tempdir().unwrap();
    let run = |key: &str, kind: &str, max, cooldown, now, approved| {
        reserve_checked(tmp.path(), key, kind, 1, vec![Limit {
            bucket: kind.into(), max, window: 3600, cooldown,
        }], now, approved)
    };
    run("first", "comments", 1, 60, 100, false).unwrap();
    assert_eq!(run("second", "comments", 1, 60, 101, true).unwrap_err(), "cooldown");
    run("second", "comments", 1, 60, 200, true).unwrap();
    assert_eq!(run("second", "comments", 1, 0, 201, true).unwrap_err(), "duplicate-or-unknown");
    assert_eq!(run("third", "comments", 2, 0, 202, false).unwrap_err(), "daily-or-window-limit");
    assert_eq!(run("zero", "comments", 0, 0, 203, true).unwrap_err(), "hard-limit");
    run("coin1", "interact_coin", 1, 0, 300, false).unwrap();
    assert_eq!(run("coin2", "interact_coin", 1, 0, 301, true).unwrap_err(), "hard-limit");
}
