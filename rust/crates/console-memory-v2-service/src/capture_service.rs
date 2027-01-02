//! Authenticated, explicitly enabled isolated host snapshot service.
//!
//! A trusted host adapter PUSHES a bounded snapshot. The service never opens a
//! client-supplied file path, discovers sessions, starts hosts or changes collectors.
use console_memory_v2::compat::{CompatCaller, HttpResponse};
use console_memory_v2::host_capture_adapter::{
    CaptureOptions, CaptureRequest, IsolatedHostCaptureAdapter, MachineEnvelopeEvidence, PushedSnapshot, snapshot_sha256,
};
use console_memory_v2::lane4_host_capture::{get_host_file_state, HostCaptureConfig, HostKind};
use console_memory_v2::recall_service_scope;
use console_memory_v2::zstd_frames::DecodeLimits;
use console_memory_v2::{MemoryError, MemoryStore, Result as MemResult, FORMAL_ACTIVATION_BEIJING_MS};
use rusqlite::{params, OptionalExtension};
use std::fs::{File,OpenOptions};
use serde::Deserialize;
use serde_json::{json, Value};

pub const ENABLE_ENV: &str = "UC_MEMORY_V2_ENABLE_ISOLATED_HOST_CAPTURE";
const MAX_INPUT_BYTES: usize = console_memory_v2::host_capture_adapter::PUSH_MAX_RAW_BYTES;
const MAX_OUTPUT_BYTES: usize = console_memory_v2::host_capture_adapter::PUSH_MAX_DECODED_BYTES;
pub const MAX_CAPTURE_ENVELOPE_BYTES:usize=24*1024*1024;
use base64::Engine;
const SNAPSHOT_TOOL: &str = "memory_host_capture_snapshot";
const STATUS_TOOL: &str = "memory_host_capture_status";
pub const SNAPSHOT_PATH: &str = "/v2/capture/host-snapshot";
const STATUS_PATH: &str = "/v2/capture/host-status";

/// Disabled by default. Enabling this on an isolated fixed-principal service
/// is an operator decision, not a caller-controlled argument.
pub fn enabled() -> bool {
    std::env::var(ENABLE_ENV).as_deref() == Ok("1")
}

#[derive(Clone)]
pub struct CaptureCaller {
    member: String,
    workspace: String,
    enabled: bool,
    bound_host: Option<String>,
}
impl CaptureCaller {
    pub fn stdio(caller: &CompatCaller) -> Self {
        let (m,w,write) = caller.trusted_identity();
        Self { member:m.into(),workspace:w.into(),enabled:enabled() && write,bound_host:None }
    }
    pub(crate) fn allows_large_envelope(&self)->bool{self.enabled}
    pub fn validated_advertisement(&self,store:&MemoryStore)->Self{
        let mut copy=self.clone();
        if copy.clone().canonical_for_store(store).is_err(){copy.enabled=false;}
        copy
    }
    pub fn canonical_for_store(mut self,store:&MemoryStore)->MemResult<Self>{
        self.workspace=recall_service_scope::canonical_fixed_workspace(store,&self.member,&self.workspace)?;
        Ok(self)
    }
    pub(crate) fn principal(caller:&CompatCaller,host:Option<&str>)->Self{
        let mut c=Self::stdio(caller);c.enabled &= host.is_some();c.bound_host=host.map(str::to_string);c
    }
    fn check_host(&self,host:&str)->MemResult<()>{
        if self.bound_host.as_deref().is_some_and(|h|h!=host){return Err(deny("capture host does not match authenticated principal"))}Ok(())
    }
    pub fn http(caller: &CompatCaller, config: &crate::ServiceConfig) -> Self {
        let mut c=Self::stdio(caller);
        // A header-overridden scope is not a host identity. HTTP requires a
        // nonempty configured bearer token and a fixed writer principal.
        c.enabled &= config.auth_token.as_ref().is_some_and(|x| !x.trim().is_empty())
            && c.member == config.caller_policy.member && c.workspace == config.caller_policy.workspace;
        c
    }
}

#[derive(Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct Evidence {
    line: usize,
    record_sha256: String,
    envelope: String,
    evidence_ref: String,
}
#[derive(Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct SnapshotArgs {
    host: String,
    session_id: String,
    source_id: String,
    encoding: String,
    snapshot_text: Option<String>,
    snapshot_bytes: Option<Vec<u8>>,
    snapshot_base64: Option<String>,
    expected_cwd: Option<String>,
    #[serde(default)]
    machine_evidence: Vec<Evidence>,
}
#[derive(Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct StatusArgs { host:String, session_id:String, source_id:String }

fn invalid(s: impl Into<String>) -> MemoryError { MemoryError::InvalidArgument(s.into()) }
fn deny(s: impl Into<String>) -> MemoryError { MemoryError::Forbidden(s.into()) }

fn validate_id(value:&str)->MemResult<()> {
    if value.is_empty() || value.len()>256 || !value.bytes().all(|b|
        b.is_ascii_alphanumeric() || matches!(b,b'_'|b'-'|b'.'|b':')) {
        return Err(invalid("source/session IDs must be nonempty opaque tokens"));
    }
    Ok(())
}
fn host_kind(host:&str)->MemResult<HostKind> {
    match host {
        "codex"=>Ok(HostKind::Codex),
        "antigravity"=>Ok(HostKind::Antigravity),
        "dsh"=>Ok(HostKind::DeepSeekHarness),
        _=>Err(invalid("unknown host")),
    }
}

fn init(store:&MemoryStore)->MemResult<()> {
    store.transcript().execute_batch(
        "CREATE TABLE IF NOT EXISTS lane4_pushed_capture_binding (
          host TEXT NOT NULL, source_id TEXT NOT NULL, member TEXT NOT NULL,
          workspace TEXT NOT NULL, session_id TEXT NOT NULL, encoding TEXT NOT NULL,
          expected_cwd TEXT, receipt TEXT,
          PRIMARY KEY(host,member,workspace,session_id),
          UNIQUE(host,source_id)
        );
        CREATE TABLE IF NOT EXISTS lane4_pushed_capture_pending(
          host TEXT NOT NULL, member TEXT NOT NULL, workspace TEXT NOT NULL, session_id TEXT NOT NULL,
          snapshot_sha256 TEXT NOT NULL, evidence_sha256 TEXT NOT NULL,
          PRIMARY KEY(host,member,workspace,session_id)
        );"
    )?;
    Ok(())
}
fn bind(store:&MemoryStore,c:&CaptureCaller,h:&str,sid:&str,source:&str,encoding:&str,cwd:Option<&str>,sh:&str,eh:&str)->MemResult<()> {
    init(store)?;
    console_memory_v2::lane4_host_capture::init_lane4_capture_tables(store)?;
    let continuation:Option<(String,String,Option<String>,String,String)>=store.transcript().query_row(
        "SELECT source_id,encoding,expected_cwd,first_snapshot_sha256,first_evidence_sha256 FROM lane4_verified_continuation_binding
         WHERE host=?1 AND member=?2 AND workspace=?3 AND session_id=?4 AND consumed=0",
        params![h,c.member,c.workspace,sid],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional()?;
    if let Some((old,enc,old_cwd,old_sh,old_eh))=&continuation {
        if old!=source||enc!=encoding||old_cwd.as_deref()!=cwd||old_sh!=sh||old_eh!=eh {
            return Err(MemoryError::Conflict("first capture differs from verified migration continuation manifest".into()));
        }
    }
    let row:Option<(String,String,Option<String>)>=store.transcript().query_row(
        "SELECT source_id,encoding,expected_cwd FROM lane4_pushed_capture_binding
         WHERE host=?1 AND member=?2 AND workspace=?3 AND session_id=?4",
        params![h,c.member,c.workspace,sid], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))
    ).optional()?;
    if let Some((old,enc,old_cwd))=row {
        if old!=source || enc!=encoding || old_cwd.as_deref()!=cwd {
            return Err(MemoryError::Conflict("source identity or metadata differs from fixed session binding".into()));
        }
        return Ok(())
    }
    let prior:i64=store.transcript().query_row("SELECT COUNT(*) FROM formal_capture_sources WHERE host=?1 AND member=?2 AND workspace=?3 AND session_id=?4",
        params![h,c.member,c.workspace,sid],|r|r.get(0))?;
    if prior>0 && continuation.is_none() {
        return Err(MemoryError::Conflict("existing migrated sources require an explicit verified continuation manifest".into()));
    }
    // INSERT OR IGNORE protects against both scope/session and source-ID
    // collisions between independently running stdio service instances.
    let n=store.transcript().execute(
        "INSERT OR IGNORE INTO lane4_pushed_capture_binding
         (host,source_id,member,workspace,session_id,encoding,expected_cwd)
         VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![h,source,c.member,c.workspace,sid,encoding,cwd]
    )?;
    if n!=1 { return Err(MemoryError::Conflict("capture source binding conflicts".into())); }
    Ok(())
}
/// One process-independent capture writer per isolated store. A crashed
/// process releases the OS lock; a stale file alone is not a lock lease.
/// No host-controlled path is used, and junctions/symlinks are rejected.
fn capture_lock(store:&MemoryStore)->MemResult<File>{
    let path=store.root().join("lane4-pushed-capture.lock");
    let is_link=|m:&std::fs::Metadata| {
        #[cfg(windows)] {use std::os::windows::fs::MetadataExt; if m.file_attributes() & 0x400 != 0 {return true;}}
        m.file_type().is_symlink()
    };
    match std::fs::symlink_metadata(&path) {
        Ok(m) if is_link(&m) || !m.is_file()=>return Err(deny("capture lock is not a regular file")),
        Err(e) if e.kind()!=std::io::ErrorKind::NotFound=>return Err(e.into()),
        _=>{}
    }
    let mut options=OpenOptions::new();options.create(true).read(true).write(true).truncate(false);
    #[cfg(windows)] {use std::os::windows::fs::OpenOptionsExt;options.custom_flags(0x0020_0000);}
    let f=options.open(path)?;
    let m=f.metadata()?;
    if is_link(&m)||!m.is_file(){return Err(deny("capture lock is not a regular file"));}
    f.try_lock().map_err(|_|MemoryError::Conflict("capture writer already active".into()))?;
    Ok(f)
}
// Compare only durable capture metadata (not source bodies) to determine
// whether a rejected first attempt created any formal source state.
fn capture_state(store:&MemoryStore,c:&CaptureCaller,h:HostKind,sid:&str)->MemResult<(Option<i64>,Option<i64>,i64,i64,i64,i64,Option<i64>)>{
    let cursor=store.capture_cursor(h.as_str(),&c.member,&c.workspace,sid)?;
    let (n,a,b,d):(i64,i64,i64,i64)=store.transcript().query_row(
        "SELECT COUNT(*),COALESCE(SUM(source_status='active'),0),
         COALESCE(SUM(source_status='superseded'),0),COALESCE(MAX(transcript_internal_id),0)
         FROM formal_capture_sources WHERE host=?1 AND member=?2 AND workspace=?3 AND session_id=?4",
        params![h.as_str(),c.member,c.workspace,sid],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
    let file=get_host_file_state(store,h,&c.member,&c.workspace,sid)?;
    Ok((cursor.committed_offset,cursor.pending_offset,n,a,b,d,file.map(|f|f.committed_byte_offset)))
}
fn stage_plan(store:&MemoryStore,c:&CaptureCaller,h:&str,sid:&str,sh:&str,eh:&str)->MemResult<()> {
    store.transcript().execute(
      "INSERT OR IGNORE INTO lane4_pushed_capture_pending(host,member,workspace,session_id,snapshot_sha256,evidence_sha256)
       VALUES(?1,?2,?3,?4,?5,?6)",params![h,c.member,c.workspace,sid,sh,eh])?;
    let old:(String,String)=store.transcript().query_row(
      "SELECT snapshot_sha256,evidence_sha256 FROM lane4_pushed_capture_pending
       WHERE host=?1 AND member=?2 AND workspace=?3 AND session_id=?4",
      params![h,c.member,c.workspace,sid],|r|Ok((r.get(0)?,r.get(1)?)))?;
    if old.0!=sh || old.1!=eh { return Err(MemoryError::Conflict("a different snapshot is pending; exact retry required".into())); }
    Ok(())
}
fn abandon_unchanged_plan(store:&MemoryStore,c:&CaptureCaller,h:&str,sid:&str)->MemResult<()> {
    store.transcript().execute("DELETE FROM lane4_pushed_capture_pending WHERE host=?1 AND member=?2 AND workspace=?3 AND session_id=?4",
        params![h,c.member,c.workspace,sid])?;
    Ok(())
}
/// A legacy path-keyed row for the same capture session cannot be
/// silently duplicated in the canonical WS bucket. Reconcile it offline.
fn reject_existing_alias_bucket(store:&MemoryStore,c:&CaptureCaller,host:&str,session:&str)->MemResult<()> {
    init(store)?;
    console_memory_v2::lane4_host_capture::init_lane4_capture_tables(store)?;
    let mut stmt=store.transcript().prepare(
        "SELECT workspace FROM formal_capture_sources WHERE host=?1 AND member=?2 AND session_id=?3 AND workspace<>?4
         UNION SELECT workspace FROM lane4_pushed_capture_binding WHERE host=?1 AND member=?2 AND session_id=?3 AND workspace<>?4
         UNION SELECT workspace FROM lane4_host_file_state WHERE host=?1 AND member=?2 AND session_id=?3 AND workspace<>?4
         UNION SELECT workspace FROM lane4_verified_continuation_binding WHERE host=?1 AND member=?2 AND session_id=?3 AND workspace<>?4")?;
    let rows=stmt.query_map(params![host,c.member,session,c.workspace],|r|r.get::<_,String>(0))?;
    for row in rows {
        let old=row?;
        match recall_service_scope::canonical_fixed_workspace(store,&c.member,&old){
            Ok(canonical) if canonical!=c.workspace=>{},
            _=>return Err(MemoryError::Conflict("existing capture session has equivalent or unverified workspace bucket; offline reconciliation required".into())),
        }
    }
    Ok(())
}
fn ensure_access(c:&CaptureCaller,store:&MemoryStore)->MemResult<recall_service_scope::ScopeGuard> {
    if !c.enabled { return Err(deny("isolated host capture is disabled or caller not authorized")); }
    recall_service_scope::enter(store,&c.member,&c.workspace)
}
fn snapshot(store:&mut MemoryStore,c:&CaptureCaller,args:SnapshotArgs)->MemResult<Value> {
    if !c.enabled {return Err(deny("isolated host capture is disabled or caller not authorized"));}
    let canonical=c.clone().canonical_for_store(store)?;let c=&canonical;
    let _scope=ensure_access(c,store)?;
    let _capture_lock=capture_lock(store)?;
    c.check_host(&args.host)?;
    let h=host_kind(&args.host)?;
    validate_id(&args.session_id)?; validate_id(&args.source_id)?;
    reject_existing_alias_bucket(store,c,&args.host,&args.session_id)?;
    let (bytes,ext)=match (args.encoding.as_str(),args.snapshot_text,args.snapshot_bytes,args.snapshot_base64) {
        ("jsonl",Some(t),None,None)=>(t.into_bytes(),"jsonl"),
        ("jsonl",None,Some(v),None)=>(v,"jsonl"),
        ("zstd",None,Some(v),None) if h!=HostKind::Antigravity=>(v,"jsonl.zstd"),
        (encoding,None,None,Some(b64)) if encoding=="jsonl"||(encoding=="zstd"&&h!=HostKind::Antigravity)=>{
            if b64.len()>4*MAX_INPUT_BYTES.div_ceil(3){return Err(invalid("base64 snapshot exceeds capture limits"))}
            let bytes=base64::engine::general_purpose::STANDARD.decode(b64).map_err(|_|invalid("snapshotBase64 invalid"))?;
            (bytes,if encoding=="jsonl"{"jsonl"}else{"jsonl.zstd"})
        },
        _=>return Err(invalid("encoding requires exactly one appropriate snapshot payload")),
    };
    if bytes.len()>MAX_INPUT_BYTES || args.machine_evidence.len()>4096 {
        return Err(invalid("snapshot exceeds capture service limits"));
    }
    if args.expected_cwd.as_ref().is_some_and(|x| x.trim().is_empty() || x.len()>4096) {
        return Err(invalid("expectedCwd invalid"));
    }
    // Scope is not supplied by request. Source and encoding are immutable within
    // each binding, and these IDs never form filesystem paths.
    let mut evidence:Vec<_>=args.machine_evidence.into_iter().map(|e| MachineEnvelopeEvidence{
        line:e.line,record_sha256:e.record_sha256,envelope:e.envelope,evidence_ref:e.evidence_ref,
    }).collect();
    evidence.sort_by_key(|e|e.line);
    let evidence_json=json!(evidence.iter().map(|e|json!([e.line,e.record_sha256,e.envelope,e.evidence_ref])).collect::<Vec<_>>()).to_string();
    let snapshot_hash=snapshot_sha256(&bytes);
    let evidence_hash=snapshot_sha256(evidence_json.as_bytes());
    bind(store,c,&args.host,&args.session_id,&args.source_id,&args.encoding,args.expected_cwd.as_deref(),&snapshot_hash,&evidence_hash)?;
    let before=capture_state(store,c,h,&args.session_id)?;
    stage_plan(store,c,&args.host,&args.session_id,&snapshot_hash,&evidence_hash)?;
    let source=PushedSnapshot {identity:format!("pushed:{}:{}",args.host,args.source_id),bytes};
    let adapter=IsolatedHostCaptureAdapter::with_source(source).with_limits(DecodeLimits{
        max_input_bytes:MAX_INPUT_BYTES,max_output_bytes:MAX_OUTPUT_BYTES,max_frames:16_384,max_window_log:24,
    });
    let request=CaptureRequest{
       relative_path:format!("snapshot.{ext}"),
       config:HostCaptureConfig{host:h,member:c.member.clone(),workspace:c.workspace.clone(),session_id:args.session_id.clone(),
          freeze_cutoff_ms:None,fail_after_n_ingests:None},
       options:CaptureOptions{expected_cwd:args.expected_cwd,include_related_sessions:false},
    };
    let now=recall_service_scope::now_ms(store);
    let report=match adapter.capture_verified(store,&request,now,&evidence) {
        Ok(r)=>r,
        Err(e)=>{
            // Retain the exact pending plan after an interrupted durable write.
            // A validation failure on an unchanged store may be corrected.
            if matches!(e,MemoryError::InvalidArgument(_)|MemoryError::Forbidden(_)|MemoryError::Conflict(_))
                && capture_state(store,c,h,&args.session_id)? == before
                && before.0==before.1 {
                abandon_unchanged_plan(store,c,&args.host,&args.session_id)?;
            }
            return Err(e)
        }
    };
    let scan=report.scan.as_ref().map(|s| json!({
        "newIngested":s.new_ingested,"replayed":s.replayed,"superseded":s.superseded,
        "filteredNoise":s.filtered_noise,"partialBytesDeferred":s.partial_bytes_deferred,
        "truncated":s.truncated,"rewritten":s.rewritten,"branchSwitched":s.branch_switched,
        "needsReview":s.needs_review,"committedStreamByteOffset":s.committed_byte_offset,
        "monotonicCursorOffset":s.monotonic_cursor_offset
    }));
    let cursor=store.capture_cursor(&args.host,&c.member,&c.workspace,&args.session_id)?;
    let out=json!({
        "ok":true,"host":args.host,"sourceId":args.source_id,"sessionId":args.session_id,
        "snapshotSha256":snapshot_hash,"evidenceSha256":evidence_hash,
        "activationCutoffMs":FORMAL_ACTIVATION_BEIJING_MS,
        "scan":scan,"skippedReason":report.skipped_reason,
        "compressed":report.compressed,"sourceBytes":report.source_bytes,"decodedBytes":report.decoded_bytes,
        "completeDecodedOffset":report.decoded_bytes-report.incomplete_line_bytes,
        "committedDecodedOffset":report.scan.as_ref().map(|_|report.decoded_bytes-report.incomplete_line_bytes),
        "compressedOffsetIsFrameBoundaryOnly":report.compressed,
        "completeCompressedOffset":report.complete_compressed_offset,"incompleteCompressedBytes":report.incomplete_compressed_bytes,
        "incompleteLineBytes":report.incomplete_line_bytes,"zstdFrames":report.zstd_frames,
        "inheritedEventsFiltered":report.inherited_events_filtered,
        "formalCommittedCursor":cursor.committed_offset,"formalPendingCursor":cursor.pending_offset,
        "streamCoordinateKind":if report.compressed {"normalized_or_decoded_jsonl"} else {"original_or_normalized_jsonl"},
        "liveHostWiring":false
    });
    let tx=store.transcript().unchecked_transaction()?;
    tx.execute(
        "UPDATE lane4_pushed_capture_binding SET receipt=?1 WHERE host=?2 AND member=?3 AND workspace=?4 AND session_id=?5",
        params![out.to_string(),args.host,c.member,c.workspace,args.session_id],
    )?;
    if report.scan.is_some() {
        tx.execute("UPDATE lane4_verified_continuation_binding SET consumed=1 WHERE host=?1 AND member=?2 AND workspace=?3 AND session_id=?4 AND consumed=0",
            params![args.host,c.member,c.workspace,args.session_id])?;
    }
    tx.execute("DELETE FROM lane4_pushed_capture_pending WHERE host=?1 AND member=?2 AND workspace=?3 AND session_id=?4",
       params![args.host,c.member,c.workspace,args.session_id])?;
    tx.commit()?;
    Ok(out)
}
fn status(store:&MemoryStore,c:&CaptureCaller,args:StatusArgs)->MemResult<Value> {
    if !c.enabled {return Err(deny("isolated host capture is disabled or caller not authorized"));}
    let canonical=c.clone().canonical_for_store(store)?;let c=&canonical;
    let _scope=ensure_access(c,store)?;
    let _capture_lock=capture_lock(store)?;
    c.check_host(&args.host)?;
    let h=host_kind(&args.host)?;
    validate_id(&args.session_id)?; validate_id(&args.source_id)?;
    reject_existing_alias_bucket(store,c,&args.host,&args.session_id)?;
    init(store)?;
    let row:Option<(String,Option<String>)>=store.transcript().query_row(
        "SELECT source_id,receipt FROM lane4_pushed_capture_binding
         WHERE host=?1 AND member=?2 AND workspace=?3 AND session_id=?4",
        params![args.host,c.member,c.workspace,args.session_id], |r| Ok((r.get(0)?,r.get(1)?))
    ).optional()?;
    let Some((source,receipt))=row else {return Err(MemoryError::NotFound("capture source not found in this scope".into()))};
    if source!=args.source_id { return Err(MemoryError::NotFound("capture source not found in this scope".into())); }
    let file=get_host_file_state(store,h,&c.member,&c.workspace,&args.session_id)?;
    let cursor=store.capture_cursor(&args.host,&c.member,&c.workspace,&args.session_id)?;
    let pending:Option<(String,String)>=store.transcript().query_row(
        "SELECT snapshot_sha256,evidence_sha256 FROM lane4_pushed_capture_pending WHERE host=?1 AND member=?2 AND workspace=?3 AND session_id=?4",
        params![args.host,c.member,c.workspace,args.session_id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    Ok(json!({"ok":true,"sourceId":source,"host":args.host,"sessionId":args.session_id,
       "pendingPlan":pending.map(|(s,e)|json!({"snapshotSha256":s,"evidenceSha256":e})),
       "lastReceipt":receipt.map(|x|serde_json::from_str::<Value>(&x)).transpose().map_err(|_|MemoryError::Conflict("invalid stored receipt".into()))?,
       "committedStreamByteOffset":file.as_ref().map(|f|f.committed_byte_offset),
       "formalCommittedCursor":cursor.committed_offset,"formalPendingCursor":cursor.pending_offset,
       "needsReview":file.as_ref().map(|f|f.needs_review)}))
}
fn run_raw(store:&mut MemoryStore,c:&CaptureCaller,name:&str,raw:&str)->MemResult<Value>{
    if !c.enabled {return Err(deny("isolated host capture not authorized"));}
    match name {
        SNAPSHOT_TOOL=>snapshot(store,c,serde_json::from_str(raw).map_err(|_|invalid("invalid snapshot arguments"))?),
        STATUS_TOOL=>status(store,c,serde_json::from_str(raw).map_err(|_|invalid("invalid status arguments"))?),
        _=>Err(invalid("unknown capture operation")),
    }
}
fn error_value(err:MemoryError)->(u16,Value){
    let (status,code)=match err {
        MemoryError::InvalidArgument(_)=>(400,"bad-args"),
        MemoryError::Forbidden(_)=>(403,"forbidden"),
        MemoryError::NotFound(_)=>(404,"not-found"),
        MemoryError::Conflict(_)=>(409,"conflict"),
        MemoryError::ContentReadBlocked(_)|MemoryError::AllocatorUnsafe(_)=>(503,"unsafe"),
        _=>(500,"internal")
    };
    // Never expose snapshot bodies, source paths, evidence text, or database errors.
    (status,json!({"ok":false,"code":code,"error":"host capture request rejected; no cursor confirmation from this operation"}))
}
fn http(status:u16,value:Value)->HttpResponse{
    HttpResponse{status,content_type:"application/json; charset=utf-8",body:value.to_string(),allow:None}
}
fn rpc_result(id:Value,result:MemResult<Value>)->String{
    let (v,is_error)=match result{Ok(v)=>(v,false),Err(e)=>(error_value(e).1,true)};
    json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":v.to_string()}],
        "structuredContent":v,"isError":is_error}}).to_string()
}
/// Intercept only host capture tools; notifications never perform writes.
pub fn intercept_mcp(store:&mut MemoryStore,c:&CaptureCaller,raw:&str)->Option<Option<String>> {
    let v:Value=serde_json::from_str(raw).ok()?;
    if v.get("jsonrpc").and_then(Value::as_str)!=Some("2.0")||v.get("method").and_then(Value::as_str)!=Some("tools/call"){return None;}
    let p=v.get("params")?.as_object()?;
    let outer=p.get("name")?.as_str()?;
    let (name,args)=if outer=="memory_call" {
        let i=p.get("arguments")?.as_object()?;
        (i.get("tool")?.as_str()?,i.get("args"))
    } else {(outer,p.get("arguments"))};
    if !matches!(name,SNAPSHOT_TOOL|STATUS_TOOL){return None;}
    let Some(id)=v.get("id") else {return Some(None)};
    if console_memory_v2::lane4_json::parse_json(raw).is_err() {
        return Some(Some(rpc_result(id.clone(), Err(invalid("ambiguous capture RPC JSON")))));
    }
    if !(id.is_string()||id.is_number()||id.is_null())||p.keys().any(|k| !matches!(k.as_str(),"name"|"arguments"|"_meta")){
        return Some(Some(json!({"jsonrpc":"2.0","id":null,"error":{"code":-32602,"message":"invalid capture request"}}).to_string()));
    }
    if outer=="memory_call" && p.get("arguments")?.as_object()?.keys().any(|k|!matches!(k.as_str(),"tool"|"args")){
        return Some(Some(rpc_result(id.clone(),Err(invalid("unsupported capture wrapper argument")))));
    }
    let result=match args {Some(a)=>run_raw(store,c,name,&a.to_string()),None=>Err(invalid("missing capture arguments"))};
    Some(Some(rpc_result(id.clone(),result)))
}
pub fn handle_http(store:&mut MemoryStore,c:&CaptureCaller,method:&str,target:&str,raw:&str)->Option<HttpResponse>{
    let path=target.split('?').next().unwrap_or(target);
    if matches!(path,"/mcp"|"/v2/mcp") && method.eq_ignore_ascii_case("POST") {
        return intercept_mcp(store,c,raw).map(|r|match r {
            Some(body)=>HttpResponse{status:200,content_type:"application/json; charset=utf-8",body,allow:None},
            None=>HttpResponse{status:204,content_type:"application/json; charset=utf-8",body:String::new(),allow:None}
        });
    }
    let name=match path { SNAPSHOT_PATH=>SNAPSHOT_TOOL,STATUS_PATH=>STATUS_TOOL,_=>return None };
    if !method.eq_ignore_ascii_case("POST") {let mut r=http(405,json!({"ok":false,"code":"method-not-allowed"}));r.allow=Some("POST".into());return Some(r)}
    if target!=path {return Some(http(400,json!({"ok":false,"code":"bad-args"})))}
    Some(match run_raw(store,c,name,raw){Ok(v)=>http(200,v),Err(e)=>{let (s,v)=error_value(e);http(s,v)}})
}
pub fn augment_tools_list(c:&CaptureCaller,input:&str,output:String)->String{
    if !c.enabled {return output;}
    let Ok(req)=serde_json::from_str::<Value>(input) else{return output};
    if req.get("method").and_then(Value::as_str)!=Some("tools/list"){return output;}
    let Ok(mut out)=serde_json::from_str::<Value>(&output) else{return output};
    let Some(list)=out.get_mut("result").and_then(|r|r.get_mut("tools")).and_then(Value::as_array_mut) else{return output};
    let base=json!({"host":{"enum":["codex","antigravity","dsh"]},"sourceId":{"type":"string"},"sessionId":{"type":"string"}});
    let mut props=base.clone();
    props["encoding"]=json!({"enum":["jsonl","zstd"]});
    props["snapshotText"]=json!({"type":"string"});
    props["snapshotBase64"]=json!({"type":"string","description":"Canonical RFC4648 base64, preferred for large native snapshots"});
    props["snapshotBytes"]=json!({"type":"array","items":{"type":"integer","minimum":0,"maximum":255}});
    props["expectedCwd"]=json!({"type":"string"});
    props["machineEvidence"]=json!({"type":"array","items":{"type":"object","properties":{
       "line":{"type":"integer","minimum":1},"recordSha256":{"type":"string"},"envelope":{"type":"string"},"evidenceRef":{"type":"string"}},
       "required":["line","recordSha256","envelope","evidenceRef"],"additionalProperties":false}});
    list.push(json!({"name":SNAPSHOT_TOOL,"description":"Push bounded isolated host snapshot; explicit collector only, no filesystem paths or live host access",
      "inputSchema":{"type":"object","properties":props,"required":["host","sourceId","sessionId","encoding"],"additionalProperties":false}}));
    list.push(json!({"name":STATUS_TOOL,"description":"Read scoped isolated host capture cursor and receipt",
       "inputSchema":{"type":"object","properties":base,"required":["host","sourceId","sessionId"],"additionalProperties":false}}));
    out.to_string()
}

