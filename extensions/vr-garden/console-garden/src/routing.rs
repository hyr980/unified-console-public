//! 听觉路由：谁能听清什么，以及中距离提醒的计数。
//!
//! 规则（架构稿 §收音、听觉路由）：
//! 1. 普通发言 **5 米内**投原话、情绪和相关动作。
//! 2. 超过 5 米至 **15 米**只参与旁听提醒，不给原话。
//! 3. 超过 15 米的普通发言不推送。
//! 4. 中距离计数按同一段对话、每位旁听角色维护。
//!    每段成功提交的玩家录音只计一次；上一段结束后 **20 秒内**由玩家或当前对话角色
//!    接上则保持连续，角色回复只续时间；静默满 20 秒清零；
//!    达到 **5 次玩家发言**时发一次短提醒。
//! 5. 每个宿主收到自己的可感知正文；以后查历史返回该角色当时能感知到的版本。
//!    角色走近后，从接下来的发言开始接收近距离内容。
//!
//! 归属：本文件只管「谁能听到什么」和提醒计数。会话投递（怎么送到宿主）在 http/store 层。

use std::collections::HashMap;

use crate::protocol::{
    CharacterSample, HostEventBody, VoiceEmotion, HEARING_FAR_M, HEARING_NEAR_M,
};

/// 听觉是否按距离衰减。
///
/// # 为什么需要这个开关（阶段 B，2026-12-14）
///
/// `hearingRouting` 这个开关原本**是个假开关**：`settings.rs` 里存了、`/v1/status`
/// 回显了、`POST /v1/config/switches` 也能改，但**听觉路由从来没读过它**。
/// 于是 2D 沙盘下把它设成 `false` 没有任何效果——5 米外照样听不清、15 米外照样静音。
///
/// 这类"开关接线漏了"最难发现：开关本身工作正常（能查能切能落盘），
/// 只有把耳朵贴到 10 米外那个 AI 身上才看得出根本没变。
///
/// # 两种模式
///
/// - [`HearingMode::DistanceRouted`]：按 5m / 15m 衰减。VR 模式下**强制**是这个
///   （3D 声音定位不按距离衰减就没意义了）。
/// - [`HearingMode::Omnidirectional`]：全场在场角色都听见原话。2D 沙盘默认行为。
///
/// ⚠️ 中距离旁听提醒（`NearMissNudge`）**只在 DistanceRouted 下产生**。
///    Omnidirectional 下所有人都听到原话了，再给一个"听不清"的提醒是自相矛盾。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HearingMode {
    /// 按 5m/15m 衰减。
    DistanceRouted,
    /// 全场可闻（无衰减）。
    Omnidirectional,
}

impl HearingMode {
    /// 从开关值推。**只有一处映射**，别在调用点各写一遍。
    pub fn from_switch(hearing_routing: bool) -> Self {
        if hearing_routing {
            Self::DistanceRouted
        } else {
            Self::Omnidirectional
        }
    }
}

/// 一个角色对某段发言的感知结果。
#[derive(Debug, Clone, PartialEq)]
pub enum Perception {
    /// 5 米内：听到原话。
    Heard,
    /// 5-15 米：只收旁听提醒。
    NearMiss,
    /// 15 米外：什么也收不到。
    Nothing,
}

/// 判断某角色（在 `listener_pos`）对一段发生在 `origin` 的发言能感知到什么。
///
/// 判据是水平距离，忽略高度差。
pub fn perceive(
    listener_pos: &crate::protocol::Vec3,
    origin: &crate::protocol::Vec3,
) -> Perception {
    let d = listener_pos.horizontal_distance(origin);
    if d <= HEARING_NEAR_M {
        Perception::Heard
    } else if d <= HEARING_FAR_M {
        Perception::NearMiss
    } else {
        Perception::Nothing
    }
}

/// 一段对话的连续状态。按「对话键」维护。
///
/// 对话键的取法：玩家起头的新对话用玩家 ID；角色接话沿用当前对话键，
/// 这样「角色回复只续时间」而不是另起一段。
#[derive(Debug, Clone)]
pub struct DialogueWindow {
    /// 最近一次接话的时刻（毫秒时间戳）。
    last_touch_ms: u64,
    /// 本轮已经算过的玩家发言数。
    player_utterances: u32,
    /// 本轮是否已经发过提醒。发过就不再发，直到清零。
    nudge_sent: bool,
}

impl DialogueWindow {
    pub fn new(now_ms: u64) -> Self {
        Self {
            last_touch_ms: now_ms,
            player_utterances: 0,
            nudge_sent: false,
        }
    }

    /// 是否已因静默超时失效。
    pub fn is_expired(&self, now_ms: u64, reset_secs: u64) -> bool {
        now_ms.saturating_sub(self.last_touch_ms) >= reset_secs * 1000
    }

    /// 记一次玩家发言。返回是否应该发提醒。
    ///
    /// 第 5 次（`NEAR_MISS_NUDGE_AT`）触发一次；已发过不重复发。
    pub fn record_player_utterance(&mut self, now_ms: u64) -> bool {
        self.last_touch_ms = now_ms;
        self.player_utterances += 1;
        if !self.nudge_sent && self.player_utterances >= crate::protocol::NEAR_MISS_NUDGE_AT {
            self.nudge_sent = true;
            true
        } else {
            false
        }
    }

    /// 记一次角色回复。只续时间，不增加玩家计数。
    pub fn record_character_reply(&mut self, now_ms: u64) {
        self.last_touch_ms = now_ms;
    }

    /// 已计到第几次玩家发言。
    pub fn count(&self) -> u32 {
        self.player_utterances
    }
}

/// 按对话键维护的窗口集合。静默超时后自动清零。
#[derive(Debug, Default)]
pub struct DialogueTracker {
    windows: HashMap<String, DialogueWindow>,
}

impl DialogueTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// 取或新建一个窗口；已超时的先清零。
    pub fn window_mut(&mut self, key: &str, now_ms: u64) -> &mut DialogueWindow {
        let reset = crate::protocol::DIALOGUE_RESET_SECS;
        let w = self
            .windows
            .entry(key.to_string())
            .or_insert_with(|| DialogueWindow::new(now_ms));
        if w.is_expired(now_ms, reset) {
            *w = DialogueWindow::new(now_ms);
        }
        w
    }

    /// 清掉所有已超时的窗口，防止无限增长。
    pub fn sweep(&mut self, now_ms: u64) -> usize {
        let reset = crate::protocol::DIALOGUE_RESET_SECS;
        let before = self.windows.len();
        self.windows.retain(|_, w| !w.is_expired(now_ms, reset));
        before - self.windows.len()
    }

    /// 当前活跃窗口数。
    pub fn active(&self) -> usize {
        self.windows.len()
    }
}

/// 一段发言的路由结果：给每个能感知到的角色一份正文。
#[derive(Debug, Clone)]
pub struct RoutedEvent {
    pub character_id: String,
    pub body: HostEventBody,
}

/// 按现场采样把一段发言路由给各角色。
///
/// `addressed` 指明被点名的角色（点名只影响正文标记，不改变距离规则）。
/// 返回顺序与 `listeners` 一致，便于测试比对。
pub fn route_utterance(
    speaker_name: &str,
    text: &str,
    emotion: Option<VoiceEmotion>,
    action: Option<String>,
    origin: &crate::protocol::Vec3,
    listeners: &[CharacterSample],
    addressed: Option<&str>,
) -> Vec<RoutedEvent> {
    route_utterance_with(
        speaker_name,
        text,
        emotion,
        action,
        origin,
        listeners,
        addressed,
        HearingMode::DistanceRouted,
    )
}

/// 同 [`route_utterance`]，但显式指定听觉模式。
///
/// # 为什么保留旧签名而不是把模式做成必填参数
///
/// 旧的那几十条测试和调用点验的都是「按距离衰减」这一支。把它们全改成传参，
/// 改动面会盖过实际修复面，评审时看不出到底动了什么。
/// 这里让旧签名**固定**走 `DistanceRouted`，新增一条带模式的入口 ——
/// 语义上是「旧行为不变，新行为单开一条路」。
///
/// ⚠️ 生产路径**必须**调这个带模式的那个。漏了就是回到"假开关"。
pub fn route_utterance_with(
    speaker_name: &str,
    text: &str,
    emotion: Option<VoiceEmotion>,
    action: Option<String>,
    origin: &crate::protocol::Vec3,
    listeners: &[CharacterSample],
    addressed: Option<&str>,
    mode: HearingMode,
) -> Vec<RoutedEvent> {
    let mut out = Vec::new();
    for l in listeners {
        // 全场可闻：不判距离，直接给原话。
        //
        // ⚠️ 这里**不走** `perceive` 再转过 —— 那样 Omnidirectional 得靠
        //    "把距离当 0" 之类的小动作实现，读代码的人会以为距离真的算了。
        if mode == HearingMode::Omnidirectional {
            out.push(RoutedEvent {
                character_id: l.character_id.clone(),
                body: HostEventBody::Heard {
                    speaker_name: speaker_name.to_string(),
                    text: text.to_string(),
                    emotion: emotion.clone(),
                    action: action.clone(),
                    addressed: addressed == Some(l.character_id.as_str()),
                },
            });
            continue;
        }
        match perceive(&l.position, origin) {
            Perception::Heard => out.push(RoutedEvent {
                character_id: l.character_id.clone(),
                body: HostEventBody::Heard {
                    speaker_name: speaker_name.to_string(),
                    text: text.to_string(),
                    emotion: emotion.clone(),
                    action: action.clone(),
                    addressed: addressed == Some(l.character_id.as_str()),
                },
            }),
            Perception::NearMiss => out.push(RoutedEvent {
                character_id: l.character_id.clone(),
                body: HostEventBody::NearMissNudge {
                    text: nudge_text(speaker_name, addressed),
                },
            }),
            Perception::Nothing => {}
        }
    }
    out
}

/// 中距离提醒正文。对象不明时只说「玩家正在说话」。
pub fn nudge_text(speaker_name: &str, addressed: Option<&str>) -> String {
    match addressed {
        Some(who) => format!("{speaker_name}那边在说话，好像是在叫你（{who}）。想加入就先走近点。"),
        None => format!("{speaker_name}那边在说话，听不清具体内容。想加入就先走近点。"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Vec3;

    fn sample(id: &str, x: f64) -> CharacterSample {
        CharacterSample {
            character_id: id.into(),
            position: Vec3::new(x, 0.0, 0.0),
            posture: None,
        }
    }

    #[test]
    fn distance_boundaries_follow_documented_thresholds() {
        let o = Vec3::new(0.0, 0.0, 0.0);
        assert_eq!(
            perceive(&Vec3::new(5.0, 0.0, 0.0), &o),
            Perception::Heard,
            "正好 5 米应能听清"
        );
        assert_eq!(
            perceive(&Vec3::new(5.01, 0.0, 0.0), &o),
            Perception::NearMiss
        );
        assert_eq!(
            perceive(&Vec3::new(15.0, 0.0, 0.0), &o),
            Perception::NearMiss,
            "正好 15 米仍是旁听"
        );
        assert_eq!(
            perceive(&Vec3::new(15.01, 0.0, 0.0), &o),
            Perception::Nothing
        );
    }

    #[test]
    fn height_does_not_affect_hearing() {
        let o = Vec3::new(0.0, 0.0, 0.0);
        assert_eq!(perceive(&Vec3::new(3.0, 10.0, 0.0), &o), Perception::Heard);
    }

    #[test]
    fn routing_splits_by_band() {
        let origin = Vec3::new(0.0, 0.0, 0.0);
        let listeners = vec![
            sample("near", 2.0),
            sample("mid", 10.0),
            sample("far", 30.0),
        ];
        let routed = route_utterance("玩家", "你们好啊", None, None, &origin, &listeners, None);
        assert_eq!(routed.len(), 2, "15 米外不该收到");
        assert_eq!(routed[0].character_id, "near");
        assert!(matches!(routed[0].body, HostEventBody::Heard { .. }));
        assert_eq!(routed[1].character_id, "mid");
        assert!(matches!(
            routed[1].body,
            HostEventBody::NearMissNudge { .. }
        ));
    }

    #[test]
    fn addressed_flag_only_marks_the_named_character() {
        let origin = Vec3::new(0.0, 0.0, 0.0);
        let listeners = vec![sample("a", 1.0), sample("b", 2.0)];
        let routed = route_utterance("玩家", "喂", None, None, &origin, &listeners, Some("b"));
        match (&routed[0].body, &routed[1].body) {
            (
                HostEventBody::Heard { addressed: a, .. },
                HostEventBody::Heard { addressed: b, .. },
            ) => {
                assert!(!a);
                assert!(b);
            }
            other => panic!("两个都该 Heard，实际 {other:?}"),
        }
    }

    #[test]
    fn nudge_fires_once_at_fifth_player_utterance() {
        let mut w = DialogueWindow::new(0);
        let fired: Vec<bool> = (1..=7)
            .map(|i| w.record_player_utterance(i * 1000))
            .collect();
        assert_eq!(fired, vec![false, false, false, false, true, false, false]);
        assert_eq!(w.count(), 7, "计数持续累计，提醒只发一次");
    }

    #[test]
    fn character_reply_extends_window_without_counting() {
        let mut w = DialogueWindow::new(0);
        w.record_player_utterance(0);
        let before = w.count();
        w.record_character_reply(5_000);
        assert_eq!(w.count(), before, "角色回复不增加玩家计数");
        assert!(!w.is_expired(10_000, crate::protocol::DIALOGUE_RESET_SECS));
    }

    #[test]
    fn silence_beyond_20s_resets_count_and_nudge() {
        let mut t = DialogueTracker::new();
        for i in 0..5 {
            t.window_mut("p", i * 1000)
                .record_player_utterance(i * 1000);
        }
        assert_eq!(t.window_mut("p", 5_000).count(), 5);
        // 静默 21 秒后再来
        let now = 5_000 + 21_000;
        let w = t.window_mut("p", now);
        assert_eq!(w.count(), 0, "超时应清零");
        // 清零后提醒也能再次触发
        let mut fired = false;
        for i in 0..5 {
            fired |= w.record_player_utterance(now + i * 500);
        }
        assert!(fired, "清零后第 5 次应能再提醒");
    }

    #[test]
    fn sweep_drops_only_expired_windows() {
        let mut t = DialogueTracker::new();
        t.window_mut("old", 0).record_player_utterance(0);
        t.window_mut("new", 30_000).record_player_utterance(30_000);
        assert_eq!(t.active(), 2);
        assert_eq!(t.sweep(31_000), 1, "只清 old");
        assert_eq!(t.active(), 1);
    }
}
