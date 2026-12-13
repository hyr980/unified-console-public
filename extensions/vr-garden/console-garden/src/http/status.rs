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

use std::sync::Arc;

use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};

use crate::settings::SwitchPatch;

use super::state::{AppState, fail};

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
pub async fn set_switches(
    State(st): State<Arc<AppState>>,
    Json(patch): Json<SwitchPatch>,
) -> Response {
    if patch.is_empty() {
        return fail(
            StatusCode::BAD_REQUEST,
            crate::protocol::ErrorCode::BadRequest,
            "补丁里一项都没写；要改哪个就写哪个，例如 {\"motion\": true}",
        );
    }
    let mut store = st.switch_store();
    match store.patch(&patch) {
        Ok(next) => Json(serde_json::json!({
            "ok": true,
            "switches": next,
        }))
        .into_response(),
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
        let scenes = st.scenes.lock().expect("scenes 锁");
        let list: Vec<serde_json::Value> = scenes
            .values()
            .map(|rt| {
                serde_json::json!({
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
                })
            })
            .collect();
        (list, super::state::active_scene_key(&scenes))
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
    }))
    .into_response()
}
