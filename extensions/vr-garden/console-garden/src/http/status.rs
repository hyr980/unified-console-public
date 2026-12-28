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
    let old_switches = store.get();
    let patched = store.patch(&patch);
    // ⚠️ 2026-12-17：必须在调用 st.sync_active_slots() 前放掉 switches 锁 ——
    // sync 内部会 st.slot_plan() → switches_now() 再拿同一把 std::sync::Mutex（不可重入）。
    // 实撞：握锁调它会和 lan_auth 等进程内测试一起永久卡死。
    drop(store);
    match patched {
        Ok(next) => {
            // 2026-12-17：运行期开关热生效——把「关掉」的角色立刻通知适配器回收子进程，
            // 「打开」的角色把监管表从 Disabled 恢复为可拉起。
            // 必须在 patch 成功后逐个比对旧值（只看哪些角色真的翻转了）。
            if let Some(adapter) = st.adapter.as_ref() {
                for role in crate::models::ModelRole::all() {
                    let was = old_switches.model_enabled(role);
                    let now = next.model_enabled(role);
                    if was != now {
                        adapter.set_role_enabled(role, now);
                        tracing::info!(
                            "开关 {}: {} → {}（适配器已同步）",
                            role.as_str(), was, now
                        );
                    }
                    // VR 模式开启期间：刚打开的角色或 vrMode 从关→开时，后台预热拉起 worker。
                    if next.vr_mode && now && (!was || !old_switches.vr_mode) && st.configured_roles.contains(&role) {
                        let a = adapter.clone();
                        tokio::task::spawn_blocking(move || a.prewarm_role(role));
                    }
                }
            }
            // 2026-12-17：并发开关切换要同步到适配器（lane1 放行 / 回收）。
            st.sync_active_slots();
            if old_switches.concurrency_mode != next.concurrency_mode {
                tracing::info!(
                    "concurrencyMode: {} → {}（activeSlots={}）",
                    old_switches.concurrency_mode,
                    next.concurrency_mode,
                    st.slot_plan().active_slots
                );
            }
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
            // 2026-12-16（任务 3.2）：未开 VR 模式时**不开放局域网端口**（只绑 127.0.0.1）。
            // 局域网监听是启动期绑定：改开关只落偏好，须由控制面平滑重启后生效；
            // vrMode=false 时即使 lanEnabled=true 也只会绑回环，这里如实告知。
            if next.lan_enabled && !next.vr_mode {
                body["lanNote"] = serde_json::json!(
                    "vrMode 关闭期间不开放局域网端口：即使 lanEnabled=true，重启后也只绑本机 127.0.0.1；需要局域网连接请先开启 vrMode 再平滑重启。"
                );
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
                // 2026-12-16：各角色当前主动注视记录（角色 id → 目标；用于排障/测试）。
                "activeLookAt": rt.active_look_at,
            }));
        }
        let key = super::state::active_scene_key(&scenes);
        (list, key)
    };

    // 模型模块的真实可用性：`配置了 program` **且** `开关开着`。
    // 两项分开报，排障时才知道是「没配」还是「被关了」。
    //
    // 2026-12-17：并发模式下多报一个 `lanes` 数组（已拉起的车道号），
    // 让前端/排障能确认第二套生成核真的起来了（不只是槽位数字变了）。
    let lanes_now: Vec<(crate::models::ModelRole, u8)> = st
        .adapter
        .as_ref()
        .map(|a| a.lanes_status())
        .unwrap_or_default();
    let model_status: Vec<serde_json::Value> = crate::models::ModelRole::all()
        .into_iter()
        .map(|role| {
            let configured = st.configured_roles.contains(&role);
            let enabled = switches.model_enabled(role);
            let lanes: Vec<u8> = lanes_now
                .iter()
                .filter(|(r, _)| *r == role)
                .map(|(_, l)| *l)
                .collect();
            serde_json::json!({
                "role": role.as_str(),
                "switch": enabled,
                "configured": configured,
                // 真正能接活的判据
                "available": configured && enabled,
                // 2026-12-17：已拉起的车道（0=主套；1=并发第二套，首次请求时懒拉起）
                "lanes": lanes,
            })
        })
        .collect();

    // 有序步骤序列状态（2026-12-16）：按角色列当前这一轮的进度/中止原因（先算出来，不进 json! 宏）。
    let step_sequences: serde_json::Value = {
        let ctxs = st.step_ctx.lock().unwrap_or_else(|p| p.into_inner());
        let mut m = serde_json::Map::new();
        for ((rid, ch), ctx) in ctxs.iter() {
            if let Some(active) = active_scene.as_ref() {
                if rid != active {
                    continue;
                }
            }
            m.insert(
                ch.clone(),
                serde_json::json!({
                    "requestId": ctx.request_id,
                    "totalSteps": ctx.total_steps,
                    "startedThrough": ctx.started_through,
                    "remaining": ctx.remaining.len(),
                    "inflight": ctx.inflight.len(),
                    "aborted": ctx.aborted,
                    "abortReason": ctx.abort_reason,
                    "outcomes": ctx.outcomes,
                }),
            );
        }
        serde_json::Value::Object(m)
    };
    let model_names = st.members.lock().unwrap_or_else(|p| p.into_inner()).all();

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
        // 成员卡 ↔ Unity 模型名（2026-12-16）：agentId → 场景模型名，动态配置。
        "modelNames": model_names,
        // 有序步骤序列状态（2026-12-16）：按角色列当前这一轮的进度/中止原因。
        "stepSequences": step_sequences,
        // 局域网鉴权现状（阶段 B）：让排障能一眼看到"有几个人握手过"。
        // ⚠️ 不回令牌本身：状态接口是高频轮询的，令牌不该出现在任何日志/截图里。
        "lan": {
            "enabled": switches.lan_enabled,
            "boundClients": st.auth.bound_count(),
            "listenHint": if switches.vr_mode && switches.lan_enabled {
                "VR 模式已开且 lanEnabled=true：supervisor 会用 GARDEN_LISTEN_HOST=0.0.0.0 拉起，局域网需先握手取 vrToken"
            } else if switches.lan_enabled && !switches.vr_mode {
                "vrMode 关闭时即使 lanEnabled=true 也只绑本机 127.0.0.1（需先开启 VR 模式并重启才开放局域网）"
            } else {
                "仅本机回环"
            },
        },
    }))
    .into_response()
}

/// `GET /v1/sandbox/state` —— 本机 2D 沙盘前端的结构化快照（仅回环）。
///
/// 与 `POST /v1/read(map)`（给 AI 看的 1024px PNG）互补：桌面端直接消费结构化
/// 几何与实时坐标，在前端画布上 1:1 渲染并与 AI 视角完全同源。
pub async fn get_sandbox_state(State(st): State<Arc<AppState>>) -> Response {
    let map = crate::map_render::load_scene_map(&st.data_dir);
    let map_source = match map.source {
        crate::map_render::MapSource::Builtin => "builtin",
        crate::map_render::MapSource::File => "file",
    };

    let garden_bindings: Vec<serde_json::Value> = st
        .control
        .load_bindings()
        .into_iter()
        .filter(|b| b.purpose == crate::wake_bridge::GARDEN_PURPOSE)
        .map(|b| {
            serde_json::json!({
                "agentId": b.agent_id,
                "sessionId": b.session_id,
                "workspace": b.workspace,
                "host": b.host,
            })
        })
        .collect();

    let now = super::call::now_ms();
    let (active_run_id, authority, snapshot, presence) = {
        let mut scenes = st.scenes.lock().expect("scenes 锁");
        let Some(run_id) = super::state::active_scene_key(&scenes) else {
            return Json(serde_json::json!({
                "ok": true,
                "activeSceneRunId": serde_json::Value::Null,
                "spatialAuthority": serde_json::Value::Null,
                "map": {
                    "source": map_source,
                    "bounds": map.bounds,
                    "walkable": map.walkable,
                    "obstacles": map.obstacles,
                    "landmarks": map.landmarks,
                    "seats": map.seats,
                    "spots": map.spots,
                    "board": map.board,
                    "islandPolygon": map.island_polygon,
                    "walkablePolygon": map.walkable_polygon,
                    "zones": map.zones,
                    "paths": map.paths,
                    "trees": map.trees,
                    "bushes": map.bushes,
                    "rocks": map.rocks,
                    "lights": map.lights,
                    "benches": map.benches,
                    "navMesh": map.nav_mesh,
                },
                "snapshot": serde_json::Value::Null,
                "presence": [],
                "seatOccupants": {},
                "board": {
                    "summary": "",
                    "svg": "",
                    "hasImage": false,
                    "hasPreviewImage": false,
                    "hasTexture": false,
                },
                "cards": serde_json::Value::Null,
                "gardenBindings": garden_bindings,
            }))
            .into_response();
        };

        let rt = scenes.get_mut(&run_id).expect("刚取过 key");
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
                let state = rt.presence_state_of(&k, now);
                let label = match state {
                    crate::protocol::PresenceState::Present => "present",
                    crate::protocol::PresenceState::Calling => "calling",
                    crate::protocol::PresenceState::Absent => "absent",
                };
                serde_json::json!({ "characterId": k, "state": label })
            })
            .filter(|v| v["state"] != "absent")
            .collect();

        (
            run_id,
            rt.scene.authority.as_str().to_string(),
            rt.scene.snapshot.clone(),
            presence,
        )
    };

    let (seat_occupants, board_json, cards_view, started_first_ai) = {
        let store = st.store.lock().expect("store 锁");
        let occ_rows = store.all_seats(&active_run_id).unwrap_or_default();
        let seat_map: serde_json::Map<String, serde_json::Value> = occ_rows
            .iter()
            .map(|(seat_id, who)| (seat_id.clone(), serde_json::Value::String(who.clone())))
            .collect();

        let board_json = {
            // 2026-12-19 复审修复：在同一次 store 锁里先读格式与贴图，避免两条查询之间被写请求穿插
            // 造成「hasTexture 与 svg 来自不同版本」的短暂不一致。
            let texture = store.load_board_texture(&active_run_id).ok().flatten();
            let has_texture = texture.is_some();
            match store.load_board(&active_run_id) {
                Ok(Some((summary, svg, image))) => serde_json::json!({
                    "summary": summary,
                    "svg": svg,
                    "hasImage": image.is_some(),
                    "hasPreviewImage": image.is_some(),
                    "hasTexture": has_texture,
                    "image": image.map(|(data, mime_type)| serde_json::json!({
                        "data": data,
                        "mimeType": mime_type,
                    })),
                }),
                _ => serde_json::json!({
                    "summary": "",
                    "svg": "",
                    "hasImage": false,
                    "hasPreviewImage": false,
                    "hasTexture": has_texture,
                    "image": serde_json::Value::Null,
                }),
            }
        };

        let seat_rows: Vec<(String, Option<String>)> = crate::cards::SEAT_IDS
            .iter()
            .map(|seat_id| {
                let who = store.seat_occupant(&active_run_id, seat_id).ok().flatten();
                ((*seat_id).to_string(), who)
            })
            .collect();

        let mut cards = st.cards.lock().expect("cards 锁");
        let table = cards
            .entry(active_run_id.clone())
            .or_insert_with(|| {
                store
                    .load_card_table(&active_run_id)
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| crate::cards::CardTable::new(active_run_id.clone()))
            });
        let mut started_first_ai: Option<String> = None;
        if table.try_start_at(&seat_rows, now) {
            let _ = store.save_card_table(&active_run_id, table);
            if let Some(first) = table.turn_id() {
                if first != "player" {
                    started_first_ai = Some(first.to_string());
                }
            }
        }
        // 只暴露玩家视角，绝不向前端透出 AI 手牌。
        let view = table.view_for("player", now);
        (seat_map, board_json, view, started_first_ai)
    };

    if let Some(first) = started_first_ai {
        let st2 = st.clone();
        let run2 = active_run_id.clone();
        tokio::spawn(async move {
            super::tools::wake_card_turn(st2, &run2, &first, "三人已入座牌桌，自动发牌开始叫地主").await;
        });
    }

    Json(serde_json::json!({
        "ok": true,
        "activeSceneRunId": active_run_id,
        "spatialAuthority": authority,
        "map": {
            "source": map_source,
            "bounds": map.bounds,
            "walkable": map.walkable,
            "obstacles": map.obstacles,
            "landmarks": map.landmarks,
            "seats": map.seats,
            "spots": map.spots,
            "board": map.board,
            "islandPolygon": map.island_polygon,
            "walkablePolygon": map.walkable_polygon,
            "zones": map.zones,
            "paths": map.paths,
            "trees": map.trees,
            "bushes": map.bushes,
            "rocks": map.rocks,
            "lights": map.lights,
            "benches": map.benches,
            "navMesh": map.nav_mesh,
        },
        "snapshot": snapshot,
        "presence": presence,
        "seatOccupants": seat_occupants,
        "board": board_json,
        "cards": cards_view,
        "gardenBindings": garden_bindings,
    }))
    .into_response()
}
