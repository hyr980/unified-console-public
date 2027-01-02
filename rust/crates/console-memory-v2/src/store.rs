use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};

use crate::alloc::{
    allocate_on_hwm, anchor_next_internal,
    anchor_store_id, anchor_tombstone_generation, bump_anchor_tombstone_generation,
    ensure_anchor_schema, ensure_hwm_schema, generate_store_id,
    hwm_next_internal, hwm_store_id, init_anchor_meta, integrity_ok, read_anchor_minutes,
    read_hwm_minutes, set_hwm_store_id, verify_anchor_live, IssuedId, Prefix, SharedClock,
    SystemClock,
};
use crate::error::{MemoryError, Result};
use crate::schema::{init_core, init_runtime, init_transcript};
use crate::{
    ANCHOR_DIR_ENV, CORE_FILE, EMOTION_DIR, HIGHWATER_FILE, RUNTIME_FILE, TRANSCRIPT_FILE,
    WITNESS_FILE,
};

#[derive(Debug, Clone)]
pub struct SourceInput {
    pub source_kind: String,
    pub source_ref: String,
    pub note: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TaskCredentialInput {
    pub task_id: String,
    pub actor: String,
    pub credential: String,
}

#[derive(Debug, Clone, Default)]
pub struct WriteContext {
    pub sources: Vec<SourceInput>,
    pub task_credential: Option<TaskCredentialInput>,
    pub note: Option<String>,
    pub event_time_ms: Option<i64>,
}

#[derive(Debug, Clone)]
pub enum BatchOp {
    Create { prefix: Prefix, body: String },
    Update { internal_id: i64, body: String },
}

#[derive(Debug, Clone)]
pub struct ContentObject {
    pub internal_id: i64,
    pub display_id: String,
    pub prefix: Prefix,
    pub body: Option<String>,
    pub heat: f64,
    pub deleted: bool,
    pub forgotten: bool,
    pub current_version_internal_id: Option<i64>,
    pub content_revision: i64,
    pub event_time_ms: Option<i64>,
    pub created_at_ms: i64,
    pub modified_at_ms: i64,
}

#[derive(Debug, Clone)]
pub struct VersionRecord {
    pub internal_id: i64,
    pub display_id: String,
    pub object_internal_id: i64,
    pub version_no: i64,
    pub body: Option<String>,
    pub created_at_ms: i64,
    pub commit_internal_id: i64,
}

#[derive(Debug, Clone)]
pub struct CommitOutcome {
    pub commit_internal_id: i64,
    pub commit_display_id: String,
    pub objects: Vec<ContentObject>,
    pub versions: Vec<VersionRecord>,
}

#[derive(Debug, Clone)]
pub struct ConflictReport {
    pub object_internal_id: i64,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub enum UndoOutcome {
    Undone {
        commit_internal_id: i64,
        skipped_forgotten: Vec<i64>,
    },
    AlreadyUndone {
        commit_internal_id: i64,
    },
    Conflict {
        commit_internal_id: i64,
        conflicts: Vec<ConflictReport>,
    },
}

#[derive(Debug, Clone)]
pub struct ForgetAuthorization {
    pub explicit: bool,
    pub authorized_by: String,
}

/// 安全诊断视图：在敏感读取封锁或停号状态下仍允许只读诊断，不暴露任何正文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreDiagnostics {
    pub store_id: Option<String>,
    pub anchor_path: Option<PathBuf>,
    pub allocator_blocked: Option<String>,
    pub content_read_blocked: Option<String>,
    pub anchor_verified: bool,
    pub tombstone_generation: i64,
    pub pending_cross_db_count: i64,
}

/// 导出对象（含其版本列表），受敏感读取 fail-closed 门控。
#[derive(Debug, Clone)]
pub struct ExportedObject {
    pub object: ContentObject,
    pub versions: Vec<VersionRecord>,
}

pub struct MemoryStore {
    root: PathBuf,
    anchor_dir: PathBuf,
    pub(crate) core: Connection,
    pub(crate) transcript: Connection,
    runtime: Connection,
    hwm: Option<Connection>,
    witness: Option<Connection>,
    pub(crate) anchor: Option<Connection>,
    anchor_path: Option<PathBuf>,
    store_id: Option<String>,
    allocator_blocked: Option<String>,
    content_read_blocked: Option<String>,
    observed_tombstone_generation: Cell<i64>,
    cached_core_changes: Cell<u64>,
    cached_data_version: Cell<i64>,
    object_cache: RefCell<HashMap<i64, ContentObject>>,
    clock: SharedClock,
    business_open: bool,
    pending_business_mirrors: Vec<IssuedId>,
}

impl MemoryStore {
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_clock(root, Arc::new(SystemClock))
    }

    pub fn open_with_clock(root: impl AsRef<Path>, clock: SharedClock) -> Result<Self> {
        let root_path = root.as_ref();
        let anchor_dir = resolve_default_anchor_dir(root_path);
        Self::open_with_anchor(root_path, anchor_dir, clock)
    }

    /// 以显式外部单调锚点目录打开。锚点目录必须位于可回滚数据根之外。
    pub fn open_with_anchor(
        root: impl AsRef<Path>,
        anchor_dir: impl AsRef<Path>,
        clock: SharedClock,
    ) -> Result<Self> {
        let root = root.as_ref().to_path_buf();
        let anchor_dir = anchor_dir.as_ref().to_path_buf();
        if root.exists() && !root.is_dir() {
            return Err(MemoryError::InvalidArgument(format!(
                "data root is not a directory: {}",
                root.display()
            )));
        }
        std::fs::create_dir_all(&root)?;
        std::fs::create_dir_all(root.join(EMOTION_DIR))?;
        std::fs::create_dir_all(&anchor_dir)?;

        let canon_root = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
        let canon_anchor = std::fs::canonicalize(&anchor_dir).unwrap_or_else(|_| anchor_dir.clone());
        if canon_anchor == canon_root || canon_anchor.starts_with(&canon_root) {
            return Err(MemoryError::InvalidArgument(format!(
                "external anchor directory must be outside rollbackable data root: {}",
                anchor_dir.display()
            )));
        }

        let core = Connection::open(root.join(CORE_FILE))?;
        let transcript = Connection::open(root.join(TRANSCRIPT_FILE))?;
        let runtime = Connection::open(root.join(RUNTIME_FILE))?;
        init_core(&core)?;
        init_transcript(&transcript)?;
        init_runtime(&runtime)?;

        let mut store = Self {
            root,
            anchor_dir,
            core,
            transcript,
            runtime,
            hwm: None,
            witness: None,
            anchor: None,
            anchor_path: None,
            store_id: None,
            allocator_blocked: None,
            content_read_blocked: None,
            observed_tombstone_generation: Cell::new(0),
            cached_core_changes: Cell::new(0),
            cached_data_version: Cell::new(0),
            object_cache: RefCell::new(HashMap::new()),
            clock,
            business_open: false,
            pending_business_mirrors: Vec::new(),
        };
        store.attach_highwater()?;
        if store.content_read_blocked.is_none() {
            let _ = store.reconcile_cross_db_pending()?;
            // R2 #188: recover formal captures whose transcript committed but core utterance_origin is missing.
            // Failure does not block open; replay and cursor confirmation re-check and refuse while provenance is incomplete.
            let _ = store.reconcile_formal_capture_provenance();
        }
        Ok(store)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn anchor_path(&self) -> Option<&Path> {
        self.anchor_path.as_deref()
    }

    pub fn store_id(&self) -> Option<&str> {
        self.store_id.as_deref()
    }

    pub fn core(&self) -> &Connection {
        &self.core
    }

    pub fn transcript(&self) -> &Connection {
        &self.transcript
    }

    pub fn runtime(&self) -> &Connection {
        &self.runtime
    }

    pub fn is_allocator_blocked(&self) -> bool {
        self.allocator_blocked.is_some()
    }

    pub fn is_content_read_blocked(&self) -> bool {
        self.content_read_blocked.is_some()
    }

    /// 安全诊断：不读取正文，在停号或正文封锁时仍可调用。
    pub fn diagnostics(&self) -> StoreDiagnostics {
        let pending_cross_db_count = self.pending_cross_db_count().unwrap_or(-1);
        let live_gen = self
            .anchor
            .as_ref()
            .and_then(|a| anchor_tombstone_generation(a).ok())
            .unwrap_or_else(|| self.observed_tombstone_generation.get());
        StoreDiagnostics {
            store_id: self.store_id.clone(),
            anchor_path: self.anchor_path.clone(),
            allocator_blocked: self.allocator_blocked.clone(),
            content_read_blocked: self.content_read_blocked.clone(),
            anchor_verified: self.anchor.is_some() && self.content_read_blocked.is_none(),
            tombstone_generation: live_gen,
            pending_cross_db_count,
        }
    }

    fn block_allocator(&mut self, reason: impl Into<String>) {
        self.hwm = None;
        self.witness = None;
        self.allocator_blocked = Some(reason.into());
    }

    fn block_content_reads(&mut self, reason: impl Into<String>) {
        self.object_cache.borrow_mut().clear();
        self.content_read_blocked = Some(reason.into());
    }

    pub(crate) fn invalidate_object_cache(&self) {
        self.object_cache.borrow_mut().clear();
    }

    fn attach_highwater(&mut self) -> Result<()> {
        let hwm_path = self.root.join(HIGHWATER_FILE);
        let witness_path = self.root.join(WITNESS_FILE);
        let (established, core_store_id): (i64, String) = self.core.query_row(
            "SELECT hwm_established, store_id FROM allocator_state WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let issued_rows: i64 =
            self.core
                .query_row("SELECT COUNT(*) FROM issued_ids", [], |row| row.get(0))?;
        let mirror_rows: i64 = self.core.query_row(
            "SELECT COUNT(*) FROM allocator_mirror",
            [],
            |row| row.get(0),
        )?;

        let is_fresh = established == 0
            && issued_rows == 0
            && mirror_rows == 0
            && core_store_id.is_empty()
            && !hwm_path.exists()
            && !witness_path.exists();

        if is_fresh {
            let sid = generate_store_id();
            let anchor_path = self.anchor_dir.join(format!("{sid}.anchor.db"));
            let hwm_conn = Connection::open(&hwm_path)?;
            ensure_hwm_schema(&hwm_conn)?;
            integrity_ok(&hwm_conn)?;
            set_hwm_store_id(&hwm_conn, &sid)?;

            let witness_conn = Connection::open(&witness_path)?;
            ensure_hwm_schema(&witness_conn)?;
            integrity_ok(&witness_conn)?;
            set_hwm_store_id(&witness_conn, &sid)?;

            let anchor_conn = Connection::open(&anchor_path)?;
            ensure_anchor_schema(&anchor_conn)?;
            init_anchor_meta(&anchor_conn, &sid)?;
            integrity_ok(&anchor_conn)?;

            self.core.execute(
                "UPDATE allocator_state SET hwm_established = 1, store_id = ?1 WHERE id = 1",
                [&sid],
            )?;
            self.hwm = Some(hwm_conn);
            self.witness = Some(witness_conn);
            self.anchor = Some(anchor_conn);
            self.anchor_path = Some(anchor_path);
            self.store_id = Some(sid);
            self.allocator_blocked = None;
            return Ok(());
        }

        // 先尝试加载外部锚点：已建立的库若缺失/损坏/身份错误外部墓碑来源，必须对敏感读取 fail closed。
        if core_store_id.is_empty() {
            let reason =
                "established store is missing store_id; cannot verify external tombstone anchor";
            self.block_allocator(reason);
            self.block_content_reads(reason);
        } else {
            self.store_id = Some(core_store_id.clone());
            self.open_anchor_existing(&core_store_id)?;
            if self.anchor.is_some() {
                if let Err(err) = self.reconcile_forget_tombstones() {
                    self.block_content_reads(format!(
                        "failed to reconcile external forget tombstones: {err}"
                    ));
                    return Err(err);
                }
                if let Some(anchor) = self.anchor.as_ref() {
                    let gen = anchor_tombstone_generation(anchor)?;
                    self.observed_tombstone_generation.set(gen);
                }
                self.content_read_blocked = None;
            }
        }

        if !hwm_path.exists() {
            self.block_allocator(
                "independent high-water mark is missing; refusing to issue ids",
            );
            return Ok(());
        }
        let hwm_conn = match Connection::open(&hwm_path) {
            Ok(conn) => conn,
            Err(err) => {
                self.block_allocator(format!("cannot open high-water mark: {err}"));
                return Ok(());
            }
        };
        if let Err(err) = ensure_hwm_schema(&hwm_conn).and_then(|_| integrity_ok(&hwm_conn)) {
            self.block_allocator(format!("high-water mark corrupt: {err}"));
            return Ok(());
        }

        if !witness_path.exists() {
            self.block_allocator("allocator witness is missing; refusing to issue ids");
            return Ok(());
        }
        let witness_conn = match Connection::open(&witness_path) {
            Ok(conn) => conn,
            Err(err) => {
                self.block_allocator(format!("cannot open allocator witness: {err}"));
                return Ok(());
            }
        };
        if let Err(err) = ensure_hwm_schema(&witness_conn).and_then(|_| integrity_ok(&witness_conn))
        {
            self.block_allocator(format!("allocator witness corrupt: {err}"));
            return Ok(());
        }

        let hwm_sid = hwm_store_id(&hwm_conn)?;
        let witness_sid = hwm_store_id(&witness_conn)?;
        if core_store_id.is_empty()
            || hwm_sid.is_empty()
            || witness_sid.is_empty()
            || core_store_id != hwm_sid
            || core_store_id != witness_sid
        {
            self.block_allocator(
                "store_id mismatch or missing across core/highwater/witness; refusing to issue ids",
            );
            return Ok(());
        }

        if self.anchor.is_none() {
            // open_anchor_existing 已记录具体失败原因
            if self.allocator_blocked.is_none() {
                self.block_allocator(
                    "external monotonic anchor is missing or unreadable; refusing to issue ids",
                );
            }
            return Ok(());
        }

        self.hwm = Some(hwm_conn);
        self.witness = Some(witness_conn);
        self.reconcile_highwater()?;
        if established == 0 && self.allocator_blocked.is_none() {
            self.core.execute(
                "UPDATE allocator_state SET hwm_established = 1 WHERE id = 1",
                [],
            )?;
        }
        Ok(())
    }

    fn open_anchor_existing(&mut self, expected_store_id: &str) -> Result<()> {
        let anchor_path = self.anchor_dir.join(format!("{expected_store_id}.anchor.db"));
        self.anchor_path = Some(anchor_path.clone());
        if !anchor_path.exists() {
            self.anchor = None;
            let reason = "external monotonic anchor is missing; cannot verify forget tombstones or issue ids";
            self.block_allocator(reason);
            self.block_content_reads(reason);
            return Ok(());
        }
        let conn = match Connection::open(&anchor_path) {
            Ok(conn) => conn,
            Err(err) => {
                self.anchor = None;
                let reason = format!("cannot open external monotonic anchor: {err}");
                self.block_allocator(reason.clone());
                self.block_content_reads(reason);
                return Ok(());
            }
        };
        if let Err(err) = ensure_anchor_schema(&conn).and_then(|_| integrity_ok(&conn)) {
            self.anchor = None;
            let reason = format!("external monotonic anchor corrupt: {err}");
            self.block_allocator(reason.clone());
            self.block_content_reads(reason);
            return Ok(());
        }
        let found_sid = match anchor_store_id(&conn) {
            Ok(sid) => sid,
            Err(err) => {
                self.anchor = None;
                let reason = format!("cannot read external anchor store_id: {err}");
                self.block_allocator(reason.clone());
                self.block_content_reads(reason);
                return Ok(());
            }
        };
        if found_sid.as_deref() != Some(expected_store_id) {
            self.anchor = None;
            let reason = "external monotonic anchor store_id mismatch; cannot verify forget tombstones or issue ids";
            self.block_allocator(reason);
            self.block_content_reads(reason);
            return Ok(());
        }
        self.anchor = Some(conn);
        Ok(())
    }

    fn reconcile_forget_tombstones(&mut self) -> Result<()> {
        let tombstones: Vec<(i64, String, String, i64)> = {
            let Some(anchor) = self.anchor.as_ref() else {
                return Ok(());
            };
            let mut stmt = anchor.prepare(
                "SELECT object_internal_id, display_id_at_forget, authorized_by, forgotten_at_ms
                 FROM anchor_forget_tombstones",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            out
        };

        let mut purged_any = false;
        for (obj_id, display_id, authorized_by, forgotten_at_ms) in tombstones {
            let needs_purge: bool = {
                let obj = load_object(&self.core, obj_id)?;
                let in_forget_records: Option<i64> = self
                    .core
                    .query_row(
                        "SELECT object_internal_id FROM forget_records WHERE object_internal_id = ?1",
                        [obj_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                match obj {
                    Some(o) => !o.forgotten || o.body.is_some() || in_forget_records.is_none(),
                    None => in_forget_records.is_none(),
                }
            };
            if needs_purge {
                let tx = self
                    .core
                    .transaction_with_behavior(TransactionBehavior::Immediate)?;
                purge_forgotten_in_tx(&tx, obj_id, &display_id, &authorized_by, forgotten_at_ms)?;
                tx.commit()?;
                purged_any = true;
            } else {
                // A prior binary may have scrubbed native body but left migrated duplicate text.
                let tx=self.core.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let changed=scrub_migrated_forensics_in_tx(&tx,obj_id)?;
                tx.commit()?;
                purged_any |= changed>0;
            }
        }
        let mut scrubbed_transcript = false;
        // 确保 transcript.db 中的对应已遗忘条目也被同步清理
        let tx_tombstones: Vec<(i64, i64)> = {
            let Some(anchor) = self.anchor.as_ref() else {
                return Ok(());
            };
            let mut stmt = anchor.prepare(
                "SELECT object_internal_id, forgotten_at_ms FROM anchor_forget_tombstones",
            )?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            out
        };
        for (obj_id, forgotten_at_ms) in tx_tombstones {
            if scrub_transcript_forgotten(&self.transcript, obj_id, forgotten_at_ms)? {
                scrubbed_transcript = true;
            }
        }
        if purged_any {
            scrub_core_wal_and_freelist(&self.core)?;
            self.invalidate_object_cache();
        }
        if scrubbed_transcript {
            scrub_core_wal_and_freelist(&self.transcript)?;
        }
        // 打开恢复和外部墓碑重放都清掉 runtime 中遗留的注入正文副本。
        self.scrub_runtime_recall_bodies()?;
        Ok(())
    }

    /// 主动将外部锚点中的新增遗忘墓碑同步到当前已打开的 core.db 与 transcript.db，并失效缓存。
    pub fn sync_tombstones(&mut self) -> Result<()> {
        let live_gen = self.ensure_content_reads_allowed()?;
        self.reconcile_forget_tombstones()?;
        self.observed_tombstone_generation.set(live_gen);
        self.invalidate_object_cache();
        Ok(())
    }

    fn reconcile_highwater(&mut self) -> Result<()> {
        let result = match (self.hwm.as_mut(), self.witness.as_mut(), self.anchor.as_mut()) {
            (Some(hwm),Some(witness),Some(anchor)) => reconcile_allocator_ledgers(&mut self.core,hwm,witness,anchor),
            _=>return Ok(()),
        };
        match result {
            Ok(())=>{self.allocator_blocked=None;Ok(())}
            Err(MemoryError::AllocatorUnsafe(reason))=>{self.block_allocator(reason);Ok(())}
            Err(err)=>Err(err),
        }
    }

    pub(crate) fn now_ms(&self) -> i64 {
        self.clock.now_ms()
    }

    pub(crate) fn ensure_no_business_tx(&self, op: &str) -> Result<()> {
        if self.business_open {
            return Err(MemoryError::InvalidArgument(format!(
                "{op} cannot run inside a manual business transaction"
            )));
        }
        Ok(())
    }

    pub(crate) fn ensure_allocator(&self) -> Result<()> {
        if let Some(reason) = &self.allocator_blocked {
            return Err(MemoryError::AllocatorUnsafe(reason.clone()));
        }
        if self.hwm.is_none() {
            return Err(MemoryError::AllocatorUnsafe(
                "independent high-water mark is unavailable".into(),
            ));
        }
        if self.witness.is_none() {
            return Err(MemoryError::AllocatorUnsafe(
                "allocator witness is unavailable".into(),
            ));
        }
        if self.anchor.is_none() {
            return Err(MemoryError::AllocatorUnsafe(
                "external monotonic anchor is unavailable".into(),
            ));
        }
        Ok(())
    }

    /// 发放一个展示号和独立内部身份。高水位提交不随业务事务回滚。
    pub fn allocate(&mut self, prefix: Prefix) -> Result<IssuedId> {
        self.ensure_allocator()?;
        let now = self.now_ms();
        let issued = {
            let hwm = self.hwm.as_mut().expect("allocator checked");
            allocate_on_hwm(hwm, prefix, now)?
        };
        self.record_issue_mirror(&issued)?;
        Ok(issued)
    }

    /// Only offline migration chooses a historical display minute; allocation audit clock stays current.
    pub(crate) fn allocate_historical_display(&mut self,prefix:Prefix,display_time_ms:i64)->Result<IssuedId>{
        self.ensure_allocator()?;
        if display_time_ms<=0{return Err(MemoryError::InvalidArgument("historical ID timestamp must be positive".into()))}
        let now=self.now_ms();
        let issued={
            let hwm=self.hwm.as_mut().expect("allocator checked");
            crate::alloc::allocate_on_hwm_with_display_time(hwm,prefix,display_time_ms,now)?
        };
        self.record_issue_mirror(&issued)?;
        Ok(issued)
    }

    fn record_issue_mirror(&mut self, issued: &IssuedId) -> Result<()> {
        // 提交顺序：hwm -> witness -> external anchor -> core mirror。
        if let Some(witness) = self.witness.as_mut() {
            write_witness(witness, issued)?;
        } else {
            return Err(MemoryError::AllocatorUnsafe(
                "allocator witness is unavailable".into(),
            ));
        }
        if let Some(anchor) = self.anchor.as_mut() {
            write_anchor(anchor, issued)?;
        } else {
            return Err(MemoryError::AllocatorUnsafe(
                "external monotonic anchor is unavailable".into(),
            ));
        }
        if self.business_open {
            self.pending_business_mirrors.push(issued.clone());
        } else {
            write_mirror(&self.core, issued)?;
        }
        Ok(())
    }

    pub fn begin_business(&mut self) -> Result<()> {
        if self.business_open {
            return Err(MemoryError::InvalidArgument(
                "business transaction already open".into(),
            ));
        }
        self.core.execute_batch("BEGIN IMMEDIATE")?;
        self.business_open = true;
        self.pending_business_mirrors.clear();
        Ok(())
    }

    pub fn commit_business(&mut self) -> Result<()> {
        if !self.business_open {
            return Err(MemoryError::InvalidArgument(
                "no business transaction".into(),
            ));
        }
        let pending = std::mem::take(&mut self.pending_business_mirrors);
        for issued in &pending {
            if let Err(err) = write_mirror(&self.core, issued) {
                self.pending_business_mirrors = pending;
                return Err(err);
            }
        }
        if let Err(err) = self.core.execute_batch("COMMIT") {
            self.pending_business_mirrors = pending;
            return Err(err.into());
        }
        self.business_open = false;
        Ok(())
    }

    pub fn rollback_business(&mut self) -> Result<()> {
        if !self.business_open {
            return Err(MemoryError::InvalidArgument(
                "no business transaction".into(),
            ));
        }
        self.core.execute_batch("ROLLBACK")?;
        self.business_open = false;
        self.pending_business_mirrors.clear();
        Ok(())
    }

    pub fn create_object(
        &mut self,
        prefix: Prefix,
        body: &str,
        ctx: &WriteContext,
    ) -> Result<CommitOutcome> {
        self.commit_batch(
            &[BatchOp::Create {
                prefix,
                body: body.to_string(),
            }],
            ctx,
        )
    }

    pub fn update_body(
        &mut self,
        internal_id: i64,
        body: &str,
        ctx: &WriteContext,
    ) -> Result<CommitOutcome> {
        self.commit_batch(
            &[BatchOp::Update {
                internal_id,
                body: body.to_string(),
            }],
            ctx,
        )
    }

    /// 原子创建对象并登记归属（content_objects + versions + commits + sources + memory_layer_scope 同事务）。
    pub fn create_object_in_scope(
        &mut self,
        prefix: Prefix,
        body: &str,
        member: &str,
        workspace: &str,
        ctx: &WriteContext,
    ) -> Result<CommitOutcome> {
        self.create_object_in_scope_with_hook(prefix,body,member,workspace,ctx,|_,_| Ok(()))
    }

    /// Internal lifecycle extension: attach verified metadata/receipt to the
    /// same object creation transaction, rather than creating a second,
    /// crash-vulnerable commit. All IDs remain reserved before this transaction.
    pub(crate) fn create_object_in_scope_with_hook<F>(
        &mut self,
        prefix: Prefix,
        body: &str,
        member: &str,
        workspace: &str,
        ctx: &WriteContext,
        hook: F,
    ) -> Result<CommitOutcome>
    where F: FnOnce(&rusqlite::Connection,i64) -> Result<()> {
        self.ensure_no_business_tx("create_object_in_scope")?;
        self.ensure_allocator()?;
        if crate::MemoryLayer::from_prefix(prefix).is_none() {
            return Err(MemoryError::InvalidArgument("prefix must be a memory layer".into()));
        }
        if member.trim().is_empty() {
            return Err(MemoryError::InvalidArgument("member must not be empty".into()));
        }
        let commit_id = self.allocate(Prefix::Cm)?;
        let object_id = self.allocate(prefix)?;
        let version_id = self.allocate(Prefix::Vr)?;
        let now = self.now_ms();
        let tx = self
            .core
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        insert_scoped_object(&tx, prefix, body, member, workspace, ctx, &commit_id, &object_id, &version_id, now)?;
        hook(&tx,object_id.internal_id)?;
        tx.commit()?;
        self.invalidate_object_cache();

        let obj = self.get_object(object_id.internal_id)?.ok_or_else(|| {
            MemoryError::NotFound(format!("object {}", object_id.internal_id))
        })?;
        let ver = self.get_version(version_id.internal_id)?.ok_or_else(|| {
            MemoryError::NotFound(format!("version {}", version_id.internal_id))
        })?;
        Ok(CommitOutcome {
            commit_internal_id: commit_id.internal_id,
            commit_display_id: commit_id.display_id,
            objects: vec![obj],
            versions: vec![ver],
        })
    }

    /// 在 BEGIN IMMEDIATE 事务内原子校验 revision / version_no 并更新正文，消除并发 TOCTOU。
    pub fn update_body_if_revision(
        &mut self,
        internal_id: i64,
        expected_revision: Option<i64>,
        expected_version_no: Option<i64>,
        body: &str,
        ctx: &WriteContext,
    ) -> Result<CommitOutcome> {
        self.ensure_no_business_tx("update_body_if_revision")?;
        self.ensure_allocator()?;
        let commit_id = self.allocate(Prefix::Cm)?;
        let version_id = self.allocate(Prefix::Vr)?;
        let now = self.now_ms();
        let tx = self
            .core
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = load_object_tx(&tx, internal_id)?
            .ok_or_else(|| MemoryError::NotFound(format!("object {internal_id}")))?;
        if current.forgotten {
            return Err(MemoryError::Forbidden(format!(
                "object {internal_id} was permanently forgotten"
            )));
        }
        if current.deleted {
            return Err(MemoryError::InvalidArgument(format!(
                "object {internal_id} is deleted"
            )));
        }
        if let Some(exp_rev) = expected_revision {
            if current.content_revision != exp_rev {
                return Err(MemoryError::Conflict(format!(
                    "revision conflict on object {internal_id}: expected {exp_rev}, actual {}",
                    current.content_revision
                )));
            }
        }
        if let Some(exp_ver) = expected_version_no {
            let cur_ver_no: Option<i64> = match current.current_version_internal_id {
                Some(vid) => tx
                    .query_row(
                        "SELECT version_no FROM versions WHERE internal_id = ?1",
                        [vid],
                        |r| r.get(0),
                    )
                    .optional()?,
                None => None,
            };
            if cur_ver_no != Some(exp_ver) {
                return Err(MemoryError::Conflict(format!(
                    "version conflict on object {internal_id}: expected {exp_ver}, actual {:?}",
                    cur_ver_no
                )));
            }
        }
        if current.body.as_deref() == Some(body) {
            return Err(MemoryError::InvalidArgument(
                "content is unchanged; no version created".into(),
            ));
        }
        tx.execute(
            "INSERT INTO commits (internal_id, display_id, created_at_ms, note, undone)
             VALUES (?1, ?2, ?3, ?4, 0)",
            rusqlite::params![
                commit_id.internal_id,
                commit_id.display_id,
                commit_id.issued_at_ms,
                ctx.note
            ],
        )?;
        let next_no: i64 = tx.query_row(
            "SELECT COALESCE(MAX(version_no), 0) + 1 FROM versions WHERE object_internal_id = ?1",
            [internal_id],
            |row| row.get(0),
        )?;
        let revision_after = current.content_revision + 1;
        insert_version(
            &tx,
            &version_id,
            internal_id,
            next_no,
            Some(body),
            commit_id.internal_id,
            ctx.event_time_ms,
            now,
        )?;
        tx.execute(
            "UPDATE content_objects
             SET body = ?1, current_version_internal_id = ?2,
                 content_revision = ?3, modified_at_ms = ?4
             WHERE internal_id = ?5",
            rusqlite::params![
                body,
                version_id.internal_id,
                revision_after,
                now,
                internal_id
            ],
        )?;
        tx.execute(
            "INSERT INTO commit_items (
                commit_internal_id, object_internal_id, version_internal_id,
                previous_version_internal_id, previous_body, previous_deleted,
                created_object, revision_after
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7)",
            rusqlite::params![
                commit_id.internal_id,
                internal_id,
                version_id.internal_id,
                current.current_version_internal_id,
                current.body,
                current.deleted as i64,
                revision_after
            ],
        )?;
        insert_sources_and_task(&tx, ctx, Some(internal_id), commit_id.internal_id, now)?;
        tx.commit()?;
        self.invalidate_object_cache();

        let obj = self
            .get_object(internal_id)?
            .ok_or_else(|| MemoryError::NotFound(format!("object {internal_id}")))?;
        let ver = self
            .get_version(version_id.internal_id)?
            .ok_or_else(|| MemoryError::NotFound(format!("version {}", version_id.internal_id)))?;
        Ok(CommitOutcome {
            commit_internal_id: commit_id.internal_id,
            commit_display_id: commit_id.display_id,
            objects: vec![obj],
            versions: vec![ver],
        })
    }

    /// 在 BEGIN IMMEDIATE 事务内原子校验 revision / version_no 并软删除。
    pub fn delete_object_if_revision(
        &mut self,
        internal_id: i64,
        expected_revision: Option<i64>,
        expected_version_no: Option<i64>,
    ) -> Result<()> {
        self.ensure_no_business_tx("delete_object_if_revision")?;
        let now = self.now_ms();
        let tx = self
            .core
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = load_object_tx(&tx, internal_id)?
            .ok_or_else(|| MemoryError::NotFound(format!("object {internal_id}")))?;
        if current.forgotten {
            return Err(MemoryError::Forbidden(format!(
                "object {internal_id} was permanently forgotten"
            )));
        }
        if let Some(exp_rev) = expected_revision {
            if current.content_revision != exp_rev {
                return Err(MemoryError::Conflict(format!(
                    "revision conflict on object {internal_id}: expected {exp_rev}, actual {}",
                    current.content_revision
                )));
            }
        }
        if let Some(exp_ver) = expected_version_no {
            let cur_ver_no: Option<i64> = match current.current_version_internal_id {
                Some(vid) => tx
                    .query_row(
                        "SELECT version_no FROM versions WHERE internal_id = ?1",
                        [vid],
                        |r| r.get(0),
                    )
                    .optional()?,
                None => None,
            };
            if cur_ver_no != Some(exp_ver) {
                return Err(MemoryError::Conflict(format!(
                    "version conflict on object {internal_id}: expected {exp_ver}, actual {:?}",
                    cur_ver_no
                )));
            }
        }
        if !current.deleted {
            tx.execute(
                "UPDATE content_objects
                 SET deleted = 1, content_revision = content_revision + 1, modified_at_ms = ?1
                 WHERE internal_id = ?2",
                rusqlite::params![now, internal_id],
            )?;
        }
        tx.commit()?;
        self.invalidate_object_cache();
        Ok(())
    }

    pub fn commit_batch(&mut self, ops: &[BatchOp], ctx: &WriteContext) -> Result<CommitOutcome> {
        if ops.is_empty() {
            return Err(MemoryError::InvalidArgument("empty batch".into()));
        }
        self.ensure_no_business_tx("commit_batch")?;
        self.ensure_allocator()?;

        // 事前校验全部操作，避免无效请求不必要地占用 CM/VR 号。
        let mut simulated_bodies: HashMap<i64, Option<String>> = HashMap::new();
        for op in ops {
            match op {
                BatchOp::Create { prefix, .. } => {
                    if matches!(prefix, Prefix::Vr | Prefix::Cm) {
                        return Err(MemoryError::InvalidArgument(
                            "VR and CM are reserved for versions and commits".into(),
                        ));
                    }
                }
                BatchOp::Update { internal_id, body } => {
                    let sim_body = if let Some(prev) = simulated_bodies.get(internal_id) {
                        prev.clone()
                    } else {
                        let current = self.get_object(*internal_id)?.ok_or_else(|| {
                            MemoryError::NotFound(format!("object {internal_id}"))
                        })?;
                        if current.forgotten || self.is_forgotten(*internal_id)? {
                            return Err(MemoryError::Forbidden(format!(
                                "object {internal_id} was permanently forgotten"
                            )));
                        }
                        if current.deleted {
                            return Err(MemoryError::InvalidArgument(format!(
                                "object {internal_id} is deleted"
                            )));
                        }
                        current.body
                    };
                    if sim_body.as_deref() == Some(body.as_str()) {
                        return Err(MemoryError::InvalidArgument(
                            "content is unchanged; no version created".into(),
                        ));
                    }
                    simulated_bodies.insert(*internal_id, Some(body.clone()));
                }
            }
        }

        // 先在独立高水位上占号，再开业务事务。业务失败不回收号码（允许留空号）。
        let commit_id = self.allocate(Prefix::Cm)?;
        let mut prepared = Vec::with_capacity(ops.len());
        for op in ops {
            match op {
                BatchOp::Create { prefix, body } => {
                    let object_id = self.allocate(*prefix)?;
                    let version_id = self.allocate(Prefix::Vr)?;
                    prepared.push(PreparedOp::Create {
                        prefix: *prefix,
                        body: body.clone(),
                        object_id,
                        version_id,
                    });
                }
                BatchOp::Update { internal_id, body } => {
                    let version_id = self.allocate(Prefix::Vr)?;
                    prepared.push(PreparedOp::Update {
                        internal_id: *internal_id,
                        body: body.clone(),
                        version_id,
                    });
                }
            }
        }

        let now = self.now_ms();
        let tx = self
            .core
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO commits (internal_id, display_id, created_at_ms, note, undone)
             VALUES (?1, ?2, ?3, ?4, 0)",
            rusqlite::params![
                commit_id.internal_id,
                commit_id.display_id,
                commit_id.issued_at_ms,
                ctx.note
            ],
        )?;

        let mut object_ids = Vec::new();
        let mut version_ids = Vec::new();
        for op in prepared {
            match op {
                PreparedOp::Create {
                    prefix,
                    body,
                    object_id,
                    version_id,
                } => {
                    tx.execute(
                        "INSERT INTO content_objects (
                            internal_id, display_id, prefix, body, heat, deleted, forgotten,
                            current_version_internal_id, content_revision,
                            event_time_ms, created_at_ms, modified_at_ms
                         ) VALUES (?1, ?2, ?3, ?4, 0, 0, 0, ?5, 1, ?6, ?7, ?7)",
                        rusqlite::params![
                            object_id.internal_id,
                            object_id.display_id,
                            prefix.as_str(),
                            body,
                            version_id.internal_id,
                            ctx.event_time_ms,
                            now
                        ],
                    )?;
                    insert_version(
                        &tx,
                        &version_id,
                        object_id.internal_id,
                        1,
                        Some(&body),
                        commit_id.internal_id,
                        ctx.event_time_ms,
                        now,
                    )?;
                    tx.execute(
                        "INSERT INTO commit_items (
                            commit_internal_id, object_internal_id, version_internal_id,
                            previous_version_internal_id, previous_body, previous_deleted,
                            created_object, revision_after
                         ) VALUES (?1, ?2, ?3, NULL, NULL, 0, 1, 1)",
                        rusqlite::params![
                            commit_id.internal_id,
                            object_id.internal_id,
                            version_id.internal_id
                        ],
                    )?;
                    insert_sources_and_task(
                        &tx,
                        ctx,
                        Some(object_id.internal_id),
                        commit_id.internal_id,
                        now,
                    )?;
                    object_ids.push(object_id.internal_id);
                    version_ids.push(version_id.internal_id);
                }
                PreparedOp::Update {
                    internal_id,
                    body,
                    version_id,
                } => {
                    let current = load_object_tx(&tx, internal_id)?.ok_or_else(|| {
                        MemoryError::NotFound(format!("object {internal_id}"))
                    })?;
                    if current.forgotten {
                        return Err(MemoryError::Forbidden(format!(
                            "object {internal_id} was permanently forgotten"
                        )));
                    }
                    if current.deleted {
                        return Err(MemoryError::InvalidArgument(format!(
                            "object {internal_id} is deleted"
                        )));
                    }
                    if current.body.as_deref() == Some(body.as_str()) {
                        return Err(MemoryError::InvalidArgument(
                            "content is unchanged; no version created".into(),
                        ));
                    }
                    let next_no: i64 = tx.query_row(
                        "SELECT COALESCE(MAX(version_no), 0) + 1 FROM versions WHERE object_internal_id = ?1",
                        [internal_id],
                        |row| row.get(0),
                    )?;
                    let revision_after = current.content_revision + 1;
                    insert_version(
                        &tx,
                        &version_id,
                        internal_id,
                        next_no,
                        Some(&body),
                        commit_id.internal_id,
                        ctx.event_time_ms,
                        now,
                    )?;
                    tx.execute(
                        "UPDATE content_objects
                         SET body = ?1, current_version_internal_id = ?2,
                             content_revision = ?3, modified_at_ms = ?4
                         WHERE internal_id = ?5",
                        rusqlite::params![
                            body,
                            version_id.internal_id,
                            revision_after,
                            now,
                            internal_id
                        ],
                    )?;
                    tx.execute(
                        "INSERT INTO commit_items (
                            commit_internal_id, object_internal_id, version_internal_id,
                            previous_version_internal_id, previous_body, previous_deleted,
                            created_object, revision_after
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7)",
                        rusqlite::params![
                            commit_id.internal_id,
                            internal_id,
                            version_id.internal_id,
                            current.current_version_internal_id,
                            current.body,
                            current.deleted as i64,
                            revision_after
                        ],
                    )?;
                    insert_sources_and_task(
                        &tx,
                        ctx,
                        Some(internal_id),
                        commit_id.internal_id,
                        now,
                    )?;
                    object_ids.push(internal_id);
                    version_ids.push(version_id.internal_id);
                }
            }
        }
        if ctx.sources.iter().any(|source| source.source_kind == "phase4-intent") {
            let created: Vec<i64> = {
                let mut stmt = tx.prepare("SELECT object_internal_id FROM commit_items WHERE commit_internal_id=?1 AND created_object=1")?;
                let rows = stmt.query_map([commit_id.internal_id], |r| r.get::<_, i64>(0))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                rows
            };
            crate::workspace_path::check_new_workspaces(&tx, &created)?;
        }
        tx.commit()?;
        self.invalidate_object_cache();

        let mut objects = Vec::new();
        for id in object_ids {
            if let Some(obj) = self.get_object(id)? {
                objects.push(obj);
            }
        }
        let mut versions = Vec::new();
        for id in version_ids {
            if let Some(v) = self.get_version(id)? {
                versions.push(v);
            }
        }
        Ok(CommitOutcome {
            commit_internal_id: commit_id.internal_id,
            commit_display_id: commit_id.display_id,
            objects,
            versions,
        })
    }

    pub fn set_heat(&mut self, internal_id: i64, heat: f64) -> Result<()> {
        self.ensure_no_business_tx("set_heat")?;
        crate::recall_ext::set_explicit_heat(self, internal_id, heat)
    }

    pub fn record_read(&mut self, internal_id: i64, reader: Option<&str>) -> Result<()> {
        self.ensure_no_business_tx("record_read")?;
        let exists: Option<i64> = self
            .core
            .query_row(
                "SELECT internal_id FROM content_objects WHERE internal_id = ?1",
                [internal_id],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(MemoryError::NotFound(format!("object {internal_id}")));
        }
        self.core.execute(
            "INSERT INTO read_log (object_internal_id, read_at_ms, reader) VALUES (?1, ?2, ?3)",
            rusqlite::params![internal_id, self.now_ms(), reader],
        )?;
        Ok(())
    }

    pub fn delete_object(&mut self, internal_id: i64) -> Result<()> {
        self.ensure_no_business_tx("delete_object")?;
        let current = self
            .get_object(internal_id)?
            .ok_or_else(|| MemoryError::NotFound(format!("object {internal_id}")))?;
        if current.deleted {
            return Ok(());
        }
        self.core.execute(
            "UPDATE content_objects
             SET deleted = 1, content_revision = content_revision + 1, modified_at_ms = ?1
             WHERE internal_id = ?2",
            rusqlite::params![self.now_ms(), internal_id],
        )?;
        self.invalidate_object_cache();
        Ok(())
    }

    pub fn promote(&mut self, internal_id: i64, new_prefix: Prefix) -> Result<String> {
        self.ensure_no_business_tx("promote")?;
        if matches!(new_prefix, Prefix::Vr | Prefix::Cm) {
            return Err(MemoryError::InvalidArgument(
                "cannot promote a content object to VR or CM".into(),
            ));
        }
        let current = self
            .get_object(internal_id)?
            .ok_or_else(|| MemoryError::NotFound(format!("object {internal_id}")))?;
        if current.forgotten || self.is_forgotten(internal_id)? {
            return Err(MemoryError::Forbidden(format!(
                "cannot promote permanently forgotten object {internal_id}"
            )));
        }
        if current.deleted {
            return Err(MemoryError::InvalidArgument(format!(
                "cannot promote deleted object {internal_id}"
            )));
        }
        if current.prefix == new_prefix {
            return Err(MemoryError::InvalidArgument(
                "object already has this prefix".into(),
            ));
        }
        if let (Some(old_tier), Some(new_tier)) =
            (current.prefix.promotion_tier(), new_prefix.promotion_tier())
        {
            if new_tier <= old_tier {
                return Err(MemoryError::InvalidArgument(format!(
                    "cannot demote prefix from {} to {}",
                    current.prefix.as_str(),
                    new_prefix.as_str()
                )));
            }
        }
        let (_, minute, seq) = crate::alloc::parse_display_id(&current.display_id)?;
        let new_display = crate::alloc::format_display_id(new_prefix, &minute, seq);
        let now = self.now_ms();
        let tx = self
            .core
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Pending imported multi-sentence ST cannot escape the semantic gate
        // by changing its prefix instead of completing verified correction.
        if crate::st_semantic_guard::pending_st_semantic_review_on_conn(&tx,internal_id,None)? {
            return Err(MemoryError::Conflict("imported ST requires verified semantic correction before promotion".into()))
        }
        let existing_owner: Option<i64> = tx
            .query_row(
                "SELECT internal_id FROM display_aliases WHERE old_display_id = ?1",
                [&current.display_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(owner) = existing_owner {
            if owner != internal_id {
                return Err(MemoryError::Conflict(format!(
                    "display alias {} already belongs to object {owner}",
                    current.display_id
                )));
            }
        }
        tx.execute(
            "INSERT INTO display_aliases (internal_id, old_display_id, new_display_id, changed_at_ms, reason)
             VALUES (?1, ?2, ?3, ?4, 'promotion')
             ON CONFLICT(old_display_id) DO UPDATE SET
                new_display_id = excluded.new_display_id,
                changed_at_ms = excluded.changed_at_ms,
                reason = excluded.reason",
            rusqlite::params![internal_id, current.display_id, new_display, now],
        )?;
        tx.execute(
            "UPDATE content_objects SET display_id = ?1, prefix = ?2, modified_at_ms = ?3
             WHERE internal_id = ?4",
            rusqlite::params![new_display, new_prefix.as_str(), now, internal_id],
        )?;
        crate::recall_ext::initialize_promoted_thermal(&tx,internal_id,current.prefix,new_prefix)?;
        if let Some(layer) = crate::MemoryLayer::from_prefix(new_prefix) {
            tx.execute("UPDATE memory_layer_scope SET layer=?1,updated_at_ms=?2 WHERE object_internal_id=?3",
                rusqlite::params![layer.as_str(),now,internal_id])?;
        }
        if current.prefix == Prefix::St && new_prefix != Prefix::St {
            let scope:Option<(String,String)> = tx.query_row(
                "SELECT member,workspace FROM memory_layer_scope WHERE object_internal_id=?1",
                [internal_id],|r|Ok((r.get(0)?,r.get(1)?)),
            ).optional()?;
            if let Some((member,workspace))=scope {
                crate::lane2_maint::clear_thermal_st_candidate_on_conn(
                    &tx,internal_id,&member,&workspace,now,
                )?;
            }
        }
        tx.commit()?;
        self.invalidate_object_cache();
        Ok(new_display)
    }

    pub fn resolve_display_id(&self, display_id: &str) -> Result<Option<i64>> {
        let direct: Option<i64> = self
            .core
            .query_row(
                "SELECT internal_id FROM content_objects WHERE display_id = ?1",
                [display_id],
                |row| row.get(0),
            )
            .optional()?;
        if direct.is_some() {
            return Ok(direct);
        }
        let alias: Option<i64> = self
            .core
            .query_row(
                "SELECT internal_id FROM display_aliases WHERE old_display_id = ?1",
                [display_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(alias)
    }

    pub fn restore_version(
        &mut self,
        object_internal_id: i64,
        version_internal_id: i64,
        ctx: &WriteContext,
    ) -> Result<CommitOutcome> {
        self.ensure_no_business_tx("restore_version")?;
        let object = self
            .get_object(object_internal_id)?
            .ok_or_else(|| MemoryError::NotFound(format!("object {object_internal_id}")))?;
        if object.forgotten || self.is_forgotten(object_internal_id)? {
            return Err(MemoryError::Forbidden(
                "restore cannot revive permanently forgotten content".into(),
            ));
        }
        let version = self
            .get_version(version_internal_id)?
            .ok_or_else(|| MemoryError::NotFound(format!("version {version_internal_id}")))?;
        if version.object_internal_id != object_internal_id {
            return Err(MemoryError::InvalidArgument(
                "version does not belong to object".into(),
            ));
        }
        let body = version.body.ok_or_else(|| {
            MemoryError::Forbidden("target version body is unavailable".into())
        })?;
        self.update_body(object_internal_id, &body, ctx)
    }

    pub fn undo_commit(&mut self, commit_internal_id: i64) -> Result<UndoOutcome> {
        self.ensure_no_business_tx("undo_commit")?;
        self.ensure_content_reads_allowed()?;
        let undone: Option<i64> = self
            .core
            .query_row(
                "SELECT undone FROM commits WHERE internal_id = ?1",
                [commit_internal_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(undone_flag) = undone else {
            return Err(MemoryError::NotFound(format!(
                "commit {commit_internal_id}"
            )));
        };
        if undone_flag != 0 {
            return Ok(UndoOutcome::AlreadyUndone { commit_internal_id });
        }

        let mut stmt = self.core.prepare(
            "SELECT object_internal_id, version_internal_id, previous_version_internal_id,
                    previous_body, previous_deleted, created_object, revision_after
             FROM commit_items WHERE commit_internal_id = ?1 ORDER BY id",
        )?;
        let items = stmt
            .query_map([commit_internal_id], |row| {
                Ok(CommitItem {
                    object_internal_id: row.get(0)?,
                    version_internal_id: row.get(1)?,
                    previous_version_internal_id: row.get(2)?,
                    previous_body: row.get(3)?,
                    previous_deleted: row.get::<_, i64>(4)? != 0,
                    created_object: row.get::<_, i64>(5)? != 0,
                    revision_after: row.get(6)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        drop(stmt);

        // 按对象合并同批多次改动：用最后一条记录校验当前版本，用第一条记录恢复批前状态。
        let mut object_order: Vec<i64> = Vec::new();
        let mut grouped: HashMap<i64, (&CommitItem, &CommitItem)> = HashMap::new();
        for item in &items {
            grouped
                .entry(item.object_internal_id)
                .and_modify(|pair| pair.1 = item)
                .or_insert_with(|| {
                    object_order.push(item.object_internal_id);
                    (item, item)
                });
        }

        let mut conflicts = Vec::new();
        let mut skipped_forgotten = Vec::new();
        for obj_id in &object_order {
            let (_, last_item) = grouped[obj_id];
            let object = self
                .get_object(*obj_id)?
                .ok_or_else(|| MemoryError::NotFound(format!("object {obj_id}")))?;
            if object.forgotten || self.is_forgotten(*obj_id)? {
                skipped_forgotten.push(*obj_id);
                continue;
            }
            if object.content_revision != last_item.revision_after
                || object.current_version_internal_id != Some(last_item.version_internal_id)
            {
                conflicts.push(ConflictReport {
                    object_internal_id: *obj_id,
                    reason: "content changed after this commit".into(),
                });
            }
        }
        if !conflicts.is_empty() {
            return Ok(UndoOutcome::Conflict {
                commit_internal_id,
                conflicts,
            });
        }

        let now = self.now_ms();
        let tx = self
            .core
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for obj_id in &object_order {
            if skipped_forgotten.contains(obj_id) {
                continue;
            }
            let (first_item, _) = grouped[obj_id];
            if first_item.created_object {
                tx.execute(
                    "UPDATE content_objects
                     SET deleted = 1, content_revision = content_revision + 1, modified_at_ms = ?1
                     WHERE internal_id = ?2 AND forgotten = 0",
                    rusqlite::params![now, first_item.object_internal_id],
                )?;
            } else {
                tx.execute(
                    "UPDATE content_objects
                     SET body = ?1,
                         current_version_internal_id = ?2,
                         deleted = ?3,
                         content_revision = content_revision + 1,
                         modified_at_ms = ?4
                     WHERE internal_id = ?5 AND forgotten = 0",
                    rusqlite::params![
                        first_item.previous_body,
                        first_item.previous_version_internal_id,
                        first_item.previous_deleted as i64,
                        now,
                        first_item.object_internal_id
                    ],
                )?;
            }
        }
        tx.execute(
            "UPDATE commits SET undone = 1 WHERE internal_id = ?1",
            [commit_internal_id],
        )?;
        tx.commit()?;
        self.invalidate_object_cache();
        Ok(UndoOutcome::Undone {
            commit_internal_id,
            skipped_forgotten,
        })
    }

    pub fn forget_permanently(
        &mut self,
        object_internal_id: i64,
        auth: &ForgetAuthorization,
    ) -> Result<()> {
        self.ensure_no_business_tx("forget_permanently")?;
        if !auth.explicit || auth.authorized_by.trim().is_empty() {
            return Err(MemoryError::Forbidden(
                "permanent forget requires explicit authorization".into(),
            ));
        }
        let object = self
            .get_object(object_internal_id)?
            .ok_or_else(|| MemoryError::NotFound(format!("object {object_internal_id}")))?;
        let now = self.now_ms();

        // 遗忘墓碑独立写入外部锚点，并递增 tombstone_generation 通知所有已打开句柄/缓存失效。
        let new_gen = if let Some(anchor) = self.anchor.as_mut() {
            let atx = anchor.transaction_with_behavior(TransactionBehavior::Immediate)?;
            atx.execute(
                "INSERT OR IGNORE INTO anchor_forget_tombstones (
                    object_internal_id, display_id_at_forget, authorized_by, forgotten_at_ms
                 ) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    object_internal_id,
                    object.display_id,
                    auth.authorized_by,
                    now
                ],
            )?;
            let gen = bump_anchor_tombstone_generation(&atx)?;
            atx.commit()?;
            gen
        } else {
            return Err(MemoryError::AllocatorUnsafe(
                "external monotonic anchor unavailable; cannot persist independent forget tombstone"
                    .into(),
            ));
        };
        self.observed_tombstone_generation.set(new_gen);
        self.invalidate_object_cache();
        self.scrub_runtime_recall_bodies()?;

        // Repeat forget also scrubs migrated forensic copies left by earlier versions.

        let tx = self
            .core
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        purge_forgotten_in_tx(
            &tx,
            object_internal_id,
            &object.display_id,
            &auth.authorized_by,
            now,
        )?;
        tx.commit()?;
        scrub_core_wal_and_freelist(&self.core)?;
        if scrub_transcript_forgotten(&self.transcript, object_internal_id, now)? {
            scrub_core_wal_and_freelist(&self.transcript)?;
        }
        self.scrub_runtime_recall_bodies()?;
        Ok(())
    }


    /// 清掉 runtime 召回明细里遗留的正文副本，并截断 runtime WAL。
    /// 新快照只保存版本指针；旧库若仍有 recorded_body 列，遗忘和墓碑重放后必须为空。
    fn scrub_runtime_recall_bodies(&self) -> Result<()> {
        let table_exists: i64 = self.runtime.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='runtime_recall_turn_items'",
            [],
            |r| r.get(0),
        )?;
        if table_exists == 0 {
            return Ok(());
        }
        let has_body: bool = {
            let mut stmt = self.runtime.prepare("PRAGMA table_info(runtime_recall_turn_items)")?;
            let cols = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            cols.iter().any(|c| c == "recorded_body")
        };
        if !has_body {
            self.runtime.execute(
                "ALTER TABLE runtime_recall_turn_items ADD COLUMN recorded_body TEXT",
                [],
            )?;
            return Ok(());
        }
        let changed = self.runtime.execute(
            "UPDATE runtime_recall_turn_items SET recorded_body = NULL WHERE recorded_body IS NOT NULL",
            [],
        )?;
        if changed > 0 {
            self.runtime.execute_batch("PRAGMA secure_delete=ON;")?;
            scrub_core_wal_and_freelist(&self.runtime)?;
        }
        Ok(())
    }

    pub fn is_forgotten(&self, object_internal_id: i64) -> Result<bool> {
        let found_core: Option<i64> = self
            .core
            .query_row(
                "SELECT object_internal_id FROM forget_records WHERE object_internal_id = ?1",
                [object_internal_id],
                |row| row.get(0),
            )
            .optional()?;
        if found_core.is_some() {
            return Ok(true);
        }
        if let Some(anchor) = self.anchor.as_ref() {
            let found_anchor: Option<i64> = anchor
                .query_row(
                    "SELECT object_internal_id FROM anchor_forget_tombstones WHERE object_internal_id = ?1",
                    [object_internal_id],
                    |row| row.get(0),
                )
                .optional()?;
            if found_anchor.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// 敏感读取（正文/版本/搜索/召回/导出）门控：
    /// 1. 若 open 时外部墓碑锚点缺失/损坏/身份不符，直接 fail closed；
    /// 2. 实时验证外部锚点文件仍存在且元数据与 store_id 匹配；
    /// 3. 若外部锚点 tombstone_generation 已递增（其他句柄执行了后续遗忘），立即失效本地缓存。
    pub(crate) fn ensure_content_reads_allowed(&self) -> Result<i64> {
        if let Some(reason) = &self.content_read_blocked {
            return Err(MemoryError::ContentReadBlocked(reason.clone()));
        }
        let Some(anchor_path) = self.anchor_path.as_ref() else {
            return Err(MemoryError::ContentReadBlocked(
                "external tombstone anchor path is unavailable".into(),
            ));
        };
        if !anchor_path.exists() {
            self.invalidate_object_cache();
            return Err(MemoryError::ContentReadBlocked(
                "external tombstone anchor is missing on disk; sensitive reads blocked".into(),
            ));
        }
        let (Some(anchor), Some(sid)) = (self.anchor.as_ref(), self.store_id.as_deref()) else {
            return Err(MemoryError::ContentReadBlocked(
                "external tombstone anchor is unavailable; sensitive reads blocked".into(),
            ));
        };
        let live_gen = verify_anchor_live(anchor, sid)?;
        if live_gen != self.observed_tombstone_generation.get() {
            self.invalidate_object_cache();
            self.observed_tombstone_generation.set(live_gen);
        }
        Ok(live_gen)
    }

    pub(crate) fn is_forgotten_in_anchor(&self, object_internal_id: i64) -> Result<bool> {
        let Some(anchor) = self.anchor.as_ref() else {
            return Err(MemoryError::ContentReadBlocked(
                "external tombstone anchor unavailable".into(),
            ));
        };
        let found: Option<i64> = anchor
            .query_row(
                "SELECT object_internal_id FROM anchor_forget_tombstones WHERE object_internal_id = ?1",
                [object_internal_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    pub(crate) fn load_anchor_tombstone_ids(&self) -> Result<HashSet<i64>> {
        let Some(anchor) = self.anchor.as_ref() else {
            return Err(MemoryError::ContentReadBlocked(
                "external tombstone anchor unavailable".into(),
            ));
        };
        let mut stmt = anchor.prepare("SELECT object_internal_id FROM anchor_forget_tombstones")?;
        let rows = stmt.query_map([], |row| row.get::<_, i64>(0))?;
        let mut set = HashSet::new();
        for row in rows {
            set.insert(row?);
        }
        Ok(set)
    }

    pub fn get_object(&self, internal_id: i64) -> Result<Option<ContentObject>> {
        self.ensure_content_reads_allowed()?;
        let cur_changes = self.core.total_changes();
        let cur_data_ver: i64 = self
            .core
            .query_row("PRAGMA data_version", [], |row| row.get(0))?;
        if cur_changes != self.cached_core_changes.get()
            || cur_data_ver != self.cached_data_version.get()
        {
            self.invalidate_object_cache();
            self.cached_core_changes.set(cur_changes);
            self.cached_data_version.set(cur_data_ver);
        }
        let forgotten_in_anchor = self.is_forgotten_in_anchor(internal_id)?;
        if !forgotten_in_anchor {
            if let Some(cached) = self.object_cache.borrow().get(&internal_id) {
                return Ok(Some(cached.clone()));
            }
        }
        let mut obj = load_object(&self.core, internal_id)?;
        if let Some(ref mut o) = obj {
            if forgotten_in_anchor || o.forgotten {
                o.forgotten = true;
                o.body = None;
            } else {
                self.object_cache
                    .borrow_mut()
                    .insert(internal_id, o.clone());
            }
        }
        Ok(obj)
    }

    pub fn get_version(&self, internal_id: i64) -> Result<Option<VersionRecord>> {
        self.ensure_content_reads_allowed()?;
        let mut ver = load_version(&self.core, internal_id)?;
        if let Some(ref mut v) = ver {
            if self.is_forgotten_in_anchor(v.object_internal_id)? {
                v.body = None;
            }
        }
        Ok(ver)
    }

    pub fn list_versions(&self, object_internal_id: i64) -> Result<Vec<VersionRecord>> {
        self.ensure_content_reads_allowed()?;
        let forgotten_in_anchor = self.is_forgotten_in_anchor(object_internal_id)?;
        let mut stmt = self.core.prepare(
            "SELECT internal_id, display_id, object_internal_id, version_no, body, created_at_ms, commit_internal_id
             FROM versions WHERE object_internal_id = ?1 ORDER BY version_no",
        )?;
        let rows = stmt.query_map([object_internal_id], map_version)?;
        let mut out = Vec::new();
        for row in rows {
            let mut v = row?;
            if forgotten_in_anchor {
                v.body = None;
            }
            out.push(v);
        }
        Ok(out)
    }

    /// 敏感读取：搜索/召回未删除且未遗忘的内容对象正文。受外部墓碑门控与实时墓碑过滤保护。
    pub fn search_objects(&self, query: &str) -> Result<Vec<ContentObject>> {
        self.ensure_content_reads_allowed()?;
        let tombstones = self.load_anchor_tombstone_ids()?;
        let mut stmt = self.core.prepare(
            "SELECT internal_id, display_id, prefix, body, heat, deleted, forgotten,
                    current_version_internal_id, content_revision, event_time_ms, created_at_ms, modified_at_ms
             FROM content_objects
             WHERE deleted = 0 AND forgotten = 0 AND body IS NOT NULL
             ORDER BY internal_id",
        )?;
        let rows = stmt.query_map([], map_object)?;
        let mut out = Vec::new();
        for row in rows {
            let obj = row?;
            if tombstones.contains(&obj.internal_id) {
                continue;
            }
            if let Some(body) = &obj.body {
                if query.is_empty() || body.contains(query) {
                    out.push(obj);
                }
            }
        }
        Ok(out)
    }

    /// 敏感读取：导出对象及其版本。受外部墓碑门控保护，已遗忘对象正文强制脱敏为 None。
    pub fn export_objects(&self) -> Result<Vec<ExportedObject>> {
        self.ensure_content_reads_allowed()?;
        let tombstones = self.load_anchor_tombstone_ids()?;
        let mut stmt = self.core.prepare(
            "SELECT internal_id, display_id, prefix, body, heat, deleted, forgotten,
                    current_version_internal_id, content_revision, event_time_ms, created_at_ms, modified_at_ms
             FROM content_objects
             ORDER BY internal_id",
        )?;
        let rows = stmt.query_map([], map_object)?;
        let mut out = Vec::new();
        for row in rows {
            let mut obj = row?;
            let is_tomb = obj.forgotten || tombstones.contains(&obj.internal_id);
            if is_tomb {
                obj.forgotten = true;
                obj.body = None;
            }
            let versions = self.list_versions(obj.internal_id)?;
            out.push(ExportedObject {
                object: obj,
                versions,
            });
        }
        Ok(out)
    }

    pub fn version_count(&self, object_internal_id: i64) -> Result<i64> {
        Ok(self.core.query_row(
            "SELECT COUNT(*) FROM versions WHERE object_internal_id = ?1",
            [object_internal_id],
            |row| row.get(0),
        )?)
    }
}

enum PreparedOp {
    Create {
        prefix: Prefix,
        body: String,
        object_id: IssuedId,
        version_id: IssuedId,
    },
    Update {
        internal_id: i64,
        body: String,
        version_id: IssuedId,
    },
}

struct CommitItem {
    object_internal_id: i64,
    version_internal_id: i64,
    previous_version_internal_id: Option<i64>,
    previous_body: Option<String>,
    previous_deleted: bool,
    created_object: bool,
    revision_after: i64,
}

fn resolve_default_anchor_dir(root: &Path) -> PathBuf {
    if let Ok(env_dir) = std::env::var(ANCHOR_DIR_ENV) {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let tmp = std::env::temp_dir();
    let canon_tmp = std::fs::canonicalize(&tmp).unwrap_or_else(|_| tmp.clone());
    let canon_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    // 隔离临时目录（如合成单测）将锚点放在 temp 下的独立兄弟目录，不触碰用户真实目录。
    if canon_root.starts_with(&canon_tmp) {
        return tmp.join("uc-memory-v2-anchors");
    }
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        if !local_app_data.trim().is_empty() {
            return PathBuf::from(local_app_data).join("uc-memory-v2-anchors");
        }
    }
    if let Ok(xdg_state) = std::env::var("XDG_STATE_HOME") {
        if !xdg_state.trim().is_empty() {
            return PathBuf::from(xdg_state).join("uc-memory-v2-anchors");
        }
    }
    tmp.join("uc-memory-v2-anchors")
}

fn purge_forgotten_in_tx(
    tx: &Transaction<'_>,
    object_internal_id: i64,
    display_id: &str,
    authorized_by: &str,
    now: i64,
) -> Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO forget_records (
            object_internal_id, display_id_at_forget, authorized_by, forgotten_at_ms
         ) VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params![object_internal_id, display_id, authorized_by, now],
    )?;
    tx.execute(
        "UPDATE content_objects
         SET body = NULL, forgotten = 1, deleted = 1,
             content_revision = content_revision + 1, modified_at_ms = ?1
         WHERE internal_id = ?2 AND (forgotten=0 OR body IS NOT NULL OR deleted=0)",
        rusqlite::params![now, object_internal_id],
    )?;
    tx.execute(
        "UPDATE versions SET body = NULL WHERE object_internal_id = ?1",
        [object_internal_id],
    )?;
    tx.execute(
        "UPDATE commit_items SET previous_body = NULL WHERE object_internal_id = ?1",
        [object_internal_id],
    )?;
    tx.execute(
        "UPDATE sources SET note = NULL, source_ref = '[FORGOTTEN]' WHERE object_internal_id = ?1",
        [object_internal_id],
    )?;
    tx.execute(
        "UPDATE commits SET note = NULL
         WHERE internal_id IN (SELECT commit_internal_id FROM commit_items WHERE object_internal_id = ?1)",
        [object_internal_id],
    )?;
    tx.execute(
        "UPDATE task_credentials SET credential = '[FORGOTTEN]'
         WHERE object_internal_id = ?1
            OR (object_internal_id IS NULL AND commit_internal_id IN (
                SELECT commit_internal_id FROM commit_items WHERE object_internal_id = ?1
            ))",
        [object_internal_id],
    )?;
    tx.execute(
        "UPDATE provenance SET origin_ref = NULL, detail = NULL WHERE object_internal_id = ?1",
        [object_internal_id],
    )?;
    tx.execute(
        "UPDATE cross_db_pending
         SET payload_body = NULL, payload_meta = NULL, status = 'completed_scrubbed', updated_at_ms = ?1
         WHERE object_internal_id = ?2",
        rusqlite::params![now, object_internal_id],
    )?;
    scrub_migrated_forensics_in_tx(tx,object_internal_id)?;
    Ok(())
}

pub(crate) fn scrub_transcript_forgotten(
    transcript: &Connection,
    internal_id: i64,
    now: i64,
) -> Result<bool> {
    let changed = transcript.execute(
        "UPDATE transcript_entries
         SET body = NULL, forgotten = 1, modified_at_ms = ?1
         WHERE internal_id = ?2 AND (body IS NOT NULL OR forgotten = 0)",
        rusqlite::params![now, internal_id],
    )?;
    Ok(changed > 0)
}

pub(crate) fn scrub_core_wal_and_freelist(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "
        PRAGMA wal_checkpoint(TRUNCATE);
        VACUUM;
        PRAGMA wal_checkpoint(TRUNCATE);
        ",
    )?;
    Ok(())
}

fn write_mirror(conn: &Connection, issued: &IssuedId) -> Result<()> {
    let inserted = conn.execute(
        "INSERT OR IGNORE INTO issued_ids (internal_id, display_id, prefix, minute_key, seq, issued_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        rusqlite::params![
            issued.internal_id,
            issued.display_id,
            issued.prefix.as_str(),
            issued.minute_key,
            issued.seq as i64,
            issued.issued_at_ms
        ],
    )?;
    conn.execute(
        "INSERT INTO allocator_mirror (minute_key, last_seq) VALUES (?1, ?2)
         ON CONFLICT(minute_key) DO UPDATE SET last_seq = MAX(allocator_mirror.last_seq, excluded.last_seq)",
        rusqlite::params![issued.minute_key, issued.seq as i64],
    )?;
    conn.execute(
        "UPDATE allocator_state
         SET issued_total = issued_total + ?1,
             next_internal_id = MAX(next_internal_id, ?2)
         WHERE id = 1",
        rusqlite::params![inserted as i64, issued.internal_id + 1],
    )?;
    Ok(())
}

fn insert_version(
    tx: &Connection,
    version_id: &IssuedId,
    object_internal_id: i64,
    version_no: i64,
    body: Option<&str>,
    commit_internal_id: i64,
    event_time_ms: Option<i64>,
    now: i64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO versions (
            internal_id, display_id, object_internal_id, version_no, body,
            created_at_ms, commit_internal_id, event_time_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![
            version_id.internal_id,
            version_id.display_id,
            object_internal_id,
            version_no,
            body,
            now,
            commit_internal_id,
            event_time_ms
        ],
    )?;
    Ok(())
}

fn insert_sources_and_task(
    tx: &Connection,
    ctx: &WriteContext,
    object_internal_id: Option<i64>,
    commit_internal_id: i64,
    now: i64,
) -> Result<()> {
    for source in &ctx.sources {
        tx.execute(
            "INSERT INTO sources (object_internal_id, commit_internal_id, source_kind, source_ref, note, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                object_internal_id,
                commit_internal_id,
                source.source_kind,
                source.source_ref,
                source.note,
                now
            ],
        )?;
    }
    if let Some(task) = &ctx.task_credential {
        tx.execute(
            "INSERT INTO task_credentials (commit_internal_id, object_internal_id, task_id, actor, credential, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                commit_internal_id,
                object_internal_id,
                task.task_id,
                task.actor,
                task.credential,
                now
            ],
        )?;
    }
    Ok(())
}

fn map_object(row: &rusqlite::Row<'_>) -> rusqlite::Result<ContentObject> {
    let prefix_str: String = row.get(2)?;
    let prefix = Prefix::parse(&prefix_str).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(
            2,
            rusqlite::types::Type::Text,
            Box::new(err),
        )
    })?;
    Ok(ContentObject {
        internal_id: row.get(0)?,
        display_id: row.get(1)?,
        prefix,
        body: row.get(3)?,
        heat: row.get(4)?,
        deleted: row.get::<_, i64>(5)? != 0,
        forgotten: row.get::<_, i64>(6)? != 0,
        current_version_internal_id: row.get(7)?,
        content_revision: row.get(8)?,
        event_time_ms: row.get(9)?,
        created_at_ms: row.get(10)?,
        modified_at_ms: row.get(11)?,
    })
}

fn load_object(conn: &Connection, internal_id: i64) -> Result<Option<ContentObject>> {
    Ok(conn
        .query_row(
            "SELECT internal_id, display_id, prefix, body, heat, deleted, forgotten,
                    current_version_internal_id, content_revision, event_time_ms,
                    created_at_ms, modified_at_ms
             FROM content_objects WHERE internal_id = ?1",
            [internal_id],
            map_object,
        )
        .optional()?)
}

fn load_object_tx(tx: &Transaction<'_>, internal_id: i64) -> Result<Option<ContentObject>> {
    Ok(tx
        .query_row(
            "SELECT internal_id, display_id, prefix, body, heat, deleted, forgotten,
                    current_version_internal_id, content_revision, event_time_ms,
                    created_at_ms, modified_at_ms
             FROM content_objects WHERE internal_id = ?1",
            [internal_id],
            map_object,
        )
        .optional()?)
}

fn map_version(row: &rusqlite::Row<'_>) -> rusqlite::Result<VersionRecord> {
    Ok(VersionRecord {
        internal_id: row.get(0)?,
        display_id: row.get(1)?,
        object_internal_id: row.get(2)?,
        version_no: row.get(3)?,
        body: row.get(4)?,
        created_at_ms: row.get(5)?,
        commit_internal_id: row.get(6)?,
    })
}

fn load_version(conn: &Connection, internal_id: i64) -> Result<Option<VersionRecord>> {
    Ok(conn
        .query_row(
            "SELECT internal_id, display_id, object_internal_id, version_no, body, created_at_ms, commit_internal_id
             FROM versions WHERE internal_id = ?1",
            [internal_id],
            map_version,
        )
        .optional()?)
}

// Read the full identity, not just counts or high-water values. Internal/display
// IDs and minute sequence reservations must agree before any repair.
fn read_allocator_ledger(conn: &Connection, table:&str) -> Result<Vec<IssuedId>> {
    // Table names are selected internally, never from a caller.
    let sql=format!("SELECT internal_id,display_id,prefix,minute_key,seq,issued_at_ms FROM {table} ORDER BY internal_id");
    let mut stmt=conn.prepare(&sql)?;
    let rows=stmt.query_map([],|row|{
        let prefix_str:String=row.get(2)?;
        let prefix=Prefix::parse(&prefix_str).map_err(|err|
            rusqlite::Error::FromSqlConversionFailure(2,rusqlite::types::Type::Text,Box::new(err)))?;
        Ok(IssuedId{internal_id:row.get(0)?,display_id:row.get(1)?,prefix,
            minute_key:row.get(3)?,seq:row.get::<_,i64>(4)? as u64,issued_at_ms:row.get(5)?})
    })?;
    let out=rows.collect::<std::result::Result<Vec<_>,_>>()?;
    for row in &out {
        if row.internal_id<=0 || row.internal_id==i64::MAX || row.seq==0 || row.seq>i64::MAX as u64
            || row.display_id!=crate::alloc::format_display_id(row.prefix,&row.minute_key,row.seq)
            || crate::alloc::parse_display_id(&row.display_id).is_err(){
            return Err(MemoryError::AllocatorUnsafe(format!("invalid allocator identity in {table} at {}",row.internal_id)))
        }
    }
    Ok(out)
}

/// Return only genuinely missing rows; a conflicting or unbacked downstream
/// identity is not a recoverable crash gap. Both lists are ordered by internal ID.
fn allocator_missing<'a>(source:&'a[IssuedId],target:&[IssuedId],name:&str)->Result<Vec<&'a IssuedId>>{
    let mut i=0;let mut missing=Vec::new();
    for row in source {
        if let Some(other)=target.get(i) {
            if other.internal_id<row.internal_id{
                return Err(MemoryError::AllocatorUnsafe(format!("{name} contains unbacked allocator identity {}",other.internal_id)))
            }
            if other.internal_id==row.internal_id{
                if other!=row{
                    return Err(MemoryError::AllocatorUnsafe(format!("{name} allocator identity mismatch at {}",row.internal_id)))
                }
                i+=1;continue;
            }
        }
        missing.push(row);
    }
    if i!=target.len(){return Err(MemoryError::AllocatorUnsafe(format!("{name} contains allocator identities absent from predecessor")))}
    Ok(missing)
}

fn allocator_floors(conn:&Connection,minutes:&str,meta:&str,desired:&HashMap<String,i64>,next:i64)->Result<()>{
    let mut set=conn.prepare_cached(&format!("INSERT INTO {minutes}(minute_key,last_seq) VALUES(?1,?2)
        ON CONFLICT(minute_key) DO UPDATE SET last_seq=excluded.last_seq WHERE excluded.last_seq>{minutes}.last_seq"))?;
    for (minute,seq) in desired{
        if !minute.is_empty() && *seq>0 {set.execute(rusqlite::params![minute,seq])?;}
    }
    conn.execute(&format!("UPDATE {meta} SET next_internal_id=?1 WHERE id=1 AND next_internal_id<?1"),[next])?;
    Ok(())
}

/// Actual insert is durable in the caller's transaction. A race with an
/// already-running legitimate allocator is accepted only on an exact identity.
fn repair_ledger_rows(conn:&Connection,ledger:&str,meta:&str,rows:&[&IssuedId])->Result<()>{
    let mut insert=conn.prepare_cached(&format!("INSERT OR IGNORE INTO {ledger}
        (internal_id,display_id,prefix,minute_key,seq,issued_at_ms) VALUES(?1,?2,?3,?4,?5,?6)"))?;
    let mut check=conn.prepare_cached(&format!("SELECT EXISTS(SELECT 1 FROM {ledger}
        WHERE internal_id=?1 AND display_id=?2 AND prefix=?3 AND minute_key=?4 AND seq=?5 AND issued_at_ms=?6)"))?;
    let mut added=0i64;
    for row in rows{
        let args=rusqlite::params![row.internal_id,row.display_id,row.prefix.as_str(),row.minute_key,row.seq as i64,row.issued_at_ms];
        let count=insert.execute(args)?;
        if count==0{
            let same:bool=check.query_row(rusqlite::params![row.internal_id,row.display_id,row.prefix.as_str(),row.minute_key,row.seq as i64,row.issued_at_ms],|r|r.get(0))?;
            if !same{return Err(MemoryError::AllocatorUnsafe(format!("{ledger} conflicting allocator identity {}",row.internal_id)))}
        }
        added+=count as i64;
    }
    if added>0{
        conn.execute(&format!("UPDATE {meta} SET issued_total=issued_total+?1 WHERE id=1"),[added])?;
    }
    Ok(())
}

fn verify_issued_total(conn:&Connection,meta:&str,count:usize)->Result<()>{
    let total:i64=conn.query_row(&format!("SELECT issued_total FROM {meta} WHERE id=1"),[],|r|r.get(0))?;
    if total!=count as i64{return Err(MemoryError::AllocatorUnsafe(format!("{meta} issued_total does not match its durable ledger")))}
    Ok(())
}

fn merge_allocator_floors(merged:&mut HashMap<String,i64>,rows:impl IntoIterator<Item=(String,i64)>){
    for (minute,seq) in rows {merged.entry(minute).and_modify(|n|*n=(*n).max(seq)).or_insert(seq);}
}

fn reconcile_allocator_ledgers(core:&mut Connection,hwm:&mut Connection,witness:&mut Connection,anchor:&mut Connection)->Result<()> {
    // Stabilize HWM while reading downstream snapshots. Existing allocators commit
    // HWM first; this prevents any newer downstream ID absent from our HWM view.
    // Do not take a core write lock here: business transactions may themselves
    // request allocation. WAL core reads are safe; core repair happens later.
    let ht=hwm.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let at=anchor.unchecked_transaction()?;
    let anchor_next=anchor_next_internal(&at)?;
    let anchor_minutes=read_anchor_minutes(&at)?;
    let anchor_ledger=read_allocator_ledger(&at,"anchor_issued_ledger")?;
    verify_issued_total(&at,"anchor_meta",anchor_ledger.len())?;
    at.commit()?;
    let wt=witness.unchecked_transaction()?;
    let witness_next=hwm_next_internal(&wt)?;
    let witness_minutes:HashMap<String,i64>=read_hwm_minutes(&wt)?.into_iter().collect();
    let witness_ledger=read_allocator_ledger(&wt,"issued_ledger")?;
    verify_issued_total(&wt,"hwm_meta",witness_ledger.len())?;
    wt.commit()?;
    let hwm_next=hwm_next_internal(&ht)?;
    let hwm_minutes:HashMap<String,i64>=read_hwm_minutes(&ht)?.into_iter().collect();
    if anchor_next>hwm_next || anchor_next>witness_next{
        return Err(MemoryError::AllocatorUnsafe("rollback detected: local high-water is behind external monotonic anchor; refusing to issue ids".into()))
    }
    for (minute,seq) in &anchor_minutes{
        if hwm_minutes.get(minute).copied().unwrap_or(0)<*seq || witness_minutes.get(minute).copied().unwrap_or(0)<*seq{
            return Err(MemoryError::AllocatorUnsafe(format!("rollback detected for minute {minute}: local high-water is behind external monotonic anchor; refusing to issue ids")))
        }
    }
    let hwm_ledger=read_allocator_ledger(&ht,"issued_ledger")?;
    verify_issued_total(&ht,"hwm_meta",hwm_ledger.len())?;
    let missing_witness=allocator_missing(&hwm_ledger,&witness_ledger,"witness")?;
    let missing_anchor=allocator_missing(&hwm_ledger,&anchor_ledger,"external anchor")?;
    // Anchor commits only after witness. Missing witness records already attested
    // by anchor are a rollback/corruption, not a forward crash-repair case.
    let _=allocator_missing(&witness_ledger,&anchor_ledger,"external anchor versus witness")?;
    let ct=core.unchecked_transaction()?;
    let core_ledger=read_allocator_ledger(&ct,"issued_ids")?;
    let missing_core=allocator_missing(&hwm_ledger,&core_ledger,"core mirror")?;
    let core_minutes:HashMap<String,i64>={
        let mut st=ct.prepare("SELECT minute_key,last_seq FROM allocator_mirror")?;
        let rows=st.query_map([],|r|Ok((r.get(0)?,r.get(1)?)))?
            .collect::<std::result::Result<HashMap<_,_>,_>>()?;
        rows
    };
    let core_next:i64=ct.query_row("SELECT next_internal_id FROM allocator_state WHERE id=1",[],|r|r.get(0))?;
    ct.commit()?;
    let mut floors=hwm_minutes.clone();
    merge_allocator_floors(&mut floors,witness_minutes.iter().map(|(k,v)|(k.clone(),*v)));
    merge_allocator_floors(&mut floors,core_minutes.iter().map(|(k,v)|(k.clone(),*v)));
    merge_allocator_floors(&mut floors,hwm_ledger.iter().map(|r|(r.minute_key.clone(),r.seq as i64)));
    let next=hwm_next.max(witness_next).max(core_next).max(hwm_ledger.last().map_or(1,|r|r.internal_id+1));
    let needs_floor=|m:&HashMap<String,i64>,n:i64| next>n||floors.iter().any(|(k,v)|m.get(k).copied().unwrap_or(0)<*v);
    if needs_floor(&hwm_minutes,hwm_next){
        allocator_floors(&ht,"minute_highwater","hwm_meta",&floors,next)?;
    }
    // Preserve durability order: commit HWM before advancing either witness or anchor.
    ht.commit()?;
    if !missing_witness.is_empty() || needs_floor(&witness_minutes,witness_next){
        let tx=witness.transaction_with_behavior(TransactionBehavior::Immediate)?;
        repair_ledger_rows(&tx,"issued_ledger","hwm_meta",&missing_witness)?;
        allocator_floors(&tx,"minute_highwater","hwm_meta",&floors,next)?;
        tx.commit()?;
    }
    let anchor_map=anchor_minutes.into_iter().collect();
    if !missing_anchor.is_empty() || needs_floor(&anchor_map,anchor_next){
        let tx=anchor.transaction_with_behavior(TransactionBehavior::Immediate)?;
        repair_ledger_rows(&tx,"anchor_issued_ledger","anchor_meta",&missing_anchor)?;
        allocator_floors(&tx,"anchor_minute_highwater","anchor_meta",&floors,next)?;
        tx.commit()?;
    }
    if !missing_core.is_empty() || needs_floor(&core_minutes,core_next){
        let tx=core.transaction_with_behavior(TransactionBehavior::Immediate)?;
        repair_ledger_rows(&tx,"issued_ids","allocator_state",&missing_core)?;
        allocator_floors(&tx,"allocator_mirror","allocator_state",&floors,next)?;
        tx.commit()?;
    }
    Ok(())
}

fn write_witness(conn: &mut Connection, issued: &IssuedId) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let inserted = tx.execute(
        "INSERT OR IGNORE INTO issued_ledger (internal_id, display_id, prefix, minute_key, seq, issued_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        rusqlite::params![
            issued.internal_id,
            issued.display_id,
            issued.prefix.as_str(),
            issued.minute_key,
            issued.seq as i64,
            issued.issued_at_ms
        ],
    )?;
    tx.execute(
        "INSERT INTO minute_highwater (minute_key, last_seq) VALUES (?1, ?2)
         ON CONFLICT(minute_key) DO UPDATE SET last_seq = MAX(minute_highwater.last_seq, excluded.last_seq)",
        rusqlite::params![issued.minute_key, issued.seq as i64],
    )?;
    tx.execute(
        "UPDATE hwm_meta
         SET next_internal_id = MAX(next_internal_id, ?1),
             issued_total = issued_total + ?2
         WHERE id = 1",
        rusqlite::params![issued.internal_id + 1, inserted as i64],
    )?;
    tx.commit()?;
    Ok(())
}

fn write_anchor(conn: &mut Connection, issued: &IssuedId) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let inserted = tx.execute(
        "INSERT OR IGNORE INTO anchor_issued_ledger (internal_id, display_id, prefix, minute_key, seq, issued_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        rusqlite::params![
            issued.internal_id,
            issued.display_id,
            issued.prefix.as_str(),
            issued.minute_key,
            issued.seq as i64,
            issued.issued_at_ms
        ],
    )?;
    tx.execute(
        "INSERT INTO anchor_minute_highwater (minute_key, last_seq) VALUES (?1, ?2)
         ON CONFLICT(minute_key) DO UPDATE SET last_seq = MAX(anchor_minute_highwater.last_seq, excluded.last_seq)",
        rusqlite::params![issued.minute_key, issued.seq as i64],
    )?;
    tx.execute(
        "UPDATE anchor_meta
         SET next_internal_id = MAX(next_internal_id, ?1),
             issued_total = issued_total + ?2
         WHERE id = 1",
        rusqlite::params![issued.internal_id + 1, inserted as i64],
    )?;
    tx.commit()?;
    Ok(())
}


include!("store_forensic_scrub.inc.rs");

// Called only inside an existing core write transaction. ID allocation stays outside it.
pub(crate) fn insert_scoped_object(tx:&Connection, prefix:Prefix, body:&str, member:&str,
    workspace:&str, ctx:&WriteContext, commit_id:&IssuedId, object_id:&IssuedId,
    version_id:&IssuedId, now:i64)->Result<()> {
    let layer=crate::MemoryLayer::from_prefix(prefix)
        .ok_or_else(||MemoryError::InvalidArgument("invalid memory layer".into()))?;
        tx.execute(
            "INSERT INTO commits (internal_id, display_id, created_at_ms, note, undone)
             VALUES (?1, ?2, ?3, ?4, 0)",
            rusqlite::params![
                commit_id.internal_id,
                commit_id.display_id,
                commit_id.issued_at_ms,
                ctx.note
            ],
        )?;
        tx.execute(
            "INSERT INTO content_objects (
                internal_id, display_id, prefix, body, heat, deleted, forgotten,
                current_version_internal_id, content_revision,
                event_time_ms, created_at_ms, modified_at_ms
             ) VALUES (?1, ?2, ?3, ?4, 0, 0, 0, ?5, 1, ?6, ?7, ?7)",
            rusqlite::params![
                object_id.internal_id,
                object_id.display_id,
                prefix.as_str(),
                body,
                version_id.internal_id,
                ctx.event_time_ms,
                now
            ],
        )?;
        insert_version(
            tx,
            &version_id,
            object_id.internal_id,
            1,
            Some(body),
            commit_id.internal_id,
            ctx.event_time_ms,
            now,
        )?;
        tx.execute(
            "INSERT INTO commit_items (
                commit_internal_id, object_internal_id, version_internal_id,
                previous_version_internal_id, previous_body, previous_deleted,
                created_object, revision_after
             ) VALUES (?1, ?2, ?3, NULL, NULL, 0, 1, 1)",
            rusqlite::params![
                commit_id.internal_id,
                object_id.internal_id,
                version_id.internal_id
            ],
        )?;
        insert_sources_and_task(
            tx,
            ctx,
            Some(object_id.internal_id),
            commit_id.internal_id,
            now,
        )?;
        tx.execute(
            "INSERT INTO memory_layer_scope (object_internal_id, layer, member, workspace, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                object_id.internal_id,
                layer.as_str(),
                member.trim(),
                workspace.trim(),
                now
            ],
        )?;
        crate::recall_ext::initialize_fresh_thermal(
            tx, object_id.internal_id, prefix, now,
        )?;
        if matches!(prefix, Prefix::St | Prefix::Lt) {
            crate::lane2_maint::register_fresh_memory_on_conn(
                tx, object_id.internal_id, member.trim(), workspace.trim(), now,
            )?;
        }
    Ok(())
}
