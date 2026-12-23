//! 本机模拟调试接口：**没有 Unity 也要能测全链路**。
//!
//! # 三个端点各自的用途（别混）
//!
//! | 端点 | 扮演谁 | 干什么 |
//! | --- | --- | --- |
//! | `POST /v1/debug/presence` | Unity | 模拟 AI 进场/离场与坐标 |
//! | `POST /v1/debug/player-speech` | Unity 的收音段 | 模拟玩家在某坐标说一句话 |
//! | `GET  /v1/debug/events` | — | 拉上帝视角事件流 |
//!
//! 前两个走的是**与真实路径完全相同的业务代码**（`utterance::deliver_utterance`），
//! 不是「另一套简化实现」。这一点很重要：如果调试接口自己拼一套，
//! 那么「调试全绿但真 Unity 不通」会变成常态，而调试结果反而误导人。
//!
//! 唯一的差别在**输入来源**：
//! - 真实路径要从资源库里读 WAV、调 `speech_input` 子进程转写；
//! - 调试路径直接给文本。
//!
//! ⚠️ 所以调试接口**不能**证明「转写链路通」——那条只能靠真 WAV + `speech_input`
//! 开关打开来验。这里只证明「路由 → 刹车 → 简报 → 唤醒 → 回执」这一段。

use std::sync::Arc;

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};

use crate::protocol::{CharacterSample, ErrorCode, Posture, Vec3};
use crate::utterance::{deliver_utterance, UtteranceInput};

use super::state::{active_scene_key, bad_request, fail, uuid_like, AppState};

/// `POST /v1/debug/presence` 的请求体。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PresenceRequest {
    /// 哪个角色。必填。
    pub character_id: String,
    /// 进场还是离场。
    pub present: bool,
    /// 平面坐标 `[x, z]`（与拓扑正本 §四.1 的扁平写法一致）。
    /// 离场时可以不给。
    #[serde(default)]
    pub position: Option<[f64; 2]>,
    /// 姿态。缺省站着。
    #[serde(default)]
    pub posture: Option<Posture>,
    /// 玩家位置（可选）。给了就顺手把玩家挪过去——
    /// 否则「测试玩家在 5 米内」这件事没法摆出来。
    #[serde(default)]
    pub player_position: Option<[f64; 2]>,
    /// 指定实例；不给就用最活跃的那个。
    #[serde(default)]
    pub scene_run_id: Option<String>,
    /// 2026-12-16：可选朝向（度，绕 Y）。桌面端「放置成员」用默认落点时一并带上品字点的 180°（面向园内）。
    #[serde(default)]
    pub yaw: Option<f64>,
}

/// `POST /v1/debug/presence` 的回包。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresenceResponse {
    pub ok: bool,
    pub scene_run_id: String,
    pub character_id: String,
    pub present: bool,
    /// 摆好之后的在场 AI 数（正好验证槽位规则要看这个数）。
    pub present_ai_count: usize,
    /// 当前生效槽位数。
    pub active_slots: usize,
    /// 一句话说明为什么是这个套位数。
    pub slot_reason: String,
}

/// 模拟 AI 进场/离场。
///
/// ⚠️ 这个接口**绕过 Unity**，直接改控制台的现场副本。所以它只在调试时用；
///    真实部署里 Unity 上报的 `Presence` 事件才是权威。
///    这也是 `/v1/debug/*` 只绑回环的原因之一（见 `lib.rs::BIND_HOST` 的注释）。
pub async fn debug_presence(
    State(st): State<Arc<AppState>>,
    Json(req): Json<PresenceRequest>,
) -> Response {
    if req.character_id.trim().is_empty() {
        return bad_request("characterId 必填");
    }

    let run_id = {
        let scenes = st.scenes.lock().expect("scenes 锁");
        match req
            .scene_run_id
            .clone()
            .or_else(|| active_scene_key(&scenes))
        {
            Some(id) => id,
            None => {
                return fail(
                    StatusCode::CONFLICT,
                    ErrorCode::NotFound,
                    "还没有活跃的花园实例；先 POST /v1/scene/connect（或 /v1/debug/connect）",
                );
            }
        }
    };

    // 槽位要按「改完之后」的在场数算，所以在改之前先拿锁、改完再算。
    let (present_count, slots, reason) = {
        let mut scenes = st.scenes.lock().expect("scenes 锁");
        let store = st.store.lock().expect("store 锁");
        let Some(rt) = scenes.get_mut(&run_id) else {
            return fail(
                StatusCode::NOT_FOUND,
                ErrorCode::NotFound,
                format!("实例 {run_id} 未连接"),
            );
        };

        // ⚠️ 2026-12-14 新增（猫猫二审 P0-2）：**单一位置权威**。
        //
        // 真 VR 接管之后（`authority == Vr`），本机 2D 沙盘不能再写坐标 ——
        // 否则两边同时改同一个位置，表现是「VR 里玩家往左走，沙盘上有人拖了一下，
        // 位置开始抖」，而且日志里看到交替出现的坐标，查不出谁在写。
        //
        // 判据只看「有没有要改位置」，不看 `present` 标记：
        // 沙盘上"把人标成进场/退场"在 VR 期间仍可操作（那是名单，不是坐标）。
        let wants_position = req.position.is_some() || req.player_position.is_some();
        if wants_position && rt.scene.authority == crate::scene::SpatialAuthority::Vr {
            return fail(
                StatusCode::CONFLICT,
                ErrorCode::Conflict,
                format!(
                    "实例 {run_id} 的位置现在由 VR 端权威（真头显已连入），\
                     本机沙盘不能再改坐标。要看/改请先在 VR 端退出，或调 \
                     POST /v1/scene/disconnect。发话不受影响：/v1/debug/player-speech 仍可用。"
                ),
            );
        }

        // 玩家位置：先挪，因为后面的距离判断都用它。
        if let Some([x, z]) = req.player_position {
            rt.scene.snapshot.player.position = Vec3::new(x, 0.0, z);
        }

        // 把视角里的角色位置写进快照，再改在场标记。
        // 顺序反了的话：`set_present` 会在 `characters` 里找不到这个角色，
        // 于是「在场但没坐标」，后面算距离全部落空。
        if let Some([x, z]) = req.position {
            let posture = req.posture.unwrap_or(Posture::Standing);
            let mut chars = rt.scene.snapshot.characters.clone();
            match chars
                .iter_mut()
                .find(|c| c.character_id == req.character_id)
            {
                Some(c) => {
                    c.transform.position = Vec3::new(x, 0.0, z);
                    if let Some(yaw) = req.yaw {
                        c.transform.yaw = yaw;
                    }
                    c.posture = posture;
                    c.present = req.present;
                }
                None => chars.push(crate::protocol::CharacterState {
                    character_id: req.character_id.clone(),
                    present: req.present,
                    transform: crate::protocol::Transform {
                        position: Vec3::new(x, 0.0, z),
                        yaw: req.yaw.unwrap_or(0.0),
                    },
                    posture,
                    seat_id: None,
                    playing_reply_id: None,
                }),
            }
            chars.sort_by(|a, b| a.character_id.cmp(&b.character_id));
            rt.scene.snapshot.characters = chars;
            // 快照序号要往前推，否则 `GET /v1/scene/*` 那头会认为快照过期。
            rt.scene.snapshot.scene_seq += 1;
        } else if req.present {
            // 进场但没给坐标：默认落在原点旁，避免「在场但没位置」。
            let mut chars = rt.scene.snapshot.characters.clone();
            if !chars.iter().any(|c| c.character_id == req.character_id) {
                chars.push(crate::protocol::CharacterState {
                    character_id: req.character_id.clone(),
                    present: true,
                    transform: crate::protocol::Transform {
                        position: Vec3::new(0.0, 0.0, 0.0),
                        yaw: 0.0,
                    },
                    posture: Posture::Standing,
                    seat_id: None,
                    playing_reply_id: None,
                });
                chars.sort_by(|a, b| a.character_id.cmp(&b.character_id));
                rt.scene.snapshot.characters = chars;
                rt.scene.snapshot.scene_seq += 1;
            }
        }

        // 真正改在场标记（`set_present` 只管这个，坐标已经摆好）。
        rt.scene.set_present(&req.character_id, req.present);
        if !req.present {
            // 2026-12-16：调试请出/离场同样清掉该角色的主动注视记录。
            rt.active_look_at.remove(&req.character_id);
            // 离场/请出时同步释放该角色在库里占用的椅子，避免座位永久被锁。
            if let Err(e) = store.release_all_seats_of(&run_id, &req.character_id) {
                tracing::warn!("调试离场释放 {} 座位失败：{e}", req.character_id);
            }
        }
        let _ = store.save_snapshot(&run_id, &rt.scene.snapshot);

        // 玩家走近/走远会改变刹车档位：5 米内就该按「有人听」算。
        let player_near = rt
            .scene
            .character(&req.character_id)
            .map(|c| {
                c.transform
                    .position
                    .horizontal_distance(&rt.scene.snapshot.player.position)
                    <= crate::protocol::HEARING_NEAR_M
            })
            .unwrap_or(false);
        if player_near {
            // 文档给的重开条件之一：玩家走近 → 解除熔断。
            rt.brake.on_player_approached();
        }

        let present_count = rt
            .scene
            .present
            .iter()
            .filter(|(k, p)| k.as_str() != "player" && **p)
            .count();
        drop(store);
        drop(scenes);

        // 槽位按新的人数算，并回写进实例（`/v1/status` 要回显它）。
        let mode = st.switches_now().concurrency_mode;
        let plan = crate::settings::plan_slots(present_count, mode);
        {
            let mut scenes = st.scenes.lock().expect("scenes 锁");
            if let Some(rt) = scenes.get_mut(&run_id) {
                rt.active_slots = plan.active_slots;
            }
        }
        // 2026-12-17：把新槽位同步给适配器（lane1 放行 / 回收）。
        if let Some(adapter) = st.adapter.as_ref() {
            adapter.set_active_slots(plan.active_slots);
        }
        (present_count, plan.active_slots, plan.reason.to_string())
    };

    st.god.push(
        "presence",
        format!(
            "调试：{} {}（在场 AI {} 人，槽位 {}）",
            req.character_id,
            if req.present { "进场" } else { "离场" },
            present_count,
            slots
        ),
        serde_json::json!({
            "characterId": req.character_id,
            "present": req.present,
            "position": req.position,
            "playerPosition": req.player_position,
            "presentAiCount": present_count,
            "activeSlots": slots,
        }),
    );

    Json(PresenceResponse {
        ok: true,
        scene_run_id: run_id,
        character_id: req.character_id,
        present: req.present,
        present_ai_count: present_count,
        active_slots: slots,
        slot_reason: reason,
    })
    .into_response()
}

/// `POST /v1/debug/player-speech` 的请求体。
///
/// ⚠️ 名字叫 `player-speech`，但 `speakerId` 允许填角色 ID：
/// 这样可以模拟「AI 说话」而**不新增一条实现路径**。
///
/// 为什么必须能模拟 AI 说话：3/8/10 句刹车只在 **AI→AI** 这条路上起作用，
/// 只测玩家发言根本走不到刹车。如果为此另写一个 `/v1/debug/ai-speech`
/// 各自拼一套投递链，「调试接口跑通、真实路径不一致」就会变成常态。
/// 让同一个入口带个 `speakerId` 是最省事又不分叉的做法。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerSpeechRequest {
    /// 玩家说的话。必填（空串会被拒：空正文路由出去等于让 AI 对着空气接话）。
    pub text: String,
    /// 谁说的。缺省 `"player"`；填角色 ID 表示「模拟这个 AI 开口」。
    #[serde(default)]
    pub speaker_id: Option<String>,
    /// 说话时的平面坐标 `[x, z]`。不给就用当前玩家位置（AI 说话时用它自己的位置更合理，
    /// 但调试时显式给坐标最清楚）。
    #[serde(default)]
    pub position: Option<[f64; 2]>,
    /// 可选：显式指定听众采样。不给就用现场快照现取（推荐，跟真实路径一致）。
    #[serde(default)]
    pub listeners: Option<Vec<CharacterSample>>,
    /// 指定实例；不给就用最活跃的。
    #[serde(default)]
    pub scene_run_id: Option<String>,
    /// 2026-12-17：AI 定向 @ 的目标（模拟「对某人说」）。缺省=None 普通发言。
    #[serde(default)]
    pub direct_to: Option<String>,
    /// 2026-12-17：原始录音 ID（去重键用；重试沿用它可验证去重）。
    #[serde(default)]
    pub origin_event_id: Option<String>,
    /// 2026-12-17：玩家稳定注视的可见角色（未点名时优先给注视对象）。
    #[serde(default)]
    pub gaze: Option<String>,
    /// 2026-12-17：近期对话对象（未点名时沿用）。
    #[serde(default)]
    pub recent: Option<String>,
}

/// 模拟一段发言：走**完整**的路由→刹车→简报→唤醒链路。
pub async fn debug_player_speech(
    State(st): State<Arc<AppState>>,
    Json(req): Json<PlayerSpeechRequest>,
) -> Response {
    if req.text.trim().is_empty() {
        return bad_request("text 必填；空正文路由出去等于让 AI 对着空气接话");
    }

    let run_id = {
        let scenes = st.scenes.lock().expect("scenes 锁");
        match req
            .scene_run_id
            .clone()
            .or_else(|| active_scene_key(&scenes))
        {
            Some(id) => id,
            None => {
                return fail(
                    StatusCode::CONFLICT,
                    ErrorCode::NotFound,
                    "还没有活跃的花园实例；先 POST /v1/scene/connect",
                );
            }
        }
    };

    let speaker_id = req
        .speaker_id
        .clone()
        .unwrap_or_else(|| "player".to_string());

    let origin = {
        let scenes = st.scenes.lock().expect("scenes 锁");
        let Some(rt) = scenes.get(&run_id) else {
            return fail(
                StatusCode::NOT_FOUND,
                ErrorCode::NotFound,
                format!("实例 {run_id} 未连接"),
            );
        };
        match req.position {
            Some([x, z]) => Vec3::new(x, 0.0, z),
            None => {
                // 说话人不给坐标时：玩家用玩家位置，AI 用它自己在快照里的位置。
                if speaker_id == "player" {
                    rt.scene.player_position()
                } else {
                    rt.scene
                        .character(&speaker_id)
                        .map(|c| c.transform.position)
                        .unwrap_or_else(|| rt.scene.player_position())
                }
            }
        }
    };

    // 记录玩家位置：真实路径里 Unity 会在快照里带上它，调试路径得自己补，
    // 否则刹车档位会按旧位置算，测出来的行为跟真机不一致。
    // ⚠️ 不往 `rt.scene.present` 塞 `"player"`：`present` 表只登记 AI 角色，
    //    混入 `"player"` 会让 `present_ai_count()` 多算 1 人并污染前端 presence 列表。
    if req.position.is_some() && speaker_id == "player" {
        let mut scenes = st.scenes.lock().expect("scenes 锁");
        if let Some(rt) = scenes.get_mut(&run_id) {
            rt.scene.snapshot.player.position = origin;
        }
    }

    let summary = deliver_utterance(
        &st,
        UtteranceInput {
            scene_run_id: run_id.clone(),
            event_id: format!("debug-{}", uuid_like()),
            speaker_id: speaker_id.clone(),
            text: req.text.clone(),
            emotion: None,
            origin,
            listeners: req.listeners,
            action: None,
            expression: None,
            origin_event_id: req.origin_event_id.clone(),
            direct_to: if speaker_id == "player" { None } else { req.direct_to.clone() },
            direct_targets: Vec::new(),
            gaze: req.gaze.clone(),
            recent: req.recent.clone(),
        },
    )
    .await;

    Json(serde_json::json!({
        "ok": true,
        "sceneRunId": run_id,
        "speakerId": speaker_id,
        "text": req.text,
        "origin": { "x": origin.x, "y": origin.y, "z": origin.z },
        "heard": summary.heard,
        "targets": summary.targets,
        "historyOnly": summary.history_only,
        "deduped": summary.deduped,
        "nudged": summary.nudged,
        "brakeBlocked": summary.brake_blocked,
        "unreached": summary.unreached,
        "hint": summary.hint,
        "brakeReason": summary.brake_reason,
        "routeReason": summary.route_reason,
        "allExecute": summary.all_execute,
        "emotion": summary.emotion,
        "modelInvoked": summary.model_invoked,
        "modelTargets": summary.model_targets,
        "modelAllExecute": summary.model_all_execute,
        "modelReason": summary.model_reason,
        "wokeCount": summary.woke_count(),
        "wakes": summary.wakes.iter().map(|(t, r)| r.to_json(t)).collect::<Vec<_>>(),
        "silent": summary.silent(),
    }))
    .into_response()
}

/// 仅本机回环调试使用：为后续拉起的 `speech_input` 子进程切换 `GARDEN_ADDRESSEE_ONNX`。
/// 不写盘、不改正式默认开关；重启进程即恢复默认关闭。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddresseeOnnxDebugRequest {
    pub enabled: bool,
}

pub async fn debug_set_addressee_onnx(
    State(st): State<Arc<AppState>>,
    Json(req): Json<AddresseeOnnxDebugRequest>,
) -> Response {
    crate::models::subprocess::set_addressee_onnx_override(req.enabled);
    // 若 speech_input 已在运行，先释放再按当前开关状态允许重新拉起以吃进新环境变量。
    if let Some(adapter) = st.adapter.as_ref() {
        let was_on = st.switches_now().speech_input;
        adapter.set_role_enabled(crate::models::ModelRole::SpeechInput, false);
        if was_on {
            adapter.set_role_enabled(crate::models::ModelRole::SpeechInput, true);
        }
    }
    Json(serde_json::json!({
        "ok": true,
        "addresseeOnnx": req.enabled,
    }))
    .into_response()
}

/// `GET /v1/debug/timeline?afterMs=N&limit=M` —— 全链路耗时时间线（2026-12-17）。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineQuery {
    #[serde(default)]
    pub after_ms: Option<u64>,
    #[serde(default)]
    pub limit: Option<usize>,
}

pub async fn debug_timeline(
    State(st): State<Arc<AppState>>,
    Query(q): Query<TimelineQuery>,
) -> Response {
    let entries = st.ops.timeline.since(q.after_ms.unwrap_or(0), q.limit.unwrap_or(200).min(1000));
    Json(serde_json::json!({ "ok": true, "entries": entries })).into_response()
}

/// `POST /v1/debug/link-opt` —— 运行期调联调优化开关（独立、可逐项回退；不落盘）。
pub async fn debug_set_link_opt(
    State(st): State<Arc<AppState>>,
    Json(patch): Json<serde_json::Value>,
) -> Response {
    let mut cur = st.ops.opt.lock().unwrap_or_else(|p| p.into_inner());
    let mut obj = serde_json::to_value(&*cur).unwrap_or(serde_json::json!({}));
    if let Some(p) = patch.as_object() {
        if let Some(map) = obj.as_object_mut() {
            for (k, v) in p {
                // 接受 camelCase（对外名）也接受 snake_case（Rust 字段名）：统一转成 serde 的 camelCase。
                let key = to_camel(k);
                map.insert(key, v.clone());
            }
        }
    }
    match serde_json::from_value::<crate::ops::LinkOpt>(obj) {
        Ok(next) => {
            *cur = next.clone();
            Json(serde_json::json!({ "ok": true, "linkOpt": next })).into_response()
        }
        Err(e) => bad_request(format!("linkOpt 更新失败：{e}")),
    }
}

/// 把 snake_case / camelCase 键统一成 lowerCamelCase。
fn to_camel(k: &str) -> String {
    let mut out = String::new();
    let mut upper = false;
    for (i, ch) in k.chars().enumerate() {
        if ch == '_' {
            upper = true;
            continue;
        }
        if upper {
            out.extend(ch.to_uppercase());
            upper = false;
        } else if i == 0 {
            out.extend(ch.to_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

/// `GET /v1/debug/events?after=N&limit=M`
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GodEventsQuery {
    #[serde(default)]
    pub after: Option<u64>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// 拉上帝视角事件流。
///
/// **与各 AI 各自的听觉视图分开**：这里不做任何权限裁剪，全量给出。
/// 理由见 [`crate::god_view`] 的文件头。
pub async fn debug_events(
    State(st): State<Arc<AppState>>,
    Query(q): Query<GodEventsQuery>,
) -> Response {
    let after = q.after.unwrap_or(0);
    // 上限 500：一次拉太多会把调试前端卡住，而调试本来就要按需翻。
    let limit = q.limit.unwrap_or(200).min(500);
    let events = st.god.since(after, limit);
    let (buffered, next_seq) = st.god.stats();
    Json(serde_json::json!({
        "ok": true,
        "events": events,
        "buffered": buffered,
        "nextSeq": next_seq,
        "cursor": events.last().map(|e| e.seq).unwrap_or(after),
    }))
    .into_response()
}

/// `POST /v1/debug/agents` —— 仅回环隔离 QA 用的动态成员卡内存覆盖（不落盘、不改 UC `agents.json`）。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DebugAgentEntry {
    pub id: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DebugAgentsRequest {
    #[serde(default)]
    pub clear: bool,
    #[serde(default)]
    pub members: Vec<DebugAgentEntry>,
}

pub async fn debug_set_agents(
    State(st): State<Arc<AppState>>,
    Json(req): Json<DebugAgentsRequest>,
) -> Response {
    // 2026-12-18：除 RoutePolicy::LoopbackOnly 外，服务端额外强制仅允许无 internal_token 的隔离 QA 实例使用，
    // 正式实例（有 internal_token）一律 403 拒绝覆盖成员卡。
    if !st.internal_token.trim().is_empty() {
        return fail(
            StatusCode::FORBIDDEN,
            ErrorCode::BadRequest,
            "POST /v1/debug/agents 仅允许隔离 QA 实例使用，正式实例拒绝覆盖成员卡",
        );
    }
    let mut guard = st.debug_agents.lock().unwrap_or_else(|p| p.into_inner());
    if req.clear {
        *guard = None;
        return Json(serde_json::json!({ "ok": true, "cleared": true, "count": 0 })).into_response();
    }
    let mut map = std::collections::BTreeMap::new();
    for m in req.members {
        let id = m.id.trim().to_string();
        let name = m.display_name.trim().to_string();
        if !id.is_empty() && !name.is_empty() {
            map.insert(id, name);
        }
    }
    let count = map.len();
    *guard = Some(map);
    Json(serde_json::json!({ "ok": true, "cleared": false, "count": count })).into_response()
}
