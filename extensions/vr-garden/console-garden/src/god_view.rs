//! 上帝视角事件流：给老板看的完整日志。
//!
//! # 为什么与「各 AI 自己的听觉视图」分开
//!
//! 这两件事看起来都是「事件流」，但**判据完全不同**：
//!
//! | | 上帝视角 | 听觉视图（`host_history`） |
//! | --- | --- | --- |
//! | 谁能看 | 老板/调试者 | 只有那个角色 |
//! | 内容 | **所有**事件，含「谁没收到、为什么」 | 只有该角色当时**感知得到**的版本 |
//! | 存哪 | 内存环形缓冲 | SQLite（重启后仍在） |
//! | 生命周期 | 重启即清 | 按 `prune` 保留 |
//!
//! 混成一张表会两头坏：
//! - 给 AI 的视图里混进「别人听到了什么」⇒ 串味，它能听见本不该听见的内容；
//! - 给老板的视图依赖「谁在场」的裁剪 ⇒ 看不到「这句为什么没送到」，
//!   而这恰恰是排障最需要的一类事实。
//!
//! ⇒ 分开存。上帝视角是**调试视图**，不带任何权限裁剪，只做容量限制。

use std::collections::VecDeque;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// 一条上帝视角事件。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GodEvent {
    /// 单调递增序号，从 1 开始。调试时按它对齐。
    pub seq: u64,
    /// 发生时刻（RFC3339，秒级）。
    pub time: String,
    /// 事件类别，稳定字符串：
    /// `presence` / `player_speech` / `routed` / `wake` / `brake` / `model` /
    /// `write` / `debug`。
    pub kind: String,
    /// 一句话摘要（人读）。
    pub summary: String,
    /// 结构化明细（机读）。字段随 `kind` 变，不在这里定死。
    pub data: Value,
}

/// 环形缓冲持有者。
pub struct GodView {
    inner: Mutex<Inner>,
}

struct Inner {
    events: VecDeque<GodEvent>,
    next_seq: u64,
    capacity: usize,
}

impl GodView {
    /// `capacity` 会被夹到至少 16：0 会让 `push` 立刻把刚写的那条挤掉，
    /// 表现为「接口能用但一条都看不到」，比不提供更误事。
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(Inner {
                events: VecDeque::new(),
                next_seq: 1,
                capacity: capacity.max(16),
            }),
        }
    }

    /// 记一条。返回分配到的 `seq`。
    pub fn push(&self, kind: &str, summary: impl Into<String>, data: Value) -> u64 {
        let mut g = self.lock();
        let seq = g.next_seq;
        g.next_seq += 1;
        let cap = g.capacity;
        g.events.push_back(GodEvent {
            seq,
            time: crate::protocol::now_rfc3339(),
            kind: kind.to_string(),
            summary: summary.into(),
            data,
        });
        // 环形：超出容量就丢最老的。**丢老的比丢新的好**——
        // 排障看的是「刚才发生了什么」，不是「一开机发生了什么」。
        while g.events.len() > cap {
            g.events.pop_front();
        }
        seq
    }

    /// 取 `after` 之后的事件。`after = 0` 表示从头（缓冲内最早的那条）。
    pub fn since(&self, after: u64, limit: usize) -> Vec<GodEvent> {
        let g = self.lock();
        g.events
            .iter()
            .filter(|e| e.seq > after)
            .take(limit.max(1))
            .cloned()
            .collect()
    }

    /// 最近 `n` 条（老→新）。
    pub fn tail(&self, n: usize) -> Vec<GodEvent> {
        let g = self.lock();
        let skip = g.events.len().saturating_sub(n);
        g.events.iter().skip(skip).cloned().collect()
    }

    /// 当前缓冲里的条数与下一个序号。
    pub fn stats(&self) -> (usize, u64) {
        let g = self.lock();
        (g.events.len(), g.next_seq)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // 临界区只是推/取一个 VecDeque，没有会留下半截状态的逻辑。
        // 上一个持锁线程 panic 也不会让它自相矛盾，所以容忍中毒。
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// 把一批投递结果折成一条 `wake` 事件的明细。
///
/// 单独一个函数是因为这个形状要在两处用（`/v1/debug/player-speech` 与
/// 真实事件路径），各拼一遍迟早字段对不上。
pub fn wake_batch_data(
    scene_run_id: &str,
    event_id: &str,
    reports: &[(String, crate::wake_bridge::WakeReport)],
) -> Value {
    let woke: Vec<Value> = reports
        .iter()
        .filter(|(_, r)| r.is_woke())
        .map(|(t, r)| r.to_json(t))
        .collect();
    let silent: Vec<Value> = reports
        .iter()
        .filter(|(_, r)| !r.is_woke())
        .map(|(t, r)| r.to_json(t))
        .collect();
    json!({
        "sceneRunId": scene_run_id,
        "eventId": event_id,
        "wokeCount": woke.len(),
        "silentCount": silent.len(),
        "woke": woke,
        "silent": silent,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seq_starts_at_one_and_increments() {
        let g = GodView::new(10);
        assert_eq!(g.push("debug", "第一条", json!({})), 1);
        assert_eq!(g.push("debug", "第二条", json!({})), 2);
        assert_eq!(g.stats(), (2, 3));
    }

    /// 超出容量时丢最老的，**不丢最新的**。
    #[test]
    fn capacity_drops_the_oldest_not_the_newest() {
        let g = GodView::new(16); // 会被夹到 16
        for i in 0..20 {
            g.push("debug", format!("第{i}条"), json!({}));
        }
        let all = g.since(0, 100);
        assert_eq!(all.len(), 16);
        // 最老的 5 条（seq 1..=5）应该被挤掉
        assert_eq!(all.first().unwrap().seq, 5);
        assert_eq!(all.last().unwrap().seq, 20);
    }

    /// 容量 0 / 1 会被夹到 16：否则「写一条立刻丢掉一条」，
    /// 接口能用但永远看不到东西。
    #[test]
    fn tiny_capacity_is_clamped() {
        let g = GodView::new(0);
        g.push("debug", "x", json!({}));
        assert_eq!(g.stats().0, 1, "写进去的这条不该被自己挤掉");
        assert_eq!(g.since(0, 100).len(), 1);
    }

    #[test]
    fn since_filters_by_seq_and_honours_limit() {
        let g = GodView::new(100);
        for i in 0..10 {
            g.push("debug", format!("{i}"), json!({}));
        }
        let got = g.since(7, 100);
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].seq, 8);
        assert_eq!(g.since(0, 4).len(), 4);
    }

    #[test]
    fn tail_returns_newest_in_ascending_order() {
        let g = GodView::new(100);
        for i in 0..5 {
            g.push("debug", format!("{i}"), json!({}));
        }
        let t = g.tail(2);
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].seq, 4);
        assert_eq!(t[1].seq, 5);
    }

    /// 投递结果要能分清「送成了」和「没送成」，两者都留证据。
    #[test]
    fn wake_batch_splits_woke_and_silent() {
        use crate::wake_bridge::WakeReport;
        let reports = vec![
            (
                "fish".to_string(),
                WakeReport::Woke {
                    via: "plugin-http",
                    session_id: Some("s1".into()),
                    delivery_confirmed: true,
                },
            ),
            (
                "codex".to_string(),
                WakeReport::Silent {
                    reason: "没报门牌号".into(),
                },
            ),
        ];
        let v = wake_batch_data("g1", "e1", &reports);
        assert_eq!(v["wokeCount"], 1);
        assert_eq!(v["silentCount"], 1);
        assert_eq!(v["woke"][0]["target"], "fish");
        assert_eq!(v["silent"][0]["reason"], "没报门牌号");
        assert_eq!(v["sceneRunId"], "g1");
    }
}
