//! 花园随机唤醒（`seq=2162` 第 2 项 + `seq=2168` 审查修复）：
//! 每 5–15 分钟均匀抽样一次，从 `["antigravity", "gemini", "fish"]` 里
//! 均匀抽 1 位在场且**严格空闲**的角色发起一次轻量唤醒。
//!
//! # 硬约束
//!
//! 1. **不补跑、不重抽、不排队**：到期无论跳过还是触发，立刻推进 `next_due_ms` 到下一个 5–15 分钟区间。
//! 2. **滚动 1 小时上限 3 次（全花园共享）**：无每日上限；**一旦发出唤醒请求即计数**
//!    （即使投递回执随后报告 partial / silent / error，也算 1 次）。
//! 3. **重连与重启均保留、仅新会话重置**：状态挂在 `SceneRuntime.random_wake` 上，
//!    并按 `scene_run_id` 持久化在 `garden.db` 的 `random_wake_state` 表。
//!    - `scene_connect` 热重连（`resumed: true`）沿用原实例；
//!    - 服务重启后 `store.load_snapshot(run_id)` 分支从 `random_wake_state` 恢复；
//!    - 新建花园会话（`resumed: false`）才重置计数并重抽首个 5–15 分钟间隔。
//! 4. **不持锁 await**：所有网络探询（`garden_busy_gate`）和投递（`deliver_garden_brief_idle_only`）
//!    均在释放 `scenes` / `store` 锁之后执行。
//! 5. **严格空闲投递（禁 steer / 禁同轮注入 / 禁排队）**：
//!    只通过 `wake_bridge::deliver_garden_brief_idle_only` 投递；若预检或发送瞬间变为忙态，
//!    直接跳过并记录原因。
//! 6. **真实场景简报 + 可关联 `wake_id`**：简报带目标当前位置/姿态/座位/是否播音及附近在场者距离，
//!    全程不编造、不连锁唤醒其他角色；`tracing::info!` 与 `state.god` 均带同一 `wake_id`。

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::http::state::{active_scene_key, uuid_like, AppState};
use crate::protocol::{Posture, SceneSnapshot};
use crate::wake_bridge::{
    deliver_garden_brief_idle_only, garden_busy_gate, idle_gate_allows_delivery, GardenWake,
    WakeReport, GARDEN_PURPOSE,
};

/// 最小随机唤醒间隔：5 分钟（毫秒）。
pub const MIN_INTERVAL_MS: u64 = 5 * 60 * 1000;
/// 最大随机唤醒间隔：15 分钟（毫秒）。
pub const MAX_INTERVAL_MS: u64 = 15 * 60 * 1000;
/// 滚动计数窗口：1 小时（毫秒）。
pub const ROLLING_WINDOW_MS: u64 = 60 * 60 * 1000;
/// 滚动 1 小时窗口内全花园最大唤醒次数（无每日上限）。
pub const MAX_WAKES_PER_HOUR: usize = 3;
/// 候选角色：猫猫 / 小猫猫 / 大肥鱼。
pub const CANDIDATES: [&str; 3] = ["antigravity", "gemini", "fish"];
/// 后台轮询节拍（秒）。轻量检查活跃场景的 `next_due_ms`，不积压、不补跑。
const POLL_TICK_SECS: u64 = 15;
/// 唤醒投递 HTTP 超时（毫秒）。
const PUSH_TIMEOUT_MS: u64 = 8_000;
/// 简报中最多列出的附近在场对象数。
const MAX_NEARBY_IN_BRIEF: usize = 4;

/// 构造可关联的 `wake_id`：`rw-<scene_run_id前8位>-<now_ms>`。
pub fn make_wake_id(scene_run_id: &str, now_ms: u64) -> String {
    let short: String = scene_run_id.chars().take(8).collect();
    format!("rw-{short}-{now_ms}")
}

/// 生成一个均匀分布的 `u64`（复用已依赖的 `getrandom`）。
fn random_u64() -> u64 {
    let mut buf = [0u8; 8];
    if let Err(e) = getrandom::getrandom(&mut buf) {
        tracing::warn!("random_wake: getrandom 失败（{e}），退回时间戳扰动");
        let t = crate::timeline::now_ms();
        return t
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
    }
    u64::from_le_bytes(buf)
}

/// 在 `0..bound` 上做无偏均匀采样（`bound > 0`）。
fn uniform_below(bound: u64) -> u64 {
    debug_assert!(bound > 0);
    let zone = u64::MAX - (u64::MAX % bound);
    loop {
        let v = random_u64();
        if v < zone {
            return v % bound;
        }
    }
}

/// 确定性把任意 `u64` 映射到 `[MIN_INTERVAL_MS, MAX_INTERVAL_MS]`。
pub fn sample_interval_from(rng_val: u64) -> u64 {
    let span = MAX_INTERVAL_MS - MIN_INTERVAL_MS + 1;
    MIN_INTERVAL_MS + (rng_val % span)
}

/// 均匀采样下一次唤醒间隔：`300_000..=900_000` ms（5–15 分钟）。
pub fn sample_interval_ms() -> u64 {
    let span = MAX_INTERVAL_MS - MIN_INTERVAL_MS + 1;
    MIN_INTERVAL_MS + uniform_below(span)
}

/// 确定性把任意 `u64` 映射到候选角色之一。
pub fn pick_candidate_from(rng_val: u64) -> &'static str {
    CANDIDATES[(rng_val as usize) % CANDIDATES.len()]
}

/// 从 `["antigravity", "gemini", "fish"]` 均匀抽 1 位候选角色。
pub fn pick_candidate() -> &'static str {
    CANDIDATES[uniform_below(CANDIDATES.len() as u64) as usize]
}

/// 单轮随机唤醒跳过原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    SwitchOff,
    Absent,
    UserChatting,
    ActiveCall,
    HourlyCap { count: usize, max: usize },
    NoBinding,
    BusyOrUnknown { detail: String },
}

impl SkipReason {
    pub fn as_label(&self) -> String {
        match self {
            SkipReason::SwitchOff => "switch_off (Switches.random_wake=false)".to_string(),
            SkipReason::Absent => "absent".to_string(),
            SkipReason::UserChatting => "user_chatting (recent_partner active)".to_string(),
            SkipReason::ActiveCall => "active_call".to_string(),
            SkipReason::HourlyCap { count, max } => format!("hourly_cap ({count}/{max})"),
            SkipReason::NoBinding => "no_garden_binding".to_string(),
            SkipReason::BusyOrUnknown { detail } => format!("busy_or_unknown ({detail})"),
        }
    }
}

/// 挂在 `SceneRuntime` 上并按 `scene_run_id` 持久化的随机唤醒运行态。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct RandomWakeState {
    /// 下次允许检查并尝试随机唤醒的时刻（Unix 毫秒）。
    pub next_due_ms: u64,
    /// 最近 1 小时内已发出（count-on-send）的唤醒时间戳队列（Unix 毫秒，升序）。
    pub recent_wakes_ms: VecDeque<u64>,
}

impl RandomWakeState {
    /// 新建花园会话时调用：清空计数并采样首个 5–15 分钟间隔。
    pub fn new(now_ms: u64) -> Self {
        let interval = sample_interval_ms();
        Self {
            next_due_ms: now_ms.saturating_add(interval),
            recent_wakes_ms: VecDeque::new(),
        }
    }

    /// 供测试指定初始 `next_due_ms`。
    #[cfg(test)]
    pub fn with_due_ms(next_due_ms: u64) -> Self {
        Self {
            next_due_ms,
            recent_wakes_ms: VecDeque::new(),
        }
    }

    /// 当前是否到期。
    pub fn is_due(&self, now_ms: u64) -> bool {
        now_ms >= self.next_due_ms
    }

    /// 清除超过滚动 1 小时窗口（`>= 3_600_000` ms）的旧记录。
    pub fn prune_expired(&mut self, now_ms: u64) {
        self.recent_wakes_ms
            .retain(|&ts| now_ms.saturating_sub(ts) < ROLLING_WINDOW_MS);
    }

    /// 清理过期项后返回当前滚动 1 小时内的唤醒计数。
    pub fn rolling_count(&mut self, now_ms: u64) -> usize {
        self.prune_expired(now_ms);
        self.recent_wakes_ms.len()
    }

    /// 推进 `next_due_ms` 到新的 5–15 分钟随机间隔（不补跑、不累加）。
    pub fn reschedule(&mut self, now_ms: u64) -> u64 {
        let interval = sample_interval_ms();
        self.next_due_ms = now_ms.saturating_add(interval);
        interval
    }

    /// 供测试用确定性间隔重排。
    #[cfg(test)]
    pub fn reschedule_with_interval(&mut self, now_ms: u64, interval_ms: u64) {
        self.next_due_ms = now_ms.saturating_add(interval_ms);
    }

    /// 唤醒请求即将发出时立刻记入滚动窗口（count-on-send）。
    /// 返回记入后的滚动计数。
    pub fn record_sent(&mut self, now_ms: u64) -> usize {
        self.prune_expired(now_ms);
        self.recent_wakes_ms.push_back(now_ms);
        self.recent_wakes_ms.len()
    }
}

/// 纯函数判定本轮是否应跳过（不含需要网络探询的忙闲检查）。
pub fn should_skip(
    random_wake_enabled: bool,
    target_present: bool,
    user_chatting: bool,
    active_call: bool,
    rolling_count: usize,
) -> Option<SkipReason> {
    if !random_wake_enabled {
        return Some(SkipReason::SwitchOff);
    }
    if !target_present {
        return Some(SkipReason::Absent);
    }
    if user_chatting {
        return Some(SkipReason::UserChatting);
    }
    if active_call {
        return Some(SkipReason::ActiveCall);
    }
    if rolling_count >= MAX_WAKES_PER_HOUR {
        return Some(SkipReason::HourlyCap {
            count: rolling_count,
            max: MAX_WAKES_PER_HOUR,
        });
    }
    None
}

/// 从 `SceneSnapshot` 提取目标的真实简短场景事实（`seq=2168` 第 2 项）。
/// 返回 `(brief_text, context_summary)`：
/// - 目标当前位置 `(x, z)`、姿态（站着/坐着/走着）、座位号、是否在说话；
/// - 附近在场的其他角色与玩家及粗略水平距离（最多 `MAX_NEARBY_IN_BRIEF` 个）；
/// - 无位置数据时如实省略，不编造坐标或状态。
pub fn build_scene_context(
    snapshot: &SceneSnapshot,
    target: &str,
    present: &HashMap<String, bool>,
) -> (String, String) {
    let self_char = snapshot.characters.iter().find(|c| c.character_id == target);
    let mut facts: Vec<String> = Vec::new();
    let mut summary_parts: Vec<String> = Vec::new();

    if let Some(ch) = self_char {
        let pos = ch.transform.position;
        let posture_cn = match ch.posture {
            Posture::Standing => "站着",
            Posture::Sitting => "坐着",
            Posture::Walking => "走着",
        };
        let mut self_bits = vec![
            format!("位置({:.1}, {:.1})", pos.x, pos.z),
            posture_cn.to_string(),
        ];
        if let Some(seat) = ch.seat_id.as_deref().filter(|s| !s.trim().is_empty()) {
            self_bits.push(format!("座位:{seat}"));
        }
        if ch.playing_reply_id.is_some() {
            self_bits.push("正在说话".to_string());
        }
        facts.push(format!("你当前：{}", self_bits.join("，")));
        summary_parts.push(format!("pos=({:.1},{:.1}) posture={:?}", pos.x, pos.z, ch.posture));

        let mut nearby: Vec<(f64, String)> = Vec::new();
        let player_dist = pos.horizontal_distance(&snapshot.player.position);
        nearby.push((player_dist, format!("玩家 {player_dist:.1}m")));

        for other in &snapshot.characters {
            if other.character_id == target {
                continue;
            }
            let is_present = other.present
                || present.get(&other.character_id).copied().unwrap_or(false);
            if !is_present {
                continue;
            }
            let d = pos.horizontal_distance(&other.transform.position);
            nearby.push((d, format!("{} {d:.1}m", other.character_id)));
        }
        nearby.sort_by(|a, b| a.0.total_cmp(&b.0));
        let listed: Vec<String> = nearby
            .into_iter()
            .take(MAX_NEARBY_IN_BRIEF)
            .map(|(_, s)| s)
            .collect();
        if !listed.is_empty() {
            facts.push(format!("周围在场：{}", listed.join("、")));
            summary_parts.push(format!("nearby=[{}]", listed.join(",")));
        }
    } else {
        let others: Vec<String> = present
            .iter()
            .filter(|(id, p)| **p && id.as_str() != target)
            .map(|(id, _)| id.clone())
            .take(MAX_NEARBY_IN_BRIEF)
            .collect();
        if !others.is_empty() {
            facts.push(format!("周围在场：{}", others.join("、")));
            summary_parts.push(format!("nearby=[{}]", others.join(",")));
        } else {
            summary_parts.push("no_snapshot_pos".to_string());
        }
    }

    let brief_text = if facts.is_empty() {
        "花园里暂时挺安静，你有空的话可以自由走走、看看周围或说句简短的话（不要替别人发言）。".to_string()
    } else {
        format!(
            "花园里暂时挺安静（{}）。你有空的话可以自由走走、看看周围或说句简短的话（不要替别人发言）。",
            facts.join("；")
        )
    };
    (brief_text, summary_parts.join(" "))
}

/// 玩家近期是否在说话（复用 `RECENT_PARTNER_TTL_MS`）。
pub fn is_user_chatting(recent_partner: Option<&(String, u64)>, now_ms: u64) -> bool {
    recent_partner
        .is_some_and(|(_, at)| now_ms.saturating_sub(*at) <= crate::ops::RECENT_PARTNER_TTL_MS)
}

/// 是否存在尚未超时的进房呼叫（复用 `CALL_TIMEOUT_MS`）。
pub fn has_active_call(
    calling: &HashMap<String, crate::http::call::CallingEntry>,
    now_ms: u64,
) -> bool {
    calling
        .values()
        .any(|e| now_ms.saturating_sub(e.at_ms) < crate::http::call::CALL_TIMEOUT_MS)
}

/// 在锁外持久化 `RandomWakeState`（失败仅记 warn，不中断主循环）。
fn persist_state(state: &AppState, scene_key: &str, snapshot: &RandomWakeState) {
    let store = state.store.lock().unwrap_or_else(|p| p.into_inner());
    if let Err(e) = store.save_random_wake_state(scene_key, snapshot) {
        tracing::warn!("随机唤醒状态落盘失败（scene={scene_key}）：{e}");
    }
}

/// 在后台起一个随机唤醒任务（与 `spawn_pruner` 并列启动）。
pub fn spawn_random_waker(state: Arc<AppState>) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(POLL_TICK_SECS));
        // 跳过启动时刻的立刻触发，让服务先干净就绪。
        ticker.tick().await;
        loop {
            ticker.tick().await;
            run_random_wake_tick(&state).await;
        }
    });
}

/// 执行一次轮询检查。锁只在读取/更新内存态的微秒级临界区内持有，绝不跨 `.await`。
pub async fn run_random_wake_tick(state: &AppState) {
    let now_ms = crate::timeline::now_ms();
    let sw_enabled = state.switches_now().random_wake;

    // ① 持锁快照并立即重排 next_due_ms（无论跳过还是触发，都不补跑、不重抽、不排队）。
    let (
        scene_key,
        wake_id,
        target,
        pre_skip,
        rolling_count,
        next_interval_ms,
        rescheduled_state,
        brief_text,
        context_summary,
    ) = {
        let mut scenes = state.scenes.lock().unwrap_or_else(|p| p.into_inner());
        let Some(key) = active_scene_key(&scenes) else {
            return;
        };
        let Some(rt) = scenes.get_mut(&key) else {
            return;
        };
        if !rt.random_wake.is_due(now_ms) {
            return;
        }
        let target = pick_candidate();
        let next_interval = rt.random_wake.reschedule(now_ms);
        let rolling = rt.random_wake.rolling_count(now_ms);
        let present = rt.scene.present.get(target).copied().unwrap_or(false);
        let chatting = is_user_chatting(rt.recent_partner.as_ref(), now_ms);
        let calling = has_active_call(&rt.calling, now_ms);
        let skip = should_skip(sw_enabled, present, chatting, calling, rolling);
        let wake_id = make_wake_id(&key, now_ms);
        let (brief_text, context_summary) =
            build_scene_context(&rt.scene.snapshot, target, &rt.scene.present);
        let saved = rt.random_wake.clone();
        (
            key,
            wake_id,
            target,
            skip,
            rolling,
            next_interval,
            saved,
            brief_text,
            context_summary,
        )
    };

    // 落盘重排后的 next_due_ms（保证重启不重置、不补跑）。
    persist_state(state, &scene_key, &rescheduled_state);

    if let Some(reason) = pre_skip {
        let label = reason.as_label();
        tracing::info!(
            "随机唤醒跳过：wake_id={wake_id} scene={scene_key} target={target} reason={label} rolling={rolling_count}/{MAX_WAKES_PER_HOUR} next_in={}s ctx=[{context_summary}]",
            next_interval_ms / 1000
        );
        state.god.push(
            "random_wake",
            format!("随机唤醒跳过 {target}（{label}，{rolling_count}/{MAX_WAKES_PER_HOUR}）"),
            serde_json::json!({
                "wakeId": wake_id,
                "sceneRunId": scene_key,
                "target": target,
                "skipped": true,
                "skipReason": label,
                "rollingCount": rolling_count,
                "rollingMax": MAX_WAKES_PER_HOUR,
                "contextSummary": context_summary,
            }),
        );
        return;
    }

    // ② 查 garden 绑定（无锁读控制面）。
    let Some(binding) = state.control.find_binding(target, GARDEN_PURPOSE) else {
        let label = SkipReason::NoBinding.as_label();
        tracing::info!(
            "随机唤醒跳过：wake_id={wake_id} scene={scene_key} target={target} reason={label} rolling={rolling_count}/{MAX_WAKES_PER_HOUR} next_in={}s ctx=[{context_summary}]",
            next_interval_ms / 1000
        );
        state.god.push(
            "random_wake",
            format!("随机唤醒跳过 {target}（{label}，{rolling_count}/{MAX_WAKES_PER_HOUR}）"),
            serde_json::json!({
                "wakeId": wake_id,
                "sceneRunId": scene_key,
                "target": target,
                "skipped": true,
                "skipReason": label,
                "rollingCount": rolling_count,
                "rollingMax": MAX_WAKES_PER_HOUR,
                "contextSummary": context_summary,
            }),
        );
        return;
    };

    // ③ 锁外探测宿主忙闲：严格空闲模式，只有 `BusyGate::Free` 才放行（禁 steer / 禁排队）。
    let gate = garden_busy_gate(
        &state.http,
        &state.control,
        target,
        &state.internal_token,
        &binding.session_id,
        &binding.host,
    )
    .await;
    if let Err(detail) = idle_gate_allows_delivery(&gate) {
        let label = SkipReason::BusyOrUnknown { detail }.as_label();
        tracing::info!(
            "随机唤醒跳过：wake_id={wake_id} scene={scene_key} target={target} reason={label} rolling={rolling_count}/{MAX_WAKES_PER_HOUR} next_in={}s ctx=[{context_summary}]",
            next_interval_ms / 1000
        );
        state.god.push(
            "random_wake",
            format!("随机唤醒跳过 {target}（{label}，{rolling_count}/{MAX_WAKES_PER_HOUR}）"),
            serde_json::json!({
                "wakeId": wake_id,
                "sceneRunId": scene_key,
                "target": target,
                "skipped": true,
                "skipReason": label,
                "rollingCount": rolling_count,
                "rollingMax": MAX_WAKES_PER_HOUR,
                "contextSummary": context_summary,
            }),
        );
        return;
    }

    // ④ 发送前再次持锁复核并立刻 count-on-send（即使随后投递报 partial/error 也计入 1h 上限）。
    let send_now_ms = crate::timeline::now_ms();
    let (count_after_send, sent_state) = {
        let mut scenes = state.scenes.lock().unwrap_or_else(|p| p.into_inner());
        let Some(rt) = scenes.get_mut(&scene_key) else {
            tracing::info!(
                "随机唤醒跳过：wake_id={wake_id} scene={scene_key} target={target} reason=scene_gone rolling={rolling_count}/{MAX_WAKES_PER_HOUR}"
            );
            return;
        };
        let sw_now = state.switches_now().random_wake;
        let present = rt.scene.present.get(target).copied().unwrap_or(false);
        let chatting = is_user_chatting(rt.recent_partner.as_ref(), send_now_ms);
        let calling = has_active_call(&rt.calling, send_now_ms);
        let rolling = rt.random_wake.rolling_count(send_now_ms);
        if let Some(reason) = should_skip(sw_now, present, chatting, calling, rolling) {
            let label = reason.as_label();
            tracing::info!(
                "随机唤醒跳过（发送前复核）：wake_id={wake_id} scene={scene_key} target={target} reason={label} rolling={rolling}/{MAX_WAKES_PER_HOUR} next_in={}s ctx=[{context_summary}]",
                next_interval_ms / 1000
            );
            return;
        }
        let n = rt.random_wake.record_sent(send_now_ms);
        (n, rt.random_wake.clone())
    };
    persist_state(state, &scene_key, &sent_state);

    // ⑤ 渲染真实简报并严格空闲单目标投递（锁外 await，绝不 steer / 绝不排队）。
    let time_hms = crate::brief::now_hms();
    let brief = crate::brief::render_woke(target, &brief_text, &time_hms);
    let msg_id = uuid_like();

    tracing::info!(
        "随机唤醒发出：wake_id={wake_id} scene={scene_key} target={target} rolling={count_after_send}/{MAX_WAKES_PER_HOUR} next_in={}s ctx=[{context_summary}]",
        next_interval_ms / 1000
    );

    let report = deliver_garden_brief_idle_only(
        &state.http,
        GardenWake {
            store: &state.control,
            internal_token: &state.internal_token,
            target_id: target,
            brief: &brief,
            event_id: &wake_id,
            msg_id: &msg_id,
            seq: None,
            push_timeout_ms: PUSH_TIMEOUT_MS,
            require_steer_when_busy: true,
        },
    )
    .await;

    match &report {
        WakeReport::Woke {
            via,
            delivery_confirmed,
            ..
        } => {
            tracing::info!(
                "随机唤醒投递结果：wake_id={wake_id} scene={scene_key} target={target} woke=true via={via} confirmed={delivery_confirmed} rolling={count_after_send}/{MAX_WAKES_PER_HOUR} ctx=[{context_summary}]"
            );
        }
        WakeReport::Silent { reason } => {
            tracing::info!(
                "随机唤醒投递结果：wake_id={wake_id} scene={scene_key} target={target} woke=false reason={reason} rolling={count_after_send}/{MAX_WAKES_PER_HOUR} ctx=[{context_summary}]"
            );
        }
    }

    let mut god_payload = report.to_json(target);
    if let Some(obj) = god_payload.as_object_mut() {
        obj.insert("wakeId".to_string(), serde_json::json!(wake_id));
        obj.insert("sceneRunId".to_string(), serde_json::json!(scene_key));
        obj.insert("rollingCount".to_string(), serde_json::json!(count_after_send));
        obj.insert("rollingMax".to_string(), serde_json::json!(MAX_WAKES_PER_HOUR));
        obj.insert("contextSummary".to_string(), serde_json::json!(context_summary));
    }
    state.god.push(
        "random_wake",
        match &report {
            WakeReport::Woke { via, .. } => {
                format!("随机唤醒 {target} 成功（wake_id={wake_id}，{via}，{count_after_send}/{MAX_WAKES_PER_HOUR}）")
            }
            WakeReport::Silent { reason } => {
                format!("随机唤醒 {target} 未送达（wake_id={wake_id}）：{reason}（已计入 {count_after_send}/{MAX_WAKES_PER_HOUR}）")
            }
        },
        god_payload,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::state::SceneRuntime;
    use crate::protocol::{CharacterState, Transform, Vec3};
    use crate::scene::SceneInstance;

    fn dummy_scene(id: &str) -> SceneInstance {
        SceneInstance::new(
            id,
            Transform {
                position: Vec3::new(0.0, 0.0, 0.0),
                yaw: 0.0,
            },
        )
    }

    #[test]
    fn interval_sampling_bounds_are_5_to_15_minutes() {
        assert_eq!(MIN_INTERVAL_MS, 300_000);
        assert_eq!(MAX_INTERVAL_MS, 900_000);
        assert_eq!(sample_interval_from(0), MIN_INTERVAL_MS);
        assert_eq!(
            sample_interval_from(MAX_INTERVAL_MS - MIN_INTERVAL_MS),
            MAX_INTERVAL_MS
        );
        for _ in 0..200 {
            let v = sample_interval_ms();
            assert!(
                (MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&v),
                "sampled interval out of bounds: {v}"
            );
        }
    }

    #[test]
    fn candidate_selection_covers_exact_three_agents() {
        assert_eq!(CANDIDATES, ["antigravity", "gemini", "fish"]);
        assert_eq!(pick_candidate_from(0), "antigravity");
        assert_eq!(pick_candidate_from(1), "gemini");
        assert_eq!(pick_candidate_from(2), "fish");
        for _ in 0..50 {
            let c = pick_candidate();
            assert!(CANDIDATES.contains(&c));
        }
    }

    #[test]
    fn rolling_cap_of_three_and_expiry_after_one_hour() {
        let t0 = 10_000_000u64;
        let mut st = RandomWakeState::with_due_ms(t0);

        assert_eq!(st.record_sent(t0), 1);
        assert_eq!(st.record_sent(t0 + 60_000), 2);
        assert_eq!(st.record_sent(t0 + 120_000), 3);

        assert_eq!(
            should_skip(true, true, false, false, st.rolling_count(t0 + 120_000)),
            Some(SkipReason::HourlyCap { count: 3, max: 3 })
        );

        let after_1h = t0 + ROLLING_WINDOW_MS;
        assert_eq!(st.rolling_count(after_1h), 2);
        assert_eq!(
            should_skip(true, true, false, false, st.rolling_count(after_1h)),
            None
        );

        assert_eq!(st.rolling_count(t0 + 120_000 + ROLLING_WINDOW_MS), 0);
    }

    #[test]
    fn skip_advances_schedule_without_redraw_or_accumulation() {
        let t0 = 5_000_000u64;
        let mut st = RandomWakeState::with_due_ms(t0);
        let far_later = t0 + 40 * 60 * 1000;
        assert!(st.is_due(far_later));
        assert_eq!(should_skip(false, true, false, false, 0), Some(SkipReason::SwitchOff));
        assert_eq!(should_skip(true, false, false, false, 0), Some(SkipReason::Absent));
        assert_eq!(should_skip(true, true, true, false, 0), Some(SkipReason::UserChatting));
        assert_eq!(should_skip(true, true, false, true, 0), Some(SkipReason::ActiveCall));

        let next_interval = st.reschedule(far_later);
        assert!((MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&next_interval));
        assert_eq!(st.next_due_ms, far_later + next_interval);
        assert!(!st.is_due(far_later));
        assert_eq!(st.rolling_count(far_later), 0);
    }

    #[test]
    fn reconnect_preserves_state_while_new_runtime_resets() {
        let now = crate::timeline::now_ms();
        let mut scenes = HashMap::new();
        let mut rt = SceneRuntime::new(dummy_scene("run-1"), 16, 1);
        rt.random_wake.reschedule_with_interval(now, 450_000);
        assert_eq!(rt.random_wake.record_sent(now), 1);
        assert_eq!(rt.random_wake.record_sent(now + 1_000), 2);
        let saved_due = rt.random_wake.next_due_ms;
        scenes.insert("run-1".to_string(), rt);

        let resumed = scenes.get("run-1").expect("existing runtime kept");
        assert_eq!(resumed.random_wake.next_due_ms, saved_due);
        assert_eq!(resumed.random_wake.recent_wakes_ms.len(), 2);

        let fresh = SceneRuntime::new(dummy_scene("run-2"), 16, 1);
        assert!(fresh.random_wake.recent_wakes_ms.is_empty());
        assert!(fresh.random_wake.next_due_ms >= now + MIN_INTERVAL_MS);
        assert!(fresh.random_wake.next_due_ms <= now + MAX_INTERVAL_MS + 5_000);
    }

    #[test]
    fn persist_and_restore_by_scene_run_id_survives_store_reopen() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = crate::store::Store::open(tmp.path()).unwrap();
        let mut st = RandomWakeState::with_due_ms(12_345_678);
        st.record_sent(12_000_000);
        st.record_sent(12_100_000);

        store.save_random_wake_state("run-alpha", &st).unwrap();
        drop(store);

        let reopened = crate::store::Store::open(tmp.path()).unwrap();
        let loaded = reopened
            .load_random_wake_state("run-alpha")
            .unwrap()
            .expect("saved state should be restored");
        assert_eq!(loaded, st);
        assert!(reopened.load_random_wake_state("run-new").unwrap().is_none());
    }

    #[test]
    fn brief_scene_context_includes_position_activity_and_nearby() {
        let snapshot = SceneSnapshot {
            scene_seq: 42,
            player: Transform {
                position: Vec3::new(3.0, 0.0, 0.0),
                yaw: 0.0,
            },
            characters: vec![
                CharacterState {
                    character_id: "gemini".to_string(),
                    present: true,
                    transform: Transform {
                        position: Vec3::new(0.0, 0.0, 0.0),
                        yaw: 0.0,
                    },
                    posture: Posture::Sitting,
                    seat_id: Some("bench-1".to_string()),
                    playing_reply_id: None,
                },
                CharacterState {
                    character_id: "fish".to_string(),
                    present: true,
                    transform: Transform {
                        position: Vec3::new(0.0, 0.0, 4.0),
                        yaw: 0.0,
                    },
                    posture: Posture::Standing,
                    seat_id: None,
                    playing_reply_id: None,
                },
            ],
        };
        let mut present = HashMap::new();
        present.insert("gemini".to_string(), true);
        present.insert("fish".to_string(), true);

        let (text, summary) = build_scene_context(&snapshot, "gemini", &present);
        assert!(text.contains("位置(0.0, 0.0)"));
        assert!(text.contains("坐着"));
        assert!(text.contains("座位:bench-1"));
        assert!(text.contains("玩家 3.0m"));
        assert!(text.contains("fish 4.0m"));
        assert!(summary.contains("pos=(0.0,0.0)"));
        assert!(summary.contains("posture=Sitting"));
    }

    #[test]
    fn strict_idle_gate_skips_steer_and_same_turn_hook() {
        use crate::wake_bridge::BusyGate;
        assert!(idle_gate_allows_delivery(&BusyGate::Free).is_ok());
        assert!(idle_gate_allows_delivery(&BusyGate::SteerCapable).is_err());
        assert!(idle_gate_allows_delivery(&BusyGate::SameTurnHook).is_err());
    }

    #[test]
    fn wake_id_is_correlatable_and_compact() {
        let id = make_wake_id("scene-run-1234567890", 1_700_000_000_000);
        assert_eq!(id, "rw-scene-ru-1700000000000");
    }

    #[test]
    fn count_on_send_records_before_delivery_outcome() {
        let t0 = 20_000_000u64;
        let mut st = RandomWakeState::with_due_ms(t0);
        let n = st.record_sent(t0);
        assert_eq!(n, 1);
        let _simulated_silent = WakeReport::Silent {
            reason: "partial/error".to_string(),
        };
        assert_eq!(st.rolling_count(t0 + 1_000), 1);
    }
}
