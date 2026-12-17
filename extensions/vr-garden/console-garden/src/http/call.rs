//! 呼叫进房：把某个角色叫进花园，带三态与超时回退。
//!
//! # 三态解决的是什么
//!
//! 只有「在 / 不在」两态时，从「点了呼叫」到「AI 真的进场」这段**完全没有可见状态**。
//! 表现是：用户点了呼叫、界面没反应、于是再点一次、再点一次。
//! 每一次点击都发一条唤醒 ⇒ 同一个 AI 的上下文里堆满「玩家在叫你」，
//! 而它其实还在慢慢加载。
//!
//! 三态（`absent` / `calling` / `present`）把这段变成可观测的中间态，
//! 并且**天然幂等**：已经在 `calling` 就不重复唤醒，只把剩余时间告诉调用方。
//!
//! # 30 秒超时为什么必须自动退回
//!
//! 不退回的话，一次失败的呼叫会把角色永久钉在 `calling` 上，
//! 之后所有呼叫都被当成「已经在叫了」而静默跳过 —— 从此这个角色再也叫不进来，
//! 而且**没有任何报错**。这是这类状态机最典型的死锁。
//!
//! 超时的判据用**惰性求值**（每次读取时跟当前时刻比）而不是后台定时器：
//! 定时器在进程被挂起（笔记本休眠）后会一次性补跑一串，惰性求值不会。
//! 两种都要有的话，定时器只是「让状态在没被读的时候也更新」，属于锦上添花；
//! 正确性必须由惰性求值保证。

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};

use crate::protocol::{ErrorCode, PresenceState, SceneCallRequest, SceneCallResponse};
use crate::wake_bridge::{deliver_garden_brief, GardenWake, WakeReport};

use super::state::{active_scene_key, fail, AppState, SceneRuntime};

/// 呼叫后等多久没进场就退回 `absent`。
///
/// 30 秒的依据：AI 从被唤醒到能调工具，通常 5～15 秒（要看宿主排队情况）。
/// 30 秒足够覆盖慢的情况，又不至于让用户盯着「呼叫中」等到失去耐心。
/// 调大没意义（用户早就不看了），调小会误判「慢但对」的那些。
pub const CALL_TIMEOUT_MS: u64 = 30_000;

/// 一次呼叫的登记。
#[derive(Debug, Clone)]
pub struct CallingEntry {
    /// 呼叫发出的时刻（毫秒）。
    pub at_ms: u64,
    /// 这次唤醒的稳定 ID（便于和上帝视角对账）。
    pub event_id: String,
}

/// 当前时刻（毫秒）。全程用这个，不散着写 `SystemTime::now()`——
/// 测试要能一眼看出「时间从哪来的」。
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl SceneRuntime {
    /// 这个角色当前的进场态（**惰性求值**，含超时回退）。
    ///
    /// ⚠️ 超时回退**在这里**发生，不是在定时任务里。任何读到状态的地方
    ///    （`/v1/status`、呼叫接口本身、牌桌视图）都会顺手把过期状态清掉，
    ///    于是「一个没人读的 calling」不会永远挂着。
    pub fn presence_state_of(&mut self, character_id: &str, now: u64) -> PresenceState {
        // 先看有没有超时。这一步必须在判 present 之前：
        // 一个已经进场的角色不该因为「有过一次过期呼叫」被误判。
        //
        // ⚠️ 先把 `at_ms` 拷出来再 remove：借用 entry 的同时改 map 编不过，
        //    而"取出来再删"这种绕法比 `entry()` API 更直白。
        let expired_ago = self
            .calling
            .get(character_id)
            .map(|e| now.saturating_sub(e.at_ms))
            .filter(|elapsed| *elapsed >= CALL_TIMEOUT_MS);
        if let Some(elapsed) = expired_ago {
            self.calling.remove(character_id);
            tracing::info!("呼叫 {character_id} 超时（{elapsed}ms 未进场），已退回 absent");
        }
        // 真的在场 ⇒ present，压倒一切。
        if self
            .scene
            .present
            .get(character_id)
            .copied()
            .unwrap_or(false)
        {
            return PresenceState::Present;
        }
        if self.calling.contains_key(character_id) {
            return PresenceState::Calling;
        }
        PresenceState::Absent
    }

    /// 本轮呼叫还剩多少毫秒。没在叫返回 `None`。
    pub fn calling_remaining_ms(&mut self, character_id: &str, now: u64) -> Option<u64> {
        // 先跑一次惰性求值，把过期的清掉。
        let _ = self.presence_state_of(character_id, now);
        self.calling
            .get(character_id)
            .map(|e| CALL_TIMEOUT_MS.saturating_sub(now.saturating_sub(e.at_ms)))
    }

    /// 清掉呼叫标记。进场成功、主动离场、或手动取消时调。
    pub fn clear_calling(&mut self, character_id: &str) -> bool {
        self.calling.remove(character_id).is_some()
    }
}

/// `POST /v1/scene/call` —— 把某个角色叫进房。
///
/// # 受理前提（逐条都有明确拒绝理由，不静默跳过）
///
/// 1. 有活跃实例（没实例 ⇒ `not_found`：叫个人不该顺手开一个新花园）；
/// 2. `bindings.json` 里有该角色的 `purpose="garden"` 绑定
///    （没有 ⇒ `host_offline`，且**不进 `calling`**）；
/// 3. 角色不在场（已在场 ⇒ 直接回 `present`，不发唤醒）；
/// 4. 已经 `calling` ⇒ 不重复唤醒，只回剩余时间（幂等）。
pub async fn scene_call(
    State(st): State<Arc<AppState>>,
    Json(req): Json<SceneCallRequest>,
) -> Response {
    let now = now_ms();

    // ── ① 定位实例 ─────────────────────────────────────────────────
    //
    // ⚠️ 拿 key 之后**立刻放锁**：下面要 await 唤醒，绝不能持锁 await
    //    （`std::sync::MutexGuard` 不是 Send，而且会堵死整个服务）。
    let run_id = {
        let scenes = st.scenes.lock().expect("scenes 锁");
        match req.scene_run_id.as_deref() {
            Some(want) => {
                if !scenes.contains_key(want) {
                    return fail(
                        StatusCode::NOT_FOUND,
                        ErrorCode::NotFound,
                        format!("实例 {want} 未连接"),
                    );
                }
                want.to_string()
            }
            None => match active_scene_key(&scenes) {
                Some(k) => k,
                None => {
                    return fail(
                        StatusCode::CONFLICT,
                        ErrorCode::NotFound,
                        "还没有活跃的花园实例；先 POST /v1/scene/connect 开一个",
                    )
                }
            },
        }
    };

    // ── ② 查 garden 绑定 ───────────────────────────────────────────
    //
    // 没有绑定 ⇒ 立刻报错，**不进 calling**。进了的话会有 30 秒的假进度，
    // 用户等到最后才发现"这个宿主根本没开"。
    let bound = st
        .control
        .find_binding(&req.character_id, crate::wake_bridge::GARDEN_PURPOSE)
        .is_some();
    if !bound {
        st.god.push(
            "call",
            format!("呼叫 {} 失败：没有 garden 绑定", req.character_id),
            serde_json::json!({ "characterId": req.character_id, "sceneRunId": run_id }),
        );
        return Json(SceneCallResponse {
            scene_run_id: run_id,
            character_id: req.character_id.clone(),
            state: PresenceState::Absent,
            woken: false,
            via: None,
            timeout_ms: CALL_TIMEOUT_MS,
            detail: format!(
                "{} 的宿主没有开启 purpose=\"garden\" 会话绑定，叫不进来。\
                 先在宿主里绑一下花园会话再试。",
                req.character_id
            ),
        })
        .into_response();
    }

    // ── ③ 已在场 / 已在叫 ⇒ 幂等返回 ────────────────────────────────
    let (current, remaining) = {
        let mut scenes = st.scenes.lock().expect("scenes 锁");
        let rt = scenes.get_mut(&run_id).expect("上面查过存在");
        let cur = rt.presence_state_of(&req.character_id, now);
        let rem = rt.calling_remaining_ms(&req.character_id, now);
        (cur, rem)
    };
    match current {
        PresenceState::Present => {
            return Json(SceneCallResponse {
                scene_run_id: run_id,
                character_id: req.character_id.clone(),
                state: PresenceState::Present,
                woken: false,
                via: None,
                timeout_ms: CALL_TIMEOUT_MS,
                detail: format!("{} 已经在场了。", req.character_id),
            })
            .into_response()
        }
        PresenceState::Calling => {
            let rem = remaining.unwrap_or(0);
            return Json(SceneCallResponse {
                scene_run_id: run_id,
                character_id: req.character_id.clone(),
                state: PresenceState::Calling,
                woken: false,
                via: None,
                timeout_ms: CALL_TIMEOUT_MS,
                detail: format!(
                    "{} 已经在呼叫中了（还剩 {:.1} 秒），没有重复唤醒。",
                    req.character_id,
                    rem as f64 / 1000.0
                ),
            })
            .into_response();
        }
        PresenceState::Absent => {}
    }

    // ── ④ 真发唤醒 ─────────────────────────────────────────────────
    let event_id = format!("call-{}-{}", req.character_id, super::state::uuid_like());
    let brief = call_brief(&req.character_id, req.reason.as_deref(), &run_id);

    let report = deliver_garden_brief(
        &st.http,
        GardenWake {
            store: &st.control,
            internal_token: &st.internal_token,
            target_id: &req.character_id,
            brief: &brief,
            event_id: &event_id,
            msg_id: &event_id,
            seq: None,
            push_timeout_ms: 15_000,
                require_steer_when_busy: false,
        },
    )
    .await;

    match report {
        WakeReport::Woke { via, .. } => {
            // 只有**真送达**才进 calling。送没送到就置 calling 是假进度。
            let mut scenes = st.scenes.lock().expect("scenes 锁");
            if let Some(rt) = scenes.get_mut(&run_id) {
                rt.calling.insert(
                    req.character_id.clone(),
                    CallingEntry {
                        at_ms: now,
                        event_id: event_id.clone(),
                    },
                );
            }
            drop(scenes);
            st.god.push(
                "call",
                format!("呼叫 {} 已送达（{via}）", req.character_id),
                serde_json::json!({
                    "characterId": req.character_id,
                    "sceneRunId": run_id,
                    "eventId": event_id,
                    "via": via,
                }),
            );
            Json(SceneCallResponse {
                scene_run_id: run_id,
                character_id: req.character_id.clone(),
                state: PresenceState::Calling,
                woken: true,
                via: Some(via.to_string()),
                timeout_ms: CALL_TIMEOUT_MS,
                detail: format!(
                    "已叫 {}，等它自己进场（{} 秒内没进来会退回「不在场」）。",
                    req.character_id,
                    CALL_TIMEOUT_MS / 1000
                ),
            })
            .into_response()
        }
        WakeReport::Silent { reason } => {
            // 没送达 ⇒ **不进 calling**，如实回 absent。
            st.god.push(
                "call",
                format!("呼叫 {} 失败：{reason}", req.character_id),
                serde_json::json!({
                    "characterId": req.character_id,
                    "sceneRunId": run_id,
                    "eventId": event_id,
                    "reason": reason,
                }),
            );
            Json(SceneCallResponse {
                scene_run_id: run_id,
                character_id: req.character_id.clone(),
                state: PresenceState::Absent,
                woken: false,
                via: None,
                timeout_ms: CALL_TIMEOUT_MS,
                detail: format!("叫不动 {}：{reason}", req.character_id),
            })
            .into_response()
        }
    }
}

/// 拼呼叫文案。
///
/// # 为什么文案要写得这么具体
///
/// 这条消息会**直接进入 AI 的上下文**，它必须自己判断「要不要去、怎么去」。
/// 所以至少要给出三件事：谁在叫、去哪儿（场景 ID）、怎么应（调哪个工具）。
/// 只说「玩家在叫你」会让它去读办公室消息——那是一条死路。
fn call_brief(character_id: &str, reason: Option<&str>, run_id: &str) -> String {
    let why = reason
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("玩家想见你");
    format!(
        "【VR花园·呼叫】玩家在花园里叫 {character_id}。\n\
         理由：{why}\n\
         场景：{run_id}。\n\
         想进去就调 garden_presence(action=\"enter\")；\
         暂时不去就什么都不用做，30 秒后这次呼叫会自动失效，不会重复叫你。"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Posture, Transform, Vec3};
    use crate::scene::SceneInstance;

    fn runtime() -> SceneRuntime {
        SceneRuntime::new(
            SceneInstance::new(
                "garden-1",
                Transform {
                    position: Vec3::new(0.0, 0.0, 0.0),
                    yaw: 0.0,
                },
            ),
            16,
            1,
        )
    }

    #[test]
    fn unknown_character_is_absent() {
        let mut rt = runtime();
        assert_eq!(rt.presence_state_of("fish", 1000), PresenceState::Absent);
    }

    #[test]
    fn entry_moves_to_calling() {
        let mut rt = runtime();
        rt.calling.insert(
            "fish".into(),
            CallingEntry {
                at_ms: 1000,
                event_id: "e1".into(),
            },
        );
        assert_eq!(rt.presence_state_of("fish", 2000), PresenceState::Calling);
    }

    /// **超时必须自动退回 absent**，否则角色会被永久钉在 calling 上，
    /// 之后所有呼叫都被当成"已经在叫了"跳过 —— 静默死锁。
    #[test]
    fn calling_times_out_back_to_absent() {
        let mut rt = runtime();
        rt.calling.insert(
            "fish".into(),
            CallingEntry {
                at_ms: 1000,
                event_id: "e1".into(),
            },
        );
        // 差 1 毫秒，还在叫
        assert_eq!(
            rt.presence_state_of("fish", 1000 + CALL_TIMEOUT_MS - 1),
            PresenceState::Calling
        );
        // 到点了，退回 absent
        assert_eq!(
            rt.presence_state_of("fish", 1000 + CALL_TIMEOUT_MS),
            PresenceState::Absent,
            "超时必须退回 absent"
        );
        assert!(rt.calling.is_empty(), "过期条目要被清掉，不能只是不返回它");
    }

    /// 超时清理是**惰性**的：没人读也安全，被读时才清。
    /// 这条守的是"过期条目一直留在内存里"这种泄漏。
    #[test]
    fn expired_entries_are_removed_not_just_hidden() {
        let mut rt = runtime();
        for id in ["a", "b", "c"] {
            rt.calling.insert(
                id.into(),
                CallingEntry {
                    at_ms: 0,
                    event_id: "e".into(),
                },
            );
        }
        for id in ["a", "b", "c"] {
            let _ = rt.presence_state_of(id, CALL_TIMEOUT_MS + 1);
        }
        assert_eq!(rt.calling.len(), 0, "三个过期条目都该被清掉");
    }

    /// 真在场时 `present` 压倒 `calling`。
    ///
    /// 判反了的后果：AI 都进来了，界面还显示"呼叫中"，用户会再点一次呼叫。
    #[test]
    fn present_wins_over_calling() {
        let mut rt = runtime();
        rt.scene.present.insert("fish".into(), true);
        rt.calling.insert(
            "fish".into(),
            CallingEntry {
                at_ms: 1000,
                event_id: "e1".into(),
            },
        );
        assert_eq!(
            rt.presence_state_of("fish", 2000),
            PresenceState::Present,
            "在场必须压倒呼叫中"
        );
    }

    #[test]
    fn remaining_time_shrinks_then_reaches_zero() {
        let mut rt = runtime();
        rt.calling.insert(
            "fish".into(),
            CallingEntry {
                at_ms: 1000,
                event_id: "e1".into(),
            },
        );
        assert_eq!(rt.calling_remaining_ms("fish", 1000), Some(CALL_TIMEOUT_MS));
        assert_eq!(
            rt.calling_remaining_ms("fish", 1000 + CALL_TIMEOUT_MS / 2),
            Some(CALL_TIMEOUT_MS / 2)
        );
        // 超时后就没有剩余时间了
        assert_eq!(
            rt.calling_remaining_ms("fish", 1000 + CALL_TIMEOUT_MS + 1),
            None
        );
    }

    #[test]
    fn clear_calling_reports_whether_it_was_calling() {
        let mut rt = runtime();
        assert!(!rt.clear_calling("fish"), "没在叫时清，返回 false");
        rt.calling.insert(
            "fish".into(),
            CallingEntry {
                at_ms: 1,
                event_id: "e".into(),
            },
        );
        assert!(rt.clear_calling("fish"));
        assert!(rt.calling.is_empty());
    }

    /// 呼叫文案必须带三样东西：谁、哪个场景、怎么应。
    ///
    /// 少任何一样，AI 要么不知道去哪、要么去翻办公室消息（一条死路）。
    #[test]
    fn call_brief_names_character_scene_and_tool() {
        let b = call_brief("fish", Some("想一起看花"), "garden-9");
        assert!(b.contains("fish"), "要点名是谁：{b}");
        assert!(b.contains("garden-9"), "要给出场景 ID：{b}");
        assert!(
            b.contains("garden_presence(action=\"enter\")"),
            "要说清用新版独立工具怎么应：{b}"
        );
        assert!(
            !b.contains("garden_write") && !b.contains("enter=true"),
            "不能再引导 AI 用已停用的旧写法：{b}"
        );
        assert!(b.contains("想一起看花"), "要把理由带上：{b}");
        // 还要说明超时不会重复叫，否则 AI 会以为"不马上回应就会一直响"
        assert!(b.contains("30 秒"), "要说明超时语义：{b}");
    }

    #[test]
    fn empty_reason_falls_back_to_default_wording() {
        for r in [None, Some(""), Some("   ")] {
            let b = call_brief("fish", r, "g1");
            assert!(b.contains("玩家想见你"), "空理由要用默认话术：{b}");
        }
    }

    /// 呼叫文案里不许出现「去读办公室消息」这类误导。
    ///
    /// 这是 `deliver_wake` 的默认 Codex 话术，花园场景里指向一个空账本。
    #[test]
    fn call_brief_does_not_point_at_the_office() {
        let b = call_brief("fish", None, "g1");
        assert!(!b.contains("office_call"), "不该让 AI 去读办公室：{b}");
        assert!(!b.contains("读消息"), "不该让 AI 去读消息：{b}");
    }

    /// 没有 `Posture` 的编译依赖时也要能跑（防未来改 `SceneInstance::new` 签名）。
    #[test]
    fn runtime_fixture_compiles_with_current_signature() {
        let mut rt = runtime();
        // 顺手确认 present 表里没东西时是 absent
        assert!(rt.scene.present.is_empty());
        assert_eq!(rt.presence_state_of("x", 0), PresenceState::Absent);
        let _ = Posture::Standing;
    }
}
