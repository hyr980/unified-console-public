//! Offline migration runner: explicit copied source manifest, no daemon/MCP.
use crate::lane4_legacy_migration::{
    migrate_legacy_sqlite, reconcile_legacy_migration_deep, LegacyGapKey, MigrationPolicy,
    VerifiedLegacyMemoScopePolicy, VerifiedLegacyTxOrigin, VerifiedLegacyWorkspaceBinding, VerifiedLegacyTxTime,
};
use crate::{Clock, MemoryStore, UtteranceOrigin, CORE_FILE, RUNTIME_FILE, TRANSCRIPT_FILE};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    sync::Arc,
};
type R<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const COPY_MARKER: &str = ".uc-r2-source-copy.json";
const RUN_MARKER: &str = ".uc-r2-run.json";
const ANCHOR_MARKER: &str = ".uc-r2-anchor.json";
const RECEIPT: &str = "migration-receipt.json";
const SCHEMA: u32 = 1;
#[derive(Debug)]
struct OfflineClock(i64);
impl Clock for OfflineClock {
    fn now_ms(&self) -> i64 {
        self.0
    }
}
fn err(s: impl Into<String>) -> Box<dyn std::error::Error> {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, s.into()).into()
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationPlan {
    pub schema_version: u32,
    pub plan_id: String,
    pub migration_now_ms: i64,
    pub freeze_cutoff_ms: Option<i64>,
    pub batch_size: usize,
    pub sources: Vec<Source>,
    #[serde(default)]
    pub workspaces: Vec<Workspace>,
    #[serde(default)]
    pub workspace_bindings: Vec<Binding>,
    #[serde(default)]
    pub origins: Vec<Origin>,
    #[serde(default)]
    pub known_missing_links: Vec<Link>,
    #[serde(default)]
    pub approved_read_gaps: Vec<ReadGap>,
    #[serde(default)]
    pub approved_relation_gaps: Vec<Link>,
    #[serde(default)]
    pub approved_unknown_origins: Vec<UnknownOrigin>,
    #[serde(default)]
    pub continuation_proofs: Vec<CursorProof>,
    #[serde(default)]
    pub maintenance_registrations: Vec<MaintenanceRegistration>,
    #[serde(default)]
    pub thermal_proofs: Vec<ThermalProof>,
    #[serde(default)]
    pub thermal_evidence_file: Option<ThermalEvidenceFile>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub label: String,
    pub relative_path: String,
    pub bytes: u64,
    pub sha256: String,
    pub expected_tables: Vec<TableCount>,
    #[serde(default)]
    pub acknowledged_unmapped_tables: Vec<UnmappedTable>,
    #[serde(default)]
    pub routes: Vec<Route>,
    #[serde(default)]
    pub legacy_handover_source: bool,
    #[serde(default)]
    pub handover_scope_evidence_ref:Option<String>,
    #[serde(default)]
    pub shared_scope_evidence_ref: Option<String>,
    #[serde(default)]
    pub shared_event_scope_evidence_ref: Option<String>,
    #[serde(default)]
    pub legacy_item_lifecycle_evidence_ref: Option<String>,
    #[serde(default)]
    pub memo_scope_policy: Option<MemoScopePolicyInput>,
    #[serde(default)]
    pub native_history_evidence_ref: Option<String>,
    #[serde(default)]
    pub native_history_approved_missing_versions:BTreeMap<String,String>,
    #[serde(default = "yes")]
    pub rewrite_body_refs: bool,
    #[serde(default)]
    pub merges: Vec<Merge>,
    #[serde(default)]
    pub corrections: Vec<Correction>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoScopePolicyInput {
    pub kind: String,
    pub source_owner_member: Option<String>,
    pub evidence_ref: String,
}
fn yes() -> bool {
    true
}
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct TableCount {
    pub table: String,
    pub rows: u64,
}
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct UnmappedTable {
    pub table: String,
    pub rows: u64,
    pub reason: String,
    pub evidence_ref: String,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub table: String,
    pub source_labels: Vec<String>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Merge {
    pub source_table: String,
    pub old_id: String,
    pub canonical_table: String,
    pub canonical_old_id: String,
    pub evidence_ref: String,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Correction {
    pub source_table: String,
    pub old_id: String,
    pub corrected_body: String,
    pub reason: String,
    pub evidence_ref: String,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workspace {
    pub key: String,
    pub abs_path: String,
    pub display_name: String,
    pub owner: String,
    pub members: Vec<String>,
    pub evidence_ref: String,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub source_db: String,
    pub legacy_workspace: String,
    pub workspace_key: String,
    pub evidence_ref: String,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    pub source_db: String,
    pub old_id: String,
    pub source_uid: String,
    pub body_sha256: String,
    pub origin: String,
    pub evidence_ref: String,
    pub host_source_version: Option<String>,
    pub source_offset: Option<i64>,
    pub raw_only: bool,
    pub verified_event_time_ms:Option<i64>,
    pub legacy_event_time_ms:Option<i64>,
    pub time_evidence_ref:Option<String>,
    pub source_time_source:Option<String>,
    pub verified_source_role:Option<String>,
    pub verified_source_sequence:Option<i64>,
}
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct Link {
    pub source_db: String,
    pub source_table: String,
    pub src_kind: String,
    pub src_old_id: String,
    pub dst_kind: String,
    pub dst_old_id: String,
    pub rel_kind: String,
}
impl Link {
    fn tuple(&self) -> LegacyGapKey {
        (
            self.source_db.clone(),
            self.source_table.clone(),
            self.src_kind.clone(),
            self.src_old_id.clone(),
            self.dst_kind.clone(),
            self.dst_old_id.clone(),
            self.rel_kind.clone(),
        )
    }
}
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct ReadGap {
    pub source_db: String,
    pub source_table: String,
    pub old_id: String,
    pub projection_kind: String,
}
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct UnknownOrigin {
    pub source_db: String,
    pub old_id: String,
    pub source_uid: String,
    pub body_sha256: String,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CursorProof {
    pub host: String,
    pub member: String,
    pub workspace_key: String,
    pub session_id: String,
    pub committed_offset: i64,
    pub evidence_ref: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CopyMarker {
    schema_version: u32,
    plan_id: String,
    manifest_sha256: String,
    source_copy: bool,
}
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct RunMarker {
    schema_version: u32,
    plan_id: String,
    manifest_sha256: String,
    source_root: String,
    dest_root: String,
    anchor_root: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Validate,
    Apply,
    Resume,
    Reconcile,
}
impl Mode {
    pub fn parse(s: &str) -> R<Self> {
        match s {
            "validate" => Ok(Self::Validate),
            "apply" => Ok(Self::Apply),
            "resume" => Ok(Self::Resume),
            "reconcile" => Ok(Self::Reconcile),
            _ => Err(err("invalid mode")),
        }
    }
}
pub struct RunnerArgs {
    pub mode: Mode,
    pub plan: PathBuf,
    pub source_root: PathBuf,
    pub dest_root: PathBuf,
    pub anchor_root: PathBuf,
}
#[derive(Serialize)]
struct ReceiptSource {
    label: String,
    source_sha256: String,
    source_bytes: u64,
    rows: usize,
    accounted: usize,
    versions: usize,
    links_resolved: usize,
    known_missing_links: usize,
    business_gaps: usize,
    batch_receipts_sha256: String,
    acknowledged_unmapped_tables: Vec<UnmappedTable>,
}
#[derive(Serialize)]
struct Receipt {
    schema_version: u32,
    target_store_id: String,
    plan_id: String,
    manifest_sha256: String,
    sources: Vec<ReceiptSource>,
    approved_read_gaps: usize,
    approved_relation_gaps: usize,
    approved_unknown_origins: usize,
    continuation_proofs_pending: usize,
    maintenance_registration_count: usize,
    thermal_verified_count: usize,
    thermal_unknown_count: usize,
    cutover_ready: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceRegistration {
    pub source_db: String,
    pub source_table: String,
    pub old_id: String,
    pub source_body_sha1: String,
    pub member: String,
    pub workspace_key: String,
    pub layer: String,
    pub eligibility: String,
    pub evidence_ref: String,
}
fn register_maintenance(
    store: &mut MemoryStore,
    plan: &MigrationPlan,
    caches: &[PathBuf],
    workspaces: &BTreeMap<String, i64>,
    create: bool,
) -> R<usize> {
    use crate::lane2_maint::{get_memory_review_state, init_lane2_maint};
    use crate::Prefix;
    init_lane2_maint(store)?;
    if create {
        store.core().execute_batch("CREATE TABLE IF NOT EXISTS lane2_maint_registration_evidence(memory_internal_id INTEGER PRIMARY KEY, member TEXT NOT NULL, workspace TEXT NOT NULL, layer TEXT NOT NULL, consolidation_eligible INTEGER NOT NULL, evidence_ref TEXT NOT NULL, origin TEXT NOT NULL CHECK(origin IN ('explicit_maintainer','verified_migration')), registered_at_ms INTEGER NOT NULL)")?;
    }
    let mut seen = BTreeSet::new();
    // Validate every requested registration before creating any review state.
    let mut accepted = Vec::new();
    for r in &plan.maintenance_registrations {
        let ix = plan
            .sources
            .iter()
            .position(|s| s.label == r.source_db)
            .ok_or_else(|| err("maintenance source not listed"))?;
        let (iid,hash,legacy_status,target_status,disp):(i64,String,String,String,String)=store.core().query_row(
            "SELECT d.new_internal_id,a.before_sha1,d.legacy_status,d.target_status,d.disposition
             FROM lane4_migration_dispositions d JOIN lane4_migration_audit a ON a.batch_id=d.batch_id AND a.source_db=d.source_db AND a.source_table=d.source_table AND a.old_id=d.old_id
             WHERE d.source_db=?1 AND d.source_table=?2 AND d.old_id=?3 AND d.active=1 AND a.action='migrate_object'",
            rusqlite::params![r.source_db,r.source_table,r.old_id],|x|Ok((x.get(0)?,x.get(1)?,x.get(2)?,x.get(3)?,x.get(4)?)))?;
        let lifecycle = checked_lifecycle_marker(store, iid)?;
        if !seen.insert(iid)
            || !hash.eq_ignore_ascii_case(&r.source_body_sha1)
            || legacy_status != "active"
            || target_status != "active"
            || (disp != "verbatim"
                && !(disp == "corrected"
                    && lifecycle
                        .as_ref()
                        .is_some_and(|(_, s)| s == "verified_corrected")))
        {
            return Err(err(
                "maintenance proof does not match unique active unmodified source",
            ));
        }
        let obj = store
            .get_object(iid)?
            .ok_or_else(|| err("maintenance target object missing"))?;
        if obj.deleted || obj.forgotten {
            return Err(err("maintenance target unavailable"));
        }
        let ws = store
            .get_workspace(
                *workspaces
                    .get(&r.workspace_key)
                    .ok_or_else(|| err("maintenance requires explicitly registered workspace"))?,
            )?
            .display_id;
        let matched:bool=store.core().query_row(
            "SELECT EXISTS(SELECT 1 FROM memory_layer_scope s WHERE s.object_internal_id=?1 AND s.layer=?2 AND s.member=?3 AND s.workspace=?4 AND NOT EXISTS(SELECT 1 FROM lane1_object_archive_state a WHERE a.object_internal_id=s.object_internal_id AND a.archived<>0))",
            rusqlite::params![iid,r.layer,r.member,ws],|x|x.get(0))?;
        if !matched {
            return Err(err("maintenance target scope or archive mismatch"));
        }
        let c = Connection::open_with_flags(immutable_uri(&caches[ix])?, OpenFlags::SQLITE_OPEN_READ_ONLY|OpenFlags::SQLITE_OPEN_URI|OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        let (thermal_heat,thermal_cold):(f64,Option<i64>)=rusqlite::OptionalExtension::optional(store.core().query_row("SELECT heat_ratio,is_cold FROM lane4_migration_thermal_ledger WHERE target_internal_id=?1 AND state='verified'",[iid],|x|Ok((x.get(0)?,x.get(1)?))))?.ok_or_else(||err("maintenance requires verified thermal evidence"))?;
        if lifecycle
            .as_ref()
            .is_some_and(|(_, s)| s == "pending_semantic_review")
        {
            return Err(err("pending semantic ST must be handled by explicit semantic backlog, not auto maintenance"));
        }
        let eligible = match (
            r.source_table.as_str(),
            r.layer.as_str(),
            r.eligibility.as_str(),
            obj.prefix,
        ) {
            ("items", "short_term", "consolidation_candidate", Prefix::St)
            | ("items", "short_term", "review_only", Prefix::St) => {
                let tier: Option<String> =
                    c.query_row("SELECT tier FROM items WHERE id=?1", [&r.old_id], |x| {
                        x.get(0)
                    })?;
                if !lifecycle.as_ref().is_some_and(|(l, _)| l == "short_term")
                    && !tier
                        .as_deref()
                        .is_some_and(|t| matches!(t, "short_term" | "short"))
                {
                    return Err(err("maintenance ST source classification absent"));
                }
                if r.eligibility == "consolidation_candidate" && thermal_heat >= 0.30 {
                    return Err(err("ST consolidation proof is not below threshold"));
                }
                r.eligibility == "consolidation_candidate"
            }
            ("items", "long_term", "verified_hot_review", Prefix::Lt) => {
                let tier: Option<String> =
                    c.query_row("SELECT tier FROM items WHERE id=?1", [&r.old_id], |x| {
                        x.get(0)
                    })?;
                if (!lifecycle.as_ref().is_some_and(|(l, _)| l == "long_term")
                    && !tier
                        .as_deref()
                        .is_some_and(|t| matches!(t, "long_term" | "long" | "dynamic")))
                    || thermal_cold != Some(0)
                {
                    return Err(err(
                        "maintenance LT requires explicit eligible tier and active hot target",
                    ));
                }
                false
            }
            ("episodic_items", "episodic", "review_only", Prefix::Ep) => {
                let formal:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane1_episodic_meta WHERE object_internal_id=?1 AND owner_member=?2 AND is_formal=1)",rusqlite::params![iid,r.member],|x|x.get(0))?;
                if !formal {
                    return Err(err("maintenance formal episodic projection absent"));
                }
                false
            }
            _ => {
                return Err(err(
                    "maintenance evidence has unsupported source/type/eligibility",
                ))
            }
        };
        if let Some(state) = get_memory_review_state(store, iid)? {
            if state.member != r.member
                || state.workspace != ws
                || state.consolidation_eligible != eligible
                || state.consolidation_queued_at_ms
                    != if eligible {
                        Some(plan.migration_now_ms)
                    } else {
                        None
                    }
                || state.consolidated_at_ms.is_some()
                || state.last_reviewed_at_ms.is_some()
                || state.review_count != 0
                || state.needs_review
            {
                return Err(err(
                    "existing maintenance registration differs from offline plan",
                ));
            }
        } else if !create {
            return Err(err("planned maintenance row missing"));
        }
        accepted.push((
            iid,
            r.member.clone(),
            ws,
            eligible,
            r.layer.clone(),
            r.evidence_ref.clone(),
        ));
    }
    // This isolated integration uses the exact maintenance-lane ledger contract.
    // Parent may swap this savepoint body for lane2's authoritative evidence helper.
    store
        .core()
        .execute_batch("SAVEPOINT offline_maintenance_registration")?;
    let result = (|| -> R<()> {
        use rusqlite::OptionalExtension;
        for (iid, member, ws, eligible, layer, evidence) in &accepted {
            let existing:Option<(String,String,String,i64,String,String,i64)>=store.core().query_row("SELECT member,workspace,layer,consolidation_eligible,evidence_ref,origin,registered_at_ms FROM lane2_maint_registration_evidence WHERE memory_internal_id=?1",[iid],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?))).optional()?;
            let expected = (
                member.clone(),
                ws.clone(),
                layer.clone(),
                i64::from(*eligible),
                evidence.clone(),
                "verified_migration".to_owned(),
                plan.migration_now_ms,
            );
            if let Some(existing) = existing {
                if existing != expected || get_memory_review_state(store, *iid)?.is_none() {
                    return Err(err("maintenance evidence mismatch"));
                }
            } else {
                if !create || get_memory_review_state(store, *iid)?.is_some() {
                    return Err(err("maintenance evidence missing or unplanned review row"));
                }
                store.core().execute("INSERT INTO lane2_memory_review_state(memory_internal_id,member,workspace,consolidation_eligible,consolidation_queued_at_ms,created_at_ms,updated_at_ms) VALUES(?1,?2,?3,?4,?5,?6,?6)",rusqlite::params![iid,member,ws,expected.3,eligible.then_some(plan.migration_now_ms),plan.migration_now_ms])?;
                store.core().execute("INSERT INTO lane2_maint_registration_evidence(memory_internal_id,member,workspace,layer,consolidation_eligible,evidence_ref,origin,registered_at_ms) VALUES(?1,?2,?3,?4,?5,?6,'verified_migration',?7)",rusqlite::params![iid,member,ws,layer,expected.3,evidence,plan.migration_now_ms])?;
            }
        }
        let count: i64 = store.core().query_row(
            "SELECT count(*) FROM lane2_maint_registration_evidence",
            [],
            |x| x.get(0),
        )?;
        if count != accepted.len() as i64 {
            return Err(err("unplanned maintenance evidence"));
        }
        Ok(())
    })();
    match result {
        Ok(()) => store
            .core()
            .execute_batch("RELEASE offline_maintenance_registration")?,
        Err(e) => {
            store.core().execute_batch("ROLLBACK TO offline_maintenance_registration; RELEASE offline_maintenance_registration")?;
            return Err(e);
        }
    }
    let total: i64 =
        store
            .core()
            .query_row("SELECT count(*) FROM lane2_memory_review_state", [], |r| {
                r.get(0)
            })?;
    // Native semantic-split children have an atomic, independent provenance
    // ledger and fresh-review witness; they are deliberately not legacy source
    // registrations and must not alter the sealed migration receipt count.
    let split_count = semantic_split::verified_fresh_review_count(store)?;
    if total != accepted.len() as i64 + split_count {
        return Err(err("unplanned maintenance registrations exist"));
    }
    Ok(accepted.len())
}
include!("offline_thermal.inc.rs");
fn require(s: &str) -> R<()> {
    if s.trim().is_empty() || s.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
        return Err(err("empty or invalid plan field"));
    }
    Ok(())
}
fn hash_ok(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
fn unique<T: Ord + Clone>(v: &[T], label: &str) -> R<BTreeSet<T>> {
    let s: BTreeSet<_> = v.iter().cloned().collect();
    if s.len() != v.len() {
        return Err(err(format!("duplicate {label}")));
    }
    Ok(s)
}
fn hex(b: &[u8]) -> String {
    b.iter().map(|v| format!("{v:02x}")).collect()
}
fn hash_bytes(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}
fn hash_file(p: &Path) -> R<(String, u64)> {
    let mut f = File::open(p)?;
    let mut h = Sha256::new();
    let mut b = vec![0; 256 * 1024];
    let mut n = 0;
    loop {
        let a = f.read(&mut b)?;
        if a == 0 {
            break;
        }
        h.update(&b[..a]);
        n += a as u64;
    }
    Ok((hex(&h.finalize()), n))
}
fn reparse(m: &fs::Metadata) -> bool {
    if m.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    false
}
fn no_reparse(p: &Path) -> R<()> {
    for a in p.ancestors() {
        match fs::symlink_metadata(a) {
            Ok(m) if reparse(&m) => return Err(err("symlink/reparse point rejected")),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}
fn component_ok(s: &str) -> bool {
    if s.is_empty()
        || s == "."
        || s == ".."
        || s.ends_with(' ')
        || s.ends_with('.')
        || s.chars()
            .any(|c| c < ' ' || matches!(c, ':' | '/' | '\\' | '*' | '?' | '"' | '<' | '>' | '|'))
    {
        return false;
    }
    let base = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    !["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&base.as_str())
        && !((base.starts_with("COM") || base.starts_with("LPT"))
            && base.len() == 4
            && base.as_bytes()[3].is_ascii_digit())
}
fn relpath(s: &str) -> R<PathBuf> {
    if s.split('/').any(|x| !component_ok(x)) {
        return Err(err("unsafe relative source path"));
    }
    let p = PathBuf::from(s);
    if p.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(err("traversal or absolute source path"));
    }
    Ok(p)
}
fn clean_abs(p: &Path) -> R<()> {
    if !p.is_absolute()
        || p.components()
            .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
    {
        return Err(err("path must be absolute without dot traversal"));
    }
    for c in p.components() {
        if let Component::Normal(n) = c {
            if !n.to_str().is_some_and(component_ok) {
                return Err(err("unsafe absolute path component"));
            }
        }
    }
    #[cfg(windows)]
    {
        if p.to_str()
            .ok_or_else(|| err("non-UTF8 path"))?
            .starts_with(r"\\")
        {
            return Err(err("UNC/device paths rejected"));
        }
    }
    Ok(())
}
fn file_path(p: &Path) -> R<PathBuf> {
    clean_abs(p)?;
    no_reparse(p)?;
    let c = fs::canonicalize(p)?;
    if !c.is_file() {
        return Err(err("expected regular file"));
    }
    Ok(c)
}
fn root_path(p: &Path, must_exist: bool) -> R<PathBuf> {
    clean_abs(p)?;
    no_reparse(p)?;
    let c = if p.exists() {
        let q = fs::canonicalize(p)?;
        if !q.is_dir() {
            return Err(err("root not directory"));
        }
        q
    } else {
        if must_exist {
            return Err(err("required root missing"));
        }
        let par = fs::canonicalize(p.parent().ok_or_else(|| err("root without parent"))?)?;
        if !par.is_dir() {
            return Err(err("root parent not directory"));
        }
        par.join(p.file_name().ok_or_else(|| err("root without name"))?)
    };
    if c.file_name().is_none() || c.parent().is_none() {
        return Err(err("volume root refused"));
    }
    Ok(c)
}
fn key(p: &Path) -> String {
    let s = p.to_string_lossy();
    #[cfg(windows)]
    {
        s.replace('\\', "/").to_lowercase()
    }
    #[cfg(not(windows))]
    {
        s.into_owned()
    }
}
fn inside(a: &Path, b: &Path) -> bool {
    let x = key(a);
    let y = key(b);
    x == y || x.starts_with(&(y.trim_end_matches('/').to_owned() + "/"))
}
fn disjoint(a: &Path, b: &Path) -> bool {
    !inside(a, b) && !inside(b, a)
}
fn no_sealed(p: &Path) -> R<()> {
    for a in p.ancestors() {
        if a.join("A-SEALED").exists() || a.join("B-SEALED").exists() {
            return Err(err("sealed snapshot or descendant refused"));
        }
    }
    Ok(())
}
fn read_json<T: for<'de> Deserialize<'de>>(p: &Path, max: u64) -> R<(T, String)> {
    no_reparse(p)?;
    if !p.is_file() || fs::metadata(p)?.len() > max {
        return Err(err("manifest/marker missing or too large"));
    }
    let b = fs::read(p)?;
    if b.len() as u64 > max {
        return Err(err("manifest exceeded bound"));
    }
    Ok((serde_json::from_slice(&b)?, hash_bytes(&b)))
}
fn write_new<T: Serialize>(p: &Path, v: &T) -> R<()> {
    let b = serde_json::to_vec_pretty(v)?;
    let mut f = OpenOptions::new().create_new(true).write(true).open(p)?;
    f.write_all(&b)?;
    f.sync_all()?;
    Ok(())
}
fn lock(p: &Path) -> R<File> {
    no_reparse(p)?;
    let f = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(p)?;
    f.try_lock().map_err(|_| err("runner lock held"))?;
    Ok(f)
}
fn suff(p: &Path, s: &str) -> PathBuf {
    let mut a = p.as_os_str().to_os_string();
    a.push(s);
    a.into()
}

pub(crate) fn immutable_uri(p: &Path) -> R<String> {
    let p = p.to_str().ok_or_else(|| err("non-UTF8 source path"))?;
    #[cfg(windows)]
    let p = p.strip_prefix(r"\\?\").unwrap_or(p).replace('\\', "/");
    #[cfg(not(windows))]
    let p = p.to_string();
    let mut v = String::from("file:");
    #[cfg(windows)]
    v.push_str("///");
    for b in p.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b':' | b'-' | b'_' | b'.' | b'~') {
            v.push(b as char)
        } else {
            v.push_str(&format!("%{b:02X}"))
        }
    }
    v.push_str("?mode=ro&immutable=1");
    Ok(v)
}
fn inventory(p: &Path) -> R<Vec<TableCount>> {
    let c = Connection::open_with_flags(
        immutable_uri(p)?,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    c.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;")?;
    let mut q = c.prepare("PRAGMA integrity_check")?;
    let values = q
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if values.as_slice() != ["ok"] {
        return Err(err("source SQLite integrity check failed"));
    }
    let mut fk = c.prepare("PRAGMA foreign_key_check")?;
    if fk.query([])?.next()?.is_some() {
        return Err(err("source SQLite foreign key check failed"));
    }
    let mut q=c.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")?;
    let names = q
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut out = Vec::new();
    for name in names {
        let sql = format!("SELECT count(*) FROM \"{}\"", name.replace('"', "\"\""));
        let rows = c.query_row(&sql, [], |r| r.get::<_, i64>(0))?;
        if rows < 0 {
            return Err(err("negative table count"));
        }
        out.push(TableCount {
            table: name,
            rows: rows as u64,
        });
    }
    Ok(out)
}
struct VerifiedSource {
    path: PathBuf,
    tables: Vec<TableCount>,
}
fn verify_source(root: &Path, s: &Source) -> R<VerifiedSource> {
    if !hash_ok(&s.sha256) || s.bytes == 0 {
        return Err(err("invalid source hash/bytes"));
    }
    let orig = root.join(relpath(&s.relative_path)?);
    no_reparse(&orig)?;
    let p = fs::canonicalize(&orig)?;
    if !p.is_file() || !inside(&p, root) {
        return Err(err("source file invalid or outside root"));
    }
    for suf in ["-wal", "-shm", "-journal"] {
        if fs::symlink_metadata(suff(&p, suf)).is_ok() {
            return Err(err("source sidecar present; frozen copied source required"));
        }
    }
    let (h, n) = hash_file(&p)?;
    if n != s.bytes || !h.eq_ignore_ascii_case(&s.sha256) {
        return Err(err("source hash/byte mismatch"));
    }
    let mut expected = s.expected_tables.clone();
    expected.sort();
    unique(
        &expected.iter().map(|x| x.table.clone()).collect::<Vec<_>>(),
        "expected table",
    )?;
    let tables = inventory(&p)?;
    if tables != expected {
        return Err(err("source table inventory/count differs"));
    }
    let supported = [
        "items",
        "memos",
        "entries",
        "event_anchors",
        "episodic_items",
        "transcript_sessions",
        "transcript_messages",
        "item_history",
        "memos_history",
        "links",
        "event_links",
        "transcript_refs",
        "audit",
    ];
    let unknown: BTreeSet<_> = tables
        .iter()
        .filter(|t| !supported.contains(&t.table.as_str()))
        .cloned()
        .collect();
    let mut approvals = BTreeSet::new();
    for t in &s.acknowledged_unmapped_tables {
        require(&t.reason)?;
        require(&t.evidence_ref)?;
        if !approvals.insert(TableCount {
            table: t.table.clone(),
            rows: t.rows,
        }) {
            return Err(err("duplicate acknowledged unmapped table"));
        }
    }
    if unknown != approvals {
        return Err(err(
            "unmapped source table inventory requires exact explicit acknowledgement",
        ));
    }
    if hash_file(&p)? != (h, n) {
        return Err(err("source changed during validation"));
    }
    Ok(VerifiedSource { path: p, tables })
}
fn validate(plan: &MigrationPlan) -> R<()> {
    if plan.schema_version != SCHEMA
        || plan.migration_now_ms <= 0
        || plan.sources.is_empty()
        || plan.sources.len() > 1024
        || plan.batch_size == 0
        || plan.batch_size > 10_000
        || plan
            .freeze_cutoff_ms
            .is_some_and(|v| v <= 0 || v > plan.migration_now_ms)
    {
        return Err(err("invalid plan schema/time/count/batch size"));
    }
    require(&plan.plan_id)?;
    let labels = unique(
        &plan
            .sources
            .iter()
            .map(|x| x.label.clone())
            .collect::<Vec<_>>(),
        "source label",
    )?;
    let mut thermal_keys = BTreeSet::new();
    for p in &plan.thermal_proofs {
        thermal_value(p, plan)?;
        if !labels.contains(&p.source_db)
            || !thermal_keys.insert((&p.source_db, &p.source_table, &p.old_id))
        {
            return Err(err("invalid or duplicate thermal source proof"));
        }
    }
    let mut maintenance_keys = BTreeSet::new();
    for r in &plan.maintenance_registrations {
        if !labels.contains(&r.source_db)
            || !maintenance_keys.insert((&r.source_db, &r.source_table, &r.old_id))
            || r.source_body_sha1.len() != 40
            || !r.source_body_sha1.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(err("invalid or duplicate maintenance proof"));
        }
        for s in [&r.old_id, &r.member, &r.workspace_key, &r.evidence_ref] {
            require(s)?;
        }
    }
    for s in &plan.sources {
        require(&s.label)?;
        if let Some(e) = &s.shared_scope_evidence_ref {
            require(e)?;
            if s.legacy_handover_source {
                return Err(err(
                    "shared visibility cannot be applied to handover source",
                ));
            }
        }
        if let Some(e)=&s.handover_scope_evidence_ref{require(e)?;if !s.legacy_handover_source{return Err(err("HO scope proof requires dedicated source"));}}
        if let Some(e)=&s.native_history_evidence_ref { require(e)?; if s.memo_scope_policy.is_none(){return Err(err("native history requires verified memo namespace"));} for reason in s.native_history_approved_missing_versions.values(){require(reason)?;} } else if !s.native_history_approved_missing_versions.is_empty(){return Err(err("native history gaps require opt-in"));}
        if let Some(p) = &s.memo_scope_policy {
            require(&p.evidence_ref)?;
            if s.legacy_handover_source
                || !match p.kind.as_str() {
                    "user" => p.source_owner_member.is_none(),
                    "agent" => p
                        .source_owner_member
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty() && s != "shared"),
                    _ => false,
                }
            {
                return Err(err("invalid verified static memo namespace policy"));
            }
        }
        if let Some(e) = &s.legacy_item_lifecycle_evidence_ref {
            require(e)?;
        }
        if let Some(e) = &s.shared_event_scope_evidence_ref {
            require(e)?;
            if s.legacy_handover_source {
                return Err(err("event scope policy cannot use handover source"));
            }
        }
        let mut routes = BTreeSet::new();
        for r in &s.routes {
            require(&r.table)?;
            if !routes.insert(&r.table) || r.source_labels.is_empty() {
                return Err(err("duplicate/empty route"));
            }
            let set = unique(&r.source_labels, "external namespace")?;
            if set.contains(&s.label) || !set.is_subset(&labels) {
                return Err(err("route names unlisted source or itself"));
            }
        }
        let mut mkeys = BTreeSet::new();
        for m in &s.merges {
            if !mkeys.insert((&m.source_table, &m.old_id))
                || m.source_table == "transcript_messages"
                || m.canonical_table == "transcript_messages"
            {
                return Err(err("duplicate merge or transcript merge forbidden"));
            }
            require(&m.evidence_ref)?
        }
        let mut ckeys = BTreeSet::new();
        for c in &s.corrections {
            if !ckeys.insert((&c.source_table, &c.old_id))
                || c.source_table == "transcript_messages"
                || mkeys.contains(&(&c.source_table, &c.old_id))
            {
                return Err(err(
                    "duplicate correction/merge or transcript correction forbidden",
                ));
            }
            require(&c.evidence_ref)?;
            require(&c.reason)?;
        }
    }
    let workspaces = unique(
        &plan
            .workspaces
            .iter()
            .map(|w| w.key.clone())
            .collect::<Vec<_>>(),
        "workspace key",
    )?;
    for w in &plan.workspaces {
        for v in [
            &w.key,
            &w.abs_path,
            &w.display_name,
            &w.owner,
            &w.evidence_ref,
        ] {
            require(v)?
        }
        unique(&w.members, "workspace member")?;
        if w.owner == "shared"
            || w.members
                .iter()
                .any(|x| x.trim().is_empty() || x == "shared")
        {
            return Err(err("invalid workspace member"));
        }
    }
    let mut bindings = BTreeSet::new();
    for b in &plan.workspace_bindings {
        if !labels.contains(&b.source_db)
            || !workspaces.contains(&b.workspace_key)
            || !bindings.insert((&b.source_db, &b.legacy_workspace))
        {
            return Err(err("unlisted/duplicate workspace binding"));
        }
        require(&b.legacy_workspace)?;
        require(&b.evidence_ref)?;
    }
    let mut origins = BTreeSet::new();
    for o in &plan.origins {
        if !labels.contains(&o.source_db)
            || !origins.insert((&o.source_db, &o.old_id))
            || !hash_ok(&o.body_sha256)
            || o.source_offset.is_some_and(|v| v < 0)
        {
            return Err(err("unlisted/duplicate/malformed origin proof"));
        }
        for v in [&o.old_id, &o.source_uid, &o.evidence_ref] {
            require(v)?
        }
        UtteranceOrigin::parse(&o.origin)?;
        let _=origin_time_proof(o,plan.freeze_cutoff_ms)?;
        if let Some(v) = &o.host_source_version {
            require(v)?
        }
    }
    for g in plan
        .known_missing_links
        .iter()
        .chain(&plan.approved_relation_gaps)
    {
        if !labels.contains(&g.source_db) {
            return Err(err("link gap source not in plan"));
        }
    }
    unique(&plan.known_missing_links, "known missing link")?;
    unique(&plan.approved_relation_gaps, "approved relation gap")?;
    unique(&plan.approved_read_gaps, "approved read gap")?;
    unique(&plan.approved_unknown_origins, "approved unknown origin")?;
    for g in &plan.approved_read_gaps {
        if !labels.contains(&g.source_db) {
            return Err(err("read gap namespace not in plan"));
        }
    }
    for g in &plan.approved_unknown_origins {
        if !labels.contains(&g.source_db)
            || !hash_ok(&g.body_sha256)
            || origins.contains(&(&g.source_db, &g.old_id))
        {
            return Err(err("unknown origin contradicted or unlisted"));
        }
    }
    let mut curs = BTreeSet::new();
    for c in &plan.continuation_proofs {
        if c.committed_offset < 0
            || !workspaces.contains(&c.workspace_key)
            || !curs.insert((&c.host, &c.member, &c.workspace_key, &c.session_id))
        {
            return Err(err("cursor proof invalid/duplicate"));
        }
        for v in [&c.host, &c.member, &c.session_id, &c.evidence_ref] {
            require(v)?
        }
    }
    Ok(())
}
fn copy_source(orig: &Path, target: &Path, source: &Source) -> R<()> {
    no_reparse(target)?;
    for suf in ["-wal", "-shm", "-journal"] {
        let side = suff(target, suf);
        no_reparse(&side)?;
        if side.exists() {
            return Err(err("staged source sidecar present"));
        }
    }
    if target.exists() {
        let (h, n) = hash_file(target)?;
        if !h.eq_ignore_ascii_case(&source.sha256) || n != source.bytes {
            return Err(err("runner source-cache hash mismatch"));
        }
        return Ok(());
    }
    let part = suff(target, ".partial");
    no_reparse(&part)?;
    if part.exists() {
        if !part.is_file() {
            return Err(err("unexpected partial cache"));
        }
        fs::remove_file(&part)?;
    }
    let mut r = File::open(orig)?;
    let mut w = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part)?;
    let mut h = Sha256::new();
    let mut b = vec![0; 256 * 1024];
    let mut n = 0;
    loop {
        let a = r.read(&mut b)?;
        if a == 0 {
            break;
        }
        w.write_all(&b[..a])?;
        h.update(&b[..a]);
        n += a as u64
    }
    w.sync_all()?;
    drop(w);
    if n != source.bytes || !hex(&h.finalize()).eq_ignore_ascii_case(&source.sha256) {
        return Err(err("source changed during copy"));
    }
    fs::rename(part, target)?;
    Ok(())
}
fn register_workspaces(
    store: &mut MemoryStore,
    p: &MigrationPlan,
    create: bool,
) -> R<BTreeMap<String, i64>> {
    store.init_phase4()?;
    let mut ids = BTreeMap::new();
    for w in &p.workspaces {
        let mut expected: BTreeSet<_> = w.members.iter().cloned().collect();
        expected.insert(w.owner.clone());
        let actual = match store.resolve_workspace_by_path(&w.abs_path)? {
            Some(ws) => ws,
            None if create => store.create_workspace(&w.owner, &w.abs_path, &w.display_name)?,
            None => return Err(err("expected registered workspace absent")),
        };
        if actual.archived || actual.owner != w.owner || actual.display_name != w.display_name {
            return Err(err("workspace conflicts with plan"));
        }
        let existing: BTreeSet<_> = actual.members.into_iter().collect();
        if !existing.is_subset(&expected) || !existing.contains(&w.owner) {
            return Err(err("workspace membership expanded outside plan"));
        }
        for m in expected.difference(&existing) {
            if !create {
                return Err(err("workspace membership incomplete"));
            }
            store.add_workspace_member(&w.owner, actual.internal_id, m)?;
        }
        ids.insert(w.key.clone(), actual.internal_id);
    }
    Ok(ids)
}
fn policy(plan: &MigrationPlan, s: &Source, ids: &BTreeMap<String, i64>) -> R<MigrationPolicy> {
    let mut p = MigrationPolicy {
        source_db_label: s.label.clone(),
        batch_size: plan.batch_size,
        default_member: "__migration_unknown_member__".into(),
        default_workspace: "__migration_unknown_workspace__".into(),
        migration_now_ms: plan.migration_now_ms,
        freeze_cutoff_ms: plan.freeze_cutoff_ms,
        rewrite_body_refs: s.rewrite_body_refs,
        legacy_handover_source: s.legacy_handover_source,
        handover_scope_evidence_ref:s.handover_scope_evidence_ref.clone(),
        shared_scope_evidence_ref: s.shared_scope_evidence_ref.clone(),
        shared_event_scope_evidence_ref: s.shared_event_scope_evidence_ref.clone(),
        legacy_item_lifecycle_evidence_ref: s.legacy_item_lifecycle_evidence_ref.clone(),
        native_history_evidence_ref: s.native_history_evidence_ref.clone(),
        native_history_approved_missing_versions:s.native_history_approved_missing_versions.clone(),
        memo_scope_policy: s
            .memo_scope_policy
            .as_ref()
            .map(|p| VerifiedLegacyMemoScopePolicy {
                kind: p.kind.clone(),
                source_owner_member: p.source_owner_member.clone(),
                evidence_ref: p.evidence_ref.clone(),
            }),
        ..Default::default()
    };
    for r in &s.routes {
        p.cross_db_table_sources
            .insert(r.table.clone(), r.source_labels.clone());
    }
    for m in &s.merges {
        p.merge_targets.insert(
            (m.source_table.clone(), m.old_id.clone()),
            (m.canonical_table.clone(), m.canonical_old_id.clone()),
        );
    }
    for c in &s.corrections {
        p.correction_evidence_refs.insert(
            (c.source_table.clone(), c.old_id.clone()),
            c.evidence_ref.clone(),
        );
        p.corrections.insert(
            (c.source_table.clone(), c.old_id.clone()),
            (
                c.corrected_body.clone(),
                format!("{}; evidence={}", c.reason, c.evidence_ref),
            ),
        );
    }
    for o in plan.origins.iter().filter(|o| o.source_db == s.label) {
        if let Some(t)=origin_time_proof(o,plan.freeze_cutoff_ms)?{p.verified_tx_times.insert((o.source_db.clone(),o.old_id.clone()),t);}
        p.verified_tx_origins.insert(
            (o.source_db.clone(), o.old_id.clone()),
            VerifiedLegacyTxOrigin {
                source_uid: o.source_uid.clone(),
                body_sha256: o.body_sha256.clone(),
                origin: UtteranceOrigin::parse(&o.origin)?,
                evidence_ref: o.evidence_ref.clone(),
                host_source_version: o.host_source_version.clone(),
                source_offset: o.source_offset,
                raw_only: o.raw_only,
            },
        );
    }
    for b in plan
        .workspace_bindings
        .iter()
        .filter(|b| b.source_db == s.label)
    {
        let wid = *ids
            .get(&b.workspace_key)
            .ok_or_else(|| err("workspace binding missing target"))?;
        let w = plan
            .workspaces
            .iter()
            .find(|w| w.key == b.workspace_key)
            .ok_or_else(|| err("workspace plan missing"))?;
        p.verified_workspace_bindings.insert(
            (b.source_db.clone(), b.legacy_workspace.clone()),
            VerifiedLegacyWorkspaceBinding {
                workspace_internal_id: wid,
                abs_path: w.abs_path.clone(),
                evidence_ref: b.evidence_ref.clone(),
            },
        );
    }
    Ok(p)
}

fn compare<T: Ord + Clone>(actual: &BTreeSet<T>, approved: &[T], kind: &str) -> R<()> {
    let allowed = unique(approved, kind)?;
    if actual != &allowed {
        return Err(err(format!(
            "{kind} approval ledger mismatch: {} unapproved, {} stale",
            actual.difference(&allowed).count(),
            allowed.difference(actual).count()
        )));
    }
    Ok(())
}
fn verified_batch_digest(store: &MemoryStore, source: &str) -> R<String> {
    let mut hash = Sha256::new();
    hash.update(b"uc-r2-verified-source-batch-receipts-v1");
    let mut q=store.core().prepare("SELECT batch_id,receipt_sha1 FROM lane4_migration_batches WHERE source_db=?1 AND status='committed' ORDER BY batch_id")?;
    let mut rows = q.query([source])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let receipt: String = row.get(1)?;
        if receipt.len() != 40 || !receipt.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(err("verified batch receipt encoding invalid"));
        }
        hash.update(id.to_be_bytes());
        hash.update(receipt.as_bytes());
    }
    Ok(hex(&hash.finalize()))
}
fn verify_all(
    store: &MemoryStore,
    plan: &MigrationPlan,
    caches: &[PathBuf],
    sha: &str,
) -> R<Receipt> {
    let known: BTreeSet<_> = plan.known_missing_links.iter().map(Link::tuple).collect();
    let mut missing = BTreeSet::new();
    let mut sources = Vec::new();
    for (s, p) in plan.sources.iter().zip(caches) {
        let scoped: BTreeSet<_> = known.iter().filter(|k| k.0 == s.label).cloned().collect();
        if let Some(e)=&s.native_history_evidence_ref { let proof:String=store.core().query_row("SELECT evidence_ref FROM lane4_native_history_source WHERE source_db=?1",[&s.label],|r|r.get(0))?; if &proof!=e{return Err(err("native history evidence marker mismatch"));} let actual: BTreeMap<String,String>={let mut q=store.core().prepare("SELECT gap_key,reason FROM lane4_native_history_gaps WHERE source_db=?1")?; let rows=q.query_map([&s.label],|r|Ok((r.get(0)?,r.get(1)?)))?.collect::<std::result::Result<BTreeMap<_,_>,_>>()?;rows}; if actual!=s.native_history_approved_missing_versions{return Err(err("native history gap ledger mismatch"));} }
        let d = reconcile_legacy_migration_deep(store, p, &s.label, &scoped)?;
        if !d.verified_with_known_gaps {
            return Err(err(format!("source reconciliation failed: pending={} ambiguous={} mismatches={} source_seal={} receipts={}",d.pending,d.ambiguous,d.mismatch_details.len(),d.source_matches_seal,d.receipts_verified)));
        }
        for k in &d.missing {
            missing.insert(Link {
                source_db: k.0.clone(),
                source_table: k.1.clone(),
                src_kind: k.2.clone(),
                src_old_id: k.3.clone(),
                dst_kind: k.4.clone(),
                dst_old_id: k.5.clone(),
                rel_kind: k.6.clone(),
            });
        }
        sources.push(ReceiptSource {
            label: s.label.clone(),
            source_sha256: s.sha256.to_lowercase(),
            source_bytes: s.bytes,
            rows: d.base.total_source_rows,
            accounted: d.base.total_accounted_rows,
            versions: d.base.migrated_versions_count,
            links_resolved: d.base.resolved_links_count,
            known_missing_links: d.missing.len(),
            business_gaps: d.business_projection_gaps,
            batch_receipts_sha256: verified_batch_digest(store, &s.label)?,
            acknowledged_unmapped_tables: s.acknowledged_unmapped_tables.clone(),
        });
    }
    verify_manifest_time_proofs(store,plan)?;
    compare(&missing, &plan.known_missing_links, "known missing link")?;
    let read_gaps: BTreeSet<ReadGap> = {
        let mut q=store.core().prepare("SELECT p.source_db,p.source_table,p.old_id,p.projection_kind FROM lane4_read_projection p JOIN lane4_migration_dispositions d ON d.source_db=p.source_db AND d.source_table=p.source_table AND d.old_id=p.old_id AND d.new_internal_id=p.target_internal_id AND d.active=1 WHERE p.state='gap'")?;
        let a = q
            .query_map([], |r| {
                Ok(ReadGap {
                    source_db: r.get(0)?,
                    source_table: r.get(1)?,
                    old_id: r.get(2)?,
                    projection_kind: r.get(3)?,
                })
            })?
            .collect::<std::result::Result<BTreeSet<_>, _>>()?;
        a
    };
    compare(&read_gaps, &plan.approved_read_gaps, "read projection gap")?;
    let rel_gaps: BTreeSet<Link> = {
        let mut q=store.core().prepare("SELECT l.source_db,l.source_table,l.src_kind,l.src_old_id,l.dst_kind,l.dst_old_id,l.rel_kind FROM lane4_relation_projection p JOIN lane4_migration_links l ON l.id=p.link_id WHERE p.state='gap' AND l.active=1")?;
        let a = q
            .query_map([], |r| {
                Ok(Link {
                    source_db: r.get(0)?,
                    source_table: r.get(1)?,
                    src_kind: r.get(2)?,
                    src_old_id: r.get(3)?,
                    dst_kind: r.get(4)?,
                    dst_old_id: r.get(5)?,
                    rel_kind: r.get(6)?,
                })
            })?
            .collect::<std::result::Result<BTreeSet<_>, _>>()?;
        a
    };
    compare(
        &rel_gaps,
        &plan.approved_relation_gaps,
        "relation projection gap",
    )?;
    let unknown: BTreeSet<UnknownOrigin> = {
        let mut q=store.core().prepare("SELECT source_db,old_id,source_uid,body_sha256 FROM lane4_tx_origin_ledger WHERE state='unverified' AND raw_only=1")?;
        let a = q
            .query_map([], |r| {
                Ok(UnknownOrigin {
                    source_db: r.get(0)?,
                    old_id: r.get(1)?,
                    source_uid: r.get(2)?,
                    body_sha256: r.get(3)?,
                })
            })?
            .collect::<std::result::Result<BTreeSet<_>, _>>()?;
        a
    };
    let approvals = plan
        .approved_unknown_origins
        .iter()
        .cloned()
        .map(|mut k| {
            k.body_sha256 = k.body_sha256.to_lowercase();
            k
        })
        .collect::<Vec<_>>();
    compare(&unknown, &approvals, "unverified origin")?;
    let running: i64 = store.core().query_row(
        "SELECT count(*) FROM lane4_source_state WHERE status!='completed'",
        [],
        |r| r.get(0),
    )?;
    let rollback:i64=store.core().query_row("SELECT count(*) FROM lane4_migration_batches WHERE status IN('running','rollback_pending')",[],|r|r.get(0))?;
    if running != 0 || rollback != 0 {
        return Err(err("unfinished source rollbacks or batches"));
    }
    // Cross-source reconciliation and operator approvals only. Cursor continuation
    // and clean B acceptance remain separate; never claim user cutover ready.
    Ok(Receipt {
        schema_version: SCHEMA,
        target_store_id: store
            .store_id()
            .ok_or_else(|| err("migration target store identity missing"))?
            .to_owned(),
        plan_id: plan.plan_id.clone(),
        manifest_sha256: sha.into(),
        sources,
        approved_read_gaps: read_gaps.len(),
        approved_relation_gaps: rel_gaps.len(),
        approved_unknown_origins: unknown.len(),
        continuation_proofs_pending: plan.continuation_proofs.len(),
        maintenance_registration_count: plan.maintenance_registrations.len(),
        thermal_verified_count: 0,
        thermal_unknown_count: 0,
        cutover_ready: false,
    })
}
fn persist_receipt(dest: &Path, r: &Receipt) -> R<String> {
    let b = serde_json::to_vec_pretty(r)?;
    let p = dest.join(RECEIPT);
    let part = dest.join(format!("{RECEIPT}.partial"));
    no_reparse(&p)?;
    no_reparse(&part)?;
    if p.exists() {
        if fs::read(&p)? != b {
            return Err(err("sealed receipt mismatch; not overwritten"));
        }
        return Ok(hash_bytes(&b));
    }
    if part.exists() {
        if !part.is_file() {
            return Err(err("unexpected partial receipt"));
        }
        fs::remove_file(&part)?;
    }
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&part)?;
    f.write_all(&b)?;
    f.sync_all()?;
    drop(f);
    fs::rename(part, p)?;
    Ok(hash_bytes(&b))
}
pub fn run(args: RunnerArgs) -> R<serde_json::Value> {
    let plan_path = file_path(&args.plan)?;
    let src = root_path(&args.source_root, true)?;
    let dst = root_path(&args.dest_root, false)?;
    let anchor = root_path(&args.anchor_root, false)?;
    for p in [&src, &dst, &anchor] {
        no_sealed(p)?
    }
    if !disjoint(&src, &dst)
        || !disjoint(&src, &anchor)
        || !disjoint(&dst, &anchor)
        || inside(&plan_path, &dst)
        || inside(&plan_path, &anchor)
    {
        return Err(err(
            "source, destination and external anchor must be disjoint; manifest outside outputs",
        ));
    }
    let (plan, sha): (MigrationPlan, String) = read_json(&plan_path, 128 * 1024 * 1024)?;
    validate(&plan)?;
    let (copy, _): (CopyMarker, String) = read_json(&src.join(COPY_MARKER), 64 * 1024)?;
    if copy.schema_version != SCHEMA
        || copy.plan_id != plan.plan_id
        || !copy.source_copy
        || !copy.manifest_sha256.eq_ignore_ascii_case(&sha)
    {
        return Err(err("copied-source marker does not match exact manifest"));
    }
    verify_thermal_evidence_file(&src, &plan)?;
    let sources = plan
        .sources
        .iter()
        .map(|s| verify_source(&src, s))
        .collect::<R<Vec<_>>>()?;
    unique(
        &sources.iter().map(|v| key(&v.path)).collect::<Vec<_>>(),
        "canonical source file",
    )?;
    let marker = RunMarker {
        schema_version: SCHEMA,
        plan_id: plan.plan_id.clone(),
        manifest_sha256: sha.clone(),
        source_root: key(&src),
        dest_root: key(&dst),
        anchor_root: key(&anchor),
    };
    if args.mode == Mode::Validate {
        return Ok(
            serde_json::json!({"status":"validated","planId":plan.plan_id,"manifestSha256":sha,"sources":plan.sources.iter().zip(&sources).map(|(s,v)|serde_json::json!({"label":s.label,"tables":v.tables,"bytes":s.bytes})).collect::<Vec<_>>(),"maintenanceRegistrationCount":plan.maintenance_registrations.len(),"cutoverReady":false}),
        );
    }
    if args.mode == Mode::Apply {
        if dst.exists() || anchor.exists() {
            return Err(err(
                "apply requires fresh absent roots; use resume only with matching markers",
            ));
        }
        fs::create_dir(&dst)?;
        write_new(&dst.join(RUN_MARKER), &marker)?;
        fs::create_dir(&anchor)?;
        write_new(&anchor.join(ANCHOR_MARKER), &marker)?;
    } else {
        let (d, _): (RunMarker, String) = read_json(&dst.join(RUN_MARKER), 64 * 1024)?;
        let (a, _): (RunMarker, String) = read_json(&anchor.join(ANCHOR_MARKER), 64 * 1024)?;
        if d != marker || a != marker {
            return Err(err("resume/reconcile plan or anchor marker mismatch"));
        }
    }
    let _lock1 = lock(&dst.join(".uc-r2.lock"))?;
    let _lock2 = lock(&anchor.join(".uc-r2.lock"))?;
    let data = dst.join("data");
    let cache = dst.join("source-cache");
    no_reparse(&data)?;
    no_reparse(&cache)?;
    if args.mode == Mode::Reconcile
        && (!data.join(CORE_FILE).is_file()
            || !data.join(TRANSCRIPT_FILE).is_file()
            || !data.join(RUNTIME_FILE).is_file())
    {
        return Err(err("reconcile requires existing migrated databases"));
    }
    for p in [
        data.join(CORE_FILE),
        data.join(TRANSCRIPT_FILE),
        data.join(RUNTIME_FILE),
        data.join(crate::EMOTION_DIR),
        anchor.join(crate::HIGHWATER_FILE),
        anchor.join(crate::WITNESS_FILE),
    ] {
        no_reparse(&p)?;
        for suf in ["-wal", "-shm", "-journal"] {
            no_reparse(&suff(&p, suf))?;
        }
    }
    if !cache.exists() {
        if args.mode == Mode::Reconcile {
            return Err(err("source cache missing"));
        }
        fs::create_dir(&cache)?;
    }
    if !cache.is_dir() {
        return Err(err("source cache not directory"));
    }
    let caches = plan
        .sources
        .iter()
        .zip(&sources)
        .enumerate()
        .map(|(i, (s, v))| {
            let p = cache.join(format!("source-{i:04}.sqlite"));
            if args.mode == Mode::Reconcile && !p.is_file() {
                return Err(err("reconcile source cache missing"));
            }
            copy_source(&v.path, &p, s)?;
            Ok(p)
        })
        .collect::<R<Vec<_>>>()?;
    for dir in [&data, &anchor] {
        if dir.exists() {
            for entry in fs::read_dir(dir)? {
                no_reparse(&entry?.path())?;
            }
        }
    }
    let mut store = MemoryStore::open_with_anchor(
        &data,
        &anchor,
        Arc::new(OfflineClock(plan.migration_now_ms)),
    )?;
    if store.is_allocator_blocked() || store.is_content_read_blocked() {
        return Err(err(
            "allocator or content read blocked; independent anchor unavailable or inconsistent",
        ));
    }
    let ids = register_workspaces(&mut store, &plan, args.mode != Mode::Reconcile)?;
    if args.mode != Mode::Reconcile {
        for (s, p) in plan.sources.iter().zip(&caches) {
            migrate_legacy_sqlite(&mut store, p, &policy(&plan, s, &ids)?)?;
        }
    }
    let mut receipt = verify_all(&store, &plan, &caches, &sha)?;
    (
        receipt.thermal_verified_count,
        receipt.thermal_unknown_count,
    ) = import_thermal(
        &mut store,
        &plan,
        &caches,
        &ids,
        args.mode != Mode::Reconcile,
    )?;
    register_maintenance(
        &mut store,
        &plan,
        &caches,
        &ids,
        args.mode != Mode::Reconcile,
    )?;
    for ((s, v), cache) in plan.sources.iter().zip(&sources).zip(&caches) {
        for p in [&v.path, cache] {
            let (h, n) = hash_file(p)?;
            if n != s.bytes || !h.eq_ignore_ascii_case(&s.sha256) {
                return Err(err("source changed during offline migration"));
            }
        }
    }
    verify_thermal_evidence_file(&src, &plan)?;
    let digest = persist_receipt(&dst, &receipt)?;
    Ok(
        serde_json::json!({"status":"consistent","planId":plan.plan_id,"manifestSha256":sha,"receiptSha256":digest,"targetStoreId":receipt.target_store_id,"sources":receipt.sources,"approvedReadGaps":receipt.approved_read_gaps,"approvedRelationGaps":receipt.approved_relation_gaps,"approvedUnknownOrigins":receipt.approved_unknown_origins,"continuationProofsPending":receipt.continuation_proofs_pending,"maintenanceRegistrationCount":receipt.maintenance_registration_count,"thermalVerifiedCount":receipt.thermal_verified_count,"thermalUnknownCount":receipt.thermal_unknown_count,"cutoverReady":false}),
    )
}

#[path="offline_category_project.rs"]
mod category_project;
pub use category_project::{run_category_projection,CategoryRunnerArgs,CategoryMode};

#[path="offline_semantic_split.rs"]
mod semantic_split;
pub use semantic_split::{run_semantic_split,SplitRunnerArgs,SplitMode};

#[path="offline_host_continuation.rs"]
mod host_continuation;
pub use host_continuation::{run_host_continuation,ContinuationRunnerArgs,inspect_host_prefix};

fn origin_time_proof(o:&Origin,freeze:Option<i64>)->R<Option<VerifiedLegacyTxTime>>{
    let any=o.verified_event_time_ms.is_some()||o.legacy_event_time_ms.is_some()||o.time_evidence_ref.is_some()||
      o.source_time_source.is_some()||o.verified_source_role.is_some()||o.verified_source_sequence.is_some();
    if !any{return Ok(None)}
    let (Some(actual),Some(legacy),Some(e),Some(source),Some(role),Some(seq))=
      (o.verified_event_time_ms,o.legacy_event_time_ms,o.time_evidence_ref.as_deref(),o.source_time_source.as_deref(),o.verified_source_role.as_deref(),o.verified_source_sequence)
      else{return Err(err("partial exact native event time proof"))};
    require(e)?; require(source)?;
    if !matches!(role,"user"|"assistant"|"machine")||seq<0||legacy<=0||actual<10_000_000_000||
      freeze.is_none_or(|t|actual>t)||UtteranceOrigin::parse(&o.origin)?==UtteranceOrigin::UnknownPurpose||
      source.starts_with("legacy ")||source=="transcript_messages.ts_ms"{
        return Err(err("invalid exact native event time proof or freeze cutoff"));
    }
    Ok(Some(VerifiedLegacyTxTime{legacy_event_time_ms:legacy,verified_event_time_ms:actual,time_evidence_ref:e.into(),source_time_source:source.into(),verified_source_role:role.into(),verified_source_sequence:seq}))
}
fn verify_manifest_time_proofs(store:&MemoryStore,plan:&MigrationPlan)->R<()>{
    let expected=plan.origins.iter().filter_map(|o|match origin_time_proof(o,plan.freeze_cutoff_ms){Ok(Some(t))=>Some(Ok((o,t))),Ok(None)=>None,Err(e)=>Some(Err(e))}).collect::<R<Vec<_>>>()?;
    let table:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='lane4_tx_time_evidence')",[],|r|r.get(0))?;
    if !table{if expected.is_empty(){return Ok(())}return Err(err("verified native time evidence table absent"));}
    let actual:i64=store.core().query_row("SELECT count(*) FROM lane4_tx_time_evidence t JOIN lane4_migration_dispositions d ON d.new_internal_id=t.transcript_internal_id AND d.source_db=t.source_db AND d.old_id=t.old_id AND d.source_table='transcript_messages' AND d.active=1",[],|r|r.get(0))?;
    if actual!=expected.len() as i64{return Err(err("verified native time evidence count differs from manifest"));}
    for (o,t) in expected{
        let exact:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_tx_time_evidence t JOIN lane4_migration_dispositions d ON d.new_internal_id=t.transcript_internal_id AND d.source_db=t.source_db AND d.old_id=t.old_id AND d.source_table='transcript_messages' AND d.active=1 WHERE t.source_db=?1 AND t.old_id=?2 AND t.source_uid=?3 AND lower(t.body_sha256)=lower(?4) AND t.original_role=?5 AND t.original_sequence=?6 AND t.legacy_event_time_ms=?7 AND t.verified_event_time_ms=?8 AND t.time_evidence_ref=?9 AND t.source_time_source=?10 AND t.freeze_cutoff_ms=?11)",rusqlite::params![o.source_db,o.old_id,o.source_uid,o.body_sha256,t.verified_source_role,t.verified_source_sequence,t.legacy_event_time_ms,t.verified_event_time_ms,t.time_evidence_ref,t.source_time_source,plan.freeze_cutoff_ms],|r|r.get(0))?;
        if !exact{return Err(err("verified native time evidence differs from manifest"));}
    }
    Ok(())
}