use std::collections::HashSet;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use console_memory_v2::{
    parse_display_id, BatchOp, Clock, ForgetAuthorization, MemoryStore, Prefix, UndoOutcome,
    WriteContext, CORE_FILE, EMOTION_DIR, RUNTIME_FILE, TRANSCRIPT_FILE,
};
use tempfile::TempDir;

#[derive(Debug)]
struct ManualClock {
    now: AtomicI64,
}

impl ManualClock {
    fn new(now: i64) -> Arc<Self> {
        Arc::new(Self {
            now: AtomicI64::new(now),
        })
    }
    fn set(&self, now: i64) {
        self.now.store(now, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }
}

fn beijing_ms(y: i32, m: u32, d: u32, hh: u32, mm: u32, ss: u32) -> i64 {
    assert_eq!((y, m, d), (2027, 1, 1));
    // 2027-01-01 00:00:00 北京时间 = 2026-12-31 16:00:00 UTC
    let midnight = 1_798_768_800_000i64 - 10 * 3_600_000;
    midnight + ((hh as i64) * 3600 + (mm as i64) * 60 + ss as i64) * 1000
}

fn open_at(dir: &TempDir, clock: Arc<ManualClock>) -> MemoryStore {
    MemoryStore::open_with_clock(dir.path(), clock).unwrap()
}

#[test]
fn creates_three_databases_and_emotion_dir() {
    let dir = TempDir::new().unwrap();
    let store = MemoryStore::open(dir.path()).unwrap();
    assert!(dir.path().join(CORE_FILE).is_file());
    assert!(dir.path().join(TRANSCRIPT_FILE).is_file());
    assert!(dir.path().join(RUNTIME_FILE).is_file());
    assert!(dir.path().join(EMOTION_DIR).is_dir());
    assert!(dir.path().join("id-highwater.db").is_file());
    let _ = store;
}

#[test]
fn display_id_format_and_global_sequence_within_minute() {
    let dir = TempDir::new().unwrap();
    let clock = ManualClock::new(beijing_ms(2027, 1, 1, 10, 35, 7));
    let mut store = open_at(&dir, clock.clone());

    let a = store.allocate(Prefix::Lt).unwrap();
    let b = store.allocate(Prefix::Tx).unwrap();
    let c = store.allocate(Prefix::Pm).unwrap();
    assert_eq!(a.display_id, "LT-202701011035-001");
    assert_eq!(b.display_id, "TX-202701011035-002");
    assert_eq!(c.display_id, "PM-202701011035-003");
    assert_ne!(a.internal_id, b.internal_id);
    assert_eq!(a.issued_at_ms, beijing_ms(2027, 1, 1, 10, 35, 7));

    clock.set(beijing_ms(2027, 1, 1, 10, 36, 0));
    let d = store.allocate(Prefix::St).unwrap();
    assert_eq!(d.display_id, "ST-202701011036-001");

    let prefixes = [
        Prefix::Tx,
        Prefix::Pm,
        Prefix::St,
        Prefix::Lt,
        Prefix::Ep,
        Prefix::Ev,
        Prefix::Tp,
        Prefix::Ho,
        Prefix::Vr,
        Prefix::Cm,
        Prefix::Ws,
    ];
    clock.set(beijing_ms(2027, 1, 1, 11, 0, 0));
    for (i, prefix) in prefixes.iter().enumerate() {
        let issued = store.allocate(*prefix).unwrap();
        let (parsed_prefix, minute, seq) = parse_display_id(&issued.display_id).unwrap();
        assert_eq!(parsed_prefix, *prefix);
        assert_eq!(minute, "202701011100");
        assert_eq!(seq, (i as u64) + 1);
        assert!(issued.display_id.ends_with(&format!("-{:03}", i + 1)));
    }
}

#[test]
fn sequence_expands_past_999() {
    let dir = TempDir::new().unwrap();
    let clock = ManualClock::new(beijing_ms(2027, 1, 1, 12, 0, 0));
    let mut store = open_at(&dir, clock);
    let mut last = String::new();
    for _ in 0..1000 {
        last = store.allocate(Prefix::Lt).unwrap().display_id;
    }
    assert_eq!(last, "LT-202701011200-1000");
}

#[test]
fn concurrent_allocations_are_unique() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().to_path_buf();
    let clock = ManualClock::new(beijing_ms(2027, 1, 1, 13, 0, 0));
    let _warmup = MemoryStore::open_with_clock(&root, clock.clone()).unwrap();

    let collected = Arc::new(Mutex::new(Vec::new()));
    let mut handles = Vec::new();
    for t in 0..4 {
        let root = root.clone();
        let clock = clock.clone();
        let collected = collected.clone();
        handles.push(thread::spawn(move || {
            let mut store = MemoryStore::open_with_clock(&root, clock).unwrap();
            let prefix = if t % 2 == 0 { Prefix::Lt } else { Prefix::Tx };
            for _ in 0..25 {
                let issued = store.allocate(prefix).unwrap();
                collected.lock().unwrap().push(issued.display_id);
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let ids = collected.lock().unwrap();
    assert_eq!(ids.len(), 100);
    let unique: HashSet<_> = ids.iter().cloned().collect();
    assert_eq!(unique.len(), ids.len());
    let mut seqs: Vec<u64> = ids
        .iter()
        .map(|id| parse_display_id(id).unwrap().2)
        .collect();
    seqs.sort_unstable();
    assert_eq!(seqs, (1..=100).collect::<Vec<_>>());
}

#[test]
fn deleted_ids_are_not_reused() {
    let dir = TempDir::new().unwrap();
    let clock = ManualClock::new(beijing_ms(2027, 1, 1, 14, 0, 0));
    let mut store = open_at(&dir, clock);
    let created = store
        .create_object(Prefix::Lt, "synthetic-a", &WriteContext::default())
        .unwrap();
    let object = &created.objects[0];
    let display = object.display_id.clone();
    let seq = parse_display_id(&display).unwrap().2;
    store.delete_object(object.internal_id).unwrap();
    let next = store.allocate(Prefix::Lt).unwrap();
    assert_ne!(next.display_id, display);
    assert!(next.seq > seq);
    assert!(store.get_object(object.internal_id).unwrap().unwrap().deleted);
}

#[test]
fn clock_rollback_does_not_reuse_ids() {
    let dir = TempDir::new().unwrap();
    let clock = ManualClock::new(beijing_ms(2027, 1, 1, 15, 0, 0));
    let mut store = open_at(&dir, clock.clone());
    let first = store.allocate(Prefix::Lt).unwrap();
    let second = store.allocate(Prefix::Tx).unwrap();
    assert_eq!(first.display_id, "LT-202701011500-001");
    assert_eq!(second.display_id, "TX-202701011500-002");

    clock.set(beijing_ms(2027, 1, 1, 15, 1, 0));
    let later = store.allocate(Prefix::Pm).unwrap();
    assert_eq!(later.display_id, "PM-202701011501-001");

    clock.set(beijing_ms(2027, 1, 1, 15, 0, 30));
    let rolled = store.allocate(Prefix::St).unwrap();
    assert_eq!(rolled.display_id, "ST-202701011500-003");
    assert_ne!(rolled.seq, first.seq);
    assert_ne!(rolled.seq, second.seq);
}

#[test]
fn reopen_does_not_reuse_ids() {
    let dir = TempDir::new().unwrap();
    let clock = ManualClock::new(beijing_ms(2027, 1, 1, 16, 0, 0));
    let first_display;
    let first_internal;
    {
        let mut store = open_at(&dir, clock.clone());
        let issued = store.allocate(Prefix::Ho).unwrap();
        first_display = issued.display_id;
        first_internal = issued.internal_id;
    }
    let mut store = open_at(&dir, clock);
    let again = store.allocate(Prefix::Ho).unwrap();
    assert_ne!(again.display_id, first_display);
    assert_ne!(again.internal_id, first_internal);
    assert_eq!(again.display_id, "HO-202701011600-002");
}

#[test]
fn business_rollback_does_not_reclaim_ids() {
    let dir = TempDir::new().unwrap();
    let clock = ManualClock::new(beijing_ms(2027, 1, 1, 17, 0, 0));
    let mut store = open_at(&dir, clock);
    let first = store.allocate(Prefix::Lt).unwrap();
    store.begin_business().unwrap();
    let inside = store.allocate(Prefix::Pm).unwrap();
    store.rollback_business().unwrap();
    let after = store.allocate(Prefix::St).unwrap();
    assert_eq!(first.seq, 1);
    assert_eq!(inside.seq, 2);
    assert_eq!(after.seq, 3);
    assert_ne!(after.display_id, inside.display_id);
}

#[test]
fn content_change_creates_version_heat_and_read_do_not() {
    let dir = TempDir::new().unwrap();
    let clock = ManualClock::new(beijing_ms(2027, 1, 1, 18, 0, 0));
    let mut store = open_at(&dir, clock);
    let created = store
        .create_object(Prefix::Lt, "body-v1", &WriteContext::default())
        .unwrap();
    let id = created.objects[0].internal_id;
    assert_eq!(store.version_count(id).unwrap(), 1);

    store.set_heat(id, 9.5).unwrap();
    store.record_read(id, Some("synthetic-reader")).unwrap();
    assert_eq!(store.version_count(id).unwrap(), 1);
    assert_eq!(store.get_object(id).unwrap().unwrap().heat, 9.5);

    let updated = store
        .update_body(id, "body-v2", &WriteContext::default())
        .unwrap();
    assert_eq!(store.version_count(id).unwrap(), 2);
    assert_eq!(updated.objects[0].body.as_deref(), Some("body-v2"));
    assert!(updated.versions[0].display_id.starts_with("VR-"));
    assert!(updated.commit_display_id.starts_with("CM-"));
}

#[test]
fn restore_single_object_to_specified_version() {
    let dir = TempDir::new().unwrap();
    let clock = ManualClock::new(beijing_ms(2027, 1, 1, 19, 0, 0));
    let mut store = open_at(&dir, clock);
    let created = store
        .create_object(Prefix::Ep, "original", &WriteContext::default())
        .unwrap();
    let id = created.objects[0].internal_id;
    let v1 = created.versions[0].internal_id;
    store
        .update_body(id, "changed", &WriteContext::default())
        .unwrap();
    let restored = store
        .restore_version(id, v1, &WriteContext::default())
        .unwrap();
    assert_eq!(restored.objects[0].body.as_deref(), Some("original"));
    assert_eq!(store.version_count(id).unwrap(), 3);
    assert_ne!(restored.versions[0].internal_id, v1);
}

#[test]
fn batch_undo_refuses_later_conflict_without_overwrite() {
    let dir = TempDir::new().unwrap();
    let clock = ManualClock::new(beijing_ms(2027, 1, 1, 20, 0, 0));
    let mut store = open_at(&dir, clock);
    let a = store
        .create_object(Prefix::Lt, "a0", &WriteContext::default())
        .unwrap();
    let b = store
        .create_object(Prefix::St, "b0", &WriteContext::default())
        .unwrap();
    let a_id = a.objects[0].internal_id;
    let b_id = b.objects[0].internal_id;

    let batch = store
        .commit_batch(
            &[
                BatchOp::Update {
                    internal_id: a_id,
                    body: "a1".into(),
                },
                BatchOp::Update {
                    internal_id: b_id,
                    body: "b1".into(),
                },
            ],
            &WriteContext::default(),
        )
        .unwrap();

    store
        .update_body(a_id, "a2-later", &WriteContext::default())
        .unwrap();

    let outcome = store.undo_commit(batch.commit_internal_id).unwrap();
    match outcome {
        UndoOutcome::Conflict { conflicts, .. } => {
            assert!(conflicts.iter().any(|c| c.object_internal_id == a_id));
        }
        UndoOutcome::Undone { .. } | UndoOutcome::AlreadyUndone { .. } => panic!("undo should report conflict"),
    }
    assert_eq!(
        store.get_object(a_id).unwrap().unwrap().body.as_deref(),
        Some("a2-later")
    );
    assert_eq!(
        store.get_object(b_id).unwrap().unwrap().body.as_deref(),
        Some("b1")
    );

    let c = store
        .create_object(Prefix::Pm, "c0", &WriteContext::default())
        .unwrap();
    let c_id = c.objects[0].internal_id;
    let clean = store
        .commit_batch(
            &[BatchOp::Update {
                internal_id: c_id,
                body: "c1".into(),
            }],
            &WriteContext::default(),
        )
        .unwrap();
    let undone = store.undo_commit(clean.commit_internal_id).unwrap();
    assert!(matches!(undone, UndoOutcome::Undone { .. }));
    assert_eq!(
        store.get_object(c_id).unwrap().unwrap().body.as_deref(),
        Some("c0")
    );
}

#[test]
fn forget_requires_authorization_and_restore_does_not_revive_body() {
    let dir = TempDir::new().unwrap();
    let clock = ManualClock::new(beijing_ms(2027, 1, 1, 21, 0, 0));
    let mut store = open_at(&dir, clock);
    let created = store
        .create_object(Prefix::Lt, "secret-synthetic-body", &WriteContext::default())
        .unwrap();
    let id = created.objects[0].internal_id;
    let v1 = created.versions[0].internal_id;
    let commit_id = created.commit_internal_id;
    store
        .update_body(id, "secret-synthetic-body-2", &WriteContext::default())
        .unwrap();

    let denied = store.forget_permanently(
        id,
        &ForgetAuthorization {
            explicit: false,
            authorized_by: "tester".into(),
        },
    );
    assert!(denied.is_err());
    assert_eq!(
        store.get_object(id).unwrap().unwrap().body.as_deref(),
        Some("secret-synthetic-body-2")
    );

    store
        .forget_permanently(
            id,
            &ForgetAuthorization {
                explicit: true,
                authorized_by: "tester".into(),
            },
        )
        .unwrap();

    let forgotten = store.get_object(id).unwrap().unwrap();
    assert!(forgotten.forgotten);
    assert!(forgotten.body.is_none());
    for version in store.list_versions(id).unwrap() {
        assert!(version.body.is_none());
    }

    let restore = store.restore_version(id, v1, &WriteContext::default());
    assert!(restore.is_err());
    assert!(store.get_object(id).unwrap().unwrap().body.is_none());

    let undo = store.undo_commit(commit_id).unwrap();
    match undo {
        UndoOutcome::Undone { skipped_forgotten, .. } => {
            assert!(skipped_forgotten.contains(&id));
        }
        UndoOutcome::Conflict { .. } | UndoOutcome::AlreadyUndone { .. } => {}
    }
    assert!(store.get_object(id).unwrap().unwrap().body.is_none());
    for version in store.list_versions(id).unwrap() {
        assert!(version.body.is_none());
    }

    let note: Option<String> = store
        .core()
        .query_row(
            "SELECT authorized_by FROM forget_records WHERE object_internal_id = ?1",
            [id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(note.as_deref(), Some("tester"));
    let columns: Vec<String> = {
        let mut stmt = store
            .core()
            .prepare("PRAGMA table_info(forget_records)")
            .unwrap();
        stmt.query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    assert!(!columns.iter().any(|c| c == "body"));
}

#[test]
fn promotion_changes_prefix_and_keeps_internal_identity() {
    let dir = TempDir::new().unwrap();
    let clock = ManualClock::new(beijing_ms(2027, 1, 1, 22, 0, 0));
    let mut store = open_at(&dir, clock);
    let created = store
        .create_object(Prefix::St, "short", &WriteContext::default())
        .unwrap();
    let id = created.objects[0].internal_id;
    let old = created.objects[0].display_id.clone();
    let new_display = store.promote(id, Prefix::Lt).unwrap();
    assert!(old.starts_with("ST-"));
    assert!(new_display.starts_with("LT-"));
    assert_eq!(old[3..], new_display[3..]);
    let obj = store.get_object(id).unwrap().unwrap();
    assert_eq!(obj.internal_id, id);
    assert_eq!(obj.display_id, new_display);
    assert_eq!(store.resolve_display_id(&old).unwrap(), Some(id));
}

#[test]
fn missing_highwater_after_issue_stops_allocation() {
    let dir = TempDir::new().unwrap();
    let clock = ManualClock::new(beijing_ms(2027, 1, 1, 23, 0, 0));
    {
        let mut store = open_at(&dir, clock.clone());
        store.allocate(Prefix::Ws).unwrap();
    }
    std::fs::remove_file(dir.path().join("id-highwater.db")).unwrap();
    let _ = std::fs::remove_file(dir.path().join("id-highwater.db-wal"));
    let _ = std::fs::remove_file(dir.path().join("id-highwater.db-shm"));
    let mut store = open_at(&dir, clock);
    let err = store.allocate(Prefix::Ws).unwrap_err();
    let text = err.to_string();
    assert!(text.contains("allocator stopped"), "{text}");
}

#[test]
fn migration_reservation_tables_exist_and_are_empty() {
    let dir = TempDir::new().unwrap();
    let store = MemoryStore::open(dir.path()).unwrap();
    for table in [
        "import_records",
        "migration_jobs",
        "provenance",
        "utterance_origin",
        "offline_id_map",
        "cross_db_pending",
    ] {
        let count: i64 = store
            .core()
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0, "{table}");
    }
}
