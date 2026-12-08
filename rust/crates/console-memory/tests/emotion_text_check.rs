//! 情绪引擎「用户情绪隔离 + 旧引擎回退兼容」测试。
//!
//! v3 硬契约：
//! - 绝不把用户自己的抱怨/愤怒/难过当作 Agent 自己的情绪；
//! - 绝不依赖本地不可分发的 `models/emotion-word-vad.json` 词表；
//! - 当显式切回 `EngineMode::Legacy`（`CONSOLE_EMOTION_ENGINE=legacy`）时，旧引擎回退链路仍完整可用。

use console_memory::db::MemoryPaths;
use console_memory::emotion::record_round;
use console_memory::emotion_engine::types::EngineMode;
use console_memory::emotion_engine::{dispatch_round, read_state_v3_at};
use serde_json::json;
use std::path::PathBuf;
use tempfile::TempDir;

fn paths() -> (TempDir, MemoryPaths) {
    let tmp = TempDir::new().unwrap();
    let root: PathBuf = tmp.path().to_path_buf();
    let p = MemoryPaths::new(root.join("data/memory"), root.join("data"));
    std::fs::create_dir_all(root.join("models")).unwrap();
    std::fs::write(
        root.join("models/emotion-word-vad.json"),
        json!({"table":[
            {"en":"anger","zh":"愤怒","v":-0.8,"a":0.6,"d":0.2,"category":"ANGER"},
            {"en":"sadness","zh":"难过","v":-0.5,"a":-0.2,"d":-0.7,"category":"NA"}
        ]})
        .to_string(),
    )
    .unwrap();
    (tmp, p)
}

fn smooth_round(extra: serde_json::Value) -> serde_json::Value {
    let mut v = json!({
        "roundId": "r1",
        "sessionId": "s1",
        "steps": 3,
        "toolCalls": 2,
        "toolFails": 0,
        "reasoningChars": 500,
        "aborted": false,
        "wallAt": 1_765_000_000_000_i64,
    });
    if let (Some(a), Some(b)) = (v.as_object_mut(), extra.as_object()) {
        for (k, val) in b {
            a.insert(k.clone(), val.clone());
        }
    }
    v
}

#[test]
fn v3_ordinary_round_stays_calm_and_ignores_user_anger_or_sadness() {
    let (_t, p) = paths();
    let angry = record_round(
        &p,
        "fish",
        &smooth_round(json!({ "roundId": "r-angry", "userText": "这破东西怎么老是坏，气死我了，我很愤怒" })),
    );
    assert_eq!(angry["ok"], true);
    assert_eq!(angry["engine"], "v3");
    assert_eq!(angry["emitted"].as_array().unwrap().len(), 0);

    let sad = record_round(
        &p,
        "fish",
        &smooth_round(json!({ "roundId": "r-sad", "userText": "他走了，我很难过" })),
    );
    assert_eq!(sad["ok"], true);
    assert_eq!(sad["emitted"].as_array().unwrap().len(), 0);

    let st = read_state_v3_at(&p, "fish", 1_765_000_060_000, 2, true);
    assert_eq!(st["episodeView"]["empty"], true);
    assert_eq!(st["episodeView"]["rendered"], "");
}

#[test]
fn v3_works_without_local_lexicon_file() {
    let (tmp, p) = paths();
    let f = tmp.path().join("models/emotion-word-vad.json");
    std::fs::remove_file(&f).unwrap();
    let r = record_round(&p, "fish", &smooth_round(json!({ "userText": "我很愤怒" })));
    assert_eq!(r["ok"], true);
    assert_eq!(r["engine"], "v3");
    assert_eq!(r["emitted"].as_array().unwrap().len(), 0);
}

#[test]
fn legacy_rollback_mode_remains_functional_when_explicitly_selected() {
    let (tmp, p) = paths();
    let models = tmp.path().join("models");
    let r = dispatch_round(
        EngineMode::Legacy,
        &p,
        "fish",
        &smooth_round(json!({ "userText": "我很愤怒" })),
        &models,
    );
    assert_eq!(r["ok"], true);
    assert_eq!(r["userEmotion"], "愤怒");
}
