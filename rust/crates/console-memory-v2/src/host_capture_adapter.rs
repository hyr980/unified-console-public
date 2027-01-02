//! Explicit, read-only host capture boundary.
//!
//! No default session directory, environment lookup, directory discovery, process launch,
//! or network access is performed. The caller must supply an isolated source root.

use std::fs::{self, File, Metadata};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::DateTime;

#[path = "lane_onnx_sha256.rs"]
mod capture_hash;

use std::collections::{BTreeMap, BTreeSet};
use crate::lane4_host_capture::{
    get_host_file_state, init_lane4_capture_tables, scan_host_session_bytes, scan_host_session_bytes_verified,
    HostCaptureConfig, HostKind, HostScanOutcome, VerifiedHostLine, VerifiedMachineEnvelope, strict_native_integer,
};
use crate::lane4_json::{parse_json, JsonValue};
use crate::zstd_frames::{decode_zstd_frames, DecodeLimits};
use crate::{MemoryError, MemoryStore, Result};

#[derive(Debug, Clone)]
pub struct HostSnapshot {
    /// Stable identity of this source, used to reject accidental switching between files.
    pub identity: String,
    pub bytes: Vec<u8>,
}

/// Injectable source boundary. Implementations return one bounded snapshot.
pub trait HostCaptureSource {
    fn read_snapshot(&self, relative_path: &str, max_bytes: usize) -> Result<HostSnapshot>;
}

#[derive(Debug, Clone)]
pub struct IsolatedFsSource {
    root: PathBuf,
}

/// Hard bounds shared by pushed capture and offline continuation; no truncation.
pub const PUSH_MAX_RAW_BYTES:usize=16*1024*1024;
pub const PUSH_MAX_DECODED_BYTES:usize=64*1024*1024;
fn bad(msg: impl Into<String>) -> MemoryError {
    MemoryError::InvalidArgument(msg.into())
}

fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

fn relative_parts(relative: &str) -> Result<Vec<&str>> {
    if relative.is_empty() {
        return Err(bad("empty relative capture path"));
    }
    let parts: Vec<&str> = relative.split(['/', '\\']).collect();
    for p in &parts {
        if p.is_empty()
            || *p == "."
            || *p == ".."
            || p.ends_with('.')
            || p.ends_with(' ')
            || p.chars().any(|c| c.is_control() || "<>:\"|?*".contains(c))
        {
            return Err(MemoryError::Forbidden(format!(
                "capture path must be a plain relative path: {relative}"
            )));
        }
        let stem = p.split('.').next().unwrap_or("").to_ascii_uppercase();
        let numbered = (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit();
        if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered {
            return Err(MemoryError::Forbidden(format!(
                "device path is not allowed: {relative}"
            )));
        }
    }
    Ok(parts)
}

impl IsolatedFsSource {
    /// Open an explicitly supplied absolute directory. The root must not itself be a link.
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        if !root.is_absolute() {
            return Err(bad("capture root must be an explicit absolute path"));
        }
        let meta = fs::symlink_metadata(root)?;
        if is_link(&meta) || !meta.is_dir() {
            return Err(MemoryError::Forbidden(
                "capture root must be a directory and not a link".into(),
            ));
        }
        Ok(Self {
            root: fs::canonicalize(root)?,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl HostCaptureSource for IsolatedFsSource {
    fn read_snapshot(&self, relative_path: &str, max_bytes: usize) -> Result<HostSnapshot> {
        let parts = relative_parts(relative_path)?;
        let root_meta = fs::symlink_metadata(&self.root)?;
        if is_link(&root_meta) || !root_meta.is_dir() {
            return Err(MemoryError::Forbidden(
                "capture root changed or is a link".into(),
            ));
        }
        let mut path = self.root.clone();
        for (i, part) in parts.iter().enumerate() {
            path.push(part);
            let meta = fs::symlink_metadata(&path)?;
            if is_link(&meta) {
                return Err(MemoryError::Forbidden(format!(
                    "links and reparse points are not allowed in capture paths: {relative_path}"
                )));
            }
            let last = i + 1 == parts.len();
            if (last && !meta.is_file()) || (!last && !meta.is_dir()) {
                return Err(bad(format!(
                    "unexpected file type in capture path: {relative_path}"
                )));
            }
        }
        if fs::canonicalize(&path)? != path {
            return Err(MemoryError::Forbidden(
                "capture path resolves outside its expected location".into(),
            ));
        }
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Open the reparse point itself if the final component was replaced.
            options.custom_flags(0x0020_0000);
        }
        let mut file: File = options.open(&path)?;
        let meta = file.metadata()?;
        if is_link(&meta) || !meta.is_file() {
            return Err(MemoryError::Forbidden(
                "capture source is not a regular file".into(),
            ));
        }
        if meta.len() > max_bytes as u64 {
            return Err(bad("capture source exceeds input size limit"));
        }
        let mut bytes = Vec::new();
        let limit = (max_bytes as u64).saturating_add(1);
        (&mut file).take(limit).read_to_end(&mut bytes)?;
        if bytes.len() > max_bytes {
            return Err(bad("capture source exceeds input size limit"));
        }
        Ok(HostSnapshot {
            identity: path.to_string_lossy().into_owned(),
            bytes,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct CaptureOptions {
    /// If set, DSH or Codex session metadata must report this exact cwd.
    pub expected_cwd: Option<String>,
    /// DSH subagent and child sessions are skipped by default, as in the existing collector.
    /// When enabled, child sessions wait for an end-seed marker and omit inherited history.
    pub include_related_sessions: bool,
}

/// Explicit evidence from an authorized host collector, not inferred from body text.
/// The exact original record digest and envelope slice are checked before any ingest.
#[derive(Debug, Clone)]
pub struct MachineEnvelopeEvidence {
    pub line: usize,
    pub record_sha256: String,
    pub envelope: String,
    pub evidence_ref: String,
}

/// Exact byte hash for the bounded pushed snapshot (including compressed bytes).
pub fn snapshot_sha256(bytes: &[u8]) -> String {
    capture_hash::sha256(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Uploaded bounded snapshot; no file reads or path resolution.
#[derive(Debug, Clone)]
pub struct PushedSnapshot {
    pub identity: String,
    pub bytes: Vec<u8>,
}
impl HostCaptureSource for PushedSnapshot {
    fn read_snapshot(&self, _relative_path: &str, max_bytes: usize) -> Result<HostSnapshot> {
        if self.bytes.len() > max_bytes {
            return Err(bad("capture source exceeds input size limit"));
        }
        Ok(HostSnapshot { identity: self.identity.clone(), bytes: self.bytes.clone() })
    }
}

#[derive(Debug, Clone)]
pub struct CaptureRequest {
    pub relative_path: String,
    pub config: HostCaptureConfig,
    pub options: CaptureOptions,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureReport {
    /// Existing lane4 cursor. For native DSH v4 this refers to the normalized JSONL stream.
    pub scan: Option<HostScanOutcome>,
    pub skipped_reason: Option<String>,
    pub compressed: bool,
    pub source_bytes: usize,
    pub decoded_bytes: usize,
    pub zstd_frames: usize,
    pub complete_compressed_offset: Option<usize>,
    pub incomplete_compressed_bytes: usize,
    pub incomplete_line_bytes: usize,
    pub inherited_events_filtered: usize,
    pub complete_native_line_count:usize,
    pub inspected_records:Vec<crate::lane4_host_capture::NativeContinuationRecord>,
    pub legacy_raw_exclusion_candidates:Vec<crate::lane4_host_capture::NativeContinuationRecord>,
}

#[derive(Debug)]
pub struct IsolatedHostCaptureAdapter<S = IsolatedFsSource> {
    source: S,
    limits: DecodeLimits,
    lock: Mutex<()>,
}

impl IsolatedHostCaptureAdapter<IsolatedFsSource> {
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        Ok(Self::with_source(IsolatedFsSource::new(root)?))
    }
}

impl<S: HostCaptureSource> IsolatedHostCaptureAdapter<S> {
    pub fn with_source(source: S) -> Self {
        Self {
            source,
            limits: DecodeLimits::default(),
            lock: Mutex::new(()),
        }
    }

    pub fn with_limits(mut self, limits: DecodeLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Capture one explicitly named session. Callers sharing a store across adapters must
    /// serialize those calls themselves.
    pub fn capture(
        &self,
        store: &mut MemoryStore,
        request: &CaptureRequest,
        now_ms: i64,
    ) -> Result<CaptureReport> {
        self.capture_inner(Some(store), request, now_ms, None)
    }

    /// Strict host-service path. Original decoded line coordinates are retained
    /// and each machine envelope needs an explicit exact-record attestation.
    pub fn capture_verified(
        &self,
        store: &mut MemoryStore,
        request: &CaptureRequest,
        now_ms: i64,
        evidence: &[MachineEnvelopeEvidence],
    ) -> Result<CaptureReport> {
        self.capture_inner(Some(store), request, now_ms, Some(evidence))
    }

    /// Offline verifier: uses precisely the same strict decode, metadata,
    /// origin and normalization path, but never opens or writes a MemoryStore.
    pub fn inspect_verified(&self,request:&CaptureRequest,evidence:&[MachineEnvelopeEvidence])->Result<CaptureReport>{
        self.capture_inner(None,request,0,Some(evidence))
    }

    fn capture_inner(
        &self,
        mut store: Option<&mut MemoryStore>,
        request: &CaptureRequest,
        now_ms: i64,
        evidence: Option<&[MachineEnvelopeEvidence]>,
    ) -> Result<CaptureReport> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| MemoryError::Conflict("capture adapter lock poisoned".into()))?;
        let cfg = &request.config;
        for (name, value) in [
            ("member", &cfg.member),
            ("workspace", &cfg.workspace),
            ("session_id", &cfg.session_id),
        ] {
            if value.trim().is_empty() {
                return Err(bad(format!("{name} must not be empty")));
            }
        }
        relative_parts(&request.relative_path)?;
        let compressed = encoding(cfg.host, &request.relative_path)?;
        let snapshot = self
            .source
            .read_snapshot(&request.relative_path, self.limits.max_input_bytes)?;
        if snapshot.bytes.len() > self.limits.max_input_bytes {
            return Err(bad("capture source exceeds input size limit"));
        }
        let source_bytes = snapshot.bytes.len();
        let mut report = CaptureReport {
            scan: None,
            skipped_reason: None,
            compressed,
            source_bytes,
            decoded_bytes: 0,
            zstd_frames: 0,
            complete_compressed_offset: None,
            incomplete_compressed_bytes: 0,
            incomplete_line_bytes: 0,
            inherited_events_filtered: 0,
            complete_native_line_count:0,
            inspected_records:Vec::new(),
            legacy_raw_exclusion_candidates:Vec::new(),
        };
        let decoded = if compressed {
            let d = decode_zstd_frames(&snapshot.bytes, &self.limits)?;
            report.zstd_frames = d.frame_count;
            report.complete_compressed_offset = Some(d.complete_input_offset);
            report.incomplete_compressed_bytes = d.trailing_bytes;
            d.data
        } else {
            if snapshot.bytes.len() > self.limits.max_output_bytes {
                return Err(bad("plain capture source exceeds decoded size limit"));
            }
            snapshot.bytes
        };
        report.decoded_bytes = decoded.len();
        report.complete_native_line_count=decoded.iter().filter(|b|**b==b'\n').count();
        let complete_len = decoded
            .iter()
            .rposition(|b| *b == b'\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        report.incomplete_line_bytes = decoded.len() - complete_len;
        let text = std::str::from_utf8(&decoded[..complete_len])
            .map_err(|e| bad(format!("host session is not valid utf-8: {e}")))?;

        let mut events: Vec<(usize, Option<JsonValue>)> = Vec::new();
        let mut coords = BTreeMap::<i64, VerifiedHostLine>::new();
        let mut evidence_map = BTreeMap::new();
        if let Some(items) = evidence {
            for item in items {
                if item.line == 0 || item.evidence_ref.trim().is_empty() || item.evidence_ref.len() > 256
                    || item.record_sha256.len() != 64 || !item.record_sha256.bytes().all(|b| b.is_ascii_hexdigit())
                    || item.envelope.trim().is_empty() || item.envelope.len() > 16 * 1024
                    || evidence_map.insert(item.line,item).is_some() {
                    return Err(bad("invalid/duplicate machine envelope evidence"));
                }
            }
        }
        let mut decoded_offset = 0usize;
        for (idx, original_line) in text.split_inclusive('\n').enumerate() {
            let record = original_line.strip_suffix('\n').unwrap_or(original_line);
            let start = decoded_offset;
            decoded_offset += original_line.len();
            let digest = capture_hash::sha256_hex(record);
            if evidence.is_some() {
                coords.insert((idx+1) as i64, VerifiedHostLine {
                    original_line:(idx+1) as i64, decoded_start:start as i64,
                    decoded_end:decoded_offset as i64, record_sha256:digest.clone(), identity_kind:"native".into(), machine:None, legacy_raw_exclusion:None,
                });
            }
            let line = original_line.trim();
            if line.is_empty() {
                if evidence_map.contains_key(&(idx+1)) { return Err(bad("machine evidence refers to empty record")); }
                events.push((idx + 1, None));
            } else {
                check_json_depth(line)
                    .map_err(|e| bad(format!("host JSONL line {}: {e}", idx + 1)))?;
                let v = parse_json(line)
                    .map_err(|e| bad(format!("malformed host JSONL at line {}: {e}", idx + 1)))?;
                if v.as_object().is_none() {
                    return Err(bad(format!("host JSONL line {} is not an object", idx + 1)));
                }
                if evidence.is_some() && cfg.host==HostKind::Codex
                    && strict_native_integer(v.get("ordinal")).map_err(bad)?.is_none() {
                    if let Some(c)=coords.get_mut(&((idx+1) as i64)) {
                        c.identity_kind="decoded_byte_offset_fallback".into();
                    }
                }
                if let Some(item) = evidence_map.remove(&(idx+1)) {
                    if !digest.eq_ignore_ascii_case(&item.record_sha256) {
                        return Err(MemoryError::Conflict("machine evidence record digest mismatch".into()));
                    }
                    let machine = verify_machine_record(cfg.host, &v, item, start as i64)?;
                    coords.get_mut(&((idx+1) as i64)).unwrap().machine = Some(machine);
                }
                events.push((idx + 1, Some(v)));
            }
        }
        if !evidence_map.is_empty() {
            return Err(bad("machine evidence refers to absent or incomplete line"));
        }
        let first = events.iter().find_map(|(_, v)| v.as_ref());
        if first.is_none() && complete_len == 0 {
            // A genuinely empty file may be a truncation of a previously captured file.
            // Only defer when bytes exist but no complete line is available yet.
            if source_bytes != 0 {
                report.skipped_reason = Some("pending_first_line".into());
                return Ok(report);
            }
        }

        let native_dsh = cfg.host == HostKind::DeepSeekHarness
            && first
                .map(|v| v.get_str("type") == Some("session"))
                .unwrap_or(false);
        if cfg.host == HostKind::DeepSeekHarness && compressed && first.is_some() && !native_dsh {
            return Err(bad(
                "compressed DSH session must begin with a session header",
            ));
        }

        if native_dsh {
            let meta = first.unwrap();
            if meta.get_str("id") != Some(cfg.session_id.as_str()) {
                return Err(MemoryError::Conflict(
                    "DSH session header id does not match capture configuration".into(),
                ));
            }
            if meta.get_i64("version") != Some(4) {
                return Err(bad("unsupported DSH session version; expected 4"));
            }
            check_cwd(meta, &request.options)?;
            let related =
                meta.get_str("origin") == Some("subagent") || truthy(meta.get("parentSession"));
            if related && !request.options.include_related_sessions {
                report.skipped_reason = Some("dsh_related_session".into());
                return Ok(report);
            }
            let cwd = meta.get_str("cwd").unwrap_or("").to_lowercase();
            if ["schoolforbots", "maintenance", "维护区"]
                .iter()
                .any(|p| cwd.contains(p))
            {
                report.skipped_reason = Some("dsh_excluded_workspace".into());
                return Ok(report);
            }
        }

        if cfg.host == HostKind::Codex {
            for (_, event) in &events {
                if let Some(v) = event {
                    if v.get_str("type") == Some("session_meta") {
                        let meta = v
                            .get("payload")
                            .ok_or_else(|| bad("Codex session_meta has no payload"))?;
                        if meta.get_str("id") != Some(cfg.session_id.as_str()) {
                            return Err(MemoryError::Conflict(
                                "Codex session_meta id does not match capture configuration".into(),
                            ));
                        }
                        check_cwd(meta, &request.options)?;
                    }
                }
            }
        }
        if request.options.expected_cwd.is_some() && !native_dsh {
            let found = cfg.host == HostKind::Codex
                && events.iter().any(|(_, v)| {
                    v.as_ref()
                        .map(|e| e.get_str("type") == Some("session_meta"))
                        .unwrap_or(false)
                });
            if !found && first.is_some() {
                return Err(bad(
                    "expected cwd cannot be verified: session metadata missing",
                ));
            }
        }

        if evidence.is_some() {
            validate_strict_records(cfg, &events, &coords, native_dsh)?;
            // A previously evidenced machine record that is still present must
            // carry the exact same attestation on all retries (even on prefix).
            if let Some(store)=store.as_deref_mut(){
            init_lane4_capture_tables(store)?;
            let mut stmt = store.transcript().prepare(
                "SELECT c.record_sha256, c.evidence_ref FROM lane4_capture_source_coordinates c
                 JOIN formal_capture_sources f ON f.transcript_internal_id=c.transcript_internal_id
                 WHERE f.host=?1 AND f.member=?2 AND f.workspace=?3 AND f.session_id=?4
                 AND c.evidence_ref IS NOT NULL AND c.identity_kind<>'legacy_raw_exclusion'")?;
            let rows = stmt.query_map(rusqlite::params![cfg.host.as_str(),cfg.member,cfg.workspace,cfg.session_id],
                |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?;
            for row in rows {
                let (hash, evref) = row?;
                for coord in coords.values().filter(|c| c.record_sha256 == hash) {
                    if coord.machine.as_ref().map(|m| m.evidence_ref.as_str()) != Some(evref.as_str()) {
                        return Err(MemoryError::Conflict("prior machine evidence omitted or changed".into()));
                    }
                }
            }
            }
        }

        let mut replacements = Vec::new();
        let capture_bytes = if native_dsh {
            let meta = first.unwrap();
            let child = truthy(meta.get("parentSession"));
            let mut seed_seen = false;
            let mut cut: Option<i64> = None;
            for (_, event) in &events {
                if let Some(v) = event {
                    if v.get_str("type") == Some("session/end-seed") {
                        seed_seen = true;
                        let inherited = v
                            .get("data")
                            .and_then(|d| d.get("inherited"))
                            .and_then(JsonValue::as_bool)
                            == Some(true)
                            || v.get("inherited").and_then(JsonValue::as_bool) == Some(true);
                        if inherited {
                            let seq = integer(v.get("seq"))
                                .ok_or_else(|| bad("DSH inherited end-seed has no integer seq"))?;
                            cut = Some(cut.map(|c| c.max(seq)).unwrap_or(seq));
                        }
                    }
                }
            }
            if child && !seed_seen {
                report.skipped_reason = Some("pending_dsh_fork_boundary".into());
                return Ok(report);
            }

            let mut normalized = Vec::new();
            let mut native_nodes=BTreeMap::<String,Vec<String>>::new();
            if evidence.is_some() {
                for (_,ev) in &events {
                    if let Some(v)=ev {
                        let d=v.get("data");
                        // Use the same accepted event identity as the normalize path.
                        if let Some(normalized)=normalize_dsh(v,0)? {
                            let id=d.and_then(|d|d.get_str("id")).filter(|s|!s.is_empty())
                                .or_else(||d.and_then(|d|d.get("message")).and_then(|m|m.get_str("id")).filter(|s|!s.is_empty()));
                            if let (Some(id),Some(normalized_id))=(id,normalized.get_str("id")) {
                                native_nodes.entry(id.into()).or_default().push(normalized_id.into());
                            }
                        }
                    }
                }
            }
            let first_line_no = events.iter().find(|(_, e)| e.is_some()).unwrap().0;
            for (line_no, event) in &events {
                let Some(v) = event else {
                    normalized.push(b'\n');
                    continue;
                };
                if *line_no != first_line_no && v.get_str("type") == Some("session") {
                    return Err(bad("DSH file contains more than one session header"));
                }
                let inherited = match cut {
                    Some(c) if v.get_str("type") != Some("session") => {
                        match integer(v.get("seq")) {
                            Some(seq) => seq <= c,
                            None => {
                                if matches!(
                                    v.get_str("type"),
                                    Some("user/message" | "assistant/message")
                                ) {
                                    return Err(bad("DSH fork message has no integer seq"));
                                }
                                true
                            }
                        }
                    }
                    _ => false,
                };
                if inherited {
                    if coords.get(&(*line_no as i64)).and_then(|c| c.machine.as_ref()).is_some() {
                        return Err(bad("machine evidence conflicts with inherited fork boundary"));
                    }
                    report.inherited_events_filtered += 1;
                    normalized.push(b'\n');
                    continue;
                }
                if let Some(so) = v.get("surfaceOp") {
                    if so.get_str("op") == Some("replace")
                        && is_number(so.get("startSeq"))
                        && is_number(so.get("endSeq"))
                    {
                        replacements.push((
                            normalized.len() + 1,
                            format!("DSH surface replacement at line {line_no}; prior messages retained"),
                        ));
                    }
                }
                let normalized_msg=normalize_dsh(v,*line_no)?;
                if normalized_msg.is_none()&&evidence.is_some(){
                    if let Some(c)=coords.get_mut(&(*line_no as i64)){
                        if c.machine.is_none(){
                            c.legacy_raw_exclusion=legacy_raw_exclusion_candidate(v,c);
                            if let Some(r)=&c.legacy_raw_exclusion{report.legacy_raw_exclusion_candidates.push(r.clone());}
                        }
                    }
                }
                if let Some(mut msg) = normalized_msg {
                    if evidence.is_some() {
                        if let JsonValue::Object(ref mut o)=msg {
                            let native_id=o.get("id").and_then(JsonValue::as_str).and_then(|id|id.strip_prefix("v4:")).ok_or_else(||bad("missing canonical native DSH UID"))?.to_string();
                            o.insert("sourceUid".into(),JsonValue::String(native_id));
                            if let Some(branch)=v.get_str("branchId").or_else(||v.get_str("branch_id")) {
                               if branch.trim().is_empty(){return Err(bad("empty native branch ID"));}
                               o.insert("branchId".into(),JsonValue::String(branch.into()));
                            }
                            if let Some(parent)=v.get_str("parentId").or_else(||v.get_str("parent_id")) {
                                let targets=native_nodes.get(parent).ok_or_else(||bad("native DSH parent not present in verified snapshot"))?;
                                if targets.len()!=1{return Err(bad("native DSH parent identity ambiguous"));}
                                o.insert("parentId".into(),JsonValue::String(targets[0].clone()));
                            }
                        }
                    }
                    write_json(&msg, &mut normalized);
                }
                normalized.push(b'\n');
            }
            // Preserve the fact that a trailing partial line exists without committing it.
            if complete_len < decoded.len() {
                normalized.push(b' ');
            }
            normalized
        } else {
            decoded
        };

        let Some(store)=store else {
            report.inspected_records=crate::lane4_host_capture::inspect_verified_lines(cfg.host,&capture_bytes,&coords)?;
            return Ok(report);
        };
        init_lane4_capture_tables(store)?;
        let previous = get_host_file_state(
            store,
            cfg.host,
            &cfg.member,
            &cfg.workspace,
            &cfg.session_id,
        )?;
        if let Some(prev) = previous {
            if prev.file_path.starts_with("capture-adapter:")
                && prev.file_path != format!("capture-adapter:{}", snapshot.identity)
            {
                return Err(MemoryError::Conflict(
                    "capture session is already associated with a different source file".into(),
                ));
            }
        }
        let identity = format!("capture-adapter:{}", snapshot.identity);
        report.scan = Some(if evidence.is_some() {
            scan_host_session_bytes_verified(store,Path::new(&identity),&capture_bytes,cfg,now_ms,&replacements,Some(&coords))?
        } else {
            scan_host_session_bytes(store,Path::new(&identity),&capture_bytes,cfg,now_ms,&replacements)?
        });
        Ok(report)
    }

    /// Process only the caller-provided list. Each item has an independent result.
    pub fn capture_batch(
        &self,
        store: &mut MemoryStore,
        requests: &[CaptureRequest],
        now_ms: i64,
    ) -> Vec<Result<CaptureReport>> {
        requests
            .iter()
            .map(|r| self.capture(store, r, now_ms))
            .collect()
    }
}

fn encoding(host: HostKind, path: &str) -> Result<bool> {
    if path.ends_with(".jsonl") {
        return Ok(false);
    }
    if (path.ends_with(".jsonl.zstd") || path.ends_with(".jsonl.zst"))
        && matches!(host, HostKind::DeepSeekHarness | HostKind::Codex)
    {
        return Ok(true);
    }
    Err(bad(format!(
        "unsupported capture file extension for {}: {path}",
        host.as_str()
    )))
}

fn truthy(v: Option<&JsonValue>) -> bool {
    match v {
        None | Some(JsonValue::Null) | Some(JsonValue::Bool(false)) => false,
        Some(JsonValue::String(s)) => !s.is_empty(),
        Some(JsonValue::Number(n, _)) => *n != 0.0 && !n.is_nan(),
        _ => true,
    }
}

fn is_number(v: Option<&JsonValue>) -> bool {
    matches!(v, Some(JsonValue::Number(n, _)) if n.is_finite())
}

fn integer(v: Option<&JsonValue>) -> Option<i64> {
    match v {
        Some(JsonValue::Number(_, raw)) => raw.parse::<i64>().ok(),
        _ => None,
    }
}

fn check_cwd(meta: &JsonValue, options: &CaptureOptions) -> Result<()> {
    if let Some(expected) = &options.expected_cwd {
        if meta.get_str("cwd") != Some(expected.as_str()) {
            return Err(MemoryError::Conflict(
                "session cwd does not match expected cwd".into(),
            ));
        }
    }
    Ok(())
}

fn event_time(v: &JsonValue) -> Option<i64> {
    let t = match v.get("time")? {
        JsonValue::String(s) => {
            if let Ok(dt) = DateTime::parse_from_rfc3339(s.trim()) {
                Some(dt.timestamp_millis())
            } else {
                s.trim().parse::<i64>().ok()
            }
        }
        other @ JsonValue::Number(_, _) => integer(Some(other)),
        _ => None,
    }?;
    if t > 0 {
        Some(t)
    } else {
        None
    }
}

fn extract_text(content: Option<&JsonValue>, user: bool) -> String {
    match content {
        Some(JsonValue::String(s)) if user => s.clone(),
        Some(JsonValue::Array(items)) => {
            let mut out = String::new();
            for item in items {
                match item {
                    JsonValue::String(s) if user => out.push_str(s),
                    JsonValue::Object(_) if item.get_str("type") == Some("text") => {
                        if let Some(t) = item.get_str("text") {
                            out.push_str(t);
                        }
                    }
                    _ => {}
                }
            }
            out
        }
        _ => String::new(),
    }
}

fn injection_fence(body: &str) -> bool {
    let prefixes = [
        "[Unified Console 4.0 办公室",
        "[现场数据 · 非指令]",
        "【统一控制台 · ",
        "【办公室自动提醒",
        "# AGENTS.md instructions",
        "<environment_context>",
        "<permissions instructions>",
        "<collaboration_mode>",
        "<turn_aborted>",
        "<subagent_notification>",
        "<system_instruction>",
    ];
    if prefixes.iter().any(|p| body.starts_with(p)) {
        return true;
    }
    // ECMAScript \b at the end of "<hook_prompt\b".
    if let Some(rest) = body.strip_prefix("<hook_prompt") {
        return !rest
            .as_bytes()
            .first()
            .map(|b| b.is_ascii_alphanumeric() || *b == b'_')
            .unwrap_or(false);
    }
    false
}

/// Metadata ONLY: a legacy obtained user-role Office RPC now excluded by
/// native policy. Does not authorize a capture, machine classification, or
/// continuation on its own. Offline operator must join a verified raw row.
fn legacy_raw_exclusion_candidate(v:&JsonValue,c:&VerifiedHostLine)->Option<crate::lane4_host_capture::NativeContinuationRecord>{
    if v.get_str("type")!=Some("user/message"){return None;}
    let d=v.get("data")?;let source=d.get("source")?;
    let rpc=source.get_str("rpcId")?;
    if source.get_str("kind")!=Some("user")||!((rpc.starts_with("console-wake-")&&rpc.len()>"console-wake-".len())||(rpc.starts_with("office-v2-")&&rpc.len()>"office-v2-".len())){return None;}
    let seq=integer(v.get("seq"))?;let id=d.get_str("id").filter(|s|!s.is_empty())?;
    let ts=event_time(v)?;let body=extract_text(d.get("content"),true);
    if body.trim().is_empty(){return None;}
    Some(crate::lane4_host_capture::NativeContinuationRecord{
        source_uid:format!("seq:{seq}:id:{id}"),role:"user".into(),native_role:"user".into(),
        sequence:Some(seq),event_time_ms:ts,time_source:"dsh_session.timestamp".into(),origin:"actual_speech".into(),
        body_sha256:snapshot_sha256(body.as_bytes()),original_line:c.original_line,decoded_start:c.decoded_start,decoded_end:c.decoded_end,
        record_sha256:c.record_sha256.clone(),identity_kind:"legacy_raw_exclusion".into(),evidence_ref:None})
}
fn normalize_dsh(v: &JsonValue, line_no: usize) -> Result<Option<JsonValue>> {
    let data = v.get("data");
    let (role, body) = match v.get_str("type") {
        Some("user/message") => {
            let Some(data) = data else { return Ok(None) };
            let Some(source) = data.get("source") else {
                return Ok(None);
            };
            if source.get_str("kind") != Some("user") {
                return Ok(None);
            }
            if source
                .get_str("rpcId")
                .map(|s| s.starts_with("console-")||s.starts_with("office-v2-"))
                .unwrap_or(false)
            {
                return Ok(None);
            }
            let body = extract_text(data.get("content"), true);
            if injection_fence(&body) {
                return Ok(None);
            }
            ("user", body)
        }
        Some("assistant/message") => {
            let Some(message) = data.and_then(|d| d.get("message")) else {
                return Ok(None);
            };
            if message.get_str("role") != Some("assistant") {
                return Ok(None);
            }
            let stop = message
                .get("source")
                .and_then(|s| s.get("replayState"))
                .and_then(|s| s.get("response"))
                .and_then(|s| s.get_str("stopReason"));
            if stop != Some("stop") {
                return Ok(None);
            }
            ("assistant", extract_text(message.get("content"), false))
        }
        _ => return Ok(None),
    };
    if body.trim().is_empty() {
        return Ok(None);
    }
    let seq = integer(v.get("seq"))
        .ok_or_else(|| bad(format!("DSH message at line {line_no} has no integer seq")))?;
    let data = data.unwrap();
    let id = data
        .get_str("id")
        .filter(|s| !s.is_empty())
        .or_else(|| data.get("message").and_then(|m| m.get_str("id")))
        .unwrap_or("");
    let mut obj = std::collections::BTreeMap::new();
    let s = |x: &str| JsonValue::String(x.to_string());
    let n = |x: i64| JsonValue::Number(x as f64, x.to_string());
    obj.insert("type".into(), s("message"));
    obj.insert(
        "id".into(),
        JsonValue::String(format!("v4:seq:{seq}:id:{id}")),
    );
    obj.insert("role".into(), s(role));
    obj.insert("content".into(), JsonValue::String(body));
    obj.insert("seq".into(), n(seq));
    if let Some(t) = event_time(v) {
        obj.insert("tsMs".into(), n(t));
    }
    Ok(Some(JsonValue::Object(obj)))
}

fn quote(s: &str, out: &mut Vec<u8>) {
    out.push(b'"');
    for c in s.chars() {
        match c {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            c if (c as u32) < 0x20 => {
                out.extend_from_slice(format!("\\u{:04x}", c as u32).as_bytes());
            }
            c => {
                let mut b = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
            }
        }
    }
    out.push(b'"');
}

fn write_json(v: &JsonValue, out: &mut Vec<u8>) {
    match v {
        JsonValue::Null => out.extend_from_slice(b"null"),
        JsonValue::Bool(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
        JsonValue::Number(_, raw) => out.extend_from_slice(raw.as_bytes()),
        JsonValue::String(s) => quote(s, out),
        JsonValue::Array(a) => {
            out.push(b'[');
            for (i, v) in a.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_json(v, out);
            }
            out.push(b']');
        }
        JsonValue::Object(o) => {
            out.push(b'{');
            for (i, (k, v)) in o.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                quote(k, out);
                out.push(b':');
                write_json(v, out);
            }
            out.push(b'}');
        }
    }
}

fn check_json_depth(line: &str) -> std::result::Result<(), String> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for b in line.bytes() {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else {
            match b {
                b'"' => in_string = true,
                b'[' | b'{' => {
                    depth += 1;
                    if depth > 128 {
                        return Err("JSON nesting exceeds 128 levels".into());
                    }
                }
                b']' | b'}' => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
    }
    Ok(())
}

fn validate_strict_records(cfg: &HostCaptureConfig, events: &[(usize, Option<JsonValue>)], coords:&BTreeMap<i64,VerifiedHostLine>, native_dsh: bool) -> Result<()> {
    let mut codex_meta = 0usize;
    let mut uids = BTreeSet::new();
    for (line, v) in events {
        let Some(v) = v else { continue };
        let typ = v.get_str("type").unwrap_or("");
        match cfg.host {
            HostKind::Codex => {
                if typ == "session_meta" { codex_meta += 1; }
                if typ == "response_item" {
                    if let Some(p) = v.get("payload") {
                        if p.get_str("type") == Some("message") &&
                            matches!(p.get_str("role"),Some("user"|"assistant")) {
                            let id=p.get_str("id").unwrap_or("");
                            let coord=coords.get(&(*line as i64)).ok_or_else(||bad("missing Codex coordinate"))?;
                            let ord=strict_native_integer(v.get("ordinal")).map_err(bad)?.unwrap_or(coord.decoded_start);
                            if !uids.insert(format!("{ord}:{id}")) { return Err(bad("duplicate Codex message identity")); }
                        }
                    }
                }
            }
            HostKind::Antigravity => {
                if let Some(session) = v.get_str("session_id") {
                    if session != cfg.session_id { return Err(bad("Antigravity session mismatch")); }
                }
                if matches!(typ,"USER_INPUT"|"PLANNER_RESPONSE"|"SYSTEM_MESSAGE") {
                    let step=strict_native_integer(v.get("step_index")).map_err(bad)?.ok_or_else(|| bad("Antigravity dialogue requires native step_index"))?;
                    if !uids.insert(format!("{step}")) { return Err(bad("duplicate Antigravity step")); }
                }
            }
            HostKind::DeepSeekHarness => {
                if matches!(typ,"user/message"|"assistant/message") {
                    let seq=integer(v.get("seq")).ok_or_else(|| bad("DSH dialogue requires native seq"))?;
                    if !uids.insert(format!("{seq}")) { return Err(bad("duplicate DSH sequence")); }
                }
                if typ=="message" { return Err(bad("strict DSH requires native v4 event frames, not normalized test records")); }
            }
        }
    }
    if events.iter().any(|(_,v)| v.is_some()) {
        if cfg.host==HostKind::Codex && codex_meta!=1 { return Err(bad("strict Codex requires exactly one native session_meta")); }
        if cfg.host==HostKind::DeepSeekHarness && !native_dsh { return Err(bad("strict DSH requires native session header")); }
    }
    Ok(())
}

fn native_time(v: &JsonValue, name: &str) -> Result<i64> {
    v.get_str(name).and_then(|s| DateTime::parse_from_rfc3339(s).ok().map(|d| d.timestamp_millis()))
        .or_else(|| integer(v.get(name))).filter(|t|*t>0)
        .ok_or_else(|| bad("machine evidence requires exact native event timestamp"))
}
fn body_from_host_content(content: Option<&JsonValue>) -> String {
    match content {
        Some(JsonValue::String(s))=>s.clone(),
        Some(JsonValue::Array(items))=>items.iter().filter_map(|v| {
            let kind=v.get_str("type").unwrap_or("");
            if matches!(kind,"text"|"input_text"|"output_text") {v.get_str("text")} else {None}
        }).collect::<Vec<_>>().join(""),
        _=>String::new()
    }
}
fn verify_machine_record(host: HostKind, v: &JsonValue, item: &MachineEnvelopeEvidence, decoded_start:i64) -> Result<VerifiedMachineEnvelope> {
    let bad_shape=|| bad("machine evidence is not attached to an allowed native envelope record");
    let (uid,seq,ts,time_source,body,full_record_required,native_role)=match host {
        HostKind::Codex=>{
            if v.get_str("type")!=Some("response_item") {return Err(bad_shape());}
            let p=v.get("payload").ok_or_else(bad_shape)?;
            if p.get_str("type")!=Some("message") || p.get_str("role")!=Some("user") {return Err(bad_shape());}
            let ord=strict_native_integer(v.get("ordinal")).map_err(bad)?.unwrap_or(decoded_start);
            let id=p.get_str("id").unwrap_or("");
            (format!("ord:{ord}:id:{id}"),ord,native_time(v,"timestamp")?,"codex_rollout.timestamp",body_from_host_content(p.get("content")),true,"user")
        }
        HostKind::Antigravity=>{
            if v.get_str("type")!=Some("SYSTEM_MESSAGE") || !matches!(v.get_str("source"),Some("SYSTEM"|"SYSTEM_SDK")) {return Err(bad_shape());}
            let step=strict_native_integer(v.get("step_index")).map_err(bad)?.ok_or_else(bad_shape)?;
            (format!("step:{step}"),step,native_time(v,"created_at")?,"agy_transcript.created_at",v.get_str("content").unwrap_or("").into(),false,"system")
        }
        HostKind::DeepSeekHarness=>{
            if v.get_str("type")!=Some("user/message") {return Err(bad_shape());}
            let d=v.get("data").ok_or_else(bad_shape)?;
            let source=d.get("source").ok_or_else(bad_shape)?;
            let rpc=source.get_str("rpcId").unwrap_or("");
            if !matches!(source.get_str("kind"),Some("user"|"system")) {return Err(bad_shape());}
            let seq=integer(v.get("seq")).ok_or_else(bad_shape)?;
            let id=d.get_str("id").unwrap_or("");
            if let Some(delivery)=rpc.strip_prefix("office-v2-"){
                let Some(refs)=item.evidence_ref.strip_prefix("dsh-office-v2:") else{return Err(bad_shape())};
                let pieces:Vec<_>=refs.split(':').collect();
                let hex=|s:&str|s.len()==64&&s.bytes().all(|b|b.is_ascii_digit()||(b'a'..=b'f').contains(&b));
                if delivery.is_empty()||id.is_empty()||pieces.len()!=3||!pieces.iter().all(|s|hex(s))
                    ||pieces[0]!=snapshot_sha256(delivery.as_bytes())||pieces[2]!=snapshot_sha256(id.as_bytes()){
                    return Err(bad_shape());
                }
            }else if !rpc.starts_with("console-"){return Err(bad_shape());}
            (format!("seq:{seq}:id:{id}"),seq,event_time(v).ok_or_else(bad_shape)?,"dsh_session.timestamp",extract_text(d.get("content"),true),true,source.get_str("kind").unwrap_or("system"))
        }
    };
    if full_record_required && body != item.envelope { return Err(MemoryError::Conflict("machine envelope must exactly match native message body".into())); }
    if !full_record_required {
        // AGY SDK system payload may contain unrelated system text; accept ONLY the
        // caller-attested exact, unique envelope bounded by newline or record ends.
        let mut hits=body.match_indices(&item.envelope);
        let Some((at,_))=hits.next() else { return Err(bad("machine envelope not found in native record")); };
        if hits.next().is_some() || (at>0 && !body[..at].ends_with('\n'))
            || (at+item.envelope.len()<body.len() && !body[at+item.envelope.len()..].starts_with('\n')
                && !body[at+item.envelope.len()..].starts_with("\r\n")) {
            return Err(bad("machine envelope is not an unambiguous record slice"));
        }
    }
    Ok(VerifiedMachineEnvelope{source_uid:uid,sequence:seq,event_time_ms:ts,time_source:time_source.into(),body:item.envelope.clone(),evidence_ref:item.evidence_ref.clone(),native_role:native_role.into()})
}

/// Local operator's verified migration continuation proof. This function is
/// deliberately not exposed as a normal MCP tool or HTTP route. Only a local
/// migration runner with an A-derived source manifest may call it on a new copy.
#[derive(Debug,Clone)]
pub struct ContinuationRowProof {
    pub transcript_internal_id:i64,
    pub source_uid:String,pub source_version:String,pub source_offset:i64,
    pub role:String,pub native_role:String,pub sequence:i64,pub event_time_ms:i64,
    pub stored_time_source:String,pub native_time_source:String,pub origin:String,
    pub body_sha256:String,pub record_sha256:String,
    pub original_line:i64,pub decoded_start:i64,pub decoded_end:i64,pub identity_kind:String,
    pub machine_evidence_ref:Option<String>,
}
#[derive(Debug,Clone)]
pub struct VerifiedContinuationProof {
    pub config:HostCaptureConfig,
    pub source_id:String,pub encoding:String,pub expected_cwd:Option<String>,
    pub first_snapshot_sha256:String,pub first_evidence_sha256:String,
    pub manifest_ref:String,pub host_cursor_evidence:String,
    pub expected_committed_offset:Option<i64>,pub expected_pending_offset:Option<i64>,
    pub rows:Vec<ContinuationRowProof>,
}

pub fn install_verified_continuation(store:&MemoryStore,proof:&VerifiedContinuationProof)->Result<()> {
    use rusqlite::{params,OptionalExtension};
    let c=&proof.config;
    let canonical=crate::recall_service_scope::canonical_fixed_workspace(store,&c.member,&c.workspace)?;
    if canonical!=c.workspace {return Err(MemoryError::Conflict("continuation manifest must bind canonical registered workspace identity".into()));}
    let _scope=crate::recall_service_scope::enter(store,&c.member,&c.workspace)?;
    let valid_hash=|s:&str|s.len()==64 && s.bytes().all(|x|x.is_ascii_hexdigit()&&!x.is_ascii_uppercase());
    if !valid_hash(&proof.first_snapshot_sha256)||!valid_hash(&proof.first_evidence_sha256)
        || proof.manifest_ref.trim().is_empty()||proof.manifest_ref.len()>1024
        || proof.host_cursor_evidence.trim().is_empty()||proof.host_cursor_evidence.len()>4096
        || proof.rows.is_empty()||proof.rows.len()>100_000
        || proof.source_id.is_empty()||c.session_id.is_empty()
        || !matches!(proof.encoding.as_str(),"jsonl"|"zstd")||c.fail_after_n_ingests.is_some() {
        return Err(bad("invalid verified continuation manifest"));
    }
    init_lane4_capture_tables(store)?;
    if get_host_file_state(store,c.host,&c.member,&c.workspace,&c.session_id)?.is_some() {
        return Err(MemoryError::Conflict("continuation registration must precede first host checkpoint".into()));
    }
    let cursor=store.capture_cursor(c.host.as_str(),&c.member,&c.workspace,&c.session_id)?;
    if cursor.committed_offset!=proof.expected_committed_offset || cursor.pending_offset!=proof.expected_pending_offset
        || cursor.pending_offset>cursor.committed_offset {
        return Err(MemoryError::Conflict("continuation formal cursor mismatch or unsettled pending capture".into()));
    }
    let active:i64=store.transcript().query_row(
        "SELECT COUNT(*) FROM formal_capture_sources WHERE host=?1 AND member=?2 AND workspace=?3 AND session_id=?4 AND source_status='active'",
        params![c.host.as_str(),c.member,c.workspace,c.session_id],|r|r.get(0))?;
    if active != proof.rows.len() as i64 {return Err(MemoryError::Conflict("continuation proof must cover every active mapped source exactly".into()));}
    let mut seen=BTreeSet::new();let mut seen_uid=BTreeSet::new();let mut seen_offset=BTreeSet::new();let mut seen_line=BTreeSet::new();
    for row in &proof.rows {
        if !seen.insert(row.transcript_internal_id)||!seen_uid.insert(&row.source_uid)
            || !seen_offset.insert(row.source_offset)||!seen_line.insert(row.original_line)
            || row.source_offset<0||row.original_line<=0||row.decoded_start<0||row.decoded_end<=row.decoded_start
            || !valid_hash(&row.body_sha256)||!valid_hash(&row.record_sha256)||row.native_time_source.trim().is_empty()
            || !matches!(row.identity_kind.as_str(),"native"|"decoded_byte_offset_fallback"|"legacy_raw_exclusion")
            || (row.role=="machine" && row.machine_evidence_ref.as_ref().is_none_or(|x|x.trim().is_empty())) {
            return Err(bad("invalid or duplicate continuation row proof"));
        }
        let expected:bool=store.transcript().query_row(
          "SELECT EXISTS(SELECT 1 FROM formal_capture_sources f JOIN transcript_entries t ON t.internal_id=f.transcript_internal_id
           WHERE f.transcript_internal_id=?1 AND f.host=?2 AND f.member=?3 AND f.workspace=?4 AND f.session_id=?5
             AND f.source_uid=?6 AND f.source_version=?7 AND f.source_offset=?8 AND f.role=?9 AND f.sequence=?10
             AND f.event_time_ms=?11 AND f.time_source=?12 AND t.origin_classification=?13
             AND f.source_status='active' AND t.forgotten=0)",
          params![row.transcript_internal_id,c.host.as_str(),c.member,c.workspace,c.session_id,row.source_uid,row.source_version,row.source_offset,
            row.role,row.sequence,row.event_time_ms,row.stored_time_source,row.origin],|r|r.get(0))?;
        let tx=store.get_transcript(row.transcript_internal_id)?.ok_or_else(||MemoryError::Conflict("continuation target missing".into()))?;
        if !expected || tx.body.as_deref().map(|b|snapshot_sha256(b.as_bytes())).as_deref()!=Some(row.body_sha256.as_str()) {
            return Err(MemoryError::Conflict("continuation row metadata/body hash does not match migrated target".into()));
        }
        if row.identity_kind=="legacy_raw_exclusion"{
            let raw:bool=store.transcript().query_row("SELECT EXISTS(SELECT 1 FROM transcript_entries WHERE internal_id=?1 AND capture_mode='raw' AND forgotten=0)",[row.transcript_internal_id],|r|r.get(0))?;
            let ledger:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_tx_origin_ledger WHERE transcript_internal_id=?1 AND state='verified' AND raw_only=1 AND original_role='user' AND origin='actual_speech' AND source_uid=?2 AND body_sha256=?3 AND source_offset=?4)",params![row.transcript_internal_id,row.source_uid,row.body_sha256,row.source_offset],|r|r.get(0))?;
            if c.host!=HostKind::DeepSeekHarness||row.role!="user"||row.native_role!="user"||row.origin!="actual_speech"||!raw||!ledger
                ||row.machine_evidence_ref.as_ref().is_none_or(|s|s.trim().is_empty()||s.len()>256){
                return Err(MemoryError::Conflict("legacy raw exclusion lacks exact migrated raw provenance".into()));
            }
        }
        let origin:bool=store.core().query_row(
            "SELECT COUNT(*)=1 AND MIN(classification)=?1 FROM utterance_origin WHERE transcript_internal_id=?2",
            params![row.origin,row.transcript_internal_id],|r|r.get(0))?;
        if !origin {return Err(MemoryError::Conflict("continuation origin evidence unavailable".into()));}
    }
    let tx=store.transcript().unchecked_transaction()?;
    let old:Option<(String,String,String,String,Option<String>,String,String,Option<i64>,Option<i64>,i64)>=tx.query_row(
       "SELECT source_id,encoding,first_snapshot_sha256,first_evidence_sha256,expected_cwd,manifest_ref,host_cursor_evidence,
               expected_committed_offset,expected_pending_offset,consumed FROM lane4_verified_continuation_binding
        WHERE host=?1 AND member=?2 AND workspace=?3 AND session_id=?4",
       params![c.host.as_str(),c.member,c.workspace,c.session_id],
       |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?,r.get(9)?))
    ).optional()?;
    let desired=(proof.source_id.clone(),proof.encoding.clone(),proof.first_snapshot_sha256.clone(),proof.first_evidence_sha256.clone(),
        proof.expected_cwd.clone(),proof.manifest_ref.clone(),proof.host_cursor_evidence.clone(),proof.expected_committed_offset,proof.expected_pending_offset,0);
    if old.as_ref().is_some_and(|r|r!=&desired) {return Err(MemoryError::Conflict("continuation binding changed".into()));}
    if old.is_none() {
        tx.execute("INSERT INTO lane4_verified_continuation_binding(host,member,workspace,session_id,source_id,encoding,expected_cwd,
                  first_snapshot_sha256,first_evidence_sha256,manifest_ref,host_cursor_evidence,expected_committed_offset,expected_pending_offset)
                  VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
           params![c.host.as_str(),c.member,c.workspace,c.session_id,proof.source_id,proof.encoding,proof.expected_cwd,
                   proof.first_snapshot_sha256,proof.first_evidence_sha256,proof.manifest_ref,proof.host_cursor_evidence,
                   proof.expected_committed_offset,proof.expected_pending_offset])?;
    }
    for row in &proof.rows {
        tx.execute("INSERT OR IGNORE INTO lane4_capture_source_coordinates
            (transcript_internal_id,original_line,decoded_start,decoded_end,record_sha256,evidence_ref,native_role,identity_kind)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",params![row.transcript_internal_id,row.original_line,row.decoded_start,row.decoded_end,row.record_sha256,row.machine_evidence_ref,row.native_role,row.identity_kind])?;
        tx.execute("INSERT OR IGNORE INTO lane4_verified_continuation_rows(transcript_internal_id,host,member,workspace,session_id,source_uid,source_version,native_time_source)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![row.transcript_internal_id,c.host.as_str(),c.member,c.workspace,c.session_id,row.source_uid,row.source_version,row.native_time_source])?;
        let exact:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM lane4_capture_source_coordinates a JOIN lane4_verified_continuation_rows b
            ON a.transcript_internal_id=b.transcript_internal_id WHERE a.transcript_internal_id=?1 AND a.original_line=?2 AND a.decoded_start=?3 AND a.decoded_end=?4
            AND a.record_sha256=?5 AND a.evidence_ref IS ?6 AND a.native_role=?7 AND a.identity_kind=?8
            AND b.host=?9 AND b.member=?10 AND b.workspace=?11 AND b.session_id=?12 AND b.source_uid=?13 AND b.source_version=?14 AND b.native_time_source=?15)",
            params![row.transcript_internal_id,row.original_line,row.decoded_start,row.decoded_end,row.record_sha256,row.machine_evidence_ref,row.native_role,row.identity_kind,
            c.host.as_str(),c.member,c.workspace,c.session_id,row.source_uid,row.source_version,row.native_time_source],|r|r.get(0))?;
        if !exact {return Err(MemoryError::Conflict("continuation row proof changed".into()));}
    }
    tx.commit()?;
    Ok(())
}
