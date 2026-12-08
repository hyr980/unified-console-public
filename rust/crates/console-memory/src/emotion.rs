//! Per-agent isolated Emotion2 engine using the exact Node.js 4-table SQLite schema:
//!   `emo2_rounds`, `emo2_mood`, `emo2_relation`, `emo2_episodes`
//! Physical isolation invariants:
//!   - Each agent has its own SQLite DB at `<memory_dir>/emotion/<agentId>.db`
//!   - NEVER creates `emo2_*` tables inside main `mem.db`!
//!   - Reading state for an agent with no DB does NOT create an empty DB file on disk!
//!   - Filters bogus rounds (`steps = 0 AND tool_calls > 0`) out of effort baselines and counts without deleting rows.

use crate::buckets::canonical_agent;
use crate::db::MemoryPaths;
use chrono::Utc;
use rand::Rng;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::time::Duration;

const EMO2_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS emo2_rounds (
  id              INTEGER PRIMARY KEY AUTOINCREMENT,
  round_id        TEXT,
  session_id      TEXT,
  wall_at         INTEGER NOT NULL,
  steps           INTEGER DEFAULT 0,
  tool_calls      INTEGER DEFAULT 0,
  tool_fails      INTEGER DEFAULT 0,
  reasoning_chars INTEGER DEFAULT 0,
  summary_en      TEXT,
  effort          REAL,
  outcome         REAL,
  valence         REAL,
  arousal         REAL,
  dominance       REAL,
  intensity       REAL,
  labels          TEXT,
  raw             TEXT
);
CREATE INDEX IF NOT EXISTS idx_emo2_rounds_at ON emo2_rounds(wall_at);

CREATE TABLE IF NOT EXISTS emo2_mood (
  id        INTEGER PRIMARY KEY AUTOINCREMENT,
  wall_at   INTEGER NOT NULL,
  valence   REAL NOT NULL,
  arousal   REAL NOT NULL,
  label     TEXT,
  round_key TEXT
);

CREATE TABLE IF NOT EXISTS emo2_relation (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  wall_at     INTEGER NOT NULL,
  affinity    REAL,
  trust       REAL,
  felt_valued REAL,
  guilt       REAL,
  investment  REAL,
  round_key   TEXT
);

CREATE TABLE IF NOT EXISTS emo2_episodes (
  id             TEXT PRIMARY KEY,
  owner          TEXT NOT NULL,
  turn           INTEGER,
  session_id     TEXT,
  en             TEXT NOT NULL,
  zh             TEXT,
  category       TEXT NOT NULL,
  valence        REAL NOT NULL,
  arousal        REAL NOT NULL,
  importance     REAL NOT NULL,
  amp0           REAL NOT NULL,
  tau_h          REAL NOT NULL,
  t0             INTEGER NOT NULL,
  round_key      TEXT,
  source_text    TEXT,
  cause_zh       TEXT,
  scope          TEXT DEFAULT 'task',
  last_replay_at INTEGER,
  rumination     INTEGER DEFAULT 0,
  created_at     INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_emo2_ep_t0 ON emo2_episodes(t0);
CREATE INDEX IF NOT EXISTS idx_emo2_ep_owner ON emo2_episodes(owner);
"#;

/// SQL filter excluding bogus debounce rounds (0 steps with >0 tool calls).
pub const SANE_ROUND_SQL: &str = "NOT (steps = 0 AND tool_calls > 0)";

fn category_of(en: &str) -> &'static str {
    match en.to_ascii_lowercase().as_str() {
        "anger" | "annoyance" | "sadness" | "grief" | "disgust" | "disapproval" => "ANGER",
        "admiration" | "amusement" | "approval" | "caring" | "curiosity" | "desire"
        | "excitement" | "gratitude" | "joy" | "love" | "optimism" | "pride"
        | "realization" | "relief" | "surprise" => "PA",
        _ => "NA",
    }
}

fn tau_of(category: &str, importance: f64) -> f64 {
    let base = match category {
        "PA" => 2.0,
        "ANGER" => 20.0,
        _ => 8.0,
    };
    (base * (1.0 + 8.0 * importance.clamp(0.0, 1.0))).min(120.0)
}

fn ensure_table_cols(conn: &Connection, table: &str, cols: &[(&str, &str)]) -> Result<(), String> {
    let existing: HashSet<String> = {
        let mut stmt = conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .map_err(|e| e.to_string())?;
        let set: HashSet<String> = stmt
            .query_map([], |r| r.get::<_, String>(1))
            .map_err(|e| e.to_string())?
            .filter_map(|r| r.ok())
            .collect();
        set
    };
    for (name, ty) in cols {
        if !existing.contains(*name) {
            conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {name} {ty}"), [])
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn open_emotion_db_rw(paths: &MemoryPaths, agent_id: &str) -> Result<Connection, String> {
    let aid = canonical_agent(Some(agent_id));
    let _ = fs::create_dir_all(paths.emotion_dir());
    let file = paths.emotion_db(&aid);
    let mut conn = Connection::open(&file).map_err(|e| e.to_string())?;
    let _ = conn.busy_timeout(Duration::from_millis(5000));
    conn.execute_batch("PRAGMA journal_mode = WAL;")
        .map_err(|e| e.to_string())?;
    conn.execute_batch(EMO2_SCHEMA).map_err(|e| e.to_string())?;

    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    ensure_table_cols(&tx, "emo2_mood", &[("round_key", "TEXT")])?;
    ensure_table_cols(
        &tx,
        "emo2_relation",
        &[("round_key", "TEXT"), ("investment", "REAL")],
    )?;
    ensure_table_cols(&tx, "emo2_episodes", &[("round_key", "TEXT")])?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(conn)
}

fn label_from_va(valence: f64, arousal: f64) -> &'static str {
    if valence >= 0.45 && arousal >= 0.35 {
        "畅快"
    } else if valence >= 0.25 {
        "如释重负"
    } else if valence <= -0.45 && arousal >= 0.4 {
        "焦躁"
    } else if valence <= -0.25 {
        "受挫"
    } else {
        "平静"
    }
}

fn latest_mood(conn: &Connection) -> (f64, f64, String, Option<i64>) {
    conn.query_row(
        "SELECT valence, arousal, COALESCE(label,'平静'), wall_at FROM emo2_mood ORDER BY id DESC LIMIT 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, Some(r.get::<_, i64>(3)?))),
    )
    .unwrap_or((0.0, 0.0, "平静".to_string(), None))
}

fn latest_relation(conn: &Connection) -> (f64, f64, f64, f64, f64) {
    conn.query_row(
        "SELECT COALESCE(affinity,0.0), COALESCE(trust,0.0), COALESCE(felt_valued,0.0), COALESCE(guilt,0.0), COALESCE(investment,0.0)
         FROM emo2_relation ORDER BY id DESC LIMIT 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )
    .unwrap_or((0.0, 0.0, 0.0, 0.0, 0.0))
}

pub fn record_round(paths: &MemoryPaths, agent_id: &str, body: &Value) -> Value {
    let models = paths.data_root.parent().unwrap_or(&paths.data_root).join("models");
    record_round_with_models(paths, agent_id, body, &models)
}

pub(crate) fn record_round_with_models(paths: &MemoryPaths, agent_id: &str, body: &Value, models_root: &std::path::Path) -> Value {
    crate::emotion_engine::dispatch_round(
        crate::emotion_engine::active_engine_mode(),
        paths,
        agent_id,
        body,
        models_root,
    )
}

pub(crate) fn legacy_record_round_with_models(paths: &MemoryPaths, agent_id: &str, body: &Value, models_root: &std::path::Path) -> Value {
    let aid = canonical_agent(Some(agent_id));
    let conn = match open_emotion_db_rw(paths, &aid) {
        Ok(c) => c,
        Err(e) => return json!({ "ok": false, "error": e }),
    };

    let round_id = body.get("roundId").and_then(|v| v.as_str()).unwrap_or("");
    let session_id = body.get("sessionId").and_then(|v| v.as_str()).unwrap_or("");
    let steps = body.get("steps").and_then(|v| v.as_i64()).unwrap_or(0);
    let tool_calls = body.get("toolCalls").and_then(|v| v.as_i64()).unwrap_or(0);
    let tool_fails = body.get("toolFails").and_then(|v| v.as_i64()).unwrap_or(0);
    let reasoning_chars = body.get("reasoningChars").and_then(|v| v.as_i64()).unwrap_or(0);
    let aborted = body.get("aborted").and_then(|v| v.as_bool()).unwrap_or(false);
    let wall_at = body
        .get("wallAt")
        .and_then(|v| v.as_i64())
        .unwrap_or_else(|| Utc::now().timestamp_millis());

    let baseline_tools: f64 = conn
        .query_row(
            &format!("SELECT COALESCE(AVG(tool_calls), 8.0) FROM (SELECT tool_calls FROM emo2_rounds WHERE {SANE_ROUND_SQL} ORDER BY wall_at DESC LIMIT 20)"),
            [],
            |r| r.get(0),
        )
        .unwrap_or(8.0_f64)
        .max(1.0_f64);
    let effort = ((tool_calls as f64 / (baseline_tools * 2.0))
        + (steps as f64 / 30.0)
        + (reasoning_chars as f64 / 30000.0))
        .clamp(0.0, 1.0);

    let (outcome, valence, arousal, dominance): (f64, f64, f64, f64) = if aborted {
        (-0.8, -0.55, 0.55, -0.4)
    } else if tool_fails > 0 {
        (-0.2, -0.15, 0.35 + effort * 0.2, 0.1)
    } else {
        (0.6, 0.25 + effort * 0.35, 0.2 + effort * 0.3, 0.4)
    };
    let intensity = (valence.abs().max(arousal)).clamp(0.0, 1.0);
    // Load optional local data at runtime; no lexicon is compiled into the binary.
    let text_signal = body.get("userText").or_else(|| body.get("text"))
        .or_else(|| body.get("utterance")).and_then(Value::as_str)
        .and_then(|text| crate::user_emotion::analyze(models_root, text));
    let (mut valence, mut arousal) = (valence, arousal);
    let (text_label, text_category) = if let Some(w) = text_signal {
        valence = (valence * 0.4 + w.v * 0.6).clamp(-1.0, 1.0);
        arousal = (arousal * 0.4 + w.a.abs() * 0.6).clamp(0.0, 1.0);
        (Some(w.zh), Some(w.category))
    } else { (None, None) };

    let label = label_from_va(valence, arousal);
    // 标签：有用户情绪信号时以它为准 —— 界面要显示的是"人此刻怎么了"，
    // 而工具日志那条只能说明"活干得怎么样"。
    let mut labels_vec: Vec<String> = vec![label.to_string()];
    if let Some(t) = text_label.as_ref() {
        if !labels_vec.iter().any(|x| x == t) {
            labels_vec.push(t.to_string());
        }
    }
    let labels_json = json!(labels_vec).to_string();
    let round_key = if !round_id.is_empty() {
        Some(format!("{session_id}:{round_id}"))
    } else {
        None
    };

    let _ = conn.execute(
        "INSERT INTO emo2_rounds (round_id, session_id, wall_at, steps, tool_calls, tool_fails, reasoning_chars, effort, outcome, valence, arousal, dominance, intensity, labels, raw)
         VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        params![
            round_id,
            session_id,
            wall_at,
            steps,
            tool_calls,
            tool_fails,
            reasoning_chars,
            effort,
            outcome,
            valence,
            arousal,
            dominance,
            intensity,
            labels_json,
            body.to_string(),
        ],
    );

    let (prev_v, prev_a, _, _) = latest_mood(&conn);
    let (aff, trust, fv, guilt, inv) = latest_relation(&conn);
    let next_v = (prev_v * 0.75 + valence * 0.25).clamp(-1.0, 1.0);
    let next_a = (prev_a * 0.75 + arousal * 0.25).clamp(0.0, 1.0);
    let mood = label_from_va(next_v, next_a);
    let _ = conn.execute(
        "INSERT INTO emo2_mood (wall_at, valence, arousal, label, round_key) VALUES (?,?,?,?,?)",
        params![wall_at, next_v, next_a, mood, round_key],
    );
    let next_inv = (inv + effort * 0.02).min(1.0);
    let _ = conn.execute(
        "INSERT INTO emo2_relation (wall_at, affinity, trust, felt_valued, guilt, investment, round_key) VALUES (?,?,?,?,?,?,?)",
        params![wall_at, aff, trust, fv, guilt, next_inv, round_key],
    );

    json!({
        "ok": true,
        "agentId": aid,
        "effort": (effort * 1000.0).round() / 1000.0,
        // ⚠️ `label` 是**自评**（这轮活干得怎么样，五个固定档）。
        //    用户说了什么另有一格 `userEmotion` —— 两者不是一回事，
        //    混在一格会让"我干得挺顺"盖掉"他正在发火"。
        "label": label,
        "userEmotion": text_label,
        "userEmotionCategory": text_category,
        "labels": labels_vec.clone(),
        "state": {
            "mood": mood,
            "valence": (next_v * 1000.0).round() / 1000.0,
            "arousal": (next_a * 1000.0).round() / 1000.0,
            "dominance": (dominance * 1000.0).round() / 1000.0,
            "relation": (aff * 1000.0).round() / 1000.0,
        }
    })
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

pub(crate) fn legacy_record_event(paths: &MemoryPaths, agent_id: &str, body: &Value) -> Value {
    let aid = canonical_agent(Some(agent_id));
    let conn = match open_emotion_db_rw(paths, &aid) {
        Ok(c) => c,
        Err(e) => return json!({ "ok": false, "error": e }),
    };

    let en = body.get("en").and_then(|v| v.as_str()).unwrap_or("neutral");
    let importance = body.get("importance").and_then(|v| v.as_f64()).unwrap_or(0.3).clamp(0.0, 1.0);
    let valence = body.get("valence").and_then(|v| v.as_f64()).unwrap_or(0.0).clamp(-1.0, 1.0);
    let arousal = body.get("arousal").and_then(|v| v.as_f64()).unwrap_or(0.2).clamp(0.0, 1.0);
    let owner = body.get("owner").and_then(|v| v.as_str()).unwrap_or("self");
    let scope = body.get("scope").and_then(|v| v.as_str()).unwrap_or("task");
    let cause = body.get("cause").and_then(|v| v.as_str());
    let source_text = body.get("sourceText").and_then(|v| v.as_str());
    let now = Utc::now().timestamp_millis();

    let cat = category_of(en);
    let amp0 = (0.8 * importance).clamp(0.05, 1.0);
    let tau_h = tau_of(cat, importance);
    let ep_id = format!("ep-{now}-{:08x}", rand::thread_rng().gen::<u32>());

    let _ = conn.execute(
        "INSERT INTO emo2_episodes (id, owner, en, zh, category, valence, arousal, importance, amp0, tau_h, t0, source_text, cause_zh, scope, created_at)
         VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        params![
            ep_id,
            owner,
            en,
            label_from_va(valence, arousal),
            cat,
            valence,
            arousal,
            importance,
            amp0,
            tau_h,
            now,
            source_text,
            cause,
            scope,
            now
        ],
    );

    let (prev_v, prev_a, _, _) = latest_mood(&conn);
    let (aff, trust, fv, guilt, inv) = latest_relation(&conn);
    let alpha = (0.15 + importance * 0.35).clamp(0.1, 0.5);
    let next_v = (prev_v * (1.0 - alpha) + valence * alpha).clamp(-1.0, 1.0);
    let next_a = (prev_a * (1.0 - alpha) + arousal * alpha).clamp(0.0, 1.0);
    let mood = label_from_va(next_v, next_a);
    let _ = conn.execute(
        "INSERT INTO emo2_mood (wall_at, valence, arousal, label) VALUES (?,?,?,?)",
        params![now, next_v, next_a, mood],
    );

    let next_aff = if scope == "relation" {
        (aff + valence * importance * 0.25).clamp(-1.0, 1.0)
    } else {
        aff
    };
    let _ = conn.execute(
        "INSERT INTO emo2_relation (wall_at, affinity, trust, felt_valued, guilt, investment) VALUES (?,?,?,?,?,?)",
        params![now, next_aff, trust, fv, guilt, inv],
    );

    json!({
        "ok": true,
        "agentId": aid,
        "id": ep_id,
        "en": en,
        "state": {
            "mood": mood,
            "valence": (next_v * 1000.0).round() / 1000.0,
            "arousal": (next_a * 1000.0).round() / 1000.0,
            "dominance": 0.0,
            "relation": (next_aff * 1000.0).round() / 1000.0,
        }
    })
}

/// Strictly READ-ONLY: if `<emotion_dir>/<agentId>.db` does not exist, returns default state
/// WITHOUT creating any file on disk! Reads existing Node.js `emo2_rounds`/`emo2_mood`/`emo2_relation`/`emo2_episodes`.
pub fn read_state(paths: &MemoryPaths, agent_id: &str) -> Value {
    crate::emotion_engine::dispatch_state(
        crate::emotion_engine::active_engine_mode(),
        paths,
        agent_id,
        2,
        false,
    )
}

pub(crate) fn legacy_read_state(paths: &MemoryPaths, agent_id: &str) -> Value {
    let aid = canonical_agent(Some(agent_id));
    let file = paths.emotion_db(&aid);
    if !file.exists() {
        return json!({
            "ok": true,
            "agentId": aid,
            "hasData": false,
            "rounds": 0,
            "episodes": 0,
            "state": {
                "mood": "平静",
                "valence": 0.0,
                "arousal": 0.0,
                "dominance": 0.0,
                "relation": 0.0,
                "ageMinutes": null,
            }
        });
    }
    let Ok(conn) = Connection::open_with_flags(&file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return json!({ "ok": true, "agentId": aid, "hasData": false, "rounds": 0, "episodes": 0 });
    };
    let sane_rounds: i64 = conn
        .query_row(
            &format!("SELECT COUNT(*) FROM emo2_rounds WHERE {SANE_ROUND_SQL}"),
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let ep_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM emo2_episodes", [], |r| r.get(0))
        .unwrap_or(0);
    let last_round_dom: f64 = conn
        .query_row(
            "SELECT COALESCE(dominance, 0.0) FROM emo2_rounds ORDER BY wall_at DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0.0);
    let (v, a, mood, updated_at) = latest_mood(&conn);
    let (aff, trust, fv, guilt, inv) = latest_relation(&conn);
    let has_data = updated_at.is_some() || sane_rounds > 0 || ep_count > 0;
    let now = Utc::now().timestamp_millis();
    let age_min = updated_at.map(|ts| (((now - ts).max(0) as f64) / 60000.0 * 10.0).round() / 10.0);

    json!({
        "ok": true,
        "agentId": aid,
        "hasData": has_data,
        "rounds": sane_rounds,
        "episodes": ep_count,
        "mood": { "valence": v, "arousal": a, "label": mood, "wallAt": updated_at },
        "relation": { "affinity": aff, "trust": trust, "feltValued": fv, "guilt": guilt, "investment": inv },
        "state": {
            "mood": mood,
            "valence": v,
            "arousal": a,
            "dominance": last_round_dom,
            "relation": aff,
            "updatedAt": updated_at,
            "ageMinutes": age_min,
        }
    })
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
