//! 「读」「写」两个工具。
//!
//! 两个纪律：
//! 1. **写操作按 (场景, 调用方, requestId) 去重。** 重试必须回同一结果，
//!    不能每次都新建指令——否则 Unity 收到 cmd-1 和 cmd-2 两条一样的移动。
//! 2. **读历史按角色隔离。** 只返回该角色当时能感知到的版本。

use std::sync::Arc;

use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};

use crate::protocol::{
    AcceptedAction, ActionKind, CommandBody, ErrorCode, InteractionIntent, MotionIntent,
    PersonNearby, Posture, ReadPayload, ReadRequest, ReadResponse, Reply, ReplyState, SpeechIntent,
    WriteRequest, WriteResponse,
};

// ⚠️ 这里不再 import `SceneRuntime`：改造后本文件没有任何地方直接操作
//    `SceneRuntime` 类型（碰触摸发那类逻辑走唤醒，不需要它），
//    留着它会上 unused 警告。
use super::state::{AppState, active_scene_key, bad_request, fail, uuid_like};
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
        crate::protocol::ReadQuery::Places { .. } => ReadPayload::Places { places: vec![] },
        crate::protocol::ReadQuery::Interactables => ReadPayload::Interactables { points: vec![] },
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
                    image: image.map(|(data, mime_type)| crate::protocol::BoardImage { data, mime_type }),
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
        crate::protocol::ReadQuery::OtherView => {            // 取景：真要下发一条 CaptureFrame 给 Unity，不是只回一个 pending。
            //
            // 以前这里只生成一个随机 ID 就返回 `frame_pending`，全工程
            // 没有任何地方真的把取景请求发给 Unity——调用方永远等不到那一帧。
            let id = next_command_id(&mut store, &run_id);
            let cmd = crate::protocol::SceneCommand {
                id: id.clone(),
                reply_id: None,
                time: crate::protocol::now_rfc3339(),
                body: CommandBody::CaptureFrame {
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
                request_id: format!("frame-{}", uuid_like()),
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

pub(super) async fn tool_write(
    State(st): State<Arc<AppState>>,
    Json(req): Json<WriteRequest>,
) -> Response {
    // 整段持锁逻辑包在一个块里。
    //
    // 为什么用块而不是在末尾 drop()：`std::sync::MutexGuard` 不是 `Send`，
    // 只要它在 `.await` 之前还没被编译器确认释放，整个 handler 就不满足
    // axum 的 Handler 约束。块作用域能让编译器确定它在块结束时就没了。
    let (run_id, response, jobs, motion_to_generate, touch_target) = {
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
        let fingerprint = write_fingerprint(&req);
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

        // 预先占座（唯一有全局副作用的检查，放前面做）
        if let Some(InteractionIntent::Sit { seat_id }) = &req.interaction {
            match store.try_occupy_seat(&run_id, seat_id, &req.character_id) {
                Ok(true) => seat_to_take = Some(seat_id.clone()),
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

        // 语音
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
            new_replies.push(Reply {
                reply_id: format!("{reply_id}::speech"),
                character_id: req.character_id.clone(),
                text,
                voice_id,
                to,
                state: ReplyState::Queued,
                chunks: vec![],
                order,
                created_at: crate::protocol::now_rfc3339(),
            });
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
        if let Some(target) = req.look_at {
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
        if let Some(MotionIntent { prompt }) = req.motion.clone() {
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
            let candidates = store
                .find_motions(&tags, Some(posture), 5)
                .unwrap_or_default();
            match crate::motion::MotionScheduler::plan(&prompt, posture, &candidates) {
                crate::motion::MotionPlan::Reuse(entry) => {
                    let id = next_command_id(&mut store, &run_id);
                    commands.push((
                        id.clone(),
                        Some(reply_id.clone()),
                        CommandBody::PlayMotion {
                            character_id: req.character_id.clone(),
                            motion_asset_id: entry.motion_asset_id.clone(),
                        },
                    ));
                    accepted.push(AcceptedAction {
                        request_id: id,
                        what: ActionKind::Motion,
                    });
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
                        let job = scenes.get_mut(&run_id).expect("刚取过 key").motion.submit(
                            &req.request_id,
                            &req.character_id,
                            &prompt,
                            posture,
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
                    let cancelled = scenes
                        .get_mut(&run_id)
                        .expect("刚取过 key")
                        .speech
                        .cancel(&reply_id);
                    if cancelled.is_none() {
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
        let mut board_to_save: Option<(String, String, Option<(String, String)>)> = None;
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
            board_to_save = Some((summary, b.svg.clone(), img));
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
            board: board_to_save
                .as_ref()
                .map(|(s, v, i)| (s.as_str(), v.as_str(), i.as_ref().map(|(d, m)| (d.as_str(), m.as_str())))),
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

        // 有新发言进队：推进一轮，挑出要合成的、以及能立刻下发的播放指令。
        let (_dispatched, jobs) = rt.pump_speech(&run_id, &mut store);

        // 触碰要立刻告诉被碰的那个角色。
        //
        // ⚠️ 改造前这里是 `push_host_event`（塞内存流，零 IO）。现在要发唤醒，
        //    属于网络 IO，**必须在锁外**——所以只把目标收集出来，下面解锁再发。
        let touch_target = req
            .interaction
            .as_ref()
            .and_then(|i| match i {
                InteractionIntent::Touch { target } => Some(target.clone()),
                _ => None,
            });

        (run_id, response, jobs, motion_to_generate, touch_target)
    }; // ← 锁在这里全部释放

    // 动作作业派给模型：锁外做，因为生成是几十秒的活。
    dispatch_motion(st.clone(), run_id.clone(), motion_to_generate);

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
        // 用 tags 拼成给模型的提示词：原始 prompt 留给索引登记，
        // 模型只关心动作词。
        let prompt = if tags.is_empty() {
            job.prompt.clone()
        } else {
            tags.join(" ")
        };
        tokio::spawn(async move {
            // 先把状态推进到 Generating。漏了这一步，后面的
            // `mark_generated`（要求状态是 Generating）会静默返回 false，
            // 作业永远停在 Queued，播放指令也就永远发不出去——
            // 表现是「模型明明回了结果，Unity 却一条指令都没收到」。
            {
                let mut scenes = st2.scenes.lock().expect("scenes 锁");
                if let Some(rt) = scenes.get_mut(&run_id2) {
                    rt.motion.mark_generating(&job.request_id);
                }
            }
            match adapter2.generate_motion(&prompt, job.posture).await {
                crate::models::JobOutcome::Ok(m) => {
                    // 先登记索引，再发指令。
                    //
                    // 架构稿那条：生成结果要先保存动作包、登记「提示词 / 包 ID /
                    // 源骨架 / 起始姿势 / 时长」，之后同一个动作词才能复用。
                    // 不登记的话每次都要重新生成——同一个摆手动作跑十遍就是十遍
                    // GPU 扩散。
                    {
                        let store = st2.store.lock().expect("store 锁");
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
                    let mut scenes = st2.scenes.lock().expect("scenes 锁");
                    if let Some(rt) = scenes.get_mut(&run_id2) {
                        rt.motion.mark_generated(&job.request_id, &m.asset_id);
                        rt.motion.mark_retargeted(&job.request_id, &m.asset_id);
                        if let Some(cmd) = rt.motion.get(&job.request_id).and_then(|j| {
                            j.target_asset_id
                                .clone()
                                .map(|asset| (j.character_id.clone(), asset, j.request_id.clone()))
                        }) {
                            let (character_id, asset, request_id) = cmd;
                            // 发出播放指令，Unity 领到就能播。
                            let id = match st2.store.lock() {
                                Ok(mut store) => next_command_id(&mut store, &run_id2),
                                Err(_) => format!("cmd-{}", uuid_like()),
                            };
                            rt.append_command(crate::protocol::SceneCommand {
                                id,
                                reply_id: Some(request_id),
                                time: crate::protocol::now_rfc3339(),
                                body: CommandBody::PlayMotion {
                                    character_id,
                                    motion_asset_id: asset,
                                },
                            });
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

/// 把一条动作作业标成失败并记原因。
fn mark_motion_failed(st: &Arc<AppState>, run_id: &str, request_id: &str, reason: &str) {
    tracing::warn!("动作作业 {request_id} 失败：{reason}");
    let mut scenes = st.scenes.lock().expect("scenes 锁");
    if let Some(rt) = scenes.get_mut(run_id) {
        rt.motion.fail(request_id, reason);
    }
}

/// 锁外执行合成，把音频段回填进队列，再推进一次下发播放。
///
/// 没有模型适配器时**什么都不做**：发言会停在 `Synthesizing`，
/// 不会假装合成成功，也不会下发一条没有音频的播放指令。
async fn fill_response_with_synthesis(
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
    for job in jobs {
        match adapter.synthesize(&job.text, job.voice_id.as_deref()).await {
            crate::models::JobOutcome::Ok(syn) => {
                let mut scenes = st.scenes.lock().expect("scenes 锁");
                let mut store = st.store.lock().expect("store 锁");
                let Some(rt) = scenes.get_mut(&run_id) else {
                    return response;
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
                    continue;
                }
                rt.pump_speech(&run_id, &mut store);
            }
            other => {
                tracing::warn!(
                    "发言 {} 合成失败（{:?}），本条标记失败",
                    job.reply_id,
                    other.error_code()
                );
                let mut scenes = st.scenes.lock().expect("scenes 锁");
                let mut store = st.store.lock().expect("store 锁");
                if let Some(rt) = scenes.get_mut(&run_id) {
                    rt.speech.fail_synthesis(&job.reply_id, "合成失败");
                    rt.pump_speech(&run_id, &mut store);
                }
            }
        }
    }

    response
}

/// 取下一个指令 ID。走持久化计数器，重启后不复用。
fn next_command_id(store: &mut crate::store::Store, run_id: &str) -> String {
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
fn write_fingerprint(req: &WriteRequest) -> String {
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

    if let Some(s) = &req.speech {
        feed("speech");
        feed(&s.text);
        feed(s.to.as_deref().unwrap_or(""));
        feed(s.voice_id.as_deref().unwrap_or(""));
    }
    if let Some(m) = &req.motion {
        feed("motion");
        feed(&m.prompt);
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

    format!("{h:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Vec3;

    fn base() -> WriteRequest {
        WriteRequest {
            character_id: "fish".into(),
            request_id: "r1".into(),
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
