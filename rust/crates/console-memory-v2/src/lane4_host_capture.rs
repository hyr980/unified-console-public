//! Lane 4 formal host transcript capture adapter (MG-01).
//!
//! Parses tracked host session file formats (synthetic test files ONLY; never reads real user sessions):
//! - Codex (`rollout.jsonl`)
//! - Antigravity (`transcript_full.jsonl`)
//! - DeepSeek Harness (`session.v4.jsonl` JSONL frames with `id`/`parentId`/`branchId` DAG)
//!
//! Guarantees:
//! - Cursor advancement is NEVER treated as proof of ingestion: `capture_cursors` and
//!   `lane4_host_file_state` advance ONLY after `capture_formal_synthetic` succeeds and provenance is verified.
//! - Handles initial full read, incremental append, trailing partial lines, idempotent replay,
//!   cross-session / cross-member isolation, file truncation, in-place rewrite (new source_version superseding old),
//!   and branch switches/forks (marked `needs_review` while preserving prior branch history).
//! - All new tables are created via `CREATE TABLE IF NOT EXISTS lane4_*` so frozen `schema.rs` is untouched.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use chrono::DateTime;
use rusqlite::{params, OptionalExtension};
use sha1::{Digest, Sha1};

use console_memory_v2::{
    FormalCaptureInput, MemoryError, MemoryStore, PayloadExclusionKind, Result, SourceStatus,
    UtteranceOrigin,
};

use super::lane4_json::{parse_json, JsonValue};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKind {
    Codex,
    Antigravity,
    DeepSeekHarness,
}

impl HostKind {
    pub fn as_str(self) -> &'static str {
        match self {
            HostKind::Codex => "codex",
            HostKind::Antigravity => "antigravity",
            HostKind::DeepSeekHarness => "dsh",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileAnomalyKind {
    Truncated,
    Rewritten,
    BranchSwitched,
    PartialLineDeferred,
    MissingTimestamp,
    IngestBlocked,
}

impl FileAnomalyKind {
    pub fn as_str(self) -> &'static str {
        match self {
            FileAnomalyKind::Truncated => "truncated",
            FileAnomalyKind::Rewritten => "rewritten",
            FileAnomalyKind::BranchSwitched => "branch_switched",
            FileAnomalyKind::PartialLineDeferred => "partial_line_deferred",
            FileAnomalyKind::MissingTimestamp => "missing_timestamp",
            FileAnomalyKind::IngestBlocked => "ingest_blocked",
        }
    }
}

#[derive(Debug, Clone)]
pub struct HostCaptureConfig {
    pub host: HostKind,
    pub member: String,
    pub workspace: String,
    pub session_id: String,
    pub freeze_cutoff_ms: Option<i64>,
    /// Deterministic fault-injection hook for tests: abort after N ingests BEFORE confirming cursor.
    pub fail_after_n_ingests: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFileState {
    pub host: String,
    pub member: String,
    pub workspace: String,
    pub session_id: String,
    pub file_path: String,
    pub committed_byte_offset: i64,
    pub committed_prefix_sha1: String,
    pub committed_msg_count: i64,
    pub last_source_uid: Option<String>,
    pub last_body_sha1: Option<String>,
    pub active_branch_id: Option<String>,
    pub monotonic_cursor_offset: i64,
    pub needs_review: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureAnomaly {
    pub id: i64,
    pub host: String,
    pub member: String,
    pub workspace: String,
    pub session_id: String,
    pub kind: String,
    pub needs_review: bool,
    pub before_offset: Option<i64>,
    pub after_offset: Option<i64>,
    pub detail: String,
    pub ts_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchNodeRecord {
    pub branch_id: String,
    pub node_id: String,
    pub parent_id: Option<String>,
    pub source_uid: String,
    pub status: String,
    pub transcript_internal_id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostScanOutcome {
    pub new_ingested: usize,
    pub replayed: usize,
    pub superseded: usize,
    pub filtered_noise: usize,
    pub partial_bytes_deferred: usize,
    pub truncated: bool,
    pub rewritten: bool,
    pub branch_switched: bool,
    pub needs_review: bool,
    pub committed_byte_offset: i64,
    pub monotonic_cursor_offset: i64,
}

#[derive(Debug, Clone)]
struct ParsedMessage {
    source_uid: String,
    role: String,
    body: String,
    sequence: Option<i64>,
    event_time_ms: Option<i64>,
    time_source: String,
    origin: UtteranceOrigin,
    branch_id: Option<String>,
    node_id: Option<String>,
    parent_id: Option<String>,
}

/// Metadata derived from the original decoded snapshot, NOT normalized JSONL bytes.
/// For compressed input these offsets are decoded byte coordinates, never compressed
/// byte positions. The compressed frame checkpoint is exposed separately by the adapter.
#[derive(Debug, Clone)]
pub struct VerifiedHostLine {
    pub original_line: i64,
    pub decoded_start: i64,
    pub decoded_end: i64,
    pub record_sha256: String,
    pub identity_kind: String,
    pub machine: Option<VerifiedMachineEnvelope>,
    pub legacy_raw_exclusion:Option<NativeContinuationRecord>,
}

#[derive(Debug, Clone)]
pub struct VerifiedMachineEnvelope {
    pub source_uid: String,
    pub sequence: i64,
    pub event_time_ms: i64,
    pub time_source: String,
    pub body: String,
    pub evidence_ref: String,
    pub native_role: String,
}


/// Read-only native projection used by the offline continuation verifier.
#[derive(Debug,Clone,PartialEq,Eq)]
pub struct NativeContinuationRecord {
    pub source_uid:String,pub role:String,pub native_role:String,pub sequence:Option<i64>,
    pub event_time_ms:i64,pub time_source:String,pub origin:String,pub body_sha256:String,
    pub original_line:i64,pub decoded_start:i64,pub decoded_end:i64,pub record_sha256:String,
    pub identity_kind:String,pub evidence_ref:Option<String>,
}
pub(crate) fn inspect_verified_lines(host:HostKind,raw:&[u8],coords:&BTreeMap<i64,VerifiedHostLine>)->Result<Vec<NativeContinuationRecord>>{
    let complete=raw.iter().rposition(|b|*b==b'\n').map(|i|i+1).unwrap_or(0);
    let text=std::str::from_utf8(&raw[..complete]).map_err(|_|MemoryError::InvalidArgument("invalid verified UTF8".into()))?;
    let mut out=Vec::new();let mut uids=BTreeSet::new();
    for (idx,line) in text.lines().enumerate(){
        let n=idx as i64+1;
        let coord=coords.get(&n).ok_or_else(||MemoryError::Conflict("missing verified original coordinates".into()))?;
        let parsed=if let Some(m)=&coord.machine{
            Some(ParsedMessage{source_uid:m.source_uid.clone(),role:"machine".into(),body:m.body.clone(),
              sequence:Some(m.sequence),event_time_ms:Some(m.event_time_ms),time_source:m.time_source.clone(),
              origin:UtteranceOrigin::MachineInjection,branch_id:None,node_id:None,parent_id:None})
        }else{parse_host_line(host,line,n,Some(coord)).map_err(MemoryError::InvalidArgument)?};
        if let Some(m)=parsed{
            if !uids.insert(m.source_uid.clone()){return Err(MemoryError::Conflict("duplicate native source UID".into()));}
            let ts=m.event_time_ms.ok_or_else(||MemoryError::InvalidArgument("missing native timestamp".into()))?;
            out.push(NativeContinuationRecord{source_uid:m.source_uid,role:m.role.clone(),native_role:coord.machine.as_ref().map(|m|m.native_role.clone()).unwrap_or(m.role),
                sequence:m.sequence,event_time_ms:ts,time_source:m.time_source,origin:m.origin.as_str().into(),
                body_sha256:crate::host_capture_adapter::snapshot_sha256(m.body.as_bytes()),original_line:coord.original_line,
                decoded_start:coord.decoded_start,decoded_end:coord.decoded_end,record_sha256:coord.record_sha256.clone(),
                identity_kind:coord.identity_kind.clone(),evidence_ref:coord.machine.as_ref().map(|m|m.evidence_ref.clone())});
        }
    }
    Ok(out)
}
pub fn init_lane4_capture_tables(store: &MemoryStore) -> Result<()> {
    store.transcript().execute_batch(
        "CREATE TABLE IF NOT EXISTS lane4_host_file_state (
            host TEXT NOT NULL,
            member TEXT NOT NULL,
            workspace TEXT NOT NULL,
            session_id TEXT NOT NULL,
            file_path TEXT NOT NULL,
            committed_byte_offset INTEGER NOT NULL DEFAULT 0,
            committed_prefix_sha1 TEXT NOT NULL DEFAULT '',
            committed_msg_count INTEGER NOT NULL DEFAULT 0,
            last_source_uid TEXT,
            last_body_sha1 TEXT,
            active_branch_id TEXT,
            monotonic_cursor_offset INTEGER NOT NULL DEFAULT 0,
            needs_review INTEGER NOT NULL DEFAULT 0,
            updated_at_ms INTEGER NOT NULL,
            PRIMARY KEY (host, member, workspace, session_id)
        );
        CREATE TABLE IF NOT EXISTS lane4_capture_anomalies (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            host TEXT NOT NULL,
            member TEXT NOT NULL,
            workspace TEXT NOT NULL,
            session_id TEXT NOT NULL,
            kind TEXT NOT NULL,
            needs_review INTEGER NOT NULL DEFAULT 1,
            before_offset INTEGER,
            after_offset INTEGER,
            detail TEXT NOT NULL,
            ts_ms INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS lane4_capture_branches (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            host TEXT NOT NULL,
            member TEXT NOT NULL,
            workspace TEXT NOT NULL,
            session_id TEXT NOT NULL,
            branch_id TEXT NOT NULL,
            node_id TEXT NOT NULL,
            parent_id TEXT,
            source_uid TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'active',
            transcript_internal_id INTEGER NOT NULL,
            UNIQUE(host, member, workspace, session_id, node_id)
        );
        CREATE TABLE IF NOT EXISTS lane4_capture_source_coordinates (
            transcript_internal_id INTEGER PRIMARY KEY,
            original_line INTEGER NOT NULL,
            decoded_start INTEGER NOT NULL,
            decoded_end INTEGER NOT NULL,
            record_sha256 TEXT NOT NULL,
            evidence_ref TEXT,
            native_role TEXT NOT NULL,
            identity_kind TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS lane4_verified_continuation_binding(
            host TEXT NOT NULL, member TEXT NOT NULL, workspace TEXT NOT NULL, session_id TEXT NOT NULL,
            source_id TEXT NOT NULL, encoding TEXT NOT NULL, expected_cwd TEXT,
            first_snapshot_sha256 TEXT NOT NULL, first_evidence_sha256 TEXT NOT NULL,
            manifest_ref TEXT NOT NULL, host_cursor_evidence TEXT NOT NULL,
            expected_committed_offset INTEGER, expected_pending_offset INTEGER,
            consumed INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(host,member,workspace,session_id)
        );
        CREATE TABLE IF NOT EXISTS lane4_verified_continuation_rows(
            transcript_internal_id INTEGER PRIMARY KEY,
            host TEXT NOT NULL,member TEXT NOT NULL,workspace TEXT NOT NULL,session_id TEXT NOT NULL,
            source_uid TEXT NOT NULL,source_version TEXT NOT NULL,
            native_time_source TEXT NOT NULL
        );",
    )?;
    Ok(())
}

fn sha1_bytes(data: &[u8]) -> String {
    let mut h = Sha1::new();
    h.update(data);
    let d = h.finalize();
    let mut out = String::with_capacity(40);
    for b in d {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn parse_rfc3339_ms(raw: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(raw.trim())
        .ok()
        .map(|dt| dt.timestamp_millis())
}

// Ordinary host records retain their native role. Machine origin requires an
// independently verified explicit envelope; body words alone are not proof.
fn detect_utterance_origin(_body: &str, default_origin: UtteranceOrigin) -> UtteranceOrigin {
    default_origin
}

fn is_codex_system_block(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with("<permissions instructions>")
        || t.starts_with("<collaboration_mode>")
        || t.starts_with("<turn_aborted>")
        || t.starts_with("<subagent_notification>")
        || t.starts_with("<system_instruction>")
}


/// Legacy Codex collector excludes its AGENTS wrapper by prefix. Require the
/// native response_item user singleton + full wrapper shape, rather than
/// swallowing ordinary speech which only mentions or quotes that heading.
fn is_codex_agents_wrapper(payload:&JsonValue,body:&str)->bool{
    if payload.get_str("type")!=Some("message")||payload.get_str("role")!=Some("user"){
        return false;
    }
    let Some(items)=payload.get("content").and_then(JsonValue::as_array) else{return false;};
    if !(items.len()==1||items.len()==2)||items.iter().any(|i|i.get_str("type")!=Some("input_text")){
        return false;
    }
    let Some(first)=items[0].get_str("text") else{return false;};
    if items.len()==2{
        let Some(env)=items[1].get_str("text") else{return false;};
        let env=env.trim();
        let Some(env)=env.strip_prefix("<environment_context>") else{return false;};
        let Some((inner,tail))=env.split_once("</environment_context>") else{return false;};
        if !tail.is_empty()||inner.trim().is_empty(){return false;}
    }else if first!=body{return false;}
    let Some((heading,rest))=first.split_once('\n') else{return false;};
    let Some(scope)=heading.trim_end_matches('\r').strip_prefix("# AGENTS.md instructions for ") else{return false;};
    if scope.trim().is_empty(){return false;}
    let rest=rest.trim_start_matches(char::is_whitespace);
    let Some(after_open)=rest.strip_prefix("<INSTRUCTIONS>") else{return false;};
    // Full standalone wrapper. Never discard a user heading with prose outside it.
    let Some((inner,tail))=after_open.split_once("</INSTRUCTIONS>") else{return false;};
    after_open.starts_with(['\r','\n']) && inner.ends_with('\n') && !inner.trim().is_empty() && tail.trim().is_empty()
}
/// Exact legacy Codex Office queue envelope without an authoritative receipt
/// is not proof of machine authorship. Preserve only unknown-purpose raw
/// evidence; a natural user quote or other prose remains ordinary speech.
fn codex_unverified_office_shape(body:&str)->bool{
    const HEADER:&str="[Unified Console 4.0 办公室] 有定向到你的消息，请立刻处理： 调用 office_call(tool=\"read_messages\") 读取正文。 ";
    let Some(rest)=body.strip_prefix(HEADER) else{return false;};
    let fields:Vec<_>=rest.split(' ').collect();
    if fields.len()!=4{return false;}
    let opaque=|v:&str|!v.is_empty()&&v.len()<=256&&v.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'_'|b'-'|b'.'|b':'));
    fields[0].strip_prefix("eventId=").is_some_and(opaque)&&fields[1].strip_prefix("msgId=").is_some_and(opaque)
      &&fields[2].strip_prefix("seq=").is_some_and(|v|v=="-"||v.parse::<i64>().is_ok())
      &&fields[3].strip_prefix("threadId=").is_some_and(opaque)
}
fn extract_codex_content_text(content: &JsonValue) -> String {
    match content {
        JsonValue::String(s) => s.clone(),
        JsonValue::Array(arr) => {
            let mut buf = String::new();
            for item in arr {
                let kind = item.get_str("type").unwrap_or("");
                if matches!(kind, "input_text" | "output_text" | "text" | "") {
                    if let Some(t) = item.get_str("text") {
                        buf.push_str(t);
                    }
                }
            }
            buf
        }
        _ => String::new(),
    }
}

fn unwrap_agy_user_request(raw: &str) -> String {
    if let Some(start) = raw.find("<USER_REQUEST>") {
        let after_open = start + "<USER_REQUEST>".len();
        let rest = &raw[after_open..];
        let trimmed_open = rest.strip_prefix("\r\n").or_else(|| rest.strip_prefix('\n')).unwrap_or(rest);
        if let Some(end) = trimmed_open.find("</USER_REQUEST>") {
            let inner = &trimmed_open[..end];
            return inner
                .strip_suffix("\r\n")
                .or_else(|| inner.strip_suffix('\n'))
                .unwrap_or(inner)
                .to_string();
        }
    }
    raw.to_string()
}

/// Parse one complete JSONL line for the given host.
/// Returns Ok(Some(msg)) for valid dialogue utterances, Ok(None) for excluded noise/metadata.
fn parse_host_line(host: HostKind, line: &str, line_index: i64, coord: Option<&VerifiedHostLine>) -> std::result::Result<Option<ParsedMessage>, String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let val = parse_json(trimmed)?;
    match host {
        HostKind::Codex => {
            let rec_type = val.get_str("type").unwrap_or("");
            if rec_type != "response_item" {
                return Ok(None);
            }
            let Some(payload) = val.get("payload") else {
                return Ok(None);
            };
            if payload.get_str("type").unwrap_or("") != "message" {
                return Ok(None);
            }
            let role = payload.get_str("role").unwrap_or("");
            if role != "user" && role != "assistant" {
                return Ok(None);
            }
            if role == "assistant" {
                if let Some(phase) = payload.get_str("phase") {
                    if phase == "commentary" || (coord.is_some() && phase != "final_answer" && !phase.is_empty()) {
                        return Ok(None);
                    }
                }
            }
            let body = if coord.is_some() {
                match payload.get("content") {
                    Some(JsonValue::Array(arr))=>arr.iter().filter_map(|item|{
                        let kind=item.get_str("type").unwrap_or("");
                        if (role=="user" && kind=="input_text") || (role=="assistant" && matches!(kind,"output_text"|"text")) {item.get_str("text")} else {None}
                    }).collect::<Vec<_>>().join(""),
                    _=>String::new(),
                }
            } else {payload.get("content").map(extract_codex_content_text).unwrap_or_default()};
            if body.trim().is_empty() || is_codex_system_block(&body) || is_codex_agents_wrapper(payload,&body) {
                return Ok(None);
            }
            let ordinal = if let Some(c)=coord {
                strict_native_integer(val.get("ordinal"))?.unwrap_or(c.decoded_start)
            } else {val.get_i64("ordinal").unwrap_or(line_index)};
            let msg_id = if coord.is_some() {
                payload.get_str("id").unwrap_or("").to_string()
            } else {payload.get_str("id").map(str::to_string).unwrap_or_else(|| format!("line-{line_index}"))};
            let source_uid = format!("ord:{ordinal}:id:{msg_id}");
            let event_time_ms = val.get_str("timestamp").and_then(parse_rfc3339_ms);
            let origin = if coord.is_some()&&role=="user"&&codex_unverified_office_shape(&body){UtteranceOrigin::UnknownPurpose}else{detect_utterance_origin(&body, UtteranceOrigin::ActualSpeech)};
            Ok(Some(ParsedMessage {
                source_uid,
                role: role.to_string(),
                body,
                sequence: Some(ordinal),
                event_time_ms,
                time_source: "codex_rollout.timestamp".into(),
                origin,
                branch_id: val.get_str("branch_id").map(str::to_string),
                node_id: Some(msg_id),
                parent_id: val.get_str("parent_id").map(str::to_string),
            }))
        }
        HostKind::Antigravity => {
            let rec_type = val.get_str("type").unwrap_or("");
            let source = val.get_str("source").unwrap_or("");
            if source == "SYSTEM_SDK" || rec_type == "SYSTEM_MESSAGE" {
                return Ok(None);
            }
            let (role, body) = match rec_type {
                "USER_INPUT" => {
                    let raw = val.get_str("content").unwrap_or("");
                    if coord.is_some() {
                        if source!="USER_EXPLICIT" {return Ok(None);}
                        if raw.matches("<USER_REQUEST>").count()!=1 || raw.matches("</USER_REQUEST>").count()!=1
                            || raw.find("<USER_REQUEST>").unwrap() > raw.find("</USER_REQUEST>").unwrap() {
                            return Ok(None);
                        }
                    }
                    ("user", unwrap_agy_user_request(raw))
                }
                "PLANNER_RESPONSE" => {
                    if coord.is_some() {
                        if source!="MODEL" {return Ok(None);}
                        match val.get("tool_calls") {
                            Some(JsonValue::Array(a)) if !a.is_empty()=>return Ok(None),
                            Some(JsonValue::Array(_))|Some(JsonValue::Null)|None=>{},
                            _=>return Err("invalid native AGY tool_calls".into()),
                        }
                    }
                    // Explicitly ignore `thinking` (internal reasoning excluded by contract)
                    let raw = val.get_str("content").unwrap_or("");
                    ("assistant", raw.to_string())
                }
                _ => return Ok(None),
            };
            if body.trim().is_empty() {
                return Ok(None);
            }
            let step = if coord.is_some() {strict_native_integer(val.get("step_index"))?.ok_or("missing native AGY step_index")?}
                else {val.get_i64("step_index").unwrap_or(line_index)};
            let source_uid = format!("step:{step}");
            let event_time_ms = val.get_str("created_at").and_then(parse_rfc3339_ms);
            let origin = if coord.is_some() && role=="user" && body.trim()=="/compact" {
                // Explicit native command: preserve raw text, not semantic facts.
                UtteranceOrigin::UnknownPurpose
            } else {detect_utterance_origin(&body, UtteranceOrigin::ActualSpeech)};
            Ok(Some(ParsedMessage {
                source_uid: source_uid.clone(),
                role: role.to_string(),
                body,
                sequence: Some(step),
                event_time_ms,
                time_source: "agy_transcript.created_at".into(),
                origin,
                branch_id: val.get_str("branch_id").map(str::to_string),
                node_id: Some(source_uid),
                parent_id: val.get_str("parent_step").map(str::to_string),
            }))
        }
        HostKind::DeepSeekHarness => {
            let rec_type = val.get_str("type").unwrap_or("");
            if rec_type != "message" {
                return Ok(None);
            }
            let role = val
                .get_str("role")
                .or_else(|| val.get("message").and_then(|m| m.get_str("role")))
                .unwrap_or("");
            if role != "user" && role != "assistant" {
                return Ok(None);
            }
            let body = val
                .get("content")
                .map(extract_codex_content_text)
                .or_else(|| {
                    val.get("message")
                        .and_then(|m| m.get("content"))
                        .map(extract_codex_content_text)
                })
                .unwrap_or_default();
            if body.is_empty() {
                return Ok(None);
            }
            let node_id = val
                .get_str("id")
                .map(str::to_string)
                .unwrap_or_else(|| format!("dsh-{line_index}"));
            let parent_id = val
                .get_str("parentId")
                .or_else(|| val.get_str("parent_id"))
                .map(str::to_string);
            let branch_id = val
                .get_str("branchId")
                .or_else(|| val.get_str("branch_id"))
                .map(str::to_string)
                .unwrap_or_else(|| "main".into());
            let event_time_ms = val
                .get_i64("tsMs")
                .or_else(|| val.get_i64("timestamp"))
                .or_else(|| val.get_str("timestamp").and_then(parse_rfc3339_ms));
            let origin = detect_utterance_origin(&body, UtteranceOrigin::ActualSpeech);
            Ok(Some(ParsedMessage {
                source_uid: if coord.is_some() {val.get_str("sourceUid").ok_or("missing normalized DSH native source UID")?.to_string()}
                    else {format!("dsh:{node_id}")},
                role: role.to_string(),
                body,
                sequence: val.get_i64("seq").or(Some(line_index)),
                event_time_ms,
                time_source: "dsh_session.timestamp".into(),
                origin,
                branch_id: Some(branch_id),
                node_id: Some(node_id),
                parent_id,
            }))
        }
    }
}

fn log_anomaly(
    store: &MemoryStore,
    cfg: &HostCaptureConfig,
    kind: FileAnomalyKind,
    needs_review: bool,
    before_offset: Option<i64>,
    after_offset: Option<i64>,
    detail: &str,
    now_ms: i64,
) -> Result<()> {
    store.transcript().execute(
        "INSERT INTO lane4_capture_anomalies (
            host, member, workspace, session_id, kind, needs_review,
            before_offset, after_offset, detail, ts_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            cfg.host.as_str(),
            cfg.member,
            cfg.workspace,
            cfg.session_id,
            kind.as_str(),
            if needs_review { 1 } else { 0 },
            before_offset,
            after_offset,
            detail,
            now_ms,
        ],
    )?;
    Ok(())
}

pub fn get_host_file_state(
    store: &MemoryStore,
    host: HostKind,
    member: &str,
    workspace: &str,
    session_id: &str,
) -> Result<Option<HostFileState>> {
    init_lane4_capture_tables(store)?;
    store
        .transcript()
        .query_row(
            "SELECT host, member, workspace, session_id, file_path,
                    committed_byte_offset, committed_prefix_sha1, committed_msg_count,
                    last_source_uid, last_body_sha1, active_branch_id,
                    monotonic_cursor_offset, needs_review
             FROM lane4_host_file_state
             WHERE host = ?1 AND member = ?2 AND workspace = ?3 AND session_id = ?4",
            params![host.as_str(), member, workspace, session_id],
            |r| {
                let nr: i64 = r.get(12)?;
                Ok(HostFileState {
                    host: r.get(0)?,
                    member: r.get(1)?,
                    workspace: r.get(2)?,
                    session_id: r.get(3)?,
                    file_path: r.get(4)?,
                    committed_byte_offset: r.get(5)?,
                    committed_prefix_sha1: r.get(6)?,
                    committed_msg_count: r.get(7)?,
                    last_source_uid: r.get(8)?,
                    last_body_sha1: r.get(9)?,
                    active_branch_id: r.get(10)?,
                    monotonic_cursor_offset: r.get(11)?,
                    needs_review: nr != 0,
                })
            },
        )
        .optional()
        .map_err(Into::into)
}

pub fn list_capture_anomalies(
    store: &MemoryStore,
    host: HostKind,
    member: &str,
    workspace: &str,
    session_id: &str,
) -> Result<Vec<CaptureAnomaly>> {
    init_lane4_capture_tables(store)?;
    let mut stmt = store.transcript().prepare(
        "SELECT id, host, member, workspace, session_id, kind, needs_review,
                before_offset, after_offset, detail, ts_ms
         FROM lane4_capture_anomalies
         WHERE host = ?1 AND member = ?2 AND workspace = ?3 AND session_id = ?4
         ORDER BY id ASC",
    )?;
    let rows = stmt.query_map(params![host.as_str(), member, workspace, session_id], |r| {
        let nr: i64 = r.get(6)?;
        Ok(CaptureAnomaly {
            id: r.get(0)?,
            host: r.get(1)?,
            member: r.get(2)?,
            workspace: r.get(3)?,
            session_id: r.get(4)?,
            kind: r.get(5)?,
            needs_review: nr != 0,
            before_offset: r.get(7)?,
            after_offset: r.get(8)?,
            detail: r.get(9)?,
            ts_ms: r.get(10)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub fn list_capture_branches(
    store: &MemoryStore,
    host: HostKind,
    member: &str,
    workspace: &str,
    session_id: &str,
) -> Result<Vec<BranchNodeRecord>> {
    init_lane4_capture_tables(store)?;
    let mut stmt = store.transcript().prepare(
        "SELECT branch_id, node_id, parent_id, source_uid, status, transcript_internal_id
         FROM lane4_capture_branches
         WHERE host = ?1 AND member = ?2 AND workspace = ?3 AND session_id = ?4
         ORDER BY id ASC",
    )?;
    let rows = stmt.query_map(params![host.as_str(), member, workspace, session_id], |r| {
        Ok(BranchNodeRecord {
            branch_id: r.get(0)?,
            node_id: r.get(1)?,
            parent_id: r.get(2)?,
            source_uid: r.get(3)?,
            status: r.get(4)?,
            transcript_internal_id: r.get(5)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Scan a synthetic host transcript file with full MG-01 guarantees:
/// - Initial full read, incremental append, partial-line deferral
/// - Truncation detection, in-place rewrite detection (superseding version), branch fork/switch detection
/// - Cursor advancement ONLY after all ingests and provenance checks succeed.
pub fn scan_host_session_file(
    store: &mut MemoryStore,
    path: &Path,
    cfg: &HostCaptureConfig,
    now_ms: i64,
) -> Result<HostScanOutcome> {
    init_lane4_capture_tables(store)?;
    let raw_bytes = std::fs::read(path)?;
    scan_host_session_bytes(store, path, &raw_bytes, cfg, now_ms, &[])
}

/// Feed an already-read or decompressed snapshot through the same cursor and ingestion logic.
pub(crate) fn scan_host_session_bytes(
    store: &mut MemoryStore,
    path: &Path,
    raw_bytes: &[u8],
    cfg: &HostCaptureConfig,
    now_ms: i64,
    replacements: &[(usize, String)],
) -> Result<HostScanOutcome> {
    scan_host_session_bytes_verified(store, path, raw_bytes, cfg, now_ms, replacements, None)
}

/// Strict adapter entry: never accepts unverified machine records or substitutes normalized
/// offsets for original decoded coordinates.
pub(crate) fn scan_host_session_bytes_verified(
    store: &mut MemoryStore,
    path: &Path,
    raw_bytes: &[u8],
    cfg: &HostCaptureConfig,
    now_ms: i64,
    replacements: &[(usize, String)],
    verified: Option<&BTreeMap<i64, VerifiedHostLine>>,
) -> Result<HostScanOutcome> {
    init_lane4_capture_tables(store)?;

    // Determine complete newline-terminated prefix so partial lines never advance the cursor
    let complete_len = match raw_bytes.iter().rposition(|&b| b == b'\n') {
        Some(idx) => idx + 1,
        None => 0,
    };
    let partial_bytes_deferred = raw_bytes.len() - complete_len;
    if partial_bytes_deferred > 0 {
        log_anomaly(
            store,
            cfg,
            FileAnomalyKind::PartialLineDeferred,
            false,
            Some(complete_len as i64),
            Some(raw_bytes.len() as i64),
            &format!("deferred {partial_bytes_deferred} trailing partial byte(s)"),
            now_ms,
        )?;
    }

    let prev = get_host_file_state(
        store,
        cfg.host,
        &cfg.member,
        &cfg.workspace,
        &cfg.session_id,
    )?;

    let mut truncated = false;
    let mut rewritten = false;
    let mut branch_switched = false;
    let mut needs_review = prev.as_ref().map(|p| p.needs_review).unwrap_or(false);
    let mut scan_start: usize = 0;

    if let Some(ref st) = prev {
        let prev_off = st.committed_byte_offset.max(0) as usize;
        if complete_len < prev_off {
            truncated = true;
            needs_review = true;
            scan_start = 0;
            log_anomaly(
                store,
                cfg,
                FileAnomalyKind::Truncated,
                true,
                Some(prev_off as i64),
                Some(complete_len as i64),
                &format!(
                    "file shrank from committed offset {prev_off} to {complete_len}; rescanning from 0"
                ),
                now_ms,
            )?;
        } else if prev_off > 0 {
            let cur_prefix_hash = sha1_bytes(&raw_bytes[..prev_off]);
            if cur_prefix_hash != st.committed_prefix_sha1 {
                rewritten = true;
                needs_review = true;
                scan_start = 0;
                log_anomaly(
                    store,
                    cfg,
                    FileAnomalyKind::Rewritten,
                    true,
                    Some(prev_off as i64),
                    Some(complete_len as i64),
                    &format!(
                        "committed prefix sha1 changed ({} -> {}); rescanning from 0",
                        &st.committed_prefix_sha1[..st.committed_prefix_sha1.len().min(8)],
                        &cur_prefix_hash[..8]
                    ),
                    now_ms,
                )?;
            } else {
                scan_start = prev_off;
            }
        }
    }

    let continuation_pending: bool = verified.is_some() && store.transcript().query_row(
        "SELECT EXISTS(SELECT 1 FROM lane4_verified_continuation_binding WHERE host=?1 AND member=?2
         AND workspace=?3 AND session_id=?4 AND consumed=0)",
        params![cfg.host.as_str(),cfg.member,cfg.workspace,cfg.session_id],|r|r.get(0))?;
    if continuation_pending { scan_start=0; }

    for (offset, detail) in replacements {
        if *offset > scan_start || truncated || rewritten {
            branch_switched = true;
            needs_review = true;
            log_anomaly(
                store,
                cfg,
                FileAnomalyKind::BranchSwitched,
                true,
                Some(*offset as i64),
                Some(*offset as i64),
                detail,
                now_ms,
            )?;
        }
    }

    let slice_text = std::str::from_utf8(&raw_bytes[scan_start..complete_len]).map_err(|e| {
        MemoryError::InvalidArgument(format!("host session file is not valid utf-8: {e}"))
    })?;

    // Compute line index base for incremental scans
    let base_line_no = raw_bytes[..scan_start]
        .iter()
        .filter(|&&b| b == b'\n')
        .count() as i64;

    let mut parsed_msgs = Vec::new();
    let mut seen_uids = BTreeSet::new();
    let mut filtered_noise = 0usize;
    for (idx, line) in slice_text.lines().enumerate() {
        let line_no = base_line_no + idx as i64 + 1;
        let coord = verified.and_then(|v| v.get(&line_no));
        if verified.is_some() && coord.is_none() {
            return Err(MemoryError::Conflict("missing original source coordinates".into()));
        }
        let parsed = if let Some(machine) = coord.and_then(|c| c.machine.as_ref()) {
            Ok(Some(ParsedMessage {
                source_uid: machine.source_uid.clone(), role: "machine".into(),
                body: machine.body.clone(), sequence: Some(machine.sequence),
                event_time_ms: Some(machine.event_time_ms), time_source: machine.time_source.clone(),
                origin: UtteranceOrigin::MachineInjection, branch_id: None,
                node_id: None, parent_id: None,
            }))
        } else {
            parse_host_line(cfg.host, line, line_no, coord)
        };
        match parsed {
            Ok(Some(m)) => {
                if !seen_uids.insert(m.source_uid.clone()) {
                    return Err(MemoryError::Conflict("duplicate native source UID within snapshot".into()));
                }
                if m.event_time_ms.is_none() {
                    log_anomaly(store, cfg, FileAnomalyKind::MissingTimestamp, true, Some(scan_start as i64),
                        Some(complete_len as i64), "host message missing event timestamp", now_ms)?;
                    return Err(MemoryError::InvalidArgument("host message missing event timestamp".into()));
                }
                if let Some(cutoff) = cfg.freeze_cutoff_ms {
                    if m.event_time_ms.unwrap() > cutoff {
                        return Err(MemoryError::InvalidArgument("host message beyond freeze cutoff".into()));
                    }
                }
                parsed_msgs.push((m, coord));
            },
            Ok(None) => filtered_noise += 1,
            Err(err) => {
                return Err(MemoryError::InvalidArgument(format!(
                    "malformed host JSONL at line {line_no}: {err}"
                )));
            }
        }
    }

    // Snapshot existing active versions per source_uid for this (host, member, workspace, session_id)
    let mut existing_versions: BTreeMap<String, Vec<(String, String, Option<i64>, String, Option<String>)>> = BTreeMap::new();
    {
        let mut stmt = store.transcript().prepare(
            "SELECT f.source_uid, f.source_version, f.body_hash, f.source_offset, f.source_status, c.record_sha256
             FROM formal_capture_sources f LEFT JOIN lane4_capture_source_coordinates c
             ON c.transcript_internal_id=f.transcript_internal_id
             WHERE f.host = ?1 AND f.member = ?2 AND f.workspace = ?3 AND f.session_id = ?4
             ORDER BY f.transcript_internal_id ASC",
        )?;
        let rows = stmt.query_map(
            params![cfg.host.as_str(), cfg.member, cfg.workspace, cfg.session_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            },
        )?;
        for row in rows {
            let (uid, ver, bhash, off, status, record_hash) = row?;
            existing_versions.entry(uid).or_default().push((ver, bhash, off, status, record_hash));
        }
    }

    // Historical raw-only rows attested by the offline operator remain
    // immutable excluded evidence (never re-ingested, reclassified, or dropped
    // on later branch/truncation). Validate original native coordinates every
    // strict snapshot, including after continuation binding has been consumed.
    let mut excluded_uids=BTreeSet::new();let mut excluded_highwater=0i64;
    if let Some(coords)=verified{
        let mut q=store.transcript().prepare(
            "SELECT q.transcript_internal_id,q.source_uid,q.source_version,q.native_time_source,f.source_offset,f.sequence,f.event_time_ms,
                    a.original_line,a.decoded_start,a.decoded_end,a.record_sha256,a.evidence_ref
             FROM lane4_verified_continuation_rows q
             JOIN lane4_capture_source_coordinates a ON a.transcript_internal_id=q.transcript_internal_id
             JOIN formal_capture_sources f ON f.transcript_internal_id=q.transcript_internal_id
             JOIN transcript_entries t ON t.internal_id=q.transcript_internal_id
             WHERE q.host=?1 AND q.member=?2 AND q.workspace=?3 AND q.session_id=?4 AND a.identity_kind='legacy_raw_exclusion'
              AND f.source_status='active' AND f.role='user' AND f.source_version=q.source_version AND t.forgotten=0
              AND t.origin_classification='actual_speech' AND t.capture_mode='raw'")?;
        let records=q.query_map(params![cfg.host.as_str(),cfg.member,cfg.workspace,cfg.session_id],|r|Ok((
            r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,
            r.get::<_,i64>(4)?,r.get::<_,i64>(5)?,r.get::<_,i64>(6)?,r.get::<_,i64>(7)?,r.get::<_,i64>(8)?,r.get::<_,i64>(9)?,r.get::<_,String>(10)?,r.get::<_,String>(11)?)))?;
        for row in records{
            let (iid,uid,_version,time_source,offset,seq,ts,line,start,end,digest,evidence)=row?;
            let Some(native)=coords.get(&line).and_then(|c|c.legacy_raw_exclusion.as_ref()) else{return Err(MemoryError::Conflict("attested legacy raw exclusion missing or reclassified".into()))};
            let cur=store.get_transcript(iid)?.ok_or_else(||MemoryError::Conflict("legacy raw target absent".into()))?;
            let bh=cur.body.as_deref().map(|b|crate::host_capture_adapter::snapshot_sha256(b.as_bytes()));
            let ledger:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_tx_origin_ledger WHERE transcript_internal_id=?1 AND state='verified' AND raw_only=1 AND original_role='user' AND origin='actual_speech' AND source_uid=?2 AND body_sha256=?3 AND source_offset=?4)",params![iid,uid,native.body_sha256,offset],|r|r.get(0))?;
            if cfg.host!=HostKind::DeepSeekHarness||!ledger||native.source_uid!=uid||native.sequence!=Some(seq)||native.event_time_ms!=ts
                ||native.time_source!=time_source||native.decoded_start!=start||native.decoded_end!=end||native.record_sha256!=digest
                ||bh.as_deref()!=Some(native.body_sha256.as_str())||evidence.trim().is_empty()||offset<0||!excluded_uids.insert(uid.clone())
                ||parsed_msgs.iter().any(|(m,_)|m.source_uid==uid){
                return Err(MemoryError::Conflict("attested legacy raw exclusion changed or lacks exact provenance".into()));
            }
            excluded_highwater=excluded_highwater.max(offset);
        }
        let count:i64=store.transcript().query_row("SELECT COUNT(*) FROM lane4_verified_continuation_rows q JOIN lane4_capture_source_coordinates a ON a.transcript_internal_id=q.transcript_internal_id WHERE q.host=?1 AND q.member=?2 AND q.workspace=?3 AND q.session_id=?4 AND a.identity_kind='legacy_raw_exclusion'",params![cfg.host.as_str(),cfg.member,cfg.workspace,cfg.session_id],|r|r.get(0))?;
        if count!=excluded_uids.len() as i64{return Err(MemoryError::Conflict("attested legacy raw exclusion state changed".into()));}
    }
    let mut continuation_rows=BTreeMap::<String,(i64,String,String,String)>::new();
    if continuation_pending {
        let mut stmt=store.transcript().prepare(
            "SELECT q.source_uid,q.transcript_internal_id,q.source_version,q.native_time_source,
                    f.time_source FROM lane4_verified_continuation_rows q
             JOIN formal_capture_sources f ON f.transcript_internal_id=q.transcript_internal_id
             JOIN lane4_capture_source_coordinates a ON a.transcript_internal_id=q.transcript_internal_id
             WHERE q.host=?1 AND q.member=?2 AND q.workspace=?3 AND q.session_id=?4 AND a.identity_kind<>'legacy_raw_exclusion'")?;
        let rows=stmt.query_map(params![cfg.host.as_str(),cfg.member,cfg.workspace,cfg.session_id],
            |r|Ok((r.get::<_,String>(0)?,(r.get::<_,i64>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?))))?;
        for row in rows {let (uid,data)=row?;if continuation_rows.insert(uid,data).is_some(){return Err(MemoryError::Conflict("ambiguous continuation source_uid".into()));}}
        // A full first snapshot must contain every attested active source and no
        // unproved old source version. Validate exact record, native metadata and
        // current migrated target before writing any new row.
        for (uid,(iid,version,native_time,_)) in &continuation_rows {
            let Some((msg,Some(c)))=parsed_msgs.iter().find(|(m,_)|m.source_uid==*uid) else {
                return Err(MemoryError::Conflict("continuation proof row absent from first snapshot".into()));
            };
            let proof:(String,Option<String>,String,String,i64,i64,i64)=store.transcript().query_row(
                "SELECT record_sha256,evidence_ref,native_role,identity_kind,original_line,decoded_start,decoded_end FROM lane4_capture_source_coordinates WHERE transcript_internal_id=?1",
                [iid],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?)))?;
            let old:(String,Option<i64>,Option<i64>,String,String)=store.transcript().query_row(
                "SELECT f.role,f.sequence,f.event_time_ms,f.source_version,t.origin_classification
                 FROM formal_capture_sources f JOIN transcript_entries t ON t.internal_id=f.transcript_internal_id WHERE f.transcript_internal_id=?1 AND t.forgotten=0",
                [iid],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
            let tx=store.get_transcript(*iid)?.ok_or_else(||MemoryError::Conflict("continuation target absent".into()))?;
            if proof.0!=c.record_sha256 || proof.1.as_deref()!=c.machine.as_ref().map(|m|m.evidence_ref.as_str())
                || proof.2!=c.machine.as_ref().map(|m|m.native_role.as_str()).unwrap_or(msg.role.as_str())
                || proof.3!=c.identity_kind || proof.4!=c.original_line as i64 || proof.5!=c.decoded_start as i64 || proof.6!=c.decoded_end as i64 || old.0!=msg.role || old.1!=msg.sequence || old.2!=msg.event_time_ms
                || old.3!=*version || old.4!=msg.origin.as_str() || native_time!=&msg.time_source
                || tx.body.as_deref()!=Some(msg.body.as_str()){
                return Err(MemoryError::Conflict("continuation source metadata or original record proof mismatch".into()));
            }
        }
        let old_highwater:Option<i64>=store.transcript().query_row(
            "SELECT MAX(f.source_offset) FROM lane4_verified_continuation_rows q
             JOIN formal_capture_sources f ON f.transcript_internal_id=q.transcript_internal_id
             WHERE q.host=?1 AND q.member=?2 AND q.workspace=?3 AND q.session_id=?4",
            params![cfg.host.as_str(),cfg.member,cfg.workspace,cfg.session_id],|r|r.get(0))?;
        for (msg,coord) in &parsed_msgs {
            if let Some(versions)=existing_versions.get(&msg.source_uid) {
                if continuation_rows.contains_key(&msg.source_uid) {continue;}
                // The migration registration covered every old active row. A
                // new row from this same staged snapshot can already exist after
                // a crash. Only exact derived record/version/offset evidence
                // beyond the attested highwater can replay it.
                let retry=versions.len()==1 && coord.is_some_and(|c| {
                    let (v,body,off,status,record)=&versions[0];
                    status=="active" && *off>old_highwater && *body==sha1_bytes(msg.body.as_bytes())
                       && *v==format!("derived-record-1-{}",c.record_sha256)
                       && record.as_ref().is_none_or(|h|h==&c.record_sha256)
                });
                if !retry {return Err(MemoryError::Conflict("first snapshot includes unproved previously migrated source".into()));}
            }
        }
    }

    // Existing branch topology for branch-switch / fork detection
    let mut known_nodes: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
    let mut known_node_status: BTreeMap<String,String> = BTreeMap::new();
    let mut known_children_by_parent: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    {
        let mut stmt = store.transcript().prepare(
            "SELECT node_id, branch_id, parent_id, status
             FROM lane4_capture_branches
             WHERE host = ?1 AND member = ?2 AND workspace = ?3 AND session_id = ?4",
        )?;
        let rows = stmt.query_map(
            params![cfg.host.as_str(), cfg.member, cfg.workspace, cfg.session_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )?;
        for row in rows {
            let (nid, bid, pid,status) = row?;
            known_node_status.insert(nid.clone(),status);
            if let Some(ref p) = pid {
                known_children_by_parent
                    .entry(p.clone())
                    .or_default()
                    .insert(nid.clone());
            }
            known_nodes.insert(nid, (bid, pid));
        }
    }

    let mut active_branch = prev.as_ref().and_then(|p| p.active_branch_id.clone());
    let prev_monotonic_cursor = prev
        .as_ref()
        .map(|p| p.monotonic_cursor_offset)
        .unwrap_or(0);
    // Allocation highwater is distinct from the highest successfully replayed/staged row.
    // A crash may have persisted formal rows without committing the file checkpoint.
    let mut allocation_cursor = existing_versions.values().flatten()
        .filter_map(|(_, _, off, _, _)| *off).max().unwrap_or(0).max(prev_monotonic_cursor);
    let formal_before = store.capture_cursor(cfg.host.as_str(), &cfg.member, &cfg.workspace, &cfg.session_id)?;
    let mut monotonic_cursor = prev_monotonic_cursor.max(excluded_highwater);
    let mut processed_uids = excluded_uids;
    let mut last_uid = prev.as_ref().and_then(|p| p.last_source_uid.clone());
    let mut last_bhash = prev.as_ref().and_then(|p| p.last_body_sha1.clone());

    let mut new_ingested = 0usize;
    let mut replayed = 0usize;
    let mut superseded = 0usize;
    let mut attempted_ingests = 0usize;

    for (msg, coord) in &parsed_msgs {
        processed_uids.insert(msg.source_uid.clone());
        if msg.event_time_ms.is_none() {
            log_anomaly(
                store,
                cfg,
                FileAnomalyKind::MissingTimestamp,
                true,
                Some(scan_start as i64),
                Some(complete_len as i64),
                &format!("message {} missing event timestamp", msg.source_uid),
                now_ms,
            )?;
            return Err(MemoryError::InvalidArgument(format!(
                "host message {} has no event_time_ms; time is never fabricated",
                msg.source_uid
            )));
        }

        // Branch switch / fork detection
        if let (Some(ref nid), Some(ref bid)) = (&msg.node_id, &msg.branch_id) {
            if verified.is_some() {
                if let Some((old_branch,old_parent))=known_nodes.get(nid) {
                    if old_branch!=bid || old_parent!=&msg.parent_id {
                        return Err(MemoryError::Conflict("native branch topology changed without new node identity".into()));
                    }
                }
            }
            let is_new_node = !known_nodes.contains_key(nid);
            if is_new_node {
                let branch_changed = active_branch
                    .as_deref()
                    .map(|cur| cur != bid.as_str())
                    .unwrap_or(false);
                let forked_sibling = msg
                    .parent_id
                    .as_ref()
                    .and_then(|p| known_children_by_parent.get(p))
                    .map(|sibs| !sibs.is_empty() && !sibs.contains(nid))
                    .unwrap_or(false);

                if branch_changed || forked_sibling {
                    branch_switched = true;
                    needs_review = true;
                    let old_branch_name = active_branch.clone().unwrap_or_else(|| "main".into());
                    log_anomaly(
                        store,
                        cfg,
                        FileAnomalyKind::BranchSwitched,
                        true,
                        Some(scan_start as i64),
                        Some(complete_len as i64),
                        &format!(
                            "branch switch/fork detected: {} -> {} at node {} (parent={:?})",
                            old_branch_name, bid, nid, msg.parent_id
                        ),
                        now_ms,
                    )?;
                    // Strict source graph: mark only nodes whose explicit parent
                    // evidence establishes displacement by this fork. Do not
                    // guess that shared ancestors or entire old branches vanish.
                    if verified.is_some() && forked_sibling {
                        let mut queue: Vec<String> = msg.parent_id.as_ref()
                            .and_then(|p|known_children_by_parent.get(p))
                            .map(|s|s.iter().filter(|x|*x!=nid).cloned().collect()).unwrap_or_default();
                        let mut visited=BTreeSet::new();
                        while let Some(displaced)=queue.pop() {
                            if !visited.insert(displaced.clone()) || displaced==*nid {continue;}
                            if let Some(children)=known_children_by_parent.get(&displaced) {queue.extend(children.iter().cloned());}
                            store.transcript().execute(
                                "UPDATE lane4_capture_branches SET status='superseded_branch' WHERE host=?1 AND member=?2
                                 AND workspace=?3 AND session_id=?4 AND node_id=?5 AND status='active'",
                                params![cfg.host.as_str(),cfg.member,cfg.workspace,cfg.session_id,displaced],
                            )?;
                            store.transcript().execute(
                                "UPDATE formal_capture_sources SET source_status='superseded'
                                 WHERE transcript_internal_id IN(SELECT transcript_internal_id FROM lane4_capture_branches
                                 WHERE host=?1 AND member=?2 AND workspace=?3 AND session_id=?4 AND node_id=?5)
                                 AND source_status='active'",
                                params![cfg.host.as_str(),cfg.member,cfg.workspace,cfg.session_id,displaced],
                            )?;
                            known_node_status.insert(displaced.clone(),"superseded_branch".into());
                            // Keep local lookup projection aligned with durable status.
                            for (uid,vers) in existing_versions.iter_mut() {
                                if uid==&format!("dsh:{displaced}") || uid==&displaced || displaced.strip_prefix("v4:")==Some(uid.as_str()) {
                                    for (_,_,_,status,_) in vers.iter_mut(){if status=="active"{*status="superseded".into();}}
                                }
                            }
                        }
                    }
                    // Legacy source-only test scanner retains prior status behavior.
                    if verified.is_none() {
                    // Mark displaced sibling nodes from the old branch as superseded_branch (preserving transcripts!)
                    if let Some(ref parent) = msg.parent_id {
                        store.transcript().execute(
                            "UPDATE lane4_capture_branches
                             SET status = 'superseded_branch'
                             WHERE host = ?1 AND member = ?2 AND workspace = ?3 AND session_id = ?4
                               AND parent_id = ?5 AND node_id != ?6",
                            params![
                                cfg.host.as_str(),
                                cfg.member,
                                cfg.workspace,
                                cfg.session_id,
                                parent,
                                nid
                            ],
                        )?;
                    }
                    if branch_changed {
                        store.transcript().execute(
                            "UPDATE lane4_capture_branches
                             SET status = 'superseded_branch'
                             WHERE host = ?1 AND member = ?2 AND workspace = ?3 AND session_id = ?4
                               AND branch_id = ?5 AND status = 'active'",
                            params![
                                cfg.host.as_str(),
                                cfg.member,
                                cfg.workspace,
                                cfg.session_id,
                                old_branch_name
                            ],
                        )?;
                    }
                    }
                }
                active_branch = Some(bid.clone());
            }
        }

        // Determine source_version:
        // - If same body already exists for this source_uid -> replay with that exact version.
        // - If source_uid exists with a DIFFERENT body (rewrite!) -> allocate new version to supersede old.
        // - Otherwise -> "v1".
        let bhash = sha1_bytes(msg.body.as_bytes());
        // Replay only the most recent active version. Reverting to an earlier
        // body is a new version, not resurrection of a superseded row.
        let source_status = if verified.is_some() && msg.node_id.as_ref()
            .and_then(|n|known_node_status.get(n)).map(String::as_str)==Some("superseded_branch") {
            SourceStatus::Superseded
        } else {SourceStatus::Active};
        let vers = existing_versions.get(&msg.source_uid);
        let latest = vers.and_then(|v| v.last());
        if let (Some(c), Some((version, old_hash, _, status, None))) = (coord, latest) {
            if status == "active" && old_hash == &bhash {
                // Replaying a row persisted just before a coordinate-table fault
                // is permitted only when its derived record digest proves this
                // is the same source record. Legacy imported rows require an
                // explicit continuation receipt; no automatic guessed binding.
                if !version.starts_with("derived-record-") || !version.ends_with(&c.record_sha256) {
                    return Err(MemoryError::Conflict("existing active source has no matching source-coordinate evidence; continuation receipt required".into()));
                }
            }
        }
        let exact = latest.filter(|(_, old_hash, _, status, record_hash)| {
            old_hash == &bhash && status == source_status.as_str() &&
                (coord.is_none() || record_hash.as_deref() == coord.map(|c| c.record_sha256.as_str())
                    // A crash between raw/formal and coordinate commits: exact body
                    // may replay; immutable provenance is checked by formal capture.
                    || record_hash.is_none())
        });
        if coord.is_some() && exact.is_none() && latest.is_some_and(|(_,_,_,s,_)|s=="active") {
            if !rewritten {
                log_anomaly(store,cfg,FileAnomalyKind::Rewritten,true,Some(scan_start as i64),
                    Some(complete_len as i64),"same native source identity changed record evidence",now_ms)?;
            }
            rewritten=true;
            needs_review=true;
        }
        let (source_version, record_offset) = if let Some((v, _, off, _, _)) = exact {
            (v.clone(), *off)
        } else {
            allocation_cursor = allocation_cursor.checked_add(1)
                .ok_or_else(|| MemoryError::Conflict("capture source cursor overflow".into()))?;
            let version = if let Some(c) = coord {
                format!("derived-record-{}-{}", vers.map(|v| v.len()+1).unwrap_or(1), c.record_sha256)
            } else if let Some(v) = vers {
                format!("v{}-rewrite-{}", v.len()+1, &bhash[..8])
            } else { "v1".to_string() };
            (version, Some(allocation_cursor))
        };
        if let Some(off) = record_offset {
            monotonic_cursor = monotonic_cursor.max(off);
        }

        let outcome = store.capture_formal_synthetic(&FormalCaptureInput {
            body: msg.body.clone(),
            host: cfg.host.as_str().to_string(),
            member: cfg.member.clone(),
            workspace: cfg.workspace.clone(),
            session_id: cfg.session_id.clone(),
            source_uid: msg.source_uid.clone(),
            role: msg.role.clone(),
            sequence: msg.sequence,
            source_offset: record_offset,
            source_version: source_version.clone(),
            source_status,
            event_time_ms: msg.event_time_ms,
            time_source: Some(continuation_rows.get(&msg.source_uid)
                .filter(|(_,v,_,_)| v==&source_version).map(|(_,_,_,old)|old.clone())
                .unwrap_or_else(||msg.time_source.clone())),
            origin: msg.origin,
            freeze_cutoff_ms: cfg.freeze_cutoff_ms,
            payload_kind: PayloadExclusionKind::Allowed,
        })?;

        if let Some(c) = coord {
            let evidence = c.machine.as_ref().map(|m| m.evidence_ref.as_str());
            let native_role=c.machine.as_ref().map(|m|m.native_role.as_str()).unwrap_or(msg.role.as_str());
            // Keep the original coordinates attached to this exact formal version.
            // Replaying with altered evidence must not silently relabel it.
            let old: Option<(i64, i64, i64, String, Option<String>,String,String)> = store.transcript().query_row(
                "SELECT original_line,decoded_start,decoded_end,record_sha256,evidence_ref,native_role,identity_kind
                 FROM lane4_capture_source_coordinates WHERE transcript_internal_id=?1",
                [outcome.transcript_internal_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?))
            ).optional()?;
            if let Some((_,_,_,hash,old_evidence,old_role,old_identity)) = old {
                if hash != c.record_sha256 || old_evidence.as_deref() != evidence || old_role!=native_role || old_identity!=c.identity_kind {
                    return Err(MemoryError::Conflict("source-coordinate evidence changed on replay".into()));
                }
            } else {
                store.transcript().execute(
                    "INSERT INTO lane4_capture_source_coordinates
                     (transcript_internal_id,original_line,decoded_start,decoded_end,record_sha256,evidence_ref,native_role,identity_kind)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                    params![outcome.transcript_internal_id,c.original_line,c.decoded_start,c.decoded_end,c.record_sha256,evidence,native_role,c.identity_kind],
                )?;
            }
        }
        if !outcome.replayed {
            let versions = existing_versions.entry(msg.source_uid.clone()).or_default();
            for (_,_,_,st,_) in versions.iter_mut() {
                if st == "active" { *st = "superseded".into(); }
            }
            versions.push((source_version, bhash.clone(), record_offset,
                source_status.as_str().into(), coord.map(|c| c.record_sha256.clone())));
        }

        if outcome.replayed {
            replayed += 1;
        } else {
            new_ingested += 1;
        }
        superseded += outcome.superseded_previous;
        last_uid = Some(msg.source_uid.clone());
        last_bhash = Some(bhash);

        if let (Some(ref nid), Some(ref bid)) = (&msg.node_id, &msg.branch_id) {
            store.transcript().execute(
                "INSERT OR IGNORE INTO lane4_capture_branches (
                    host, member, workspace, session_id, branch_id, node_id, parent_id,
                    source_uid, status, transcript_internal_id
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'active', ?9)",
                params![
                    cfg.host.as_str(),
                    cfg.member,
                    cfg.workspace,
                    cfg.session_id,
                    bid,
                    nid,
                    msg.parent_id,
                    msg.source_uid,
                    outcome.transcript_internal_id,
                ],
            )?;
            if verified.is_some() {
                store.transcript().execute(
                    "UPDATE lane4_capture_branches SET transcript_internal_id=?1 WHERE host=?2 AND member=?3
                     AND workspace=?4 AND session_id=?5 AND node_id=?6",
                    params![outcome.transcript_internal_id,cfg.host.as_str(),cfg.member,cfg.workspace,cfg.session_id,nid],
                )?;
            }
            known_node_status.entry(nid.clone()).or_insert_with(||"active".into());
            if let Some(ref p) = msg.parent_id {
                known_children_by_parent
                    .entry(p.clone())
                    .or_default()
                    .insert(nid.clone());
            }
            known_nodes.insert(nid.clone(), (bid.clone(), msg.parent_id.clone()));
        }

        attempted_ingests += 1;
        if let Some(limit) = cfg.fail_after_n_ingests {
            if attempted_ingests >= limit {
                // Fault injection: abort BEFORE confirming cursor or advancing lane4_host_file_state!
                log_anomaly(
                    store,
                    cfg,
                    FileAnomalyKind::IngestBlocked,
                    true,
                    Some(scan_start as i64),
                    Some(complete_len as i64),
                    &format!("injected failure after {attempted_ingests} ingest(s); cursor NOT confirmed"),
                    now_ms,
                )?;
                return Err(MemoryError::Conflict(format!(
                    "injected capture failure after {attempted_ingests} ingest(s); cursor remains uncommitted"
                )));
            }
        }
    }

    // Preserve version history on genuine truncation/rewrites; removed source
    // rows remain in the history but cannot be treated as active current rows.
    if verified.is_some() && scanned_from_origin(scan_start, truncated, rewritten) {
        for (uid, versions) in &existing_versions {
            if !processed_uids.contains(uid) {
                if let Some((_,_,_,status,_)) = versions.last() {
                    if status == "active" {
                        store.transcript().execute(
                            "UPDATE formal_capture_sources SET source_status='truncated'
                             WHERE host=?1 AND member=?2 AND workspace=?3 AND session_id=?4
                             AND source_uid=?5 AND source_status='active'",
                            params![cfg.host.as_str(),cfg.member,cfg.workspace,cfg.session_id,uid],
                        )?;
                    }
                }
            }
        }
    }
    // A staged row not present in this snapshot is ambiguous: fail closed
    // rather than acknowledging its offset or moving a file cursor past it.
    if formal_before.committed_offset.unwrap_or(0) > monotonic_cursor
        || (formal_before.pending_offset.unwrap_or(0) > monotonic_cursor
        && formal_before.pending_offset > formal_before.committed_offset) {
        return Err(MemoryError::Conflict("pending source row not proven by this snapshot; retry the staged snapshot".into()));
    }

    // The imported raw exclusion is already durable and independently verified.
    // When it is the highest offset and the first snapshot has no new append,
    // ordinary replay may not have staged that offset. Stage only this exact
    // proven existing offset, then let the normal provenance confirm enforce
    // the same cursor invariants. No transcript or classification is written.
    if excluded_highwater>0 {
        let current=store.capture_cursor(cfg.host.as_str(),&cfg.member,&cfg.workspace,&cfg.session_id)?;
        if current.pending_offset.unwrap_or(0)<excluded_highwater {
            store.transcript().execute(
                "INSERT INTO capture_cursors(host,member,workspace,session_id,committed_offset,pending_offset,updated_at_ms)
                 VALUES(?1,?2,?3,?4,NULL,?5,?6)
                 ON CONFLICT(host,member,workspace,session_id) DO UPDATE SET pending_offset=excluded.pending_offset,updated_at_ms=excluded.updated_at_ms
                 WHERE capture_cursors.pending_offset IS NULL OR capture_cursors.pending_offset<excluded.pending_offset",
                params![cfg.host.as_str(),cfg.member,cfg.workspace,cfg.session_id,excluded_highwater,now_ms])?;
        }
    }
    // Confirm capture cursor ONLY after all parsed messages succeeded & provenance is verified!
    if monotonic_cursor > formal_before.committed_offset.unwrap_or(0) {
        store.confirm_capture_cursor(
            cfg.host.as_str(),
            &cfg.member,
            &cfg.workspace,
            &cfg.session_id,
            monotonic_cursor,
        )?;
    }

    // File count includes previously persisted versions replayed after an interruption.
    let committed_msg_count: i64 = store.transcript().query_row(
        "SELECT COUNT(*) FROM formal_capture_sources WHERE host=?1 AND member=?2 AND workspace=?3 AND session_id=?4",
        params![cfg.host.as_str(),cfg.member,cfg.workspace,cfg.session_id], |r|r.get(0))?;
    // Persist file state checkpoint ONLY after cursor confirmation succeeded
    let prefix_sha1 = sha1_bytes(&raw_bytes[..complete_len]);
    store.transcript().execute(
        "INSERT INTO lane4_host_file_state (
            host, member, workspace, session_id, file_path,
            committed_byte_offset, committed_prefix_sha1, committed_msg_count,
            last_source_uid, last_body_sha1, active_branch_id,
            monotonic_cursor_offset, needs_review, updated_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT(host, member, workspace, session_id) DO UPDATE SET
            file_path = excluded.file_path,
            committed_byte_offset = excluded.committed_byte_offset,
            committed_prefix_sha1 = excluded.committed_prefix_sha1,
            committed_msg_count = excluded.committed_msg_count,
            last_source_uid = excluded.last_source_uid,
            last_body_sha1 = excluded.last_body_sha1,
            active_branch_id = excluded.active_branch_id,
            monotonic_cursor_offset = excluded.monotonic_cursor_offset,
            needs_review = excluded.needs_review,
            updated_at_ms = excluded.updated_at_ms",
        params![
            cfg.host.as_str(),
            cfg.member,
            cfg.workspace,
            cfg.session_id,
            path.to_string_lossy().to_string(),
            complete_len as i64,
            prefix_sha1,
            committed_msg_count,
            last_uid,
            last_bhash,
            active_branch,
            monotonic_cursor,
            if needs_review { 1 } else { 0 },
            now_ms,
        ],
    )?;

    Ok(HostScanOutcome {
        new_ingested,
        replayed,
        superseded,
        filtered_noise,
        partial_bytes_deferred,
        truncated,
        rewritten,
        branch_switched,
        needs_review,
        committed_byte_offset: complete_len as i64,
        monotonic_cursor_offset: monotonic_cursor,
    })
}

fn scanned_from_origin(scan_start: usize, truncated: bool, rewritten: bool) -> bool { scan_start == 0 && (truncated || rewritten) }

pub(crate) fn strict_native_integer(value:Option<&JsonValue>)->std::result::Result<Option<i64>,String>{
    match value {
        None|Some(JsonValue::Null)=>Ok(None),
        Some(JsonValue::String(s)) if s.is_empty()=>Ok(None),
        Some(JsonValue::String(s))=>s.parse::<i64>().map(Some).map_err(|_|"invalid native integer string".into()),
        Some(JsonValue::Number(_,raw))=>raw.parse::<i64>().map(Some).map_err(|_|"invalid native integer".into()),
        _=>Err("invalid native integer type".into()),
    }
}
