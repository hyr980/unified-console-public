//! Comprehensive verification suite for Emotion Engine v3 (isolated temp data root only).

use console_memory::db::MemoryPaths;
use console_memory::emotion_engine::input::sanitize_check_key;
use console_memory::emotion_engine::output::render_mood_line;
use console_memory::emotion_engine::types::{EmotionKind, EngineMode};
use console_memory::emotion_engine::{
    dispatch_event, dispatch_round, dispatch_state, model_info, read_state_v3_at, record_event_v3,
    record_round_v3,
};
use console_memory::http_api::{build_router, MemoryState};
use console_memory::sha256::sha256_hex;
use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;

fn temp_paths() -> (TempDir, MemoryPaths) {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_path_buf();
    let paths = MemoryPaths::new(root.join("data/memory"), root.join("data"));
    (tmp, paths)
}

fn v2_key(kind: &str, seed: &str) -> String {
    let hex = sha256_hex(seed);
    format!("v2:{kind}:{}", &hex[..16])
}

#[test]
fn all_ten_emotions_have_natural_copy_and_calm_is_silent() {
    let (_tmp, paths) = temp_paths();
    let t0 = 1_765_000_000_000_i64;

    let samples: Vec<(EmotionKind, &str, &str)> = vec![
        (EmotionKind::Happy, "happy", "刚把主场景光影调到理想效果"),
        (EmotionKind::Accomplished, "accomplished", "连续跑通了 3 项编译与集成测试"),
        (EmotionKind::Relieved, "relieved", "卡了 3 次的指定检查项刚跑通"),
        (EmotionKind::Warmth, "warmth", "老大明确说这部分架构全交给我来定"),
        (EmotionKind::Focused, "focused", "近 15 分钟连续顺畅推进了 3 轮"),
        (EmotionKind::Frustrated, "frustrated", "在cargo test 检查上连续失败 2 次"),
        (EmotionKind::Anxious, "anxious", "半小时内连续中断 2 次"),
        (EmotionKind::Guilty, "guilty", "刚才改配置时漏掉了兼容开关"),
        (EmotionKind::Wronged, "wronged", "按约定保留的兼容字段被误当成了遗留代码"),
        (EmotionKind::Tired, "tired", "连续排查了两个多小时的跨平台构建"),
    ];

    let forbidden_directives = ["请保持", "应该", "温柔一点", "不要急躁", "注意语气", "Round "];

    for (kind, key, cause) in samples {
        let aid = format!("agent_{key}");
        let res = record_event_v3(
            &paths,
            &aid,
            &json!({
                "emotion": key,
                "intensity": 0.55,
                "causeZh": cause,
                "wallAt": t0,
            }),
        )
        .expect("explicit event should succeed");
        assert_eq!(res["ok"], true);
        assert_eq!(res["emotion"], key);
        assert_eq!(res["zh"], kind.zh());

        let st = read_state_v3_at(&paths, &aid, t0 + 5 * 60_000, 2, true);
        assert!(st["episodes"].is_i64(), "default episodes must remain integer");
        assert_eq!(st["episodeView"]["empty"], false);
        let rendered = st["episodeView"]["rendered"].as_str().unwrap();
        assert!(rendered.starts_with("当前心境余温："), "unexpected copy: {rendered}");
        assert!(rendered.contains(cause), "missing cause in: {rendered}");
        assert!(rendered.contains("5分钟前"), "missing real-time warmth in: {rendered}");
        for bad in forbidden_directives {
            assert!(!rendered.contains(bad), "directive/log leaked ({bad}): {rendered}");
        }
    }

    let calm_st = read_state_v3_at(&paths, "agent_never_triggered", t0, 2, true);
    assert_eq!(calm_st["empty"], true);
    assert_eq!(calm_st["episodeView"]["empty"], true);
    assert_eq!(calm_st["episodeView"]["rendered"], "");
    assert_eq!(render_mood_line(&[]), "");
}

#[test]
fn ordinary_success_and_user_complaint_do_not_trigger_agent_emotion() {
    let (_tmp, paths) = temp_paths();
    let t0 = 1_765_000_000_000_i64;

    let r = record_round_v3(
        &paths,
        "codex",
        &json!({
            "roundId": "r-ordinary-1",
            "sessionId": "s1",
            "workspace": "/secret/local/repo-a",
            "steps": 2,
            "toolCalls": 2,
            "toolFails": 0,
            "aborted": false,
            "wallAt": t0,
            "userText": "这破东西怎么老坏，烦死了，我很愤怒！",
            "toolEvents": [
                { "tool": "view_file", "checkKey": null, "ok": true }
            ]
        }),
    );
    assert_eq!(r["ok"], true);
    assert_eq!(r["emitted"].as_array().unwrap().len(), 0);

    let st = read_state_v3_at(&paths, "codex", t0 + 60_000, 2, true);
    assert_eq!(st["episodeView"]["empty"], true);
    assert_eq!(st["episodeView"]["rendered"], "");
    assert_eq!(st["state"]["mood"], "平静");
    assert_eq!(st["episodes"], 0);

    // Privacy check: raw workspace path must NOT be stored verbatim in DB
    let conn = Connection::open(paths.emotion_db("codex")).unwrap();
    let ws_val: String = conn
        .query_row("SELECT workspace FROM emo3_rounds LIMIT 1", [], |r| r.get(0))
        .unwrap();
    assert!(ws_val.starts_with("ws:"), "raw workspace path leaked: {ws_val}");
    assert!(!ws_val.contains("secret") && !ws_val.contains("repo-a"));
}

#[test]
fn different_cargo_scopes_do_not_resolve_each_other_but_same_scope_across_error_codes_does() {
    let (_tmp, paths) = temp_paths();
    let t0 = 1_765_000_000_000_i64;

    let key_pkg = v2_key("cmd", "ws-a|cargo|test|-p=console-memory");
    let key_target = v2_key("cmd", "ws-a|cargo|test|--test=emotion_v3_check");
    let key_bare = v2_key("cmd", "ws-a|cargo|test|");

    // 1. Fail #1 on `cargo test -p console-memory` with E0308
    let r1 = record_round_v3(
        &paths,
        "dafeiyu",
        &json!({
            "roundId": "r1",
            "sessionId": "s-cargo",
            "workspace": "/repo/project-a",
            "steps": 2,
            "toolCalls": 1,
            "toolFails": 1,
            "wallAt": t0,
            "toolEvents": [{
                "tool": "bash",
                "checkKey": key_pkg,
                "checkLabel": "cargo test 检查",
                "ok": false,
                "errorCode": "E0308"
            }]
        }),
    );
    assert_eq!(r1["emitted"].as_array().unwrap().len(), 0);

    // 2. Fail #2 on SAME scope with DIFFERENT errorCode E0425 -> frustrated
    let r2 = record_round_v3(
        &paths,
        "dafeiyu",
        &json!({
            "roundId": "r2",
            "sessionId": "s-cargo",
            "workspace": "/repo/project-a",
            "steps": 2,
            "toolCalls": 1,
            "toolFails": 1,
            "wallAt": t0 + 60_000,
            "toolEvents": [{
                "tool": "bash",
                "checkKey": key_pkg,
                "checkLabel": "cargo test 检查",
                "ok": false,
                "errorCode": "E0425"
            }]
        }),
    );
    assert_eq!(r2["emitted"][0]["emotion"], "frustrated");

    // 3. NEGATIVE: `cargo test --test emotion_v3_check` passes -> MUST NOT resolve `key_pkg`
    let r_other_target = record_round_v3(
        &paths,
        "dafeiyu",
        &json!({
            "roundId": "r3-other-target",
            "sessionId": "s-cargo",
            "workspace": "/repo/project-a",
            "steps": 2,
            "toolCalls": 1,
            "toolFails": 0,
            "wallAt": t0 + 120_000,
            "toolEvents": [{
                "tool": "bash",
                "checkKey": key_target,
                "checkLabel": "cargo test 检查",
                "ok": true
            }]
        }),
    );
    assert_eq!(
        r_other_target["emitted"].as_array().unwrap().len(),
        0,
        "different --test target must NOT claim package blocker resolved"
    );

    // 4. NEGATIVE: bare `cargo test` passes -> MUST NOT resolve `key_pkg`
    let r_bare = record_round_v3(
        &paths,
        "dafeiyu",
        &json!({
            "roundId": "r4-bare",
            "sessionId": "s-cargo",
            "workspace": "/repo/project-a",
            "steps": 2,
            "toolCalls": 1,
            "toolFails": 0,
            "wallAt": t0 + 180_000,
            "toolEvents": [{
                "tool": "bash",
                "checkKey": key_bare,
                "checkLabel": "cargo test 检查",
                "ok": true
            }]
        }),
    );
    assert_eq!(
        r_bare["emitted"].as_array().unwrap().len(),
        0,
        "bare cargo test must NOT claim package blocker resolved"
    );

    // 5. NEGATIVE: same `key_pkg` passing in a DIFFERENT workspace -> MUST NOT resolve ws-a blocker
    let r_other_ws = record_round_v3(
        &paths,
        "dafeiyu",
        &json!({
            "roundId": "r5-other-ws",
            "sessionId": "s-cargo",
            "workspace": "/repo/project-b",
            "steps": 2,
            "toolCalls": 1,
            "toolFails": 0,
            "wallAt": t0 + 240_000,
            "toolEvents": [{
                "tool": "bash",
                "checkKey": key_pkg,
                "checkLabel": "cargo test 检查",
                "ok": true
            }]
        }),
    );
    assert_eq!(
        r_other_ws["emitted"].as_array().unwrap().len(),
        0,
        "pass in different workspace must NOT resolve ws-a blocker"
    );

    // 6. POSITIVE: exact same `key_pkg` in same workspace & session passes -> relieved!
    let r_pass = record_round_v3(
        &paths,
        "dafeiyu",
        &json!({
            "roundId": "r6-pass",
            "sessionId": "s-cargo",
            "workspace": "/repo/project-a",
            "steps": 2,
            "toolCalls": 1,
            "toolFails": 0,
            "wallAt": t0 + 300_000,
            "toolEvents": [{
                "tool": "bash",
                "checkKey": key_pkg,
                "checkLabel": "cargo test 检查",
                "ok": true
            }]
        }),
    );
    assert_eq!(r_pass["emitted"][0]["emotion"], "relieved");

    let st = read_state_v3_at(&paths, "dafeiyu", t0 + 900_000, 2, true);
    let items = st["episodeView"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["emotion"], "relieved");
    let rendered = st["episodeView"]["rendered"].as_str().unwrap();
    assert!(rendered.contains("如释重负"), "got: {rendered}");
    assert!(rendered.contains("卡了 2 次的cargo test 检查刚跑通"), "got: {rendered}");
}

#[test]
fn legacy_broad_keys_are_rejected_and_never_mismatched_by_new_passes() {
    let (_tmp, paths) = temp_paths();
    let t0 = 1_765_000_000_000_i64;

    // Legacy broad keys must be rejected by input sanitizer
    assert_eq!(sanitize_check_key("cmd:cargo_test"), None);
    assert_eq!(sanitize_check_key("file:emotion.rs"), None);
    assert_eq!(sanitize_check_key("tool:unity_compile"), None);
    assert_eq!(sanitize_check_key("exit_1"), None);

    // Pre-seed a legacy broad blocker row directly in emo3_blockers without deleting old data
    let _ = record_round_v3(
        &paths,
        "dafeiyu",
        &json!({ "roundId": "init", "sessionId": "s1", "workspace": "/repo/a", "steps": 1, "toolCalls": 1, "wallAt": t0 }),
    );
    let ws_key = console_memory::emotion_engine::input::sanitize_workspace_key("/repo/a");
    {
        let conn = Connection::open(paths.emotion_db("dafeiyu")).unwrap();
        conn.execute(
            "INSERT INTO emo3_blockers (workspace, session_id, check_key, label_zh, fail_count, first_at, last_at, status)
             VALUES (?1, 's1', 'cmd:cargo_test', 'cargo test', 3, ?2, ?2, 'open')",
            rusqlite::params![ws_key, t0],
        )
        .unwrap();
    }

    // Passing either legacy broad key or new v2 key must NEVER falsely resolve the old broad row
    let r_old = record_round_v3(
        &paths,
        "dafeiyu",
        &json!({
            "roundId": "p-old",
            "sessionId": "s1",
            "workspace": "/repo/a",
            "steps": 2,
            "toolCalls": 1,
            "toolFails": 0,
            "wallAt": t0 + 60_000,
            "toolEvents": [{ "tool": "bash", "checkKey": "cmd:cargo_test", "ok": true }]
        }),
    );
    assert_eq!(r_old["emitted"].as_array().unwrap().len(), 0);

    let new_k = v2_key("cmd", "ws-a|cargo|test|-p=console-memory");
    let r_new = record_round_v3(
        &paths,
        "dafeiyu",
        &json!({
            "roundId": "p-new",
            "sessionId": "s1",
            "workspace": "/repo/a",
            "steps": 2,
            "toolCalls": 1,
            "toolFails": 0,
            "wallAt": t0 + 120_000,
            "toolEvents": [{ "tool": "bash", "checkKey": new_k, "checkLabel": "cargo test 检查", "ok": true }]
        }),
    );
    assert_eq!(r_new["emitted"].as_array().unwrap().len(), 0);
}

#[test]
fn missing_check_key_never_claims_blocker_resolved_and_tool_count_never_guesses_tired() {
    let (_tmp, paths) = temp_paths();
    let t0 = 1_765_000_000_000_i64;

    for i in 1..=3 {
        let _ = record_round_v3(
            &paths,
            "maomao",
            &json!({
                "roundId": format!("nf-{i}"),
                "sessionId": "s-nokey",
                "steps": 2,
                "toolCalls": 1,
                "toolFails": 1,
                "wallAt": t0 + i * 60_000,
                "toolEvents": [{ "tool": "bash", "checkKey": null, "ok": false, "errorCode": "exit_1" }]
            }),
        );
    }

    let r_pass = record_round_v3(
        &paths,
        "maomao",
        &json!({
            "roundId": "nf-pass",
            "sessionId": "s-nokey",
            "steps": 2,
            "toolCalls": 1,
            "toolFails": 0,
            "wallAt": t0 + 240_000,
            "toolEvents": [{ "tool": "bash", "checkKey": null, "ok": true }]
        }),
    );
    assert_eq!(r_pass["emitted"].as_array().unwrap().len(), 0);

    let r_heavy = record_round_v3(
        &paths,
        "maomao",
        &json!({
            "roundId": "heavy-1",
            "sessionId": "s-nokey",
            "steps": 15,
            "toolCalls": 60,
            "toolFails": 0,
            "wallAt": t0 + 360_000,
            "toolEvents": []
        }),
    );
    assert_eq!(r_heavy["emitted"].as_array().unwrap().len(), 0);
}

#[test]
fn real_time_decay_fades_to_silence_without_new_rounds() {
    let (_tmp, paths) = temp_paths();
    let t0 = 1_765_000_000_000_i64;

    let _ = record_event_v3(
        &paths,
        "dafeiyu",
        &json!({
            "emotion": "relieved",
            "intensity": 0.45,
            "causeZh": "卡了 2 次的cargo test 检查刚跑通",
            "wallAt": t0,
        }),
    )
    .unwrap();

    let st0 = read_state_v3_at(&paths, "dafeiyu", t0 + 60_000, 2, true);
    assert_eq!(st0["episodeView"]["empty"], false);
    assert!(st0["episodeView"]["rendered"].as_str().unwrap().contains("如释重负"));

    let st45 = read_state_v3_at(&paths, "dafeiyu", t0 + 45 * 60_000, 2, true);
    assert_eq!(st45["episodeView"]["empty"], false);
    assert!(st45["episodeView"]["rendered"].as_str().unwrap().contains("45分钟前"));

    let st180 = read_state_v3_at(&paths, "dafeiyu", t0 + 180 * 60_000, 2, true);
    assert_eq!(st180["episodeView"]["empty"], true);
    assert_eq!(st180["episodeView"]["items"].as_array().unwrap().len(), 0);
    assert_eq!(st180["episodeView"]["rendered"], "");
}

#[test]
fn agent_isolation_single_engine_switch_and_no_dual_write() {
    let (_tmp, paths) = temp_paths();
    let t0 = 1_765_000_000_000_i64;

    let _ = record_event_v3(
        &paths,
        "dafeiyu",
        &json!({
            "emotion": "frustrated",
            "intensity": 0.55,
            "causeZh": "在cargo test 检查上连续失败 3 次",
            "wallAt": t0,
        }),
    )
    .unwrap();

    assert!(paths.emotion_db("dafeiyu").exists());
    assert!(!paths.emotion_db("codex").exists());
    assert!(!paths.main_db().exists(), "main mem.db must never be touched");

    let conn = Connection::open(paths.emotion_db("dafeiyu")).unwrap();
    let has_emo2_mood: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='emo2_mood'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(has_emo2_mood, 0, "v3 must not dual-write to emo2_mood");

    let codex_st = read_state_v3_at(&paths, "codex", t0, 2, true);
    assert_eq!(codex_st["empty"], true);
    assert!(!paths.emotion_db("codex").exists());

    let off_st = dispatch_state(EngineMode::Off, &paths, "dafeiyu", 2, true);
    assert_eq!(off_st["engine"], "off");
    assert_eq!(off_st["episodeView"]["rendered"], "");
    assert_eq!(model_info(EngineMode::V3)["usesLexicon"], false);
    assert_eq!(model_info(EngineMode::Legacy)["engine"], "legacy");

    let missing_cause = dispatch_event(
        EngineMode::V3,
        &paths,
        "dafeiyu",
        &json!({ "emotion": "happy", "intensity": 0.6 }),
    );
    assert!(missing_cause.is_err());
    assert_eq!(missing_cause.unwrap_err().0, 400);

    let _ = dispatch_round(
        EngineMode::Off,
        &paths,
        "dafeiyu",
        &json!({ "steps": 1, "toolCalls": 1 }),
        paths.data_root.as_path(),
    );
}

#[tokio::test]
async fn http_api_preserves_integer_episodes_default_and_enforces_identity() {
    let (_tmp, paths) = temp_paths();
    let state = MemoryState::open(paths).unwrap();
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let client = reqwest::Client::new();

    let no_id_round = client
        .post(format!("{base}/emotion2/round"))
        .json(&json!({ "steps": 2, "toolCalls": 2 }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_id_round.status(), 400);

    let no_id_event = client
        .post(format!("{base}/emotion2/event"))
        .json(&json!({ "emotion": "happy", "causeZh": "测试" }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_id_event.status(), 400);

    let ev: Value = client
        .post(format!("{base}/emotion2/event"))
        .header("x-mem3-agent", "dafeiyu")
        .json(&json!({
            "emotion": "warmth",
            "intensity": 0.55,
            "causeZh": "老大把核心接口评审全权交给我收口"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ev["ok"], true);

    let def_st: Value = client
        .get(format!("{base}/emotion2/state"))
        .header("x-mem3-agent", "dafeiyu")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(def_st["episodes"], 1);
    assert!(def_st.get("episodeView").is_none());

    let view_st: Value = client
        .get(format!("{base}/emotion2/state?view=items&maxItems=2"))
        .header("x-mem3-agent", "dafeiyu")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(view_st["episodes"], 1);
    assert_eq!(view_st["episodeView"]["activeCount"], 1);
    assert_eq!(view_st["episodeView"]["items"][0]["emotion"], "warmth");
    assert!(view_st["episodeView"]["rendered"]
        .as_str()
        .unwrap()
        .contains("暖心"));
}
