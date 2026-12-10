use crate::settings::{check_op_allowed, load_config, path_to_op, save_config, switches_meta};
use axum::extract::{DefaultBodyLimit, Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use console_shared::douyin_cli::resolve_douyin_cli;
use console_shared::env::{constant_time_eq, read_internal_token};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::process::Command;
use tokio::sync::Mutex;

#[derive(Clone)]
pub struct DouyinState {
    pub data_dir: PathBuf,
    pub data_root: PathBuf,
    pub internal_token_env: String,
    pub cli_bin: Option<PathBuf>,
    pub started_at: i64,
    pub auth_complete_lock: Arc<Mutex<()>>,
}

impl DouyinState {
    pub fn new(data_dir: PathBuf, data_root: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&data_dir);
        let internal_token_env = std::env::var("CONSOLE_INTERNAL_TOKEN").unwrap_or_default();
        let cli_bin = resolve_douyin_cli(&data_root);
        Self {
            data_dir,
            data_root,
            internal_token_env,
            cli_bin,
            started_at: Utc::now().timestamp_millis(),
            auth_complete_lock: Arc::new(Mutex::new(())),
        }
    }

    fn verify_internal(&self, headers: &HeaderMap) -> Result<(), String> {
        let want = if !self.internal_token_env.is_empty() {
            self.internal_token_env.clone()
        } else {
            read_internal_token(&self.data_root)
        };
        if want.is_empty() {
            return Err("服务器上没有可用凭条，拒绝管理操作".into());
        }
        let got = headers
            .get("x-console-internal")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if got.is_empty() {
            return Err("缺 x-console-internal 凭条".into());
        }
        if constant_time_eq(got, &want) {
            Ok(())
        } else {
            Err("凭条不匹配".into())
        }
    }
}

pub fn build_router(state: DouyinState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/api/status", get(api_status))
        .route("/api/config", get(api_config_get).post(api_config_post))
        .route("/api/qr", get(api_qr))
        .route("/api/*rest", post(api_business).get(api_business))
        .layer(DefaultBodyLimit::max(5 * 1024 * 1024))
        .with_state(state)
}

async fn health(State(st): State<DouyinState>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "service": "douyin",
        "pid": std::process::id(),
        "dataRoot": st.data_dir.to_string_lossy(),
        "uptimeMs": Utc::now().timestamp_millis() - st.started_at,
        "cli": { "bin": st.cli_bin },
    }))
}

async fn api_status(State(st): State<DouyinState>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "service": "douyin",
        "cli": { "bin": st.cli_bin },
        "uptimeMs": Utc::now().timestamp_millis() - st.started_at,
        "config": load_config(&st.data_dir),
    }))
}

async fn api_config_get(State(st): State<DouyinState>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "config": load_config(&st.data_dir),
        "switches": switches_meta(),
    }))
}

/// Management action: requires valid `x-console-internal` token (403 otherwise).
async fn api_config_post(
    State(st): State<DouyinState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(reason) = st.verify_internal(&headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": format!("改配置需要内部凭条：{reason}") })),
        )
            .into_response();
    }
    let r = save_config(&st.data_dir, &body);
    let code = if r["ok"].as_bool() == Some(true) {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    (code, Json(r)).into_response()
}

async fn api_qr(State(st): State<DouyinState>) -> Response {
    let qr_path = st.data_dir.join("login-qr.png");
    match std::fs::read(&qr_path) {
        Ok(bytes) => (StatusCode::OK, [("content-type", "image/png")], bytes).into_response(),
        Err(_) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "当前没有可用的登录二维码，请先调用 auth_login_begin" })),
        )
            .into_response(),
    }
}

/// 跑抖音 CLI，带回超时、代理清理与配置隔离。
///
/// ⚠️⚠️ 2026-12-06 重写（复审发现，阻断 B11）。原来只有一行
///    `Command::new(&st.cli_bin).args(args).output()`，缺三样东西，
///    而这三样**都不会报错、只会让结果变得不可信**：
///
///    ① **没清理代理**。本机 `HTTP_PROXY`/`HTTPS_PROXY` 一开（老大的机器就开着），
///       CLI 走代理去连抖音，要么超时要么被拦。旧 Node 专门删这几个变量
///       （`cli.mjs:37-40`），只在显式设 `DOUYIN_CLI_KEEP_PROXY=1` 时才保留。
///       ⇒ 不删的后果是"时好时坏"，最难排查。
///
///    ② **没设 config 隔离**。旧 Node 把 `DOUYIN_OPEN_CLI_CONFIG_DIR` 指到
///       `<数据目录>/config`（`cli.mjs:42-46`），这样测试实例与生产实例各用各的登录态。
///       不设 ⇒ 两个实例共用同一份真实账号配置，**测试会动到生产的登录**。
///
///    ③ **没有超时**。CLI 卡住时这里会一直挂着，占死一个 worker；
///       旧 Node 给了 45 秒（`execRaw` 的 `timeoutMs = 45000`）。
async fn run_cli(st: &DouyinState, args: &[String], timeout_ms: u64) -> Value {
    let cfg_dir = st.data_dir.join("config");
    let _ = std::fs::create_dir_all(&cfg_dir);

    let Some(cli_bin) = &st.cli_bin else {
        return json!({
            "ok": false,
            "code": "cli-spawn-failed",
            "error": "找不到抖音 CLI，请检查「快速开始」中的路径。",
        });
    };
    let mut cmd = Command::new(cli_bin);
    cmd.args(args);
    // ② 配置隔离
    cmd.env("DOUYIN_OPEN_CLI_CONFIG_DIR", &cfg_dir);
    // ① 代理清理（除非显式要求保留）
    let keep_proxy = std::env::var("DOUYIN_CLI_KEEP_PROXY")
        .map(|v| v.trim() == "1")
        .unwrap_or(false);
    if !keep_proxy {
        for k in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            cmd.env_remove(k);
        }
        // `NO_PROXY` 也一并设上：有些 CLI 认 NO_PROXY 而不认"没设代理"
        cmd.env("NO_PROXY", "*");
    }

    // ③ 超时（按操作分级：上传/发布给 180 秒，其余 45 秒以下）
    let output =
        tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), cmd.output()).await;

    match output {
        Ok(Ok(out)) => {
            let stdout = String::from_utf8_lossy(&out.stdout).to_string();
            let stderr = String::from_utf8_lossy(&out.stderr).to_string();
            let parsed = serde_json::from_str::<Value>(stdout.trim()).ok();
            json!({
                "ok": out.status.success(),
                "exitCode": out.status.code(),
                "data": parsed,
                "stdout": if parsed.is_none() { Some(stdout) } else { None },
                "stderr": if stderr.is_empty() { None } else { Some(stderr) },
            })
        }
        Ok(Err(e)) => json!({ "ok": false, "code": "cli-spawn-failed", "error": e.to_string() }),
        // ⚠️ 超时**如实报**，不要伪装成成功或空结果 ——
        //    "超时了但看起来没数据"会被当成"账号没内容"。
        Err(_) => json!({
            "ok": false,
            "code": "cli-timeout",
            "error": format!("抖音 CLI 超过 {timeout_ms}ms 没返回，已放弃（可能是登录态失效或网络卡住）"),
        }),
    }
}

async fn api_business(
    State(st): State<DouyinState>,
    AxumPath(rest): AxumPath<String>,
    body: Option<Json<Value>>,
) -> Response {
    let Some(op) = path_to_op(&rest) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("未知路由：/api/{rest}") })),
        )
            .into_response();
    };
    if let Err((sw, reason)) = check_op_allowed(&st.data_dir, op) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "code": "switch-disabled",
                "switch": sw,
                "error": reason,
            })),
        )
            .into_response();
    }
    let b = body.map(|j| j.0).unwrap_or_else(|| json!({}));

    // ⚠️⚠️ 2026-12-06 重写（复审发现，阻断 B12）：
    //    原来除 6 个白名单外，**一律 `rest.split('/')` 当参数、请求体整个丢掉**。
    //    后果：`search_all {keyword:"猫"}` 会变成 `console 19396 search_all` 这样一个
    //    CLI 根本不认识的命令 —— 报错还算好，有些会静默返回空。
    //    参数映射照抄旧 Node `server.mjs` 的 switch（31 个 op，一个不多一个不少）。
    let (cli_args, timeout_ms) = build_cli_args(op, &b);

    if op == "avatar_call" {
        let raw_args: Vec<String> = b
            .get("args")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default();
        if raw_args.is_empty() || (raw_args[0] != "avatar" && raw_args[0] != "high-code-avatar") {
            return Json(json!({
                "ok": false,
                "code": "bad-args",
                "error": "avatar_call 的 args 必须以 avatar 或 high-code-avatar 开头"
            }))
            .into_response();
        }
        return Json(run_cli(&st, &raw_args, timeout_ms).await).into_response();
    }

    if op == "auth_login_complete" {
        let _guard = st.auth_complete_lock.lock().await;
        let args = vec!["auth".into(), "login".into(), "--complete".into()];
        return Json(run_cli(&st, &args, 45_000).await).into_response();
    }

    Json(run_cli(&st, &cli_args, timeout_ms).await).into_response()
}

/// 把 `(op, body)` 翻成 CLI 参数。
///
/// 正本＝旧 Node `backend/douyin/server.mjs` 的 switch。每组都注明对应的 CLI 子命令，
/// 别凭感觉加参数：CLI 对不认识的 flag 是**直接报错**的，而报错文案不会说"你多传了一个"。
///
/// 返回 `(参数, 超时毫秒)`。超时按操作分级：读写都是 45 秒，
/// 上传/发布 180 秒（要传大文件），其余更快超时的单独标。
pub fn build_cli_args(op: &str, body: &Value) -> (Vec<String>, u64) {
    // `appendFlags`：键存在且非空就追加 `--flag 值`；布尔真值只追加 `--flag`
    let push_flags = |args: &mut Vec<String>, spec: &[(&str, &str)]| {
        for (key, flag) in spec {
            let Some(v) = body.get(*key) else { continue };
            if v.is_null() {
                continue;
            }
            match v {
                Value::Bool(true) => args.push((*flag).to_string()),
                Value::Bool(false) => {}
                Value::String(s) if s.is_empty() => {}
                Value::String(s) => {
                    args.push((*flag).to_string());
                    args.push(s.clone());
                }
                Value::Number(n) => {
                    args.push((*flag).to_string());
                    args.push(n.to_string());
                }
                _ => {}
            }
        }
    };

    match op {
        // ── 登录态 ──
        "auth_status" => (vec!["auth".into(), "status".into()], 45_000),
        "auth_login_begin" => {
            let mut a = vec!["auth".to_string(), "login".to_string(), "--begin".to_string()];
            if body.get("force").and_then(|v| v.as_bool()).unwrap_or(false) {
                a.push("--force".into());
            }
            (a, 45_000)
        }
        "auth_login_complete" => (vec!["auth".into(), "login".into(), "--complete".into()], 45_000),
        "auth_logout" => (vec!["auth".into(), "logout".into()], 30_000),

        // ── 搜索 ──
        "search_all" | "search_video" | "search_image_text" | "search_users" => {
            let sub = match op {
                "search_all" => "all",
                "search_video" => "video",
                "search_image_text" => "image-text",
                _ => "users",
            };
            let mut a = vec!["search".to_string(), sub.to_string()];
            push_flags(
                &mut a,
                &[
                    ("keyword", "--keyword"),
                    ("count", "--count"),
                    ("offset", "--offset"),
                    ("sortType", "--sort-type"),
                    ("publishTime", "--publish-time"),
                    ("searchId", "--search-id"),
                ],
            );
            (a, 45_000)
        }

        // ── 作品（读）──
        "video_list" => {
            let mut a = vec!["video".to_string(), "list".to_string()];
            push_flags(&mut a, &[("count", "--count"), ("cursor", "--cursor")]);
            (a, 45_000)
        }
        "video_get" => {
            let mut a = vec!["video".to_string(), "get".to_string()];
            push_flags(&mut a, &[("videoId", "--video-id"), ("itemId", "--video-id")]);
            (a, 45_000)
        }
        "video_text" => {
            let mut a = vec!["video".to_string(), "text".to_string()];
            push_flags(&mut a, &[("videoId", "--video-id"), ("itemId", "--video-id")]);
            (a, 45_000)
        }

        // ── 作品（写）：超时给足，上传大文件 45 秒根本不够 ──
        "video_upload" => {
            let mut a = vec!["video".to_string(), "upload".to_string()];
            push_flags(&mut a, &[("file", "--file"), ("dryRun", "--dry-run"), ("yes", "--yes")]);
            (a, 180_000)
        }
        "video_upload_image" => {
            let mut a = vec!["video".to_string(), "upload-image".to_string()];
            push_flags(&mut a, &[("file", "--file"), ("dryRun", "--dry-run"), ("yes", "--yes")]);
            (a, 90_000)
        }
        "video_publish" => {
            let mut a = vec!["video".to_string(), "publish".to_string()];
            push_flags(
                &mut a,
                &[
                    ("file", "--file"),
                    ("videoId", "--video-id"),
                    ("text", "--text"),
                    ("title", "--title"),
                    ("coverImageId", "--cover-image-id"),
                    ("dryRun", "--dry-run"),
                    ("yes", "--yes"),
                ],
            );
            (a, 180_000)
        }

        // ── 评论 ──
        "comment_list" => {
            let mut a = vec!["comment".to_string(), "list".to_string()];
            push_flags(
                &mut a,
                &[
                    ("videoId", "--video-id"),
                    ("itemId", "--video-id"),
                    ("pageSize", "--page-size"),
                    ("count", "--page-size"),
                    ("pageToken", "--page-token"),
                    ("cursor", "--page-token"),
                ],
            );
            (a, 45_000)
        }
        "comment_reply_list" => {
            let mut a = vec!["comment".to_string(), "reply-list".to_string()];
            push_flags(
                &mut a,
                &[
                    ("videoId", "--video-id"),
                    ("itemId", "--video-id"),
                    ("commentId", "--comment-id"),
                    ("pageSize", "--page-size"),
                    ("count", "--page-size"),
                    ("pageToken", "--page-token"),
                    ("cursor", "--page-token"),
                ],
            );
            (a, 45_000)
        }
        "comment_create" => {
            let mut a = vec!["comment".to_string(), "create".to_string()];
            push_flags(
                &mut a,
                &[
                    ("itemId", "--item-id"),
                    ("content", "--content"),
                    ("dryRun", "--dry-run"),
                    ("yes", "--yes"),
                ],
            );
            (a, 45_000)
        }
        "comment_reply" => {
            let mut a = vec!["comment".to_string(), "reply".to_string()];
            push_flags(
                &mut a,
                &[
                    ("itemId", "--item-id"),
                    ("commentId", "--comment-id"),
                    ("content", "--content"),
                    ("dryRun", "--dry-run"),
                    ("yes", "--yes"),
                ],
            );
            (a, 45_000)
        }

        // ── 用户 ──
        "user_profile" => (vec!["user".into(), "profile".into()], 45_000),
        "user_follower_count" => (vec!["user".into(), "follower-count".into()], 45_000),
        "user_likes" | "user_favorites" | "user_following" | "user_mutuals" => {
            let sub = op.trim_start_matches("user_").to_string();
            let mut a = vec!["user".to_string(), sub];
            push_flags(&mut a, &[("count", "--count"), ("cursor", "--cursor")]);
            (a, 45_000)
        }

        // ── 历史 ──
        "history_video" | "history_live" | "history_comment" | "history_search" => {
            let sub = op.trim_start_matches("history_").to_string();
            let mut a = vec!["history".to_string(), sub];
            push_flags(
                &mut a,
                &[
                    ("count", "--count"),
                    ("cursor", "--cursor"),
                    ("startTime", "--start-time"),
                    ("endTime", "--end-time"),
                ],
            );
            (a, 45_000)
        }

        // ── CLI 自检 ──
        "cli_version" => (vec!["--version".into()], 30_000),
        "cli_check_update" => (vec!["self".into(), "update".into(), "--check".into()], 45_000),

        // 兜底：认不出来的 op 原样传（会有明确报错），但**不传请求体** ——
        // 瞎拼参数只会让 CLI 报一个跟原因无关的错。
        _ => (rest_to_args(op), 45_000),
    }
}

/// 兜底：把下划线路径翻成子命令（`foo_bar/baz` → `foo-bar baz`）
fn rest_to_args(rest: &str) -> Vec<String> {
    rest.split('/')
        .map(|s| s.replace('_', "-"))
        .collect()
}
