use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{FixedOffset, NaiveDateTime, TimeZone};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

use crate::error::{MemoryError, Result};

/// 展示号时间使用北京时间（UTC+8），不依赖机器本地时区。
const BEIJING_OFFSET_SECS: i32 = 8 * 3600;
const HWM_MAGIC: &str = "UC-MEMORY-V2-HWM";
const ANCHOR_MAGIC: &str = "UC-MEMORY-V2-ANCHOR";

static STORE_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Prefix {
    Tx,
    Pm,
    St,
    Lt,
    Ep,
    Ev,
    Tp,
    Ho,
    Vr,
    Cm,
    Ws,
}

impl Prefix {
    pub fn as_str(self) -> &'static str {
        match self {
            Prefix::Tx => "TX",
            Prefix::Pm => "PM",
            Prefix::St => "ST",
            Prefix::Lt => "LT",
            Prefix::Ep => "EP",
            Prefix::Ev => "EV",
            Prefix::Tp => "TP",
            Prefix::Ho => "HO",
            Prefix::Vr => "VR",
            Prefix::Cm => "CM",
            Prefix::Ws => "WS",
        }
    }

    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "TX" => Ok(Prefix::Tx),
            "PM" => Ok(Prefix::Pm),
            "ST" => Ok(Prefix::St),
            "LT" => Ok(Prefix::Lt),
            "EP" => Ok(Prefix::Ep),
            "EV" => Ok(Prefix::Ev),
            "TP" => Ok(Prefix::Tp),
            "HO" => Ok(Prefix::Ho),
            "VR" => Ok(Prefix::Vr),
            "CM" => Ok(Prefix::Cm),
            "WS" => Ok(Prefix::Ws),
            other => Err(MemoryError::InvalidArgument(format!(
                "unknown display prefix: {other}"
            ))),
        }
    }

    /// 记忆层级晋升序：TX < ST < LT < PM。用于禁止非法逆向降级。
    pub fn promotion_tier(self) -> Option<u8> {
        match self {
            Prefix::Tx => Some(0),
            Prefix::St => Some(1),
            Prefix::Lt => Some(2),
            Prefix::Pm => Some(3),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuedId {
    pub internal_id: i64,
    pub display_id: String,
    pub prefix: Prefix,
    /// 展示号中的分钟键 YYYYMMDDHHMM（北京时间）。精确时间另存在 issued_at_ms。
    pub minute_key: String,
    pub seq: u64,
    pub issued_at_ms: i64,
}

pub trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
}

#[derive(Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }
}

pub type SharedClock = Arc<dyn Clock>;

pub fn generate_store_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let seq = STORE_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id() as u64;
    let s1 = RandomState::new();
    let s2 = RandomState::new();
    let mut h1 = s1.build_hasher();
    h1.write_u64(nanos);
    h1.write_u64(pid);
    h1.write_u64(seq);
    let mut h2 = s2.build_hasher();
    h2.write_u64(seq.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    h2.write_u64(nanos.rotate_left(17));
    format!("ucm2-{:016x}{:016x}", h1.finish(), h2.finish())
}

pub fn minute_key_from_ms(ms: i64) -> Result<String> {
    let offset = FixedOffset::east_opt(BEIJING_OFFSET_SECS)
        .ok_or_else(|| MemoryError::InvalidArgument("invalid timezone offset".into()))?;
    let dt = offset
        .timestamp_millis_opt(ms)
        .single()
        .ok_or_else(|| MemoryError::InvalidArgument(format!("timestamp out of range: {ms}")))?;
    Ok(dt.format("%Y%m%d%H%M").to_string())
}

pub fn format_seq(seq: u64) -> String {
    if seq < 1000 {
        format!("{seq:03}")
    } else {
        seq.to_string()
    }
}

pub fn format_display_id(prefix: Prefix, minute_key: &str, seq: u64) -> String {
    format!("{}-{}-{}", prefix.as_str(), minute_key, format_seq(seq))
}

pub fn parse_display_id(display_id: &str) -> Result<(Prefix, String, u64)> {
    let mut parts = display_id.split('-');
    let prefix = parts
        .next()
        .ok_or_else(|| MemoryError::InvalidArgument("empty display id".into()))?;
    let minute = parts
        .next()
        .ok_or_else(|| MemoryError::InvalidArgument(format!("bad display id: {display_id}")))?;
    let seq = parts
        .next()
        .ok_or_else(|| MemoryError::InvalidArgument(format!("bad display id: {display_id}")))?;
    if parts.next().is_some() || minute.len() != 12 || !minute.chars().all(|c| c.is_ascii_digit()) {
        return Err(MemoryError::InvalidArgument(format!(
            "bad display id: {display_id}"
        )));
    }
    NaiveDateTime::parse_from_str(minute, "%Y%m%d%H%M").map_err(|_| {
        MemoryError::InvalidArgument(format!("invalid calendar minute in display id: {display_id}"))
    })?;
    if seq.len() < 3 || !seq.chars().all(|c| c.is_ascii_digit()) {
        return Err(MemoryError::InvalidArgument(format!(
            "bad display sequence: {display_id}"
        )));
    }
    let seq_num: u64 = seq
        .parse()
        .map_err(|_| MemoryError::InvalidArgument(format!("bad display sequence: {display_id}")))?;
    if seq_num == 0 {
        return Err(MemoryError::InvalidArgument(format!(
            "sequence starts at 1: {display_id}"
        )));
    }
    Ok((Prefix::parse(prefix)?, minute.to_string(), seq_num))
}

pub fn ensure_hwm_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "
        PRAGMA journal_mode=WAL;
        PRAGMA synchronous=FULL;
        PRAGMA busy_timeout=15000;
        CREATE TABLE IF NOT EXISTS hwm_meta (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            magic TEXT NOT NULL,
            next_internal_id INTEGER NOT NULL,
            issued_total INTEGER NOT NULL,
            store_id TEXT NOT NULL DEFAULT ''
        );
        CREATE TABLE IF NOT EXISTS minute_highwater (
            minute_key TEXT PRIMARY KEY,
            last_seq INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS issued_ledger (
            internal_id INTEGER PRIMARY KEY,
            display_id TEXT NOT NULL UNIQUE,
            prefix TEXT NOT NULL,
            minute_key TEXT NOT NULL,
            seq INTEGER NOT NULL,
            issued_at_ms INTEGER NOT NULL,
            UNIQUE (minute_key, seq)
        );
        ",
    )?;
    let has_store_id: bool = {
        let mut stmt = conn.prepare("PRAGMA table_info(hwm_meta)")?;
        let cols: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        cols.iter().any(|c| c == "store_id")
    };
    if !has_store_id {
        conn.execute(
            "ALTER TABLE hwm_meta ADD COLUMN store_id TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    let exists: Option<i64> = conn
        .query_row("SELECT id FROM hwm_meta WHERE id = 1", [], |row| row.get(0))
        .optional()?;
    if exists.is_none() {
        conn.execute(
            "INSERT INTO hwm_meta (id, magic, next_internal_id, issued_total, store_id)
             VALUES (1, ?1, 1, 0, '')",
            [HWM_MAGIC],
        )?;
    }
    let magic: String =
        conn.query_row("SELECT magic FROM hwm_meta WHERE id = 1", [], |row| row.get(0))?;
    if magic != HWM_MAGIC {
        return Err(MemoryError::AllocatorUnsafe(
            "high-water mark magic mismatch".into(),
        ));
    }
    Ok(())
}

pub fn ensure_anchor_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "
        PRAGMA journal_mode=WAL;
        PRAGMA synchronous=FULL;
        PRAGMA busy_timeout=15000;
        CREATE TABLE IF NOT EXISTS anchor_meta (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            magic TEXT NOT NULL,
            store_id TEXT NOT NULL,
            next_internal_id INTEGER NOT NULL,
            issued_total INTEGER NOT NULL,
            tombstone_generation INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS anchor_minute_highwater (
            minute_key TEXT PRIMARY KEY,
            last_seq INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS anchor_issued_ledger (
            internal_id INTEGER PRIMARY KEY,
            display_id TEXT NOT NULL UNIQUE,
            prefix TEXT NOT NULL,
            minute_key TEXT NOT NULL,
            seq INTEGER NOT NULL,
            issued_at_ms INTEGER NOT NULL,
            UNIQUE (minute_key, seq)
        );
        CREATE TABLE IF NOT EXISTS anchor_forget_tombstones (
            object_internal_id INTEGER PRIMARY KEY,
            display_id_at_forget TEXT NOT NULL,
            authorized_by TEXT NOT NULL,
            forgotten_at_ms INTEGER NOT NULL
        );
        ",
    )?;
    let has_tombstone_gen: bool = {
        let mut stmt = conn.prepare("PRAGMA table_info(anchor_meta)")?;
        let cols: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        cols.iter().any(|c| c == "tombstone_generation")
    };
    if !has_tombstone_gen {
        conn.execute(
            "ALTER TABLE anchor_meta ADD COLUMN tombstone_generation INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    let exists: Option<String> = conn
        .query_row("SELECT magic FROM anchor_meta WHERE id = 1", [], |row| row.get(0))
        .optional()?;
    if let Some(magic) = exists {
        if magic != ANCHOR_MAGIC {
            return Err(MemoryError::AllocatorUnsafe(
                "external anchor magic mismatch".into(),
            ));
        }
    }
    Ok(())
}

pub fn init_anchor_meta(conn: &Connection, store_id: &str) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO anchor_meta (id, magic, store_id, next_internal_id, issued_total, tombstone_generation)
         VALUES (1, ?1, ?2, 1, 0, 0)",
        rusqlite::params![ANCHOR_MAGIC, store_id],
    )?;
    Ok(())
}

pub fn anchor_tombstone_generation(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT tombstone_generation FROM anchor_meta WHERE id = 1",
        [],
        |row| row.get(0),
    )?)
}

pub fn bump_anchor_tombstone_generation(tx: &rusqlite::Transaction<'_>) -> Result<i64> {
    tx.execute(
        "UPDATE anchor_meta SET tombstone_generation = tombstone_generation + 1 WHERE id = 1",
        [],
    )?;
    let gen: i64 = tx.query_row(
        "SELECT tombstone_generation FROM anchor_meta WHERE id = 1",
        [],
        |row| row.get(0),
    )?;
    Ok(gen)
}

pub fn verify_anchor_live(conn: &Connection, expected_store_id: &str) -> Result<i64> {
    let row: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT magic, store_id, tombstone_generation FROM anchor_meta WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((magic, store_id, generation)) = row else {
        return Err(MemoryError::ContentReadBlocked(
            "external tombstone anchor metadata missing".into(),
        ));
    };
    if magic != ANCHOR_MAGIC {
        return Err(MemoryError::ContentReadBlocked(
            "external tombstone anchor magic mismatch".into(),
        ));
    }
    if store_id != expected_store_id {
        return Err(MemoryError::ContentReadBlocked(
            "external tombstone anchor store_id mismatch".into(),
        ));
    }
    Ok(generation)
}

pub fn anchor_store_id(conn: &Connection) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT store_id FROM anchor_meta WHERE id = 1", [], |row| row.get(0))
        .optional()?)
}

pub fn anchor_next_internal(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT next_internal_id FROM anchor_meta WHERE id = 1",
        [],
        |row| row.get(0),
    )?)
}

pub fn hwm_store_id(conn: &Connection) -> Result<String> {
    Ok(conn.query_row(
        "SELECT store_id FROM hwm_meta WHERE id = 1",
        [],
        |row| row.get(0),
    )?)
}

pub fn set_hwm_store_id(conn: &Connection, store_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE hwm_meta SET store_id = ?1 WHERE id = 1",
        [store_id],
    )?;
    Ok(())
}

pub fn integrity_ok(conn: &Connection) -> Result<()> {
    let status: String = conn.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    if status != "ok" {
        return Err(MemoryError::AllocatorUnsafe(format!(
            "integrity_check failed: {status}"
        )));
    }
    Ok(())
}

/// 在独立高水位库中占用下一个编号。该提交独立于 core.db 业务事务。
/// 完整 integrity_check 在 open 时执行，发号路径保持 O(1) 事务与不变量校验。
pub fn allocate_on_hwm(
    hwm: &mut Connection,
    prefix: Prefix,
    now_ms: i64,
) -> Result<IssuedId> {
    allocate_on_hwm_with_display_time(hwm,prefix,now_ms,now_ms)
}

/// Historical display minute is explicit migration provenance; issued_at is actual allocation clock.
pub(crate) fn allocate_on_hwm_with_display_time(
    hwm:&mut Connection,prefix:Prefix,display_time_ms:i64,now_ms:i64,
)->Result<IssuedId>{
    let minute_key=minute_key_from_ms(display_time_ms)?;
    let tx = hwm.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let last_seq: i64 = tx
        .query_row(
            "SELECT last_seq FROM minute_highwater WHERE minute_key = ?1",
            [&minute_key],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0);
    if last_seq < 0 {
        return Err(MemoryError::AllocatorUnsafe(
            "sequence high-water is corrupt".into(),
        ));
    }
    let next_seq = last_seq
        .checked_add(1)
        .ok_or_else(|| MemoryError::AllocatorUnsafe("sequence overflow".into()))?;
    let (magic, internal_id): (String, i64) = tx.query_row(
        "SELECT magic, next_internal_id FROM hwm_meta WHERE id = 1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if magic != HWM_MAGIC {
        return Err(MemoryError::AllocatorUnsafe(
            "high-water mark magic mismatch".into(),
        ));
    }
    if internal_id <= 0 {
        return Err(MemoryError::AllocatorUnsafe(
            "internal id high-water is corrupt".into(),
        ));
    }
    let next_internal = internal_id
        .checked_add(1)
        .ok_or_else(|| MemoryError::AllocatorUnsafe("internal id overflow".into()))?;
    let display_id = format_display_id(prefix, &minute_key, next_seq as u64);

    tx.execute(
        "INSERT INTO minute_highwater (minute_key, last_seq) VALUES (?1, ?2)
         ON CONFLICT(minute_key) DO UPDATE SET last_seq = excluded.last_seq",
        rusqlite::params![minute_key, next_seq],
    )?;
    tx.execute(
        "UPDATE hwm_meta SET next_internal_id = ?1, issued_total = issued_total + 1 WHERE id = 1",
        [next_internal],
    )?;
    tx.execute(
        "INSERT INTO issued_ledger (internal_id, display_id, prefix, minute_key, seq, issued_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        rusqlite::params![
            internal_id,
            display_id,
            prefix.as_str(),
            minute_key,
            next_seq,
            now_ms
        ],
    )?;
    tx.commit()?;

    Ok(IssuedId {
        internal_id,
        display_id,
        prefix,
        minute_key,
        seq: next_seq as u64,
        issued_at_ms: now_ms,
    })
}

/// 将高水位库（主高水位或见证库）单调向前推进，绝不向后。
pub fn advance_hwm_to_at_least(
    hwm: &mut Connection,
    minute_key: &str,
    last_seq: i64,
    next_internal_id: i64,
) -> Result<()> {
    let tx = hwm.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !minute_key.is_empty() && last_seq > 0 {
        let current: i64 = tx
            .query_row(
                "SELECT last_seq FROM minute_highwater WHERE minute_key = ?1",
                [minute_key],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0);
        if last_seq > current {
            tx.execute(
                "INSERT INTO minute_highwater (minute_key, last_seq) VALUES (?1, ?2)
                 ON CONFLICT(minute_key) DO UPDATE SET last_seq = excluded.last_seq",
                rusqlite::params![minute_key, last_seq],
            )?;
        }
    }
    let current_internal: i64 = tx.query_row(
        "SELECT next_internal_id FROM hwm_meta WHERE id = 1",
        [],
        |row| row.get(0),
    )?;
    if next_internal_id > current_internal {
        tx.execute(
            "UPDATE hwm_meta SET next_internal_id = ?1 WHERE id = 1",
            [next_internal_id],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// 将外部锚点单调向前推进，绝不向后（仅用于崩溃恢复时主高水位领先锚点的补齐）。
pub fn advance_anchor_to_at_least(
    anchor: &mut Connection,
    minute_key: &str,
    last_seq: i64,
    next_internal_id: i64,
) -> Result<()> {
    let tx = anchor.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !minute_key.is_empty() && last_seq > 0 {
        let current: i64 = tx
            .query_row(
                "SELECT last_seq FROM anchor_minute_highwater WHERE minute_key = ?1",
                [minute_key],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0);
        if last_seq > current {
            tx.execute(
                "INSERT INTO anchor_minute_highwater (minute_key, last_seq) VALUES (?1, ?2)
                 ON CONFLICT(minute_key) DO UPDATE SET last_seq = excluded.last_seq",
                rusqlite::params![minute_key, last_seq],
            )?;
        }
    }
    let current_internal: i64 = tx.query_row(
        "SELECT next_internal_id FROM anchor_meta WHERE id = 1",
        [],
        |row| row.get(0),
    )?;
    if next_internal_id > current_internal {
        tx.execute(
            "UPDATE anchor_meta SET next_internal_id = ?1 WHERE id = 1",
            [next_internal_id],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub fn hwm_next_internal(hwm: &Connection) -> Result<i64> {
    Ok(hwm.query_row(
        "SELECT next_internal_id FROM hwm_meta WHERE id = 1",
        [],
        |row| row.get(0),
    )?)
}

pub fn hwm_issued_total(hwm: &Connection) -> Result<i64> {
    Ok(hwm.query_row(
        "SELECT issued_total FROM hwm_meta WHERE id = 1",
        [],
        |row| row.get(0),
    )?)
}

pub fn read_hwm_minutes(conn: &Connection) -> Result<Vec<(String, i64)>> {
    let mut stmt = conn.prepare("SELECT minute_key, last_seq FROM minute_highwater")?;
    let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub fn read_anchor_minutes(conn: &Connection) -> Result<Vec<(String, i64)>> {
    let mut stmt = conn.prepare("SELECT minute_key, last_seq FROM anchor_minute_highwater")?;
    let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

