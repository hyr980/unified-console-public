//! Database administration: overview metrics, integrity checks, WAL checkpoint,
//! VACUUM, transactional online snapshots (`VACUUM INTO`), safe online restore
//! (`sqlite3_backup`), and dry-run-first table/log/residual cleanup.

use crate::db::MemoryPaths;
use crate::sha256::sha256_hex;
use chrono::{NaiveDate, Utc};
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ManagedDb {
    pub id: String,
    pub label: String,
    pub group: &'static str, // "core" | "memo" | "emotion"
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub held_kind: Option<HeldDbKind>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldDbKind {
    Main,
    Handover,
    Transcript,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotFileEntry {
    pub db_id: String,
    pub label: String,
    pub group: String,
    pub file_name: String,
    pub rel_target: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotManifest {
    pub id: String,
    pub created_at: i64,
    pub reason: String,
    pub label: String,
    pub scope: String,
    pub total_bytes: u64,
    pub files: Vec<SnapshotFileEntry>,
}

pub fn is_valid_snapshot_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && !id.starts_with('.')
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn sha256_file(path: &Path) -> Result<String, String> {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let compress = |h: &mut [u32; 8], chunk: &[u8]| {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    };

    let file = fs::File::open(path).map_err(|e| format!("读取文件失败: {e}"))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let mut total_bytes: u64 = 0;
    let mut rem = Vec::with_capacity(64);
    let mut read_buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut read_buf).map_err(|e| format!("读取文件失败: {e}"))?;
        if n == 0 {
            break;
        }
        total_bytes = total_bytes.saturating_add(n as u64);
        rem.extend_from_slice(&read_buf[..n]);
        let full_len = (rem.len() / 64) * 64;
        for chunk in rem[..full_len].chunks_exact(64) {
            compress(&mut h, chunk);
        }
        rem.drain(..full_len);
    }
    let bit_len = total_bytes.wrapping_mul(8);
    rem.push(0x80);
    while (rem.len() % 64) != 56 {
        rem.push(0);
    }
    rem.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in rem.chunks_exact(64) {
        compress(&mut h, chunk);
    }
    let _ = sha256_hex; // keep module linkage clear
    Ok(h.iter().map(|v| format!("{v:08x}")).collect())
}

fn file_size_or_zero(path: &Path) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

fn dir_size_and_count(dir: &Path) -> (u64, u64) {
    if !dir.is_dir() {
        return (0, 0);
    }
    let mut bytes = 0u64;
    let mut files = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(rd) = fs::read_dir(&cur) else { continue };
        for ent in rd.flatten() {
            let p = ent.path();
            let Ok(md) = ent.metadata() else { continue };
            if md.is_dir() {
                stack.push(p);
            } else if md.is_file() {
                files += 1;
                bytes = bytes.saturating_add(md.len());
            }
        }
    }
    (bytes, files)
}

fn sidecar_path(db_path: &Path, suffix: &str) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn is_valid_agent_db_stem(stem: &str) -> bool {
    !stem.is_empty()
        && stem.len() <= 64
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Discover all managed SQLite databases under `paths.memory_dir`.
pub fn discover_managed_dbs(paths: &MemoryPaths) -> Vec<ManagedDb> {
    let mut out = vec![
        ManagedDb {
            id: "mem".to_string(),
            label: "主记忆库 (mem.db)".to_string(),
            group: "core",
            rel_path: "memory/mem.db".to_string(),
            abs_path: paths.main_db(),
            held_kind: Some(HeldDbKind::Main),
        },
        ManagedDb {
            id: "handover".to_string(),
            label: "交接库 (handover.db)".to_string(),
            group: "core",
            rel_path: "memory/handover.db".to_string(),
            abs_path: paths.handover_db(),
            held_kind: Some(HeldDbKind::Handover),
        },
        ManagedDb {
            id: "transcript".to_string(),
            label: "对话原话库 (transcript.db)".to_string(),
            group: "core",
            rel_path: "memory/transcript.db".to_string(),
            abs_path: paths.transcript_db(),
            held_kind: Some(HeldDbKind::Transcript),
        },
    ];

    if paths.user_db().is_file() {
        out.push(ManagedDb {
            id: "user".to_string(),
            label: "用户永久备忘 (user.db)".to_string(),
            group: "memo",
            rel_path: "memory/user.db".to_string(),
            abs_path: paths.user_db(),
            held_kind: None,
        });
    }

    let mut agent_entries: Vec<(String, PathBuf)> = Vec::new();
    if let Ok(rd) = fs::read_dir(paths.agents_dir()) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("db") {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    if is_valid_agent_db_stem(stem) {
                        agent_entries.push((stem.to_string(), p));
                    }
                }
            }
        }
    }
    agent_entries.sort_by(|a, b| a.0.cmp(&b.0));
    for (stem, p) in agent_entries {
        out.push(ManagedDb {
            id: format!("agent:{stem}"),
            label: format!("成员永久备忘 ({stem}.db)"),
            group: "memo",
            rel_path: format!("memory/agents/{stem}.db"),
            abs_path: p,
            held_kind: None,
        });
    }

    let mut emo_entries: Vec<(String, PathBuf)> = Vec::new();
    if let Ok(rd) = fs::read_dir(paths.emotion_dir()) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("db") {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    if is_valid_agent_db_stem(stem) {
                        emo_entries.push((stem.to_string(), p));
                    }
                }
            }
        }
    }
    emo_entries.sort_by(|a, b| a.0.cmp(&b.0));
    for (stem, p) in emo_entries {
        out.push(ManagedDb {
            id: format!("emotion:{stem}"),
            label: format!("情绪库 ({stem}.db)"),
            group: "emotion",
            rel_path: format!("memory/emotion/{stem}.db"),
            abs_path: p,
            held_kind: None,
        });
    }

    out
}

fn inspect_connection_metrics(conn: &Connection, db: &ManagedDb) -> Value {
    let size_bytes = file_size_or_zero(&db.abs_path);
    let wal_bytes = file_size_or_zero(&sidecar_path(&db.abs_path, "-wal"));
    let shm_bytes = file_size_or_zero(&sidecar_path(&db.abs_path, "-shm"));
    let page_size: i64 = conn.query_row("PRAGMA page_size", [], |r| r.get(0)).unwrap_or(0);
    let page_count: i64 = conn.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap_or(0);
    let freelist_count: i64 = conn
        .query_row("PRAGMA freelist_count", [], |r| r.get(0))
        .unwrap_or(0);
    let journal_mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap_or_else(|_| "unknown".to_string());

    let mut table_names: Vec<String> = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
    ) {
        if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) {
            table_names = rows.filter_map(Result::ok).collect();
        }
    }

    let mut tables: Vec<(String, i64)> = Vec::with_capacity(table_names.len());
    let mut total_rows: i64 = 0;
    for t in table_names {
        let escaped = t.replace('"', "\"\"");
        let cnt: i64 = conn
            .query_row(&format!("SELECT COUNT(*) FROM \"{escaped}\""), [], |r| r.get(0))
            .unwrap_or(0);
        total_rows = total_rows.saturating_add(cnt);
        tables.push((t, cnt));
    }
    tables.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let tables_json: Vec<Value> = tables
        .into_iter()
        .map(|(name, rows)| json!({ "name": name, "rows": rows }))
        .collect();

    json!({
        "id": db.id,
        "label": db.label,
        "group": db.group,
        "relPath": db.rel_path,
        "exists": db.abs_path.is_file(),
        "sizeBytes": size_bytes,
        "walBytes": wal_bytes,
        "shmBytes": shm_bytes,
        "totalDiskBytes": size_bytes.saturating_add(wal_bytes).saturating_add(shm_bytes),
        "pageSize": page_size,
        "pageCount": page_count,
        "freelistCount": freelist_count,
        "reclaimableBytes": freelist_count.saturating_mul(page_size).max(0),
        "journalMode": journal_mode,
        "tableCount": tables_json.len(),
        "totalRows": total_rows,
        "tables": tables_json,
    })
}

fn with_db_connection<T, F>(
    db: &ManagedDb,
    main_db: &mut Connection,
    handover_db: &mut Connection,
    transcript_db: &mut Connection,
    f: F,
) -> Result<T, String>
where
    F: FnOnce(&mut Connection) -> Result<T, String>,
{
    match db.held_kind {
        Some(HeldDbKind::Main) => f(main_db),
        Some(HeldDbKind::Handover) => f(handover_db),
        Some(HeldDbKind::Transcript) => f(transcript_db),
        None => {
            if !db.abs_path.is_file() {
                return Err(format!("数据库文件不存在: {}", db.rel_path));
            }
            let mut conn = Connection::open(&db.abs_path)
                .map_err(|e| format!("打开数据库 {} 失败: {e}", db.rel_path))?;
            let _ = conn.busy_timeout(Duration::from_millis(5000));
            f(&mut conn)
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResidualItem {
    pub kind: &'static str,
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub is_dir: bool,
    pub bytes: u64,
    pub file_count: u64,
}

/// Discover safe-to-report legacy residual backup/empty files under `data_root`.
pub fn scan_legacy_residuals(paths: &MemoryPaths) -> Vec<ResidualItem> {
    let mut items = Vec::new();

    // 1. memory/*.bak*.db
    if let Ok(rd) = fs::read_dir(&paths.memory_dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            let Some(name) = p.file_name().and_then(|s| s.to_str()) else { continue };
            let lower = name.to_ascii_lowercase();
            if p.is_file() && lower.ends_with(".db") && (lower.contains(".bak.") || lower.ends_with(".bak.db")) {
                items.push(ResidualItem {
                    kind: "legacy-db-bak",
                    rel_path: format!("memory/{name}"),
                    abs_path: p.clone(),
                    is_dir: false,
                    bytes: file_size_or_zero(&p),
                    file_count: 1,
                });
            }
        }
    }

    // 2. data_root/memory-before-cutover-*
    if let Ok(rd) = fs::read_dir(&paths.data_root) {
        for ent in rd.flatten() {
            let p = ent.path();
            let Some(name) = p.file_name().and_then(|s| s.to_str()) else { continue };
            if p.is_dir() && name.starts_with("memory-before-cutover-") {
                let (bytes, file_count) = dir_size_and_count(&p);
                items.push(ResidualItem {
                    kind: "legacy-cutover-dir",
                    rel_path: name.to_string(),
                    abs_path: p,
                    is_dir: true,
                    bytes,
                    file_count,
                });
            }
        }
    }

    // 3. 0-byte stub mem.db / handover.db sitting directly at data_root
    for stub in ["mem.db", "handover.db"] {
        let p = paths.data_root.join(stub);
        if p.is_file() && file_size_or_zero(&p) == 0 {
            items.push(ResidualItem {
                kind: "empty-root-stub",
                rel_path: stub.to_string(),
                abs_path: p,
                is_dir: false,
                bytes: 0,
                file_count: 1,
            });
        }
    }

    items.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.rel_path.cmp(&b.rel_path)));
    items
}

fn scan_jsonl_logs(logs_dir: &Path) -> Vec<(String, NaiveDate, PathBuf, u64)> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(logs_dir) else { return out };
    for ent in rd.flatten() {
        let p = ent.path();
        if !p.is_file() {
            continue;
        }
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else { continue };
        if name.len() == 14 && name.ends_with(".jsonl") {
            let date_part = &name[..8];
            if let Ok(date) = NaiveDate::parse_from_str(date_part, "%Y%m%d") {
                out.push((name.to_string(), date, p.clone(), file_size_or_zero(&p)));
            }
        }
    }
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out
}

fn table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        params![table],
        |r| r.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

pub fn build_overview(
    paths: &MemoryPaths,
    main_db: &mut Connection,
    handover_db: &mut Connection,
    transcript_db: &mut Connection,
) -> Value {
    let managed = discover_managed_dbs(paths);
    let mut dbs_json = Vec::with_capacity(managed.len());
    let mut total_db_bytes = 0u64;
    let mut total_wal_bytes = 0u64;
    let mut total_reclaimable_bytes = 0u64;

    for db in &managed {
        let entry = match with_db_connection(db, main_db, handover_db, transcript_db, |conn| {
            Ok(inspect_connection_metrics(conn, db))
        }) {
            Ok(v) => v,
            Err(e) => json!({
                "id": db.id,
                "label": db.label,
                "group": db.group,
                "relPath": db.rel_path,
                "exists": db.abs_path.is_file(),
                "error": e,
            }),
        };
        total_db_bytes = total_db_bytes.saturating_add(entry["sizeBytes"].as_u64().unwrap_or(0));
        total_wal_bytes = total_wal_bytes.saturating_add(entry["walBytes"].as_u64().unwrap_or(0));
        total_reclaimable_bytes =
            total_reclaimable_bytes.saturating_add(entry["reclaimableBytes"].as_u64().unwrap_or(0));
        dbs_json.push(entry);
    }

    let logs = scan_jsonl_logs(&paths.logs_dir());
    let logs_bytes: u64 = logs.iter().map(|x| x.3).sum();
    let oldest_log = logs.first().map(|x| x.1.to_string());
    let newest_log = logs.last().map(|x| x.1.to_string());

    let snapshots = list_snapshots(paths);
    let snapshots_bytes: u64 = snapshots.iter().map(|s| s.total_bytes).sum();

    let residuals = scan_legacy_residuals(paths);
    let residuals_bytes: u64 = residuals.iter().map(|r| r.bytes).sum();
    let residuals_json: Vec<Value> = residuals
        .iter()
        .map(|r| {
            json!({
                "kind": r.kind,
                "relPath": r.rel_path,
                "isDir": r.is_dir,
                "bytes": r.bytes,
                "fileCount": r.file_count,
            })
        })
        .collect();

    let exports_dir = paths.memory_dir.join("exports");
    let (exports_bytes, exports_files) = dir_size_and_count(&exports_dir);

    let legacy_emo_rows: i64 = ["emo2_rounds", "emo2_mood", "emo2_relation", "emo2_episodes"]
        .iter()
        .filter(|t| table_exists(main_db, t))
        .map(|t| {
            main_db
                .query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get::<_, i64>(0))
                .unwrap_or(0)
        })
        .sum();

    let history_rows: i64 = if table_exists(main_db, "item_history") {
        main_db
            .query_row("SELECT COUNT(*) FROM item_history", [], |r| r.get(0))
            .unwrap_or(0)
    } else {
        0
    };

    json!({
        "ok": true,
        "generatedAt": Utc::now().timestamp_millis(),
        "dataRoot": paths.data_root.to_string_lossy(),
        "summary": {
            "dbCount": dbs_json.len(),
            "totalDbBytes": total_db_bytes,
            "totalWalBytes": total_wal_bytes,
            "totalReclaimableBytes": total_reclaimable_bytes,
            "logsBytes": logs_bytes,
            "logsFiles": logs.len(),
            "snapshotsCount": snapshots.len(),
            "snapshotsBytes": snapshots_bytes,
            "residualsCount": residuals_json.len(),
            "residualsBytes": residuals_bytes,
            "exportsFiles": exports_files,
            "exportsBytes": exports_bytes,
            "legacyEmoRowsInMem": legacy_emo_rows,
            "itemHistoryRows": history_rows,
        },
        "databases": dbs_json,
        "storage": {
            "logs": {
                "relPath": "日志",
                "fileCount": logs.len(),
                "bytes": logs_bytes,
                "oldestDate": oldest_log,
                "newestDate": newest_log,
            },
            "snapshots": {
                "relPath": "db-snapshots",
                "count": snapshots.len(),
                "bytes": snapshots_bytes,
            },
            "exports": {
                "relPath": "memory/exports",
                "fileCount": exports_files,
                "bytes": exports_bytes,
            },
            "legacyResiduals": residuals_json,
        },
    })
}

pub fn run_db_maintenance(
    paths: &MemoryPaths,
    main_db: &mut Connection,
    handover_db: &mut Connection,
    transcript_db: &mut Connection,
    action: &str,
    target_db_id: Option<&str>,
) -> Result<Value, String> {
    if !matches!(action, "integrity" | "checkpoint" | "vacuum" | "analyze") {
        return Err("action 仅支持 integrity / checkpoint / vacuum / analyze".to_string());
    }
    let managed = discover_managed_dbs(paths);
    let selected: Vec<ManagedDb> = match target_db_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => {
            let found: Vec<_> = managed.into_iter().filter(|d| d.id == id).collect();
            if found.is_empty() {
                return Err(format!("未找到受管数据库: {id}"));
            }
            found
        }
        None => managed,
    };

    let started = Instant::now();
    let mut results = Vec::with_capacity(selected.len());
    let mut all_ok = true;

    for db in &selected {
        let before_size = file_size_or_zero(&db.abs_path);
        let before_wal = file_size_or_zero(&sidecar_path(&db.abs_path, "-wal"));
        let item_start = Instant::now();

        let res = with_db_connection(db, main_db, handover_db, transcript_db, |conn| {
            match action {
                "integrity" => {
                    let mut stmt = conn
                        .prepare("PRAGMA integrity_check(10)")
                        .map_err(|e| e.to_string())?;
                    let msgs: Vec<String> = stmt
                        .query_map([], |r| r.get::<_, String>(0))
                        .map_err(|e| e.to_string())?
                        .filter_map(Result::ok)
                        .collect();
                    let passed = msgs.len() == 1 && msgs[0].eq_ignore_ascii_case("ok");
                    Ok(json!({
                        "ok": passed,
                        "messages": msgs,
                    }))
                }
                "checkpoint" => {
                    let (busy, log, checkpointed): (i64, i64, i64) = conn
                        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                        })
                        .map_err(|e| e.to_string())?;
                    Ok(json!({
                        "ok": busy == 0,
                        "busy": busy,
                        "logFrames": log,
                        "checkpointedFrames": checkpointed,
                    }))
                }
                "vacuum" => {
                    let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
                    conn.execute_batch("VACUUM;").map_err(|e| e.to_string())?;
                    let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
                    Ok(json!({ "ok": true }))
                }
                "analyze" => {
                    conn.execute_batch("ANALYZE; PRAGMA optimize;")
                        .map_err(|e| e.to_string())?;
                    Ok(json!({ "ok": true }))
                }
                _ => unreachable!(),
            }
        });

        let after_size = file_size_or_zero(&db.abs_path);
        let after_wal = file_size_or_zero(&sidecar_path(&db.abs_path, "-wal"));
        let elapsed_ms = item_start.elapsed().as_millis() as u64;

        match res {
            Ok(detail) => {
                let item_ok = detail["ok"].as_bool().unwrap_or(true);
                if !item_ok {
                    all_ok = false;
                }
                results.push(json!({
                    "id": db.id,
                    "label": db.label,
                    "ok": item_ok,
                    "elapsedMs": elapsed_ms,
                    "beforeBytes": before_size.saturating_add(before_wal),
                    "afterBytes": after_size.saturating_add(after_wal),
                    "freedBytes": (before_size.saturating_add(before_wal) as i64)
                        .saturating_sub(after_size.saturating_add(after_wal) as i64),
                    "detail": detail,
                }));
            }
            Err(err) => {
                all_ok = false;
                results.push(json!({
                    "id": db.id,
                    "label": db.label,
                    "ok": false,
                    "elapsedMs": elapsed_ms,
                    "error": err,
                }));
            }
        }
    }

    Ok(json!({
        "ok": all_ok,
        "action": action,
        "elapsedMs": started.elapsed().as_millis() as u64,
        "results": results,
    }))
}

pub fn list_snapshots(paths: &MemoryPaths) -> Vec<SnapshotManifest> {
    let dir = paths.snapshots_dir();
    let Ok(rd) = fs::read_dir(&dir) else { return Vec::new() };
    let mut out = Vec::new();
    for ent in rd.flatten() {
        let p = ent.path();
        if !p.is_dir() {
            continue;
        }
        let manifest_path = p.join("manifest.json");
        let Ok(raw) = fs::read_to_string(&manifest_path) else { continue };
        let Ok(manifest) = serde_json::from_str::<SnapshotManifest>(&raw) else { continue };
        if is_valid_snapshot_id(&manifest.id) {
            out.push(manifest);
        }
    }
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
    out
}

fn sanitize_snapshot_tag(raw: &str) -> String {
    let mut s: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(24)
        .collect();
    if s.is_empty() {
        s = "manual".to_string();
    }
    s
}

fn snapshot_file_name_for_db(db_id: &str) -> String {
    format!("{}.db", db_id.replace(':', "_"))
}

pub fn create_snapshot(
    paths: &MemoryPaths,
    main_db: &mut Connection,
    handover_db: &mut Connection,
    transcript_db: &mut Connection,
    reason: &str,
    label: &str,
    scope: &str,
    max_keep: Option<usize>,
) -> Result<Value, String> {
    if !matches!(scope, "core" | "all") {
        return Err("scope 仅支持 core 或 all".to_string());
    }
    let snaps_root = paths.snapshots_dir();
    fs::create_dir_all(&snaps_root).map_err(|e| format!("创建快照目录失败: {e}"))?;

    let now = Utc::now();
    let tag = sanitize_snapshot_tag(reason);
    let ts_str = now.format("%Y%m%d-%H%M%S").to_string();
    let mut snap_id = format!("snap-{ts_str}-{tag}");
    let mut snap_dir = snaps_root.join(&snap_id);
    if snap_dir.exists() {
        snap_id = format!("snap-{ts_str}-{:03}-{tag}", now.timestamp_subsec_millis());
        snap_dir = snaps_root.join(&snap_id);
    }
    fs::create_dir_all(&snap_dir).map_err(|e| format!("创建快照子目录失败: {e}"))?;

    let managed = discover_managed_dbs(paths);
    let selected: Vec<ManagedDb> = managed
        .into_iter()
        .filter(|d| scope == "all" || d.group != "emotion")
        .collect();

    let mut files = Vec::with_capacity(selected.len());
    let mut total_bytes = 0u64;

    let backup_result: Result<(), String> = (|| {
        for db in &selected {
            let file_name = snapshot_file_name_for_db(&db.id);
            let dst_file = snap_dir.join(&file_name);
            let dst_sql = dst_file.to_string_lossy().to_string();
            with_db_connection(db, main_db, handover_db, transcript_db, |conn| {
                conn.execute("VACUUM INTO ?1", params![dst_sql])
                    .map_err(|e| format!("热备 {} 失败: {e}", db.id))?;
                Ok(())
            })?;
            let bytes = file_size_or_zero(&dst_file);
            let sha256 = sha256_file(&dst_file)?;
            total_bytes = total_bytes.saturating_add(bytes);
            files.push(SnapshotFileEntry {
                db_id: db.id.clone(),
                label: db.label.clone(),
                group: db.group.to_string(),
                file_name,
                rel_target: db.rel_path.clone(),
                bytes,
                sha256,
            });
        }
        Ok(())
    })();

    if let Err(err) = backup_result {
        let _ = fs::remove_dir_all(&snap_dir);
        return Err(err);
    }

    let manifest = SnapshotManifest {
        id: snap_id.clone(),
        created_at: now.timestamp_millis(),
        reason: reason.chars().take(64).collect(),
        label: label.trim().chars().take(120).collect(),
        scope: scope.to_string(),
        total_bytes,
        files,
    };

    let manifest_bytes =
        serde_json::to_vec_pretty(&manifest).map_err(|e| format!("序列化快照清单失败: {e}"))?;
    let manifest_tmp = snap_dir.join("manifest.json.tmp");
    let manifest_final = snap_dir.join("manifest.json");
    fs::write(&manifest_tmp, &manifest_bytes).map_err(|e| format!("写入快照清单失败: {e}"))?;
    fs::rename(&manifest_tmp, &manifest_final).map_err(|e| format!("提交快照清单失败: {e}"))?;

    let mut pruned: Vec<String> = Vec::new();
    if let Some(keep) = max_keep {
        if keep >= 1 {
            let all = list_snapshots(paths);
            for old in all.into_iter().skip(keep) {
                if old.id != snap_id {
                    let old_dir = snaps_root.join(&old.id);
                    if fs::remove_dir_all(&old_dir).is_ok() {
                        pruned.push(old.id);
                    }
                }
            }
        }
    }

    Ok(json!({
        "ok": true,
        "snapshot": manifest,
        "prunedSnapshotIds": pruned,
    }))
}

pub fn delete_snapshot(paths: &MemoryPaths, snapshot_id: &str) -> Result<Value, String> {
    let id = snapshot_id.trim();
    if !is_valid_snapshot_id(id) {
        return Err("无效的 snapshotId".to_string());
    }
    let root = paths.snapshots_dir();
    let target = root.join(id);
    if !target.is_dir() || !target.join("manifest.json").is_file() {
        return Err(format!("快照不存在: {id}"));
    }
    let canon_root = fs::canonicalize(&root).map_err(|e| e.to_string())?;
    let canon_target = fs::canonicalize(&target).map_err(|e| e.to_string())?;
    if !canon_target.starts_with(&canon_root) || canon_target == canon_root {
        return Err("快照路径越界".to_string());
    }
    let (freed_bytes, _) = dir_size_and_count(&canon_target);
    fs::remove_dir_all(&canon_target).map_err(|e| format!("删除快照失败: {e}"))?;
    Ok(json!({
        "ok": true,
        "deletedId": id,
        "freedBytes": freed_bytes,
    }))
}

/// Safely restore selected (or all) DBs from a verified snapshot using SQLite's
/// online backup API (`sqlite3_backup`), automatically taking a `pre-restore`
/// safety snapshot first.
pub fn restore_snapshot(
    paths: &MemoryPaths,
    main_db: &mut Connection,
    handover_db: &mut Connection,
    transcript_db: &mut Connection,
    snapshot_id: &str,
    only_dbs: Option<&[String]>,
) -> Result<Value, String> {
    let id = snapshot_id.trim();
    if !is_valid_snapshot_id(id) {
        return Err("无效的 snapshotId".to_string());
    }
    let snap_dir = paths.snapshots_dir().join(id);
    let manifest_path = snap_dir.join("manifest.json");
    if !manifest_path.is_file() {
        return Err(format!("快照不存在或缺少清单: {id}"));
    }
    let raw = fs::read_to_string(&manifest_path).map_err(|e| format!("读取快照清单失败: {e}"))?;
    let manifest: SnapshotManifest =
        serde_json::from_str(&raw).map_err(|e| format!("解析快照清单失败: {e}"))?;
    if manifest.id != id {
        return Err("快照清单 ID 与目录名不一致".to_string());
    }

    let filter: Option<HashSet<&str>> = only_dbs.map(|list| list.iter().map(String::as_str).collect());
    let to_restore: Vec<&SnapshotFileEntry> = manifest
        .files
        .iter()
        .filter(|f| filter.as_ref().map_or(true, |set| set.contains(f.db_id.as_str())))
        .collect();
    if to_restore.is_empty() {
        return Err("快照中没有匹配可恢复的数据库".to_string());
    }

    // Step 1: Verify SHA-256 and SQLite quick_check on every source file BEFORE touching live DBs.
    for entry in &to_restore {
        if !is_valid_snapshot_id(&entry.file_name) {
            return Err(format!("快照文件名不合法: {}", entry.file_name));
        }
        let src_path = snap_dir.join(&entry.file_name);
        if !src_path.is_file() {
            return Err(format!("快照缺少文件: {}", entry.file_name));
        }
        let actual_sha = sha256_file(&src_path)?;
        if !actual_sha.eq_ignore_ascii_case(&entry.sha256) {
            return Err(format!(
                "快照校验失败（{} SHA-256 不匹配），已中止恢复",
                entry.db_id
            ));
        }
        let check_conn = Connection::open_with_flags(&src_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| format!("打开快照文件 {} 失败: {e}", entry.file_name))?;
        let qc: String = check_conn
            .query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
            .map_err(|e| format!("校验快照 {} 失败: {e}", entry.db_id))?;
        if !qc.eq_ignore_ascii_case("ok") {
            return Err(format!("快照 {} SQLite 完整性异常: {qc}", entry.db_id));
        }
    }

    // Step 2: Always take an automatic pre-restore safety snapshot first.
    let pre_snap = create_snapshot(
        paths,
        main_db,
        handover_db,
        transcript_db,
        "pre-restore",
        &format!("恢复 {id} 前自动兜底"),
        &manifest.scope,
        None,
    )?;
    let pre_snap_id = pre_snap["snapshot"]["id"].as_str().unwrap_or("").to_string();

    // Step 3: Online restore via SQLite Backup API directly into live connections.
    let managed = discover_managed_dbs(paths);
    let mut restored_ids = Vec::with_capacity(to_restore.len());

    let with_pre_snap = |msg: String| -> String {
        if pre_snap_id.is_empty() {
            msg
        } else {
            format!("{msg}（preRestoreSnapshotId: {pre_snap_id}，可用于回退）")
        }
    };

    for entry in &to_restore {
        let src_path = snap_dir.join(&entry.file_name);
        let src_conn = Connection::open_with_flags(&src_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| with_pre_snap(format!("打开快照 {} 失败: {e}", entry.file_name)))?;

        let target_db = managed.iter().find(|d| d.id == entry.db_id).cloned();
        match target_db {
            Some(db) => {
                with_db_connection(&db, main_db, handover_db, transcript_db, |dst_conn| {
                    let backup = rusqlite::backup::Backup::new(&src_conn, dst_conn)
                        .map_err(|e| with_pre_snap(format!("初始化在线恢复 {} 失败: {e}", db.id)))?;
                    backup
                        .run_to_completion(256, Duration::from_millis(5), None)
                        .map_err(|e| with_pre_snap(format!("执行在线恢复 {} 失败: {e}", db.id)))?;
                    drop(backup);
                    let _ = dst_conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
                    Ok(())
                })?;
                restored_ids.push(db.id);
            }
            None => {
                // Target agent/emotion DB may have been deleted after snapshot; recreate safely if id valid.
                let dst_path = resolve_recreate_target_path(paths, &entry.db_id)
                    .ok_or_else(|| with_pre_snap(format!("不支持恢复未知数据库 ID: {}", entry.db_id)))?;
                if let Some(parent) = dst_path.parent() {
                    fs::create_dir_all(parent).map_err(|e| with_pre_snap(e.to_string()))?;
                }
                let mut dst_conn = Connection::open(&dst_path).map_err(|e| with_pre_snap(e.to_string()))?;
                let _ = dst_conn.busy_timeout(Duration::from_millis(5000));
                let backup = rusqlite::backup::Backup::new(&src_conn, &mut dst_conn)
                    .map_err(|e| with_pre_snap(format!("初始化恢复 {} 失败: {e}", entry.db_id)))?;
                backup
                    .run_to_completion(256, Duration::from_millis(5), None)
                    .map_err(|e| with_pre_snap(format!("执行恢复 {} 失败: {e}", entry.db_id)))?;
                drop(backup);
                let _ = dst_conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
                restored_ids.push(entry.db_id.clone());
            }
        }
    }

    Ok(json!({
        "ok": true,
        "snapshotId": id,
        "preRestoreSnapshotId": pre_snap_id,
        "restoredDbs": restored_ids,
    }))
}

fn resolve_recreate_target_path(paths: &MemoryPaths, db_id: &str) -> Option<PathBuf> {
    if db_id == "user" {
        return Some(paths.user_db());
    }
    if let Some(stem) = db_id.strip_prefix("agent:") {
        if is_valid_agent_db_stem(stem) {
            return Some(paths.agent_db(stem));
        }
    }
    if let Some(stem) = db_id.strip_prefix("emotion:") {
        if is_valid_agent_db_stem(stem) {
            return Some(paths.emotion_db(stem));
        }
    }
    None
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupRequest {
    #[serde(default = "default_true")]
    pub dry_run: bool,
    #[serde(default = "default_true")]
    pub snapshot_before: bool,
    #[serde(default)]
    pub vacuum_after: bool,
    #[serde(default)]
    pub tool_calls: Option<ToolCallsPolicy>,
    #[serde(default)]
    pub events_keep_days: Option<i64>,
    #[serde(default)]
    pub audit_keep_days: Option<i64>,
    #[serde(default)]
    pub purge_legacy_emo_in_mem: bool,
    #[serde(default)]
    pub logs_keep_days: Option<i64>,
    #[serde(default)]
    pub purge_legacy_residuals: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallsPolicy {
    pub keep_days: Option<i64>,
    pub keep_max_rows: Option<i64>,
}

pub fn run_cleanup(
    paths: &MemoryPaths,
    main_db: &mut Connection,
    handover_db: &mut Connection,
    transcript_db: &mut Connection,
    req: &CleanupRequest,
) -> Result<Value, String> {
    let now_ms = Utc::now().timestamp_millis();
    let today = Utc::now().date_naive();

    // Validate bounds strictly so nobody accidentally wipes everything with keepDays=0.
    if let Some(tc) = &req.tool_calls {
        if let Some(d) = tc.keep_days {
            if !(1..=3650).contains(&d) {
                return Err("toolCalls.keepDays 需在 1–3650 之间".to_string());
            }
        }
        if let Some(m) = tc.keep_max_rows {
            if !(100..=500_000).contains(&m) {
                return Err("toolCalls.keepMaxRows 需在 100–500000 之间".to_string());
            }
        }
    }
    if let Some(d) = req.events_keep_days {
        if !(7..=3650).contains(&d) {
            return Err("eventsKeepDays 需在 7–3650 之间".to_string());
        }
    }
    if let Some(d) = req.audit_keep_days {
        if !(30..=3650).contains(&d) {
            return Err("auditKeepDays 需在 30–3650 之间".to_string());
        }
    }
    if let Some(d) = req.logs_keep_days {
        if !(1..=3650).contains(&d) {
            return Err("logsKeepDays 需在 1–3650 之间".to_string());
        }
    }

    let mut plan_items: Vec<Value> = Vec::new();
    let mut will_mutate_db = false;

    // 1. tool_calls estimate
    let mut tool_calls_cutoff_id: Option<i64> = None;
    let mut tool_calls_cutoff_ts: Option<i64> = None;
    let mut tool_calls_would_delete: i64 = 0;
    if let Some(tc) = &req.tool_calls {
        if table_exists(main_db, "tool_calls") {
            if let Some(days) = tc.keep_days {
                let cutoff = now_ms - days * 86_400_000;
                tool_calls_cutoff_ts = Some(cutoff);
            }
            if let Some(max_rows) = tc.keep_max_rows {
                let total: i64 = main_db
                    .query_row("SELECT COUNT(*) FROM tool_calls", [], |r| r.get(0))
                    .unwrap_or(0);
                if total > max_rows {
                    let threshold_id: Option<i64> = main_db
                        .query_row(
                            "SELECT id FROM tool_calls ORDER BY ts DESC, id DESC LIMIT 1 OFFSET ?1",
                            params![max_rows],
                            |r| r.get(0),
                        )
                        .ok();
                    if let Some(tid) = threshold_id {
                        tool_calls_cutoff_id = Some(tid);
                    }
                }
            }
            tool_calls_would_delete = match (tool_calls_cutoff_ts, tool_calls_cutoff_id) {
                (Some(ts), Some(id)) => main_db.query_row(
                    "SELECT COUNT(*) FROM tool_calls WHERE ts < ?1 OR id <= ?2",
                    params![ts, id],
                    |r| r.get(0),
                ),
                (Some(ts), None) => main_db.query_row(
                    "SELECT COUNT(*) FROM tool_calls WHERE ts < ?1",
                    params![ts],
                    |r| r.get(0),
                ),
                (None, Some(id)) => main_db.query_row(
                    "SELECT COUNT(*) FROM tool_calls WHERE id <= ?1",
                    params![id],
                    |r| r.get(0),
                ),
                (None, None) => Ok(0),
            }
            .unwrap_or(0);
            if tool_calls_would_delete > 0 {
                will_mutate_db = true;
            }
            plan_items.push(json!({
                "key": "toolCalls",
                "label": "工具调用明细 (tool_calls)",
                "rows": tool_calls_would_delete,
                "bytes": 0,
            }));
        }
    }

    // 2. events estimate
    let mut events_cutoff: Option<i64> = None;
    let mut events_would_delete: i64 = 0;
    if let Some(days) = req.events_keep_days {
        let cutoff = now_ms - days * 86_400_000;
        events_cutoff = Some(cutoff);
        if table_exists(main_db, "events") {
            events_would_delete = main_db
                .query_row("SELECT COUNT(*) FROM events WHERE ts < ?1", params![cutoff], |r| r.get(0))
                .unwrap_or(0);
            if events_would_delete > 0 {
                will_mutate_db = true;
            }
        }
        plan_items.push(json!({
            "key": "events",
            "label": format!("系统事件流水 (events, >{days} 天)"),
            "rows": events_would_delete,
            "bytes": 0,
        }));
    }

    // 3. audit estimate
    let mut audit_cutoff: Option<i64> = None;
    let mut audit_would_delete: i64 = 0;
    if let Some(days) = req.audit_keep_days {
        let cutoff = now_ms - days * 86_400_000;
        audit_cutoff = Some(cutoff);
        if table_exists(main_db, "audit") {
            audit_would_delete = main_db
                .query_row("SELECT COUNT(*) FROM audit WHERE ts < ?1", params![cutoff], |r| r.get(0))
                .unwrap_or(0);
            if audit_would_delete > 0 {
                will_mutate_db = true;
            }
        }
        plan_items.push(json!({
            "key": "audit",
            "label": format!("历史审计记录 (audit, >{days} 天)"),
            "rows": audit_would_delete,
            "bytes": 0,
        }));
    }

    // 4. legacy emo2_* in mem.db
    let emo_tables = ["emo2_rounds", "emo2_mood", "emo2_relation", "emo2_episodes"];
    let mut legacy_emo_would_delete: i64 = 0;
    if req.purge_legacy_emo_in_mem {
        for t in emo_tables {
            if table_exists(main_db, t) {
                let c: i64 = main_db
                    .query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0))
                    .unwrap_or(0);
                legacy_emo_would_delete += c;
            }
        }
        if legacy_emo_would_delete > 0 {
            will_mutate_db = true;
        }
        plan_items.push(json!({
            "key": "legacyEmoInMem",
            "label": "mem.db 内旧版情绪冗余表 (emo2_*)",
            "rows": legacy_emo_would_delete,
            "bytes": 0,
        }));
    }

    // 5. logs/*.jsonl
    let mut logs_to_delete: Vec<(String, PathBuf, u64)> = Vec::new();
    if let Some(days) = req.logs_keep_days {
        for (name, date, path, bytes) in scan_jsonl_logs(&paths.logs_dir()) {
            let age = (today - date).num_days();
            if age > days {
                logs_to_delete.push((name, path, bytes));
            }
        }
        let log_bytes: u64 = logs_to_delete.iter().map(|x| x.2).sum();
        plan_items.push(json!({
            "key": "logsJsonl",
            "label": format!("按天 JSONL 日志 (日志/*.jsonl, >{days} 天)"),
            "files": logs_to_delete.len(),
            "bytes": log_bytes,
        }));
    }

    // 6. legacy residuals
    let residuals_to_delete = if req.purge_legacy_residuals {
        scan_legacy_residuals(paths)
    } else {
        Vec::new()
    };
    if req.purge_legacy_residuals {
        let res_bytes: u64 = residuals_to_delete.iter().map(|r| r.bytes).sum();
        plan_items.push(json!({
            "key": "legacyResiduals",
            "label": "历史旧库备份与空壳残留",
            "files": residuals_to_delete.len(),
            "bytes": res_bytes,
        }));
    }

    let est_total_rows: i64 = tool_calls_would_delete
        + events_would_delete
        + audit_would_delete
        + legacy_emo_would_delete;
    let est_total_file_bytes: u64 = logs_to_delete.iter().map(|x| x.2).sum::<u64>()
        + residuals_to_delete.iter().map(|r| r.bytes).sum::<u64>();

    if req.dry_run {
        return Ok(json!({
            "ok": true,
            "dryRun": true,
            "estimatedRows": est_total_rows,
            "estimatedFileBytes": est_total_file_bytes,
            "items": plan_items,
        }));
    }

    // Execute! Take safety snapshot before mutating DB if requested.
    let mut pre_snapshot_id: Option<String> = None;
    if will_mutate_db && req.snapshot_before {
        let snap = create_snapshot(
            paths,
            main_db,
            handover_db,
            transcript_db,
            "pre-cleanup",
            "表级清理前自动兜底快照",
            "core",
            None,
        )?;
        pre_snapshot_id = snap["snapshot"]["id"].as_str().map(str::to_owned);
    }

    let mem_before_bytes =
        file_size_or_zero(&paths.main_db()).saturating_add(file_size_or_zero(&sidecar_path(&paths.main_db(), "-wal")));

    let mut deleted_rows: i64 = 0;
    if will_mutate_db {
        let tx = main_db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| format!("开启清理事务失败: {e}"))?;

        if tool_calls_cutoff_ts.is_some() || tool_calls_cutoff_id.is_some() {
            let n = match (tool_calls_cutoff_ts, tool_calls_cutoff_id) {
                (Some(ts), Some(id)) => tx.execute(
                    "DELETE FROM tool_calls WHERE ts < ?1 OR id <= ?2",
                    params![ts, id],
                ),
                (Some(ts), None) => tx.execute("DELETE FROM tool_calls WHERE ts < ?1", params![ts]),
                (None, Some(id)) => tx.execute("DELETE FROM tool_calls WHERE id <= ?1", params![id]),
                (None, None) => Ok(0),
            }
            .map_err(|e| format!("清理 tool_calls 失败: {e}"))?;
            deleted_rows += n as i64;
        }

        if let Some(cutoff) = events_cutoff {
            if table_exists(&tx, "events") {
                let n = tx
                    .execute("DELETE FROM events WHERE ts < ?1", params![cutoff])
                    .map_err(|e| format!("清理 events 失败: {e}"))?;
                deleted_rows += n as i64;
            }
        }

        if let Some(cutoff) = audit_cutoff {
            if table_exists(&tx, "audit") {
                let n = tx
                    .execute("DELETE FROM audit WHERE ts < ?1", params![cutoff])
                    .map_err(|e| format!("清理 audit 失败: {e}"))?;
                deleted_rows += n as i64;
            }
        }

        if req.purge_legacy_emo_in_mem {
            for t in emo_tables {
                if table_exists(&tx, t) {
                    let n = tx
                        .execute(&format!("DELETE FROM {t}"), [])
                        .map_err(|e| format!("清理旧表 {t} 失败: {e}"))?;
                    deleted_rows += n as i64;
                }
            }
        }

        tx.commit().map_err(|e| format!("提交清理事务失败: {e}"))?;
    }

    if req.vacuum_after && will_mutate_db {
        let _ = main_db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        main_db
            .execute_batch("VACUUM;")
            .map_err(|e| format!("清理后 VACUUM 失败: {e}"))?;
        let _ = main_db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    }

    let mut deleted_files = 0usize;
    let mut freed_file_bytes = 0u64;
    let mut failed_files: Vec<Value> = Vec::new();

    for (_, p, bytes) in &logs_to_delete {
        match fs::remove_file(p) {
            Ok(()) => {
                deleted_files += 1;
                freed_file_bytes = freed_file_bytes.saturating_add(*bytes);
            }
            Err(e) => {
                failed_files.push(json!({ "path": p.to_string_lossy(), "error": e.to_string() }));
            }
        }
    }
    for r in &residuals_to_delete {
        let res = if r.is_dir {
            fs::remove_dir_all(&r.abs_path)
        } else {
            fs::remove_file(&r.abs_path)
        };
        match res {
            Ok(()) => {
                deleted_files += 1;
                freed_file_bytes = freed_file_bytes.saturating_add(r.bytes);
            }
            Err(e) => {
                failed_files.push(json!({ "path": r.abs_path.to_string_lossy(), "error": e.to_string() }));
            }
        }
    }

    let mem_after_bytes =
        file_size_or_zero(&paths.main_db()).saturating_add(file_size_or_zero(&sidecar_path(&paths.main_db(), "-wal")));
    let db_freed_bytes = (mem_before_bytes as i64).saturating_sub(mem_after_bytes as i64);

    Ok(json!({
        "ok": true,
        "dryRun": false,
        "preSnapshotId": pre_snapshot_id,
        "deletedRows": deleted_rows,
        "deletedFiles": deleted_files,
        "failedFiles": failed_files,
        "freedFileBytes": freed_file_bytes,
        "dbFreedBytes": db_freed_bytes,
        "items": plan_items,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_sqlite;
    use crate::transcript::open_transcript_sqlite;
    use tempfile::TempDir;

    fn setup_env() -> (TempDir, MemoryPaths, Connection, Connection, Connection) {
        let tmp = TempDir::new().unwrap();
        let data_root = tmp.path().to_path_buf();
        let memory_dir = data_root.join("memory");
        let paths = MemoryPaths::new(memory_dir, data_root);
        let main_db = open_sqlite(&paths.main_db()).unwrap();
        let handover_db = open_sqlite(&paths.handover_db()).unwrap();
        let transcript_db = open_transcript_sqlite(&paths.transcript_db()).unwrap();
        (tmp, paths, main_db, handover_db, transcript_db)
    }

    #[test]
    fn snapshot_create_verify_and_online_restore_roundtrip() {
        let (_tmp, paths, mut main_db, mut handover_db, mut transcript_db) = setup_env();
        main_db
            .execute(
                "INSERT INTO items(rel,title,category,body,indexed_at) VALUES ('a','Alpha','Test','v1 body',100)",
                [],
            )
            .unwrap();

        let created = create_snapshot(
            &paths,
            &mut main_db,
            &mut handover_db,
            &mut transcript_db,
            "manual",
            "before mutate",
            "core",
            None,
        )
        .unwrap();
        let snap_id = created["snapshot"]["id"].as_str().unwrap().to_string();
        assert_eq!(list_snapshots(&paths).len(), 1);

        // Mutate live DB after snapshot
        main_db
            .execute("UPDATE items SET body = 'v2 mutated' WHERE rel = 'a'", [])
            .unwrap();
        let cur: String = main_db
            .query_row("SELECT body FROM items WHERE rel = 'a'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(cur, "v2 mutated");

        // Restore online from snapshot -> should revert body AND create pre-restore backup
        let restored = restore_snapshot(
            &paths,
            &mut main_db,
            &mut handover_db,
            &mut transcript_db,
            &snap_id,
            None,
        )
        .unwrap();
        assert_eq!(restored["ok"], true);
        let pre_id = restored["preRestoreSnapshotId"].as_str().unwrap();
        assert!(!pre_id.is_empty());
        assert_eq!(list_snapshots(&paths).len(), 2);

        let after: String = main_db
            .query_row("SELECT body FROM items WHERE rel = 'a'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(after, "v1 body");

        // Deleting snapshot cleans directory
        let del = delete_snapshot(&paths, pre_id).unwrap();
        assert_eq!(del["ok"], true);
        assert_eq!(list_snapshots(&paths).len(), 1);
    }

    #[test]
    fn restore_rejects_tampered_snapshot_file() {
        let (_tmp, paths, mut main_db, mut handover_db, mut transcript_db) = setup_env();
        let created = create_snapshot(
            &paths,
            &mut main_db,
            &mut handover_db,
            &mut transcript_db,
            "manual",
            "tamper test",
            "core",
            None,
        )
        .unwrap();
        let snap_id = created["snapshot"]["id"].as_str().unwrap().to_string();
        let mem_file = paths.snapshots_dir().join(&snap_id).join("mem.db");
        let mut bytes = fs::read(&mem_file).unwrap();
        bytes[0] ^= 0xFF;
        fs::write(&mem_file, bytes).unwrap();

        let err = restore_snapshot(
            &paths,
            &mut main_db,
            &mut handover_db,
            &mut transcript_db,
            &snap_id,
            None,
        )
        .unwrap_err();
        assert!(err.contains("SHA-256"), "expected sha mismatch, got {err}");
    }

    #[test]
    fn cleanup_dry_run_and_execute_prunes_tables_logs_and_residuals() {
        let (_tmp, paths, mut main_db, mut handover_db, mut transcript_db) = setup_env();
        let now_ms = Utc::now().timestamp_millis();
        let old_ms = now_ms - 90 * 86_400_000;

        main_db
            .execute_batch(
                "CREATE TABLE tool_calls (id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL, tool TEXT);
                 CREATE TABLE emo2_rounds (id INTEGER PRIMARY KEY AUTOINCREMENT, note TEXT);",
            )
            .unwrap();
        main_db
            .execute("INSERT INTO tool_calls(ts, tool) VALUES (?1, 'old'), (?2, 'new')", params![old_ms, now_ms])
            .unwrap();
        main_db
            .execute("INSERT INTO events(ts, type) VALUES (?1, 'old'), (?2, 'new')", params![old_ms, now_ms])
            .unwrap();
        main_db
            .execute("INSERT INTO emo2_rounds(note) VALUES ('legacy')", [])
            .unwrap();

        // Create old and recent jsonl log files + legacy .bak.db
        fs::create_dir_all(paths.logs_dir()).unwrap();
        fs::write(paths.logs_dir().join("20200101.jsonl"), b"old log\n").unwrap();
        let today_name = format!("{}.jsonl", Utc::now().format("%Y%m%d"));
        fs::write(paths.logs_dir().join(&today_name), b"today log\n").unwrap();
        fs::write(paths.memory_dir.join("mem.bak.20261219.db"), b"bak").unwrap();
        fs::write(paths.data_root.join("mem.db"), b"").unwrap();

        let dry = CleanupRequest {
            dry_run: true,
            snapshot_before: true,
            vacuum_after: false,
            tool_calls: Some(ToolCallsPolicy {
                keep_days: Some(30),
                keep_max_rows: None,
            }),
            events_keep_days: Some(30),
            audit_keep_days: None,
            purge_legacy_emo_in_mem: true,
            logs_keep_days: Some(14),
            purge_legacy_residuals: true,
        };
        let dry_res = run_cleanup(&paths, &mut main_db, &mut handover_db, &mut transcript_db, &dry).unwrap();
        assert_eq!(dry_res["dryRun"], true);
        assert_eq!(dry_res["estimatedRows"], 3); // 1 tool_call + 1 event + 1 emo2_round

        let exec = CleanupRequest {
            dry_run: false,
            snapshot_before: true,
            vacuum_after: true,
            tool_calls: Some(ToolCallsPolicy {
                keep_days: Some(30),
                keep_max_rows: None,
            }),
            events_keep_days: Some(30),
            audit_keep_days: None,
            purge_legacy_emo_in_mem: true,
            logs_keep_days: Some(14),
            purge_legacy_residuals: true,
        };
        let exec_res = run_cleanup(&paths, &mut main_db, &mut handover_db, &mut transcript_db, &exec).unwrap();
        assert_eq!(exec_res["ok"], true);
        assert_eq!(exec_res["deletedRows"], 3);
        assert_eq!(exec_res["deletedFiles"], 3); // 20200101.jsonl + mem.bak + 0-byte root mem.db
        assert!(exec_res["preSnapshotId"].as_str().is_some());
        assert!(paths.logs_dir().join(&today_name).is_file());
        assert!(!paths.logs_dir().join("20200101.jsonl").exists());
        assert!(!paths.memory_dir.join("mem.bak.20261219.db").exists());
        assert!(!paths.data_root.join("mem.db").exists());
    }
}
