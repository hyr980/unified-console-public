//! P3 媒体理解（核心引擎；素材来自**合成卡片/本地模拟存储**，真实平台字幕、取帧、音频转录适配器未接入、未验证）。
//!
//! 能力与如实降级（主库设计 §7）：
//!   - 链接识别：从分享文本中认出 B 站（BV 号 / av 号 / b23.tv 短链只识别域名不解析跳转）与抖音（v.douyin.com 短链只标域名、纯数字 itemId）链接。
//!   - 字幕正文：有字幕轨道且有正文 → 返回全文；只有轨道无正文/无字幕 → `subtitle-missing`；受限 → `material-restricted`。
//!   - 按时间取帧：给定秒数，取**不晚于该时刻的最近一帧**（帧带真实时间戳）；超过容差仍无帧 → `frame-missing`；没有画面 → `no-frames`。
//!   - 音频转录：有转录 → 返回分段文本；没有 → `transcript-missing`。
//!   - 任何缺失都明确返回原因码，不拿标题/空数组冒充结果。
//!   - 缓存按「平台+账号+读取权限等级（public/private）+内容」隔离；受限素材（restricted）需要 private_content 权限才可读，缓存键不同，互不可见。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecognizedLink {
    pub platform: &'static str,
    pub kind: &'static str,
    pub content_id: Option<String>,
    pub url: String,
    /// 短链只识别了域名，未解析真实目标（P3 不访问网络）。
    pub needs_resolve: bool,
    /// B 站分集号（来自 `?p=`）；非 B 站链接或无此参数时为 None。至少 1。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
}

fn bili_page_of(url: &reqwest::Url) -> Option<u32> {
    url.query_pairs()
        .find(|(k, _)| k == "p")
        .and_then(|(_, v)| v.parse::<u32>().ok())
        .filter(|p| (1..=100_000).contains(p))
}

fn bili_page_suffix(p: Option<u32>) -> String {
    match p {
        Some(1) => String::new(),
        Some(p) => format!("?p={p}"),
        None => String::new(),
    }
}

/// 从一段分享文本里识别平台链接。纯函数，不访问网络。
pub fn recognize_links(text: &str) -> Vec<RecognizedLink> {
    let mut out: Vec<RecognizedLink> = Vec::new();
    for raw in text.split(|c: char| c.is_whitespace() || matches!(c, '，' | ',' | '。' | '"' | '\'' | '<' | '>' | '（' | '）' | '：' | '(' | '【' | '】')) {
        let tok = raw.trim().trim_end_matches(|c: char| matches!(c, '.' | '!' | ')' | ']' | ';'));
        if tok.is_empty() { continue; }
        let lower = tok.to_ascii_lowercase();
        if (10..=22).contains(&tok.len()) && tok.bytes().all(|b| b.is_ascii_digit()) {
            push_unique(&mut out, RecognizedLink { platform: "douyin", kind: "video", content_id: Some(tok.into()), url: format!("https://www.douyin.com/video/{tok}"), needs_resolve: false, page: None });
            continue;
        }
        let bare_bv = tok.starts_with("BV") && !tok.contains('/');
        // 裸 av 号（av170001 / AV170001）：只认完整 token，避免把 av123abc 当作品。
        let bare_av = !tok.contains('/') && !tok.contains('.') && {
            let lower_tok = tok.to_ascii_lowercase();
            lower_tok.strip_prefix("av").is_some_and(|d| !d.is_empty() && d.len() <= 12 && d.bytes().all(|b| b.is_ascii_digit()))
        };
        let parsed = if lower.starts_with("http://") || lower.starts_with("https://") {
            reqwest::Url::parse(tok)
        } else {
            reqwest::Url::parse(&format!("https://{tok}"))
        };
        let Ok(url) = parsed else { continue };
        if !url.username().is_empty() || url.password().is_some() || url.port().is_some() { continue; }
        let host = url.host_str().unwrap_or("");
        let path = url.path().trim_end_matches('/');
        if matches!(host, "b23.tv" | "v.douyin.com") && !path.is_empty() {
            let platform = if host == "b23.tv" { "bili" } else { "douyin" };
            push_unique(&mut out, RecognizedLink { platform, kind: "short-link", content_id: None, url: url.to_string(), needs_resolve: true, page: None });
            continue;
        }
        if bare_av {
            let lower_tok = tok.to_ascii_lowercase();
            let digits = lower_tok.trim_start_matches("av");
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                push_unique(&mut out, RecognizedLink { platform: "bili", kind: "video", content_id: Some(digits.into()), url: format!("https://www.bilibili.com/video/av{digits}"), needs_resolve: false, page: None });
            }
            continue;
        }
        if bare_bv || host == "bilibili.com" || host.ends_with(".bilibili.com") {
            let code = if bare_bv { tok } else { path.strip_prefix("/video/").unwrap_or("") };
            // 分集号只对视频长链/裸 AV 有意义；裸 BV 无 query。
            let page = if bare_bv { None } else { bili_page_of(&url) };
            let id = if code.starts_with("BV") && code.len() == 12 && code.bytes().all(|b| b.is_ascii_alphanumeric()) {
                Some(code)
            } else {
                code.strip_prefix("av").filter(|d| !d.is_empty() && d.len() <= 12 && d.bytes().all(|b| b.is_ascii_digit()))
            };
            if let Some(id) = id {
                let url = format!("https://www.bilibili.com/video/{code}{}", bili_page_suffix(page));
                push_unique(&mut out, RecognizedLink { platform: "bili", kind: "video", content_id: Some(id.into()), url, needs_resolve: false, page });
            }
            continue;
        }
        if ["douyin.com", "iesdouyin.com"].iter().any(|d| host == *d || host.ends_with(&format!(".{d}"))) {
            let modal = url.query_pairs().find(|(k, _)| k == "modal_id").map(|(_, v)| v.into_owned());
            if let Some(id) = modal.as_deref().or_else(|| path.strip_prefix("/video/"))
                .filter(|d| (10..=22).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit())) {
                push_unique(&mut out, RecognizedLink { platform: "douyin", kind: "video", content_id: Some(id.into()), url: format!("https://www.douyin.com/video/{id}"), needs_resolve: false, page: None });
            }
            continue;
        }

    }
    out
}

fn push_unique(out: &mut Vec<RecognizedLink>, l: RecognizedLink) {
    if !out.iter().any(|x| x.platform == l.platform && x.content_id == l.content_id && x.kind == l.kind && x.url == l.url) {
        out.push(l);
    }
}

/// 一条字幕/转录片段：开始秒、结束秒、文本。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Cue {
    pub from: f64,
    pub to: f64,
    pub text: String,
}

/// 一帧画面：时间戳秒 + 合成帧标识（不含真实画面；真实解码留联验）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Frame {
    pub at: f64,
    pub label: String,
}

/// 媒体理解素材（本地合成/模拟存储；真实适配器产出的结构与此相同）。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Material {
    pub platform: String,
    pub content_id: String,
    pub title: String,
    /// Some(空 vec) = 有字幕轨道但无正文；None = 无字幕。
    pub subtitles: Option<Vec<Cue>>,
    pub frames: Vec<Frame>,
    /// 音频转录；None = 无转录。
    pub transcript: Option<Vec<Cue>>,
    /// 受限素材（试看/仅赞可见等）：需要 private_content 权限。
    pub restricted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Authz {
    /// 只具备公开浏览权限。
    Public,
    /// 具备私人内容权限。
    Private,
}

impl Authz {
    pub fn label(&self) -> &'static str { match self { Authz::Public => "public", Authz::Private => "private" } }
}

/// 按时间取帧的容差（秒）：距目标时刻超过它不算「第 N 秒」。
pub const FRAME_TOLERANCE_SEC: f64 = 2.0;
/// 每类缓存上限（条）；超出按最久未用淘汰。
const MAX_CACHE_ENTRIES: usize = 256;

#[derive(Debug, Clone)]
struct CacheEntry { value: Value, used: u64 }

#[derive(Default)]
pub struct Understanding {
    materials: BTreeMap<(String, String), Material>,
    local_videos: BTreeMap<(String, String), std::path::PathBuf>,
    cache: BTreeMap<String, CacheEntry>,
    tick: u64,
}

impl Understanding {
    pub fn new() -> Self { Self::default() }
    pub fn put_material(&mut self, m: Material) {
        self.cache.retain(|_, entry| entry.value["platform"] != m.platform || entry.value["contentId"] != m.content_id);
        self.materials.insert((m.platform.clone(), m.content_id.clone()), m);
    }
    pub fn put_local_video(&mut self, platform: &str, id: &str, path: std::path::PathBuf) {
        self.local_videos.insert((platform.to_string(), id.to_string()), path);
    }
    pub fn local_video(&self, platform: &str, id: &str) -> Option<&std::path::Path> {
        self.local_videos.get(&(platform.to_string(), id.to_string())).map(|p| p.as_path())
    }
    pub fn material(&self, platform: &str, id: &str) -> Option<&Material> { self.materials.get(&(platform.to_string(), id.to_string())) }

    fn cache_key(kind: &str, platform: &str, id: &str, account: &str, authz: Authz, extra: &str) -> String {
        json!([kind, platform, id, account, authz.label(), extra]).to_string()
    }
    fn cache_get(&mut self, key: &str) -> Option<Value> {
        self.tick += 1;
        if let Some(e) = self.cache.get_mut(key) { e.used = self.tick; return Some(e.value.clone()); }
        None
    }
    fn cache_put(&mut self, key: String, value: Value) {
        self.tick += 1;
        if self.cache.len() >= MAX_CACHE_ENTRIES {
            if let Some(k) = self.cache.iter().min_by_key(|(_, v)| v.used).map(|(k, _)| k.clone()) { self.cache.remove(&k); }
        }
        self.cache.insert(key, CacheEntry { value, used: self.tick });
    }

    fn gate<'a>(&'a self, platform: &str, id: &str, account: &str, authz: Authz) -> Result<&'a Material, (String, &'static str)> {
        if account.trim().is_empty() { return Err(("account-missing".into(), "缺少当前账号，不能读取缓存/素材")); }
        let Some(m) = self.materials.get(&(platform.to_string(), id.to_string())) else { return Err(("material-not-found".into(), "没有这个作品的可用素材（未准备或平台未给出）")); };
        if m.restricted && authz != Authz::Private { return Err(("material-restricted".into(), "该素材受限（仅部分可见/试看），需要私人内容权限")); }
        Ok(m)
    }

    /// 字幕正文。返回值带 `source: "synthetic-material"`（真实站点适配器未接入）。
    pub fn subtitles(&mut self, platform: &str, id: &str, account: &str, authz: Authz) -> Value {
        let key = Self::cache_key("subs", platform, id, account, authz, "");
        if let Some(hit) = self.cache_get(&key) { let mut v = hit; v["cached"] = json!(true); return v; }
        let m = match self.gate(platform, id, account, authz) { Ok(m) => m.clone(), Err((code, msg)) => return json!({"ok": false, "code": code, "missing_reason": msg, "platform": platform, "contentId": id}) };
        let v = match &m.subtitles {
            None => json!({"ok": false, "code": "subtitle-missing", "missing_reason": "该作品没有字幕（平台未提供字幕轨道）", "platform": platform, "contentId": id, "title": m.title}),
            Some(cues) if cues.is_empty() => json!({"ok": false, "code": "subtitle-empty", "missing_reason": "有字幕轨道但没有正文（未拿到字幕文本）", "platform": platform, "contentId": id, "title": m.title}),
            Some(cues) => {
                let text = cues.iter().map(|c| c.text.trim()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n");
                if text.is_empty() {
                    json!({"ok": false, "code": "subtitle-empty", "missing_reason": "字幕轨道的正文为空", "platform": platform, "contentId": id})
                } else {
                    json!({"ok": true, "platform": platform, "contentId": id, "title": m.title, "source": "synthetic-material", "cues": cues, "text": text, "charCount": text.chars().count(), "cached": false})
                }
            }
        };
        if v["ok"] == true { self.cache_put(key, v.clone()); }
        v
    }

    /// 按时间取帧：取不晚于 seconds 的最近帧；距目标超过 FRAME_TOLERANCE_SEC → frame-missing。
    pub fn frame_at(&mut self, platform: &str, id: &str, seconds: f64, account: &str, authz: Authz) -> Value {
        if !seconds.is_finite() || seconds < 0.0 { return json!({"ok": false, "code": "bad-time", "missing_reason": "时间（秒）必须是非负数"}); }
        let extra = seconds.to_bits().to_string();
        let key = Self::cache_key("frame", platform, id, account, authz, &extra);
        if let Some(hit) = self.cache_get(&key) { let mut v = hit; v["cached"] = json!(true); return v; }
        let m = match self.gate(platform, id, account, authz) { Ok(m) => m.clone(), Err((code, msg)) => return json!({"ok": false, "code": code, "missing_reason": msg, "platform": platform, "contentId": id, "atSec": seconds}) };
        if m.frames.is_empty() {
            return json!({"ok": false, "code": "no-frames", "missing_reason": "该素材没有可用画面（无视频流或未提供帧）", "platform": platform, "contentId": id, "atSec": seconds, "title": m.title});
        }
        let mut sorted = m.frames.clone();
        sorted.sort_by(|a, b| a.at.partial_cmp(&b.at).unwrap_or(std::cmp::Ordering::Equal));
        let best = sorted.iter().filter(|f| f.at <= seconds + 1e-9).max_by(|a, b| a.at.partial_cmp(&b.at).unwrap_or(std::cmp::Ordering::Equal));
        match best {
            None => {
                let first = &sorted[0];
                json!({"ok": false, "code": "frame-missing", "missing_reason": format!("{seconds} 秒处没有可用画面（第一帧在 {:.2} 秒）", first.at), "platform": platform, "contentId": id, "atSec": seconds, "nearestSec": first.at})
            }
            Some(f) if seconds - f.at > FRAME_TOLERANCE_SEC => {
                json!({"ok": false, "code": "frame-missing", "missing_reason": format!("{seconds} 秒处没有可用画面（不晚于它的最近一帧在 {:.2} 秒，超出 {:.1} 秒容差）", f.at, FRAME_TOLERANCE_SEC), "platform": platform, "contentId": id, "atSec": seconds, "nearestSec": f.at})
            }
            Some(f) => {
                let v = json!({"ok": true, "platform": platform, "contentId": id, "title": m.title, "source": "synthetic-material", "atSec": seconds, "frame": {"atSec": f.at, "label": f.label}, "deltaSec": ((seconds - f.at) * 1000.0).round() / 1000.0, "toleranceSec": FRAME_TOLERANCE_SEC, "cached": false});
                self.cache_put(key, v.clone());
                v
            }
        }
    }

    /// 音频转录：有转录返回分段与全文；没有 → transcript-missing。
    pub fn transcript(&mut self, platform: &str, id: &str, account: &str, authz: Authz) -> Value {
        let key = Self::cache_key("transcript", platform, id, account, authz, "");
        if let Some(hit) = self.cache_get(&key) { let mut v = hit; v["cached"] = json!(true); return v; }
        let m = match self.gate(platform, id, account, authz) { Ok(m) => m.clone(), Err((code, msg)) => return json!({"ok": false, "code": code, "missing_reason": msg, "platform": platform, "contentId": id}) };
        let v = match &m.transcript {
            None => json!({"ok": false, "code": "transcript-missing", "missing_reason": "该作品没有可用的音频转录（平台未提供或转录失败）", "platform": platform, "contentId": id, "title": m.title}),
            Some(segs) if segs.is_empty() || segs.iter().all(|s| s.text.trim().is_empty()) => json!({"ok": false, "code": "transcript-missing", "missing_reason": "音频转录结果为空", "platform": platform, "contentId": id}),
            Some(segs) => {
                let text = segs.iter().map(|c| c.text.trim()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n");
                json!({"ok": true, "platform": platform, "contentId": id, "title": m.title, "source": "synthetic-material", "segments": segs, "text": text, "cached": false})
            }
        };
        if v["ok"] == true { self.cache_put(key, v.clone()); }
        v
    }

    pub fn cache_len(&self) -> usize { self.cache.len() }
}

/// 真实提帧 / 字幕文件 / 可选转录（本地测试视频；用系统 ffmpeg/ffprobe 子进程，只作用于本地文件，不联网）。
/// 验收范围：本地生成的合成测试视频（testsrc）+ 同名 .srt 字幕文件 + 可选 .transcript.json。
/// 真实平台的视频下载/流地址解析未接入（联验缺口）。
pub mod realvideo {
    use super::Cue;
    use std::path::{Path, PathBuf};
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant, SystemTime};

    pub const MAX_SUBTITLE_BYTES: u64 = 4 * 1024 * 1024;
    pub const MAX_FRAME_BYTES: u64 = 16 * 1024 * 1024;
    pub const FRAMES_MAX_AGE_SECS: u64 = 24 * 3600;
    pub const FRAMES_MAX_BYTES: u64 = 256 * 1024 * 1024;
    const FFPROBE_TIMEOUT_SECS: u64 = 15;
    const FFMPEG_TIMEOUT_SECS: u64 = 30;
    const MAX_STDOUT_BYTES: usize = 4 * 1024 * 1024;
    const MAX_STDERR_BYTES: usize = 256 * 1024;

    fn read_limited_bytes<R: Read>(mut reader: R, limit: usize) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let remain = limit.saturating_sub(buf.len());
                    if remain > 0 {
                        buf.extend_from_slice(&chunk[..n.min(remain)]);
                    }
                }
            }
        }
        buf
    }

    fn run_with_timeout(cmd: &mut Command, timeout: Duration, label: &str) -> Result<(bool, Vec<u8>, Vec<u8>), String> {
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| format!("无法运行 {label}：{e}"))?;
        let out_pipe = child.stdout.take();
        let err_pipe = child.stderr.take();
        let (tx_out, rx_out) = mpsc::channel::<Vec<u8>>();
        let (tx_err, rx_err) = mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            let b = out_pipe.map(|s| read_limited_bytes(s, MAX_STDOUT_BYTES)).unwrap_or_default();
            let _ = tx_out.send(b);
        });
        std::thread::spawn(move || {
            let b = err_pipe.map(|s| read_limited_bytes(s, MAX_STDERR_BYTES)).unwrap_or_default();
            let _ = tx_err.send(b);
        });
        let deadline = Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break st,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        let _ = rx_out.recv_timeout(Duration::from_millis(500));
                        let _ = rx_err.recv_timeout(Duration::from_millis(500));
                        return Err(format!("{label} 执行超时（>{} 秒）", timeout.as_secs()));
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("等待 {label} 失败：{e}"));
                }
            }
        };
        let stdout = rx_out.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
        let stderr = rx_err.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
        Ok((status.success(), stdout, stderr))
    }

    pub fn read_limited_text(path: &Path, max_bytes: u64) -> Option<String> {
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_file() || meta.len() > max_bytes { return None; }
        let file = std::fs::File::open(path).ok()?;
        let mut buf = Vec::new();
        file.take(max_bytes + 1).read_to_end(&mut buf).ok()?;
        if buf.len() as u64 > max_bytes { return None; }
        String::from_utf8(buf).ok()
    }

    pub fn prune_frames_dir(out_dir: &Path, max_age_secs: u64, max_bytes: u64) {
        let Ok(entries) = std::fs::read_dir(out_dir) else { return };
        let now = SystemTime::now();
        let mut files: Vec<(PathBuf, SystemTime, u64)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("png")) != Some(true) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() { continue; }
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            let age = now.duration_since(mtime).unwrap_or_default().as_secs();
            if age > max_age_secs {
                let _ = std::fs::remove_file(&path);
            } else {
                files.push((path, mtime, meta.len()));
            }
        }
        let mut total: u64 = files.iter().map(|(_, _, len)| *len).sum();
        if total > max_bytes {
            files.sort_by_key(|(_, mtime, _)| *mtime);
            for (path, _, len) in files {
                if total <= max_bytes { break; }
                if std::fs::remove_file(&path).is_ok() {
                    total = total.saturating_sub(len);
                }
            }
        }
    }

    fn tool(name: &str) -> String {
        // 允许用环境变量指定（测试/打包环境）；默认直接找 PATH 上的同名程序
        std::env::var(format!("{}_BIN", name.to_ascii_uppercase())).ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| name.to_string())
    }

    /// 用 ffprobe 读取时长（秒）与宽高。失败如实返回原因。
    pub fn probe(video: &Path) -> Result<(f64, u32, u32), String> {
        if !video.is_file() { return Err(format!("视频文件不存在：{}", video.display())); }
        let mut cmd = Command::new(tool("ffprobe"));
        cmd.args(["-v", "error", "-protocol_whitelist", "file", "-select_streams", "v:0", "-show_entries", "stream=width,height,duration", "-show_entries", "format=duration", "-of", "json"])
            .arg(video);
        let (ok, stdout, stderr) = run_with_timeout(&mut cmd, Duration::from_secs(FFPROBE_TIMEOUT_SECS), "ffprobe")?;
        if !ok { return Err(format!("ffprobe 失败：{}", String::from_utf8_lossy(&stderr).chars().take(200).collect::<String>())); }
        let v: serde_json::Value = serde_json::from_slice(&stdout).map_err(|e| format!("ffprobe 输出无法解析：{e}"))?;




        let st = v.pointer("/streams/0").cloned().unwrap_or(serde_json::Value::Null);
        let w = st.get("width").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
        let h = st.get("height").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
        let dur = v.pointer("/format/duration").and_then(|x| x.as_str()).and_then(|s| s.parse::<f64>().ok())
            .or_else(|| st.get("duration").and_then(|x| x.as_str()).and_then(|s| s.parse::<f64>().ok()))
            .unwrap_or(0.0);
        if w == 0 || h == 0 { return Err("ffprobe 没拿到视频宽高（文件不是有效视频？）".into()); }
        Ok((dur, w, h))
    }

    /// 在 at_sec 处提取一帧为 PNG（ffmpeg -ss 精确定位到秒后取一帧）。只写 out_dir 内的文件。
    /// 返回 (文件路径, 宽, 高, 文件字节数)；超出视频时长或不存在的视频明确失败。
    pub fn extract_frame_png(video: &Path, at_sec: f64, out_dir: &Path, name_hint: &str) -> Result<(PathBuf, u32, u32, usize), String> {
        if !at_sec.is_finite() || at_sec < 0.0 { return Err("时间必须是非负数".into()); }
        let (dur, w, h) = probe(video)?;
        if dur > 0.0 && at_sec > dur + 0.05 { return Err(format!("{at_sec} 秒超出视频时长（{dur:.2} 秒）")); }
        std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
        prune_frames_dir(out_dir, FRAMES_MAX_AGE_SECS, FRAMES_MAX_BYTES);
        let safe: String = name_hint.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')).take(48).collect();
        let out = out_dir.join(format!("{}-at{:.2}.png", if safe.is_empty() { "frame" } else { &safe }, at_sec));
        let _ = std::fs::remove_file(&out);
        let mut cmd = Command::new(tool("ffmpeg"));
        cmd.args(["-v", "error", "-protocol_whitelist", "file", "-y", "-ss", &format!("{:.3}", at_sec), "-i"]).arg(video)
            .args(["-frames:v", "1", "-f", "image2", "-c:v", "png"])
            .arg(&out);
        let (ok, _stdout, stderr) = run_with_timeout(&mut cmd, Duration::from_secs(FFMPEG_TIMEOUT_SECS), "ffmpeg")?;
        if !ok { return Err(format!("ffmpeg 提帧失败：{}", String::from_utf8_lossy(&stderr).chars().take(200).collect::<String>())); }
        let meta = std::fs::metadata(&out).map_err(|e| format!("提帧后读不到输出：{e}"))?;
        if meta.len() > MAX_FRAME_BYTES {
            let _ = std::fs::remove_file(&out);
            return Err(format!("ffmpeg 输出帧过大（{} 字节）", meta.len()));
        }




        let bytes = std::fs::read(&out).map_err(|e| format!("提帧后读不到输出：{e}"))?;
        if bytes.len() < 8 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" { return Err("ffmpeg 输出不是合法 PNG".into()); }
        Ok((out, w, h, bytes.len()))
    }

    /// 解析 SRT 字幕（本地测试字幕文件）。没有任何有效字幕条目 → 空 vec（调用方按 subtitle-empty 处理）。
    pub fn parse_srt(text: &str) -> Vec<Cue> {
        let mut cues = Vec::new();
        for block in text.replace("\r\n", "\n").split("\n\n") {
            let lines: Vec<&str> = block.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
            let Some(ti) = lines.iter().position(|l| l.contains("-->")) else { continue };
            let Some((a, b)) = lines[ti].split_once("-->") else { continue };
            let (Some(from), Some(to)) = (srt_time(a.trim()), srt_time(b.trim().split_whitespace().next().unwrap_or(""))) else { continue };
            let body = lines[ti + 1..].join("\n");
            if !body.is_empty() { cues.push(Cue { from, to, text: body }); }
        }
        cues.sort_by(|a, b| a.from.partial_cmp(&b.from).unwrap_or(std::cmp::Ordering::Equal));
        cues
    }

    fn srt_time(s: &str) -> Option<f64> {
        let mut parts = s.split(|c| c == ':' || c == ',');
        let h: f64 = parts.next()?.parse().ok()?;
        let m: f64 = parts.next()?.parse().ok()?;
        let sec: f64 = parts.next()?.parse().ok()?;
        let ms: f64 = parts.next().and_then(|x| x.parse().ok()).unwrap_or(0.0);
        Some(h * 3600.0 + m * 60.0 + sec + ms / 1000.0)
    }

    /// 可选转录接口：本地字幕/转录文件（.transcript.json：Cue 数组）。文件不存在 → None（调用方按 transcript-missing 报）。
    pub fn load_transcript(path: &Path) -> Option<Vec<Cue>> {
        let raw = read_limited_text(path, MAX_SUBTITLE_BYTES)?;
        serde_json::from_str::<Vec<Cue>>(&raw).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(platform: &str, id: &str) -> Material {
        Material {
            platform: platform.into(), content_id: id.into(), title: "合成作品：媒体理解".into(),
            subtitles: Some(vec![Cue { from: 0.0, to: 4.0, text: "第一句字幕".into() }, Cue { from: 34.5, to: 37.2, text: "第三十七秒这里出现了合成标记".into() }]),
            frames: vec![Frame { at: 0.0, label: "frame-0000".into() }, Frame { at: 10.0, label: "frame-0010".into() }, Frame { at: 36.8, label: "frame-0036.8".into() }, Frame { at: 60.0, label: "frame-0060".into() }],
            transcript: Some(vec![Cue { from: 34.0, to: 38.0, text: "旁白：第三十七秒的合成标记".into() }]),
            restricted: false,
        }
    }

    #[test]
    fn recognize_bilibili_and_douyin_links_without_network() {
        let links = recognize_links("看这个 https://www.bilibili.com/video/BV1xx411c7mD?share_source=copy 还有 https://www.bilibili.com/video/av170001 和 BV1xx411c7mD");
        assert_eq!(links.iter().filter(|l| l.platform == "bili" && l.kind == "video").count(), 2, "{links:?}");
        assert!(links.iter().any(|l| l.content_id.as_deref() == Some("BV1xx411c7mD") && !l.needs_resolve));
        assert!(links.iter().any(|l| l.content_id.as_deref() == Some("170001")));
        // 抖音长链 + 纯数字
        let d = recognize_links("https://www.douyin.com/video/7123456789012345678 复制打开 7123456789012345678");
        assert!(d.iter().any(|l| l.platform == "douyin" && l.content_id.as_deref() == Some("7123456789012345678")));
        // 短链：只识别域名、不强解目标
        let s = recognize_links("https://b23.tv/abc123 和 https://v.douyin.com/iXYZ/");
        assert!(s.iter().any(|l| l.platform == "bili" && l.kind == "short-link" && l.needs_resolve && l.content_id.is_none()));
        assert!(s.iter().any(|l| l.platform == "douyin" && l.kind == "short-link" && l.needs_resolve));
        assert!(recognize_links("https://b23.tv.example.org/a https://example.org/?x=b23.tv/a https://notdouyin.com/video/7123456789012345678 BV1xx411c7mDextra").is_empty());
        assert_eq!(recognize_links("链接：https://www.douyin.com/?modal_id=7123456789012345678").len(), 1);
        // 无关文本/无链接
        assert!(recognize_links("今天天气不错，聊聊天").is_empty());
        // 太短的数字不算作品 id
        assert!(recognize_links("订单号 123456").is_empty());
    }

    #[test]
    fn subtitles_frames_transcript_return_actual_material_and_state_time() {
        let mut u = Understanding::new();
        u.put_material(sample("bili", "BV1xx411c7mD"));
        let s = u.subtitles("bili", "BV1xx411c7mD", "acct-1", Authz::Public);
        assert_eq!(s["ok"], true, "{s}");
        assert!(s["text"].as_str().unwrap().contains("第三十七秒这里出现了合成标记"), "实际字幕正文：{s}");
        assert_eq!(s["source"], "synthetic-material");
        // 第 37 秒：取不晚于 37 的最近帧 → 36.8 秒那帧；差值 0.2 秒
        let f = u.frame_at("bili", "BV1xx411c7mD", 37.0, "acct-1", Authz::Public);
        assert_eq!(f["ok"], true, "{f}");
        assert_eq!(f["frame"]["label"], "frame-0036.8");
        assert_eq!(f["frame"]["atSec"], 36.8);
        assert_eq!(f["deltaSec"], 0.2);
        // 不同秒数取到不同帧（不是固定返回同一张）
        assert_eq!(u.frame_at("bili", "BV1xx411c7mD", 11.0, "acct-1", Authz::Public)["frame"]["label"], "frame-0010");
        assert_eq!(u.frame_at("bili", "BV1xx411c7mD", 0.5, "acct-1", Authz::Public)["frame"]["label"], "frame-0000");
        // 转录正文
        let t = u.transcript("bili", "BV1xx411c7mD", "acct-1", Authz::Public);
        assert_eq!(t["ok"], true, "{t}");
        assert!(t["text"].as_str().unwrap().contains("第三十七秒的合成标记"));
        assert_eq!(t["segments"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn missing_materials_degrade_explicitly_and_never_fake_success() {
        let mut u = Understanding::new();
        u.put_material(sample("bili", "BV1xx411c7mD"));
        // 无字幕轨道
        let mut no_sub = sample("bili", "BV1noSub"); no_sub.subtitles = None; u.put_material(no_sub);
        let s = u.subtitles("bili", "BV1noSub", "acct-1", Authz::Public);
        assert_eq!(s["code"], "subtitle-missing", "{s}");
        assert!(s.get("text").is_none(), "缺失时不得给正文：{s}");
        // 有轨道无正文
        let mut empty_sub = sample("bili", "BV1empty"); empty_sub.subtitles = Some(vec![]); u.put_material(empty_sub);
        assert_eq!(u.subtitles("bili", "BV1empty", "acct-1", Authz::Public)["code"], "subtitle-empty");
        // 无画面
        let mut no_frames = sample("bili", "BV1noFrames"); no_frames.frames.clear(); u.put_material(no_frames);
        assert_eq!(u.frame_at("bili", "BV1noFrames", 37.0, "acct-1", Authz::Public)["code"], "no-frames");
        // 有帧但 37 秒处离最近帧超过容差（只有 0s 与 60s 的帧）
        let mut sparse = sample("bili", "BV1sparse"); sparse.frames = vec![Frame { at: 0.0, label: "f0".into() }, Frame { at: 60.0, label: "f60".into() }]; u.put_material(sparse);
        let f = u.frame_at("bili", "BV1sparse", 37.0, "acct-1", Authz::Public);
        assert_eq!(f["code"], "frame-missing", "{f}");
        assert!(f.get("frame").is_none());
        assert_eq!(f["nearestSec"], 0.0);
        // 早于第一帧
        let early = u.frame_at("bili", "BV1xx411c7mD", 0.0, "acct-1", Authz::Public);
        assert_eq!(early["ok"], true);
        let mut late_start = sample("bili", "BV1late"); late_start.frames = vec![Frame { at: 30.0, label: "f30".into() }]; u.put_material(late_start);
        assert_eq!(u.frame_at("bili", "BV1late", 5.0, "acct-1", Authz::Public)["code"], "frame-missing");
        // 无转录
        let mut no_tr = sample("bili", "BV1noTr"); no_tr.transcript = None; u.put_material(no_tr);
        assert_eq!(u.transcript("bili", "BV1noTr", "acct-1", Authz::Public)["code"], "transcript-missing");
        let mut empty_tr = sample("bili", "BV1emptyTr"); empty_tr.transcript = Some(vec![]); u.put_material(empty_tr);
        assert_eq!(u.transcript("bili", "BV1emptyTr", "acct-1", Authz::Public)["code"], "transcript-missing");
        // 不存在的素材 / 非法时间 / 缺账号
        assert_eq!(u.subtitles("bili", "BV1nope", "acct-1", Authz::Public)["code"], "material-not-found");
        assert_eq!(u.frame_at("bili", "BV1xx411c7mD", -1.0, "acct-1", Authz::Public)["code"], "bad-time");
        assert_eq!(u.frame_at("bili", "BV1xx411c7mD", 12.0, "", Authz::Public)["code"], "account-missing");
        assert_eq!(u.subtitles("bili", "BV1xx411c7mD", "  ", Authz::Public)["code"], "account-missing");
    }

    #[test]
    fn replacing_material_revokes_cached_public_access() {
        let mut u = Understanding::new();
        let mut m = sample("bili", "id");
        m.frames = vec![Frame { at: 1.0, label: "first".into() }];
        u.put_material(m.clone());
        assert_eq!(u.subtitles("bili", "id", "a", Authz::Public)["ok"], true);
        assert_eq!(u.frame_at("bili", "id", 1.0, "a", Authz::Public)["ok"], true);
        assert_eq!(u.frame_at("bili", "id", 0.9999, "a", Authz::Public)["code"], "frame-missing");
        m.restricted = true;
        u.put_material(m);
        assert_eq!(u.subtitles("bili", "id", "a", Authz::Public)["code"], "material-restricted");
        assert_eq!(u.cache_len(), 0);
    }

    #[test]
    fn restricted_material_needs_private_permission_and_cache_is_isolated_by_account_and_level() {
        let mut u = Understanding::new();
        let mut r = sample("bili", "BV1restricted"); r.restricted = true; u.put_material(r);
        // 无私人内容权限 → 拒绝，且不得进缓存
        let denied = u.subtitles("bili", "BV1restricted", "acct-1", Authz::Public);
        assert_eq!(denied["code"], "material-restricted", "{denied}");
        assert!(denied.get("text").is_none());
        assert_eq!(u.cache_len(), 0, "被拒绝的读取不得写入缓存");
        // 有私人内容权限 → 可读；写入 private 键缓存
        let ok = u.subtitles("bili", "BV1restricted", "acct-1", Authz::Private);
        assert_eq!(ok["ok"], true, "{ok}");
        assert_eq!(u.cache_len(), 1);
        // 同一账号用 public 权限再读 → 仍拒绝（不能命中 private 缓存）
        assert_eq!(u.subtitles("bili", "BV1restricted", "acct-1", Authz::Public)["code"], "material-restricted");
        // 另一个账号私权读 → 不复用 acct-1 的缓存（cached=false，独立键）
        let other = u.subtitles("bili", "BV1restricted", "acct-2", Authz::Private);
        assert_eq!(other["ok"], true);
        assert_eq!(other["cached"], false, "缓存按账号隔离：{other}");
        // 同账号同权限再读 → 命中缓存
        let again = u.subtitles("bili", "BV1restricted", "acct-1", Authz::Private);
        assert_eq!(again["cached"], true, "{again}");
        // 公开素材：public 与 private 的缓存互不串（键含权限等级）；读到的内容一致
        u.put_material(sample("douyin", "7123456789012345678"));
        let a = u.frame_at("douyin", "7123456789012345678", 37.0, "acct-1", Authz::Public);
        let b = u.frame_at("douyin", "7123456789012345678", 37.0, "acct-1", Authz::Private);
        assert_eq!(a["ok"], true, "{a}");
        assert_eq!(b["ok"], true);
        assert_eq!(b["cached"], false, "不同权限等级的缓存键分开：{b}");
        // 不同秒数的缓存分开
        let c = u.frame_at("douyin", "7123456789012345678", 11.0, "acct-1", Authz::Public);
        assert_eq!(c["cached"], false);
        assert_eq!(c["frame"]["label"], "frame-0010");
    }
}
