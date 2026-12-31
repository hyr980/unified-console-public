//! 花园连接、现场事件、指令长轮询。
//!
//! 事件处理分三段，原因是模型推理是异步的，而 DB 和内存状态要用 std 锁：
//! 1. **持锁段**：校验、去重落库（事务）、应用位置更新、挑出需要转写（或直通）的录音。
//! 2. **释放锁**：调模型转写 / 走投递链路。**绝不持锁 await**，否则会把整个服务堵死。
//! 3. **重新持锁**：把结果落到实例状态（刹车计数等）。
//!
//! # 与改造前的差别
//!
//! 删掉了两条「等宿主来拉」的路径（原 `push_host_event` / `host_streams` /
//! 事务里预写 `host_history` 那整套）。现在发言一律走
//! [`crate::utterance::deliver_utterance`]：路由 → 刹车 → 简报 →
//! `purpose="garden"` 唤醒。于是这个文件里**不再有**：
//! - `AfterCommit::Immediate` 分支里的 `push_host_event` 调用；
//! - `deliver_utterance`（原版，往 `host_streams` 塞）；
//! - `persist_stream_event`（把内存副本同步进 `host_history`）。
//!
//! `Touch` / `Presence` 这类事件仍然要通知其他角色，但它们现在也走唤醒，
//! 不再是「塞进内存流等宿主来拉」。

use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    extract::{ConnectInfo, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};

use crate::protocol::{
    BoardInfo, CommandStatus, ErrorCode, SceneConnectRequest, SceneConnectResponse, SceneEventBatch,
    SceneEventBody, Transform, Vec3,
};
use crate::scene::SceneInstance;
use crate::store::StoreError;
use crate::utterance::UtteranceInput;

use super::asr::{transcribe_one, PendingUtterance};
use super::state::{bad_request, fail, uuid_like, AfterQuery, AppState, SceneRuntime};

/// 事务提交后还要处理的后续动作。
enum AfterCommit {
    /// 要转写（或直接投递）的录音：不持锁处理。
    Utterance(PendingUtterance),
    /// 其余事件：持锁按顺序处理。
    Immediate(SceneEventBody),
}

/// 当前槽位数。新实例按「此刻的开关 + 在场数」分配。
fn slots_now(st: &Arc<AppState>) -> usize {
    st.slot_plan().active_slots
}

pub async fn scene_connect(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(req): Json<SceneConnectRequest>,
) -> Response {
    let player = req.player.unwrap_or(Transform {
        position: Vec3::new(0.0, 0.0, 0.0),
        yaw: 0.0,
    });

    let is_lan = crate::auth::LanAuth::origin_of(&addr) == crate::auth::Origin::Lan;
    let slots = slots_now(&st);

    // ── 局域网：先做**独占绑定**（阶段 B 二审 P0-3）────────────────────
    //
    // ⚠️ 这一步必须在建实例之前：绑定失败就不该有副作用（不该顺手开出一个
    //    新花园实例然后告诉对方"你不能用"）。而且令牌是绑到具体 sceneRunId 上的，
    //    所以先定实例、再绑令牌的顺序不能反。
    //
    // 本机回环不参与独占：本机是"操作者自己"，不该被一台头显挡住。
    let lan_token_need: Option<std::net::IpAddr> = if is_lan { Some(addr.ip()) } else { None };

    let mut scenes = st.scenes.lock().expect("scenes 锁");
    let store = st.store.lock().expect("store 锁");

    // ── ① 显式给了 sceneRunId：按重连处理 ────────────────────────────
    if let Some(run_id) = req.scene_run_id.as_deref() {
        if scenes.contains_key(run_id) {
            let cursor = store.counter(run_id, "command").unwrap_or(0);
            let rt = scenes.get_mut(run_id).expect("刚查过");
            rt.prune_expired_commands_with_store(run_id, &store, now_ms());
            let pending_ids: Vec<String> =
                rt.pending_commands.iter().map(|c| c.id.clone()).collect();
            let snapshot = rt.scene.snapshot.clone();
            let board = board_info_of(&store, run_id);
            drop(scenes);
            drop(store);
            // 已存在实例：把令牌绑到它上面（重连换发）。占用者检查在这里做。
            let vr_token = match lan_token_need {
                None => None,
                Some(ip) => {
                    match st.auth.bind_exclusive(ip, run_id, now_ms()) {
                        crate::auth::BindOutcome::RngError(e) => {
                            return fail(StatusCode::INTERNAL_SERVER_ERROR, ErrorCode::Internal, e);
                        }
                        crate::auth::BindOutcome::Bound(t) => Some(t),
                        crate::auth::BindOutcome::OccupiedBy(holder) => {
                            return occupied_response(run_id, holder, ip)
                        }
                    }
                }
            };
            // 局域网 VR 重连 ⇒ 权威切回 VR。
            if vr_token.is_some() {
                set_authority(&st, run_id, crate::scene::SpatialAuthority::Vr);
            }
            return Json(SceneConnectResponse {
                scene_run_id: run_id.to_string(),
                resumed: true,
                snapshot,
                cursor,
                pending_command_ids: pending_ids,
                vr_token,
                model_names: st.members.lock().unwrap_or_else(|p| p.into_inner()).all(),
                board,
            })
            .into_response();
        }

        // 进程重启过：从持久化重建，指令和游标都从库里捞。
        if let Some(mut snap) = store.load_snapshot(run_id).unwrap_or(None) {
            let mut rt = SceneRuntime::new(
                SceneInstance::from_snapshot(run_id, snap.clone()),
                st.limits.speech_queue,
                slots,
            );
            // 2026-12-16：旧存档里可能还留着热改绑前的兜底模型名（新版本才会清理），
            // 重启恢复时按当前映射立即再清一遍，保证沙盘不因为重启短暂复活幽灵。
            // seq=2168 第 1 项：重启恢复时按 sceneRunId 恢复随机唤醒计时与滚动计数（不重置）。
            match store.load_random_wake_state(run_id) {
                Ok(Some(saved_rw)) => {
                    tracing::info!(
                        "重启恢复随机唤醒状态：scene={run_id} next_due_ms={} recent_wakes={}",
                        saved_rw.next_due_ms,
                        saved_rw.recent_wakes_ms.len()
                    );
                    rt.random_wake = saved_rw;
                }
                Ok(None) => {
                    if let Err(e) = store.save_random_wake_state(run_id, &rt.random_wake) {
                        tracing::warn!("重启恢复初始化随机唤醒状态落盘失败：{e}");
                    }
                }
                Err(e) => tracing::warn!("读取随机唤醒状态失败（沿用新初始化）：{e}"),
            }
            let restore_models = st.members.lock().unwrap_or_else(|p| p.into_inner()).all();
            let pruned = rt.scene.prune_stale_model_aliases(&restore_models, true);
            if !pruned.is_empty() {
                snap = rt.scene.snapshot.clone();
                if let Err(e) = store.save_snapshot(run_id, &snap) {
                    tracing::warn!("重启恢复清理旧别名后回写快照失败：{e}");
                }
                tracing::info!("重启恢复实例 {run_id}：清理旧兜底模型名残留 {}", pruned.join(", "));
            }
            let mut pending_ids = Vec::new();
            rt.apply_command_limits(&st.limits);
            let restore_now = now_ms();
            match store.pending_commands(run_id) {
                Ok(pending) => {
                    for (id, reply_id, json) in pending {
                        match serde_json::from_str::<crate::protocol::SceneCommand>(&json) {
                            Ok(cmd) => {
                                let ts = chrono::DateTime::parse_from_rfc3339(&cmd.time)
                                    .ok()
                                    .map(|dt| dt.timestamp_millis().max(0) as u64);
                                if let Some(enq) = ts {
                                    if rt.pending_command_ttl_ms > 0
                                        && restore_now.saturating_sub(enq)
                                            >= rt.pending_command_ttl_ms
                                    {
                                        if let Err(e) =
                                            store.set_command_status(run_id, &cmd.id, "expired")
                                        {
                                            tracing::warn!(
                                                "重启恢复过期指令 {} 落库失败：{e}",
                                                cmd.id
                                            );
                                        }
                                        continue;
                                    }
                                    rt.pending_command_times.insert(cmd.id.clone(), enq);
                                }
                                pending_ids.push(cmd.id.clone());
                                rt.pending_commands.push(cmd);
                            }
                            Err(e) => {
                                tracing::warn!("指令 {id}（reply {reply_id:?}）反序列化失败：{e}");
                            }
                        }
                    }
                }
                Err(e) => tracing::error!("读挂起指令失败：{e}"),
            }
            let cursor = store.counter(run_id, "command").unwrap_or(0);
            // ⚠️ 2026-12-15 评审 H1 修：**先独占绑定，再写 scenes/store**。
            //    原实现先把重建实例 insert 进 scenes，再 bind_exclusive；
            //    绑定被拒时（占用者不是自己）这个实例已经留在内存里 —— 白造了孤儿实例。
            let vr_token = match lan_token_need {
                None => None,
                Some(ip) => match st.auth.bind_exclusive(ip, run_id, now_ms()) {
                    crate::auth::BindOutcome::RngError(e) => {
                        drop(scenes);
                        drop(store);
                        return fail(StatusCode::INTERNAL_SERVER_ERROR, ErrorCode::Internal, e);
                    }
                    crate::auth::BindOutcome::Bound(t) => Some(t),
                    crate::auth::BindOutcome::OccupiedBy(holder) => {
                        drop(scenes);
                        drop(store);
                        return occupied_response(run_id, holder, ip);
                    }
                },
            };
            scenes.insert(run_id.to_string(), rt);
            let board = board_info_of(&store, run_id);
            drop(scenes);
            drop(store);
            // 进程重启后 VR 重新连上 ⇒ 权威切回 VR（快照里那批人还在原地）。
            if vr_token.is_some() {
                set_authority(&st, run_id, crate::scene::SpatialAuthority::Vr);
            }
            return Json(SceneConnectResponse {
                scene_run_id: run_id.to_string(),
                resumed: true,
                snapshot: snap,
                cursor,
                pending_command_ids: pending_ids,
                vr_token,
                model_names: st.members.lock().unwrap_or_else(|p| p.into_inner()).all(),
                board,
            })
            .into_response();
        }
    }

    // ── ② 没给 sceneRunId：尝试**无缝接管**已有含在场角色的沙盘实例 ──
    //
    // ⚠️ 2026-12-14 修复（猫猫二审 P0-2）：原来这里无条件 `SceneInstance::new`
    //    新建一个空实例，把 2D 沙盘里已经进场的角色丢在旧实例里。
    //    表现是：在沙盘里摆好三个人、戴上头显一进 —— 全没了，像被清了场。
    //
    //    现在的规则：已有活跃实例里**有在场角色** ⇒ 接管它，
    //    原样返回坐标与姿势（不清空不重置）。否则才新开空花园。
    //
    // 2026-12-16：本机回环 Unity（「连接 UC」/调试联调）同样支持接管。
    //    改之前只有局域网 VR 走这条分支，回环不带 sceneRunId 会新开空实例，
    //    沙盘里已经 enter 的角色到了新实例全都不在场。回环是操作者自己，
    //    **不占令牌、不切空间权威**（2D 沙盘仍可操作），也只有在请求里显式
    //    给了 player 落点时才更新，避免把沙盘里玩家拽回原点。
    if let Some(active_key) = pick_takeover_candidate(&scenes) {
        if let Some(ip) = lan_token_need {
            // —— 局域网 VR：按独占绑定流程接管（原逻辑不变）——
            // ⚠️ 2026-12-15 评审 H1 修：**先独占绑定，成功后才改 player/authority**。
            //    原实现先改写活跃实例的 `snapshot.player` 与 `authority`、克隆快照，再
            //    bind_exclusive；当已有头显占位、另一台局域网设备发起 connect 时，即便最终
            //    返回 403，真实玩家坐标已被篡改、空间权威已被切走。绑定检查必须在任何
            //    状态修改之前。
            let vr_token = match st.auth.bind_exclusive(ip, &active_key, now_ms()) {
                crate::auth::BindOutcome::RngError(e) => {
                    drop(scenes);
                    drop(store);
                    return fail(StatusCode::INTERNAL_SERVER_ERROR, ErrorCode::Internal, e);
                }
                crate::auth::BindOutcome::Bound(t) => t,
                crate::auth::BindOutcome::OccupiedBy(holder) => {
                    drop(scenes);
                    drop(store);
                    return occupied_response(&active_key, holder, ip);
                }
            };
            // ⚠️ 顺序：**先**把玩家落点换成 VR 报的，**再**克隆快照回给调用方。
            //    反过来的话回包里给的是接管**前**的玩家位置，
            //    而 Unity 那边会以为自己站在旧点 —— 表现是"一进 VR 人就偏了几米"。
            //    （2026-12-14 二审实测抓到：先克隆后改，回包 player.x 还是 0.0。）
            if let Some(rt) = scenes.get_mut(&active_key) {
                rt.scene.snapshot.player = player;
                rt.scene.authority = crate::scene::SpatialAuthority::Vr;
            }
            let snapshot = scenes
                .get(&active_key)
                .map(|rt| rt.scene.snapshot.clone())
                .unwrap_or(crate::protocol::SceneSnapshot {
                    scene_seq: 0,
                    player,
                    characters: Vec::new(),
                });
            let cursor = store.counter(&active_key, "command").unwrap_or(0);
            let pending_ids: Vec<String> = scenes
                .get(&active_key)
                .map(|rt| rt.pending_commands.iter().map(|c| c.id.clone()).collect())
                .unwrap_or_default();
            let board = board_info_of(&store, &active_key);
            drop(scenes);
            drop(store);
            let present: Vec<String> = snapshot
                .characters
                .iter()
                .filter(|c| c.present)
                .map(|c| c.character_id.clone())
                .collect();
            st.god.push(
                "presence",
                format!(
                    "VR 接管沙盘实例 {active_key}（保留 {} 名在场角色：{}）",
                    present.len(),
                    present.join("、")
                ),
                serde_json::json!({
                    "sceneRunId": active_key,
                    "takeover": true,
                    "present": present,
                    "authority": "vr",
                }),
            );
            tracing::info!(
                "VR {} 无缝接管实例 {active_key}：玩家落点已更新，{} 名在场角色原样保留",
                ip,
                present.len()
            );
            return Json(SceneConnectResponse {
                scene_run_id: active_key,
                resumed: true,
                snapshot,
                cursor,
                pending_command_ids: pending_ids,
                vr_token: Some(vr_token),
                model_names: st.members.lock().unwrap_or_else(|p| p.into_inner()).all(),
                board,
            })
            .into_response();
        }

        // —— 本机回环：复用同一实例，不占令牌、不切空间权威 ——
        // 玩家落点只在显式携带时更新；未带时保留沙盘里现有的玩家位置。
        if req.player.is_some() {
            if let Some(rt) = scenes.get_mut(&active_key) {
                rt.scene.snapshot.player = player;
            }
        }
        let snapshot = scenes
            .get(&active_key)
            .map(|rt| rt.scene.snapshot.clone())
            .unwrap_or(crate::protocol::SceneSnapshot {
                scene_seq: 0,
                player,
                characters: Vec::new(),
            });
        let cursor = store.counter(&active_key, "command").unwrap_or(0);
        let pending_ids: Vec<String> = scenes
            .get(&active_key)
            .map(|rt| rt.pending_commands.iter().map(|c| c.id.clone()).collect())
            .unwrap_or_default();
        let authority_now = scenes
            .get(&active_key)
            .map(|rt| rt.scene.authority.as_str().to_string())
            .unwrap_or_else(|| "sandbox".to_string());
        let board = board_info_of(&store, &active_key);
        drop(scenes);
        drop(store);
        let present: Vec<String> = snapshot
            .characters
            .iter()
            .filter(|c| c.present)
            .map(|c| c.character_id.clone())
            .collect();
        st.god.push(
            "presence",
            format!(
                "本机 Unity 接管沙盘实例 {active_key}（保留 {} 名在场角色：{}）",
                present.len(),
                present.join("、")
            ),
            serde_json::json!({
                "sceneRunId": active_key,
                "takeover": true,
                "present": present,
                "authority": authority_now,
                "loopback": true,
            }),
        );
        tracing::info!(
            "本机回环无缝接管实例 {active_key}：{} 名在场角色原样保留（权威保持 {authority_now}）",
            present.len()
        );
        return Json(SceneConnectResponse {
            scene_run_id: active_key,
            resumed: true,
            snapshot,
            cursor,
            pending_command_ids: pending_ids,
            vr_token: None,
            model_names: st.members.lock().unwrap_or_else(|p| p.into_inner()).all(),
            board,
        })
        .into_response();
    }

    // ── ③ 真的新开一个实例 ────────────────────────────────────────────
    // M8-P3-1：限制活跃实例数量与每分钟创建频率（不删除任何现有实例）。
    if st.limits.max_scenes > 0 && scenes.len() >= st.limits.max_scenes {
        drop(scenes);
        drop(store);
        return fail(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Busy,
            format!(
                "活跃花园实例数量已达上限（{}），拒绝新建（现有实例保留不变）",
                st.limits.max_scenes
            ),
        );
    }
    let create_now = now_ms();
    if st.limits.max_scene_creates_per_minute > 0 {
        let mut times = st
            .scene_create_times
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let cutoff = create_now.saturating_sub(60_000);
        while times.front().is_some_and(|&ts| ts < cutoff) {
            times.pop_front();
        }
        if times.len() >= st.limits.max_scene_creates_per_minute {
            drop(times);
            drop(scenes);
            drop(store);
            return fail(
                StatusCode::TOO_MANY_REQUESTS,
                ErrorCode::Busy,
                format!(
                    "花园实例创建过于频繁（上限 {}/分钟），请稍后重试",
                    st.limits.max_scene_creates_per_minute
                ),
            );
        }
    }
    let run_id = format!("garden-{}", uuid_like());
    let scene = SceneInstance::new(&run_id, player);
    let snapshot = scene.snapshot.clone();
    // ⚠️ 2026-12-15 评审 H1 修：**先独占绑定，再写库、插内存**。
    //    原实现先 save_snapshot 写库、scenes.insert、写上帝视角事件，最后才 bind_exclusive；
    //    被拒时既不清内存也不回滚 SQLite，反复请求会留下大量孤儿实例。
    let vr_token = match lan_token_need {
        None => None,
        Some(ip) => match st.auth.bind_exclusive(ip, &run_id, now_ms()) {
            crate::auth::BindOutcome::RngError(e) => {
                drop(scenes);
                drop(store);
                return fail(StatusCode::INTERNAL_SERVER_ERROR, ErrorCode::Internal, e);
            }
            crate::auth::BindOutcome::Bound(t) => Some(t),
            crate::auth::BindOutcome::OccupiedBy(holder) => {
                drop(scenes);
                drop(store);
                return occupied_response(&run_id, holder, ip);
            }
        },
    };
    if let Err(e) = store.save_snapshot(&run_id, &snapshot) {
        // 首建快照失败就别把实例塞进内存，免得后面一直拿空状态跑。
        // 同时把刚刚绑定的令牌放掉——不能让一个没建成的新实例把某台 IP 的独占占住。
        drop(scenes);
        drop(store);
        if let Some(ip) = lan_token_need {
            st.auth.unbind(&ip);
        }
        return fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            format!("建实例时写快照失败：{e}"),
        );
    }
    scenes.insert(
        run_id.clone(),
        {
            let mut rt = SceneRuntime::new(scene, st.limits.speech_queue, slots);
            rt.apply_command_limits(&st.limits);
            if st.limits.max_scene_creates_per_minute > 0 {
                let mut times = st
                    .scene_create_times
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                times.push_back(create_now);
            }
            if let Err(e) = store.save_random_wake_state(&run_id, &rt.random_wake) {
                tracing::warn!("新开花园实例保存初始随机唤醒状态失败：{e}");
            }
            rt
        },
    );
    drop(scenes);
    drop(store);

    st.god.push(
        "presence",
        format!("新开花园实例 {run_id}（槽位 {slots}）"),
        serde_json::json!({ "sceneRunId": run_id, "activeSlots": slots }),
    );

    // 新开实例且是 VR 连的 ⇒ 权威就是 VR（沙盘那边还没人）。
    if vr_token.is_some() {
        set_authority(&st, &run_id, crate::scene::SpatialAuthority::Vr);
    }
    // 2026-12-17：新实例建好后按当下在场数同步一次槽位给适配器。
    st.sync_active_slots();
    Json(SceneConnectResponse {
        scene_run_id: run_id,
        resumed: false,
        snapshot,
        cursor: 0,
        pending_command_ids: vec![],
        vr_token,
        model_names: st.members.lock().unwrap_or_else(|p| p.into_inner()).all(),
        board: None,
    })
    .into_response()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 读画板当前贴图信息（2026-12-19 加）。没有画板或没有渲染贴图时返回 None。
fn board_info_of(store: &crate::store::Store, run_id: &str) -> Option<BoardInfo> {
    store
        .load_board_texture(run_id)
        .ok()
        .flatten()
        .map(|(asset_id, revision)| BoardInfo {
            asset_id,
            revision,
        })
}

/// 切某个实例的空间权威端。实例不在就静默跳过（刚被别的路径删掉的话）。
fn set_authority(
    st: &Arc<AppState>,
    run_id: &str,
    authority: crate::scene::SpatialAuthority,
) {
    let mut scenes = st.scenes.lock().expect("scenes 锁");
    if let Some(rt) = scenes.get_mut(run_id) {
        if rt.scene.authority != authority {
            tracing::info!(
                "实例 {run_id} 空间权威：{} → {}",
                rt.scene.authority.as_str(),
                authority.as_str()
            );
            rt.scene.authority = authority;
        }
    }
}

/// 局域网 VR 抢绑被拒时的回包。
///
/// ⚠️ 用 403 而不是 409：409 是"资源状态冲突、你改一下再试"，而这里
///    "换台机器再试"也不行 —— 必须**当前那台先断开**。403 才表达这个语义。
fn occupied_response(run_id: &str, holder: std::net::IpAddr, me: std::net::IpAddr) -> Response {
    let _ = run_id;
    tracing::warn!("局域网 {me} 尝试握手被拒：{holder} 正占着 VR 绑定");
    (
        StatusCode::FORBIDDEN,
        Json(crate::protocol::Envelope::in_scene(
            format!("err-{}", uuid_like()),
            crate::protocol::kind::ERROR,
            "service",
            crate::protocol::ErrorPayload::new(
                ErrorCode::HostOffline,
                format!(
                    "已经有另一台设备（{holder}）占着 VR 绑定，同时只允许一台。\
                     要换设备请先在原设备上调 POST /v1/scene/disconnect，或在本机控制台断开。"
                ),
            ),
        )),
    )
        .into_response()
}

/// 挑一个可以被 VR 接管的实例。
///
/// 判据：**有在场角色**的实例里，取 `scene_seq` 最大的那个。
///
/// ⚠️ 不接"空实例"：接管一个空实例等于"新开"，但会白占一个 sceneRunId
///    并让沙盘那边看到一个来历不明的实例。空实例就走正常新开路径。
fn pick_takeover_candidate(
    scenes: &std::collections::HashMap<String, crate::http::SceneRuntime>,
) -> Option<String> {
    scenes
        .iter()
        .filter(|(_, rt)| rt.scene.present.values().any(|p| *p))
        .max_by_key(|(_, rt)| rt.scene.snapshot.scene_seq)
        .map(|(k, _)| k.clone())
}

/// 局域网客户端走握手 ⇒ 发令牌。本机回环不发。
///
/// ⚠️ 本机回环不发令牌，理由：回环本来就全放行，给一个用不上的令牌
///    只会让 Unity 端多一套「有时要带有时不用带」的分支，而分支是 bug 的温床。
///    Unity 端可以简单实现成「响应里有 vrToken 就带上」，没有就不带。
/// `POST /v1/scene/disconnect` —— 释放 VR 独占绑定（阶段 B 二审 P0-3）。
///
/// # 谁能调
///
/// - **本机**（`127.0.0.1`）随时可以：那是操作者在控制台里点"断开"。
/// - **当前占位的那个局域网 VR** 可以自己断：头显退出游戏时该调一次，
///   否则它下次换 IP 重连会发现自己被"自己"挡着。
/// - 别的局域网设备不行（它本来就没绑定，`policy_for` 那层就挡住了）。
///
/// # 副作用
///
/// 把该实例的空间权威切回 `sandbox`。理由：VR 走了，位置只能由沙盘接管，
/// 否则沙盘会一直以为自己"只读"，所有人卡在原地动不了。
pub async fn scene_disconnect(
    State(st): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> Response {
    let me = addr.ip();
    let holder = st.auth.holder();
    if let Some(h) = holder {
        if h != me && crate::auth::LanAuth::origin_of(&addr) == crate::auth::Origin::Lan {
            return fail(
                StatusCode::FORBIDDEN,
                ErrorCode::HostOffline,
                format!("当前 VR 绑定属于 {h}，你（{me}）没有权限释放它"),
            );
        }
    }
    let released = st.auth.release();
    // 权威切回沙盘。所有已知实例都切 —— 一次 VR 断开影响的是全局，
    // 而不是"它连的那一个"（它断开之后没有任何实例还该是 vr 权威）。
    let mut switched = Vec::new();
    {
        let mut scenes = st.scenes.lock().expect("scenes 锁");
        for rt in scenes.values_mut() {
            if rt.scene.authority == crate::scene::SpatialAuthority::Vr {
                rt.scene.authority = crate::scene::SpatialAuthority::Sandbox;
                switched.push(rt.scene.scene_run_id.clone());
            }
            // 2026-12-16：断开即视为结束这一场，清掉所有角色的主动注视记录。
            rt.active_look_at.clear();
        }
    }
    st.god.push(
        "presence",
        match released {
            Some(ip) => format!("VR 断开（{ip}），位置权威切回沙盘"),
            None => "VR 断开（本来就没有绑定），位置权威切回沙盘".to_string(),
        },
        serde_json::json!({
            "released": released.map(|i| i.to_string()),
            "authority": "sandbox",
            "switchedScenes": switched,
        }),
    );
    Json(serde_json::json!({
        "ok": true,
        "released": released.map(|i| i.to_string()),
        "authority": "sandbox",
        "switchedScenes": switched,
    }))
    .into_response()
}

pub async fn scene_events(
    State(st): State<Arc<AppState>>,
    Json(batch): Json<SceneEventBatch>,
) -> Response {
    // 进入成员模型映射快照：必须在锁 `scenes`/`store` 之前单独取（`members` 锁不嵌套）。
    // State 事件里据此清理热改绑遗留的旧兜底模型名别名（幽灵重影）。
    let model_names = st.members.lock().unwrap_or_else(|p| p.into_inner()).all();
    // ── 第 1 段：持锁，整批落库 + 应用状态 + 挑出待转写 ──────────────
    let (accepted, duplicates, scene_seq, queued, captured_frames) = {
        let mut scenes = st.scenes.lock().expect("scenes 锁");
        let mut store = st.store.lock().expect("store 锁");

        if !scenes.contains_key(&batch.scene_run_id) {
            return fail(
                StatusCode::NOT_FOUND,
                ErrorCode::NotFound,
                format!("实例 {} 未连接", batch.scene_run_id),
            );
        }

        // 先在影子副本上逐条算快照，整批一起提交。
        //
        // ⚠️ 事务里**仍然要**预写 `host_history`（触碰/进出场这两类）。
        //    我第一版把整段 history 都删了，被 `tests/store_failures.rs` 的
        //    `history_insert_failure_rolls_back_event` 当场抓住：
        //    那条用例守的是「历史写不进去时，去重记录也必须回滚」，
        //    否则客户端重试会被当成重复事件跳过，历史永久缺失。
        //    这个原子性只在**同步能算出正文**的事件上成立（触碰、进出场），
        //    所以只有这两类留在这里；
        //    发言（`Utterance`）的正文要等转写，只能走投递链后补
        //    （见 `crate::utterance::deliver_utterance` 段 1.5）。
        let mut inputs: Vec<crate::store::EventInput> = Vec::new();
        let mut snapshots: Vec<Option<crate::protocol::SceneSnapshot>> = Vec::new();
        {
            let rt = scenes.get(&batch.scene_run_id).expect("上面查过");
            let mut shadow = rt.scene.clone();
            // 影子 seq 游标：按库里已有的 MAX(seq) 起算。
            //
            // ⚠️ 不能用内存计数：进程重启后内存清零，新事件会撞上已有 seq，
            //    被 `ON CONFLICT DO NOTHING` 静默丢弃（原工程踩过同一个坑）。
            let mut seq_cursor: std::collections::HashMap<String, u64> =
                std::collections::HashMap::new();

            for ev in &batch.events {
                let snap = match &ev.body {
                    SceneEventBody::State {
                        scene_seq,
                        player,
                        characters,
                    } => {
                        if shadow.apply_state(*scene_seq, *player, characters.clone()) {
                            // 2026-12-16：Unity 热改绑后上报新 agentId，旧兜底模型名
                            // （如 gemini/deepseek/chatgpt）会因合并语义永久留在快照里。
                            // 按当前 members 映射清掉与新 agentId 并存的旧别名，同时清 present。
                            let pruned = shadow.prune_stale_model_aliases(&model_names, true);
                            if !pruned.is_empty() {
                                tracing::info!(
                                    "实例 {} 清理旧兜底模型名残留：{}",
                                    batch.scene_run_id,
                                    pruned.join(", ")
                                );
                            }
                            Some(shadow.snapshot.clone())
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                snapshots.push(snap.clone());

                // 算出这条事件会产生的历史行。
                let mut history_rows: Vec<(String, u64, String)> = Vec::new();
                let mut next_seq_for = |who: &str| -> u64 {
                    if let Some(v) = seq_cursor.get(who) {
                        let seq = *v;
                        seq_cursor.insert(who.to_string(), seq + 1);
                        return seq;
                    }
                    let base = store
                        .max_history_seq(&batch.scene_run_id, who)
                        .ok()
                        .flatten()
                        .map(|m| m + 1)
                        .unwrap_or(1);
                    seq_cursor.insert(who.to_string(), base + 1);
                    base
                };
                match &ev.body {
                    SceneEventBody::Touch { character_id } => {
                        let seq = next_seq_for(character_id);
                        if let Ok(json) =
                            serde_json::to_string(&crate::protocol::HostEventBody::Touched {
                                by: "玩家".into(),
                            })
                        {
                            history_rows.push((character_id.clone(), seq, json));
                        }
                    }
                    SceneEventBody::Presence {
                        character_id,
                        present,
                    } => {
                        // 通知除自己以外的在场角色。
                        let others: Vec<String> = shadow
                            .listeners()
                            .into_iter()
                            .map(|c| c.character_id)
                            .collect();
                        for other in others {
                            if other == *character_id {
                                continue;
                            }
                            let seq = next_seq_for(&other);
                            if let Ok(json) =
                                serde_json::to_string(&crate::protocol::HostEventBody::Presence {
                                    character_id: character_id.clone(),
                                    present: *present,
                                })
                            {
                                history_rows.push((other, seq, json));
                            }
                        }
                    }
                    _ => {}
                }
                let frame = match &ev.body {
                    SceneEventBody::FrameCaptured { request_id, command_id, asset_id, mime_type } => {
                        Some(crate::store::FrameReceipt {
                            request_id: request_id.clone(),
                            command_id: command_id.clone(),
                            asset_id: asset_id.clone(),
                            mime_type: mime_type.clone(),
                        })
                    }
                    _ => None,
                };
                inputs.push(crate::store::EventInput {
                    event_id: ev.id.clone(),
                    fingerprint: event_fingerprint(ev),
                    snapshot: snap,
                    // 重复事件在 commit_events 里会提前 continue，不会写这段历史。
                    history: history_rows,
                    frame,
                });
            }
        }

        // 整批一个事务：任一冲突全回滚，前项副作用不会留半截。
        let outcome = match store.commit_events(&batch.scene_run_id, &inputs) {
            Ok(o) => o,
            Err(StoreError::EventIdConflict { event_id, old, new }) => {
                return fail(
                    StatusCode::CONFLICT,
                    ErrorCode::Conflict,
                    format!("事件 {event_id} 复用了同一 ID 但内容不同（旧 {old}，新 {new}）"),
                );
            }
            Err(StoreError::InvalidFrame(message)) => return bad_request(message),
            Err(e) => {
                // 数据库故障与内容冲突分开报，让调用方知道能不能重试。
                return fail(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    ErrorCode::Internal,
                    format!("事件批落库失败，可重试：{e}"),
                );
            }
        };

        // 事务提交成功后才发布内存结果。
        let rt = scenes.get_mut(&batch.scene_run_id).expect("上面查过");
        for (_, command_id, _) in &outcome.captured_frames {
            rt.remove_command(command_id);
        }
        let mut queued: Vec<AfterCommit> = Vec::new();
        for (ev, snap) in batch.events.iter().zip(snapshots) {
            if outcome.duplicates.contains(&ev.id) {
                continue;
            }
            if let Some(snap) = snap {
                let mut snap = snap;
                // 2026-12-16：落库/发布的快照已在影子上清理旧兜底别名；这里同步把
                // 活实例的 `present`（来自 Presence 事件）与 `calling` 里的旧别名清掉，
                // 否则 /v1/sandbox/state 的 presence 列表仍会出现幽灵 id。
                if matches!(ev.body, SceneEventBody::State { .. }) {
                    let pruned = rt.scene.prune_stale_model_aliases(&model_names, true);
                    if !pruned.is_empty() {
                        for id in &pruned {
                            rt.calling.remove(id);
                            if let Err(e) = store.release_all_seats_of(&batch.scene_run_id, id) {
                                tracing::warn!("清理旧别名 {id} 时释放座位失败：{e}");
                            }
                        }
                        // 活实例的 present 可能刚被清理：把最新 present 态写回快照字符，
                        // 避免快照里还标着 present=true 而已被移出 present 名单。
                        for c in snap.characters.iter_mut() {
                            if let Some(p) = rt.scene.present.get(&c.character_id) {
                                c.present = *p;
                            }
                        }
                        if let Err(e) = store.save_snapshot(&batch.scene_run_id, &snap) {
                            tracing::warn!("清理旧别名后回写快照失败（内存中生效）：{e}");
                        }
                    }
                }
                rt.scene.snapshot = snap;
            }
            match ev.body.clone() {
                SceneEventBody::State { .. } => {}
                SceneEventBody::Utterance {
                    speaker_id,
                    audio_asset_id,
                    origin,
                    listeners,
                    gaze_target,
                    ..
                } => queued.push(AfterCommit::Utterance(PendingUtterance {
                    scene_run_id: batch.scene_run_id.clone(),
                    event_id: ev.id.clone(),
                    speaker_id,
                    audio_asset_id,
                    origin,
                    listeners,
                    // 2026-12-17：玩家稳定注视的可见角色（5m 内）随事件带上，供未点名时优先选它。
                    gaze_target,
                })),
                other => queued.push(AfterCommit::Immediate(other)),
            }
        }

        let scene_seq = rt.scene.snapshot.scene_seq;
        (outcome.applied, outcome.duplicates, scene_seq, queued, outcome.captured_frames)
    };

    if !captured_frames.is_empty() {
        let st = st.clone();
        let scene_run_id = batch.scene_run_id.clone();
        tokio::spawn(async move {
            for (target, command_id, request_id) in captured_frames {
                let body = format!(
                    "你的视角照片已就绪。用 garden_read({{\"fields\":[\"view\"],\"viewRequestId\":\"{request_id}\"}}) 看图。"
                );
                let event_id = format!("frame:{scene_run_id}:{command_id}");
                let report = crate::wake_bridge::deliver_garden_brief(
                    &st.http,
                    crate::wake_bridge::GardenWake {
                        store: &st.control,
                        internal_token: &st.internal_token,
                        target_id: &target,
                        brief: &body,
                        event_id: &event_id,
                        msg_id: &event_id,
                        seq: None,
                        push_timeout_ms: 8_000,
                        require_steer_when_busy: false,
                    },
                ).await;
                st.god.push("wake", format!("取景回执通知 {target}"), report.to_json(&target));
            }
        });
    }

    // ── 第 2 段：持锁处理非录音事件；录音攒起来 ──────────────────────
    let mut utterances: Vec<PendingUtterance> = Vec::new();
    let mut to_notify: Vec<(String, String)> = Vec::new(); // (角色, 简报正文)
    // 2026-12-16：steps 序列需要知道指令/语音终态（锁外再放行下一步）。
    let mut step_cmd_terminal: Vec<(String, CommandStatus, Option<String>)> = Vec::new();
    let mut step_speech_terminal: Vec<String> = Vec::new();
    let pump_jobs: Vec<crate::speech_pump::SynthesisJob> = {
        let mut scenes = st.scenes.lock().expect("scenes 锁");
        // 只有第 2 段那个块需要 `store` 可变（要短借给 `pump_speech`）；
        // 这里只读，所以不加 mut（加了会有 unused_mut 警告）。
        let store = st.store.lock().expect("store 锁");
        let Some(rt) = scenes.get_mut(&batch.scene_run_id) else {
            return fail(
                StatusCode::NOT_FOUND,
                ErrorCode::NotFound,
                "实例在处理途中断开",
            );
        };
        for item in queued {
            match item {
                AfterCommit::Utterance(p) => utterances.push(p),
                AfterCommit::Immediate(body) => {
                    handle_immediate(
                        rt,
                        &store,
                        &batch.scene_run_id,
                        body,
                        &mut to_notify,
                        &mut step_cmd_terminal,
                        &mut step_speech_terminal,
                    );
                }
            }
        }
        // 这一批可能有指令结果回来（播放结束），队列要跟着往前推一步。
        let mut store = store;
        let (_dispatched, pump_jobs) = rt.pump_speech(&batch.scene_run_id, &mut store);
        pump_jobs
    };
    // 2026-12-17 二轮退修（分句首播）：事件路径里 pump_speech 挑出的待合成任务必须真的派发去合成，
    // 否则第一句播完后余句停在 Synthesizing 永远不会出声（旧单句流程走不到这里，多句才暴露）。
    if !pump_jobs.is_empty() {
        let _ = super::tools::fill_response_with_synthesis(
            st.clone(),
            batch.scene_run_id.clone(),
            crate::protocol::WriteResponse {
                reply_id: String::new(),
                accepted: Vec::new(),
                steps: Vec::new(),
            },
            pump_jobs,
        )
        .await;
    }

    // 2026-12-17：Unity 上报的 State 事件可能改变在场角色集合 ⇒ 重算槽位并同步给适配器
    // （在场 ≥2 且 concurrencyMode 开时放行 lane1；掉回 1 人时回收第二套生成核）。
    // 锁外调用：sync_active_slots 自己会短暂拿 scenes 锁。
    st.sync_active_slots();

    // ── 第 2.2 段（2026-12-16）：steps 序列的终态放行 / 失败中止（锁外） ──
    for (cmd_id, status, detail) in step_cmd_terminal {
        if status.is_terminal() {
            crate::http::steps::on_command_terminal(
                &st,
                &batch.scene_run_id,
                &cmd_id,
                status,
                detail.as_deref(),
            )
            .await;
        }
    }
    for reply_id in step_speech_terminal {
        crate::http::steps::on_speech_terminal(&st, &batch.scene_run_id, &reply_id).await;
    }

    // ── 第 2.5 段：锁外把「有人进场/被碰了」这类轻通知推出去 ──────────
    //
    // ⚠️ 必须在锁外。改造前这些是塞内存流（零 IO），现在要发 HTTP，
    //    拿着 `scenes` 锁发请求会把整个服务堵到超时。
    for (target, body) in to_notify {
        let report = crate::wake_bridge::deliver_garden_brief(
            &st.http,
            crate::wake_bridge::GardenWake {
                store: &st.control,
                internal_token: &st.internal_token,
                target_id: &target,
                brief: &body,
                event_id: &format!("presence:{}", uuid_like()),
                msg_id: &uuid_like(),
                seq: None,
                push_timeout_ms: 8_000,
                require_steer_when_busy: false,
            },
        )
        .await;
        st.god.push(
            "wake",
            match &report {
                crate::wake_bridge::WakeReport::Woke { via, .. } => {
                    format!("通知 {target} 进场事件成功（{via}）")
                }
                crate::wake_bridge::WakeReport::Silent { reason } => {
                    format!("通知 {target} 进场事件未送达：{reason}")
                }
            },
            report.to_json(&target),
        );
    }

    // 转写：逐个走模型。**不持锁**，否则一慢就把整个服务堵住。
    //
    // ⚠️ `speech_input` 开关关着时，`transcribe_one` 会回 None 并记一条 warn
    //    （「未接通」），整段发言**不投递**——不拿占位符糊弄。
    let mut transcribed: Vec<(PendingUtterance, Option<(String, Option<crate::protocol::VoiceEmotion>)>)> = Vec::new();
    for p in utterances {
        let res = transcribe_one(&st, &p).await;
        transcribed.push((p, res));
    }

    // ── 第 3 段：走完整投递链（路由 → 刹车 → 简报 → 唤醒）──────────────
    let mut delivery: Vec<serde_json::Value> = Vec::new();
    for (p, tr) in transcribed {
        let Some((text, emotion)) = tr else { continue };
        let summary = crate::utterance::deliver_utterance(
            &st,
            UtteranceInput {
                scene_run_id: p.scene_run_id.clone(),
                event_id: p.event_id.clone(),
                speaker_id: p.speaker_id.clone(),
                text,
                emotion,
                origin: p.origin,
                listeners: Some(p.listeners.clone()),
                action: None,
                expression: None,
                // 2026-12-17 联调优化：去重键用原始录音 ID（audioAssetId）；重试同一段录音沿用同一键。
                origin_event_id: Some(p.audio_asset_id.clone()),
                direct_to: None,
                direct_targets: Vec::new(),
                // 2026-12-17 退修：Unity 上报的玩家稳定注视目标（真实语音链带上）；旧端不传为 None。
                gaze: p.gaze_target.clone(),
                // recent 由 utterance 按场景（SceneRuntime.recent_partner）维护，不再在此写死 None。
                recent: None,
            },
        )
        .await;
        delivery.push(serde_json::json!({
            "eventId": p.event_id,
            "wokeCount": summary.woke_count(),
            "heard": summary.heard,
            "targets": summary.targets,
            "historyOnly": summary.history_only,
            "nudged": summary.nudged,
            "deduped": summary.deduped,
            "routeReason": summary.route_reason,
            "emotion": summary.emotion,
            "modelInvoked": summary.model_invoked,
            "modelTargets": summary.model_targets,
            "silent": summary.silent(),
        }));
    }

    Json(serde_json::json!({
        "accepted": accepted,
        "duplicates": duplicates,
        "sceneSeq": scene_seq,
        "delivery": delivery,
    }))
    .into_response()
}

/// 处理除录音以外的现场事件。调用方已持锁。
///
/// `to_notify` 收集「要推出去的轻通知」，由调用方在**锁外**真发。
/// 这里只算正文，不做 IO——持锁发 HTTP 会堵死整个服务。
#[allow(clippy::too_many_arguments)]
fn handle_immediate(
    rt: &mut SceneRuntime,
    store: &crate::store::Store,
    scene_run_id: &str,
    body: SceneEventBody,
    to_notify: &mut Vec<(String, String)>,
    step_cmd_terminal: &mut Vec<(String, CommandStatus, Option<String>)>,
    step_speech_terminal: &mut Vec<String>,
) {
    match body {
        SceneEventBody::State { .. } | SceneEventBody::Utterance { .. } | SceneEventBody::FrameCaptured { .. } => {}
        SceneEventBody::Touch { character_id } => {
            // 被碰了一下：这条要立刻告诉它（VR 里那是有触感的时刻）。
            let time = crate::brief::now_hms();
            to_notify.push((
                character_id.clone(),
                crate::brief::render_woke(&character_id, "有人碰了碰你。", &time),
            ));
        }
        SceneEventBody::Presence {
            character_id,
            present,
        } => {
            // 离场前的收尾先做（要在改 present 之前读座位/播放状态）。
            if !present {
                // 2026-12-16：离场清掉该角色的主动注视记录。
                rt.active_look_at.remove(&character_id);
                // 离场：取消还在播的发言，别让语音追着已离场的角色播。
                if let Some(playing) = rt.speech.playing().map(|r| r.reply_id.clone()) {
                    rt.speech.cancel(&playing);
                }
                // 离场必须把座位让出来。
                //
                // 踩过的坑：`release_seat` 原来只在写请求的失败回滚分支里调用，
                // 角色坐下后离场，座位永远挂在它名下，别人再坐就 seat_occupied。
                if let Some(seat) = rt
                    .scene
                    .character(&character_id)
                    .and_then(|c| c.seat_id.clone())
                {
                    if let Err(e) = store.release_seat(scene_run_id, &seat, &character_id) {
                        tracing::error!("角色 {character_id} 离场释放座位 {seat} 失败：{e}");
                    }
                    if let Some(c) = rt
                        .scene
                        .snapshot
                        .characters
                        .iter_mut()
                        .find(|c| c.character_id == character_id)
                    {
                        c.seat_id = None;
                    }
                }
            }

            rt.scene.set_present(&character_id, present);

            // 在场数变了 ⇒ 槽位方案要重算（≥2 个 AI 才可能开第 2 套）。
            // 这里拿不到 `AppState`（只有 `SceneRuntime`），所以只按「1 套兜底」写，
            // 真正的重算在 `/v1/status` 与下一个 `scene_connect` 时按当下算。
            // 不在这里硬算的理由：槽位是**调度时点**的决策，改动它要能解释，
            // 而这里没有开关快照可比。

            let time = crate::brief::now_hms();
            let listeners = rt.scene.listeners();
            for other in listeners {
                if other.character_id == character_id {
                    continue;
                }
                to_notify.push((
                    other.character_id.clone(),
                    crate::brief::render_presence(
                        &other.character_id,
                        &character_id,
                        present,
                        &time,
                    ),
                ));
            }
        }
        SceneEventBody::CommandResult {
            request_id,
            status,
            reason,
            detail,
        } => {
            // 必须先查关联发言，再改状态/移除——顺序反了就拿不到 replyId。
            // ID 只在场景内唯一，所以两个查都带 scene_run_id。
            let reply_id = store
                .command_reply_id(scene_run_id, &request_id)
                .unwrap_or(None);
            if let Err(e) =
                store.set_command_status(scene_run_id, &request_id, command_status_str(status))
            {
                tracing::error!("指令 {request_id} 状态落库失败：{e}");
            }

            if let Some(reply_id) = &reply_id {
                match status {
                    CommandStatus::Done => {
                        rt.speech.finish_playback(reply_id);
                        // 2026-12-16：steps 序列里 TTS 发言播完 → 放行下一步。
                        step_speech_terminal.push(reply_id.clone());
                    }
                    CommandStatus::Cancelled | CommandStatus::Expired => {
                        if rt.speech.cancel(reply_id).is_some() {
                            step_speech_terminal.push(reply_id.clone());
                        }
                    }
                    CommandStatus::Failed => {
                        if rt.speech.fail_synthesis(reply_id, "播放失败") {
                            step_speech_terminal.push(reply_id.clone());
                        }
                    }
                    CommandStatus::Accepted | CommandStatus::Started => {}
                }
            }

            // 终态才移除；Accepted/Started 还得留着供重连回放。
            if status.is_terminal() {
                rt.remove_command(&request_id);
                step_cmd_terminal.push((request_id.clone(), status, detail.clone()));
            }

            if status == CommandStatus::Failed {
                let reason_text = detail.or_else(|| reason.map(|r| r.as_str().to_string()));
                tracing::warn!(
                    "指令 {request_id} 执行失败：{}",
                    reason_text.unwrap_or_else(|| "未给原因".into())
                );
            }
        }
        SceneEventBody::SpeechProgress {
            reply_id,
            chunk_index,
            state,
        } => match state {
            crate::protocol::SpeechPlaybackState::Started => {
                if rt.speech.playing().is_some_and(|reply| reply.reply_id == reply_id) {
                    rt.audible_speech_reply = Some(reply_id.clone());
                }
                tracing::debug!("{reply_id} 第 {chunk_index} 段开始播");
            }
            crate::protocol::SpeechPlaybackState::Completed => {
                rt.speech.finish_playback(&reply_id);
                step_speech_terminal.push(reply_id.clone());
            }
            crate::protocol::SpeechPlaybackState::Interrupted => {
                tracing::info!("{reply_id} 在第 {chunk_index} 段被打断，后续段不再补播");
                rt.speech.cancel(&reply_id);
                step_speech_terminal.push(reply_id);
            }
        },
    }
}

fn command_status_str(s: CommandStatus) -> &'static str {
    match s {
        CommandStatus::Accepted => "accepted",
        CommandStatus::Started => "started",
        CommandStatus::Done => "done",
        CommandStatus::Failed => "failed",
        CommandStatus::Cancelled => "cancelled",
        CommandStatus::Expired => "expired",
    }
}

/// 事件指纹：只取会影响副作用的字段，时间戳不算。
fn event_fingerprint(ev: &crate::protocol::SceneEvent) -> String {
    let mut h: u64 = 1469598103934665603;
    let mut feed = |b: &[u8]| {
        for x in b {
            h ^= *x as u64;
            h = h.wrapping_mul(1099511628211);
        }
    };
    match &ev.body {
        SceneEventBody::State { scene_seq, .. } => feed(format!("state:{scene_seq}").as_bytes()),
        SceneEventBody::Utterance {
            speaker_id,
            audio_asset_id,
            start_ms,
            end_ms,
            ..
        } => feed(format!("utt:{speaker_id}:{audio_asset_id}:{start_ms}:{end_ms}").as_bytes()),
        SceneEventBody::Touch { character_id } => feed(format!("touch:{character_id}").as_bytes()),
        SceneEventBody::Presence {
            character_id,
            present,
        } => feed(format!("presence:{character_id}:{present}").as_bytes()),
        SceneEventBody::CommandResult {
            request_id, status, ..
        } => feed(format!("result:{request_id}:{status:?}").as_bytes()),
        SceneEventBody::FrameCaptured { request_id, command_id, asset_id, mime_type } => {
            feed(format!("frame:{request_id}:{command_id}:{asset_id}:{mime_type}").as_bytes());
        }
        SceneEventBody::SpeechProgress {
            reply_id,
            chunk_index,
            state,
        } => feed(format!("progress:{reply_id}:{chunk_index}:{state:?}").as_bytes()),
    }
    format!("{h:016x}")
}

/// `GET /v1/scene/commands?after=…` —— Unity 长轮询领指令。
///
/// **这条保留**：Unity 确实需要来拉指令，蓝图 §三.5 点名「保留 `/v1/scene/*`
/// 给后续 Unity 联调」。跟删掉的 `/v1/hosts/events` 是两件事：
/// 那条是宿主领「事件」，这条是 Unity 领「指令」。
pub async fn scene_commands(
    State(st): State<Arc<AppState>>,
    Query(q): Query<AfterQuery>,
) -> Response {
    let Some(run_id) = q.scene_run_id.clone() else {
        return bad_request("缺少 scene_run_id");
    };
    // 游标按**指令序号**走，不能用数组下标。
    //
    // 踩过的坑：原来是 `enumerate().filter(|(i,_)| i >= after)`，
    // 下标会随着前面指令被移除而整体前移；而 cursor 又是持久化计数器的值。
    // 客户端拿 cursor 当 after 传回来，新指令就永远落在下标之外，再也拿不到。
    // 现在 `cmd-N` 的 N 就是游标，移除前面的不影响后面的。
    let after = q.after.unwrap_or(0);

    // ── 第一次查：有就立刻回，不挂起 ──────────────────────────────────
    if st.limits.pending_command_ttl_secs > 0 {
        let mut scenes = st.scenes.lock().expect("scenes 锁");
        if let Some(rt) = scenes.get_mut(&run_id) {
            if !rt.pending_commands.is_empty() {
                let store = st.store.lock().expect("store 锁");
                rt.prune_expired_commands_with_store(&run_id, &store, now_ms());
            }
        }
    }
    let notifier = {
        let scenes = st.scenes.lock().expect("scenes 锁");
        let Some(rt) = scenes.get(&run_id) else {
            return fail(
                StatusCode::NOT_FOUND,
                ErrorCode::NotFound,
                format!("实例 {run_id} 未连接"),
            );
        };
        // 有货，或者配置里明确不要长轮询：立刻回。
        if rt.pending_commands.iter().any(|c| command_seq(c) > after) || st.limits.long_poll_ms == 0
        {
            let store = st.store.lock().expect("store 锁");
            return commands_response(&scenes, &store, &run_id, after, &model_names_now(&st));
        }
        // 队列空：把唤醒器克隆出来，锁在这一行结束时释放。
        rt.command_notify.clone()
    };

    // ── 挂起等唤 ──────────────────────────────────────────────────────
    //
    // 这里**不能持锁 await**：整个服务只有一把 scenes 锁，一次等待就会
    // 把所有请求（场景上报、读写工具）全堵死。
    //
    // 漏通知的处理：`Notify::notify_waiters` 不给「先通知、后 await」补偿，
    // 所以挂起前必须用 `enable()` 先登记，再补查一次队列——两者缺一个都会
    // 让恰好落在缝里的那条指令彻底拿不到，直到下一条指令来才醒。
    {
        let permit = notifier.notified();
        tokio::pin!(permit);
        permit.as_mut().enable();
        {
            let scenes = st.scenes.lock().expect("scenes 锁");
            // ⚠️ 原工程这里写的是 let-chain（`if let Some(rt) = ... && cond`），
            //    那是 Rust 2024 的语法。本包用 2021 edition，必须拆成嵌套 if。
            //    行为完全一致，只是多了缩进。
            if let Some(rt) = scenes.get(&run_id) {
                if rt.pending_commands.iter().any(|c| command_seq(c) > after) {
                    let store = st.store.lock().expect("store 锁");
                    return commands_response(&scenes, &store, &run_id, after, &model_names_now(&st));
                }
            }
        }
        let waited = tokio::time::timeout(st.limits.long_poll_duration(), permit).await;
        if waited.is_err() {
            tracing::debug!(
                "实例 {run_id} 的指令长轮询等满 {}ms 无新指令，返回空",
                st.limits.long_poll_ms
            );
        }
    }

    let scenes = st.scenes.lock().expect("scenes 锁");
    let store = st.store.lock().expect("store 锁");
    commands_response(&scenes, &store, &run_id, after, &model_names_now(&st))
}

/// 当前成员卡 ↔ Unity 模型名映射（读一次）。
fn model_names_now(st: &Arc<AppState>) -> std::collections::BTreeMap<String, String> {
    st.members.lock().unwrap_or_else(|p| p.into_inner()).all()
}

/// 统一组装指令回包。找不到实例时回 404。
fn commands_response(
    scenes: &std::collections::HashMap<String, SceneRuntime>,
    store: &crate::store::Store,
    run_id: &str,
    after: u64,
    model_names: &std::collections::BTreeMap<String, String>,
) -> Response {
    let Some(rt) = scenes.get(run_id) else {
        return fail(
            StatusCode::NOT_FOUND,
            ErrorCode::NotFound,
            format!("实例 {run_id} 未连接"),
        );
    };
    let cmds: Vec<crate::protocol::SceneCommand> = rt
        .pending_commands
        .iter()
        .filter(|c| command_seq(c) > after)
        .cloned()
        .collect();
    let cursor = cmds
        .iter()
        .map(command_seq)
        .max()
        .unwrap_or_else(|| store.counter(run_id, "command").unwrap_or(0));
    Json(serde_json::json!({
        "commands": cmds,
        "cursor": cursor,
        // 2026-12-16：指令里的 characterId 是 agentId；Unity 用 modelNames 翻成场景模型名。
        "modelNames": model_names,
    }))
    .into_response()
}

/// 从 `cmd-N` 里取出序号 N。取不到返回 0（等价于「从头开始」）。
fn command_seq(cmd: &crate::protocol::SceneCommand) -> u64 {
    cmd.id
        .strip_prefix("cmd-")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0)
}
