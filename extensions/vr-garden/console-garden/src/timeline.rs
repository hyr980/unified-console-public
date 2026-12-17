//! 全链路耗时时间线（内存环形缓冲，供 `/v1/debug/timeline` 与日志排查）。
//!
//! 记录粒度：每个阶段一条 `{atMs, stage, requestId, speaker/character, cold, lane, detail}`。
//! 只记时间与元数据，不保存用户音频；缺数据的阶段明确没有条目，不补假值。

use std::collections::VecDeque;
use std::sync::Mutex;

use serde_json::{json, Value};

const CAPACITY: usize = 4000;

#[derive(Default)]
pub struct Timeline {
    entries: Mutex<VecDeque<Value>>,
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl Timeline {
    pub fn push(&self, stage: &str, request_id: &str, actor: &str, mut detail: Value) {
        let entry = json!({
            "atMs": now_ms(),
            "stage": stage,
            "requestId": request_id,
            "actor": actor,
            "detail": detail.take(),
        });
        let mut g = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        if g.len() >= CAPACITY {
            g.pop_front();
        }
        g.push_back(entry);
    }

    pub fn since(&self, after_ms: u64, limit: usize) -> Vec<Value> {
        let g = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        g.iter()
            .filter(|v| v.get("atMs").and_then(|x| x.as_u64()).unwrap_or(0) > after_ms)
            .take(limit.max(1))
            .cloned()
            .collect()
    }
}
