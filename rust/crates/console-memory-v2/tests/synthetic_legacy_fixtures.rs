// SPDX-License-Identifier: GPL-3.0-only
// Migration tests using only bundled, explicitly synthetic SQL fixtures.
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use console_memory_v2::lane4_legacy_migration::{
    list_dispositions, migrate_legacy_sqlite, reconcile_legacy_migration, rollback_batch,
    Disposition, DispositionRecord, MigrationPolicy, MigrationRunOutcome,
};
use console_memory_v2::{
    CaptureMode, MemoryError, MemoryStore, SystemClock, UtteranceOrigin, CORE_FILE,
    FORMAL_ACTIVATION_BEIJING_MS,
};
use rusqlite::{types::ValueRef, Connection};
use tempfile::TempDir;

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!("fixtures/legacy_migration/", $name))
    };
}
const FULL: &str = fixture!("tracked_combined.sql");
const MAIN: &str = fixture!("tracked_main.sql");
const TX: &str = fixture!("tracked_transcripts.sql");
const MINIMAL: &str = fixture!("minimal_items.sql");
const EXTENDED: &str = fixture!("extended_times.sql");
const HANDOVER: &str = fixture!("handover.sql");
const CORRUPT: &str = fixture!("corrupt_type.sql");
const EMPTY: &str = fixture!("empty.sql");
const LABEL: &str = "synthetic-fixture.db";
const NOW: i64 = 1_798_790_000_000;
const T: i64 = 1_790_000_000_000;

struct Harness {
    store: Option<MemoryStore>,
    dir: TempDir,
    source: PathBuf,
    policy: MigrationPolicy,
}

impl Harness {
    fn new(sql: &str) -> Self {
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
        std::fs::create_dir_all(&root).unwrap();
        let dir = tempfile::Builder::new()
            .prefix("synthetic-legacy-")
            .tempdir_in(root)
            .unwrap();
        let source = dir.path().join(LABEL);
        Self::load(&source, sql);
        let store = Self::open(&dir);
        Self {
            store: Some(store),
            dir,
            source,
            policy: MigrationPolicy {
                source_db_label: LABEL.into(),
                batch_size: 100,
                rewrite_body_refs: true,
                migration_now_ms: NOW,
                ..Default::default()
            },
        }
    }

    fn load(path: &std::path::Path, sql: &str) {
        let c = Connection::open(path).unwrap();
        c.execute_batch(sql).unwrap();
        assert_eq!(
            scalar(&c, "SELECT count(*) FROM pragma_foreign_key_check"),
            0
        );
    }

    fn open(dir: &TempDir) -> MemoryStore {
        MemoryStore::open_with_anchor(
            dir.path().join("v2-data"),
            dir.path().join("v2-anchor"),
            Arc::new(SystemClock),
        )
        .unwrap()
    }

    fn store(&mut self) -> &mut MemoryStore {
        self.store.as_mut().unwrap()
    }

    fn restart(&mut self) {
        drop(self.store.take());
        self.store = Some(Self::open(&self.dir));
    }

    fn run(&mut self) -> MigrationRunOutcome {
        migrate_legacy_sqlite(self.store.as_mut().unwrap(), &self.source, &self.policy).unwrap()
    }

    fn edit(&self, sql: &str) {
        Connection::open(&self.source)
            .unwrap()
            .execute_batch(sql)
            .unwrap();
    }

    fn find(&mut self, table: &str, id: &str) -> DispositionRecord {
        let label = self.policy.source_db_label.clone();
        list_dispositions(self.store(), &label)
            .unwrap()
            .into_iter()
            .find(|d| d.source_table == table && d.old_id == id)
            .unwrap_or_else(|| panic!("missing disposition {table}:{id}"))
    }

    fn body(&mut self, table: &str, id: &str) -> String {
        let d = self.find(table, id);
        let (core, iid) = (self.store().core(), d.new_internal_id.unwrap());
        core.query_row(
            "SELECT body FROM content_objects WHERE internal_id=?1",
            [iid],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn count(&mut self, sql: &str) -> i64 {
        scalar(self.store().core(), sql)
    }

    fn mappings(&mut self) -> Vec<(String, String, String)> {
        let mut s = self
            .store()
            .core()
            .prepare(
                "SELECT source_db, item_type || ':' || old_id, new_display_id
                 FROM offline_id_map ORDER BY source_db, item_type, old_id",
            )
            .unwrap();
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

fn scalar(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn columns(c: &Connection, table: &str) -> Vec<String> {
    let mut s = c
        .prepare("SELECT name, type, \"notnull\", coalesce(dflt_value,''), pk FROM pragma_table_info(?1)")
        .unwrap();
    s.query_map([table], |r| {
        Ok(format!(
            "{}|{}|{}|{}|{}",
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?
        ))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

fn extract_table(source: &str, name: &str) -> String {
    let a = source
        .find(&format!("CREATE TABLE IF NOT EXISTS {name} ("))
        .or_else(|| source.find(&format!("CREATE TABLE {name} (")))
        .unwrap_or_else(|| panic!("tracked source lacks {name}"));
    let tail = &source[a..];
    let bytes = tail.as_bytes();
    let mut i = tail.find('(').unwrap();
    let mut depth = 0;
    while i < bytes.len() {
        if bytes[i] == b'-' && bytes.get(i + 1) == Some(&b'-') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        match bytes[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return format!("{};", &tail[..=i]);
                }
            }
            _ => {}
        }
        i += 1;
    }
    panic!("unterminated table {name}")
}

#[test]
fn fixture_schema_matches_tracked_legacy_source() {
    let fixture = Connection::open_in_memory().unwrap();
    fixture.execute_batch(FULL).unwrap();
    let tracked = Connection::open_in_memory().unwrap();
    let sources: [(&str, &[&str]); 4] = [
        (
            include_str!("../../console-memory/src/db.rs"),
            &[
                "items",
                "links",
                "audit",
                "event_anchors",
                "event_links",
                "episodic_items",
                "item_history",
            ],
        ),
        (
            include_str!("../../console-memory/src/buckets.rs"),
            &["memos", "memos_history"],
        ),
        (
            include_str!("../../console-memory/src/resident.rs"),
            &["entries"],
        ),
        (
            include_str!("../../console-memory/src/transcript.rs"),
            &[
                "transcript_sessions",
                "transcript_messages",
                "transcript_refs",
            ],
        ),
    ];
    let mut expected = BTreeSet::new();
    for (source, names) in sources {
        for name in names {
            tracked.execute_batch(&extract_table(source, name)).unwrap();
            assert_eq!(columns(&fixture, name), columns(&tracked, name), "{name}");
            expected.insert(name.to_string());
        }
    }
    let mut s = fixture
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")
        .unwrap();
    let actual: BTreeSet<String> = s
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(actual, expected);
    assert!(!columns(&fixture, "items")
        .iter()
        .any(|c| c.starts_with("created_at|")));
}

#[test]
fn tracked_fixture_migrates_all_tables_without_changing_source() {
    let mut h = Harness::new(FULL);
    let before = std::fs::read(&h.source).unwrap();
    let out = h.run();
    assert_eq!(out.migrated_objects, 19);
    assert_eq!(out.migrated_transcripts, 4);
    assert_eq!(out.migrated_versions, 3);
    assert_eq!((out.resolved_links, out.dangling_links), (9, 3));
    assert_eq!(out.archived_count, 4);

    for (table, id, prefix) in [
        ("items", "1", "LT-"),
        ("items", "8", "HO-"),
        ("items", "9", "PM-"),
        ("items", "10", "ST-"),
        ("memos", "1", "ST-"),
        ("entries", "synthetic-pm", "PM-"),
        ("event_anchors", "evt_a_root", "EV-"),
        ("episodic_items", "1", "EP-"),
        ("transcript_messages", "101", "TX-"),
    ] {
        let d = h.find(table, id);
        assert!(
            d.new_display_id.as_deref().unwrap().starts_with(prefix),
            "{d:?}"
        );
    }
    for (table, id) in [
        ("items", "4"),
        ("items", "5"),
        ("memos", "2"),
        ("transcript_messages", "104"),
    ] {
        assert_eq!(h.find(table, id).disposition, Disposition::Archived);
    }
    for id in ["4", "5"] {
        let iid = h.find("items", id).new_internal_id.unwrap();
        let deleted: i64 = h
            .store()
            .core()
            .query_row(
                "SELECT deleted FROM content_objects WHERE internal_id=?1",
                [iid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(deleted, if id == "4" { 0 } else { 1 });
        let arch:i64=h.store().core().query_row("SELECT EXISTS(SELECT 1 FROM lane1_object_archive_state WHERE object_internal_id=?1 AND archived=1)",[iid],|r|r.get(0)).unwrap();
        assert_eq!(arch, if id == "4" { 1 } else { 0 });
    }
    assert_eq!(
        h.body("items", "6"),
        "# Synthetic summary\nSummary fallback"
    );
    assert_eq!(h.body("items", "7"), "Synthetic title only");
    assert_eq!(
        h.body("items", "11"),
        "# 合成中文 🌱\n引号 'quoted'; -- not SQL\r\n第二行"
    );
    let d = h.find("items", "6");
    assert_eq!(
        (d.member.as_str(), d.workspace.as_str()),
        ("synthetic-member", "synthetic-workspace")
    );
    let d = h.find("items", "13");
    assert_eq!(
        (d.member.as_str(), d.workspace.as_str()),
        ("synthetic-member-b", "synthetic-ws-b")
    );
    assert_eq!(
        h.find("event_anchors", "evt_b_child").target_status,
        "active"
    );

    let report =
        reconcile_legacy_migration(h.store.as_ref().unwrap(), &h.source.clone(), LABEL).unwrap();
    assert!(report.all_accounted_for, "{:?}", report);
    assert_eq!(
        (report.total_source_rows, report.total_accounted_rows),
        (23, 23)
    );
    assert_eq!(report.offline_id_map_count, 23);
    assert_eq!(std::fs::read(&h.source).unwrap(), before);
}

#[test]
fn tracked_time_fallbacks_ignore_unreliable_audits_and_normalize_seconds() {
    let mut h = Harness::new(FULL);
    h.run();
    for (id, tier, time, source, quality) in [
        (
            "1",
            "earliest_create_audit",
            T + 1000,
            "audit.create.min_ts",
            "exact",
        ),
        (
            "2",
            "earliest_traceable_version",
            T + 3000,
            "item_history.min_archived_at",
            "approximate",
        ),
        (
            "3",
            "reliable_index_time",
            T + 4000,
            "items.indexed_at",
            "approximate",
        ),
        (
            "8",
            "reliable_index_time",
            T + 4000,
            "items.indexed_at",
            "approximate",
        ),
        (
            "9",
            "sort_modified",
            T + 5000,
            "items.file_mtime",
            "approximate",
        ),
        ("7", "migration_time", NOW, "migration_clock", "approximate"),
        (
            "12",
            "migration_time",
            NOW,
            "migration_clock",
            "approximate",
        ),
    ] {
        let d = h.find("items", id);
        assert_eq!(d.sort_time_tier, tier, "item {id}");
        assert_eq!(d.sort_time_ms, Some(time), "item {id}");
        assert_eq!(d.sort_time_source.as_deref(), Some(source), "item {id}");
        assert_eq!(d.sort_time_quality, quality, "item {id}");
    }
    let d = h.find("items", "10");
    assert_eq!(d.sort_time_tier, "sort_modified");
    assert_eq!(d.sort_time_source.as_deref(), Some("items.mtime"));

    let mut e = Harness::new(EXTENDED);
    e.run();
    assert_eq!(e.find("items", "1").sort_time_tier, "original_created");
    assert_eq!(e.find("items", "1").sort_time_ms, Some(T + 1000));
    assert_eq!(e.find("items", "2").sort_time_ms, Some(T + 5000));
    assert_eq!(
        e.find("items", "2").sort_time_source.as_deref(),
        Some("items.updated_at")
    );
    assert_eq!(e.find("items", "3").sort_time_tier, "migration_time");
}

#[test]
fn transcripts_preserve_exact_text_and_activation_boundary() {
    let mut h = Harness::new(TX);
    // Explicit synthetic evidence, never infer origin from the words in a body.
    for (id, origin) in [
        ("101", UtteranceOrigin::ActualSpeech),
        ("102", UtteranceOrigin::ActualSpeech),
        ("103", UtteranceOrigin::MachineInjection),
        ("104", UtteranceOrigin::ActualSpeech),
    ] {
        let c = Connection::open(&h.source).unwrap();
        let (uid, hash): (String, String) = c
            .query_row(
                "SELECT msg_uid,body_sha256 FROM transcript_messages WHERE CAST(id AS TEXT)=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        h.policy.verified_tx_origins.insert(
            (h.policy.source_db_label.clone(), id.into()),
            console_memory_v2::lane4_legacy_migration::VerifiedLegacyTxOrigin {
                source_uid: uid,
                body_sha256: hash,
                origin,
                evidence_ref: format!("synthetic-proof:{id}"),
                host_source_version: None,
                source_offset: None,
                raw_only: false,
            },
        );
    }
    let out = h.run();
    assert_eq!((out.migrated_objects, out.migrated_transcripts), (0, 4));
    for (id, mode, origin) in [
        ("101", CaptureMode::Raw, UtteranceOrigin::ActualSpeech),
        ("102", CaptureMode::Active, UtteranceOrigin::ActualSpeech),
        (
            "103",
            CaptureMode::Active,
            UtteranceOrigin::MachineInjection,
        ),
        ("104", CaptureMode::Raw, UtteranceOrigin::ActualSpeech),
    ] {
        let source: String = Connection::open(&h.source)
            .unwrap()
            .query_row(
                "SELECT body FROM transcript_messages WHERE id=?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        let iid = h.find("transcript_messages", id).new_internal_id.unwrap();
        let tx = h.store().get_transcript(iid).unwrap().unwrap();
        assert_eq!(
            tx.body.as_deref().map(str::as_bytes),
            Some(source.as_bytes())
        );
        assert_eq!(tx.capture_mode, mode);
        assert_eq!(tx.origin, Some(origin));
    }
    assert_eq!(
        h.find("transcript_messages", "102").sort_time_ms,
        Some(FORMAL_ACTIVATION_BEIJING_MS)
    );

    let mut boundary = Harness::new(TX);
    boundary.edit("DELETE FROM transcript_messages WHERE id IN (103,104);");
    boundary.policy.freeze_cutoff_ms = Some(FORMAL_ACTIVATION_BEIJING_MS);
    boundary.policy.corrections.insert(
        ("transcript_messages".into(), "101".into()),
        (
            "must not replace transcript".into(),
            "synthetic correction attempt".into(),
        ),
    );
    assert_eq!(boundary.run().migrated_transcripts, 2);
    let iid = boundary
        .find("transcript_messages", "101")
        .new_internal_id
        .unwrap();
    assert!(boundary
        .store()
        .get_transcript(iid)
        .unwrap()
        .unwrap()
        .body
        .unwrap()
        .starts_with("  \n合成原话"));
}

#[test]
fn split_main_and_transcript_databases_coexist_and_report_cross_file_links() {
    let mut h = Harness::new(MAIN);
    h.policy.source_db_label = "synthetic-main.db".into();
    let main = h.run();
    assert_eq!(main.migrated_objects, 19);
    assert_eq!(main.migrated_transcripts, 0);
    // Three transcript links cannot be resolved within the separate main database.
    assert_eq!((main.resolved_links, main.dangling_links), (6, 6));

    let tx_path = h.dir.path().join("synthetic-transcripts.db");
    Harness::load(&tx_path, TX);
    h.policy.source_db_label = "synthetic-transcripts.db".into();
    let tx = migrate_legacy_sqlite(h.store.as_mut().unwrap(), &tx_path, &h.policy).unwrap();
    assert_eq!(tx.migrated_transcripts, 4);
    assert!(
        reconcile_legacy_migration(
            h.store.as_ref().unwrap(),
            &h.source.clone(),
            "synthetic-main.db"
        )
        .unwrap()
        .all_accounted_for
    );
    assert!(
        reconcile_legacy_migration(
            h.store.as_ref().unwrap(),
            &tx_path,
            "synthetic-transcripts.db"
        )
        .unwrap()
        .all_accounted_for
    );

    let mut shared = Harness::new(MINIMAL);
    shared.run();
    let first = shared.mappings();
    shared.policy.source_db_label = "synthetic-second-source.db".into();
    shared.run();
    let both = shared.mappings();
    assert_eq!(both.len(), 2);
    assert!(both.contains(&first[0]));
    assert_ne!(both[0].2, both[1].2);
}

#[test]
fn correction_merge_references_and_history_are_recorded() {
    let mut h = Harness::new(FULL);
    h.policy
        .merge_targets
        .insert(("items".into(), "2".into()), ("items".into(), "13".into()));
    h.policy.corrections.insert(
        ("items".into(), "3".into()),
        (
            "Corrected synthetic content".into(),
            "synthetic correction reason".into(),
        ),
    );
    let out = h.run();
    assert_eq!((out.merged_count, out.migrated_objects), (1, 18));
    let merged = h.find("items", "2");
    let canonical = h.find("items", "13");
    assert_eq!(merged.disposition, Disposition::Merged);
    assert_eq!(merged.new_display_id, canonical.new_display_id);
    let canonical_id = canonical.new_display_id.unwrap();
    let tx_id = h.find("transcript_messages", "101").new_display_id.unwrap();
    assert_eq!(
        h.body("items", "1"),
        format!("# Synthetic garden rule\nSee item {canonical_id}, [{canonical_id}], {canonical_id}, {tx_id}; unknown mem:999.")
    );
    let corrected = h.find("items", "3");
    assert_eq!(corrected.disposition, Disposition::Corrected);
    assert_eq!(
        corrected.evidence_note,
        "corrected: synthetic correction reason"
    );
    assert_eq!(h.body("items", "3"), "Corrected synthetic content");
    let mut s = h.store().core().prepare(
        "SELECT body FROM lane4_migration_versions WHERE source_table='item_history' AND active=1 ORDER BY legacy_version"
    ).unwrap();
    let history: Vec<String> = s
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        history,
        vec!["Synthetic history one", "Synthetic history two"]
    );
    drop(s);

    let mut disabled = Harness::new(FULL);
    disabled.policy.rewrite_body_refs = false;
    assert_eq!(disabled.run().rewritten_body_refs, 0);
    assert!(disabled
        .body("items", "1")
        .contains("See item #2, [#2], mem:13, tx:101"));
}

#[test]
fn optional_tables_empty_database_and_handover_source() {
    let mut empty = Harness::new(EMPTY);
    let out = empty.run();
    assert!(out.batches.is_empty());
    let report =
        reconcile_legacy_migration(empty.store.as_ref().unwrap(), &empty.source.clone(), LABEL)
            .unwrap();
    assert!(report.all_accounted_for);
    assert_eq!(report.total_source_rows, 0);

    let mut minimal = Harness::new(MINIMAL);
    let out = minimal.run();
    assert_eq!(
        (
            out.migrated_objects,
            out.migrated_versions,
            out.resolved_links
        ),
        (1, 0, 0)
    );
    assert_eq!(minimal.body("items", "1"), "Minimal synthetic item");
    assert_eq!(minimal.find("items", "1").sort_time_ms, Some(T));

    let mut handover = Harness::new(HANDOVER);
    handover.policy.source_db_label = "synthetic-handover.db".into();
    handover.policy.legacy_handover_source = true;
    handover.run();
    assert!(handover
        .find("items", "1000001")
        .new_display_id
        .unwrap()
        .starts_with("HO-"));
}

#[test]
fn replay_after_restart_preserves_ids_and_content() {
    for sql in [MINIMAL, EXTENDED, FULL] {
        let mut h = Harness::new(sql);
        h.policy.batch_size = 100;
        h.run();
        let before = h.mappings();
        let objects = h.count("SELECT count(*) FROM content_objects");
        let source = std::fs::read(&h.source).unwrap();
        h.restart();
        h.run();
        assert_eq!(h.mappings(), before);
        assert_eq!(h.count("SELECT count(*) FROM content_objects"), objects);
        let report =
            reconcile_legacy_migration(h.store.as_ref().unwrap(), &h.source.clone(), LABEL)
                .unwrap();
        assert!(report.all_accounted_for);
        assert_eq!(std::fs::read(&h.source).unwrap(), source);
    }
}

#[test]
fn changed_source_content_conflicts_without_overwriting_migrated_content() {
    let mut h = Harness::new(MINIMAL);
    h.run();
    let before = h.mappings();
    h.edit("UPDATE items SET body='Changed synthetic content' WHERE id=1;");
    let err = migrate_legacy_sqlite(h.store.as_mut().unwrap(), &h.source, &h.policy).unwrap_err();
    assert!(matches!(err, MemoryError::Conflict(_)), "{err:?}");
    assert_eq!(h.mappings(), before);
    assert_eq!(h.body("items", "1"), "Minimal synthetic item");

    let mut t = Harness::new(TX);
    t.run();
    let iid = t
        .find("transcript_messages", "101")
        .new_internal_id
        .unwrap();
    let original = t.store().get_transcript(iid).unwrap().unwrap().body;
    t.edit("UPDATE transcript_messages SET body='Changed synthetic transcript' WHERE id=101;");
    let err = migrate_legacy_sqlite(t.store.as_mut().unwrap(), &t.source, &t.policy).unwrap_err();
    assert!(matches!(err, MemoryError::Conflict(_)), "{err:?}");
    assert_eq!(
        t.store().get_transcript(iid).unwrap().unwrap().body,
        original
    );
}

#[test]
fn invalid_inputs_fail_without_creating_migrated_records() {
    let mut h = Harness::new(MINIMAL);
    h.policy.batch_size = 0;
    assert!(matches!(
        migrate_legacy_sqlite(h.store.as_mut().unwrap(), &h.source, &h.policy),
        Err(MemoryError::InvalidArgument(_))
    ));
    h.policy.batch_size = 10;
    let missing = h.dir.path().join("synthetic-missing.db");
    assert!(migrate_legacy_sqlite(h.store.as_mut().unwrap(), &missing, &h.policy).is_err());
    assert!(!missing.exists());

    let bad = h.dir.path().join("synthetic-corrupt.db");
    Harness::load(&bad, CORRUPT);
    let before = std::fs::read(&bad).unwrap();
    assert!(migrate_legacy_sqlite(h.store.as_mut().unwrap(), &bad, &h.policy).is_err());
    assert_eq!(std::fs::read(&bad).unwrap(), before);
    assert_eq!(h.count("SELECT count(*) FROM content_objects"), 0);
    assert_eq!(h.count("SELECT count(*) FROM offline_id_map"), 0);
}

#[test]
fn interrupted_fixture_migration_resumes_with_stable_ids() {
    let mut h = Harness::new(EXTENDED);
    h.policy.batch_size = 1;
    console_memory_v2::lane4_legacy_migration::init_lane4_migration_tables(h.store()).unwrap();
    h.store()
        .core()
        .execute_batch(
            "CREATE TRIGGER synthetic_fixture_fault BEFORE INSERT ON lane4_migration_dispositions
         WHEN NEW.source_table='items' AND NEW.old_id='2'
         BEGIN SELECT RAISE(ABORT, 'synthetic fixture interruption'); END;",
        )
        .unwrap();
    assert!(migrate_legacy_sqlite(h.store.as_mut().unwrap(), &h.source, &h.policy).is_err());
    let partial = h.mappings();
    assert_eq!(partial.len(), 2);
    let report =
        reconcile_legacy_migration(h.store.as_ref().unwrap(), &h.source.clone(), LABEL).unwrap();
    assert!(!report.all_accounted_for);
    assert_eq!(report.missing_records.len(), 2);

    h.store()
        .core()
        .execute_batch("DROP TRIGGER synthetic_fixture_fault;")
        .unwrap();
    h.restart();
    h.run();
    let finished = h.mappings();
    assert_eq!(finished.len(), 3);
    for mapping in partial {
        assert!(finished.contains(&mapping));
    }
    assert_eq!(h.count("SELECT count(*) FROM content_objects"), 3);
    assert!(
        reconcile_legacy_migration(h.store.as_ref().unwrap(), &h.source.clone(), LABEL)
            .unwrap()
            .all_accounted_for
    );
    assert!(h.dir.path().join("v2-data").join(CORE_FILE).exists());
}

#[test]
fn reconciliation_detects_added_synthetic_source_rows() {
    let mut h = Harness::new(MINIMAL);
    h.run();
    h.edit("INSERT INTO items(id,rel,title,category,indexed_at) VALUES (2,'synthetic/new','New synthetic item','rule',1790000000000);");
    let report =
        reconcile_legacy_migration(h.store.as_ref().unwrap(), &h.source.clone(), LABEL).unwrap();
    assert!(!report.all_accounted_for);
    assert_eq!(
        report.missing_records,
        vec![("items".to_string(), "2".to_string())]
    );
}

#[test]
fn transcript_freeze_cutoff_rejects_later_fixture_rows() {
    let mut h = Harness::new(TX);
    h.policy.freeze_cutoff_ms = Some(FORMAL_ACTIVATION_BEIJING_MS);
    let err = migrate_legacy_sqlite(h.store.as_mut().unwrap(), &h.source, &h.policy).unwrap_err();
    assert!(matches!(err, MemoryError::InvalidArgument(_)), "{err:?}");
    let ids: BTreeMap<String, DispositionRecord> = list_dispositions(h.store(), LABEL)
        .unwrap()
        .into_iter()
        .map(|d| (d.old_id.clone(), d))
        .collect();
    assert_eq!(ids.keys().cloned().collect::<Vec<_>>(), vec!["101", "102"]);

    let before = h.mappings();
    h.policy.freeze_cutoff_ms = None;
    h.restart();
    // The cutoff is part of the transcript fingerprint; changing it is an explicit conflict.
    let err = migrate_legacy_sqlite(h.store.as_mut().unwrap(), &h.source, &h.policy).unwrap_err();
    assert!(matches!(err, MemoryError::Conflict(_)), "{err:?}");
    assert_eq!(h.mappings(), before);
    assert_eq!(
        h.find("transcript_messages", "101").new_display_id,
        ids["101"].new_display_id
    );

    h.policy.freeze_cutoff_ms = Some(FORMAL_ACTIVATION_BEIJING_MS);
    h.edit("DELETE FROM transcript_messages WHERE id IN (103,104);");
    h.run();
    assert_eq!(h.mappings(), before);
    assert!(
        reconcile_legacy_migration(h.store.as_ref().unwrap(), &h.source.clone(), LABEL)
            .unwrap()
            .all_accounted_for
    );
}

#[test]
fn rollback_of_extended_fixture_can_be_repeated_only_as_new_batch() {
    let mut h = Harness::new(EXTENDED);
    let first = h.run();
    let old: BTreeSet<String> = h.mappings().into_iter().map(|m| m.2).collect();
    let batch = first.batches[0].batch_id;
    let rb = rollback_batch(h.store(), batch, "synthetic fixture rollback", NOW + 1).unwrap();
    assert_eq!(rb.removed_content_objects, 3);
    assert!(matches!(
        rollback_batch(h.store(), batch, "duplicate synthetic rollback", NOW + 2),
        Err(MemoryError::Conflict(_))
    ));
    h.restart();
    h.run();
    let new: BTreeSet<String> = h.mappings().into_iter().map(|m| m.2).collect();
    assert_eq!(new.len(), 3);
    assert!(old.is_disjoint(&new));
}

#[test]
fn all_bundled_fixtures_are_self_contained_and_reference_only_synthetic_tables() {
    for sql in [FULL, MAIN, TX, MINIMAL, EXTENDED, HANDOVER, CORRUPT, EMPTY] {
        assert!(sql.contains("Synthetic data only."));
        assert!(!sql.to_uppercase().contains("ATTACH DATABASE"));
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(sql).unwrap();
        let mut stmt = c.prepare("PRAGMA integrity_check").unwrap();
        let ok = stmt
            .query_row([], |r| Ok(matches!(r.get_ref(0)?, ValueRef::Text(b"ok"))))
            .unwrap();
        assert!(ok);
        assert_eq!(
            scalar(&c, "SELECT count(*) FROM pragma_foreign_key_check"),
            0
        );
    }
}

fn run_split(h: &mut Harness, reverse: bool, collision: bool) {
    let tx_path = h.dir.path().join("tx-one.db");
    Harness::load(&tx_path, TX);
    // Explicit synthetic edge stored with TX source (the stock split fixture stores
    // transcript_refs in MAIN). Exercises routing of *both* endpoints.
    Connection::open(&tx_path).unwrap().execute_batch(
      "CREATE TABLE transcript_refs(item_id INTEGER NOT NULL,tx_id INTEGER NOT NULL,stance TEXT NOT NULL,created_at INTEGER,PRIMARY KEY(item_id,tx_id));
       INSERT INTO transcript_refs VALUES(1,101,'fact',1790000000000);").unwrap();
    let tx_two = h.dir.path().join("tx-two.db");
    if collision {
        Harness::load(&tx_two, TX);
    }
    let mut main = h.policy.clone();
    main.source_db_label = "main".into();
    main.cross_db_table_sources.insert(
        "transcript_messages".into(),
        if collision {
            vec!["tx1".into(), "tx2".into()]
        } else {
            vec!["tx1".into()]
        },
    );
    let mut tx = h.policy.clone();
    tx.source_db_label = "tx1".into();
    tx.cross_db_table_sources
        .insert("items".into(), vec!["main".into()]);
    if reverse {
        migrate_legacy_sqlite(h.store.as_mut().unwrap(), &tx_path, &tx).unwrap();
        migrate_legacy_sqlite(h.store.as_mut().unwrap(), &h.source, &main).unwrap();
    } else {
        migrate_legacy_sqlite(h.store.as_mut().unwrap(), &h.source, &main).unwrap();
        assert!(
            h.count(
                "SELECT COUNT(*) FROM lane4_migration_links WHERE status='pending_external_source'"
            ) > 0
        );
        h.restart();
        migrate_legacy_sqlite(h.store.as_mut().unwrap(), &tx_path, &tx).unwrap();
    }
    if collision {
        assert!(h.count("SELECT COUNT(*) FROM lane4_migration_links WHERE source_db='main' AND dst_kind='transcript' AND dst_old_id='101' AND status='pending_external_source'")>0);
        assert_eq!(h.count("SELECT COUNT(*) FROM lane4_migration_links WHERE source_db='main' AND dst_kind='transcript' AND dst_old_id='101' AND status='resolved'"),0);
        tx.source_db_label = "tx2".into();
        migrate_legacy_sqlite(h.store.as_mut().unwrap(), &tx_two, &tx).unwrap();
        assert!(h.count("SELECT COUNT(*) FROM lane4_migration_links WHERE source_db='main' AND dst_kind='transcript' AND dst_old_id='101' AND status='ambiguous_conflict' AND dst_new_display_id IS NULL")>0);
    } else {
        assert_eq!(
            h.count(
                "SELECT COUNT(*) FROM lane4_migration_links WHERE status='pending_external_source'"
            ),
            0
        );
        assert!(h.count("SELECT COUNT(*) FROM lane4_migration_links WHERE source_db='main' AND dst_source_db='tx1' AND dst_kind='transcript' AND dst_old_id='101' AND status='resolved'")>0);
        assert!(h.count("SELECT COUNT(*) FROM lane4_migration_links WHERE source_db='tx1' AND src_source_db='main' AND src_kind='item' AND src_old_id='1' AND status='resolved'")>0);
        assert!(h.count("SELECT COUNT(*) FROM lane4_migration_links WHERE source_db='main' AND dst_old_id='999' AND dst_kind='transcript' AND status='missing_source'")>0);
    }
}

#[test]
fn persisted_cross_db_routes_both_orders_and_collisions() {
    for reverse in [false, true] {
        let mut h = Harness::new(MAIN);
        run_split(&mut h, reverse, false);
    }
    let mut h = Harness::new(MAIN);
    run_split(&mut h, false, true);
}
#[test]
fn completed_replay_preserves_all_active_ledger_and_receipts() {
    let mut h = Harness::new(FULL);
    h.run();
    let tables = [
        "lane4_migration_batches",
        "lane4_migration_dispositions",
        "lane4_migration_versions",
        "lane4_migration_links",
        "lane4_migration_audit",
        "migration_jobs",
        "import_records",
    ];
    let before: Vec<_> = tables
        .iter()
        .map(|t| h.count(&format!("SELECT count(*) FROM {t}")))
        .collect();
    h.restart();
    h.run();
    let after: Vec<_> = tables
        .iter()
        .map(|t| h.count(&format!("SELECT count(*) FROM {t}")))
        .collect();
    assert_eq!(before, after);
    h.store()
        .core()
        .execute(
            "UPDATE lane4_migration_batches SET receipt_sha1='tampered' WHERE status='committed'",
            [],
        )
        .unwrap();
    assert!(matches!(
        migrate_legacy_sqlite(h.store.as_mut().unwrap(), &h.source, &h.policy),
        Err(MemoryError::Conflict(_))
    ));
}
#[test]
fn pass4_fault_retry_does_not_duplicate_rows_or_job() {
    let mut h = Harness::new(FULL);
    console_memory_v2::lane4_legacy_migration::init_lane4_migration_tables(h.store()).unwrap();
    h.store().core().execute_batch("CREATE TRIGGER fail_l4_link BEFORE INSERT ON lane4_migration_links WHEN NEW.src_old_id='1' BEGIN SELECT RAISE(ABORT,'synthetic link fault'); END;").unwrap();
    assert!(migrate_legacy_sqlite(h.store.as_mut().unwrap(), &h.source, &h.policy).is_err());
    assert_eq!(
        h.count("SELECT count(*) FROM lane4_source_state WHERE status='running'"),
        1
    );
    let before = h.mappings();
    h.store()
        .core()
        .execute_batch("DROP TRIGGER fail_l4_link")
        .unwrap();
    h.restart();
    h.run();
    assert_eq!(before, h.mappings());
    assert_eq!(h.count("SELECT count(*) FROM migration_jobs"), 1);
    assert_eq!(h.count("SELECT count(*) FROM import_records"), 1);
    assert_eq!(h.count("SELECT count(*) FROM (SELECT 1 FROM lane4_migration_links WHERE active=1 GROUP BY source_db,source_table,src_kind,src_old_id,dst_kind,dst_old_id,rel_kind HAVING count(*)>1)"),0);
    assert_eq!(h.count("SELECT count(*) FROM (SELECT 1 FROM lane4_migration_versions WHERE active=1 GROUP BY source_db,source_table,old_parent_id,legacy_version HAVING count(*)>1)"),0);
}

#[test]
fn deep_reconciliation_detects_real_body_edges_versions_and_receipts() {
    use console_memory_v2::lane4_legacy_migration::reconcile_legacy_migration_deep;
    for tamper in [
        "body",
        "version",
        "edge",
        "receipt",
        "scope",
        "formal",
        "event",
        "ref",
        "current_version",
    ] {
        let mut h = Harness::new(FULL);
        h.run();
        let r = reconcile_legacy_migration_deep(
            h.store.as_ref().unwrap(),
            &h.source,
            LABEL,
            &BTreeSet::new(),
        )
        .unwrap();
        assert!(r.mismatch_details.is_empty(), "{:?}", r.mismatch_details);
        assert!(r.source_matches_seal && r.receipts_verified);
        assert!(!r.missing.is_empty());
        let gaps: BTreeSet<_> = r.missing.into_iter().collect();
        let r = reconcile_legacy_migration_deep(h.store.as_ref().unwrap(), &h.source, LABEL, &gaps)
            .unwrap();
        assert!(r.verified_with_known_gaps);
        match tamper {
            "body" => {
                let iid = h
                    .find("transcript_messages", "101")
                    .new_internal_id
                    .unwrap();
                h.store()
                    .transcript()
                    .execute(
                        "UPDATE transcript_entries SET body='tamper' WHERE internal_id=?1",
                        [iid],
                    )
                    .unwrap();
            }
            "version" => {
                h.store()
                    .core()
                    .execute(
                        "UPDATE lane4_migration_versions SET body='tamper' WHERE active=1",
                        [],
                    )
                    .unwrap();
            }
            "edge" => {
                h.store().core().execute("DELETE FROM lane4_migration_links WHERE id=(SELECT min(id) FROM lane4_migration_links WHERE status='resolved')",[]).unwrap();
            }
            "scope" => {
                let iid = h.find("items", "1").new_internal_id.unwrap();
                h.store().core().execute("UPDATE memory_layer_scope SET member='tampered' WHERE object_internal_id=?1",[iid]).unwrap();
            }
            "formal" => {
                let iid = h
                    .find("transcript_messages", "101")
                    .new_internal_id
                    .unwrap();
                h.store().transcript().execute("UPDATE formal_capture_sources SET source_version='tampered' WHERE transcript_internal_id=?1",[iid]).unwrap();
            }
            "event" => {
                h.store()
                    .core()
                    .execute("DELETE FROM lane1_event_links", [])
                    .unwrap();
            }
            "ref" => {
                h.store()
                    .core()
                    .execute(
                        "UPDATE lane2_memory_transcript_refs SET bound_source_version='tampered'",
                        [],
                    )
                    .unwrap();
            }
            "current_version" => {
                let iid = h.find("items", "1").new_internal_id.unwrap();
                h.store().core().execute("UPDATE versions SET body='tampered' WHERE internal_id IN (SELECT current_version_internal_id FROM content_objects WHERE internal_id=?1)",[iid]).unwrap();
            }
            _ => {
                h.store().core().execute("UPDATE lane4_migration_batches SET receipt_sha1='tamper' WHERE status='committed'",[]).unwrap();
            }
        }
        let after =
            reconcile_legacy_migration_deep(h.store.as_ref().unwrap(), &h.source, LABEL, &gaps)
                .unwrap();
        assert!(!after.verified_with_known_gaps);
        assert!(!after.mismatch_details.is_empty() || !after.receipts_verified);
        assert!(matches!(
            migrate_legacy_sqlite(h.store.as_mut().unwrap(), &h.source, &h.policy),
            Err(MemoryError::Conflict(_))
        ));
    }
}
#[test]
fn rollback_cross_source_demotes_and_rebinds_only_new_ids() {
    let mut h = Harness::new(MAIN);
    run_split(&mut h, false, false);
    let old_disp:String=h.store().core().query_row("SELECT dst_new_display_id FROM lane4_migration_links WHERE source_db='main' AND dst_kind='transcript' AND dst_old_id='101' AND status='resolved' LIMIT 1",[],|r|r.get(0)).unwrap();
    let batch:i64=h.store().core().query_row("SELECT batch_id FROM lane4_migration_dispositions WHERE source_db='tx1' AND source_table='transcript_messages' AND old_id='101' AND active=1",[],|r|r.get(0)).unwrap();
    rollback_batch(h.store(), batch, "synthetic cross source rollback", NOW + 1).unwrap();
    assert_eq!(h.count("SELECT count(*) FROM lane4_migration_links WHERE source_db='main' AND dst_kind='transcript' AND dst_old_id='101' AND status='resolved'"),0);
    assert!(h.count("SELECT count(*) FROM lane4_migration_links WHERE source_db='main' AND dst_kind='transcript' AND dst_old_id='101' AND status='pending_external_source'")>0);
    let mut tx = h.policy.clone();
    tx.source_db_label = "tx1".into();
    tx.cross_db_table_sources
        .insert("items".into(), vec!["main".into()]);
    let path = h.dir.path().join("tx-one.db");
    h.restart();
    migrate_legacy_sqlite(h.store.as_mut().unwrap(), &path, &tx).unwrap();
    let new_disp:String=h.store().core().query_row("SELECT dst_new_display_id FROM lane4_migration_links WHERE source_db='main' AND dst_kind='transcript' AND dst_old_id='101' AND status='resolved' LIMIT 1",[],|r|r.get(0)).unwrap();
    assert_ne!(old_disp, new_disp);
    assert!(h.count("SELECT count(*) FROM lane4_migration_dispositions WHERE source_db='tx1' AND old_id='101' AND active=0")>0);
}

#[test]
fn actual_recall_search_event_and_pinned_refs_after_migration_fail_closed() {
    use console_memory_v2::lane1_full_recall::{
        execute_full_recall, FullRecallRequest, RecallSessionState,
    };
    use console_memory_v2::lane1_topic_event::query_event_links_for_actor;
    use console_memory_v2::lane1_transcript_search::{transcript_search, TranscriptSearchRequest};
    let mut h = Harness::new(FULL);
    h.run();
    let item = h.find("items", "1").new_internal_id.unwrap();
    let tx = h
        .find("transcript_messages", "101")
        .new_internal_id
        .unwrap();
    let tx2 = h
        .find("transcript_messages", "102")
        .new_internal_id
        .unwrap();
    let episode = h.find("episodic_items", "1").new_internal_id.unwrap();
    let unknown = h.find("items", "6").new_internal_id.unwrap();
    let root = h
        .find("event_anchors", "evt_a_root")
        .new_display_id
        .unwrap();
    let store = h.store();
    let mut req = FullRecallRequest::new(
        "synthetic-member-a",
        "synthetic-session-id",
        "synthetic garden rule",
    );
    req.workspace = Some("synthetic-ws-a".into());
    req.allowed_workspaces = vec!["synthetic-ws-a".into()];
    let a = execute_full_recall(store, &mut RecallSessionState::new(), &req, None).unwrap();
    let item_disp: String = store
        .core()
        .query_row(
            "SELECT display_id FROM content_objects WHERE internal_id=?1",
            [item],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        a.hits.iter().any(|x| x.display_id == item_disp),
        "{:?}",
        a.hits
    );
    req.caller_member = "not-the-owner".into();
    let denied = execute_full_recall(store, &mut RecallSessionState::new(), &req, None).unwrap();
    assert!(!denied.hits.iter().any(|x| x.display_id == item_disp));
    let no_scope: bool = store
        .core()
        .query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM memory_layer_scope WHERE object_internal_id=?1)",
            [unknown],
            |r| r.get(0),
        )
        .unwrap();
    assert!(no_scope);
    let mut search = TranscriptSearchRequest::new("synthetic-member-a");
    search.allowed_workspaces = vec!["synthetic-ws-a".into()];
    search.session_id = Some("synthetic-session-id".into());
    search.keywords = vec!["reply at activation".into()];
    let hit = transcript_search(store, &search).unwrap();
    assert!(
        hit.hits.iter().any(|x| x.internal_id == tx2
            && x.speaker == "assistant"
            && x.session_id == "synthetic-session-id"),
        "{:?}",
        hit.hits
    );
    search.caller_member = "not-the-owner".into();
    assert!(transcript_search(store, &search).unwrap().hits.is_empty());
    let event: i64 = store
        .core()
        .query_row(
            "SELECT event_id FROM lane1_event_anchors WHERE display_id=?1",
            [root],
            |r| r.get(0),
        )
        .unwrap();
    let e = query_event_links_for_actor(store, event, "synthetic-member-a", &["synthetic-ws-a"])
        .unwrap();
    assert!(e.iter().any(|v| v.target_id == item), "{e:?}");
    assert!(e.iter().any(|v| v.target_id == episode), "{e:?}");
    assert!(
        e.iter().any(|v| v.target_id == tx && v.target_kind == "TX"),
        "{e:?}"
    );
    assert!(
        query_event_links_for_actor(store, event, "not-the-owner", &["synthetic-ws-a"])
            .unwrap()
            .is_empty()
    );
    let fcs:(String,String)=store.transcript().query_row("SELECT source_uid,source_version FROM formal_capture_sources WHERE transcript_internal_id=?1",[tx],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
    let bound:(String,String)=store.core().query_row("SELECT source_uid,bound_source_version FROM lane2_memory_transcript_refs WHERE memory_internal_id=?1 AND transcript_internal_id=?2",rusqlite::params![item,tx],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
    assert_eq!(fcs, bound);
    assert!(bound.1.starts_with("legacy-row:"));
    let evidence:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM episodic_evidence WHERE episode_internal_id=?1 AND transcript_internal_id=?2)",rusqlite::params![episode,tx],|r|r.get(0)).unwrap();
    assert!(evidence);
}
#[test]
fn no_unproven_formal_metadata_projection() {
    let mut h = Harness::new(TX);
    h.edit("UPDATE transcript_messages SET body_sha256='bad' WHERE id=102; UPDATE transcript_messages SET workspace_key='' WHERE id=103;");
    h.run();
    let bad = h
        .find("transcript_messages", "102")
        .new_internal_id
        .unwrap();
    let missing = h
        .find("transcript_messages", "103")
        .new_internal_id
        .unwrap();
    let store = h.store();
    for iid in [bad, missing] {
        assert!(store.transcript().query_row("SELECT NOT EXISTS(SELECT 1 FROM formal_capture_sources WHERE transcript_internal_id=?1)",[iid],|r|r.get::<_,bool>(0)).unwrap());
        assert!(store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_read_projection WHERE target_internal_id=?1 AND state='gap')",[iid],|r|r.get::<_,bool>(0)).unwrap());
    }
}

#[test]
fn interrupted_committed_batch_rollback_requires_resume_and_preserves_history() {
    let mut h = Harness::new(FULL);
    let run = h.run();
    let batch = run.batches[0].batch_id;
    let old: BTreeSet<String> = h.mappings().into_iter().map(|m| m.2).collect();
    h.store().core().execute_batch("CREATE TRIGGER fail_rollback_finalize BEFORE UPDATE OF status ON lane4_migration_batches WHEN NEW.status='rolled_back' BEGIN SELECT RAISE(ABORT,'synthetic rollback finalize interruption'); END;").unwrap();
    assert!(rollback_batch(h.store(), batch, "interrupted synthetic rollback", NOW + 1).is_err());
    assert_eq!(
        h.count("SELECT count(*) FROM lane4_migration_batches WHERE status='rollback_pending'"),
        1
    );
    assert!(matches!(
        migrate_legacy_sqlite(h.store.as_mut().unwrap(), &h.source, &h.policy),
        Err(MemoryError::Conflict(_))
    ));
    h.store()
        .core()
        .execute_batch("DROP TRIGGER fail_rollback_finalize")
        .unwrap();
    h.restart();
    rollback_batch(h.store(), batch, "resume exact rollback", NOW + 2).unwrap();
    assert_eq!(
        h.count("SELECT count(*) FROM lane4_migration_batches WHERE status='rollback_pending'"),
        0
    );
    assert!(h.count("SELECT count(*) FROM lane4_migration_dispositions WHERE active=0") > 0);
    h.run();
    let new: BTreeSet<String> = h.mappings().into_iter().map(|m| m.2).collect();
    assert_eq!(old.len(), new.len());
    assert!(old.is_disjoint(&new));
}
#[test]
fn partial_resume_detects_changed_metadata_even_when_body_unchanged() {
    let mut h = Harness::new(TX);
    console_memory_v2::lane4_legacy_migration::init_lane4_migration_tables(h.store()).unwrap();
    h.store().core().execute_batch("CREATE TRIGGER fail_tx_second BEFORE INSERT ON lane4_migration_dispositions WHEN NEW.old_id='102' BEGIN SELECT RAISE(ABORT,'synthetic interruption'); END;").unwrap();
    assert!(migrate_legacy_sqlite(h.store.as_mut().unwrap(), &h.source, &h.policy).is_err());
    h.store()
        .core()
        .execute_batch("DROP TRIGGER fail_tx_second")
        .unwrap();
    h.edit("UPDATE transcript_messages SET session_id='other-session' WHERE id=101;");
    h.restart();
    assert!(matches!(
        migrate_legacy_sqlite(h.store.as_mut().unwrap(), &h.source, &h.policy),
        Err(MemoryError::Conflict(_))
    ));
}

#[test]
fn explicit_origin_policy_prevents_body_keyword_guess_and_pins_evidenced_version() {
    use console_memory_v2::lane4_legacy_migration::VerifiedLegacyTxOrigin;
    let mut unknown = Harness::new(TX);
    unknown.run();
    let machine_looking = unknown
        .find("transcript_messages", "103")
        .new_internal_id
        .unwrap();
    let t = unknown
        .store()
        .get_transcript(machine_looking)
        .unwrap()
        .unwrap();
    assert_eq!(t.origin, Some(UtteranceOrigin::UnknownPurpose));
    assert_eq!(t.capture_mode, CaptureMode::Raw);
    let role: String = unknown
        .store()
        .transcript()
        .query_row(
            "SELECT role FROM formal_capture_sources WHERE transcript_internal_id=?1",
            [machine_looking],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(role, "user");
    assert!(unknown.store().core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_tx_origin_ledger WHERE transcript_internal_id=?1 AND state='unverified' AND original_role='user' AND raw_only=1)",[machine_looking],|r|r.get::<_,bool>(0)).unwrap());

    let mut known = Harness::new(TX);
    let c = Connection::open(&known.source).unwrap();
    let (uid, hash): (String, String) = c
        .query_row(
            "SELECT msg_uid,body_sha256 FROM transcript_messages WHERE id=103",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    drop(c);
    let evidence = VerifiedLegacyTxOrigin {
        source_uid: uid.clone(),
        body_sha256: hash.clone(),
        origin: UtteranceOrigin::MachineInjection,
        evidence_ref: "synthetic-machine-proof".into(),
        host_source_version: Some("host-version-explicit".into()),
        source_offset: Some(77),
        raw_only: false,
    };
    known
        .policy
        .verified_tx_origins
        .insert((LABEL.into(), "103".into()), evidence.clone());
    known.run();
    let iid = known
        .find("transcript_messages", "103")
        .new_internal_id
        .unwrap();
    let (role,v,o):(String,String,i64)=known.store().transcript().query_row("SELECT role,source_version,source_offset FROM formal_capture_sources WHERE transcript_internal_id=?1",[iid],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(
        (role.as_str(), v.as_str(), o),
        ("machine", "host-version-explicit", 77)
    );
    let mut bad = Harness::new(TX);
    bad.policy.verified_tx_origins.insert(
        (LABEL.into(), "103".into()),
        VerifiedLegacyTxOrigin {
            source_uid: "wrong-uid".into(),
            ..evidence
        },
    );
    assert!(matches!(
        migrate_legacy_sqlite(bad.store.as_mut().unwrap(), &bad.source, &bad.policy),
        Err(MemoryError::Conflict(_))
    ));
    assert_eq!(bad.count("SELECT count(*) FROM offline_id_map"), 0);
}

#[test]
fn explicit_workspace_binding_projects_handover_latest_by_real_creation() {
    use console_memory_v2::lane4_legacy_migration::VerifiedLegacyWorkspaceBinding;
    let mut h = Harness::new(FULL);
    let path = r"D:\synthetic-projection\workspace-no-io";
    let ws = h
        .store()
        .create_workspace("synthetic-member-a", path, "Synthetic registered workspace")
        .unwrap();
    h.store()
        .add_workspace_member("synthetic-member-a", ws.internal_id, "synthetic-reader")
        .unwrap();
    h.policy.verified_workspace_bindings.insert(
        (LABEL.into(), "synthetic-ws-a".into()),
        VerifiedLegacyWorkspaceBinding {
            workspace_internal_id: ws.internal_id,
            abs_path: path.into(),
            evidence_ref: "synthetic-verified-workspace-manifest".into(),
        },
    );
    // Exact creation ordering is intentionally different from old numeric order.
    h.edit("ALTER TABLE items ADD COLUMN created_at INTEGER; UPDATE items SET created_at=1790000003000 WHERE id=8;
      INSERT INTO items(id,rel,title,category,body,indexed_at,workspace_key,agent_key,domain,created_at) VALUES(10001,'synthetic/older-ho','Older handover','rule','older exact body',1790000010000,'synthetic-ws-a','synthetic-member-a','handover',1790000001000);");
    h.run();
    let expected = h.find("items", "8").new_display_id.unwrap();
    let store = h.store();
    let read = store
        .handover_read("synthetic-reader", Some("synthetic-member-a"), Some(path))
        .unwrap();
    assert_eq!(read.display_id, expected);
    assert!(read.body.contains("Synthetic handover body"));
    assert!(store
        .handover_read("outside", Some("synthetic-member-a"), Some(path))
        .is_err());
    let mut search = console_memory_v2::lane1_transcript_search::TranscriptSearchRequest::new(
        "synthetic-member-a",
    );
    search.workspace = Some(ws.display_id.clone());
    search.allowed_workspaces = vec![ws.display_id.clone()];
    search.keywords = vec!["reply at activation".into()];
    assert!(
        !console_memory_v2::lane1_transcript_search::transcript_search(store, &search)
            .unwrap()
            .hits
            .is_empty()
    );
    h.restart();
    h.run();
}
#[test]
fn exact_legacy_resident_and_memo_scope_no_fallback_leak() {
    use console_memory_v2::recall_service_scope::{object, ServiceScope};
    let mut h = Harness::new(FULL);
    h.edit("INSERT INTO entries(id,track,scope,workspace_key,agent_key,text,created_at) VALUES
      ('personal-global','agent','global',NULL,'synthetic-member-a','global own resident',1790000000000),
      ('shared-ws','shared','workspace','synthetic-ws-a',NULL,'shared resident',1790000000000),
      ('shared-global','shared','global',NULL,NULL,'shared global',1790000000000),
      ('bad-scope','agent','unknown',NULL,'synthetic-member-a','unproven scope text',1790000000000);
      INSERT INTO memos(id,topic,content,source_item_id,created_at,owner_agent) VALUES(500,'bad owner','bad scope memo',1,1790000000000,'different-owner');");
    h.run();
    let personal = h.find("entries", "synthetic-pm").new_internal_id.unwrap();
    let memo = h.find("memos", "1").new_internal_id.unwrap();
    let badmemo = h.find("memos", "500").new_internal_id.unwrap();
    let global = h
        .find("entries", "personal-global")
        .new_internal_id
        .unwrap();
    let shared = h.find("entries", "shared-global").new_internal_id.unwrap();
    let sharedws = h.find("entries", "shared-ws").new_internal_id.unwrap();
    let bad = h.find("entries", "bad-scope").new_internal_id.unwrap();
    let scope = ServiceScope {
        member: "synthetic-member-a".into(),
        workspace: "synthetic-ws-a".into(),
    };
    let store = h.store();
    assert!(object(store, personal, &scope, false).unwrap().is_some());
    assert!(object(store, memo, &scope, false).unwrap().is_some());
    assert!(object(store, badmemo, &scope, false).unwrap().is_none());
    assert!(object(store, bad, &scope, false).unwrap().is_none());
    let scope_of = |iid| {
        store
            .core()
            .query_row(
                "SELECT member,workspace FROM memory_layer_scope WHERE object_internal_id=?1",
                [iid],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .unwrap()
    };
    assert_eq!(scope_of(global), ("synthetic-member-a".into(), "".into()));
    assert_eq!(scope_of(shared), ("shared".into(), "".into()));
    assert_eq!(
        scope_of(sharedws),
        ("shared".into(), "synthetic-ws-a".into())
    );
    let other = ServiceScope {
        member: "different-owner".into(),
        workspace: "synthetic-ws-a".into(),
    };
    assert!(object(store, personal, &other, false).unwrap().is_none());
}
#[test]
fn archived_objects_explicitly_readable_but_not_daily_full_recall() {
    use console_memory_v2::lane1_full_recall::{
        execute_full_recall, FullRecallRequest, RecallSessionState,
    };
    use console_memory_v2::recall_service_scope::{object, ServiceScope};
    let mut h = Harness::new(FULL);
    h.run();
    let archived = h.find("items", "4").new_internal_id.unwrap();
    let deleted = h.find("items", "5").new_internal_id.unwrap();
    let scope = ServiceScope {
        member: "synthetic-member-a".into(),
        workspace: "synthetic-ws-a".into(),
    };
    let store = h.store();
    let o = object(store, archived, &scope, true).unwrap().unwrap();
    assert!(!o.deleted);
    assert!(object(store, archived, &scope, false).unwrap().is_none());
    assert!(object(store, deleted, &scope, true).unwrap().is_none());
    let mut q = FullRecallRequest::new(
        "synthetic-member-a",
        "session",
        "Synthetic archived content",
    );
    q.workspace = Some("synthetic-ws-a".into());
    q.allowed_workspaces = vec!["synthetic-ws-a".into()];
    assert!(
        !execute_full_recall(store, &mut RecallSessionState::new(), &q, None)
            .unwrap()
            .hits
            .iter()
            .any(|x| x.display_id == o.display_id)
    );
    // Diagnostic only: old phase3/compat lack a formal archive predicate on this
    // frozen snapshot. Do not turn that existing bug into an invariant.
    let old = store
        .recall(&console_memory_v2::RecallQuery {
            member: scope.member.clone(),
            workspace: Some(scope.workspace.clone()),
            text: Some("Synthetic archived".into()),
            include_cold: true,
            limit: 100,
        })
        .unwrap();
    println!(
        "legacy_phase3_archived_visible={}",
        old.iter().any(|x| x.display_id == o.display_id)
    );
}

#[test]
fn dedicated_ho_author_scope_requires_exact_creation_and_preserves_unknown_archive(){
    use console_memory_v2::lane4_legacy_migration::VerifiedLegacyWorkspaceBinding;
    let mut h=Harness::new(EMPTY);
    let path=r"D:\synthetic-ho-proof\workspace";
    let ws=h.store().create_workspace("member",path,"Synthetic HO workspace").unwrap();
    h.store().add_workspace_member("member",ws.internal_id,"reader").unwrap();
    h.policy.legacy_handover_source=true;
    h.policy.handover_scope_evidence_ref=Some("synthetic dedicated HO author_id source".into());
    h.policy.verified_workspace_bindings.insert((LABEL.into(),"legacy-ws".into()),VerifiedLegacyWorkspaceBinding{workspace_internal_id:ws.internal_id,abs_path:path.into(),evidence_ref:"exact synthetic registry".into()});
    h.edit("INSERT INTO items(id,rel,title,category,body,indexed_at,workspace_key,agent_key,author_id,domain) VALUES
    (1,'ho/1','Known','handover','known exact text',1790000100000,'legacy-ws','','member','handover'),
    (2,'ho/2','Unknown','handover','unknown author text',1790000200000,'legacy-ws','','','handover'),
    (3,'ho/3','Approximate','handover','approx time text',1790000300000,'legacy-ws','','member','handover'),
    (4,'ho/4','No grant','handover','no member grant text',1790000400000,'legacy-ws','','outsider','handover'),
    (5,'ho/5','Conflict','handover','contradicted author text',1790000500000,'legacy-ws','different','member','handover');
    INSERT INTO audit(ts,actor,item_id,action) VALUES (1790000001000,'member',1,'create'),(1790000002000,'member',2,'create'),(1790000004000,'outsider',4,'create'),(1790000005000,'member',5,'create');");
    h.run();
    let exact=h.find("items","1").new_internal_id.unwrap();
    assert_eq!(h.store().handover_read("reader",Some("member"),Some(path)).unwrap().display_id,h.store().get_object(exact).unwrap().unwrap().display_id);
    assert!(h.store().handover_read("outside",Some("member"),Some(path)).is_err());
    assert_eq!(h.count("SELECT count(*) FROM lane4_handover_scope_evidence WHERE state='native_exact' AND old_agent_key='' AND verified_author='member'"),1);
    assert_eq!(h.count("SELECT count(*) FROM lane4_handover_scope_evidence WHERE state='historical_gap'"),4);
    assert_eq!(h.count("SELECT count(*) FROM lane1_object_archive_state a JOIN lane4_handover_scope_evidence d ON d.target_internal_id=a.object_internal_id WHERE d.state='historical_gap' AND a.archived=1"),4);
    assert_eq!(h.count("SELECT count(*) FROM phase4_work_handovers"),1);
    h.restart();h.run();
}

#[test]
fn native_memo_history_gaps_restore_and_rollback_are_not_fake_versions(){
    use console_memory_v2::{WriteContext,Prefix};
    use console_memory_v2::lane4_legacy_migration::VerifiedLegacyMemoScopePolicy;
    let fixture="INSERT INTO memos(id,topic,content,detail,created_at,version,owner_agent,shared) VALUES
       (1,'current','current body',NULL,1790000000000,4,'member',0),
       (2,'other','other body',NULL,1790000000000,1,'other',0);
       INSERT INTO memos_history(id,memo_id,version,topic,content,detail,keywords,status,archived_at,reason) VALUES
       (11,1,1,'first','first old body','first detail','[q]','active',1790000001000,'superseded'),
       (13,1,3,'third','third old body',NULL,NULL,'superseded',1790000003000,'history');";
    let setup=||{
        let mut h=Harness::new(EMPTY);h.edit(fixture);
        h.policy.memo_scope_policy=Some(VerifiedLegacyMemoScopePolicy{kind:"user".into(),source_owner_member:None,evidence_ref:"synthetic user bucket".into()});
        h.policy.native_history_evidence_ref=Some("synthetic verified old revisions".into());
        h
    };
    let mut denied=setup();
    let path=denied.source.clone();let policy=denied.policy.clone();
    assert!(migrate_legacy_sqlite(denied.store(),&path,&policy).is_err());
    assert_eq!(denied.count("SELECT count(*) FROM versions"),2);
    let mut h=setup();
    h.policy.native_history_approved_missing_versions.insert("1:2".into(),"synthetic missing source revision 2".into());
    let outcome=h.run();
    let obj=h.find("memos","1").new_internal_id.unwrap();let other=h.find("memos","2").new_internal_id.unwrap();
    let versions=h.store().list_versions(obj).unwrap();
    assert_eq!(versions.iter().map(|v|v.version_no).collect::<Vec<_>>(),vec![1,3,4]);
    assert_eq!(versions[0].body.as_deref(),Some("[first] first old body\nfirst detail"));
    assert_eq!(h.store().get_object(obj).unwrap().unwrap().current_version_internal_id,Some(versions[2].internal_id));
    assert!(versions[0].display_id.starts_with("VR-"));
    assert!(h.store().restore_version(other,versions[0].internal_id,&WriteContext::default()).is_err());
    h.restart();h.run();
    let same=h.store().list_versions(obj).unwrap();assert_eq!(same[0].internal_id,versions[0].internal_id);
    rollback_batch(h.store(),outcome.batches[0].batch_id,"synthetic rollback",NOW).unwrap();
    h.run();
    let obj2=h.find("memos","1").new_internal_id.unwrap();assert_ne!(obj,obj2);
    let fresh=h.store().list_versions(obj2).unwrap();
    assert_eq!(fresh.iter().map(|v|v.version_no).collect::<Vec<_>>(),vec![1,3,4]);
    assert_ne!(fresh[0].internal_id,versions[0].internal_id);
    let restore=h.store().restore_version(obj2,fresh[0].internal_id,&WriteContext::default()).unwrap();
    assert_eq!(restore.versions[0].version_no,5);
    assert_eq!(restore.objects[0].prefix,Prefix::Pm);
    assert_eq!(restore.objects[0].body.as_deref(),Some("[first] first old body\nfirst detail"));
}

#[test]
fn native_memo_status_snapshot_must_match_full_payload_and_transition(){
    use console_memory_v2::lane4_legacy_migration::VerifiedLegacyMemoScopePolicy;
    for (detail,oldstatus) in [("changed","active"),("original","archived")]{
        let mut h=Harness::new(EMPTY);
        h.edit(&format!("INSERT INTO memos(id,topic,content,detail,keywords,status,created_at,version,owner_agent) VALUES(1,'topic','body','original','[x]','superseded',1790000000000,1,'member'); INSERT INTO memos_history(id,memo_id,version,topic,content,detail,keywords,status,archived_at) VALUES(11,1,1,'topic','body','{detail}','[x]','{oldstatus}',1790000001000);"));
        h.policy.memo_scope_policy=Some(VerifiedLegacyMemoScopePolicy{kind:"user".into(),source_owner_member:None,evidence_ref:"synthetic user bucket".into()});
        h.policy.native_history_evidence_ref=Some("synthetic verified source".into());
        let path=h.source.clone();let policy=h.policy.clone();
        assert!(migrate_legacy_sqlite(h.store(),&path,&policy).is_err());
        assert_eq!(h.count("SELECT count(*) FROM versions"),1);
    }
}

#[test]
fn explicit_known_old_tracks_keep_same_scope_not_unknown_track() {
    use console_memory_v2::lane4_legacy_migration::VerifiedLegacyWorkspaceBinding;
    let mut h=Harness::new(EMPTY);
    let path=r"D:\synthetic-track-proof\workspace";
    let ws=h.store().create_workspace("member",path,"Track scope").unwrap();
    h.store().add_workspace_member("member",ws.internal_id,"peer").unwrap();
    h.policy.shared_scope_evidence_ref=Some("tracked old item_visible_to scope independent of track".into());
    h.policy.verified_workspace_bindings.insert((LABEL.into(),"legacy-ws".into()),VerifiedLegacyWorkspaceBinding{workspace_internal_id:ws.internal_id,abs_path:path.into(),evidence_ref:"exact registered workspace".into()});
    h.edit("INSERT INTO items(id,rel,title,category,body,track,scope,agent_key,workspace_key,indexed_at) VALUES(1,'item/1','A','memory','user global','user','user-global','','',1790000000000),(2,'item/2','B','memory','persona global','persona','user-global','','',1790000000000),(3,'item/3','C','memory','user workspace','user','workspace','','legacy-ws',1790000000000),(4,'item/4','D','memory','unknown track','unverified','user-global','','',1790000000000);");
    h.run();
    assert_eq!(h.count("SELECT COUNT(*) FROM memory_shared_scope WHERE visibility='user-global'"),2);
    assert_eq!(h.count("SELECT COUNT(*) FROM memory_shared_scope WHERE visibility='workspace'"),1);
    assert_eq!(h.count("SELECT COUNT(*) FROM lane4_shared_scope_evidence WHERE old_track='user'"),2);
    assert_eq!(h.count("SELECT COUNT(*) FROM lane4_shared_scope_evidence WHERE old_track='persona'"),1);
    assert_eq!(h.count("SELECT COUNT(*) FROM lane4_read_projection WHERE old_id='4' AND state='gap'"),1);
}

#[test]
fn verified_event_associations_follow_native_visibility_without_grants(){
    use console_memory_v2::lane4_legacy_migration::{VerifiedLegacyWorkspaceBinding,VerifiedLegacyTxOrigin,reconcile_legacy_migration_deep};
    use console_memory_v2::lane1_topic_event::query_event_links_for_actor;
    let mut h=Harness::new(EMPTY);
    let path=r"D:\synthetic-event-link\one";let path2=r"D:\synthetic-event-link\two";
    let ws=h.store().create_workspace("member",path,"Synthetic first workspace").unwrap();
    h.store().add_workspace_member("member",ws.internal_id,"other").unwrap();
    let ws2=h.store().create_workspace("member",path2,"Synthetic second workspace").unwrap();
    h.store().add_workspace_member("member",ws2.internal_id,"other").unwrap();
    for (old,id,path) in [("old-ws",ws.internal_id,path),("old-ws2",ws2.internal_id,path2),(ws.display_id.as_str(),ws.internal_id,path)]{
        h.policy.verified_workspace_bindings.insert((LABEL.into(),old.into()),VerifiedLegacyWorkspaceBinding{workspace_internal_id:id,abs_path:path.into(),evidence_ref:"synthetic exact binding".into()});
    }
    h.policy.shared_scope_evidence_ref=Some("synthetic exact ordinary scope".into());
    h.policy.shared_event_scope_evidence_ref=Some("synthetic exact event scope".into());
    let tx_hash=console_memory_v2::lane_onnx::artifact_sha256(b"private old tx");
    let alias_hash=console_memory_v2::lane_onnx::artifact_sha256(b"legacy alias tx");
    h.edit(&format!("INSERT INTO items(id,rel,title,category,body,indexed_at,scope,workspace_key,agent_key) VALUES
      (1,'event/1','shared workspace','rule','ordinary shared',1790000000000,'workspace','old-ws',''),
      (2,'event/2','shared global','rule','ordinary global',1790000000000,'user-global',NULL,''),
      (3,'event/3','private own','rule','private own ordinary',1790000000000,'workspace','old-ws','member'),
      (4,'event/4','private other','rule','private other ordinary',1790000000000,'workspace','old-ws','other'),
      (5,'event/5','shared foreign','rule','other workspace shared',1790000000000,'workspace','old-ws2',''),
      (6,'event/6','unknown','rule','unknown scope ordinary',1790000000000,'unrecognized','old-ws','');
      INSERT INTO event_anchors(id,title,scope,owner_agent_id,workspace_key,last_active_at,first_ts,last_ts,created_at,updated_at) VALUES
      ('shared','shared event','shared','','old-ws',1790000000000,1790000000000,1790000000000,1790000000000,1790000000000),
      ('private','private event','private','member','old-ws',1790000000000,1790000000000,1790000000000,1790000000000,1790000000000);
      INSERT INTO episodic_items(id,owner_agent_id,workspace_key,event_id,title,body,created_at,updated_at) VALUES
      (7,'other','old-ws','shared','private episode','private other episode',1790000000000,1790000000000);
      INSERT INTO transcript_sessions(session_key,host,agent_id,session_id,workspace_key,created_at,updated_at) VALUES
      ('native','host','other','native','{stable}',1797970087252,1797970087252),
      ('alias','host','other','alias','old-ws',1797970087252,1797970087252);
      INSERT INTO transcript_messages(id,session_key,host,agent_id,session_id,workspace_key,msg_seq,msg_uid,role,body,body_sha256,ts_ms,status,ingested_at) VALUES
      (8,'native','host','other','native','{stable}',1,'n','user','private old tx','{tx_hash}',1797970087252,'active',1797970087252),
      (9,'alias','host','other','alias','old-ws',1,'a','user','legacy alias tx','{alias_hash}',1797970087252,'active',1797970087252);
      INSERT INTO event_links(event_id,target_kind,target_id,created_at) VALUES
      ('shared','item','1',1790000000000),('shared','item','2',1790000000000),('shared','item','3',1790000000000),('shared','item','4',1790000000000),
      ('shared','item','5',1790000000000),('shared','item','6',1790000000000),('shared','transcript','8',1790000000000),('shared','transcript','9',1790000000000),
      ('private','item','1',1790000000000),('private','item','2',1790000000000),('private','item','3',1790000000000),('private','item','4',1790000000000),('private','item','5',1790000000000);",stable=ws.display_id));
    for (id,uid,hash) in [("8","n",tx_hash),("9","a",alias_hash)]{
        h.policy.verified_tx_origins.insert((LABEL.into(),id.into()),VerifiedLegacyTxOrigin{source_uid:uid.into(),body_sha256:hash,origin:UtteranceOrigin::ActualSpeech,evidence_ref:"synthetic native exact body".into(),host_source_version:None,source_offset:None,raw_only:false});
    }
    h.run();
    let shared_id:i64=h.store().core().query_row("SELECT event_id FROM lane1_event_anchors WHERE title='shared event'",[],|r|r.get(0)).unwrap();
    let private_id:i64=h.store().core().query_row("SELECT event_id FROM lane1_event_anchors WHERE title='private event'",[],|r|r.get(0)).unwrap();
    let ordinary1=h.find("items","1").new_internal_id.unwrap();let ordinary2=h.find("items","2").new_internal_id.unwrap();
    let own=h.find("items","3").new_internal_id.unwrap();let other=h.find("items","4").new_internal_id.unwrap();
    let ep=h.find("episodic_items","7").new_internal_id.unwrap();let tx=h.find("transcript_messages","8").new_internal_id.unwrap();let alias=h.find("transcript_messages","9").new_internal_id.unwrap();
    let seen=|s:&MemoryStore,event,actor:&str|query_event_links_for_actor(s,event,actor,&[ws.display_id.as_str()]).unwrap().into_iter().map(|v|v.target_id).collect::<BTreeSet<_>>();
    assert_eq!(seen(h.store(),shared_id,"member"),BTreeSet::from([ordinary1,ordinary2,own]));
    // Exact legacy workspace alias translation is a separate native scope rule.
    // This migration must project it if (and only if) the native gate permits it.
    let caller=console_memory_v2::recall_service_scope::ServiceScope{member:"other".into(),workspace:ws.display_id.clone()};
    let alias_allowed=console_memory_v2::recall_service_scope::transcript(h.store(),alias,&caller).unwrap().is_some();
    let mut expected_other=BTreeSet::from([ordinary1,ordinary2,other,ep,tx]);if alias_allowed{expected_other.insert(alias);}
    assert_eq!(seen(h.store(),shared_id,"other"),expected_other);
    assert!(seen(h.store(),shared_id,"outsider").is_empty());
    assert_eq!(seen(h.store(),private_id,"member"),BTreeSet::from([ordinary1,ordinary2,own]));
    assert!(seen(h.store(),private_id,"other").is_empty());
    assert_eq!(h.count("SELECT count(*) FROM lane1_event_links"),9+usize::from(alias_allowed) as i64); // 6 shared + 3 private, plus independently permitted alias
    assert_eq!(h.count("SELECT count(*) FROM lane1_event_links WHERE target_id=(SELECT new_internal_id FROM lane4_migration_dispositions WHERE source_table='transcript_messages' AND old_id='9')"),i64::from(alias_allowed));
    assert_eq!(seen(h.store(),shared_id,"other").contains(&alias),alias_allowed);
    h.restart();h.run();
    let p=h.source.clone();let deep=reconcile_legacy_migration_deep(h.store(),&p,LABEL,&BTreeSet::new()).unwrap();assert!(deep.mismatch_details.is_empty(),"{:?}",deep.mismatch_details);
    // Tampering visibility must fail native materialization verification.
    h.store().core().execute("UPDATE lane1_event_links SET visibility='shared' WHERE event_id=?1 AND target_id=?2",rusqlite::params![shared_id,ep]).unwrap();
    let deep=reconcile_legacy_migration_deep(h.store(),&p,LABEL,&BTreeSet::new()).unwrap();assert!(!deep.mismatch_details.is_empty());
}
