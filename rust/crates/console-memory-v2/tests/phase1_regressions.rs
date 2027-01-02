use std::sync::Arc;

use console_memory_v2::{
    parse_display_id, BatchOp, Clock, ForgetAuthorization, MemoryStore, Prefix, SourceInput,
    TaskCredentialInput, UndoOutcome, WriteContext, CORE_FILE, WITNESS_FILE,
};
use tempfile::TempDir;

#[derive(Debug)]
struct FixedClock;

impl Clock for FixedClock {
    fn now_ms(&self) -> i64 {
        1_798_770_907_000
    }
}

fn open_with_custom_anchor(data: &TempDir, anchor: &TempDir) -> MemoryStore {
    MemoryStore::open_with_anchor(data.path(), anchor.path(), Arc::new(FixedClock)).unwrap()
}

#[test]
fn invalid_batch_ops_do_not_burn_ids() {
    let data = TempDir::new().unwrap();
    let anchor = TempDir::new().unwrap();
    let mut store = open_with_custom_anchor(&data, &anchor);

    let created = store
        .create_object(Prefix::St, "initial-body", &WriteContext::default())
        .unwrap();
    let id = created.objects[0].internal_id;
    let before = store.allocate(Prefix::St).unwrap();

    // Reserved prefix
    assert!(store
        .commit_batch(
            &[BatchOp::Create {
                prefix: Prefix::Vr,
                body: "bad".into(),
            }],
            &WriteContext::default(),
        )
        .is_err());

    // Nonexistent object
    assert!(store
        .commit_batch(
            &[BatchOp::Update {
                internal_id: 999_999,
                body: "bad".into(),
            }],
            &WriteContext::default(),
        )
        .is_err());

    // Unchanged body
    assert!(store
        .commit_batch(
            &[BatchOp::Update {
                internal_id: id,
                body: "initial-body".into(),
            }],
            &WriteContext::default(),
        )
        .is_err());

    // Deleted object
    store.delete_object(id).unwrap();
    assert!(store
        .commit_batch(
            &[BatchOp::Update {
                internal_id: id,
                body: "after-delete".into(),
            }],
            &WriteContext::default(),
        )
        .is_err());

    let after = store.allocate(Prefix::St).unwrap();
    assert_eq!(
        after.seq,
        before.seq + 1,
        "invalid batch ops should not burn sequence numbers"
    );
    assert_eq!(after.internal_id, before.internal_id + 1);
}

#[test]
fn business_open_guard_is_consistent_across_mutating_methods() {
    let data = TempDir::new().unwrap();
    let anchor = TempDir::new().unwrap();
    let mut store = open_with_custom_anchor(&data, &anchor);
    let created = store
        .create_object(Prefix::St, "guard-body", &WriteContext::default())
        .unwrap();
    let id = created.objects[0].internal_id;
    let ver = created.versions[0].internal_id;
    let commit_id = created.commit_internal_id;

    store.begin_business().unwrap();
    assert!(store
        .commit_batch(
            &[BatchOp::Create {
                prefix: Prefix::St,
                body: "x".into(),
            }],
            &WriteContext::default(),
        )
        .is_err());
    assert!(store.set_heat(id, 3.0).is_err());
    assert!(store.record_read(id, Some("r")).is_err());
    assert!(store.delete_object(id).is_err());
    assert!(store.promote(id, Prefix::Lt).is_err());
    assert!(store
        .restore_version(id, ver, &WriteContext::default())
        .is_err());
    assert!(store.undo_commit(commit_id).is_err());
    assert!(store
        .forget_permanently(
            id,
            &ForgetAuthorization {
                explicit: true,
                authorized_by: "owner".into(),
            },
        )
        .is_err());
    store.rollback_business().unwrap();
}

#[test]
fn promote_rejects_deleted_forgotten_and_reverse_demotion() {
    let data = TempDir::new().unwrap();
    let anchor = TempDir::new().unwrap();
    let mut store = open_with_custom_anchor(&data, &anchor);

    let a = store
        .create_object(Prefix::St, "a", &WriteContext::default())
        .unwrap();
    let a_id = a.objects[0].internal_id;
    let lt_display = store.promote(a_id, Prefix::Lt).unwrap();
    assert!(lt_display.starts_with("LT-"));
    // Reverse demotion LT -> ST rejected
    assert!(store.promote(a_id, Prefix::St).is_err());
    // Forward promotion LT -> PM allowed
    let pm_display = store.promote(a_id, Prefix::Pm).unwrap();
    assert!(pm_display.starts_with("PM-"));
    // Reverse demotion PM -> LT rejected
    assert!(store.promote(a_id, Prefix::Lt).is_err());

    // Deleted object cannot be promoted
    let b = store
        .create_object(Prefix::St, "b", &WriteContext::default())
        .unwrap();
    let b_id = b.objects[0].internal_id;
    store.delete_object(b_id).unwrap();
    assert!(store.promote(b_id, Prefix::Lt).is_err());

    // Forgotten object cannot be promoted
    let c = store
        .create_object(Prefix::St, "c", &WriteContext::default())
        .unwrap();
    let c_id = c.objects[0].internal_id;
    store
        .forget_permanently(
            c_id,
            &ForgetAuthorization {
                explicit: true,
                authorized_by: "owner".into(),
            },
        )
        .unwrap();
    assert!(store.promote(c_id, Prefix::Lt).is_err());
}

#[test]
fn forget_scrubs_audit_fields_wal_and_freelist() {
    let data = TempDir::new().unwrap();
    let anchor = TempDir::new().unwrap();
    let sentinel = "SYNTHETIC-FORGET-SENTINEL-9988776655";
    let obj_id;
    {
        let mut store = open_with_custom_anchor(&data, &anchor);
        let ctx = WriteContext {
            sources: vec![SourceInput {
                source_kind: "synthetic".into(),
                source_ref: format!("ref-{sentinel}"),
                note: Some(format!("note-{sentinel}")),
            }],
            task_credential: Some(TaskCredentialInput {
                task_id: "task-1".into(),
                actor: "tester".into(),
                credential: format!("cred-{sentinel}"),
            }),
            note: Some(format!("commit-{sentinel}")),
            event_time_ms: None,
        };
        let created = store.create_object(Prefix::Lt, sentinel, &ctx).unwrap();
        obj_id = created.objects[0].internal_id;
        store
            .update_body(obj_id, &format!("v2-{sentinel}"), &ctx)
            .unwrap();

        store
            .forget_permanently(
                obj_id,
                &ForgetAuthorization {
                    explicit: true,
                    authorized_by: "synthetic-owner".into(),
                },
            )
            .unwrap();

        // Check SQL fields
        let src_ref: String = store
            .core()
            .query_row(
                "SELECT source_ref FROM sources WHERE object_internal_id = ?1 LIMIT 1",
                [obj_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(src_ref, "[FORGOTTEN]");

        let commit_note: Option<String> = store
            .core()
            .query_row(
                "SELECT note FROM commits WHERE internal_id = ?1",
                [created.commit_internal_id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(commit_note.is_none());

        let cred: String = store
            .core()
            .query_row(
                "SELECT credential FROM task_credentials WHERE object_internal_id = ?1 LIMIT 1",
                [obj_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cred, "[FORGOTTEN]");
    }

    // Check raw bytes of core.db, core.db-wal, core.db-shm on disk
    for fname in [CORE_FILE, "core.db-wal", "core.db-shm"] {
        let p = data.path().join(fname);
        if p.exists() {
            let raw = std::fs::read(&p).unwrap();
            assert!(
                !raw.windows(sentinel.len()).any(|w| w == sentinel.as_bytes()),
                "sentinel leaked in raw bytes of {fname}"
            );
        }
    }
}

#[test]
fn forget_tombstone_survives_core_backup_replay() {
    let data = TempDir::new().unwrap();
    let anchor = TempDir::new().unwrap();
    let backup = TempDir::new().unwrap();
    let sentinel = "SYNTHETIC-REPLAY-SECRET-44332211";
    let obj_id;

    {
        let mut store = open_with_custom_anchor(&data, &anchor);
        let created = store
            .create_object(Prefix::Lt, sentinel, &WriteContext::default())
            .unwrap();
        obj_id = created.objects[0].internal_id;
    }
    // Take backup of core.db BEFORE forget
    std::fs::copy(data.path().join(CORE_FILE), backup.path().join(CORE_FILE)).unwrap();

    // Permanently forget
    {
        let mut store = open_with_custom_anchor(&data, &anchor);
        store
            .forget_permanently(
                obj_id,
                &ForgetAuthorization {
                    explicit: true,
                    authorized_by: "synthetic-owner".into(),
                },
            )
            .unwrap();
    }

    // Replay old core.db backup over data root
    std::fs::copy(backup.path().join(CORE_FILE), data.path().join(CORE_FILE)).unwrap();
    let _ = std::fs::remove_file(data.path().join("core.db-wal"));
    let _ = std::fs::remove_file(data.path().join("core.db-shm"));

    // Reopen: external anchor tombstone must re-purge the replayed core.db
    {
        let store = open_with_custom_anchor(&data, &anchor);
        assert!(store.is_forgotten(obj_id).unwrap());
        let obj = store.get_object(obj_id).unwrap().unwrap();
        assert!(obj.forgotten);
        assert!(obj.body.is_none());
        for v in store.list_versions(obj_id).unwrap() {
            assert!(v.body.is_none());
        }
    }
    let raw = std::fs::read(data.path().join(CORE_FILE)).unwrap();
    assert!(
        !raw.windows(sentinel.len()).any(|w| w == sentinel.as_bytes()),
        "replayed forgotten sentinel still present in core.db raw bytes"
    );
}

#[test]
fn core_only_backup_replay_does_not_reuse_ids() {
    let data = TempDir::new().unwrap();
    let anchor = TempDir::new().unwrap();
    let backup = TempDir::new().unwrap();

    {
        let mut store = open_with_custom_anchor(&data, &anchor);
        store.allocate(Prefix::St).unwrap();
    }
    std::fs::copy(data.path().join(CORE_FILE), backup.path().join(CORE_FILE)).unwrap();

    let prior = {
        let mut store = open_with_custom_anchor(&data, &anchor);
        store.allocate(Prefix::St).unwrap()
    };

    // Replay core.db only (hwm, witness, external anchor intact)
    std::fs::copy(backup.path().join(CORE_FILE), data.path().join(CORE_FILE)).unwrap();
    let _ = std::fs::remove_file(data.path().join("core.db-wal"));
    let _ = std::fs::remove_file(data.path().join("core.db-shm"));

    let mut store = open_with_custom_anchor(&data, &anchor);
    let next = store.allocate(Prefix::St).unwrap();
    assert_ne!(next.display_id, prior.display_id);
    assert!(next.seq > prior.seq);
    assert!(next.internal_id > prior.internal_id);
}

#[test]
fn missing_or_corrupt_anchor_and_corrupt_witness_fail_closed() {
    // 1. Missing external anchor fails closed
    let data = TempDir::new().unwrap();
    let anchor = TempDir::new().unwrap();
    let anchor_file = {
        let mut store = open_with_custom_anchor(&data, &anchor);
        store.allocate(Prefix::St).unwrap();
        store.anchor_path().unwrap().to_path_buf()
    };
    std::fs::remove_file(&anchor_file).unwrap();
    let _ = std::fs::remove_file(anchor_file.with_extension("db-wal"));
    let _ = std::fs::remove_file(anchor_file.with_extension("db-shm"));
    {
        let mut store = open_with_custom_anchor(&data, &anchor);
        assert!(store.allocate(Prefix::St).is_err());
    }

    // 2. Corrupt witness degrades to allocator_blocked (open succeeds, allocate fails)
    let data2 = TempDir::new().unwrap();
    let anchor2 = TempDir::new().unwrap();
    {
        let mut store = open_with_custom_anchor(&data2, &anchor2);
        store.allocate(Prefix::St).unwrap();
    }
    std::fs::write(data2.path().join(WITNESS_FILE), b"not-a-valid-sqlite-db").unwrap();
    {
        let mut store = open_with_custom_anchor(&data2, &anchor2);
        assert!(store.allocate(Prefix::St).is_err());
    }

    // 3. Anchor inside rollbackable data root is rejected
    let data3 = TempDir::new().unwrap();
    let inside = data3.path().join("nested-anchor");
    assert!(MemoryStore::open_with_anchor(data3.path(), &inside, Arc::new(FixedClock)).is_err());
}

#[test]
fn reopen_does_not_double_count_witness_issued_total() {
    let data = TempDir::new().unwrap();
    let anchor = TempDir::new().unwrap();
    {
        let mut store = open_with_custom_anchor(&data, &anchor);
        store.allocate(Prefix::St).unwrap();
        store.allocate(Prefix::Lt).unwrap();
    }
    // Reopen twice
    {
        let _store = open_with_custom_anchor(&data, &anchor);
    }
    {
        let _store = open_with_custom_anchor(&data, &anchor);
    }
    let witness_conn = rusqlite::Connection::open(data.path().join(WITNESS_FILE)).unwrap();
    let total: i64 = witness_conn
        .query_row("SELECT issued_total FROM hwm_meta WHERE id = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(total, 2);
}

#[test]
fn parse_display_id_validates_calendar_and_map_object_rejects_bad_prefix() {
    assert!(parse_display_id("ST-202702301035-001").is_err()); // Feb 30
    assert!(parse_display_id("ST-202713011035-001").is_err()); // Month 13
    assert!(parse_display_id("ST-202701012500-001").is_err()); // Hour 25
    assert!(parse_display_id("ST-202701011035-001").is_ok());

    let data = TempDir::new().unwrap();
    let anchor = TempDir::new().unwrap();
    let mut store = open_with_custom_anchor(&data, &anchor);
    let created = store
        .create_object(Prefix::St, "prefix-check", &WriteContext::default())
        .unwrap();
    let id = created.objects[0].internal_id;
    store
        .core()
        .execute(
            "UPDATE content_objects SET prefix = 'INVALID' WHERE internal_id = ?1",
            [id],
        )
        .unwrap();
    assert!(store.get_object(id).is_err());
}

#[test]
fn repeated_undo_returns_already_undone() {
    let data = TempDir::new().unwrap();
    let anchor = TempDir::new().unwrap();
    let mut store = open_with_custom_anchor(&data, &anchor);
    let created = store
        .create_object(Prefix::St, "u0", &WriteContext::default())
        .unwrap();
    let id = created.objects[0].internal_id;
    let upd = store
        .update_body(id, "u1", &WriteContext::default())
        .unwrap();
    assert!(matches!(
        store.undo_commit(upd.commit_internal_id).unwrap(),
        UndoOutcome::Undone { .. }
    ));
    assert!(matches!(
        store.undo_commit(upd.commit_internal_id).unwrap(),
        UndoOutcome::AlreadyUndone { .. }
    ));
}
