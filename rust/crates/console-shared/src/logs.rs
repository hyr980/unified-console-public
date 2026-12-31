use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;

const MAX_RING: usize = 2000;
const DEFAULT_MAX_LOG_BYTES: u64 = 10 * 1024 * 1024;
const DEFAULT_MAX_LOG_BACKUPS: usize = 3;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogRow {
    pub seq: u64,
    pub ts: String,
    pub service: String,
    pub level: String,
    pub msg: String,
}

#[derive(Clone)]
pub struct LogHub {
    inner: Arc<Mutex<LogInner>>,
    file_lock: Arc<Mutex<()>>,
    tx: broadcast::Sender<LogRow>,
    log_file: Option<PathBuf>,
    max_log_bytes: u64,
    max_log_backups: usize,
}

struct LogInner {
    seq: u64,
    ring: VecDeque<LogRow>,
}

impl LogHub {
    pub fn new(data_root: Option<&Path>) -> Self {
        Self::with_limits(data_root, DEFAULT_MAX_LOG_BYTES, DEFAULT_MAX_LOG_BACKUPS)
    }

    pub fn with_limits(data_root: Option<&Path>, max_log_bytes: u64, max_log_backups: usize) -> Self {
        let (tx, _) = broadcast::channel(512);
        let log_file = data_root.map(|r| r.join("control").join("supervisor.jsonl"));
        if let Some(p) = &log_file {
            if let Some(parent) = p.parent() {
                let _ = fs::create_dir_all(parent);
            }
        }
        Self {
            inner: Arc::new(Mutex::new(LogInner {
                seq: 0,
                ring: VecDeque::with_capacity(MAX_RING),
            })),
            file_lock: Arc::new(Mutex::new(())),
            tx,
            log_file,
            max_log_bytes,
            max_log_backups,
        }
    }

    pub fn push(&self, service: &str, level: &str, msg: impl Into<String>) -> LogRow {
        let row = {
            let mut g = self.inner.lock().unwrap();
            g.seq += 1;
            let row = LogRow {
                seq: g.seq,
                ts: Utc::now().to_rfc3339(),
                service: service.to_string(),
                level: level.to_string(),
                msg: msg.into(),
            };
            if g.ring.len() >= MAX_RING {
                g.ring.pop_front();
            }
            g.ring.push_back(row.clone());
            row
        };
        if let Some(p) = &self.log_file {
            if let Ok(line) = serde_json::to_string(&row) {
                let _fg = self.file_lock.lock().unwrap_or_else(|e| e.into_inner());
                let incoming_len = (line.len() as u64).saturating_add(1);
                if self.max_log_bytes > 0 {
                    let current_len = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                    if current_len > 0 && current_len.saturating_add(incoming_len) > self.max_log_bytes {
                        rotate_log_file(p, self.max_log_backups);
                    }
                }
                if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(p) {
                    let _ = writeln!(f, "{line}");
                }
            }
        }
        let _ = self.tx.send(row.clone());
        row
    }

    pub fn info(&self, service: &str, msg: impl Into<String>) {
        self.push(service, "info", msg);
    }

    pub fn warn(&self, service: &str, msg: impl Into<String>) {
        self.push(service, "warn", msg);
    }

    pub fn error(&self, service: &str, msg: impl Into<String>) {
        self.push(service, "error", msg);
    }

    pub fn current_seq(&self) -> u64 {
        self.inner.lock().unwrap().seq
    }

    pub fn oldest_seq(&self) -> u64 {
        self.inner
            .lock()
            .unwrap()
            .ring
            .front()
            .map(|r| r.seq)
            .unwrap_or(0)
    }

    pub fn since(&self, since_seq: u64, service: Option<&str>, level: Option<&str>, limit: usize) -> Vec<LogRow> {
        let g = self.inner.lock().unwrap();
        g.ring
            .iter()
            .filter(|r| r.seq > since_seq)
            .filter(|r| service.map(|s| r.service == s).unwrap_or(true))
            .filter(|r| level.map(|l| r.level == l).unwrap_or(true))
            .take(limit)
            .cloned()
            .collect()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<LogRow> {
        self.tx.subscribe()
    }
}

fn rotated_log_path(base: &Path, index: usize) -> PathBuf {
    let name = base
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("supervisor.jsonl");
    base.with_file_name(format!("{name}.{index}"))
}

fn rotate_log_file(base: &Path, max_backups: usize) {
    if max_backups == 0 {
        let _ = fs::remove_file(base);
        return;
    }
    let oldest = rotated_log_path(base, max_backups);
    if oldest.exists() {
        let _ = fs::remove_file(&oldest);
    }
    for i in (1..max_backups).rev() {
        let src = rotated_log_path(base, i);
        let dst = rotated_log_path(base, i + 1);
        if src.exists() {
            let _ = fs::remove_file(&dst);
            let _ = fs::rename(&src, &dst);
        }
    }
    if base.exists() {
        let first = rotated_log_path(base, 1);
        let _ = fs::remove_file(&first);
        let _ = fs::rename(base, &first);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_logs_and_bounds_backups() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = LogHub::with_limits(Some(tmp.path()), 220, 2);
        let log_path = tmp.path().join("control").join("supervisor.jsonl");
        for i in 0..10 {
            hub.info("svc", format!("entry-{i}-payload-padding-0123456789"));
        }
        assert!(log_path.exists());
        assert!(rotated_log_path(&log_path, 1).exists());
        assert!(rotated_log_path(&log_path, 2).exists());
        assert!(!rotated_log_path(&log_path, 3).exists());

        let current = fs::read_to_string(&log_path).unwrap();
        assert!(current.contains("entry-9-payload"));
        for line in current.lines() {
            let row: LogRow = serde_json::from_str(line).unwrap();
            assert_eq!(row.service, "svc");
        }
    }

    #[test]
    fn preserves_existing_log_within_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let control = tmp.path().join("control");
        fs::create_dir_all(&control).unwrap();
        let log_path = control.join("supervisor.jsonl");
        let existing = "{\"seq\":1,\"ts\":\"2026-01-01T00:00:00Z\",\"service\":\"pre\",\"level\":\"info\",\"msg\":\"keep-me\"}\n";
        fs::write(&log_path, existing).unwrap();

        let hub = LogHub::with_limits(Some(tmp.path()), 4096, 2);
        hub.info("svc", "new-entry");

        let content = fs::read_to_string(&log_path).unwrap();
        assert!(content.contains("keep-me"));
        assert!(content.contains("new-entry"));
        assert!(!rotated_log_path(&log_path, 1).exists());
    }
}
