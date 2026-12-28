//! 「读」「写」两个工具。
//!
//! 两个纪律：
//! 1. **写操作按 (场景, 调用方, requestId) 去重。** 重试必须回同一结果，
//!    不能每次都新建指令——否则 Unity 收到 cmd-1 和 cmd-2 两条一样的移动。
//! 2. **读历史按角色隔离。** 只返回该角色当时能感知到的版本。

use std::sync::Arc;

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};

use crate::protocol::{
    AcceptedAction, ActionKind, CommandBody, ErrorCode, InteractionIntent, MotionIntent,
    PersonNearby, Posture, ReadPayload, ReadRequest, ReadResponse, Reply, ReplyState, SpeechIntent,
    WriteRequest, WriteResponse,
};

// ⚠️ 这里不再 import `SceneRuntime`：改造后本文件没有任何地方直接操作
//    `SceneRuntime` 类型（碰触摸发那类逻辑走唤醒，不需要它），
//    留着它会上 unused 警告。
use super::state::{active_scene_key, bad_request, fail, uuid_like, AppState};
use crate::store::safe_file_name;

pub(super) async fn tool_read(
    State(st): State<Arc<AppState>>,
    Json(req): Json<ReadRequest>,
) -> Response {
    let mut scenes = st.scenes.lock().expect("scenes 锁");
    let mut store = st.store.lock().expect("store 锁");

    let Some(run_id) = active_scene_key(&scenes) else {
        return fail(
            StatusCode::CONFLICT,
            ErrorCode::NotFound,
            "还没有活跃的花园实例",
        );
    };
    let rt = scenes.get(&run_id).expect("刚取过 key");
    let seq = rt.scene.snapshot.scene_seq;

    let payload = match req.query {
        // ── 合并单查询（2026-12-16）────────────────────────────────────
        crate::protocol::ReadQuery::Query {
            fields,
            radius_m,
            limit,
            history_limit,
            since_seq,
            query,
            view_request_id,
        } => {
            let args = super::read_query::QueryArgs {
                fields,
                radius_m,
                limit,
                history_limit,
                since_seq,
                query,
                view_request_id,
            };
            match super::read_query::run_query(&st, &mut scenes, &mut store, &run_id, &req.character_id, &args) {
                Ok(resp) => return Json(resp).into_response(),
                Err(msg) => {
                    let status = if msg.contains("不认识") || msg.contains("不能是空数组") {
                        StatusCode::BAD_REQUEST
                    } else {
                        StatusCode::INTERNAL_SERVER_ERROR
                    };
                    let code = if status == StatusCode::BAD_REQUEST {
                        ErrorCode::BadRequest
                    } else {
                        ErrorCode::Internal
                    };
                    return fail(status, code, msg);
                }
            }
        }
        crate::protocol::ReadQuery::Nearby { radius_m } => {
            let player = rt.scene.player_position();
            let people = rt
                .scene
                .snapshot
                .characters
                .iter()
                .filter(|c| {
                    rt.scene
                        .present
                        .get(&c.character_id)
                        .copied()
                        .unwrap_or(false)
                })
                .filter_map(|c| {
                    let d = c.transform.position.horizontal_distance(&player);
                    (d <= radius_m).then(|| PersonNearby {
                        character_id: c.character_id.clone(),
                        name: c.character_id.clone(),
                        distance_m: d,
                        posture: c.posture,
                    })
                })
                .collect();
            ReadPayload::Nearby { people }
        }
        crate::protocol::ReadQuery::History { since_seq, limit } => {
            // 只读**自己**的历史。以前遍历所有角色流，等于把别人的私聊串过来。
            let rows = store
                .history(
                    &run_id,
                    &req.character_id,
                    since_seq,
                    limit.unwrap_or(10) as usize,
                )
                .unwrap_or_default();
            let entries: Vec<crate::protocol::HostEvent> = rows
                .into_iter()
                .filter_map(|(seq, id, body_json)| {
                    // ⚠️ 解析失败必须**留痕**，不能静默 `filter_map` 掉。
                    //    踩过的坑：库里的历史正文少一个必填字段时，
                    //    `/v1/read` 会安静地回一个空数组——调用方只看到
                    //    「我没有历史」，而真实原因是数据结构过期/被写坏。
                    //    这条日志是唯一能把它跟「真的没历史」分开的东西。
                    match serde_json::from_str(&body_json) {
                        Ok(body) => Some(crate::protocol::HostEvent {
                            id,
                            seq,
                            time: String::new(),
                            body,
                        }),
                        Err(e) => {
                            tracing::warn!(
                                "角色 {} 历史 seq={seq}（{id}）正文解析失败，本条跳过：{e}",
                                req.character_id
                            );
                            None
                        }
                    }
                })
                .collect();
            ReadPayload::History { entries }
        }
        // 旧口径的 places / interactables：2026-12-16 起从 scene-map 补实（不再返回空数组）。
        // 新协议统一走 ReadQuery::Query；旧调用仍兼容。
        crate::protocol::ReadQuery::Places { limit } => {
            let map = crate::map_render::load_scene_map(&st.data_dir);
            let mut places: Vec<crate::protocol::Place> = Vec::new();
            for l in &map.landmarks {
                places.push(crate::protocol::Place {
                    place_id: format!("landmark:{}", l.name),
                    name: l.name.clone(),
                    position: l.position,
                });
            }
            for z in &map.zones {
                places.push(crate::protocol::Place {
                    place_id: format!("zone:{}", z.id),
                    name: z.name.clone(),
                    position: crate::protocol::Vec3::new(
                        (z.rect.min_x + z.rect.max_x) / 2.0,
                        0.0,
                        (z.rect.min_z + z.rect.max_z) / 2.0,
                    ),
                });
            }
            if let Some(l) = limit {
                places.truncate(l as usize);
            }
            ReadPayload::Places { places }
        }
        crate::protocol::ReadQuery::Interactables => {
            let map = crate::map_render::load_scene_map(&st.data_dir);
            let occ: std::collections::HashMap<String, String> =
                store.all_seats(&run_id).unwrap_or_default().into_iter().collect();
            let mut points: Vec<crate::protocol::Interactable> = map
                .seats
                .iter()
                .map(|s| crate::protocol::Interactable {
                    point_id: s.seat_id.clone(),
                    name: s.name.clone().unwrap_or_else(|| s.seat_id.clone()),
                    position: s.position,
                    occupied_by: occ.get(&s.seat_id).cloned().filter(|o| !o.is_empty()),
                })
                .collect();
            if let Some(b) = map.board {
                points.push(crate::protocol::Interactable {
                    point_id: "board".to_string(),
                    name: "共享画板".to_string(),
                    position: crate::protocol::Vec3::new(
                        (b.min_x + b.max_x) / 2.0,
                        0.0,
                        (b.min_z + b.max_z) / 2.0,
                    ),
                    occupied_by: None,
                });
            }
            ReadPayload::Interactables { points }
        }
        crate::protocol::ReadQuery::MotionIndex { query } => {
            let tags = query.map(|q| vec![q]).unwrap_or_default();
            let entries = store.find_motions(&tags, None, 10).unwrap_or_default();
            ReadPayload::MotionIndex { entries }
        }
        // 画板：读**共享状态**，不依赖 Unity 取景。
        //
        // ⚠️ 2026-12-14 加（块 4 前置）。与 `OtherView` 的本质区别见 protocol.rs 的注释：
        //    OtherView 要 Unity 实时出图（现在只回 frame_pending），
        //    Board 是一份存在库里的共享内容，电脑端就能闭环。
        crate::protocol::ReadQuery::Board => {
            match store.load_board(&run_id) {
                Ok(Some((summary, svg, image))) => ReadPayload::Board {
                    summary,
                    svg,
                    image: image
                        .map(|(data, mime_type)| crate::protocol::BoardImage { data, mime_type }),
                },
                // 没画过 ⇒ 如实给空态。**不编一个空 svg** —— 那会让 AI 以为板上真有一张空画。
                Ok(None) => ReadPayload::Board {
                    summary: "画板还是空的，还没有人往上画东西。".to_string(),
                    svg: String::new(),
                    image: None,
                },
                Err(e) => {
                    tracing::error!("画板读取失败：{e}");
                    ReadPayload::Board {
                        summary: format!("画板读取失败（{e}），暂时看不到内容。"),
                        svg: String::new(),
                        image: None,
                    }
                }
            }
        }
        // ── 阶段 B（2026-12-14）：地图与牌桌 ──────────────────────────
        //
        // 地图：**渲染失败必须整条报错**。理由见 protocol.rs 里 `ReadPayload::Map`
        // 的注释 —— 地图的全部价值就是那张图，回一个空 Map 等于什么都没给，
        // 而 AI 会以为自己站在一片虚空里。
        crate::protocol::ReadQuery::Map => {
            // ⚠️ 2026-12-14 修复（猫猫二审 P1-7）：原来这里调
            //    `load_scene_map_from_env()` 读**进程环境变量**。
            //    后果：① 测试各自起隔离目录时会互相串（A 用例写的 scene-map.json
            //    被 B 用例读到）；② 没设那个环境变量的场景静默回落到内置地图，
            //    而调用方以为自己看的是自定义花园。
            //    改成直接用实例自己的 `data_dir`。
            let map = crate::map_render::load_scene_map(&st.data_dir);
            let presence: std::collections::HashMap<
                String,
                crate::protocol::PresenceState,
            > = rt
                .scene
                .present
                .iter()
                .map(|(id, p)| {
                    (
                        id.clone(),
                        if *p {
                            crate::protocol::PresenceState::Present
                        } else {
                            crate::protocol::PresenceState::Absent
                        },
                    )
                })
                .collect();
            // 呼叫中的也标出来：地图上一眼能看出「叫人来了、还没到」。
            let mut presence = presence;
            for (id, _) in rt.calling.iter() {
                presence
                    .entry(id.clone())
                    .or_insert(crate::protocol::PresenceState::Calling);
            }
            let input = crate::map_render::RenderInput {
                map: &map,
                snapshot: &rt.scene.snapshot,
                presence: &presence,
            };
            match crate::map_render::render_read_payload(&input) {
                Ok(p) => p,
                Err(e) => {
                    tracing::error!("俯视网格图渲染失败：{e}");
                    return fail(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        ErrorCode::Internal,
                        format!("俯视网格图渲染失败：{e}"),
                    );
                }
            }
        }
        // 牌桌：手牌按调用方隔离，`view_for` 负责这件事。
        crate::protocol::ReadQuery::Cards => {
            let now = crate::http::call::now_ms();
            let mut cards = st.cards.lock().expect("cards 锁");
            let table = cards
                .entry(run_id.clone())
                // ⚠️ 内存里没有就**先试从库里恢复**，别直接新开一局。
                //    直接新开等于"进程重启 = 牌局作废"，而 AI 那边的手牌记忆还在，
                //    它会按旧牌出，被裁判拒，双方都懵。
                .or_insert_with(|| {
                    match store.load_card_table(&run_id) {
                        Ok(Some(t)) => t,
                        Ok(None) => crate::cards::CardTable::new(run_id.clone()),
                        Err(e) => {
                            // 库里有但坏了：**不能假装没有**。回一个等待态的表，
                            // 同时把原因留在日志里 —— 不然用户只会看到"牌没了"。
                            tracing::error!("牌桌恢复失败，本次按新局处理：{e}");
                            crate::cards::CardTable::new(run_id.clone())
                        }
                    }
                });
            // ⚠️ 读之前也要**先同步座位并尝试开局**。
            //    只在写接口里开局的话，会出现"三个人都坐好了但牌桌一直 waiting"——
            //    因为谁也没再写一次牌桌动作。而玩家/AI 的第一反应恰恰是先读一眼
            //    "现在什么情况"，那一读就该把局开起来。
            let seat_rows = table_seats(&store, &run_id);
            if table.try_start(&seat_rows) {
                // 刚开局 ⇒ 立刻落盘，别等下一手。
                if let Err(e) = store.save_card_table(&run_id, table) {
                    tracing::error!("牌桌开局后落盘失败（内存中已生效）：{e}");
                }
            }
            ReadPayload::Cards(table.view_for(&req.character_id, now))
        }
        crate::protocol::ReadQuery::OtherView => {
            // 取景：真要下发一条 CaptureFrame 给 Unity，不是只回一个 pending。
            //
            // 以前这里只生成一个随机 ID 就返回 `frame_pending`，全工程
            // 没有任何地方真的把取景请求发给 Unity——调用方永远等不到那一帧。
            let id = next_command_id(&mut store, &run_id);
            let request_id = format!("frame-{}", uuid_like());
            let cmd = crate::protocol::SceneCommand {
                id: id.clone(),
                reply_id: None,
                time: crate::protocol::now_rfc3339(),
                body: CommandBody::CaptureFrame {
                    request_id: request_id.clone(),
                    character_id: req.character_id.clone(),
                    purpose: "self_view".to_string(),
                },
            };
            let json = serde_json::to_string(&cmd).unwrap_or_default();
            if let Err(e) = store.upsert_command(&run_id, &id, None, &json) {
                tracing::error!("取景指令 {id} 落库失败：{e}");
            }
            scenes
                .get_mut(&run_id)
                .expect("刚取过 key")
                .append_command(cmd);
            ReadPayload::FramePending {
                request_id,
                command_id: id,
            }
        }
    };

    Json(ReadResponse {
        scene_seq: seq,
        payload,
    })
    .into_response()
}

/// 锁外渲染前的幂等去重快路径（2026-12-20 审查 L1）。
///
/// 带画板（steps 或扁平）的重复请求如果在锁外先跑完 SVG 渲染才命中持锁段的回执缓存，
/// 每次重试都要白渲染一次。这里在渲染之前只读查一次回执：命中同指纹直接回放原回执，
/// 命中不同指纹直接 409，查询失败或没有活跃实例则返回 None 交给持锁段按原逻辑处理。
pub(super) fn early_receipt_response(
    st: &AppState,
    req: &WriteRequest,
    fingerprint: &str,
) -> Option<Response> {
    let receipt = {
        let scenes = st.scenes.lock().expect("scenes 锁");
        let run_id = active_scene_key(&scenes)?;
        let store = st.store.lock().expect("store 锁");
        store
            .lookup_receipt(&run_id, &req.character_id, &req.request_id)
            .ok()?
    };
    match receipt {
        Some((old_fp, old_resp)) if old_fp == fingerprint => Some(
            match serde_json::from_str::<WriteResponse>(&old_resp) {
                Ok(resp) => Json(resp).into_response(),
                Err(e) => fail(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    ErrorCode::Internal,
                    format!("旧回执无法还原：{e}"),
                ),
            },
        ),
        Some(_) => Some(fail(
            StatusCode::CONFLICT,
            ErrorCode::Conflict,
            format!(
                "requestId {} 已受理过不同内容的请求；重试请沿用原内容，新请求请换 ID",
                req.request_id
            ),
        )),
        None => None,
    }
}

pub(super) async fn tool_write(
    State(st): State<Arc<AppState>>,
    Json(req): Json<WriteRequest>,
) -> Response {
    write_core(st, req).await
}

/// `/v1/write` 的核心实现（2026-12-16 拆出，供 `steps` 序列编排逐步骤复用）。
///
/// · `req.steps` 非空 ⇒ 交给 [`super::steps::start_steps_write`]（新协议：有序步骤序列、
///   双路分发、按需降级）；
/// · `req.steps` 为空 ⇒ 走本函数余下的旧扁平单步路径（向后兼容，行为不变）。
pub(super) async fn write_core(st: Arc<AppState>, req: WriteRequest) -> Response {
    if req.motion.iter().chain(req.steps.iter().filter_map(|s| s.motion.as_ref()))
        .any(|m| !(0.2..=20.0).contains(&m.duration_sec))
    {
        return bad_request("motion.durationSec must be 0.2..20 seconds");
    }
    if !req.steps.is_empty() {
        return super::steps::start_steps_write(st, req).await;
    }
    // 整段持锁逻辑前先算指纹；只有带画板的请求才需要走只读回执快路径，
    // 避免重复请求白跑下面的 SVG 渲染（普通写请求不多查一次库）。
    let fingerprint = write_fingerprint(&req);
    if req.board.is_some() {
        if let Some(resp) = early_receipt_response(st.as_ref(), &req, &fingerprint) {
            return resp;
        }
    }
    // 2026-12-19 复审修复：画板 SVG 渲染（含首次系统字体扫描）是纯 CPU 活，
    // 放到持 store/scenes 锁之前、用 spawn_blocking 完成，避免锁内阻塞 Tokio 与其他读写。
    let pre_rendered_board: Option<Result<Vec<u8>, String>> = match req.board.as_ref() {
        Some(b) => {
            let svg = b.svg.clone();
            Some(
                tokio::task::spawn_blocking(move || crate::board_svg::render_svg_to_png(&svg))
                    .await
                    .unwrap_or_else(|e| Err(format!("画板渲染任务异常：{e}"))),
            )
        }
        None => None,
    };
    // 整段持锁逻辑包在一个块里。
    //
    // 为什么用块而不是在末尾 drop()：`std::sync::MutexGuard` 不是 `Send`，
    // 只要它在 `.await` 之前还没被编译器确认释放，整个 handler 就不满足
    // axum 的 Handler 约束。块作用域能让编译器确定它在块结束时就没了。
    let (
        run_id,
        response,
        jobs,
        motion_to_generate,
        motion_reuse,
        touch_target,
        card_outcome,
        card_start_wake,
        sandbox_speech,
    ) = {
        let mut scenes = st.scenes.lock().expect("scenes 锁");
        let mut store = st.store.lock().expect("store 锁");

        let Some(run_id) = active_scene_key(&scenes) else {
            return fail(
                StatusCode::CONFLICT,
                ErrorCode::NotFound,
                "还没有活跃的花园实例",
            );
        };

        // ── 去重：同一 (场景, 调用方, requestId) 只受理一次 ──────────────
        match store.lookup_receipt(&run_id, &req.character_id, &req.request_id) {
            Ok(Some((old_fp, old_resp))) => {
                if old_fp == fingerprint {
                    // 内容一致：回放原回执，不新建任何指令。
                    return match serde_json::from_str::<WriteResponse>(&old_resp) {
                        Ok(resp) => Json(resp).into_response(),
                        Err(e) => fail(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            ErrorCode::Internal,
                            format!("旧回执无法还原：{e}"),
                        ),
                    };
                }
                // 内容不同：同一 ID 想干两件不同的事，明确报冲突。
                return fail(
                    StatusCode::CONFLICT,
                    ErrorCode::Conflict,
                    format!(
                        "requestId {} 已受理过不同内容的请求；重试请沿用原内容，新请求请换 ID",
                        req.request_id
                    ),
                );
            }
            Ok(None) => {}
            Err(e) => {
                return fail(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    ErrorCode::Internal,
                    format!("查请求回执失败：{e}"),
                );
            }
        }

        // ── 先把所有要做的动作算完，全成功才落库 ────────────────────────
        // 这样「前半段排了队、后半段报错」不会留下半截副作用。
        let mut accepted: Vec<AcceptedAction> = Vec::new();
        let mut commands: Vec<(String, Option<String>, CommandBody)> = Vec::new();
        let mut new_replies: Vec<Reply> = Vec::new();
        let mut seat_to_take: Option<String> = None;
        // 受理了但要在锁外派给模型的动作作业。
        let mut motion_to_generate: Vec<(crate::motion::MotionJob, Vec<String>)> = Vec::new();
        // 2026-12-17：索引复用命中的动作（reply_id, character_id, 源资产 id）。
        // 源资产是 BVH，必须锁外重定向成 rot-track 才能下发。
        let mut motion_reuse = Vec::new();

        // 2026-12-16：旧扁平路径（steps 为空）同样守「新一轮未带 lookAt 自动停掉旧注视」的规矩。
        // ⚠️ `garden_presence(enter/leave)` 也走这条旧路径（只有 interaction、steps 为空）；
        //    它只是进场/退场，不算「执行了一批行为」，不能因为一次 enter 就把正在看的注视关掉。
        //    纯进/退场请求不做自动清除；离场本身另在下面清记录。
        let is_presence_only = matches!(
            req.interaction,
            Some(crate::protocol::InteractionIntent::Enter)
                | Some(crate::protocol::InteractionIntent::Leave)
        ) && req.speech.is_none()
            && req.motion.is_none()
            && req.expression.is_none()
            && req.move_to.is_none()
            && req.follow.is_none()
            && req.look_at.is_none()
            && req.stop_speech.is_none()
            && req.board.is_none()
            && req.card_action.is_none()
            && req.steps.is_empty();
        let round_look_at = req
            .look_at
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string);
        let had_active_look = scenes
            .get(&run_id)
            .map(|rt| rt.active_look_at.contains_key(&req.character_id))
            .unwrap_or(false);
        let mut auto_cleared_look_at = false;
        if !is_presence_only && round_look_at.is_none() && had_active_look {
            let id = next_command_id(&mut store, &run_id);
            commands.push((
                id,
                None,
                CommandBody::LookAt {
                    character_id: req.character_id.clone(),
                    target: "none".to_string(),
                },
            ));
            auto_cleared_look_at = true;
        }

        // 预先占座（唯一有全局副作用的检查，放前面做）
        if let Some(InteractionIntent::Sit { seat_id }) = &req.interaction {
            match store.try_occupy_seat(&run_id, seat_id, &req.character_id) {
                Ok(true) => {
                    // 换座时清掉该角色原先占着的其他座位，避免一人同时占两把椅子。
                    if let Ok(all) = store.all_seats(&run_id) {
                        for (old_seat, occ) in all {
                            if occ == req.character_id && old_seat != *seat_id {
                                let _ = store.release_seat(&run_id, &old_seat, &req.character_id);
                            }
                        }
                    }
                    seat_to_take = Some(seat_id.clone());
                }
                Ok(false) => {
                    return fail(
                        StatusCode::CONFLICT,
                        ErrorCode::SeatOccupied,
                        "座位在到达前已被占用",
                    );
                }
                Err(e) => {
                    return fail(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        ErrorCode::Internal,
                        format!("占座失败：{e}"),
                    );
                }
            }
        }

        let reply_id = format!("{}::{}", req.character_id, req.request_id);

        // 语音。旧扁平路径保持「无条件入队」的原语义：开关关着/未配置时由
        // `fill_response_with_synthesis` 里的闸门判断优雅跳过（停在队列、不标失败、不拉起 worker）。
        // （2026-12-17：曾在写入口加了 tts 门控，但那会破坏既有单测
        //  `without_tts_speech_waits_rather_than_pretending` 期望的「停在 Synthesizing」语义，故回退。）
        if let Some(SpeechIntent { text, to, voice_id }) = req.speech.clone() {
            // 容量要在**落库之前**问：队列满了就该回 busy，
            // 不能先入库再发现入不了队——那会留下永远不会被播的发言。
            {
                let rt = scenes.get(&run_id).expect("刚取过 key");
                if rt.speech.is_full() {
                    if let Some(seat) = &seat_to_take {
                        store.release_seat(&run_id, seat, &req.character_id).ok();
                    }
                    return fail(
                        StatusCode::SERVICE_UNAVAILABLE,
                        ErrorCode::Busy,
                        format!(
                            "发言队列已满（上限 {}），本条未受理，请稍后重试",
                            rt.speech.capacity()
                        ),
                    );
                }
            }
            let order = new_replies.len() as u64;
            let reply_id_full = format!("{reply_id}::speech");
            // 2026-12-23 审查 M2：结构化目标列表（`to` 仍保留兼容）。
            let target_vec: Vec<String> = to.as_ref().map(|t| t.to_vec()).unwrap_or_default();
            // 2026-12-17 二轮退修（分句首播）：文本按自然句末拆成多句，各成一条 Reply 按序入队；
            // 第 1 句先合成先播，余句后台继续合成（speech_pump 逐条 take_for_synthesis）。
            // 单句不拆（与旧行为一致，replyId 仍是 `…::speech`）；多句时才加 `::s{n}` 后缀。
            let sentences = crate::speech::SpeechQueue::split_sentences(&text);
            if sentences.len() <= 1 {
                new_replies.push(Reply {
                    reply_id: reply_id_full.clone(),
                    character_id: req.character_id.clone(),
                    text,
                    voice_id,
                    to: to.as_ref().map(|t| t.to_vec().join(",")).filter(|s| !s.is_empty()),
                    targets: target_vec.clone(),
                    state: ReplyState::Queued,
                    chunks: vec![],
                    order,
                    created_at: crate::protocol::now_rfc3339(),
                });
            } else {
                for (si, sentence) in sentences.into_iter().enumerate() {
                    new_replies.push(Reply {
                        reply_id: format!("{reply_id_full}::s{si}"),
                        character_id: req.character_id.clone(),
                        text: sentence,
                        voice_id: voice_id.clone(),
                        to: to.as_ref().map(|t| t.to_vec().join(",")).filter(|s| !s.is_empty()),
                        targets: target_vec.clone(),
                        state: ReplyState::Queued,
                        chunks: vec![],
                        order: order + si as u64,
                        created_at: crate::protocol::now_rfc3339(),
                    });
                }
            }
            accepted.push(AcceptedAction {
                request_id: format!("{reply_id}::speech"),
                what: ActionKind::Speech,
            });
        }

        // 移动 / 跟随 / 看向：ID 从持久化计数器取，重启不复用。
        if let Some(target) = req.move_to {
            let id = next_command_id(&mut store, &run_id);
            commands.push((
                id.clone(),
                Some(reply_id.clone()),
                CommandBody::MoveTo {
                    character_id: req.character_id.clone(),
                    target,
                },
            ));
            accepted.push(AcceptedAction {
                request_id: id,
                what: ActionKind::Move,
            });
        }
        if let Some(follow) = req.follow {
            let id = next_command_id(&mut store, &run_id);
            let body = if follow {
                CommandBody::Follow {
                    character_id: req.character_id.clone(),
                    keep_distance_m: crate::protocol::HEARING_NEAR_M,
                }
            } else {
                CommandBody::StopFollow {
                    character_id: req.character_id.clone(),
                }
            };
            commands.push((id.clone(), Some(reply_id.clone()), body));
            accepted.push(AcceptedAction {
                request_id: id,
                what: ActionKind::Follow,
            });
        }
        if let Some(target) = req.look_at.clone() {
            let id = next_command_id(&mut store, &run_id);
            commands.push((
                id.clone(),
                Some(reply_id.clone()),
                CommandBody::LookAt {
                    character_id: req.character_id.clone(),
                    target,
                },
            ));
            accepted.push(AcceptedAction {
                request_id: id,
                what: ActionKind::LookAt,
            });
        }

        if let Some(expression) = req.expression.clone() {
            // 2026-12-16：旧扁平路径里的 expression 以前只进指纹、从不下发；现补成命令。
            let id = next_command_id(&mut store, &run_id);
            commands.push((
                id.clone(),
                Some(reply_id.clone()),
                CommandBody::SetExpression {
                    character_id: req.character_id.clone(),
                    expression,
                },
            ));
            accepted.push(AcceptedAction {
                request_id: id,
                what: ActionKind::Expression,
            });
        }

        // 交互
        if let Some(action) = req.interaction.clone() {
            match action {
                InteractionIntent::Sit { seat_id } => {
                    let id = next_command_id(&mut store, &run_id);
                    commands.push((
                        id.clone(),
                        Some(reply_id.clone()),
                        CommandBody::Sit {
                            character_id: req.character_id.clone(),
                            seat_id,
                        },
                    ));
                    accepted.push(AcceptedAction {
                        request_id: id,
                        what: ActionKind::Interaction,
                    });
                }
                InteractionIntent::Stand => {
                    let id = next_command_id(&mut store, &run_id);
                    commands.push((
                        id.clone(),
                        Some(reply_id.clone()),
                        CommandBody::Stand {
                            character_id: req.character_id.clone(),
                        },
                    ));
                    accepted.push(AcceptedAction {
                        request_id: id,
                        what: ActionKind::Interaction,
                    });
                }
                InteractionIntent::Enter | InteractionIntent::Leave => {
                    let present = matches!(action, InteractionIntent::Enter);
                    // 入场前提是宿主在线；「在场」是 Unity 回报的结果，不是前提。
                    //
                    // ⚠️ 改造后「宿主在线」的判据变了：不再是「有没有人往
                    //    host_streams 里登记过」（那套已删），而是
                    //    「bindings.json 里有没有这条 purpose=garden 绑定」。
                    //    判据换成绑定更有意义：绑定存在 = 它有个花园会话可以接活。
                    let bound = st
                        .control
                        .find_binding(&req.character_id, crate::wake_bridge::GARDEN_PURPOSE)
                        .is_some();
                    if present && !bound {
                        if let Some(seat) = &seat_to_take {
                            store.release_seat(&run_id, seat, &req.character_id).ok();
                        }
                        return fail(
                            StatusCode::CONFLICT,
                            ErrorCode::HostOffline,
                            format!(
                                "{} 没有 purpose=\"garden\" 的会话绑定，暂时进不了场",
                                req.character_id
                            ),
                        );
                    }
                    let id = next_command_id(&mut store, &run_id);
                    commands.push((
                        id.clone(),
                        Some(reply_id.clone()),
                        CommandBody::SetPresence {
                            character_id: req.character_id.clone(),
                            present,
                        },
                    ));
                    accepted.push(AcceptedAction {
                        request_id: id,
                        what: ActionKind::Interaction,
                    });
                }
                InteractionIntent::Touch { target: _ } => {
                    accepted.push(AcceptedAction {
                        request_id: format!("{reply_id}::touch"),
                        what: ActionKind::Interaction,
                    });
                }
            }
        }

        // 动作：先查索引，找不到再生成。生成这一步首轮没接模型要明确失败。
        if let Some(motion) = req.motion.clone() {
            let frames = motion.frames();
            let MotionIntent { prompt, .. } = motion;
            // 在途动作作业的上限，来自 `Limits::motion_queue`。
            //
            // 为什么要在这判：动作走生成时是 GPU 上几十秒的活，
            // 不设上限的话一串请求会把队列堆到显存炸掉，
            // 而且先堆进去的那些也早就不是角色想要的姿态了。
            let inflight = scenes
                .get(&run_id)
                .map(|rt| rt.motion.inflight())
                .unwrap_or(0);
            let limit = st.limits.motion_queue;
            if inflight >= limit {
                // 和发言满一样：先退回已占的座，再回忙碌，不留半截副作用。
                if let Some(seat) = &seat_to_take {
                    store.release_seat(&run_id, seat, &req.character_id).ok();
                }
                return fail(
                    StatusCode::SERVICE_UNAVAILABLE,
                    ErrorCode::Busy,
                    format!("动作生成队列已满（上限 {limit} 条在途），本条未受理，请稍后重试"),
                );
            }

            let rt = scenes.get(&run_id).expect("刚取过 key");
            let posture = rt
                .scene
                .character(&req.character_id)
                .map(|c| c.posture)
                .unwrap_or(Posture::Standing);
            let tags = crate::motion::extract_tags(&prompt);
            let mut candidates = store
                .find_motions(&tags, Some(posture), 50)
                .unwrap_or_default();
            candidates.retain(|e| e.duration_ms == u64::from(frames) * 50);
            match crate::motion::MotionScheduler::plan(&prompt, posture, &candidates) {
                crate::motion::MotionPlan::Reuse(entry) => {
                    // 2026-12-17：索引里存的是源骨架包（MotionSource 的 BVH）。
                    // 不能直接把源包 id 当目标轨道下发（Unity RotTrackClip 只认 rot-track）。
                    // 重定向要读盘/写盘（要拿 store 锁），此刻本线程正持有两把锁，不能在锁内做；
                    // 先登记到 motion_reuse，锁外统一重定向后再派 PlayMotion。
                    let id = next_command_id(&mut store, &run_id);
                    accepted.push(AcceptedAction {
                        request_id: id,
                        what: ActionKind::Motion,
                    });
                    motion_reuse.push((
                        Some(reply_id.clone()),
                        req.character_id.clone(),
                        entry.motion_asset_id.clone(),
                        new_replies.first().map(|reply| reply.reply_id.clone()),
                    ));
                }
                crate::motion::MotionPlan::Generate { tags } => {
                    // 索引里没有，需要生成。
                    // 判据是**动作模块真的配了没有**，不是 adapter 存不存在：
                    // adapter 总在，但一个模块都没配时它什么也干不了。
                    if !st.has_role(crate::models::ModelRole::Motion) {
                        // 关键：动作这一项失败**不拖累台词**。语音已经排队了，
                        // 照常返回已受理的语音，同时把动作的失败写清楚。
                        tracing::warn!(
                            "角色 {} 请求动作「{prompt}」，索引无命中且模型未接通，本项不可用",
                            req.character_id
                        );
                    } else {
                        // 真的排进调度表。以前这里只回 `accepted`、
                        // 既不入表也不派给模型——调用方拿到「已受理」却永远等不到动作。
                        let job = scenes.get_mut(&run_id).expect("刚取过 key").motion.submit_frames(
                            &req.request_id,
                            &req.character_id,
                            &prompt,
                            posture,
                            frames,
                        );
                        motion_to_generate.push((job, tags));
                        accepted.push(AcceptedAction {
                            request_id: req.request_id.clone(),
                            what: ActionKind::Motion,
                        });
                    }
                }
            }
        }

        // 手动停播：玩家按手柄键打断。只在队列里取消，并下发一条 StopSpeech
        // 让 Unity 立刻停；已经在播的动作自然收完（架构稿那条）。
        if let Some(stop) = req.stop_speech.clone() {
            let target = match stop.reply_id.clone() {
                Some(given) => {
                    // 调用方可能拿的是 `WriteResponse.replyId`（`角色::请求`），
                    // 也可能拿的是 `accepted[].requestId`（带 `::speech` 后缀）。
                    // 两者都指向同一条发言，这里统一解析，别让调用方猜。
                    let rt = scenes.get(&run_id).expect("刚取过 key");
                    if rt.speech.get(&given).is_some() {
                        Some(given)
                    } else {
                        let with_suffix = format!("{given}::speech");
                        if rt.speech.get(&with_suffix).is_some() {
                            Some(with_suffix)
                        } else {
                            // 两种写法都不在队列里：照样按给定 ID 下发停播指令，
                            // 但队列里取消不到东西——调用方拿到的如实说明在下面。
                            Some(given)
                        }
                    }
                }
                // 没指定就停这个角色当前在播的那条。
                None => scenes
                    .get(&run_id)
                    .and_then(|rt| rt.speech.playing().map(|r| r.reply_id.clone())),
            };
            match target {
                Some(reply_id) => {
                    // 2026-12-17 二轮退修（分句首播）：一条发言被拆成多个分句 Reply（`<base>::s0, ::s1…`）。
                    // 停播要**整组一起取消**：停 s1 时后面 s2 也不能再播（否则「停」只停了当前句，下一句继续冒出来）。
                    // 若给定的就是组令牌/前缀（如 `…::speech` 或 `…::speech0`），找它的全部分句逐个 cancel。
                    let mut cancelled_any = false;
                    {
                        let rt_mut = scenes.get_mut(&run_id).expect("刚取过 key");
                        let to_cancel: Vec<String> = if rt_mut.speech.get(&reply_id).is_some() {
                            vec![reply_id.clone()]
                        } else {
                            // 也可能是组前缀（不含 `::s{n}` 后缀）：找队内同前缀的所有分句
                            let mut v = Vec::new();
                            for n in 0..64u32 {
                                let cand = format!("{reply_id}::s{n}");
                                if rt_mut.speech.get(&cand).is_some() {
                                    v.push(cand);
                                }
                            }
                            v
                        };
                        for rid in &to_cancel {
                            // 注意用 `split_sentence_suffix`（从右侧拆 `::s{n}`），不能 `split("::s")`：
                            // 请求 ID 里本身可能有 `::s`（例如 `fish::sents-2::speech::s0`）。
                            let base: String = match crate::speech::split_sentence_suffix(rid) {
                                Some((b, _)) => b.to_string(),
                                None => rid.clone(),
                            };
                            let group: Vec<String> = if base != *rid {
                                (0..64u32)
                                    .map(|n| format!("{base}::s{n}"))
                                    .filter(|c| rt_mut.speech.get(c).is_some())
                                    .collect()
                            } else {
                                vec![rid.clone()]
                            };
                            for g in &group {
                                if rt_mut.speech.cancel(g).is_some() {
                                    cancelled_any = true;
                                }
                            }
                        }
                    }
                    if !cancelled_any {
                        // 已经播完 / 已取消的再停一次：不是错误，但要如实说明。
                        tracing::info!("停播请求指向的发言 {reply_id} 已不在队列里");
                    }
                    let id = next_command_id(&mut store, &run_id);
                    commands.push((
                        id.clone(),
                        Some(reply_id.clone()),
                        CommandBody::StopSpeech {
                            character_id: req.character_id.clone(),
                            reply_id: reply_id.clone(),
                        },
                    ));
                    accepted.push(AcceptedAction {
                        request_id: id,
                        what: ActionKind::Speech,
                    });
                }
                None => {
                    // 队列里没有任何在播的：明确报错，别回一个空的 accepted。
                    if let Some(seat) = &seat_to_take {
                        store.release_seat(&run_id, seat, &req.character_id).ok();
                    }
                    return fail(
                        StatusCode::CONFLICT,
                        ErrorCode::Conflict,
                        "没有正在播的发言可停",
                    );
                }
            }
        }

        // ── 写画板（块 4 前置，2026-12-14 加）──────────────────────────────
        //
        // ⚠️ 放在这里（其它动作都算完之后、`accepted.is_empty()` 判断之前）：
        //    · 画板不产生 Unity 指令，所以不进 `commands`
        //    · 但它跟别的写操作共享同一个 requestId 去重（上面的 fingerprint 已经覆盖到
        //      `board` 字段，因为 `write_fingerprint` 是对整个 req 做的指纹）
        //    · 落库要和其它写一起在同一个事务里，避免"板子写了、回执没写"这种半截状态
        // 画板输入校验仍放在这里（非法预览图要当场拒），但贴图落盘与 revision 推进
        // 推迟到下方牌桌等业务校验全部通过之后（2026-12-20 审查 L2），避免业务拒绝时
        // 留下孤儿 PNG 与空跳的版本号。
        let mut board_pending: Option<(
            String,
            Option<(String, String)>,
        )> = None;
        if let Some(b) = req.board.as_ref() {
            // 预览图必须 data 与 mimeType 成对。只给一半是脏数据，明确拒掉而不是猜。
            let img = match b.image.as_ref() {
                Some(i) => {
                    if i.data.trim().is_empty() || i.mime_type.trim().is_empty() {
                        if let Some(seat) = &seat_to_take {
                            store.release_seat(&run_id, seat, &req.character_id).ok();
                        }
                        return bad_request(
                            "画板预览图必须 data 与 mimeType 成对且非空；只想更新矢量就把 image 留空",
                        );
                    }
                    if !i.mime_type.starts_with("image/") {
                        if let Some(seat) = &seat_to_take {
                            store.release_seat(&run_id, seat, &req.character_id).ok();
                        }
                        return bad_request(format!(
                            "画板预览图的 mimeType 必须形如 image/*，收到「{}」",
                            i.mime_type
                        ));
                    }
                    Some((i.data.clone(), i.mime_type.clone()))
                }
                None => None,
            };
            let summary = b
                .summary
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                // 没给摘要就按矢量长度给个如实描述，不让读的人看到空摘要
                .unwrap_or_else(|| format!("画板已更新（矢量 {} 字节）", b.svg.len()));
            board_pending = Some((summary, img));
        }

        // ── 牌桌动作（阶段 B，2026-12-14 加）──────────────────────────────
        //
        // ⚠️ 牌桌是最不能容忍"看起来成功了其实没执行"的场景：一手牌出重了
        //    直接判负。所以这里**先真判**、判过了才 push accepted，
        //    判不过就当场回业务错误（不是静默跳过）。
        //
        // ⚠️ 和画板一样，牌桌不产生 Unity 指令 —— 它的后果是**裁判状态推进**，
        //    由 `CardTable` 自己维护并落库。
        let mut card_outcome: Option<crate::cards::CardActionOutcome> = None;
        if let Some(action) = req.card_action.clone() {
            let now = crate::http::call::now_ms();
            let mut cards = st.cards.lock().expect("cards 锁");
            let table = cards.entry(run_id.clone()).or_insert_with(|| {
                match store.load_card_table(&run_id) {
                    Ok(Some(t)) => t,
                    Ok(None) => crate::cards::CardTable::new(run_id.clone()),
                    Err(e) => {
                        tracing::error!("牌桌恢复失败，本次按新局处理：{e}");
                        crate::cards::CardTable::new(run_id.clone())
                    }
                }
            });

            // 先把座位同步进来：可能刚有人坐下，椅子满了就该开局。
            // 座位来源是库里的 seat 表（`Sit` 动作写的），不是内存 ——
            // 这样进程重启后座位还在。
            let seat_rows = table_seats(&store, &run_id);
            table.try_start_at(&seat_rows, now);

            match table.apply_at(&req.character_id, action, now) {
                Ok(outcome) => {
                    // ⚠️ 牌局必须**当场落盘**，不能等下一轮。
                    //    牌是最不能丢的状态：一次崩溃就让人白打半小时。
                    if let Err(e) = store.save_card_table(&run_id, table) {
                        tracing::error!("牌桌落盘失败（内存中已生效）：{e}");
                        // 落盘失败也继续：这一手已经在内存里生效，
                        // 回滚它会让「牌已经出了」和「状态没变」打架。
                        // 但必须让调用方知道 —— 见下面 response 里的 note。
                    }
                    card_outcome = Some(outcome);
                    accepted.push(AcceptedAction {
                        request_id: format!("{}::card", req.request_id),
                        what: ActionKind::Card,
                    });
                }
                Err(e) => {
                    if let Some(seat) = &seat_to_take {
                        store.release_seat(&run_id, seat, &req.character_id).ok();
                    }
                    drop(cards);
                    return fail(StatusCode::CONFLICT, ErrorCode::BadRequest, e);
                }
            }
        }

        // ── 写画板贴图（业务校验全部通过后才落盘，2026-12-20 审查 L2）──────────
        let mut board_to_save: Option<crate::store::BoardCommit> = None;
        if let (Some(b), Some((summary, img))) = (req.board.as_ref(), board_pending) {
            // 2026-12-19：写画板时把 SVG 渲染成 PNG 贴图并下发 update_board 指令。
            // 复审修复：SVG 渲染已在持锁前完成（pre_rendered_board）；渲染失败时
            // **不递增 revision、沿用旧贴图、不下发 UpdateBoard**，避免旧图配新版本号。
            let (revision, asset_id, push_asset) = crate::board_svg::commit_rendered_board_texture(
                &mut store,
                &run_id,
                pre_rendered_board.clone().unwrap_or_else(|| Err("画板渲染结果缺失".to_string())),
            );
            if let Some(a) = push_asset {
                let id = next_command_id(&mut store, &run_id);
                commands.push((
                    id,
                    None,
                    CommandBody::UpdateBoard {
                        asset_id: a,
                        revision,
                    },
                ));
            }
            board_to_save = Some(crate::store::BoardCommit {
                summary,
                svg: b.svg.clone(),
                image_data: img.as_ref().map(|(d, _)| d.clone()),
                image_mime: img.as_ref().map(|(_, m)| m.clone()),
                revision,
                asset_id,
            });
            accepted.push(AcceptedAction {
                request_id: format!("{}::board", req.request_id),
                what: ActionKind::Board,
            });
        }

        if accepted.is_empty() {
            // 动作因模型未接通而落空、又没有别的动作时，要明确报不可用，
            // 不能回一个空的 accepted 让调用方以为成功了。
            if let Some(seat) = &seat_to_take {
                store.release_seat(&run_id, seat, &req.character_id).ok();
            }
            return if req.motion.is_some() {
                fail(
                    StatusCode::SERVICE_UNAVAILABLE,
                    ErrorCode::HostNotReady,
                    "动作生成未接通：模型子进程还没配置，这条能力暂时不可用",
                )
            } else {
                bad_request("没有任何可执行的动作")
            };
        }

        // ── 先定响应，再把回执 + 指令 + 发言一个事务写下去 ──────────────
        //
        // 顺序很重要：以前是「入内存 → 分别落库，失败只打日志」，
        // 回执没写成也会回 200，客户端不再重试，活就丢了。
        // 现在数据库写成功之前，内存里什么都不改。
        let response = WriteResponse {
            reply_id: reply_id.clone(),
            accepted,
            steps: Vec::new(),
        };
        let response_json = match serde_json::to_string(&response) {
            Ok(j) => j,
            Err(e) => {
                return fail(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    ErrorCode::Internal,
                    format!("响应序列化失败：{e}"),
                );
            }
        };

        // 指令要等 ID 分配完、序列化成 JSON 才能落库。
        let rt_check = scenes.get(&run_id).expect("刚取过 key");
        let _ = rt_check; // 只为确认实例还在
        let mut command_rows: Vec<(String, Option<String>, String)> = Vec::new();
        let mut built_commands: Vec<crate::protocol::SceneCommand> = Vec::new();
        for (id, reply, body) in &commands {
            let cmd = crate::protocol::SceneCommand {
                id: id.clone(),
                reply_id: reply.clone(),
                time: crate::protocol::now_rfc3339(),
                body: body.clone(),
            };
            let json = match serde_json::to_string(&cmd) {
                Ok(j) => j,
                Err(e) => {
                    if let Some(seat) = &seat_to_take {
                        store.release_seat(&run_id, seat, &req.character_id).ok();
                    }
                    return fail(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        ErrorCode::Internal,
                        format!("指令 {id} 序列化失败：{e}"),
                    );
                }
            };
            command_rows.push((id.clone(), reply.clone(), json));
            built_commands.push(cmd);
        }

        if let Err(e) = store.commit_write(crate::store::WriteCommit {
            scene_run_id: &run_id,
            caller: &req.character_id,
            request_id: &req.request_id,
            fingerprint: &fingerprint,
            response_json: &response_json,
            commands: &command_rows,
            replies: &new_replies,
            // 画板与回执同事务（块 4 前置，2026-12-14）
            board: board_to_save,
        }) {
            // 落库失败：内存一点没动过，座位也要退回去。
            if let Some(seat) = &seat_to_take {
                store.release_seat(&run_id, seat, &req.character_id).ok();
            }
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::Internal,
                format!("写请求落库失败，未生效可重试：{e}"),
            );
        }

        // ── 事务成功，现在才发布到内存 ──────────────────────────────────
        let rt = scenes.get_mut(&run_id).expect("刚取过 key");
        for reply in new_replies {
            if let Err(e) = rt.speech.submit(reply) {
                tracing::warn!("发言已落库但入队失败（{e}），等待下次调度");
            }
        }
        for cmd in built_commands {
            rt.append_command(cmd);
        }

        // 2026-12-16：记录/更新该角色主动注视状态（旧扁平路径同样规矩）。
        if let Some(t) = round_look_at.as_deref() {
            if t.eq_ignore_ascii_case("none") {
                rt.active_look_at.remove(&req.character_id);
            } else {
                rt.active_look_at.insert(req.character_id.clone(), t.to_string());
            }
        } else if auto_cleared_look_at {
            rt.active_look_at.remove(&req.character_id);
        }

        // ⚠️ 2026-12-14 修复（猫猫二审 P1-5）：`clear_calling` 原来**全局零调用**。
        //    AI 响应呼叫调 `enter=true` 之后，`calling` 标记会一直留到 30 秒超时，
        //    期间 `/v1/status` 和地图都把这个人画成"呼叫中"——
        //    而它其实已经进场了。这类"状态没配对清理"的表现是界面比事实慢半拍，
        //    用户会以为 AI 没反应、再点一次呼叫。
        //
        //    进出场两条都要清：
        //      · `enter=true` ⇒ 呼叫成功，清掉；
        //      · `leave=true` ⇒ 人走了，呼叫记录也该走（否则叫一个刚走的人会显示"已经在叫了"）。
        let mut card_start_wake: Option<(String, String)> = None;
        let mut sandbox_speech: Option<(String, String, crate::protocol::Vec3)> = None;

        if let Some(crate::protocol::InteractionIntent::Enter)
        | Some(crate::protocol::InteractionIntent::Leave) = req.interaction.as_ref()
        {
            if rt.clear_calling(&req.character_id) {
                tracing::info!("{} 进出场，已清掉呼叫标记", req.character_id);
            }

            let is_leave = matches!(
                req.interaction.as_ref(),
                Some(crate::protocol::InteractionIntent::Leave)
            );
            if is_leave {
                if let Err(e) = store.release_all_seats_of(&run_id, &req.character_id) {
                    tracing::warn!("{} 离场释放座位失败：{e}", req.character_id);
                }
                // 2026-12-16：离场清掉主动注视记录。
                rt.active_look_at.remove(&req.character_id);
            }

            // ⚠️ 同一处修复的另一半（猫猫二审 P1-5 后半句）：
            //    **沙盘权威**下（没有真 VR），`enter/leave` 必须当场改在场态。
            //
            //    原来这里只签一条 `SetPresence` 指令给 Unity，在场状态等 Unity 回报 ——
            //    可 2D 沙盘根本没有 Unity，那条指令永远没人执行，
            //    于是「AI 说我进来了」之后它一直不在场，谁也叫不动它。
            //    这是纯电脑端联调时最典型的卡点（块 4 那套就是没有 Unity 的）。
            //
            //    VR 权威下**不在这里改**：那种情况位置与在场都由 Unity 回报为准，
            //    本地抢先改会和 Unity 的下一帧打架（闪一下又变回去）。
            if rt.scene.authority == crate::scene::SpatialAuthority::Sandbox {
                let present = !is_leave;
                if present
                    && req.character_id != "player"
                    && !rt
                        .scene
                        .snapshot
                        .characters
                        .iter()
                        .any(|c| c.character_id == req.character_id)
                {
                    // 2D 沙盘首次响应呼叫进场：自动在入口安全点落位，保证画布渲染、
                    // 听觉路由 listeners() 与后续 moveTo/Sit 都能找到该角色。
                    // 2026-12-16：默认首次进场落点对齐 Unity「南广场黑门前方形石板区品字形 3 点」
                    // （Unity GardenCharacterPresence.defaultSpawnPoints 同源同坐标：左中、中偏下、右中），
                    // 朝向 yaw=180（从南广场门面向花园内部），沙盘与 VR 模式进场位置 1:1 一致。
                    // 第 4 位起回退到与 Unity SampleCandidate 相同的半径散开兜底（中心 (0,18) 黄金角环绕）。
                    let (sx, sz, syaw) = crate::http::tools::pick_sandbox_spawn_point(
                        &rt.scene.snapshot.characters,
                    );
                    rt.scene
                        .snapshot
                        .characters
                        .push(crate::protocol::CharacterState {
                            character_id: req.character_id.clone(),
                            present: true,
                            transform: crate::protocol::Transform {
                                position: crate::protocol::Vec3::new(sx, 0.0, sz),
                                yaw: syaw,
                            },
                            posture: Posture::Standing,
                            seat_id: None,
                            playing_reply_id: None,
                        });
                    rt.scene
                        .snapshot
                        .characters
                        .sort_by(|a, b| a.character_id.cmp(&b.character_id));
                }
                rt.scene.set_present(&req.character_id, present);
                rt.scene.snapshot.scene_seq += 1;
                // 落盘：重启后这个人的在场态与坐标要还在，否则又回到"叫不动"。
                if let Err(e) = store.save_snapshot(&run_id, &rt.scene.snapshot) {
                    tracing::warn!(
                        "{} 在场态已改但快照落盘失败（内存中生效）：{e}",
                        req.character_id
                    );
                }
            }
        }

        if let Some(InteractionIntent::Stand) = req.interaction.as_ref() {
            if let Err(e) = store.release_all_seats_of(&run_id, &req.character_id) {
                tracing::warn!("{} 起身释放座位失败：{e}", req.character_id);
            }
        }

        // 2D 沙盘权威下同步落地移动与坐姿/起身：没有 Unity 回报事件时，
        // 沙盘快照本身就是空间权威，保证地图视图与前端 2D 画布实时一致。
        if rt.scene.authority == crate::scene::SpatialAuthority::Sandbox {
            let mut snap_dirty = false;
            if let Some(target) = req.move_to {
                if req.character_id == "player" {
                    rt.scene.snapshot.player.position = target;
                    snap_dirty = true;
                } else if let Some(ch) = rt
                    .scene
                    .snapshot
                    .characters
                    .iter_mut()
                    .find(|c| c.character_id == req.character_id)
                {
                    ch.transform.position = target;
                    ch.posture = Posture::Standing;
                    ch.seat_id = None;
                    snap_dirty = true;
                }
            }
            match req.interaction.as_ref() {
                Some(InteractionIntent::Sit { seat_id }) => {
                    let map = crate::map_render::load_scene_map(&st.data_dir);
                    let spot = map.seats.iter().find(|s| s.seat_id == *seat_id);
                    if req.character_id == "player" {
                        if let Some(s) = spot {
                            rt.scene.snapshot.player.position = s.position;
                            rt.scene.snapshot.player.yaw = s.yaw;
                            snap_dirty = true;
                        }
                    } else if let Some(ch) = rt
                        .scene
                        .snapshot
                        .characters
                        .iter_mut()
                        .find(|c| c.character_id == req.character_id)
                    {
                        if let Some(s) = spot {
                            ch.transform.position = s.position;
                            ch.transform.yaw = s.yaw;
                        }
                        ch.posture = Posture::Sitting;
                        ch.seat_id = Some(seat_id.clone());
                        snap_dirty = true;
                    }
                    // 坐上牌桌椅后立即检查是否三椅坐满自动开局。
                    if crate::cards::SEAT_IDS.contains(&seat_id.as_str()) {
                        let now = crate::http::call::now_ms();
                        let mut cards = st.cards.lock().expect("cards 锁");
                        let table = cards.entry(run_id.clone()).or_insert_with(|| {
                            store
                                .load_card_table(&run_id)
                                .ok()
                                .flatten()
                                .unwrap_or_else(|| crate::cards::CardTable::new(run_id.clone()))
                        });
                        let seat_rows = table_seats(&store, &run_id);
                        if table.try_start_at(&seat_rows, now) {
                            let _ = store.save_card_table(&run_id, table);
                            if let Some(first) = table.turn_id().map(str::to_string) {
                                card_start_wake =
                                    Some((first, "三人已入座牌桌，自动发牌开始叫地主".to_string()));
                            }
                        }
                    }
                }
                Some(InteractionIntent::Stand) => {
                    if req.character_id != "player" {
                        if let Some(ch) = rt
                            .scene
                            .snapshot
                            .characters
                            .iter_mut()
                            .find(|c| c.character_id == req.character_id)
                        {
                            ch.posture = Posture::Standing;
                            ch.seat_id = None;
                            snap_dirty = true;
                        }
                    }
                }
                _ => {}
            }
            if snap_dirty {
                rt.scene.snapshot.scene_seq += 1;
                if let Err(e) = store.save_snapshot(&run_id, &rt.scene.snapshot) {
                    tracing::warn!("沙盘快照落盘失败（内存中生效）：{e}");
                }
            }
        }

        // 2D 沙盘权威下（无 Unity 回传录音），AI 提交文字发言后直接走完整听觉路由与上帝视角，
        // 保证前端聊天流/地图气泡可见，且同场其他 AI 能按听觉范围与刹车规则听到。
        if rt.scene.authority == crate::scene::SpatialAuthority::Sandbox {
            if let Some(speech) = req.speech.as_ref() {
                let text = speech.text.trim();
                if !text.is_empty() {
                    let origin = if req.character_id == "player" {
                        rt.scene.player_position()
                    } else {
                        rt.scene
                            .character(&req.character_id)
                            .map(|c| c.transform.position)
                            .unwrap_or_else(|| rt.scene.player_position())
                    };
                    sandbox_speech = Some((req.character_id.clone(), text.to_string(), origin));
                }
            }
        }

        // 有新发言进队：推进一轮，挑出要合成的、以及能立刻下发的播放指令。
        let (_dispatched, jobs) = rt.pump_speech(&run_id, &mut store);

        // 触碰要立刻告诉被碰的那个角色。
        //
        // ⚠️ 改造前这里是 `push_host_event`（塞内存流，零 IO）。现在要发唤醒，
        //    属于网络 IO，**必须在锁外**——所以只把目标收集出来，下面解锁再发。
        let touch_target = req.interaction.as_ref().and_then(|i| match i {
            InteractionIntent::Touch { target } => Some(target.clone()),
            _ => None,
        });

        (
            run_id,
            response,
            jobs,
            motion_to_generate,
            motion_reuse,
            touch_target,
            card_outcome,
            card_start_wake,
            sandbox_speech,
        )
    }; // ← 锁在这里全部释放

    // 沙盘进退场也要同步适配器，避免场景已分配 lane 1 却被降回 lane 0。
    if matches!(req.interaction.as_ref(), Some(InteractionIntent::Enter | InteractionIntent::Leave)) {
        st.sync_active_slots();
    }

    // 动作作业派给模型：锁外做，因为生成是几十秒的活。
    dispatch_motion(st.clone(), run_id.clone(), motion_to_generate);

    // 2026-12-17：索引复用的动作在这里按目标角色重定向成 rot-track 再下发 PlayMotion。
    for (reply_id, character_id, source_asset_id, first_speech_reply_id) in motion_reuse {
        let st3 = st.clone();
        let run_id3 = run_id.clone();
        tokio::spawn(async move {
            deliver_reused_motion(st3, run_id3, reply_id, character_id, source_asset_id, first_speech_reply_id).await;
        });
    }

    // 2D 沙盘权威下，把文字发言同步送入听觉路由 + 上帝视角（锁外，避免持锁 await）。
    if let Some((speaker_id, text, origin)) = sandbox_speech {
        let _ = crate::utterance::deliver_utterance(
            &st,
            crate::utterance::UtteranceInput {
                scene_run_id: run_id.clone(),
                event_id: format!("write-speech-{}", uuid_like()),
                speaker_id,
                text,
                emotion: None,
                origin,
                listeners: None,
                action: None,
                expression: None,
                origin_event_id: Some(format!("write-speech-{}", uuid_like())),
                direct_to: None,
                direct_targets: Vec::new(),
                gaze: None,
                recent: None,
            },
        )
        .await;
    }

    // 坐满三把牌桌椅刚自动开局：记录上帝视角，若首家是 AI 则立即唤醒叫地主。
    if let Some((first, detail)) = card_start_wake {
        st.god.push(
            "cards",
            format!("牌桌：{detail}，轮到 {first} 叫地主"),
            serde_json::json!({
                "sceneRunId": run_id,
                "next": first,
                "started": true,
            }),
        );
        if first != "player" {
            wake_card_turn(st.clone(), &run_id, &first, &detail).await;
        }
    }

    // 牌桌：轮到下一个人就去唤醒他。
    //
    // ⚠️ 必须锁外发（网络 IO）。而且这条唤醒**不计闲聊刹车** ——
    //    3 AI 打牌时每人每轮都要说话，算进 8/10 句刹车会半途熔断。
    //    这条规则落在 `cards` 侧的唤醒文案里，不走 `utterance` 那条链。
    if let Some(outcome) = card_outcome {
        if let Some(next) = outcome.next.as_deref() {
            wake_card_turn(st.clone(), &run_id, next, &outcome.detail).await;
        }
        st.god.push(
            "cards",
            format!("牌桌：{}", outcome.detail),
            serde_json::json!({
                "sceneRunId": run_id,
                "next": outcome.next,
                "settled": outcome.settled,
            }),
        );
    }

    // 触碰通知：锁外发。
    if let Some(target) = touch_target {
        let time = crate::brief::now_hms();
        let body = crate::brief::render_woke(&target, "有人碰了碰你。", &time);
        let report = crate::wake_bridge::deliver_garden_brief(
            &st.http,
            crate::wake_bridge::GardenWake {
                store: &st.control,
                internal_token: &st.internal_token,
                target_id: &target,
                brief: &body,
                event_id: &format!("touch:{}", uuid_like()),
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
                    format!("触碰通知 {target} 成功（{via}）")
                }
                crate::wake_bridge::WakeReport::Silent { reason } => {
                    format!("触碰通知 {target} 未送达：{reason}")
                }
            },
            report.to_json(&target),
        );
    }

    let response = fill_response_with_synthesis(st, run_id, response, jobs).await;
    Json(response).into_response()
}

/// 2026-12-16：2D 沙盘默认首次进场落点（与 Unity `GardenCharacterPresence.defaultSpawnPoints` 1:1 对齐）。
///
/// 老大指定的「南广场黑门前方形石板区」品字形 3 点（Unity 场景实测 Path_MainAxis_01..04 石板区、
/// NavMesh 采样精确命中 y=0，两两间距 1.91 / 1.91 / 2.80 m ≥ 1.2m，全部在可行走区域）：
///   · 0 左中 (-3.40, 15.60)   · 1 中偏下 (-2.00, 14.30)   · 2 右中 (-0.60, 15.60)
/// 朝向 yaw = 180（从南广场门面向花园内部）。
/// 前 3 位按到场顺序取品字点；第 4 位起回退半径散开兜底（中心 (0,18)，黄金角环绕，间距 ≥ 1.0m）。
pub(crate) const SANDBOX_SPAWN_POINTS: [(f64, f64, f64); 3] = [
    (-3.40, 15.60, 180.0),
    (-2.00, 14.30, 180.0),
    (-0.60, 15.60, 180.0),
];

/// 给新进场的沙盘角色选一个默认首次进场落点 → (x, z, yaw)。
/// `existing` 是当前 snapshot.characters（含已在场的角色）。
pub(crate) fn pick_sandbox_spawn_point(
    existing: &[crate::protocol::CharacterState],
) -> (f64, f64, f64) {
    let too_close = |x: f64, z: f64, min_dist: f64| -> bool {
        existing.iter().any(|c| {
            let p = &c.transform.position;
            let dx = p.x - x;
            let dz = p.z - z;
            (dx * dx + dz * dz).sqrt() < min_dist
        })
    };
    // 1) 品字 3 个固定落点（前 3 位到场，间距要求 1.0m 与 Unity minSpawnSpacing 一致）
    for (x, z, yaw) in SANDBOX_SPAWN_POINTS {
        if !too_close(x, z, 1.0) {
            return (x, z, yaw);
        }
    }
    // 2) 第 4 位起 / 固定点被占满：半径散开兜底。
    // 与 Unity GardenCharacterPresence.SampleCandidate 完全同公式：
    //   index 0 -> 中心 (0,18)；index>=1 -> 黄金角 (index-1)*137.5°，半径 spawnRadius * Lerp(0.5,1,(index%3)/2)
    //   Unity 的 spawnRadius = 2.5，minSpawnSpacing = 1.0。
    let center = (0.0_f64, 18.0_f64);
    let spawn_radius = 2.5_f64;
    for index in 0..12usize {
        let (x, z) = if index == 0 {
            center
        } else {
            let angle = (index as f64 - 1.0) * 137.5_f64.to_radians();
            let t = (index % 3) as f64 / 2.0; // 0.0 / 0.5 / 1.0
            let radius = spawn_radius * (0.5 + (1.0 - 0.5) * t);
            (
                center.0 + angle.cos() * radius,
                center.1 + angle.sin() * radius,
            )
        };
        if !too_close(x, z, 1.0) {
            return (x, z, 180.0);
        }
    }
    // 极端情况（全满）：仍返回第一个固定点避免落空。
    let p = SANDBOX_SPAWN_POINTS[0];
    (p.0, p.1, p.2)
}

/// 把动作作业派给模型子进程。
///
/// **锁外、后台**：动作生成是 GPU 上几十秒的活，在请求路径里等会把这个
/// HTTP 请求挂死，也会把会话拖住。这里只负责起任务，结果通过场景事件回来。
///
/// 失败处理：作业标 `Failed` 并记原因，**台词照常播**（架构稿那条：
/// 动作失败不拖累语音）。
fn dispatch_motion(
    st: Arc<AppState>,
    run_id: String,
    jobs: Vec<(crate::motion::MotionJob, Vec<String>)>,
) {
    if jobs.is_empty() {
        return;
    }
    let Some(adapter) = st.adapter.clone() else {
        tracing::warn!("{} 条动作等待生成，但动作模块未接通", jobs.len());
        for (job, _) in jobs {
            mark_motion_failed(&st, &run_id, &job.request_id, "动作模块未接通");
        }
        return;
    };
    if !st.has_role(crate::models::ModelRole::Motion) {
        for (job, _) in jobs {
            mark_motion_failed(&st, &run_id, &job.request_id, "动作模块未配置 program");
        }
        return;
    }

    for (job, tags) in jobs {
        let st2 = st.clone();
        let run_id2 = run_id.clone();
        let adapter2 = adapter.clone();
        let prompt = job.prompt.clone();
        tokio::spawn(async move {
            // 先把状态推进到 Generating。漏了这一步，后面的
            // `mark_generated`（要求状态是 Generating）会静默返回 false，
            // 作业永远停在 Queued，播放指令也就永远发不出去——
            // 表现是「模型明明回了结果，Unity 却一条指令都没收到」。
            let lane = {
                let mut scenes = st2.scenes.lock().expect("scenes 锁");
                let mut lane = 0u8;
                if let Some(rt) = scenes.get_mut(&run_id2) {
                    rt.motion.mark_generating(&job.request_id);
                    lane = lane_for_character(rt, &job.character_id);
                }
                lane
            };
            match adapter2.generate_motion_on(lane, &prompt, job.posture, job.frames).await {
                crate::models::JobOutcome::Ok(m) => {
                    // ① 源 BVH 落盘为 MotionSource + 登记动作索引（复用命中靠索引；它存的是源包）。
                    {
                        let store = st2.store.lock().expect("store 锁");
                        let meta = crate::protocol::AssetMeta {
                            asset_id: m.asset_id.clone(),
                            kind: crate::protocol::AssetKind::MotionSource,
                            bytes: m.bytes.len() as u64,
                            scene_run_id: run_id2.clone(),
                            allowed_characters: vec![],
                            created_at: crate::protocol::now_rfc3339(),
                        };
                        if let Err(e) = store.put_asset(&meta, &m.bytes) {
                            tracing::error!("动作包 {} 落盘失败：{e}", m.asset_id);
                            drop(store);
                            let reason = format!("源动作包 {} 落盘失败：{e}", m.asset_id);
                            mark_motion_failed(&st2, &run_id2, &job.request_id, &reason);
                            return;
                        }
                        let entry = crate::protocol::MotionIndexEntry {
                            motion_asset_id: m.asset_id.clone(),
                            prompt: job.prompt.clone(),
                            tags,
                            posture: job.posture,
                            source_skeleton: m.source_skeleton.clone(),
                            duration_ms: m.duration_ms,
                            model_config: Some(crate::models::ModelRole::Motion.as_str().into()),
                            created_at: crate::protocol::now_rfc3339(),
                        };
                        if let Err(e) = store.insert_motion(&entry) {
                            // 登记失败只影响「以后能不能复用」，不影响这一条播放。
                            tracing::warn!("动作 {} 登记索引失败：{e}", m.asset_id);
                        }
                    }
                    // ② 按角色重定向：BVH → rot-track v1（MotionTarget）。
                    //    失败 ⇒ 作业标 Failed 并写清原因，不把源 BVH 当轨道下发。
                    // 2026-12-18 评审 M2：重定向是同步读盘 + 算骨架 + 写盘，不能占着 Tokio 异步线程跑，
                    // 移进 spawn_blocking（与索引复用分支同款）；失败语义不变：Err / 任务异常都走 mark_motion_failed。
                    let st_rt = st2.clone();
                    let run_rt = run_id2.clone();
                    let src_rt = m.asset_id.clone();
                    let ch_rt = job.character_id.clone();
                    let target = match tokio::task::spawn_blocking(move || {
                        super::motion_delivery::retarget_for_character(&st_rt, &run_rt, &src_rt, &ch_rt)
                    })
                    .await
                    {
                        Ok(Ok(t)) => t,
                        Ok(Err(reason)) => {
                            tracing::warn!("动作 {} 重定向失败：{reason}", m.asset_id);
                            mark_motion_failed(&st2, &run_id2, &job.request_id, &reason);
                            return;
                        }
                        Err(e) => {
                            let reason = format!("重定向任务异常：{e}");
                            tracing::warn!("动作 {} 重定向任务异常：{e}", m.asset_id);
                            mark_motion_failed(&st2, &run_id2, &job.request_id, &reason);
                            return;
                        }
                    };
                    let mut scenes = st2.scenes.lock().expect("scenes 锁");
                    if let Some(rt) = scenes.get_mut(&run_id2) {
                        if !rt.motion.get(&job.request_id).is_some_and(|current| {
                            current.state == crate::motion::MotionJobState::Generating
                        }) {
                            return;
                        }
                        let mut store = st2.store.lock().expect("store 锁");
                        match super::motion_delivery::persist_motion_command(
                            &mut store, &run_id2, Some(job.request_id.clone()),
                            &job.character_id, &target, None,
                        ) {
                            Ok(cmd) => {
                                rt.motion.mark_generated(&job.request_id, &m.asset_id);
                                rt.motion.mark_retargeted(&job.request_id, &target);
                                rt.append_command(cmd);
                            }
                            Err(reason) => {
                                tracing::error!("{reason}");
                                rt.motion.fail(&job.request_id, &reason);
                            }
                        }
                    }
                }
                other => {
                    let reason = format!("动作生成失败：{:?}", other.error_code());
                    mark_motion_failed(&st2, &run_id2, &job.request_id, &reason);
                }
            }
        });
    }
}

/// 索引复用命中的动作：按角色把源 BVH 重定向成 rot-track 后下发 PlayMotion。
///
/// 失败（角色无规格 / 重定向失败）⇒ 记日志，不伪造 done。复用路径原本没有作业状态机，
/// 这里只尽力下发，失败了调用方看到的仍是 accepted 的指令 id——因此要把原因打到日志，
/// 并在 `/v1/status` 的 motion 诊断里能看见（见 `god` 事件）。
pub(super) async fn deliver_reused_motion(
    st: Arc<AppState>,
    run_id: String,
    reply_id: Option<String>,
    character_id: String,
    source_asset_id: String,
    first_speech_reply_id: Option<String>,
) {
    let st2 = st.clone();
    let run2 = run_id.clone();
    let source2 = source_asset_id.clone();
    let ch2 = character_id.clone();
    let target = match tokio::task::spawn_blocking(move || {
        super::motion_delivery::retarget_for_character(&st2, &run2, &source2, &ch2)
    })
    .await
    {
        Ok(Ok(t)) => t,
        Ok(Err(reason)) => {
            tracing::warn!("复用的动作 {source_asset_id} 重定向失败（{character_id}）：{reason}");
            st.god.push(
                "motion",
                format!("动作复用重定向失败（{character_id}）：{reason}"),
                serde_json::json!({ "characterId": character_id, "sourceAssetId": source_asset_id, "reason": reason }),
            );
            return;
        }
        Err(e) => {
            tracing::warn!("复用的动作 {source_asset_id} 重定向任务异常：{e}");
            return;
        }
    };
    if let Err(reason) = super::motion_delivery::wait_for_speech_start(
        &st, &run_id, first_speech_reply_id.as_deref()
    ).await {
        tracing::warn!("复用动作 {source_asset_id} 未起播：{reason}");
        return;
    }
    let mut scenes = st.scenes.lock().expect("scenes 锁");
    let Some(rt) = scenes.get_mut(&run_id) else {
        return;
    };
    let mut store = st.store.lock().expect("store 锁");
    match super::motion_delivery::persist_motion_command(
        &mut store, &run_id, reply_id, &character_id, &target, None,
    ) {
        Ok(cmd) => rt.append_command(cmd),
        Err(reason) => tracing::error!("{reason}"),
    }
}

/// 把一条动作作业标成失败并记原因。
fn mark_motion_failed(st: &Arc<AppState>, run_id: &str, request_id: &str, reason: &str) {
    tracing::warn!("动作作业 {request_id} 失败：{reason}");
    let mut scenes = st.scenes.lock().expect("scenes 锁");
    if let Some(rt) = scenes.get_mut(run_id) {
        rt.motion.fail(request_id, reason);
    }
}

/// 2026-12-17：按角色给并发车道号（0 = 第一套生成核，1 = 第二套）。
///
/// 分配规则：当前场景在场角色（按 id 排序）里该角色的序号 % active_slots。
/// - active_slots == 1 时恒返回 0（全部走主车道，退化成原来的串行）。
/// - active_slots == 2 时两位在场角色各占一条车道，互不排队。
/// - 不在场/找不到序号时，用 character_id 的稳定哈希兜底（仍为 0/1）。
pub(super) fn lane_for_character(rt: &crate::http::state::SceneRuntime, character_id: &str) -> u8 {
    if rt.active_slots < 2 {
        return 0;
    }
    let mut present: Vec<&String> = rt
        .scene
        .present
        .iter()
        .filter(|(k, p)| **p && k.as_str() != "player")
        .map(|(k, _)| k)
        .collect();
    present.sort();
    if let Some(idx) = present.iter().position(|k| k.as_str() == character_id) {
        return (idx % 2) as u8;
    }
    // 兜底：稳定哈希到 0/1（不依赖 Rust 的随机 HashMap 种子）。
    let h = character_id
        .bytes()
        .fold(0u32, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u32));
    (h % 2) as u8
}

/// 锁外执行合成，把音频段回填进队列，再推进一次下发播放。
///
/// 没有模型适配器时**什么都不做**：发言会停在 `Synthesizing`，
/// 不会假装合成成功，也不会下发一条没有音频的播放指令。
///
/// 2026-12-17 并发模式：每位角色分到自己的车道（见 [`lane_for_character`]），
/// 不同角色的合成彼此并发 await（各自 tokio::spawn），不再一人一句地排队。
/// 同一条发言的多个 job 仍按原语义逐个处理。
pub(super) async fn fill_response_with_synthesis(
    st: Arc<AppState>,
    run_id: String,
    response: WriteResponse,
    jobs: Vec<crate::speech_pump::SynthesisJob>,
) -> WriteResponse {
    if jobs.is_empty() {
        return response;
    }
    let Some(adapter) = st.adapter.clone() else {
        tracing::warn!(
            "{} 条发言等待合成，但 TTS 未接通（模型子进程未配置），暂不推进",
            jobs.len()
        );
        return response;
    };

    // 先给每条 job 定车道（读一次场景态即可，之后并发执行）。
    let mut planned: Vec<(crate::speech_pump::SynthesisJob, u8)> = Vec::with_capacity(jobs.len());
    {
        let scenes = st.scenes.lock().expect("scenes 锁");
        for job in jobs {
            let lane = match scenes.get(&run_id) {
                Some(rt) => lane_for_character(rt, &job.character_id),
                None => 0,
            };
            planned.push((job, lane));
        }
    }

    // 2026-12-17 联调优化（`asyncTtsAck`）：写入回执**异步返回**——合成与落盘在后台任务里做，
    // 不阻塞工具调用；失败仍走 `fail_synthesis` + 暂停推进（状态可查 `/v1/status` 的 reply/speechQueue）。
    // `asyncTtsAck=false` 回退旧行为（等全部合成完再返回）。
    if st.link_opt().async_tts_ack {
        for (job, lane) in planned {
            let st_job = st.clone();
            let run_id_job = run_id.clone();
            let adapter_job = adapter.clone();
            let reply_id = job.reply_id.clone();
            let character_id = job.character_id.clone();
            st.ops.timeline.push(
                "tts_dispatch",
                &reply_id,
                &character_id,
                serde_json::json!({ "lane": lane, "asyncAck": true, "textChars": job.text.chars().count() }),
            );
            tokio::spawn(async move {
                synthesize_one_job(st_job, run_id_job, adapter_job, job, lane).await;
            });
        }
        return response;
    }

    // 旧行为：并发生成，每条 job 一个任务，各走自己的车道；全部收尾后返回。
    let mut handles = Vec::with_capacity(planned.len());
    for (job, lane) in planned {
        let st_job = st.clone();
        let run_id_job = run_id.clone();
        let adapter_job = adapter.clone();
        handles.push(tokio::spawn(async move {
            synthesize_one_job(st_job, run_id_job, adapter_job, job, lane).await
        }));
    }
    for h in handles {
        let _ = h.await;
    }

    response
}

/// 时间线是否开启（`timeline_trace`）。
fn trace_on_for(st: &AppState) -> bool {
    st.link_opt().timeline_trace
}

/// 单条发言的合成 + 回填（并发任务体）。逻辑与原串行版一致，只多了 lane 参数。
///
/// 2026-12-17 二轮退修（分句首播）：改成返回 boxed future（而非 `async fn`）——
/// 它完成后要把同组下一句交给 `fill_response_with_synthesis` 再 `spawn` 回自己，
/// 若用 `async fn` 的 opaque 返回类型，rustc 计算类型时会报 E0391 cycle。
fn synthesize_one_job(
    st: Arc<AppState>,
    run_id: String,
    adapter: super::state::SharedAdapter,
    job: crate::speech_pump::SynthesisJob,
    lane: u8,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    Box::pin(async move {
    synthesize_one_job_inner(st, run_id, adapter, job, lane).await;
    })
}

async fn synthesize_one_job_inner(
    st: Arc<AppState>,
    run_id: String,
    adapter: super::state::SharedAdapter,
    job: crate::speech_pump::SynthesisJob,
    lane: u8,
) {
    // 2026-12-17：按说话角色解析音色（VoiceStore 的 resolved 路径 + speed + volume），
    // 一起交给 speech_output worker；以前只传一个 voiceId，worker 拿不到参考音色文件。
    let voice_spec = {
        let voices = st.voices.lock().unwrap_or_else(|p| p.into_inner());
        let resolved = voices.resolve(&job.character_id);
        crate::models::VoiceSpec {
            voice_id: if resolved.voice_id.is_empty() {
                job.voice_id.clone()
            } else {
                Some(resolved.voice_id.clone())
            },
            voice_path: if resolved.path.is_empty() {
                None
            } else {
                Some(resolved.path.clone())
            },
            speed: resolved.speed,
            volume: resolved.volume,
        }
    };
    if trace_on_for(&st) {
        st.ops.timeline.push(
            "tts_start",
            &job.reply_id,
            &job.character_id,
            serde_json::json!({ "lane": lane, "voiceId": voice_spec.voice_id, "speed": voice_spec.speed }),
        );
    }
    match adapter
        .synthesize_with_voice_on(lane, &job.text, &voice_spec)
        .await
    {
        crate::models::JobOutcome::Ok(syn) => {
            // 2026-12-17 联调优化：记录实际参考音色指纹（路径+回退原因），回退时显式告警（不回退失败）。
            let vi = syn.voice_info.clone();
            let wav_len: usize = syn.chunks.iter().map(|c| c.bytes.len()).sum();
            let dur_ms: u64 = syn.chunks.iter().map(|c| c.duration_ms).sum();
            if vi.fallback {
                tracing::warn!(
                    "TTS 音色回退：角色 {} reply {} 用了默认声线（原因：{}）；请求 voicePath={:?}",
                    job.character_id, job.reply_id, vi.reason, voice_spec.voice_path
                );
                st.god.push(
                    "voice_fallback",
                    format!("{} 的语音回退了默认声线：{}", job.character_id, vi.reason),
                    serde_json::json!({ "replyId": job.reply_id, "requested": voice_spec.voice_path, "voice": vi.to_json() }),
                );
            }
            if trace_on_for(&st) {
                st.ops.timeline.push(
                    "tts_ready",
                    &job.reply_id,
                    &job.character_id,
                    serde_json::json!({
                        "lane": lane,
                        "elapsedMs": syn.elapsed_ms,
                        "measuredMs": 0,
                        "wavBytes": wav_len,
                        "durationMs": dur_ms,
                        "voice": vi.to_json(),
                    }),
                );
            }
            let mut scenes = st.scenes.lock().expect("scenes 锁");
            let mut store = st.store.lock().expect("store 锁");
            let Some(rt) = scenes.get_mut(&run_id) else {
                return;
            };

            let mut chunks = Vec::new();
            for (i, c) in syn.chunks.iter().enumerate() {
                let asset_id = safe_file_name(&format!("{}-chunk-{i}", job.reply_id));
                let meta = crate::protocol::AssetMeta {
                    asset_id: asset_id.clone(),
                    kind: crate::protocol::AssetKind::Speech,
                    bytes: c.bytes.len() as u64,
                    scene_run_id: run_id.clone(),
                    allowed_characters: vec![],
                    created_at: crate::protocol::now_rfc3339(),
                };
                if let Err(e) = store.put_asset(&meta, &c.bytes) {
                    tracing::error!("音频段 {asset_id} 落盘失败：{e}");
                    continue;
                }
                chunks.push(crate::protocol::AudioChunk {
                    chunk_index: i as u32,
                    asset_id,
                    duration_ms: c.duration_ms,
                });
            }

            // 晚到保护：这期间可能已被取消。
            if !crate::speech_pump::finish_synthesis(&mut rt.speech, &job.reply_id, chunks) {
                tracing::info!("发言 {} 已被取消，合成结果丢弃", job.reply_id);
                return;
            }
            // 2026-12-17 二轮退修（分句首播）：pump 挑出的后续待合成任务要真的派发去合成，
            // 否则同一组的分句（s1/s2…）会停在 Synthesizing 没人管（分句流式必须）。
            let (_dispatched, follow_jobs) = rt.pump_speech(&run_id, &mut store);
            let finish_meta = (syn.chunks.len(), syn.elapsed_ms);
            drop(store);
            drop(scenes);
            if !follow_jobs.is_empty() {
                let st2 = st.clone();
                let run2 = run_id.clone();
                let empty = crate::protocol::WriteResponse {
                    reply_id: String::new(),
                    accepted: Vec::new(),
                    steps: Vec::new(),
                };
                // 类型擦除掉递归（synthesize_one_job → fill_response_with_synthesis → spawn → synthesize_one_job），
                // 否则 rustc 计算 opaque type 时报告 cycle。
                let fut: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> = Box::pin(async move {
                    let _ = fill_response_with_synthesis(st2, run2, empty, follow_jobs).await;
                });
                tokio::spawn(fut);
            }
            if trace_on_for(&st) {
                st.ops.timeline.push(
                    "tts_finish",
                    &job.reply_id,
                    &job.character_id,
                    serde_json::json!({ "lane": lane, "chunks": finish_meta.0, "elapsedMs": finish_meta.1 }),
                );
            }
        }
        other => {
            // 2026-12-17：若是「开关刚被关掉 / 模块已停用」（闸门拒绝），
            // 这不是合成失败，属于优雅跳过：把发言留在队列里等重新打开，
            // 不标失败、不刷错误日志。
            if crate::models::subprocess::failure_kind(&other)
                == Some(crate::models::subprocess::FailureKind::Disabled)
            {
                tracing::info!(
                    "发言 {} 未合成：speechOutput 开关已关闭（优雅跳过，保留在队列）",
                    job.reply_id
                );
                return;
            }
            tracing::warn!(
                "发言 {} 合成失败（{:?}），本条标记失败",
                job.reply_id,
                other.error_code()
            );
            let follow_jobs: Vec<crate::speech_pump::SynthesisJob>;
            let failed;
            {
                let mut scenes = st.scenes.lock().expect("scenes 锁");
                let mut store = st.store.lock().expect("store 锁");
                let Some(rt) = scenes.get_mut(&run_id) else {
                    return;
                };
                failed = rt.speech.fail_synthesis(&job.reply_id, "合成失败");
                let (_d, jobs) = rt.pump_speech(&run_id, &mut store);
                follow_jobs = jobs;
            }
            // 失败也要把下一句（或下一位）派发出去，队列不能停摆。
            if !follow_jobs.is_empty() {
                let empty = crate::protocol::WriteResponse {
                    reply_id: String::new(),
                    accepted: Vec::new(),
                    steps: Vec::new(),
                };
                let _ = fill_response_with_synthesis(st.clone(), run_id.clone(), empty, follow_jobs).await;
            }
            if failed {
                let continuation: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> =
                    Box::pin(super::steps::on_speech_terminal(&st, &run_id, &job.reply_id));
                continuation.await;
            }
        }
    }
}

/// 取下一个指令 ID。走持久化计数器，重启后不复用。
pub(super) fn next_command_id(store: &mut crate::store::Store, run_id: &str) -> String {
    match store.next_counter(run_id, "command") {
        Ok(n) => format!("cmd-{n}"),
        Err(e) => {
            // 计数器坏了就退回时间戳，别让整个请求失败，但必须留痕。
            tracing::error!("指令计数器不可用（{e}），退回时间戳 ID");
            format!("cmd-{}", uuid_like())
        }
    }
}

// ⚠️ 原 `persist_event` 已删除（改造点）。
//
// 它把「刚塞进内存流的那条宿主事件」同步写进 `host_history` 表。改造后
// `host_streams` 整个机制已拆（宿主不再来拉），这条函数没有数据源也没有
// 消费方：花园的通知走 `purpose="garden"` 唤醒（`crate::wake_bridge`），
// 「某个角色当时感知到了什么」这件事由唤醒报文本身承载，
// 而 `store.push_history` 的读取方（`/v1/read` 的 `History` 查询）仍然可用。
//
// 为什么不留着「以防万一」：留着它就是留一条永远不会被调到、但看起来还在
// 工作的路径。下一个人改历史表时会先改它，然后发现改了个死代码。

/// 写请求的内容指纹。只取会影响副作用的字段。
///
/// 顺序固定：先把各字段按固定顺序拼成规范串再哈希，
/// 避免「同内容不同字段顺序」被误判成不同请求。
pub(super) fn write_fingerprint(req: &WriteRequest) -> String {
    let mut h: u64 = 1469598103934665603;
    let mut feed = |s: &str| {
        for b in s.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(1099511628211);
        }
        // 字段分隔符，防止 "ab"+"c" 和 "a"+"bc" 撞车
        h ^= 0xFF;
        h = h.wrapping_mul(1099511628211);
    };

    feed(&req.character_id);
    feed(&req.request_id);

    // 2026-12-16：steps 形态的指纹把整组步骤的规范 JSON 也喂进去（含顺序）。
    if !req.steps.is_empty() {
        feed("steps");
        if let Ok(js) = serde_json::to_string(&req.steps) {
            feed(&js);
        }
    }

    if let Some(s) = &req.speech {
        feed("speech");
        feed(&s.text);
        let to_key = s.to.as_ref().map(|t| t.to_vec().join(",")).unwrap_or_default();
        feed(&to_key);
        feed(s.voice_id.as_deref().unwrap_or(""));
    }
    if let Some(m) = &req.motion {
        feed("motion");
        feed(&m.prompt);
        feed(&m.frames().to_string());
    }
    if let Some(e) = &req.expression {
        feed("expr");
        feed(e);
    }
    if let Some(p) = &req.move_to {
        feed("move");
        feed(&format!("{}:{}:{}", p.x, p.y, p.z));
    }
    if let Some(f) = req.follow {
        feed("follow");
        feed(if f { "on" } else { "off" });
    }
    if let Some(l) = &req.look_at {
        feed("look");
        feed(l);
    }
    if let Some(i) = &req.interaction {
        match i {
            InteractionIntent::Sit { seat_id } => {
                feed("sit");
                feed(seat_id);
            }
            InteractionIntent::Stand => feed("stand"),
            InteractionIntent::Touch { target } => {
                feed("touch");
                feed(target);
            }
            InteractionIntent::Enter => feed("enter"),
            InteractionIntent::Leave => feed("leave"),
        }
    }

    // 画板必须进指纹（2026-12-14，块 4 前置）。
    //
    // ⚠️⚠️ 漏了它的后果是**静默丢数据**，而且很难查：
    //    同一个 requestId 但画板内容不同时，指纹算出来一样 ⇒ 被当成"重复提交"
    //    ⇒ 直接回放旧回执、新内容一个字节都没写进去，调用方还收到 200。
    //    实测撞到：`board_write_uses_same_request_id_dedup_as_other_writes` 里
    //    "同一 ID 换内容应 409" 那条拿到的是 200。
    //    ⇒ 摘要、svg、图的 data/mime 四样都要进指纹。
    if let Some(b) = &req.board {
        feed("board");
        feed(b.summary.as_deref().unwrap_or(""));
        feed(&b.svg);
        match &b.image {
            Some(i) => {
                feed("img");
                feed(&i.data);
                feed(&i.mime_type);
            }
            None => feed("noimg"),
        }
    }

    if let Some(stop) = &req.stop_speech {
        feed("stop_speech");
        feed(stop.reply_id.as_deref().unwrap_or(""));
    }

    if let Some(ca) = &req.card_action {
        feed("card_action");
        match ca {
            crate::protocol::CardActionIntent::Bid => feed("bid"),
            crate::protocol::CardActionIntent::Rob => feed("rob"),
            crate::protocol::CardActionIntent::PassBid => feed("pass_bid"),
            crate::protocol::CardActionIntent::Pass => feed("pass"),
            crate::protocol::CardActionIntent::Play { cards } => {
                feed("play");
                for c in cards {
                    feed(c);
                }
            }
        }
    }

    format!("{h:016x}")
}

/// 从库里读牌桌三个座位的占用情况，喂给 `CardTable::try_start_at`。
///
/// # 为什么座位从库里读而不是从内存
///
/// 座位是 `InteractionIntent::Sit` 那一支写进 `seat` 表的（`try_occupy_seat`）。
/// 内存里没有一份座位副本 —— 只有 `CharacterState::seat_id`，而那是 Unity
/// 回报的现场快照，进程重启后要等 Unity 再报一次才有。
/// 库里的 `seat` 表是**立刻就有**的那份，重启后依然在。
///
/// ⚠️ 读不出来就返回空表（= 三把椅子都空着 ⇒ 不会开局）。
///    这比"猜一个座位"安全：猜错了会给人发一手别人的牌。
fn table_seats(store: &crate::store::Store, run_id: &str) -> Vec<(String, Option<String>)> {
    crate::cards::SEAT_IDS
        .iter()
        .map(|seat_id| {
            let who = store.seat_occupant(run_id, seat_id).ok().flatten();
            (seat_id.to_string(), who)
        })
        .collect()
}

/// 轮到某人打牌 ⇒ 唤醒他，并在文案尾部附上**当前手牌与能出的参数格式**。
///
/// # 为什么把牌附在唤醒消息尾部，而不是让他自己调 garden_read
///
/// 一轮牌要经历「唤醒 → 读状态 → 出牌」两次往返。把状态直接附在唤醒里
/// 就省掉一次往返，而斗地主的节奏**需要快**：一圈三个人，每人两次往返
/// 就是六次，慢到玩家会以为卡住了。
///
/// # 为什么这条唤醒不计闲聊刹车
///
/// 3/8/10 句刹车是防「AI 之间没完没了地闲聊」。打牌是**被规则驱动的轮转发言**，
/// 一场牌局每人要说几十句。计入刹车的话，打不到一半就会被硬切断，
/// 表现是"牌局突然没人动了"，而且没有任何报错。
///
/// ⚠️ 这里**不走** `utterance::deliver_utterance`（那条链里有刹车），
///    直接调 `wake_bridge::deliver_garden_brief`。
pub(super) async fn wake_card_turn(st: Arc<AppState>, run_id: &str, target: &str, detail: &str) {
    // 取一份「这个人的视角」：手牌、桌面、剩余时间。
    let view = {
        let now = crate::http::call::now_ms();
        let cards = st.cards.lock().expect("cards 锁");
        cards.get(run_id).map(|t| t.view_for(target, now))
    };

    let Some(view) = view else {
        tracing::warn!("唤醒 {target} 打牌时牌桌不在了（{run_id}），跳过这一轮");
        return;
    };

    let mut brief = String::new();
    brief.push_str(&format!("【VR花园·牌桌】"));
    // ⚠️ 2026-12-14 修复（猫猫二审 P1-6）：原来不分阶段，叫地主时也告诉它
    //    「你是这一轮的首出，随便出」+ `op:"play"`。AI 照着发 play 会被裁判
    //    直接拒（那时还没定地主，桌上没有可出的牌），一来一回白跑一轮。
    //
    //    现在按 `view.phase` 分支：叫牌阶段只说叫/不叫，出牌阶段才说出牌。
    match view.phase {
        crate::protocol::CardPhase::Bidding => {
            brief.push_str("叫地主阶段，轮到你了。\n");
            brief.push_str(&format!("刚才：{detail}\n"));
            let bids = if view.bid_history.is_empty() {
                "还没有人叫。".to_string()
            } else {
                view.bid_history
                    .iter()
                    .map(|b| format!("{} {}", b.by, match b.action.as_str() {
                        "bid" => "叫地主",
                        "rob" => "抢地主",
                        _ => "不叫",
                    }))
                    .collect::<Vec<_>>()
                    .join("；")
            };
            brief.push_str(&format!("叫牌记录：{bids}\n"));
            brief.push_str(
                "要就叫：garden_write(cardAction={\"op\":\"bid\"})；\
                 不要就叫：garden_write(cardAction={\"op\":\"pass_bid\"})。",
            );
        }
        crate::protocol::CardPhase::Playing => {
            brief.push_str("轮到你出牌了。");
            brief.push_str(&format!("刚才：{detail}\n"));
            brief.push_str(&format!(
                "你的手牌（{} 张）：{}\n",
                view.hand.len(),
                if view.hand.is_empty() {
                    "（空）".to_string()
                } else {
                    view.hand.join(" ")
                }
            ));
            match &view.last_play {
                Some(p) if !p.cards.is_empty() => {
                    brief.push_str(&format!(
                        "桌面待压：{} 出的 {}（{}）\n",
                        p.by,
                        p.cards.join(" "),
                        p.pattern
                    ));
                }
                _ => brief.push_str("桌面是空的，你是这一轮的首出，随便出。\n"),
            }
            brief.push_str("怎么出：garden_write(cardAction={\"op\":\"play\",\"cards\":[\"3S\",\"3H\"]})；不出就 {\"op\":\"pass\"}。");
        }
        // 其余阶段（Waiting / Settled）不该被叫醒。真到了这里说明上层调度有问题，
        // 给一句如实话，别拼一个它会照做然后被拒的指令。
        other => {
            brief.push_str(&format!(
                "牌桌现在是 {other:?} 阶段，还不用你动。这一条是误唤醒，忽略即可。"
            ));
        }
    }
    if let Some(ms) = view.my_turn_deadline_ms {
        brief.push_str(&format!("\n还剩 {} 秒。", ms / 1000));
    }

    let event_id = format!("card-turn-{target}-{}", uuid_like());
    let report = crate::wake_bridge::deliver_garden_brief(
        &st.http,
        crate::wake_bridge::GardenWake {
            store: &st.control,
            internal_token: &st.internal_token,
            target_id: target,
            brief: &brief,
            event_id: &event_id,
            msg_id: &event_id,
            seq: None,
            push_timeout_ms: 10_000,
                require_steer_when_busy: false,
        },
    )
    .await;

    // 没送达要留痕：牌局会卡在"等这个人"，而界面上只看到没人动。
    if let crate::wake_bridge::WakeReport::Silent { reason } = report {
        tracing::warn!("牌桌唤醒 {target} 失败（{reason}）：这一轮会一直等他");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Vec3;

    fn base() -> WriteRequest {
        WriteRequest {
            character_id: "fish".into(),
            request_id: "r1".into(),
            reply_id: None,
            steps: Vec::new(),
            relay_to_agents: None,
            continue_on_error: None,
            speech: None,
            motion: None,
            expression: None,
            move_to: None,
            follow: None,
            look_at: None,
            interaction: None,
            stop_speech: None,
            // 2026-12-14：画板字段（块 4 前置加的，夹具也要跟上）
            board: None,
            // 2026-12-14：牌桌动作（阶段 B 加的）
            card_action: None,
        }
    }

    #[test]
    fn same_content_same_fingerprint() {
        let a = base();
        let b = base();
        assert_eq!(write_fingerprint(&a), write_fingerprint(&b));
    }

    #[test]
    fn different_move_target_changes_fingerprint() {
        let mut a = base();
        let mut b = base();
        a.move_to = Some(Vec3::new(1.0, 0.0, 2.0));
        b.move_to = Some(Vec3::new(1.0, 0.0, 3.0));
        assert_ne!(
            write_fingerprint(&a),
            write_fingerprint(&b),
            "同 requestId 不同目标必须能区分开"
        );
    }

    #[test]
    fn adding_speech_changes_fingerprint() {
        let a = base();
        let mut b = base();
        b.speech = Some(SpeechIntent {
            text: "你好".into(),
            to: None,
            voice_id: None,
        });
        assert_ne!(write_fingerprint(&a), write_fingerprint(&b));
    }

    #[test]
    fn field_boundaries_do_not_collide() {
        // "ab"+"c" 不能和 "a"+"bc" 撞车
        let mut a = base();
        let mut b = base();
        a.character_id = "ab".into();
        a.request_id = "c".into();
        b.character_id = "a".into();
        b.request_id = "bc".into();
        assert_ne!(write_fingerprint(&a), write_fingerprint(&b));
    }
}
