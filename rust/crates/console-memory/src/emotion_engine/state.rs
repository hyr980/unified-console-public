//! Layer 3: State Storage & Real-Time Decay.
//!
//! Physical isolation invariants:
//! - Each agent has its own SQLite DB at `<memory_dir>/emotion/<agentId>.db`.
//! - NEVER touches main `mem.db`.
//! - Read-only state queries NEVER create an empty DB file on disk.
//! - Uses dedicated `emo3_*` tables scoped by `(workspace, session_id, check_key)` with ZERO
//!   dual-write to `emo2_*`; legacy v1/v2 engines are retired while existing `emo2_*` user rows stay read-only compatible.

use crate::buckets::canonical_agent;
use crate::db::MemoryPaths;
use crate::emotion_engine::types::{
    ActiveEpisodeView, AppraisalOutcome, BlockerRecord, EmotionEpisode, EmotionKind,
    RecentRoundSnap, RoundFact,
};
use rusqlite::{params, Connection, OpenFlags};
use std::collections::HashMap;
use std::fs;
use std::time::Duration;

/// Episodes whose decayed real-time amplitude drops below this threshold fade into calm silence.
pub const SHOW_THRESHOLD: f64 = 0.15;
/// Fast-fade time constant (hours) applied after a blocker is resolved (~9 min).
pub const RESOLVED_TAU_H: f64 = 0.15;

const EMO3_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS emo3_rounds (
  id              INTEGER PRIMARY KEY AUTOINCREMENT,
  round_id        TEXT NOT NULL DEFAULT '',
  session_id      TEXT NOT NULL DEFAULT '',
  workspace       TEXT NOT NULL DEFAULT '',
  wall_at         INTEGER NOT NULL,
  steps           INTEGER NOT NULL DEFAULT 0,
  tool_calls      INTEGER NOT NULL DEFAULT 0,
  tool_fails      INTEGER NOT NULL DEFAULT 0,
  aborted         INTEGER NOT NULL DEFAULT 0,
  task_key        TEXT,
  created_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_emo3_rounds_at ON emo3_rounds(wall_at);
CREATE INDEX IF NOT EXISTS idx_emo3_rounds_scope ON emo3_rounds(workspace, session_id, wall_at);

CREATE TABLE IF NOT EXISTS emo3_blockers (
  workspace       TEXT NOT NULL DEFAULT '',
  session_id      TEXT NOT NULL,
  check_key       TEXT NOT NULL,
  label_zh        TEXT NOT NULL,
  fail_count      INTEGER NOT NULL DEFAULT 0,
  last_error_code TEXT,
  first_at        INTEGER NOT NULL,
  last_at         INTEGER NOT NULL,
  status          TEXT NOT NULL DEFAULT 'open',
  resolved_at     INTEGER,
  PRIMARY KEY (workspace, session_id, check_key)
);

CREATE TABLE IF NOT EXISTS emo3_episodes (
  id              TEXT PRIMARY KEY,
  emotion_key     TEXT NOT NULL,
  zh              TEXT NOT NULL,
  amp0            REAL NOT NULL,
  tau_h           REAL NOT NULL,
  t0              INTEGER NOT NULL,
  cause_zh        TEXT NOT NULL,
  source          TEXT NOT NULL DEFAULT 'auto_rule',
  workspace       TEXT NOT NULL DEFAULT '',
  session_id      TEXT NOT NULL DEFAULT '',
  check_key       TEXT,
  evidence_json   TEXT,
  resolved_at     INTEGER,
  created_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_emo3_ep_t0 ON emo3_episodes(t0);
CREATE INDEX IF NOT EXISTS idx_emo3_ep_scope ON emo3_episodes(workspace, session_id, check_key);
"#;

pub fn open_v3_db_rw(paths: &MemoryPaths, agent_id: &str) -> Result<Connection, String> {
    let aid = canonical_agent(Some(agent_id));
    let _ = fs::create_dir_all(paths.emotion_dir());
    let file = paths.emotion_db(&aid);
    let conn = Connection::open(&file).map_err(|e| e.to_string())?;
    let _ = conn.busy_timeout(Duration::from_millis(5000));
    conn.execute_batch("PRAGMA journal_mode = WAL;")
        .map_err(|e| e.to_string())?;
    conn.execute_batch(EMO3_SCHEMA).map_err(|e| e.to_string())?;
    Ok(conn)
}

pub fn open_db_ro(paths: &MemoryPaths, agent_id: &str) -> Option<Connection> {
    let aid = canonical_agent(Some(agent_id));
    let file = paths.emotion_db(&aid);
    if !file.exists() {
        return None;
    }
    let conn = Connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(2000));
    Some(conn)
}

pub fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1 LIMIT 1",
        params![name],
        |_| Ok(1_i64),
    )
    .is_ok()
}

/// Check idempotency for `(workspace, session_id, round_id)` when `round_id` is non-empty.
pub fn is_duplicate_round(
    conn: &Connection,
    workspace: &str,
    session_id: &str,
    round_id: &str,
) -> bool {
    if round_id.is_empty() {
        return false;
    }
    conn.query_row(
        "SELECT 1 FROM emo3_rounds WHERE workspace = ?1 AND session_id = ?2 AND round_id = ?3 LIMIT 1",
        params![workspace, session_id, round_id],
        |_| Ok(1_i64),
    )
    .is_ok()
}

pub fn load_open_blockers(
    conn: &Connection,
    workspace: &str,
    session_id: &str,
) -> Vec<BlockerRecord> {
    let mut out = Vec::new();
    let Ok(mut stmt) = conn.prepare(
        "SELECT workspace, session_id, check_key, label_zh, fail_count, last_error_code, first_at, last_at, status, resolved_at
         FROM emo3_blockers WHERE workspace = ?1 AND session_id = ?2 AND status = 'open'",
    ) else {
        return out;
    };
    if let Ok(rows) = stmt.query_map(params![workspace, session_id], |r| {
        Ok(BlockerRecord {
            workspace: r.get(0)?,
            session_id: r.get(1)?,
            check_key: r.get(2)?,
            label_zh: r.get(3)?,
            fail_count: r.get(4)?,
            last_error_code: r.get(5)?,
            first_at: r.get(6)?,
            last_at: r.get(7)?,
            status: r.get(8)?,
            resolved_at: r.get(9)?,
        })
    }) {
        for r in rows.flatten() {
            out.push(r);
        }
    }
    out
}

pub fn load_recent_rounds(
    conn: &Connection,
    workspace: &str,
    session_id: &str,
    limit: i64,
) -> Vec<RecentRoundSnap> {
    let mut out = Vec::new();
    let Ok(mut stmt) = conn.prepare(
        "SELECT COALESCE(workspace,''), session_id, wall_at, steps, tool_calls, tool_fails, aborted
         FROM emo3_rounds
         WHERE COALESCE(workspace,'') = ?1 AND session_id = ?2
         ORDER BY wall_at DESC, id DESC LIMIT ?3",
    ) else {
        return out;
    };
    if let Ok(rows) = stmt.query_map(params![workspace, session_id, limit], |r| {
        Ok(RecentRoundSnap {
            workspace: r.get(0)?,
            session_id: r.get(1)?,
            wall_at: r.get(2)?,
            steps: r.get(3)?,
            tool_calls: r.get(4)?,
            tool_fails: r.get(5)?,
            aborted: r.get::<_, i64>(6)? != 0,
        })
    }) {
        for r in rows.flatten() {
            out.push(r);
        }
    }
    out
}

pub fn load_recent_episodes(conn: &Connection, limit: i64) -> Vec<EmotionEpisode> {
    let mut out = Vec::new();
    if !table_exists(conn, "emo3_episodes") {
        return out;
    }
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, emotion_key, amp0, tau_h, t0, cause_zh, source, COALESCE(workspace,''), COALESCE(session_id,''), check_key, evidence_json, resolved_at
         FROM emo3_episodes ORDER BY t0 DESC LIMIT ?1",
    ) else {
        return out;
    };
    if let Ok(rows) = stmt.query_map(params![limit], |r| {
        let key: String = r.get(1)?;
        let emotion = EmotionKind::parse(&key, "task").unwrap_or(EmotionKind::Calm);
        Ok(EmotionEpisode {
            id: r.get(0)?,
            emotion,
            amp0: r.get(2)?,
            tau_h: r.get(3)?,
            t0: r.get(4)?,
            cause_zh: r.get(5)?,
            source: r.get(6)?,
            workspace: r.get(7)?,
            session_id: r.get(8)?,
            check_key: r.get(9)?,
            evidence_json: r.get(10)?,
            resolved_at: r.get(11)?,
        })
    }) {
        for r in rows.flatten() {
            if r.emotion != EmotionKind::Calm {
                out.push(r);
            }
        }
    }
    out
}

pub fn load_recent_episodes_for_session(
    conn: &Connection,
    workspace: &str,
    session_id: &str,
    limit: i64,
) -> Vec<EmotionEpisode> {
    let mut out = Vec::new();
    if !table_exists(conn, "emo3_episodes") {
        return out;
    }
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, emotion_key, amp0, tau_h, t0, cause_zh, source, COALESCE(workspace,''), COALESCE(session_id,''), check_key, evidence_json, resolved_at
         FROM emo3_episodes
         WHERE COALESCE(workspace,'') = ?1 AND COALESCE(session_id,'') = ?2
         ORDER BY t0 DESC LIMIT ?3",
    ) else {
        return out;
    };
    if let Ok(rows) = stmt.query_map(params![workspace, session_id, limit], |r| {
        let key: String = r.get(1)?;
        let emotion = EmotionKind::parse(&key, "task").unwrap_or(EmotionKind::Calm);
        Ok(EmotionEpisode {
            id: r.get(0)?,
            emotion,
            amp0: r.get(2)?,
            tau_h: r.get(3)?,
            t0: r.get(4)?,
            cause_zh: r.get(5)?,
            source: r.get(6)?,
            workspace: r.get(7)?,
            session_id: r.get(8)?,
            check_key: r.get(9)?,
            evidence_json: r.get(10)?,
            resolved_at: r.get(11)?,
        })
    }) {
        for r in rows.flatten() {
            if r.emotion != EmotionKind::Calm {
                out.push(r);
            }
        }
    }
    out
}

pub fn persist_round_and_outcome(
    conn: &mut Connection,
    fact: &RoundFact,
    outcome: &AppraisalOutcome,
) -> Result<(), String> {
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;

    tx.execute(
        "INSERT INTO emo3_rounds (round_id, session_id, workspace, wall_at, steps, tool_calls, tool_fails, aborted, task_key, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            fact.round_id,
            fact.session_id,
            fact.workspace_key,
            fact.wall_at,
            fact.steps,
            fact.tool_calls,
            fact.tool_fails,
            if fact.aborted { 1_i64 } else { 0_i64 },
            fact.task_key,
            fact.wall_at,
        ],
    )
    .map_err(|e| e.to_string())?;

    for b in &outcome.upsert_blockers {
        tx.execute(
            "INSERT INTO emo3_blockers (workspace, session_id, check_key, label_zh, fail_count, last_error_code, first_at, last_at, status, resolved_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(workspace, session_id, check_key) DO UPDATE SET
               label_zh = excluded.label_zh,
               fail_count = excluded.fail_count,
               last_error_code = excluded.last_error_code,
               first_at = CASE WHEN emo3_blockers.status = 'resolved' THEN excluded.first_at ELSE emo3_blockers.first_at END,
               last_at = excluded.last_at,
               status = excluded.status,
               resolved_at = excluded.resolved_at",
            params![
                b.workspace,
                b.session_id,
                b.check_key,
                b.label_zh,
                b.fail_count,
                b.last_error_code,
                b.first_at,
                b.last_at,
                b.status,
                b.resolved_at,
            ],
        )
        .map_err(|e| e.to_string())?;
    }

    for (ws, sid, key, resolved_at) in &outcome.resolve_check_keys {
        tx.execute(
            "UPDATE emo3_episodes SET resolved_at = ?1
             WHERE workspace = ?2 AND session_id = ?3 AND check_key = ?4
               AND emotion_key IN ('frustrated', 'anxious') AND resolved_at IS NULL",
            params![resolved_at, ws, sid, key],
        )
        .map_err(|e| e.to_string())?;
    }

    for ep in &outcome.new_episodes {
        tx.execute(
            "INSERT INTO emo3_episodes (id, emotion_key, zh, amp0, tau_h, t0, cause_zh, source, workspace, session_id, check_key, evidence_json, resolved_at, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                ep.id,
                ep.emotion.key(),
                ep.emotion.zh(),
                ep.amp0,
                ep.tau_h,
                ep.t0,
                ep.cause_zh,
                ep.source,
                ep.workspace,
                ep.session_id,
                ep.check_key,
                ep.evidence_json,
                ep.resolved_at,
                ep.t0,
            ],
        )
        .map_err(|e| e.to_string())?;
    }

    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

pub fn persist_episode(conn: &mut Connection, ep: &EmotionEpisode) -> Result<(), String> {
    conn.execute(
        "INSERT INTO emo3_episodes (id, emotion_key, zh, amp0, tau_h, t0, cause_zh, source, workspace, session_id, check_key, evidence_json, resolved_at, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            ep.id,
            ep.emotion.key(),
            ep.emotion.zh(),
            ep.amp0,
            ep.tau_h,
            ep.t0,
            ep.cause_zh,
            ep.source,
            ep.workspace,
            ep.session_id,
            ep.check_key,
            ep.evidence_json,
            ep.resolved_at,
            ep.t0,
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Real-time exponential decay formula for a single episode at timestamp `now_ms`.
pub fn decayed_intensity(ep: &EmotionEpisode, now_ms: i64) -> f64 {
    if !ep.tau_h.is_finite() || !ep.amp0.is_finite() || ep.tau_h <= 0.0 || ep.amp0 <= 0.0 {
        return 0.0;
    }
    let dt_h = ((now_ms - ep.t0).max(0) as f64) / 3_600_000.0;
    if let Some(res_at) = ep.resolved_at {
        if now_ms >= res_at {
            let dt_before_h = ((res_at - ep.t0).max(0) as f64) / 3_600_000.0;
            let amp_at_resolve = ep.amp0 * (-dt_before_h / ep.tau_h).exp();
            let dt_after_h = ((now_ms - res_at).max(0) as f64) / 3_600_000.0;
            return (amp_at_resolve * (-dt_after_h / RESOLVED_TAU_H).exp()).clamp(0.0, 1.0);
        }
    }
    (ep.amp0 * (-dt_h / ep.tau_h).exp()).clamp(0.0, 1.0)
}

/// Project persisted episodes at `now_ms`: decay, filter by `SHOW_THRESHOLD`, deduplicate by
/// emotion keeping the strongest active instance, sort descending, and cap to `max_items`.
pub fn compute_active_views(
    episodes: &[EmotionEpisode],
    now_ms: i64,
    max_items: usize,
) -> Vec<ActiveEpisodeView> {
    let mut best_by_emotion: HashMap<EmotionKind, ActiveEpisodeView> = HashMap::new();

    for ep in episodes {
        if ep.emotion == EmotionKind::Calm || ep.cause_zh.trim().is_empty() {
            continue;
        }
        let intensity = decayed_intensity(ep, now_ms);
        if intensity < SHOW_THRESHOLD {
            continue;
        }
        let age_min = (((now_ms - ep.t0).max(0) as f64) / 60_000.0 * 10.0).round() / 10.0;
        let evidence = ep
            .evidence_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok());
        let view = ActiveEpisodeView {
            id: ep.id.clone(),
            emotion: ep.emotion.key(),
            zh: ep.emotion.zh(),
            intensity: (intensity * 1000.0).round() / 1000.0,
            amp0: (ep.amp0 * 1000.0).round() / 1000.0,
            tau_h: ep.tau_h,
            t0: ep.t0,
            age_minutes: age_min,
            cause_zh: ep.cause_zh.clone(),
            source: ep.source.clone(),
            check_key: ep.check_key.clone(),
            evidence,
        };

        match best_by_emotion.get(&ep.emotion) {
            Some(prev) if prev.intensity >= view.intensity => {}
            _ => {
                best_by_emotion.insert(ep.emotion, view);
            }
        }
    }

    let mut items: Vec<ActiveEpisodeView> = best_by_emotion.into_values().collect();
    items.sort_by(|a, b| {
        b.intensity
            .partial_cmp(&a.intensity)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.t0.cmp(&a.t0))
    });
    items.truncate(max_items.clamp(1, 3));
    items
}

/// Summary snapshot read from `<agentId>.db` (strictly read-only).
pub struct ReadSnapshot {
    pub has_v3_tables: bool,
    pub has_data: bool,
    pub rounds: i64,
    pub total_episodes: i64,
    pub active_items: Vec<ActiveEpisodeView>,
    pub legacy_mood: Option<(f64, f64, String, Option<i64>, f64, f64)>,
}

pub fn read_snapshot(
    paths: &MemoryPaths,
    agent_id: &str,
    now_ms: i64,
    max_items: usize,
) -> ReadSnapshot {
    let Some(conn) = open_db_ro(paths, agent_id) else {
        return ReadSnapshot {
            has_v3_tables: false,
            has_data: false,
            rounds: 0,
            total_episodes: 0,
            active_items: Vec::new(),
            legacy_mood: None,
        };
    };

    let has_v3 = table_exists(&conn, "emo3_episodes") || table_exists(&conn, "emo3_rounds");
    let v3_rounds: i64 = if table_exists(&conn, "emo3_rounds") {
        conn.query_row("SELECT COUNT(*) FROM emo3_rounds", [], |r| r.get(0))
            .unwrap_or(0)
    } else {
        0
    };
    let v3_ep_count: i64 = if table_exists(&conn, "emo3_episodes") {
        conn.query_row("SELECT COUNT(*) FROM emo3_episodes", [], |r| r.get(0))
            .unwrap_or(0)
    } else {
        0
    };

    let episodes = load_recent_episodes(&conn, 100);
    let active_items = compute_active_views(&episodes, now_ms, max_items);

    let legacy_rounds: i64 = if table_exists(&conn, "emo2_rounds") {
        conn.query_row(
            "SELECT COUNT(*) FROM emo2_rounds WHERE NOT (steps = 0 AND tool_calls > 0)",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0)
    } else {
        0
    };
    let legacy_ep_count: i64 = if table_exists(&conn, "emo2_episodes") {
        conn.query_row("SELECT COUNT(*) FROM emo2_episodes", [], |r| r.get(0))
            .unwrap_or(0)
    } else {
        0
    };

    let legacy_mood = if !has_v3 && table_exists(&conn, "emo2_mood") {
        let m: Option<(f64, f64, String, Option<i64>)> = conn
            .query_row(
                "SELECT valence, arousal, COALESCE(label,'平静'), wall_at FROM emo2_mood ORDER BY id DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, Some(r.get::<_, i64>(3)?))),
            )
            .ok();
        let dom: f64 = if table_exists(&conn, "emo2_rounds") {
            conn.query_row(
                "SELECT COALESCE(dominance, 0.0) FROM emo2_rounds ORDER BY wall_at DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0.0)
        } else {
            0.0
        };
        let aff: f64 = if table_exists(&conn, "emo2_relation") {
            conn.query_row(
                "SELECT COALESCE(affinity, 0.0) FROM emo2_relation ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0.0)
        } else {
            0.0
        };
        m.map(|(v, a, l, ts)| (v, a, l, ts, dom, aff))
    } else {
        None
    };

    let has_v3_data = v3_rounds > 0 || v3_ep_count > 0;
    let rounds = if has_v3_data { v3_rounds } else { legacy_rounds };
    let total_episodes = if has_v3_data { v3_ep_count } else { legacy_ep_count };
    let has_data = rounds > 0 || total_episodes > 0 || legacy_mood.is_some();

    ReadSnapshot {
        has_v3_tables: has_v3,
        has_data,
        rounds,
        total_episodes,
        active_items,
        legacy_mood,
    }
}
