use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;

const MAX_RING: usize = 2000;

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
    tx: broadcast::Sender<LogRow>,
    log_file: Option<PathBuf>,
}

struct LogInner {
    seq: u64,
    ring: VecDeque<LogRow>,
}

impl LogHub {
    pub fn new(data_root: Option<&Path>) -> Self {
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
            tx,
            log_file,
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
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(p) {
                if let Ok(line) = serde_json::to_string(&row) {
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
