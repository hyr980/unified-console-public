//! console-media 的 HTTP 接口（仅绑 127.0.0.1）。
//!
//! 两类调用方：
//!   1. 内部（MCP / 桌面端后端命令）带 `x-console-internal` 凭条：
//!      - `POST /api/media_call`      { memberId, platform, op, args, leaseVersion?, pageEpoch?, approvalId? }
//!      - `POST /api/browser_control` { memberId, platform, action, args?, leaseVersion?, pageEpoch?, approvalId? }
//!      - `POST /api/media_ops`       { memberId, platform? }
//!      - `POST /api/desktop/register` / `POST /api/desktop/unregister`
//!      - `GET  /api/instances`        同步并返回两实例快照
//!   2. 桌面端 UI 管理（同样带内部凭条；由 Tauri 后端转发，不直接暴露给网页内容）：
//!      - `GET  /api/config`           当前配置（矩阵/值班/开关/审批/实例/审计）
//!      - `POST /api/config`           { platforms: {...} } 修改配置（值班成员经花名册校验）
//!      - `POST /api/instance/start`   { platform } 启用并启动实例
//!      - `POST /api/instance/stop`    { platform }
//!      - `POST /api/instance/takeover` / `give_back` / `confirm_account`
//!      - `POST /api/approval/decide`  { id, allow }
//!      - `GET  /api/audit?limit=`
//!      - `POST /internal/heartbeat` 桌面端心跳，报告当前花名册（只用于校验值班成员是否仍有效）

use crate::service::MediaService;
use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use console_shared::env::{constant_time_eq, read_internal_token};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone)]
pub struct AppState {
    pub svc: Arc<MediaService>,
    /// 桌面端最近一次心跳里的 UC 成员花名册（id 列表）。None = 从未收到。
    pub roster: Arc<std::sync::Mutex<Option<Vec<String>>>>,
}

impl AppState {
    pub fn new(svc: Arc<MediaService>) -> Self {
        Self { svc, roster: Arc::new(std::sync::Mutex::new(None)) }
    }
}

fn internal_ok(headers: &HeaderMap, data_root: &std::path::Path) -> bool {
    let expected = read_internal_token(data_root);
    if expected.is_empty() {
        // 独立运行/测试环境没有凭条：不接受外部调用，只认本机显式测试头（避免裸奔）
        return headers.get("x-media-test-open").is_some();
    }
    headers
        .get("x-console-internal")
        .and_then(|v| v.to_str().ok())
        .map(|got| constant_time_eq(got.trim(), expected.trim()))
        .unwrap_or(false)
}

fn unauthorized() -> Response {
    (StatusCode::UNAUTHORIZED, Json(json!({ "ok": false, "code": "unauthorized", "error": "需要有效的本机内部凭条 x-console-internal" }))).into_response()
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/api/status", get(status))
        .route("/api/instances", get(instances))
        .route("/api/config", get(config_get).post(config_post))
        .route("/api/media_ops", post(media_ops))
        .route("/api/media_call", post(media_call))
        .route("/api/browser_control", post(browser_control))
        .route("/api/desktop/register", post(desktop_register))
        .route("/api/desktop/unregister", post(desktop_unregister))
        .route("/api/instance/start", post(instance_start))
        .route("/api/instance/stop", post(instance_stop))
        .route("/api/instance/takeover", post(instance_takeover))
        .route("/api/instance/give_back", post(instance_give_back))
        .route("/api/instance/confirm_account", post(instance_confirm_account))
        .route("/api/instance/probe_account", post(instance_probe_account))
        .route("/api/approval/decide", post(approval_decide))
        .route("/api/audit", get(audit))
        // —— P2 值班闭环（合成事件驱动；真实平台事件源未接入）——
        .route("/api/p2/config", get(p2_config_get).post(p2_config_post))
        .route("/api/p2/ingest", post(p2_ingest))
        .route("/api/p2/claim", post(p2_claim))
        .route("/api/p2/prepare_reply", post(p2_prepare_reply))
        .route("/api/p2/complete_send", post(p2_complete_send))
        .route("/api/p2/takeover", post(p2_takeover))
        .route("/api/p2/expire", post(p2_expire))
        .route("/api/p2/view", get(p2_view))
        // —— P3 媒体理解（合成素材；真实字幕/取帧/转录适配器未接入）——
        .route("/api/p3/recognize", post(p3_recognize))
        .route("/api/p3/material", post(p3_material))
        .route("/api/p3/subtitles", post(p3_subtitles))
        .route("/api/p3/frame", post(p3_frame))
        .route("/api/p3/transcript", post(p3_transcript))
        // 真实本地视频：用 ffmpeg/ffprobe 对本地测试视频提帧（仅本地文件；真实平台视频下载/流地址未接入）
        .route("/api/p3/local/register", post(p3_local_register))
        .route("/api/p3/local/frame", post(p3_local_frame))
        // —— P4 扩展能力登记与闸门（全部未在真实站点验证 → 一律不可用，不发起任何动作）——
        .route("/api/p4/catalog", post(p4_catalog))
        .route("/api/p4/invoke", post(p4_invoke))
        .route("/api/screenshot/fetch", post(screenshot_fetch))
        .route("/internal/heartbeat", post(heartbeat))
        .with_state(state)
}

async fn health(State(st): State<AppState>) -> Json<Value> {
    Json(json!({
        "ok": true, "service": "media", "pid": std::process::id(),
        "dataRoot": st.svc.data_root.to_string_lossy(),
        "uptimeMs": chrono::Utc::now().timestamp_millis() - st.svc.started_at,
        "desktopRegistered": st.svc.link.current().is_some(),
    }))
}

async fn status(State(st): State<AppState>) -> Json<Value> {
    Json(json!({ "ok": true, "service": "media", "phase": "P1", "desktopRegistered": st.svc.link.current().is_some() }))
}

async fn instances(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    match st.svc.sync_instances().await {
        Ok(v) => Json(json!({ "ok": true, "instances": v })).into_response(),
        Err((code, msg)) => Json(json!({ "ok": false, "code": code, "missing_reason": msg })).into_response(),
    }
}

async fn config_get(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let _ = st.svc.sync_instances().await;
    let roster = st.roster.lock().unwrap().clone();
    let mut out = st.svc.config_json();
    out["ok"] = json!(true);
    out["desktopRegistered"] = json!(st.svc.link.current().is_some());
    out["approvals"] = st.svc.approvals_json()["approvals"].clone();
    out["duties"] = json!({
        "bili": st.svc.effective_duty("bili", roster.as_deref()),
        "douyin": st.svc.effective_duty("douyin", roster.as_deref()),
    });
    out["instances"] = {
        let az = st.svc.authz.lock().unwrap();
        let mut m = serde_json::Map::new();
        for (k, v) in &az.instances { m.insert(k.clone(), v.public_json()); }
        Value::Object(m)
    };
    Json(out).into_response()
}

async fn config_post(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let roster = st.roster.lock().unwrap().clone();
    let had_roster = roster.is_some();
    let before_platforms: Vec<String> = {
        let c = st.svc.cfg.lock().unwrap();
        c.platforms.iter().filter(|(_, pc)| pc.enabled).map(|(k, _)| k.clone()).collect()
    };
    match st.svc.update_config(&body, roster.as_deref()) {
        Ok(_) => {
            // 平台 enabled 从 false→true 或本身已启用时：确保桌面实例按需启动；enabled=false 时销毁实例（保留数据）
            let after = st.svc.cfg.lock().unwrap().clone();
            for p in ["bili", "douyin"] {
                let pc = after.platforms.get(p).cloned().unwrap_or_default();
                if pc.enabled {
                    if st.svc.link.current().is_some() {
                        if let Err((code, msg)) = st.svc.set_instance_running(p, true).await {
                            return Json(json!({ "ok": true, "config": st.svc.config_json(), "warning": { "code": code, "missing_reason": msg } })).into_response();
                        }
                    }
                } else if before_platforms.iter().any(|x| x == p) && st.svc.link.current().is_some() {
                    let _ = st.svc.set_instance_running(p, false).await;
                }
            }
            let mut out = st.svc.config_json();
            out["ok"] = json!(true);
            out["rosterKnown"] = json!(had_roster);
            let _ = st.svc.sync_instances().await;
            let az = st.svc.authz.lock().unwrap();
            let mut inst = serde_json::Map::new();
            for (k, v) in &az.instances { inst.insert(k.clone(), v.public_json()); }
            out["instances"] = Value::Object(inst);
            Json(out).into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "config-rejected", "error": e }))).into_response(),
    }
}

async fn media_ops(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    // 成员身份只来自已认证的内部头（与 media_call/browser_control 一致）；body.memberId 不被采信
    let Some(member) = headers.get("x-console-member").and_then(|v| v.to_str().ok()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return Json(json!({ "ok": false, "code": "no-identity", "missing_reason": "缺少已认证成员（x-console-member）" })).into_response();
    };
    let platform = body.get("platform").and_then(|v| v.as_str());
    Json(st.svc.ops_for(&member, platform).await).into_response()
}

async fn media_call(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    // 成员身份只能来自内部层注入的头（MCP/后端），body 里的 memberId 不被采信
    let Some(member) = headers.get("x-console-member").and_then(|v| v.to_str().ok()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return Json(json!({ "ok": false, "code": "no-identity", "missing_reason": "缺少已认证成员（x-console-member）" })).into_response();
    };
    Json(st.svc.media_call(&member, &body).await).into_response()
}

async fn browser_control(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let Some(member) = headers.get("x-console-member").and_then(|v| v.to_str().ok()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return Json(json!({ "ok": false, "code": "no-identity", "missing_reason": "缺少已认证成员（x-console-member）" })).into_response();
    };
    Json(st.svc.browser_control(&member, &body).await).into_response()
}

async fn desktop_register(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let url = body.get("url").and_then(|v| v.as_str()).unwrap_or("");
    let token = body.get("token").and_then(|v| v.as_str()).unwrap_or("");
    match st.svc.register_desktop(url, token) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn desktop_unregister(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    st.svc.unregister_desktop();
    Json(json!({ "ok": true })).into_response()
}

async fn heartbeat(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    if let Some(arr) = body.get("roster").and_then(|v| v.as_array()) {
        let ids: Vec<String> = arr.iter().filter_map(|x| match x {
            Value::String(s) => Some(s.clone()),
            Value::Object(_) => x.get("id").and_then(|v| v.as_str()).map(String::from),
            _ => None,
        }).collect();
        *st.roster.lock().unwrap() = Some(ids);
    }
    Json(json!({ "ok": true, "desktopRegistered": st.svc.link.current().is_some() })).into_response()
}

fn platform_arg(body: &Value) -> Result<&str, Response> {
    match body.get("platform").and_then(|v| v.as_str()) {
        Some(p) if crate::config::PLATFORMS.contains(&p) => Ok(p),
        _ => Err((StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "platform-unknown", "error": "platform 只能是 bili 或 douyin" }))).into_response()),
    }
}

async fn instance_start(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let p = match platform_arg(&body) { Ok(p) => p, Err(r) => return r };
    // 「启用后按需启动」：未启用平台不启动
    let enabled = st.svc.cfg.lock().unwrap().platforms.get(p).map(|c| c.enabled).unwrap_or(false);
    if !enabled {
        return Json(json!({ "ok": false, "code": "platform-disabled", "missing_reason": "平台未启用，不启动实例" })).into_response();
    }
    match st.svc.set_instance_running(p, true).await {
        Ok(v) => Json(json!({ "ok": true, "instance": v })).into_response(),
        Err((code, msg)) => Json(json!({ "ok": false, "code": code, "missing_reason": msg })).into_response(),
    }
}

async fn instance_stop(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let p = match platform_arg(&body) { Ok(p) => p, Err(r) => return r };
    match st.svc.set_instance_running(p, false).await {
        Ok(v) => Json(json!({ "ok": true, "instance": v })).into_response(),
        Err((code, msg)) => Json(json!({ "ok": false, "code": code, "missing_reason": msg })).into_response(),
    }
}

async fn instance_takeover(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let p = match platform_arg(&body) { Ok(p) => p, Err(r) => return r };
    match st.svc.take_over(p) {
        Ok(v) => Json(json!({ "ok": true, "instance": v })).into_response(),
        Err(e) => Json(json!({ "ok": false, "code": e })).into_response(),
    }
}

async fn instance_give_back(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let p = match platform_arg(&body) { Ok(p) => p, Err(r) => return r };
    match st.svc.give_back(p) {
        Ok(v) => Json(json!({ "ok": true, "instance": v })).into_response(),
        Err(e) => Json(json!({ "ok": false, "code": e })).into_response(),
    }
}

async fn instance_confirm_account(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let p = match platform_arg(&body) { Ok(p) => p, Err(r) => return r };
    match st.svc.confirm_account(p) {
        Ok(v) => Json(v).into_response(),
        Err(e) => Json(json!({ "ok": false, "code": e, "missing_reason": if e == "account-unknown" { "当前还没有读到平台账号，请先在实例里登录" } else { "无法确认账号" } })).into_response(),
    }
}

async fn instance_probe_account(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let p = match platform_arg(&body) { Ok(p) => p, Err(r) => return r };
    Json(st.svc.probe_account(p).await).into_response()
}

/// 取回本人刚签发的一张截图（内部；供 MCP 层按图片透传策略生成图片块或 JPEG 文本回退）。
/// 身份只来自已认证头 x-console-member；body 里的 member 字段不被采信。
async fn screenshot_fetch(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let Some(member) = headers.get("x-console-member").and_then(|v| v.to_str().ok()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return Json(json!({ "ok": false, "code": "no-identity", "missing_reason": "缺少已认证成员（x-console-member）" })).into_response();
    };
    let id = body.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let mut out = st.svc.fetch_shot(&member, id);
    if out.get("ok").and_then(|v| v.as_bool()) == Some(true) {
        out["ok"] = json!(true);
    }
    Json(out).into_response()
}

async fn approval_decide(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let id = body.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let allow = body.get("allow").and_then(|v| v.as_bool()).unwrap_or(false);
    match st.svc.decide_approval(id, allow) {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": e, "error": "批准单不存在或已处理" }))).into_response(),
    }
}

async fn audit(State(st): State<AppState>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let limit = q.get("limit").and_then(|s| s.parse::<usize>().ok()).unwrap_or(100);
    Json(st.svc.audit_json(limit)).into_response()
}

// ───────────────────────── P2 值班闭环（合成事件驱动）─────────────────────────

/// 当前有效值班员：按 media/config.json 的值班配置 + 最近一次花名册心跳判定（失效/不可达→None，不兜底）。
fn effective_duty_for(st: &AppState, platform: &str) -> Option<String> {
    let roster = st.roster.lock().unwrap().clone();
    let v = st.svc.effective_duty(platform, roster.as_deref());
    v.get("member").and_then(|m| m.as_str()).map(String::from)
}

/// GET /api/p2/config → { ok, platforms, duties(生效值班/备用), tasks }
async fn p2_config_get(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let roster = st.roster.lock().unwrap().clone();
    let eng = st.svc.p2.lock().unwrap();
    let mut duties = serde_json::Map::new();
    for p in ["bili", "douyin"] {
        let duty = st.svc.effective_duty(p, roster.as_deref());
        let backup = eng.cfg.for_platform(p).backup_duty;
        duties.insert(p.into(), json!({ "duty": duty, "backupDuty": backup }));
    }
    Json(json!({ "ok": true, "phase": "P2", "source": "synthetic-events-only", "platforms": eng.cfg.platforms, "duties": duties, "tasks": eng.audit_json()["tasks"] })).into_response()
}

/// POST /api/p2/config { platform, patch:{watch,whitelist,blacklist,commentRules,replyLimits,backupDuty,mergeWindowMs} }
async fn p2_config_post(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let platform = body.get("platform").and_then(|v| v.as_str()).unwrap_or("");
    let patch = body.get("patch").cloned().unwrap_or(Value::Null);
    let mut eng = st.svc.p2.lock().unwrap();
    if let Some(b) = patch.get("backupDuty").and_then(|v| v.as_str()) {
        // 备用值班也必须是在册成员；未知名册不允许设置（不硬编码、不兜底）
        let roster = st.roster.lock().unwrap().clone();
        let ok = roster.as_deref().map(|r| r.iter().any(|m| m == b)).unwrap_or(false);
        if !ok { return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "backup-duty-not-in-roster", "error": "备用值班成员必须是当前 UC 成员花名册里的成员（花名册不可达时拒绝设置）" }))).into_response(); }
    }
    match eng.update_platform(platform, &patch) {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "config-rejected", "error": e }))).into_response(),
    }
}

/// POST /api/p2/ingest { platform, account, events:[...], online:[members] } → IngestReport
async fn p2_ingest(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let platform = body.get("platform").and_then(|v| v.as_str()).unwrap_or("");
    if !["bili", "douyin"].contains(&platform) { return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "platform-unknown" }))).into_response(); }
    let account = body.get("account").and_then(|v| v.as_str()).unwrap_or("");
    if account.is_empty() { return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "missing-account" }))).into_response(); }
    let events: Vec<crate::p2::InboundEvent> = match serde_json::from_value(body.get("events").cloned().unwrap_or(json!([]))) {
        Ok(e) => e,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "bad-events", "error": e.to_string() }))).into_response(),
    };
    let now = chrono::Utc::now().timestamp_millis();
    let roster = st.roster.lock().unwrap().clone().unwrap_or_default();
    let online: Vec<String> = body.get("online").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    let duty = effective_duty_for(&st, platform);
    let routing = crate::p2::Routing { duty: duty.as_deref(), roster: &roster, online: &online };
    let (report, touched, wake_refs) = {
        let mut eng = st.svc.p2.lock().unwrap();
        let report = eng.ingest(platform, account, events, &routing, now);
        // 合并过的连发会在 tasks_touched 里重复出现同一个任务 id：去重，并按「本次新建且有唤醒对象」的任务产唤醒引用
        let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut touched = Vec::new();
        for id in &report.tasks_touched {
            if !seen.insert(id.clone()) { continue; }
            if let Some(t) = eng.task(platform, id) { touched.push(t.clone()); }
        }
        let wakes: Vec<crate::media_wake::MediaWakeRequest> = touched.iter().filter(|t| report.created.contains(&t.id) && t.wake_count > 0 && t.target.is_some()).map(|t| crate::media_wake::MediaWakeRequest {
            task_id: t.id.clone(), target_member: t.target.clone().unwrap_or_default(), platform: t.platform.clone(), account: t.account.clone(), kind: t.kind.clone(),
            conversation_id: t.conversation_id.clone(), work_id: t.work_id.clone(), references: t.references.clone(), relay: t.relay, notice: t.notice.clone(),
        }).collect();
        (report, touched, wakes)
    };
    // 复用共享 wake::deliver_wake 的媒体用途投递（purpose="media"）：按绑定投给唯一值班员，只含引用；
    // 缺绑定 / Silent 如实回报（排队或失败），不显示已唤醒、不回退办公室。
    // 控制面数据根：MEDIA_CONTROL_ROOT 覆盖（测试用），默认与媒体 data_root 同根（<root>/control/bindings.json）。
    let control_root = std::env::var("MEDIA_CONTROL_ROOT").ok().map(|s| std::path::PathBuf::from(s.trim())).filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| st.svc.data_root.clone());
    let internal_token = console_shared::env::read_internal_token(&st.svc.data_root);
    let deliveries = {
        let mut out = Vec::new();
        for w in &wake_refs {
            let req = crate::media_wake::MediaWakeRequest { task_id: w.task_id.clone(), target_member: w.target_member.clone(), platform: w.platform.clone(), account: w.account.clone(), kind: w.kind.clone(), conversation_id: w.conversation_id.clone(), work_id: w.work_id.clone(), references: w.references.clone(), relay: w.relay, notice: w.notice.clone() };
            let r = crate::media_wake::deliver_media_wake(&st.svc.client, &control_root, &internal_token, &req).await;
            let delivered = r.outcome == "delivered";
            let code = r.code.clone().unwrap_or_default();
            let detail = r.detail.clone().unwrap_or(Value::Null);
            out.push(json!({"taskId": r.task_id, "target": r.target, "outcome": r.outcome, "delivered": delivered, "code": if code.is_empty() { Value::Null } else { Value::String(code.clone()) }, "detail": detail}));
            // 回写任务：delivered → 记投递已送达；failed → 记失败且状态回到 queued（不显示已唤醒）；queued（缺绑定）→ 保持 queued
            let mut eng = st.svc.p2.lock().unwrap();
            match r.outcome.as_str() {
                "delivered" => { let _ = eng.record_wake_delivery(platform, &r.task_id, true, None); }
                "failed" => { let _ = eng.record_wake_delivery_failed(platform, &r.task_id, &code); }
                _ => { let _ = eng.record_wake_delivery_queued(platform, &r.task_id, &code); }
            }
        }
        out
    };
    // 投递写入任务后再重新取最新任务
    let tasks_json: Vec<Value> = {
        let eng = st.svc.p2.lock().unwrap();
        // 投递结果已回写到任务：这里重新取最新任务（不是投递前的克隆），保证响应里的 wakeDelivery 是最新的
        touched.iter().filter_map(|t| eng.task(platform, &t.id)).map(|t| serde_json::to_value(t).unwrap_or(Value::Null)).collect()
    };
    let wakes: Vec<Value> = wake_refs.iter().map(|w| json!({"taskId": w.task_id, "target": w.target_member, "relay": w.relay, "kind": w.kind, "references": w.references, "conversationId": w.conversation_id})).collect();
    Json(json!({ "ok": true, "report": report, "tasks": tasks_json, "wakes": wakes, "deliveries": deliveries })).into_response()
}

async fn p2_claim(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let Some(member) = headers.get("x-console-member").and_then(|v| v.to_str().ok()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return Json(json!({ "ok": false, "code": "no-identity", "missing_reason": "缺少已认证成员（x-console-member）" })).into_response();
    };
    let platform = body.get("platform").and_then(|v| v.as_str()).unwrap_or("");
    let task_id = body.get("taskId").and_then(|v| v.as_str()).unwrap_or("");
    let now = chrono::Utc::now().timestamp_millis();
    let mut eng = st.svc.p2.lock().unwrap();
    match eng.claim(platform, task_id, &member, now) {
        Ok(t) => Json(json!({ "ok": true, "task": t })).into_response(),
        Err(d) => Json(json!({ "ok": false, "code": d.code, "missing_reason": d.message })).into_response(),
    }
}

async fn p2_takeover(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let platform = body.get("platform").and_then(|v| v.as_str()).unwrap_or("");
    let task_id = body.get("taskId").and_then(|v| v.as_str()).unwrap_or("");
    let now = chrono::Utc::now().timestamp_millis();
    let mut eng = st.svc.p2.lock().unwrap();
    match eng.human_takeover(platform, task_id, now) {
        Ok(t) => Json(json!({ "ok": true, "task": t })).into_response(),
        Err(d) => Json(json!({ "ok": false, "code": d.code, "missing_reason": d.message })).into_response(),
    }
}

/// POST /api/p2/prepare_reply { platform, taskId } —— 发送前再次确认全部条件；身份只取 x-console-member。
async fn p2_prepare_reply(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let Some(member) = headers.get("x-console-member").and_then(|v| v.to_str().ok()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return Json(json!({ "ok": false, "code": "no-identity", "missing_reason": "缺少已认证成员（x-console-member）" })).into_response();
    };
    let platform = body.get("platform").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let task_id = body.get("taskId").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let now = chrono::Utc::now().timestamp_millis();
    let (enabled, paused) = { let c = st.svc.cfg.lock().unwrap(); c.platforms.get(&platform).map(|p| (p.enabled, p.paused)).unwrap_or((false, false)) };
    let send_allowed = { let c = st.svc.cfg.lock().unwrap(); c.permissions(&platform, &member, "send_message").as_str() == "allow" };
    let name = member.clone();
    let perm = crate::p2::ReplyPerm { platform_enabled: enabled, platform_paused: paused, member_send_allowed: send_allowed, member_display_name: name };
    let mut eng = st.svc.p2.lock().unwrap();
    let result = eng.prepare_auto_reply(&platform, &task_id, &member, &perm, now);
    // 预检的拒绝路径也可能改了任务状态（撤权转人工、手机已回取消、达上限暂停等）：无论成败都落盘，重启后不漏。
    let _ = eng.save_state();
    match result {
        Ok(p) => Json(json!({ "ok": true, "prepared": { "taskId": p.task_id, "platform": p.platform, "account": p.account, "conversationId": p.conversation_id }, "note": "已进入 sending；请按平台原文用 draftOutgoing 生成署名文本后发送，再调 complete_send 记录结果；超时请调 expire" })).into_response(),
        Err(d) => Json(json!({ "ok": false, "code": d.code, "missing_reason": d.message })).into_response(),
    }
}

/// POST /api/p2/complete_send { platform, taskId, outcome: "sent"|"failed"|"unknown", messageId?, detail?, rawText? }
/// 原始回复文本只在内存里生成署名（rawText 不落盘）；返回要发出的文本，由调用方（合成发送器）实际发送。
async fn p2_complete_send(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let Some(member) = headers.get("x-console-member").and_then(|v| v.to_str().ok()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return Json(json!({ "ok": false, "code": "no-identity", "missing_reason": "缺少已认证成员（x-console-member）" })).into_response();
    };
    let platform = body.get("platform").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let task_id = body.get("taskId").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let now = chrono::Utc::now().timestamp_millis();
    let raw_text = body.get("rawText").and_then(|v| v.as_str()).unwrap_or("");
    let kind = body.get("outcome").and_then(|v| v.as_str()).unwrap_or("");
    let mut eng = st.svc.p2.lock().unwrap();
    let Some(t) = eng.task(&platform, &task_id).cloned() else { return Json(json!({ "ok": false, "code": "task-unknown", "missing_reason": "任务不存在" })).into_response() };
    if t.assignee.as_deref() != Some(member.as_str()) { return Json(json!({ "ok": false, "code": "not-assignee", "missing_reason": "只有认领该任务的成员可以提交发送结果" })).into_response(); }
    let (text, signed) = eng.draft_outgoing(&platform, &member, raw_text);
    let outcome = match kind {
        "sent" => crate::p2::SendOutcome::Sent { platform_message_id: body.get("messageId").and_then(|v| v.as_str()).unwrap_or("synthetic-out").to_string() },
        "failed" => crate::p2::SendOutcome::Failed { reason: body.get("detail").and_then(|v| v.as_str()).unwrap_or("rejected").to_string() },
        _ => crate::p2::SendOutcome::Unknown { detail: body.get("detail").and_then(|v| v.as_str()).unwrap_or("timeout").to_string() },
    };
    let prepared = crate::p2::PreparedReply { task_id: task_id.clone(), platform: platform.clone(), account: t.account.clone(), conversation_id: t.conversation_id.clone(), text: text.clone(), signed };
    match eng.complete_send(&platform, &task_id, &prepared, outcome, now) {
        Ok(t) => Json(json!({ "ok": true, "task": t, "outgoingText": text, "signed": signed })).into_response(),
        Err(d) => Json(json!({ "ok": false, "code": d.code, "missing_reason": d.message })).into_response(),
    }
}

async fn p2_expire(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let platform = body.get("platform").and_then(|v| v.as_str()).unwrap_or("bili");
    let timeout = body.get("timeoutMs").and_then(|v| v.as_i64()).unwrap_or(20_000);
    let now = chrono::Utc::now().timestamp_millis();
    let mut eng = st.svc.p2.lock().unwrap();
    let expired = eng.expire_stale_sending(platform, now, timeout);
    Json(json!({ "ok": true, "expired": expired })).into_response()
}

async fn p2_view(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let eng = st.svc.p2.lock().unwrap();
    Json(json!({ "ok": true, "phase": "P2", "source": "synthetic-events-only", "audit": eng.audit_json()["tasks"], "truth": "P2 仅实现状态机与编排，事件来自合成/本地；真实平台私信与评论适配器未接入、未验证" })).into_response()
}

// ───────────────────────── P3 媒体理解（合成素材）─────────────────────────

async fn p3_recognize(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let text = body.get("text").and_then(|v| v.as_str()).unwrap_or("");
    let links = crate::p3::recognize_links(text);
    Json(json!({ "ok": true, "links": links, "note": "只做识别，不访问网络；短链需真实解析（未实现）" })).into_response()
}

/// 准备合成素材（仅测试/联验桩用；真实站点素材适配器未实现）。
async fn p3_material(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let m: crate::p3::Material = match serde_json::from_value(body) { Ok(m) => m, Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "bad-material", "error": e.to_string() }))).into_response() };
    let mut u = st.svc.p3.lock().unwrap();
    u.put_material(m);
    Json(json!({ "ok": true, "source": "synthetic-material" })).into_response()
}

fn p3_gate(st: &AppState, member: &str, platform: &str) -> (bool, crate::p3::Authz) {
    let c = st.svc.cfg.lock().unwrap();
    let browse = c.permissions(platform, member, "public_browse").as_str() == "allow";
    let private = c.permissions(platform, member, "private_content").as_str() == "allow";
    (browse, if private { crate::p3::Authz::Private } else { crate::p3::Authz::Public })
}

async fn p3_subtitles(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let Some(member) = headers.get("x-console-member").and_then(|v| v.to_str().ok()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return Json(json!({ "ok": false, "code": "no-identity", "missing_reason": "缺少已认证成员（x-console-member）" })).into_response();
    };
    let platform = body.get("platform").and_then(|v| v.as_str()).unwrap_or("");
    let id = body.get("contentId").and_then(|v| v.as_str()).unwrap_or("");
    let account = body.get("account").and_then(|v| v.as_str()).unwrap_or("");
    let (browse, authz) = p3_gate(&st, &member, platform);
    if !browse { return Json(json!({ "ok": false, "code": "policy-deny", "missing_reason": "该成员在此平台没有公开内容浏览权限" })).into_response(); }
    let mut u = st.svc.p3.lock().unwrap();
    Json(u.subtitles(platform, id, account, authz)).into_response()
}

async fn p3_frame(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let Some(member) = headers.get("x-console-member").and_then(|v| v.to_str().ok()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return Json(json!({ "ok": false, "code": "no-identity", "missing_reason": "缺少已认证成员（x-console-member）" })).into_response();
    };
    let platform = body.get("platform").and_then(|v| v.as_str()).unwrap_or("");
    let id = body.get("contentId").and_then(|v| v.as_str()).unwrap_or("");
    let account = body.get("account").and_then(|v| v.as_str()).unwrap_or("");
    let seconds = body.get("atSec").and_then(|v| v.as_f64()).unwrap_or(f64::NAN);
    let (browse, authz) = p3_gate(&st, &member, platform);
    if !browse { return Json(json!({ "ok": false, "code": "policy-deny", "missing_reason": "该成员在此平台没有公开内容浏览权限" })).into_response(); }
    let mut u = st.svc.p3.lock().unwrap();
    Json(u.frame_at(platform, id, seconds, account, authz)).into_response()
}

async fn p3_transcript(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let Some(member) = headers.get("x-console-member").and_then(|v| v.to_str().ok()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return Json(json!({ "ok": false, "code": "no-identity", "missing_reason": "缺少已认证成员（x-console-member）" })).into_response();
    };
    let platform = body.get("platform").and_then(|v| v.as_str()).unwrap_or("");
    let id = body.get("contentId").and_then(|v| v.as_str()).unwrap_or("");
    let account = body.get("account").and_then(|v| v.as_str()).unwrap_or("");
    let (browse, authz) = p3_gate(&st, &member, platform);
    if !browse { return Json(json!({ "ok": false, "code": "policy-deny", "missing_reason": "该成员在此平台没有公开内容浏览权限" })).into_response(); }
    let mut u = st.svc.p3.lock().unwrap();
    Json(u.transcript(platform, id, account, authz)).into_response()
}

// ───────────────────────── P4 扩展能力登记与授权闸门 ─────────────────────────

/// POST /api/p4/catalog { platform } → 当前成员在该平台的 P4 能力目录（全部 available=false，未验证）。
async fn p4_catalog(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let platform = body.get("platform").and_then(|v| v.as_str()).unwrap_or("");
    if !["bili", "douyin"].contains(&platform) { return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "platform-unknown" }))).into_response(); }
    // 管理页只有内部凭条、没有成员身份：只显示元数据（policy 一律 deny、available 一律 false），绝不借此放行任何调用。
    let member = headers.get("x-console-member").and_then(|v| v.to_str().ok()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let Some(member) = member else {
        let items = crate::p4::catalog_json(platform, &|_| "deny");
        return Json(json!({ "ok": true, "phase": "P4", "platform": platform, "metaOnly": true, "member": Value::Null, "items": items,
            "truth": "管理页元数据视图（未认证成员）：policy 一律 deny、available 一律 false；实际调用仍需认证成员、账号确认、成员授权和在线实例" })).into_response();
    };
    let cfg = st.svc.cfg.lock().unwrap().clone();
    let pol = |pt: &str| cfg.permissions(platform, &member, pt).as_str();
    let items = crate::p4::catalog_json(platform, &pol);
    Json(json!({ "ok": true, "phase": "P4", "platform": platform, "member": member, "items": items,
        "truth": "只开放已实测的只读查询；实际调用还需账号确认、成员授权和在线实例" })).into_response()
}

/// POST /api/p4/invoke { platform, capability, args? } → 统一闸门；当前一律拒绝（不发起真实动作、不出假成功）。
async fn p4_invoke(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let Some(member) = headers.get("x-console-member").and_then(|v| v.to_str().ok()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return Json(json!({ "ok": false, "code": "no-identity", "missing_reason": "缺少已认证成员（x-console-member）" })).into_response();
    };
    let platform = body.get("platform").and_then(|v| v.as_str()).unwrap_or("");
    let cap = body.get("capability").and_then(|v| v.as_str()).unwrap_or("");
    let Some(c) = crate::p4::find(platform, cap) else {
        return Json(json!({ "ok": false, "code": "capability-unknown", "missing_reason": format!("{platform} 没有登记这个扩展能力：{cap}") })).into_response();
    };
    let policy = { let cfg = st.svc.cfg.lock().unwrap(); cfg.permissions(platform, &member, c.permission_point).as_str().to_string() };
    match crate::p4::check_capability(platform, cap, &policy) {
        Ok(()) => {
            let mut call = body.clone();
            call["op"] = json!(format!("p4:{cap}"));
            Json(st.svc.media_call(&member, &call).await).into_response()
        },
        Err(e) => Json(e).into_response(),
    }
}

// ───────────────────────── P3 本地真实视频（ffmpeg 提帧；本地测试视频）─────────────────────────

/// 登记本地测试视频（合成测试用）：视频路径 + 可选 .srt 字幕文件 + 可选 .transcript.json。
/// 只接受本机已存在的绝对路径；不下载、不访问网络。字幕与转录解析为 Cue 后放入素材存储（标记 source=local-video）。
async fn p3_local_register(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let platform = body.get("platform").and_then(|v| v.as_str()).unwrap_or("bili").to_string();
    let id = body.get("contentId").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let video = body.get("videoPath").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if id.is_empty() || video.is_empty() { return (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "code": "bad-args", "error": "需要 contentId 与 videoPath"}))).into_response(); }
    let vp = std::path::PathBuf::from(&video);
    let (dur, w, h) = match crate::p3::realvideo::probe(&vp) { Ok(x) => x, Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "code": "video-unreadable", "error": e}))).into_response() };
    // 字幕（可选）：videoPath 同名的 .srt
    let srt = vp.with_extension("srt");
    let subtitles = if srt.is_file() { std::fs::read_to_string(&srt).ok().map(|s| crate::p3::realvideo::parse_srt(&s)) } else { None };
    let trp = vp.with_extension("transcript.json");
    let transcript = crate::p3::realvideo::load_transcript(&trp);
    let m = crate::p3::Material { platform: platform.clone(), content_id: id.clone(), title: format!("本地测试视频（{dur:.1}s {w}x{h}）"), subtitles, frames: Vec::new(), transcript, restricted: false };
    let mut u = st.svc.p3.lock().unwrap();
    u.put_material(m);
    Json(json!({"ok": true, "contentId": id, "durationSec": dur, "width": w, "height": h, "hasSubtitles": srt.is_file(), "hasTranscript": trp.is_file(), "source": "local-video"})).into_response()
}

/// 对已登记的本地视频在 atSec 处用 ffmpeg 实际提帧并校验输出 PNG。
async fn p3_local_frame(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let Some(member) = headers.get("x-console-member").and_then(|v| v.to_str().ok()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return Json(json!({"ok": false, "code": "no-identity", "missing_reason": "缺少已认证成员（x-console-member）"})).into_response();
    };
    let platform = body.get("platform").and_then(|v| v.as_str()).unwrap_or("bili");
    let id = body.get("contentId").and_then(|v| v.as_str()).unwrap_or("");
    let account = body.get("account").and_then(|v| v.as_str()).unwrap_or("");
    let at = body.get("atSec").and_then(|v| v.as_f64()).unwrap_or(f64::NAN);
    let video = body.get("videoPath").and_then(|v| v.as_str()).unwrap_or("");
    let (browse, _authz) = p3_gate(&st, &member, platform);
    if !browse { return Json(json!({"ok": false, "code": "policy-deny", "missing_reason": "该成员在此平台没有公开内容浏览权限"})).into_response(); }
    if video.is_empty() { return Json(json!({"ok": false, "code": "bad-args", "missing_reason": "需要 videoPath（本地测试视频绝对路径）"})).into_response(); }
    let out_dir = st.svc.data_root.join("media").join("cache").join("p3-frames");
    let (vp, hint, od) = (video.to_string(), format!("{platform}-{id}"), out_dir.clone());
    let res = tauri_free_blocking(move || crate::p3::realvideo::extract_frame_png(std::path::Path::new(&vp), at, &od, &hint)).await;
    match res {
        Ok((path, w, h, bytes)) => {
            // 缓存隔离键：平台|账号|素材|读取等级|秒（与合成素材同一套隔离原则；真实帧存 media/cache/p3-frames）
            Json(json!({"ok": true, "platform": platform, "contentId": id, "atSec": at, "source": "local-video-ffmpeg", "file": path.file_name().map(|s| s.to_string_lossy().to_string()), "width": w, "height": h, "bytes": bytes, "account": account})).into_response()
        }
        Err(e) => Json(json!({"ok": false, "code": "frame-extract-failed", "missing_reason": e, "platform": platform, "contentId": id, "atSec": at})).into_response(),
    }
}

/// 在线程池里跑阻塞的 ffmpeg 子进程（不占用 async 运行时线程）。
async fn tauri_free_blocking<F, T>(f: F) -> Result<T, String>
where F: FnOnce() -> Result<T, String> + Send + 'static, T: Send + 'static {
    tokio::task::spawn_blocking(f).await.map_err(|e| format!("阻塞任务失败：{e}"))?
}
