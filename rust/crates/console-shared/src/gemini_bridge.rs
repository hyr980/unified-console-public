//! Local-only Gemini web bridge IPC. No image or message bodies are persisted.
//! The listener is held by the desktop process, and this descriptor is only a
//! short-lived local capability. The wire protocol is not HTTP or a public MCP tool.
use serde::{Deserialize, Serialize};
use std::{io::{self, Read, Write}, net::{SocketAddr, TcpStream}, path::{Path, PathBuf}, time::Duration};

pub const MAX_FRAME: usize = 12 * 1024 * 1024;
pub const MAX_IMAGES: usize = 4;
pub const MAX_IMAGE_B64: usize = 10 * 1024 * 1024;
pub const AGENT_URL: &str = "https://gemini.google.com/agent";
#[derive(Clone, Serialize, Deserialize)]
pub struct Runtime {
    pub port: u16,
    pub epoch: String,
    pub token: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    pub data: String,
    pub mime_type: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    pub token: String,
    pub id: String,
    pub kind: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub images: Vec<Attachment>,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Offline, Unavailable, Busy, Pending, Sent, Dropped, Uncertain,
}
pub fn descriptor(root: &Path) -> PathBuf { root.join("control").join("gemini-bridge-runtime.json") }
pub fn mode_path(root: &Path) -> PathBuf { root.join("desktop").join("gemini-wake-mode.txt") }
pub fn bridge_mode(root: &Path) -> bool {
    std::fs::read_to_string(mode_path(root)).map(|s| s.trim() == "bridge").unwrap_or(false)
}
pub fn read_runtime(root: &Path) -> Option<Runtime> {
    let r: Runtime = serde_json::from_slice(&std::fs::read(descriptor(root)).ok()?).ok()?;
    (r.port != 0 && valid_id(&r.epoch) && r.token.len() == 64 && r.token.bytes().all(|b| b.is_ascii_hexdigit())).then_some(r)
}
pub fn read_frame<T: for<'a> Deserialize<'a>>(stream: &mut impl Read) -> io::Result<T> {
    let mut h = [0;4]; stream.read_exact(&mut h)?;
    let n = u32::from_be_bytes(h) as usize;
    if n == 0 || n > MAX_FRAME { return Err(io::Error::new(io::ErrorKind::InvalidData,"frame size")); }
    let mut b = vec![0;n]; stream.read_exact(&mut b)?;
    serde_json::from_slice(&b).map_err(|_| io::Error::new(io::ErrorKind::InvalidData,"frame JSON"))
}
pub fn write_frame<T: Serialize>(stream: &mut impl Write, value: &T) -> io::Result<()> {
    let b = serde_json::to_vec(value).map_err(|_| io::Error::new(io::ErrorKind::InvalidData,"frame JSON"))?;
    if b.is_empty() || b.len() > MAX_FRAME { return Err(io::Error::new(io::ErrorKind::InvalidData,"frame size")); }
    stream.write_all(&(b.len() as u32).to_be_bytes())?;
    stream.write_all(&b)?;
    stream.flush()
}
pub fn request(runtime: &Runtime, id: String, kind: &str, text: String, images: Vec<Attachment>) -> Outcome {
    let addr = SocketAddr::from(([127,0,0,1],runtime.port));
    let Ok(mut socket) = TcpStream::connect_timeout(&addr, Duration::from_secs(1)) else { return Outcome::Offline; };
    let _ = socket.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = socket.set_write_timeout(Some(Duration::from_secs(3)));
    let req = Request { token: runtime.token.clone(), id, kind: kind.to_string(), text, images };
    if write_frame(&mut socket, &req).is_err() { return Outcome::Uncertain; }
    read_frame(&mut socket).unwrap_or(Outcome::Uncertain)
}
/// Constant-time string comparison that avoids early return on length mismatch
/// and prevents optimizer short-circuiting of the accumulator.
pub fn token_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut diff: usize = ab.len() ^ bb.len();
    let max_len = ab.len().max(bb.len());
    for i in 0..max_len {
        let x = ab.get(i).copied().unwrap_or(0);
        let y = bb.get(i).copied().unwrap_or(0);
        diff |= std::hint::black_box((x ^ y) as usize);
    }
    std::hint::black_box(diff) == 0
}
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 100 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
}
pub fn valid_images(images: &[Attachment]) -> bool {
    !images.is_empty() && images.len() <= MAX_IMAGES &&
    images.iter().all(|a| matches!(a.mime_type.as_str(),
        "image/png"|"image/jpeg"|"image/webp"|"image/gif"|"video/webm"|"video/mp4"|"audio/webm"|"audio/wav"|"audio/mpeg")
        && !a.data.is_empty() && a.data.len() <= MAX_IMAGE_B64 && a.data.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))) &&
    images.iter().map(|a| a.data.len()).sum::<usize>() <= MAX_IMAGE_B64
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn frame_roundtrip_and_bounds() {
        let mut bytes = Vec::new(); write_frame(&mut bytes, &Outcome::Pending).unwrap();
        assert_eq!(read_frame::<Outcome>(&mut bytes.as_slice()).unwrap(), Outcome::Pending);
        assert!(read_frame::<Outcome>(&mut [0xff,0xff,0xff,0xff].as_slice()).is_err());
    }
    #[test] fn rejects_wrong_mime_and_paths() {
        assert!(!valid_images(&[Attachment{data:"abc".into(),mime_type:"image/svg+xml".into()}]));
        assert!(!valid_id("../abc")); assert!(valid_id("office:299"));
    }
    #[test] fn token_eq_handles_equal_mismatch_and_length() {
        let a = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let b = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdee";
        let c = "1123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        assert!(token_eq(a, a));
        assert!(token_eq("", ""));
        assert!(!token_eq(a, b));
        assert!(!token_eq(a, c));
        assert!(!token_eq(a, &a[..a.len() - 1]));
        assert!(!token_eq(&a[..10], a));
        assert!(!token_eq(a, ""));
    }
}
