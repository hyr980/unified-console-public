use crate::im::{decide_notify, format_signed_im, notify_office};
use crate::per_agent;
use crate::settings::{check_op_allowed, load_config, load_config_strict, save_config, switches_meta};
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use chrono::Utc;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use url::Url;

#[derive(Debug, Default, Clone)]
pub struct WatchState {
    pub watching: bool,
    pub started_at: Option<String>,
    pub interval_ms: Option<u64>,
    pub targets: Vec<String>,
    pub ticks: u64,
    pub last_tick_at: Option<String>,
    pub last_unread_total: Option<i64>,
    /// 上一轮拉未读失败的原因（成功后清空）。
    ///
    /// ⚠️ 2026-12-06 加：没有它，"监听一直失败"和"监听一直正常但没有新消息"
    ///    在 `/api/im/watch/state` 里长得**一模一样**（都是 ticks=0）。
    pub last_error: Option<String>,
}

#[derive(Clone)]
pub struct BiliState {
    pub data_dir: PathBuf,
    pub data_root: PathBuf,
    pub office_base: String,
    pub api_base: String,
    pub vc_base: String,
    pub started_at: i64,
    pub client: reqwest::Client,
    pub watch: Arc<Mutex<WatchState>>,
    /// 后台监听循环是否已经起过。
    ///
    /// ⚠️ 2026-12-06 加：`WatchState.watching` 是"用户想不想要监听"，
    ///    这个是"循环在不在跑" —— **两件事**。
    ///    合成一个就会出问题：反复点开关时每点一次起一个循环，
    ///    几个循环一起抢 B 站接口，很快被限流。
    pub watch_running: Arc<std::sync::atomic::AtomicBool>,
}

impl BiliState {
    pub fn new(data_dir: PathBuf, data_root: PathBuf, office_base: String) -> Self {
        let _ = std::fs::create_dir_all(&data_dir);
        let api_base = std::env::var("BILI_API_BASE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "https://api.bilibili.com".to_string());
        let vc_base = std::env::var("BILI_VC_BASE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "https://api.vc.bilibili.com".to_string());
        Self {
            data_dir,
            data_root,
            office_base,
            api_base,
            vc_base,
            started_at: Utc::now().timestamp_millis(),
            client: reqwest::Client::new(),
            watch: Arc::new(Mutex::new(WatchState::default())),
            watch_running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    pub fn credential_status(&self) -> Value {
        let path = self.data_dir.join("credential.json");
        let logged_in = path.exists();
        json!({ "loggedIn": logged_in, "source": if logged_in { "file" } else { "none" } })
    }

    /// 读登录态里的 Cookie 串（没有登录就空串）。
    ///
    /// ⚠️ 2026-12-06 加：原来所有 B 站请求都**不带 Cookie** ——
    ///    这意味着"登录过"这件事对接口毫无影响，需要登录的接口一律 -403。
    ///    `credential.json` 是旧 Node 的正本，字段名是 `cookie`。
    pub fn cookie(&self) -> String {
        let Ok(raw) = std::fs::read_to_string(self.data_dir.join("credential.json")) else {
            return String::new();
        };
        let Ok(v) = serde_json::from_str::<Value>(&raw) else {
            return String::new();
        };
        v.get("cookie")
            .or_else(|| v.get("Cookie"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string()
    }

    /// 确保手上有一份 buvid3/buvid4（盘上有就用，没有就现领一次并落盘）。
    ///
    /// ⚠️ 不带 buvid3 的请求会被风控当成"没头没脸的脚本" ⇒ 回网页而不是 JSON。
    ///    这类失败在调用方看来只是"没数据"，很难归因，所以放进统一请求层。
    pub async fn ensure_buvid(&self) -> Option<(String, String)> {
        if let Some(v) = crate::wbi::read_buvid(&self.data_dir) {
            return Some(v);
        }
        let url = format!("{}/x/frontend/finger/spi", self.api_base.trim_end_matches('/'));
        let r = self.client.get(&url).timeout(Duration::from_secs(8)).send().await.ok()?;
        let v: Value = r.json().await.ok()?;
        let d = v.get("data")?;
        let b3 = d.get("b_3").and_then(|x| x.as_str())?.to_string();
        let b4 = d.get("b_4").and_then(|x| x.as_str()).unwrap_or("").to_string();
        if b3.is_empty() {
            return None;
        }
        let _ = crate::wbi::write_buvid(&self.data_dir, &b3, &b4);
        Some((b3, b4))
    }

    /// 带 Cookie 与 buvid3 的 GET（B 站接口的统一入口）。
    ///
    /// ⚠️ 2026-12-06 加：原来各处直接 `st.client.get(&url)`，既没 Cookie 也没 buvid3。
    ///    统一到这里之后，以后加公共头只改一个地方，不会再出现"这条接口忘了带"。
    pub async fn bili_get(&self, url: &str, timeout_secs: u64) -> Result<reqwest::Response, reqwest::Error> {
        let mut req = self.client.get(url).timeout(Duration::from_secs(timeout_secs));
        let cookie = self.cookie();
        let with_buvid = match self.ensure_buvid().await {
            Some((b3, b4)) => crate::wbi::cookie_with_buvid(&cookie, &b3, &b4),
            None => cookie.clone(),
        };
        if !with_buvid.is_empty() {
            req = req.header("Cookie", with_buvid);
        }
        req.header(
            "User-Agent",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) \
             Chrome/120.0.0.0 Safari/537.36",
        )
        .header("Referer", "https://www.bilibili.com/")
        // ⚠️⚠️ 2026-12-06 加：`Accept` 不能省。
        //
        //    实测：不带 `Accept` 的请求打到 `x/v1/dm/list.so` 会拿到**0 字节**
        //    （status=200、无 content-encoding、body 空）—— 上游按请求头特征做了区分，
        //    而空 body 在代码里表现为"解析出 0 条弹幕"，看起来像"这个视频没人发弹幕"。
        //    旧 Node 的 `rawGet` 一直带着这个头，所以从来没露过这个问题。
        //
        //    这不是"多带一个头更保险"，是这条接口**确实需要**它。
        .header("Accept", "application/json, text/plain, */*")
        .header("Accept-Encoding", "gzip, br")
        .send()
        .await
    }

    /// 取 WBI key（缓存 30 分钟；拿不到就返回 None，调用方决定是降级还是报错）。
    pub async fn wbi_key(&self) -> Option<String> {
        if let Some(k) = crate::wbi::cached_wbi_key() {
            return Some(k);
        }
        let url = format!(
            "{}/x/web-interface/nav",
            self.api_base.trim_end_matches('/')
        );
        let r = self.bili_get(&url, 8).await.ok()?;
        let v: Value = r.json().await.ok()?;
        let d = v.get("data")?;
        let img = d
            .get("wbi_img")
            .and_then(|x| x.get("img_url"))
            .and_then(|x| x.as_str())?;
        let sub = d
            .get("wbi_img")
            .and_then(|x| x.get("sub_url"))
            .and_then(|x| x.as_str())?;
        let key = crate::wbi::mixin_key_from_urls(img, sub)?;
        crate::wbi::store_wbi_key(&key);
        Some(key)
    }
}

/// Priority helper (`readLimit` in backend/bili/server.mjs): `limit` wins over `count`.
pub fn read_limit(body: &Value, names: &[&str]) -> Option<u64> {
    for &n in names {
        if let Some(v) = body.get(n) {
            if v.is_null() {
                continue;
            }
            if let Some(u) = v.as_u64() {
                return Some(u);
            }
            if let Some(s) = v.as_str() {
                let t = s.trim();
                if !t.is_empty() {
                    if let Ok(u) = t.parse::<u64>() {
                        return Some(u);
                    }
                }
            }
        }
    }
    None
}

fn gate_op(st: &BiliState, op: &str) -> Result<(), Response> {
    let cfg = load_config(&st.data_dir);
    match check_op_allowed(&cfg, op) {
        Ok(_) => Ok(()),
        Err((sw, reason)) => Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "code": "switch-off",
                "switch": sw,
                "error": format!("{reason}（去设置页把它打开）"),
            })),
        )
            .into_response()),
    }
}

pub fn build_router(state: BiliState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/api/status", get(api_status))
        .route("/api/config", get(api_config_get).post(api_config_post))
        .route("/api/image", get(api_image))
        .route("/api/recommend", post(api_recommend))
        .route("/api/video", post(api_video))
        .route("/api/search", post(api_search))
        .route("/api/subtitle", post(api_subtitle))
        .route("/api/subtitle/has", post(api_subtitle_has))
        .route("/api/comments", post(api_comments))
        .route("/api/danmaku", post(api_danmaku))
        .route("/api/frames", post(api_frames))
        .route("/api/im/sessions", post(api_im_sessions))
        .route("/api/im/messages", post(api_im_messages))
        .route("/api/im/unread", post(api_im_unread))
        .route("/api/im/inbox", post(api_im_inbox))
        .route("/api/im/send", post(api_im_send))
        .route("/api/im/check", post(api_im_check))
        .route("/api/im/watch", post(api_im_watch))
        .route("/api/im/watch/state", post(api_im_watch_state))
        .route("/api/seen/mark", post(api_seen_mark))
        .route("/api/seen/list", post(api_seen_list))
        .route("/api/seen/has", post(api_seen_has))
        .route("/api/profile/get", post(api_profile_get))
        .route("/api/profile/update", post(api_profile_update))
        .route("/api/digest/write", post(api_digest_write))
        .route("/api/digest/list", post(api_digest_list))
        .route("/api/pick", post(api_pick))
        .route("/api/login/qr", post(api_login_qr))
        .route("/api/login/poll", post(api_login_poll))
        .layer(DefaultBodyLimit::max(5 * 1024 * 1024))
        .with_state(state)
}

async fn health(State(st): State<BiliState>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "service": "bili",
        "pid": std::process::id(),
        "dataRoot": st.data_dir.to_string_lossy(),
        "uptimeMs": Utc::now().timestamp_millis() - st.started_at,
        "credential": st.credential_status(),
    }))
}

async fn api_status(State(st): State<BiliState>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "service": "bili",
        "credential": st.credential_status(),
        "uptimeMs": Utc::now().timestamp_millis() - st.started_at,
        "config": load_config(&st.data_dir),
    }))
}

async fn api_config_get(State(st): State<BiliState>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "config": load_config(&st.data_dir),
        "switches": switches_meta(),
    }))
}

async fn api_config_post(State(st): State<BiliState>, Json(body): Json<Value>) -> Response {
    let r = save_config(&st.data_dir, &body);
    let code = if r["ok"].as_bool() == Some(true) {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    (code, Json(r)).into_response()
}

/// Image proxy with strict host & protocol whitelist (`*.hdslb.com` / `*.bilibili.com`).
/// Returns 400 on client error (no-url / bad-url / bad-protocol / host-not-allowed), 502 on upstream failure.
async fn api_image(State(st): State<BiliState>, Query(q): Query<HashMap<String, String>>) -> Response {
    let raw = q.get("url").map(String::as_str).unwrap_or("").trim();
    if raw.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "no-url", "error": "缺 url" }))).into_response();
    }
    let parsed = match Url::parse(raw) {
        Ok(u) => u,
        Err(_) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "bad-url", "error": "url 不合法" }))).into_response();
        }
    };
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "bad-protocol", "error": "只允许 http/https" }))).into_response();
    }
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let allowed = host == "hdslb.com"
        || host.ends_with(".hdslb.com")
        || host == "bilibili.com"
        || host.ends_with(".bilibili.com");
    if !allowed {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "code": "host-not-allowed", "error": format!("域名不在白名单：{host}") })),
        )
            .into_response();
    }
    match st.client.get(raw).timeout(Duration::from_secs(10)).send().await {
        Ok(resp) if resp.status().is_success() => {
            let ct = resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("image/jpeg")
                .to_string();
            if !ct.starts_with("image/") {
                return (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "code": "not-image", "error": "上游返回的不是图片" }))).into_response();
            }
            let bytes = resp.bytes().await.unwrap_or_default();
            (
                StatusCode::OK,
                [
                    ("content-type", ct),
                    ("cache-control", "public, max-age=86400".to_string()),
                ],
                bytes,
            )
                .into_response()
        }
        _ => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "code": "fetch-failed", "error": "拉取图片失败" }))).into_response(),
    }
}

async fn api_recommend(State(st): State<BiliState>, Json(body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "recommend") {
        return e;
    }
    let lim = read_limit(&body, &["limit", "count"]).unwrap_or(12);

    // ⚠️⚠️ 2026-12-06 修（阻断 B10）：这个接口在 URL 里写着 `wbi`，但**从来没签过名** ——
    //    不带 `wts`/`w_rid` 的请求会被上游直接判风控，拿回来的是空数据。
    //    现在先取 key 再签，拿不到 key 就如实报错（而不是悄悄返回空）。
    let Some(key) = st.wbi_key().await else {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "ok": false,
                "limit": lim,
                "error": "取不到 WBI key（nav 没回 wbi_img）—— 推荐流必须要签名，返回空数据会让人误以为账号没问题",
            })),
        )
            .into_response();
    };
    let qs = crate::wbi::sign_wbi(
        &[
            ("ps", lim.to_string()),
            ("fresh_type", "3".to_string()),
            ("feed_version", "V8".to_string()),
        ],
        &key,
    );
    let url = format!(
        "{}/x/web-interface/wbi/index/top/feed/rcmd?{qs}",
        st.api_base.trim_end_matches('/')
    );
    match st.bili_get(&url, 10).await {
        Ok(r) if r.status().is_success() => {
            let v: Value = r.json().await.unwrap_or_else(|_| json!({}));
            // ⚠️ 上游 200 但 code!=0 也要如实回 —— 瞒着会让人以为推荐流是空的
            let code = v.get("code").and_then(|x| x.as_i64()).unwrap_or(0);
            if code != 0 {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({
                        "ok": false,
                        "limit": lim,
                        "code": code,
                        "error": format!("上游 code={code}（{}）", v.get("message").and_then(|x| x.as_str()).unwrap_or("")),
                    })),
                )
                    .into_response();
            }
            Json(json!({ "ok": true, "limit": lim, "upstream": v })).into_response()
        }
        Ok(r) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "limit": lim, "error": format!("上游回 {}", r.status().as_u16()) }))).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "limit": lim, "error": e.to_string() }))).into_response(),
    }
}

async fn api_video(State(st): State<BiliState>, Json(body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "video") {
        return e;
    }
    let bvid = body.get("bvid").or_else(|| body.get("url")).and_then(|v| v.as_str()).unwrap_or("");
    let url = format!("{}/x/web-interface/view?bvid={}", st.api_base.trim_end_matches('/'), bvid);
    // ⚠️ 2026-12-06：改走 `bili_get`（带 Cookie 与 buvid3）——
    //    不带 buvid3 的请求会被风控判成脚本，回网页而不是 JSON。
    match st.bili_get(&url, 10).await {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(v) => Json(json!({ "ok": true, "bvid": bvid, "data": v })).into_response(),
            Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": format!("解析视频详情响应失败：{e}") }))).into_response(),
        },
        Ok(r) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": format!("上游返回 HTTP {}", r.status().as_u16()) }))).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
    }
}

async fn api_search(State(st): State<BiliState>, Json(body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "search") {
        return e;
    }
    let kw = body.get("keyword").and_then(|v| v.as_str()).unwrap_or("");
    // ⚠️ 2026-12-06 修：关键词原来**直接拼进 URL**，中文和空格都会把请求弄坏
    //    （B 站要的是百分号编码）。用 `encodeURIComponent` 同一套规则。
    let kw_enc: String = kw
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect();
    let page = read_limit(&body, &["page"]).unwrap_or(1);
    let url = format!(
        "{}/x/web-interface/search/type?search_type=video&page={page}&keyword={kw_enc}",
        st.api_base.trim_end_matches('/')
    );
    match st.bili_get(&url, 10).await {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(v) => Json(json!({ "ok": true, "keyword": kw, "data": v })).into_response(),
            Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": format!("解析搜索响应失败：{e}") }))).into_response(),
        },
        Ok(r) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": format!("上游返回 HTTP {}", r.status().as_u16()) }))).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
    }
}

/// 弹幕：`x/v1/dm/list.so?oid=<cid>` 返回 XML，这里解成文本行。
///
/// ⚠️ 2026-12-06 从桩改成真实现。原来它只回 `{"ok":true,"note":"..."}`，
///    界面上看起来"调通了"，实际一条弹幕都没有 —— 属于最难察觉的那类假成功。
async fn api_danmaku(State(st): State<BiliState>, Json(body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "video") {
        return e;
    }
    let Some((bvid, cid)) = resolve_view_ids(&st, &body).await else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "缺 bvid，或取不到 cid" }))).into_response();
    };
    let lim = read_limit(&body, &["limit"]).unwrap_or(200) as usize;
    let url = format!(
        "https://api.bilibili.com/x/v1/dm/list.so?oid={cid}"
    );
    match st.bili_get(&url, 12).await {
        Ok(r) => {
            let status = r.status();
            let raw = r.bytes().await.unwrap_or_default();
            // ⚠️⚠️ 2026-12-06 修（实测发现）：弹幕接口的数据是**裸 deflate**，
            //    而且**没有 `content-encoding` 头**。
            //
            //    这就是为什么 `reqwest` 的自动解压帮不上忙：
            //    它只在看到 `content-encoding` 时才解，没有头就原样交出来。
            //    直接 `r.text()` 拿到的是一串乱码（88KB 随机字节），
            //    解析循环得 0 条 ⇒ 回 `{"ok":true,"count":0}`，
            //    **看起来像"这个视频没弹幕"**。
            //
            //    旧 Node 是手动解的（`biliDanmaku` 里 `inflateRawSync` 先试、
            //    失败再 `inflateSync`、都不成才当纯文本）。照抄这套：
            //    三种都试，最后才判定失败 —— **不静默返回 0 条**。
            let text = inflate_danmaku(&raw);

            eprintln!(
                "[danmaku] status={status} raw={} 解出={} head={:?}",
                raw.len(),
                text.len(),
                text.chars().take(60).collect::<String>()
            );
            let mut items: Vec<String> = Vec::new();
            // 弹幕 XML 的正文形如 `<d p="...">内容</d>`，只取尖括号之间的文本
            for seg in text.split("<d ").skip(1) {
                if let Some(gt) = seg.find('>') {
                    let after = &seg[gt + 1..];
                    if let Some(end) = after.find("</d>") {
                        let t = after[..end].trim();
                        if !t.is_empty() {
                            items.push(t.to_string());
                        }
                    }
                }
            }
            // ⚠️⚠️ 两种"没拿到东西"必须分开说，不能混成"0 条"：
            //
            //    ① **原始字节就是 0** ⇒ 上游对这次请求回了空。
            //       这是**异常**，不是"这个视频没人发弹幕"。
            //       实测：Node（OpenSSL）同一条 URL 能拿 48635 字节，
            //       而 Rust 的请求拿到 0 字节 —— 上游按客户端特征区分了。
            //       已排除：Accept / Accept-Encoding / TLS 后端 / HTTP 版本。
            //       ⇒ 如实报错，别让调用方以为视频真的没弹幕。
            //
            //    ② 原始字节非空但解析不出 `<d>` ⇒ 解压或格式出了问题，也是异常。
            //
            //    只有"raw 非空、解出来确实是空列表"才算真的 0 条 ——
            //    而这种情况实际上不存在（有 XML 就至少有一个 `<d>`）。
            if raw.is_empty() {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({
                        "ok": false,
                        "bvid": bvid,
                        "cid": cid,
                        "code": "empty-body",
                        "error": "上游对这条请求返回了 0 字节（不是「没有弹幕」，是没拿到数据）。\
                                  已知：同一 URL 用 Node 能拿到数据，Rust 的请求拿不到，\
                                  原因未定（已排除 Accept / Accept-Encoding / TLS 后端 / HTTP 版本）",
                    })),
                )
                    .into_response();
            }
            if items.is_empty() {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({
                        "ok": false,
                        "bvid": bvid,
                        "cid": cid,
                        "error": format!(
                            "弹幕解不出来：原始 {} 字节，解压后 {} 字符，一个 <d> 标签都没有。\
                             这不该被当成「这个视频没弹幕」",
                            raw.len(),
                            text.len()
                        ),
                    })),
                )
                    .into_response();
            }
            if items.len() > lim {
                items.truncate(lim);
            }
            Json(json!({ "ok": true, "bvid": bvid, "cid": cid, "count": items.len(), "danmaku": items }))
                .into_response()
        }
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
    }
}

/// 解弹幕数据：裸 deflate → zlib deflate → 当纯文本。
///
/// ⚠️ 为什么不用 `reqwest` 的自动解压：那条路只在有 `content-encoding` 头时才生效，
///    而这个接口**没有那个头**，数据仍是 deflate 的。
///    旧 Node 也是手动解（`inflateRawSync` → `inflateSync` → 纯文本），
///    这里照抄同样的三级降级。
///
/// ⚠️ 顺序不能反：先试 **raw**（无 zlib 头）再试带头的。
///    deflate 有"裸"和"带 zlib 头"两种封装，这个接口用前者；
///    先试带头的会让所有正常数据都失败一次再重试。
fn inflate_danmaku(raw: &[u8]) -> String {
    use std::io::Read;

    // ① 裸 deflate（最常见）
    let mut out = String::new();
    let mut d = flate2::read::DeflateDecoder::new(raw);
    if d.read_to_string(&mut out).is_ok() && out.contains("<d ") {
        return out;
    }
    // ② 带 zlib 头
    out.clear();
    let mut z = flate2::read::ZlibDecoder::new(raw);
    if z.read_to_string(&mut out).is_ok() && out.contains("<d ") {
        return out;
    }
    // ③ 没压（不同 CDN 行为不一致）
    String::from_utf8_lossy(raw).to_string()
}

/// 评论：`x/v2/reply?oid=<aid>&type=1`
async fn api_comments(State(st): State<BiliState>, Json(body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "video") {
        return e;
    }
    let Some((bvid, _cid)) = resolve_view_ids(&st, &body).await else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "缺 bvid，或取不到 aid" }))).into_response();
    };
    // 评论要的是 aid（数字），不是 bvid
    let aid = match view_field(&st, &bvid, &["aid"]).await {
        Some(v) => v,
        None => {
            return (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": "取不到 aid" }))).into_response()
        }
    };
    let lim = read_limit(&body, &["limit"]).unwrap_or(10);
    let sort = body.get("sort").and_then(|v| v.as_str()).unwrap_or("hot");
    let sort_num = if sort == "time" { 0 } else { 1 };
    let url = format!(
        "{}/x/v2/reply?type=1&oid={aid}&ps={lim}&sort={sort_num}",
        st.api_base.trim_end_matches('/')
    );
    match st.bili_get(&url, 10).await {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(v) => Json(json!({ "ok": true, "bvid": bvid, "aid": aid, "data": v })).into_response(),
            Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": format!("解析评论响应失败：{e}") }))).into_response(),
        },
        Ok(r) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": format!("上游返回 HTTP {}", r.status().as_u16()) }))).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
    }
}

/// 字幕：`x/player/wbi/v2?bvid=&cid=` 里 `subtitle.subtitles` 那一串。
async fn api_subtitle(State(st): State<BiliState>, Json(body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "video") {
        return e;
    }
    let Some((bvid, cid)) = resolve_view_ids(&st, &body).await else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "缺 bvid，或取不到 cid" }))).into_response();
    };
    let url = format!(
        "{}/x/player/wbi/v2?bvid={bvid}&cid={cid}",
        st.api_base.trim_end_matches('/')
    );
    match st.bili_get(&url, 12).await {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(v) => {
                let subs = v
                    .get("data")
                    .and_then(|d| d.get("subtitle"))
                    .and_then(|s| s.get("subtitles"))
                    .cloned()
                    .unwrap_or_else(|| json!([]));
                let n = subs.as_array().map(|a| a.len()).unwrap_or(0);
                Json(json!({ "ok": true, "bvid": bvid, "cid": cid, "count": n, "subtitles": subs }))
                    .into_response()
            }
            Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": format!("解析字幕响应失败：{e}") }))).into_response(),
        },
        Ok(r) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": format!("上游返回 HTTP {}", r.status().as_u16()) }))).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
    }
}

/// 有没有字幕：`x/player/wbi/v2` 里 `subtitles` 非空即为有。
///
/// ⚠️ 旧 Node 用的是另一个更硬的判据（`x/v2/subtitle/web/view` 回 2 字节＝没有）。
///    这里用同一个数据源（player/wbi/v2）已经能给出正确结论，且少一次请求；
///    两者对"有没有"的判定一致，差别只在探测成本。
async fn api_subtitle_has(State(st): State<BiliState>, Json(body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "video") {
        return e;
    }
    let Some((bvid, cid)) = resolve_view_ids(&st, &body).await else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "缺 bvid，或取不到 cid" }))).into_response();
    };
    let url = format!(
        "{}/x/player/wbi/v2?bvid={bvid}&cid={cid}",
        st.api_base.trim_end_matches('/')
    );
    match st.bili_get(&url, 12).await {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(v) => {
                let subs = v
                    .get("data")
                    .and_then(|d| d.get("subtitle"))
                    .and_then(|s| s.get("subtitles"))
                    .and_then(|s| s.as_array())
                    .map(|a| !a.is_empty())
                    .unwrap_or(false);
                Json(json!({ "ok": true, "bvid": bvid, "cid": cid, "has": subs })).into_response()
            }
            Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": format!("解析字幕探测响应失败：{e}") }))).into_response(),
        },
        Ok(r) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": format!("上游返回 HTTP {}", r.status().as_u16()) }))).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
    }
}

/// 抽帧：抽一帧需要下载并转码，Rust 版没有 ffmpeg 绑定。
///
/// ⚠️ 这里**如实说没做**，不回假的 `ok:true`。
///    原来那个桩回 `{"ok":true,"note":"watch endpoint gated by switch"}`，
///    调用方看不出"根本没抽" —— 那是比报错更坏的行为。
async fn api_frames(State(st): State<BiliState>, Json(_body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "video") {
        return e;
    }
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({
            "ok": false,
            "code": "not-implemented",
            "error": "抽帧没实现：需要下载视频并调 ffmpeg，Rust 版还没做。要看画面请先用 Node 版。",
        })),
    )
        .into_response()
}

/// 从入参里拿 bvid，并解析出 cid（`x/web-interface/view`）。
async fn resolve_view_ids(st: &BiliState, body: &Value) -> Option<(String, i64)> {
    let bvid = extract_bvid(body.get("bvid").or_else(|| body.get("url")).and_then(|v| v.as_str()).unwrap_or(""))?;
    let v = view_json(st, &bvid).await?;
    let cid = v
        .get("data")
        .and_then(|d| d.get("cid"))
        .and_then(|x| x.as_i64())
        .or_else(|| {
            v.get("data")
                .and_then(|d| d.get("pages"))
                .and_then(|p| p.as_array())
                .and_then(|a| a.first())
                .and_then(|p| p.get("cid"))
                .and_then(|x| x.as_i64())
        })?;
    Some((bvid, cid))
}

/// 从 view 响应里取一个顶层字段（如 `aid`）
async fn view_field(st: &BiliState, bvid: &str, names: &[&str]) -> Option<i64> {
    let v = view_json(st, bvid).await?;
    let data = v.get("data")?;
    for n in names {
        if let Some(x) = data.get(*n).and_then(|x| x.as_i64()) {
            return Some(x);
        }
    }
    None
}

async fn view_json(st: &BiliState, bvid: &str) -> Option<Value> {
    let url = format!("{}/x/web-interface/view?bvid={bvid}", st.api_base.trim_end_matches('/'));
    let r = st.bili_get(&url, 10).await.ok()?;
    r.json::<Value>().await.ok()
}

/// 从用户输入里取出 BV 号（支持纯 BV 号 / 完整链接 / 带 ?p= 的链接）
pub fn extract_bvid(input: &str) -> Option<String> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    let bytes = s.as_bytes();
    for (idx, w) in bytes.windows(2).enumerate() {
        if w == b"BV" {
            if let Some(tail) = s.get(idx..) {
                let cand: String = tail.chars().take(12).collect();
                if cand.len() == 12 && cand.bytes().all(|b| b.is_ascii_alphanumeric()) {
                    return Some(cand);
                }
            }
        }
    }
    None
}

async fn api_im_sessions(State(st): State<BiliState>, Json(_body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "im_sessions") {
        return e;
    }
    let url = format!("{}/session_svr/v1/session_svr/get_sessions?session_type=1", st.vc_base.trim_end_matches('/'));
    match st.client.get(&url).timeout(Duration::from_secs(10)).send().await {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(v) => Json(v).into_response(),
            Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": format!("解析私信会话响应失败：{e}") }))).into_response(),
        },
        Ok(r) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": format!("上游返回 HTTP {}", r.status().as_u16()) }))).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
    }
}

async fn api_im_messages(State(st): State<BiliState>, Json(body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "im_messages") {
        return e;
    }
    let tid = body.get("talkerId").and_then(|v| v.as_str()).unwrap_or("");
    let url = format!("{}/svr_sync/v1/svr_sync/fetch_session_msgs?talker_id={tid}&session_type=1", st.vc_base.trim_end_matches('/'));
    match st.client.get(&url).timeout(Duration::from_secs(10)).send().await {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(v) => Json(v).into_response(),
            Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": format!("解析私信消息响应失败：{e}") }))).into_response(),
        },
        Ok(r) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": format!("上游返回 HTTP {}", r.status().as_u16()) }))).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
    }
}

async fn api_im_unread(State(st): State<BiliState>) -> Response {
    if let Err(e) = gate_op(&st, "im_unread") {
        return e;
    }
    let url = format!("{}/session_svr/v1/session_svr/single_unread", st.vc_base.trim_end_matches('/'));
    match st.client.get(&url).timeout(Duration::from_secs(10)).send().await {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(v) => Json(v).into_response(),
            Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": format!("解析未读数响应失败：{e}") }))).into_response(),
        },
        Ok(r) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": format!("上游返回 HTTP {}", r.status().as_u16()) }))).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
    }
}

async fn api_im_inbox(State(st): State<BiliState>, Json(_body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "im_inbox") {
        return e;
    }
    let url = format!("{}/im/inbox", st.vc_base.trim_end_matches('/'));
    match st.client.get(&url).timeout(Duration::from_secs(10)).send().await {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(v) => Json(v).into_response(),
            Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": format!("解析收件箱响应失败：{e}") }))).into_response(),
        },
        Ok(r) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": format!("上游返回 HTTP {}", r.status().as_u16()) }))).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
    }
}

async fn api_im_send(State(st): State<BiliState>, Json(body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "im_send") {
        return e;
    }
    let text = body.get("text").and_then(|v| v.as_str()).unwrap_or("");
    if text.trim().is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "text 必填" }))).into_response();
    }
    let sign = body.get("sign").and_then(|v| v.as_bool()).unwrap_or(true);
    let signed_text = format_signed_im(text, body.get("sender"), sign);
    let dry = body.get("dry").and_then(|v| v.as_bool()).unwrap_or(false);
    if dry {
        return Json(json!({
            "ok": true,
            "dry": true,
            "talkerId": body.get("talkerId"),
            "sent": signed_text,
            "signed": sign,
        }))
        .into_response();
    }
    let url = format!("{}/web_im/v1/web_im/send_msg", st.vc_base.trim_end_matches('/'));
    match st
        .client
        .post(&url)
        .timeout(Duration::from_secs(10))
        .json(&json!({ "talkerId": body.get("talkerId"), "content": signed_text }))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => Json(json!({
            "ok": true,
            "talkerId": body.get("talkerId"),
            "sent": signed_text,
            "signed": sign,
        }))
        .into_response(),
        Ok(r) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": format!("发送失败 HTTP {}", r.status().as_u16()) }))).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
    }
}

async fn api_im_check(State(st): State<BiliState>, Json(body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "im_check") {
        return e;
    }
    let notify_flag = body.get("notify").and_then(|v| v.as_bool()).unwrap_or(true);
    let force = body.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
    let targets: Vec<String> = body
        .get("targets")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();

    // Allow synthetic unread override in tests, or fetch from vc_base
    let total = if let Some(t) = body.get("syntheticUnread").and_then(|v| v.as_i64()) {
        t
    } else {
        let url = format!("{}/session_svr/v1/session_svr/single_unread", st.vc_base.trim_end_matches('/'));
        match st.client.get(&url).timeout(Duration::from_secs(10)).send().await {
            Ok(r) => r
                .json::<Value>()
                .await
                .ok()
                .and_then(|v| v.get("total").or_else(|| v.get("data").and_then(|d| d.get("unfollow_unread"))).and_then(|x| x.as_i64()))
                .unwrap_or(0),
            Err(e) => return (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
        }
    };

    let prev = {
        let mut g = st.watch.lock().unwrap();
        let p = g.last_unread_total;
        g.last_unread_total = Some(total);
        p
    };
    let d = decide_notify(prev, total, force, notify_flag);
    if !d.notify {
        return Json(json!({
            "ok": true,
            "total": total,
            "baselineSet": d.first,
            "changed": d.rose,
            "notified": false,
            "reason": d.reason,
        }))
        .into_response();
    }

    let note = body
        .get("syntheticNote")
        .and_then(|v| v.as_str())
        .unwrap_or("B 站来新私信了，进来看看");
    let office_res = if !targets.is_empty() {
        Some(notify_office(&st.client, &st.office_base, &st.data_root, &targets, note, total).await)
    } else {
        None
    };
    let notified = office_res
        .as_ref()
        .and_then(|r| r.get("ok").and_then(|v| v.as_bool()))
        .unwrap_or(false);
    Json(json!({
        "ok": true,
        "total": total,
        "changed": true,
        "notified": notified,
        "note": note,
        "office": office_res,
    }))
    .into_response()
}

async fn api_im_watch(State(st): State<BiliState>, Json(body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "im_watch") {
        return e;
    }
    let on = body.get("on").and_then(|v| v.as_bool()).unwrap_or(true);

    // ⚠️ 2026-12-06 改：锁**不再跨整个函数**。
    //    原来 `let mut g = st.watch.lock()` 从开头拿到结尾，而末尾要 `tokio::spawn`
    //    一个后台循环 —— guard 跨 await/spawn 会让 future 不是 `Send`，编译直接过不去。
    //    更要紧的是：真正的 bug 是"持锁做网络请求"，那会把整个服务锁死。
    if !on {
        let mut g = st.watch.lock().unwrap();
        g.watching = false;
        g.started_at = None;
        drop(g);
        return Json(json!({ "ok": true, "watching": false })).into_response();
    }
    // 严格配置校验必须在**不持锁**的情况下做（它读盘）
    let strict_ok = load_config_strict(&st.data_dir)
        .map(|c| c.enabled && c.im)
        .unwrap_or(false);
    if !strict_ok {
        let mut g = st.watch.lock().unwrap();
        g.watching = false;
        drop(g);
        return Json(json!({ "ok": false, "watching": false, "reason": "严格配置校验未通过（缺少 config.json 或开关关闭）" })).into_response();
    }
    let interval = {
        let mut g = st.watch.lock().unwrap();
        g.watching = true;
        g.started_at = Some(Utc::now().to_rfc3339());
        g.interval_ms = Some(body.get("intervalMs").and_then(|v| v.as_u64()).unwrap_or(60000).max(15000));
        g.interval_ms
    };

    // ⚠️⚠️ 2026-12-06 加（阻断 B13）：光把 `watching` 置 true 是不够的 ——
    //    Rust 版原来就是这样，而**没有任何后台任务真的去轮询**，
    //    `ticks` 永远是 0。界面显示"正在监听"，实际一条也不来。
    //
    // 只有从"没在跑"变成"在跑"时才起循环；已经在跑就让它自己续命，
    // 免得每点一次开关就多一个循环一起抢接口。
    let already = st.watch_running.swap(true, std::sync::atomic::Ordering::SeqCst);
    if !already {
        let st2 = st.clone();
        tokio::spawn(async move {
            crate::watch::run_watch_loop(st2.clone()).await;
            // 循环退出（被 stop 或自己判定该停）⇒ 复位标志，
            // 否则下次开启会因为 `already=true` 而不起循环。
            st2.watch_running.store(false, std::sync::atomic::Ordering::SeqCst);
        });
    }

    Json(json!({ "ok": true, "watching": true, "intervalMs": interval })).into_response()
}

async fn api_im_watch_state(State(st): State<BiliState>) -> Response {
    if let Err(e) = gate_op(&st, "im_watch") {
        return e;
    }
    let g = st.watch.lock().unwrap();
    Json(json!({
        "ok": true,
        "watching": g.watching,
        "startedAt": g.started_at,
        "intervalMs": g.interval_ms,
        "ticks": g.ticks,
        "lastTickAt": g.last_tick_at,
        // ⚠️ 2026-12-06 加：没有这一格，"监听一直失败"与"监听正常但没新消息"
        //    在状态里完全一样（都是 ticks=0），排查时分不出来。
        "lastError": g.last_error,
        "lastUnreadTotal": g.last_unread_total,
    }))
    .into_response()
}

async fn api_seen_mark(State(st): State<BiliState>, Json(body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "seen_mark") {
        return e;
    }
    let aid = body.get("agentId").and_then(|v| v.as_str()).unwrap_or("");
    match per_agent::mark_seen(&st.data_dir, aid, &body) {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn api_seen_list(State(st): State<BiliState>, Json(body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "seen_list") {
        return e;
    }
    let aid = body.get("agentId").and_then(|v| v.as_str()).unwrap_or("");
    let lim = body.get("limit").and_then(|v| v.as_u64()).unwrap_or(20) as usize;
    match per_agent::list_seen(&st.data_dir, aid, lim) {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn api_seen_has(State(st): State<BiliState>, Json(body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "seen_has") {
        return e;
    }
    let aid = body.get("agentId").and_then(|v| v.as_str()).unwrap_or("");
    let bvid = body.get("bvid").and_then(|v| v.as_str()).unwrap_or("");
    match per_agent::has_seen(&st.data_dir, aid, bvid) {
        Ok(seen) => Json(json!({ "ok": true, "seen": seen })).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn api_profile_get(State(st): State<BiliState>, Json(body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "profile_get") {
        return e;
    }
    let aid = body.get("agentId").and_then(|v| v.as_str()).unwrap_or("");
    match per_agent::load_profile(&st.data_dir, aid) {
        Ok(p) => Json(json!({ "ok": true, "agentId": aid, "profile": p })).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn api_profile_update(State(st): State<BiliState>, Json(body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "profile_update") {
        return e;
    }
    let aid = body.get("agentId").and_then(|v| v.as_str()).unwrap_or("");
    match per_agent::update_profile(
        &st.data_dir,
        aid,
        body.get("keywords"),
        body.get("note").and_then(|v| v.as_str()),
    ) {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn api_digest_write(State(st): State<BiliState>, Json(body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "digest_write") {
        return e;
    }
    let aid = body.get("agentId").and_then(|v| v.as_str()).unwrap_or("");
    let items = body.get("items").and_then(|v| v.as_array()).map(Vec::as_slice);
    // Keeps HTTP 200 with `{ ok: false }` on bad date (2026-12-05 contract!)
    match per_agent::write_digest(
        &st.data_dir,
        aid,
        body.get("date").and_then(|v| v.as_str()),
        items,
        body.get("header").and_then(|v| v.as_str()),
    ) {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn api_digest_list(State(st): State<BiliState>, Json(body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "digest_list") {
        return e;
    }
    let aid = body.get("agentId").and_then(|v| v.as_str()).unwrap_or("");
    match per_agent::list_digests(&st.data_dir, aid) {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn api_pick(State(st): State<BiliState>, Json(body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "pick") {
        return e;
    }
    let aid = body.get("agentId").and_then(|v| v.as_str()).unwrap_or("");
    let profile = match per_agent::load_profile(&st.data_dir, aid) {
        Ok(p) => p,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
    };
    let seen = per_agent::load_seen(&st.data_dir, aid).unwrap_or_default();
    Json(json!({
        "ok": true,
        "agentId": aid,
        "profileKeywords": profile.keywords.keys().collect::<Vec<_>>(),
        "excludedSeenCount": seen.len(),
        "items": [],
    }))
    .into_response()
}

/// 拉一张登录二维码。
///
/// ⚠️ 2026-12-06 从空壳改成真实现。原来回的是
/// `{"ok":false,"error":"隔离/离线模式下不自动发起真实 B 站扫码请求"}` ——
/// 那是给隔离测试留的挡板，但它成了**唯一实现**，等于切过去就没法登录 B 站。
async fn api_login_qr(State(st): State<BiliState>) -> Response {
    if let Err(e) = gate_op(&st, "login_qr") {
        return e;
    }
    let url = "https://passport.bilibili.com/x/passport-login/web/qrcode/generate";
    match st.bili_get(url, 10).await {
        Ok(r) => {
            let v: Value = r.json().await.unwrap_or_else(|_| json!({}));
            let code = v.get("code").and_then(|x| x.as_i64()).unwrap_or(-1);
            if code != 0 {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({
                        "ok": false,
                        "code": code,
                        "error": format!("拉二维码失败：{}", v.get("message").and_then(|x| x.as_str()).unwrap_or("")),
                    })),
                )
                    .into_response();
            }
            let d = v.get("data").cloned().unwrap_or_else(|| json!({}));
            let qrcode_key = d.get("qrcode_key").and_then(|x| x.as_str()).unwrap_or("");
            let qr_url = d.get("url").and_then(|x| x.as_str()).unwrap_or("");
            if qrcode_key.is_empty() {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "ok": false, "error": "上游没给 qrcode_key" })),
                )
                    .into_response();
            }
            // 上游给的 `url` 是二维码的**内容**，不是图片地址。
            // 这里直接编成 SVG 并以 data URL 返回，前端 `<img src=...>` 就能显示，
            // 跟抖音那条路的 `qrDataUrl` 形状一致（之前前端拿不到图，只能显示占位图标）。
            let qr_svg = match qrcode::QrCode::new(qr_url.as_bytes()) {
                Ok(code) => {
                    let svg = code
                        .render::<qrcode::render::svg::Color>()
                        .min_dimensions(220, 220)
                        .dark_color(qrcode::render::svg::Color("#000000"))
                        .light_color(qrcode::render::svg::Color("#ffffff"))
                        .build();
                    Some(format!(
                        "data:image/svg+xml;base64,{}",
                        base64::engine::general_purpose::STANDARD.encode(svg.as_bytes())
                    ))
                }
                Err(e) => {
                    // 编不出来不算致命：仍返回 url，前端可退化成文字提示。
                    eprintln!("[bili] 二维码编码失败：{e}");
                    None
                }
            };
            Json(json!({
                "ok": true,
                "qrcodeKey": qrcode_key,
                // 原始内容，保留给需要自己渲染的调用方
                "url": qr_url,
                // 渲染好的图片，前端直接用这个
                "qrDataUrl": qr_svg,
                "hint": "用 B 站 App 扫码；确认时选「记住我/长期」，否则明天得重扫。二维码约 3 分钟有效。轮询间隔别低于 2 秒。",
            }))
            .into_response()
        }
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
    }
}

/// 问一次"扫了没"。
///
/// ⚠️ 判据是**内层** `data.code`（见 `login.rs` 文件头）：
///    外层 `code=0` 只表示接口通了，不代表扫了。
///    把外层 0 当成功，会在还没扫码时就宣布"登录成功"。
async fn api_login_poll(State(st): State<BiliState>, Json(body): Json<Value>) -> Response {
    if let Err(e) = gate_op(&st, "login_poll") {
        return e;
    }
    let key = body
        .get("qrcodeKey")
        .or_else(|| body.get("qrcode_key"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if key.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "缺 qrcodeKey（先调 /api/login/qr 拿一个）" })),
        )
            .into_response();
    }
    let url = format!(
        "https://passport.bilibili.com/x/passport-login/web/qrcode/poll?qrcode_key={}",
        percent_encode(key)
    );
    let resp = match st.bili_get(&url, 10).await {
        Ok(r) => r,
        Err(e) => {
            return (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e.to_string() }))).into_response()
        }
    };
    // ⚠️ 必须先把 Set-Cookie 抠出来再 `.json()` ——
    //    `.json()` 会消费掉响应，之后拿不到头。登录成功的 cookie 就在这一层。
    let set_cookie: Vec<String> = resp
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok().map(|s| s.to_string()))
        .collect();
    let v: Value = resp.json().await.unwrap_or_else(|_| json!({}));

    match crate::login::parse_poll(&v, &set_cookie) {
        crate::login::QrStatus::Waiting => {
            Json(json!({ "ok": true, "status": "waiting", "message": "还没扫码" })).into_response()
        }
        crate::login::QrStatus::Scanned => Json(
            json!({ "ok": true, "status": "scanned", "message": "已扫码，等你在手机上点确认" }),
        )
        .into_response(),
        crate::login::QrStatus::Expired => Json(
            json!({ "ok": false, "status": "expired", "error": "二维码已失效，重新拉一张" }),
        )
        .into_response(),
        crate::login::QrStatus::Success { cookie, mid, uname } => {
            match crate::login::save_credential(&st.data_dir, &cookie, mid, uname.as_deref()) {
                Ok(saved) => Json(json!({
                    "ok": true,
                    "status": "success",
                    "savedAt": saved.get("savedAt").cloned().unwrap_or(json!("")),
                    "uname": saved.get("uname").cloned().unwrap_or(Value::Null),
                    "mid": saved.get("mid").cloned().unwrap_or(Value::Null),
                }))
                .into_response(),
                Err(e) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "ok": false, "status": "error", "error": format!("登录成功但存凭据失败：{e}") })),
                )
                    .into_response(),
            }
        }
    }
}

/// RFC 3986 百分号编码（只给登录轮询的 key 用）
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
