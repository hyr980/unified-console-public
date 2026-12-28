//! 截图记录（服务内存）：把一次已放行的 browser_control screenshot 绑定到成员/会话/目标/视口/缩放/DPI/偏移/有效期。
//! 字节只在内存里保存，可由内部受信调用方凭截图 ID 向本服务取回；不落盘、不进日志、不放进审计。

use base64::Engine as _;
use serde_json::{json, Value};
use std::collections::HashMap;

pub const MAX_SHOT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ShotBind {
    pub member: String,
    pub session: String,
    pub target: String,
    pub view: Value,
}

#[derive(Debug, Clone)]
pub struct ShotViewport {
    pub width: f64,
    pub height: f64,
    pub scale: f64,
    pub dpi: f64,
    pub offset_x: f64,
    pub offset_y: f64,
}

#[derive(Debug, Clone)]
pub struct ShotRecord {
    pub id: String,
    pub member: String,
    pub session: String,
    pub target: String,
    pub viewport: ShotViewport,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
    pub width: u32,
    pub height: u32,
    pub mime_type: String,
    pub data_b64: String,
}

impl ShotRecord {
    pub fn new(id: String, bind: &ShotBind, expires_at_ms: i64, width: u32, height: u32, bytes: &[u8]) -> Self {
        Self::new_with_mime(id, bind, expires_at_ms, width, height, "image/png", bytes)
    }

    pub fn new_with_mime(id: String, bind: &ShotBind, expires_at_ms: i64, width: u32, height: u32, mime_type: &str, bytes: &[u8]) -> Self {
        let v = &bind.view;
        let num = |k: &str, d: f64| v.get(k).and_then(|x| x.as_f64()).unwrap_or(d);
        Self {
            id,
            member: bind.member.clone(),
            session: bind.session.clone(),
            target: bind.target.clone(),
            viewport: ShotViewport {
                width: num("width", width as f64),
                height: num("height", height as f64),
                scale: num("scale", 1.0),
                dpi: num("dpi", 96.0),
                offset_x: num("offsetX", 0.0),
                offset_y: num("offsetY", 0.0),
            },
            created_at_ms: now_ms(),
            expires_at_ms,
            width,
            height,
            mime_type: mime_type.to_string(),
            data_b64: b64_encode(bytes),
        }
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

pub fn b64_encode(b: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(b)
}

pub fn b64_decode(s: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(s.trim()).ok()
}

/// PNG 头校验：魔数 + IHDR + 尺寸合理性（只做形状检查，不整图解码；完整解码在 MCP 层校验）。
pub fn validate_png(b: &[u8]) -> Result<(), String> {
    if b.len() < 33 || b[..8] != [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        return Err("截图不是合法 PNG（魔数不符或过短）".into());
    }
    if &b[12..16] != b"IHDR" {
        return Err("截图 PNG 缺少 IHDR".into());
    }
    if b.len() > MAX_SHOT_BYTES {
        return Err(format!("截图 {} 字节超过服务上限 {}", b.len(), MAX_SHOT_BYTES));
    }
    let (w, h) = png_size(b).unwrap_or((0, 0));
    if w == 0 || h == 0 || w > 8192 || h > 8192 {
        return Err(format!("截图尺寸不合法：{w}x{h}"));
    }
    Ok(())
}

pub fn png_size(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 24 { return None; }
    let w = u32::from_be_bytes([b[16], b[17], b[18], b[19]]);
    let h = u32::from_be_bytes([b[20], b[21], b[22], b[23]]);
    Some((w, h))
}

/// 音视频片段魔数与大小校验（仅支持 WebM / MP4 / WAV，上限 MAX_SHOT_BYTES）。
pub fn validate_media_clip(mime: &str, b: &[u8]) -> Result<(), String> {
    if b.len() < 16 {
        return Err("音视频片段内容过短".into());
    }
    if b.len() > MAX_SHOT_BYTES {
        return Err(format!("音视频片段 {} 字节超过服务上限 {}", b.len(), MAX_SHOT_BYTES));
    }
    let ok = match mime {
        "video/webm" | "audio/webm" => b.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]),
        "video/mp4" => b.len() >= 12 && &b[4..8] == b"ftyp",
        "audio/wav" => b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WAVE",
        _ => false,
    };
    if !ok {
        return Err(format!("音视频片段类型或魔数不合法：{mime}"));
    }
    Ok(())
}

/// 仅用于测试/调试的摘要（不含字节）。
pub fn describe(r: &ShotRecord) -> Value {
    json!({"id": r.id, "member": r.member, "session": r.session, "target": r.target, "width": r.width, "height": r.height, "expiresAt": r.expires_at_ms})
}

#[allow(dead_code)]
pub fn _unused(_: &HashMap<String, ShotRecord>) {}
