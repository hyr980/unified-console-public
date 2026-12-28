use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};

#[cfg(desktop)]
use tauri::webview::{DownloadEvent, PageLoadEvent, WebviewBuilder};
#[cfg(desktop)]
use tauri::{LogicalPosition, LogicalSize, WebviewUrl};

use crate::BackendState;

pub const BROWSER_WEBVIEW_LABEL: &str = "browser-view";
pub const BROWSER_STATE_EVENT: &str = "uc-browser-state";
pub const BROWSER_DOWNLOAD_EVENT: &str = "uc-browser-download";
const MAX_HISTORY_ENTRIES: usize = 200;
const MAX_DOWNLOAD_ENTRIES: usize = 50;
const HISTORY_FILE_NAME: &str = "history.json";

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeOverlayRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    #[serde(default)]
    pub radius: Option<f64>,
}

impl From<BrowserRect> for NativeOverlayRect {
    fn from(r: BrowserRect) -> Self {
        Self {
            x: r.x,
            y: r.y,
            width: r.width,
            height: r.height,
            radius: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserStateDto {
    pub active: bool,
    pub visible: bool,
    pub url: Option<String>,
    /// Authoritative source classification of `url`:
    /// `"none"` | `"http"` | `"about"` | `"non_http"` | `"unknown"`.
    pub url_kind: String,
    pub title: Option<String>,
    pub proxy: Option<String>,
    pub data_dir: Option<String>,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub is_loading: bool,
    pub instance_id: u64,
    pub seq: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserHistoryEntry {
    pub url: String,
    pub title: String,
    pub visited_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserDownloadEntry {
    pub id: String,
    pub file_name: String,
    pub path: String,
    pub url: String,
    /// `"downloading"` | `"finished"` | `"failed"`
    pub status: String,
    pub started_at: u64,
    pub finished_at: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum BrowserUrlKind {
    #[default]
    None,
    Http,
    About,
    NonHttp,
    Unknown,
}

impl BrowserUrlKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Http => "http",
            Self::About => "about",
            Self::NonHttp => "non_http",
            Self::Unknown => "unknown",
        }
    }
}

/// Authoritative source observation from WebView2 callbacks (`SourceChanged` / `HistoryChanged` / `on_page_load`).
/// Distinguishes native `core.Source()` failure (`Unknown`) from real non-HTTP documents (`About` / `NonHttp`)
/// so a previous HTTP origin can NEVER linger after navigating away (#6084).
#[derive(Debug, Clone, PartialEq, Eq)]
enum NavSourceUpdate {
    /// Callback did not report a URL change (e.g. title-only update).
    Unchanged,
    /// Real `http://` or `https://` document URL.
    Http(String),
    /// Real `about:*` document URL (e.g. `about:blank`) permitted by `on_navigation`.
    About(String),
    /// Real non-HTTP(S) document URL (e.g. `data:`, `blob:`, `edge://`, empty string).
    NonHttp,
    /// Native `core.Source()` read failed; current document origin is unknown.
    Unknown,
}

#[derive(Debug, Default)]
struct BrowserInner {
    active: bool,
    visible: bool,
    url: Option<String>,
    url_kind: BrowserUrlKind,
    title: Option<String>,
    proxy: Option<String>,
    data_dir: Option<PathBuf>,
    last_bounds: Option<BrowserRect>,
    last_overlays: Vec<NativeOverlayRect>,
    can_go_back: bool,
    can_go_forward: bool,
    is_loading: bool,
    instance_id: u64,
    nav_seq: u64,
    downloads: Vec<BrowserDownloadEntry>,
}

static DOWNLOAD_SEQ: AtomicU64 = AtomicU64::new(0);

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

fn is_displayable_http_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 4096 {
        return false;
    }
    let low = trimmed.to_ascii_lowercase();
    low.starts_with("http://") || low.starts_with("https://")
}

fn is_displayable_about_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return false;
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let low = trimmed.to_ascii_lowercase();
    low.starts_with("about:") && trimmed.len() > "about:".len()
}

fn classify_observed_url(raw: &str) -> NavSourceUpdate {
    let trimmed = raw.trim();
    if is_displayable_http_url(trimmed) {
        NavSourceUpdate::Http(trimmed.to_string())
    } else if is_displayable_about_url(trimmed) {
        NavSourceUpdate::About(trimmed.to_ascii_lowercase())
    } else {
        NavSourceUpdate::NonHttp
    }
}

impl BrowserState {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(BrowserInner::default()),
            lifecycle_lock: tokio::sync::Mutex::new(()),
        }
    }

    fn dto_from_inner(g: &BrowserInner) -> BrowserStateDto {
        BrowserStateDto {
            active: g.active,
            visible: g.visible,
            url: g.url.clone(),
            url_kind: g.url_kind.as_str().to_string(),
            title: g.title.clone(),
            proxy: g.proxy.clone(),
            data_dir: g.data_dir.as_ref().map(|p| p.to_string_lossy().to_string()),
            can_go_back: g.can_go_back,
            can_go_forward: g.can_go_forward,
            is_loading: g.is_loading,
            instance_id: g.instance_id,
            seq: g.nav_seq,
        }
    }

    pub(crate) fn snapshot(&self) -> BrowserStateDto {
        match self.inner.lock() {
            Ok(g) => Self::dto_from_inner(&g),
            Err(_) => BrowserStateDto {
                active: false,
                visible: false,
                url: None,
                url_kind: BrowserUrlKind::None.as_str().to_string(),
                title: None,
                proxy: None,
                data_dir: None,
                can_go_back: false,
                can_go_forward: false,
                is_loading: false,
                instance_id: 0,
                seq: 0,
            },
        }
    }

    /// Allocate a fresh monotonic `instance_id` whenever creating a new child WebView2
    /// so delayed callbacks from any previously destroyed instance are strictly ignored.
    fn begin_new_instance(&self, initial_url: String) -> u64 {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.instance_id = g.instance_id.saturating_add(1);
        g.nav_seq = g.nav_seq.saturating_add(1);
        g.active = true;
        g.url = Some(initial_url);
        g.url_kind = BrowserUrlKind::Http;
        g.title = None;
        g.can_go_back = false;
        g.can_go_forward = false;
        g.is_loading = true;
        g.instance_id
    }

    /// Apply an authoritative navigation / history / title update from the active child WebView.
    /// Returns `None` if `expected_instance_id` does not match the current active instance (stale event).
    /// Always clears stale HTTP origin when real WebView2 navigates to `about:*`, other non-HTTP
    /// documents, or when native `core.Source()` read fails (`Unknown`) (#6084).
    fn apply_nav_update(
        &self,
        expected_instance_id: u64,
        source: NavSourceUpdate,
        title: Option<String>,
        can_go_back: Option<bool>,
        can_go_forward: Option<bool>,
        is_loading: Option<bool>,
    ) -> Option<BrowserStateDto> {
        let mut g = self.inner.lock().ok()?;
        if !g.active || g.instance_id != expected_instance_id {
            return None;
        }
        let mut changed = false;
        match source {
            NavSourceUpdate::Unchanged => {}
            NavSourceUpdate::Http(url) => {
                if g.url.as_deref() != Some(url.as_str()) || g.url_kind != BrowserUrlKind::Http {
                    if g.url.as_deref() != Some(url.as_str()) {
                        g.title = None;
                    }
                    g.url = Some(url);
                    g.url_kind = BrowserUrlKind::Http;
                    changed = true;
                }
            }
            NavSourceUpdate::About(about_url) => {
                if g.url.as_deref() != Some(about_url.as_str())
                    || g.url_kind != BrowserUrlKind::About
                {
                    g.url = Some(about_url);
                    g.url_kind = BrowserUrlKind::About;
                    g.title = None;
                    changed = true;
                }
            }
            NavSourceUpdate::NonHttp => {
                if g.url.is_some() || g.url_kind != BrowserUrlKind::NonHttp {
                    g.url = None;
                    g.url_kind = BrowserUrlKind::NonHttp;
                    g.title = None;
                    changed = true;
                }
            }
            NavSourceUpdate::Unknown => {
                if g.url.is_some() || g.url_kind != BrowserUrlKind::Unknown {
                    g.url = None;
                    g.url_kind = BrowserUrlKind::Unknown;
                    g.title = None;
                    changed = true;
                }
            }
        }
        if let Some(raw_title) = title {
            let trimmed = raw_title.trim().to_string();
            if !trimmed.is_empty() && g.title.as_deref() != Some(trimmed.as_str()) {
                g.title = Some(trimmed);
                changed = true;
            }
        }
        if let Some(back) = can_go_back {
            if g.can_go_back != back {
                g.can_go_back = back;
                changed = true;
            }
        }
        if let Some(fwd) = can_go_forward {
            if g.can_go_forward != fwd {
                g.can_go_forward = fwd;
                changed = true;
            }
        }
        if let Some(loading) = is_loading {
            if g.is_loading != loading {
                g.is_loading = loading;
                changed = true;
            }
        }
        if changed {
            g.nav_seq = g.nav_seq.saturating_add(1);
        }
        Some(Self::dto_from_inner(&g))
    }

    pub fn mark_hidden(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.visible = false;
        }
    }

    pub fn mark_closed(&self) -> BrowserStateDto {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.instance_id = g.instance_id.saturating_add(1);
        g.nav_seq = g.nav_seq.saturating_add(1);
        g.active = false;
        g.visible = false;
        g.url = None;
        g.url_kind = BrowserUrlKind::None;
        g.last_overlays.clear();
        g.title = None;
        g.can_go_back = false;
        g.can_go_forward = false;
        g.is_loading = false;
        Self::dto_from_inner(&g)
    }

    fn record_download_started(
        &self,
        url: String,
        file_name: String,
        path: String,
    ) -> BrowserDownloadEntry {
        let seq = DOWNLOAD_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
        let entry = BrowserDownloadEntry {
            id: format!("dl-{}-{seq}", now_millis()),
            file_name,
            path,
            url,
            status: "downloading".to_string(),
            started_at: now_millis(),
            finished_at: None,
        };
        if let Ok(mut g) = self.inner.lock() {
            g.downloads.insert(0, entry.clone());
            if g.downloads.len() > MAX_DOWNLOAD_ENTRIES {
                g.downloads.truncate(MAX_DOWNLOAD_ENTRIES);
            }
        }
        entry
    }

    fn record_download_finished(
        &self,
        url: &str,
        path: Option<&Path>,
        success: bool,
    ) -> Option<BrowserDownloadEntry> {
        let mut g = self.inner.lock().ok()?;
        let path_str = path.map(|p| p.to_string_lossy().to_string());
        let target_idx = g
            .downloads
            .iter()
            .position(|d| {
                d.status == "downloading"
                    && path_str
                        .as_deref()
                        .is_some_and(|p| p.eq_ignore_ascii_case(&d.path))
            })
            .or_else(|| {
                g.downloads
                    .iter()
                    .position(|d| d.status == "downloading" && d.url == url)
            })
            .or_else(|| g.downloads.iter().position(|d| d.status == "downloading"));

        if let Some(idx) = target_idx {
            let entry = &mut g.downloads[idx];
            if let Some(ref p) = path_str {
                if !p.trim().is_empty() {
                    entry.path = p.clone();
                    if let Some(name) = Path::new(p).file_name().and_then(|n| n.to_str()) {
                        if !name.trim().is_empty() {
                            entry.file_name = name.to_string();
                        }
                    }
                }
            }
            entry.status = if success {
                "finished".to_string()
            } else {
                "failed".to_string()
            };
            entry.finished_at = Some(now_millis());
            return Some(entry.clone());
        }

        // Fallback if Finished arrived without matching Requested entry
        let resolved_path = path_str.unwrap_or_default();
        let file_name = Path::new(&resolved_path)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("download")
            .to_string();
        let seq = DOWNLOAD_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
        let now = now_millis();
        let entry = BrowserDownloadEntry {
            id: format!("dl-{now}-{seq}"),
            file_name,
            path: resolved_path,
            url: url.to_string(),
            status: if success {
                "finished".to_string()
            } else {
                "failed".to_string()
            },
            started_at: now,
            finished_at: Some(now),
        };
        g.downloads.insert(0, entry.clone());
        if g.downloads.len() > MAX_DOWNLOAD_ENTRIES {
            g.downloads.truncate(MAX_DOWNLOAD_ENTRIES);
        }
        Some(entry)
    }

    fn list_downloads(&self) -> Vec<BrowserDownloadEntry> {
        self.inner
            .lock()
            .map(|g| g.downloads.clone())
            .unwrap_or_default()
    }

    fn find_download(&self, id: &str) -> Option<BrowserDownloadEntry> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.downloads.iter().find(|d| d.id == id).cloned())
    }

    fn clear_downloads(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.downloads.clear();
        }
    }
}

fn emit_browser_state(app: &AppHandle, dto: &BrowserStateDto) {
    let _ = app.emit_to("main", BROWSER_STATE_EVENT, dto);
}

fn emit_browser_download(app: &AppHandle, entry: &BrowserDownloadEntry) {
    let _ = app.emit_to("main", BROWSER_DOWNLOAD_EVENT, entry);
}

/// 解析浏览器下载保存目录：优先系统「下载」目录（`download_dir`），兜底 `<browser_data_dir>/downloads`。
fn resolve_browser_download_dir(app: &AppHandle, fallback_data_dir: &Path) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .download_dir()
        .ok()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| fallback_data_dir.join("downloads"));
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建下载目录失败：{e}"))?;
    Ok(dir)
}

fn is_windows_reserved_stem(stem: &str) -> bool {
    let upper = stem.split('.').next().unwrap_or(stem).trim().to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
            | "COM¹" | "COM²" | "COM³" | "LPT¹" | "LPT²" | "LPT³"
    )
}

/// 严格清洗浏览器下载建议文件名，拦截路径穿越、非法字符与 Windows 保留设备名。
fn sanitize_download_filename(suggested: &Path, url: &tauri::Url) -> String {
    let raw_name = suggested
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            url.path_segments()
                .and_then(|mut segs| segs.next_back())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        })
        .unwrap_or_default();

    let cleaned: String = raw_name
        .chars()
        .map(|c| {
            if c.is_control()
                || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_end_matches(|c| c == '.' || c == ' ');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return format!("download-{}", now_millis());
    }

    let p = Path::new(trimmed);
    let raw_stem = p
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(trimmed)
        .trim_end_matches(|c| c == '.' || c == ' ');
    let raw_ext = p
        .extension()
        .and_then(|e| e.to_str())
        .map(str::trim)
        .filter(|e| !e.is_empty() && e.len() <= 16 && e.chars().all(|c| c.is_ascii_alphanumeric()));

    let mut stem = if raw_stem.is_empty() || raw_stem == "." || raw_stem == ".." {
        format!("download-{}", now_millis())
    } else {
        truncate_chars(raw_stem, 140)
    };
    if is_windows_reserved_stem(&stem) {
        stem = format!("_{stem}");
    }

    match raw_ext {
        Some(ext) => format!("{stem}.{ext}"),
        None => stem,
    }
}

/// 在目标目录下分配不覆盖已有文件的唯一路径：`name.ext` → `name (1).ext` → `name (2).ext`。
fn allocate_unique_download_path(dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let p = Path::new(file_name);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("download");
    let ext = p.extension().and_then(|e| e.to_str());
    for idx in 1..=999u32 {
        let next = match ext {
            Some(e) if !e.is_empty() => dir.join(format!("{stem} ({idx}).{e}")),
            _ => dir.join(format!("{stem} ({idx})")),
        };
        if !next.exists() {
            return next;
        }
    }
    match ext {
        Some(e) if !e.is_empty() => dir.join(format!("{stem}-{}.{e}", now_millis())),
        _ => dir.join(format!("{stem}-{}", now_millis())),
    }
}

/// 阻止直接执行下载的可执行/脚本文件；此类文件只允许在资源管理器中定位展示。
fn is_safe_to_open_directly(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let low = ext.to_ascii_lowercase();
    // Unknown shell associations may execute code even if their suffix is
    // not on an executable denylist. Only common inert media/doc formats
    // are opened directly; all other downloads can still be revealed.
    matches!(
        low.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "tif" | "tiff"
            | "avif" | "heic" | "mp4" | "m4v" | "webm" | "mov" | "avi" | "mkv"
            | "mp3" | "wav" | "flac" | "m4a" | "aac" | "ogg" | "opus"
            | "pdf" | "txt" | "md" | "csv" | "docx" | "xlsx" | "pptx"
    )
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 解析隔离的 WebView2 数据目录（v2 §9）：`<data_root>/media/gemini/webview/`。
/// Gemini 页面完全由本文件管理，媒体控制工具无权访问（媒体模块用各自的 media/<platform>/webview）。
/// 迁移（旧 `browser-webview/` → 新目录）由 `media::gemini_migration` 在创建实例前完成，并记录「上次有效路径」。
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

    // §9：统一数据布局 media/{gemini,bili,douyin}/webview 与 media/cache；Gemini 目录迁移/回退由迁移模块决定「本次有效路径」。
    // 迁移在旧实例完全退出后、创建新实例前执行（browser_close/teardown 之后由前端或 win_show 触发一次尝试）。
    let dir = crate::media::gemini_migration::effective_gemini_dir(&base);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        // 目录占用/复制失败/两边都有数据时：沿用上次有效路径并提示（§9），不覆盖
        let fallback = crate::media::gemini_migration::legacy_gemini_dir(&base);
        std::fs::create_dir_all(&fallback).map_err(|e2| format!("创建浏览器隔离数据目录失败：{e} / 回退也失败：{e2}"))?;
        eprintln!("[uc-media] Gemini 数据目录切换被拒绝，沿用旧路径 {}：{e}", fallback.display());
        return Ok(fallback);
    }
    Ok(dir)
}

fn history_file_path(data_dir: &Path) -> PathBuf {
    data_dir.join(HISTORY_FILE_NAME)
}

fn history_io_lock() -> &'static Mutex<()> {
    static LOCK: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

static HISTORY_GENERATION: AtomicU64 = AtomicU64::new(0);
static HISTORY_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn current_history_gen() -> u64 {
    HISTORY_GENERATION.load(Ordering::SeqCst)
}

fn read_history_from_disk(data_dir: &Path) -> Vec<BrowserHistoryEntry> {
    let path = history_file_path(data_dir);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    match serde_json::from_str::<Vec<BrowserHistoryEntry>>(&raw) {
        Ok(list) => list,
        Err(_) => {
            // M15: Preserve corrupt file as backup instead of silently destroying it.
            let seq = HISTORY_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let backup = data_dir.join(format!(
                "{HISTORY_FILE_NAME}.corrupt.{}.{seq}",
                now_millis()
            ));
            let _ = std::fs::copy(&path, backup);
            Vec::new()
        }
    }
}

fn write_history_atomic(data_dir: &Path, entries: &[BrowserHistoryEntry]) -> Result<(), String> {
    std::fs::create_dir_all(data_dir).map_err(|e| format!("创建历史目录失败：{e}"))?;
    let path = history_file_path(data_dir);
    let seq = HISTORY_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = data_dir.join(format!(
        "{HISTORY_FILE_NAME}.tmp.{}.{}.{seq}",
        std::process::id(),
        now_millis()
    ));
    let json = serde_json::to_string_pretty(entries)
        .map_err(|e| format!("序列化浏览历史失败：{e}"))?;
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|e| format!("写入历史临时文件失败：{e}"))?;
    f.write_all(json.as_bytes())
        .map_err(|e| format!("写入历史临时文件失败：{e}"))?;
    let _ = f.sync_all();
    drop(f);
    if let Err(e) = std::fs::rename(&tmp_path, &path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("替换历史文件失败：{e}"));
    }
    Ok(())
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn record_history_entry_with_gen(
    data_dir: &Path,
    url: &str,
    title: Option<&str>,
    expected_gen: Option<u64>,
) {
    let trimmed_url = truncate_chars(url.trim(), 2048);
    if trimmed_url.is_empty() {
        return;
    }
    let low = trimmed_url.to_ascii_lowercase();
    if !(low.starts_with("http://") || low.starts_with("https://")) {
        return;
    }

    let _guard = history_io_lock().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(gen) = expected_gen {
        if current_history_gen() != gen {
            // A concurrent `browser_history_clear` ran after this event was queued; do not resurrect.
            return;
        }
    }
    let mut entries = read_history_from_disk(data_dir);
    let mut resolved_title = title
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| truncate_chars(t, 256));

    if let Some(pos) = entries.iter().position(|e| e.url == trimmed_url) {
        let existing = entries.remove(pos);
        if resolved_title.is_none() && !existing.title.trim().is_empty() {
            resolved_title = Some(truncate_chars(&existing.title, 256));
        }
    }

    let entry = BrowserHistoryEntry {
        url: trimmed_url.clone(),
        title: resolved_title.unwrap_or_else(|| truncate_chars(&trimmed_url, 256)),
        visited_at: now_millis(),
    };
    entries.insert(0, entry);
    if entries.len() > MAX_HISTORY_ENTRIES {
        entries.truncate(MAX_HISTORY_ENTRIES);
    }

    let _ = write_history_atomic(data_dir, &entries);
}

#[cfg(test)]
fn record_history_entry(data_dir: &Path, url: &str, title: Option<&str>) {
    record_history_entry_with_gen(data_dir, url, title, None);
}

fn update_latest_history_title_with_gen(
    data_dir: &Path,
    url: &str,
    title: &str,
    expected_gen: Option<u64>,
) {
    let trimmed_title = truncate_chars(title.trim(), 256);
    if trimmed_title.is_empty() {
        return;
    }
    let _guard = history_io_lock().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(gen) = expected_gen {
        if current_history_gen() != gen {
            return;
        }
    }
    let mut entries = read_history_from_disk(data_dir);
    if let Some(entry) = entries.iter_mut().find(|e| e.url == url) {
        if entry.title != trimmed_title {
            entry.title = trimmed_title;
            let _ = write_history_atomic(data_dir, &entries);
        }
    }
}

fn clear_history_serialized(data_dir: &Path) -> Result<(), String> {
    let _guard = history_io_lock().lock().unwrap_or_else(|e| e.into_inner());
    HISTORY_GENERATION.fetch_add(1, Ordering::SeqCst);
    write_history_atomic(data_dir, &[])
}

fn read_history_serialized(data_dir: &Path) -> Vec<BrowserHistoryEntry> {
    let _guard = history_io_lock().lock().unwrap_or_else(|e| e.into_inner());
    read_history_from_disk(data_dir)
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
static BROWSER_RGN_SEQ: AtomicU64 = AtomicU64::new(0);

// Convert a DOM popup's client rectangle to physical child-window coordinates.
// Keep the original rounded outline even when the popup straddles a viewport edge.
#[cfg(target_os = "windows")]
fn popup_cutout_px(
    bounds: BrowserRect,
    overlay: BrowserRect,
    scale: f64,
) -> Option<(i32, i32, i32, i32)> {
    if !scale.is_finite() || scale <= 0.0 ||
        ![bounds.x, bounds.y, bounds.width, bounds.height,
          overlay.x, overlay.y, overlay.width, overlay.height].iter().all(|v| v.is_finite()) ||
        bounds.width <= 0.0 || bounds.height <= 0.0 || overlay.width <= 0.0 || overlay.height <= 0.0
    {
        return None;
    }
    let x = overlay.x - bounds.x;
    let y = overlay.y - bounds.y;
    let right = x + overlay.width;
    let bottom = y + overlay.height;
    if right <= 0.0 || bottom <= 0.0 || x >= bounds.width || y >= bounds.height {
        return None;
    }
    // Coordinates are clipped by the window region operation, not by rounding
    // the popup itself. Bound the GDI inputs to the practical window range.
    let px = [x * scale, y * scale, right * scale, bottom * scale];
    if px.iter().any(|v| !v.is_finite() || v.abs() > 1_000_000.0) { return None; }
    Some((px[0].floor() as i32, px[1].floor() as i32, px[2].ceil() as i32, px[3].ceil() as i32))
}

#[cfg(target_os = "windows")]
fn popup_cutouts_px(
    bounds: BrowserRect,
    overlays: &[NativeOverlayRect],
    scale: f64,
    default_radius_logical: f64,
) -> Vec<(i32, i32, i32, i32, i32)> {
    let mut out = Vec::with_capacity(overlays.len());
    for ov in overlays {
        let rect = BrowserRect { x: ov.x, y: ov.y, width: ov.width, height: ov.height };
        if let Some((l, t, r, b)) = popup_cutout_px(bounds, rect, scale) {
            let radius_logical = ov
                .radius
                .filter(|v| v.is_finite() && *v >= 0.0)
                .unwrap_or(default_radius_logical);
            let radius_px = (radius_logical * scale).round().max(0.0) as i32;
            out.push((l, t, r, b, radius_px));
        }
    }
    out
}

#[cfg(all(test, target_os = "windows"))]
mod popup_cutout_tests {
    use super::*;
    fn rect(x: f64, y: f64, width: f64, height: f64) -> BrowserRect {
        BrowserRect { x, y, width, height }
    }

    #[test]
    fn download_popup_cutout_does_not_change_viewport_and_accounts_for_dpi() {
        let bounds = rect(240.0, 100.0, 900.0, 600.0);
        let popup = rect(780.0, 92.0, 320.0, 100.0);
        assert_eq!(popup_cutout_px(bounds, popup, 1.25), Some((675, -10, 1075, 115)));
        assert_eq!(popup_cutout_px(bounds, rect(245.0, 101.0, 100.0, 80.0), 1.5), Some((7, 1, 158, 122)));
        assert_eq!(popup_cutout_px(bounds, rect(0.0, 0.0, 50.0, 50.0), 1.0), None);
        assert_eq!(popup_cutout_px(bounds, rect(780.0, 92.0, 0.0, 100.0), 1.0), None);
        assert_eq!(popup_cutout_px(bounds, rect(f64::NAN, 92.0, 320.0, 100.0), 1.0), None);
    }

    #[test]
    fn multi_overlay_cutouts_preserve_radii_and_filter_non_intersecting() {
        let bounds = rect(240.0, 100.0, 900.0, 600.0);
        let overlays = vec![
            NativeOverlayRect { x: 200.0, y: 500.0, width: 220.0, height: 180.0, radius: Some(18.0) },
            NativeOverlayRect { x: 800.0, y: 92.0, width: 200.0, height: 80.0, radius: Some(12.0) },
            NativeOverlayRect { x: 10.0, y: 10.0, width: 50.0, height: 50.0, radius: Some(999.0) },
            NativeOverlayRect { x: 500.0, y: 120.0, width: 120.0, height: 32.0, radius: None },
        ];
        let out = popup_cutouts_px(bounds, &overlays, 1.25, 18.0);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0], (-50, 500, 225, 725, 23));
        assert_eq!(out[1], (700, -10, 950, 90, 15));
        assert_eq!(out[2], (325, 25, 475, 65, 23));
    }
}

#[cfg(target_os = "windows")]
mod win_rgn {
    #[link(name = "gdi32")]
    extern "system" {
        fn CreateRectRgn(x1: i32, y1: i32, x2: i32, y2: i32) -> isize;
        fn CreateRoundRectRgn(x1: i32, y1: i32, x2: i32, y2: i32, w: i32, h: i32) -> isize;
        fn DeleteObject(obj: isize) -> i32;
        fn CombineRgn(dest: isize, src1: isize, src2: isize, mode: i32) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn SetWindowRgn(hwnd: isize, hrgn: isize, redraw: i32) -> i32;
    }

    /// Apply outer rounded corners (or rectangular frame when `radius_px == 0`)
    /// and subtract every floating overlay cutout without resizing the WebView.
    pub fn apply_rounded_region_multi(
        hwnd: isize,
        width_px: i32,
        height_px: i32,
        radius_px: i32,
        overlays: &[(i32, i32, i32, i32, i32)],
    ) {
        if hwnd == 0 || width_px <= 1 || height_px <= 1 {
            return;
        }
        unsafe {
            let rgn = if radius_px > 0 {
                let diam = (radius_px * 2).min(width_px).min(height_px);
                CreateRoundRectRgn(0, 0, width_px + 1, height_px + 1, diam, diam)
            } else {
                CreateRectRgn(0, 0, width_px + 1, height_px + 1)
            };
            if rgn != 0 {
                const RGN_DIFF: i32 = 4;
                for &(left, top, right, bottom, cut_radius_px) in overlays {
                    let w = right - left;
                    let h = bottom - top;
                    if w <= 0 || h <= 0 {
                        continue;
                    }
                    // GDI right/bottom are exclusive; add +1 so cutouts match CSS borders cleanly.
                    let cut = if cut_radius_px > 0 {
                        let cut_diam = (cut_radius_px * 2).min(w).min(h);
                        if cut_diam > 0 {
                            CreateRoundRectRgn(left, top, right + 1, bottom + 1, cut_diam, cut_diam)
                        } else {
                            CreateRectRgn(left, top, right + 1, bottom + 1)
                        }
                    } else {
                        CreateRectRgn(left, top, right + 1, bottom + 1)
                    };
                    if cut != 0 {
                        let result = CombineRgn(rgn, rgn, cut, RGN_DIFF);
                        let _ = DeleteObject(cut);
                        if result == 0 {
                            let _ = DeleteObject(rgn);
                            return;
                        }
                    }
                }
                // On success, the OS takes ownership of `rgn`; only delete if SetWindowRgn fails.
                if SetWindowRgn(hwnd, rgn, 1) == 0 {
                    let _ = DeleteObject(rgn);
                }
            }
        }
    }
}

#[cfg(desktop)]
pub(crate) fn apply_webview_cutouts(
    app: &AppHandle,
    wv: &tauri::Webview,
    bounds: BrowserRect,
    outer_radius_logical: f64,
    overlays: &[NativeOverlayRect],
    seq_counter: &'static AtomicU64,
) {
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
        let radius_px = if outer_radius_logical > 0.0 {
            (outer_radius_logical * scale).round() as i32
        } else {
            0
        };
        let cutouts = popup_cutouts_px(bounds, overlays, scale, 18.0);
        let seq = seq_counter.fetch_add(1, Ordering::AcqRel).saturating_add(1);

        let _ = wv.with_webview(move |platform| {
            // Skip stale async closures so closed popups never flash back as dead holes.
            if seq_counter.load(Ordering::Acquire) != seq {
                return;
            }
            let mut parent_hwnd = Default::default();
            if unsafe { platform.controller().ParentWindow(&mut parent_hwnd) }.is_ok() {
                let child_raw = parent_hwnd.0 as isize;
                // Strict guard: never clip the main window itself.
                if child_raw != 0 && child_raw != main_hwnd_raw {
                    win_rgn::apply_rounded_region_multi(child_raw, width_px, height_px, radius_px, &cutouts);
                }
            }
        });
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (app, wv, bounds, outer_radius_logical, overlays, seq_counter);
    }
}

#[cfg(desktop)]
fn apply_child_rounded_corners(app: &AppHandle, wv: &tauri::Webview, bounds: BrowserRect) {
    #[cfg(target_os = "windows")]
    {
        let overlays = app
            .state::<BrowserState>()
            .inner
            .lock()
            .map(|g| g.last_overlays.clone())
            .unwrap_or_default();
        // Align with UC CSS token `--radius-card: 18px`.
        apply_webview_cutouts(app, wv, bounds, 18.0, &overlays, &BROWSER_RGN_SEQ);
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
        // H10: Poll until Tauri unregisters the child webview instead of blind sleep(120ms).
        for _ in 0..24 {
            if app.get_webview(BROWSER_WEBVIEW_LABEL).is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

#[cfg(all(desktop, target_os = "windows"))]
unsafe fn read_core_nav_snapshot(
    core: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2,
) -> (NavSourceUpdate, Option<bool>, Option<bool>) {
    let source = {
        let mut pwstr = Default::default();
        if core.Source(&mut pwstr).is_ok() {
            let s = webview2_com::take_pwstr(pwstr);
            classify_observed_url(&s)
        } else {
            NavSourceUpdate::Unknown
        }
    };
    let can_back = {
        let mut b = Default::default();
        if core.CanGoBack(&mut b).is_ok() {
            Some(b.as_bool())
        } else {
            None
        }
    };
    let can_fwd = {
        let mut f = Default::default();
        if core.CanGoForward(&mut f).is_ok() {
            Some(f.as_bool())
        } else {
            None
        }
    };
    (source, can_back, can_fwd)
}

/// Register native WebView2 `SourceChanged` and `HistoryChanged` COM event handlers so every
/// real URL change (link clicks, HTTP redirects, Back/Forward, `about:blank`, non-HTTP/unknown
/// transitions, and same-document SPA history pushState/replaceState) updates the outer UC
/// address bar & canGoBack/canGoForward without injecting any scripts or relaxing CSP (#6082/#6084).
#[cfg(all(desktop, target_os = "windows"))]
fn attach_windows_webview2_nav_listeners(
    app: &AppHandle,
    wv: &tauri::Webview,
    instance_id: u64,
    data_dir: PathBuf,
) {
    use webview2_com::{HistoryChangedEventHandler, SourceChangedEventHandler};

    let app_for_src = app.clone();
    let dir_for_src = data_dir;
    let app_for_hist = app.clone();

    let _ = wv.with_webview(move |platform| unsafe {
        let Ok(core) = platform.controller().CoreWebView2() else {
            return;
        };

        let mut src_token: i64 = 0;
        let src_handler = SourceChangedEventHandler::create(Box::new(move |sender, args| {
            let Some(core_wv) = sender else {
                return Ok(());
            };
            let (source, can_back, can_fwd) = read_core_nav_snapshot(&core_wv);
            let http_for_history = match &source {
                NavSourceUpdate::Http(u) => Some(u.clone()),
                _ => None,
            };
            let is_new_doc = args
                .and_then(|a| {
                    let mut b = Default::default();
                    a.IsNewDocument(&mut b).ok().map(|_| b.as_bool())
                })
                .unwrap_or(true);
            let st = app_for_src.state::<BrowserState>();
            if let Some(dto) = st.apply_nav_update(
                instance_id,
                source,
                None,
                can_back,
                can_fwd,
                None,
            ) {
                emit_browser_state(&app_for_src, &dto);
                // Record same-document SPA HTTP(S) history changes only (never about:/non-HTTP).
                if !is_new_doc {
                    if let Some(u) = http_for_history {
                        let gen = current_history_gen();
                        record_history_entry_with_gen(&dir_for_src, &u, None, Some(gen));
                    }
                }
            }
            Ok(())
        }));
        let _ = core.add_SourceChanged(&src_handler, &mut src_token);

        let mut hist_token: i64 = 0;
        let hist_handler = HistoryChangedEventHandler::create(Box::new(move |sender, _args| {
            let Some(core_wv) = sender else {
                return Ok(());
            };
            let (source, can_back, can_fwd) = read_core_nav_snapshot(&core_wv);
            let st = app_for_hist.state::<BrowserState>();
            if let Some(dto) = st.apply_nav_update(
                instance_id,
                source,
                None,
                can_back,
                can_fwd,
                None,
            ) {
                emit_browser_state(&app_for_hist, &dto);
            }
            Ok(())
        }));
        let _ = core.add_HistoryChanged(&hist_handler, &mut hist_token);
    });
}

#[cfg(desktop)]
fn sync_live_webview_nav_state(app: &AppHandle, wv: &tauri::Webview, instance_id: u64) {
    #[cfg(target_os = "windows")]
    {
        let app_clone = app.clone();
        let _ = wv.with_webview(move |platform| unsafe {
            let Ok(core) = platform.controller().CoreWebView2() else {
                let st = app_clone.state::<BrowserState>();
                if let Some(dto) = st.apply_nav_update(
                    instance_id,
                    NavSourceUpdate::Unknown,
                    None,
                    None,
                    None,
                    None,
                ) {
                    emit_browser_state(&app_clone, &dto);
                }
                return;
            };
            let (source, can_back, can_fwd) = read_core_nav_snapshot(&core);
            let st = app_clone.state::<BrowserState>();
            if let Some(dto) =
                st.apply_nav_update(instance_id, source, None, can_back, can_fwd, None)
            {
                emit_browser_state(&app_clone, &dto);
            }
        });
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (app, wv, instance_id);
    }
}

#[cfg(desktop)]
fn create_child_webview(
    app: &AppHandle,
    target_url: tauri::Url,
    bounds: BrowserRect,
    data_dir: PathBuf,
    proxy_url: Option<tauri::Url>,
    instance_id: u64,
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
    let dir_for_win_listeners = data_dir.clone();

    let app_for_new_win = app.clone();
    let app_for_dl = app.clone();
    let dir_for_dl = data_dir.clone();
    let mut builder = WebviewBuilder::new(BROWSER_WEBVIEW_LABEL, WebviewUrl::External(target_url))
        .data_directory(data_dir)
        // 关闭 Tauri 宿主级拖拽拦截，让 WebView2 原生接管 Windows 文件拖放，支持直接拖图片/文件进网页输入框。
        .disable_drag_drop_handler()
        .on_download(move |_wv, event| match event {
            DownloadEvent::Requested { url, destination } => {
                let Ok(dl_dir) = resolve_browser_download_dir(&app_for_dl, &dir_for_dl) else {
                    return false;
                };
                let safe_name = sanitize_download_filename(destination.as_path(), &url);
                let target_path = allocate_unique_download_path(&dl_dir, &safe_name);
                let final_name = target_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&safe_name)
                    .to_string();
                let target_str = target_path.to_string_lossy().to_string();
                *destination = target_path;

                let st = app_for_dl.state::<BrowserState>();
                let entry = st.record_download_started(url.to_string(), final_name, target_str);
                emit_browser_download(&app_for_dl, &entry);
                true
            }
            DownloadEvent::Finished { url, path, success } => {
                let st = app_for_dl.state::<BrowserState>();
                if let Some(entry) =
                    st.record_download_finished(url.as_str(), path.as_deref(), success)
                {
                    emit_browser_download(&app_for_dl, &entry);
                }
                true
            }
            _ => true,
        })
        .on_navigation(|url| {
            matches!(url.scheme(), "http" | "https" | "about")
        })
        .on_new_window(move |url, _features| {
            // M17: Keep target=_blank links inside the embedded child webview instead of spawning untracked OS popups.
            if matches!(url.scheme(), "http" | "https") {
                if let Some(wv) = app_for_new_win.get_webview(BROWSER_WEBVIEW_LABEL) {
                    let _ = wv.navigate(url);
                }
            }
            tauri::webview::NewWindowResponse::Deny
        })
        .on_page_load(move |wv, payload| {
            let loaded_url = payload.url().to_string();
            let source_update = classify_observed_url(&loaded_url);
            let http_for_history = match &source_update {
                NavSourceUpdate::Http(u) => Some(u.clone()),
                _ => None,
            };
            let st = app_for_load.state::<BrowserState>();
            match payload.event() {
                PageLoadEvent::Started => {
                    if let Some(dto) = st.apply_nav_update(
                        instance_id,
                        source_update,
                        None,
                        None,
                        None,
                        Some(true),
                    ) {
                        emit_browser_state(&app_for_load, &dto);
                    }
                    sync_live_webview_nav_state(&app_for_load, &wv, instance_id);
                }
                PageLoadEvent::Finished => {
                    let gen = current_history_gen();
                    if let Some(dto) = st.apply_nav_update(
                        instance_id,
                        source_update,
                        None,
                        None,
                        None,
                        Some(false),
                    ) {
                        emit_browser_state(&app_for_load, &dto);
                        if let Some(u) = http_for_history {
                            record_history_entry_with_gen(&dir_for_load, &u, None, Some(gen));
                        }
                    }
                    sync_live_webview_nav_state(&app_for_load, &wv, instance_id);
                }
            }
        })
        .on_document_title_changed(move |_wv, title| {
            let gen = current_history_gen();
            let trimmed = title.trim().to_string();
            if trimmed.is_empty() {
                return;
            }
            let st = app_for_title.state::<BrowserState>();
            if let Some(dto) = st.apply_nav_update(
                instance_id,
                NavSourceUpdate::Unchanged,
                Some(trimmed.clone()),
                None,
                None,
                None,
            ) {
                emit_browser_state(&app_for_title, &dto);
                if dto.url_kind == "http" {
                    if let Some(url) = dto.url {
                        update_latest_history_title_with_gen(
                            &dir_for_title,
                            &url,
                            &trimmed,
                            Some(gen),
                        );
                    }
                }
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
    #[cfg(target_os = "windows")]
    attach_windows_webview2_nav_listeners(app, &child_wv, instance_id, dir_for_win_listeners);
    #[cfg(not(target_os = "windows"))]
    let _ = dir_for_win_listeners;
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
    let dto = app.state::<BrowserState>().mark_closed();
    emit_browser_state(app, &dto);
}

/// 读取当前权威浏览器状态（供前端挂载或窗口恢复时对齐真实 WebView2 URL 与前进/后退能力）。
#[tauri::command]
pub fn browser_get_state(
    app: AppHandle,
    state: tauri::State<'_, BrowserState>,
) -> Result<BrowserStateDto, String> {
    let snap = state.snapshot();
    #[cfg(desktop)]
    if snap.active {
        if let Some(wv) = app.get_webview(BROWSER_WEBVIEW_LABEL) {
            sync_live_webview_nav_state(&app, &wv, snap.instance_id);
        }
    }
    Ok(state.snapshot())
}

/// 打开指定 URL；若子 WebView 尚未创建或代理发生变化，则以独立 `data_directory`（及新代理）异步创建/重建。
/// 对已存在子 WebView 导航时，不提前把请求值冒充为已提交 URL，由真实 WebView2 导航/重定向事件回报最终地址。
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

    let (current_proxy, current_dir, was_active) = {
        let g = state.inner.lock().map_err(|e| e.to_string())?;
        (g.proxy.clone(), g.data_dir.clone(), g.active)
    };
    let proxy_changed = current_proxy != proxy_str;
    let dir_changed = current_dir.as_ref() != Some(&data_dir);
    let url_string = target_url.to_string();

    #[cfg(desktop)]
    {
        let existing = app.get_webview(BROWSER_WEBVIEW_LABEL);
        if existing.is_some() && was_active && !proxy_changed && !dir_changed {
            let wv = existing.unwrap();
            let (pos, size) = sanitized_rect(bounds);
            wv.set_position(pos).map_err(|e| e.to_string())?;
            wv.set_size(size).map_err(|e| e.to_string())?;
            apply_child_rounded_corners(&app, &wv, bounds);
            {
                let mut g = state.inner.lock().map_err(|e| e.to_string())?;
                g.visible = true;
                g.is_loading = true;
                g.last_bounds = Some(bounds);
                g.nav_seq = g.nav_seq.saturating_add(1);
            }
            if let Err(e) = wv.navigate(target_url.clone()) {
                if let Ok(mut g) = state.inner.lock() {
                    g.is_loading = false;
                }
                return Err(e.to_string());
            }
            wv.show().map_err(|e| e.to_string())?;
        } else {
            destroy_child_if_exists(&app).await;
            let new_instance_id = state.begin_new_instance(url_string.clone());
            if let Err(e) = create_child_webview(
                &app,
                target_url.clone(),
                bounds,
                data_dir.clone(),
                proxy_url,
                new_instance_id,
            ) {
                let dto = state.mark_closed();
                emit_browser_state(&app, &dto);
                return Err(e);
            }
            let mut g = state.inner.lock().map_err(|e| e.to_string())?;
            g.visible = true;
            g.proxy = proxy_str;
            g.data_dir = Some(data_dir.clone());
            g.last_bounds = Some(bounds);
        }
    }

    #[cfg(not(desktop))]
    {
        let _ = state.begin_new_instance(url_string.clone());
        let mut g = state.inner.lock().map_err(|e| e.to_string())?;
        g.visible = true;
        g.proxy = proxy_str;
        g.data_dir = Some(data_dir.clone());
        g.last_bounds = Some(bounds);
    }

    let dto = state.snapshot();
    emit_browser_state(&app, &dto);
    Ok(dto)
}

/// 导航控制：`back` | `forward` | `reload`。
/// Windows 上直接调用原生 `ICoreWebView2::GoBack()` / `GoForward()`，不走 JS `eval`；
/// 非 Windows 桌面端仅允许固定无插值字面量命令，不开放任意 eval 通道。
#[tauri::command]
pub fn browser_navigate(app: AppHandle, action: String) -> Result<(), String> {
    #[cfg(desktop)]
    {
        let wv = app
            .get_webview(BROWSER_WEBVIEW_LABEL)
            .ok_or_else(|| "内嵌浏览器尚未打开".to_string())?;
        match action.trim() {
            "back" => {
                #[cfg(target_os = "windows")]
                {
                    wv.with_webview(|platform| unsafe {
                        if let Ok(core) = platform.controller().CoreWebView2() {
                            let _ = core.GoBack();
                        }
                    })
                    .map_err(|e| format!("后退失败：{e}"))?;
                }
                #[cfg(not(target_os = "windows"))]
                {
                    wv.eval("window.history.back();")
                        .map_err(|e| format!("后退失败：{e}"))?;
                }
            }
            "forward" => {
                #[cfg(target_os = "windows")]
                {
                    wv.with_webview(|platform| unsafe {
                        if let Ok(core) = platform.controller().CoreWebView2() {
                            let _ = core.GoForward();
                        }
                    })
                    .map_err(|e| format!("前进失败：{e}"))?;
                }
                #[cfg(not(target_os = "windows"))]
                {
                    wv.eval("window.history.forward();")
                        .map_err(|e| format!("前进失败：{e}"))?;
                }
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

/// 同步子 WebView 位置与尺寸（逻辑像素）以及浮层圆角抠洞。
#[tauri::command]
pub fn browser_set_bounds(
    app: AppHandle,
    state: tauri::State<'_, BrowserState>,
    bounds: BrowserRect,
    overlay: Option<BrowserRect>,
    overlays: Option<Vec<NativeOverlayRect>>,
) -> Result<(), String> {
    let is_visible = {
        let mut g = state.inner.lock().map_err(|e| e.to_string())?;
        g.last_bounds = Some(bounds);
        g.last_overlays = match (overlays, overlay) {
            (Some(list), _) => list,
            (None, Some(one)) => vec![one.into()],
            (None, None) => Vec::new(),
        };
        g.visible
    };
    #[cfg(desktop)]
    if is_visible {
        if let Some(wv) = app.get_webview(BROWSER_WEBVIEW_LABEL) {
            let (pos, size) = sanitized_rect(bounds);
            wv.set_position(pos).map_err(|e| e.to_string())?;
            wv.set_size(size).map_err(|e| e.to_string())?;
            apply_child_rounded_corners(&app, &wv, bounds);
        }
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
    // M16: Copy `last_bounds` and drop MutexGuard BEFORE invoking `with_webview`.
    let last_bounds = {
        let mut g = state.inner.lock().map_err(|e| e.to_string())?;
        g.visible = visible && g.active;
        g.last_bounds
    };
    #[cfg(desktop)]
    if let Some(wv) = app.get_webview(BROWSER_WEBVIEW_LABEL) {
        if visible {
            if let Some(b) = last_bounds {
                let (pos,size)=sanitized_rect(b);
                wv.set_position(pos).map_err(|e|e.to_string())?;
                wv.set_size(size).map_err(|e|e.to_string())?;
                apply_child_rounded_corners(&app, &wv, b);
            }
            wv.show().map_err(|e| e.to_string())?;
        } else {
            #[cfg(target_os = "windows")]
            BROWSER_RGN_SEQ.fetch_add(1, Ordering::AcqRel);
            if state.snapshot().url.as_deref()==Some("https://gemini.google.com/agent") {
                // Keep the authorized original Agent loaded, not overlaid on other UC pages.
                wv.set_position(LogicalPosition::new(-100000.0,-100000.0)).map_err(|e|e.to_string())?;
            } else {
                wv.hide().map_err(|e| e.to_string())?;
            }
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

    // H10: Snapshot current state first; commit `g.proxy` ONLY after recreation succeeds.
    let (last_url, last_url_kind, was_active, was_visible) = {
        let g = state.inner.lock().map_err(|e| e.to_string())?;
        (g.url.clone(), g.url_kind, g.active, g.visible)
    };

    #[cfg(desktop)]
    if was_active {
        if last_url_kind == BrowserUrlKind::Http {
            if let Some(url_str) = last_url {
                let target_url = validate_and_parse_url(&url_str)?;
                destroy_child_if_exists(&app).await;
                let new_instance_id = state.begin_new_instance(target_url.to_string());
                if let Err(e) = create_child_webview(
                    &app,
                    target_url,
                    bounds,
                    data_dir.clone(),
                    proxy_url,
                    new_instance_id,
                ) {
                    let dto = state.mark_closed();
                    emit_browser_state(&app, &dto);
                    return Err(e);
                }
                if !was_visible {
                    if let Some(wv) = app.get_webview(BROWSER_WEBVIEW_LABEL) {
                        let _ = wv.hide();
                    }
                }
            }
        } else {
            // Current active page is non-HTTP / about:blank / unknown; close child cleanly
            // instead of reopening a stale or non-HTTP URL under the new proxy.
            destroy_child_if_exists(&app).await;
            let _ = state.mark_closed();
        }
    }

    {
        let mut g = state.inner.lock().map_err(|e| e.to_string())?;
        g.proxy = proxy_str;
        g.data_dir = Some(data_dir);
        g.last_bounds = Some(bounds);
    }

    let dto = state.snapshot();
    emit_browser_state(&app, &dto);
    Ok(dto)
}

/// 关闭并销毁子 WebView，保留独立 `data_directory` 中的 Cookie/登录态与历史记录。
#[tauri::command]
pub async fn browser_close(
    app: AppHandle,
    state: tauri::State<'_, BrowserState>,
) -> Result<(), String> {
    let _guard = state.lifecycle_lock.lock().await;
    #[cfg(desktop)]
    destroy_child_if_exists(&app).await;
    let dto = state.mark_closed();
    emit_browser_state(&app, &dto);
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
    Ok(read_history_serialized(&data_dir))
}

/// 清空本地浏览历史记录（与读写共用 `history_io_lock` 并递增代际，避免并发回写复活）。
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
    clear_history_serialized(&data_dir)
}

/// 读取当前会话的内嵌浏览器下载记录（最多 50 条，按时间倒序）。
#[tauri::command]
pub fn browser_downloads_list(
    state: tauri::State<'_, BrowserState>,
) -> Result<Vec<BrowserDownloadEntry>, String> {
    Ok(state.list_downloads())
}

/// 清空下载列表展示（仅清理内存记录，不删除硬盘已下载文件）。
#[tauri::command]
pub fn browser_downloads_clear(state: tauri::State<'_, BrowserState>) -> Result<(), String> {
    state.clear_downloads();
    Ok(())
}

/// 打开系统下载目录。
#[tauri::command]
pub fn browser_open_downloads_dir(
    app: AppHandle,
    backend: tauri::State<'_, BackendState>,
) -> Result<(), String> {
    let data_dir = resolve_browser_data_dir(&app, &backend)?;
    let dl_dir = resolve_browser_download_dir(&app, &data_dir)?;
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer.exe")
            .arg(&dl_dir)
            .spawn()
            .map_err(|e| format!("打开下载目录失败：{e}"))?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&dl_dir)
            .spawn()
            .map_err(|e| format!("打开下载目录失败：{e}"))?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(&dl_dir)
            .spawn()
            .map_err(|e| format!("打开下载目录失败：{e}"))?;
        Ok(())
    }
}

/// 安全打开或定位已记录的下载文件（仅允许按 `id` 打开本次会话下载目录内的真实文件；可执行文件仅定位不直接运行）。
#[tauri::command]
pub fn browser_open_download(
    app: AppHandle,
    backend: tauri::State<'_, BackendState>,
    state: tauri::State<'_, BrowserState>,
    id: String,
    reveal: bool,
) -> Result<(), String> {
    let entry = state
        .find_download(id.trim())
        .ok_or_else(|| "未找到对应的下载记录".to_string())?;
    if entry.status != "finished" {
        return Err("该文件尚未下载完成".into());
    }
    let data_dir = resolve_browser_data_dir(&app, &backend)?;
    let dl_dir = resolve_browser_download_dir(&app, &data_dir)?;
    let canon_dir = std::fs::canonicalize(&dl_dir)
        .map_err(|e| format!("解析下载目录失败：{e}"))?;
    let canon_file = std::fs::canonicalize(Path::new(&entry.path))
        .map_err(|_| "文件不存在或已被移走".to_string())?;
    if !canon_file.starts_with(&canon_dir) || !canon_file.is_file() {
        return Err("安全限制：目标文件不在浏览器下载目录内".into());
    }

    let force_reveal = reveal || !is_safe_to_open_directly(&canon_file);

    #[cfg(target_os = "windows")]
    {
        // Strip Windows `\\?\` extended-length prefix so Explorer `/select,` handles it reliably.
        let clean_str = canon_file
            .to_string_lossy()
            .strip_prefix(r"\\?\")
            .map(ToString::to_string)
            .unwrap_or_else(|| canon_file.to_string_lossy().to_string());
        if force_reveal {
            std::process::Command::new("explorer.exe")
                .arg(format!("/select,{clean_str}"))
                .spawn()
                .map_err(|e| format!("定位文件失败：{e}"))?;
        } else {
            std::process::Command::new("explorer.exe")
                .arg(&clean_str)
                .spawn()
                .map_err(|e| format!("打开文件失败：{e}"))?;
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        let mut cmd = std::process::Command::new("open");
        if force_reveal {
            cmd.arg("-R");
        }
        cmd.arg(&canon_file)
            .spawn()
            .map_err(|e| format!("打开文件失败：{e}"))?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let target = if force_reveal {
            canon_file.parent().unwrap_or(&canon_dir)
        } else {
            canon_file.as_path()
        };
        std::process::Command::new("xdg-open")
            .arg(target)
            .spawn()
            .map_err(|e| format!("打开文件失败：{e}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_history_dir(tag: &str) -> PathBuf {
        let seq = HISTORY_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "uc_browser_hist_{tag}_{}_{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn history_clear_cannot_be_resurrected_by_stale_queued_write() {
        let dir = test_history_dir("clear_gen");
        record_history_entry(&dir, "https://gemini.google.com/app", Some("Gemini"));
        assert_eq!(read_history_serialized(&dir).len(), 1);

        let gen_before_clear = current_history_gen();
        clear_history_serialized(&dir).unwrap();
        assert!(read_history_serialized(&dir).is_empty());

        // Stale event captured prior to clear must be ignored and must not resurrect history.
        record_history_entry_with_gen(
            &dir,
            "https://gemini.google.com/old",
            Some("Old"),
            Some(gen_before_clear),
        );
        update_latest_history_title_with_gen(
            &dir,
            "https://gemini.google.com/app",
            "Resurrected",
            Some(gen_before_clear),
        );
        assert!(
            read_history_serialized(&dir).is_empty(),
            "stale write must never resurrect cleared browser history"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_concurrent_writes_and_clear_do_not_corrupt_or_collide() {
        let dir = test_history_dir("concurrent");
        let mut handles = Vec::new();
        for i in 0..8 {
            let d = dir.clone();
            handles.push(std::thread::spawn(move || {
                for j in 0..10 {
                    record_history_entry(
                        &d,
                        &format!("https://example.test/page/{i}/{j}"),
                        Some(&format!("Title {i}-{j}")),
                    );
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let entries = read_history_serialized(&dir);
        assert_eq!(entries.len(), 80);

        clear_history_serialized(&dir).unwrap();
        assert!(read_history_serialized(&dir).is_empty());

        // Corrupt JSON triggers backup instead of silent loss.
        std::fs::write(history_file_path(&dir), "{broken json").unwrap();
        assert!(read_history_serialized(&dir).is_empty());
        let has_backup = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().contains(".corrupt."));
        assert!(has_backup, "corrupt history.json must be backed up");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nav_state_tracks_redirect_back_forward_spa_and_rejects_stale_instance() {
        let state = BrowserState::new();
        let inst1 = state.begin_new_instance("https://example.com/".into());
        let s0 = state.snapshot();
        assert_eq!(s0.url.as_deref(), Some("https://example.com/"));
        assert_eq!(s0.url_kind, "http");
        assert!(!s0.can_go_back);
        assert!(!s0.can_go_forward);

        // Link click + HTTP redirect to IANA reserved page
        let s1 = state
            .apply_nav_update(
                inst1,
                classify_observed_url("https://www.iana.org/domains/reserved"),
                Some("IANA-managed Reserved Domains".into()),
                Some(true),
                Some(false),
                Some(false),
            )
            .unwrap();
        assert_eq!(s1.url.as_deref(), Some("https://www.iana.org/domains/reserved"));
        assert_eq!(s1.url_kind, "http");
        assert!(s1.can_go_back);
        assert!(!s1.can_go_forward);
        assert!(s1.seq > s0.seq);

        // Back button returns to example.com (the exact #6082 bug scenario)
        let s2 = state
            .apply_nav_update(
                inst1,
                classify_observed_url("https://example.com/"),
                None,
                Some(false),
                Some(true),
                Some(false),
            )
            .unwrap();
        assert_eq!(s2.url.as_deref(), Some("https://example.com/"));
        assert_eq!(s2.url_kind, "http");
        assert!(!s2.can_go_back);
        assert!(s2.can_go_forward);
        assert!(s2.seq > s1.seq);

        // Forward button returns to IANA
        let s3 = state
            .apply_nav_update(
                inst1,
                classify_observed_url("https://www.iana.org/domains/reserved"),
                None,
                Some(true),
                Some(false),
                Some(false),
            )
            .unwrap();
        assert_eq!(s3.url.as_deref(), Some("https://www.iana.org/domains/reserved"));
        assert_eq!(s3.url_kind, "http");
        assert!(s3.can_go_back);
        assert!(!s3.can_go_forward);
        assert!(s3.seq > s2.seq);

        // Same-document SPA history.pushState / hash change
        let s4 = state
            .apply_nav_update(
                inst1,
                classify_observed_url("https://www.iana.org/domains/reserved#section-2"),
                None,
                Some(true),
                Some(false),
                None,
            )
            .unwrap();
        assert_eq!(
            s4.url.as_deref(),
            Some("https://www.iana.org/domains/reserved#section-2")
        );
        assert_eq!(s4.url_kind, "http");
        assert!(s4.seq > s3.seq);

        // #6084: Real navigation to about:blank MUST replace stale HTTP origin & clear old title
        let s5 = state
            .apply_nav_update(
                inst1,
                classify_observed_url("about:blank"),
                None,
                Some(true),
                Some(false),
                Some(false),
            )
            .unwrap();
        assert_eq!(s5.url.as_deref(), Some("about:blank"));
        assert_eq!(s5.url_kind, "about");
        assert!(s5.title.is_none());
        assert!(s5.can_go_back);
        assert!(s5.seq > s4.seq);

        // #6084: Real non-HTTP source (e.g. data:/edge://) clears displayed URL and marks non_http
        let s6 = state
            .apply_nav_update(
                inst1,
                classify_observed_url("edge://settings"),
                None,
                Some(true),
                Some(false),
                Some(false),
            )
            .unwrap();
        assert!(s6.url.is_none());
        assert_eq!(s6.url_kind, "non_http");
        assert!(s6.seq > s5.seq);

        // #6084: Native core.Source() read failure is distinguishable as `unknown` and never keeps stale HTTP origin
        let s7 = state
            .apply_nav_update(
                inst1,
                classify_observed_url("https://example.com/before-unknown"),
                Some("Before".into()),
                Some(true),
                Some(false),
                Some(false),
            )
            .unwrap();
        assert_eq!(s7.url.as_deref(), Some("https://example.com/before-unknown"));
        assert_eq!(s7.url_kind, "http");
        let s8 = state
            .apply_nav_update(
                inst1,
                NavSourceUpdate::Unknown,
                None,
                Some(true),
                Some(false),
                None,
            )
            .unwrap();
        assert!(s8.url.is_none());
        assert_eq!(s8.url_kind, "unknown");
        assert!(s8.title.is_none());
        assert!(s8.seq > s7.seq);

        // History recording strictly ignores about:blank and non-HTTP URLs
        let dir = test_history_dir("non_http_history");
        record_history_entry(&dir, "about:blank", Some("Blank"));
        record_history_entry(&dir, "javascript:alert(1)", Some("Evil"));
        assert!(read_history_serialized(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);

        // Rebuild webview (e.g. proxy change) allocates inst2 -> delayed event from inst1 MUST be dropped
        let inst2 = state.begin_new_instance("https://gemini.google.com/app".into());
        assert!(inst2 > inst1);
        assert!(
            state
                .apply_nav_update(
                    inst1,
                    classify_observed_url("https://stale.example/"),
                    None,
                    Some(true),
                    Some(true),
                    Some(false),
                )
                .is_none(),
            "stale event from previous webview instance must be discarded"
        );
        assert_eq!(
            state.snapshot().url.as_deref(),
            Some("https://gemini.google.com/app")
        );

        // Closing webview bumps instance_id and clears url/url_kind so late events from inst2 are ignored
        let closed = state.mark_closed();
        assert!(!closed.active);
        assert!(closed.url.is_none());
        assert_eq!(closed.url_kind, "none");
        assert!(state
            .apply_nav_update(
                inst2,
                classify_observed_url("https://late.example/"),
                None,
                None,
                None,
                None
            )
            .is_none());
    }

    #[test]
    fn download_filename_sanitization_dedup_and_safety_checks() {
        let base_url = tauri::Url::parse("https://gemini.google.com/img/out.png").unwrap();

        // Strips traversal components & illegal Windows characters
        let s1 = sanitize_download_filename(Path::new("../../evil:name*?.png"), &base_url);
        assert_eq!(s1, "evil_name__.png");

        // Protects Windows reserved device names
        let s2 = sanitize_download_filename(Path::new("CON.png"), &base_url);
        assert_eq!(s2, "_CON.png");
        let s3 = sanitize_download_filename(Path::new("nul"), &base_url);
        assert_eq!(s3, "_nul");
        assert_eq!(sanitize_download_filename(Path::new("CON.foo.png"), &base_url), "_CON.foo.png");
        assert_eq!(sanitize_download_filename(Path::new("COM¹.png"), &base_url), "_COM¹.png");

        // Falls back to URL path segment when suggested filename is empty
        let s4 = sanitize_download_filename(Path::new(""), &base_url);
        assert_eq!(s4, "out.png");

        // Deduplicates existing filenames without overwriting
        let dir = test_history_dir("dl_dedup");
        let p0 = allocate_unique_download_path(&dir, "gemini.png");
        assert_eq!(p0.file_name().unwrap(), "gemini.png");
        std::fs::write(&p0, b"a").unwrap();
        let p1 = allocate_unique_download_path(&dir, "gemini.png");
        assert_eq!(p1.file_name().unwrap(), "gemini (1).png");
        std::fs::write(&p1, b"b").unwrap();
        let p2 = allocate_unique_download_path(&dir, "gemini.png");
        assert_eq!(p2.file_name().unwrap(), "gemini (2).png");
        let _ = std::fs::remove_dir_all(&dir);

        // Direct open safety check allows media/docs and blocks executables/scripts
        assert!(is_safe_to_open_directly(Path::new("gemini.png")));
        assert!(is_safe_to_open_directly(Path::new("clip.mp4")));
        assert!(is_safe_to_open_directly(Path::new("report.pdf")));
        assert!(!is_safe_to_open_directly(Path::new("payload.exe")));
        assert!(!is_safe_to_open_directly(Path::new("script.ps1")));
        assert!(!is_safe_to_open_directly(Path::new("run.bat")));
        assert!(!is_safe_to_open_directly(Path::new("shortcut.lnk")));
        for name in ["shortcut.url", "config.inf", "console.msc", "installer.msix", "script.py", "document.docm", "unknown.zzz"] {
            assert!(!is_safe_to_open_directly(Path::new(name)), "{name} must only be revealed");
        }
        assert!(!is_safe_to_open_directly(Path::new("no_ext")));

        // Download state lifecycle
        let st = BrowserState::new();
        let started = st.record_download_started(
            "https://gemini.google.com/img/a.png".into(),
            "a.png".into(),
            r"C:\Users\demo\Downloads\a.png".into(),
        );
        assert_eq!(started.status, "downloading");
        assert_eq!(st.list_downloads().len(), 1);
        let done = st
            .record_download_finished(
                "https://gemini.google.com/img/a.png",
                Some(Path::new(r"C:\Users\demo\Downloads\a.png")),
                true,
            )
            .unwrap();
        assert_eq!(done.id, started.id);
        assert_eq!(done.status, "finished");
        assert!(done.finished_at.is_some());
        st.clear_downloads();
        assert!(st.list_downloads().is_empty());
    }
}
