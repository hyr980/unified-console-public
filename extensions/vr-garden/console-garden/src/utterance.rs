//! 一段发言的完整投递：听觉路由 → 刹车 → 简报 → `purpose="garden"` 唤醒。
//!
//! # 为什么单独一个模块
//!
//! 这段逻辑有两个入口但必须**一字不差**：
//! 1. `POST /v1/scene/events`（Unity 真的上报了一段录音）；
//! 2. `POST /v1/debug/player-speech`（本机模拟，没有 Unity 时测全链路）。
//!
//! 如果在两个 handler 里各写一遍，最危险的一幕迟早发生：调试接口跑通了、
//! 真 Unity 那条路却不一致（少了一次刹车、或者忘了带 `codex_text`），
//! 而调试接口看起来「完全正常」。所以只有一份实现。
//!
//! # 顺序不能换
//!
//! ```text
//! 听觉路由（谁听得到） → 刹车（AI 该不该继续说） → 简报（每人一份）
//!   → 记上帝视角 → 发唤醒（锁外）
//! ```
//!
//! - **路由在刹车之前**：刹车要拦的是「AI→AI 二次路由」，
//!   得先知道有哪些 AI 在范围内。
//! - **唤醒在锁外**：投递是网络 IO，拿着 `scenes` 锁 await 会把整个服务堵死
//!   （原工程注释里的同一句话，这坑独立复现过）。
//! - **上帝视角在投递之前记**：投递一失败，这条记录的因果链就断了。

use std::sync::Arc;

use crate::brake::{append_hint, BrakeMode};
use crate::brief::{self, HeardBrief};
use crate::protocol::{CharacterSample, HostEventBody, Vec3, VoiceEmotion};
use crate::wake_bridge::{deliver_garden_brief, GardenWake, WakeReport};

use crate::http::state::AppState;

/// 一段待投递的发言。
#[derive(Debug, Clone)]
pub struct UtteranceInput {
    pub scene_run_id: String,
    /// 事件稳定 ID（进唤醒报文的 `eventId`，不进简报正文）。
    pub event_id: String,
    /// 说话人 ID。`"player"` 表示玩家，其余当角色 ID。
    pub speaker_id: String,
    /// 正文。玩家那条来自转写，AI 那条来自它自己提交的原文。
    pub text: String,
    pub emotion: Option<VoiceEmotion>,
    /// 发言发生那一刻的位置（不是转写完成时的位置）。
    pub origin: Vec3,
    /// 当时的听众采样。空则用现场快照现取。
    pub listeners: Option<Vec<CharacterSample>>,
    /// 同次附带的动作描述（2026-12-16：路 A 直转会话时一并打包进简报与历史。
    /// 玩家说话时恒为 None）。
    pub action: Option<String>,
    /// 同次附带的表情（2026-12-16）。
    pub expression: Option<String>,
}

impl UtteranceInput {
    /// 正文里的显示名。玩家用「玩家」，其他用角色 ID。
    pub fn speaker_label(&self) -> &str {
        if self.speaker_id == "player" {
            "玩家"
        } else {
            &self.speaker_id
        }
    }

    fn is_ai(&self) -> bool {
        self.speaker_id != "player"
    }
}

/// 一段发言投递完之后的样子。
#[derive(Debug, Default, Clone)]
pub struct DeliverySummary {
    /// 听到原话的角色。
    pub heard: Vec<String>,
    /// 只收到旁听提醒的角色。
    pub nudged: Vec<String>,
    /// 15 米外、什么都没收到的角色。
    pub unreached: Vec<String>,
    /// 被刹车拦下的角色（本来能听见，但不许继续 AI→AI）。
    pub brake_blocked: Vec<String>,
    /// 每个目标的投递结果。
    pub wakes: Vec<(String, WakeReport)>,
    /// 这次是否附了软提示。
    pub hint: bool,
    /// 刹车的判定原因（人话）。
    pub brake_reason: &'static str,
}

impl DeliverySummary {
    /// 真的推到了几个。
    pub fn woke_count(&self) -> usize {
        self.wakes.iter().filter(|(_, r)| r.is_woke()).count()
    }

    /// 没推成的目标与原因（上帝视角与调试回包都用它）。
    pub fn silent(&self) -> Vec<(String, String)> {
        self.wakes
            .iter()
            .filter_map(|(t, r)| match r {
                WakeReport::Silent { reason } => Some((t.clone(), reason.clone())),
                _ => None,
            })
            .collect()
    }
}

/// 把一段发言走完全链路。
///
/// **不返回 Err**：任何一环失败都要就地降级并如实记账。
/// 一段话没人听见不是「服务故障」，是「这一句没人听见」——
/// 让整条事件处理链跟着断掉只会把问题放大。
pub async fn deliver_utterance(st: &Arc<AppState>, input: UtteranceInput) -> DeliverySummary {
    // ── 段 1：持锁，路由 + 刹车 + 出简报 ──────────────────────────────
    let (jobs, summary_meta, history) = {
        let mut scenes = st.scenes.lock().expect("scenes 锁");
        let Some(rt) = scenes.get_mut(&input.scene_run_id) else {
            // 实例不在了（Unity 断开 / 进程刚重启）：记一条，别静默。
            st.god.push(
                "routed",
                format!("实例 {} 不在，这段发言无人投递", input.scene_run_id),
                serde_json::json!({ "eventId": input.event_id, "text": input.text }),
            );
            return DeliverySummary::default();
        };

        let listeners = input
            .listeners
            .clone()
            .unwrap_or_else(|| rt.scene.listeners());
        let player_pos = rt.scene.player_position();

        // ⚠️ 说话人自己要从听众里剔掉。
        //
        // 不剔的话 AI 一开口就会收到自己那句简报，然后「听见自己在说话」，
        // 很可能据此再回一句——两轮之内就自己跟自己聊起来了。
        // 玩家不在 `listeners()` 里（那个方法只列角色），所以这条只影响 AI 发言。
        let listeners: Vec<CharacterSample> = listeners
            .into_iter()
            .filter(|l| l.character_id != input.speaker_id)
            .collect();

        // ① 听觉路由。**原样复用 `routing::route_utterance`**，不重写规则。
        //
        // ⚠️⚠️ 2026-12-14 修复（猫猫二审 P0-1）：这里原来**无条件**按 5m/15m 衰减，
        //    根本没读 `hearingRouting` 开关。后果是那个开关是个**假开关**：
        //    能查、能切、能落盘、`/v1/status` 也回显，但听觉一点都不变。
        //    表现是「2D 沙盘里把 hearingRouting 设成 false，10 米外的人还是听不清」，
        //    而且没有任何报错 —— 只有把耳朵贴到那个 AI 身上才看得出。
        //
        //    现在按开关走：
        //      · `hearingRouting == false`（2D 沙盘默认）⇒ 全场在场角色都听到完整原话；
        //      · `hearingRouting == true`（VR 模式强制）⇒ 按 5m/15m 衰减。
        //
        // ⚠️ 开关在进路由**之前**读一次，不在循环里读：一次发言期间不该
        //    出现"前半句按距离、后半句全场可闻"这种事（中间被切开关的话）。
        let hearing_mode =
            crate::routing::HearingMode::from_switch(st.switches_now().hearing_routing);
        let routed = crate::routing::route_utterance_with(
            input.speaker_label(),
            &input.text,
            input.emotion.clone(),
            input.action.clone(),
            &input.origin,
            &listeners,
            None,
            hearing_mode,
        );

        // ② 刹车。玩家开口 → 清零；AI 开口 → 按档位累计。
        let (allow_ai_to_ai, hint, brake_reason) = if input.is_ai() {
            // 档位按**玩家离发言点**的距离算：玩家在 5 米内听得见，
            // AI 就不该抢话；他不在，AI 只能自己找话头收尾。
            let mode =
                BrakeMode::from_player_distance(player_pos.horizontal_distance(&input.origin));
            let d = rt.brake.on_ai_utterance(mode);
            (d.allow_ai_to_ai, d.hint, d.reason)
        } else {
            // 玩家一开口立刻清零（文档：把话茬交回玩家）。
            rt.brake.on_player_utterance();
            (true, false, "玩家发言，刹车计数清零")
        };

        let time_hms = brief::now_hms();
        let mut jobs: Vec<(String, String)> = Vec::new(); // (角色, 简报正文)
        let mut heard: Vec<String> = Vec::new();
        let mut nudged: Vec<String> = Vec::new();
        let mut unreached: Vec<String> = Vec::new();
        let mut blocked: Vec<String> = Vec::new();
        // 要落进「该角色当时感知到了什么」的那一份（`host_history`）。
        // 与 `jobs` 分开：`jobs` 是**要推出去的简报正文**，
        // `history` 是**供以后 `/v1/read` 查证的语义记录**。
        // 两者内容不同（简报带抬头和「你当前」，历史只需要那条事件本身），
        // 混成一个会在「历史里出现两遍抬头」这种地方露馅。
        let mut history: Vec<(String, String)> = Vec::new();

        // 对话窗口（中距离旁听提醒的「20 秒内累计 5 次玩家发言」）按实例维护。
        let now_ms = now_ms();
        let mut dialogues = st.dialogues.lock().expect("dialogues 锁");
        let tracker = dialogues.entry(input.scene_run_id.clone()).or_default();

        for r in routed {
            let to = r.character_id.clone();
            match r.body {
                HostEventBody::Heard {
                    speaker_name, text, ..
                } => {
                    heard.push(to.clone());
                    // AI→AI 被刹车拦下：**不进投递队列**，但要如实记账。
                    if input.is_ai() && !allow_ai_to_ai {
                        blocked.push(to.clone());
                        continue;
                    }
                    let self_pos = rt.scene.character(&to).map(|c| c.transform.position);
                    let self_posture = rt.scene.character(&to).map(|c| c.posture);
                    let nearby =
                        brief::nearby_speakers(&listeners, &input.origin, &to, &speaker_name, true);
                    let body = brief::render_heard(
                        &HeardBrief {
                            to_character_id: to.clone(),
                            speaker_name: speaker_name.clone(),
                            text: text.clone(),
                            origin: input.origin,
                            self_position: self_pos,
                            self_posture,
                            emotion: input.emotion.as_ref().map(|e| e.label.clone()),
                            nearby_speakers: nearby,
                            action: input.action.clone(),
                            expression: input.expression.clone(),
                        },
                        &time_hms,
                    );
                    // 历史记「它听见了什么」，不记排版。同一份正文两用会让
                    // `/v1/read` 吐回一堆「你当前：(3.1, -2.1)」那种只对当时的
                    // 它有意义的话——历史读者是**后来的它**，位置早变了。
                    if let Ok(ev) = serde_json::to_string(&HostEventBody::Heard {
                        speaker_name: speaker_name.clone(),
                        text,
                        emotion: input.emotion.clone(),
                        action: input.action.clone(),
                        addressed: false,
                    }) {
                        history.push((to.clone(), ev));
                    }
                    jobs.push((to, append_hint(&body, hint)));
                }
                HostEventBody::NearMissNudge { text: nudge } => {
                    unreached.retain(|c| c != &to);
                    // 5–15 米：只发提醒，且要过「20 秒内累计 5 次玩家发言」这道闸。
                    let fired = if input.is_ai() {
                        // AI 之间的旁听提醒不参与玩家计数，只续时间。
                        tracker
                            .window_mut(&to, now_ms)
                            .record_character_reply(now_ms);
                        // AI→AI 也要过刹车。
                        allow_ai_to_ai
                    } else {
                        tracker
                            .window_mut(&to, now_ms)
                            .record_player_utterance(now_ms)
                    };
                    if input.is_ai() && !allow_ai_to_ai {
                        blocked.push(to.clone());
                        continue;
                    }
                    if !fired {
                        // 提醒还没到阈值：不算「收到」，但也不是「15 米外」。
                        continue;
                    }
                    nudged.push(to.clone());
                    if let Ok(ev) = serde_json::to_string(&HostEventBody::NearMissNudge {
                        text: nudge.clone(),
                    }) {
                        history.push((to.clone(), ev));
                    }
                    let body = brief::render_nudge(&to, &nudge, &time_hms);
                    jobs.push((to, append_hint(&body, hint)));
                }
                HostEventBody::FarSpeaking { .. } => {
                    // 15 米外：确认收不到（`perceive` 返回 Nothing 时压根不会进这里，
                    // 这条分支留给别的调用方显式表达「在说但听不清」）。
                    unreached.push(to);
                }
                _ => {}
            }
        }

        // 现场里有、但一个事件都没产生的角色 = 15 米外。
        let mentioned: std::collections::HashSet<&String> = heard
            .iter()
            .chain(nudged.iter())
            .chain(blocked.iter())
            .collect();
        for l in &listeners {
            if !mentioned.contains(&l.character_id) && !unreached.contains(&l.character_id) {
                unreached.push(l.character_id.clone());
            }
        }
        // 清掉已经过期的窗口，防止无限增长。
        tracker.sweep(now_ms);
        // 锁（scenes / dialogues）在本块结束时自动释放；下面投递必须在锁外。

        let summary = DeliverySummary {
            heard,
            nudged,
            unreached,
            brake_blocked: blocked,
            wakes: Vec::new(),
            hint,
            brake_reason,
        };
        (jobs, summary, history)
    };

    // ── 段 1.5：把「它听见了什么」落进逐角色历史 ──────────────────────
    //
    // ⚠️ 这一步不能省。改造前历史是在事件事务里预写的（`EventInput.history`），
    //    那套跟着 `host_streams` 一起拆了之后，`/v1/read` 的 `History` 查询
    //    就没了生产者——`garden_read(history)` 会永远返回空数组，
    //    而且**不报错**。这是我自己拆出来的洞，`tests/fake_clients.rs` 里
    //    那几条历史用例当场抓住它。
    //
    //    为什么会漏：拆的时候只盯着「谁在消费」，没想到 `push_history`
    //    是个**写**入口，它的调用方也被我一起删了。
    {
        let store = st.store.lock().expect("store 锁");
        // 每个角色本次写到哪，用来在末尾推回执游标（理由见下面的注释）。
        let mut touched: Vec<(String, u64)> = Vec::new();
        for (who, body_json) in &history {
            // seq 按 (场景, 角色) 各自递增。取 MAX+1 而不是内存计数：
            // 进程重启后内存清零，用内存计数会撞上已有的 seq，
            // 被 `ON CONFLICT DO NOTHING` 静默丢弃（原工程踩过同一个坑）。
            let seq = store
                .max_history_seq(&input.scene_run_id, who)
                .ok()
                .flatten()
                .map(|m| m + 1)
                .unwrap_or(1);
            if let Err(e) = store.push_history(
                &input.scene_run_id,
                who,
                seq,
                &format!("{}:{}", input.event_id, who),
                body_json,
            ) {
                tracing::error!("角色 {who} 的历史落库失败：{e}");
                continue;
            }
            touched.push((who.clone(), seq));
        }

        // ⚠️ 必须把回执游标推到刚写的那些 seq 上，否则 `host_history` **永不清理**。
        //
        //    `Store::prune` 的 SQL 只删「`seq <= host_cursor.acked_seq` 且超出保留量」
        //    的行。改造前游标由已删的 `POST /v1/hosts/ack` 推进；那条端点一拆，
        //    `set_host_acked_seq` 就没有生产调用方了，于是游标永远停在 0，
        //    一场几小时的会话能把库撑到几百 MB（原工程注释里警告过的同一件事）。
        //
        //    语义上为什么推进是对的：原来的「未回执 = 还没送到宿主手里」这个前提
        //    在推送模式下已经不成立——花园**推一次就算尽力了**，没有重试队列。
        //    真实的送达结果记在上帝视角（`/v1/debug/events` 的 `wake` 事件），
        //    不靠这张表表达。继续把未回执当「待投递」是假语义。
        for (who, seq) in &touched {
            if let Err(e) = store.set_host_acked_seq(&input.scene_run_id, who, *seq) {
                tracing::warn!("角色 {who} 回执游标推进失败（历史清理会被拖住）：{e}");
            }
        }
    }

    // ── 段 2：先记上帝视角（投递之前，因果链才完整） ──────────────────
    st.god.push(
        "routed",
        format!(
            "{} 说：「{}」→ 原话 {} 人 / 旁听 {} 人 / 拦下 {} 人 / 15 米外 {} 人",
            if input.speaker_id == "player" {
                "玩家".to_string()
            } else {
                input.speaker_id.clone()
            },
            truncate(&input.text, 60),
            summary_meta.heard.len(),
            summary_meta.nudged.len(),
            summary_meta.brake_blocked.len(),
            summary_meta.unreached.len(),
        ),
        serde_json::json!({
            "eventId": input.event_id,
            "speakerId": input.speaker_id,
            "origin": { "x": input.origin.x, "y": input.origin.y, "z": input.origin.z },
            "text": input.text,
            "heard": summary_meta.heard,
            "nudged": summary_meta.nudged,
            "brakeBlocked": summary_meta.brake_blocked,
            "unreached": summary_meta.unreached,
            "hint": summary_meta.hint,
            "brakeReason": summary_meta.brake_reason,
        }),
    );

    // AI 被刹车拦下时单独记一条：这是「AI 没继续接话」最容易被误判成
    // 「唤醒坏了」的地方，日志里必须有它的名字。
    if !summary_meta.brake_blocked.is_empty() {
        st.god.push(
            "brake",
            format!(
                "刹车拦下 {} 个 AI 的二次路由：{}",
                summary_meta.brake_blocked.len(),
                summary_meta.brake_reason
            ),
            serde_json::json!({
                "blocked": summary_meta.brake_blocked,
                "reason": summary_meta.brake_reason,
                "hint": summary_meta.hint,
            }),
        );
    }

    // ── 段 3：锁外投递 ────────────────────────────────────────────────
    let mut summary = summary_meta;
    for (idx, (target, body)) in jobs.into_iter().enumerate() {
        let report = deliver_garden_brief(
            &st.http,
            GardenWake {
                store: &st.control,
                internal_token: &st.internal_token,
                target_id: &target,
                brief: &body,
                // 每条唤醒一个稳定 ID：`<事件>#<目标>`，对账时能一眼对上
                // 「这条事件里谁被叫醒了」。
                event_id: &format!("{}#{}", input.event_id, target),
                msg_id: &format!("{}-{idx}", input.event_id),
                seq: Some(idx as u64 + 1),
                push_timeout_ms: 8_000,
            },
        )
        .await;

        st.god.push(
            "wake",
            match &report {
                WakeReport::Woke { via, session_id } => format!(
                    "唤醒 {target} 成功（{via}，会话 {}）",
                    session_id.as_deref().unwrap_or("?")
                ),
                WakeReport::Silent { reason } => format!("唤醒 {target} 未送达：{reason}"),
            },
            {
                let mut v = report.to_json(&target);
                // 把简报正文也留一份：事后要能回答「它当时到底看到了什么」。
                v["brief"] = serde_json::json!(truncate(&body, 400));
                v
            },
        );

        summary.wakes.push((target, report));
    }

    summary
}

/// 毫秒时间戳。
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    format!("{}…", s.chars().take(max_chars).collect::<String>())
}

#[cfg(test)]
mod tests {
    //! 这里只测不依赖网络的纯逻辑（截断、显示名、摘要计数）。
    //! 全链路（含真发唤醒到假插件）在 `tests/` 集成测试里，
    //! 因为那需要真监听一个端口。

    use super::*;

    #[test]
    fn speaker_label_maps_player_to_chinese() {
        let mut u = UtteranceInput {
            scene_run_id: "g".into(),
            event_id: "e".into(),
            speaker_id: "player".into(),
            text: "hi".into(),
            emotion: None,
            origin: Vec3::new(0.0, 0.0, 0.0),
            listeners: None,
            action: None,
            expression: None,
        };
        assert_eq!(u.speaker_label(), "玩家");
        assert!(!u.is_ai());
        u.speaker_id = "fish".into();
        assert_eq!(u.speaker_label(), "fish");
        assert!(u.is_ai(), "非 player 一律当 AI");
    }

    #[test]
    fn truncate_respects_char_boundaries() {
        assert_eq!(truncate("短", 10), "短");
        let long = "花".repeat(20);
        let got = truncate(&long, 5);
        assert_eq!(got.chars().count(), 6, "5 个字 + 一个省略号");
        assert!(got.ends_with('…'));
    }

    #[test]
    fn summary_counts_only_real_wakes() {
        let s = DeliverySummary {
            wakes: vec![
                (
                    "fish".into(),
                    WakeReport::Woke {
                        via: "plugin-http",
                        session_id: Some("s".into()),
                    },
                ),
                (
                    "codex".into(),
                    WakeReport::Silent {
                        reason: "没门牌号".into(),
                    },
                ),
            ],
            ..Default::default()
        };
        assert_eq!(s.woke_count(), 1);
        assert_eq!(s.silent().len(), 1);
        assert_eq!(s.silent()[0].0, "codex");
    }
}
