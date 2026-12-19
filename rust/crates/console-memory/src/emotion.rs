//! Per-agent isolated Emotion v3 facade.
//! Physical isolation invariants:
//!   - Each agent has its own SQLite DB at `<memory_dir>/emotion/<agentId>.db`
//!   - NEVER creates emotion tables inside main `mem.db`!
//!   - Reading state for an agent with no DB does NOT create an empty DB file on disk!
//!   - Legacy v1/v2 engines are retired; existing `emo2_*` user tables remain read-only compatible via `emotion_engine::state`.

use crate::db::MemoryPaths;
use serde_json::{json, Value};
use std::fs;

/// SQL filter excluding bogus debounce rounds (0 steps with >0 tool calls).
pub const SANE_ROUND_SQL: &str = "NOT (steps = 0 AND tool_calls > 0)";

pub fn record_round(paths: &MemoryPaths, agent_id: &str, body: &Value) -> Value {
    crate::emotion_engine::dispatch_round(
        crate::emotion_engine::active_engine_mode(),
        paths,
        agent_id,
        body,
    )
}

pub fn record_event(paths: &MemoryPaths, agent_id: &str, body: &Value) -> Value {
    match crate::emotion_engine::dispatch_event(
        crate::emotion_engine::active_engine_mode(),
        paths,
        agent_id,
        body,
    ) {
        Ok(v) | Err((_, v)) => v,
    }
}

/// Strictly READ-ONLY: if `<emotion_dir>/<agentId>.db` does not exist, returns default state
/// WITHOUT creating any file on disk!
pub fn read_state(paths: &MemoryPaths, agent_id: &str) -> Value {
    crate::emotion_engine::dispatch_state(
        crate::emotion_engine::active_engine_mode(),
        paths,
        agent_id,
        2,
        false,
    )
}

pub fn list_emotion_agents(paths: &MemoryPaths) -> Value {
    let dir = paths.emotion_dir();
    let mut agents = Vec::new();
    if let Ok(entries) = fs::read_dir(&dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if let Some(aid) = name.strip_suffix(".db") {
                let st = read_state(paths, aid);
                agents.push(json!({
                    "agentId": aid,
                    "db": e.path().to_string_lossy(),
                    "rounds": st["rounds"],
                    "episodes": st["episodes"],
                    "lastAt": st["state"]["updatedAt"],
                    "mood": st["state"]["mood"],
                    "updatedAt": st["state"]["updatedAt"],
                }));
            }
        }
    }
    json!({ "ok": true, "agents": agents })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn emotion_is_physically_isolated_per_agent_and_read_does_not_create_db() {
        let tmp = TempDir::new().unwrap();
        let paths = MemoryPaths::new(tmp.path().join("memory"), tmp.path().to_path_buf());

        let st = read_state(&paths, "ghost");
        assert_eq!(st["hasData"], false);
        assert!(!paths.emotion_db("ghost").exists());

        let _ = record_round(&paths, "fish", &json!({ "steps": 5, "toolCalls": 4, "toolFails": 0 }));
        assert!(paths.emotion_db("fish").exists());
        assert!(!paths.emotion_db("codex").exists());
        assert!(!paths.main_db().exists());

        let _ = record_round(&paths, "fish", &json!({ "steps": 0, "toolCalls": 5 }));
        let fish_st = read_state(&paths, "fish");
        assert_eq!(fish_st["rounds"], 1);
    }
}
