//! 投稿任务状态机（合成/计划阶段；不实发、不直连平台提交接口）。
//!
//! 阶段（分开记录，**提交不等于发布**）：
//!   planned（新建计划，未批准）→ uc-approved（UC 内批准）→ upload-precheck（平台上传预审）
//!   → submitted（已提交平台，等待平台处理）→ reviewing（审核中）→ approved（通过）/ returned（退回）/ rejected（拒绝）
//!
//! 投稿的「提交」动作经受限浏览器控制平台创作中心完成（不另造编辑器、不用抖音 CLI）；
//! 本模块只维护任务计划与阶段、审计与回读，不保存稿件文件内容、不保存任何凭据。
//! 新建计划绝不默认已批准；任何真实提交/发布不在本模块自动发生（对外真发、投稿禁止）。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub fn dir(data_root: &Path) -> PathBuf {
    data_root.join("media").join("creation")
}
pub fn tasks_path(data_root: &Path) -> PathBuf {
    dir(data_root).join("tasks.json")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreationTask {
    pub id: String,
    pub platform: String,
    pub title: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub member: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    /// planned / uc-approved / upload-precheck / submitted / reviewing / approved / returned / rejected
    pub stage: String,
    /// 是否已在平台正式提交（不等于已发布）
    pub submitted: bool,
    /// 是否已发布（只有平台回读为通过且发布时间存在才为 true；本模块不自动置 true）
    pub published: bool,
    pub submitted_at: Option<i64>,
    pub published_at: Option<i64>,
    pub platform_url: Option<String>,
    #[serde(default, skip_serializing_if="Option::is_none")]
    pub review_binding: Option<String>,
    pub return_reason: Option<String>,
    pub approval_id: Option<String>,
    pub result_code: Option<String>,
    pub note: Option<String>,
    pub approved_by: Option<String>,
    /// 内部审计：该任务因换号/本人绑定变化被退回 planned 的时间（不参与对外语义；serde default 兼容旧数据）。
    #[serde(default, rename = "_ownerChangedAt", skip_serializing_if = "Option::is_none")]
    pub _owner_changed_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct CreationStore {
    pub version: u32,
    pub next_id: u64,
    pub tasks: Vec<CreationTask>,
}

#[cfg(test)]
fn load(data_root: &Path) -> CreationStore {
    std::fs::read_to_string(tasks_path(data_root))
        .ok()
        .and_then(|s| serde_json::from_str::<CreationStore>(&s).ok())
        .unwrap_or_default()
}

/// 严格读取（写操作与对外读取用）：文件不存在 → Ok(None)（空库）；存在但读不了/坏了 → Err，绝不静默当作空库覆盖。
pub(crate) fn load_checked(data_root: &Path) -> Result<Option<CreationStore>, String> {
    let path = tasks_path(data_root);
    let raw = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("creation-store-unreadable：读取投稿任务文件失败（{e}）；已拒绝继续写操作，避免覆盖既有任务")),
    };
    if raw.iter().all(|b| b.is_ascii_whitespace()) {
        // 空/纯空白文件不是合法存储，按损坏处理（不能当空库覆盖）。
        return Err("creation-store-corrupt：投稿任务文件为空或损坏，无法解析；已拒绝继续写操作，避免覆盖既有任务".into());
    }
    let store: CreationStore = serde_json::from_slice(&raw).map_err(|e| format!("creation-store-corrupt：投稿任务文件解析失败（{e}）；已拒绝继续写操作，避免覆盖既有任务"))?;
    Ok(Some(store))
}

fn empty_store() -> CreationStore {
    CreationStore { version: 0, next_id: 0, tasks: Vec::new() }
}

fn save(data_root: &Path, store: &CreationStore) -> Result<(), String> {
    let d = dir(data_root);
    std::fs::create_dir_all(&d).map_err(|e| format!("creation-store-write-failed：创建投稿任务目录失败（{e}）"))?;
    let path = tasks_path(data_root);
    // 临时文件名带进程+线程+时间，避免并发写互相踩（同进程不同请求线程）。
    let uniq = format!("tmp-{}-{:?}-{}", std::process::id(), std::thread::current().id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    let tmp = path.with_extension(uniq);
    let body = serde_json::to_string_pretty(store).map_err(|e| format!("creation-store-write-failed：序列化投稿任务失败（{e}）"))?;
    if let Err(e) = std::fs::write(&tmp, body.as_bytes()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("creation-store-write-failed：写投稿任务临时文件失败（{e}）"));
    }
    // 回读临时文件校验：写入的字节必须可完整解析回同一份数据（防磁盘满/半截写）。
    match std::fs::read(&tmp).map_err(|e| format!("creation-store-write-failed：回读临时文件失败（{e}）")).and_then(|b| serde_json::from_slice::<CreationStore>(&b).map_err(|e| format!("creation-store-write-failed：临时文件回读解析失败（{e}）"))) {
        Ok(back) if back.tasks.len() == store.tasks.len() && back.next_id == store.next_id && back.version == store.version => {}
        Ok(_) => { let _ = std::fs::remove_file(&tmp); return Err("creation-store-write-failed：写后回读内容与预期不一致，未替换正式文件".into()); }
        Err(e) => { let _ = std::fs::remove_file(&tmp); return Err(e); }
    }
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("creation-store-write-failed：落盘投稿任务失败（{e}）"));
    }
    Ok(())
}

fn load_or_err(data_root: &Path) -> Result<CreationStore, String> {
    Ok(load_checked(data_root)?.unwrap_or_else(empty_store))
}

/// 合法的阶段名（供前端/测试对照）。
pub const STAGES: &[&str] = &["planned", "uc-approved", "upload-precheck", "submitted", "reviewing", "approved", "returned", "rejected"];

/// 允许的模拟推进路径（只允许向前；提交不等于发布：submitted → reviewing 之后才可能 approved/returned/rejected；
/// 本模块不会自动从任何阶段跳到 published=true）。返回 Err 说明为什么不允许。
fn can_transition(from: &str, to: &str) -> Result<(), String> {
    let ok = match (from, to) {
        ("planned", "uc-approved") => true,
        ("uc-approved", "upload-precheck") => true,
        ("upload-precheck", "submitted") => true,
        ("submitted", "reviewing") => true,
        ("reviewing", "approved") | ("reviewing", "returned") | ("reviewing", "rejected") => true,
        // 退回/拒绝后可重新整理再走（回到 planned 后需重新 UC 批准）
        ("returned", "planned") | ("rejected", "planned") => true,
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        Err(format!("不允许从 {from} 变为 {to}（阶段只能按 计划→UC批准→平台上传预审→已提交→审核中→通过/退回/拒绝 前进；提交不等于发布）"))
    }
}

pub fn list(data_root: &Path, platform: Option<&str>) -> Value {
    // 列表也严格读：存储损坏时如实报错（不能假装没有任务）。
    let store = match load_checked(data_root) {
        Ok(s) => s.unwrap_or_else(empty_store),
        Err(e) => return json!({ "ok": false, "code": if e.starts_with("creation-store-corrupt") { "creation-store-corrupt" } else { "creation-store-unreadable" }, "error": e, "items": [], "stages": STAGES }),
    };
    let items: Vec<CreationTask> = store
        .tasks
        .into_iter()
        .filter(|t| platform.map(|p| t.platform == p).unwrap_or(true))
        .collect();
    json!({ "ok": true, "items": items, "stages": STAGES })
}

pub fn create(data_root: &Path, platform: &str, title: &str, kind: &str, member: Option<&str>, now: i64) -> Result<Value, String> {
    if !crate::config::PLATFORMS.contains(&platform) {
        return Err("未知平台".into());
    }
    let title = title.trim();
    if title.is_empty() || title.chars().count() > 200 {
        return Err("任务标题不能为空且不超过 200 字".into());
    }
    let kinds: &[&str] = if platform == "bili" { &["视频", "动态", "专栏"] } else { &["视频", "图文", "全景视频", "文章"] };
    let kind = if kind.trim().is_empty() { kinds[0] } else { kind.trim() };
    if !kinds.contains(&kind) {
        return Err(format!("{platform} 不支持的投稿类型：{kind}（支持：{}）", kinds.join(" / ")));
    }
    let mut store = load_or_err(data_root)?;
    store.version = 1;
    store.next_id += 1;
    let task = CreationTask {
        id: format!("ct-{platform}-{}", store.next_id),
        platform: platform.to_string(),
        title: title.to_string(),
        kind: kind.to_string(),
        member: member.map(|m| m.trim().to_string()).filter(|m| !m.is_empty()),
        created_at: now,
        updated_at: now,
        // 新建计划绝不默认已批准
        stage: "planned".into(),
        submitted: false,
        published: false,
        submitted_at: None,
        published_at: None,
        platform_url: None,
        review_binding: None,
        return_reason: None,
        approval_id: None,
        result_code: None,
        note: None,
        approved_by: None,
        _owner_changed_at: None,
    };
    store.tasks.push(task.clone());
    save(data_root, &store)?;
    Ok(json!({ "ok": true, "task": task }))
}

pub fn update(data_root: &Path, platform: &str, id: &str, now: i64, f: impl FnOnce(&mut CreationTask) -> Result<(), String>) -> Result<Value, String> {
    ensure_ready(data_root, platform)?;
    let mut store = load_or_err(data_root)?;
    let Some(t) = store.tasks.iter_mut().find(|t| t.id == id && t.platform == platform) else {
        return Err("task-unknown：投稿任务不存在".into());
    };
    // An owner change can revoke approval, but it cannot retract a prior platform click.
    if t.stage == "planned" && crate::outbound::pending_submissions(data_root, platform)?.contains(id) {
        return Err("platform-receipt-unknown：旧账号的提交结果尚未核实，不能重复审批".into());
    }
    f(t)?;
    t.updated_at = now;
    let out = t.clone();
    save(data_root, &store)?;
    Ok(json!({ "ok": true, "task": out }))
}

pub fn approve(data_root: &Path, platform: &str, id: &str, allow: bool, member: Option<&str>, now: i64) -> Result<Value, String> {
    update(data_root, platform, id, now, |t| {
        if t.stage != "planned" {
            return Err(format!("只有 planned 状态的计划可以审批（当前 {}）", t.stage));
        }
        if allow {
            can_transition(&t.stage, "uc-approved")?;
            t.stage = "uc-approved".into();
            t.result_code = None;
            t.approval_id = Some(format!("creation-approval-{id}"));
            t.approved_by = member.map(String::from);
            t.note = Some("UC 内已批准；尚未提交平台，也未发布".into());
        } else {
            t.result_code = Some("uc-rejected".into());
            t.note = Some("UC 内未批准，计划保留且不会提交平台".into());
        }
        Ok(())
    })
}

/// 提交：只允许已 UC 批准的继续；本模块只把阶段推进到「平台上传预审」，不实发投稿。
pub fn submit(data_root: &Path, platform: &str, id: &str, now: i64) -> Result<Value, String> {
    update(data_root, platform, id, now, |t| {
        if t.stage != "uc-approved" {
            return Err(format!("只有 uc-approved（UC 已批准）的任务才能进入平台上传预审（当前 {}）", t.stage));
        }
        can_transition(&t.stage, "upload-precheck")?;
        t.stage = "upload-precheck".into();
        t.submitted = false;
        t.result_code = Some("awaiting-platform-precheck".into());
        t.note = Some("已进入平台上传预审；尚未正式提交，更未发布".into());
        Ok(())
    })
}

/// 模拟/回读推进阶段（仅供联调与测试；真实平台状态需由受限浏览器控制后人工回读确认）。
pub fn advance(data_root: &Path, platform: &str, id: &str, to: &str, note: Option<&str>, now: i64) -> Result<Value, String> {
    apply_review(data_root, platform, id, to, note, now, None)
}

// Only a verified match from the current creator page can skip intermediate
// statuses that were never observed. Never invent a publication or submit time.
pub(crate) fn apply_review(data_root: &Path, platform: &str, id: &str, to: &str, note: Option<&str>, now: i64, binding: Option<&str>) -> Result<Value, String> {
    if let Some(key) = binding {
        if load_or_err(data_root)?.tasks.iter().any(|t| t.platform == platform && t.id != id && t.review_binding.as_deref()==Some(key)) {
            return Err("该作品已关联其他投稿记录".into());
        }
    }
    update(data_root, platform, id, now, |t| {
        if let Some(key) = binding {
            if t.review_binding.as_deref().is_some_and(|old| old!=key) {return Err("稿件或账号已改变".into());}
            let forward = matches!((t.stage.as_str(),to),
                ("upload-precheck","reviewing"|"approved"|"returned"|"rejected") |
                ("submitted","approved"|"returned"|"rejected"));
            if !forward {can_transition(&t.stage,to)?;}
            t.review_binding=Some(key.to_string());
            t.submitted=true;
        } else {
            can_transition(&t.stage, to)?;
        }
        t.stage = to.to_string();
        match to {
            "upload-precheck" => { t.submitted = false; t.result_code = Some("awaiting-platform-precheck".into()); }
            "submitted" => { t.submitted = true; t.submitted_at = Some(now); t.result_code = Some("submitted-awaiting-platform".into()); }
            "reviewing" => { t.submitted = true; t.result_code = Some("platform-reviewing".into()); }
            "approved" => { t.submitted = true; t.result_code = Some("platform-approved".into()); }
            "returned" => { t.result_code = Some("platform-returned".into()); t.return_reason = note.map(String::from).or_else(|| Some("平台退回（未说明原因）".into())); }
            "rejected" => { t.result_code = Some("platform-rejected".into()); t.return_reason = note.map(String::from); }
            "uc-approved" => { t.result_code = None; }
            _ => {}
        }
        if let Some(n) = note { t.note = Some(n.to_string()); }
        if to == "submitted" || to == "reviewing" {
            t.note = Some("已提交平台，等待审核；提交不等于发布".into());
        }
        Ok(())
    })
}

/// 换号/本人绑定变化时真正能阻止旧批准继续使用的「降级」改写：
/// 保持 [uc-approved, upload-precheck] 阶段的未提交任务退回 planned，清掉 approvalId/approvedBy/submitted。
/// 幂等：全部已降级的任务再次执行不会产生新的计数（也不写盘）。
fn downgrade_pre_submit(tasks: &mut [CreationTask], platform: &str, owner_changed_at_ms: i64) -> usize {
    let mut n = 0usize;
    for t in tasks.iter_mut().filter(|t| t.platform == platform) {
        let pre_submit = !t.submitted && matches!(t.stage.as_str(), "uc-approved" | "upload-precheck");
        if pre_submit || (!t.submitted && t.stage == "planned" && (t.approval_id.is_some() || t.approved_by.is_some())) {
            // planned 也可能残留旧批准字段（异常旧数据）：一并清掉，但只有确实处于已批准/预审阶段才计数。
            n += 1;
            t.stage = "planned".into();
            t.approval_id = None;
            t.approved_by = None;
            t.submitted = false;
            t.result_code = Some("owner-changed-reapproval-required".into());
            t.note = Some("换号/本人绑定变化：旧账号的 UC 批准已作废，需按新账号重新批准".into());
            t.updated_at = owner_changed_at_ms;
            t._owner_changed_at = Some(owner_changed_at_ms);
        }
    }
    n
}

/// 换号 / 本人绑定变化时作废旧投稿批准（持久化路径）。
/// 成功返回被退回/清理的任务数。**任何读/写失败都返回 Err**（带 creation-store-* 前缀），调用方不得把它当作清理成功。
/// 幂等：若任务已全部退回 planned 且无旧批准字段，返回 0 且不写盘。
fn pending_path(root:&Path,p:&str)->PathBuf {
    dir(root).join(if p=="bili" {"bili.pending-reset"} else {"douyin.pending-reset"})
}
pub fn ensure_ready(root:&Path,p:&str)->Result<(),String> {
    match pending_path(root,p).try_exists() {
        Ok(false)=>Ok(()),
        _=>Err("creation-reset-pending：上次换号未清理完成，请先重试换号".into())
    }
}
pub fn invalidate_approvals_on_owner_change(data_root:&Path,platform:&str,now:i64)->Result<usize,String>{
    let marker=pending_path(data_root,platform);
    std::fs::create_dir_all(dir(data_root)).and_then(|_|std::fs::write(&marker,b"pending"))
        .map_err(|e|format!("creation-store-write-failed: {e}"))?;
    let mut store=load_or_err(data_root)?;
    let n=downgrade_pre_submit(&mut store.tasks,platform,now);
    if n>0 {save(data_root,&store)?;}
    std::fs::remove_file(marker).map_err(|e|format!("creation-reset-pending: {e}"))?;
    Ok(n)
}

/// 供 owner_bind 回报：最近一次换号清理（owner_changed_at 相同）作废的投稿批准数。
/// 读失败返回 0（只用于计数展示，不影响清理本身；清理路径的成功/失败以 invalidate 的 Result 为准）。
pub fn count_reset_for_owner_change(data_root: &Path, platform: &str, owner_changed_at_ms: i64) -> usize {
    load_checked(data_root)
        .ok()
        .flatten()
        .map(|s| s.tasks.iter().filter(|t| t.platform == platform && t._owner_changed_at == Some(owner_changed_at_ms)).count())
        .unwrap_or(0)
}

pub fn remove(data_root: &Path, platform: &str, id: &str) -> Result<Value, String> {
    let mut store = load_or_err(data_root)?;
    let before = store.tasks.len();
    store.tasks.retain(|t| !(t.id == id && t.platform == platform));
    if store.tasks.len() == before {
        return Err("task-unknown：投稿任务不存在".into());
    }
    save(data_root, &store)?;
    Ok(json!({ "ok": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_plan_is_not_approved_and_cannot_skip_precheck() {
        let tmp = tempfile::TempDir::new().unwrap();
        let r = create(tmp.path(), "bili", "合成投稿计划", "视频", Some("alpha"), 1000).unwrap();
        let t = &r["task"];
        assert_eq!(t["stage"], "planned", "新建计划不能默认已批准");
        assert_eq!(t["published"], false);
        // 直接提交（未批准）被拒
        assert!(submit(tmp.path(), "bili", t["id"].as_str().unwrap(), 1100).unwrap_err().contains("uc-approved"));
        // 直接跳 reviewing 被拒
        assert!(advance(tmp.path(), "bili", t["id"].as_str().unwrap(), "reviewing", None, 1200).is_err());
        // UC 批准（拒绝式：保持 planned，不转 uc-approved）
        let rej = approve(tmp.path(), "bili", t["id"].as_str().unwrap(), false, Some("alpha"), 1300).unwrap();
        assert_eq!(rej["task"]["stage"], "planned");
        assert_eq!(rej["task"]["resultCode"], "uc-rejected");
        assert!(submit(tmp.path(), "bili", t["id"].as_str().unwrap(), 1400).is_err());
        // 允许批准 → uc-approved
        let ok = approve(tmp.path(), "bili", t["id"].as_str().unwrap(), true, Some("alpha"), 1500).unwrap();
        assert_eq!(ok["task"]["stage"], "uc-approved");
        assert_eq!(ok["task"]["submitted"], false);
        // 提交 → upload-precheck（不实发，不等于发布）
        let s = submit(tmp.path(), "bili", t["id"].as_str().unwrap(), 1600).unwrap();
        assert_eq!(s["task"]["stage"], "upload-precheck");
        assert_eq!(s["task"]["submitted"], false);
        assert_eq!(s["task"]["published"], false);
        // 模拟推进：precheck → submitted → reviewing → returned
        let id = t["id"].as_str().unwrap();
        let a = advance(tmp.path(), "bili", id, "submitted", None, 1700).unwrap();
        assert_eq!(a["task"]["submitted"], true);
        assert_eq!(a["task"]["published"], false, "提交不等于发布");
        let b = advance(tmp.path(), "bili", id, "reviewing", None, 1800).unwrap();
        assert_eq!(b["task"]["stage"], "reviewing");
        assert_eq!(b["task"]["published"], false);
        let c = advance(tmp.path(), "bili", id, "returned", Some("合成退回原因"), 1900).unwrap();
        assert_eq!(c["task"]["stage"], "returned");
        assert_eq!(c["task"]["returnReason"], "合成退回原因");
        // 退回后不能直接跳 approved（必须重新整理：returned → planned → uc-approved → …）
        assert!(advance(tmp.path(), "bili", id, "approved", None, 1950).is_err());
        // 退回后重新计划再走一遍，到 review 后通过
        let rp = advance(tmp.path(), "bili", id, "planned", None, 1960).unwrap();
        assert_eq!(rp["task"]["stage"], "planned");
        assert!(submit(tmp.path(), "bili", id, 1965).is_err(), "回到 planned 后必须重新 UC 批准");
        approve(tmp.path(), "bili", id, true, Some("alpha"), 1966).unwrap();
        submit(tmp.path(), "bili", id, 1967).unwrap();
        advance(tmp.path(), "bili", id, "submitted", None, 1968).unwrap();
        advance(tmp.path(), "bili", id, "reviewing", None, 1969).unwrap();
        let f = advance(tmp.path(), "bili", id, "approved", None, 2000).unwrap();
        assert_eq!(f["task"]["stage"], "approved");
        assert!(advance(tmp.path(), "bili", id, "reviewing", None, 2100).is_err());
        // 通过后 published 仍为 false：发布是平台动作，本模块不伪造
        assert_eq!(f["task"]["published"], false);
        // 列表按平台过滤
        let listed = list(tmp.path(), Some("bili"));
        assert_eq!(listed["items"].as_array().unwrap().len(), 1);
        assert_eq!(list(tmp.path(), Some("douyin"))["items"].as_array().unwrap().len(), 0);
        // 删除
        assert!(remove(tmp.path(), "bili", id).is_ok());
        assert!(remove(tmp.path(), "bili", id).is_err());
    }

    #[test]
    fn rejects_bad_inputs_and_persists_across_reload() {
        let tmp = tempfile::TempDir::new().unwrap();
        assert!(create(tmp.path(), "bili", "  ", "视频", None, 1).is_err());
        assert!(create(tmp.path(), "bili", "标题", "图文", None, 1).is_err(), "bili 不支持图文");
        assert!(create(tmp.path(), "douyin", "标题", "图文", None, 1).is_ok());
        assert!(create(tmp.path(), "weibo", "标题", "视频", None, 1).is_err());
        let created = create(tmp.path(), "douyin", "持久化测试", "视频", None, 500).unwrap();
        let id = created["task"]["id"].as_str().unwrap().to_string();
        let again = load(tmp.path());
        assert!(again.tasks.iter().any(|t| t.id == id && t.stage == "planned"));
    }
}

#[test]
fn unreadable_approval_blocks_writes_until_successful_retry(){
    let dir=tempfile::tempdir().unwrap();
    let root=dir.path();
    let item=create(root,"bili","demo","视频",None,1).unwrap();
    let id=item["task"]["id"].as_str().unwrap();
    approve(root,"bili",id,true,None,2).unwrap();
    let path=tasks_path(root);
    let original=std::fs::read(&path).unwrap();
    std::fs::write(&path,b"{").unwrap();
    assert!(invalidate_approvals_on_owner_change(root,"bili",3).is_err());
    std::fs::write(&path,original).unwrap();
    assert!(submit(root,"bili",id,4).unwrap_err().contains("reset-pending"));
    assert_eq!(invalidate_approvals_on_owner_change(root,"bili",5).unwrap(),1);
    assert_eq!(invalidate_approvals_on_owner_change(root,"bili",6).unwrap(),0);
    assert!(submit(root,"bili",id,7).is_err());
    approve(root,"bili",id,true,None,8).unwrap();
    submit(root,"bili",id,9).unwrap();
}

#[test]
fn page_review_skips_unseen_states_without_faking_publication() {
    let d=tempfile::tempdir().unwrap();
    let item=create(d.path(),"bili","测试","视频",None,1).unwrap();
    let id=item["task"]["id"].as_str().unwrap();
    assert!(apply_review(d.path(),"bili",id,"approved",None,2,Some("one")).is_err());
    approve(d.path(),"bili",id,true,None,3).unwrap();
    submit(d.path(),"bili",id,4).unwrap();
    let got=apply_review(d.path(),"bili",id,"reviewing",None,5,Some("one")).unwrap();
    assert_eq!(got["task"]["submitted"],true);
    assert!(apply_review(d.path(),"bili",id,"approved",None,6,Some("two")).is_err());
    let got=apply_review(d.path(),"bili",id,"approved",None,7,Some("one")).unwrap();
    assert_eq!(got["task"]["published"],false);
}
