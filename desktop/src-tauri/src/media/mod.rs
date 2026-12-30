//! 桌面端媒体实例管理器（P1）。
//!
//! 与 P0.5 实测结论一致（A2 方案）：媒体子 WebView 作为主窗口的原生子视图创建
//! （`main.add_child`，与 Gemini `browser-view` 同构），各自独立 label（`media-bili` / `media-douyin`）
//! 与独立持久化目录 `<data_root>/media/<platform>/webview`，默认启用应用级静音（`ICoreWebView2_8::SetIsMuted(true)`）。
//!
//! **不调用子 WebView 的 hide()**（实测：hide 会让 Chromium 判 hidden、rAF 冻结、视频暂停）。
//! 不在 UI 中展示时只用 `set_position` 把子视图移到屏幕外（尺寸不变）；主窗口最小化/隐藏到托盘时
//! 子视图仍保持 `visibilityState=visible` 继续渲染（P0.5 实测）。
//!
//! 本机控制通道：回环随机端口 + 随机令牌，`POST /cmd {token, cmd, args}`，仅注册给 console-media 服务使用。
//! 令牌只在内存与一次注册请求中出现，不落盘。

pub mod gemini_migration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tauri::{LogicalPosition, LogicalSize, Manager, WebviewBuilder, WebviewUrl};

pub const MEDIA_LABELS: [&str; 2] = ["media-bili", "media-douyin"];

/// 页面分区判定（按 URL 路径粗分；真实站点的私信/创作中枢等路径在 P2+ 对接真实站点时再校准）。
pub fn zone_for_url(platform: &str, url: &str) -> &'static str {
    let u = url.to_ascii_lowercase();
    let sensitive = match platform {
        "bili" => u.contains("message.bilibili.com") || u.contains("member.bilibili.com") || u.contains("/message") || u.contains("/im") || u.contains("/creation") || u.contains("/upload") || u.contains("/account"),
        _ => u.contains("/message") || u.contains("/chat") || u.contains("/creator") || u.contains("/upload") || u.contains("/setting"),
    };
    if sensitive { "sensitive" } else { "public" }
}

pub fn instance_label(platform: &str) -> Result<&'static str, String> {
    match platform {
        "bili" => Ok("media-bili"),
        "douyin" => Ok("media-douyin"),
        _ => Err(format!("未知平台：{platform}")),
    }
}

/// 运行时附加状态（不参与 WebView 本身）。
#[derive(Default)]
pub struct MediaRuntime {
    /// 前端最近一次上报的展示区 bounds（每平台）
    pub bounds: Mutex<BTreeMap<String, Value>>,
    /// 前端当前是否在展示某平台
    pub shown: Mutex<BTreeMap<String, bool>>,
    /// 控制通道端口（启动后写入）
    pub channel_port: Mutex<Option<u16>>,
    /// 控制通道令牌（内存）
    pub channel_token: Mutex<Option<String>>,
}

static APP: OnceLock<tauri::AppHandle> = OnceLock::new();
static RUNTIME: OnceLock<MediaRuntime> = OnceLock::new();

pub fn runtime() -> &'static MediaRuntime {
    RUNTIME.get_or_init(MediaRuntime::default)
}

pub fn app() -> Option<&'static tauri::AppHandle> {
    APP.get()
}

pub fn webview_alive(platform: &str) -> bool {
    let Ok(label) = instance_label(platform) else { return false };
    app().map(|a| a.get_webview(label).is_some()).unwrap_or(false)
}

pub fn current_url(platform: &str) -> Option<String> {
    let Ok(label) = instance_label(platform) else { return None };
    app().and_then(|a| a.get_webview(label)).and_then(|w| w.url().ok()).map(|u| u.to_string())
}

/// 控制通道随机令牌（时间 + pid + 地址熵）。
fn make_token() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut out = String::new();
    for i in 0..3u64 {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(i);
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        h.write_u32(std::process::id());
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

/// 启动：记录 AppHandle 并开控制通道（不创建任何 WebView）。由 lib.rs setup 调用。
pub fn start(app_handle: tauri::AppHandle, data_root: String) {
    let _ = APP.set(app_handle.clone());
    let rt = runtime();
    let token = make_token();
    if let Ok(mut g) = rt.channel_token.lock() {
        *g = Some(token.clone());
    }
    // 找空闲回环端口
    let port = match std::net::TcpListener::bind("127.0.0.1:0") {
        Ok(l) => l.local_addr().map(|a| a.port()).unwrap_or(0),
        Err(e) => { eprintln!("[uc-media] 控制通道端口分配失败：{e}"); return; }
    };
    if let Ok(mut g) = rt.channel_port.lock() {
        *g = Some(port);
    }
    let root_for_ctl = data_root.clone();
    let app_for_ctl = app_handle.clone();
    std::thread::Builder::new().name("uc-media-ctl".into()).spawn(move || {
        control_server::serve(app_for_ctl, port, token, root_for_ctl);
    }).ok();
    if selftest_enabled() {
        run_selftest(app_handle, data_root);
    }
}

// ============================================================================
// Windows WebView2 底层（与 P0 原型同栈：webview2-com 0.39 + windows 0.62）
// ============================================================================
#[cfg(target_os = "windows")]
mod engine {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;
    use webview2_com::Microsoft::Web::WebView2::Win32::*;
    use webview2_com::{
        CallDevToolsProtocolMethodCompletedHandler, CapturePreviewCompletedHandler, ExecuteScriptCompletedHandler,
    };
    use windows::core::{Interface, HSTRING, PCWSTR};
    use windows::Win32::System::Com::{IStream, STGC_DEFAULT, STGM_CREATE, STGM_READWRITE, STGM_SHARE_EXCLUSIVE};
    use windows::Win32::UI::Shell::SHCreateStreamOnFileEx;

    fn pump_wait<T>(rx: &mpsc::Receiver<T>, timeout: Duration) -> Result<T, String> {
        use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE};
        let t0 = Instant::now();
        loop {
            match rx.try_recv() {
                Ok(v) => return Ok(v),
                Err(mpsc::TryRecvError::Disconnected) => return Err("callback channel closed".into()),
                Err(mpsc::TryRecvError::Empty) => {}
            }
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if t0.elapsed() > timeout {
                return Err(format!("wait timeout after {timeout:?}"));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    pub fn eval_script(app: &tauri::AppHandle, label: &str, script: String) -> Result<String, String> {
        let wv = app.get_webview(label).ok_or_else(|| format!("instance-not-running: {label}"))?;
        let (tx, rx) = mpsc::channel::<Result<String, String>>();
        wv.with_webview(move |pw| {
            let core = match unsafe { pw.controller().CoreWebView2() } {
                Ok(c) => c,
                Err(e) => { let _ = tx.send(Err(format!("CoreWebView2: {e}"))); return; }
            };
            let (tx2, rx2) = mpsc::channel::<Result<String, String>>();
            let h = HSTRING::from(script);
            unsafe {
                if let Err(e) = core.ExecuteScript(&h, &ExecuteScriptCompletedHandler::create(Box::new(move |hr, s| {
                    let _ = tx2.send(match hr { Ok(()) => Ok(s), Err(e) => Err(format!("{e}")) });
                    Ok(())
                }))) {
                    let _ = tx.send(Err(format!("ExecuteScript: {e}")));
                    return;
                }
            }
            let r = pump_wait(&rx2, Duration::from_secs(15));
            let _ = tx.send(r.and_then(|x| x));
        }).map_err(|e| format!("with_webview: {e}"))?;
        rx.recv_timeout(Duration::from_secs(25)).map_err(|e| format!("eval channel timeout: {e}"))?
    }

    pub fn capture_png(app: &tauri::AppHandle, label: &str, out_png: &str) -> Result<(), String> {
        let wv = app.get_webview(label).ok_or_else(|| format!("instance-not-running: {label}"))?;
        let out = out_png.to_string();
        let (tx, rx) = mpsc::channel::<Result<(), String>>();
        wv.with_webview(move |pw| {
            let core = match unsafe { pw.controller().CoreWebView2() } {
                Ok(c) => c,
                Err(e) => { let _ = tx.send(Err(format!("CoreWebView2: {e}"))); return; }
            };
            let path = HSTRING::from(out.as_str());
            let stream: IStream = match unsafe { SHCreateStreamOnFileEx(PCWSTR(path.as_ptr()), STGM_CREATE.0 | STGM_READWRITE.0 | STGM_SHARE_EXCLUSIVE.0, 0, true, None) } {
                Ok(s) => s,
                Err(e) => { let _ = tx.send(Err(format!("stream: {e}"))); return; }
            };
            let (tx2, rx2) = mpsc::channel::<Result<(), String>>();
            unsafe {
                if let Err(e) = core.CapturePreview(COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG, &stream, &CapturePreviewCompletedHandler::create(Box::new(move |hr| {
                    let _ = tx2.send(match hr { Ok(()) => Ok(()), Err(e) => Err(format!("{e}")) });
                    Ok(())
                }))) {
                    let _ = tx.send(Err(format!("CapturePreview: {e}")));
                    return;
                }
            }
            let r = pump_wait(&rx2, Duration::from_secs(10));
            if r.as_ref().map(|x| x.is_ok()).unwrap_or(false) {
                unsafe { let _ = stream.Commit(STGC_DEFAULT); }
            }
            let _ = tx.send(r.and_then(|x| x));
        }).map_err(|e| format!("with_webview: {e}"))?;
        rx.recv_timeout(Duration::from_secs(15)).map_err(|e| format!("capture channel timeout: {e}"))?
    }

    pub fn cdp(app: &tauri::AppHandle, label: &str, method: &str, params: Value) -> Result<String, String> {
        cdp_with_timeout(app, label, method, params, Duration::from_secs(10))
    }

    pub fn cdp_with_timeout(app: &tauri::AppHandle, label: &str, method: &str, params: Value, timeout: Duration) -> Result<String, String> {
        let wv = app.get_webview(label).ok_or_else(|| format!("instance-not-running: {label}"))?;
        let method = method.to_string();
        let params_s = params.to_string();
        let (tx, rx) = mpsc::channel::<Result<String, String>>();
        wv.with_webview(move |pw| {
            let core = match unsafe { pw.controller().CoreWebView2() } {
                Ok(c) => c,
                Err(e) => { let _ = tx.send(Err(format!("CoreWebView2: {e}"))); return; }
            };
            let (tx2, rx2) = mpsc::channel::<Result<String, String>>();
            let m = HSTRING::from(method.as_str());
            let p = HSTRING::from(params_s.as_str());
            unsafe {
                if let Err(e) = core.CallDevToolsProtocolMethod(PCWSTR(m.as_ptr()), PCWSTR(p.as_ptr()), &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, res| {
                    let _ = tx2.send(match hr { Ok(()) => Ok(res), Err(e) => Err(format!("{e}")) });
                    Ok(())
                }))) {
                    let _ = tx.send(Err(format!("CDP: {e}")));
                    return;
                }
            }
            let r = pump_wait(&rx2, timeout);
            let _ = tx.send(r.and_then(|x| x));
        }).map_err(|e| format!("with_webview: {e}"))?;
        rx.recv_timeout(timeout + Duration::from_secs(5)).map_err(|e| format!("cdp channel timeout: {e}"))?
    }

    /// 应用级静音（只影响本实例，不影响其他 WebView）。要求 WebView2 支持 ICoreWebView2_8。
    pub fn set_muted(app: &tauri::AppHandle, label: &str, muted: bool) -> Result<bool, String> {
        let wv = app.get_webview(label).ok_or_else(|| format!("instance-not-running: {label}"))?;
        let (tx, rx) = mpsc::channel::<Result<bool, String>>();
        wv.with_webview(move |pw| {
            let core = match unsafe { pw.controller().CoreWebView2() } {
                Ok(c) => c,
                Err(e) => { let _ = tx.send(Err(format!("CoreWebView2: {e}"))); return; }
            };
            unsafe {
                match core.cast::<ICoreWebView2_8>() {
                    Ok(c8) => { let _ = tx.send(c8.SetIsMuted(muted).map(|_| muted).map_err(|e| e.to_string())); }
                    Err(e) => { let _ = tx.send(Err(format!("ICoreWebView2_8 不可用：{e}"))); }
                }
            }
        }).map_err(|e| format!("with_webview: {e}"))?;
        rx.recv_timeout(Duration::from_secs(10)).map_err(|e| format!("mute channel timeout: {e}"))?
    }
}

#[cfg(target_os = "windows")]
use engine as platform_engine;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceInfo {
    pub platform: String,
    pub alive: bool,
    pub url: String,
    pub zone: String,
    pub visible_in_ui: bool,
}

fn info_for(platform: &str) -> InstanceInfo {
    let alive = webview_alive(platform);
    let url = current_url(platform).unwrap_or_default();
    let visible_in_ui = runtime().shown.lock().map(|g| g.get(platform).copied().unwrap_or(false)).unwrap_or(false);
    InstanceInfo { platform: platform.into(), alive, zone: zone_for_url(platform, &url).into(), url, visible_in_ui }
}

/// 确保实例存在（启用后按需启动）。幂等。
/// 起始地址：默认 about:blank（真实平台由用户在页面内自行登录；P1 不自动打开真实站点）。
/// 仅隔离验收时可用环境变量 `UC_MEDIA_START_URL` 指向本地合成站点。
pub fn ensure_instance(app: &tauri::AppHandle, data_root: &std::path::Path, platform: &str) -> Result<InstanceInfo, String> {
    let label = instance_label(platform)?;
    if app.get_webview(label).is_some() {
        return Ok(info_for(platform));
    }
    let main_win = app.get_window("main").ok_or_else(|| "找不到主窗口 main".to_string())?;
    let dir = data_root.join("media").join(platform).join("webview");
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建实例数据目录失败：{e}"))?;
    let url = match std::env::var("UC_MEDIA_START_URL").ok().filter(|s| !s.trim().is_empty()) {
        Some(u) => tauri::Url::parse(u.trim()).map_err(|e| format!("UC_MEDIA_START_URL 不合法：{e}"))?,
        None => tauri::Url::parse("about:blank").unwrap(),
    };
    let mut b = WebviewBuilder::new(label, WebviewUrl::External(url))
        .data_directory(dir)
        .focused(false)
        .additional_browser_args("--autoplay-policy=no-user-gesture-required")
        .on_navigation(|u| matches!(u.scheme(), "http" | "https" | "about"))
        .on_new_window(|_u, _f| tauri::webview::NewWindowResponse::Deny);
    if platform == "douyin" {
        b = b.initialization_script(include_str!("douyin_ws_tap.js"));
    }
    // 子视图以完整尺寸创建在主窗口左上（由前端上报的 bounds 决定是否移到屏幕外）；A2：绝不调用 hide()。
    main_win.add_child(b, LogicalPosition::new(0.0, 0.0), LogicalSize::new(960.0, 700.0)).map_err(|e| format!("创建媒体子 WebView 失败：{e}"))?;
    // 默认静音；若静音接口不可用则记录提示（不阻止创建）
    #[cfg(target_os = "windows")]
    if let Err(e) = platform_engine::set_muted(app, label, true) {
        eprintln!("[uc-media] 默认静音设置失败（{label}）：{e}");
    }
    let _ = runtime().shown.lock().map(|mut g| g.insert(platform.to_string(), false));
    // 初始移出可视区（不隐藏，保持渲染）
    if let Some(w) = app.get_webview(label) {
        let _ = w.set_position(LogicalPosition::new(-4000.0, -4000.0));
    }
    Ok(info_for(platform))
}

/// 销毁实例（关闭平台/重置账号）：只关 WebView，保留持久化目录（登录态留给用户决定是否清理）。
pub fn destroy_instance(app: &tauri::AppHandle, platform: &str) -> Result<(), String> {
    let label = instance_label(platform)?;
    if let Some(w) = app.get_webview(label) {
        let _ = w.close();
    }
    let _ = runtime().shown.lock().map(|mut g| g.insert(platform.to_string(), false));
    Ok(())
}

/// 前端媒体页上报展示区位置与可见性。**只动位置/尺寸，不调用子视图 hide（A2）**。
static MEDIA_BILI_RGN_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MEDIA_DOUYIN_RGN_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn media_rgn_seq(platform: &str) -> &'static std::sync::atomic::AtomicU64 {
    if platform == "douyin" { &MEDIA_DOUYIN_RGN_SEQ } else { &MEDIA_BILI_RGN_SEQ }
}

pub fn set_bounds_with_overlays(
    app: &tauri::AppHandle,
    platform: &str,
    visible: bool,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    overlays: &[crate::browser::NativeOverlayRect],
) -> Result<Value, String> {
    let label = instance_label(platform)?;
    let rt = runtime();
    if let Ok(mut g) = rt.bounds.lock() { g.insert(platform.to_string(), json!({"x": x, "y": y, "width": width, "height": height})); }
    if let Ok(mut g) = rt.shown.lock() { g.insert(platform.to_string(), visible); }
    let Some(w) = app.get_webview(label) else { return Ok(json!({"alive": false})); };
    if !visible || width < 24.0 || height < 24.0 {
        media_rgn_seq(platform).fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let _ = w.set_position(LogicalPosition::new(-4000.0, -4000.0));
        return Ok(json!({"alive": true, "visibleInUi": false}));
    }
    let _ = w.set_position(LogicalPosition::new(x, y));
    let _ = w.set_size(LogicalSize::new(width, height));
    #[cfg(desktop)]
    crate::browser::apply_webview_cutouts(
        app,
        &w,
        crate::browser::BrowserRect { x, y, width, height },
        0.0,
        overlays,
        media_rgn_seq(platform),
    );
    Ok(json!({"alive": true, "visibleInUi": true}))
}

fn platform_page(platform: &str, u: &tauri::Url) -> bool {
    if u.scheme() != "https" || u.port().is_some() || !u.username().is_empty() || u.password().is_some() {
        return false;
    }
    match platform {
        "bili" => matches!(u.host_str(), Some("www.bilibili.com" | "space.bilibili.com" | "message.bilibili.com" | "passport.bilibili.com" | "m.bilibili.com" | "member.bilibili.com" | "b23.tv")),
        "douyin" => matches!(u.host_str(), Some("www.douyin.com" | "creator.douyin.com" | "v.douyin.com")),
        _ => false,
    }
}

fn synthetic_page(u: &tauri::Url) -> bool {
    (selftest_enabled() || std::env::var("UC_MEDIA_ALLOW_SYNTHETIC").as_deref() == Ok("1"))
        && matches!(u.scheme(), "http" | "https") && u.username().is_empty() && u.password().is_none()
        && matches!(u.host_str(), Some("127.0.0.1" | "localhost"))
}

#[test]
fn media_platform_origins_are_exact() {
    let valid = |platform, url| platform_page(platform, &tauri::Url::parse(url).unwrap());
    assert!(valid("bili", "https://member.bilibili.com/"));
    assert!(valid("douyin", "https://www.douyin.com/video/123"));
    for url in ["http://www.douyin.com/", "https://www.douyin.com:8080/", "https://www.douyin.com.example.org/", "https://user@www.douyin.com/", "https://www.bilibili.com/"] {
        assert!(!valid("douyin", url));
    }
}

/// 导航当前平台实例到允许的地址。真实站点仅允许两平台主页、登录及创作中心域名；本地合成地址需设置 UC_MEDIA_ALLOW_SYNTHETIC=1。
pub fn navigate(app: &tauri::AppHandle, platform: &str, url: &str) -> Result<(), String> {
    let label = instance_label(platform)?;
    let w = app.get_webview(label).ok_or("instance-not-running")?;
    let u = tauri::Url::parse(url).map_err(|e| format!("地址不合法：{e}"))?;
    let host = u.host_str().unwrap_or("").to_ascii_lowercase();
    if !platform_page(platform, &u) && !synthetic_page(&u) {
        return Err(format!("P1 不允许导航到 {host}"));
    }
    w.navigate(u).map_err(|e| e.to_string())
}

pub fn set_muted(app: &tauri::AppHandle, platform: &str, muted: bool) -> Result<(), String> {
    let label = instance_label(platform)?;
    if app.get_webview(label).is_none() { return Err("instance-not-running".into()); }
    #[cfg(target_os = "windows")]
    { platform_engine::set_muted(app, label, muted).map(|_| ()) }
    #[cfg(not(target_os = "windows"))]
    { let _ = muted; Err("only windows in P1".into()) }
}

/// 供 console-media 调用的一致视图：每平台 alive/url/zone。
pub fn instances_value() -> Value {
    let mut m = serde_json::Map::new();
    for p in ["bili", "douyin"] {
        let i = info_for(p);
        m.insert(p.into(), json!({"alive": i.alive, "url": i.url, "zone": i.zone}));
    }
    Value::Object(m)
}

// ============================================================================
// 隔离自测挂钩（仅当环境变量 UC_MEDIA_SELFTEST=1 时启用；普通运行零开销、零副作用）
// 用途：在真实 Tauri 运行时里验证 A2 双实例（bili/douyin 各自存活、可见性、静音、快照、点击回读、截图、销毁）。
// 只访问本机 127.0.0.1 上临时起的合成页面，不接真实站点。结果以 [uc-media-selftest] 行打到 stderr。
// ============================================================================
pub fn selftest_enabled() -> bool {
    std::env::var("UC_MEDIA_SELFTEST").ok().as_deref() == Some("1")
}

fn selftest_http_server() -> u16 {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind selftest server");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        // 本机合成页面：既提供带抖音 DOM 结构的页面，也模拟 B 站同源只读 web 端点（/x/web-interface/nav|view、/x/v2/reply）。
        // 只用于隔离验收，不含任何真实站点数据或登录态。
        let page = r#"<!doctype html><html><head><meta charset="utf-8"><title>合成页面：媒体接入测试</title></head><body>
<h1 id="h">合成作品：媒体接入测试</h1>
<button id="btn" onclick="document.getElementById('out').textContent='clicked'">模拟点击按钮</button>
<input id="draft" placeholder="草稿"><div id="out"></div>
<div data-e2e="user-info" data-uid="dy-7001" data-nickname="合成抖音号"></div>
<div data-e2e="video-detail" data-item-id="7123456789012345678" data-author-id="dy-8001" data-duration="45">
  <div data-e2e="video-title">合成抖音作品</div><div data-e2e="video-author-name">合成抖音作者</div><div data-e2e="video-desc">合成抖音简介</div>
  <div data-e2e="video-view-count">1.2万</div><div data-e2e="video-comment-count">88</div><div data-e2e="video-like-count">345</div>
</div>
<div data-e2e="comment-list" data-item-id="7123456789012345678" data-total="2">
  <div data-e2e="comment-item" data-comment-id="c1" data-author-id="u1" data-likes="7" data-ctime="1798310000"><span data-e2e="comment-author">抖音评论者甲</span><span data-e2e="comment-text">合成抖音评论一</span></div>
  <div data-e2e="comment-item" data-comment-id="c2" data-author-id="u2" data-likes="2" data-ctime="1798310100"><span data-e2e="comment-author">抖音评论者乙</span><span data-e2e="comment-text">合成抖音评论二</span></div>
</div>
</body></html>"#.to_string();
        let json_page = |body: String| format!("HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
        for conn in listener.incoming() {
            let Ok(mut s) = conn else { continue };
            let page = page.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = req.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("/").to_string();
                let resp = if path.starts_with("/x/web-interface/nav") {
                    json_page(r#"{"code":0,"data":{"isLogin":true,"mid":10001,"uname":"合成B站号","face":""}}"#.into())
                } else if path.starts_with("/x/web-interface/view") {
                    if path.contains("bvid=BV1xx411c7mD") {
                        json_page(r#"{"code":0,"data":{"bvid":"BV1xx411c7mD","aid":170001,"title":"合成作品：媒体接入测试","owner":{"mid":20002,"name":"合成UP"},"duration":123,"desc":"合成简介","stat":{"view":1234,"reply":3,"like":56}}}"#.into())
                    } else {
                        json_page(r#"{"code":-404,"message":"not found"}"#.into())
                    }
                } else if path.starts_with("/x/v2/reply") {
                    // 解析 pn(=cursor+1) 与 ps(=limit)，给出 3 条合成一级评论的分页
                    let q = |k: &str, d: u64| -> u64 { path.split('&').find_map(|kv| kv.strip_prefix(&format!("{k}="))).and_then(|v| v.parse().ok()).unwrap_or(d) };
                    let (pn, ps) = (q("pn", 1).max(1), q("ps", 10));
                    let all = [(90001u64, 30001u64, "合成评论者甲", "一级评论一", 5u64, 1798310000u64), (90002, 30002, "合成评论者乙", "一级评论二", 1, 1798310100), (90003, 30003, "合成评论者丙", "一级评论三", 0, 1798310200)];
                    let start = ((pn - 1) * ps) as usize;
                    let items: Vec<String> = all.iter().skip(start).take(ps as usize).map(|(rpid, mid, uname, msg, like, ctime)| format!(r#"{{"rpid":{rpid},"member":{{"mid":{mid},"uname":"{uname}"}},"content":{{"message":"{msg}"}},"like":{like},"ctime":{ctime}}}"#)).collect();
                    json_page(format!(r#"{{"code":0,"data":{{"replies":[{}],"page":{{"count":3}}}}}}"#, items.join(",")))
                } else {
                    format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", page.len(), page)
                };
                let _ = s.write_all(resp.as_bytes());
            });
        }
    });
    port
}

pub fn run_selftest(app: tauri::AppHandle, data_root: String) {
    std::thread::spawn(move || {
        use std::time::{Duration, Instant};
        let port = selftest_http_server();
        let url = format!("http://127.0.0.1:{port}/__synthetic/index.html");
        std::env::set_var("UC_MEDIA_START_URL", &url);
        let root = std::path::PathBuf::from(&data_root);
        let mut report: Vec<Value> = Vec::new();
        let mut emit = |name: &str, v: Value| {
            let line = json!({"check": name, "result": v});
            use std::io::Write as _;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(root.join("selftest-progress.log")) {
                let _ = writeln!(f, "{}", line);
                let _ = f.flush();
            }
            report.push(line);
        };
        // 等主窗口事件循环就绪
        std::thread::sleep(Duration::from_millis(2500));
        let r = ensure_instance(&app, &root, "bili");
        emit("ensure-bili", json!({"ok": r.is_ok(), "err": r.err().map(|e| e) }));
        let r = ensure_instance(&app, &root, "douyin");
        emit("ensure-douyin", json!({"ok": r.is_ok(), "err": r.err().map(|e| e) }));
        // 等页面加载完成（合成页面瞬时完成；轮询 title）
        let t0 = Instant::now();
        loop {
            let a = app.get_webview("media-bili").map(|w| w.url().ok().map(|u| u.to_string())).unwrap_or(None);
            let b = app.get_webview("media-douyin").map(|w| w.url().ok().map(|u| u.to_string())).unwrap_or(None);
            if a.as_deref() == Some(url.as_str()) && b.as_deref() == Some(url.as_str()) { break; }
            if t0.elapsed() > Duration::from_secs(15) { break; }
            std::thread::sleep(Duration::from_millis(200));
        }
        let inst = instances_value();
        emit("instances-after-ensure", inst.clone());
        // 独立目录：两个实例各自的 data_directory 存在且是不同路径
        emit("dirs", json!({
            "bili": root.join("media").join("bili").join("webview").exists(),
            "douyin": root.join("media").join("douyin").join("webview").exists(),
            "geminiTouched": root.join("browser-webview").exists(),
        }));
        // 两个实例的可见性（A2：子 WebView 始终 visible，即使主窗口不可见）
        #[cfg(target_os = "windows")]
        {
            match platform_engine::cdp(&app, "media-bili", "Runtime.evaluate", json!({"expression": "JSON.stringify({vis:document.visibilityState,title:document.title,href:location.href})", "returnByValue": true})) {
                Ok(raw) => emit("bili-visibility", json!(raw)),
                Err(e) => emit("bili-visibility-error", json!(e)),
            }
            match platform_engine::cdp(&app, "media-douyin", "Runtime.evaluate", json!({"expression": "JSON.stringify({vis:document.visibilityState,title:document.title,href:location.href})", "returnByValue": true})) {
                Ok(raw) => emit("douyin-visibility", json!(raw)),
                Err(e) => emit("douyin-visibility-error", json!(e)),
            }
        }
        // 静音状态（应用级）
        #[cfg(target_os = "windows")]
        for label in ["media-bili", "media-douyin"] {
            let res = platform_engine::set_muted(&app, label, true);
            emit(&format!("mute-{label}"), json!({"ok": res.is_ok(), "err": res.err().map(|e| e)}));
        }
        // 控制通道同一套 dispatch：snapshot / page_action / screenshot
        let (st, snap) = control_server::call_for_test(&app, &data_root, "snapshot", &json!({"platform": "bili"}));
        emit("snapshot-bili", json!({"status": st, "resp": snap}));
        let (st, act) = control_server::call_for_test(&app, &data_root, "page_action", &json!({"platform": "bili", "action": "click", "params": {"selector": "#btn"}}));
        emit("page_action-click", json!({"status": st, "resp": act}));
        let (st, readback) = control_server::call_for_test(&app, &data_root, "eval", &json!({"platform": "bili", "script": "document.getElementById('out').textContent"}));
        emit("readback-after-click", json!({"status": st, "resp": readback}));
        let (st, sc) = control_server::call_for_test(&app, &data_root, "screenshot", &json!({"platform": "douyin"}));
        emit("screenshot-douyin", json!({"status": st, "resp": sc}));
        // 真实站点动作必须被拒：临时导航到非合成页面不可用，这里验证合成 URL 才放行（已由上面 click 成功佐证 synthetic 分支）
        // ---------- 真实桌面桥 + 只读适配器（隔离：仅本机合成页面与合成 web 端点；真实站点未接入、未实测） ----------
        // 用真实 media_register_bridge 把本进程的控制通道注册给一个临时 console-media（独立端口、独立临时数据根），
        // 再经真实 /api/media_call 与 /api/browser_control 走通：权限裁决 → 桌面 eval/snapshot → 固定只读脚本 → 回读。
        // 自测挂钩只在 UC_MEDIA_SELFTEST=1 时运行；console-media 路径由环境变量 MEDIA_BIN 给出（未设则跳过桥接部分）
        let media_bin = match std::env::var("MEDIA_BIN").ok().filter(|s| !s.trim().is_empty()) { Some(p) => std::path::PathBuf::from(p), None => std::path::PathBuf::new() };
        if media_bin.exists() {
            let mport: u16 = std::env::var("MEDIA_PORT").ok().and_then(|s| s.parse().ok()).unwrap_or(29494);
            let mroot = root.join("bridge-svc-root");
            let _ = std::fs::create_dir_all(mroot.join("control").join("logs"));
            // 合成内部凭条：两侧（桌面数据根 / 媒体服务数据根）各写一份；仅限本次隔离进程使用。
            let mut tok = crate::read_internal_token(&data_root).unwrap_or_default();
            if tok.len() < 16 {
                let mut x: u128 = 0x9e3779b97f4a7c15u128 ^ (std::process::id() as u128) << 32;
                let mut s = String::new();
                for _ in 0..4 { x ^= x << 13; x ^= x >> 7; x ^= x << 17; s.push_str(&format!("{:032x}", x)); }
                tok = s;
                let _ = std::fs::create_dir_all(root.join("control"));
                let _ = std::fs::write(root.join("control").join("internal.token"), &tok);
            }
            let _ = std::fs::write(mroot.join("control").join("internal.token"), &tok);
            std::env::set_var("CONSOLE_MEDIA_SVC_ROOT", mroot.to_string_lossy().to_string());
            let mut mcmd = std::process::Command::new(&media_bin);
            mcmd.env("MEDIA_PORT", mport.to_string())
                .env("MEDIA_DATA_DIR", mroot.to_string_lossy().to_string())
                .env("CONSOLE_DATA_ROOT", mroot.to_string_lossy().to_string());
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::process::CommandExt;
                mcmd.creation_flags(0x0800_0000);
            }
            let mut mchild = match mcmd.spawn() {
                Ok(c) => Some(c),
                Err(e) => { emit("bridge-svc-spawn", json!({"ok": false, "err": e.to_string()})); None }
            };
            if mchild.is_some() {
                let cli = reqwest::Client::builder().no_proxy().timeout(Duration::from_millis(4000)).build().unwrap();
                let mut up = false;
                for _ in 0..40 {
                    let ok = tauri::async_runtime::block_on(async { matches!(cli.get(format!("http://127.0.0.1:{mport}/health")).send().await, Ok(r) if r.status().is_success()) });
                    if ok { up = true; break; }
                    std::thread::sleep(Duration::from_millis(250));
                }
                emit("bridge-svc-health", json!({"ok": up, "port": mport}));
                if up {
                    // console-media 的凭条文件在其自身的数据根下（mroot/control/internal.token）
                    let mtok = crate::read_internal_token(&mroot.to_string_lossy()).unwrap_or_default();
                    let get = |path: &str| -> Value {
                        tauri::async_runtime::block_on(async {
                            match cli.get(format!("http://127.0.0.1:{mport}{path}")).header("x-console-internal", &mtok).send().await {
                                Ok(r) => r.json::<Value>().await.unwrap_or(Value::Null),
                                Err(e) => json!({"ok": false, "err": e.to_string()}),
                            }
                        })
                    };
                    let post_admin = |path: &str, body: Value| -> Value {
                        tauri::async_runtime::block_on(async {
                            match cli.post(format!("http://127.0.0.1:{mport}{path}")).header("x-console-internal", &mtok).json(&body).send().await {
                                Ok(r) => r.json::<Value>().await.unwrap_or(Value::Null),
                                Err(e) => json!({"ok": false, "err": e.to_string()}),
                            }
                        })
                    };
                    let call_member = |member: &str, path: &str, body: Value| -> Value {
                        tauri::async_runtime::block_on(async {
                            match cli.post(format!("http://127.0.0.1:{mport}{path}")).header("x-console-internal", &mtok).header("x-console-member", member).json(&body).send().await {
                                Ok(r) => r.json::<Value>().await.unwrap_or(Value::Null),
                                Err(e) => json!({"ok": false, "err": e.to_string()}),
                            }
                        })
                    };
                    let heartbeat = |ids: Value| -> Value {
                        tauri::async_runtime::block_on(async {
                            match cli.post(format!("http://127.0.0.1:{mport}/internal/heartbeat")).header("x-console-internal", &mtok).json(&json!({"roster": ids})).send().await {
                                Ok(r) => r.json::<Value>().await.unwrap_or(Value::Null),
                                Err(e) => json!({"ok": false, "err": e.to_string()}),
                            }
                        })
                    };

                    // 0) 桌面端未注册前：业务不能假成功
                    let before = post_admin("/api/media_call", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "BV1xx411c7mD"}}));
                    emit("bridge-before-register-no-identity", json!({"ok": before.get("ok"), "code": before.get("code")}));

                    // 1) 真实注册命令：把本进程控制通道地址/令牌交给 console-media
                    let reg = tauri::async_runtime::block_on(media_register_bridge(app.clone(), app.state::<crate::BackendState>()));
                    emit("bridge-register", match reg { Ok(v) => v, Err(e) => json!({"ok": false, "err": e}) });
                    let health = get("/health");
                    emit("bridge-health-after-register", json!({"desktopRegistered": health.get("desktopRegistered")}));

                    // 2) 媒体页同款管理接口写配置：bili 启用 + alpha 全部 P1 权限；douyin 启用 + 只给 beta 只读
                    let cfg = post_admin("/api/config", json!({"platforms": {
                        "bili": {"enabled": true, "members": {"alpha": {"permissions": {"public_browse": "allow", "page_control": "allow", "interact": "allow"}}}},
                        "douyin": {"enabled": true, "members": {"beta": {"permissions": {"public_browse": "allow"}}}}
                    }}));
                    emit("bridge-config", json!({"ok": cfg.get("ok"), "warning": cfg.get("warning").cloned(), "biliOperator": cfg.pointer("/instances/bili/operator"), "douyinAlive": cfg.pointer("/instances/douyin/alive")}));
                    let si = get("/api/instances");
                    emit("bridge-instances", json!({"ok": si.get("ok"), "biliAlive": si.pointer("/instances/bili/alive"), "biliUrl": si.pointer("/instances/bili/url"), "douyinAlive": si.pointer("/instances/douyin/alive")}));

                    // 3) 账号未确认前：成员调用一律 account-unconfirmed（不假成功）
                    let un = call_member("alpha", "/api/media_call", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "BV1xx411c7mD"}}));
                    emit("bridge-bili-before-confirm", json!({"ok": un.get("ok"), "code": un.get("code")}));
                    // 4) 账号探测（系统管理员只读）：真实桌面在合成页面里执行固定 nav 脚本 → 得到合成账号 10001
                    let probe_b = post_admin("/api/instance/probe_account", json!({"platform": "bili"}));
                    emit("bridge-bili-probe", json!({"ok": probe_b.get("ok"), "accountId": probe_b.get("accountId"), "name": probe_b.get("name"), "code": probe_b.get("code")}));
                    // 5) 管理员点「确认当前账号」
                    let conf_b = post_admin("/api/instance/confirm_account", json!({"platform": "bili"}));
                    emit("bridge-bili-confirm", json!({"ok": conf_b.get("ok"), "accountId": conf_b.get("accountId"), "code": conf_b.get("code")}));

                    // 6) B 站只读三项（经真实桌面桥在合成站点执行固定脚本）
                    let id_b = call_member("alpha", "/api/media_call", json!({"platform": "bili", "op": "account_identity"}));
                    emit("bridge-bili-identity", json!({"ok": id_b.get("ok"), "accountId": id_b.pointer("/data/accountId"), "name": id_b.pointer("/data/name"), "source": id_b.get("source"), "code": id_b.get("code")}));
                    let vd_b = call_member("alpha", "/api/media_call", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "BV1xx411c7mD"}}));
                    emit("bridge-bili-video-detail", json!({"ok": vd_b.get("ok"), "title": vd_b.pointer("/data/title"), "owner": vd_b.pointer("/data/owner/name"), "reply": vd_b.pointer("/data/stat/reply"), "contentId": vd_b.get("contentId"), "code": vd_b.get("code")}));
                    let c1 = call_member("alpha", "/api/media_call", json!({"platform": "bili", "op": "comments_list", "args": {"bvid": "BV1xx411c7mD", "limit": 2}}));
                    let c2 = call_member("alpha", "/api/media_call", json!({"platform": "bili", "op": "comments_list", "args": {"bvid": "BV1xx411c7mD", "limit": 2, "cursor": "1"}}));
                    emit("bridge-bili-comments-page1", json!({"ok": c1.get("ok"), "n": c1.pointer("/data/items").and_then(|v| v.as_array()).map(|a| a.len()), "cursor": c1.get("cursor"), "first": c1.pointer("/data/items/0/message"), "code": c1.get("code")}));
                    emit("bridge-bili-comments-page2", json!({"ok": c2.get("ok"), "n": c2.pointer("/data/items").and_then(|v| v.as_array()).map(|a| a.len()), "cursor": c2.get("cursor"), "first": c2.pointer("/data/items/0/message"), "code": c2.get("code")}));
                    // 不存在的作品：如实失败，不带假数据
                    let miss = call_member("alpha", "/api/media_call", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "BV1xx411c7mX"}}));
                    emit("bridge-bili-missing-work", json!({"ok": miss.get("ok"), "code": miss.get("code"), "hasData": miss.get("data").map(|d| !d.is_null()).unwrap_or(false)}));

                    // 7) 越权：beta 没在 bili 授权；alpha 没在 douyin 授权
                    let deny1 = call_member("beta", "/api/media_call", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "BV1xx411c7mD"}}));
                    let deny2 = call_member("alpha", "/api/media_call", json!({"platform": "douyin", "op": "video_detail", "args": {"itemId": "7123456789012345678"}}));
                    emit("bridge-cross-member", json!({"betaOnBili": deny1.get("code"), "alphaOnDouyin": deny2.get("code")}));

                    // 8) 抖音：DOM 提取（合成页面带 data-e2e 结构）
                    let probe_d = post_admin("/api/instance/probe_account", json!({"platform": "douyin"}));
                    let conf_d = post_admin("/api/instance/confirm_account", json!({"platform": "douyin"}));
                    emit("bridge-douyin-probe-confirm", json!({"probeOk": probe_d.get("ok"), "probeId": probe_d.get("accountId"), "confirmOk": conf_d.get("ok"), "probeCode": probe_d.get("code")}));
                    let vd_d = call_member("beta", "/api/media_call", json!({"platform": "douyin", "op": "video_detail", "args": {"itemId": "7123456789012345678"}}));
                    emit("bridge-douyin-video-detail", json!({"ok": vd_d.get("ok"), "title": vd_d.pointer("/data/title"), "owner": vd_d.pointer("/data/owner/name"), "like": vd_d.pointer("/data/stat/like"), "source": vd_d.get("source"), "code": vd_d.get("code")}));
                    let cd = call_member("beta", "/api/media_call", json!({"platform": "douyin", "op": "comments_list", "args": {"itemId": "7123456789012345678", "limit": 10}}));
                    emit("bridge-douyin-comments", json!({"ok": cd.get("ok"), "n": cd.pointer("/data/items").and_then(|v| v.as_array()).map(|a| a.len()), "first": cd.pointer("/data/items/0/message"), "code": cd.get("code")}));

                    // 9) 页面观察（真实 /api/browser_control → 桌面 snapshot 模板）
                    let snap_b = call_member("alpha", "/api/browser_control", json!({"platform": "bili", "action": "snapshot"}));
                    emit("bridge-browser-snapshot-bili", json!({"ok": snap_b.get("ok"), "title": snap_b.pointer("/data/title"), "nodes": snap_b.pointer("/data/nodes").and_then(|v| v.as_array()).map(|a| a.len()), "code": snap_b.get("code")}));
                    // beta 在 douyin 只有 public_browse，没有 page_control → 快照被拒
                    let snap_deny = call_member("beta", "/api/browser_control", json!({"platform": "douyin", "action": "snapshot"}));
                    emit("bridge-browser-snapshot-douyin-no-perm", json!({"ok": snap_deny.get("ok"), "code": snap_deny.get("code")}));
                    // 手动接管后 AI 一律被拒；归还后旧命令失效
                    let lease_before = snap_b.get("leaseVersion").and_then(|v| v.as_u64()).unwrap_or(0);
                    let epoch_before = snap_b.get("pageEpoch").and_then(|v| v.as_u64()).unwrap_or(0);
                    let to = post_admin("/api/instance/takeover", json!({"platform": "bili"}));
                    let while_to = call_member("alpha", "/api/media_call", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "BV1xx411c7mD"}}));
                    emit("bridge-takeover", json!({"ok": to.get("ok"), "operator": to.pointer("/instance/operator"), "aiWhileHuman": while_to.get("code")}));
                    let gb = post_admin("/api/instance/give_back", json!({"platform": "bili"}));
                    let stale = call_member("alpha", "/api/browser_control", json!({"platform": "bili", "action": "snapshot", "leaseVersion": lease_before, "pageEpoch": epoch_before}));
                    emit("bridge-give-back", json!({"ok": gb.get("ok"), "operator": gb.pointer("/instance/operator"), "leaseVersion": gb.pointer("/instance/leaseVersion"), "oldCommand": stale.get("code")}));

                    // 10) 值班成员：真实配置写入（花名册来自真实 heartbeat；此探针未起办公室 → 未知名册拒绝）
                    let duty_unknown = post_admin("/api/config", json!({"platforms": {"bili": {"dutyMember": "alpha"}}}));
                    emit("bridge-duty-roster-unknown", json!({"ok": duty_unknown.get("ok"), "code": duty_unknown.get("code")}));
                    let _ = heartbeat(json!(["alpha", "beta"]));
                    let duty_set = post_admin("/api/config", json!({"platforms": {"bili": {"dutyMember": "alpha"}}}));
                    let g1 = get("/api/config");
                    emit("bridge-duty-set", json!({"ok": duty_set.get("ok"), "configured": g1.pointer("/platforms/bili/dutyMember"), "effective": g1.pointer("/duties/bili/member")}));
                    // 换班：显式改 beta
                    let duty_switch = post_admin("/api/config", json!({"platforms": {"bili": {"dutyMember": "beta"}}}));
                    let g2 = get("/api/config");
                    emit("bridge-duty-switch", json!({"ok": duty_switch.get("ok"), "configured": g2.pointer("/platforms/bili/dutyMember"), "effective": g2.pointer("/duties/bili/member")}));
                    // 成员失效：花名册心跳里不再有 beta → 生效值班为空，不兜底
                    let _ = heartbeat(json!(["alpha"]));
                    let g3 = get("/api/config");
                    emit("bridge-duty-member-gone", json!({"configured": g3.pointer("/platforms/bili/dutyMember"), "effective": g3.pointer("/duties/bili/member"), "reason": g3.pointer("/duties/bili/reason")}));
                    // 换 alpha 并取消；非法 ghost 拒绝
                    let _ = heartbeat(json!(["alpha", "beta"]));
                    let _ = post_admin("/api/config", json!({"platforms": {"bili": {"dutyMember": "alpha"}}}));
                    let bad = post_admin("/api/config", json!({"platforms": {"bili": {"dutyMember": "ghost"}}}));
                    let clear = post_admin("/api/config", json!({"platforms": {"bili": {"dutyMember": null}}}));
                    let g4 = get("/api/config");
                    emit("bridge-duty-invalid-and-clear", json!({"ghostOk": bad.get("ok"), "ghostCode": bad.get("code"), "clearOk": clear.get("ok"), "configured": g4.pointer("/platforms/bili/dutyMember"), "effective": g4.pointer("/duties/bili/member")}));
                    // 落盘文件里保留最后一次显式设置：重新设为 alpha 后读 config.json
                    let _ = post_admin("/api/config", json!({"platforms": {"bili": {"dutyMember": "alpha"}}}));
                    let disk = std::fs::read_to_string(mroot.join("media").join("config.json")).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()).unwrap_or(Value::Null);
                    emit("bridge-duty-persisted", json!({"biliDutyOnDisk": disk.pointer("/platforms/bili/dutyMember"), "biliEnabledOnDisk": disk.pointer("/platforms/bili/enabled")}));

                    // 11) 撤权：撤掉 beta 在 douyin 的全部权限 → 立刻 policy-deny
                    let revoke = post_admin("/api/config", json!({"platforms": {"douyin": {"members": {"beta": null}}}}));
                    let gone = call_member("beta", "/api/media_call", json!({"platform": "douyin", "op": "video_detail", "args": {"itemId": "7123456789012345678"}}));
                    emit("bridge-revoke", json!({"ok": revoke.get("ok"), "afterRevoke": gone.get("code")}));

                    if let Some(c) = mchild.as_mut() { let _ = c.kill(); let _ = c.wait(); }
                    emit("bridge-svc-stopped", json!({"ok": true}));
                } else if let Some(c) = mchild.as_mut() { let _ = c.kill(); let _ = c.wait(); }
            }
        } else {
            emit("bridge-skipped", json!({"reason": "未设置 MEDIA_BIN 或文件不存在（只做纯 Tauri 自测，不跑桥接部分）"}));
        }
        // 销毁：两个实例独立关闭；数据目录保留
        let d1 = destroy_instance(&app, "bili");
        let d2 = destroy_instance(&app, "douyin");
        std::thread::sleep(Duration::from_millis(1200));
        emit("destroy", json!({"bili": d1.is_ok(), "douyin": d2.is_ok(), "aliveBili": app.get_webview("media-bili").is_some(), "aliveDouyin": app.get_webview("media-douyin").is_some(), "dirsKept": [root.join("media").join("bili").join("webview").exists(), root.join("media").join("douyin").join("webview").exists()]}));
        let _ = std::fs::write(root.join("selftest-report.json"), serde_json::to_string_pretty(&report).unwrap_or_default());
        eprintln!("[uc-media-selftest] DONE");
        std::thread::sleep(Duration::from_millis(300));
        std::process::exit(0);
    });
}

// ============================================================================
// 回环控制通道：极简 HTTP/1.1（仅 POST /cmd、GET /health；只绑 127.0.0.1；令牌比对）
// ============================================================================
mod control_server {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    pub fn serve(app: tauri::AppHandle, port: u16, token: String, data_root: String) {
        let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) else {
            eprintln!("[uc-media] 控制通道绑定失败 127.0.0.1:{port}");
            return;
        };
        for conn in listener.incoming() {
            let Ok(mut stream) = conn else { continue };
            let (app, token, data_root) = (app.clone(), token.clone(), data_root.clone());
            std::thread::spawn(move || {
                let _ = handle(&mut stream, &app, &token, &data_root);
            });
        }
    }

    fn respond(stream: &mut TcpStream, status: u16, body: &Value) {
        let s = body.to_string();
        let reason = match status { 200 => "OK", 400 => "Bad Request", 401 => "Unauthorized", 404 => "Not Found", _ => "OK" };
        let head = format!("HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", s.len());
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(s.as_bytes());
        let _ = stream.flush();
    }

    fn handle(stream: &mut TcpStream, app: &tauri::AppHandle, token: &str, data_root: &str) -> std::io::Result<()> {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let mut buf = Vec::new();
        let mut tmp = [0u8; 8192];
        let mut need: Option<usize> = None;
        loop {
            let n = stream.read(&mut tmp)?;
            if n == 0 { break; }
            buf.extend_from_slice(&tmp[..n]);
            if need.is_none() {
                if let Some(pos) = find(&buf, b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                    let cl = head.lines().find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        if k.eq_ignore_ascii_case("content-length") { v.trim().parse::<usize>().ok() } else { None }
                    }).unwrap_or(0);
                    need = Some(pos + 4 + cl);
                }
            }
            if let Some(n) = need { if buf.len() >= n { break; } }
            if buf.len() > 2 * 1024 * 1024 { break; }
        }
        let Some(pos) = find(&buf, b"\r\n\r\n") else { return Ok(()); };
        let head = String::from_utf8_lossy(&buf[..pos]).to_string();
        let mut first = head.lines().next().unwrap_or("").split_whitespace();
        let method = first.next().unwrap_or("").to_string();
        let path = first.next().unwrap_or("").to_string();
        let body = &buf[pos + 4..];
        if path == "/health" {
            respond(stream, 200, &json!({"ok": true, "service": "uc-media-instances"}));
            return Ok(());
        }
        if path != "/cmd" || method != "POST" {
            respond(stream, 404, &json!({"ok": false, "code": "not-found"}));
            return Ok(());
        }
        let b: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let got = b.get("token").and_then(|v| v.as_str()).unwrap_or("");
        let ok = got.len() == token.len() && got.bytes().zip(token.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0;
        if !ok {
            respond(stream, 401, &json!({"ok": false, "code": "unauthorized"}));
            return Ok(());
        }
        let cmd = b.get("cmd").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let args = b.get("args").cloned().unwrap_or(Value::Null);
        let (status, out) = dispatch(app, data_root, &cmd, &args);
        respond(stream, status, &out);
        Ok(())
    }

    pub(super) fn parse_eval_timeout(args: &Value) -> Duration {
        let ms = args
            .get("timeoutMs")
            .and_then(|v| v.as_u64())
            .map(|ms| ms.clamp(1_000, 38_000))
            .unwrap_or(10_000);
        Duration::from_millis(ms)
    }

    fn dispatch(app: &tauri::AppHandle, data_root: &str, cmd: &str, args: &Value) -> (u16, Value) {
        let root = std::path::PathBuf::from(data_root);
        let platform = args.get("platform").and_then(|v| v.as_str()).unwrap_or("").to_string();
        match cmd {
            "instances" => (200, json!({"ok": true, "data": instances_value()})),
            "ensure" => match ensure_instance(app, &root, &platform) {
                Ok(i) => (200, json!({"ok": true, "data": {"platform": platform, "alive": i.alive}})),
                Err(e) => (200, json!({"ok": false, "code": "ensure-failed", "error": e})),
            },
            "destroy" => match destroy_instance(app, &platform) {
                Ok(()) => (200, json!({"ok": true, "data": {"platform": platform, "alive": false, "dataKept": true}})),
                Err(e) => (200, json!({"ok": false, "code": "destroy-failed", "error": e})),
            },
            "eval" => {
                let script = args.get("script").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let eval_timeout = parse_eval_timeout(args);
                let label = match instance_label(&platform) { Ok(l) => l, Err(e) => return (200, json!({"ok": false, "code": "bad-args", "error": e})) };
                let current = current_url(&platform).unwrap_or_default();
                if !tauri::Url::parse(&current).is_ok_and(|u| platform_page(&platform, &u) || synthetic_page(&u)) {
                    return (200, json!({"ok":false,"code":"page-not-allowed","error":"页面不属于当前媒体平台"}));
                }
                // 用 CDP Runtime.evaluate + awaitPromise：平台只读适配器是 async IIFE（fetch），ExecuteScript 不等 Promise。
                #[cfg(target_os = "windows")]
                {
                    let _ = &label;
                    match platform_engine::cdp_with_timeout(app, label, "Runtime.evaluate", json!({"expression": script, "awaitPromise": true, "returnByValue": true}), eval_timeout) {
                        Ok(raw) => {
                            let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
                            if let Some(ex) = v.get("exceptionDetails") {
                                let desc = ex.pointer("/exception/description").and_then(|x| x.as_str()).unwrap_or("页面脚本抛出异常").to_string();
                                (200, json!({"ok": false, "code": "eval-failed", "error": desc}))
                            } else if let Some(val) = v.pointer("/result/value") {
                                // CDP returnByValue：同步模板返回字符串；async 适配器 IIFE 直接 resolve 出对象 → 统一转成字符串交给 parse_eval_result
                                let s = match val.as_str() {
                                    Some(x) => x.to_string(),
                                    None => serde_json::to_string(val).unwrap_or_default(),
                                };
                                (200, json!({"ok": true, "data": {"result": s}}))
                            } else {
                                (200, json!({"ok": false, "code": "eval-failed", "error": format!("脚本没有返回字符串结果：{}", raw.chars().take(200).collect::<String>())}))
                            }
                        }
                        Err(e) => { let code = if e.starts_with("instance-not-running") { "instance-not-running" } else { "eval-failed" }; (200, json!({"ok": false, "code": code, "error": e})) }
                    }
                }
                #[cfg(not(target_os = "windows"))]
                { let _ = (label, script); (200, json!({"ok": false, "code": "unsupported", "error": "only windows in P1"})) }
            }
            "snapshot" => {
                let label = match instance_label(&platform) { Ok(l) => l, Err(e) => return (200, json!({"ok": false, "code": "bad-args", "error": e})) };
                let ax_limit = args.get("axLimit").and_then(|v| v.as_u64()).unwrap_or(120).clamp(1, 200) as usize;
                // 宿主内置固定只读模板：只列首屏已挂载的可交互/标题元素，不滚动、不点击、不派发事件；
                // 并额外通过 CDP Accessibility.getFullAXTree 提取精简原生无障碍控件树（穿透 Shadow DOM，带 backendNodeId）。
                let template = r#"(function(){var __r;try{var uniq=function(s){try{return document.querySelectorAll(s).length===1?s:'';}catch(_){return '';}};var pickSel=function(e){if(e.id){var s=uniq('#'+CSS.escape(e.id));if(s)return s;}var e2e=e.getAttribute('data-e2e');if(e2e){var s=uniq('[data-e2e='+JSON.stringify(e2e)+']');if(s)return s;}var tid=e.getAttribute('data-testid');if(tid){var s=uniq('[data-testid='+JSON.stringify(tid)+']');if(s)return s;}var nm=e.getAttribute('name');if(nm){var s=uniq(e.tagName.toLowerCase()+'[name='+JSON.stringify(nm)+']');if(s)return s;}return '';};var els=document.querySelectorAll('h1,h2,[role=heading],button,[role=button],[role=tab],a,input:not([type=file]),textarea,select,[role=textbox],[contenteditable="true"],[role=list]');var nodes=[];for(var i=0;i<els.length&&nodes.length<100;i++){var e=els[i];var r=e.getBoundingClientRect();if(r.width<=0||r.height<=0)continue;var role=e.getAttribute('role')||(e.isContentEditable?'textbox':e.tagName.toLowerCase());var name=String(e.getAttribute('aria-label')||e.getAttribute('placeholder')||e.textContent||'').trim().slice(0,120);nodes.push({role:role,name:name,selector:pickSel(e),rect:[Math.round(r.x),Math.round(r.y),Math.round(r.width),Math.round(r.height)],center:[Math.round(r.x+r.width/2),Math.round(r.y+r.height/2)]});}var files=[];var fins=document.querySelectorAll('input[type=file]');for(var j=0;j<fins.length&&j<12;j++){var f=fins[j];files.push({accept:String(f.accept||'').slice(0,120),disabled:!!f.disabled,files:f.files?f.files.length:0,selector:pickSel(f)});}__r=JSON.stringify({url:location.href,title:document.title,state:document.readyState,viewport:[window.innerWidth,window.innerHeight],scrollY:Math.round(window.scrollY),nodes:nodes,fileInputs:files});}catch(e){__r=JSON.stringify({error:String(e)});}return __r;})()"#.to_string();
                #[cfg(target_os = "windows")]
                match platform_engine::eval_script(app, label, template) {
                    Ok(raw) => {
                        let mut parsed = parse_script_json(&raw);
                        if parsed.get("error").is_some() {
                            (200, json!({"ok": false, "code": "snapshot-failed", "error": parsed["error"]}))
                        } else if parsed.is_null() {
                            let excerpt: String = raw.chars().take(240).collect();
                            (200, json!({"ok": false, "code": "snapshot-parse-failed", "error": format!("快照脚本返回无法解析：{excerpt}")}))
                        } else {
                            match platform_engine::cdp(app, label, "Accessibility.getFullAXTree", json!({})) {
                                Ok(ax_raw) => {
                                    let ax_v: Value = serde_json::from_str(&ax_raw).unwrap_or(Value::Null);
                                    let raw_nodes = ax_v.get("nodes").and_then(Value::as_array).map(|a| a.as_slice()).unwrap_or(&[]);
                                    let compact = compact_ax_tree(raw_nodes, ax_limit);
                                    let count = compact.len();
                                    if let Some(o) = parsed.as_object_mut() {
                                        o.insert("axTree".into(), Value::Array(compact));
                                        o.insert("axCount".into(), json!(count));
                                    }
                                }
                                Err(e) => {
                                    if let Some(o) = parsed.as_object_mut() {
                                        o.insert("axTree".into(), json!([]));
                                        o.insert("axError".into(), json!(e));
                                    }
                                }
                            }
                            (200, json!({"ok": true, "data": parsed}))
                        }
                    }
                    Err(e) => { let code = if e.starts_with("instance-not-running") { "instance-not-running" } else { "snapshot-failed" }; (200, json!({"ok": false, "code": code, "error": e})) }
                }
                #[cfg(not(target_os = "windows"))]
                { let _ = (template, ax_limit); (200, json!({"ok": false, "code": "unsupported", "error": "only windows in P1"})) }
            }
            "screenshot" => {
                let label = match instance_label(&platform) { Ok(l) => l, Err(e) => return (200, json!({"ok": false, "code": "bad-args", "error": e})) };
                let shots = root.join("media").join("cache").join("shots");
                if let Err(e) = std::fs::create_dir_all(&shots) { return (200, json!({"ok": false, "code": "capture-failed", "error": e.to_string()})); }
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
                let file = format!("{platform}-{now}.png");
                let path = shots.join(&file);
                #[cfg(target_os = "windows")]
                match platform_engine::capture_png(app, label, &path.to_string_lossy()) {
                    Ok(()) => {
                        let raw = std::fs::read(&path).unwrap_or_default();
                        let bytes = raw.len();
                        // dataBase64 仅供 console-media 签发截图记录后按成员取回（不直接回给模型）
                        let b64 = { use base64::Engine as _; base64::engine::general_purpose::STANDARD.encode(&raw) };
                        let (w, h) = { let mut i = 16usize; let mut dims = (0u32, 0u32); if raw.len() >= 24 && raw.starts_with(&[0x89, b'P', b'N', b'G']) { dims = (u32::from_be_bytes([raw[i], raw[i+1], raw[i+2], raw[i+3]]), u32::from_be_bytes([raw[i+4], raw[i+5], raw[i+6], raw[i+7]])); } i = 0; let _ = i; dims };
                        (200, json!({"ok": true, "data": {"format": "png", "bytes": bytes, "width": w, "height": h, "capturedAt": now, "file": file, "fresh": bytes > 0, "dataBase64": b64}}))
                    }
                    Err(e) => { let code = if e.starts_with("instance-not-running") { "instance-not-running" } else { "capture-failed" }; (200, json!({"ok": false, "code": code, "error": e})) }
                }
                #[cfg(not(target_os = "windows"))]
                { let _ = (label, path, file, now); (200, json!({"ok": false, "code": "unsupported", "error": "only windows in P1"})) }
            }
            "page_action" => {
                let label = match instance_label(&platform) { Ok(l) => l, Err(e) => return (200, json!({"ok": false, "code": "bad-args", "error": e})) };
                let cur = current_url(&platform).unwrap_or_default();
                let synthetic = tauri::Url::parse(&cur).is_ok_and(|u| synthetic_page(&u) && u.path().starts_with("/__synthetic/"));
                let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
                let params = args.get("params").cloned().unwrap_or(Value::Null);
                // 受限真实页动作：只对已放行的媒体实例、且仅白名单动作生效（授权/分区/暂停/接管由 console-media 先裁决；
                // 这里再兜一层：真实页面只接受本模块识别的动作与参数，绝不执行任意脚本）。
                let real_allowed = matches!(action, "chat_attachment" | "click" | "type" | "press" | "scroll" | "hover" | "drag" | "wait" | "navigate" | "upload");
                if !synthetic && !real_allowed {
                    return (200, json!({"ok": false, "code": "real-page-action-disabled", "error": "P1 的页面点击/输入只在本地合成页面验证；真实平台页面动作未开放，请在接管后由用户手动操作"}));
                }
                if real_allowed && !synthetic {
                    return real_page_action(app, &label, &platform, action, &params);
                }
                let sel = params.get("selector").and_then(|v| v.as_str()).unwrap_or("");
                let sel_js = serde_json::to_string(sel).unwrap_or_else(|_| "\"\"".into());
                let js = match action {
                    "click" => format!("(function(){{var e=document.querySelector({sel_js});if(!e)return JSON.stringify({{ok:false,error:'selector-not-found'}});if(typeof e.click!=='function')return JSON.stringify({{ok:false,error:'not-clickable'}});e.click();return JSON.stringify({{ok:true,performed:'click',selector:{sel_js},observed:document.querySelector({sel_js})!==null}});}})()"),
                    "type" => {
                        let text_js = serde_json::to_string(params.get("text").and_then(|v| v.as_str()).unwrap_or("")).unwrap_or_else(|_| "\"\"".into());
                        format!("(function(){{var e=document.querySelector({sel_js});if(!e)return JSON.stringify({{ok:false,error:'selector-not-found'}});if(!('value' in e))return JSON.stringify({{ok:false,error:'not-editable'}});e.focus();try{{var d=Object.getOwnPropertyDescriptor(e.tagName==='TEXTAREA'?HTMLTextAreaElement.prototype:HTMLInputElement.prototype,'value');d.set.call(e,{text_js});}}catch(_){{e.value={text_js};}}e.dispatchEvent(new Event('input',{{bubbles:true}}));return JSON.stringify({{ok:true,performed:'type',readBack:String(e.value)}});}})()")
                    }
                    "scroll" => {
                        let dy = params.get("deltaY").and_then(|v| v.as_i64()).unwrap_or(0);
                        format!("(function(){{window.scrollBy(0,{dy});return JSON.stringify({{ok:true,performed:'scroll',scrollY:Math.round(window.scrollY)}});}})()")
                    }
                    other => return (200, json!({"ok": false, "code": "unsupported-action", "error": format!("P1 合成页面动作未实现：{other}")})),
                };
                #[cfg(target_os = "windows")]
                match platform_engine::eval_script(app, label, js) {
                    Ok(raw) => {
                        let parsed = parse_script_json(&raw);
                        if parsed.get("ok").and_then(|v| v.as_bool()) == Some(true) { (200, json!({"ok": true, "data": parsed})) }
                        else { (200, json!({"ok": false, "code": "page-action-failed", "error": parsed.get("error").and_then(|v| v.as_str()).unwrap_or("动作未生效").to_string()})) }
                    }
                    Err(e) => (200, json!({"ok": false, "code": "page-action-failed", "error": e})),
                }
                #[cfg(not(target_os = "windows"))]
                { let _ = (label, js); (200, json!({"ok": false, "code": "unsupported", "error": "only windows in P1"})) }
            }
            other => (200, json!({"ok": false, "code": "unknown-cmd", "error": format!("未知命令：{other}")})),
        }
    }

    pub fn call_for_test(app: &tauri::AppHandle, data_root: &str, cmd: &str, args: &Value) -> (u16, Value) {
        dispatch(app, data_root, cmd, args)
    }

    fn sel_rect_script(sel: &str) -> String {
        let sel_js = serde_json::to_string(sel).unwrap_or_else(|_| "\"\"".into());
        format!(r#"(function(){{try{{var e=document.querySelector({sel_js});if(!e)return JSON.stringify({{ok:false,code:'selector-not-found'}});var r=e.getBoundingClientRect();if(r.width<=0||r.height<=0)return JSON.stringify({{ok:false,code:'element-not-visible'}});if(r.top<0||r.bottom>window.innerHeight||r.left<0||r.right>window.innerWidth){{e.scrollIntoView({{block:'center',inline:'center',behavior:'instant'}});r=e.getBoundingClientRect();}}return JSON.stringify({{ok:true,x:Math.round(r.left+r.width/2),y:Math.round(r.top+r.height/2),tag:e.tagName.toLowerCase(),disabled:!!e.disabled}});}}catch(e){{return JSON.stringify({{ok:false,code:'page-exception',error:String(e)}});}}}})()"#)
    }

    /// 裁剪 CDP Accessibility.getFullAXTree 原始节点为紧凑可交互控件树（穿透 Shadow DOM，带 backendNodeId）。
    pub(crate) fn compact_ax_tree(raw_nodes: &[Value], limit: usize) -> Vec<Value> {
        use std::collections::HashMap;
        let mut parent_of: HashMap<&str, &str> = HashMap::with_capacity(raw_nodes.len());
        for n in raw_nodes {
            if let (Some(id), Some(pid)) = (n.get("nodeId").and_then(Value::as_str), n.get("parentId").and_then(Value::as_str)) {
                parent_of.insert(id, pid);
            }
        }
        let depth_of = |start: &str| -> usize {
            let mut d = 0usize;
            let mut cur = start;
            while let Some(&p) = parent_of.get(cur) {
                d += 1;
                if d >= 24 { break; }
                cur = p;
            }
            d
        };
        let mut out = Vec::new();
        for n in raw_nodes {
            if out.len() >= limit { break; }
            if n.get("ignored").and_then(Value::as_bool) == Some(true) { continue; }
            let role = n.pointer("/role/value").and_then(Value::as_str).unwrap_or("");
            let keep = matches!(
                role,
                "button" | "link" | "textbox" | "searchbox" | "combobox" | "tab" | "tabpanel"
                | "menuitem" | "menuitemcheckbox" | "menuitemradio" | "checkbox" | "radio"
                | "switch" | "slider" | "spinbutton" | "option" | "listbox" | "heading"
                | "dialog" | "alertdialog" | "treeitem"
            );
            if !keep { continue; }
            let Some(bid) = n.get("backendDOMNodeId").and_then(Value::as_u64).filter(|x| *x > 0) else { continue; };
            let name: String = n.pointer("/name/value").and_then(Value::as_str).unwrap_or("").trim().chars().take(120).collect();
            let val: String = n.pointer("/value/value").and_then(Value::as_str).unwrap_or("").trim().chars().take(80).collect();
            if name.is_empty() && val.is_empty() && !matches!(role, "textbox" | "searchbox" | "combobox" | "slider" | "spinbutton" | "checkbox" | "radio" | "switch") {
                continue;
            }
            let mut states: Vec<&str> = Vec::new();
            if let Some(props) = n.get("properties").and_then(Value::as_array) {
                for p in props {
                    let pname = p.get("name").and_then(Value::as_str).unwrap_or("");
                    let pval = p.pointer("/value/value");
                    let truthy = pval == Some(&Value::Bool(true)) || pval.and_then(Value::as_str) == Some("true");
                    if truthy && matches!(pname, "disabled" | "focused" | "expanded" | "selected" | "checked" | "readonly" | "required") {
                        states.push(pname);
                    }
                }
            }
            let depth = n.get("nodeId").and_then(Value::as_str).map(depth_of).unwrap_or(0);
            let mut item = json!({ "backendNodeId": bid, "role": role, "name": name, "depth": depth });
            if !val.is_empty() { item["value"] = json!(val); }
            if !states.is_empty() { item["states"] = json!(states); }
            out.push(item);
        }
        out
    }

    #[cfg(target_os = "windows")]
    fn cdp_backend_node_center(app: &tauri::AppHandle, label: &str, backend_node_id: u64) -> Result<(f64, f64), (String, String)> {
        let _ = platform_engine::cdp(app, label, "DOM.scrollIntoViewIfNeeded", json!({"backendNodeId": backend_node_id}));
        let quad_center = |q: &[Value]| -> Option<(f64, f64)> {
            if q.len() < 8 { return None; }
            let xs: Vec<f64> = [0, 2, 4, 6].iter().filter_map(|&i| q[i].as_f64()).collect();
            let ys: Vec<f64> = [1, 3, 5, 7].iter().filter_map(|&i| q[i].as_f64()).collect();
            if xs.len() != 4 || ys.len() != 4 { return None; }
            let min_x = xs.iter().cloned().fold(f64::INFINITY, f64::min);
            let max_x = xs.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
            let min_y = ys.iter().cloned().fold(f64::INFINITY, f64::min);
            let max_y = ys.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
            if max_x - min_x <= 0.5 || max_y - min_y <= 0.5 { return None; }
            Some((((min_x + max_x) / 2.0).round(), ((min_y + max_y) / 2.0).round()))
        };
        if let Ok(raw) = platform_engine::cdp(app, label, "DOM.getBoxModel", json!({"backendNodeId": backend_node_id})) {
            let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
            if let Some(q) = v.pointer("/model/content").and_then(Value::as_array) {
                if let Some(pt) = quad_center(q) { return Ok(pt); }
            }
        }
        if let Ok(raw) = platform_engine::cdp(app, label, "DOM.getContentQuads", json!({"backendNodeId": backend_node_id})) {
            let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
            if let Some(q) = v.pointer("/quads/0").and_then(Value::as_array) {
                if let Some(pt) = quad_center(q) { return Ok(pt); }
            }
        }
        Err(("element-not-visible".into(), format!("控件 #{backend_node_id} 不可见或已失效，请重新 snapshot")))
    }

    /// 受限真实页动作：动作只限 click/type/press/scroll/hover/drag/wait/navigate/upload；
    /// 其中需要真实指针的（click/hover/drag）通过 CDP Input.* 在页面坐标上派发；type 写入受控输入框并回读；
    /// press 仅白名单按键；scroll 只滚页面；wait 只等待；navigate 由服务端先校验平台域名；upload 只接受已授权的本机文件。
    /// 每个动作后都回读实际结果（URL/滚动位置/输入值/元素状态），不伪造成功。控制台 UI 层已由 console-media 裁决权限与接管状态。
    fn real_page_action(app: &tauri::AppHandle, label: &str, platform: &str, action: &str, params: &Value) -> (u16, Value) {
        let cur = current_url(platform).unwrap_or_default();
        if !tauri::Url::parse(&cur).is_ok_and(|u| platform_page(platform, &u)) {
            return (200, json!({"ok": false, "code": "page-not-allowed", "error": format!("当前页面不在该平台允许域名内：{cur}")}));
        }
        let sel = params.get("selector").and_then(|v| v.as_str()).unwrap_or("");
        let eval_json = |script: String| -> Value {
            #[cfg(target_os = "windows")]
            {
                match platform_engine::cdp(app, label, "Runtime.evaluate", json!({"expression": script, "awaitPromise": true, "returnByValue": true})) {
                    Ok(raw) => {
                        let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
                        if let Some(ex) = v.get("exceptionDetails") {
                            let d = ex.pointer("/exception/description").and_then(|x| x.as_str()).unwrap_or("页面脚本异常").to_string();
                            return json!({"ok": false, "code": "eval-failed", "error": d});
                        }
                        v.pointer("/result/value").cloned().unwrap_or(Value::Null)
                    }
                    Err(e) => json!({"ok": false, "code": if e.starts_with("instance-not-running") { "instance-not-running" } else { "eval-failed" }, "error": e}),
                }
            }
            #[cfg(not(target_os = "windows"))]
            { let _ = script; json!({"ok": false, "code": "unsupported", "error": "only windows"}) }
        };
        match action {
            "wait" => {
                let ms = params.get("ms").and_then(|v| v.as_u64()).unwrap_or(500).min(10_000);
                std::thread::sleep(Duration::from_millis(ms));
                (200, json!({"ok": true, "data": {"performed": "wait", "ms": ms, "url": current_url(platform).unwrap_or_default(), "observed": true}}))
            }
            "click" | "hover" | "drag" => {
                let bid = params.get("backendNodeId").and_then(|v| v.as_u64()).filter(|n| *n > 0);
                let target = if action == "drag" {
                    // 拖拽：从 (fromX,fromY) 到 (toX,toY) 的页面像素坐标（相对视口）。
                    let fx = params.get("fromX").and_then(|v| v.as_f64()).unwrap_or(-1.0);
                    let fy = params.get("fromY").and_then(|v| v.as_f64()).unwrap_or(-1.0);
                    let tx = params.get("toX").and_then(|v| v.as_f64()).unwrap_or(-1.0);
                    let ty = params.get("toY").and_then(|v| v.as_f64()).unwrap_or(-1.0);
                    if fx < 0.0 || fy < 0.0 || tx < 0.0 || ty < 0.0 { return (200, json!({"ok": false, "code": "bad-args", "error": "drag 需要非负 fromX/fromY/toX/toY（视口像素坐标）"})); }
                    json!({"x": fx, "y": fy, "toX": tx, "toY": ty})
                } else if let Some(node_id) = bid {
                    #[cfg(target_os = "windows")]
                    match cdp_backend_node_center(app, label, node_id) {
                        Ok((cx, cy)) => json!({"x": cx, "y": cy, "byCoord": true, "backendNodeId": node_id}),
                        Err((code, msg)) => return (200, json!({"ok": false, "code": code, "error": msg})),
                    }
                    #[cfg(not(target_os = "windows"))]
                    return (200, json!({"ok": false, "code": "unsupported", "error": "only windows"}));
                } else if !sel.trim().is_empty() {
                    let r = eval_json(sel_rect_script(sel));
                    if r.get("ok").and_then(|v| v.as_bool()) != Some(true) { return (200, json!({"ok": false, "code": r.get("code").cloned().unwrap_or(json!("selector-not-found")), "error": format!("目标不可操作：{r}")})); }
                    if action == "click" && r.get("disabled").and_then(|v| v.as_bool()) == Some(true) { return (200, json!({"ok": false, "code": "element-disabled", "error": "目标元素处于禁用状态"})); }
                    r
                } else {
                    let x = params.get("x").and_then(|v| v.as_f64()).unwrap_or(-1.0);
                    let y = params.get("y").and_then(|v| v.as_f64()).unwrap_or(-1.0);
                    if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 {
                        return (200, json!({"ok": false, "code": "bad-args", "error": format!("{action} 需要 backendNodeId、selector 或非负坐标 (x, y)")}));
                    }
                    json!({"x": x, "y": y, "byCoord": true})
                };
                let (x, y) = (target["x"].as_f64().unwrap_or(0.0), target["y"].as_f64().unwrap_or(0.0));
                let by_coord = target.get("byCoord").and_then(|v| v.as_bool()).unwrap_or(false);
                #[cfg(target_os = "windows")]
                {
                    let dispatch = |typ: &str, px: f64, py: f64, extra: Value| -> Result<(), String> {
                        let mut p = json!({"type": typ, "x": px, "y": py, "button": "left", "clickCount": 1});
                        if let Some(o) = p.as_object_mut() { if let Some(m) = extra.as_object() { for (k, v) in m { o.insert(k.clone(), v.clone()); } } }
                        platform_engine::cdp(app, label, "Input.dispatchMouseEvent", p).map(|_| ())
                    };
                    let moved = dispatch("mouseMoved", x, y, json!({}));
                    if let Err(e) = moved { return (200, json!({"ok": false, "code": "input-failed", "error": e})); }
                    if action == "hover" {
                        let observed = if by_coord { true } else { eval_json(sel_rect_script(sel)).get("ok").and_then(|v| v.as_bool()).unwrap_or(false) };
                        return (200, json!({"ok": true, "data": {"performed": "hover", "selector": sel, "at": [x, y], "observed": observed, "url": current_url(platform).unwrap_or_default()}}));
                    }
                    if action == "click" {
                        let _ = dispatch("mousePressed", x, y, json!({}));
                        let _ = dispatch("mouseReleased", x, y, json!({}));
                        std::thread::sleep(Duration::from_millis(180));
                        // 动作后回读：元素仍在 / 当前焦点 / 页面地址是否变化；不判定业务后果（由具体业务结果回读）。
                        let after = if by_coord {
                            eval_json("JSON.stringify({ok:true,url:location.href,title:document.title,active:document.activeElement&&document.activeElement.tagName})".into())
                        } else {
                            eval_json(format!(r#"(function(){{try{{var e=document.querySelector({sel_js});return JSON.stringify({{ok:true,stillThere:!!e,url:location.href,title:document.title,active:document.activeElement&&document.activeElement.tagName}});}}catch(e){{return JSON.stringify({{ok:false,error:String(e)}});}}}})()"#, sel_js = serde_json::to_string(sel).unwrap_or_else(|_| "\"\"".into())))
                        };
                        return (200, json!({"ok": true, "data": {"performed": "click", "selector": sel, "at": [x, y], "readBack": after, "note": "仅回读页面可见状态；业务是否生效须以平台结果为准"}}));
                    }
                    // drag：按下 → 分步移动 → 抬起
                    let (tx, ty) = (target["toX"].as_f64().unwrap_or(x), target["toY"].as_f64().unwrap_or(y));
                    let _ = dispatch("mousePressed", x, y, json!({}));
                    for i in 1..=6 {
                        let t = i as f64 / 6.0;
                        let _ = dispatch("mouseMoved", x + (tx - x) * t, y + (ty - y) * t, json!({"buttons": 1}));
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    let _ = dispatch("mouseReleased", tx, ty, json!({}));
                    std::thread::sleep(Duration::from_millis(120));
                    let after = eval_json("JSON.stringify({ok:true,url:location.href,title:document.title,active:document.activeElement&&document.activeElement.tagName})".into());
                    return (200, json!({"ok": true, "data": {"performed": "drag", "from": [x, y], "to": [tx, ty], "readBack": after}}));
                }
                #[cfg(not(target_os = "windows"))]
                { let _ = (x, y, target); (200, json!({"ok": false, "code": "unsupported", "error": "only windows"})) }
            }
            "type" => {
                let text = params.get("text").and_then(|v| v.as_str()).unwrap_or("");
                if text.chars().count() > 5000 { return (200, json!({"ok": false, "code": "bad-args", "error": "text 过长（上限 5000 字）"})); }
                let clear = params.get("clear").and_then(|v| v.as_bool()).unwrap_or(false);
                let bid = params.get("backendNodeId").and_then(|v| v.as_u64()).filter(|n| *n > 0);
                // 1) 传了 backendNodeId：走 CDP DOM.scrollIntoViewIfNeeded + DOM.focus（失败则点击中心聚焦）+ Input.insertText；
                // 2) 传了 selector 且是标准 INPUT/TEXTAREA：用原生 value setter + input 事件（兼容 React/Vue 受控组件）；
                // 3) 未传定位或目标是 contentEditable（如抖音 Slate / 富文本）：聚焦后走 CDP Input.insertText。
                let mut use_cdp = bid.is_some() || sel.trim().is_empty();
                if let Some(node_id) = bid {
                    #[cfg(target_os = "windows")]
                    {
                        let _ = platform_engine::cdp(app, label, "DOM.scrollIntoViewIfNeeded", json!({"backendNodeId": node_id}));
                        if platform_engine::cdp(app, label, "DOM.focus", json!({"backendNodeId": node_id})).is_err() {
                            match cdp_backend_node_center(app, label, node_id) {
                                Ok((cx, cy)) => {
                                    let _ = platform_engine::cdp(app, label, "Input.dispatchMouseEvent", json!({"type": "mouseMoved", "x": cx, "y": cy, "button": "left", "clickCount": 1}));
                                    let _ = platform_engine::cdp(app, label, "Input.dispatchMouseEvent", json!({"type": "mousePressed", "x": cx, "y": cy, "button": "left", "clickCount": 1}));
                                    let _ = platform_engine::cdp(app, label, "Input.dispatchMouseEvent", json!({"type": "mouseReleased", "x": cx, "y": cy, "button": "left", "clickCount": 1}));
                                    std::thread::sleep(Duration::from_millis(80));
                                }
                                Err((code, msg)) => return (200, json!({"ok": false, "code": code, "error": msg})),
                            }
                        }
                    }
                } else if !use_cdp {
                    let sel_js = serde_json::to_string(sel).unwrap_or_else(|_| "\"\"".into());
                    let text_js = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into());
                    let probe = format!(r#"(function(){{try{{var e=document.querySelector({sel_js});if(!e)return JSON.stringify({{ok:false,code:'selector-not-found'}});var tag=e.tagName;if(tag==='INPUT'||tag==='TEXTAREA'){{e.focus();var next={text_js};var clear={clear};var proto=tag==='TEXTAREA'?HTMLTextAreaElement.prototype:HTMLInputElement.prototype;var d=Object.getOwnPropertyDescriptor(proto,'value');var cur=clear?'':String(e.value||'');if(d&&d.set){{d.set.call(e,cur+next);}}else{{e.value=cur+next;}}e.dispatchEvent(new Event('input',{{bubbles:true}}));var v=String(e.value||'');return JSON.stringify({{ok:true,performed:'type',readBackLen:v.length,readBackMasked:v.replace(/./g,'*')}});}}if(e.isContentEditable){{e.focus();return JSON.stringify({{ok:true,cdp:true}});}}return JSON.stringify({{ok:false,code:'not-editable'}});}}catch(e){{return JSON.stringify({{ok:false,code:'type-failed',error:String(e)}});}}}})()"#, clear = if clear { "true" } else { "false" });
                    let r = eval_json(probe);
                    if r.get("cdp").and_then(|v| v.as_bool()) == Some(true) {
                        use_cdp = true;
                    } else if r.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                        return (200, json!({"ok": true, "data": r}));
                    } else {
                        return (200, json!({"ok": false, "code": r.get("code").cloned().unwrap_or(json!("type-failed")), "error": r.get("error").cloned().unwrap_or(json!("输入未生效"))}));
                    }
                }
                if use_cdp {
                    #[cfg(target_os = "windows")]
                    {
                        if clear {
                            let _ = platform_engine::cdp(app, label, "Input.dispatchKeyEvent", json!({"type": "rawKeyDown", "key": "a", "code": "KeyA", "windowsVirtualKeyCode": 65, "modifiers": 2}));
                            let _ = platform_engine::cdp(app, label, "Input.dispatchKeyEvent", json!({"type": "keyUp", "key": "a", "code": "KeyA", "windowsVirtualKeyCode": 65, "modifiers": 2}));
                            let _ = platform_engine::cdp(app, label, "Input.dispatchKeyEvent", json!({"type": "rawKeyDown", "key": "Backspace", "code": "Backspace", "windowsVirtualKeyCode": 8}));
                            let _ = platform_engine::cdp(app, label, "Input.dispatchKeyEvent", json!({"type": "keyUp", "key": "Backspace", "code": "Backspace", "windowsVirtualKeyCode": 8}));
                            std::thread::sleep(Duration::from_millis(60));
                        }
                        if !text.is_empty() {
                            if let Err(e) = platform_engine::cdp(app, label, "Input.insertText", json!({"text": text})) {
                                return (200, json!({"ok": false, "code": "type-failed", "error": e}));
                            }
                        }
                        std::thread::sleep(Duration::from_millis(80));
                        let after = eval_json(r#"(function(){var e=document.activeElement;var v=e?String(e.value!==undefined?e.value:(e.textContent||'')):'';return JSON.stringify({ok:true,performed:'type',via:'cdp-insertText',active:e&&e.tagName,readBackLen:v.length});})()"#.into());
                        return (200, json!({"ok": true, "data": after}));
                    }
                    #[cfg(not(target_os = "windows"))]
                    return (200, json!({"ok": false, "code": "unsupported", "error": "only windows"}));
                }
                (200, json!({"ok": false, "code": "type-failed", "error": "输入未生效"}))
            }
            "press" => {
                let key = params.get("key").and_then(|v| v.as_str()).unwrap_or("");
                let map: &[(&str, &str, &str, i64)] = &[("Enter", "Enter", "\r", 13), ("Escape", "Escape", "", 27), ("Tab", "Tab", "", 9), ("Backspace", "Backspace", "", 8), ("Delete", "Delete", "", 46), ("ArrowDown", "ArrowDown", "", 40), ("ArrowUp", "ArrowUp", "", 38), ("ArrowLeft", "ArrowLeft", "", 37), ("ArrowRight", "ArrowRight", "", 35)];
                let Some((_, code, text, vk)) = map.iter().find(|(k, _, _, _)| *k == key) else {
                    return (200, json!({"ok": false, "code": "bad-args", "error": "只允许 Enter/Escape/Tab/Backspace/Delete/ArrowUp/ArrowDown/ArrowLeft/ArrowRight"}));
                };
                #[cfg(target_os = "windows")]
                {
                    let mut down = json!({"type": "rawKeyDown", "key": key, "code": code, "windowsVirtualKeyCode": vk});
                    if !text.is_empty() { down["text"] = json!(text); }
                    let _ = platform_engine::cdp(app, label, "Input.dispatchKeyEvent", down);
                    let _ = platform_engine::cdp(app, label, "Input.dispatchKeyEvent", json!({"type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": vk}));
                    std::thread::sleep(Duration::from_millis(120));
                    let after = eval_json("JSON.stringify({ok:true,url:location.href,title:document.title})".into());
                    return (200, json!({"ok": true, "data": {"performed": "press", "key": key, "readBack": after}}));
                }
                #[cfg(not(target_os = "windows"))]
                { let _ = (code, text, vk); (200, json!({"ok": false, "code": "unsupported", "error": "only windows"})) }
            }
            "scroll" => {
                let dy = params.get("deltaY").and_then(|v| v.as_i64()).unwrap_or(0).clamp(-4000, 4000);
                let r = eval_json(format!("(function(){{try{{window.scrollBy(0,{dy});return JSON.stringify({{ok:true,performed:'scroll',scrollY:Math.round(window.scrollY),scrollHeight:document.documentElement.scrollHeight}});}}catch(e){{return JSON.stringify({{ok:false,error:String(e)}});}}}})()"));
                if r.get("ok").and_then(|v| v.as_bool()) == Some(true) { (200, json!({"ok": true, "data": r})) } else { (200, json!({"ok": false, "code": "scroll-failed", "error": r.get("error").cloned().unwrap_or(json!("滚动失败"))})) }
            }
            "navigate" => {
                let url = params.get("url").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                let u = match tauri::Url::parse(&url) { Ok(u) => u, Err(e) => return (200, json!({"ok": false, "code": "bad-args", "error": format!("地址不合法：{e}")})) };
                let host = u.host_str().unwrap_or("").to_ascii_lowercase();
                if !platform_page(platform, &u) {
                    return (200, json!({"ok": false, "code": "navigate-not-allowed", "error": format!("只允许该平台 https 域名内的导航：{host}")}));
                }
                let wv = match app.get_webview(label) { Some(w) => w, None => return (200, json!({"ok": false, "code": "instance-not-running", "error": "实例未运行"})) };
                match wv.navigate(u) { Ok(()) => (200, json!({"ok": true, "data": {"performed": "navigate", "url": url, "note": "已发起导航；页面就绪需再 wait/snapshot 确认"}})), Err(e) => (200, json!({"ok": false, "code": "navigate-failed", "error": e.to_string()})) }
            }
            "chat_attachment" | "upload" => {
                // 授权文件上传：只接受用户显式给出的本机文件绝对路径（由上层批准单绑定），存在且为普通文件且大小受限。
                // 不读取文件内容；通过 CDP DOM.setFileInputFiles 绑定到当前页面的文件输入框（需要 selector 指向 input[type=file]）。
                let path = params.get("path").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                if path.is_empty() || params.get("authorized").and_then(|v| v.as_bool()) != Some(true) {
                    return (200, json!({"ok": false, "code": "upload-not-authorized", "error": "上传需要批准单绑定并在参数中标记 authorized:true"}));
                }
                #[cfg(not(target_os="windows"))]
                return (200,json!({"ok":false,"code":"upload-unavailable"}));
                #[cfg(target_os="windows")]
                {
                    let reject = |code:&str| (200,json!({"ok":false,"code":code}));
                    let chat=action=="chat_attachment";
                    let file=std::path::Path::new(&path);
                    let ext=file.extension().and_then(|s|s.to_str()).unwrap_or("").to_ascii_lowercase();
                    let mime=match ext.as_str(){
                        "mp4"=>"video/mp4","mov"=>"video/quicktime","webm"=>"video/webm",
                        "png"=>"image/png","jpg"|"jpeg"=>"image/jpeg","webp"=>"image/webp",
                        "pdf" if chat=>"application/pdf","txt" if chat=>"text/plain",
                        _=>return reject("upload-media-path-required")
                    };
                    if !matches!(file.components().next(),Some(std::path::Component::Prefix(pre)) if matches!(pre.kind(),std::path::Prefix::Disk(_)))
                        || !file.is_absolute() || path[2..].contains(':')
                        {
                        return reject("upload-media-path-required");
                    }
                    use std::os::windows::fs::MetadataExt;
                    if file.ancestors().any(|a|std::fs::symlink_metadata(a).map_or(true,|m|m.file_attributes() & 0x400 != 0)) {
                        return reject("upload-invalid-path");
                    }
                    let Ok(meta)=file.metadata() else {return reject("upload-file-missing")};
                    if !meta.is_file() || meta.len()==0 || meta.len()>200*1024*1024 {return reject("upload-file-size")}
                    let origin=if platform=="bili" {"https://member.bilibili.com"} else {"https://creator.douyin.com"};
                    let chat_origin=if platform=="bili"{"https://message.bilibili.com"}else{"https://www.douyin.com"};
                    let chat_expression=|target:&str,confirm:&str|format!("((origin,target,group,ext,mime,confirm)=>{{ {} }})({},{},{},{},{},{})",include_str!("chat_attachment.js"),json!(chat_origin),json!(target),params["targetType"]=="group",json!(ext),json!(mime),confirm);
                    let expression=if chat {
                        let Some(target)=params["targetId"].as_str() else{return reject("missing-target")};
                        if !matches!(params["targetType"].as_str(),Some("dm"|"group")){return reject("invalid-target")}
                        chat_expression(target,"null")
                    }else{
                        let want_sel = params.get("selector").and_then(|v| v.as_str()).unwrap_or("").trim();
                        let is_video = matches!(ext.as_str(), "mp4" | "mov" | "webm");
                        let accept_re = if is_video { "/video|mp4|mov|webm/i" } else { "/image|png|jpe?g|webp/i" };
                        format!(r#"(()=>{{if(location.origin!=={} || window!==top)return null;
                        const want={};
                        if(want){{const bySel=[...document.querySelectorAll(want)].filter(e=>e.tagName==='INPUT'&&e.type==='file'&&!e.disabled);return bySel.length===1?bySel[0]:null;}}
                        const all=[...document.querySelectorAll('input[type=file]')].filter(e=>!e.disabled && !e.files.length);
                        const byKind=all.filter(e=>{accept_re}.test(e.accept||''));
                        if(byKind.length===1)return byKind[0];
                        const broad=all.filter(e=>/video|image|mp4/i.test(e.accept||''));
                        return broad.length===1?broad[0]:null;}})()"#,json!(origin),json!(want_sel))
                    };
                    let cdp=|method:&str,args:Value|platform_engine::cdp(app,label,method,args).ok().and_then(|s|serde_json::from_str::<Value>(&s).ok());
                    let bid = if !chat { params.get("backendNodeId").and_then(|v| v.as_u64()).filter(|n| *n > 0) } else { None };
                    let node = if let Some(node_id) = bid {
                        let same_origin = cdp("Runtime.evaluate", json!({"expression": format!("location.origin==={} && window===top", json!(origin)), "returnByValue": true}))
                            .and_then(|v| v.pointer("/result/value").and_then(Value::as_bool)) == Some(true);
                        if !same_origin { return reject("upload-input-unavailable"); }
                        let Some(resolved) = cdp("DOM.resolveNode", json!({"backendNodeId": node_id})) else { return reject("upload-input-unavailable"); };
                        let Some(oid) = resolved.pointer("/object/objectId").and_then(Value::as_str) else { return reject("upload-input-ambiguous"); };
                        let valid = cdp("Runtime.callFunctionOn", json!({"objectId": oid, "functionDeclaration": "function(){return this && this.tagName==='INPUT' && this.type==='file' && !this.disabled;}", "returnByValue": true}))
                            .and_then(|v| v.pointer("/result/value").and_then(Value::as_bool)) == Some(true);
                        if !valid {
                            let _ = cdp("Runtime.releaseObject", json!({"objectId": oid}));
                            return reject("upload-input-ambiguous");
                        }
                        json!({"result": {"objectId": oid}})
                    } else {
                        let Some(n) = cdp("Runtime.evaluate",json!({"expression":expression,"returnByValue":false})) else {return reject("upload-input-unavailable")};
                        n
                    };
                    let Some(obj)=node.pointer("/result/objectId").and_then(Value::as_str) else {return reject("upload-input-ambiguous")};
                    let result=cdp("DOM.setFileInputFiles",json!({"objectId":obj,"files":[path]}));
                    let verified=cdp("Runtime.callFunctionOn",json!({"objectId":obj,"functionDeclaration":"function(){return this.files.length===1?this.files[0].size:null}","returnByValue":true}));
                    let sent = if chat && result.is_some() && verified.as_ref().and_then(|v|v.pointer("/result/value")).and_then(Value::as_u64)==Some(meta.len()){
                        let confirm=format!("function(){{return ({});}}",chat_expression(params["targetId"].as_str().unwrap_or(""),"this"));
                        cdp("Runtime.callFunctionOn",json!({"objectId":obj,"functionDeclaration":confirm,"returnByValue":true})).is_some_and(|v|v.pointer("/result/value")==Some(&Value::Bool(true)))
                    }else{false};
                    let _=cdp("Runtime.releaseObject",json!({"objectId":obj}));
                    if result.is_none() || verified.as_ref().and_then(|v|v.pointer("/result/value")).and_then(Value::as_u64)!=Some(meta.len()){
                        return reject("upload-result-unknown");
                    }
                    if chat {
                        if !sent{return reject("attachment-result-unknown")}
                        return (200,json!({"ok":true,"data":{"performed":"attachment-send-click","unverified":true,"receipt":"unknown","retry":false}}));
                    }
                    (200,json!({"ok":true,"data":{"performed":"file-selected","platformReceipt":false,"published":false}}))
                }
            }
            other => (200, json!({"ok": false, "code": "unsupported-action", "error": format!("不支持的页面动作：{other}")})),
        }
    }

    fn find(h: &[u8], n: &[u8]) -> Option<usize> {
        h.windows(n.len()).position(|w| w == n)
    }

    /// ExecuteScript 返回的是 JSON 编码后的字符串（可能多层引号）；剥壳后解析为对象。
    fn parse_script_json(raw: &str) -> Value {
        let t = raw.trim();
        let inner: String = if t.starts_with('"') && t.ends_with('"') {
            serde_json::from_str::<String>(t).unwrap_or_else(|_| t.trim_matches('"').to_string())
        } else { t.to_string() };
        serde_json::from_str::<Value>(&inner).unwrap_or(Value::Null)
    }
}

// ============================================================================
// Tauri 命令（给前端媒体账号页调用）
// ============================================================================

#[tauri::command]
pub fn media_status(app: tauri::AppHandle) -> Value {
    let rt = runtime();
    let mut inst = serde_json::Map::new();
    for p in ["bili", "douyin"] {
        inst.insert(p.into(), serde_json::to_value(info_for(p)).unwrap_or(Value::Null));
    }
    let gm = gemini_migration::state_summary(&app);
    json!({
        "ok": true,
        "instances": inst,
        "channelPort": rt.channel_port.lock().ok().and_then(|g| *g),
        "gemini": gm,
    })
}

#[tauri::command]
pub async fn media_ensure(app: tauri::AppHandle, state: tauri::State<'_, crate::BackendState>, platform: String) -> Result<Value, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let info = ensure_instance(&app, std::path::Path::new(&cfg.data_root), &platform)?;
    Ok(json!({ "ok": true, "instance": info }))
}

#[tauri::command]
pub async fn media_destroy(app: tauri::AppHandle, platform: String) -> Result<Value, String> {
    destroy_instance(&app, &platform)?;
    Ok(json!({ "ok": true }))
}

#[tauri::command]
pub async fn media_set_bounds(
    app: tauri::AppHandle,
    platform: String,
    visible: bool,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    overlays: Option<Vec<crate::browser::NativeOverlayRect>>,
) -> Result<Value, String> {
    set_bounds_with_overlays(&app, &platform, visible, x, y, width, height, overlays.as_deref().unwrap_or(&[]))
}

#[tauri::command]
pub async fn media_set_muted(app: tauri::AppHandle, platform: String, muted: bool) -> Result<Value, String> {
    set_muted(&app, &platform, muted)?;
    Ok(json!({ "ok": true, "muted": muted }))
}

#[tauri::command]
pub async fn media_navigate(app: tauri::AppHandle, platform: String, url: String) -> Result<Value, String> {
    navigate(&app, &platform, &url)?;
    Ok(json!({ "ok": true }))
}

/// 前端/启动时触发 Gemini 目录迁移（旧实例未运行时才真正复制）。
#[tauri::command]
pub fn media_gemini_migrate(app: tauri::AppHandle, state: tauri::State<'_, crate::BackendState>) -> Value {
    let cfg = state.config.lock().ok().map(|g| g.data_root.clone()).filter(|s| !s.trim().is_empty());
    let Some(root) = cfg else { return json!({"ok": false, "error": "data_root 未配置"}) };
    let root = std::path::PathBuf::from(root);
    let gemini_alive = app.get_webview(crate::browser::BROWSER_WEBVIEW_LABEL).is_some();
    let (dir, st) = gemini_migration::run_migration_with_occupancy(&root, &|_| gemini_alive);
    json!({ "ok": true, "dir": dir.to_string_lossy(), "state": st, "geminiAlive": gemini_alive })
}

#[tauri::command]
pub fn media_gemini_rollback(state: tauri::State<'_, crate::BackendState>) -> Value {
    let cfg = state.config.lock().ok().map(|g| g.data_root.clone()).filter(|s| !s.trim().is_empty());
    let Some(root) = cfg else { return json!({"ok": false, "error": "data_root 未配置"}) };
    match gemini_migration::rollback_to_legacy(std::path::Path::new(&root)) {
        Ok(st) => json!({ "ok": true, "state": st }),
        Err(e) => json!({ "ok": false, "error": e }),
    }
}

#[allow(dead_code)]
fn _keep(_: &Duration, _: &tauri::AppHandle) {}

/// 把媒体实例控制通道的地址与令牌注册给 console-media 服务（仅桌面端内部调用；令牌不经过前端页面）。
/// 登记后还要上报一次成员花名册心跳，供服务端校验「值班成员是否仍在 UC 成员列表」。
#[tauri::command]
pub async fn media_register_bridge(app: tauri::AppHandle, state: tauri::State<'_, crate::BackendState>) -> Result<Value, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let port = runtime().channel_port.lock().ok().and_then(|g| *g).ok_or("媒体控制通道未启动")?;
    let token = runtime().channel_token.lock().ok().and_then(|g| g.clone()).ok_or("媒体控制通道令牌缺失")?;
    // console-media 的凭条文件在它自己的数据根下（MEDIA_DATA_DIR/control/internal.token）；控制面与媒体服务同根时就是 data_root。
    let svc_root = std::env::var("CONSOLE_MEDIA_SVC_ROOT").ok().filter(|s| !s.trim().is_empty()).map(std::path::PathBuf::from).unwrap_or_else(|| std::path::PathBuf::from(&cfg.data_root));
    let internal = crate::read_internal_token(&svc_root.to_string_lossy()).unwrap_or_default();
    let media_base = format!("http://127.0.0.1:{}", cfg.media_port);
    let client = reqwest::Client::builder().no_proxy().build().map_err(|e| e.to_string())?;
    let reg = client
        .post(format!("{media_base}/api/desktop/register"))
        .header("x-console-internal", &internal)
        .timeout(Duration::from_millis(2500))
        .json(&json!({ "url": format!("http://127.0.0.1:{port}"), "token": token }))
        .send().await;
    let registered = match reg { Ok(r) => r.status().is_success(), Err(_) => false };
    // 花名册：取办公室成员卡（成员册并集），失败时服务端视为"花名册不可达"→不路由、不兜底
    let mut roster_ok = false;
    let office = format!("http://127.0.0.1:{}", cfg.office_port);
    if let Ok(r) = client.post(format!("{office}/api/call")).header("x-console-internal", &internal).timeout(Duration::from_millis(2500)).json(&json!({"memberId":"system","tool":"list_members","args":{}})).send().await {
        if let Ok(v) = r.json::<Value>().await {
            if let Some(arr) = v.get("data").and_then(|d| d.get("members")).and_then(|m| m.as_array()) {
                let ids: Vec<String> = arr.iter().filter_map(|m| m.get("id").and_then(|x| x.as_str()).map(String::from)).collect();
                roster_ok = true;
                let _ = client.post(format!("{media_base}/internal/heartbeat")).header("x-console-internal", &internal).timeout(Duration::from_millis(2000)).json(&json!({"roster": ids})).send().await;
            }
        }
    }
    let _ = app;
    Ok(json!({"ok": true, "registered": registered, "rosterReported": roster_ok, "channelPort": port}))
}

/// 桌面端完全退出前销毁全部媒体实例（关闭 WebView；持久化目录保留）。
pub fn shutdown(app: &tauri::AppHandle) {
    for p in ["bili", "douyin"] {
        let _ = destroy_instance(app, p);
    }
}

#[cfg(test)]
mod ax_tree_tests {
    use super::control_server::{compact_ax_tree, parse_eval_timeout};
    use serde_json::json;
    use std::time::Duration;

    #[test]
    fn parse_eval_timeout_defaults_and_clamps() {
        assert_eq!(parse_eval_timeout(&json!({})), Duration::from_secs(10));
        assert_eq!(parse_eval_timeout(&json!({"timeoutMs": 33_000})), Duration::from_secs(33));
        assert_eq!(parse_eval_timeout(&json!({"timeoutMs": 50})), Duration::from_secs(1));
        assert_eq!(parse_eval_timeout(&json!({"timeoutMs": 999_999})), Duration::from_secs(38));
    }

    #[test]
    fn compact_ax_tree_filters_noise_extracts_states_and_respects_limit() {
        let raw = vec![
            json!({"nodeId": "1", "role": {"value": "RootWebArea"}, "backendDOMNodeId": 1}),
            json!({"nodeId": "2", "parentId": "1", "ignored": true, "role": {"value": "button"}, "name": {"value": "隐藏按钮"}, "backendDOMNodeId": 2}),
            json!({"nodeId": "3", "parentId": "1", "role": {"value": "generic"}, "backendDOMNodeId": 3}),
            json!({
                "nodeId": "4", "parentId": "3", "role": {"value": "button"}, "name": {"value": "立即投稿"}, "backendDOMNodeId": 40,
                "properties": [{"name": "disabled", "value": {"value": true}}, {"name": "focused", "value": {"value": false}}]
            }),
            json!({
                "nodeId": "5", "parentId": "3", "role": {"value": "textbox"}, "name": {"value": "请输入标题"}, "value": {"value": "UC 宣传片"}, "backendDOMNodeId": 50,
                "properties": [{"name": "focused", "value": {"value": true}}]
            }),
            json!({"nodeId": "6", "parentId": "3", "role": {"value": "tab"}, "name": {"value": "视频管理"}, "backendDOMNodeId": 60}),
        ];
        let compact = compact_ax_tree(&raw, 2);
        assert_eq!(compact.len(), 2, "必须遵守 limit=2：{compact:?}");
        assert_eq!(compact[0]["backendNodeId"], 40);
        assert_eq!(compact[0]["role"], "button");
        assert_eq!(compact[0]["name"], "立即投稿");
        assert_eq!(compact[0]["depth"], 2);
        assert_eq!(compact[0]["states"], json!(["disabled"]));
        assert_eq!(compact[1]["backendNodeId"], 50);
        assert_eq!(compact[1]["role"], "textbox");
        assert_eq!(compact[1]["value"], "UC 宣传片");
        assert_eq!(compact[1]["states"], json!(["focused"]));
    }
}

/// No external message bodies, titles, account IDs or navigation targets in OS notifications.
#[tauri::command]
pub fn media_notice(app: tauri::AppHandle, window: tauri::WebviewWindow) -> Result<(), String> {
    if window.label() != "main" { return Err("main-window-only".into()); }
    #[cfg(windows)]
    {
        use windows::{core::HSTRING, Data::Xml::Dom::XmlDocument, UI::Notifications::{ToastNotification, ToastNotificationManager}};
        let xml = XmlDocument::new().map_err(|e|e.to_string())?;
        xml.LoadXml(&HSTRING::from(r#"<toast><visual><binding template="ToastGeneric"><text>UC 媒体账号</text><text>有新的消息或额度提醒，请打开控制台核对。</text></binding></visual></toast>"#)).map_err(|e|e.to_string())?;
        let toast = ToastNotification::CreateToastNotification(&xml).map_err(|e|e.to_string())?;
        let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(app.config().identifier.as_str())).map_err(|e|e.to_string())?;
        notifier.Show(&toast).map_err(|e|e.to_string())
    }
    #[cfg(not(windows))]
    { let _ = app; Err("windows-only".into()) }
}
