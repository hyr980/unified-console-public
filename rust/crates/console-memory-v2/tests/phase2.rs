use std::sync::Arc;

use chrono::{FixedOffset, TimeZone};
use console_memory_v2::{
    resolve_sort_time, CaptureMode, Clock, ForgetAuthorization, MemoryError, MemoryStore,
    PayloadExclusionKind, Prefix, SortTimeCandidate, SortTimeInputs, SortTimeTier,
    SyntheticObjectMigrationInput, SyntheticTranscriptMigrationInput, TimeQuality,
    TranscriptCaptureInput, UtteranceOrigin, WriteContext, CORE_FILE, FORMAL_ACTIVATION_BEIJING_MS,
    HIGHWATER_FILE, TRANSCRIPT_FILE, WITNESS_FILE,
};
use tempfile::TempDir;

#[derive(Debug)]
struct FixedClock(i64);

impl Clock for FixedClock {
    fn now_ms(&self) -> i64 {
        self.0
    }
}

fn open_custom(data: &TempDir, anchor: &TempDir) -> MemoryStore {
    MemoryStore::open_with_anchor(
        data.path(),
        anchor.path(),
        Arc::new(FixedClock(1_798_770_907_000)),
    )
    .unwrap()
}

fn assert_content_blocked<T: std::fmt::Debug>(res: Result<T, MemoryError>, label: &str) {
    match res {
        Err(MemoryError::ContentReadBlocked(_)) => {}
        other => panic!("{label}: expected ContentReadBlocked, got {other:?}"),
    }
}

#[test]
fn missing_corrupt_and_wrong_identity_anchor_block_all_sensitive_reads_but_allow_diagnostics() {
    let sentinel_obj = "SYNTHETIC-OBJ-SENSITIVE-887766";
    let sentinel_tx = "SYNTHETIC-TX-SENSITIVE-554433";

    // (a) Missing anchor
    {
        let data = TempDir::new().unwrap();
        let anchor = TempDir::new().unwrap();
        let (obj_id, ver_id, tx_id, anchor_file) = {
            let mut s = open_custom(&data, &anchor);
            let created = s
                .create_object(Prefix::Lt, sentinel_obj, &WriteContext::default())
                .unwrap();
            let tx = s
                .capture_transcript(&TranscriptCaptureInput {
                    body: sentinel_tx.into(),
                    event_time_ms: FORMAL_ACTIVATION_BEIJING_MS + 1000,
                    origin: UtteranceOrigin::ActualSpeech,
                    source_label: Some("synthetic-room".into()),
                    freeze_cutoff_ms: None,
                    payload_kind: PayloadExclusionKind::Allowed,
                })
                .unwrap();
            (
                created.objects[0].internal_id,
                created.versions[0].internal_id,
                tx.internal_id,
                s.anchor_path().unwrap().to_path_buf(),
            )
        };

        std::fs::remove_file(&anchor_file).unwrap();
        let _ = std::fs::remove_file(anchor_file.with_extension("db-wal"));
        let _ = std::fs::remove_file(anchor_file.with_extension("db-shm"));

        let s = open_custom(&data, &anchor);
        assert!(s.is_content_read_blocked());
        assert!(s.is_allocator_blocked());
        let diag = s.diagnostics();
        assert!(!diag.anchor_verified);
        assert!(diag.content_read_blocked.is_some());
        assert!(diag.allocator_blocked.is_some());
        // Non-memory runtime DB remains accessible (no global non-memory halt)
        s.runtime()
            .execute(
                "INSERT OR REPLACE INTO runtime_kv (key, value, updated_at_ms) VALUES ('diag', 'ok', 1)",
                [],
            )
            .unwrap();

        assert_content_blocked(s.get_object(obj_id), "missing/get_object");
        assert_content_blocked(s.get_version(ver_id), "missing/get_version");
        assert_content_blocked(s.list_versions(obj_id), "missing/list_versions");
        assert_content_blocked(s.search_objects("SENSITIVE"), "missing/search_objects");
        assert_content_blocked(s.export_objects(), "missing/export_objects");
        assert_content_blocked(s.get_transcript(tx_id), "missing/get_transcript");
        assert_content_blocked(s.search_transcripts("SENSITIVE"), "missing/search_transcripts");
        assert_content_blocked(s.export_transcripts(), "missing/export_transcripts");
    }

    // (b) Corrupt anchor
    {
        let data = TempDir::new().unwrap();
        let anchor = TempDir::new().unwrap();
        let (obj_id, anchor_file) = {
            let mut s = open_custom(&data, &anchor);
            let created = s
                .create_object(Prefix::St, sentinel_obj, &WriteContext::default())
                .unwrap();
            (
                created.objects[0].internal_id,
                s.anchor_path().unwrap().to_path_buf(),
            )
        };
        std::fs::write(&anchor_file, b"corrupt-non-sqlite-bytes").unwrap();

        let s = open_custom(&data, &anchor);
        assert!(s.is_content_read_blocked());
        assert_content_blocked(s.get_object(obj_id), "corrupt/get_object");
        assert_content_blocked(s.list_versions(obj_id), "corrupt/list_versions");
        assert_content_blocked(s.search_objects(""), "corrupt/search_objects");
        assert_content_blocked(s.export_objects(), "corrupt/export_objects");
    }

    // (c) Wrong store_id identity in anchor
    {
        let data = TempDir::new().unwrap();
        let anchor = TempDir::new().unwrap();
        let (obj_id, anchor_file) = {
            let mut s = open_custom(&data, &anchor);
            let created = s
                .create_object(Prefix::St, sentinel_obj, &WriteContext::default())
                .unwrap();
            (
                created.objects[0].internal_id,
                s.anchor_path().unwrap().to_path_buf(),
            )
        };
        let aconn = rusqlite::Connection::open(&anchor_file).unwrap();
        aconn
            .execute(
                "UPDATE anchor_meta SET store_id = 'ucm2-wrong-identity-0000' WHERE id = 1",
                [],
            )
            .unwrap();
        drop(aconn);

        let s = open_custom(&data, &anchor);
        assert!(s.is_content_read_blocked());
        assert_content_blocked(s.get_object(obj_id), "wrong-id/get_object");
        assert_content_blocked(s.list_versions(obj_id), "wrong-id/list_versions");
        assert_content_blocked(s.search_objects(""), "wrong-id/search_objects");
        assert_content_blocked(s.export_objects(), "wrong-id/export_objects");
    }
}

#[test]
fn normal_allocation_stop_does_not_block_content_reads() {
    // Missing local id-highwater.db stops allocation, but external anchor IS verified -> reads still work!
    let data = TempDir::new().unwrap();
    let anchor = TempDir::new().unwrap();
    let obj_id = {
        let mut s = open_custom(&data, &anchor);
        s.create_object(Prefix::Lt, "synthetic-readable-body", &WriteContext::default())
            .unwrap()
            .objects[0]
            .internal_id
    };
    std::fs::remove_file(data.path().join(HIGHWATER_FILE)).unwrap();
    let _ = std::fs::remove_file(data.path().join("id-highwater.db-wal"));
    let _ = std::fs::remove_file(data.path().join("id-highwater.db-shm"));

    let mut s = open_custom(&data, &anchor);
    assert!(s.is_allocator_blocked());
    assert!(!s.is_content_read_blocked());
    assert!(matches!(
        s.allocate(Prefix::St),
        Err(MemoryError::AllocatorUnsafe(_))
    ));
    let obj = s.get_object(obj_id).unwrap().unwrap();
    assert_eq!(obj.body.as_deref(), Some("synthetic-readable-body"));
    assert_eq!(s.list_versions(obj_id).unwrap().len(), 1);
    assert_eq!(s.search_objects("readable").unwrap().len(), 1);
    assert_eq!(s.export_objects().unwrap().len(), 1);

    // Same for missing id-witness.db
    let data2 = TempDir::new().unwrap();
    let anchor2 = TempDir::new().unwrap();
    let obj_id2 = {
        let mut s2 = open_custom(&data2, &anchor2);
        s2.create_object(Prefix::St, "synthetic-witness-case", &WriteContext::default())
            .unwrap()
            .objects[0]
            .internal_id
    };
    std::fs::remove_file(data2.path().join(WITNESS_FILE)).unwrap();
    let mut s2 = open_custom(&data2, &anchor2);
    assert!(s2.is_allocator_blocked());
    assert!(!s2.is_content_read_blocked());
    assert!(s2.allocate(Prefix::St).is_err());
    assert_eq!(
        s2.get_object(obj_id2).unwrap().unwrap().body.as_deref(),
        Some("synthetic-witness-case")
    );
}

#[test]
fn already_open_handle_cache_and_stale_copy_never_leak_after_later_forget() {
    let data = TempDir::new().unwrap();
    let stale_copy = TempDir::new().unwrap();
    let anchor = TempDir::new().unwrap();
    let sentinel = "SYNTHETIC-OPEN-CACHE-SECRET-9911";

    let obj_id = {
        let mut s = open_custom(&data, &anchor);
        s.create_object(Prefix::Lt, sentinel, &WriteContext::default())
            .unwrap()
            .objects[0]
            .internal_id
    };

    // Copy the entire local data root BEFORE forget into a separate stale copy dir
    for f in [CORE_FILE, HIGHWATER_FILE, WITNESS_FILE, TRANSCRIPT_FILE] {
        std::fs::copy(data.path().join(f), stale_copy.path().join(f)).unwrap();
    }

    // Open two handles BEFORE forget and warm their in-memory object_cache
    let s1 = open_custom(&data, &anchor);
    let s_stale = open_custom(&stale_copy, &anchor);
    assert_eq!(
        s1.get_object(obj_id).unwrap().unwrap().body.as_deref(),
        Some(sentinel)
    );
    assert_eq!(
        s_stale.get_object(obj_id).unwrap().unwrap().body.as_deref(),
        Some(sentinel)
    );

    // Another handle performs permanent forget
    {
        let mut s2 = open_custom(&data, &anchor);
        s2.forget_permanently(
            obj_id,
            &ForgetAuthorization {
                explicit: true,
                authorized_by: "synthetic-owner".into(),
            },
        )
        .unwrap();
    }

    // Neither already-open handle (with warmed cache) nor already-open stale copy may leak body
    for (label, handle) in [("s1-live", &s1), ("s_stale-copy", &s_stale)] {
        let obj = handle.get_object(obj_id).unwrap().unwrap();
        assert!(obj.forgotten, "{label}: expected forgotten=true");
        assert!(obj.body.is_none(), "{label}: leaked forgotten body via get_object/cache");
        for v in handle.list_versions(obj_id).unwrap() {
            assert!(v.body.is_none(), "{label}: leaked forgotten version body");
        }
        assert!(
            handle.search_objects(sentinel).unwrap().is_empty(),
            "{label}: leaked forgotten body via search_objects"
        );
        let exported = handle.export_objects().unwrap();
        let exp = exported.iter().find(|e| e.object.internal_id == obj_id).unwrap();
        assert!(exp.object.body.is_none(), "{label}: leaked via export_objects");
        assert!(exp.versions.iter().all(|v| v.body.is_none()));
    }
}

#[test]
fn cross_db_outbox_crash_recovery_is_idempotent_and_respects_forget() {
    let data = TempDir::new().unwrap();
    let anchor = TempDir::new().unwrap();

    // 1. Simulate crash after core.db commit, before transcript.db apply
    let tx1_id = {
        let mut s = open_custom(&data, &anchor);
        let issued = s
            .capture_transcript_deferred(&TranscriptCaptureInput {
                body: "synthetic-outbox-crash-payload".into(),
                event_time_ms: FORMAL_ACTIVATION_BEIJING_MS + 5000,
                origin: UtteranceOrigin::ExplicitSource,
                source_label: Some("synthetic-chat".into()),
                freeze_cutoff_ms: None,
                payload_kind: PayloadExclusionKind::Allowed,
            })
            .unwrap();
        assert_eq!(s.pending_cross_db_count().unwrap(), 1);
        assert!(s.get_transcript(issued.internal_id).unwrap().is_none());
        issued.internal_id
    };

    // 2. Reopen -> automatic idempotent recovery
    {
        let mut s = open_custom(&data, &anchor);
        assert_eq!(s.pending_cross_db_count().unwrap(), 0);
        let entry = s.get_transcript(tx1_id).unwrap().unwrap();
        assert_eq!(
            entry.body.as_deref(),
            Some("synthetic-outbox-crash-payload")
        );
        assert_eq!(entry.capture_mode, CaptureMode::Active);
        assert_eq!(entry.origin, Some(UtteranceOrigin::ExplicitSource));

        // Repeated reconcile is a clean no-op
        let report = s.reconcile_cross_db_pending().unwrap();
        assert_eq!(report.applied, 0);
        assert_eq!(report.remaining_pending, 0);
    }

    // 3. Deferred transcript forgotten in anchor before flush -> scrubbed, never written to transcript.db
    {
        let mut s = open_custom(&data, &anchor);
        let tx2 = s
            .capture_transcript_deferred(&TranscriptCaptureInput {
                body: "SYNTHETIC-DEFERRED-FORGET-7788".into(),
                event_time_ms: FORMAL_ACTIVATION_BEIJING_MS + 9000,
                origin: UtteranceOrigin::ActualSpeech,
                source_label: None,
                freeze_cutoff_ms: None,
                payload_kind: PayloadExclusionKind::Allowed,
            })
            .unwrap();
        // Record tombstone in core forget_records (simulating forget before outbox flush)
        s.core()
            .execute(
                "INSERT INTO forget_records (object_internal_id, display_id_at_forget, authorized_by, forgotten_at_ms)
                 VALUES (?1, ?2, 'synthetic-owner', 1798770907000)",
                rusqlite::params![tx2.internal_id, tx2.display_id],
            )
            .unwrap();
        let report = s.reconcile_cross_db_pending().unwrap();
        assert_eq!(report.scrubbed_forgotten, 1);
        assert_eq!(report.applied, 0);
        assert!(s.get_transcript(tx2.internal_id).unwrap().is_none());
    }
}

#[test]
fn transcript_capture_origin_time_boundary_and_exclusions() {
    // Exact Beijing timestamp check: 2026-12-23 04:08:07.252 +08:00 (R2 #187 precise cutoff)
    let tz = FixedOffset::east_opt(8 * 3600).unwrap();
    let expected_ms = tz
        .with_ymd_and_hms(2026, 12, 23, 4, 8, 7)
        .unwrap()
        .timestamp_millis()
        + 252;
    assert_eq!(FORMAL_ACTIVATION_BEIJING_MS, expected_ms);
    assert_eq!(FORMAL_ACTIVATION_BEIJING_MS, 1_797_970_087_252);

    let data = TempDir::new().unwrap();
    let anchor = TempDir::new().unwrap();
    let mut s = open_custom(&data, &anchor);

    // Earlier than activation -> Raw
    let raw_tx = s
        .capture_transcript(&TranscriptCaptureInput {
            body: "synthetic-early-raw".into(),
            event_time_ms: FORMAL_ACTIVATION_BEIJING_MS - 1,
            origin: UtteranceOrigin::UnknownPurpose,
            source_label: Some("legacy-log".into()),
            freeze_cutoff_ms: Some(FORMAL_ACTIVATION_BEIJING_MS + 60_000),
            payload_kind: PayloadExclusionKind::Allowed,
        })
        .unwrap();
    assert_eq!(raw_tx.capture_mode, CaptureMode::Raw);
    assert_eq!(raw_tx.origin, Some(UtteranceOrigin::UnknownPurpose));

    // Within [activation, freeze_cutoff] -> Active
    let active_tx = s
        .capture_transcript(&TranscriptCaptureInput {
            body: "synthetic-active-speech".into(),
            event_time_ms: FORMAL_ACTIVATION_BEIJING_MS,
            origin: UtteranceOrigin::MachineInjection,
            source_label: Some("synthetic-bot".into()),
            freeze_cutoff_ms: Some(FORMAL_ACTIVATION_BEIJING_MS + 60_000),
            payload_kind: PayloadExclusionKind::Allowed,
        })
        .unwrap();
    assert_eq!(active_tx.capture_mode, CaptureMode::Active);
    assert_eq!(active_tx.origin, Some(UtteranceOrigin::MachineInjection));

    // Past freeze_cutoff -> rejected
    assert!(s
        .capture_transcript(&TranscriptCaptureInput {
            body: "synthetic-after-freeze".into(),
            event_time_ms: FORMAL_ACTIVATION_BEIJING_MS + 60_001,
            origin: UtteranceOrigin::ActualSpeech,
            source_label: None,
            freeze_cutoff_ms: Some(FORMAL_ACTIVATION_BEIJING_MS + 60_000),
            payload_kind: PayloadExclusionKind::Allowed,
        })
        .is_err());

    // Excluded payload kinds -> rejected
    for excluded in [
        PayloadExclusionKind::ToolProcess,
        PayloadExclusionKind::Attachment,
        PayloadExclusionKind::InternalReasoning,
    ] {
        assert!(s
            .capture_transcript(&TranscriptCaptureInput {
                body: "should-not-be-stored".into(),
                event_time_ms: FORMAL_ACTIVATION_BEIJING_MS + 100,
                origin: UtteranceOrigin::ActualSpeech,
                source_label: None,
                freeze_cutoff_ms: None,
                payload_kind: excluded,
            })
            .is_err());
    }

    // Permanent forget on transcript scrubs transcript.db and raw bytes
    let secret = "SYNTHETIC-TX-FORGET-SECRET-332211";
    let f_tx = s
        .capture_transcript(&TranscriptCaptureInput {
            body: secret.into(),
            event_time_ms: FORMAL_ACTIVATION_BEIJING_MS + 500,
            origin: UtteranceOrigin::ActualSpeech,
            source_label: None,
            freeze_cutoff_ms: None,
            payload_kind: PayloadExclusionKind::Allowed,
        })
        .unwrap();
    s.forget_transcript_permanently(
        f_tx.internal_id,
        &ForgetAuthorization {
            explicit: true,
            authorized_by: "synthetic-owner".into(),
        },
    )
    .unwrap();
    let after = s.get_transcript(f_tx.internal_id).unwrap().unwrap();
    assert!(after.forgotten);
    assert!(after.body.is_none());
    assert!(s.search_transcripts(secret).unwrap().is_empty());
    drop(s);

    let raw = std::fs::read(data.path().join(TRANSCRIPT_FILE)).unwrap();
    assert!(
        !raw.windows(secret.len()).any(|w| w == secret.as_bytes()),
        "forgotten transcript secret leaked in transcript.db raw bytes"
    );
}

#[test]
fn synthetic_migration_interfaces_sort_time_fallback_and_idempotency() {
    // 1. 6-tier sort time fallback without fabricating timestamps
    let empty = resolve_sort_time(&SortTimeInputs::default());
    assert_eq!(empty.tier, SortTimeTier::None);
    assert_eq!(empty.timestamp_ms, None);
    assert_eq!(empty.quality, TimeQuality::Unknown);

    let partial = resolve_sort_time(&SortTimeInputs {
        earliest_traceable_version: Some(SortTimeCandidate {
            timestamp_ms: Some(1_700_000_300_000),
            source: "synthetic_v1_versions".into(),
            quality: TimeQuality::Approximate,
        }),
        migration_time: Some(SortTimeCandidate {
            timestamp_ms: Some(1_798_770_907_000),
            source: "migration_clock".into(),
            quality: TimeQuality::Approximate,
        }),
        ..Default::default()
    });
    assert_eq!(partial.tier, SortTimeTier::EarliestTraceableVersion);
    assert_eq!(partial.timestamp_ms, Some(1_700_000_300_000));
    assert_eq!(partial.quality, TimeQuality::Approximate);

    // 2. Job + import_record + idempotent synthetic object & transcript import
    let data = TempDir::new().unwrap();
    let anchor = TempDir::new().unwrap();
    let mut s = open_custom(&data, &anchor);

    let job_id = s
        .start_migration_job("synthetic_dry_run", Some("phase2 synthetic test"))
        .unwrap();
    let import_id = s
        .record_import_start(job_id, "synthetic_legacy.db", "synthetic-fixture", None)
        .unwrap();

    let obj_input = SyntheticObjectMigrationInput {
        source_db: "synthetic_legacy.db".into(),
        item_type: "lt_memory".into(),
        member: "synthetic-member".into(),
        workspace: "ws-alpha".into(),
        old_id: "42".into(),
        prefix: Prefix::Lt,
        body: "synthetic-migrated-lt-body".into(),
        event_time_ms: Some(1_700_000_300_000),
        sort_times: SortTimeInputs {
            earliest_traceable_version: Some(SortTimeCandidate {
                timestamp_ms: Some(1_700_000_300_000),
                source: "synthetic_versions".into(),
                quality: TimeQuality::Approximate,
            }),
            ..Default::default()
        },
        provenance_kind: "synthetic_import".into(),
        provenance_ref: "legacy:42".into(),
        provenance_detail: Some("synthetic-only".into()),
        payload_kind: PayloadExclusionKind::Allowed,
    };

    let m1 = s.import_synthetic_object(&obj_input).unwrap();
    assert!(!m1.already_mapped);
    let m2 = s.import_synthetic_object(&obj_input).unwrap();
    assert!(m2.already_mapped);
    assert_eq!(m1.new_internal_id, m2.new_internal_id);
    assert_eq!(m1.new_display_id, m2.new_display_id);

    let tx_input = SyntheticTranscriptMigrationInput {
        source_db: "synthetic_transcript.db".into(),
        item_type: "utterance".into(),
        member: "synthetic-member".into(),
        workspace: "ws-alpha".into(),
        old_id: "tx-7".into(),
        capture: TranscriptCaptureInput {
            body: "synthetic-migrated-raw-tx".into(),
            event_time_ms: FORMAL_ACTIVATION_BEIJING_MS - 10_000,
            origin: UtteranceOrigin::ActualSpeech,
            source_label: Some("synthetic-old-tx".into()),
            freeze_cutoff_ms: None,
            payload_kind: PayloadExclusionKind::Allowed,
        },
        provenance_kind: "synthetic_tx_import".into(),
        provenance_ref: "legacy_tx:7".into(),
        provenance_detail: None,
    };
    let t1 = s.import_synthetic_transcript(&tx_input).unwrap();
    assert!(!t1.already_mapped);
    let t2 = s.import_synthetic_transcript(&tx_input).unwrap();
    assert!(t2.already_mapped);
    assert_eq!(t1.new_internal_id, t2.new_internal_id);

    let imported_tx = s.get_transcript(t1.new_internal_id).unwrap().unwrap();
    assert_eq!(imported_tx.capture_mode, CaptureMode::Raw);

    s.finish_import_record(import_id, "completed", Some("2 synthetic items"))
        .unwrap();
    s.update_migration_job_status(job_id, "completed", None)
        .unwrap();
    let job = s.get_migration_job(job_id).unwrap().unwrap();
    assert_eq!(job.status, "completed");
}

#[test]
fn synthetic_migration_copy_uses_independent_anchor_without_rolling_back_official_anchor() {
    let official_data = TempDir::new().unwrap();
    let official_anchor = TempDir::new().unwrap();

    // Establish an official synthetic store
    let (official_sid, official_anchor_file) = {
        let mut official = open_custom(&official_data, &official_anchor);
        official
            .create_object(Prefix::Pm, "synthetic-official-item", &WriteContext::default())
            .unwrap();
        (
            official.store_id().unwrap().to_string(),
            official.anchor_path().unwrap().to_path_buf(),
        )
    };
    let (before_next, before_total, before_gen): (i64, i64, i64) = {
        let conn = rusqlite::Connection::open(&official_anchor_file).unwrap();
        conn.query_row(
            "SELECT next_internal_id, issued_total, tombstone_generation FROM anchor_meta WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
    };

    // Open a separate synthetic snapshot-B / migration target with its own independent anchor dir
    let snapshot_b_data = TempDir::new().unwrap();
    let snapshot_b_anchor = TempDir::new().unwrap();
    let (b_sid, b_anchor_file) = {
        let mut b_store = open_custom(&snapshot_b_data, &snapshot_b_anchor);
        let mapped = b_store
            .import_synthetic_object(&SyntheticObjectMigrationInput {
                source_db: "synthetic_snapshot_a.db".into(),
                item_type: "lt_memory".into(),
                member: "synthetic-member".into(),
                workspace: "ws-b".into(),
                old_id: "100".into(),
                prefix: Prefix::Lt,
                body: "synthetic-snapshot-b-body".into(),
                event_time_ms: Some(FORMAL_ACTIVATION_BEIJING_MS + 1000),
                sort_times: SortTimeInputs::default(),
                provenance_kind: "synthetic_b_copy".into(),
                provenance_ref: "a:100".into(),
                provenance_detail: None,
                payload_kind: PayloadExclusionKind::Allowed,
            })
            .unwrap();
        b_store
            .forget_permanently(
                mapped.new_internal_id,
                &ForgetAuthorization {
                    explicit: true,
                    authorized_by: "synthetic-owner".into(),
                },
            )
            .unwrap();
        (
            b_store.store_id().unwrap().to_string(),
            b_store.anchor_path().unwrap().to_path_buf(),
        )
    };

    assert_ne!(official_sid, b_sid);
    assert_ne!(official_anchor_file, b_anchor_file);
    assert!(b_anchor_file.starts_with(snapshot_b_anchor.path()));

    // Official anchor is completely untouched and not rolled back
    let (after_next, after_total, after_gen): (i64, i64, i64) = {
        let conn = rusqlite::Connection::open(&official_anchor_file).unwrap();
        conn.query_row(
            "SELECT next_internal_id, issued_total, tombstone_generation FROM anchor_meta WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
    };
    assert_eq!((before_next, before_total, before_gen), (after_next, after_total, after_gen));
}
