//! 远程成员「图片透传兼容」开关（P1 收尾新增；默认关闭）。
//!
//! 背景：远程成员（如网页版 Gemini）的客户端只能读文字。带截图的工具结果默认仍是原来的
//! JSON 文本（不含图片）；只有被显式授权、且**由可信认证层给出**的成员/凭据标识命中白名单时，
//! 才把**本次已授权截图**转成标准 MCP image 内容块（或按需压成 JPEG 后以 Base64 文本回退）。
//!
//! 安全边界：
//!   - 身份只来自进程环境（本地 stdio：`CONSOLE_AGENT_ID`）或网关认证上下文（`bearer:<id>` /
//!     `oauth:<client_id>`），**绝不看请求参数里自报的成员/会话字段**；共用同一身份而无法区分的
//!     客户端一律视为「不在白名单」→ 保持原结果。
//!   - 只处理**本次工具结果里由 UC 服务端签发的截图 ID**（browser_control screenshot 回包里
//!     的 `screenshotId`），由 console-media 校验「签发给谁、是否过期」后才给字节；本模块不读任意路径。
//!   - 图片字节必须通过魔数与尺寸校验；超过上限或无法确认一律明确失败（不返回图片块，不假成功）。
//!   - 截图 ID 绑定成员、会话、目标（平台/实例）、视口、缩放、DPI、偏移与有效期；坐标映射拒绝过期/越界/跨成员。
//!   - 未获授权时字节级不改写原结果（Dot 等其他成员零额外编码）。
//!   - 口径（#2031）：外部截图工具要出图，须把图像对象本身传给 inspect(...)（或等价地输出内联 image 块）；
//!     序列化图像对象或只输出其字段不保证出图——收到纯元数据时只明确报告缺失，不猜测、不读路径、不先定因。
//!   - 尺寸与坐标：直传原图保留「原图尺寸」；JPEG 文本回退是缩图，记录同时给出缩图宽高与 originalWidth/originalHeight，
//!     坐标回映以原图为准（ImageSpace::to_original / map_point_in_space），拿缩图坐标当原图坐标会被拒绝（wrong-image-space）。

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_MAX_BYTES: usize = 1_500_000;
pub const DEFAULT_TTL_SECONDS: u64 = 120;
pub const MAX_ALLOWED_BYTES: usize = 8 * 1024 * 1024;
/// JPEG 文本回退硬上限（#2029）：长边 1024、JPEG 72KiB、Base64 96KiB。
pub const JPEG_FALLBACK_MAX_LONG_EDGE: u32 = 1024;
pub const JPEG_FALLBACK_MAX_BYTES: usize = 72 * 1024;
pub const JPEG_FALLBACK_MAX_BASE64_BYTES: usize = 96 * 1024;

fn default_max_bytes() -> usize { DEFAULT_MAX_BYTES }
fn default_ttl() -> u64 { DEFAULT_TTL_SECONDS }
fn default_max_scale() -> f64 { 4.0 }
fn default_true() -> bool { true }

/// 落盘策略（`<data_root>/remote-mcp/image-passthrough.json`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImagePassthroughPolicy {
    /// 总开关，默认关。
    #[serde(default)]
    pub enabled: bool,
    /// 获授权的可信主体标识（精确匹配）：`local:<agentId>` / `bearer:<tokenId>` / `oauth:<clientId>`。
    /// 不存昵称、不做模糊匹配；默认空 = 没有任何成员开启。
    #[serde(default)]
    pub allowed_principals: Vec<String>,
    /// 是否允许把图片压成 JPEG 后以 Base64 文本回退（给只收文字的成员）。
    #[serde(default)]
    pub jpeg_text_fallback: bool,
    /// 纯 image 块（PNG 原图）字节上限。
    #[serde(default = "default_max_bytes")]
    pub max_bytes: usize,
    /// JPEG 回退的目标质量（30..95）。
    #[serde(default = "jpeg_quality_default")]
    pub jpeg_quality: u8,
    /// 截图记录有效期（秒）；也用于坐标映射的过期判定。
    #[serde(default = "default_ttl")]
    pub ttl_seconds: u64,
    /// 允许的最大缩放（CSS→物理像素映射用）；超过视为越界。
    #[serde(default = "default_max_scale")]
    pub max_scale: f64,
    /// JPEG 回退的长边上限（最大 1024；只能收紧不能放宽超过硬上限）。
    #[serde(default = "jpeg_long_edge_default")]
    pub jpeg_max_long_edge: u32,
    /// JPEG 回退的 JPEG 字节上限（最大 72KiB）。
    #[serde(default = "jpeg_max_bytes_default")]
    pub jpeg_max_bytes: usize,
    /// JPEG 回退的 Base64 文本长度上限（最大 96KiB）。
    #[serde(default = "jpeg_max_base64_default")]
    pub jpeg_max_base64_bytes: usize,
}

fn jpeg_quality_default() -> u8 { 72 }
fn jpeg_long_edge_default() -> u32 { JPEG_FALLBACK_MAX_LONG_EDGE }
fn jpeg_max_bytes_default() -> usize { JPEG_FALLBACK_MAX_BYTES }
fn jpeg_max_base64_default() -> usize { JPEG_FALLBACK_MAX_BASE64_BYTES }

impl Default for ImagePassthroughPolicy {
    fn default() -> Self {
        Self { enabled: false, allowed_principals: Vec::new(), jpeg_text_fallback: false, max_bytes: DEFAULT_MAX_BYTES, jpeg_quality: 72, ttl_seconds: DEFAULT_TTL_SECONDS, max_scale: 4.0, jpeg_max_long_edge: JPEG_FALLBACK_MAX_LONG_EDGE, jpeg_max_bytes: JPEG_FALLBACK_MAX_BYTES, jpeg_max_base64_bytes: JPEG_FALLBACK_MAX_BASE64_BYTES }
    }
}

impl ImagePassthroughPolicy {
    pub fn normalize(&mut self) {
        self.allowed_principals = self.allowed_principals.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        self.allowed_principals.sort();
        self.allowed_principals.dedup();
        self.max_bytes = self.max_bytes.clamp(16 * 1024, MAX_ALLOWED_BYTES);
        self.jpeg_quality = self.jpeg_quality.clamp(30, 95);
        // 回退上限只能向下收紧：超过硬上限一律钉回硬上限
        self.jpeg_max_long_edge = self.jpeg_max_long_edge.clamp(64, JPEG_FALLBACK_MAX_LONG_EDGE);
        self.jpeg_max_bytes = self.jpeg_max_bytes.clamp(8 * 1024, JPEG_FALLBACK_MAX_BYTES);
        self.jpeg_max_base64_bytes = self.jpeg_max_base64_bytes.clamp(12 * 1024, JPEG_FALLBACK_MAX_BASE64_BYTES);
        self.ttl_seconds = self.ttl_seconds.clamp(5, 600);
        if !(1.0..=8.0).contains(&self.max_scale) { self.max_scale = 4.0; }
    }

    /// 是否对该可信主体开启透传（开关关 → 永远否）。
    pub fn allows(&self, principal: &str) -> bool {
        self.enabled && !principal.is_empty() && self.allowed_principals.iter().any(|p| p == principal)
    }
}

pub fn policy_path(data_root: &Path) -> PathBuf {
    data_root.join("remote-mcp").join("image-passthrough.json")
}

pub fn load_policy(data_root: &Path) -> ImagePassthroughPolicy {
    let mut p: ImagePassthroughPolicy = std::fs::read_to_string(policy_path(data_root)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    p.normalize();
    p
}

pub fn save_policy(data_root: &Path, mut p: ImagePassthroughPolicy) -> Result<ImagePassthroughPolicy, String> {
    p.normalize();
    let path = policy_path(data_root);
    if let Some(dir) = path.parent() { std::fs::create_dir_all(dir).map_err(|e| format!("创建目录失败：{e}"))?; }
    let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(&p).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    Ok(p)
}

/// 从设置页/管理端提交的补丁更新策略：只允许改这几个字段，未知字段拒绝（避免误写权限）。
pub fn apply_policy_patch(data_root: &Path, patch: &Value) -> Result<ImagePassthroughPolicy, String> {
    let mut p = load_policy(data_root);
    let obj = patch.as_object().ok_or("补丁必须是对象")?;
    for (k, v) in obj {
        match k.as_str() {
            "enabled" => p.enabled = v.as_bool().ok_or("enabled 必须是布尔值")?,
            "jpegTextFallback" => p.jpeg_text_fallback = v.as_bool().ok_or("jpegTextFallback 必须是布尔值")?,
            "allowedPrincipals" => {
                let arr = v.as_array().ok_or("allowedPrincipals 必须是字符串数组")?;
                let mut out = Vec::new();
                for x in arr {
                    let s = x.as_str().ok_or("allowedPrincipals 必须是字符串数组")?.trim();
                    let ok = s == "local:cat" || s == "local:fish" || s.starts_with("local:") || s.starts_with("bearer:") || s.starts_with("oauth:");
                    if !ok { return Err(format!("主体标识格式不合法：{s}（须为 local:/bearer:/oauth: 前缀的认证标识，不接受昵称）")); }
                    out.push(s.to_string());
                }
                p.allowed_principals = out;
            }
            "maxBytes" => p.max_bytes = v.as_u64().ok_or("maxBytes 必须是整数")? as usize,
            "jpegQuality" => p.jpeg_quality = v.as_u64().ok_or("jpegQuality 必须是整数")? as u8,
            "ttlSeconds" => p.ttl_seconds = v.as_u64().ok_or("ttlSeconds 必须是整数")?,
            "maxScale" => p.max_scale = v.as_f64().ok_or("maxScale 必须是数字")?,
            "jpegMaxLongEdge" => p.jpeg_max_long_edge = v.as_u64().ok_or("jpegMaxLongEdge 必须是整数")? as u32,
            "jpegMaxBytes" => p.jpeg_max_bytes = v.as_u64().ok_or("jpegMaxBytes 必须是整数")? as usize,
            "jpegMaxBase64Bytes" => p.jpeg_max_base64_bytes = v.as_u64().ok_or("jpegMaxBase64Bytes 必须是整数")? as usize,
            other => return Err(format!("未知字段：{other}")),
        }
    }
    save_policy(data_root, p)
}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// 截图记录：一张由本服务签发的截图，绑定到成员/会话/目标/视口/缩放/DPI/偏移/有效期。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotBinding {
    pub id: String,
    /// 获授权取图的可信主体（本地成员标识 `local:<agentId>`；远程为签发时网关认证主体）。
    pub principal: String,
    pub session: String,
    pub target: String,
    pub viewport_width: f64,
    pub viewport_height: f64,
    pub scale: f64,
    pub dpi: f64,
    pub offset_x: f64,
    pub offset_y: f64,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MapError {
    Expired,
    WrongPrincipal,
    WrongSession,
    WrongTarget,
    OutOfBounds,
    BadScale,
    /// 坐标用的是缩图（回退 JPEG）尺寸——必须先按原图尺寸换算成原图坐标再映射。
    WrongImageSpace,
}

impl MapError {
    pub fn code(&self) -> &'static str {
        match self {
            MapError::Expired => "screenshot-expired",
            MapError::WrongPrincipal => "cross-member",
            MapError::WrongSession => "cross-session",
            MapError::WrongTarget => "wrong-target",
            MapError::OutOfBounds => "out-of-bounds",
            MapError::BadScale => "bad-scale",
            MapError::WrongImageSpace => "wrong-image-space",
        }
    }
}

/// 把截图上的 CSS 坐标点映射为**实际工具坐标系**（物理像素）的点击点；
/// 校验归属（成员/会话/目标）、有效期、缩放范围与越界。
pub fn map_point(b: &ScreenshotBinding, principal: &str, session: &str, target: &str, css_x: f64, css_y: f64, now: i64) -> Result<(i64, i64), MapError> {
    if b.principal != principal { return Err(MapError::WrongPrincipal); }
    if b.session != session { return Err(MapError::WrongSession); }
    if b.target != target { return Err(MapError::WrongTarget); }
    if now > b.expires_at_ms { return Err(MapError::Expired); }
    if !(0.5..=8.0).contains(&b.scale) || b.scale <= 0.0 || b.dpi <= 0.0 { return Err(MapError::BadScale); }
    if !css_x.is_finite() || !css_y.is_finite() || css_x < 0.0 || css_y < 0.0 || css_x >= b.viewport_width || css_y >= b.viewport_height {
        return Err(MapError::OutOfBounds);
    }
    // 物理像素 = CSS 坐标 × 缩放；偏移是截图在页面中的原点（CSS 像素）
    let px = (css_x * b.scale + b.offset_x).round() as i64;
    let py = (css_y * b.scale + b.offset_y).round() as i64;
    if px < 0 || py < 0 { return Err(MapError::OutOfBounds); }
    Ok((px, py))
}

/// 一张截图实际交付的图像尺寸与坐标系（原图 / 压缩回退缩图）。
/// 坐标映射始终以**原图**为准：调用方若拿的是缩图坐标，先按 原图/缩图 比例换回原图再映射。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageSpace {
    /// 本次交付给调用方的图像尺寸（缩图或原图）。
    pub width: u32,
    pub height: u32,
    /// 截图记录里的原图尺寸（桌面实际画的那张）。
    pub original_width: u32,
    pub original_height: u32,
}

impl ImageSpace {
    pub fn is_original(&self) -> bool {
        self.width == self.original_width && self.height == self.original_height
    }
    /// 把本次交付图像上的点 (x, y) 换算为原图像素坐标；越界/比例不符拒绝。
    pub fn to_original(&self, x: f64, y: f64) -> Result<(f64, f64), MapError> {
        if self.width == 0 || self.height == 0 || self.original_width == 0 || self.original_height == 0 { return Err(MapError::BadScale); }
        if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 || x >= self.width as f64 || y >= self.height as f64 { return Err(MapError::OutOfBounds); }
        if self.is_original() { return Ok((x, y)); }
        // 缩图保持比例（最近邻缩放可能取整差 1px，比例容差 1.5%）；比例不符说明调用方用错了图，拒绝
        let rx = self.width as f64 / self.original_width as f64;
        let ry = self.height as f64 / self.original_height as f64;
        if (rx - ry).abs() > 0.015 * rx.max(ry) { return Err(MapError::WrongImageSpace); }
        let ox = (x * self.original_width as f64 / self.width as f64).min(self.original_width as f64 - 1.0);
        let oy = (y * self.original_height as f64 / self.height as f64).min(self.original_height as f64 - 1.0);
        Ok((ox, oy))
    }
}

/// 在指定图像坐标系里取原图像素点 (orig_x, orig_y)（整数像素，左闭右开），供工具点击用。
/// 例：原图 2048×1365，缩图 1024×683；用缩图坐标 (512, 341) → 原图 (1024, 682)。
pub fn map_point_in_space(space: &ImageSpace, x: f64, y: f64) -> Result<(i64, i64), MapError> {
    let (ox, oy) = space.to_original(x, y)?;
    // 取比例落点最近的原图像素（round，避免 199.999… 被 floor 成 199；夹在原图范围内）
    let px = ox.round().clamp(0.0, (space.original_width as f64) - 1.0) as i64;
    let py = oy.round().clamp(0.0, (space.original_height as f64) - 1.0) as i64;
    Ok((px, py))
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImageMeta {
    pub mime: &'static str,
    pub width: u32,
    pub height: u32,
}

/// 只认 PNG / JPEG 魔数；其余一律拒绝（不读任意路径，不猜类型）。
pub fn sniff_image(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes[..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] { return Some("image/png"); }
    if bytes.len() >= 3 && bytes[..3] == [0xFF, 0xD8, 0xFF] { return Some("image/jpeg"); }
    None
}

/// 解码图片并做尺寸上限校验（防解压炸弹：最大 8192×8192、最多 4000 万像素）。
pub fn inspect_image(bytes: &[u8]) -> Result<ImageMeta, String> {
    let mime = sniff_image(bytes).ok_or("图片魔数不合法（只接受 PNG/JPEG）")?;
    if mime == "image/png" {
        let dec = png::Decoder::new(std::io::Cursor::new(bytes));
        let reader = dec.read_info().map_err(|e| format!("PNG 头无效：{e}"))?;
        let (w, h) = reader.info().size();
        if w == 0 || h == 0 || w > 8192 || h > 8192 || (w as u64) * (h as u64) > 40_000_000 { return Err(format!("PNG 尺寸超出上限：{w}x{h}")); }
        Ok(ImageMeta { mime: "image/png", width: w, height: h })
    } else {
        // JPEG：只解析 SOF 段拿宽高，不整图解码
        let (w, h) = jpeg_dimensions(bytes).ok_or("JPEG 头无效")?;
        if w == 0 || h == 0 || w > 8192 || h > 8192 { return Err(format!("JPEG 尺寸超出上限：{w}x{h}")); }
        Ok(ImageMeta { mime: "image/jpeg", width: w, height: h })
    }
}

fn jpeg_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2usize;
    while i + 4 <= b.len() {
        if b[i] != 0xFF { i += 1; continue; }
        let m = b[i + 1];
        if m == 0xD8 || m == 0x01 || (0xD0..=0xD7).contains(&m) { i += 2; continue; }
        if m == 0xDA || m == 0xD9 { break; }
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        if (0xC0..=0xCF).contains(&m) && m != 0xC4 && m != 0xC8 && m != 0xCC && i + 9 <= b.len() {
            let h = u16::from_be_bytes([b[i + 5], b[i + 6]]) as u32;
            let w = u16::from_be_bytes([b[i + 7], b[i + 8]]) as u32;
            return Some((w, h));
        }
        i += 2 + len;
    }
    None
}

/// PNG → RGB → JPEG（可选等比缩小到 max_side 以内），用于只收文字的远程成员的回退。
/// 只接受 PNG 输入（浏览器截图格式）；解码失败/过大一律报错，不返回假图。
pub fn png_to_jpeg(png_bytes: &[u8], quality: u8, max_side: Option<u32>) -> Result<(Vec<u8>, u32, u32), String> {
    if sniff_image(png_bytes) != Some("image/png") { return Err("只有 PNG 需要/允许转 JPEG 回退".into()); }
    let meta = inspect_image(png_bytes)?;
    let mut dec = png::Decoder::new(std::io::Cursor::new(png_bytes));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info().map_err(|e| format!("PNG 解码失败：{e}"))?;
    let mut buf = vec![0u8; reader.output_buffer_size().ok_or("PNG 缓冲区大小未知")?];
    let info = reader.next_frame(&mut buf).map_err(|e| format!("PNG 帧解码失败：{e}"))?;
    let bytes = &buf[..info.buffer_size()];
    let (w, h) = (info.width, info.height);
    let mut rgb: Vec<u8> = Vec::with_capacity((w * h * 3) as usize);
    match info.color_type {
        png::ColorType::Rgba => { for px in bytes.chunks_exact(4) { rgb.extend_from_slice(&px[..3]); } }
        png::ColorType::Rgb => rgb.extend_from_slice(bytes),
        png::ColorType::Grayscale => { for &g in bytes { rgb.extend_from_slice(&[g, g, g]); } }
        png::ColorType::GrayscaleAlpha => { for px in bytes.chunks_exact(2) { rgb.extend_from_slice(&[px[0], px[0], px[0]]); } }
        other => return Err(format!("不支持的 PNG 颜色类型：{other:?}")),
    }
    // 可选缩小（最近邻；仅用于体积回退，非截图原图）
    let (mut ow, mut oh) = (w, h);
    if let Some(m) = max_side {
        if m > 0 && (w > m || h > m) {
            let ratio = (m as f64) / (w.max(h) as f64);
            ow = ((w as f64 * ratio).round() as u32).max(1);
            oh = ((h as f64 * ratio).round() as u32).max(1);
            let mut small = Vec::with_capacity((ow * oh * 3) as usize);
            for y in 0..oh {
                let sy = ((y as f64) * (h as f64) / (oh as f64)) as u32;
                for x in 0..ow {
                    let sx = ((x as f64) * (w as f64) / (ow as f64)) as u32;
                    let i = ((sy * w + sx) * 3) as usize;
                    small.extend_from_slice(&rgb[i..i + 3]);
                }
            }
            rgb = small;
        }
    }
    let mut out = Vec::new();
    let enc = jpeg_encoder::Encoder::new(&mut out, quality.clamp(30, 95));
    enc.encode(&rgb, ow as u16, oh as u16, jpeg_encoder::ColorType::Rgb)
        .map_err(|e| format!("JPEG 编码失败：{e}"))?;
    Ok((out, ow, oh))
}

/// 把 PNG 压成满足回退预算的 JPEG：长边 ≤ 1024、JPEG ≤ 72KiB、Base64 ≤ 96KiB。
/// 从「长边上限 + 目标质量」起跑，超预算就按序降质量（72→60→48→36）再缩长边（1024→896→768→640→512→384→256），
/// 直到同时满足三条硬上限；最小档仍超预算 → 明确失败（不返回超限文本）。
/// 返回 (jpeg_bytes, width, height)；对于已是 JPEG 的输入先按长边缩压（解码由调用方负责，本函数只接 PNG）。
pub fn png_to_jpeg_within_budget(png_bytes: &[u8], policy: &ImagePassthroughPolicy) -> Result<(Vec<u8>, u32, u32), String> {
    let max_edge = policy.jpeg_max_long_edge.min(JPEG_FALLBACK_MAX_LONG_EDGE).max(64);
    let max_jpeg = policy.jpeg_max_bytes.min(JPEG_FALLBACK_MAX_BYTES).max(8 * 1024);
    let max_b64 = policy.jpeg_max_base64_bytes.min(JPEG_FALLBACK_MAX_BASE64_BYTES).max(12 * 1024);
    let start_q = policy.jpeg_quality.clamp(30, 95);
    let qualities: Vec<u8> = [start_q, 60, 48, 36, 30].into_iter().filter(|q| *q <= start_q).collect();
    let mut edges: Vec<u32> = vec![max_edge, 896, 768, 640, 512, 384, 256].into_iter().filter(|e| *e <= max_edge && *e >= 64).collect();
    edges.sort_unstable_by(|a, b| b.cmp(a));
    edges.dedup();
    let mut last: Option<(usize, usize, usize, u32, u32)> = None;
    for edge in &edges {
        for q in &qualities {
            let (jpeg, w, h) = png_to_jpeg(png_bytes, *q, Some(*edge))?;
            if jpeg.len() <= max_jpeg && out_base64_len(jpeg.len()) <= max_b64 {
                return Ok((jpeg, w, h));
            }
            last = Some((jpeg.len(), out_base64_len(jpeg.len()), *q as usize, w, h));
        }
    }
    let (jb, sb, q, w, h) = last.unwrap_or((0, 0, start_q as usize, 0, 0));
    Err(format!("JPEG 回退压不进预算：最小档（长边 {max_edge}→{w}×{h}，质量 {q}）仍为 JPEG {jb} 字节 / Base64 {sb} 字节，超过上限 JPEG {max_jpeg} / Base64 {max_b64}"))
}

/// Base64 标准编码后的长度（含 padding；不含换行）。
pub fn out_base64_len(n: usize) -> usize {
    (n + 2) / 3 * 4
}

/// 处理一次 browser_control screenshot 的工具结果（`value` 为 MCP tools/call 的 result）。
/// 对不在白名单/开关关闭的主体：原样返回（同一字节，不做任何编码）。
/// 对获授权主体：把本次截图（按截图 ID 向 console-media 取回并校验）作为第二个 content 块追加。
pub async fn enrich_screenshot_result(
    policy: &ImagePassthroughPolicy,
    principal: &str,
    _member: &str,
    value: Value,
    fetch: impl std::future::Future<Output = Result<Value, String>>,
) -> Value {
    if !policy.allows(principal) {
        return value;
    }
    let structured = value.get("structuredContent").cloned().unwrap_or(Value::Null);
    if structured.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        return value;
    }
    if structured.get("action").and_then(|v| v.as_str()) != Some("screenshot") {
        return value;
    }
    let sid = structured.pointer("/data/screenshotId").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if sid.is_empty() {
        return with_passthrough_error(value, "screenshot-id-missing", "本次截图结果没有服务端签发的 screenshotId，拒绝透传");
    }
    let fetched = match fetch.await {
        Ok(v) => v,
        Err(e) => return with_passthrough_error(value, "screenshot-fetch-failed", &e),
    };
    if fetched.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        let code = fetched.get("code").and_then(|v| v.as_str()).unwrap_or("screenshot-fetch-failed");
        let msg = fetched.get("missing_reason").or_else(|| fetched.get("error")).and_then(|v| v.as_str()).unwrap_or("取回截图失败");
        return with_passthrough_error(value, code, msg);
    }
    let b64 = fetched.get("dataBase64").and_then(|v| v.as_str()).unwrap_or("");
    let bytes = match base64::engine::general_purpose::STANDARD.decode(b64) {
        Ok(b) => b,
        Err(_) => return with_passthrough_error(value, "bad-image-data", "截图数据不是合法 Base64"),
    };
    // 原始 PNG 字节上限：直传（image 块）时按 maxBytes；开启 JPEG 回退时允许更大的原始截图（上限 8MB），
    // 因为最终交付的是压到预算内的 JPEG 文本，原始大小由 png_to_jpeg_within_budget 的硬预算把关。
    let raw_limit = if policy.jpeg_text_fallback { policy.max_bytes.max(MAX_ALLOWED_BYTES) } else { policy.max_bytes };
    if bytes.len() > raw_limit {
        return with_passthrough_error(value, "image-too-large", &format!("截图 {} 字节超过上限 {}", bytes.len(), raw_limit));
    }
    let meta = match inspect_image(&bytes) {
        Ok(m) => m,
        Err(e) => return with_passthrough_error(value, "bad-image-data", &e),
    };
    let mut out = value.clone();
    let mut content = out.get("content").and_then(|c| c.as_array()).cloned().unwrap_or_default();
    if policy.jpeg_text_fallback {
        // 压成 JPEG 后以 Base64 文本回退：文字成员把 data 解出来即可当图片看。
        // 硬预算（#2029）：长边 ≤ 1024、JPEG ≤ 72KiB、Base64 ≤ 96KiB；压不进预算 → 明确失败，不输出超限文本。
        let (jpeg, w, h) = match if meta.mime == "image/png" {
            png_to_jpeg_within_budget(&bytes, policy)
        } else {
            // 已是 JPEG：先看是否满足预算；超了则整图转 PNG 走同一预算流程（保底路径，不常见）
            if bytes.len() <= policy.jpeg_max_bytes.min(JPEG_FALLBACK_MAX_BYTES) && out_base64_len(bytes.len()) <= policy.jpeg_max_base64_bytes.min(JPEG_FALLBACK_MAX_BASE64_BYTES) && meta.width.max(meta.height) <= policy.jpeg_max_long_edge.min(JPEG_FALLBACK_MAX_LONG_EDGE) {
                Ok((bytes.clone(), meta.width, meta.height))
            } else {
                Err(format!("JPEG 回退压不进预算：输入 {}×{}、JPEG {} 字节 / Base64 {} 字节，超过上限长边 {} / JPEG {} / Base64 {}", meta.width, meta.height, bytes.len(), out_base64_len(bytes.len()), policy.jpeg_max_long_edge.min(JPEG_FALLBACK_MAX_LONG_EDGE), policy.jpeg_max_bytes.min(JPEG_FALLBACK_MAX_BYTES), policy.jpeg_max_base64_bytes.min(JPEG_FALLBACK_MAX_BASE64_BYTES)))
            }
        } {
            Ok(x) => x,
            Err(e) => return with_passthrough_error(value, "jpeg-fallback-failed", &e),
        };
        let data = base64::engine::general_purpose::STANDARD.encode(&jpeg);
        if jpeg.len() > JPEG_FALLBACK_MAX_BYTES || data.len() > JPEG_FALLBACK_MAX_BASE64_BYTES || w.max(h) > JPEG_FALLBACK_MAX_LONG_EDGE {
            return with_passthrough_error(value, "jpeg-fallback-failed", &format!("JPEG 回退超出硬上限（{}×{}，JPEG {}，Base64 {}）", w, h, jpeg.len(), data.len()));
        }
        for b in content.iter_mut() {
            if b.get("type").and_then(|v| v.as_str()) == Some("text") {
                if let Some(t) = b.get("text").and_then(|v| v.as_str()) {
                    if let Ok(mut parsed) = serde_json::from_str::<Value>(t) {
                        parsed["imageFallback"] = json!({"format": "jpeg-base64-text", "mimeType": "image/jpeg", "width": w, "height": h, "bytes": jpeg.len(), "base64Bytes": data.len(), "originalWidth": meta.width, "originalHeight": meta.height, "resized": w != meta.width || h != meta.height, "coordinateSpace": "thumbnail", "data": data});
                        b["text"] = json!(serde_json::to_string_pretty(&parsed).unwrap_or_default());
                    }
                }
            }
        }
        out["structuredContent"]["imageFallback"] = json!({"ok": true, "format": "jpeg-base64-text", "mimeType": "image/jpeg", "width": w, "height": h, "bytes": jpeg.len(), "base64Bytes": data.len(), "originalWidth": meta.width, "originalHeight": meta.height, "resized": w != meta.width || h != meta.height, "coordinateSpace": "thumbnail"});
    } else {
        content.push(json!({"type": "image", "data": base64::engine::general_purpose::STANDARD.encode(&bytes), "mimeType": meta.mime}));
        out["structuredContent"]["imagePassthrough"] = json!({"ok": true, "kind": "image", "mimeType": meta.mime, "width": meta.width, "height": meta.height, "originalWidth": meta.width, "originalHeight": meta.height, "resized": false, "coordinateSpace": "original", "bytes": bytes.len()});
    }
    out["content"] = Value::Array(content);
    out
}

fn with_passthrough_error(mut value: Value, code: &str, msg: &str) -> Value {
    value["structuredContent"]["imagePassthrough"] = json!({"ok": false, "code": code, "error": msg});
    if let Some(arr) = value.get_mut("content").and_then(|c| c.as_array_mut()) {
        for b in arr.iter_mut() {
            if b.get("type").and_then(|v| v.as_str()) == Some("text") {
                if let Some(t) = b.get("text").and_then(|v| v.as_str()) {
                    if let Ok(mut parsed) = serde_json::from_str::<Value>(t) {
                        parsed["imagePassthrough"] = json!({"ok": false, "code": code, "error": msg});
                        b["text"] = json!(serde_json::to_string_pretty(&parsed).unwrap_or_default());
                    }
                }
            }
        }
    }
    value
}

/// 处理外部模块（hub_tools / 直接调用）返回的 MCP 结果：结果里**已带**标准 image 内容块时按策略转发；
/// 未授权/开关关：原样返回；获授权：校验类型与体积，超过上限或类型不合法时明确失败（去掉图片块并标注错误）。
pub fn normalize_external_image_result(policy: &ImagePassthroughPolicy, principal: &str, value: Value) -> Value {
    if !policy.allows(principal) {
        return value;
    }
    let Some(content) = value.get("content").and_then(|c| c.as_array()).cloned() else { return value; };
    let has_image = content.iter().any(|b| b.get("type").and_then(|v| v.as_str()) == Some("image"));
    if !has_image {
        return value;
    }
    let mut out = value.clone();
    let mut new_content: Vec<Value> = Vec::new();
    let mut notes: Vec<Value> = Vec::new();
    for b in content {
        if b.get("type").and_then(|v| v.as_str()) != Some("image") {
            new_content.push(b);
            continue;
        }
        let mime = b.get("mimeType").or_else(|| b.get("mime_type")).and_then(|v| v.as_str()).unwrap_or("");
        let data = b.get("data").and_then(|v| v.as_str()).unwrap_or("");
        let bytes = match base64::engine::general_purpose::STANDARD.decode(data) {
            Ok(x) => x,
            Err(_) => { notes.push(json!({"ok": false, "code": "bad-image-data"})); continue; }
        };
        // 与 browser_control 同一口径：直传 image 块按 maxBytes；开 JPEG 回退时原始图可到 8MB，由压缩硬预算把关输出
        let raw_limit = if policy.jpeg_text_fallback { policy.max_bytes.max(MAX_ALLOWED_BYTES) } else { policy.max_bytes };
        if bytes.len() > raw_limit {
            notes.push(json!({"ok": false, "code": "image-too-large", "bytes": bytes.len(), "limit": raw_limit}));
            continue;
        }
        let meta = match inspect_image(&bytes) {
            Ok(m) => m,
            Err(e) => { notes.push(json!({"ok": false, "code": "bad-image-data", "error": e})); continue; }
        };
        if !mime.is_empty() && mime != meta.mime {
            notes.push(json!({"ok": false, "code": "mime-mismatch", "declared": mime, "actual": meta.mime}));
            continue;
        }
        if policy.jpeg_text_fallback {
            let converted = if meta.mime == "image/png" {
                png_to_jpeg_within_budget(&bytes, policy)
            } else if bytes.len() <= policy.jpeg_max_bytes.min(JPEG_FALLBACK_MAX_BYTES) && out_base64_len(bytes.len()) <= policy.jpeg_max_base64_bytes.min(JPEG_FALLBACK_MAX_BASE64_BYTES) && meta.width.max(meta.height) <= policy.jpeg_max_long_edge.min(JPEG_FALLBACK_MAX_LONG_EDGE) {
                Ok((bytes.clone(), meta.width, meta.height))
            } else {
                Err("JPEG 回退压不进预算（非 PNG 输入无法再压）".to_string())
            };
            match converted {
                Ok((jpeg, w, h)) => {
                    let data = base64::engine::general_purpose::STANDARD.encode(&jpeg);
                    if jpeg.len() > JPEG_FALLBACK_MAX_BYTES || data.len() > JPEG_FALLBACK_MAX_BASE64_BYTES || w.max(h) > JPEG_FALLBACK_MAX_LONG_EDGE {
                        notes.push(json!({"ok": false, "code": "jpeg-fallback-failed", "error": format!("JPEG 回退超出硬上限（{}×{}，JPEG {}，Base64 {}）", w, h, jpeg.len(), data.len())}));
                    } else {
                        new_content.push(json!({"type": "text", "text": serde_json::to_string(&json!({"type": "image-jpeg-base64-text", "mimeType": "image/jpeg", "width": w, "height": h, "bytes": jpeg.len(), "base64Bytes": data.len(), "originalWidth": meta.width, "originalHeight": meta.height, "resized": w != meta.width || h != meta.height, "coordinateSpace": "thumbnail", "data": data})).unwrap_or_default()}));
                        notes.push(json!({"ok": true, "kind": "jpeg-base64-text", "width": w, "height": h, "bytes": jpeg.len(), "base64Bytes": out_base64_len(jpeg.len()), "originalWidth": meta.width, "originalHeight": meta.height, "resized": w != meta.width || h != meta.height, "coordinateSpace": "thumbnail"}));
                    }
                }
                Err(e) => notes.push(json!({"ok": false, "code": "jpeg-fallback-failed", "error": e})),
            }
        } else {
            new_content.push(json!({"type": "image", "data": data, "mimeType": meta.mime}));
            notes.push(json!({"ok": true, "kind": "image", "mimeType": meta.mime, "width": meta.width, "height": meta.height, "originalWidth": meta.width, "originalHeight": meta.height, "resized": false, "coordinateSpace": "original", "bytes": bytes.len()}));
        }
    }
    out["content"] = Value::Array(new_content);
    out["imagePassthrough"] = json!({"ok": notes.iter().all(|n| n["ok"] == true), "items": notes});
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tmp() -> tempfile::TempDir { tempfile::tempdir().unwrap() }

    /// 生成「像截图」的合成 PNG：浅色底 + 缓变渐变 + 几个纯色块（JPEG 容易压小，用来验证长边 1024 与 72KiB 预算）。
    fn synth_png_screenshot(w: u32, h: u32) -> Vec<u8> {
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                let mut r = 240u8; let mut g = 240u8; let mut b = 240u8;
                // 顶部标题条
                if y < h / 10 { r = 30; g = 90; b = 160; }
                // 左侧导航条
                if x < w / 6 && y >= h / 10 { r = 50; g = 55; b = 65; }
                // 两个内容卡片 + 缓变
                let in_card = (x >= w / 5 && x < w * 45 / 100 && y >= h / 5 && y < h * 70 / 100) || (x >= w * 5 / 10 && x < w * 8 / 10 && y >= h / 5 && y < h * 70 / 100);
                if in_card { let d = ((x + y) % 16) as u8; r = 200 + d; g = 205 + d; b = 215 + d; }
                // 几行“文字”横条
                if y >= h / 12 && y < h / 10 { r = 250; g = 250; b = 250; }
                rgb.extend_from_slice(&[r, g, b]);
            }
        }
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, w, h);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().unwrap();
            writer.write_image_data(&rgb).unwrap();
        }
        out
    }

    /// 生成带随机像素码（4 个色块）的合成 PNG。
    fn synth_png(w: u32, h: u32, seed: u64) -> Vec<u8> {
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        let mut x = seed | 1;
        let next = |x: &mut u64| { *x ^= *x << 13; *x ^= *x >> 7; *x ^= *x << 17; *x as u8 };
        let (mut a, mut b, mut c, mut d) = (0u64, 0, 0, 0);
        let _ = (a, b, c, d, &mut x);
        for _ in 0..(w * h) { rgb.extend_from_slice(&[next(&mut x), next(&mut x), next(&mut x)]); }
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, w, h);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().unwrap();
            writer.write_image_data(&rgb).unwrap();
        }
        out
    }

    #[test]
    fn default_is_off_and_no_principals() {
        let t = tmp();
        let p = load_policy(t.path());
        assert!(!p.enabled);
        assert!(p.allowed_principals.is_empty());
        assert!(!p.allows("local:cat"));
        assert_eq!(DEFAULT_MAX_BYTES, p.max_bytes);
        assert_eq!(DEFAULT_TTL_SECONDS, p.ttl_seconds);
    }

    #[test]
    fn policy_roundtrip_persists_and_rejects_nicknames_and_unknown() {
        let t = tmp();
        let p = apply_policy_patch(t.path(), &json!({"enabled": true, "allowedPrincipals": ["local:cat"], "jpegTextFallback": true, "maxBytes": 500000})).unwrap();
        assert!(p.allows("local:cat"));
        assert!(!p.allows("local:fish"));
        assert!(!p.allows("cat"), "昵称/无前缀不是可信标识");
        let p2 = load_policy(t.path());
        assert!(p2.enabled && p2.jpeg_text_fallback && p2.max_bytes == 500000);
        assert!(apply_policy_patch(t.path(), &json!({"allowedPrincipals": ["小猫猫"]})).is_err(), "昵称被拒");
        assert!(apply_policy_patch(t.path(), &json!({"grantAll": true})).is_err(), "未知字段被拒");
        // 超过上限被夹紧
        let p3 = apply_policy_patch(t.path(), &json!({"maxBytes": 999_999_999})).unwrap();
        assert_eq!(p3.max_bytes, MAX_ALLOWED_BYTES);
        // 关闭后立刻不生效
        let p4 = apply_policy_patch(t.path(), &json!({"enabled": false})).unwrap();
        assert!(!p4.allows("local:cat"));
    }

    #[test]
    fn sniff_and_inspect_reject_garbage_and_accept_random_pixel_png() {
        let png_bytes = synth_png(64, 48, 0x1234_5678);
        assert_eq!(sniff_image(&png_bytes), Some("image/png"));
        let m = inspect_image(&png_bytes).unwrap();
        assert_eq!((m.width, m.height, m.mime), (64, 48, "image/png"));
        assert!(inspect_image(b"not an image").is_err());
        assert!(inspect_image(b"\x89PNG\r\n\x1a\nGARBAGE").is_err());
    }

    #[test]
    fn png_to_jpeg_keeps_size_and_decodes_as_jpeg() {
        let png_bytes = synth_png(200, 120, 0xdead_beef);
        let (jpeg, w, h) = png_to_jpeg(&png_bytes, 72, None).unwrap();
        assert_eq!((w, h), (200, 120));
        assert_eq!(sniff_image(&jpeg), Some("image/jpeg"));
        let m = inspect_image(&jpeg).unwrap();
        assert_eq!((m.width, m.height), (200, 120));
        // 缩小到 100 以内
        let (j2, w2, h2) = png_to_jpeg(&png_bytes, 60, Some(100)).unwrap();
        assert_eq!((w2, h2), (100, 60));
        assert!(j2.len() < jpeg.len() + 2000);
        // 非 PNG 输入拒绝
        assert!(png_to_jpeg(&jpeg, 72, None).is_err());
    }

    #[test]
    fn binding_mapping_checks_owner_session_target_expiry_and_bounds() {
        let b = ScreenshotBinding { id: "shot-1".into(), principal: "local:cat".into(), session: "s-1".into(), target: "bili".into(), viewport_width: 800.0, viewport_height: 600.0, scale: 1.5, dpi: 144.0, offset_x: 0.0, offset_y: 0.0, created_at_ms: 1000, expires_at_ms: 2000 };
        assert_eq!(map_point(&b, "local:cat", "s-1", "bili", 100.0, 50.0, 1500).unwrap(), (150, 75));
        assert_eq!(map_point(&b, "local:fish", "s-1", "bili", 1.0, 1.0, 1500).unwrap_err(), MapError::WrongPrincipal);
        assert_eq!(map_point(&b, "local:cat", "s-2", "bili", 1.0, 1.0, 1500).unwrap_err(), MapError::WrongSession);
        assert_eq!(map_point(&b, "local:cat", "s-1", "douyin", 1.0, 1.0, 1500).unwrap_err(), MapError::WrongTarget);
        assert_eq!(map_point(&b, "local:cat", "s-1", "bili", 1.0, 1.0, 2001).unwrap_err(), MapError::Expired);
        assert_eq!(map_point(&b, "local:cat", "s-1", "bili", 800.0, 1.0, 1500).unwrap_err(), MapError::OutOfBounds);
        assert_eq!(map_point(&b, "local:cat", "s-1", "bili", -1.0, 1.0, 1500).unwrap_err(), MapError::OutOfBounds);
    }

    fn ok_screenshot_result(sid: &str) -> Value {
        let structured = json!({"ok": true, "action": "screenshot", "platform": "bili", "data": {"screenshotId": sid, "format": "png"}, "leaseVersion": 1, "pageEpoch": 1});
        json!({"content": [{"type": "text", "text": serde_json::to_string_pretty(&structured).unwrap()}], "structuredContent": structured})
    }

    #[tokio::test]
    async fn disallowed_principal_result_is_unchanged_even_if_fetch_would_succeed() {
        let mut p = ImagePassthroughPolicy::default();
        p.enabled = true;
        p.allowed_principals = vec!["local:cat".into()];
        let png = synth_png(32, 32, 7);
        let val = ok_screenshot_result("shot-1");
        let before = val.clone();
        let out = enrich_screenshot_result(&p, "local:dot", "dot", val.clone(), async { Ok(json!({"ok": true, "dataBase64": base64::engine::general_purpose::STANDARD.encode(&png)})) }).await;
        assert_eq!(out, before, "未授权成员结果必须原样（零额外编码）");
        // 开关关：即使列了白名单也不生效
        p.enabled = false;
        let out2 = enrich_screenshot_result(&p, "local:cat", "cat", val.clone(), async { panic!("不应取图") }).await;
        assert_eq!(out2, before);
    }

    #[tokio::test]
    async fn allowed_principal_gets_standard_image_block_and_jpeg_fallback() {
        let png = synth_png(64, 40, 99);
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
        let mut p = ImagePassthroughPolicy::default();
        p.enabled = true;
        p.allowed_principals = vec!["local:cat".into()];
        let out = enrich_screenshot_result(&p, "local:cat", "cat", ok_screenshot_result("shot-1"), async { Ok(json!({"ok": true, "dataBase64": b64.clone()})) }).await;
        let content = out["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[1]["mimeType"], "image/png");
        assert_eq!(out["structuredContent"]["imagePassthrough"]["kind"], "image");
        assert_eq!(out["structuredContent"]["imagePassthrough"]["bytes"], png.len());
        // JPEG 文本回退
        p.jpeg_text_fallback = true;
        let out = enrich_screenshot_result(&p, "local:cat", "cat", ok_screenshot_result("shot-1"), async { Ok(json!({"ok": true, "dataBase64": b64.clone()})) }).await;
        let content = out["content"].as_array().unwrap();
        assert_eq!(content.len(), 1, "回退模式不追加 image 块，只把压缩后的 JPEG Base64 放进文字");
        let parsed: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(parsed["imageFallback"]["format"], "jpeg-base64-text");
        assert_eq!(parsed["imageFallback"]["mimeType"], "image/jpeg");
        let jpeg = base64::engine::general_purpose::STANDARD.decode(parsed["imageFallback"]["data"].as_str().unwrap()).unwrap();
        assert_eq!(sniff_image(&jpeg), Some("image/jpeg"));
        assert!(jpeg.len() < png.len() + 5000);
    }

    #[tokio::test]
    async fn passthrough_failures_are_explicit_not_fake_success() {
        let png = synth_png(32, 32, 5);
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
        let mut p = ImagePassthroughPolicy::default();
        p.enabled = true;
        p.allowed_principals = vec!["local:cat".into()];
        // fetch 失败（过期/跨成员）
        let out = enrich_screenshot_result(&p, "local:cat", "cat", ok_screenshot_result("s"), async { Ok(json!({"ok": false, "code": "screenshot-expired", "missing_reason": "过期"})) }).await;
        assert_eq!(out["structuredContent"]["imagePassthrough"]["ok"], false);
        assert_eq!(out["structuredContent"]["imagePassthrough"]["code"], "screenshot-expired");
        assert_eq!(out["content"].as_array().unwrap().iter().filter(|b| b["type"] == "image").count(), 0);
        // 超过上限
        p.max_bytes = 100;
        let out = enrich_screenshot_result(&p, "local:cat", "cat", ok_screenshot_result("s"), async { Ok(json!({"ok": true, "dataBase64": b64.clone()})) }).await;
        assert_eq!(out["structuredContent"]["imagePassthrough"]["code"], "image-too-large");
        // 坏数据
        p.max_bytes = 1_500_000;
        let out = enrich_screenshot_result(&p, "local:cat", "cat", ok_screenshot_result("s"), async { Ok(json!({"ok": true, "dataBase64": base64::engine::general_purpose::STANDARD.encode(b"GARBAGE")})) }).await;
        assert_eq!(out["structuredContent"]["imagePassthrough"]["code"], "bad-image-data");
        // 没图成功的原失败结果不变
        let fail = json!({"content": [{"type": "text", "text": "{\"ok\":false}"}], "structuredContent": {"ok": false, "action": "screenshot"}});
        let out = enrich_screenshot_result(&p, "local:cat", "cat", fail.clone(), async { panic!("失败结果不应取图") }).await;
        assert_eq!(out, fail);
    }

    #[test]
    fn external_results_only_touched_for_allowed_principals() {
        let png = synth_png(16, 16, 11);
        let val = json!({"content": [{"type": "text", "text": "desktop screenshot"}, {"type": "image", "data": base64::engine::general_purpose::STANDARD.encode(&png), "mimeType": "image/png"}], "structuredContent": {"attachmentId": "att-1", "width": 16, "height": 16}});
        let mut p = ImagePassthroughPolicy::default();
        p.enabled = true;
        p.allowed_principals = vec!["bearer:gemini".into()];
        assert_eq!(normalize_external_image_result(&p, "bearer:dot", val.clone()), val, "未授权成员原样");
        let out = normalize_external_image_result(&p, "bearer:gemini", val.clone());
        assert_eq!(out["imagePassthrough"]["ok"], true);
        assert_eq!(out["content"].as_array().unwrap().len(), 2);
        assert_eq!(out["structuredContent"]["attachmentId"], "att-1", "外部结果原有字段不改");
        // 超限明确失败
        p.max_bytes = 10;
        let out = normalize_external_image_result(&p, "bearer:gemini", val.clone());
        assert_eq!(out["imagePassthrough"]["ok"], false);
        assert_eq!(out["content"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn jpeg_fallback_budget_hard_limits() {
        // 噪声大图（难压）：必须压到 长边<=1024、JPEG<=72KiB、Base64<=96KiB 以内；预算只能收紧不能放宽
        let big = synth_png(2400, 1600, 0xabcdef123456);
        let mut p = ImagePassthroughPolicy::default();
        assert_eq!((p.jpeg_max_long_edge, p.jpeg_max_bytes, p.jpeg_max_base64_bytes), (JPEG_FALLBACK_MAX_LONG_EDGE, JPEG_FALLBACK_MAX_BYTES, JPEG_FALLBACK_MAX_BASE64_BYTES));
        assert_eq!((p.jpeg_max_long_edge, p.jpeg_max_bytes, p.jpeg_max_base64_bytes), (1024, 72 * 1024, 96 * 1024));
        // 纯噪声图最难压：预算引擎必须继续降质量+缩长边直到三条硬上限都满足（不会输出超限文本）
        let (jpeg, w, h) = png_to_jpeg_within_budget(&big, &p).unwrap();
        assert!(w.max(h) <= 1024, "长边必须 ≤1024：{w}x{h}");
        assert!(jpeg.len() <= 72 * 1024, "JPEG 必须 ≤72KiB：{}", jpeg.len());
        assert!(out_base64_len(jpeg.len()) <= 96 * 1024, "Base64 必须 ≤96KiB：{}", out_base64_len(jpeg.len()));
        assert_eq!(sniff_image(&jpeg), Some("image/jpeg"));
        let m = inspect_image(&jpeg).unwrap();
        assert_eq!((m.width, m.height), (w, h));
        // 像截图的合成图（大面积纯色+缓变）：应以长边 1024 输出并落在 72KiB 内
        let shot = synth_png_screenshot(2400, 1600);
        let (jpeg_s, ws, hs) = png_to_jpeg_within_budget(&shot, &p).unwrap();
        assert_eq!((ws, hs), (1024, 683), "16:10 截图应保持比例并长边落到 1024：{ws}x{hs}");
        assert!(jpeg_s.len() <= 72 * 1024 && out_base64_len(jpeg_s.len()) <= 96 * 1024, "JPEG {} / Base64 {}", jpeg_s.len(), out_base64_len(jpeg_s.len()));
        // 修补丁：放宽超硬上限会被钉回硬上限；收紧生效
        let p2 = apply_policy_patch(tmp().path(), &json!({"jpegMaxLongEdge": 99999, "jpegMaxBytes": 99999999, "jpegMaxBase64Bytes": 99999999})).unwrap();
        assert_eq!((p2.jpeg_max_long_edge, p2.jpeg_max_bytes, p2.jpeg_max_base64_bytes), (1024, 72 * 1024, 96 * 1024));
        let mut p3 = ImagePassthroughPolicy::default(); p3.jpeg_max_long_edge = 512; p3.jpeg_max_bytes = 40 * 1024; p3.jpeg_max_base64_bytes = 54 * 1024; p3.normalize();
        let (j2, w2, h2) = png_to_jpeg_within_budget(&big, &p3).unwrap();
        assert!(w2.max(h2) <= 512 && j2.len() <= 40 * 1024 && out_base64_len(j2.len()) <= 54 * 1024, "收紧预算也生效：{w2}x{h2} {}B", j2.len());
    }

    #[test]
    fn jpeg_fallback_fails_explicitly_when_even_smallest_tier_is_over_budget() {
        let big = synth_png(1024, 768, 0x55aa55aa);
        // 把预算压到最小档仍然装不下（clamp 下限：JPEG 8KiB / Base64 12KiB；这里用 8KiB 档 + 噪声图）
        let mut p = ImagePassthroughPolicy::default();
        p.jpeg_max_bytes = 1; // normalize → 8KiB 下限
        p.normalize();
        assert_eq!(p.jpeg_max_bytes, 8 * 1024);
        let err = png_to_jpeg_within_budget(&big, &p).unwrap_err();
        assert!(err.contains("压不进预算"), "{err}");
        assert!(err.contains("1024"), "错误信息应说明上限：{err}");
    }

    #[tokio::test]
    async fn screenshot_fallback_text_respects_budgets_and_failure_is_explicit() {
        let big = synth_png_screenshot(1800, 1200);
        let b64 = base64::engine::general_purpose::STANDARD.encode(&big);
        let mut p = ImagePassthroughPolicy::default();
        p.enabled = true; p.allowed_principals = vec!["local:cat".into()]; p.jpeg_text_fallback = true;
        let out = enrich_screenshot_result(&p, "local:cat", "cat", ok_screenshot_result("s1"), async { Ok(json!({"ok": true, "dataBase64": b64.clone()})) }).await;
        let txt = out["content"][0]["text"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(txt).unwrap();
        let fb = &parsed["imageFallback"];
        assert_eq!(fb["format"], "jpeg-base64-text");
        let jpeg_len = fb["bytes"].as_u64().unwrap() as usize;
        let data = fb["data"].as_str().unwrap();
        assert!(fb["width"].as_u64().unwrap().max(fb["height"].as_u64().unwrap()) <= 1024);
        assert!(jpeg_len <= 72 * 1024, "JPEG {jpeg_len} 超 72KiB");
        assert!(data.len() <= 96 * 1024, "Base64 {} 超 96KiB", data.len());
        assert_eq!(out["structuredContent"]["imageFallback"]["ok"], true);
        assert!(txt.len() < 100 * 1024, "整条文本应受控（约 ≤96KiB+外壳）：{}", txt.len());
        assert_eq!(out["content"].as_array().unwrap().len(), 1, "回退模式不附 image 块");
        // decode 出的 JPEG 宽度与记录一致
        let jb = base64::engine::general_purpose::STANDARD.decode(data).unwrap();
        assert_eq!(sniff_image(&jb), Some("image/jpeg"));
        let m = inspect_image(&jb).unwrap();
        assert_eq!((m.width as u64, m.height as u64), (fb["width"].as_u64().unwrap(), fb["height"].as_u64().unwrap()));
        // 压不进预算（把 JPEG 上限钉到最小 8KiB，纯噪声大图即使最小档 256 仍超）→ 明确失败、不产出 imageFallback、不附 image
        let noise = synth_png(1024, 768, 0x55aa55aa);
        let b64_noise = base64::engine::general_purpose::STANDARD.encode(&noise);
        p.jpeg_max_bytes = 1; p.normalize();
        assert_eq!(p.jpeg_max_bytes, 8 * 1024);
        let out2 = enrich_screenshot_result(&p, "local:cat", "cat", ok_screenshot_result("s2"), async { Ok(json!({"ok": true, "dataBase64": b64_noise.clone()})) }).await;
        assert_eq!(out2["structuredContent"]["imagePassthrough"]["ok"], false, "{}", out2["structuredContent"]["imagePassthrough"]);
        assert_eq!(out2["structuredContent"]["imagePassthrough"]["code"], "jpeg-fallback-failed");
        let arr = out2["content"].as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert!(arr.iter().all(|b| b["type"] != "image"), "失败时不得附 image 块");
        let t2 = arr[0]["text"].as_str().unwrap();
        assert!(!t2.contains("imageFallback\" :"), "失败时不得写入 imageFallback 数据：{:.200}", t2);
        assert!(out2["structuredContent"].get("imageFallback").is_none());
    }

    #[test]
    fn original_and_thumbnail_dimensions_preserved_and_coordinates_remap() {
        // 原图 2048×1365（16:10），回退缩图 1024×683；原图尺寸必须保留，坐标系说明清楚
        let orig = ImageSpace { width: 2048, height: 1365, original_width: 2048, original_height: 1365 };
        assert!(orig.is_original());
        assert_eq!(orig.to_original(1024.0, 682.0).unwrap(), (1024.0, 682.0));
        let thumb = ImageSpace { width: 1024, height: 683, original_width: 2048, original_height: 1365 };
        assert!(!thumb.is_original());
        // 缩图坐标 → 原图坐标（×2，边界夹到原图内）
        assert_eq!(map_point_in_space(&thumb, 0.0, 0.0).unwrap(), (0, 0));
        assert_eq!(map_point_in_space(&thumb, 512.0, 341.0).unwrap(), (1024, 682));
        assert_eq!(map_point_in_space(&thumb, 600.0, 100.0).unwrap(), (1200, 200));
        // 缩图最后一行 682 → 682×1365/683 ≈ 1363.0（1365/683≈1.9985 不是整 2 倍）
        assert_eq!(map_point_in_space(&thumb, 1023.0, 682.0).unwrap(), (2046, 1363));
        // 原图空间同一点 → 不同实际坐标（说明必须按交付尺寸换算，不能混用）
        assert_eq!(map_point_in_space(&orig, 512.0, 341.0).unwrap(), (512, 341));
        // 越界（缩图坐标超出缩图范围）拒绝
        assert_eq!(map_point_in_space(&thumb, 1024.0, 10.0).unwrap_err().code(), "out-of-bounds");
        assert_eq!(map_point_in_space(&thumb, -0.5, 10.0).unwrap_err().code(), "out-of-bounds");
        assert!(map_point_in_space(&thumb, f64::NAN, 10.0).is_err());
        // 比例不符（拿别的尺寸当这张缩图）→ wrong-image-space
        let wrong = ImageSpace { width: 1000, height: 500, original_width: 2048, original_height: 1365 };
        assert_eq!(wrong.to_original(10.0, 10.0).unwrap_err().code(), "wrong-image-space");
        // 尺寸为 0 → bad-scale
        let zero = ImageSpace { width: 0, height: 0, original_width: 2048, original_height: 1365 };
        assert!(zero.to_original(0.0, 0.0).is_err());
    }

    #[tokio::test]
    async fn enrich_reports_original_and_thumbnail_dims_in_both_modes() {
        let shot = synth_png_screenshot(1800, 1200);
        let b64 = base64::engine::general_purpose::STANDARD.encode(&shot);
        let mut p = ImagePassthroughPolicy::default();
        p.enabled = true; p.allowed_principals = vec!["local:cat".into()];
        // 直传：原图尺寸保留、不是缩图
        let out = enrich_screenshot_result(&p, "local:cat", "cat", ok_screenshot_result("s1"), async { Ok(json!({"ok": true, "dataBase64": b64.clone()})) }).await;
        let pe = &out["structuredContent"]["imagePassthrough"];
        assert_eq!(pe["ok"], true);
        assert_eq!((pe["width"].as_u64().unwrap(), pe["height"].as_u64().unwrap()), (1800, 1200));
        assert_eq!((pe["originalWidth"].as_u64().unwrap(), pe["originalHeight"].as_u64().unwrap()), (1800, 1200));
        assert_eq!(pe["resized"], false);
        assert_eq!(pe["coordinateSpace"], "original");
        // 回退缩图：宽高是缩图，originalWidth/Height 仍是原图；resized=true、coordinateSpace=thumbnail
        p.jpeg_text_fallback = true;
        let out = enrich_screenshot_result(&p, "local:cat", "cat", ok_screenshot_result("s2"), async { Ok(json!({"ok": true, "dataBase64": b64.clone()})) }).await;
        let fb = &out["structuredContent"]["imageFallback"];
        assert_eq!(fb["ok"], true);
        assert_eq!((fb["originalWidth"].as_u64().unwrap(), fb["originalHeight"].as_u64().unwrap()), (1800, 1200));
        let tw = fb["width"].as_u64().unwrap() as u32; let th = fb["height"].as_u64().unwrap() as u32;
        assert!(tw.max(th) <= 1024);
        assert_eq!(fb["resized"], true);
        assert_eq!(fb["coordinateSpace"], "thumbnail");
        let parsed: Value = serde_json::from_str(out["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(parsed["imageFallback"]["originalWidth"], 1800);
        assert_eq!(parsed["imageFallback"]["width"].as_u64().unwrap() as u32, tw);
        // 回映：把缩图坐标 (tw/2, th/2) 换回原图为 (900, 600) 附近
        let space = ImageSpace { width: tw, height: th, original_width: 1800, original_height: 1200 };
        let (ox, oy) = map_point_in_space(&space, (tw / 2) as f64, (th / 2) as f64).unwrap();
        assert!((ox - 900).abs() <= 2 && (oy - 600).abs() <= 2, "回映应落在原图中心附近：({ox},{oy})");
        // 再经截图绑定（整屏原始像素坐标=原图像素，scale 1）→ 工具坐标与原图中心一致
        let b = ScreenshotBinding { id: "s".into(), principal: "local:cat".into(), session: "c".into(), target: "bili:bili".into(), viewport_width: 1800.0, viewport_height: 1200.0, scale: 1.0, dpi: 96.0, offset_x: 0.0, offset_y: 0.0, created_at_ms: 1, expires_at_ms: i64::MAX };
        let (gx, gy) = map_point(&b, "local:cat", "c", "bili:bili", ox as f64, oy as f64, 2).unwrap();
        assert!((gx - 900).abs() <= 2 && (gy - 600).abs() <= 2, "最终工具坐标应在原图中心附近：({gx},{gy})");
    }
}
