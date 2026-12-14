//! 健康检查、四个运行时开关、`/v1/status`。
//!
//! # 为什么 `/healthz` 必须存在且轻
//!
//! `console-supervisor` 靠它判「进程起来了、能接活了」再对外报就绪。
//! 所以它必须：
//! - **不碰锁**（`scenes` / `store` 任何一把被长请求拿着都会让健康检查挂起，
//!   supervisor 于是误判「起不来」并杀进程，症状是随机重启）；
//! - **不碰磁盘**（同理）；
//! - 永远回 200 且 `ok: true`。**不要**在里面加「模型就绪没」之类的判据——
//!   模型默认全关，那种判据会让默认配置永远「不健康」。
//!
//! 模型健康的真实情况放在 `/v1/status` 里，那是给人看的，不是给探针看的。

use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    extract::{ConnectInfo, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};

use crate::settings::SwitchPatch;

use super::state::{fail, AppState};

/// 就绪探针。**无参数、无状态、无锁**。
pub async fn healthz() -> impl IntoResponse {
    Json(serde_json::json!({
        "ok": true,
        "service": "console-garden",
        "version": crate::protocol::ENVELOPE_VERSION,
    }))
}

/// `GET /v1/config/switches` —— 查四个开关。
pub async fn get_switches(State(st): State<Arc<AppState>>) -> Response {
    let s = st.switches_now();
    Json(serde_json::json!({
        "ok": true,
        "switches": s,
        "defaults": crate::settings::Switches::default(),
        // 持久化落在哪，直接告诉调用方，省得去翻文档
        "persistedTo": st.switch_store().path().to_string_lossy(),
    }))
    .into_response()
}

/// `POST /v1/config/switches` —— 只写想改的项，立刻落盘。
///
/// 三个拒收条件，都回 400 而不是静默接受：
/// 1. 请求体不是合法 JSON 对象；
/// 2. 带了拼错的键（`deny_unknown_fields` 会报）；
/// 3. 一项都没写（空补丁）——多半是想改但键名拼错了，回 200 会让人以为生效了。
///
/// # 阶段 B 新增的第四条：局域网不许改 `lanEnabled`
///
/// 已握手的 VR 客户端能改大部分开关，但**不能改 `lanEnabled`**。
/// 理由：这是权限自我扩张 —— 任何一台被放行的机器都能把花园再开放给更多机器。
///
/// ⚠️ 判据是「来自局域网」＋「补丁里点名了 lanEnabled」，两个条件都要。
///    只看来源会把局域网客户端的所有开关改动都拒掉（那不符合需求）；
///    只看补丁会让本机也被误拒。
pub async fn set_switches(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(patch): Json<SwitchPatch>,
) -> Response {
    if patch.is_empty() {
        return fail(
            StatusCode::BAD_REQUEST,
            crate::protocol::ErrorCode::BadRequest,
            "补丁里一项都没写；要改哪个就写哪个，例如 {\"motion\": true}",
        );
    }
    if crate::auth::LanAuth::origin_of(&addr) == crate::auth::Origin::Lan
        && patch.names("lan_enabled")
    {
        return fail(
            StatusCode::FORBIDDEN,
            crate::protocol::ErrorCode::BadRequest,
            "lanEnabled 只能在本机（127.0.0.1）改：允许局域网客户端改它等于让它们\
             把花园再开放给更多机器。请到本机的控制台里改。",
        );
    }
    let mut store = st.switch_store();
    match store.patch(&patch) {
        Ok(next) => {
            let mut body = serde_json::json!({
                "ok": true,
                "switches": next,
            });
            // VR 模式强制锁住 hearingRouting 时，回包里说一句，
            // 免得调用方以为"我发了 false 但它没报错，大概是生效了"。
            if next.vr_mode {
                body["locked"] = serde_json::json!(["hearingRouting"]);
                body["note"] =
                    serde_json::json!("vrMode 开启期间 hearingRouting 强制为 true，不可关闭");
            }
            Json(body).into_response()
        }
        Err(e) => fail(
            StatusCode::BAD_REQUEST,
            crate::protocol::ErrorCode::BadRequest,
            e,
        ),
    }
}

// ---------------------------------------------------------------------------
// 音色双目录（阶段 B）
// ---------------------------------------------------------------------------

/// `GET /v1/config/voices` —— 列两个目录里所有可用音色 + 每角色配置。
pub async fn get_voices(State(st): State<Arc<AppState>>) -> Response {
    let store = st.voices.lock().unwrap_or_else(|p| p.into_inner());
    let (builtin_dir, custom_dir) = store.dirs();
    let list = store.list();
    // 每个角色的**实际会用哪个**也回出来：用户配了 custom 但文件没了时，
    // 只看配置会以为生效了。这里把回退结果一并给出，界面上能直接提示。
    let resolved: Vec<serde_json::Value> = store
        .all_configs()
        .keys()
        .map(|id| {
            let r = store.resolve(id);
            serde_json::json!({
                "characterId": id,
                "resolvedVoiceId": r.voice_id,
                "resolvedMode": r.mode,
                "fellBack": r.fell_back,
                "fallbackReason": r.fallback_reason,
            })
        })
        .collect();
    Json(serde_json::json!({
        "ok": true,
        "voices": list,
        "configs": store.all_configs(),
        "resolved": resolved,
        // 两个目录都告诉调用方，用户好把文件丢进去
        "builtinDir": builtin_dir.to_string_lossy(),
        "customDir": custom_dir.to_string_lossy(),
        "supportedExtensions": crate::voices::VOICE_EXTS,
    }))
    .into_response()
}

/// `POST /v1/config/voices` —— 写某个角色的音色配置。
///
/// 请求体：`{ "characterId": "fish", "config": { "mode": "custom", "voiceId": "mine", "speed": 1.2, "volume": 0.8 } }`
///
/// ⚠️ 语速/音量会被**夹到安全区间**，回包里给的是**夹过的实际值**。
///    不回实际值的话，调用方看到 200 就以为自己要的 99 倍语速生效了。
pub async fn set_voices(
    State(st): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let Some(cid) = body
        .get("characterId")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return fail(
            StatusCode::BAD_REQUEST,
            crate::protocol::ErrorCode::BadRequest,
            "要给 characterId（哪个角色）",
        );
    };
    let Some(cfg_val) = body.get("config") else {
        return fail(
            StatusCode::BAD_REQUEST,
            crate::protocol::ErrorCode::BadRequest,
            "要给 config（{mode, voiceId, speed, volume}）",
        );
    };
    let cfg: crate::voices::VoiceConfig = match serde_json::from_value(cfg_val.clone()) {
        Ok(c) => c,
        Err(e) => {
            return fail(
                StatusCode::BAD_REQUEST,
                crate::protocol::ErrorCode::BadRequest,
                format!(
                "config 形状不对：{e}。要 {{mode: \"builtin\"|\"custom\", voiceId, speed, volume}}"
            ),
            )
        }
    };
    let mut store = st.voices.lock().unwrap_or_else(|p| p.into_inner());
    match store.set_config(cid, cfg) {
        Ok(applied) => {
            let resolved = store.resolve(cid);
            Json(serde_json::json!({
                "ok": true,
                "characterId": cid,
                // 夹过的实际值，不是调用方传进来的原值
                "applied": applied,
                "resolvedVoiceId": resolved.voice_id,
                "fellBack": resolved.fell_back,
                "fallbackReason": resolved.fallback_reason,
            }))
            .into_response()
        }
        Err(e) => fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            crate::protocol::ErrorCode::Internal,
            e,
        ),
    }
}

/// `GET /v1/status` —— 一眼看全。
///
/// 必须回显的四项（任务书点名）：
/// 4 个开关值、在场 AI 数、当前生效槽位数 `activeSlots`、`workspacePath`。
///
/// 这里用 camelCase（`activeSlots` / `workspacePath`）与其余对外协议一致；
/// 任务书里写的是 `active_slots` / `workspacePath`，取两者共同的语义：
/// JSON 字段走 camelCase，与 `protocol.rs` 的 `rename_all` 一致，
/// 免得同一份 API 里两种风格并存。
pub async fn get_status(State(st): State<Arc<AppState>>) -> Response {
    let switches = st.switches_now();
    let plan = st.slot_plan();

    // 每个实例的运行态摘要。多场并行时全列出来，不挑一个——
    // 「挑最活跃的」掩盖了「另一场卡住了」这种事实。
    let (scenes, active_scene) = {
        let mut scenes = st.scenes.lock().expect("scenes 锁");
        // ⚠️ 2026-12-14 修复（猫猫二审 P1-4）：这里原来直接迭代
        //    `rt.scene.present` 与 `rt.calling.keys()` 拼成一个列表，有两个问题：
        //      ① 没跑 `presence_state_of` 的惰性超时 ⇒ 超 30 秒的呼叫永远显示 `calling`，
        //         而且**只有查状态才会发现**，界面上就是个僵尸；
        //      ② 同一角色既 present 又在 calling 时会输出两条，前端按角色索引时
        //         拿到哪条全看顺序。
        //
        //    现在统一走 `presence_state_of`（顺手把过期的清掉），并按角色去重、
        //    present 压过 calling。
        let now = super::call::now_ms();
        let mut list: Vec<serde_json::Value> = Vec::new();
        for rt in scenes.values_mut() {
            // 先把所有角色（在在场的 + 在呼叫的）去重取出来。
            let mut ids: Vec<String> = rt
                .scene
                .present
                .iter()
                .filter(|(_, p)| **p)
                .map(|(k, _)| k.clone())
                .collect();
            for k in rt.calling.keys() {
                if !ids.contains(k) {
                    ids.push(k.clone());
                }
            }
            ids.sort();
            let presence: Vec<serde_json::Value> = ids
                .into_iter()
                .map(|k| {
                    // 这一步会顺手把过期的 calling 清掉（惰性求值）。
                    let state = rt.presence_state_of(&k, now);
                    let label = match state {
                        crate::protocol::PresenceState::Present => "present",
                        crate::protocol::PresenceState::Calling => "calling",
                        crate::protocol::PresenceState::Absent => "absent",
                    };
                    serde_json::json!({ "characterId": k, "state": label })
                })
                // `absent` 不列出来：那是「没人」的意思，列出来等于把空气当角色。
                .filter(|v| v["state"] != "absent")
                .collect();
            list.push(serde_json::json!({
                "sceneRunId": rt.scene.scene_run_id,
                "sceneSeq": rt.scene.snapshot.scene_seq,
                "presentCharacters": rt.scene.present.iter()
                    .filter(|(_, p)| **p)
                    .map(|(k, _)| k.clone())
                    .collect::<Vec<_>>(),
                "activeSlots": rt.active_slots,
                "pendingCommands": rt.pending_commands.len(),
                "brakeCount": rt.brake.count(),
                "brakeLatched": rt.brake.is_latched(),
                "speechQueue": rt.speech.pending(),
                "playing": rt.speech.playing().map(|r| r.reply_id.clone()),
                // 空间位置权威端（阶段 B 二审 P0-2）。前端据此决定沙盘能不能拖坐标。
                "spatialAuthority": rt.scene.authority.as_str(),
                // 三态（阶段 B）：present / calling。已跑过惰性超时，不会有僵尸。
                "presence": presence,
            }));
        }
        let key = super::state::active_scene_key(&scenes);
        (list, key)
    };

    // 模型模块的真实可用性：`配置了 program` **且** `开关开着`。
    // 两项分开报，排障时才知道是「没配」还是「被关了」。
    let model_status: Vec<serde_json::Value> = crate::models::ModelRole::all()
        .into_iter()
        .map(|role| {
            let configured = st.configured_roles.contains(&role);
            let enabled = switches.model_enabled(role);
            serde_json::json!({
                "role": role.as_str(),
                "switch": enabled,
                "configured": configured,
                // 真正能接活的判据
                "available": configured && enabled,
            })
        })
        .collect();

    Json(serde_json::json!({
        "ok": true,
        "service": "console-garden",
        "switches": switches,
        "presentAiCount": plan.present_ai,
        "activeSlots": plan.active_slots,
        "slotReason": plan.reason,
        "workspacePath": st.workspace_path,
        "models": model_status,
        "scenes": scenes,
        "activeSceneRunId": active_scene,
        "godView": {
            "buffered": st.god.stats().0,
            "nextSeq": st.god.stats().1,
        },
        "control": {
            "bindingsFile": st.control.bindings_file().to_string_lossy(),
            "internalTokenPresent": !st.internal_token.trim().is_empty(),
        },
        // 局域网鉴权现状（阶段 B）：让排障能一眼看到"有几个人握手过"。
        // ⚠️ 不回令牌本身：状态接口是高频轮询的，令牌不该出现在任何日志/截图里。
        "lan": {
            "enabled": switches.lan_enabled,
            "boundClients": st.auth.bound_count(),
            "listenHint": if switches.lan_enabled {
                "supervisor 会用 GARDEN_LISTEN_HOST=0.0.0.0 拉起，局域网需先握手取 vrToken"
            } else {
                "仅本机回环"
            },
        },
    }))
    .into_response()
}
