#[path = "../src/lane4_json.rs"]
mod lane4_json;
#[path = "../src/lane4_legacy_migration.rs"]
mod lane4_legacy_migration;

use std::collections::BTreeMap;
use std::path::Path;

use console_memory_v2::{MemoryStore, FORMAL_ACTIVATION_BEIJING_MS};
use rusqlite::Connection;
use tempfile::TempDir;

use lane4_legacy_migration::{
    list_dispositions, migrate_legacy_sqlite, reconcile_legacy_migration, rollback_batch,
    Disposition, MigrationPolicy,
};

fn create_full_tracked_legacy_schema(path: &Path) -> Connection {
    let conn = Connection::open(path).expect("open synthetic legacy db");
    conn.execute_batch(
        "CREATE TABLE items (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            rel TEXT NOT NULL UNIQUE,
            title TEXT NOT NULL,
            category TEXT NOT NULL,
            tag TEXT,
            mtime TEXT,
            aliases TEXT,
            summary TEXT,
            body TEXT,
            keywords TEXT,
            status TEXT NOT NULL DEFAULT 'active',
            version INTEGER NOT NULL DEFAULT 1,
            source TEXT,
            summary_head TEXT,
            verified_at INTEGER,
            file_mtime INTEGER,
            file_atime INTEGER,
            file_path TEXT,
            read_at INTEGER,
            read_count INTEGER DEFAULT 0,
            indexed_at INTEGER NOT NULL DEFAULT 0,
            track TEXT NOT NULL DEFAULT 'agent',
            scope TEXT NOT NULL DEFAULT 'user-global',
            workspace_key TEXT,
            agent_key TEXT NOT NULL DEFAULT '',
            domain TEXT NOT NULL DEFAULT 'memory',
            importance INTEGER NOT NULL DEFAULT 3,
            tier TEXT NOT NULL DEFAULT 'dynamic',
            inject_kind TEXT NOT NULL DEFAULT 'none',
            origin TEXT,
            section TEXT,
            pinned INTEGER NOT NULL DEFAULT 0,
            event_kind TEXT,
            event_at INTEGER,
            author_id TEXT,
            author_name TEXT,
            source_space TEXT,
            created_at INTEGER,
            updated_at INTEGER
        );
        CREATE TABLE audit (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            ts INTEGER NOT NULL,
            actor TEXT NOT NULL,
            item_id INTEGER NOT NULL,
            action TEXT NOT NULL,
            fields TEXT,
            before_hash TEXT,
            after_hash TEXT,
            before_len INTEGER,
            after_len INTEGER,
            summary_before TEXT,
            summary_after TEXT,
            version INTEGER,
            note TEXT
        );
        CREATE TABLE item_history (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            item_id INTEGER NOT NULL,
            version INTEGER NOT NULL,
            action TEXT NOT NULL,
            actor TEXT NOT NULL DEFAULT '',
            reason TEXT NOT NULL DEFAULT '',
            title TEXT NOT NULL,
            summary TEXT NOT NULL DEFAULT '',
            body TEXT NOT NULL DEFAULT '',
            category TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL DEFAULT 'active',
            aliases TEXT NOT NULL DEFAULT '[]',
            keywords TEXT NOT NULL DEFAULT '[]',
            tier TEXT NOT NULL DEFAULT 'dynamic',
            related_ids_json TEXT NOT NULL DEFAULT '[]',
            body_sha256 TEXT NOT NULL DEFAULT '',
            archived_at INTEGER NOT NULL
        );
        CREATE TABLE links (
            src INTEGER NOT NULL,
            dst INTEGER NOT NULL,
            kind TEXT NOT NULL,
            created_at INTEGER,
            PRIMARY KEY (src, dst, kind)
        );
        CREATE TABLE memos (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            topic TEXT NOT NULL,
            content TEXT NOT NULL,
            detail TEXT,
            keywords TEXT,
            source_item_id INTEGER,
            created_at INTEGER NOT NULL,
            updated_at INTEGER,
            status TEXT NOT NULL DEFAULT 'active',
            version INTEGER NOT NULL DEFAULT 1,
            owner_agent TEXT NOT NULL DEFAULT '',
            shared INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE memos_history (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            memo_id INTEGER NOT NULL,
            version INTEGER NOT NULL,
            topic TEXT NOT NULL,
            content TEXT NOT NULL,
            detail TEXT,
            keywords TEXT,
            status TEXT NOT NULL,
            archived_at INTEGER NOT NULL,
            reason TEXT
        );
        CREATE TABLE entries (
            id TEXT PRIMARY KEY,
            track TEXT,
            scope TEXT,
            workspace_key TEXT,
            agent_key TEXT,
            text TEXT,
            created_at INTEGER,
            updated_at INTEGER,
            last_recalled INTEGER,
            recall_count INTEGER
        );
        CREATE TABLE event_anchors (
            id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            scope TEXT NOT NULL DEFAULT 'shared',
            owner_agent_id TEXT NOT NULL DEFAULT '',
            workspace_key TEXT NOT NULL DEFAULT '',
            parent_event_id TEXT,
            cues_json TEXT NOT NULL DEFAULT '[]',
            heat_pct REAL NOT NULL DEFAULT 60.0,
            last_active_at INTEGER NOT NULL,
            first_ts INTEGER NOT NULL,
            last_ts INTEGER NOT NULL,
            status TEXT NOT NULL DEFAULT 'active',
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE TABLE event_links (
            event_id TEXT NOT NULL,
            target_kind TEXT NOT NULL,
            target_id TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            PRIMARY KEY (event_id, target_kind, target_id)
        );
        CREATE TABLE episodic_items (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            owner_agent_id TEXT NOT NULL,
            visibility TEXT NOT NULL DEFAULT 'shared_read',
            workspace_key TEXT NOT NULL DEFAULT '',
            event_id TEXT,
            title TEXT NOT NULL,
            body TEXT NOT NULL,
            cues_json TEXT NOT NULL DEFAULT '[]',
            source_tx_refs_json TEXT NOT NULL DEFAULT '[]',
            emotion_source TEXT NOT NULL DEFAULT 'none',
            emotion_snapshot_json TEXT,
            status TEXT NOT NULL DEFAULT 'active',
            version INTEGER NOT NULL DEFAULT 1,
            draft_review_after INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE TABLE transcript_messages (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            session_key TEXT NOT NULL,
            host TEXT NOT NULL,
            agent_id TEXT NOT NULL DEFAULT '',
            session_id TEXT NOT NULL,
            workspace_key TEXT NOT NULL DEFAULT '',
            msg_seq INTEGER NOT NULL,
            msg_uid TEXT NOT NULL,
            role TEXT NOT NULL,
            body TEXT NOT NULL,
            body_sha256 TEXT NOT NULL,
            ts_ms INTEGER NOT NULL,
            status TEXT NOT NULL DEFAULT 'active',
            meta_json TEXT,
            ingested_at INTEGER NOT NULL,
            extracted_task_id TEXT
        );
        CREATE TABLE transcript_refs (
            item_id INTEGER NOT NULL,
            tx_id INTEGER NOT NULL,
            session_key TEXT NOT NULL,
            msg_uid TEXT NOT NULL,
            role TEXT NOT NULL DEFAULT 'user',
            stance TEXT NOT NULL DEFAULT 'fact',
            excerpt TEXT,
            event_ts_ms INTEGER NOT NULL,
            created_at INTEGER NOT NULL,
            PRIMARY KEY (item_id, tx_id)
        );",
    )
    .expect("create synthetic tracked legacy schema");
    conn
}

#[test]
fn id03_six_tier_sort_time_fallback_on_tracked_legacy_schema() {
    let tmp = TempDir::new().unwrap();
    let legacy_path = tmp.path().join("synthetic-id03.db");
    let conn = create_full_tracked_legacy_schema(&legacy_path);

    // 1. OriginalCreated (items.created_at)
    conn.execute(
        "INSERT INTO items (id, rel, title, category, body, indexed_at, created_at)
         VALUES (1, 'r1', 'T1', 'rule', 'body 1', 1790000004000, 1790000001000)",
        [],
    )
    .unwrap();
    // 2. EarliestCreateAudit (no created_at, has audit action='create')
    conn.execute(
        "INSERT INTO items (id, rel, title, category, body, indexed_at)
         VALUES (2, 'r2', 'T2', 'rule', 'body 2', 1790000004000)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO audit (ts, actor, item_id, action) VALUES (1790000002000, 'bot', 2, 'create')",
        [],
    )
    .unwrap();
    // 3. EarliestTraceableVersion (no created_at/audit, has item_history)
    conn.execute(
        "INSERT INTO items (id, rel, title, category, body, indexed_at)
         VALUES (3, 'r3', 'T3', 'rule', 'body 3', 1790000004000)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO item_history (item_id, version, action, title, body, archived_at)
         VALUES (3, 1, 'update', 'T3-v1', 'old body', 1790000003000)",
        [],
    )
    .unwrap();
    // 4. ReliableIndexTime (indexed_at > 0)
    conn.execute(
        "INSERT INTO items (id, rel, title, category, body, indexed_at, file_mtime)
         VALUES (4, 'r4', 'T4', 'rule', 'body 4', 1790000004000, 1790000005000)",
        [],
    )
    .unwrap();
    // 5. SortModified (indexed_at = 0, has mtime)
    conn.execute(
        "INSERT INTO items (id, rel, title, category, body, indexed_at, mtime)
         VALUES (5, 'r5', 'T5', 'rule', 'body 5', 0, '2026-12-20T08:00:00Z')",
        [],
    )
    .unwrap();
    // 6. MigrationTime (no timestamps at all)
    conn.execute(
        "INSERT INTO items (id, rel, title, category, body, indexed_at)
         VALUES (6, 'r6', 'T6', 'rule', 'body 6', 0)",
        [],
    )
    .unwrap();
    drop(conn);

    let data_root = tmp.path().join("v2-data");
    let anchor_dir = tmp.path().join("v2-anchor");
    let mut store = MemoryStore::open_with_anchor(
        &data_root,
        &anchor_dir,
        std::sync::Arc::new(console_memory_v2::SystemClock),
    )
    .unwrap();

    let policy = MigrationPolicy {
        source_db_label: "synthetic-id03.db".into(),
        batch_size: 4,
        migration_now_ms: 1_798_790_000_000,
        ..Default::default()
    };
    let out = migrate_legacy_sqlite(&mut store, &legacy_path, &policy).unwrap();
    assert_eq!(out.migrated_objects, 6);
    assert_eq!(out.batches.len(), 2);

    let disps = list_dispositions(&store, "synthetic-id03.db").unwrap();
    let by_id: BTreeMap<String, _> = disps.into_iter().map(|d| (d.old_id.clone(), d)).collect();

    assert_eq!(by_id["1"].sort_time_tier, "original_created");
    assert_eq!(by_id["1"].sort_time_ms, Some(1_790_000_001_000));
    assert_eq!(by_id["1"].sort_time_quality, "exact");

    assert_eq!(by_id["2"].sort_time_tier, "earliest_create_audit");
    assert_eq!(by_id["2"].sort_time_ms, Some(1_790_000_002_000));
    assert_eq!(by_id["2"].sort_time_quality, "exact");

    assert_eq!(by_id["3"].sort_time_tier, "earliest_traceable_version");
    assert_eq!(by_id["3"].sort_time_ms, Some(1_790_000_003_000));
    assert_eq!(by_id["3"].sort_time_quality, "approximate");

    assert_eq!(by_id["4"].sort_time_tier, "reliable_index_time");
    assert_eq!(by_id["4"].sort_time_ms, Some(1_790_000_004_000));
    assert_eq!(by_id["4"].sort_time_quality, "approximate");

    assert_eq!(by_id["5"].sort_time_tier, "sort_modified");
    assert_eq!(by_id["5"].sort_time_source.as_deref(), Some("items.mtime"));
    assert_eq!(by_id["5"].sort_time_quality, "approximate");

    assert_eq!(by_id["6"].sort_time_tier, "migration_time");
    assert_eq!(by_id["6"].sort_time_ms, Some(1_798_790_000_000));
    assert_eq!(
        by_id["6"].sort_time_source.as_deref(),
        Some("migration_clock")
    );
    assert_eq!(by_id["6"].sort_time_quality, "approximate");
    // Display minutes follow each exact six-tier source/fallback, not allocator issue time.
    for d in by_id.values() {
        let (_, minute, _) =
            console_memory_v2::parse_display_id(d.new_display_id.as_deref().unwrap()).unwrap();
        let ts = d.sort_time_ms.unwrap();
        let expected = chrono::DateTime::from_timestamp_millis(ts)
            .unwrap()
            .with_timezone(&chrono::FixedOffset::east_opt(8 * 3600).unwrap())
            .format("%Y%m%d%H%M")
            .to_string();
        assert_eq!(minute, expected, "source row {}", d.old_id);
        let (vr,cm):(String,String)=store.core().query_row("SELECT version_display_id,commit_display_id FROM migration_source_keys WHERE source_db=?1 AND reserved_internal_id=?2",rusqlite::params!["synthetic-id03.db",d.new_internal_id.unwrap()],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        let (vp, vm, _) = console_memory_v2::parse_display_id(&vr).unwrap();
        let (cp, _, _) = console_memory_v2::parse_display_id(&cm).unwrap();
        assert_eq!(vp, console_memory_v2::Prefix::Vr);
        assert_eq!(vm, expected);
        assert_eq!(cp, console_memory_v2::Prefix::Cm);
        let issued_at: i64 = store
            .core()
            .query_row(
                "SELECT issued_at_ms FROM issued_ids WHERE internal_id=?1",
                [d.new_internal_id.unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        if d.old_id == "1" {
            assert!(issued_at > ts);
        }
    }

    let report = reconcile_legacy_migration(&store, &legacy_path, "synthetic-id03.db").unwrap();
    assert!(report.all_accounted_for);
    assert_eq!(report.total_source_rows, 6);
    assert_eq!(report.total_accounted_rows, 6);
}

#[test]
fn mg02_full_tracked_schema_migration_refs_versions_links_and_reconcile() {
    let tmp = TempDir::new().unwrap();
    let legacy_path = tmp.path().join("synthetic-full.db");
    let conn = create_full_tracked_legacy_schema(&legacy_path);

    // items: LT (#1), duplicate LT (#2 -> merged into #1), HO (#3), archived LT (#4)
    conn.execute(
        "INSERT INTO items (id, rel, title, category, body, status, indexed_at, agent_key, workspace_key, created_at)
         VALUES (1, 'lt1', 'Core Rule', 'rule', 'See also mem:3 and tx:101', 'active', 1790000100000, 'm1', 'ws1', 1790000050000)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO items (id, rel, title, category, body, status, indexed_at, agent_key, workspace_key, created_at)
         VALUES (2, 'lt2', 'Core Rule Dup', 'rule', 'Duplicate of item #1', 'active', 1790000100000, 'm1', 'ws1', 1790000060000)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO items (id, rel, title, category, body, status, indexed_at, agent_key, workspace_key, domain, created_at)
         VALUES (3, 'ho3', 'Handover Note', 'handover', 'Follow up on item #1 and [#1]', 'active', 1790000110000, 'm1', 'ws1', 'handover', 1790000070000)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO items (id, rel, title, category, body, status, indexed_at, agent_key, workspace_key, created_at)
         VALUES (4, 'lt4', 'Old Obsolete', 'rule', 'Legacy note', 'archived', 1790000120000, 'm1', 'ws1', 1790000080000)",
        [],
    )
    .unwrap();

    // item_history
    conn.execute(
        "INSERT INTO item_history (item_id, version, action, actor, reason, title, body, archived_at)
         VALUES (1, 1, 'update', 'm1', 'initial', 'Core Rule v1', 'original text', 1790000040000)",
        [],
    )
    .unwrap();

    // memos + memos_history
    conn.execute(
        "INSERT INTO memos (id, topic, content, source_item_id, created_at, owner_agent)
         VALUES (10, 'Short Memo', 'Remember item #1', 1, 1790000090000, 'm1')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO memos_history (memo_id, version, topic, content, status, archived_at, reason)
         VALUES (10, 1, 'Short Memo', 'Old memo text', 'active', 1790000085000, 'edit')",
        [],
    )
    .unwrap();

    // resident entries
    conn.execute(
        "INSERT INTO entries (id, workspace_key, agent_key, text, created_at)
         VALUES ('pm-1', 'ws1', 'm1', 'Always keep synthetic tests isolated', 1790000030000)",
        [],
    )
    .unwrap();

    // event_anchors (parent + child)
    conn.execute(
        "INSERT INTO event_anchors (id, title, owner_agent_id, workspace_key, last_active_at, first_ts, last_ts, created_at, updated_at)
         VALUES ('evt_root', 'Root Event', 'm1', 'ws1', 1790000100000, 1790000010000, 1790000100000, 1790000010000, 1790000100000)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO event_anchors (id, title, owner_agent_id, workspace_key, parent_event_id, last_active_at, first_ts, last_ts, created_at, updated_at)
         VALUES ('evt_child', 'Child Event', 'm1', 'ws1', 'evt_root', 1790000105000, 1790000020000, 1790000105000, 1790000020000, 1790000105000)",
        [],
    )
    .unwrap();

    // episodic_items
    conn.execute(
        "INSERT INTO episodic_items (id, owner_agent_id, workspace_key, event_id, title, body, source_tx_refs_json, created_at, updated_at)
         VALUES (20, 'm1', 'ws1', 'evt_child', 'Ep1', 'Discussed item #1', '[101]', 1790000130000, 1790000130000)",
        [],
    )
    .unwrap();

    // transcript_messages: one raw (before activation), one active (after activation), containing "item #1" which MUST NOT be rewritten!
    let raw_tx_body = "Original speech referencing item #1 and tx:101 MUST stay verbatim!";
    conn.execute(
        "INSERT INTO transcript_messages (id, session_key, host, agent_id, session_id, workspace_key, msg_seq, msg_uid, role, body, body_sha256, ts_ms, status, ingested_at)
         VALUES (101, 'sk1', 'codex', 'm1', 's1', 'ws1', 1, 'u1', 'user', ?1, 'h1', ?2, 'active', ?2)",
        rusqlite::params![raw_tx_body, FORMAL_ACTIVATION_BEIJING_MS - 10_000],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO transcript_messages (id, session_key, host, agent_id, session_id, workspace_key, msg_seq, msg_uid, role, body, body_sha256, ts_ms, status, ingested_at)
         VALUES (102, 'sk1', 'codex', 'm1', 's1', 'ws1', 2, 'u2', 'assistant', 'Post-activation reply', 'h2', ?1, 'active', ?1)",
        rusqlite::params![FORMAL_ACTIVATION_BEIJING_MS + 10_000],
    )
    .unwrap();

    // links (1 resolved, 1 dangling to non-existent item 999)
    conn.execute(
        "INSERT INTO links (src, dst, kind, created_at) VALUES (1, 3, 'relates', 1790000140000)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO links (src, dst, kind, created_at) VALUES (1, 999, 'broken', 1790000140000)",
        [],
    )
    .unwrap();
    conn.execute("INSERT INTO event_links (event_id, target_kind, target_id, created_at) VALUES ('evt_root', 'item', '1', 1790000140000)", []).unwrap();
    conn.execute(
        "INSERT INTO transcript_refs (item_id, tx_id, session_key, msg_uid, role, stance, event_ts_ms, created_at)
         VALUES (1, 101, 'sk1', 'u1', 'user', 'fact', 1790000050000, 1790000140000)",
        [],
    )
    .unwrap();
    drop(conn);

    let data_root = tmp.path().join("v2-data");
    let anchor_dir = tmp.path().join("v2-anchor");
    let mut store = MemoryStore::open_with_anchor(
        &data_root,
        &anchor_dir,
        std::sync::Arc::new(console_memory_v2::SystemClock),
    )
    .unwrap();

    let mut policy = MigrationPolicy {
        source_db_label: "synthetic-full.db".into(),
        batch_size: 3,
        default_member: "m1".into(),
        default_workspace: "ws1".into(),
        migration_now_ms: 1_798_790_000_000,
        rewrite_body_refs: true,
        ..Default::default()
    };
    policy
        .merge_targets
        .insert(("items".into(), "2".into()), ("items".into(), "1".into()));

    let outcome = migrate_legacy_sqlite(&mut store, &legacy_path, &policy).unwrap();
    assert_eq!(outcome.merged_count, 1);
    assert_eq!(outcome.archived_count, 1);
    assert_eq!(outcome.migrated_transcripts, 2);
    assert_eq!(outcome.migrated_versions, 2); // item_history + memos_history
    assert!(outcome.rewritten_body_refs >= 4); // mem:3, tx:101, item #1, [#1], etc.
    assert!(outcome.resolved_links >= 6);
    assert_eq!(outcome.dangling_links, 1);

    // Verify prefix assignments and body rewriting
    let disps = list_dispositions(&store, "synthetic-full.db").unwrap();
    let find_disp = |tbl: &str, old: &str| {
        disps
            .iter()
            .find(|d| d.source_table == tbl && d.old_id == old)
            .cloned()
            .unwrap()
    };
    let d_lt1 = find_disp("items", "1");
    let d_lt2 = find_disp("items", "2");
    let d_ho3 = find_disp("items", "3");
    let d_lt4 = find_disp("items", "4");
    let d_st10 = find_disp("memos", "10");
    let d_pm1 = find_disp("entries", "pm-1");
    let d_ev1 = find_disp("event_anchors", "evt_root");
    let d_ep20 = find_disp("episodic_items", "20");
    let d_tx101 = find_disp("transcript_messages", "101");

    assert!(d_lt1.new_display_id.as_deref().unwrap().starts_with("LT-"));
    assert_eq!(d_lt2.disposition, Disposition::Merged);
    assert_eq!(d_lt2.new_display_id, d_lt1.new_display_id);
    assert!(d_ho3.new_display_id.as_deref().unwrap().starts_with("HO-"));
    assert_eq!(d_lt4.disposition, Disposition::Archived);
    assert_eq!(d_lt4.target_status, "archived");
    assert!(d_st10.new_display_id.as_deref().unwrap().starts_with("ST-"));
    assert!(d_pm1.new_display_id.as_deref().unwrap().starts_with("PM-"));
    assert!(d_ev1.new_display_id.as_deref().unwrap().starts_with("EV-"));
    assert!(d_ep20.new_display_id.as_deref().unwrap().starts_with("EP-"));
    assert!(d_tx101
        .new_display_id
        .as_deref()
        .unwrap()
        .starts_with("TX-"));

    // Verify non-transcript body refs were rewritten to new display IDs
    let ho3_obj = store
        .get_object(d_ho3.new_internal_id.unwrap())
        .unwrap()
        .unwrap();
    let lt1_disp = d_lt1.new_display_id.as_deref().unwrap();
    let ho3_body = ho3_obj.body.as_deref().unwrap();
    assert!(
        ho3_body.contains(lt1_disp),
        "expected rewritten ref {lt1_disp} in {ho3_body}"
    );
    assert!(!ho3_body.contains("item #1"));

    // Verify transcript body was NEVER modified!
    let tx101_entry = store
        .get_transcript(d_tx101.new_internal_id.unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(tx101_entry.body.as_deref(), Some(raw_tx_body));

    // Verify full reconciliation report
    let report = reconcile_legacy_migration(&store, &legacy_path, "synthetic-full.db").unwrap();
    assert!(
        report.all_accounted_for,
        "missing: {:?}",
        report.missing_records
    );
    assert_eq!(report.total_source_rows, 11);
    assert_eq!(report.total_accounted_rows, 11);
    assert_eq!(report.merged_count, 1);
    assert_eq!(report.archived_count, 1);
    assert_eq!(report.migrated_versions_count, 2);
    assert_eq!(report.dangling_links_count, 1);
    assert!(report.audit_entries_count >= 11);
}

#[test]
fn mg02_batch_rollback_is_reversible_and_preserves_highwater() {
    let tmp = TempDir::new().unwrap();
    let legacy_path = tmp.path().join("synthetic-rollback.db");
    let conn = create_full_tracked_legacy_schema(&legacy_path);
    for i in 1..=4 {
        conn.execute(
            "INSERT INTO items (id, rel, title, category, body, indexed_at, created_at)
             VALUES (?1, ?2, ?3, 'rule', ?4, 1790000100000, 1790000000000 + ?1 * 1000)",
            rusqlite::params![i, format!("r{i}"), format!("Item {i}"), format!("Body {i}")],
        )
        .unwrap();
    }
    drop(conn);

    let data_root = tmp.path().join("v2-data");
    let anchor_dir = tmp.path().join("v2-anchor");
    let mut store = MemoryStore::open_with_anchor(
        &data_root,
        &anchor_dir,
        std::sync::Arc::new(console_memory_v2::SystemClock),
    )
    .unwrap();

    let policy = MigrationPolicy {
        source_db_label: "synthetic-rollback.db".into(),
        batch_size: 2,
        migration_now_ms: 1_798_790_000_000,
        ..Default::default()
    };
    let run1 = migrate_legacy_sqlite(&mut store, &legacy_path, &policy).unwrap();
    assert_eq!(run1.batches.len(), 2);

    let before_disps = list_dispositions(&store, "synthetic-rollback.db").unwrap();
    let old_batch2_ids: Vec<String> = before_disps
        .iter()
        .filter(|d| d.batch_id == run1.batches[1].batch_id)
        .filter_map(|d| d.new_display_id.clone())
        .collect();
    assert_eq!(old_batch2_ids.len(), 2);

    // Roll back batch 2
    let rb = rollback_batch(
        &mut store,
        run1.batches[1].batch_id,
        "synthetic verification rollback",
        1_798_790_005_000,
    )
    .unwrap();
    assert!(rb.highwater_preserved);
    assert_eq!(rb.deactivated_dispositions, 2);
    assert_eq!(rb.removed_id_mappings, 2);
    assert_eq!(rb.removed_content_objects, 2);

    // Reconcile immediately detects the 2 missing rows from rolled-back batch 2
    let mid_report =
        reconcile_legacy_migration(&store, &legacy_path, "synthetic-rollback.db").unwrap();
    assert!(!mid_report.all_accounted_for);
    assert_eq!(mid_report.missing_records.len(), 2);

    // Re-run migration: batch 1 replays idempotently, batch 2 gets fresh non-colliding IDs!
    let run2 = migrate_legacy_sqlite(&mut store, &legacy_path, &policy).unwrap();
    assert_eq!(run2.migrated_objects, 4);
    let after_disps = list_dispositions(&store, "synthetic-rollback.db").unwrap();
    for old_id in ["3", "4"] {
        let new_disp = after_disps
            .iter()
            .find(|d| d.old_id == old_id)
            .and_then(|d| d.new_display_id.clone())
            .unwrap();
        assert!(
            !old_batch2_ids.contains(&new_disp),
            "highwater must prevent reusing rolled-back ID {new_disp}"
        );
    }

    let final_report =
        reconcile_legacy_migration(&store, &legacy_path, "synthetic-rollback.db").unwrap();
    assert!(final_report.all_accounted_for);
    assert_eq!(final_report.total_accounted_rows, 4);
}
