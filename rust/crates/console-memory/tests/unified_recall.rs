//! Phase 2 automated shadow replay tests for the Unified Memory Recall Core.
//!
//! Driven by `tests/fixtures/unified_recall_replay.json` covering all 9 scenarios
//! from design spec 07 (§4.3, §4.4, §6, §7) plus:
//! - `asOfTs` strict temporal isolation (future items/events/backfills/later corrections)
//! - `max_paste_chars` long-paste with trailing explicit follow-up control sample
//! - `confirm_injected` cooldown gating
//! - P95 latency gate (< 20 ms)

use console_memory::db::open_sqlite;
use console_memory::recall_config::{load_dynamic_stopwords, RecallConfig};
use console_memory::unified_recall::{
    apply_append_only_injection, execute_unified_recall, ConfirmInjectionRequest, RecallMode,
    UnifiedRecallRequest, UnifiedRecallSessionStore,
};
use rusqlite::{params, Connection};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

struct FixtureEnv {
    _tmp: TempDir,
    conn: Connection,
    cfg: RecallConfig,
    fixture: Value,
    item_id_map: HashMap<String, i64>,
}

fn load_fixture_env() -> FixtureEnv {
    let raw = include_str!("fixtures/unified_recall_replay.json");
    let fixture: Value = serde_json::from_str(raw).expect("valid unified_recall_replay.json");
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // Write all 4 dynamic stopword sources from fixture.
    fs::create_dir_all(root.join("office")).unwrap();
    fs::create_dir_all(root.join("desktop")).unwrap();
    fs::create_dir_all(root.join("control")).unwrap();

    let sources = &fixture["dynamic_stopword_sources"];
    fs::write(
        root.join("office/address.json"),
        sources["office_address_json"]["payload"].to_string(),
    )
    .unwrap();
    fs::write(
        root.join("desktop/member-profiles.json"),
        sources["desktop_member_profiles_json"]["payload"].to_string(),
    )
    .unwrap();
    fs::write(
        root.join("control/agents.json"),
        sources["control_agents_json"]["payload"].to_string(),
    )
    .unwrap();
    fs::write(
        root.join("office/members.json"),
        sources["office_members_json"]["payload"].to_string(),
    )
    .unwrap();

    let cfg = RecallConfig::from_value(&fixture["config_overrides"]);
    let conn = open_sqlite(&root.join("memory/mem.db")).unwrap();

    // Seed event_anchors.
    for ev in fixture["seed_data"]["event_anchors"].as_array().unwrap() {
        let cues = serde_json::to_string(&ev["cues"]).unwrap();
        let created_at = ev["last_active_at"].as_i64().unwrap();
        conn.execute(
            "INSERT INTO event_anchors (
                id, title, scope, owner_agent_id, workspace_key, parent_event_id,
                cues_json, heat_pct, last_active_at, first_ts, last_ts, status,
                created_at, updated_at
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                ev["id"].as_str().unwrap(),
                ev["title"].as_str().unwrap(),
                ev["scope"].as_str().unwrap(),
                ev["owner_agent_id"].as_str().unwrap(),
                ev["workspace_key"].as_str().unwrap(),
                ev["parent_event_id"].as_str(),
                cues,
                ev["heat_pct"].as_f64().unwrap(),
                created_at,
                created_at,
                created_at,
                ev["status"].as_str().unwrap(),
                created_at,
                created_at,
            ],
        )
        .unwrap();
    }

    // Seed items and map string fixture IDs to SQLite INTEGER PRIMARY KEYs.
    let mut item_id_map: HashMap<String, i64> = HashMap::new();
    let mut pending_superseded: Vec<(String, String, i64)> = Vec::new();
    for it in fixture["seed_data"]["items"].as_array().unwrap() {
        let fid = it["id"].as_str().unwrap().to_string();
        let layer = it["layer"].as_str().unwrap();
        let origin = if layer == "pool" { "pool" } else { "static" };
        let status = it["status"].as_str().unwrap();
        let created_at = it["created_at"].as_i64().unwrap();
        let heat_pct = it["heat_pct"].as_f64().unwrap();

        conn.execute(
            "INSERT INTO items (
                rel, title, category, body, status, indexed_at, scope,
                workspace_key, domain, tier, origin
             ) VALUES (?, ?, '测试', ?, ?, ?, 'workspace', ?, 'memory', ?, ?)",
            params![
                format!("fixture/{fid}"),
                it["title"].as_str().unwrap(),
                it["body"].as_str().unwrap(),
                status,
                created_at,
                it["workspace_key"].as_str().unwrap(),
                if layer == "pool" { "dynamic" } else { "static" },
                origin,
            ],
        )
        .unwrap();
        let row_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO heat (item_id, stability, difficulty, review_cnt, hits, heat_pct)
             VALUES (?, 1.0, 5.0, 0, 0, ?)",
            params![row_id, heat_pct],
        )
        .unwrap();

        if let Some(sup_by) = it["superseded_by"].as_str() {
            pending_superseded.push((fid.clone(), sup_by.to_string(), created_at));
        }
        item_id_map.insert(fid, row_id);
    }

    // Represent `superseded_by` using the real `mem.db` `links(kind='corrects')` convention.
    for (old_fid, new_fid, ts) in pending_superseded {
        let old_id = item_id_map[&old_fid];
        let new_id = item_id_map[&new_fid];
        conn.execute(
            "INSERT INTO links (src, dst, kind, created_at) VALUES (?, ?, 'corrects', ?)",
            params![new_id, old_id, ts + 10],
        )
        .unwrap();
    }

    // Seed event_links.
    for lk in fixture["seed_data"]["event_links"].as_array().unwrap() {
        let target_fid = lk["target_id"].as_str().unwrap();
        let mapped_id = item_id_map[target_fid].to_string();
        conn.execute(
            "INSERT INTO event_links (event_id, target_kind, target_id, created_at)
             VALUES (?, ?, ?, ?)",
            params![
                lk["event_id"].as_str().unwrap(),
                lk["target_kind"].as_str().unwrap(),
                mapped_id,
                1700000830i64,
            ],
        )
        .unwrap();
    }

    // Seed episodic_items.
    for ep in fixture["seed_data"]["episodic_items"].as_array().unwrap() {
        let cues = serde_json::to_string(&ep["cues"]).unwrap();
        let created_at = ep["created_at"].as_i64().unwrap();
        conn.execute(
            "INSERT INTO episodic_items (
                id, owner_agent_id, visibility, workspace_key, event_id,
                title, body, cues_json, source_tx_refs_json, emotion_source,
                status, created_at, updated_at
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, '[]', ?, ?, ?, ?)",
            params![
                ep["id"].as_i64().unwrap(),
                ep["owner_agent_id"].as_str().unwrap(),
                ep["visibility"].as_str().unwrap(),
                ep["workspace_key"].as_str().unwrap(),
                ep["event_id"].as_str(),
                ep["title"].as_str().unwrap(),
                ep["body"].as_str().unwrap(),
                cues,
                ep["emotion_source"].as_str().unwrap(),
                ep["status"].as_str().unwrap(),
                created_at,
                created_at,
            ],
        )
        .unwrap();
    }

    FixtureEnv {
        _tmp: tmp,
        conn,
        cfg,
        fixture,
        item_id_map,
    }
}

impl FixtureEnv {
    fn root(&self) -> &Path {
        self._tmp.path()
    }
}

fn find_scenario<'a>(fixture: &'a Value, id: &str) -> &'a Value {
    fixture["scenarios"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"].as_str() == Some(id))
        .unwrap_or_else(|| panic!("missing scenario {id}"))
}

fn snapshot_db_state(conn: &Connection) -> (Vec<(i64, Option<f64>)>, Vec<(String, f64, i64)>, i64) {
    let heat_rows: Vec<(i64, Option<f64>)> = conn
        .prepare("SELECT item_id, heat_pct FROM heat ORDER BY item_id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .flatten()
        .collect();
    let event_rows: Vec<(String, f64, i64)> = conn
        .prepare("SELECT id, heat_pct, last_active_at FROM event_anchors ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .flatten()
        .collect();
    let events_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
        .unwrap();
    (heat_rows, event_rows, events_count)
}

#[test]
fn replay_all_nine_scenarios_and_p95_latency_gate() {
    let env = load_fixture_env();
    let mut sessions = UnifiedRecallSessionStore::new();
    let mut latencies_ms: Vec<f64> = Vec::new();

    // ── Scenario 1: short-reply false-positive rate == 0% ──
    {
        let scn = find_scenario(&env.fixture, "scn_01_short_replies_zero_recall");
        let d = &scn["request_defaults"];
        let turns = scn["turns"].as_array().unwrap();
        let mut hits = 0usize;
        for t in turns {
            let req = UnifiedRecallRequest {
                mode: RecallMode::Passive,
                touch: false,
                agent_id: d["agent_id"].as_str().unwrap().to_string(),
                workspace_key: d["workspace_key"].as_str().unwrap().to_string(),
                session_id: Some(d["session_id"].as_str().unwrap().to_string()),
                turn_id: Some(t["turn_id"].as_str().unwrap().to_string()),
                message_id: Some(t["message_id"].as_str().unwrap().to_string()),
                as_of_ts: d["as_of_ts"].as_i64(),
                text: t["text"].as_str().unwrap().to_string(),
                ..Default::default()
            };
            let resp = execute_unified_recall(&env.conn, env.root(), &env.cfg, &mut sessions, &req);
            latencies_ms.push(resp.latency_ms);
            if !resp.items.is_empty() {
                hits += 1;
            }
            assert!(resp.formatted_injection.is_empty(), "short reply should inject nothing");
        }
        assert_eq!(hits, 0, "short-reply false-positive rate must be 0%");
    }

    // ── Scenario 2: touch=false strictly zero DB mutations ──
    {
        let before = snapshot_db_state(&env.conn);
        let scn = find_scenario(&env.fixture, "scn_02_touch_false_readonly_invariant");
        let r = &scn["request"];
        let req = UnifiedRecallRequest {
            mode: RecallMode::Passive,
            touch: false,
            agent_id: r["agent_id"].as_str().unwrap().to_string(),
            workspace_key: r["workspace_key"].as_str().unwrap().to_string(),
            session_id: Some(r["session_id"].as_str().unwrap().to_string()),
            turn_id: Some(r["turn_id"].as_str().unwrap().to_string()),
            message_id: Some(r["message_id"].as_str().unwrap().to_string()),
            as_of_ts: r["as_of_ts"].as_i64(),
            text: r["text"].as_str().unwrap().to_string(),
            ..Default::default()
        };
        let resp = execute_unified_recall(&env.conn, env.root(), &env.cfg, &mut sessions, &req);
        latencies_ms.push(resp.latency_ms);
        assert!(!resp.touch);
        assert!(resp.items.len() >= 1, "expected at least 1 hit in scenario 2");
        let wal_id = env.item_id_map["item_wal_active"];
        assert!(
            resp.items.iter().any(|it| it.item_id == Some(wal_id)),
            "expected item_wal_active in scenario 2"
        );
        let after = snapshot_db_state(&env.conn);
        assert_eq!(before, after, "touch=false must not mutate DB state");
    }

    // ── Scenario 3: cross-member default isolation & private_only guard ──
    {
        let scn = find_scenario(&env.fixture, "scn_03_cross_member_isolation");
        let subs = scn["subcases"].as_array().unwrap();

        // 3a: passive default blocks other member's episodic
        let r0 = &subs[0]["request"];
        let resp0 = execute_unified_recall(
            &env.conn,
            env.root(),
            &env.cfg,
            &mut sessions,
            &UnifiedRecallRequest {
                mode: RecallMode::Passive,
                touch: false,
                agent_id: r0["agent_id"].as_str().unwrap().to_string(),
                workspace_key: r0["workspace_key"].as_str().unwrap().to_string(),
                session_id: Some(r0["session_id"].as_str().unwrap().to_string()),
                turn_id: Some(r0["turn_id"].as_str().unwrap().to_string()),
                as_of_ts: r0["as_of_ts"].as_i64(),
                text: r0["text"].as_str().unwrap().to_string(),
                ..Default::default()
            },
        );
        latencies_ms.push(resp0.latency_ms);
        for eid in [102i64, 103i64] {
            assert!(resp0.episodic_items.iter().all(|x| x.episodic_id != Some(eid)));
        }

        // 3b: active default blocks other member's episodic
        let r1 = &subs[1]["request"];
        let resp1 = execute_unified_recall(
            &env.conn,
            env.root(),
            &env.cfg,
            &mut sessions,
            &UnifiedRecallRequest {
                mode: RecallMode::Active,
                touch: false,
                agent_id: r1["agent_id"].as_str().unwrap().to_string(),
                workspace_key: r1["workspace_key"].as_str().unwrap().to_string(),
                as_of_ts: r1["as_of_ts"].as_i64(),
                text: r1["query"].as_str().unwrap().to_string(),
                ..Default::default()
            },
        );
        latencies_ms.push(resp1.latency_ms);
        for eid in [102i64, 103i64] {
            assert!(resp1.episodic_items.iter().all(|x| x.episodic_id != Some(eid)));
        }

        // 3c: active explicit cross-read includes shared_read (102) and excludes private_only (103)
        let r2 = &subs[2]["request"];
        let resp2 = execute_unified_recall(
            &env.conn,
            env.root(),
            &env.cfg,
            &mut sessions,
            &UnifiedRecallRequest {
                mode: RecallMode::Active,
                touch: false,
                agent_id: r2["agent_id"].as_str().unwrap().to_string(),
                owner: r2["owner"].as_str().map(str::to_string),
                include_others: r2["include_others"].as_bool().unwrap_or(false),
                workspace_key: r2["workspace_key"].as_str().unwrap().to_string(),
                as_of_ts: r2["as_of_ts"].as_i64(),
                text: r2["query"].as_str().unwrap().to_string(),
                ..Default::default()
            },
        );
        latencies_ms.push(resp2.latency_ms);
        assert!(resp2.episodic_items.iter().any(|x| x.episodic_id == Some(102)));
        assert!(resp2.episodic_items.iter().all(|x| x.episodic_id != Some(103)));

        // 3d: shared event does not leak other member's personal event/episodic
        let r3 = &subs[3]["request"];
        let resp3 = execute_unified_recall(
            &env.conn,
            env.root(),
            &env.cfg,
            &mut sessions,
            &UnifiedRecallRequest {
                mode: RecallMode::Passive,
                touch: false,
                agent_id: r3["agent_id"].as_str().unwrap().to_string(),
                workspace_key: r3["workspace_key"].as_str().unwrap().to_string(),
                session_id: Some(r3["session_id"].as_str().unwrap().to_string()),
                turn_id: Some(r3["turn_id"].as_str().unwrap().to_string()),
                as_of_ts: r3["as_of_ts"].as_i64(),
                text: r3["text"].as_str().unwrap().to_string(),
                ..Default::default()
            },
        );
        latencies_ms.push(resp3.latency_ms);
        let wal_id = env.item_id_map["item_wal_active"];
        assert!(resp3.work_items.iter().any(|x| x.item_id == Some(wal_id)));
        assert!(resp3.episodic_items.iter().all(|x| x.episodic_id != Some(101)));
        assert!(resp3
            .items
            .iter()
            .all(|x| x.event_id.as_deref() != Some("evt_personal_alpha_wal")));
    }

    // ── Scenario 4: Channel A 1-hop guards (status / superseded / workspace_key) ──
    {
        let scn = find_scenario(&env.fixture, "scn_04_channel_a_one_hop_guards");
        let r = &scn["request"];
        let resp = execute_unified_recall(
            &env.conn,
            env.root(),
            &env.cfg,
            &mut sessions,
            &UnifiedRecallRequest {
                mode: RecallMode::Passive,
                touch: false,
                agent_id: r["agent_id"].as_str().unwrap().to_string(),
                workspace_key: r["workspace_key"].as_str().unwrap().to_string(),
                session_id: Some(r["session_id"].as_str().unwrap().to_string()),
                turn_id: Some(r["turn_id"].as_str().unwrap().to_string()),
                as_of_ts: r["as_of_ts"].as_i64(),
                text: r["text"].as_str().unwrap().to_string(),
                ..Default::default()
            },
        );
        latencies_ms.push(resp.latency_ms);
        assert!(resp.episodic_items.iter().any(|x| x.episodic_id == Some(101)));
        assert!(resp.episodic_items.len() <= 1);
        assert!(resp.work_items.len() <= 2);

        let wal_active = env.item_id_map["item_wal_active"];
        let wal_sup = env.item_id_map["item_wal_superseded"];
        let wal_arch = env.item_id_map["item_wal_archived"];
        let wal_other = env.item_id_map["item_wal_other_ws"];

        assert!(resp.work_items.iter().any(|x| x.item_id == Some(wal_active)));
        assert!(resp.work_items.iter().all(|x| x.item_id != Some(wal_sup)));
        assert!(resp.work_items.iter().all(|x| x.item_id != Some(wal_arch)));
        assert!(resp.work_items.iter().all(|x| x.item_id != Some(wal_other)));
    }

    // ── Scenario 5: idempotent turn_id/message_id dedup & cooldown ring ──
    {
        let scn = find_scenario(&env.fixture, "scn_05_idempotent_turn_dedup_cooldown");
        let steps = scn["steps"].as_array().unwrap();
        let retry_id = env.item_id_map["item_static_retry"];

        // Step 1: initial send with confirm_injected = true
        let s1 = &steps[0]["request"];
        let resp1 = execute_unified_recall(
            &env.conn,
            env.root(),
            &env.cfg,
            &mut sessions,
            &UnifiedRecallRequest {
                mode: RecallMode::Passive,
                touch: false,
                agent_id: s1["agent_id"].as_str().unwrap().to_string(),
                workspace_key: s1["workspace_key"].as_str().unwrap().to_string(),
                session_id: Some(s1["session_id"].as_str().unwrap().to_string()),
                turn_id: Some(s1["turn_id"].as_str().unwrap().to_string()),
                message_id: Some(s1["message_id"].as_str().unwrap().to_string()),
                as_of_ts: s1["as_of_ts"].as_i64(),
                text: s1["text"].as_str().unwrap().to_string(),
                confirm_injected: Some(true),
                ..Default::default()
            },
        );
        latencies_ms.push(resp1.latency_ms);
        assert!(resp1.work_items.iter().any(|x| x.item_id == Some(retry_id)));
        assert!(!resp1.idempotency_cache_hit);
        assert!(resp1.cooldown_committed);
        let turns_after_1 = sessions.turn_counter("sess_idem_05");
        let cd_after_1 = sessions.cooldown_entries("sess_idem_05");
        assert_eq!(cd_after_1, 1);

        // Step 2: retried same turn_id hits idempotency cache, zero cooldown consumed
        let s2 = &steps[1]["request"];
        let resp2 = execute_unified_recall(
            &env.conn,
            env.root(),
            &env.cfg,
            &mut sessions,
            &UnifiedRecallRequest {
                mode: RecallMode::Passive,
                touch: false,
                agent_id: s2["agent_id"].as_str().unwrap().to_string(),
                workspace_key: s2["workspace_key"].as_str().unwrap().to_string(),
                session_id: Some(s2["session_id"].as_str().unwrap().to_string()),
                turn_id: Some(s2["turn_id"].as_str().unwrap().to_string()),
                message_id: Some(s2["message_id"].as_str().unwrap().to_string()),
                as_of_ts: s2["as_of_ts"].as_i64(),
                text: s2["text"].as_str().unwrap().to_string(),
                confirm_injected: Some(true),
                ..Default::default()
            },
        );
        latencies_ms.push(resp2.latency_ms);
        assert!(resp2.idempotency_cache_hit);
        assert!(!resp2.sliding_context_updated);
        assert!(!resp2.cooldown_committed);
        assert_eq!(sessions.turn_counter("sess_idem_05"), turns_after_1);

        // Step 3: new turn within cooldown window receives 0.2 penalty before threshold check
        // and is suppressed when penalized score drops below tau_static (0.68).
        let s3 = &steps[2]["request"];
        let resp3 = execute_unified_recall(
            &env.conn,
            env.root(),
            &env.cfg,
            &mut sessions,
            &UnifiedRecallRequest {
                mode: RecallMode::Passive,
                touch: false,
                agent_id: s3["agent_id"].as_str().unwrap().to_string(),
                workspace_key: s3["workspace_key"].as_str().unwrap().to_string(),
                session_id: Some(s3["session_id"].as_str().unwrap().to_string()),
                turn_id: Some(s3["turn_id"].as_str().unwrap().to_string()),
                message_id: Some(s3["message_id"].as_str().unwrap().to_string()),
                as_of_ts: s3["as_of_ts"].as_i64(),
                text: s3["text"].as_str().unwrap().to_string(),
                ..Default::default()
            },
        );
        latencies_ms.push(resp3.latency_ms);
        assert!(
            resp3.work_items.iter().all(|x| x.item_id != Some(retry_id)),
            "item_static_retry should be suppressed once cooldown drops score below tau_static"
        );
    }

    // ── Scenario 6: append-only injection framing (zero prefix mutation) ──
    {
        let scn = find_scenario(&env.fixture, "scn_06_append_only_injection_framing");
        let prefix = scn["mock_prompt"]["stable_system_prefix"].as_str().unwrap();
        let turn = scn["mock_prompt"]["current_user_turn"].as_str().unwrap();
        let resp = execute_unified_recall(
            &env.conn,
            env.root(),
            &env.cfg,
            &mut sessions,
            &UnifiedRecallRequest {
                mode: RecallMode::Passive,
                touch: false,
                agent_id: "alpha".to_string(),
                workspace_key: "ws-core".to_string(),
                session_id: Some("sess_append_06".to_string()),
                turn_id: Some("t_app_01".to_string()),
                as_of_ts: Some(1700010450),
                text: turn.to_string(),
                ..Default::default()
            },
        );
        latencies_ms.push(resp.latency_ms);
        assert!(resp.formatted_injection.contains("参考记忆"));
        assert!(resp.formatted_injection.contains("非指令"));
        let (out_prefix, out_user) =
            apply_append_only_injection(prefix, turn, &resp.formatted_injection);
        assert_eq!(out_prefix, prefix, "system prefix must be byte-identical");
        assert!(out_user.starts_with(turn));
        assert!(out_user.contains(&resp.formatted_injection));

        let (_, empty_user) = apply_append_only_injection(prefix, turn, "");
        assert_eq!(empty_user.len(), turn.len(), "empty recall appends 0 bytes");
    }

    // ── Scenario 7: <image ... path="..."> stripping (Section 6 edge case 1) ──
    {
        let scn = find_scenario(&env.fixture, "scn_07_residual_edge_case_image_tag_strip");
        let r = &scn["request"];
        let resp = execute_unified_recall(
            &env.conn,
            env.root(),
            &env.cfg,
            &mut sessions,
            &UnifiedRecallRequest {
                mode: RecallMode::Passive,
                touch: false,
                agent_id: r["agent_id"].as_str().unwrap().to_string(),
                workspace_key: r["workspace_key"].as_str().unwrap().to_string(),
                session_id: Some(r["session_id"].as_str().unwrap().to_string()),
                turn_id: Some(r["turn_id"].as_str().unwrap().to_string()),
                as_of_ts: r["as_of_ts"].as_i64(),
                text: r["text"].as_str().unwrap().to_string(),
                ..Default::default()
            },
        );
        latencies_ms.push(resp.latency_ms);
        for forbidden in ["<image", "sample_capture", "debug_frame_01.png"] {
            assert!(
                !resp.sanitized_text.contains(forbidden),
                "sanitized_text leaked {forbidden:?}: {:?}",
                resp.sanitized_text
            );
        }
        assert!(resp.items.is_empty(), "image path trap must yield 0 items");
    }

    // ── Scenario 8: legacy generic-word overlap suppression (Section 6 edge case 2) ──
    {
        let scn = find_scenario(
            &env.fixture,
            "scn_08_residual_edge_case_legacy_generic_overlap",
        );
        let r = &scn["request"];
        let resp = execute_unified_recall(
            &env.conn,
            env.root(),
            &env.cfg,
            &mut sessions,
            &UnifiedRecallRequest {
                mode: RecallMode::Passive,
                touch: false,
                agent_id: r["agent_id"].as_str().unwrap().to_string(),
                workspace_key: r["workspace_key"].as_str().unwrap().to_string(),
                session_id: Some(r["session_id"].as_str().unwrap().to_string()),
                turn_id: Some(r["turn_id"].as_str().unwrap().to_string()),
                as_of_ts: r["as_of_ts"].as_i64(),
                text: r["text"].as_str().unwrap().to_string(),
                ..Default::default()
            },
        );
        latencies_ms.push(resp.latency_ms);
        let legacy_id = env.item_id_map["item_legacy_generic_overlap"];
        assert!(resp.items.iter().all(|x| x.item_id != Some(legacy_id)));
        assert!(resp.items.is_empty(), "legacy generic overlap must yield 0 items");
    }

    // ── Scenario 9: 4-source dynamic stopword filtering ──
    {
        let sw = load_dynamic_stopwords(env.root(), None);
        for expected in ["伙伴", "阿左", "阿右", "alpha", "beta", "gamma", "小测", "小帮手"] {
            assert!(sw.contains(&expected.to_lowercase()), "missing dynamic stopword {expected}");
        }
        let scn = find_scenario(&env.fixture, "scn_09_dynamic_stopword_filtering");
        let d = &scn["request_defaults"];
        for t in scn["turns"].as_array().unwrap() {
            let resp = execute_unified_recall(
                &env.conn,
                env.root(),
                &env.cfg,
                &mut sessions,
                &UnifiedRecallRequest {
                    mode: RecallMode::Passive,
                    touch: false,
                    agent_id: d["agent_id"].as_str().unwrap().to_string(),
                    workspace_key: d["workspace_key"].as_str().unwrap().to_string(),
                    session_id: Some(d["session_id"].as_str().unwrap().to_string()),
                    turn_id: Some(t["turn_id"].as_str().unwrap().to_string()),
                    message_id: Some(t["message_id"].as_str().unwrap().to_string()),
                    as_of_ts: d["as_of_ts"].as_i64(),
                    text: t["text"].as_str().unwrap().to_string(),
                    ..Default::default()
                },
            );
            latencies_ms.push(resp.latency_ms);
            assert!(resp.items.is_empty(), "member alias turn should yield 0 recall");
        }
    }

    // ── P95 latency gate (< 20 ms) ──
    latencies_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let p95_idx = ((latencies_ms.len() as f64) * 0.95).ceil() as usize;
    let p95 = latencies_ms[p95_idx.saturating_sub(1).min(latencies_ms.len() - 1)];
    eprintln!(
        "[unified_recall] replay samples={} p50={:.3}ms p95={:.3}ms max={:.3}ms",
        latencies_ms.len(),
        latencies_ms[latencies_ms.len() / 2],
        p95,
        latencies_ms.last().copied().unwrap_or(0.0)
    );
    assert!(p95 < 20.0, "P95 latency {p95:.3}ms exceeded 20ms gate");
}

#[test]
fn as_of_ts_temporal_isolation_and_confirm_injection_gating() {
    let env = load_fixture_env();
    let mut sessions = UnifiedRecallSessionStore::new();

    // Insert a future item (indexed at 1700020000) that corrects an earlier item.
    let old_id = env.item_id_map["item_static_retry"];
    env.conn
        .execute(
            "INSERT INTO items (
                rel, title, category, body, status, indexed_at, scope,
                workspace_key, domain, tier, origin
             ) VALUES (
                'fixture/item_retry_v2_future',
                '未来修正版：HTTP 退避新方案',
                '测试',
                'http_retry_backoff 未来改为固定退避策略。',
                'active', 1700020000, 'workspace', 'ws-core', 'memory', 'static', 'static'
             )",
            [],
        )
        .unwrap();
    let future_id = env.conn.last_insert_rowid();
    env.conn
        .execute(
            "INSERT INTO links (src, dst, kind, created_at) VALUES (?, ?, 'corrects', 1700020000)",
            params![future_id, old_id],
        )
        .unwrap();

    // Query at as_of_ts = 1700010000 (BEFORE future correction): must see old_id, NOT future_id.
    let early = execute_unified_recall(
        &env.conn,
        env.root(),
        &env.cfg,
        &mut sessions,
        &UnifiedRecallRequest {
            mode: RecallMode::Passive,
            touch: false,
            agent_id: "alpha".to_string(),
            workspace_key: "ws-core".to_string(),
            session_id: Some("sess_time_01".to_string()),
            turn_id: Some("t_early".to_string()),
            as_of_ts: Some(1700010000),
            text: "查一下 http_retry_backoff 抖动系数".to_string(),
            confirm_injected: Some(false),
            ..Default::default()
        },
    );
    assert!(early.work_items.iter().any(|x| x.item_id == Some(old_id)));
    assert!(early.work_items.iter().all(|x| x.item_id != Some(future_id)));
    // Unconfirmed injection MUST NOT consume cooldown.
    assert!(!early.cooldown_committed);
    assert_eq!(sessions.cooldown_entries("sess_time_01"), 0);

    // Explicit confirm commits cooldown.
    let c_resp = sessions.confirm_injection(
        &ConfirmInjectionRequest {
            session_id: "sess_time_01".to_string(),
            turn_id: Some("t_early".to_string()),
            message_id: None,
            item_keys: Vec::new(),
        },
        chrono::Utc::now().timestamp(),
        env.cfg.session_state_ttl_sec,
    );
    assert!(c_resp.ok);
    assert!(c_resp.committed_count >= 1);
    assert!(sessions.cooldown_entries("sess_time_01") >= 1);

    // Query at as_of_ts = 1700025000 (AFTER future correction): must see future_id, NOT old_id.
    let late = execute_unified_recall(
        &env.conn,
        env.root(),
        &env.cfg,
        &mut sessions,
        &UnifiedRecallRequest {
            mode: RecallMode::Passive,
            touch: false,
            agent_id: "alpha".to_string(),
            workspace_key: "ws-core".to_string(),
            session_id: Some("sess_time_02".to_string()),
            turn_id: Some("t_late".to_string()),
            as_of_ts: Some(1700025000),
            text: "查一下 http_retry_backoff 抖动系数".to_string(),
            ..Default::default()
        },
    );
    assert!(late.work_items.iter().any(|x| x.item_id == Some(future_id)));
    assert!(late.work_items.iter().all(|x| x.item_id != Some(old_id)));
}

#[test]
fn long_paste_with_trailing_followup_respects_max_paste_chars() {
    let env = load_fixture_env();
    let mut sessions = UnifiedRecallSessionStore::new();
    let padding = "x".repeat(620);
    let text = format!("{padding}\n上次那个 http_retry_backoff 的抖动系数怎么设？");

    // Default max_paste_chars = 600 skips the long paste.
    let skipped = execute_unified_recall(
        &env.conn,
        env.root(),
        &env.cfg,
        &mut sessions,
        &UnifiedRecallRequest {
            mode: RecallMode::Passive,
            touch: false,
            agent_id: "alpha".to_string(),
            workspace_key: "ws-core".to_string(),
            session_id: Some("sess_paste_01".to_string()),
            turn_id: Some("t_paste_1".to_string()),
            as_of_ts: Some(1700010900),
            text: text.clone(),
            ..Default::default()
        },
    );
    assert_eq!(skipped.skipped_reason.as_deref(), Some("long_paste"));
    assert!(skipped.items.is_empty());

    // Raising configurable max_paste_chars allows recalling the trailing follow-up.
    let mut raised = env.cfg.clone();
    raised.max_paste_chars = 2000;
    let allowed = execute_unified_recall(
        &env.conn,
        env.root(),
        &raised,
        &mut sessions,
        &UnifiedRecallRequest {
            mode: RecallMode::Passive,
            touch: false,
            agent_id: "alpha".to_string(),
            workspace_key: "ws-core".to_string(),
            session_id: Some("sess_paste_02".to_string()),
            turn_id: Some("t_paste_2".to_string()),
            as_of_ts: Some(1700010900),
            text,
            ..Default::default()
        },
    );
    assert!(allowed.skipped_reason.is_none());
    let retry_id = env.item_id_map["item_static_retry"];
    assert!(allowed.work_items.iter().any(|x| x.item_id == Some(retry_id)));
}

#[test]
fn windows_workspace_path_normalization_matches_stored_path() {
    let env = load_fixture_env();
    let mut sessions = UnifiedRecallSessionStore::new();
    env.conn
        .execute(
            "INSERT INTO items (
                rel, title, category, body, status, indexed_at, scope,
                workspace_key, domain, tier, origin
             ) VALUES ('fixture/win_ws', 'WinPath', '测试', 'win_norm_token_xyz 配置说明',
                       'active', 1700010000, 'workspace', 'd:/repos/myproject', 'memory', 'static', 'static')",
            [],
        )
        .unwrap();
    let win_id = env.conn.last_insert_rowid();

    let resp = execute_unified_recall(
        &env.conn,
        env.root(),
        &env.cfg,
        &mut sessions,
        &UnifiedRecallRequest {
            mode: RecallMode::Passive,
            touch: false,
            agent_id: "alpha".to_string(),
            workspace_key: r"D:\Repos\MyProject\".to_string(),
            session_id: Some("sess_win_ws".to_string()),
            turn_id: Some("t_win_1".to_string()),
            as_of_ts: Some(1700010900),
            text: "请查 win_norm_token_xyz".to_string(),
            ..Default::default()
        },
    );
    assert!(
        resp.work_items.iter().any(|it| it.item_id == Some(win_id)),
        "expected Windows-formatted workspaceKey to match normalized stored workspace_key"
    );
}

#[test]
fn single_candidate_cooldown_suppresses_below_threshold() {
    let env = load_fixture_env();
    let mut sessions = UnifiedRecallSessionStore::new();
    env.conn
        .execute(
            "INSERT INTO items (
                rel, title, category, body, status, indexed_at, scope,
                workspace_key, domain, tier, origin
             ) VALUES ('fixture/cd_solo', 'Solo', '测试', 'solo_cooldown_xyz_token 唯一条目',
                       'active', 1700010000, 'workspace', 'ws-core', 'memory', 'static', 'static')",
            [],
        )
        .unwrap();
    let solo_id = env.conn.last_insert_rowid();

    let r1 = execute_unified_recall(
        &env.conn,
        env.root(),
        &env.cfg,
        &mut sessions,
        &UnifiedRecallRequest {
            mode: RecallMode::Passive,
            touch: false,
            agent_id: "alpha".to_string(),
            workspace_key: "ws-core".to_string(),
            session_id: Some("sess_cd_solo".to_string()),
            turn_id: Some("t_cd_1".to_string()),
            as_of_ts: Some(1700010900),
            text: "查看 solo_cooldown_xyz_token".to_string(),
            confirm_injected: Some(true),
            ..Default::default()
        },
    );
    assert_eq!(r1.work_items.len(), 1);
    assert_eq!(r1.work_items[0].item_id, Some(solo_id));
    assert!(r1.cooldown_committed);

    let r2 = execute_unified_recall(
        &env.conn,
        env.root(),
        &env.cfg,
        &mut sessions,
        &UnifiedRecallRequest {
            mode: RecallMode::Passive,
            touch: false,
            agent_id: "alpha".to_string(),
            workspace_key: "ws-core".to_string(),
            session_id: Some("sess_cd_solo".to_string()),
            turn_id: Some("t_cd_2".to_string()),
            as_of_ts: Some(1700010900),
            text: "再看 solo_cooldown_xyz_token".to_string(),
            ..Default::default()
        },
    );
    assert!(
        r2.work_items.is_empty(),
        "single candidate pushed below threshold by cooldown must be suppressed, got {:?}",
        r2.work_items
    );
}

#[test]
fn three_char_cjk_dynamic_nickname_does_not_leak_bigrams() {
    let mut stopwords = std::collections::BTreeSet::new();
    stopwords.insert("小猫猫".to_string());
    let tokens = console_memory::unified_recall::tokenize_for_recall(
        "小猫猫帮我查一下缓存策略",
        &stopwords,
    );
    assert!(
        !tokens.iter().any(|t| t == "小猫" || t == "猫猫"),
        "3-char CJK dynamic nickname leaked bigrams: {tokens:?}"
    );
    assert!(
        tokens.iter().any(|t| t == "缓存" || t == "策略"),
        "expected non-nickname topic bigrams to remain: {tokens:?}"
    );
}

#[test]
fn episodic_vector_round_trip_enables_semantic_recall() {
    let env = load_fixture_env();
    let mut sessions = UnifiedRecallSessionStore::new();
    let epi_id = console_memory::episodic::insert_episodic_item(
        &env.conn,
        &console_memory::episodic::EpisodicItemInput {
            owner_agent_id: "alpha".to_string(),
            visibility: "shared_read".to_string(),
            workspace_key: "ws-core".to_string(),
            event_id: None,
            title: "夜晚排查记录".to_string(),
            body: "和队友一起确认了连接池超时参数".to_string(),
            cues: vec!["连接池".to_string()],
            source_tx_refs: Vec::new(),
            emotion_source: "none".to_string(),
            emotion_snapshot: None,
        },
        1700010000,
    )
    .unwrap();
    let vec = vec![0.0f32, 1.0, 0.0, 0.0];
    console_memory::episodic::upsert_episodic_vector(&env.conn, epi_id, &vec, Some("hash123"))
        .unwrap();

    // Verify semantic-only vector round-trip (no cue hit) surfaces in Active mode (threshold 0.40)
    // because `episodic_vectors` blob was persisted and loaded via LEFT JOIN.
    let resp = execute_unified_recall(
        &env.conn,
        env.root(),
        &env.cfg,
        &mut sessions,
        &UnifiedRecallRequest {
            mode: RecallMode::Active,
            touch: false,
            agent_id: "alpha".to_string(),
            workspace_key: "ws-core".to_string(),
            session_id: Some("sess_epi_vec".to_string()),
            turn_id: Some("t_epi_1".to_string()),
            as_of_ts: Some(1700010900),
            text: "回忆一下上次那件事".to_string(),
            query_vec: Some(vec),
            ..Default::default()
        },
    );
    assert!(
        resp.episodic_items.iter().any(|x| x.episodic_id == Some(epi_id)),
        "expected episodic_vectors round-trip to support semantic episodic recall"
    );
}

#[test]
fn static_passive_injection_outputs_title_only_and_blocks_low_sem() {
    let env = load_fixture_env();
    let mut sessions = UnifiedRecallSessionStore::new();
    let long_secret_tail = "LONG_STATIC_BODY_SENTINEL_DO_NOT_INJECT";
    let huge_body = format!("简短导语。{}{}", "重复正文。".repeat(300), long_secret_tail);
    env.conn
        .execute(
            "INSERT INTO items (
                rel, title, category, body, keywords, status, indexed_at, scope,
                workspace_key, domain, tier, origin
             ) VALUES ('fixture/long_static', '超长静态笔记标题', '测试', ?1, 'static_title_only_tok',
                       'active', 1700010000, 'user-global', '', 'memory', 'static', 'static')",
            params![huge_body],
        )
        .unwrap();
    let sid = env.conn.last_insert_rowid();
    // Write a unit vector [1, 0, 0, 0]
    let item_vec = [1.0f32, 0.0, 0.0, 0.0];
    let blob: Vec<u8> = item_vec.iter().flat_map(|f| f.to_le_bytes()).collect();
    env.conn
        .execute(
            "INSERT INTO vectors (item_id, dim, vec, text_hash) VALUES (?1, 4, ?2, 'h')",
            params![sid, blob],
        )
        .unwrap();

    // 1. Low semantic similarity (cos = 0.45 < 0.65) must be blocked even with lexical hit.
    let low_sem = execute_unified_recall(
        &env.conn,
        env.root(),
        &env.cfg,
        &mut sessions,
        &UnifiedRecallRequest {
            mode: RecallMode::Passive,
            touch: false,
            agent_id: "alpha".to_string(),
            workspace_key: "ws-core".to_string(),
            session_id: Some("sess_static_guard_1".to_string()),
            turn_id: Some("t1".to_string()),
            as_of_ts: Some(1700010900),
            text: "请查 static_title_only_tok".to_string(),
            query_vec: Some(vec![0.45, 0.893, 0.0, 0.0]),
            ..Default::default()
        },
    );
    assert!(
        low_sem.work_items.iter().all(|x| x.item_id != Some(sid)),
        "low semantic similarity (< 0.65) must not pass passive static channel"
    );

    // 2. High semantic similarity (cos = 0.90) passes, and formatted_injection MUST output title only (no body).
    let high_sem = execute_unified_recall(
        &env.conn,
        env.root(),
        &env.cfg,
        &mut sessions,
        &UnifiedRecallRequest {
            mode: RecallMode::Passive,
            touch: false,
            agent_id: "alpha".to_string(),
            workspace_key: "ws-core".to_string(),
            session_id: Some("sess_static_guard_2".to_string()),
            turn_id: Some("t2".to_string()),
            as_of_ts: Some(1700010900),
            text: "请查 static_title_only_tok".to_string(),
            query_vec: Some(vec![0.90, 0.436, 0.0, 0.0]),
            ..Default::default()
        },
    );
    assert!(high_sem.work_items.iter().any(|x| x.item_id == Some(sid)));
    assert!(high_sem.formatted_injection.contains("超长静态笔记标题"));
    assert!(high_sem.formatted_injection.contains(&format!("memory_get(id={sid})")));
    assert!(
        !high_sem.formatted_injection.contains(long_secret_tail),
        "static passive injection must NOT dump full body"
    );
}

#[test]
fn channel_d_recent_pool_picks_up_progress_question() {
    // 场景：问「X 现在到什么进度了」——X 是高频主题词，静态层有旧里程碑，
    // 竞争档里有最近写入的新进展。旧行为只召回静态层旧条目；通道 D 应把近期竞争档带进来。
    let env = load_fixture_env();
    let mut sessions = UnifiedRecallSessionStore::new();
    let now_ms = chrono::Utc::now().timestamp_millis();

    // 一条 2 天前写入的竞争档进展（主题词高频、没有 ASCII 技术词，通道 C 的 rare_hits 过不了）
    env.conn
        .execute(
            "INSERT INTO items (
                rel, title, category, body, keywords, status, indexed_at, scope,
                workspace_key, domain, tier, origin
             ) VALUES ('fixture/recent_pool', '', '测试', ?1, '', 'active', ?2, 'workspace',
                       'ws-core', 'memory', 'dynamic', 'pool')",
            params![
                "共在之境 最新进展：语音联调已修好，移动端待复测。",
                now_ms - 2 * 86_400_000i64
            ],
        )
        .unwrap();
    let recent_id = env.conn.last_insert_rowid();

    // 一条静态层旧里程碑（主题词完全相同，但没有「进度/最近」意图）
    env.conn
        .execute(
            "INSERT INTO items (
                rel, title, category, body, keywords, status, indexed_at, scope,
                workspace_key, domain, tier, origin
             ) VALUES ('fixture/old_static', '共在之境 阶段一封板', '测试', ?1, '', 'active', ?2,
                       'workspace', 'ws-core', 'memory', 'static', 'static')",
            params![
                "共在之境 阶段一 2026-11 封板完成，pc-console 三块通过。",
                now_ms - 40 * 86_400_000i64
            ],
        )
        .unwrap();
    let old_id = env.conn.last_insert_rowid();

    // 抬高主题词「共在之境」的文档频率：让它变成高频词，通道 C 的 rare_hits 条件就不成立，
    // 于是只有通道 D 能把它带进来（这正是线上那种"主题词太常见、罕见词通道失效"的情形）。
    for i in 0..8 {
        env.conn
            .execute(
                "INSERT INTO items (
                    rel, title, category, body, keywords, status, indexed_at, scope,
                    workspace_key, domain, tier, origin
                 ) VALUES (?1, ?2, '测试', ?3, '', 'active', ?4, 'workspace',
                           'ws-core', 'memory', 'static', 'static')",
                params![
                    format!("fixture/filler_{i}"),
                    format!("共在之境 旧笔记 {i}"),
                    "共在之境 立项期的旧记录，与进度无关。",
                    now_ms - 60 * 86_400_000i64
                ],
            )
            .unwrap();
    }

    // 问句含「进度」意图词 + 高频主题词「共在之境」
    let resp = execute_unified_recall(
        &env.conn,
        env.root(),
        &env.cfg,
        &mut sessions,
        &UnifiedRecallRequest {
            mode: RecallMode::Passive,
            touch: false,
            agent_id: "alpha".to_string(),
            workspace_key: "ws-core".to_string(),
            session_id: Some("sess_recent_1".to_string()),
            turn_id: Some("t_recent_1".to_string()),
            text: "共在之境现在到什么进度了".to_string(),
            ..Default::default()
        },
    );
    let ids: Vec<i64> = resp
        .work_items
        .iter()
        .filter_map(|x| x.item_id)
        .collect();
    assert!(
        ids.contains(&recent_id),
        "recent pool progress item must be recalled by channel D, got {ids:?}"
    );
    let recent_item = resp
        .work_items
        .iter()
        .find(|x| x.item_id == Some(recent_id))
        .unwrap();
    assert_eq!(recent_item.channel, "channel_d_recent");
    assert_eq!(recent_item.source_layer, "pool");
    // 通道 D 名额是「预留 + 放末尾」，所以不要求它排在静态里程碑前，只要求它确实进来。
    // （静态层里程碑按词面分仍保留在前面，历史锚点不丢。）

    // 没有进度意图的普通问句不应走通道 D（只查静态层那条旧条目）
    let plain = execute_unified_recall(
        &env.conn,
        env.root(),
        &env.cfg,
        &mut sessions,
        &UnifiedRecallRequest {
            mode: RecallMode::Passive,
            touch: false,
            agent_id: "alpha".to_string(),
            workspace_key: "ws-core".to_string(),
            session_id: Some("sess_recent_2".to_string()),
            turn_id: Some("t_recent_2".to_string()),
            text: "共在之境".to_string(),
            ..Default::default()
        },
    );
    assert!(
        plain.work_items.iter().all(|x| x.channel != "channel_d_recent"),
        "plain topic query must not use channel D"
    );

    // 时间锁：asOfTs 之前的窗口才有效（asOfTs 早于近期条目时不应召回它）
    let before = execute_unified_recall(
        &env.conn,
        env.root(),
        &env.cfg,
        &mut sessions,
        &UnifiedRecallRequest {
            mode: RecallMode::Passive,
            touch: false,
            agent_id: "alpha".to_string(),
            workspace_key: "ws-core".to_string(),
            session_id: Some("sess_recent_3".to_string()),
            turn_id: Some("t_recent_3".to_string()),
            as_of_ts: Some(now_ms - 10 * 86_400_000i64),
            text: "共在之境现在到什么进度了".to_string(),
            ..Default::default()
        },
    );
    assert!(
        before.work_items.iter().all(|x| x.item_id != Some(recent_id)),
        "asOfTs must lock channel D out of future items"
    );
}

#[test]
fn passive_static_distinguishes_scattered_hits_from_semantic_recall() {
    let mut env = load_fixture_env();
    env.cfg.static_semantic_floor = 0.55;
    env.cfg.static_semantic_solo_threshold = 0.78;
    env.cfg.tau_static = 0.68;
    env.conn.execute(
        "INSERT INTO items (rel,title,category,body,status,indexed_at,scope,workspace_key,domain,tier,origin)
         VALUES ('fixture/ui','办公室界面搬迁','测试','画布那一整天的改动。面板自动刷新。',
                 'active',1700010000,'user-global','','memory','static','static')", [],
    ).unwrap();
    let id = env.conn.last_insert_rowid();
    let blob: Vec<u8> = [1.0f32, 0., 0., 0.]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect();
    env.conn
        .execute(
            "INSERT INTO vectors (item_id,dim,vec,text_hash) VALUES (?1,4,?2,'ui')",
            params![id, blob],
        )
        .unwrap();
    let recalls = |text: &str, sim: Option<f32>| {
        let req = UnifiedRecallRequest {
            mode: RecallMode::Passive,
            agent_id: "alpha".into(),
            workspace_key: "ws-core".into(),
            text: text.into(),
            query_vec: sim.map(|s| vec![s, (1.0 - s * s).sqrt(), 0., 0.]),
            ..Default::default()
        };
        execute_unified_recall(
            &env.conn,
            env.root(),
            &env.cfg,
            &mut UnifiedRecallSessionStore::new(),
            &req,
        )
        .work_items
        .iter()
        .any(|x| x.item_id == Some(id))
    };
    assert!(recalls("办公室界面搬迁", Some(0.40)));
    assert!(!recalls("办公室", Some(0.40)));
    let unrelated = "毕设得等明天那一波，因为要等猫猫的额度刷新🤔";
    assert!(!recalls(unrelated, Some(0.5573)));
    assert!(!recalls(unrelated, Some(0.75)));
    assert!(!recalls(unrelated, None));
    assert!(!recalls("画布支持刷新吗", Some(0.60)));
    assert!(recalls("办公室搬迁", Some(0.60)));
    assert!(recalls("面板自动刷新", None));
    assert!(!recalls("还记得工作台改版吗", Some(0.76)));
    assert!(recalls("还记得工作台改版吗", Some(0.90)));
    assert!(recalls("工作台刷新", Some(0.80)));

    env.conn
        .execute(
            "UPDATE items SET title='毕设分工', body='留额度到下一阶段' WHERE id=?1",
            [id],
        )
        .unwrap();
    assert!(recalls(unrelated, Some(0.5578)));
}

#[test]
fn passive_episodic_semantics_and_cue_conflicts() {
    let env = load_fixture_env();
    console_memory::episodic::upsert_episodic_vector(
        &env.conn,
        101,
        &[0., 1., 0., 0.],
        Some("e101"),
    )
    .unwrap();
    let has = |q: &str, sim: f32| {
        let req = UnifiedRecallRequest {
            mode: RecallMode::Passive,
            agent_id: "alpha".into(),
            workspace_key: "ws-core".into(),
            text: q.into(),
            query_vec: Some(vec![0., sim, (1. - sim * sim).sqrt(), 0.]),
            ..Default::default()
        };
        execute_unified_recall(
            &env.conn,
            env.root(),
            &env.cfg,
            &mut UnifiedRecallSessionStore::new(),
            &req,
        )
        .episodic_items
        .iter()
        .any(|x| x.episodic_id == Some(101))
    };
    assert!(has("夜里一起排障", 0.9));
    assert!(has("深夜复盘", 0.70));
    assert!(!has("夜里一起排障", 0.70));
    assert!(!has("深夜复盘检查点日志", 0.40));
    assert!(has("深夜复盘检查点日志", 0.72));
}

#[test]
fn passive_chinese_evidence_and_recent_intent() {
    let env = load_fixture_env();
    let now = chrono::Utc::now().timestamp_millis();
    let add = |key: &str, title: &str, body: &str, origin: &str| {
        env.conn.execute("INSERT INTO items(rel,title,body,category,status,indexed_at,workspace_key,scope,domain,tier,origin) VALUES (?1,?2,?3,'测试','active',?4,'ws-core','workspace','memory',?5,?5)",params![key,title,body,now,origin]).unwrap();
        env.conn.last_insert_rowid()
    };
    let ui = add(
        "fixture/comfy",
        "ComfyUI 现状体检（这一套是什么）",
        "",
        "static",
    );
    let voice = add("fixture/voice", "", "移动端语音联调只修过一轮", "pool");
    let fragments = add("fixture/fragments", "", "噪音联合测试，额度刷新", "pool");
    let has = |q: &str, id: i64| {
        let req = UnifiedRecallRequest {
            mode: RecallMode::Passive,
            agent_id: "alpha".into(),
            workspace_key: "ws-core".into(),
            text: q.into(),
            ..Default::default()
        };
        execute_unified_recall(
            &env.conn,
            env.root(),
            &env.cfg,
            &mut UnifiedRecallSessionStore::new(),
            &req,
        )
        .work_items
        .iter()
        .any(|x| x.item_id == Some(id))
    };
    assert!(!has(
        "快修吧😭这一套当初是猫猫设计的好像，我让她去查论文",
        ui
    ));
    assert!(has("ComfyUI 现状体检", ui));
    assert!(has("语音联调", voice));
    assert!(!has("语音联调", fragments));
    assert!(!has("现在，额度", fragments));
    assert!(!has("音联度刷", fragments));
}

#[test]
fn passive_event_dedup_uses_sources_and_keeps_distinct_views() {
    let env = load_fixture_env();
    let db = &env.conn;
    db.execute_batch(console_memory::transcript::MAIN_DB_TRANSCRIPT_REFS_SCHEMA)
        .unwrap();
    let id = env.item_id_map["item_wal_active"];
    db.execute("UPDATE episodic_items SET body='移动端语音联调，当时尚未复测。',source_tx_refs_json='[51,52]' WHERE id=101",[]).unwrap();
    db.execute(
        "UPDATE items SET body='第一次移动端语音联调完成后尚未复测' WHERE id=?",
        params![id],
    )
    .unwrap();
    let query = |q: &str, mode: RecallMode| {
        execute_unified_recall(
            db,
            env.root(),
            &env.cfg,
            &mut UnifiedRecallSessionStore::new(),
            &UnifiedRecallRequest {
                mode,
                agent_id: "alpha".into(),
                workspace_key: "ws-core".into(),
                text: q.into(),
                ..Default::default()
            },
        )
    };
    let q = "深夜复盘检查点日志";
    let both = |r: &console_memory::unified_recall::UnifiedRecallResponse| {
        r.work_items.iter().any(|x| x.item_id == Some(id))
            && r.episodic_items.iter().any(|x| x.episodic_id == Some(101))
    };
    assert!(both(&query(q, RecallMode::Passive)));
    for tx in [51, 53, 52] {
        db.execute("INSERT INTO transcript_refs(item_id,tx_id,session_key,msg_uid,event_ts_ms,created_at) VALUES (?,?,'s','u',1,1)",params![id,tx]).unwrap();
        if tx == 53 {
            assert!(both(&query(q, RecallMode::Passive)));
        }
    }
    let facts = query(q, RecallMode::Passive);
    assert!(facts.episodic_items.is_empty());
    assert!(facts.work_items.iter().any(|x| x.item_id == Some(id)));
    let personal = query("还记得深夜复盘检查点日志吗", RecallMode::Passive);
    assert_eq!(personal.episodic_items.len(), 1);
    assert!(!personal.work_items.iter().any(|x| x.item_id == Some(id)));
    assert!(both(&query(q, RecallMode::Active)));
    db.execute("UPDATE items SET origin='static' WHERE id=?", params![id]).unwrap();
    let title_only = query(q, RecallMode::Passive);
    assert_eq!(title_only.episodic_items.len(), 1);
    assert!(!title_only.work_items.iter().any(|x| x.item_id == Some(id)));
    db.execute("UPDATE items SET origin='pool' WHERE id=?", params![id]).unwrap();
    db.execute(
        "UPDATE episodic_items SET body='当时特别感慨，第一次合作就成功了' WHERE id=101",
        [],
    )
    .unwrap();
    assert!(both(&query(q, RecallMode::Passive)));
    let weak = query("深夜喝茶", RecallMode::Passive);
    assert!(!weak.work_items.iter().any(|x| x.item_id == Some(id)));
}
