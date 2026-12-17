//! 联调优化运行开关（2026-12-17）：每项独立开关、独立回退，不碰既有 `Switches` 快照。
//!
//! 文件：`<data_dir>/link_opt.json`（缺省=新行为开启；某项写 false 即回退到旧行为）。
//! 语义：
//! - `player_only_wake`：只有玩家真实语音才触发听觉唤醒；AI 普通发言只按可听范围写旁听历史+刹车计数。
//! - `silent_presence`：进退场事件只记历史，不推送会话。
//! - `silent_mid_nudge`：5–15 米旁听提醒只计数，不推送会话。
//! - `nearby_real_only`：简报「5米内正在说话」只列说话人+真实在播音者（按听者位置算）。
//! - `async_tts_ack`：语音写入回执异步返回，后台合成后再下发播放。
//! - `wake_dedupe`：投递前按 场景+原始发言ID+目标角色 原子去重。
//! - `timeline_trace`：记录全链路耗时时间线（`/v1/debug/timeline` 可查）。
//! - `steer_busy`：唤醒遇到忙会话必须插话进当前轮（DSH `mode:"steer"`），禁止排队降级。

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LinkOpt {
    pub player_only_wake: bool,
    pub silent_presence: bool,
    pub silent_mid_nudge: bool,
    pub nearby_real_only: bool,
    pub async_tts_ack: bool,
    pub wake_dedupe: bool,
    pub timeline_trace: bool,
    pub steer_busy: bool,
    /// 玩家点名/群呼/未点名默认应答人的本地规则路由。
    pub addressed_routing: bool,
}

impl Default for LinkOpt {
    fn default() -> Self {
        Self {
            player_only_wake: true,
            silent_presence: true,
            silent_mid_nudge: true,
            nearby_real_only: true,
            async_tts_ack: true,
            wake_dedupe: true,
            timeline_trace: true,
            // 生产 main.rs 显式打开；测试/老调用方默认关闭（保持旧行为）。
            steer_busy: false,
            addressed_routing: true,
        }
    }
}

impl LinkOpt {
    pub fn load(data_dir: &Path) -> Self {
        let p = data_dir.join("link_opt.json");
        match std::fs::read_to_string(&p) {
            Ok(s) => serde_json::from_str(&s).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }
}

/// 联调优化运行态（挂在 `AppState.ops`）。
pub struct OpsState {
    pub opt: Mutex<LinkOpt>,
    /// 唤醒去重表：key → 首次占位时刻(ms)。
    pub wake_dedupe: Mutex<HashMap<String, u64>>,
    pub timeline: crate::timeline::Timeline,
}

impl OpsState {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            opt: Mutex::new(LinkOpt::load(data_dir)),
            wake_dedupe: Mutex::new(HashMap::new()),
            timeline: crate::timeline::Timeline::default(),
        }
    }

    pub fn opt_now(&self) -> LinkOpt {
        self.opt.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

/// 近期对话对象的有效期（毫秒）：玩家最后一次发言选中/被回应的人，超过该时长不再沿用。
pub const RECENT_PARTNER_TTL_MS: u64 = 60_000;

/// 原子去重：同一键只放行一次（TTL 内）。返回 true=本次占位成功，可投递。
pub fn dedupe_claim(map: &Mutex<HashMap<String, u64>>, key: &str, ttl_ms: u64) -> bool {
    let now = crate::timeline::now_ms();
    let mut g = map.lock().unwrap_or_else(|p| p.into_inner());
    g.retain(|_, t| now.saturating_sub(*t) < ttl_ms);
    if g.contains_key(key) {
        return false;
    }
    g.insert(key.to_string(), now);
    true
}

/// 投递失败后释放占位，允许重试。
pub fn dedupe_release(map: &Mutex<HashMap<String, u64>>, key: &str) {
    map.lock().unwrap_or_else(|p| p.into_inner()).remove(key);
}
