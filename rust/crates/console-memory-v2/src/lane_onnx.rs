//! Pinned local ONNX inference in a separate worker process.
//!
//! This is process and artifact isolation, not an operating-system sandbox.
//! The worker executable is an explicit trusted program supplied by the caller.
//! No daily-use cache, environment override, or synthetic encoder is used.
//! SPDX-License-Identifier: GPL-3.0-only

#[path = "lane_onnx_sha256.rs"]
#[allow(dead_code)]
mod hash;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use sha1::{Digest, Sha1};

use crate::lane1_full_recall::{
    clean_recall_input, execute_full_recall, FullRecallOutcome, FullRecallRequest,
    RecallSessionState,
};
use crate::lane1_vector_model::{
    self as vm, ActivateOutcome, LocalEmbeddingConfig, StagePrepareReport, VectorBackendKind,
    VectorEncoder,
};
use crate::{MemoryError, MemoryStore, Result};

pub const MAX_TEXT_BYTES: usize = 64 * 1024;
const MAX_LINE_BYTES: usize = 256 * 1024;
const MAX_MODEL_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_DIM: usize = 8192;

fn invalid(s: impl Into<String>) -> MemoryError {
    MemoryError::InvalidArgument(s.into())
}
fn conflict(s: impl Into<String>) -> MemoryError {
    MemoryError::Conflict(s.into())
}
fn one_line(s: &str) -> String {
    s.chars()
        .take(2000)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}
pub fn hex_bytes(bytes: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(H[(b >> 4) as usize] as char);
        s.push(H[(b & 15) as usize] as char);
    }
    s
}
pub fn decode_text(s: &str) -> Result<String> {
    if s.len() % 2 != 0 || s.len() > MAX_TEXT_BYTES * 2 || !s.is_ascii() {
        return Err(invalid("invalid ONNX text encoding"));
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    for i in (0..s.len()).step_by(2) {
        out.push(
            u8::from_str_radix(&s[i..i + 2], 16)
                .map_err(|_| invalid("invalid ONNX text encoding"))?,
        );
    }
    let text = String::from_utf8(out).map_err(|_| invalid("ONNX text is not UTF-8"))?;
    validate_text(&text)?;
    Ok(text)
}
fn validate_text(text: &str) -> Result<()> {
    if text.trim().is_empty() || text.len() > MAX_TEXT_BYTES {
        return Err(invalid("ONNX input must be nonempty and at most 64 KiB"));
    }
    Ok(())
}
fn sha256(data: &[u8]) -> String {
    { use sha2::Digest; hex_bytes(&sha2::Sha256::digest(data)) }
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

fn metadata(path: &Path) -> Result<fs::Metadata> {
    fs::symlink_metadata(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            MemoryError::NotFound(format!("missing ONNX artifact: {}", path.display()))
        } else {
            MemoryError::Io(e)
        }
    })
}

/// Normalize a manifest path. Both slash styles are accepted, only within the root.
fn relative(path: &Path) -> Result<PathBuf> {
    let s = path
        .to_str()
        .ok_or_else(|| invalid("ONNX artifact path is not Unicode"))?;
    if s.is_empty() || s.starts_with('/') || s.starts_with('\\') || s.contains(':') {
        return Err(invalid(format!(
            "ONNX artifact path must be relative to the isolated root: {s}"
        )));
    }
    let mut out = PathBuf::new();
    for part in s.split(['/', '\\']) {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.ends_with('.')
            || part.ends_with(' ')
            || part.chars().any(char::is_control)
        {
            return Err(invalid(format!("unsafe ONNX artifact path: {s}")));
        }
        out.push(part);
    }
    if out.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(invalid(format!("unsafe ONNX artifact path: {s}")));
    }
    Ok(out)
}

fn key(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s
    }
}

fn canonical_root(root: &Path) -> Result<PathBuf> {
    let m = metadata(root)?;
    if !m.is_dir() || is_link(&m) {
        return Err(invalid("ONNX models root must be a directory, not a link"));
    }
    Ok(fs::canonicalize(root)?)
}

fn confined(root: &Path, rel: &Path, directory: bool) -> Result<PathBuf> {
    let rel = relative(rel)?;
    let mut p = root.to_path_buf();
    let count = rel.components().count();
    for (i, c) in rel.components().enumerate() {
        p.push(c.as_os_str());
        let m = metadata(&p)?;
        if is_link(&m) {
            return Err(invalid(format!(
                "ONNX artifact path contains a link or reparse point: {}",
                p.display()
            )));
        }
        let want_dir = i + 1 < count || directory;
        if (want_dir && !m.is_dir()) || (!want_dir && !m.is_file()) {
            return Err(invalid(format!(
                "unexpected ONNX artifact type: {}",
                p.display()
            )));
        }
    }
    let canonical = fs::canonicalize(&p)?;
    if !canonical.starts_with(root) || canonical == root {
        return Err(invalid("ONNX artifact escapes the isolated models root"));
    }
    Ok(canonical)
}

fn exists_no_follow(root: &Path, rel: &Path) -> Result<bool> {
    match fs::symlink_metadata(root.join(relative(rel)?)) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn normalized_hash(s: &str) -> Result<String> {
    if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid("expected a 64-character SHA-256 pin"));
    }
    Ok(s.to_ascii_lowercase())
}

/// Caller-trusted SHA-256 pins. A locally calculated digest is not publisher verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnnxPins {
    pub model: String,
    pub tokenizer: String,
    pub runtime: String,
    pub directml: Option<String>,
    pub providers_shared: Option<String>,
}

impl OnnxPins {
    fn normalized(&self) -> Result<Self> {
        Ok(Self {
            model: normalized_hash(&self.model)?,
            tokenizer: normalized_hash(&self.tokenizer)?,
            runtime: normalized_hash(&self.runtime)?,
            directml: self.directml.as_deref().map(normalized_hash).transpose()?,
            providers_shared: self.providers_shared.as_deref().map(normalized_hash).transpose()?,
        })
    }

    /// Read a caller-trusted manifest in the same array format as the development fixture.
    pub fn from_manifest(root: &Path, manifest_name: &Path) -> Result<Self> {
        let layout = Layout::resolve(root)?;
        let path = confined(&layout.root, manifest_name, false)?;
        let bytes = read_bounded(&path, 1024 * 1024)?;
        let raw = String::from_utf8(bytes).map_err(|_| invalid("manifest is not UTF-8"))?;
        let value = crate::lane4_json::parse_json(raw.trim_start_matches('\u{feff}'))
            .map_err(|e| invalid(format!("invalid ONNX manifest: {e}")))?;
        let entries = value
            .as_array()
            .ok_or_else(|| invalid("ONNX manifest must be an array"))?;
        let mut map = BTreeMap::new();
        for e in entries {
            let file = e
                .get_str("file").or_else(|| e.get_str("path"))
                .ok_or_else(|| invalid("manifest entry lacks file"))?;
            let k = key(&relative(Path::new(file))?);
            let h = normalized_hash(
                e.get_str("sha256")
                    .ok_or_else(|| invalid("manifest entry lacks sha256"))?,
            )?;
            let size = e
                .get_i64("bytes")
                .filter(|n| *n >= 0)
                .ok_or_else(|| invalid("manifest entry lacks valid bytes"))?;
            if map.insert(k, (h, size as u64)).is_some() {
                return Err(invalid("duplicate manifest artifact"));
            }
        }
        let get = |rel: &Path| -> Result<String> {
            let (h, size) = map.get(&key(rel)).ok_or_else(|| {
                MemoryError::NotFound(format!("manifest has no pin for {}", rel.display()))
            })?;
            let p = confined(&layout.root, rel, false)?;
            if fs::metadata(p)?.len() != *size {
                return Err(conflict(format!(
                    "manifest size mismatch: {}",
                    rel.display()
                )));
            }
            Ok(h.clone())
        };
        Ok(Self {
            model: get(&layout.model)?,
            tokenizer: get(&layout.tokenizer)?,
            runtime: get(&layout.runtime)?,
            directml: if layout.provider=="directml" { Some(get(&layout.runtime.with_file_name("DirectML.dll"))?) } else { None },
            providers_shared: if layout.provider=="directml" { Some(get(&layout.runtime.with_file_name("onnxruntime_providers_shared.dll"))?) } else { None },
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Layout {
    root: PathBuf,
    model: PathBuf,
    tokenizer: PathBuf,
    runtime: PathBuf,
    config_bytes: Option<Vec<u8>>,
    provider: String,
    device_id: Option<i32>,
}

impl Layout {
    fn resolve(root: &Path) -> Result<Self> {
        let root = canonical_root(root)?;
        let cfg_name = Path::new("embedding-config.json");
        let config_bytes = if exists_no_follow(&root, cfg_name)? {
            Some(read_bounded(&confined(&root, cfg_name, false)?, 64 * 1024)?)
        } else {
            None
        };
        let cfg = match &config_bytes {
            Some(b) => LocalEmbeddingConfig::parse_json(
                std::str::from_utf8(b).map_err(|_| invalid("embedding config is not UTF-8"))?,
            )?,
            None => LocalEmbeddingConfig::default(),
        };
        let provider=cfg.provider.to_ascii_lowercase();
        if !matches!(provider.as_str(), "cpu" | "directml") || (provider=="cpu" && cfg.device_id.is_some()) || cfg.device_id.is_some_and(|v|v<0) || (provider=="directml" && !cfg!(windows)) {
            return Err(invalid(
                "unsupported ONNX provider/device configuration",
            ));
        }
        let dir = relative(
            cfg.model_dir
                .as_deref()
                .unwrap_or_else(|| Path::new(vm::DEFAULT_EMBED_MODEL)),
        )?;
        confined(&root, &dir, true)?;
        let model = if let Some(f) = &cfg.model_file {
            dir.join(relative(f)?)
        } else {
            let names = if dir.file_name().and_then(|s| s.to_str()) == Some(vm::DEFAULT_EMBED_MODEL)
            {
                ["model_quantized.onnx", "model_fp16.onnx", "model.onnx"]
            } else {
                ["model_fp16.onnx", "model.onnx", "model_quantized.onnx"]
            };
            let mut selected = dir.join("onnx").join(names[0]);
            for n in names {
                let p = dir.join("onnx").join(n);
                // Check parent components before probing a candidate.
                let onnx_dir = dir.join("onnx");
                if exists_no_follow(&root, &onnx_dir)? {
                    confined(&root, &onnx_dir, true)?;
                }
                if exists_no_follow(&root, &p)? {
                    selected = p;
                    break;
                }
            }
            selected
        };
        let tokenizer = dir.join("tokenizer.json");
        // An explicitly configured runtime never falls back to another DLL.
        let runtime = relative(cfg.runtime_dll.as_deref().unwrap_or_else(|| {
            Path::new(if cfg!(windows) {
                "onnxruntime.dll"
            } else if cfg!(target_os = "macos") {
                "libonnxruntime.dylib"
            } else {
                "libonnxruntime.so"
            })
        }))?;
        let mut seen = BTreeSet::new();
        for p in [&model, &tokenizer, &runtime] {
            confined(&root, p, false)?;
            if !seen.insert(key(p)) {
                return Err(invalid(
                    "ONNX model, tokenizer and runtime must be distinct",
                ));
            }
        }
        Ok(Self {
            root,
            model,
            tokenizer,
            runtime,
            config_bytes,
            device_id: if provider=="directml" { Some(cfg.device_id.unwrap_or(0)) } else { None },
            provider,
        })
    }
}

fn read_bounded(path: &Path, max: u64) -> Result<Vec<u8>> {
    let f = File::open(path)?;
    read_file(f, path, max)
}
fn read_file(f: File, path: &Path, max: u64) -> Result<Vec<u8>> {
    if f.metadata()?.len() > max {
        return Err(invalid(format!(
            "ONNX artifact too large: {}",
            path.display()
        )));
    }
    let mut out = Vec::new();
    f.take(max + 1).read_to_end(&mut out)?;
    if out.len() as u64 > max {
        return Err(invalid(format!(
            "ONNX artifact too large: {}",
            path.display()
        )));
    }
    Ok(out)
}

/// Verified artifacts. On Windows, handles deny write/delete sharing while retained.
pub struct VerifiedArtifacts {
    layout: Layout,
    pub pins: OnnxPins,
    pub fingerprint: String,
    pub model: Vec<u8>,
    pub tokenizer: Vec<u8>,
    snapshots: Vec<ArtifactSnapshot>,
    _locks: Vec<File>,
}

fn verify_artifact(
    path: &Path,
    expected: &str,
    max: u64,
    locks: &mut Vec<File>,
    retain_lock: bool,
) -> Result<Vec<u8>> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT
        opts.custom_flags(0x0020_0000);
        if retain_lock {
            opts.share_mode(1); // FILE_SHARE_READ
        }
    }
    #[cfg(not(windows))]
    let _ = retain_lock;
    let f = opts.open(path)?;
    if is_link(&f.metadata()?) {
        return Err(invalid("opened ONNX artifact is a link"));
    }
    let copy = if retain_lock {
        Some(f.try_clone()?)
    } else {
        None
    };
    let data = read_file(f, path, max)?;
    let actual = sha256(&data);
    if actual != expected {
        return Err(conflict(format!(
            "SHA-256 mismatch for {}: expected {}, actual {}",
            path.display(),
            expected,
            actual
        )));
    }
    if let Some(c) = copy {
        locks.push(c);
    }
    Ok(data)
}

impl VerifiedArtifacts {
    pub fn load(root: &Path, pins: &OnnxPins) -> Result<Self> {
        Self::load_inner(root, pins, true)
    }

    fn load_inner(root: &Path, pins: &OnnxPins, retain_lock: bool) -> Result<Self> {
        let pins = pins.normalized()?;
        let layout = Layout::resolve(root)?;
        let before = snapshots(&layout)?;
        let mut locks = Vec::new();
        let model = verify_artifact(
            &confined(&layout.root, &layout.model, false)?,
            &pins.model,
            MAX_MODEL_BYTES,
            &mut locks,
            retain_lock,
        )?;
        let tokenizer = verify_artifact(
            &confined(&layout.root, &layout.tokenizer, false)?,
            &pins.tokenizer,
            64 * 1024 * 1024,
            &mut locks,
            retain_lock,
        )?;
        // Verify the native library before the worker is allowed to load it.
        drop(verify_artifact(
            &confined(&layout.root, &layout.runtime, false)?,
            &pins.runtime,
            MAX_MODEL_BYTES,
            &mut locks,
            retain_lock,
        )?);
        if layout.provider=="directml" {
            for (name,pin) in [("DirectML.dll", &pins.directml),("onnxruntime_providers_shared.dll",&pins.providers_shared)] {
                let pin=pin.as_ref().ok_or_else(||invalid("missing DirectML dependency pin"))?;
                drop(verify_artifact(&confined(&layout.root,&layout.runtime.with_file_name(name),false)?,pin,64*1024*1024,&mut locks,retain_lock)?);
            }
        }
        let after = snapshots(&layout)?;
        if before != after {
            return Err(conflict("ONNX artifacts changed during verification"));
        }
        let mut h = Sha1::new();
        h.update(vm::FINGERPRINT_DOMAIN_TAG);
        for data in [&model, &tokenizer] {
            h.update((data.len() as u64).to_le_bytes());
            h.update(data);
        }
        let fingerprint = format!("sha1:{}", hex_bytes(&h.finalize()));
        Ok(Self {
            layout,
            pins,
            fingerprint,
            model,
            tokenizer,
            snapshots: after,
            _locks: locks,
        })
    }

    pub fn provider(&self) -> &str { &self.layout.provider }
    pub fn device_id(&self) -> Option<i32> { self.layout.device_id }

    pub fn runtime_path(&self) -> PathBuf {
        self.layout.root.join(&self.layout.runtime)
    }

    /// Revalidate paths and configuration against the initially verified artifacts.
    /// Windows read handles deny writes and deletion for the lifetime of this instance.
    /// Other platforms use metadata to detect changes; startup always verifies full hashes.
    pub fn recheck(&self) -> Result<()> {
        let now = Layout::resolve(&self.layout.root)?;
        if now != self.layout {
            return Err(conflict("ONNX configuration changed after loading"));
        }
        let current = snapshots(&now)?;
        if current != self.snapshots {
            // Verify contents if metadata changed, including benign timestamp changes.
            let verified = Self::load_inner(&self.layout.root, &self.pins, false)?;
            if verified.layout != self.layout || verified.fingerprint != self.fingerprint {
                return Err(conflict("ONNX configuration changed after loading"));
            }
        }
        Ok(())
    }

    /// Force a full content verification against the original pins.
    pub fn verify_contents(&self) -> Result<()> {
        let now = Self::load_inner(&self.layout.root, &self.pins, false)?;
        if now.layout != self.layout || now.fingerprint != self.fingerprint {
            return Err(conflict("ONNX configuration changed after loading"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ArtifactSnapshot {
    len: u64,
    modified: Option<std::time::SystemTime>,
    created: Option<std::time::SystemTime>,
    #[cfg(unix)]
    unix: (u64, u64, i64, i64),
}

fn snapshots(layout: &Layout) -> Result<Vec<ArtifactSnapshot>> {
    let mut paths=vec![layout.model.clone(),layout.tokenizer.clone(),layout.runtime.clone()];
    if layout.provider=="directml" { paths.extend([layout.runtime.with_file_name("DirectML.dll"),layout.runtime.with_file_name("onnxruntime_providers_shared.dll")]); }
    paths.iter()
        .map(|rel| {
            let p = confined(&layout.root, rel, false)?;
            let m = fs::metadata(p)?;
            Ok(ArtifactSnapshot {
                len: m.len(),
                modified: m.modified().ok(),
                created: m.created().ok(),
                #[cfg(unix)]
                unix: {
                    use std::os::unix::fs::MetadataExt;
                    (m.dev(), m.ino(), m.ctime(), m.ctime_nsec())
                },
            })
        })
        .collect()
}

/// Bounded protocol line reader shared by parent and worker.
pub fn read_message<R: BufRead>(reader: &mut R) -> std::io::Result<Option<String>> {
    let mut line = Vec::new();
    let n = reader
        .take((MAX_LINE_BYTES + 1) as u64)
        .read_until(b'\n', &mut line)?;
    if n == 0 {
        return Ok(None);
    }
    if line.len() > MAX_LINE_BYTES || line.last() != Some(&b'\n') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid or oversized ONNX protocol message",
        ));
    }
    line.pop();
    String::from_utf8(line)
        .map(Some)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid UTF-8"))
}

pub fn error_message(e: &str) -> String {
    format!("ERR\t{}", one_line(e))
}

pub fn encode_vector(v: &[f32]) -> String {
    let mut bytes = Vec::with_capacity(v.len() * 4);
    for x in v {
        bytes.extend_from_slice(&x.to_le_bytes());
    }
    hex_bytes(&bytes)
}

fn check_vector(v: &[f32], dim: usize) -> Result<()> {
    if dim == 0 || dim > MAX_DIM || v.len() != dim || v.iter().any(|x| !x.is_finite()) {
        return Err(invalid("invalid ONNX vector dimension or value"));
    }
    let norm: f64 = v.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
    if (norm - 1.0).abs() > 0.001 {
        return Err(invalid("ONNX vector is not L2-normalized"));
    }
    Ok(())
}

fn decode_vector(s: &str, dim: usize) -> Result<Vec<f32>> {
    if dim == 0 || dim > MAX_DIM || s.len() != dim * 8 || !s.is_ascii() {
        return Err(invalid("invalid ONNX vector response length"));
    }
    let mut v = Vec::with_capacity(dim);
    for i in (0..s.len()).step_by(8) {
        let mut b = [0u8; 4];
        for j in 0..4 {
            b[j] = u8::from_str_radix(&s[i + j * 2..i + j * 2 + 2], 16)
                .map_err(|_| invalid("invalid ONNX vector response"))?;
        }
        v.push(f32::from_le_bytes(b));
    }
    check_vector(&v, dim)?;
    Ok(v)
}

#[derive(Debug, Clone)]
pub struct OnnxOptions {
    pub models_root: PathBuf,
    /// Absolute path to the trusted console-memory-v2-onnx executable.
    pub worker: PathBuf,
    pub pins: OnnxPins,
    /// Deadline for loading, and separately for each inference request.
    pub timeout: Duration,
}

impl OnnxOptions {
    pub fn configured_provider(models_root: &Path) -> Result<String> { Ok(Layout::resolve(models_root)?.provider) }
    pub fn from_manifest(models_root: &Path, worker: &Path) -> Result<Self> {
        Ok(Self {
            models_root: models_root.to_path_buf(),
            worker: worker.to_path_buf(),
            pins: OnnxPins::from_manifest(models_root, if models_root.join("manifest.json").is_file() { Path::new("manifest.json") } else { Path::new("fixture-manifest.json") })?,
            timeout: Duration::from_secs(60),
        })
    }
}

struct Process {
    child: Child,
    input: Option<SyncSender<String>>,
    output: Receiver<std::result::Result<String, String>>,
    seq: u64,
    failure: Option<String>,
}

impl Process {
    fn stop(&mut self) {
        self.input.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn fail<T>(&mut self, message: impl Into<String>) -> Result<T> {
        let message = one_line(&message.into());
        self.stop();
        self.failure = Some(message.clone());
        Err(conflict(message))
    }

    fn receive(&mut self, deadline: Instant) -> Result<String> {
        match self
            .output
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            Ok(Ok(line)) => {
                if let Some(e) = line.strip_prefix("ERR\t") {
                    self.fail(format!("ONNX worker error: {e}"))
                } else {
                    Ok(line)
                }
            }
            Ok(Err(e)) => self.fail(format!("ONNX worker stopped: {e}")),
            Err(mpsc::RecvTimeoutError::Timeout) => self.fail("ONNX worker timed out"),
            Err(mpsc::RecvTimeoutError::Disconnected) => self.fail("ONNX worker disconnected"),
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A single isolated model instance. Dropping it terminates and reaps its worker.
pub struct IsolatedOnnx {
    process: Mutex<Process>,
    pid: u32,
    dim: usize,
    placement_evidence: Option<String>,
    timeout: Duration,
    // Declared after process so the worker stops before locks are released.
    artifacts: VerifiedArtifacts,
}

impl IsolatedOnnx {
    pub fn start(options: &OnnxOptions) -> Result<Self> {
        if !options.worker.is_absolute() {
            return Err(invalid("ONNX worker executable must be an absolute path"));
        }
        if !options.worker.is_file() {
            return Err(MemoryError::NotFound(format!(
                "missing ONNX worker: {}",
                options.worker.display()
            )));
        }
        if options.timeout.is_zero() {
            return Err(invalid("ONNX timeout must be positive"));
        }
        let mut artifacts = VerifiedArtifacts::load(&options.models_root, &options.pins)?;
        // The worker loads its own verified copy; retain only identity and locks here.
        artifacts.model = Vec::new();
        artifacts.tokenizer = Vec::new();

        let mut cmd = Command::new(&options.worker);
        cmd.arg("--worker")
            .arg(&artifacts.layout.root)
            .arg(&artifacts.pins.model)
            .arg(&artifacts.pins.tokenizer)
            .arg(&artifacts.pins.runtime);
        if let (Some(dml),Some(shared))=(&artifacts.pins.directml,&artifacts.pins.providers_shared) { cmd.arg(dml).arg(shared); }
        cmd.current_dir(&artifacts.layout.root)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for name in ["SystemRoot", "WINDIR"] {
            if let Some(value) = std::env::var_os(name) {
                cmd.env(name, value);
            }
        }
        if artifacts.provider()=="directml" {
            for name in ["TEMP","TMP","UC_MEMORY_V2_DML_STRICT"] {
                if let Some(value)=std::env::var_os(name) { cmd.env(name,value); }
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = cmd.spawn()?;
        let pid = child.id();
        let mut stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let (tx, input_rx) = mpsc::sync_channel::<String>(1);
        let (out_tx, rx) = mpsc::sync_channel(2);

        thread::spawn(move || {
            while let Ok(message) = input_rx.recv() {
                if stdin
                    .write_all(message.as_bytes())
                    .and_then(|_| stdin.write_all(b"\n"))
                    .and_then(|_| stdin.flush())
                    .is_err()
                {
                    break;
                }
            }
        });
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                match read_message(&mut reader) {
                    Ok(Some(line)) => {
                        if out_tx.send(Ok(line)).is_err() {
                            break;
                        }
                    }
                    Ok(None) => {
                        let _ = out_tx.send(Err("end of worker output".into()));
                        break;
                    }
                    Err(e) => {
                        let _ = out_tx.send(Err(e.to_string()));
                        break;
                    }
                }
            }
        });

        let mut process = Process {
            child,
            input: Some(tx),
            output: rx,
            seq: 0,
            failure: None,
        };
        // Larger GPU model initialization is bounded independently; retain caller query deadline.
        let startup_timeout=if artifacts.provider()=="directml" { Duration::from_secs(60).max(options.timeout) } else { options.timeout };
        let ready = process.receive(Instant::now() + startup_timeout)?;
        let fields: Vec<&str> = ready.split('\t').collect();
        let provider_ok = if artifacts.provider()=="directml" { fields.len()==7 && fields[4]=="directml" && fields[5].parse::<i32>().ok()==artifacts.device_id() && fields[6].starts_with("dml_nodes=") } else { fields.len()==4 };
        let dim = if provider_ok
            && fields[0] == "READY"
            && fields[1].parse::<u32>().ok() == Some(pid)
            && fields[2] == artifacts.fingerprint
        {
            fields[3].parse::<usize>().unwrap_or(0)
        } else {
            0
        };
        if dim == 0 || dim > MAX_DIM {
            return process.fail("ONNX worker handshake identity or dimension mismatch");
        }
        artifacts.recheck()?;
        Ok(Self {
            process: Mutex::new(process),
            pid,
            dim,
            placement_evidence: fields.get(6).map(|s|s.to_string()),
            timeout: options.timeout,
            artifacts,
        })
    }

    pub fn worker_pid(&self) -> u32 {
        self.pid
    }
    pub fn fingerprint(&self) -> &str {
        &self.artifacts.fingerprint
    }
    pub fn placement_evidence(&self) -> Option<&str> { self.placement_evidence.as_deref() }
    pub fn dimension(&self) -> usize {
        self.dim
    }
    pub fn pins(&self) -> &OnnxPins {
        &self.artifacts.pins
    }
    pub fn models_root(&self) -> &Path {
        &self.artifacts.layout.root
    }

    fn with_process<T>(&self, run: impl FnOnce(&mut Process) -> Result<T>) -> Result<T> {
        let mut p = self
            .process
            .lock()
            .map_err(|_| conflict("ONNX worker lock poisoned"))?;
        if let Some(e) = &p.failure {
            return Err(conflict(format!("ONNX worker is unavailable: {e}")));
        }
        if let Err(e) = self.artifacts.recheck() {
            return p.fail(format!("ONNX artifact isolation check failed: {e}"));
        }
        match p.child.try_wait()? {
            Some(status) => return p.fail(format!("ONNX worker exited: {status}")),
            None => {}
        }
        let result = run(&mut p)?;
        if let Err(e) = self.artifacts.recheck() {
            return p.fail(format!("ONNX artifact isolation check failed: {e}"));
        }
        Ok(result)
    }

    pub fn check_current(&self) -> Result<()> {
        self.with_process(|_| Ok(()))
    }

    /// Explicitly release the worker. A closed encoder cannot silently restart.
    pub fn close(&self) {
        if let Ok(mut p) = self.process.lock() {
            let _: Result<()> = p.fail("ONNX worker closed by caller");
        }
    }

    pub fn backend(&self) -> Result<VectorBackendKind> {
        self.check_current()?;
        Ok(self.backend_unchecked())
    }

    fn backend_unchecked(&self) -> VectorBackendKind {
        VectorBackendKind::UnifiedOnnxModel {
            fingerprint: self.fingerprint().to_string(),
            dim: self.dim,
            provider: self.provider().into(),
            device_id: self.device_id(),
        }
    }

    fn assert_root(&self, models_root: &Path) -> Result<()> {
        if canonical_root(models_root)? != self.artifacts.layout.root {
            return Err(conflict(
                "requested models root belongs to another isolated ONNX instance",
            ));
        }
        self.check_current()
    }

    fn stage_path(
        &self,
        store: &MemoryStore,
        staging_root: &Path,
        stage: &Path,
    ) -> Result<PathBuf> {
        let root = canonical_root(staging_root)?;
        let rel = relative(stage)?;
        let parent = rel.parent().unwrap_or_else(|| Path::new(""));
        let parent_path = if parent.as_os_str().is_empty() {
            root.clone()
        } else {
            confined(&root, parent, true)?
        };
        let path = parent_path.join(
            rel.file_name()
                .ok_or_else(|| invalid("stage path lacks a file name"))?,
        );
        if path.starts_with(self.models_root())
            || path.parent() == Some(fs::canonicalize(store.root())?.as_path())
        {
            return Err(invalid(
                "ONNX stage must be outside the models root and not directly in the memory data root",
            ));
        }
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let mut name = path.as_os_str().to_os_string();
            name.push(suffix);
            let p = PathBuf::from(name);
            match fs::symlink_metadata(&p) {
                Ok(m) => {
                    if is_link(&m) || !m.is_file() {
                        return Err(invalid("ONNX stage or journal is not a regular file"));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(path)
    }

    pub fn prepare_rebuild(
        &self,
        store: &MemoryStore,
        models_root: &Path,
        staging_root: &Path,
        stage: &Path,
        max_items: Option<usize>,
    ) -> Result<StagePrepareReport> {
        check_store(store)?;
        self.assert_root(models_root)?;
        let path = self.stage_path(store, staging_root, stage)?;
        let report = vm::prepare_rebuild_step(store, &path, self.models_root(), self, max_items)?;
        self.check_current()?;
        if report.fingerprint != self.fingerprint() || report.dim != self.dim {
            return Err(conflict("staged ONNX index has a different model identity"));
        }
        Ok(report)
    }

    pub fn activate(
        &self,
        store: &MemoryStore,
        models_root: &Path,
        staging_root: &Path,
        stage: &Path,
        now_ms: i64,
    ) -> Result<ActivateOutcome> {
        check_store(store)?;
        self.assert_root(models_root)?;
        let path = self.stage_path(store, staging_root, stage)?;
        if !path.is_file() {
            return Ok(ActivateOutcome::SnapshotMismatch(
                "stage database does not exist".into(),
            ));
        }
        {
            let stage_db = rusqlite::Connection::open_with_flags(
                &path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )?;
            let (fp, dim): (String, i64) = stage_db.query_row(
                "SELECT fingerprint, dim FROM stage_meta WHERE id=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if fp != self.fingerprint() || dim != self.dim as i64 {
                return Err(conflict(
                    "refusing to activate a stage from another model or dimension",
                ));
            }
        }
        vm::verify_and_activate_stage(store, &path, self.models_root(), now_ms)
    }

    /// Check the active index as a whole so mixed or stale vectors never reach recall.
    pub fn check_active_index(&self, store: &MemoryStore, models_root: &Path) -> Result<()> {
        check_store(store)?;
        self.assert_root(models_root)?;
        let active = vm::active_index_state(store)?
            .ok_or_else(|| conflict("no active unified ONNX index"))?;
        if active.fingerprint != self.fingerprint() || active.dim != self.dim
            || active.provider != self.provider() || active.device_id != self.device_id() {
            return Err(conflict(
                "active index belongs to another model fingerprint or dimension",
            ));
        }
        let deadline = Instant::now() + self.timeout;
        let sources = vm::collect_eligible_sources_until(store, Some(deadline))?;
        let mut stmt = store.core().prepare(
            "SELECT object_internal_id, prefix, content_hash, fingerprint, dim, vector
             FROM lane1_unified_vectors",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            if Instant::now() >= deadline {
                return Err(conflict("ONNX index validation timed out"));
            }
            let id: i64 = row.get(0)?;
            let prefix: String = row.get(1)?;
            let content: String = row.get(2)?;
            let fp: String = row.get(3)?;
            let dim: i64 = row.get(4)?;
            let blob: Vec<u8> = row.get(5)?;
            let src = match sources.get(&id) {
                Some(src) => src,
                None => {
                    // Naturally cooled LT rows are filtered out at query time by
                    // `query_unified_vector`; passive thermal decay must not invalidate
                    // the entire verified ONNX index.
                    let cooled_lt = prefix == "LT"
                        && matches!(
                            vm::check_vector_eligibility_initialized(store, id)?,
                            vm::VectorEligibility::Ineligible {
                                reason: "long_term_cold"
                            }
                        );
                    if !cooled_lt {
                        return Err(conflict("active ONNX index contains an ineligible object"));
                    }
                    if fp != self.fingerprint() || dim != self.dim as i64 {
                        return Err(conflict(
                            "active ONNX index contains a mixed or stale vector",
                        ));
                    }
                    check_vector(&vm::unpack_f32(&blob), self.dim)?;
                    continue;
                }
            };
            if fp != self.fingerprint()
                || dim != self.dim as i64
                || prefix != src.prefix
                || content != src.content_hash
            {
                return Err(conflict(
                    "active ONNX index contains a mixed or stale vector",
                ));
            }
            check_vector(&vm::unpack_f32(&blob), self.dim)?;
        }
        Ok(())
    }

    /// Search only currently eligible vectors after checking model isolation.
    /// This low-level API returns similarity results; use recall for caller visibility filtering.
    pub fn similarities(
        &self,
        store: &MemoryStore,
        models_root: &Path,
        text: &str,
        limit: usize,
    ) -> Result<Vec<(i64, f64)>> {
        self.check_active_index(store, models_root)?;
        let q = self.encode(text)?;
        let mut out = Vec::new();
        for id in vm::collect_eligible_sources(store)?.keys() {
            if let Some(v) = vm::query_unified_vector(store, *id)? {
                check_vector(&v, self.dim)?;
                let score: f64 = q
                    .iter()
                    .zip(v.iter())
                    .map(|(&a, &b)| f64::from(a) * f64::from(b))
                    .sum();
                out.push((*id, score));
            }
        }
        out.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        out.truncate(limit);
        Ok(out)
    }
}

fn check_store(store: &MemoryStore) -> Result<()> {
    if store.is_content_read_blocked() {
        return Err(MemoryError::ContentReadBlocked(
            "content reads are blocked".into(),
        ));
    }
    Ok(())
}

impl VectorEncoder for IsolatedOnnx {
    fn encode(&self, text: &str) -> Result<Vec<f32>> {
        validate_text(text)?;
        self.with_process(|p| {
            p.seq += 1;
            let seq = p.seq.to_string();
            let message = format!("{seq}\t{}", hex_bytes(text.as_bytes()));
            let deadline = Instant::now() + self.timeout;
            let sent = p
                .input
                .as_ref()
                .ok_or(())
                .and_then(|tx| tx.try_send(message).map_err(|_| ()));
            if sent.is_err() {
                return p.fail("unable to send request to ONNX worker");
            }
            let response = p.receive(deadline)?;
            let fields: Vec<&str> = response.split('\t').collect();
            if fields.len() != 4
                || fields[0] != "VEC"
                || fields[1] != seq
                || fields[2] != self.fingerprint()
            {
                return p.fail("ONNX worker response identity mismatch");
            }
            match decode_vector(fields[3], self.dim) {
                Ok(v) => Ok(v),
                Err(e) => p.fail(e.to_string()),
            }
        })
    }
    fn provider(&self) -> &str {
        self.artifacts.provider()
    }
    fn device_id(&self) -> Option<i32> {
        self.artifacts.device_id()
    }
}

pub enum OnnxLoad {
    Ready(IsolatedOnnx),
    Fallback(VectorBackendKind),
}

impl OnnxLoad {
    pub fn from_manifest(models_root: &Path, worker: &Path) -> Self {
        match OnnxOptions::from_manifest(models_root, worker)
            .and_then(|options| IsolatedOnnx::start(&options))
        {
            Ok(encoder) => Self::Ready(encoder),
            Err(e) => Self::Fallback(VectorBackendKind::lexical_fallback(e.to_string())),
        }
    }
}

struct PreparedEncoder<'a> {
    encoder: &'a IsolatedOnnx,
    text: String,
    vector: Vec<f32>,
}
impl VectorEncoder for PreparedEncoder<'_> {
    fn encode(&self, text: &str) -> Result<Vec<f32>> {
        if text != self.text {
            return Err(conflict("prepared ONNX query does not match recall query"));
        }
        Ok(self.vector.clone())
    }
    fn provider(&self) -> &str {
        self.encoder.provider()
    }
    fn device_id(&self) -> Option<i32> {
        None
    }
}

/// Full recall with explicit lexical fallback. Authorization and blocked-read errors
/// from the store are preserved rather than converted into model fallbacks.
pub fn recall(
    store: &MemoryStore,
    session: &mut RecallSessionState,
    req: &FullRecallRequest,
    models_root: &Path,
    loaded: &OnnxLoad,
) -> Result<FullRecallOutcome> {
    if req.caller_member.trim().is_empty() {
        return Err(MemoryError::Forbidden(
            "full recall requires caller_member".into(),
        ));
    }
    check_store(store)?;
    let fallback = |reason: String, session: &mut RecallSessionState| {
        let mut out = execute_full_recall(store, session, req, None)?;
        out.vector_backend = VectorBackendKind::lexical_fallback(reason);
        Ok(out)
    };
    let encoder = match loaded {
        OnnxLoad::Ready(e) => e,
        OnnxLoad::Fallback(backend) => {
            let reason = match backend {
                VectorBackendKind::LexicalKeywordFallback { reason, .. } => reason.clone(),
                VectorBackendKind::UnifiedOnnxModel { .. } => {
                    "no loaded isolated ONNX encoder".into()
                }
            };
            return fallback(reason, session);
        }
    };
    match encoder.check_active_index(store, models_root) {
        Ok(()) => {}
        Err(
            e @ (MemoryError::Sqlite(_)
            | MemoryError::ContentReadBlocked(_)
            | MemoryError::Forbidden(_)),
        ) => return Err(e),
        Err(e) => return fallback(e.to_string(), session),
    }
    let cleaned = clean_recall_input(&req.raw_input);
    if cleaned.is_noise {
        return execute_full_recall(
            store,
            session,
            req,
            Some((encoder, encoder.backend_unchecked())),
        );
    }
    let vector = match encoder.encode(&cleaned.cleaned_text) {
        Ok(v) => v,
        Err(e) => return fallback(e.to_string(), session),
    };
    let prepared = PreparedEncoder {
        encoder,
        text: cleaned.cleaned_text,
        vector,
    };
    execute_full_recall(
        store,
        session,
        req,
        Some((&prepared, encoder.backend_unchecked())),
    )
}

/// SHA-256 of bytes, for artifact verification and fixture manifests.
pub fn artifact_sha256(data: &[u8]) -> String {
    sha256(data)
}
