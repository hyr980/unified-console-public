//! R2 #187 补充：迁移导入在落盘前/落盘后的故障注入、重启与并发幂等、同键不同内容冲突。
//! 仅使用合成数据与隔离临时目录。

use std::sync::Arc;
use std::thread;

use console_memory_v2::{
    Clock, MemoryError, MemoryStore, PayloadExclusionKind, Prefix, SortTimeInputs,
    SyntheticObjectMigrationInput, SyntheticTranscriptMigrationInput, TranscriptCaptureInput,
    UtteranceOrigin, FORMAL_ACTIVATION_BEIJING_MS,
};
use tempfile::TempDir;

#[derive(Debug)]
struct FixedClock;
impl Clock for FixedClock {
    fn now_ms(&self) -> i64 {
        1_798_770_907_000
    }
}

fn store(d: &TempDir, a: &TempDir) -> MemoryStore {
    MemoryStore::open_with_anchor(d.path(), a.path(), Arc::new(FixedClock)).unwrap()
}

fn count(s: &MemoryStore, table: &str) -> i64 {
    let conn = if table == "transcript_entries" {
        s.transcript()
    } else {
        s.core()
    };
    conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

fn trigger(s: &MemoryStore, name: &str, timing: &str, table: &str) {
    s.core()
        .execute_batch(&format!(
            "CREATE TRIGGER {name} {timing} INSERT ON {table} BEGIN SELECT RAISE(ABORT, 'synthetic fault {name}'); END;"
        ))
        .or_else(|_| {
            s.transcript().execute_batch(&format!(
                "CREATE TRIGGER {name} {timing} INSERT ON {table} BEGIN SELECT RAISE(ABORT, 'synthetic fault {name}'); END;"
            ))
        })
        .unwrap();
}

fn drop_trigger(s: &MemoryStore, name: &str) {
    let sql = format!("DROP TRIGGER IF EXISTS {name};");
    let _ = s.core().execute_batch(&sql);
    let _ = s.transcript().execute_batch(&sql);
}

fn obj(old_id: &str, body: &str) -> SyntheticObjectMigrationInput {
    SyntheticObjectMigrationInput {
        source_db: "synthetic-old".into(),
        item_type: "LT".into(),
        member: "synthetic-member".into(),
        workspace: "synthetic-ws".into(),
        old_id: old_id.into(),
        prefix: Prefix::Lt,
        body: body.into(),
        event_time_ms: None,
        sort_times: SortTimeInputs::default(),
        provenance_kind: "synthetic".into(),
        provenance_ref: old_id.into(),
        provenance_detail: None,
        payload_kind: PayloadExclusionKind::Allowed,
    }
}

fn capture(body: &str, t: i64) -> TranscriptCaptureInput {
    TranscriptCaptureInput {
        body: body.into(),
        event_time_ms: t,
        origin: UtteranceOrigin::ActualSpeech,
        source_label: Some("synthetic-session".into()),
        freeze_cutoff_ms: None,
        payload_kind: PayloadExclusionKind::Allowed,
    }
}

fn tx(old_id: &str, body: &str) -> SyntheticTranscriptMigrationInput {
    SyntheticTranscriptMigrationInput {
        source_db: "synthetic-old".into(),
        item_type: "TX".into(),
        member: "synthetic-member".into(),
        workspace: "synthetic-ws".into(),
        old_id: old_id.into(),
        capture: capture(body, FORMAL_ACTIVATION_BEIJING_MS + 8000),
        provenance_kind: "synthetic".into(),
        provenance_ref: old_id.into(),
        provenance_detail: None,
    }
}

fn issued_total(s: &MemoryStore) -> i64 {
    s.core()
        .query_row("SELECT issued_total FROM allocator_state WHERE id = 1", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn object_fault_before_persist_and_after_persist_retry_is_idempotent() {
    // 落盘前：内容事务尚未开始前，预留写入失败 -> 无对象、无映射。
    {
        let d = TempDir::new().unwrap();
        let a = TempDir::new().unwrap();
        let mut s = store(&d, &a);
        trigger(&s, "fault_reserve", "BEFORE", "migration_source_keys");
        assert!(s.import_synthetic_object(&obj("one", "synthetic-body")).is_err());
        drop_trigger(&s, "fault_reserve");
        assert_eq!(count(&s, "content_objects"), 0);
        assert_eq!(count(&s, "offline_id_map"), 0);
        drop(s);
        let mut s = store(&d, &a);
        s.import_synthetic_object(&obj("one", "synthetic-body")).unwrap();
        assert_eq!(count(&s, "content_objects"), 1);
        assert_eq!(count(&s, "offline_id_map"), 1);
    }

    // 内容事务中途：对象已写入同一事务但映射前失败 -> 全部回滚；重试复用预留号。
    {
        let d = TempDir::new().unwrap();
        let a = TempDir::new().unwrap();
        let mut s = store(&d, &a);
        trigger(&s, "fault_map", "BEFORE", "offline_id_map");
        assert!(s.import_synthetic_object(&obj("one", "synthetic-body")).is_err());
        assert_eq!(count(&s, "content_objects"), 0, "object must roll back with mapping");
        assert_eq!(count(&s, "versions"), 0);
        assert_eq!(count(&s, "provenance"), 0);
        let reserved: i64 = s
            .core()
            .query_row("SELECT reserved_internal_id FROM migration_source_keys", [], |r| r.get(0))
            .unwrap();
        drop_trigger(&s, "fault_map");
        drop(s);
        let mut s = store(&d, &a);
        let before = issued_total(&s);
        let m = s.import_synthetic_object(&obj("one", "synthetic-body")).unwrap();
        assert_eq!(m.new_internal_id, reserved, "retry must reuse reserved id");
        assert_eq!(issued_total(&s), before, "retry must not allocate again");
        assert_eq!(count(&s, "content_objects"), 1);
        assert_eq!(count(&s, "versions"), 1);
        assert_eq!(count(&s, "provenance"), 1);
        assert_eq!(count(&s, "sources"), 1);
        assert_eq!(count(&s, "offline_id_map"), 1);
    }

    // 落盘后：映射 AFTER INSERT 故障，事务仍回滚；以及成功提交后重启重试不重复。
    {
        let d = TempDir::new().unwrap();
        let a = TempDir::new().unwrap();
        let mut s = store(&d, &a);
        trigger(&s, "fault_after_map", "AFTER", "offline_id_map");
        assert!(s.import_synthetic_object(&obj("one", "synthetic-body")).is_err());
        drop_trigger(&s, "fault_after_map");
        assert_eq!(count(&s, "content_objects"), 0);
        assert_eq!(count(&s, "offline_id_map"), 0);
        let m1 = s.import_synthetic_object(&obj("one", "synthetic-body")).unwrap();
        drop(s);
        let mut s = store(&d, &a);
        let m2 = s.import_synthetic_object(&obj("one", "synthetic-body")).unwrap();
        assert!(m2.already_mapped);
        assert_eq!(m1.new_internal_id, m2.new_internal_id);
        assert_eq!(count(&s, "content_objects"), 1);
        assert_eq!(count(&s, "versions"), 1);
        assert_eq!(count(&s, "offline_id_map"), 1);
    }
}

#[test]
fn transcript_fault_before_and_after_transcript_persist_retry_no_duplicate() {
    // 落盘前：transcript.db 写入前失败（core 预留 + outbox + 来源已提交）。
    {
        let d = TempDir::new().unwrap();
        let a = TempDir::new().unwrap();
        let mut s = store(&d, &a);
        trigger(&s, "fault_tx_insert", "BEFORE", "transcript_entries");
        assert!(s.import_synthetic_transcript(&tx("one", "synthetic-import-raw")).is_err());
        drop_trigger(&s, "fault_tx_insert");
        assert_eq!(count(&s, "transcript_entries"), 0);
        assert_eq!(count(&s, "offline_id_map"), 0);
        assert_eq!(count(&s, "migration_source_keys"), 1);
        let reserved: i64 = s
            .core()
            .query_row("SELECT reserved_internal_id FROM migration_source_keys", [], |r| r.get(0))
            .unwrap();
        drop(s);
        // 重启会触发 outbox 幂等补写；随后重试导入。
        let mut s = store(&d, &a);
        let before = issued_total(&s);
        let m = s.import_synthetic_transcript(&tx("one", "synthetic-import-raw")).unwrap();
        assert_eq!(m.new_internal_id, reserved);
        assert_eq!(issued_total(&s), before, "retry must not allocate again");
        assert_eq!(count(&s, "transcript_entries"), 1);
        assert_eq!(count(&s, "offline_id_map"), 1);
        assert_eq!(count(&s, "provenance"), 1);
        assert_eq!(s.pending_cross_db_count().unwrap(), 0);
    }

    // 落盘后：transcript.db 已写入，映射提交前失败；重启后重试不重复。
    {
        let d = TempDir::new().unwrap();
        let a = TempDir::new().unwrap();
        let mut s = store(&d, &a);
        trigger(&s, "fault_map", "BEFORE", "offline_id_map");
        assert!(s.import_synthetic_transcript(&tx("one", "synthetic-import-raw")).is_err());
        drop_trigger(&s, "fault_map");
        assert_eq!(count(&s, "transcript_entries"), 1);
        assert_eq!(count(&s, "offline_id_map"), 0);
        drop(s);
        let mut s = store(&d, &a);
        s.import_synthetic_transcript(&tx("one", "synthetic-import-raw")).unwrap();
        s.import_synthetic_transcript(&tx("one", "synthetic-import-raw")).unwrap();
        assert_eq!(count(&s, "transcript_entries"), 1, "retry duplicated transcript");
        assert_eq!(count(&s, "offline_id_map"), 1);
        assert_eq!(count(&s, "provenance"), 1);
        assert_eq!(count(&s, "utterance_origin"), 1);
    }

    // 映射落盘后（AFTER INSERT）故障：映射事务回滚，重试仍只有一条。
    {
        let d = TempDir::new().unwrap();
        let a = TempDir::new().unwrap();
        let mut s = store(&d, &a);
        trigger(&s, "fault_after_map", "AFTER", "offline_id_map");
        assert!(s.import_synthetic_transcript(&tx("one", "synthetic-import-raw")).is_err());
        drop_trigger(&s, "fault_after_map");
        drop(s);
        let mut s = store(&d, &a);
        s.import_synthetic_transcript(&tx("one", "synthetic-import-raw")).unwrap();
        assert_eq!(count(&s, "transcript_entries"), 1);
        assert_eq!(count(&s, "offline_id_map"), 1);
    }
}

#[test]
fn same_source_key_with_different_content_is_explicit_conflict() {
    let d = TempDir::new().unwrap();
    let a = TempDir::new().unwrap();
    let mut s = store(&d, &a);
    s.import_synthetic_object(&obj("one", "synthetic-body")).unwrap();
    match s.import_synthetic_object(&obj("one", "synthetic-body-changed")) {
        Err(MemoryError::Conflict(_)) => {}
        other => panic!("expected Conflict, got {other:?}"),
    }
    let body: String = s
        .core()
        .query_row("SELECT body FROM content_objects", [], |r| r.get(0))
        .unwrap();
    assert_eq!(body, "synthetic-body");
    assert_eq!(count(&s, "content_objects"), 1);
    assert_eq!(count(&s, "versions"), 1);

    s.import_synthetic_transcript(&tx("t1", "synthetic-import-raw")).unwrap();
    match s.import_synthetic_transcript(&tx("t1", "synthetic-import-raw-changed")) {
        Err(MemoryError::Conflict(_)) => {}
        other => panic!("expected Conflict, got {other:?}"),
    }
    assert_eq!(count(&s, "transcript_entries"), 1);

    // 同一旧 ID 但不同成员/工作区是不同键，允许各自导入。
    let mut other_member = obj("one", "synthetic-other-member");
    other_member.member = "synthetic-member-2".into();
    s.import_synthetic_object(&other_member).unwrap();
    assert_eq!(count(&s, "content_objects"), 2);
}

#[test]
fn concurrent_same_source_key_allocates_once() {
    let d = TempDir::new().unwrap();
    let a = TempDir::new().unwrap();
    let _bootstrap = store(&d, &a);
    drop(_bootstrap);
    let data = d.path().to_path_buf();
    let anchor = a.path().to_path_buf();
    let mut handles = Vec::new();
    for _ in 0..4 {
        let data = data.clone();
        let anchor = anchor.clone();
        handles.push(thread::spawn(move || {
            let mut s = MemoryStore::open_with_anchor(&data, &anchor, Arc::new(FixedClock)).unwrap();
            let o = s.import_synthetic_object(&obj("one", "synthetic-body")).map(|m| m.new_internal_id);
            let t = s
                .import_synthetic_transcript(&tx("one", "synthetic-import-raw"))
                .map(|m| m.new_internal_id);
            (o, t)
        }));
    }
    let mut obj_ids = Vec::new();
    let mut tx_ids = Vec::new();
    for h in handles {
        let (o, t) = h.join().unwrap();
        obj_ids.push(o.expect("concurrent object import"));
        tx_ids.push(t.expect("concurrent transcript import"));
    }
    assert!(obj_ids.windows(2).all(|w| w[0] == w[1]), "{obj_ids:?}");
    assert!(tx_ids.windows(2).all(|w| w[0] == w[1]), "{tx_ids:?}");
    let s = store(&d, &a);
    assert_eq!(count(&s, "content_objects"), 1);
    assert_eq!(count(&s, "transcript_entries"), 1);
    assert_eq!(count(&s, "offline_id_map"), 2);
    assert_eq!(count(&s, "migration_source_keys"), 2);
}

#[test]
fn precise_cutoff_boundary_and_legacy_second_precision() {
    let d = TempDir::new().unwrap();
    let a = TempDir::new().unwrap();
    let mut s = store(&d, &a);
    assert_eq!(FORMAL_ACTIVATION_BEIJING_MS, 1_797_970_087_252);
    for t in [1_797_970_087_000, 1_797_970_087_251] {
        let e = s.capture_transcript(&capture("synthetic-boundary", t)).unwrap();
        assert_eq!(e.capture_mode, console_memory_v2::CaptureMode::Raw, "{t}");
    }
    for t in [1_797_970_087_252, 1_797_970_087_253] {
        let e = s.capture_transcript(&capture("synthetic-boundary", t)).unwrap();
        assert_eq!(e.capture_mode, console_memory_v2::CaptureMode::Active, "{t}");
    }
}
