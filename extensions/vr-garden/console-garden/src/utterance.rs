//! 一段发言的完整投递：听觉路由 → 刹车 → 简报 → `purpose="garden"` 唤醒。
//!
//! # 2026-12-17 联调优化（见 `ops::LinkOpt`，每项独立开关可回退）
//!
//! - **只有玩家真实语音才触发听觉唤醒**：玩家开口 → 刹车清零 → 本地地址解析（点名/群呼/未点名）
//!   → 只唤醒被选中且 5 米内可听清的角色；其他可听者只记旁听历史（`history_only`）。
//! - **AI 普通发言**：只按可听范围写旁听历史 + 上帝视角，**不唤醒、不占刹车计数**。
//! - **AI 定向 @**（`direct_to` 来自 `speech.to` 或主动注视目标）：一次只直转给该目标一次，
//!   计入 3/8/10 句共享刹车（玩家 5 米内第 3 句停，纯 AI 第 8 句附软提示、第 10 句熔断）。
//! - **5–15 米旁听提醒默认静默**：只计数/记历史，不推送会话；`silent_mid_nudge=false` 回退旧行为。
//! - **投递前原子去重**：键 = `场景#原始发言ID#目标角色`；投递失败释放占位允许重试。
//! - **简报「5米内正在说话」**：只列说话人 + 真实在播音的角色，按听者位置算（`brief::nearby_speakers_for_listener`）。
//! - **耗时时间线**：`route` / `wake_attempt` / `wake_result` 记入 `ops.timeline`，缺项不补假值。

use std::sync::Arc;

use crate::brake::{append_hint, BrakeMode};
use crate::brief::{self, HeardBrief};
use crate::protocol::{CharacterSample, HostEventBody, Vec3, VoiceEmotion};
use crate::wake_bridge::{deliver_garden_brief, GardenWake, WakeReport};

use crate::http::state::AppState;
use crate::timeline::now_ms;

/// v12 模块 B：读取 garden 数据目录下的可选 `aliases.json`（`{ "agentId": ["别名1","别名2"] }`）。
/// 文件缺失/损坏返回空表（不阻塞、不 panic；别名只是增强项）。
///
/// 2026-12-21 审查 M3：按 (mtime, len) 缓存，文件没变就不再每次异步投递都读盘解析。
fn load_alias_config(data_dir: &std::path::Path) -> std::collections::BTreeMap<String, Vec<String>> {
    use std::sync::{Mutex, OnceLock};
    use std::time::SystemTime;

    type AliasMap = std::collections::BTreeMap<String, Vec<String>>;
    static CACHE: OnceLock<Mutex<Option<(std::path::PathBuf, Option<(SystemTime, u64)>, AliasMap)>>> = OnceLock::new();

    let p = data_dir.join("aliases.json");
    let sig = std::fs::metadata(&p).ok().and_then(|m| {
        let mt = m.modified().ok()?;
        Some((mt, m.len()))
    });
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some((cached_path, cached_sig, cached_map)) = guard.as_ref() {
            if cached_path == &p && *cached_sig == sig {
                return cached_map.clone();
            }
        }
    }

    let parsed: AliasMap = if sig.is_none() {
        Default::default()
    } else {
        match std::fs::read_to_string(&p) {
            Err(_) => Default::default(),
            Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
                Err(_) => {
                    tracing::warn!("aliases.json 解析失败，忽略别名配置：{}", p.display());
                    Default::default()
                }
                Ok(v) => {
                    let mut out = AliasMap::new();
                    if let Some(obj) = v.as_object() {
                        for (k, val) in obj {
                            let list: Vec<String> = match val {
                                serde_json::Value::Array(arr) => arr.iter().filter_map(|x| x.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
                                serde_json::Value::String(s) => vec![s.trim().to_string()].into_iter().filter(|s| !s.is_empty()).collect(),
                                _ => Vec::new(),
                            };
                            if !list.is_empty() {
                                out.insert(k.trim().to_string(), list);
                            }
                        }
                    }
                    out
                }
            },
        }
    };
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((p, sig, parsed.clone()));
    }
    parsed
}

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
    /// 同次附带的动作描述（2026-12-16：路 A 直转会话时一并打包进简报与历史。玩家说话时恒为 None）。
    pub action: Option<String>,
    /// 同次附带的表情（2026-12-16）。
    pub expression: Option<String>,
    /// 原始录音/发言去重 ID（2026-12-17）。同一段录音重试沿用同键；None 时退回 `event_id`。
    pub origin_event_id: Option<String>,
    /// AI 定向 @ 的单目标（兼容旧单人 `speech.to` 字符串）。玩家恒为 None。
    pub direct_to: Option<String>,
    /// AI 定向 @ 的多目标（新 `speech.to` 数组，合并去重后生效）。
    pub direct_targets: Vec<String>,
    /// 玩家稳定注视的可见角色（头显/相机 5 米内命中）。None=没有。
    pub gaze: Option<String>,
    /// 近期对话对象（未点名时沿用；由调用方判是否过期）。
    pub recent: Option<String>,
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

    /// 去重用的原始发言 ID。
    fn origin_id(&self) -> &str {
        self.origin_event_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&self.event_id)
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
    /// 实际被选中唤醒的角色（听觉范围内，含 @/群呼/单人）。
    pub targets: Vec<String>,
    /// 仅写入旁听历史、未唤醒的可听者（优化后普通旁听不再唤醒）。
    pub history_only: Vec<String>,
    /// 因去重被跳过（同一原始发言已投递过该目标）的角色。
    pub deduped: Vec<String>,
    /// 每个目标的投递结果。
    pub wakes: Vec<(String, WakeReport)>,
    /// 这次是否附了软提示。
    pub hint: bool,
    /// 刹车的判定原因（人话）。
    pub brake_reason: String,
    /// 路由原因（人话）：点名/群呼/未点名/旁听/AI定向。
    pub route_reason: String,
    /// 是否要全员执行（群呼时）。
    pub all_execute: bool,
    /// 语音情绪（来自 emotion2vec+ Base ONNX；缺失为 None，绝不阻断投递）。
    pub emotion: Option<VoiceEmotion>,
    /// 本次发言是否实际调用了 MiniRBT v12 受话人模型。
    pub model_invoked: bool,
    /// 受话人模型返回的原始目标 ID 列表（未调用时为 None）。
    pub model_targets: Option<Vec<String>>,
    /// 受话人模型返回的 allExecute 标记（未调用时为 None）。
    pub model_all_execute: Option<bool>,
    /// 受话人模型返回的原始原因（未调用时为 None）。
    pub model_reason: Option<String>,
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
pub async fn deliver_utterance(st: &Arc<AppState>, input: UtteranceInput) -> DeliverySummary {
    let opt = st.link_opt();

    // 2026-12-18：玩家语音在锁外读取 UC 成员卡正式名，完成受话人判定与安全回退（避免持 scenes 锁跨 .await）。
    // Agent 间 @ ID（input.is_ai()）绝不进受话人模型。
    struct ModelTrace {
        invoked: bool,
        targets: Option<Vec<String>>,
        all_execute: Option<bool>,
        reason: Option<String>,
    }
    let mut model_trace = ModelTrace {
        invoked: false,
        targets: None,
        all_execute: None,
        reason: None,
    };

    let precomputed_decision: Option<crate::address::Decision> =
        if !input.is_ai() && opt.player_only_wake && opt.addressed_routing {
            let debug_override = st
                .debug_agents
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            let agents_map = if debug_override.is_none() {
                Some(st.control.load_agents())
            } else {
                None
            };
            let (present_ids, audible_ids, idle_order, recent_for_decision) = {
                let scenes = st.scenes.lock().expect("scenes 锁");
                if let Some(rt) = scenes.get(&input.scene_run_id) {
                    let listeners = input
                        .listeners
                        .clone()
                        .unwrap_or_else(|| rt.scene.listeners())
                        .into_iter()
                        .filter(|l| l.character_id != input.speaker_id)
                        .collect::<Vec<_>>();
                    let hearing_mode = crate::routing::HearingMode::from_switch(
                        st.switches_now().hearing_routing,
                    );
                    let routed = crate::routing::route_utterance_with(
                        input.speaker_label(),
                        &input.text,
                        input.emotion.clone(),
                        input.action.clone(),
                        &input.origin,
                        &listeners,
                        input.direct_to.as_deref(),
                        hearing_mode,
                    );
                    let audible_ids: Vec<String> = routed
                        .iter()
                        .filter(|r| matches!(r.body, HostEventBody::Heard { .. }))
                        .map(|r| r.character_id.clone())
                        .collect();
                    let mut present_ids: Vec<String> = rt
                        .scene
                        .snapshot
                        .characters
                        .iter()
                        .filter(|c| rt.scene.present.get(&c.character_id).copied().unwrap_or(false))
                        .map(|c| c.character_id.clone())
                        .collect();
                    for l in &listeners {
                        if !present_ids.contains(&l.character_id) {
                            present_ids.push(l.character_id.clone());
                        }
                    }
                    let mut idle_order = audible_ids.clone();
                    idle_order.sort_by(|a, b| {
                        let da = rt
                            .scene
                            .character(a)
                            .map(|c| c.transform.position.horizontal_distance(&input.origin))
                            .unwrap_or(f64::MAX);
                        let db = rt
                            .scene
                            .character(b)
                            .map(|c| c.transform.position.horizontal_distance(&input.origin))
                            .unwrap_or(f64::MAX);
                        da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
                    });
                    let now_ms_v = now_ms();
                    let recent_partner = rt
                        .recent_partner
                        .as_ref()
                        .filter(|(_, at)| {
                            now_ms_v.saturating_sub(*at) <= crate::ops::RECENT_PARTNER_TTL_MS
                        })
                        .map(|(id, _)| id.clone());
                    let recent = input.recent.clone().or(recent_partner);
                    (present_ids, audible_ids, idle_order, recent)
                } else {
                    (Vec::new(), Vec::new(), Vec::new(), None)
                }
            };

            let members: Vec<crate::address::MemberCard> = present_ids
                .iter()
                .map(|id| {
                    let nick = if let Some(ref ov) = debug_override {
                        ov.get(id).map(String::as_str).unwrap_or(id.as_str())
                    } else if let Some(ref am) = agents_map {
                        am.get(id).map(|a| a.nick.as_str()).unwrap_or(id.as_str())
                    } else {
                        id.as_str()
                    };
                    crate::address::MemberCard::new(id, nick)
                })
                .collect();
            // v12 模块 B：别名（可选，来自 data_dir/aliases.json；缺失时为空，行为同旧）
            let alias_cfg = load_alias_config(&st.data_dir);
            let members: Vec<crate::address::MemberCard> = members
                .into_iter()
                .map(|m| {
                    let al = alias_cfg.get(&m.id).cloned().unwrap_or_default();
                    m.with_aliases(al)
                })
                .collect();

            let mut decision = crate::address::resolve_targets_with_members(
                &input.text,
                &members,
                &present_ids,
                &audible_ids,
                input.gaze.as_deref(),
                recent_for_decision.as_deref(),
                &idle_order,
            );

            // 显式点名（含多人）优先级最高，绝不被 MiniRBT 低优先结果覆盖。
            // 2026-12-23 审查 M1：改用结构化字段 explicit_named，不再依赖中文 reason 文案。
            let explicitly_named = decision.explicit_named;

            // 受话人 MiniRBT v12（CPU INT8，约 3ms；权重目录名沿用 minirbt_addressee_v11）：
            // 仅在未显式点名且有可听成员时尝试调用，避免覆盖显式点名（含多人）。
            if !explicitly_named && !audible_ids.is_empty() && st.switches_now().speech_input {
                if let Some(adapter) = st.adapter.as_ref() {
                    let req = crate::models::AddresseeRequest {
                        text: input.text.clone(),
                        members: members
                            .iter()
                            .map(|m| crate::models::AddresseeMember {
                                id: m.id.clone(),
                                display_name: m.display_name.clone(),
                                aliases: m.aliases.clone(),
                            })
                            .collect(),
                        present: present_ids.clone(),
                        audible: audible_ids.clone(),
                        gaze: input.gaze.clone(),
                        recent: recent_for_decision.clone(),
                    };
                    if let crate::models::JobOutcome::Ok(res) = adapter.resolve_addressee(&req).await {
                        if !res.fallback {
                            model_trace.invoked = true;
                            model_trace.targets = Some(res.targets.clone());
                            model_trace.all_execute = Some(false);
                            model_trace.reason = Some(res.reason.clone());
                            let model_targets: Vec<String> = res
                                .targets
                                .into_iter()
                                .filter(|id| audible_ids.contains(id))
                                .collect();
                            // 已定路由（2026-12-22）：模型返回非空且在 5m 内时采用；
                            // 若模型返回空，则保留本地规则按「注视 > 60s 近期对话 > 5m 随机一人」的结果。
                            if !model_targets.is_empty() {
                                decision.targets = model_targets;
                                decision.all_execute = false;
                                decision.reason = format!("受话人 MiniRBT v12（{}ms）：{}", res.elapsed_ms, res.reason);
                                decision.route = crate::address::RouteSource::Model;
                            } else {
                                decision.reason = format!(
                                    "{}（MiniRBT 空返回，保留本地路由）",
                                    decision.reason
                                );
                            }
                        } else {
                            model_trace.reason = Some(res.reason);
                        }
                    }
                }
            }
            Some(decision)
        } else {
            None
        };

    // ── 段 1：持锁，路由 + 刹车 + 出简报 ──────────────────────────────
    let (jobs, summary_meta, history) = {
        let mut scenes = st.scenes.lock().expect("scenes 锁");
        let Some(rt) = scenes.get_mut(&input.scene_run_id) else {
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

        // 说话人自己要从听众里剔掉（AI 不听见自己）。
        let listeners: Vec<CharacterSample> = listeners
            .into_iter()
            .filter(|l| l.character_id != input.speaker_id)
            .collect();

        let hearing_mode =
            crate::routing::HearingMode::from_switch(st.switches_now().hearing_routing);
        let routed = crate::routing::route_utterance_with(
            input.speaker_label(),
            &input.text,
            input.emotion.clone(),
            input.action.clone(),
            &input.origin,
            &listeners,
            input.direct_to.as_deref(),
            hearing_mode,
        );

        let time_hms = brief::now_hms();
        let mut jobs: Vec<(String, String)> = Vec::new(); // (角色, 简报正文) → 真正唤醒
        let mut heard: Vec<String> = Vec::new();
        let mut nudged: Vec<String> = Vec::new();
        let mut unreached: Vec<String> = Vec::new();
        let mut blocked: Vec<String> = Vec::new();
        let mut targets: Vec<String> = Vec::new();
        let mut history_only: Vec<String> = Vec::new();
        // 只写旁听历史/上帝视角，不推会话的条目（AI 普通发言、玩家开口时的非目标可听者）。
        let mut all_history: Vec<(String, String)> = Vec::new();

        let now_ms_v = now_ms();
        let mut dialogues = st.dialogues.lock().expect("dialogues 锁");
        let tracker = dialogues.entry(input.scene_run_id.clone()).or_default();

        // 每个可听者「正在说话的人」快照：说话人自己 + 当前真实在播音的角色。
        // 2026-12-17：原来把采样里所有角色都列进去（人人都是“正在说话”），且按发言点算距离。
        let active_speakers: Vec<(String, Vec3)> = rt
            .scene
            .snapshot
            .characters
            .iter()
            .filter(|c| {
                c.character_id != input.speaker_id
                    && rt.scene.present.get(&c.character_id).copied().unwrap_or(false)
            })
            .filter(|c| c.playing_reply_id.is_some())
            .map(|c| (c.character_id.clone(), c.transform.position))
            .collect();

        let route_reason;
        let brake_reason_text;
        let mut hint_flag = false;
        let mut all_execute = false;

        if input.is_ai() {
            // ── AI 发言（支持多人 @，兼容旧单人 direct_to）──────────────────
            let mut direct_targets: Vec<String> = Vec::new();
            for t in input
                .direct_to
                .iter()
                .map(String::as_str)
                .chain(input.direct_targets.iter().map(String::as_str))
            {
                let trimmed = t.trim();
                if trimmed.is_empty() || trimmed == input.speaker_id {
                    continue;
                }
                if !rt.scene.present.get(trimmed).copied().unwrap_or(false) {
                    continue;
                }
                if !direct_targets.iter().any(|x| x == trimmed) {
                    direct_targets.push(trimmed.to_string());
                }
            }

            let (allow_ai_to_ai, hint, brake_reason) = if !direct_targets.is_empty() {
                // 定向 @（含多人）：计入 3/8/10 共享刹车（按逻辑发言计一次）。
                let mode = BrakeMode::from_player_distance(
                    player_pos.horizontal_distance(&input.origin),
                );
                let d = rt.brake.on_ai_utterance(mode);
                (d.allow_ai_to_ai, d.hint, d.reason.to_string())
            } else {
                // 普通 AI 发言：只写旁听历史，不唤醒、不占刹车计数。
                (true, false, "AI 普通发言：只记旁听历史，不唤醒不计数".to_string())
            };
            brake_reason_text = brake_reason.clone();
            hint_flag = hint;
            route_reason = if !direct_targets.is_empty() {
                format!("AI 定向 @{}：直转目标一次（{brake_reason}）", direct_targets.join("、"))
            } else {
                brake_reason.clone()
            };

            for r in routed {
                let to = r.character_id.clone();
                let HostEventBody::Heard {
                    speaker_name, text, ..
                } = r.body
                else {
                    // 5–15 米 / 15 米外：AI 普通发言不给提醒、不唤醒。
                    continue;
                };
                heard.push(to.clone());
                let is_addressed = direct_targets.iter().any(|x| x == &to);
                let ev = serde_json::to_string(&HostEventBody::Heard {
                    speaker_name: speaker_name.clone(),
                    text: text.clone(),
                    emotion: input.emotion.clone(),
                    action: input.action.clone(),
                    addressed: is_addressed,
                })
                .unwrap_or_default();
                all_history.push((to.clone(), ev.clone()));

                let is_target = opt.player_only_wake && opt.addressed_routing && is_addressed;
                if !is_target {
                    // 普通旁听：历史已记，不计数、不唤醒。
                    history_only.push(to.clone());
                    continue;
                }
                if !allow_ai_to_ai {
                    blocked.push(to.clone());
                    continue;
                }
                let self_pos = rt.scene.character(&to).map(|c| c.transform.position);
                let self_posture = rt.scene.character(&to).map(|c| c.posture);
                let nearby = nearby_for(&opt, &active_speakers, &speaker_name, Some(&input.origin), &to, self_pos.as_ref());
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
                targets.push(to.clone());
                jobs.push((to, append_hint(&body, hint)));
            }
        } else {
            // ── 玩家真实语音 ─────────────────────────────────────────
            rt.brake.on_player_utterance();
            brake_reason_text = "玩家发言，刹车计数清零".to_string();

            // 可听清名单（≤5m）；用于本地地址解析。
            let audible_ids: Vec<String> = routed
                .iter()
                .filter(|r| matches!(r.body, HostEventBody::Heard { .. }))
                .map(|r| r.character_id.clone())
                .collect();
            // 场景在场名单：来自现场快照 + 本次事件带的听众采样（Unity 上报的当时现场）。
            let mut present_ids: Vec<String> = rt
                .scene
                .snapshot
                .characters
                .iter()
                .filter(|c| rt.scene.present.get(&c.character_id).copied().unwrap_or(false))
                .map(|c| c.character_id.clone())
                .collect();
            for l in &listeners {
                if !present_ids.contains(&l.character_id) {
                    present_ids.push(l.character_id.clone());
                }
            }

            // 最近空闲顺序：按离玩家（发言点）由近到远（无明显更优的“空闲”信息时用它）。
            let mut idle_order: Vec<String> = audible_ids.clone();
            idle_order.sort_by(|a, b| {
                let da = rt.scene.character(a).map(|c| c.transform.position.horizontal_distance(&input.origin)).unwrap_or(f64::MAX);
                let db = rt.scene.character(b).map(|c| c.transform.position.horizontal_distance(&input.origin)).unwrap_or(f64::MAX);
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            });

            // 2026-12-17 退修：场景「近期对话对象」——服务端维护（玩家最后一次选中/被唤醒的人，60s 内有效）。
            // 注意：未点名时最终由 address::resolve_targets 在「注视对象」之后使用；过期或不在可听范围则忽略。
            let recent_partner: Option<String> = rt
                .recent_partner
                .as_ref()
                .filter(|(_, at)| now_ms_v.saturating_sub(*at) <= crate::ops::RECENT_PARTNER_TTL_MS)
                .map(|(id, _)| id.clone());
            let recent_for_decision: Option<&str> = input.recent.as_deref().or(recent_partner.as_deref());

            let decision = if opt.player_only_wake && opt.addressed_routing {
                precomputed_decision.unwrap_or_else(|| {
                    crate::address::resolve_targets(
                        &input.text,
                        &present_ids,
                        &audible_ids,
                        input.gaze.as_deref(),
                        recent_for_decision,
                        &idle_order,
                    )
                })
            } else {
                // 回退旧行为：所有可听清者都唤醒。
                crate::address::Decision {
                    targets: audible_ids.clone(),
                    reason: "回退：全场可听者都唤醒".into(),
                    group: false,
                    all_execute: false,
                    ignored: Vec::new(),
                    explicit_named: false,
                    route: crate::address::RouteSource::FallbackAllHeard,
                }
            };
            route_reason = decision.reason.clone();
            all_execute = decision.all_execute;

            // 2026-12-17 退修：记下本次对话对象（单选时=该角色；群呼多人时记第一个请求者/注视对象），
            // 供下一次未点名时「短期沿用对话对象」；过期由 RECENT_PARTNER_TTL_MS 判。
            if let Some(first) = decision.targets.first() {
                rt.recent_partner = Some((first.clone(), now_ms_v));
            }

            let picked: std::collections::HashSet<&String> = decision.targets.iter().collect();

            for r in routed {
                let to = r.character_id.clone();
                match r.body {
                    HostEventBody::Heard {
                        speaker_name, text, ..
                    } => {
                        heard.push(to.clone());
                        // 历史：所有可听清者都记（不是目标也留上下文供以后参考）。
                        let ev = serde_json::to_string(&HostEventBody::Heard {
                            speaker_name: speaker_name.clone(),
                            text: text.clone(),
                            emotion: input.emotion.clone(),
                            action: input.action.clone(),
                            addressed: picked.contains(&to),
                        })
                        .unwrap_or_default();
                        all_history.push((to.clone(), ev));
                        if !picked.contains(&to) {
                            history_only.push(to);
                            continue;
                        }
                        let self_pos = rt.scene.character(&to).map(|c| c.transform.position);
                        let self_posture = rt.scene.character(&to).map(|c| c.posture);
                        let nearby = nearby_for(&opt, &active_speakers, &speaker_name, Some(&input.origin), &to, self_pos.as_ref());
                        let body = brief::render_heard(
                            &HeardBrief {
                                to_character_id: to.clone(),
                                speaker_name: speaker_name.clone(),
                                text,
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
                        targets.push(to.clone());
                        jobs.push((to, body));
                    }
                    HostEventBody::NearMissNudge { text: nudge } => {
                        unreached.retain(|c| c != &to);
                        let fired = tracker
                            .window_mut(&to, now_ms_v)
                            .record_player_utterance(now_ms_v);
                        if !fired {
                            continue;
                        }
                        if let Ok(ev) = serde_json::to_string(&HostEventBody::NearMissNudge {
                            text: nudge.clone(),
                        }) {
                            all_history.push((to.clone(), ev));
                        }
                        if opt.silent_mid_nudge {
                            // 默认静默：只计数/记历史，不推送会话。
                            history_only.push(to);
                            continue;
                        }
                        nudged.push(to.clone());
                        let body = brief::render_nudge(&to, &nudge, &time_hms);
                        targets.push(to.clone());
                        jobs.push((to, body));
                    }
                    _ => {}
                }
            }
            let _ = brake_reason_text;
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
        tracker.sweep(now_ms_v);

        let summary = DeliverySummary {
            heard,
            nudged,
            unreached,
            brake_blocked: blocked,
            targets,
            history_only,
            deduped: Vec::new(),
            wakes: Vec::new(),
            hint: hint_flag,
            brake_reason: brake_reason_text,
            route_reason,
            all_execute,
            emotion: input.emotion.clone(),
            model_invoked: model_trace.invoked,
            model_targets: model_trace.targets.clone(),
            model_all_execute: model_trace.all_execute,
            model_reason: model_trace.reason.clone(),
        };
        let history = all_history;
        (jobs, (summary, opt.timeline_trace), history)
    };

    let (mut summary, trace_on) = summary_meta;
    let scene_run_id = input.scene_run_id.clone();
    let origin_id = input.origin_id().to_string();

    // ── 段 1.5：把「它听见/旁听了什么」落进逐角色历史（包括未唤醒的旁听者） ──
    if trace_on {
        st.ops.timeline.push(
            "route",
            &origin_id,
            &input.speaker_id,
            serde_json::json!({
                "sceneRunId": scene_run_id,
                "heard": summary.heard,
                "targets": summary.targets,
                "historyOnly": summary.history_only,
                "nudged": summary.nudged,
                "blocked": summary.brake_blocked,
                "reason": summary.route_reason,
            }),
        );
    }
    write_history(st, &scene_run_id, &input.event_id, &history);

    // ── 段 2：上帝视角 ────────────────────────────────────────────────
    st.god.push(
        "routed",
        format!(
            "{} 说：「{}」→ 原话 {} 人 / 唤醒 {} 人 / 仅旁听 {} 人 / 拦下 {} 人 / 15 米外 {} 人（{}）",
            if input.speaker_id == "player" { "玩家".to_string() } else { input.speaker_id.clone() },
            truncate(&input.text, 60),
            summary.heard.len(),
            summary.targets.len(),
            summary.history_only.len(),
            summary.brake_blocked.len(),
            summary.unreached.len(),
            summary.route_reason,
        ),
        serde_json::json!({
            "eventId": input.event_id,
            "speakerId": input.speaker_id,
            "origin": { "x": input.origin.x, "y": input.origin.y, "z": input.origin.z },
            "text": input.text,
            "emotion": summary.emotion,
            "heard": summary.heard,
            "targets": summary.targets,
            "modelInvoked": summary.model_invoked,
            "modelTargets": summary.model_targets,
            "allExecute": summary.all_execute,
            "modelAllExecute": summary.model_all_execute,
            "modelReason": summary.model_reason,
            "historyOnly": summary.history_only,
            "nudged": summary.nudged,
            "brakeBlocked": summary.brake_blocked,
            "unreached": summary.unreached,
            "hint": summary.hint,
            "brakeReason": summary.brake_reason,
            "routeReason": summary.route_reason,
        }),
    );

    if !summary.brake_blocked.is_empty() {
        st.god.push(
            "brake",
            format!(
                "刹车拦下 {} 个 AI 的定向直转：{}",
                summary.brake_blocked.len(),
                summary.brake_reason
            ),
            serde_json::json!({
                "blocked": summary.brake_blocked,
                "reason": summary.brake_reason,
                "hint": summary.hint,
            }),
        );
    }

    // ── 段 3：锁外投递（先去重占位、失败释放允许重试） ──────────────────
    let mut wake_seq = 0u64;
    for (target, body) in jobs.into_iter() {
        wake_seq += 1;
        let dedupe_key = format!("{}#{}#{}", scene_run_id, origin_id, target);
        let claimed = if opt.wake_dedupe {
            crate::ops::dedupe_claim(&st.ops.wake_dedupe, &dedupe_key, 180_000)
        } else {
            true
        };
        if !claimed {
            tracing::info!("唤醒去重命中：{dedupe_key}（同一原始发言已投递过 {target}）");
            summary.deduped.push(target.clone());
            continue;
        }
        if trace_on {
            st.ops.timeline.push(
                "wake_attempt",
                &origin_id,
                &target,
                serde_json::json!({ "seq": wake_seq, "briefChars": body.chars().count() }),
            );
        }
        let report = deliver_garden_brief(
            &st.http,
            GardenWake {
                store: &st.control,
                internal_token: &st.internal_token,
                target_id: &target,
                brief: &body,
                event_id: &format!("{}#{}", input.event_id, target),
                msg_id: &format!("{}-{}", input.event_id, wake_seq),
                seq: Some(wake_seq),
                push_timeout_ms: 8_000,
                require_steer_when_busy: opt.steer_busy,
            },
        )
        .await;
        let woke = report.is_woke();
        if trace_on {
            st.ops.timeline.push(
                "wake_result",
                &origin_id,
                &target,
                serde_json::json!({ "woke": woke, "report": report.to_json(&target) }),
            );
        }
        if !woke {
            // 投递失败：释放占位，允许调用方重试（成功才留去重记录）。
            if opt.wake_dedupe {
                crate::ops::dedupe_release(&st.ops.wake_dedupe, &dedupe_key);
            }
        }
        st.god.push(
            "wake",
            match &report {
                WakeReport::Woke { via, session_id, delivery_confirmed } => format!(
                    "唤醒 {target} {}（{via}，会话 {}）",
                    if *delivery_confirmed { "成功" } else { "仅写入未确认启动" },
                    session_id.as_deref().unwrap_or("?")
                ),
                WakeReport::Silent { reason } => format!("唤醒 {target} 未送达：{reason}"),
            },
            {
                let mut v = report.to_json(&target);
                v["brief"] = serde_json::json!(truncate(&body, 400));
                v
            },
        );
        summary.wakes.push((target, report));
    }

    summary
}

/// 按优化开关生成「5米内正在说话」名单。
fn nearby_for(
    opt: &crate::ops::LinkOpt,
    active: &[(String, Vec3)],
    speaker_name: &str,
    speaker_pos: Option<&Vec3>,
    listener_id: &str,
    self_position: Option<&Vec3>,
) -> Vec<String> {
    if opt.nearby_real_only {
        let active_other: Vec<(String, Vec3)> = active
            .iter()
            .filter(|(id, _)| id != listener_id)
            .cloned()
            .collect();
        brief::nearby_speakers_for_listener(speaker_name, speaker_pos, &active_other, self_position)
    } else {
        // 回退旧行为：把采样里所有非自己角色都当“正在说话”，按发言点距离（旧调用点用 listeners）。
        let mut out = vec![speaker_name.to_string()];
        if let Some(sp) = self_position {
            for (id, pos) in active {
                if id == listener_id {
                    continue;
                }
                if pos.horizontal_distance(sp) <= crate::protocol::HEARING_NEAR_M {
                    out.push(id.clone());
                }
            }
        }
        out.dedup();
        out
    }
}

/// 写旁听历史（段 1.5 原来的逻辑抽出来复用）。
fn write_history(
    st: &Arc<AppState>,
    scene_run_id: &str,
    event_id: &str,
    history: &[(String, String)],
) {
    if history.is_empty() {
        return;
    }
    let store = st.store.lock().expect("store 锁");
    let mut touched: Vec<(String, u64)> = Vec::new();
    for (who, body_json) in history {
        let seq = store
            .max_history_seq(scene_run_id, who)
            .ok()
            .flatten()
            .map(|m| m + 1)
            .unwrap_or(1);
        if let Err(e) = store.push_history(
            scene_run_id,
            who,
            seq,
            &format!("{}:{}", event_id, who),
            body_json,
        ) {
            tracing::error!("角色 {who} 的历史落库失败：{e}");
            continue;
        }
        touched.push((who.clone(), seq));
    }
    for (who, seq) in &touched {
        if let Err(e) = store.set_host_acked_seq(scene_run_id, who, *seq) {
            tracing::warn!("角色 {who} 回执游标推进失败（历史清理会被拖住）：{e}");
        }
    }
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    format!("{}…", s.chars().take(max_chars).collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_input() -> UtteranceInput {
        UtteranceInput {
            scene_run_id: "g".into(),
            event_id: "e".into(),
            speaker_id: "player".into(),
            text: "hi".into(),
            emotion: None,
            origin: Vec3::new(0.0, 0.0, 0.0),
            listeners: None,
            action: None,
            expression: None,
            origin_event_id: None,
            direct_to: None,
            direct_targets: Vec::new(),
            gaze: None,
            recent: None,
        }
    }

    #[test]
    fn speech_target_supports_single_string_and_multi_array() {
        let single: crate::protocol::SpeechIntent =
            serde_json::from_str(r#"{"text":"你好","to":"fish"}"#).unwrap();
        assert_eq!(single.to.as_ref().unwrap().to_vec(), vec!["fish".to_string()]);

        let multi: crate::protocol::SpeechIntent =
            serde_json::from_str(r#"{"text":"你好","to":["fish","antigravity","fish"," "]}"#).unwrap();
        assert_eq!(
            multi.to.as_ref().unwrap().to_vec(),
            vec!["fish".to_string(), "antigravity".to_string()]
        );

        let none: crate::protocol::SpeechIntent =
            serde_json::from_str(r#"{"text":"你好"}"#).unwrap();
        assert!(none.to.is_none());
    }

    #[test]
    fn speaker_label_maps_player_to_chinese() {
        let mut u = base_input();
        assert_eq!(u.speaker_label(), "玩家");
        assert!(!u.is_ai());
        u.speaker_id = "fish".into();
        assert_eq!(u.speaker_label(), "fish");
        assert!(u.is_ai(), "非 player 一律当 AI");
    }

    #[test]
    fn origin_id_prefers_original_recording_id() {
        let mut u = base_input();
        assert_eq!(u.origin_id(), "e");
        u.origin_event_id = Some("rec-1".into());
        assert_eq!(u.origin_id(), "rec-1", "重试沿用同一原始录音 ID");
        u.origin_event_id = Some("  ".into());
        assert_eq!(u.origin_id(), "e", "空白退回事件 ID");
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
                ("fish".into(), WakeReport::Woke { via: "plugin-http", session_id: Some("s".into()), delivery_confirmed: true }),
                ("codex".into(), WakeReport::Silent { reason: "没门牌号".into() }),
            ],
            ..Default::default()
        };
        assert_eq!(s.woke_count(), 1);
        assert_eq!(s.silent().len(), 1);
        assert_eq!(s.silent()[0].0, "codex");
    }

    #[test]
    fn dedupe_claim_is_atomic_and_releasable() {
        let map = std::sync::Mutex::new(std::collections::HashMap::new());
        assert!(crate::ops::dedupe_claim(&map, "k", 60_000));
        assert!(!crate::ops::dedupe_claim(&map, "k", 60_000), "第二次被去重");
        crate::ops::dedupe_release(&map, "k");
        assert!(crate::ops::dedupe_claim(&map, "k", 60_000), "释放后可重试");
    }

    /// 2026-12-21 审查 M3：aliases.json 按 (mtime, len) 缓存，内容不变直接命中缓存；
    /// 修改文件后签名变化能重新解析。用独立临时目录，避免碰真实 data 目录的缓存项。
    #[test]
    fn alias_config_cache_serves_same_file_and_reloads_on_change() {
        let dir = std::env::temp_dir().join(format!(
            "cg_alias_cache_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("aliases.json");
        std::fs::write(&p, r#"{"codex":["GPT"]}"#).unwrap();
        let first = load_alias_config(&dir);
        assert_eq!(first.get("codex").map(Vec::as_slice), Some(&["GPT".to_string()][..]));
        let cached = load_alias_config(&dir);
        assert_eq!(cached, first, "文件未变应命中缓存返回相同映射");
        // 改内容并改长度（保证签名不同）
        std::fs::write(&p, r#"{"codex":["GPT","龙娘"],"fish":["大肥鱼"]}"#).unwrap();
        let changed = load_alias_config(&dir);
        assert_eq!(changed.get("codex").map(Vec::as_slice), Some(&["GPT".to_string(), "龙娘".to_string()][..]));
        assert_eq!(changed.get("fish").map(Vec::as_slice), Some(&["大肥鱼".to_string()][..]));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
