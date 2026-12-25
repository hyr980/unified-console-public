use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Manager};

#[cfg(desktop)]
use tauri::webview::{PageLoadEvent, WebviewBuilder};
#[cfg(desktop)]
use tauri::{LogicalPosition, LogicalSize, WebviewUrl};

use crate::BackendState;

pub const BROWSER_WEBVIEW_LABEL: &str = "browser-view";
const MAX_HISTORY_ENTRIES: usize = 200;
const HISTORY_FILE_NAME: &str = "history.json";
const WEBVIEW_DIR_NAME: &str = "browser-webview";

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserStateDto {
    pub active: bool,
    pub visible: bool,
    pub url: Option<String>,
    pub title: Option<String>,
    pub proxy: Option<String>,
    pub data_dir: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserHistoryEntry {
    pub url: String,
    pub title: String,
    pub visited_at: u64,
}

#[derive(Debug, Default)]
struct BrowserInner {
    active: bool,
    visible: bool,
    url: Option<String>,
    title: Option<String>,
    proxy: Option<String>,
    data_dir: Option<PathBuf>,
    last_bounds: Option<BrowserRect>,
}

pub struct BrowserState {
    inner: Mutex<BrowserInner>,
    /// 串行化子 WebView 的创建/销毁/代理热切换，避免并发操作触发 label 冲突或 WebView2 死锁。
    lifecycle_lock: tokio::sync::Mutex<()>,
}

impl Default for BrowserState {
    fn default() -> Self {
        Self::new()
    }
}

impl BrowserState {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(BrowserInner::default()),
            lifecycle_lock: tokio::sync::Mutex::new(()),
        }
    }

    fn snapshot(&self) -> BrowserStateDto {
        match self.inner.lock() {
            Ok(g) => BrowserStateDto {
                active: g.active,
                visible: g.visible,
                url: g.url.clone(),
                title: g.title.clone(),
                proxy: g.proxy.clone(),
                data_dir: g.data_dir.as_ref().map(|p| p.to_string_lossy().to_string()),
            },
            Err(_) => BrowserStateDto {
                active: false,
                visible: false,
                url: None,
                title: None,
                proxy: None,
                data_dir: None,
            },
        }
    }

    pub fn mark_hidden(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.visible = false;
        }
    }

    pub fn mark_closed(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.active = false;
            g.visible = false;
        }
    }
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 解析隔离的 WebView2 数据目录：`<data_root>/browser-webview/`。
/// 若 `data_root` 为空，回退到 Tauri 的 `app_local_data_dir()`（再兜底临时目录）。
fn resolve_browser_data_dir(app: &AppHandle, backend: &BackendState) -> Result<PathBuf, String> {
    let from_cfg = backend
        .config
        .lock()
        .ok()
        .map(|g| g.data_root.trim().to_string())
        .filter(|s| !s.is_empty());

    let base = if let Some(root) = from_cfg {
        PathBuf::from(root)
    } else if let Ok(local_dir) = app.path().app_local_data_dir() {
        local_dir
    } else {
        std::env::temp_dir().join("uc-desktop")
    };

    let dir = base.join(WEBVIEW_DIR_NAME);
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建浏览器隔离数据目录失败：{e}"))?;
    Ok(dir)
}

fn history_file_path(data_dir: &Path) -> PathBuf {
    data_dir.join(HISTORY_FILE_NAME)
}

fn read_history_from_disk(data_dir: &Path) -> Vec<BrowserHistoryEntry> {
    let path = history_file_path(data_dir);
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<BrowserHistoryEntry>>(&raw).unwrap_or_default()
}

fn write_history_atomic(data_dir: &Path, entries: &[BrowserHistoryEntry]) -> Result<(), String> {
    std::fs::create_dir_all(data_dir).map_err(|e| format!("创建历史目录失败：{e}"))?;
    let path = history_file_path(data_dir);
    let tmp_path = data_dir.join(format!("{HISTORY_FILE_NAME}.tmp"));
    let json = serde_json::to_string_pretty(entries)
        .map_err(|e| format!("序列化浏览历史失败：{e}"))?;
    std::fs::write(&tmp_path, json).map_err(|e| format!("写入历史临时文件失败：{e}"))?;
    if path.exists() {
        let _ = std::fs::remove_file(&path);
    }
    std::fs::rename(&tmp_path, &path).map_err(|e| format!("替换历史文件失败：{e}"))?;
    Ok(())
}

fn record_history_entry(data_dir: &Path, url: &str, title: Option<&str>) {
    let trimmed_url = url.trim();
    if trimmed_url.is_empty() {
        return;
    }
    let low = trimmed_url.to_ascii_lowercase();
    if !(low.starts_with("http://") || low.starts_with("https://")) {
        return;
    }

    let mut entries = read_history_from_disk(data_dir);
    let mut resolved_title = title
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(ToOwned::to_owned);

    if let Some(pos) = entries.iter().position(|e| e.url == trimmed_url) {
        let existing = entries.remove(pos);
        if resolved_title.is_none() && !existing.title.trim().is_empty() {
            resolved_title = Some(existing.title);
        }
    }

    let entry = BrowserHistoryEntry {
        url: trimmed_url.to_string(),
        title: resolved_title.unwrap_or_else(|| trimmed_url.to_string()),
        visited_at: now_millis(),
    };
    entries.insert(0, entry);
    if entries.len() > MAX_HISTORY_ENTRIES {
        entries.truncate(MAX_HISTORY_ENTRIES);
    }

    let _ = write_history_atomic(data_dir, &entries);
}

fn update_latest_history_title(data_dir: &Path, url: &str, title: &str) {
    let trimmed_title = title.trim();
    if trimmed_title.is_empty() {
        return;
    }
    let mut entries = read_history_from_disk(data_dir);
    if let Some(entry) = entries.iter_mut().find(|e| e.url == url) {
        if entry.title != trimmed_title {
            entry.title = trimmed_title.to_string();
            let _ = write_history_atomic(data_dir, &entries);
        }
    }
}

/// 校验并规范化目标 URL：仅放行 `http://` 与 `https://`，显式拦截 `javascript:`/`file:`/`data:` 等危险协议。
/// 裸域名（不含 scheme）允许自动补全 `https://`。
fn validate_and_parse_url(raw: &str) -> Result<tauri::Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("网址不能为空".into());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("网址包含非法空白或控制字符".into());
    }

    let parsed = match tauri::Url::parse(trimmed) {
        Ok(u) => u,
        Err(_) => {
            let candidate = format!("https://{trimmed}");
            tauri::Url::parse(&candidate).map_err(|e| format!("网址格式无效：{e}"))?
        }
    };

    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(format!(
                "安全限制：不支持的协议 `{other}:`，仅允许 http:// 或 https://"
            ));
        }
    }

    if parsed.host_str().is_none_or(|h| h.trim().is_empty()) {
        return Err("网址缺少有效主机名".into());
    }
    Ok(parsed)
}

/// 校验可选代理地址：仅接受 `http://` 或 `socks5://`，拒绝空字符串与非法协议。
fn validate_and_parse_proxy(proxy: Option<&str>) -> Result<Option<(String, tauri::Url)>, String> {
    let Some(raw) = proxy else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("代理地址不能为空；直连请传 null".into());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("代理地址包含非法空白或控制字符".into());
    }

    let parsed = tauri::Url::parse(trimmed).map_err(|e| format!("代理地址格式无效：{e}"))?;
    match parsed.scheme() {
        "http" | "socks5" => {}
        other => {
            return Err(format!(
                "代理协议无效：`{other}:`，仅支持 http:// 或 socks5://"
            ));
        }
    }
    if parsed.host_str().is_none_or(|h| h.trim().is_empty()) {
        return Err("代理地址缺少有效主机名".into());
    }

    Ok(Some((trimmed.to_string(), parsed)))
}

#[cfg(desktop)]
fn sanitized_rect(bounds: BrowserRect) -> (LogicalPosition<f64>, LogicalSize<f64>) {
    let x = if bounds.x.is_finite() { bounds.x } else { 0.0 };
    let y = if bounds.y.is_finite() { bounds.y } else { 0.0 };
    let w = if bounds.width.is_finite() {
        bounds.width.max(1.0)
    } else {
        1.0
    };
    let h = if bounds.height.is_finite() {
        bounds.height.max(1.0)
    } else {
        1.0
    };
    (LogicalPosition::new(x, y), LogicalSize::new(w, h))
}

#[cfg(target_os = "windows")]
mod win_rgn {
    #[link(name = "gdi32")]
    extern "system" {
        fn CreateRoundRectRgn(x1: i32, y1: i32, x2: i32, y2: i32, w: i32, h: i32) -> isize;
        fn DeleteObject(obj: isize) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn SetWindowRgn(hwnd: isize, hrgn: isize, redraw: i32) -> i32;
    }

    /// Apply rounded corners to a child WebView2 container HWND.
    pub fn apply_rounded_region(hwnd: isize, width_px: i32, height_px: i32, radius_px: i32) {
        if hwnd == 0 || width_px <= 1 || height_px <= 1 || radius_px <= 0 {
            return;
        }
        let diam = (radius_px * 2).min(width_px).min(height_px);
        unsafe {
            let rgn = CreateRoundRectRgn(0, 0, width_px + 1, height_px + 1, diam, diam);
            if rgn != 0 {
                // On success, the OS takes ownership of `rgn`; only delete if SetWindowRgn fails.
                if SetWindowRgn(hwnd, rgn, 1) == 0 {
                    let _ = DeleteObject(rgn);
                }
            }
        }
    }
}

#[cfg(desktop)]
fn apply_child_rounded_corners(app: &AppHandle, wv: &tauri::Webview, bounds: BrowserRect) {
    #[cfg(target_os = "windows")]
    {
        let main_win = app
            .get_webview_window("main")
            .map(|w| w.as_ref().window().clone())
            .or_else(|| app.get_window("main"));
        let scale = main_win
            .as_ref()
            .and_then(|w| w.scale_factor().ok())
            .unwrap_or(1.0);
        let main_hwnd_raw: isize = main_win
            .as_ref()
            .and_then(|w| w.hwnd().ok())
            .map(|h| h.0 as isize)
            .unwrap_or(0);

        let (_pos, size) = sanitized_rect(bounds);
        let width_px = (size.width * scale).round() as i32;
        let height_px = (size.height * scale).round() as i32;
        // Align with UC CSS token `--radius-card: 18px`.
        let radius_px = (18.0 * scale).round() as i32;

        let _ = wv.with_webview(move |platform| {
            let mut parent_hwnd = Default::default();
            if unsafe { platform.controller().ParentWindow(&mut parent_hwnd) }.is_ok() {
                let child_raw = parent_hwnd.0 as isize;
                // Strict guard: never clip the main window itself.
                if child_raw != 0 && child_raw != main_hwnd_raw {
                    win_rgn::apply_rounded_region(child_raw, width_px, height_px, radius_px);
                }
            }
        });
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (app, wv, bounds);
    }
}

#[cfg(desktop)]
async fn destroy_child_if_exists(app: &AppHandle) {
    if let Some(wv) = app.get_webview(BROWSER_WEBVIEW_LABEL) {
        let _ = wv.hide();
        let _ = wv.close();
        // 给 WebView2 留出异步释放 label/HWND 的时间窗口，避免立刻重建报已存在。
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
}

#[cfg(desktop)]
fn create_child_webview(
    app: &AppHandle,
    target_url: tauri::Url,
    bounds: BrowserRect,
    data_dir: PathBuf,
    proxy_url: Option<tauri::Url>,
) -> Result<(), String> {
    let main_win = app
        .get_webview_window("main")
        .map(|w| w.as_ref().window().clone())
        .or_else(|| app.get_window("main"))
        .ok_or_else(|| "找不到主窗口 main，无法挂载内嵌浏览器".to_string())?;

    let app_for_load = app.clone();
    let dir_for_load = data_dir.clone();
    let app_for_title = app.clone();
    let dir_for_title = data_dir.clone();

    let mut builder = WebviewBuilder::new(BROWSER_WEBVIEW_LABEL, WebviewUrl::External(target_url))
        .data_directory(data_dir)
        .on_navigation(|url| {
            matches!(url.scheme(), "http" | "https" | "about")
        })
        .on_page_load(move |_wv, payload| {
            if payload.event() == PageLoadEvent::Finished {
                let loaded_url = payload.url().to_string();
                let low = loaded_url.to_ascii_lowercase();
                if low.starts_with("http://") || low.starts_with("https://") {
                    if let Ok(mut g) = app_for_load.state::<BrowserState>().inner.lock() {
                        g.url = Some(loaded_url.clone());
                    }
                    record_history_entry(&dir_for_load, &loaded_url, None);
                }
            }
        })
        .on_document_title_changed(move |_wv, title| {
            let trimmed = title.trim().to_string();
            let current_url = {
                let st = app_for_title.state::<BrowserState>();
                let url = match st.inner.lock() {
                    Ok(mut g) => {
                        if !trimmed.is_empty() {
                            g.title = Some(trimmed.clone());
                        }
                        g.url.clone()
                    }
                    Err(_) => None,
                };
                url
            };
            if let (Some(url), false) = (current_url, trimmed.is_empty()) {
                update_latest_history_title(&dir_for_title, &url, &trimmed);
            }
        });

    if let Some(proxy) = proxy_url {
        builder = builder.proxy_url(proxy);
    }

    let (pos, size) = sanitized_rect(bounds);
    let child_wv = main_win
        .add_child(builder, pos, size)
        .map_err(|e| format!("创建内嵌浏览器子 WebView 失败：{e}"))?;
    apply_child_rounded_corners(app, &child_wv, bounds);
    Ok(())
}

/// 隐藏子 WebView（主窗口最小化到托盘时调用）。
pub fn hide_child_webview(app: &AppHandle) {
    #[cfg(desktop)]
    if let Some(wv) = app.get_webview(BROWSER_WEBVIEW_LABEL) {
        let _ = wv.hide();
    }
    app.state::<BrowserState>().mark_hidden();
}

/// 关闭并销毁子 WebView（主窗口真关 / 退出应用时调用）。
pub fn close_child_webview(app: &AppHandle) {
    #[cfg(desktop)]
    if let Some(wv) = app.get_webview(BROWSER_WEBVIEW_LABEL) {
        let _ = wv.hide();
        let _ = wv.close();
    }
    app.state::<BrowserState>().mark_closed();
}

/// 打开指定 URL；若子 WebView 尚未创建或代理发生变化，则以独立 `data_directory`（及新代理）异步创建/重建。
#[tauri::command]
pub async fn browser_open_url(
    app: AppHandle,
    backend: tauri::State<'_, BackendState>,
    state: tauri::State<'_, BrowserState>,
    url: String,
    bounds: BrowserRect,
    proxy: Option<String>,
) -> Result<BrowserStateDto, String> {
    let target_url = validate_and_parse_url(&url)?;
    let parsed_proxy = validate_and_parse_proxy(proxy.as_deref())?;
    let proxy_str = parsed_proxy.as_ref().map(|(s, _)| s.clone());
    let proxy_url = parsed_proxy.map(|(_, u)| u);
    let data_dir = resolve_browser_data_dir(&app, &backend)?;

    let _guard = state.lifecycle_lock.lock().await;

    let (current_proxy, was_active) = {
        let g = state.inner.lock().map_err(|e| e.to_string())?;
        (g.proxy.clone(), g.active)
    };
    let proxy_changed = current_proxy != proxy_str;

    #[cfg(desktop)]
    {
        let existing = app.get_webview(BROWSER_WEBVIEW_LABEL);
        if existing.is_some() && was_active && !proxy_changed {
            let wv = existing.unwrap();
            let (pos, size) = sanitized_rect(bounds);
            wv.set_position(pos).map_err(|e| e.to_string())?;
            wv.set_size(size).map_err(|e| e.to_string())?;
            apply_child_rounded_corners(&app, &wv, bounds);
            wv.navigate(target_url.clone()).map_err(|e| e.to_string())?;
            wv.show().map_err(|e| e.to_string())?;
        } else {
            destroy_child_if_exists(&app).await;
            create_child_webview(&app, target_url.clone(), bounds, data_dir.clone(), proxy_url)?;
        }
    }

    let url_string = target_url.to_string();
    record_history_entry(&data_dir, &url_string, None);

    {
        let mut g = state.inner.lock().map_err(|e| e.to_string())?;
        g.active = true;
        g.visible = true;
        g.url = Some(url_string);
        g.proxy = proxy_str;
        g.data_dir = Some(data_dir);
        g.last_bounds = Some(bounds);
    }

    Ok(state.snapshot())
}

/// 导航控制：`back` | `forward` | `reload`。
#[tauri::command]
pub fn browser_navigate(app: AppHandle, action: String) -> Result<(), String> {
    #[cfg(desktop)]
    {
        let wv = app
            .get_webview(BROWSER_WEBVIEW_LABEL)
            .ok_or_else(|| "内嵌浏览器尚未打开".to_string())?;
        match action.trim() {
            "back" => {
                wv.eval("window.history.back();")
                    .map_err(|e| format!("后退失败：{e}"))?;
            }
            "forward" => {
                wv.eval("window.history.forward();")
                    .map_err(|e| format!("前进失败：{e}"))?;
            }
            "reload" => {
                wv.reload().map_err(|e| format!("刷新失败：{e}"))?;
            }
            other => {
                return Err(format!(
                    "不支持的导航动作：`{other}`，仅支持 back / forward / reload"
                ));
            }
        }
        Ok(())
    }
    #[cfg(not(desktop))]
    {
        let _ = (app, action);
        Err("当前平台不支持内嵌浏览器".into())
    }
}

/// 同步子 WebView 位置与尺寸（逻辑像素）。
#[tauri::command]
pub fn browser_set_bounds(
    app: AppHandle,
    state: tauri::State<'_, BrowserState>,
    bounds: BrowserRect,
) -> Result<(), String> {
    if let Ok(mut g) = state.inner.lock() {
        g.last_bounds = Some(bounds);
    }
    #[cfg(desktop)]
    if let Some(wv) = app.get_webview(BROWSER_WEBVIEW_LABEL) {
        let (pos, size) = sanitized_rect(bounds);
        wv.set_position(pos).map_err(|e| e.to_string())?;
        wv.set_size(size).map_err(|e| e.to_string())?;
        apply_child_rounded_corners(&app, &wv, bounds);
    }
    Ok(())
}

/// 显示或隐藏子 WebView（切页、弹窗遮挡防护）。
#[tauri::command]
pub fn browser_set_visible(
    app: AppHandle,
    state: tauri::State<'_, BrowserState>,
    visible: bool,
) -> Result<(), String> {
    if let Ok(mut g) = state.inner.lock() {
        g.visible = visible && g.active;
    }
    #[cfg(desktop)]
    if let Some(wv) = app.get_webview(BROWSER_WEBVIEW_LABEL) {
        if visible {
            if let Ok(g) = state.inner.lock() {
                if let Some(b) = g.last_bounds {
                    apply_child_rounded_corners(&app, &wv, b);
                }
            }
            wv.show().map_err(|e| e.to_string())?;
        } else {
            wv.hide().map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// 热切换代理：销毁现有子 WebView 并使用同一 `data_directory` 与新 `proxy_url` 重建，自动恢复上一 URL。
#[tauri::command]
pub async fn browser_apply_proxy(
    app: AppHandle,
    backend: tauri::State<'_, BackendState>,
    state: tauri::State<'_, BrowserState>,
    proxy: Option<String>,
    bounds: BrowserRect,
) -> Result<BrowserStateDto, String> {
    let parsed_proxy = validate_and_parse_proxy(proxy.as_deref())?;
    let proxy_str = parsed_proxy.as_ref().map(|(s, _)| s.clone());
    let proxy_url = parsed_proxy.map(|(_, u)| u);
    let data_dir = resolve_browser_data_dir(&app, &backend)?;

    let _guard = state.lifecycle_lock.lock().await;

    let (last_url, was_active, was_visible) = {
        let mut g = state.inner.lock().map_err(|e| e.to_string())?;
        g.proxy = proxy_str.clone();
        g.data_dir = Some(data_dir.clone());
        g.last_bounds = Some(bounds);
        (g.url.clone(), g.active, g.visible)
    };

    #[cfg(desktop)]
    if was_active {
        if let Some(url_str) = last_url {
            let target_url = validate_and_parse_url(&url_str)?;
            destroy_child_if_exists(&app).await;
            create_child_webview(&app, target_url, bounds, data_dir, proxy_url)?;
            if !was_visible {
                if let Some(wv) = app.get_webview(BROWSER_WEBVIEW_LABEL) {
                    let _ = wv.hide();
                }
            }
        }
    }

    Ok(state.snapshot())
}

/// 关闭并销毁子 WebView，保留独立 `data_directory` 中的 Cookie/登录态与历史记录。
#[tauri::command]
pub fn browser_close(
    app: AppHandle,
    state: tauri::State<'_, BrowserState>,
) -> Result<(), String> {
    #[cfg(desktop)]
    if let Some(wv) = app.get_webview(BROWSER_WEBVIEW_LABEL) {
        let _ = wv.hide();
        wv.close().map_err(|e| e.to_string())?;
    }
    state.mark_closed();
    Ok(())
}

/// 读取本地浏览历史记录（最多 200 条，按访问时间倒序）。
#[tauri::command]
pub fn browser_history_list(
    app: AppHandle,
    backend: tauri::State<'_, BackendState>,
    state: tauri::State<'_, BrowserState>,
) -> Result<Vec<BrowserHistoryEntry>, String> {
    let data_dir = resolve_browser_data_dir(&app, &backend)?;
    if let Ok(mut g) = state.inner.lock() {
        g.data_dir = Some(data_dir.clone());
    }
    Ok(read_history_from_disk(&data_dir))
}

/// 清空本地浏览历史记录（原子写入空数组）。
#[tauri::command]
pub fn browser_history_clear(
    app: AppHandle,
    backend: tauri::State<'_, BackendState>,
    state: tauri::State<'_, BrowserState>,
) -> Result<(), String> {
    let data_dir = resolve_browser_data_dir(&app, &backend)?;
    if let Ok(mut g) = state.inner.lock() {
        g.data_dir = Some(data_dir.clone());
    }
    write_history_atomic(&data_dir, &[])
}
