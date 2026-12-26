use chrono::TimeZone;
use console_memory::db::open_sqlite;
use console_memory::episodic::{
    cleanup_orphan_event_links, insert_episodic_item, link_event_target,
    list_active_events_for_extract, query_episodic_items, tick_event_dormancy,
    touch_event_active, upsert_event_anchor, EpisodicItemInput, EventAnchorInput,
};
use console_memory::lifecycle::LifecycleCfg;
use console_memory::recall_config::{clean_input_for_recall, load_dynamic_stopwords, RecallConfig};
use console_memory::transcript::{apply_extract_task, open_transcript_sqlite};
use rusqlite::{params, Connection};
use serde_json::json;
use std::collections::BTreeSet;
use std::fs;
use tempfile::TempDir;

#[test]
fn legacy_mem_db_upgrades_losslessly_with_new_tables() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("mem.db");

    // Simulate a legacy mem.db containing only the original items & vectors tables and a row.
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE items (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              rel TEXT NOT NULL UNIQUE,
              title TEXT NOT NULL,
              category TEXT NOT NULL,
              status TEXT NOT NULL DEFAULT 'active',
              version INTEGER NOT NULL DEFAULT 1,
              indexed_at INTEGER NOT NULL
            );
            CREATE TABLE vectors (
              item_id INTEGER PRIMARY KEY,
              dim INTEGER NOT NULL,
              vec BLOB NOT NULL,
              text_hash TEXT
            );
            INSERT INTO items (rel, title, category, status, version, indexed_at)
            VALUES ('legacy://1', 'Legacy Entry', 'pool', 'active', 1, 1700000000000);
            INSERT INTO vectors (item_id, dim, vec, text_hash)
            VALUES (1, 2, X'0000000000000000', 'abc');
            "#,
        )
        .unwrap();
    }

    // Reopen through open_sqlite to trigger additive schema creation.
    let conn = open_sqlite(&db_path).unwrap();

    // Legacy rows remain intact and unbackfilled.
    let item_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
        .unwrap();
    let vec_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM vectors", [], |r| r.get(0))
        .unwrap();
    assert_eq!(item_count, 1);
    assert_eq!(vec_count, 1);

    // All 4 new tables exist and are empty.
    for table in [
        "event_anchors",
        "event_links",
        "episodic_items",
        "episodic_vectors",
    ] {
        let exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
                params![table],
                |r| r.get(0),
            )
            .unwrap();
        assert!(exists, "expected table {table} to exist after migration");
        let cnt: i64 = conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(cnt, 0, "expected {table} to start empty (no legacy backfill)");
    }
}

#[test]
fn dynamic_stopwords_and_strip_patterns_work_end_to_end() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("office")).unwrap();
    fs::create_dir_all(root.join("desktop")).unwrap();
    fs::create_dir_all(root.join("control")).unwrap();

    fs::write(
        root.join("office/address.json"),
        json!({ "term": "Chief" }).to_string(),
    )
    .unwrap();
    fs::write(
        root.join("desktop/member-profiles.json"),
        json!({ "m1": { "nick": "ProfileNick" } }).to_string(),
    )
    .unwrap();
    fs::write(
        root.join("control/agents.json"),
        json!({
            "agents": {
                "agent_a": { "id": "agent_a", "nick": "AgentANick", "hostName": "HostA" }
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        root.join("office/members.json"),
        json!({
            "members": {
                "member_b": { "id": "member_b", "name": "MemberBName", "nick": "MemberBNick" }
            }
        })
        .to_string(),
    )
    .unwrap();

    let extra_path = root.join("extra-stopwords.txt");
    fs::write(&extra_path, "# comment\nCustomStop\n").unwrap();

    let sw = load_dynamic_stopwords(root, extra_path.to_str());
    for term in [
        "chief",
        "profilenick",
        "agent_a",
        "agentanick",
        "member_b",
        "memberbname",
        "memberbnick",
        "customstop",
    ] {
        assert!(sw.contains(term), "missing {term} in {sw:?}");
    }

    let cfg = RecallConfig::from_value(&json!({
        "stripPatterns": ["<meta>.*?</meta>", "TEMP_NOISE"],
        "ultraRareDfRatio": 0.006,
        "ultraRareMinDf": 5,
    }));
    assert_eq!(cfg.ultra_rare_max_df(100), 5);
    assert_eq!(cfg.ultra_rare_max_df(2000), 12);

    let cleaned = clean_input_for_recall(
        r#"查看 <image name="ui.png" path="D:\logs\ui.png"> /opt/app/cache.json TEMP_NOISE 报错"#,
        &["TEMP_NOISE".to_string()],
    );
    assert_eq!(cleaned, "查看 报错");
}

fn setup_extract_fixture() -> (TempDir, Connection, Connection, i64, i64, i64) {
    let tmp = TempDir::new().unwrap();
    let mdb = open_sqlite(&tmp.path().join("mem.db")).unwrap();
    let tdb = open_transcript_sqlite(&tmp.path().join("transcript.db")).unwrap();
    let now = 1_700_000_000_000i64;

    tdb.execute(
        "INSERT INTO transcript_sessions (session_key, host, agent_id, session_id, workspace_key, workspace_raw, created_at, updated_at)
         VALUES ('codex:s1', 'codex', 'a1', 's1', 'repo-alpha', 'repo-alpha', ?, ?)",
        params![now, now],
    )
    .unwrap();
    tdb.execute(
        "INSERT INTO transcript_messages (session_key, host, agent_id, session_id, workspace_key, msg_seq, msg_uid, role, body, body_sha256, ts_ms, status, ingested_at)
         VALUES ('codex:s1', 'codex', 'a1', 's1', 'repo-alpha', 1, 'u1', 'user', '修复了编译超时问题', 'h1', ?, 'active', ?)",
        params![now, now],
    )
    .unwrap();
    let tx_user_alpha = tdb.last_insert_rowid();

    tdb.execute(
        "INSERT INTO transcript_messages (session_key, host, agent_id, session_id, workspace_key, msg_seq, msg_uid, role, body, body_sha256, ts_ms, status, ingested_at)
         VALUES ('codex:s1', 'codex', 'a1', 's1', 'repo-alpha', 2, 'a1', 'assistant', '已确认构建通过', 'h2', ?, 'active', ?)",
        params![now + 1000, now + 1000],
    )
    .unwrap();
    let tx_asst_alpha = tdb.last_insert_rowid();

    // The extractor joins messages to non-deleted sessions. Exercise a real
    // cross-workspace source rather than an orphaned message.
    tdb.execute(
        "INSERT INTO transcript_sessions (session_key, host, agent_id, session_id, workspace_key, workspace_raw, created_at, updated_at)
         VALUES ('codex:s2', 'codex', 'a1', 's2', 'repo-beta', 'repo-beta', ?, ?)",
        params![now, now],
    ).unwrap();
    tdb.execute(
        "INSERT INTO transcript_messages (session_key, host, agent_id, session_id, workspace_key, msg_seq, msg_uid, role, body, body_sha256, ts_ms, status, ingested_at)
         VALUES ('codex:s2', 'codex', 'a1', 's2', 'repo-beta', 1, 'u2', 'user', '其他仓库的消息', 'h3', ?, 'active', ?)",
        params![now + 2000, now + 2000],
    )
    .unwrap();
    let tx_user_beta = tdb.last_insert_rowid();

    (tmp, mdb, tdb, tx_user_alpha, tx_asst_alpha, tx_user_beta)
}

fn insert_extract_task(mdb: &Connection, task_id: &str, tx_ids: &[i64]) {
    let now = 1_700_000_000_000i64;
    let cands: Vec<_> = tx_ids.iter().map(|id| json!({ "txId": id })).collect();
    mdb.execute(
        "INSERT INTO maint_tasks (id, kind, state, candidates, total, lease_owner, lease_token, created_at, updated_at)
         VALUES (?, 'extract', 'pending_apply', ?, ?, 'maintainer', 'tok', ?, ?)",
        params![task_id, serde_json::to_string(&cands).unwrap(), tx_ids.len() as i64, now, now],
    )
    .unwrap();
}

#[test]
fn maint_apply_extract_backward_compat_and_dot_contract() {
    let (_tmp, mdb, tdb, tx_user_alpha, tx_asst_alpha, tx_user_beta) = setup_extract_fixture();

    // 1. Legacy Extract client (no events / episodics keys) succeeds cleanly.
    insert_extract_task(&mdb, "t_legacy", &[tx_user_alpha]);
    let legacy_res = apply_extract_task(
        &mdb,
        &tdb,
        "t_legacy",
        Some("maintainer"),
        Some(&json!({
            "entries": [{
                "action": "write",
                "stance": "fact",
                "eventKind": "fact",
                "body": "legacy entry without events",
                "sourceTxIds": [tx_user_alpha]
            }]
        })),
        Some("tok"),
    );
    assert_eq!(legacy_res["ok"], json!(true));
    assert_eq!(legacy_res["writtenIds"].as_array().unwrap().len(), 1);

    // 2. Shared event anchor rejects private/emotional cues atomically.
    insert_extract_task(&mdb, "t_bad_shared_cue", &[tx_user_alpha]);
    let bad_cue = apply_extract_task(
        &mdb,
        &tdb,
        "t_bad_shared_cue",
        Some("maintainer"),
        Some(&json!({
            "entries": [],
            "events": [{
                "id": "evt_bad",
                "title": "发布复盘",
                "scope": "shared",
                "cues": ["焦虑"]
            }]
        })),
        Some("tok"),
    );
    assert_eq!(bad_cue["ok"], json!(false));
    assert_eq!(bad_cue["code"], json!("shared-event-private-cue"));

    // 3. Shared event anchor cannot set parentEventId (one-way personal -> shared only).
    insert_extract_task(&mdb, "t_bad_parent", &[tx_user_alpha]);
    let bad_parent = apply_extract_task(
        &mdb,
        &tdb,
        "t_bad_parent",
        Some("maintainer"),
        Some(&json!({
            "entries": [],
            "events": [
                { "id": "evt_p1", "title": "个人记录", "scope": "personal", "ownerAgentId": "a1", "cues": ["回忆"] },
                { "id": "evt_s1", "title": "公共任务", "scope": "shared", "parentEventId": "evt_p1", "cues": ["编译"] }
            ]
        })),
        Some("tok"),
    );
    assert_eq!(bad_parent["ok"], json!(false));
    assert_eq!(bad_parent["code"], json!("invalid-event-link"));

    // 4. Cross-workspace sourceTxRefs rejected for episodic items.
    insert_extract_task(&mdb, "t_bad_ws", &[tx_user_alpha, tx_user_beta]);
    let bad_ws = apply_extract_task(
        &mdb,
        &tdb,
        "t_bad_ws",
        Some("maintainer"),
        Some(&json!({
            "entries": [],
            "episodics": [{
                "ownerAgentId": "a1",
                "visibility": "shared_read",
                "workspace": "repo-alpha",
                "title": "跨区引用",
                "body": "should fail",
                "cues": [],
                "sourceTxRefs": [tx_user_beta],
                "emotionSource": "none"
            }]
        })),
        Some("tok"),
    );
    assert_eq!(bad_ws["ok"], json!(false));
    assert_eq!(bad_ws["code"], json!("invalid-workspace"));

    // 5. emotionSource=recorded without user/first-party evidence rejected.
    insert_extract_task(&mdb, "t_bad_emo", &[tx_asst_alpha]);
    let bad_emo = apply_extract_task(
        &mdb,
        &tdb,
        "t_bad_emo",
        Some("maintainer"),
        Some(&json!({
            "entries": [],
            "episodics": [{
                "ownerAgentId": "a1",
                "visibility": "shared_read",
                "workspace": "repo-alpha",
                "title": "伪造记录情绪",
                "body": "assistant-only ref",
                "cues": [],
                "sourceTxRefs": [tx_asst_alpha],
                "emotionSource": "recorded"
            }]
        })),
        Some("tok"),
    );
    assert_eq!(bad_emo["ok"], json!(false));
    assert_eq!(bad_emo["code"], json!("invalid-emotion-source"));

    // 6. Episodic item cannot link directly onto a scope=shared event anchor.
    insert_extract_task(&mdb, "t_bad_shared_link", &[tx_user_alpha]);
    let bad_link = apply_extract_task(
        &mdb,
        &tdb,
        "t_bad_shared_link",
        Some("maintainer"),
        Some(&json!({
            "entries": [],
            "events": [{ "id": "evt_shared_only", "title": "编译优化", "scope": "shared", "cues": ["超时"] }],
            "episodics": [{
                "ownerAgentId": "a1",
                "visibility": "private_only",
                "workspace": "repo-alpha",
                "eventId": "evt_shared_only",
                "title": "私密笔记",
                "body": "must not attach to shared event",
                "cues": [],
                "sourceTxRefs": [tx_user_alpha],
                "emotionSource": "none"
            }]
        })),
        Some("tok"),
    );
    assert_eq!(bad_link["ok"], json!(false));
    assert_eq!(bad_link["code"], json!("shared-event-private-cue"));

    // 7. Valid batch: shared event + personal event (parent -> shared) + pool entry + private_only & shared_read episodics.
    insert_extract_task(&mdb, "t_good_full", &[tx_user_alpha, tx_asst_alpha]);
    let ok_res = apply_extract_task(
        &mdb,
        &tdb,
        "t_good_full",
        Some("maintainer"),
        Some(&json!({
            "entries": [{
                "action": "write",
                "stance": "decision",
                "eventKind": "fact",
                "eventId": "evt_shared_ok",
                "body": "确认构建超时已修复",
                "sourceTxIds": [tx_user_alpha]
            }],
            "events": [
                {
                    "id": "evt_shared_ok",
                    "title": "构建超时修复",
                    "scope": "shared",
                    "cues": ["超时", "编译"]
                },
                {
                    "id": "evt_personal_ok",
                    "title": "排查过程回顾",
                    "scope": "personal",
                    "ownerAgentId": "a1",
                    "parentEventId": "evt_shared_ok",
                    "cues": ["耐心", "夜谈"]
                }
            ],
            "episodics": [
                {
                    "ownerAgentId": "a1",
                    "visibility": "shared_read",
                    "workspace": "repo-alpha",
                    "eventId": "evt_personal_ok",
                    "title": "一起定位超时",
                    "body": "配合顺畅",
                    "cues": ["定位"],
                    "sourceTxRefs": [tx_user_alpha],
                    "emotionSource": "recorded",
                    "emotionSnapshot": { "label": "calm" }
                },
                {
                    "ownerAgentId": "a1",
                    "visibility": "private_only",
                    "workspace": "repo-alpha",
                    "eventId": "evt_personal_ok",
                    "title": "仅自己可见",
                    "body": "私密感想",
                    "cues": ["私密"],
                    "sourceTxRefs": [tx_asst_alpha],
                    "emotionSource": "inferred",
                    "emotionSnapshot": { "label": "reflective" }
                }
            ]
        })),
        Some("tok"),
    );
    assert_eq!(ok_res["ok"], json!(true), "unexpected error: {ok_res}");
    assert_eq!(ok_res["eventIds"].as_array().unwrap().len(), 2);
    assert_eq!(ok_res["episodicIds"].as_array().unwrap().len(), 2);

    // Visibility checks:
    // - owner sees both shared_read and private_only
    let a1_all = query_episodic_items(&mdb, "a1", None, false, 10);
    assert_eq!(a1_all.len(), 2);
    // - other viewer sees 0 by default
    let a2_default = query_episodic_items(&mdb, "a2", None, false, 10);
    assert_eq!(a2_default.len(), 0);
    // - other viewer with include_others=true sees shared_read ONLY (private_only is never leaked)
    let a2_cross = query_episodic_items(&mdb, "a2", None, true, 10);
    assert_eq!(a2_cross.len(), 1);
    assert_eq!(a2_cross[0].visibility, "shared_read");
    // - other viewer explicitly targeting owner=a1 still cannot see private_only
    let a2_target = query_episodic_items(&mdb, "a2", Some("a1"), true, 10);
    assert_eq!(a2_target.len(), 1);
    assert_eq!(a2_target[0].visibility, "shared_read");
}

#[test]
fn dormancy_transition_and_orphan_cleanup_work_together() {
    let tmp = TempDir::new().unwrap();
    let mdb = open_sqlite(&tmp.path().join("mem.db")).unwrap();
    let tdb = open_transcript_sqlite(&tmp.path().join("transcript.db")).unwrap();
    let start = chrono::Local
        .with_ymd_and_hms(2026, 2, 1, 0, 0, 0)
        .single()
        .unwrap()
        .timestamp_millis();

    let ev_shared = upsert_event_anchor(
        &mdb,
        &EventAnchorInput {
            id: Some("evt_decay".into()),
            title: "稳定性观测".into(),
            scope: "shared".into(),
            owner_agent_id: String::new(),
            workspace_key: "ws".into(),
            parent_event_id: None,
            cues: vec!["观测".into()],
            heat_pct: 60.0,
            event_ts: start,
        },
        start,
    )
    .unwrap();
    let ev_personal = upsert_event_anchor(
        &mdb,
        &EventAnchorInput {
            id: Some("evt_decay_p".into()),
            title: "个人观测记录".into(),
            scope: "personal".into(),
            owner_agent_id: "a1".into(),
            workspace_key: "ws".into(),
            parent_event_id: Some(ev_shared.clone()),
            cues: vec!["记录".into()],
            heat_pct: 60.0,
            event_ts: start,
        },
        start,
    )
    .unwrap();

    // Direct episodic -> shared link must be rejected.
    assert!(insert_episodic_item(
        &mdb,
        &EpisodicItemInput {
            owner_agent_id: "a1".into(),
            visibility: "shared_read".into(),
            workspace_key: "ws".into(),
            event_id: Some(ev_shared.clone()),
            title: "bad".into(),
            body: "bad".into(),
            cues: vec![],
            source_tx_refs: vec![],
            emotion_source: "none".into(),
            emotion_snapshot: None,
        },
        start,
    )
    .is_err());

    // Valid episodic -> personal link + orphan transcript link.
    let epi_id = insert_episodic_item(
        &mdb,
        &EpisodicItemInput {
            owner_agent_id: "a1".into(),
            visibility: "shared_read".into(),
            workspace_key: "ws".into(),
            event_id: Some(ev_personal),
            title: "good".into(),
            body: "good".into(),
            cues: vec![],
            source_tx_refs: vec![],
            emotion_source: "none".into(),
            emotion_snapshot: None,
        },
        start,
    )
    .unwrap();
    assert!(epi_id > 0);
    link_event_target(&mdb, &ev_shared, "transcript", "404040", start).unwrap();

    let report = cleanup_orphan_event_links(&mdb, Some(&tdb));
    assert_eq!(report.removed_transcripts, 1);

    // 100 calendar days with only 1 active hour -> stays active (no 30-day hard cutoff).
    let far_future = start + 100 * 24 * 3600 * 1000;
    mdb.execute(
        "INSERT INTO events (ts, type, payload) VALUES (?, 'read', '{}')",
        params![start + 3600 * 1000],
    )
    .unwrap();
    let cfg = LifecycleCfg::default();
    let workspaces = BTreeSet::from(["ws".to_string()]);
    let owners = BTreeSet::from([("ws".to_string(), "a1".to_string())]);
    assert_eq!(tick_event_dormancy(&mdb, far_future, &cfg).transitioned, 0);
    assert_eq!(
        list_active_events_for_extract(&mdb, &workspaces, &owners, 10).len(),
        2
    );

    // Add 120 distinct active hours -> transitions both anchors to dormant.
    for h in 2..=120 {
        mdb.execute(
            "INSERT INTO events (ts, type, payload) VALUES (?, 'read', '{}')",
            params![start + h * 3600 * 1000],
        )
        .unwrap();
    }
    assert_eq!(tick_event_dormancy(&mdb, far_future, &cfg).transitioned, 2);
    assert_eq!(
        list_active_events_for_extract(&mdb, &workspaces, &owners, 10).len(),
        0
    );

    // Reactivate shared anchor.
    touch_event_active(&mdb, &ev_shared, far_future + 1000, 60.0).unwrap();
    assert_eq!(
        list_active_events_for_extract(&mdb, &workspaces, &owners, 10).len(),
        1
    );
}
