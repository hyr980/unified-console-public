// SPDX-License-Identifier: GPL-3.0-only
//! 有效小时：只有记录了实际活动的本地小时才计入热度衰减。维护和单纯墙钟流逝不计入。
use std::collections::BTreeSet;

use chrono::{Offset, TimeZone};
use rusqlite::{Connection, OptionalExtension};

use crate::{MemoryError, MemoryStore, Result};

const HOUR: i64 = 3_600_000;

pub(crate) fn hour_mark(ms: i64) -> i64 {
    match chrono::Local.timestamp_millis_opt(ms).single() {
        Some(t) => {
            let offset = t.offset().fix().local_minus_utc() as i64 * 1000;
            (ms + offset).div_euclid(HOUR) * HOUR - offset
        }
        None => ms.div_euclid(HOUR) * HOUR,
    }
}

pub(crate) const CORE_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS effective_activity_hours (
 hour_start_ms INTEGER PRIMARY KEY
);
"#;

pub(crate) fn init_core(conn: &Connection) -> Result<()> {
    let existed: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='effective_activity_hours')",
        [], |r| r.get(0),
    )?;
    conn.execute_batch("SAVEPOINT ucm_effective_init")?;
    let result = (|| -> Result<()> {
        conn.execute_batch(CORE_SCHEMA)?;
        if !existed {
            conn.execute_batch(r#"
INSERT OR IGNORE INTO effective_activity_hours(hour_start_ms)
 SELECT DISTINCT (CAST(strftime('%s', strftime('%Y-%m-%d %H:00:00', (created_at_ms) / 1000, 'unixepoch', 'localtime'), 'utc') AS INTEGER) * 1000) FROM commits WHERE created_at_ms IS NOT NULL;
INSERT OR IGNORE INTO effective_activity_hours(hour_start_ms)
 SELECT DISTINCT (CAST(strftime('%s', strftime('%Y-%m-%d %H:00:00', (read_at_ms) / 1000, 'unixepoch', 'localtime'), 'utc') AS INTEGER) * 1000) FROM read_log WHERE read_at_ms IS NOT NULL;
"#)?;
        }
        conn.execute_batch(r#"
CREATE TRIGGER IF NOT EXISTS effective_activity_commit
AFTER INSERT ON commits
WHEN NEW.created_at_ms IS NOT NULL
BEGIN
 INSERT OR IGNORE INTO effective_activity_hours(hour_start_ms)
 VALUES ((CAST(strftime('%s', strftime('%Y-%m-%d %H:00:00', (NEW.created_at_ms) / 1000, 'unixepoch', 'localtime'), 'utc') AS INTEGER) * 1000));
END;
CREATE TRIGGER IF NOT EXISTS effective_activity_read
AFTER INSERT ON read_log
WHEN NEW.read_at_ms IS NOT NULL
BEGIN
 INSERT OR IGNORE INTO effective_activity_hours(hour_start_ms)
 VALUES ((CAST(strftime('%s', strftime('%Y-%m-%d %H:00:00', (NEW.read_at_ms) / 1000, 'unixepoch', 'localtime'), 'utc') AS INTEGER) * 1000));
END;
CREATE TABLE IF NOT EXISTS recall_expansion_ledger (
 recall_id TEXT NOT NULL,
 object_internal_id INTEGER NOT NULL,
 turn_key TEXT NOT NULL,
 expanded_at_ms INTEGER NOT NULL,
 heated INTEGER NOT NULL,
 heat REAL NOT NULL,
 PRIMARY KEY(recall_id, object_internal_id),
 UNIQUE(turn_key, object_internal_id)
);
CREATE TRIGGER IF NOT EXISTS recall_expansion_forget
AFTER UPDATE OF forgotten ON content_objects
WHEN NEW.forgotten=1
BEGIN
 DELETE FROM recall_expansion_ledger WHERE object_internal_id=NEW.internal_id;
END;
"#)?;
        Ok(())
    })();
    finish(conn, result)
}

pub(crate) fn init_transcript(conn: &Connection) -> Result<()> {
    let existed: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='effective_activity_hours')",
        [], |r| r.get(0),
    )?;
    conn.execute_batch("SAVEPOINT ucm_effective_init")?;
    let result = (|| -> Result<()> {
        conn.execute_batch(CORE_SCHEMA)?;
        if !existed {
            conn.execute_batch(r#"
INSERT OR IGNORE INTO effective_activity_hours(hour_start_ms)
 SELECT DISTINCT (CAST(strftime('%s', strftime('%Y-%m-%d %H:00:00', (created_at_ms) / 1000, 'unixepoch', 'localtime'), 'utc') AS INTEGER) * 1000) FROM transcript_entries WHERE created_at_ms IS NOT NULL;
"#)?;
        }
        conn.execute_batch(r#"
CREATE TRIGGER IF NOT EXISTS effective_activity_transcript
AFTER INSERT ON transcript_entries
WHEN NEW.created_at_ms IS NOT NULL
BEGIN
 INSERT OR IGNORE INTO effective_activity_hours(hour_start_ms)
 VALUES ((CAST(strftime('%s', strftime('%Y-%m-%d %H:00:00', (NEW.created_at_ms) / 1000, 'unixepoch', 'localtime'), 'utc') AS INTEGER) * 1000));
END;
"#)?;
        Ok(())
    })();
    finish(conn, result)
}

fn finish(conn: &Connection, result: Result<()>) -> Result<()> {
    match result {
        Ok(()) => {
            conn.execute_batch("RELEASE ucm_effective_init")?;
            Ok(())
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK TO ucm_effective_init; RELEASE ucm_effective_init;");
            Err(e)
        }
    }
}

pub(crate) fn elapsed_ms(s: &MemoryStore, from: i64, to: i64) -> Result<i64> {
    if to <= from {
        return Ok(0);
    }
    let mut marks = BTreeSet::new();
    for conn in [&s.core, s.transcript()] {
        let mut stmt = conn.prepare_cached(
            "SELECT hour_start_ms FROM effective_activity_hours
             WHERE hour_start_ms > ?1 AND hour_start_ms <= ?2",
        )?;
        for row in stmt.query_map([from, to], |r| r.get::<_, i64>(0))? {
            marks.insert(row?);
        }
    }
    Ok((marks.len() as i64).saturating_mul(HOUR))
}

impl MemoryStore {
    /// 可信宿主报告一次实际会话活动。时间只取服务时钟；同一小时重复报告不累加。
    pub fn record_memory_activity(&mut self) -> Result<()> {
        self.ensure_no_business_tx("record_memory_activity")?;
        self.ensure_content_reads_allowed()?;
        let now = self.now_ms();
        if now < 0 {
            return Err(MemoryError::InvalidArgument("service timestamp must be non-negative".into()));
        }
        self.add_memory_activity_at(now)
    }

    pub(crate) fn add_memory_activity_at(&self, now: i64) -> Result<()> {
        let hour = hour_mark(now);
        let exists: Option<i64> = self.core.query_row(
            "SELECT 1 FROM effective_activity_hours WHERE hour_start_ms=?1",
            [hour], |r| r.get(0),
        ).optional()?;
        if exists.is_none() {
            self.core.execute(
                "INSERT OR IGNORE INTO effective_activity_hours(hour_start_ms) VALUES (?1)",
                [hour],
            )?;
        }
        Ok(())
    }

    /// 截至当前服务时间的有效小时数，供诊断；不计入无活动的空闲时间。
    pub fn effective_hours_since(&self, from_ms: i64) -> Result<i64> {
        self.ensure_content_reads_allowed()?;
        Ok(elapsed_ms(self, from_ms, self.now_ms())? / HOUR)
    }
}
