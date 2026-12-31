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

/// 轮询器状态（只读观测用；/api/inbound/status 的 poller 字段）。
#[derive(Default)]
pub struct PollerState {
    pub running: bool,
    pub interval_ms: Option<u64>,
    pub platforms: Vec<String>,
    pub rounds: u64,
    pub last_error: Option<String>,
    pub last: Value,
    pub exit_reason: Option<String>,
}

/// 入站运行时（合成源、审核观察证据、回执证据、轮询器状态）。全部为进程内内存，不落盘。
pub struct InboundHub {
    pub runtime: std::sync::Mutex<crate::inbound::Runtime>,
    pub poller: Arc<std::sync::Mutex<PollerState>>,
}

#[derive(Clone)]
pub struct AppState {
    pub svc: Arc<MediaService>,
    /// 桌面端最近一次心跳里的 UC 成员花名册（id 列表）。None = 从未收到。
    pub roster: Arc<std::sync::Mutex<Option<Vec<String>>>>,
    /// 入站运行时（#2075）；默认关闭，仅 MEDIA_INBOUND_SYNTHETIC=1 / MEDIA_INBOUND_REAL=1 启用。
    pub inbound: Arc<InboundHub>,
}

impl AppState {
    pub fn new(svc: Arc<MediaService>) -> Self {
        Self { svc, roster: Arc::new(std::sync::Mutex::new(None)), inbound: Arc::new(InboundHub { runtime: std::sync::Mutex::new(crate::inbound::Runtime::default()), poller: Arc::new(std::sync::Mutex::new(PollerState::default())) }) }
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
        .route("/api/owner/label", get(owner_label_get))
        .route("/api/owner/verify", post(owner_verify_post))
        .route("/api/owner/bind", post(owner_bind_post))
        .route("/api/creation/tasks", get(creation_list_get).post(creation_create_post))
        .route("/api/creation/tasks/:id/approve", post(creation_approve_post))
        .route("/api/creation/tasks/:id/submit", post(creation_submit_post))
        .route("/api/creation/tasks/:id/sync", post(creation_sync_post))
        .route("/api/creation/tasks/:id/stage", post(creation_stage_post))
        .route("/api/creation/tasks/:id", axum::routing::delete(creation_delete))
        // —— P2 值班闭环（合成事件驱动；真实平台事件源未接入）——
        .route("/api/p2/config", get(p2_config_get).post(p2_config_post))
        .route("/api/p2/tasks", get(p2_tasks_get))
        .route("/api/p2/ingest", post(p2_ingest))
        .route("/api/p2/claim", post(p2_claim))
        .route("/api/p2/prepare_reply", post(p2_prepare_reply))
        .route("/api/p2/complete_send", post(p2_complete_send))
        .route("/api/p2/takeover", post(p2_takeover))
        .route("/api/p2/expire", post(p2_expire))
        .route("/api/p2/view", get(p2_view))
        // —— 入站采集 / 回执对账 / 投稿审核回读（#2075；默认关闭，见 inbound::mode）——
        .route("/api/inbound/status", get(inbound_status))
        .route("/api/inbound/poll", post(inbound_poll))
        .route("/api/inbound/receipts", post(inbound_receipts))
        .route("/api/inbound/synthetic/feed", post(inbound_synthetic_feed))
        .route("/api/inbound/synthetic/sink", post(inbound_synthetic_sink))
        .route("/api/creation/tasks/:id/review-readback", post(creation_review_readback))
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
        .route("/api/clip/materialize", post(clip_materialize))
        // —— 本地语音转写（SenseVoice）独立可选组件：检测 / 一键安装 / 卸载 ——
        .route("/api/asr/status", get(asr_status_get))
        .route("/api/asr/install", post(asr_install_post))
        .route("/api/asr/uninstall", post(asr_uninstall_post))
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
    // 先同步一次实例快照，确保确认的是桌面端当前实际登录的账号（换号后也不会拿旧账号确认）。
    let _ = st.svc.sync_instances().await;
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

/// 取回本人刚签发的一张截图（仅内部授权调用，非远程 MCP 工具）。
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

// ───────────────────────── 本人账号 / 称呼 / 投稿任务 / 处理队列 ─────────────────────────

async fn owner_label_get(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    Json(json!({ "ok": true, "label": st.svc.owner_label() })).into_response()
}

/// POST /api/owner/verify {platform, accountId} → 仅用平台可靠资料核验稳定 ID；不确定一律 verified:false。
async fn owner_verify_post(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let p = match platform_arg(&body) { Ok(p) => p, Err(r) => return r };
    let Some(account) = body.get("accountId").and_then(|v| v.as_str()) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "bad-args", "error": "缺少 accountId" }))).into_response();
    };
    Json(st.svc.owner_verify(p, account).await).into_response()
}

/// POST /api/owner/bind {platform, ownerUids:[...]} → 保存多个本人账号；变化时作废旧待发/审批/会话。
async fn owner_bind_post(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let p = match platform_arg(&body) { Ok(p) => p, Err(r) => return r };
    let Some(arr) = body.get("ownerUids").and_then(|v| v.as_array()) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "bad-args", "error": "ownerUids 必须是字符串数组" }))).into_response();
    };
    let mut ids: Vec<String> = Vec::new();
    for it in arr {
        let Some(s) = it.as_str() else { return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "bad-args", "error": "ownerUids 必须是字符串数组" }))).into_response(); };
        ids.push(s.trim().to_string());
    }
    match st.svc.owner_bind(p, &ids).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => {
            // 区分：未通过服务端平台核验新增/替换 → 403 owner-not-verified；格式/上限等 → 400 bad-args；其它 → 400 config-rejected。
            let (status, code) = if e.starts_with("owner-not-verified") {
                (StatusCode::FORBIDDEN, "owner-not-verified")
            } else if e.starts_with("bad-args") {
                (StatusCode::BAD_REQUEST, "bad-args")
            } else {
                (StatusCode::BAD_REQUEST, "config-rejected")
            };
            (status, Json(json!({ "ok": false, "code": code, "error": e }))).into_response()
        }
    }
}

async fn creation_list_get(State(st): State<AppState>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let platform = q.get("platform").map(|s| s.as_str()).filter(|s| !s.is_empty());
    if let Some(p) = platform { if !crate::config::PLATFORMS.contains(&p) { return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "platform-unknown" }))).into_response(); } }
    Json(st.svc.creation_list(platform)).into_response()
}

async fn creation_create_post(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let p = match platform_arg(&body) { Ok(p) => p, Err(r) => return r };
    let title = body.get("title").and_then(|v| v.as_str()).unwrap_or("");
    let kind = body.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let member = body.get("member").and_then(|v| v.as_str());
    match st.svc.creation_create(p, title, kind, member) {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "bad-args", "error": e }))).into_response(),
    }
}

fn creation_err(e: String) -> Response {
    let code = if e.starts_with("task-unknown") { "task-unknown" } else { "creation-rejected" };
    let status = if code == "task-unknown" { StatusCode::NOT_FOUND } else { StatusCode::CONFLICT };
    (status, Json(json!({ "ok": false, "code": code, "error": e }))).into_response()
}

async fn creation_approve_post(State(st): State<AppState>, headers: HeaderMap, axum::extract::Path(id): axum::extract::Path<String>, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let p = match platform_arg(&body) { Ok(p) => p, Err(r) => return r };
    let allow = body.get("approve").and_then(|v| v.as_bool()).unwrap_or(true);
    let member = body.get("member").and_then(|v| v.as_str()).or_else(|| headers.get("x-console-member").and_then(|v| v.to_str().ok()));
    match st.svc.creation_approve(p, &id, allow, member) { Ok(v) => Json(v).into_response(), Err(e) => creation_err(e) }
}

async fn creation_submit_post(State(st): State<AppState>, headers: HeaderMap, axum::extract::Path(id): axum::extract::Path<String>, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let p = match platform_arg(&body) { Ok(p) => p, Err(r) => return r };
    match st.svc.creation_submit(p, &id) { Ok(v) => Json(v).into_response(), Err(e) => creation_err(e) }
}

async fn creation_sync_post(State(st): State<AppState>, headers: HeaderMap, axum::extract::Path(id): axum::extract::Path<String>, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let p = match platform_arg(&body) { Ok(p) => p, Err(r) => return r };
    match st.svc.creation_sync(p, &id) { Ok(v) => Json(v).into_response(), Err(e) => creation_err(e) }
}

async fn creation_stage_post(State(st): State<AppState>, headers: HeaderMap, axum::extract::Path(id): axum::extract::Path<String>, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let p = match platform_arg(&body) { Ok(p) => p, Err(r) => return r };
    let to = body.get("stage").and_then(|v| v.as_str()).unwrap_or("");
    let note = body.get("note").and_then(|v| v.as_str());
    // 阶段推进只接受「平台回读/联调模拟」白名单值：uc-approved 必须走 approve，planned 只由 create/returned 回退产生。
    if !matches!(to, "upload-precheck" | "submitted" | "reviewing" | "approved" | "returned" | "rejected") {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "bad-args", "error": "stage 只允许 upload-precheck/submitted/reviewing/approved/returned/rejected（uc-approved 请走 approve）" }))).into_response();
    }
    match st.svc.creation_advance(p, &id, to, note) { Ok(v) => Json(v).into_response(), Err(e) => creation_err(e) }
}

async fn creation_delete(State(st): State<AppState>, headers: HeaderMap, axum::extract::Path(id): axum::extract::Path<String>, Query(q): Query<HashMap<String, String>>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let Some(p) = q.get("platform").map(|s| s.as_str()).filter(|s| crate::config::PLATFORMS.contains(s)) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "bad-args", "error": "需要 query platform=bili|douyin" }))).into_response();
    };
    match st.svc.creation_remove(p, &id) { Ok(v) => Json(v).into_response(), Err(e) => creation_err(e) }
}

/// GET /api/p2/tasks?platform=&status=&limit= → 处理队列（最近更新在前）。
async fn p2_tasks_get(State(st): State<AppState>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let platform = q.get("platform").map(|s| s.as_str()).filter(|s| crate::config::PLATFORMS.contains(s));
    let status = q.get("status").map(|s| s.as_str()).filter(|s| !s.is_empty());
    let limit = q.get("limit").and_then(|s| s.parse::<usize>().ok()).unwrap_or(200);
    let eng = st.svc.p2.lock().unwrap();
    let tasks = eng.tasks_filtered(platform, status, limit);
    // 来源按实际任务快照如实标明：synthetic-events-only / real-page-dom / mixed / none（不把混存旧数据说成真实）。
    let source = eng.queue_source(platform);
    Json(json!({ "ok": true, "tasks": tasks, "source": source, "count": tasks.len(), "inboundMode": crate::inbound::mode().as_str() })).into_response()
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
    Json(json!({ "ok": true, "phase": "P2", "source": eng.queue_source(None), "inboundMode": crate::inbound::mode().as_str(), "platforms": eng.cfg.platforms, "duties": duties, "tasks": eng.audit_json()["tasks"] })).into_response()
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
    // The legacy integration harness has its own isolated wake receiver. Never
    // mix it with enabled synthetic/real inboxes or a normal desktop service.
    if std::env::var("UC_MEDIA_TEST_WAKE_RECEIVER").as_deref() != Ok("1")
        || crate::inbound::mode() != crate::inbound::Mode::Disabled {
        return (StatusCode::FORBIDDEN, Json(json!({"ok":false,"code":"test-ingest-disabled"}))).into_response();
    }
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
    let owner_ids: Vec<String> = { let c = st.svc.cfg.lock().unwrap(); c.platforms.get(platform).map(|p| p.owner_ids()).unwrap_or_default() };
    let self_account = body.get("selfAccount").and_then(|v| v.as_str()).map(String::from);
    let routing = crate::p2::Routing { duty: duty.as_deref(), roster: &roster, online: &online, owner_ids: &owner_ids, self_account: self_account.as_deref() };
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
    if kind == "sent" && t.source == "real-page-dom" {
        return (StatusCode::CONFLICT, Json(json!({"ok":false,"code":"receipt-evidence-required"}))).into_response();
    }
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
    Json(json!({ "ok": true, "phase": "P2", "source": eng.queue_source(None), "inboundMode": crate::inbound::mode().as_str(), "audit": eng.audit_json()["tasks"], "truth": "P2 只做状态机与编排；任务来源逐条见 source 字段（real-page-dom 为真实页面只读采集，未在真实站点验收；synthetic-source 为合成/测试来源）；来源为 mixed 表示混存，请逐条核对" })).into_response()
}

// ───────────────────────── 入站采集 / 回执对账 / 投稿审核回读（#2075；默认关闭）─────────────────────────
// 说明：所有入站路由都要内部凭条；默认 inbound::mode()==Disabled → 503 inbound-disabled。
// 合成模式（MEDIA_INBOUND_SYNTHETIC=1）只读合成源，不触网、不调桌面端；真实模式（MEDIA_INBOUND_REAL=1）才经桌面端 eval
// 执行固定只读采集脚本（未在真实站点验收，不接生产实例）。两种模式都不调用真实唤醒投递；合成投递器可替换。

fn inbound_mode_gate() -> Option<Response> {
    match crate::inbound::mode() {
        crate::inbound::Mode::Disabled => Some((StatusCode::SERVICE_UNAVAILABLE, Json(json!({
            "ok": false, "code": "inbound-disabled",
            "missing_reason": "入站采集默认关闭：需显式启用隔离合成源（MEDIA_INBOUND_SYNTHETIC=1）或真实页面适配入口（MEDIA_INBOUND_REAL=1，未验收、不接生产实例）"
        }))).into_response()),
        _ => None,
    }
}

fn mode_json() -> Value {
    let m = crate::inbound::mode();
    json!({
        "mode": m.as_str(), "listening": m.listening(), "synthetic": m == crate::inbound::Mode::Synthetic, "real": m == crate::inbound::Mode::Real,
        "verification": "unverified", "sendTimeoutMs": crate::inbound::send_timeout_ms(), "pollIntervalMs": crate::inbound::poll_interval_ms(),
    })
}

async fn inbound_status(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let rt = st.inbound.runtime.lock().unwrap();
    let mut out = mode_json();
    out["ok"] = json!(true);
    out["pendingSynthetic"] = json!(rt.pending(None));
    out["reviewsObserved"] = json!(rt.reviews.len());
    out["selfSentObserved"] = json!(rt.self_sent.len());
    drop(rt);
    {
        let p = st.inbound.poller.lock().unwrap();
        out["poller"] = json!({"running": p.running, "intervalMs": p.interval_ms, "platforms": p.platforms, "rounds": p.rounds, "lastError": p.last_error, "last": p.last, "exitReason": p.exit_reason});
    }
    {
        let eng = st.svc.p2.lock().unwrap();
        out["queue"] = json!({"source": eng.queue_source(None), "counts": {"synthetic": eng.count_source(None, "synthetic-source"), "real": eng.count_source(None, "real-page-dom")}});
    }
    out["realWakeEnabled"] = json!(crate::inbound::real_wake_enabled());
    out["truth"] = json!("入站采集默认关闭；真实平台页面适配未验收，当前仅隔离合成源与离线 DOM 夹具可验证；不返回正文与个人资料。");
    Json(out).into_response()
}

/// 当前已确认账号（authz）：入站采集只能针对已确认的账号，避免把别的账号数据灌进当前账号。
fn confirmed_account_for(st: &AppState, platform: &str) -> Option<String> {
    let az = st.svc.authz.lock().unwrap();
    let inst = az.instance(platform)?;
    let confirmed = inst.confirmed_account.clone()?;
    if inst.account.as_deref() != Some(confirmed.as_str()) { return None; }
    Some(confirmed)
}

/// 入站轮询的前置/中途安全闸门：账号已确认且一致、平台未暂停、未人工接管、实例在线。
/// 返回 Ok(account) 或 Err((状态码, JSON))。`phase` 用于区分开始时与采集后复查。
fn inbound_gate(st: &AppState, platform: &str, expected_account: Option<&str>, phase: &str) -> Result<String, (StatusCode, Value)> {
    let (enabled, paused) = { let c = st.svc.cfg.lock().unwrap(); c.platforms.get(platform).map(|p| (p.enabled, p.paused)).unwrap_or((false, false)) };
    if !enabled {
        return Err((StatusCode::CONFLICT, json!({"ok": false, "code": "platform-disabled", "phase": phase, "missing_reason": "平台模块未启用，不采集"})));
    }
    if paused {
        return Err((StatusCode::CONFLICT, json!({"ok": false, "code": "paused", "phase": phase, "missing_reason": "平台已暂停自动化，停止入站采集/投递"})));
    }
    let (alive, operator, account) = {
        let az = st.svc.authz.lock().unwrap();
        match az.instance(platform) {
            Some(i) => {
                // 不能在这里再调 confirmed_account_for（它也会锁 authz，同一线程重复加锁会死锁）；直接读同一份快照。
                let confirmed = i.confirmed_account.clone().filter(|c| i.account.as_deref() == Some(c.as_str()));
                (i.alive, i.operator.label(), confirmed)
            }
            None => (false, "none".to_string(), None),
        }
    };
    let _ = alive; // 实例在线与否不阻断（真实模式由桌面端 eval 自行失败）；暂停/接管/账号未确认才阻断。
    if matches!(operator.as_str(), "human") {
        return Err((StatusCode::CONFLICT, json!({"ok": false, "code": "human-control", "phase": phase, "missing_reason": "实例正由人工接管，AI 入站采集/投递暂停"})));
    }
    let Some(account) = account else {
        return Err((StatusCode::CONFLICT, json!({"ok": false, "code": "account-unconfirmed", "phase": phase, "missing_reason": "当前平台账号未确认或已变化，不能把入站数据归到未确认账号；请先在媒体账号页确认当前账号"})));
    };
    if let Some(want) = expected_account {
        if want != account {
            return Err((StatusCode::CONFLICT, json!({"ok": false, "code": "account-changed-during-poll", "phase": phase, "missing_reason": "轮询期间账号发生变化/重新核验，本轮作废、不写入任何任务；请重新确认账号后再采集"})));
        }
    }
    if !crate::inbound::valid_stable_id(&account) {
        return Err((StatusCode::CONFLICT, json!({"ok": false, "code": "account-invalid", "phase": phase, "missing_reason": "当前确认账号不是平台稳定 ID"})));
    }
    Ok(account)
}

fn routing_for<'a>(st: &AppState, platform: &str, roster: &'a [String], online: &'a [String], duty: Option<&'a str>, owner_ids: &'a [String], self_account: Option<&'a str>) -> crate::p2::Routing<'a> {
    crate::p2::Routing { duty, roster, online, owner_ids, self_account }
}

/// 一次入站轮询：采集（合成源或真实只读脚本）→ 规范化 → 记观察证据 → 超时转 unknown → P2 ingest → 合成/真实投递器（仅合成待实测）。
/// 返回 (阶段错误 HTTP 状态, JSON) 或纯 JSON 成功体。
async fn inbound_poll_once(st: &AppState, platform: &str, online: Option<&[String]>) -> Result<Value, (StatusCode, Value)> {
    if let Some(r) = inbound_mode_gate() {
        return Err((StatusCode::SERVICE_UNAVAILABLE, json!({ "ok": false, "code": "inbound-disabled", "missing_reason": "入站采集默认关闭（见 /api/inbound/status）" })));
    }
    // 开始前闸门：账号已确认且一致、平台未暂停、未人工接管。
    let account = inbound_gate(st, platform, None, "before-collect")?;
    let m = crate::inbound::mode();
    let now_ms = chrono::Utc::now().timestamp_millis();
    let source = if m == crate::inbound::Mode::Synthetic { "synthetic-source" } else { "real-page-dom" };
    // 1) 采集
    let (records, malformed, malformed_errors) = if m == crate::inbound::Mode::Synthetic {
        let recs = st.inbound.runtime.lock().unwrap().take_feed(platform);
        (recs, 0usize, Vec::new())
    } else {
        let script = crate::inbound::build_collect_script(platform, &account, Some(&account)).map_err(|e| (StatusCode::BAD_REQUEST, json!({"ok":false,"code":"inbound-script-invalid","missing_reason":e})))?;
        let res = crate::desktop::call_desktop(&st.svc.client, &st.svc.link, "eval", json!({"platform": platform, "script": script})).await
            .map_err(|(code, msg)| (StatusCode::BAD_GATEWAY, json!({"ok":false,"code":code,"missing_reason":msg})))?;
        let raw = res.get("result").and_then(|x| x.as_str()).unwrap_or("");
        let parsed = crate::adapters::parse_eval_result(raw);
        let p = crate::inbound::parse_collect_result(&parsed).map_err(|e| (StatusCode::BAD_GATEWAY, json!({"ok":false,"code":"inbound-collect-failed","missing_reason":e})))?;
        (p.records, p.malformed, p.malformed_errors)
    };
    // 采集后复查（轮询中途换号/重新核验/暂停/接管/账号失效）：有变化则整轮作废，不写入任何任务或证据。
    if let Err((_, v)) = inbound_gate(st, platform, Some(&account), "after-collect") {
        return Err((StatusCode::CONFLICT, json!({"ok": false, "code": v["code"].clone(), "phase": "after-collect", "missing_reason": v["missing_reason"].clone(), "discardedRecords": records.len(), "note": "本轮采集结果已丢弃，未写入任务/观察证据；请重新确认账号后再采集"})));
    }
    let norm = crate::inbound::normalize(platform, &account, &records, malformed, now_ms, source);
    {
        let mut rt = st.inbound.runtime.lock().unwrap();
        rt.record_observations(&norm);
    }
    let rejected = norm.rejected.clone();
    let counts = norm.counts.clone();
    let events = norm.events;
    let review_count = norm.reviews.len();
    // 2) 超时：sending 到点未见平台确认 → unknown（绝不重发），迟到的平台证据才可改为 replied。
    let timeout_ms = crate::inbound::send_timeout_ms();
    let (expired, report, touched, mut deliveries, real_pending) = {
        let mut eng = st.svc.p2.lock().unwrap();
        let expired = eng.expire_stale_sending(platform, now_ms, timeout_ms);
        let self_acct = Some(account.as_str());
        let roster = st.roster.lock().unwrap().clone().unwrap_or_default();
        let duty = effective_duty_for(st, platform);
        let owner_ids: Vec<String> = { let c = st.svc.cfg.lock().unwrap(); c.platforms.get(platform).map(|p| p.owner_ids()).unwrap_or_default() };
        let online_vec: Vec<String> = match online { Some(o) => o.to_vec(), None => duty.iter().cloned().collect() };
        let routing = routing_for(st, platform, &roster, &online_vec, duty.as_deref(), &owner_ids, self_acct);
        let mut report = eng.ingest_from(platform, &account, source, events, &routing, now_ms);
        let resumed = if m == crate::inbound::Mode::Synthetic || crate::inbound::real_wake_enabled() {
            eng.resume_queued(platform, &account, source, &routing, now_ms)
        } else { Vec::new() };
        report.tasks_touched.extend(resumed.iter().cloned());
        if !report.tasks_touched.is_empty() && eng.save_state().is_err() {
            return Err((StatusCode::INTERNAL_SERVER_ERROR, json!({"ok":false,"code":"queue-storage-failed"})));
        }
        let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut touched = Vec::new();
        for id in &report.tasks_touched {
            if seen.insert(id.clone()) {
                if let Some(t) = eng.task(platform, id) { touched.push(t.clone()); }
            }
        }
        // 合成模式用可替换的合成投递器（不调用真实 deliver_media_wake）；失败如实记回任务（退回 queued、不显示已唤醒）。
        // 真实模式：值班唤醒投递按默认关闭的显式开关（MEDIA_INBOUND_REAL_WAKE=1）才执行；未开启时如实记「未投递、排队中」，
        // 绝不假装已送达，也绝不调用真实 deliver（本阶段隔离测试从不设置该开关）。
        let wakes: Vec<(String, Option<String>, String)> = touched.iter().filter(|t| (report.created.contains(&t.id) || resumed.contains(&t.id)) && t.wake_count > 0 && t.target.is_some()).map(|t| (t.id.clone(), t.target.clone(), t.kind.clone())).collect();
        let sink = if m == crate::inbound::Mode::Synthetic { st.inbound.runtime.lock().unwrap().sink.clone() } else { crate::inbound::SyntheticSink::Accept };
        let real_wake = if m == crate::inbound::Mode::Real { crate::inbound::real_wake_enabled() } else { false };
        let mut deliveries = Vec::new();
        // 真实投递（仅显式开关开启时）在释放 p2 锁后异步执行，这里只收下待投递引用，不持有锁跨 await。
        let mut real_pending: Vec<(String, String, String, String, Option<String>, Vec<String>, bool)> = Vec::new();
        for (tid, target, kind) in &wakes {
            if m == crate::inbound::Mode::Real {
                if !real_wake {
                    eng.record_wake_delivery_queued(platform, tid, "real-wake-disabled-by-default");
                    deliveries.push(json!({"taskId": tid, "target": target, "kind": kind, "outcome": "queued", "delivered": false, "code": "real-wake-disabled-by-default", "synthetic": false}));
                } else {
                    // 显式开启才走真实投递（本阶段未验收）；先如实标「待投递」，投递结果回来后回写。
                    if let Some(t) = touched.iter().find(|t| &t.id == tid) {
                        real_pending.push((tid.clone(), target.clone().unwrap_or_default(), kind.clone(), t.conversation_id.clone(), t.work_id.clone(), t.references.clone(), t.relay));
                    }
                    deliveries.push(json!({"taskId": tid, "target": target, "kind": kind, "outcome": "pending-real-deliver", "delivered": false, "code": null, "synthetic": false}));
                }
                continue;
            }
            let (outcome, delivered, code) = match &sink {
                crate::inbound::SyntheticSink::Accept => {
                    eng.record_wake_delivery(platform, tid, true, None);
                    ("delivered".to_string(), true, Value::Null)
                }
                crate::inbound::SyntheticSink::Fail(c) => {
                    eng.record_wake_delivery_failed(platform, tid, c);
                    ("failed".to_string(), false, json!(c))
                }
            };
            deliveries.push(json!({"taskId": tid, "target": target, "kind": kind, "outcome": outcome, "delivered": delivered, "code": code, "synthetic": true}));
        }
        let _ = eng.save_state();
        (expired, report, touched, deliveries, real_pending)
    };
    // 2b) 真实唤醒投递：仅当 MEDIA_INBOUND_REAL=1 且 MEDIA_INBOUND_REAL_WAKE=1（双重显式开关）才会到这里；默认关闭、本阶段未验收。
    //     投递前再次核对账号未变/未暂停/未接管；结果为 delivered / failed（退回 queued）/ queued（缺绑定），全部如实回写。
    for (tid, target_member, kind, conversation_id, work_id, references, relay) in real_pending {
        if inbound_gate(st, platform, Some(&account), "before-deliver").is_err() {
            let mut eng = st.svc.p2.lock().unwrap();
            eng.record_wake_delivery_queued(platform, &tid, "gate-changed-before-deliver");
            if let Some(d) = deliveries.iter_mut().find(|d| d["taskId"] == tid.as_str()) { d["outcome"] = json!("queued"); d["code"] = json!("gate-changed-before-deliver"); }
            continue;
        }
        let control_root = std::env::var("MEDIA_CONTROL_ROOT").ok().map(|s| std::path::PathBuf::from(s.trim())).filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| st.svc.data_root.clone());
        let internal_token = console_shared::env::read_internal_token(&st.svc.data_root);
        let req = crate::media_wake::MediaWakeRequest { task_id: tid.clone(), target_member: target_member.clone(), platform: platform.to_string(), account: account.clone(), kind: kind.clone(), conversation_id: conversation_id.clone(), work_id: work_id.clone(), references: references.clone(), relay, notice: None };
        let r = crate::media_wake::deliver_media_wake(&st.svc.client, &control_root, &internal_token, &req).await;
        let (outcome, delivered, code) = match r.outcome.as_str() {
            "delivered" => { let mut eng = st.svc.p2.lock().unwrap(); eng.record_wake_delivery(platform, &tid, true, None); ("delivered", true, Value::Null) }
            "failed" => { let mut eng = st.svc.p2.lock().unwrap(); let c = r.code.clone().unwrap_or_default(); eng.record_wake_delivery_failed(platform, &tid, &c); ("failed", false, json!(c)) }
            _ => {
                let mut eng = st.svc.p2.lock().unwrap();
                let c = r.code.clone().unwrap_or_default();
                if c == "gemini-bridge-pending" {
                    eng.record_wake_delivery_pending(platform, &tid, &c);
                } else {
                    eng.record_wake_delivery_queued(platform, &tid, &c);
                }
                ("queued", false, json!(c))
            }
        };
        if let Some(d) = deliveries.iter_mut().find(|d| d["taskId"] == tid.as_str()) { d["outcome"] = json!(outcome); d["delivered"] = json!(delivered); d["code"] = code; }
    }
    let tasks: Vec<Value> = { let eng = st.svc.p2.lock().unwrap(); touched.iter().filter_map(|t| eng.task(platform, &t.id)).map(crate::inbound::sanitized_task).collect() };
    let _ = touched;
    let mut out = json!({
        "ok": true, "platform": platform, "account": account, "mode": m.as_str(), "source": source, "verification": "unverified",
        "collected": {"records": records.len(), "events": counts.events, "reviews": review_count + 0, "selfObserved": counts.self_observed, "rejected": counts.rejected},
        "rejected": rejected,
        "malformedErrors": malformed_errors,
        "expiredToUnknown": expired,
        "report": {"baseline": report.baseline, "accountSwitched": report.account_switched, "tasksTouched": report.tasks_touched, "created": report.created, "ignored": report.ignored},
        "deliveries": deliveries,
        "tasks": tasks,
        "reviewObservations": review_count,
        "truth": "入站采集结果只用于 P2 任务状态机；不返回原始正文与个人资料；合成模式不触网、不调用真实唤醒投递。",
    });
    out["sendTimeoutMs"] = json!(timeout_ms);
    Ok(out)
}

async fn inbound_poll(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let platform = body.get("platform").and_then(|v| v.as_str()).unwrap_or("");
    if !["bili", "douyin"].contains(&platform) { return (StatusCode::BAD_REQUEST, Json(json!({"ok":false,"code":"platform-unknown"}))).into_response(); }
    let online: Option<Vec<String>> = body.get("online").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect());
    match inbound_poll_once(&st, platform, online.as_deref()).await {
        Ok(v) => Json(v).into_response(),
        Err((status, v)) => (status, Json(v)).into_response(),
    }
}

/// 后台轮询循环（仅当 mode 已开启 **且** MEDIA_INBOUND_POLL_MS 显式设置且 ≥200 时才运行；默认不轮询、不启动）。
/// 受 `MEDIA_INBOUND_POLL_PLATFORMS`（默认 bili,douyin）控制，只采集+入库+按模式投递；
/// 每次轮询都经 inbound_gate（暂停/接管/账号未确认即跳过本轮并记 skipped），每轮后检查 `shutdown` 信号，收到即退出。
/// 循环内的失败不 panic、不退出进程，只记录最近一次错误码；退出原因写入 `/api/inbound/status` 的 poller 字段。
pub fn spawn_inbound_poller(st: AppState, mut shutdown: tokio::sync::watch::Receiver<bool>) -> Option<tokio::task::JoinHandle<()>> {
    let interval = crate::inbound::poll_interval_ms()?;
    if crate::inbound::mode() == crate::inbound::Mode::Disabled { return None; }
    let platforms: Vec<String> = std::env::var("MEDIA_INBOUND_POLL_PLATFORMS").map(|v| v.split(',').map(|s| s.trim().to_string()).filter(|s| ["bili", "douyin"].contains(&s.as_str())).collect()).unwrap_or_else(|_| vec!["bili".to_string(), "douyin".to_string()]);
    let poller = st.inbound.poller.clone();
    let handle = tokio::spawn(async move {
        {
            let mut p = poller.lock().unwrap();
            p.running = true; p.interval_ms = Some(interval); p.platforms = platforms.clone(); p.exit_reason = None;
        }
        let mut ticker = tokio::time::interval(std::time::Duration::from_millis(interval));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                changed = shutdown.changed() => { if changed.is_err() || *shutdown.borrow() { let mut p = poller.lock().unwrap(); p.running = false; p.exit_reason = Some("shutdown".into()); return; } }
            }
            if *shutdown.borrow() { let mut p = poller.lock().unwrap(); p.running = false; p.exit_reason = Some("shutdown".into()); return; }
            for platform in &platforms {
                // 真实模式下仅当用户在前端「消息与值班」开启了至少一项监听（私信/评论/群聊）时才轮询采集，避免空扫页面
                if crate::inbound::mode() == crate::inbound::Mode::Real {
                    let any_watch = {
                        let eng = st.svc.p2.lock().unwrap();
                        eng.cfg.platforms.get(platform).map(|c| c.watch.dm || c.watch.comments || c.watch.mentions).unwrap_or(false)
                    };
                    if !any_watch { continue; }
                }
                let started = std::time::Instant::now();
                match inbound_poll_once(&st, platform, None).await {
                    Ok(v) => { let mut p = poller.lock().unwrap(); p.rounds += 1; p.last_error = None; p.last = json!({"platform": platform, "ok": true, "atMs": chrono::Utc::now().timestamp_millis(), "elapsedMs": started.elapsed().as_millis() as u64, "created": v["report"]["created"].clone(), "deliveries": v["deliveries"].clone()}); }
                    Err((_, v)) => { let mut p = poller.lock().unwrap(); p.rounds += 1; let code = v["code"].as_str().unwrap_or("inbound-poll-failed").to_string(); p.last_error = Some(code.clone()); p.last = json!({"platform": platform, "ok": false, "atMs": chrono::Utc::now().timestamp_millis(), "code": code, "elapsedMs": started.elapsed().as_millis() as u64}); }
                }
            }
        }
    });
    Some(handle)
}

/// 合成源注入（仅 Synthetic 模式）：模拟「平台页面给出了这些入站记录」。不触网、不调桌面端。
async fn inbound_synthetic_feed(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    if crate::inbound::mode() != crate::inbound::Mode::Synthetic {
        return (StatusCode::FORBIDDEN, Json(json!({"ok":false,"code":"synthetic-only","missing_reason":"仅隔离合成模式（MEDIA_INBOUND_SYNTHETIC=1）可用；真实入口不得注入合成记录"}))).into_response();
    }
    let platform = body.get("platform").and_then(|v| v.as_str()).unwrap_or("");
    if !["bili", "douyin"].contains(&platform) { return (StatusCode::BAD_REQUEST, Json(json!({"ok":false,"code":"platform-unknown"}))).into_response(); }
    let arr = body.get("records").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if arr.len() > crate::inbound::MAX_RECORDS_PER_POLL { return (StatusCode::BAD_REQUEST, Json(json!({"ok":false,"code":"too-many-records","error":"单次合成注入不超过 200 条"}))).into_response(); }
    let mut recs = Vec::new();
    let mut bad = 0usize;
    for v in arr { match serde_json::from_value::<crate::inbound::RawRecord>(v) { Ok(r) => recs.push(r), Err(_) => bad += 1 } }
    let queued = st.inbound.runtime.lock().unwrap().enqueue(platform, recs);
    Json(json!({"ok": true, "queued": queued, "malformed": bad, "synthetic": true, "note": "仅排队到合成源；需调用 /api/inbound/poll 采集（重复 poll 按稳定 ID 去重）"})).into_response()
}

/// 可替换的合成投递器设置（仅 Synthetic 模式）：accept（默认）/ fail(code)。
async fn inbound_synthetic_sink(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    if crate::inbound::mode() != crate::inbound::Mode::Synthetic {
        return (StatusCode::FORBIDDEN, Json(json!({"ok":false,"code":"synthetic-only","missing_reason":"仅隔离合成模式可用"}))).into_response();
    }
    let mode = body.get("mode").and_then(|v| v.as_str()).unwrap_or("accept");
    let sink = match mode {
        "accept" => crate::inbound::SyntheticSink::Accept,
        "fail" => {
            let code = body.get("code").and_then(|v| v.as_str()).unwrap_or("synthetic-wake-failed");
            let code: String = code.chars().filter(|c| c.is_ascii_alphanumeric() || "-_:".contains(*c)).take(60).collect();
            crate::inbound::SyntheticSink::Fail(if code.is_empty() { "synthetic-wake-failed".into() } else { code })
        }
        _ => return (StatusCode::BAD_REQUEST, Json(json!({"ok":false,"code":"bad-args","error":"mode 只能是 accept 或 fail"}))).into_response(),
    };
    st.inbound.runtime.lock().unwrap().sink = sink;
    let now_mode = match st.inbound.runtime.lock().unwrap().sink.clone() { crate::inbound::SyntheticSink::Accept => json!("accept"), crate::inbound::SyntheticSink::Fail(c) => json!(format!("fail:{c}")) };
    Json(json!({"ok": true, "sink": now_mode, "synthetic": true, "note": "合成投递器仅影响隔离测试里的唤醒投递结果，绝不调用真实 deliver/唤醒"})).into_response()
}

/// 回执对账：{platform, taskId, kind:"delivered"|"unknown"|"failed", messageId?, detail?}
/// 复用 P2 的 sending/unknown 状态机；**delivered 必须有平台侧观察证据**（入站采集到的本账号自发同消息），不能凭请求体自报。
async fn inbound_receipts(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    if let Some(r) = inbound_mode_gate() { return r; }
    let platform = body.get("platform").and_then(|v| v.as_str()).unwrap_or("");
    if !["bili", "douyin"].contains(&platform) { return (StatusCode::BAD_REQUEST, Json(json!({"ok":false,"code":"platform-unknown"}))).into_response(); }
    let task_id = body.get("taskId").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if task_id.is_empty() { return (StatusCode::BAD_REQUEST, Json(json!({"ok":false,"code":"missing-task-id"}))).into_response(); }
    let kind = body.get("kind").and_then(|v| v.as_str()).unwrap_or("");
    if !matches!(kind, "delivered" | "unknown" | "failed") { return (StatusCode::BAD_REQUEST, Json(json!({"ok":false,"code":"bad-args","error":"kind 只能是 delivered / unknown / failed"}))).into_response(); }
    let Some(account) = confirmed_account_for(&st, platform) else {
        return (StatusCode::CONFLICT, Json(json!({"ok":false,"code":"account-unconfirmed","missing_reason":"当前平台账号未确认或已变化，不能登记回执"}))).into_response();
    };
    let now = chrono::Utc::now().timestamp_millis();
    let timeout_ms = crate::inbound::send_timeout_ms();
    // 账号/任务核对（不改状态）
    let (task_account, task_kind, task_conv, task_state, task_sending_since, task_source) = {
        let eng = st.svc.p2.lock().unwrap();
        match eng.task(platform, &task_id) {
            // 证据时间锚点 = 进入 sending 的时刻（超时转 unknown 会改写 updated_ms，不能用它）；
            // 旧数据缺 sending_since_ms 时退回 updated_ms。
            Some(t) => (t.account.clone(), t.kind.clone(), t.conversation_id.clone(), t.state.clone(), t.sending_since_ms.unwrap_or(t.updated_ms), t.source.clone()),
            None => return (StatusCode::NOT_FOUND, Json(json!({"ok":false,"code":"task-unknown","error":"任务不存在"}))).into_response(),
        }
    };
    if task_account != account {
        return (StatusCode::CONFLICT, Json(json!({"ok":false,"code":"account-mismatch","missing_reason":"任务所属账号与当前已确认账号不一致，拒绝登记回执"}))).into_response();
    }
    if task_kind != "dm" {
        return (StatusCode::CONFLICT, Json(json!({"ok":false,"code":"receipt-not-supported","missing_reason":"仅私信回复有发送回执；评论/群聊任务不走此接口"}))).into_response();
    }
    match kind {
        "delivered" => {
            // 只有 sending / unknown 的任务才在等回执；已 replied / 已取消 / 已人工接手等一律不可被回执改写（先判状态，再查证据）。
            if !matches!(task_state.as_str(), "sending" | "unknown") {
                return Json(json!({"ok": false, "code": "not-awaiting-receipt", "missing_reason": "任务不在发送中或结果未知状态，不能登记送达回执", "task": {"id": task_id, "state": task_state}})).into_response();
            }
            let message_id = body.get("messageId").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            if !crate::inbound::valid_stable_id(&message_id) {
                return (StatusCode::BAD_REQUEST, Json(json!({"ok":false,"code":"missing-message-id","error":"delivered 必须带平台返回的稳定 messageId"}))).into_response();
            }
            // 证据只能来自入站观察（平台页面/合成源给出的本账号自发消息），绝不采信请求体里的自报字段。
            let evidence = { let rt = st.inbound.runtime.lock().unwrap(); rt.receipt_evidence(platform, &account, &task_conv, &message_id, task_sending_since).is_some_and(|obs| obs.source == task_source) };
            if !evidence {
                return (StatusCode::CONFLICT, Json(json!({
                    "ok": false, "code": "receipt-evidence-missing",
                    "missing_reason": "没有平台侧的送达证据（入站采集未观察到本账号在该会话发出的同一 messageId）；不凭请求体自报 delivered，任务保持原状态，请先轮询 /api/inbound/poll 或核对原平台",
                    "task": { "id": task_id, "state": task_state }
                }))).into_response();
            }
            let mut eng = st.svc.p2.lock().unwrap();
            let _ = eng.expire_stale_sending(platform, now, timeout_ms);
            match eng.confirm_delivery_with_evidence(platform, &task_id, &account, &message_id, now) {
                Ok(t) => Json(json!({"ok": true, "kind": "delivered", "evidence": "inbound-observation", "task": crate::inbound::sanitized_task(&t)})).into_response(),
                Err(d) => Json(json!({"ok": false, "code": d.code, "missing_reason": d.message})).into_response(),
            }
        }
        _ => {
            let detail = body.get("detail").and_then(|v| v.as_str()).unwrap_or("").chars().filter(|c| !c.is_control()).take(120).collect::<String>();
            let mut eng = st.svc.p2.lock().unwrap();
            // 已因超时落入 unknown 的任务：再次上报 unknown 视为幂等；不能把它改回别的状态。
            if let Some(t) = eng.task(platform, &task_id) {
                if t.state == "unknown" && kind == "unknown" {
                    return Json(json!({"ok": true, "kind": "unknown", "idempotent": true, "task": crate::inbound::sanitized_task(t)})).into_response();
                }
            }
            let outcome = if kind == "unknown" {
                crate::p2::SendOutcome::Unknown { detail: if detail.is_empty() { "timeout".into() } else { detail } }
            } else {
                crate::p2::SendOutcome::Failed { reason: if detail.is_empty() { "rejected".into() } else { detail } }
            };
            let prepared = crate::p2::PreparedReply { task_id: task_id.clone(), platform: platform.to_string(), account: account.clone(), conversation_id: task_conv.clone(), text: String::new(), signed: false };
            match eng.complete_send(platform, &task_id, &prepared, outcome, now) {
                Ok(t) => Json(json!({"ok": true, "kind": kind, "task": crate::inbound::sanitized_task(&t)})).into_response(),
                Err(d) => Json(json!({"ok": false, "code": d.code, "missing_reason": d.message})).into_response(),
            }
        }
    }
}

/// 投稿审核回读：{platform}。只认入站采集到的平台审核观察（任务 ID + 标题一致），经 service.creation_advance 推进；
/// **绝不把 published 置 true**（本接口不写 published 字段）。
async fn creation_review_readback(State(st): State<AppState>, headers: HeaderMap, axum::extract::Path(id): axum::extract::Path<String>, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    if let Some(r) = inbound_mode_gate() { return r; }
    let platform = match platform_arg(&body) { Ok(p) => p, Err(r) => return r };
    let m = crate::inbound::mode();
    // 审核回读也走同一闸门：平台未启用/暂停、人工接管、账号未确认或变化都拒绝推进（不让旧账号的观察推进新账号的任务）。
    let account = match inbound_gate(&st, platform, None, "before-review-readback") {
        Ok(a) => a,
        Err((status, v)) => return (status, Json(v)).into_response(),
    };
    // 真实入口：先经桌面端只读脚本采集创作中心稿件列表，把观察记入运行时；合成模式直接用已轮询到的观察。
    let obs = if m == crate::inbound::Mode::Real {
        let script = match crate::inbound::build_review_script(platform) { Ok(s) => s, Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({"ok":false,"code":"review-script-invalid","error":e}))).into_response() };
        let res = match crate::desktop::call_desktop(&st.svc.client, &st.svc.link, "eval", json!({"platform": platform, "script": script})).await {
            Ok(v) => v,
            Err((code, msg)) => return (StatusCode::BAD_GATEWAY, Json(json!({"ok":false,"code":code,"missing_reason":msg}))).into_response(),
        };
        let parsed = crate::adapters::parse_eval_result(res.get("result").and_then(|x| x.as_str()).unwrap_or(""));
        let p = match crate::inbound::parse_collect_result(&parsed) { Ok(p) => p, Err(e) => return (StatusCode::BAD_GATEWAY, Json(json!({"ok":false,"code":"inbound-collect-failed","missing_reason":e}))).into_response() };
        let now = chrono::Utc::now().timestamp_millis();
        let norm = crate::inbound::normalize(platform, &account, &p.records, p.malformed, now, "real-page-dom");
        // A real readback must match this page load. Never reuse an earlier observation.
        let work = body.get("workId").and_then(Value::as_str).unwrap_or("").trim();
        let key = if work.is_empty() { id.as_str() } else { work };
        let mut matches = norm.reviews.into_iter().filter(|r| r.platform == platform && r.account == account && r.task_id == key);
        let first = matches.next();
        if matches.next().is_some() { None } else { first }
    } else {
        st.inbound.runtime.lock().unwrap().review(platform, &account, &id).cloned()
    };
    // 采集后账号复查：若在采集/读回期间账号变化，本轮观察不用于推进。
    if let Err((status, v)) = inbound_gate(&st, platform, Some(&account), "after-review-readback") {
        return (status, Json(v)).into_response();
    }
    let Some(obs) = obs else {
        return (StatusCode::CONFLICT, Json(json!({"ok":false,"code":"review-observation-missing","missing_reason":"还没有采集到该任务的平台审核状态（须为当前已确认账号）；请先 /api/inbound/poll（合成源需已注入 review 记录），不凭调用方自报推进"}))).into_response();
    };
    if obs.account != account {
        return (StatusCode::CONFLICT, Json(json!({"ok":false,"code":"review-account-mismatch","missing_reason":"审核观察属于另一个账号，不能用来推进当前账号的任务"}))).into_response();
    }
    // 与 UC 记录核对：任务存在、同平台、平台给出的标题与任务标题一致（标题不一致 = 未证实，不推进）。
    let all = st.svc.creation_list(Some(platform));
    let Some(task) = all["items"].as_array().and_then(|a| a.iter().find(|t| t["id"] == id.as_str())).cloned() else {
        return (StatusCode::NOT_FOUND, Json(json!({"ok":false,"code":"task-unknown","error":"投稿任务不存在"}))).into_response();
    };
    let title = task["title"].as_str().unwrap_or("").trim().to_string();
    if obs.title.is_empty() || obs.title != title {
        return (StatusCode::CONFLICT, Json(json!({"ok":false,"code":"review-title-mismatch","missing_reason":"平台审核观察的标题与 UC 任务不一致（或平台未给出标题），未核实前不推进阶段","observedStatus": obs.status}))).into_response();
    }
    let binding = (m == crate::inbound::Mode::Real && obs.task_id != id)
        .then(|| crate::service::stable_hash(&json!([platform,account,obs.task_id]).to_string()));
    if task["reviewBinding"].as_str().is_some_and(|key| Some(key)!=binding.as_deref()) {
        return (StatusCode::CONFLICT,Json(json!({"ok":false,"code":"review-binding-mismatch","missing_reason":"已绑定的作品与当前账号或作品 ID 不一致"}))).into_response();
    }
    let cur = task["stage"].as_str().unwrap_or("").to_string();
    if cur == obs.status {
        let mut after = task.clone();
        after["updatedAt"] = task["updatedAt"].clone();
        return Json(json!({"ok": true, "task": after, "advanced": false, "alreadyAt": obs.status, "verification": "unverified", "source": obs.source, "note": "平台回读状态与 UC 记录一致；published 仍由平台回读事实决定，本接口不置 true"})).into_response();
    }
    let note: Option<String> = match obs.status.as_str() {
        "reviewing" => Some("平台审核中（来自页面回读，未真人核对）".into()),
        "approved" => Some("平台回读为通过（未真人核对）；published 不由回读自动置 true".into()),
        "returned" | "rejected" => Some(format!("平台回读：{}", obs.reason.clone().unwrap_or_else(|| "未说明原因".into()))),
        "submitted" => Some("平台回读：已提交待审核".into()),
        _ => None,
    };
    let to = obs.status.as_str();
    let res = if let Some(key) = binding {
        let _lock = st.svc.cfg_lock.lock().unwrap();
        crate::creation::apply_review(&st.svc.data_root,platform,&id,to,note.as_deref(),chrono::Utc::now().timestamp_millis(),Some(&key))
    } else { st.svc.creation_advance(platform, &id, to, note.as_deref()) };
    match res {
        Ok(v) => Json(json!({
            "ok": true, "advanced": true, "from": cur, "to": to, "task": v["task"],
            "verification": "unverified", "source": obs.source, "observedAtMs": obs.observed_at_ms,
            "note": "阶段推进仅依据平台页面回读观察（未真人核对）；published 不会被本接口置 true；结果有疑问请以原平台为准"
        })).into_response(),
        Err(e) => creation_err(e),
    }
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
fn valid_local_video_path(raw: &str) -> Result<std::path::PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 1024 || trimmed.chars().any(char::is_control) {
        return Err("videoPath 不合法".into());
    }
    if trimmed.starts_with("\\\\") || trimmed.starts_with("//") {
        return Err("不支持网络共享 / UNC 视频路径".into());
    }
    let p = std::path::Path::new(trimmed);
    if !p.is_absolute() {
        return Err("videoPath 必须是本机绝对路径".into());
    }
    if p.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return Err("videoPath 不能包含 ..".into());
    }
    let canon = std::fs::canonicalize(p).map_err(|_| "视频文件不存在或无法解析".to_string())?;
    let canon_str = canon.to_string_lossy();
    if canon_str.starts_with("\\\\?\\UNC\\") {
        return Err("不支持网络共享 / UNC 视频路径".into());
    }
    if !canon.is_file() {
        return Err("videoPath 不是有效文件".into());
    }
    Ok(canon)
}

async fn p3_local_register(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let platform = body.get("platform").and_then(|v| v.as_str()).unwrap_or("bili").to_string();
    let id = body.get("contentId").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let video = body.get("videoPath").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if id.is_empty() || video.is_empty() { return (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "code": "bad-args", "error": "需要 contentId 与 videoPath"}))).into_response(); }
    let vp = match valid_local_video_path(&video) {
        Ok(p) => p,
        Err(e) => {
            let code = if e.contains("不存在") { "video-unreadable" } else { "bad-path" };
            return (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "code": code, "error": e}))).into_response();
        }
    };
    let (dur, w, h) = match crate::p3::realvideo::probe(&vp) { Ok(x) => x, Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "code": "video-unreadable", "error": e}))).into_response() };
    // 字幕（可选）：videoPath 同名的 .srt
    let srt = vp.with_extension("srt");
    let subtitles = if srt.is_file() { crate::p3::realvideo::read_limited_text(&srt, crate::p3::realvideo::MAX_SUBTITLE_BYTES).map(|s| crate::p3::realvideo::parse_srt(&s)) } else { None };
    let trp = vp.with_extension("transcript.json");
    let transcript = crate::p3::realvideo::load_transcript(&trp);
    let m = crate::p3::Material { platform: platform.clone(), content_id: id.clone(), title: format!("本地测试视频（{dur:.1}s {w}x{h}）"), subtitles, frames: Vec::new(), transcript, restricted: false };
    let mut u = st.svc.p3.lock().unwrap();
    u.put_material(m);
    u.put_local_video(&platform, &id, vp);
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
    let registered_path = {
        let u = st.svc.p3.lock().unwrap();
        u.local_video(platform, id).map(|p| p.to_path_buf())
    };
    let Some(reg_vp) = registered_path else {
        return Json(json!({"ok": false, "code": "video-not-registered", "missing_reason": "该本地视频未先登记（请先调用 local/register）"})).into_response();
    };
    let vp = if video.is_empty() {
        reg_vp
    } else {
        match valid_local_video_path(video) {
            Ok(cand) if cand == reg_vp => cand,
            Ok(_) => return Json(json!({"ok": false, "code": "video-not-registered", "missing_reason": "videoPath 与已登记的本地视频路径不一致"})).into_response(),
            Err(e) => return Json(json!({"ok": false, "code": "bad-path", "missing_reason": e})).into_response(),
        }
    };
    let out_dir = st.svc.data_root.join("media").join("cache").join("p3-frames");
    let (hint, od) = (format!("{platform}-{id}"), out_dir.clone());
    let res = tauri_free_blocking(move || crate::p3::realvideo::extract_frame_png(&vp, at, &od, &hint)).await;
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

/// GET /api/asr/status?verify=1：检测本地语音转写独立可选组件状态。
async fn asr_status_get(
    State(st): State<AppState>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let verify = q.get("verify").map(|v| v == "1" || v == "true").unwrap_or(false);
    Json(st.svc.asr_status(verify).await).into_response()
}

/// POST /api/asr/install { modelUrl? }：启动独立可选组件后台一键安装。
async fn asr_install_post(
    State(st): State<AppState>,
    headers: HeaderMap,
    body: Option<Json<Value>>,
) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let custom_url = body
        .and_then(|Json(v)| v.get("modelUrl").and_then(Value::as_str).map(String::from));
    match st.svc.asr_install(custom_url) {
        Ok(v) => Json(v).into_response(),
        Err((code, msg)) => (StatusCode::CONFLICT, Json(json!({"ok": false, "code": code, "error": msg}))).into_response(),
    }
}

/// POST /api/asr/uninstall：卸载 UC 托管的独立语音转写组件。
async fn asr_uninstall_post(
    State(st): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    match st.svc.asr_uninstall() {
        Ok(v) => Json(v).into_response(),
        Err((code, msg)) => (StatusCode::CONFLICT, Json(json!({"ok": false, "code": code, "error": msg}))).into_response(),
    }
}

/// POST /api/clip/materialize { id }：将内存中的音视频片段一次性导出为短期临时文件（供本地多模态直接读取，立即清空内存）。
async fn clip_materialize(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !internal_ok(&headers, &st.svc.data_root) { return unauthorized(); }
    let Some(member) = headers.get("x-console-member").and_then(|v| v.to_str().ok()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
        return Json(json!({"ok": false, "code": "no-identity", "missing_reason": "缺少已认证成员（x-console-member）"})).into_response();
    };
    let id = body.get("id").and_then(Value::as_str).unwrap_or("");
    Json(st.svc.materialize_clip(&member, id)).into_response()
}
