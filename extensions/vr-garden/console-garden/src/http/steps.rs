//! 有序步骤序列（`garden_write.steps`）的编排、双路分发与按需降级（2026-12-16）。
//!
//! # 语义
//!
//! - `POST /v1/write { steps: [Step…] }`（或 MCP 转发的同形 `WriteRequest`）：
//!   跨步按数组顺序在 VR 里依次执行，同一步内多字段并发执行。
//! - **路 A（直转其他在场 Agent 会话）**：本步带 `speech.text` 或 `touch` 时触发；
//!   不进 TTS/Kimodo、不等 Unity 回传，严格复用 [`crate::utterance::deliver_utterance`]
//!   的听觉距离路由（5m 原话 / 5–15m 旁听提醒 / 15m 外静默）与 3/8/10 句刹车；
//!   简报里会带上同次附带的动作描述与表情。纯无声动作/表情/走动**只记现场状态与历史**，
//!   不单独唤醒（不绕过听觉路由）。
//! - **路 B（进本地模型 → 下发 Unity）**：按 steps 顺序生成并下发。
//!   `speechOutput`/`motion` 子开关关闭或模型未配置时，对应项**优雅跳过**
//!   （`status="skipped"` + `skipped[].reason`），不报错、不堵 `SpeechQueue`、
//!   不拖累同一步的其他确定性控制指令（moveTo/expression/sit…照常下发）。
//! - **覆盖取消**：同角色新一次 `garden_write` 会覆盖取消该角色**尚未开始的旧排队步骤**
//!   （旧 `CharStepCtx` 标 `aborted`）；正在播的语音不受影响（除非显式 `stopSpeech`）。
//! - **失败中止**：某一步执行失败（受理时预检失败 / Unity 回报 failed / 模型失败）⇒
//!   中止后续步骤，并在 `steps[].reason` 与上帝视角里回报原因。
//!
//! # 放行「下一步」的判据
//!
//! 第 i 步若发出了指令或发言（需要执行时间的），第 i+1.. 步先存进
//! [`CharStepCtx::remaining`]；等第 i 步的全部令牌到终态后由
//! [`on_command_terminal`] / [`on_speech_terminal`] / [`on_motion_failed`] 放行下一批。
//! 没有令牌的步骤（纯 board/cardAction/全被跳过）立即继续下一步。

use std::collections::VecDeque;
use std::sync::Arc;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;

use crate::protocol::{
    AcceptedAction, ActionKind, CommandBody, CommandStatus, ErrorCode, StepOutcome, StepSkip,
    WriteRequest, WriteResponse, WriteStep,
};

use super::state::{bad_request, fail, AppState, SceneRuntime};
use super::tools::{next_command_id, write_fingerprint};

/// 一个等待中的步骤（原始步骤 + 已分配的步骤键）。
#[derive(Debug, Clone)]
pub struct QueuedStep {
    pub step_index: usize,
    pub step_request_id: String,
    pub step: WriteStep,
    /// 2026-12-19 复审修复：写画板步骤的 SVG 已在持锁前用 `spawn_blocking` 渲染完，
    /// 这里存结果（Ok=png 字节，Err=渲染失败原因），持锁段内只做落盘与 revision 推进。
    pub board_png: Option<Result<Vec<u8>, String>>,
}

/// 路 A 的触发类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayKind {
    /// 说话：按听觉路由唤醒 / 旁听 / 静默。
    Speech,
    /// 触碰：直接唤醒被碰的那个角色（不按距离过滤）。
    Touch,
}

/// 一条待执行的路 A 事件（锁外真发）。
#[derive(Debug, Clone)]
pub struct RelayPlan {
    pub kind: RelayKind,
    pub step_index: usize,
    pub text: String,
    pub target: Option<String>,
    pub targets: Vec<String>,
    pub action: Option<String>,
    pub expression: Option<String>,
    pub origin: crate::protocol::Vec3,
}

/// 需要在异步事件里放行/中止的令牌类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
    /// Unity 指令（含确定性控制、复用动作的 PlayMotion、PlaySpeech）。
    Command,
    /// 本地 TTS 合成/播放（reply_id）。
    Speech,
    /// Kimodo 动作生成（step_request_id）。
    Motion,
}

/// 某角色当前一轮 steps 的执行上下文（扩展自 `steps.rs` 的基础结构）。
#[derive(Debug, Clone, Default)]
pub struct CharStepCtx {
    /// 这次写入的顶层 requestId。
    pub request_id: String,
    /// 这次写入的顶层 replyId（`<characterId>::<requestId>`）。
    pub reply_id: String,
    /// 总步数。
    pub total_steps: usize,
    /// 已开始处理的最后一步下标（None=还没开始）。
    pub started_through: Option<usize>,
    /// 尚未开始、等前序令牌放行的步骤。
    pub remaining: VecDeque<QueuedStep>,
    /// 正在等待终态的令牌。
    pub inflight: Vec<(TokenKind, String)>,
    /// 整个序列是否已中止（失败或被新写入覆盖）。
    pub aborted: bool,
    pub abort_reason: Option<String>,
    /// 2026-12-19：某步失败时继续执行后续步骤（WriteRequest.continue_on_error）。
    pub continue_on_error: bool,
    /// 整轮已受理/已回报的结果（供 `/v1/status` 与调试）。
    pub outcomes: Vec<StepOutcome>,
    /// 2026-12-19 复审修复：本步已解析出的 move 目标坐标（stepIndex → Vec3），
    /// 供沙盘快照同步直接复用，不再重复读盘解析 scene-map.json、也不会与下发坐标不一致。
    pub resolved_moves: std::collections::HashMap<usize, crate::protocol::Vec3>,
    /// 2026-12-19 复审修复：本步发出的指令 id → stepIndex，异步指令失败时能回写对应步的结果。
    pub command_steps: std::collections::HashMap<String, usize>,
}

impl CharStepCtx {
    pub fn new(request_id: impl Into<String>, reply_id: impl Into<String>, total_steps: usize) -> Self {
        Self {
            request_id: request_id.into(),
            reply_id: reply_id.into(),
            total_steps,
            started_through: None,
            remaining: VecDeque::new(),
            inflight: Vec::new(),
            aborted: false,
            abort_reason: None,
            continue_on_error: false,
            outcomes: Vec::new(),
            resolved_moves: std::collections::HashMap::new(),
            command_steps: std::collections::HashMap::new(),
        }
    }
}

/// 中止上下文并返回原因（幂等：首次原因保留）。
pub fn abort(ctx: &mut CharStepCtx, reason: impl Into<String>) {
    if !ctx.aborted {
        ctx.aborted = true;
        ctx.abort_reason = Some(reason.into());
    }
}

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

/// `/v1/write` 且 `steps` 非空时走这条。
pub(super) async fn start_steps_write(st: Arc<AppState>, req: WriteRequest) -> Response {
    if req.steps.len() > 64 {
        return bad_request(format!("steps 太多了（{} 步，上限 64）", req.steps.len()));
    }
    for (i, s) in req.steps.iter().enumerate() {
        if let Some(g) = s.gesture {
            if (g.left.is_none() && g.right.is_none()) || g.duration_ms.is_some_and(|ms| !(250..=10000).contains(&ms)) {
                return bad_request(format!("steps[{i}] gesture requires left or right and optional durationMs 250..10000"));
            }
        }
        if !s.has_action() {
            return bad_request(format!(
                "steps[{i}] 没有任何可执行的动作（至少给 speech / motion / gesture / expression / moveTo / moveToSpot / follow / lookAt / interaction / stopSpeech / board / cardAction 之一）"
            ));
        }
        if let Some(inv) = &s.interaction {
            if matches!(
                inv,
                crate::protocol::InteractionIntent::Enter | crate::protocol::InteractionIntent::Leave
            ) {
                return bad_request(format!(
                    "steps[{i}] 的 interaction 不支持 enter/leave：进/退场请用独立的 garden_presence"
                ));
            }
        }
    }

    let fingerprint = write_fingerprint(&req);
    // 2026-12-20 审查 L1：带画板步骤的重复请求在锁外渲染前先走一次只读回执快路径，
    // 命中同指纹直接回放、命中不同指纹直接 409，避免白渲染一次 SVG（不含画板的请求不多查）。
    if req.steps.iter().any(|s| s.board.is_some()) {
        if let Some(resp) = super::tools::early_receipt_response(st.as_ref(), &req, &fingerprint) {
            return resp;
        }
    }
    let reply_id = req
        .reply_id
        .clone()
        .unwrap_or_else(|| format!("{}::{}", req.character_id, req.request_id));

    // 2026-12-19 复审修复：SVG → PNG 渲染（含首次系统字体扫描）挪到持锁外，
    // 用 spawn_blocking 跑纯 CPU 渲染，避免持有 store/scenes 锁时阻塞 Tokio 与其他读写。
    // 结果按步骤下标暂存，持锁段内只做贴图落盘与 revision 推进。
    let mut board_png_by_step: std::collections::HashMap<usize, Result<Vec<u8>, String>> =
        std::collections::HashMap::new();
    for (i, s) in req.steps.iter().enumerate() {
        if s.board.is_some() {
            let svg = s.board.as_ref().map(|b| b.svg.clone()).unwrap_or_default();
            let rendered = tokio::task::spawn_blocking(move || crate::board_svg::render_svg_to_png(&svg))
                .await
                .unwrap_or_else(|e| Err(format!("画板渲染任务异常：{e}")));
            board_png_by_step.insert(i, rendered);
        }
    }

    // ── 段 1：持锁——去重、覆盖旧排队、处理能立即开始的步骤、原子落库 ──────
    let (run_id, response, jobs, motion_jobs, motion_reuse, relays, card_outcome, card_start_wake) = {
        let mut scenes = st.scenes.lock().expect("scenes 锁");
        let mut store = st.store.lock().expect("store 锁");

        let Some(run_id) = super::state::active_scene_key(&scenes) else {
            return fail(
                StatusCode::CONFLICT,
                ErrorCode::NotFound,
                "还没有活跃的花园实例",
            );
        };

        match store.lookup_receipt(&run_id, &req.character_id, &req.request_id) {
            Ok(Some((old_fp, old_resp))) => {
                if old_fp == fingerprint {
                    return match serde_json::from_str::<WriteResponse>(&old_resp) {
                        Ok(resp) => Json(resp).into_response(),
                        Err(e) => fail(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            ErrorCode::Internal,
                            format!("旧回执无法还原：{e}"),
                        ),
                    };
                }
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

        // 同角色新写入：覆盖取消该角色尚未开始的旧排队步骤。
        {
            let mut ctxs = st.step_ctx.lock().unwrap_or_else(|p| p.into_inner());
            for ((rid, ch), ctx) in ctxs.iter_mut() {
                if rid == &run_id && ch == &req.character_id && !ctx.aborted {
                    abort(
                        ctx,
                        format!(
                            "被同角色新写入 {} 覆盖取消（尚未开始的旧排队步骤不再执行）",
                            req.request_id
                        ),
                    );
                    ctx.remaining.clear();
                }
            }
        }

        // 本轮的上下文：先登记（剩余步骤在下面按序填充）。
        let mut ctx = CharStepCtx::new(req.request_id.clone(), reply_id.clone(), req.steps.len());
        ctx.continue_on_error = req.continue_on_error.unwrap_or(false);

        let mut response = WriteResponse {
            reply_id: reply_id.clone(),
            accepted: Vec::new(),
            steps: Vec::new(),
        };
        let mut new_commands: Vec<(String, Option<String>, String)> = Vec::new(); // (id, reply, json)
        let mut built_commands: Vec<crate::protocol::SceneCommand> = Vec::new();
        let mut new_replies: Vec<crate::protocol::Reply> = Vec::new();
        let mut motion_jobs: Vec<(crate::motion::MotionJob, Vec<String>, String, Option<crate::protocol::Gesture>)> = Vec::new();
        // 2026-12-17：索引复用命中的动作 (step_request_id, character_id, 源资产 id)
        let mut motion_reuse: Vec<(String, String, String, Option<crate::protocol::Gesture>)> = Vec::new();
        let mut relays: Vec<RelayPlan> = Vec::new();
        let mut board_to_save: Option<crate::store::BoardCommit> = None;
        let mut card_outcome: Option<crate::cards::CardActionOutcome> = None;
        let mut card_start_wake: Option<(String, String)> = None;

        let switches = st.switches_now();

        // 2026-12-16：新一轮 garden_write 未带 lookAt 时，自动停掉该角色上一轮留下的主动注视。
        // 老大规矩：「下一批行为执行工具调用之后就得停止看向这个动作了，除非有再加一次看向字段再接着看」。
        // 判据按整轮：req.steps 里任一步有非空 lookAt 即视为「这一轮还要/要改看向」，否则若
        // active_look_at 里记着该角色处于主动注视 ⇒ 在本轮指令最前面补一条 look_at(target:"none")。
        let has_look_at_this_round = req.steps.iter().any(|s| {
            s.look_at
                .as_deref()
                .map(str::trim)
                .map(|t| !t.is_empty())
                .unwrap_or(false)
        });
        let has_active_look = scenes
            .get(&run_id)
            .map(|rt| rt.active_look_at.contains_key(&req.character_id))
            .unwrap_or(false);
        let mut auto_cleared_look_at = false;
        if !has_look_at_this_round && has_active_look {
            let id = next_command_id(&mut store, &run_id);
            let cmd = crate::protocol::SceneCommand {
                id: id.clone(),
                reply_id: None,
                time: crate::protocol::now_rfc3339(),
                body: CommandBody::LookAt {
                    character_id: req.character_id.clone(),
                    target: "none".to_string(),
                },
            };
            let json = serde_json::to_string(&cmd).unwrap_or_default();
            new_commands.push((id, None, json));
            built_commands.push(cmd);
            auto_cleared_look_at = true;
        }

        // 先把所有步骤装进 remaining，再按顺序「开始」能开始的。
        for (i, step) in req.steps.iter().enumerate() {
            let step_request_id = step.request_id.clone().unwrap_or_else(|| {
                if i == 0 {
                    req.request_id.clone()
                } else {
                    format!("{}::step{}", req.request_id, i)
                }
            });
            ctx.remaining.push_back(QueuedStep {
                step_index: i,
                step_request_id,
                step: step.clone(),
                board_png: board_png_by_step.remove(&i),
            });
        }

        // 一次可能连续处理多步（当步没有异步令牌时）。最多 64 次防御。
        let mut guard = 0;
        loop {
            guard += 1;
            if guard > 65 || ctx.remaining.is_empty() || !ctx.inflight.is_empty() || ctx.aborted {
                break;
            }
            let qs = ctx.remaining.pop_front().expect("刚判过非空");
            // 该步开始前，若前序已经被中止/被新写入覆盖：剩余步骤都取消。
            let applied = apply_step_locked(
                st.as_ref(),
                &switches,
                &run_id,
                &mut scenes,
                &mut store,
                &mut ctx,
                &req,
                &qs,
                &mut new_commands,
                &mut built_commands,
                &mut new_replies,
                &mut motion_jobs,
                &mut motion_reuse,
                &mut relays,
                &mut board_to_save,
                &mut card_outcome,
                &mut card_start_wake,
            );
            match applied {
                Ok(outcome) => {
                    for a in &outcome.accepted {
                        response.accepted.push(a.clone());
                    }
                    ctx.outcomes.push(outcome.clone());
                    response.steps.push(outcome);
                    ctx.started_through = Some(qs.step_index);
                }
                Err((outcome, why)) => {
                    // 失败：这一步标 failed。
                    // 默认（continue_on_error=false）：中止后面所有还排着的步骤（逐个记 cancelled）。
                    // continue_on_error=true（2026-12-19 加）：后续步骤照常继续，失败原因留在本步。
                    let will_continue = ctx.continue_on_error;
                    ctx.outcomes.push(outcome.clone());
                    response.steps.push(outcome.clone());
                    ctx.started_through = Some(qs.step_index);
                    if !will_continue {
                        abort(&mut ctx, why.clone());
                        while let Some(rest) = ctx.remaining.pop_front() {
                            let cancelled = StepOutcome {
                                step_index: rest.step_index,
                                request_id: rest.step_request_id.clone(),
                                status: "cancelled".into(),
                                skipped: Vec::new(),
                                accepted: Vec::new(),
                                routed_to: Vec::new(),
                                reason: Some(format!(
                                    "前序步骤（第 {} 步）失败已中止：{why}",
                                    qs.step_index
                                )),
                            };
                            ctx.outcomes.push(cancelled.clone());
                            response.steps.push(cancelled);
                        }
                        break;
                    }
                }
            }
        }

        // 尚未开始的剩余步骤：在回执里如实标 queued。
        for rest in ctx.remaining.iter() {
            let queued = StepOutcome {
                step_index: rest.step_index,
                request_id: rest.step_request_id.clone(),
                status: "queued".into(),
                skipped: Vec::new(),
                accepted: Vec::new(),
                routed_to: Vec::new(),
                reason: Some("等待前序步骤完成/放行".into()),
            };
            ctx.outcomes.push(queued.clone());
            response.steps.push(queued);
        }

        // 落库：一个事务写回执 + 指令 + 发言 + 画板。失败则一切回滚。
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
        if let Err(e) = store.commit_write(crate::store::WriteCommit {
            scene_run_id: &run_id,
            caller: &req.character_id,
            request_id: &req.request_id,
            fingerprint: &fingerprint,
            response_json: &response_json,
            commands: &new_commands,
            replies: &new_replies,
            board: board_to_save.clone(),
        }) {
            // 回滚：释放本轮占的座位与已取消的旧上下文…（把新 ctx 不入表）
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::Internal,
                format!("写请求落库失败，未生效可重试：{e}"),
            );
        }

        // 发布到内存。
        let rt = scenes.get_mut(&run_id).expect("刚取过 key");
        // 2026-12-16：记录/更新该角色本轮主动注视状态（供下一轮未带 lookAt 时自动发 none）。
        if has_look_at_this_round {
            // 取本轮真正被受理的步骤里最后一个 lookAt 目标（多步时后面的覆盖前面的）。
            let mut final_look: Option<String> = None;
            for o in &response.steps {
                if o.status != "accepted" {
                    continue;
                }
                if o.accepted.iter().any(|a| a.what == ActionKind::LookAt) {
                    if let Some(raw) = req
                        .steps
                        .get(o.step_index)
                        .and_then(|s| s.look_at.as_deref())
                    {
                        let t = raw.trim();
                        if !t.is_empty() {
                            final_look = Some(t.to_string());
                        }
                    }
                }
            }
            if let Some(t) = final_look {
                if t.eq_ignore_ascii_case("none") {
                    rt.active_look_at.remove(&req.character_id);
                } else {
                    rt.active_look_at.insert(req.character_id.clone(), t);
                }
            }
        } else if auto_cleared_look_at {
            rt.active_look_at.remove(&req.character_id);
        }
        for reply in &new_replies {
            if let Err(e) = rt.speech.submit(reply.clone()) {
                tracing::warn!("发言已落库但入队失败（{e}），等待下次调度");
            }
        }
        for cmd in &built_commands {
            rt.append_command(cmd.clone());
        }

        // 2D 沙盘权威：把本轮的移动/坐姿/起身同步进快照（与旧路径同口径）。
        // 2026-12-19 复审修复：move 目标直接复用 apply_step_locked 已解析出的坐标
        // （ctx.resolved_moves），不再在锁内重复读盘解析 scene-map.json，也不会与下发坐标不一致。
        if rt.scene.authority == crate::scene::SpatialAuthority::Sandbox {
            let mut snap_dirty = false;
            let map_for_seats = crate::map_render::load_scene_map(&st.data_dir);
            for (step_index, s) in req.steps.iter().enumerate() {
                let target = match ctx.resolved_moves.get(&step_index) {
                    Some(p) => Some(*p),
                    None => s.move_to,
                };
                if let Some(target) = target {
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
                        ch.posture = crate::protocol::Posture::Standing;
                        ch.seat_id = None;
                        snap_dirty = true;
                    }
                }
                match s.interaction.as_ref() {
                    Some(crate::protocol::InteractionIntent::Sit { seat_id }) => {
                        let spot = map_for_seats.seats.iter().find(|sp| sp.seat_id == *seat_id);
                        if let Some(ch) = rt
                            .scene
                            .snapshot
                            .characters
                            .iter_mut()
                            .find(|c| c.character_id == req.character_id)
                        {
                            if let Some(sp) = spot {
                                ch.transform.position = sp.position;
                                ch.transform.yaw = sp.yaw;
                            }
                            ch.posture = crate::protocol::Posture::Sitting;
                            ch.seat_id = Some(seat_id.clone());
                            snap_dirty = true;
                        }
                    }
                    Some(crate::protocol::InteractionIntent::Stand) => {
                        if let Some(ch) = rt
                            .scene
                            .snapshot
                            .characters
                            .iter_mut()
                            .find(|c| c.character_id == req.character_id)
                        {
                            ch.posture = crate::protocol::Posture::Standing;
                            ch.seat_id = None;
                            snap_dirty = true;
                        }
                    }
                    _ => {}
                }
            }
            if snap_dirty {
                rt.scene.snapshot.scene_seq += 1;
                if let Err(e) = store.save_snapshot(&run_id, &rt.scene.snapshot) {
                    tracing::warn!("沙盘快照落盘失败（内存中生效）：{e}");
                }
            }
        }

        // 触碰 / 纯无声动作这类「只记现场状态」的上帝视角留痕（不唤醒）。
        for r in &relays {
            if r.kind == RelayKind::Touch {
                st.god.push(
                    "touch",
                    format!("{} 碰了碰 {}", req.character_id, r.target.clone().unwrap_or_default()),
                    serde_json::json!({
                        "by": req.character_id,
                        "target": r.target,
                        "action": r.action,
                        "expression": r.expression,
                    }),
                );
            }
        }
        // 纯无声动作/表情/走动（本步没有 speech/touch）：记现场状态与历史，不唤醒。
        let silent_notes: Vec<serde_json::Value> = ctx
            .outcomes
            .iter()
            .filter(|o| o.status == "accepted" || o.status == "skipped")
            .filter(|o| !relays.iter().any(|r| r.step_index == o.step_index))
            .map(|o| serde_json::json!({ "step": o.step_index, "status": o.status, "accepted": o.accepted.len() }))
            .collect();
        if !silent_notes.is_empty() {
            st.god.push(
                "act",
                format!(
                    "{} 在花园里做了一组无声动作/表情/控制（{} 步；只记现场状态，不唤醒其他 Agent）",
                    req.character_id,
                    silent_notes.len()
                ),
                serde_json::json!({ "characterId": req.character_id, "steps": silent_notes }),
            );
        }

        // 把本轮上下文入表（只有还有 remaining 或 inflight 才需要跨事件放行；仍入表便于查）。
        st.step_ctx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert((run_id.clone(), req.character_id.clone()), ctx);

        // 推进一轮发言泵：取合成任务 + 播放指令。
        let rt = scenes.get_mut(&run_id).expect("刚取过 key");
        let (_dispatched, jobs) = rt.pump_speech(&run_id, &mut store);

        (
            run_id,
            response,
            jobs,
            motion_jobs,
            motion_reuse,
            relays,
            card_outcome,
            card_start_wake,
        )
    };

    // ── 段 2：锁外——派动作生成、发唤醒/路 A 直转、合成 TTS ───────────────
    dispatch_step_motion(st.clone(), run_id.clone(), motion_jobs);

    // 2026-12-17：索引复用的动作在锁外按目标角色重定向成 rot-track 再下发。
    // 每个复用项一条后台任务：重定向读盘算完拿 scenes 锁追加 PlayMotion 指令；
    // 失败走 on_motion_failed（标 Failed + 中止该角色剩余步骤 + 上帝视角）。
    for (step_request_id, character_id, source_asset_id, gesture) in motion_reuse {
        dispatch_step_reused_motion(st.clone(), run_id.clone(), step_request_id, character_id, source_asset_id, gesture);
    }

    // 路 A：直转给其他在场 Agent 会话（听觉路由 + 刹车，全复用 deliver_utterance）。
    let mut relay_summary: Vec<(usize, Vec<String>)> = Vec::new();
    for r in relays {
        match r.kind {
            RelayKind::Speech => {
                let summary = crate::utterance::deliver_utterance(
                    &st,
                    crate::utterance::UtteranceInput {
                        scene_run_id: run_id.clone(),
                        event_id: format!("write-speech-{}", super::state::uuid_like()),
                        speaker_id: req.character_id.clone(),
                        text: r.text.clone(),
                        emotion: None,
                        origin: r.origin,
                        listeners: None,
                        action: r.action.clone(),
                        expression: r.expression.clone(),
                        origin_event_id: Some(format!("write-speech-{}", super::state::uuid_like())),
                        // AI 定向 @：兼容旧单人 speech.to 字符串与新多人数组。
                        direct_to: r.target.clone(),
                        direct_targets: r.targets.clone(),
                        gaze: None,
                        recent: None,
                    },
                )
                .await;
                let woke_targets: Vec<String> = summary
                    .wakes
                    .iter()
                    .filter(|(_, w)| w.is_woke())
                    .map(|(t, _)| t.clone())
                    .collect();
                relay_summary.push((r.step_index, woke_targets));
            }
            RelayKind::Touch => {
                if let Some(target) = r.target.as_ref().filter(|t| !t.is_empty()) {
                    let time = crate::brief::now_hms();
                    let text = "有人碰了碰你。";
                    let body = crate::brief::render_woke(target, text, &time);
                    let report = crate::wake_bridge::deliver_garden_brief(
                        &st.http,
                        crate::wake_bridge::GardenWake {
                            store: &st.control,
                            internal_token: &st.internal_token,
                            target_id: target,
                            brief: &body,
                            event_id: &format!("touch:{}", super::state::uuid_like()),
                            msg_id: &super::state::uuid_like(),
                            seq: None,
                            push_timeout_ms: 8_000,
                require_steer_when_busy: false,
                        },
                    )
                    .await;
                    let woke = match &report {
                        crate::wake_bridge::WakeReport::Woke { .. } => vec![target.clone()],
                        _ => Vec::new(),
                    };
                    relay_summary.push((r.step_index, woke));
                }
            }
        }
    }
    let mut response = response;
    for (idx, woke) in relay_summary {
        if let Some(so) = response.steps.iter_mut().find(|s| s.step_index == idx) {
            so.routed_to.extend(woke);
        }
    }

    // 牌桌唤醒（如果有人坐下且三家齐了）。
    if let Some((first, detail)) = card_start_wake {
        if first != "player" {
            super::tools::wake_card_turn(st.clone(), &run_id, &first, &detail).await;
        }
    }
    if let Some(outcome) = card_outcome {
        if let Some(next) = outcome.next.as_deref() {
            if next != "player" {
                super::tools::wake_card_turn(st.clone(), &run_id, next, &outcome.detail).await;
            }
        }
        st.god.push(
            "cards",
            format!("牌桌：{}", outcome.detail),
            serde_json::json!({ "settled": outcome.settled, "next": outcome.next }),
        );
    }

    // TTS 合成回填（与旧路径同口径：把 jobs 合成进队列并推进播放）。
    let response = super::tools::fill_response_with_synthesis(st, run_id, response, jobs).await;

    Json(response).into_response()
}

/// 解析 `moveToSpot` 的站位：传 spotId 只认那一个点；传地名则在同地名的多个站位里
/// 挑一个没人占用的（0.75m 内有人算占用）。2026-12-19 加。
///
/// 优先级：① 谁都不在的点；② 只有自己站着的点（同地名再走一次时换到另一侧，
/// 不原地踏步）；③ 全被占 ⇒ 报错。调用方传 `exclude_char = None` 时只按"别人"判占用。
///
/// 解析结果就是普通 `move_to` 坐标——Unity 侧照旧走 NavMesh 寻路，不需要新指令。
fn resolve_spot_move(
    map: &crate::map_render::SceneMap,
    snapshot: &crate::protocol::SceneSnapshot,
    character_id: &str,
    query: &str,
) -> Result<crate::map_render::Spot, String> {
    let found = map.find_spots(query);
    if found.is_empty() {
        return Err(format!(
            "找不到交互站位：{query}（可用地名或 spotId，如 鲸鱼水池 / pool-03）"
        ));
    }
    let occupied_by_anyone = |s: &crate::map_render::Spot| {
        snapshot.characters.iter().any(|c| {
            c.posture != crate::protocol::Posture::Sitting
                && c.transform.position.horizontal_distance(&s.position) < 0.75
        })
    };
    let occupied_by_other = |s: &crate::map_render::Spot| {
        snapshot.characters.iter().any(|c| {
            c.character_id != character_id
                && c.posture != crate::protocol::Posture::Sitting
                && c.transform.position.horizontal_distance(&s.position) < 0.75
        })
    };
    found
        .iter()
        .find(|s| !occupied_by_anyone(s))
        .or_else(|| found.iter().find(|s| !occupied_by_other(s)))
        .map(|s| (*s).clone())
        .ok_or_else(|| format!("站位 {query} 的所有点位都已被占用"))
}

/// 一「步」在持锁段内的应用：按字段翻译成指令/发言/作业，并登记令牌。
#[allow(clippy::too_many_arguments)]
fn apply_step_locked(
    st: &AppState,
    switches: &crate::settings::Switches,
    run_id: &str,
    scenes: &mut std::collections::HashMap<String, SceneRuntime>,
    store: &mut crate::store::Store,
    ctx: &mut CharStepCtx,
    req: &WriteRequest,
    qs: &QueuedStep,
    new_commands: &mut Vec<(String, Option<String>, String)>,
    built_commands: &mut Vec<crate::protocol::SceneCommand>,
    new_replies: &mut Vec<crate::protocol::Reply>,
    motion_jobs: &mut Vec<(crate::motion::MotionJob, Vec<String>, String, Option<crate::protocol::Gesture>)>,
    // 2026-12-17：索引复用命中的动作 (step_request_id, character_id, 源资产 id)，
    // 锁外重定向后下发 PlayMotion。
    motion_reuse: &mut Vec<(String, String, String, Option<crate::protocol::Gesture>)>,
    relays: &mut Vec<RelayPlan>,
    board_to_save: &mut Option<crate::store::BoardCommit>,
    card_outcome: &mut Option<crate::cards::CardActionOutcome>,
    _card_start_wake: &mut Option<(String, String)>,
) -> Result<StepOutcome, (StepOutcome, String)> {
    let step = &qs.step;
    let i = qs.step_index;
    let step_request_id = &qs.step_request_id;
    let base_reply_id = &ctx.reply_id;
    let mut accepted: Vec<AcceptedAction> = Vec::new();
    let mut skipped: Vec<StepSkip> = Vec::new();
    let mut fail_now: Option<String> = None;

    // 先渲染「origin / posture」（路 A 用）
    let origin = {
        let rt = scenes.get(run_id).expect("run exists");
        if req.character_id == "player" {
            rt.scene.player_position()
        } else {
            rt.scene
                .character(&req.character_id)
                .map(|c| c.transform.position)
                .unwrap_or_else(|| rt.scene.player_position())
        }
    };

    // 该步是否走「路 A」：有说话或触摸，且未显式关闭 relayToAgents。
    let relay_on = req.relay_to_agents != Some(false);
    let mut relayed_this_step = false;

    // 先取需要锁外/后置的字段，避免借用冲突。
    let speech = step.speech.clone();
    let motion = step.motion.clone();
    let gesture = step.gesture;
    let expression = step.expression.clone();
    let move_to = step.move_to;
    let move_to_spot = step.move_to_spot.clone();
    let follow = step.follow;
    let look_at = step.look_at.clone();
    let interaction = step.interaction.clone();
    let stop_speech = step.stop_speech.clone();
    let board = step.board.clone();
    let card_action = step.card_action.clone();

    let mut local_cmds: Vec<(Option<String>, CommandBody)> = Vec::new();

    // ── 语音 ────────────────────────────────────────────────────────────
    if let Some(sp) = speech {
        let text = sp.text.trim().to_string();
        if !text.is_empty() {
            // 路 A：直转（不进 TTS / 不等 Unity）。
            if relay_on {
                let target_list = sp.to.as_ref().map(|t| t.to_vec()).unwrap_or_default();
                relays.push(RelayPlan {
                    kind: RelayKind::Speech,
                    step_index: i,
                    text: text.clone(),
                    target: target_list.first().cloned(),
                    targets: target_list,
                    action: motion.as_ref().map(|m| m.prompt.clone()),
                    expression: expression.clone(),
                    origin,
                });
                relayed_this_step = true;
            }
            // 路 B：TTS → Unity（受 speechOutput 子开关控制，关则优雅跳过）。
            let tts_on = switches.speech_output
                && st
                    .configured_roles
                    .contains(&crate::models::ModelRole::SpeechOutput);
            if tts_on {
                let rt = scenes.get(run_id).expect("run exists");
                if rt.speech.is_full() {
                    fail_now = Some(format!(
                        "发言队列已满（上限 {}），第 {i} 步未受理",
                        rt.speech.capacity()
                    ));
                } else {
                    // 2026-12-17 二轮退修（分句首播）：steps 第 i 步的文本按自然句拆成多条 Reply
                    // （`<base>::speech{i}::s0`, `::s1`…），按序入队；第 1 句先合成先播，余句后台继续合成。
                    // 单句不拆（保持 `…::speech{i}` 原名）。
                    let sentences = crate::speech::SpeechQueue::split_sentences(&text);
                    // 2026-12-23 审查 M2：结构化目标列表（`to` 仍保留兼容）。
                    let sp_targets: Vec<String> = sp.to.as_ref().map(|t| t.to_vec()).unwrap_or_default();
                    if sentences.len() <= 1 {
                        new_replies.push(crate::protocol::Reply {
                            reply_id: format!("{base_reply_id}::speech{i}"),
                            character_id: req.character_id.clone(),
                            text: text.clone(),
                            voice_id: sp.voice_id.clone(),
                            to: sp.to.as_ref().map(|t| t.to_vec().join(",")).filter(|s| !s.is_empty()),
                            targets: sp_targets,
                            state: crate::protocol::ReplyState::Queued,
                            chunks: vec![],
                            order: 0,
                            created_at: crate::protocol::now_rfc3339(),
                        });
                    } else {
                        for (si, sentence) in sentences.into_iter().enumerate() {
                            new_replies.push(crate::protocol::Reply {
                                reply_id: format!("{base_reply_id}::speech{i}::s{si}"),
                                character_id: req.character_id.clone(),
                                text: sentence,
                                voice_id: sp.voice_id.clone(),
                                to: sp.to.as_ref().map(|t| t.to_vec().join(",")).filter(|s| !s.is_empty()),
                                targets: sp_targets.clone(),
                                state: crate::protocol::ReplyState::Queued,
                                chunks: vec![],
                                order: 0,
                                created_at: crate::protocol::now_rfc3339(),
                            });
                        }
                    }
                    accepted.push(AcceptedAction {
                        request_id: format!("{step_request_id}::speech"),
                        what: ActionKind::Speech,
                    });
                    ctx.inflight
                        .push((TokenKind::Speech, format!("{base_reply_id}::speech{i}")));
                }
            } else {
                skipped.push(StepSkip {
                    item: "text".into(),
                    reason: format!(
                        "speechOutput 子开关关闭或 TTS 未配置（speechOutput={}，configured={}）；不进 TTS 队列，路 A 直转照常",
                        switches.speech_output,
                        st.configured_roles
                            .contains(&crate::models::ModelRole::SpeechOutput)
                    ),
                });
            }
        }
    }

    // ── 动作 ────────────────────────────────────────────────────────────
    if let Some(mo) = motion.as_ref().filter(|_| fail_now.is_none()) {
        let frames = mo.frames();
        let prompt = mo.prompt.trim().to_string();
        if !prompt.is_empty() {
            let rt = scenes.get(run_id).expect("run exists");
            let posture = rt
                .scene
                .character(&req.character_id)
                .map(|c| c.posture)
                .unwrap_or(crate::protocol::Posture::Standing);
            let tags = crate::motion::extract_tags(&prompt);
            let mut candidates = store.find_motions(&tags, Some(posture), 5).unwrap_or_default();
            candidates.retain(|e| e.duration_ms == u64::from(frames) * 50);
            match crate::motion::MotionScheduler::plan(&prompt, posture, &candidates) {
                crate::motion::MotionPlan::Reuse(entry) => {
                    // 2026-12-17：索引条目存的是源骨架 BVH（MotionSource），不是目标轨道。
                    // 此刻持着 scenes/store 锁，不能同步做重定向（要再拿 store 锁）；
                    // 记进 motion_reuse，段 2 锁外重定向成 rot-track 后下发 PlayMotion。
                    motion_reuse.push((
                        step_request_id.clone(),
                        req.character_id.clone(),
                        entry.motion_asset_id.clone(),
                        gesture,
                    ));
                    accepted.push(AcceptedAction {
                        request_id: format!("{step_request_id}::motion"),
                        what: ActionKind::Motion,
                    });
                    // 占位令牌：等锁外重定向完、PlayMotion 指令发出后换成 Command 令牌。
                    // 没有它的话本步没有任何 inflight ⇒ 下一步立刻被放行，保序失效。
                    ctx.inflight
                        .push((TokenKind::Motion, step_request_id.clone()));
                }
                crate::motion::MotionPlan::Generate { .. } => {
                    let motion_on = switches.motion
                        && st.configured_roles.contains(&crate::models::ModelRole::Motion);
                    if !motion_on {
                        skipped.push(StepSkip {
                            item: "motion".into(),
                            reason: format!(
                                "motion 子开关关闭或 Kimodo 未配置（motion={}，configured={}）；本项跳过",
                                switches.motion,
                                st.configured_roles.contains(&crate::models::ModelRole::Motion)
                            ),
                        });
                    } else {
                        let inflight = rt.motion.inflight();
                        if inflight >= st.limits.motion_queue {
                            fail_now = Some(format!(
                                "动作生成队列已满（上限 {} 条在途），第 {i} 步未受理",
                                st.limits.motion_queue
                            ));
                        } else {
                            let rt_mut = scenes.get_mut(run_id).expect("run exists");
                            let job = rt_mut.motion.submit_frames(
                                step_request_id,
                                &req.character_id,
                                &prompt,
                                posture,
                                frames,
                            );
                            motion_jobs.push((job, tags, prompt.clone(), gesture));
                            accepted.push(AcceptedAction {
                                request_id: format!("{step_request_id}::motion"),
                                what: ActionKind::Motion,
                            });
                            ctx.inflight
                                .push((TokenKind::Motion, step_request_id.clone()));
                        }
                    }
                }
            }
        }
    }

    // ── 表情 ────────────────────────────────────────────────────────────
    // Attach to delayed/generated motion so both start together. Without a body
    // track (including a disabled generator), send a lightweight finger command.
    if let Some(g) = gesture.filter(|_| fail_now.is_none()) {
        if !accepted.iter().any(|a| a.what == ActionKind::Motion) {
            local_cmds.push((Some(step_request_id.clone()), CommandBody::PlayGesture {
                character_id: req.character_id.clone(),
                gesture: g,
            }));
        }
        accepted.push(AcceptedAction {
            request_id: format!("{step_request_id}::gesture"),
            what: ActionKind::Gesture,
        });
    }
    if let Some(ex) = expression.as_ref().map(|e| e.trim()).filter(|e| !e.is_empty()) {
        if fail_now.is_none() {
            local_cmds.push((
                Some(step_request_id.clone()),
                CommandBody::SetExpression {
                    character_id: req.character_id.clone(),
                    expression: ex.to_string(),
                },
            ));
            accepted.push(AcceptedAction {
                request_id: format!("{step_request_id}::expression"),
                what: ActionKind::Expression,
            });
        }
    }
    // ── 移动/跟随/看向 ─────────────────────────────────────────────────
    // 2026-12-19：moveToSpot 按站位移动。传 spotId 只认那一个点；传地名则在同地名的
    // 多个站位里挑第一个没被别人占用的（0.75m 内有人算占用）。解析结果就是普通 move_to。
    let move_to: Option<crate::protocol::Vec3> = match (move_to, move_to_spot.as_deref().map(str::trim).filter(|s| !s.is_empty())) {
        (Some(p), _) => Some(p),
        (None, None) => None,
        (None, Some(q)) => {
            let map = crate::map_render::load_scene_map(&st.data_dir);
            let rt = scenes.get(run_id).expect("run exists");
            match resolve_spot_move(&map, &rt.scene.snapshot, &req.character_id, q) {
                Ok(s) => Some(s.position),
                Err(why) => {
                    fail_now = Some(why);
                    None
                }
            }
        }
    };
    if let Some(target) = move_to.filter(|_| fail_now.is_none()) {
        // 2026-12-19 复审修复：记下本步解析出的目标坐标，供沙盘快照同步直接复用。
        ctx.resolved_moves.insert(i, target);
        local_cmds.push((
            Some(step_request_id.clone()),
            CommandBody::MoveTo {
                character_id: req.character_id.clone(),
                target,
            },
        ));
        accepted.push(AcceptedAction {
            request_id: format!("{step_request_id}::move"),
            what: ActionKind::Move,
        });
    }
    if let Some(f) = follow.filter(|_| fail_now.is_none()) {
        local_cmds.push((
            Some(step_request_id.clone()),
            if f {
                CommandBody::Follow {
                    character_id: req.character_id.clone(),
                    keep_distance_m: crate::protocol::HEARING_NEAR_M,
                }
            } else {
                CommandBody::StopFollow {
                    character_id: req.character_id.clone(),
                }
            },
        ));
        accepted.push(AcceptedAction {
            request_id: format!("{step_request_id}::follow"),
            what: ActionKind::Follow,
        });
    }
    if let Some(t) = look_at.as_ref().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if fail_now.is_none() {
            local_cmds.push((
                Some(step_request_id.clone()),
                CommandBody::LookAt {
                    character_id: req.character_id.clone(),
                    target: t.to_string(),
                },
            ));
            accepted.push(AcceptedAction {
                request_id: format!("{step_request_id}::look"),
                what: ActionKind::LookAt,
            });
        }
    }
    // ── 交互（sit/stand/touch）──────────────────────────────────────────
    if let Some(action) = interaction.as_ref().filter(|_| fail_now.is_none()) {
        match action {
            crate::protocol::InteractionIntent::Sit { seat_id } => {
                match store.try_occupy_seat(run_id, seat_id, &req.character_id) {
                    Ok(true) => {
                        if let Ok(all) = store.all_seats(run_id) {
                            for (old_seat, occ) in all {
                                if occ == req.character_id && old_seat != *seat_id {
                                    let _ = store.release_seat(run_id, &old_seat, &req.character_id);
                                }
                            }
                        }
                        local_cmds.push((
                            Some(step_request_id.clone()),
                            CommandBody::Sit {
                                character_id: req.character_id.clone(),
                                seat_id: seat_id.clone(),
                            },
                        ));
                        accepted.push(AcceptedAction {
                            request_id: format!("{step_request_id}::sit"),
                            what: ActionKind::Interaction,
                        });
                    }
                    Ok(false) => {
                        fail_now = Some(format!("座位 {seat_id} 已被占用（第 {i} 步）"));
                    }
                    Err(e) => fail_now = Some(format!("占座失败（第 {i} 步）：{e}")),
                }
            }
            crate::protocol::InteractionIntent::Stand => {
                local_cmds.push((
                    Some(step_request_id.clone()),
                    CommandBody::Stand {
                        character_id: req.character_id.clone(),
                    },
                ));
                accepted.push(AcceptedAction {
                    request_id: format!("{step_request_id}::stand"),
                    what: ActionKind::Interaction,
                });
            }
            crate::protocol::InteractionIntent::Touch { target } => {
                if relay_on {
                    relays.push(RelayPlan {
                        kind: RelayKind::Touch,
                        step_index: i,
                        text: String::new(),
                        target: Some(target.clone()),
                        targets: Vec::new(),
                        action: motion.as_ref().map(|m| m.prompt.trim().to_string()),
                        expression: expression.clone(),
                        origin,
                    });
                    relayed_this_step = true;
                }
                accepted.push(AcceptedAction {
                    request_id: format!("{step_request_id}::touch"),
                    what: ActionKind::Interaction,
                });
            }
            crate::protocol::InteractionIntent::Enter
            | crate::protocol::InteractionIntent::Leave => {}
        }
    }
    // ── 停播 ────────────────────────────────────────────────────────────
    if let Some(stop) = stop_speech.as_ref().filter(|_| fail_now.is_none()) {
        let rt = scenes.get(run_id).expect("run exists");
        let target = match stop.reply_id.clone() {
            Some(given) => {
                if rt.speech.get(&given).is_some() {
                    Some(given)
                } else {
                    let with_suffix = format!("{given}::speech");
                    if rt.speech.get(&with_suffix).is_some() {
                        Some(with_suffix)
                    } else {
                        Some(given)
                    }
                }
            }
            None => rt.speech.playing().map(|r| r.reply_id.clone()),
        };
        match target {
            Some(rid) => {
                local_cmds.push((
                    Some(rid.clone()),
                    CommandBody::StopSpeech {
                        character_id: req.character_id.clone(),
                        reply_id: rid,
                    },
                ));
                accepted.push(AcceptedAction {
                    request_id: format!("{step_request_id}::stopSpeech"),
                    what: ActionKind::Speech,
                });
            }
            None => skipped.push(StepSkip {
                item: "stopSpeech".into(),
                reason: "没有正在播的发言可停".into(),
            }),
        }
    }
    // ── 画板 ────────────────────────────────────────────────────────────
    // 2026-12-20 审查 L2：画板输入校验放在这里（非法预览图当场拒），但贴图落盘与
    // revision 推进推迟到下面牌桌业务校验通过之后，避免业务拒绝时留下孤儿 PNG 与空跳版本号。
    let mut board_pending: Option<(String, Option<(String, String)>)> = None;
    if let Some(b) = board.as_ref().filter(|_| fail_now.is_none()) {
        let img = match b.image.as_ref() {
            Some(im) => {
                if im.data.trim().is_empty() || im.mime_type.trim().is_empty() {
                    fail_now = Some(
                        "画板预览图必须 data 与 mimeType 成对且非空；只想更新矢量就把 image 留空"
                            .into(),
                    );
                    None
                } else if !im.mime_type.starts_with("image/") {
                    fail_now = Some(format!(
                        "画板预览图的 mimeType 必须形如 image/*，收到「{}」",
                        im.mime_type
                    ));
                    None
                } else {
                    Some((im.data.clone(), im.mime_type.clone()))
                }
            }
            None => None,
        };
        if fail_now.is_none() {
            let summary = b
                .summary
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("画板已更新（矢量 {} 字节）", b.svg.len()));
            board_pending = Some((summary, img));
        }
    }
    // ── 牌桌 ────────────────────────────────────────────────────────────
    if let Some(ca) = card_action.filter(|_| fail_now.is_none()) {
        let now = crate::http::call::now_ms();
        let mut cards = st.cards.lock().expect("cards 锁");
        let table = cards.entry(run_id.to_string()).or_insert_with(|| {
            store
                .load_card_table(run_id)
                .ok()
                .flatten()
                .unwrap_or_else(|| crate::cards::CardTable::new(run_id.to_string()))
        });
        let seat_rows: Vec<(String, Option<String>)> = crate::cards::SEAT_IDS
            .iter()
            .map(|seat_id| {
                (
                    seat_id.to_string(),
                    store.seat_occupant(run_id, seat_id).ok().flatten(),
                )
            })
            .collect();
        table.try_start_at(&seat_rows, now);
        match table.apply_at(&req.character_id, ca, now) {
            Ok(outcome) => {
                if let Err(e) = store.save_card_table(run_id, table) {
                    tracing::error!("牌桌落盘失败（内存中已生效）：{e}");
                }
                *card_outcome = Some(outcome);
                accepted.push(AcceptedAction {
                    request_id: format!("{step_request_id}::card"),
                    what: ActionKind::Card,
                });
            }
            Err(e) => {
                fail_now = Some(format!("牌桌动作被拒（第 {i} 步）：{e}"));
            }
        }
    }

    // ── 写画板贴图（业务校验全部通过后才落盘，2026-12-20 审查 L2）──────────
    if fail_now.is_none() {
        if let (Some(b), Some((summary, img))) = (board.as_ref(), board_pending) {
            // 2026-12-19：写画板时把 SVG 渲染成 PNG 贴图并下发 update_board 指令。
            // 复审修复：SVG 渲染已在锁前完成（qs.board_png）；渲染失败时**不递增 revision、
            // 沿用旧贴图、不下发 UpdateBoard**，避免旧图配新版本号。
            let (revision, asset_id, push_asset) = crate::board_svg::commit_rendered_board_texture(
                store,
                run_id,
                qs.board_png.clone().unwrap_or_else(|| Err("画板渲染结果缺失".to_string())),
            );
            if let Some(a) = push_asset {
                // 画板贴图指令不占用本步的异步令牌：它只是通知 Unity 换贴图，
                // 不阻塞后续步骤（与自动清除注视的指令同口径，直接进 new_commands/built_commands）。
                let id = next_command_id(store, run_id);
                let cmd = crate::protocol::SceneCommand {
                    id: id.clone(),
                    reply_id: None,
                    time: crate::protocol::now_rfc3339(),
                    body: CommandBody::UpdateBoard {
                        asset_id: a,
                        revision,
                    },
                };
                if let Ok(json) = serde_json::to_string(&cmd) {
                    new_commands.push((id, None, json));
                    built_commands.push(cmd);
                }
            }
            *board_to_save = Some(crate::store::BoardCommit {
                summary,
                svg: b.svg.clone(),
                image_data: img.as_ref().map(|(d, _)| d.clone()),
                image_mime: img.as_ref().map(|(_, m)| m.clone()),
                revision,
                asset_id,
            });
            accepted.push(AcceptedAction {
                request_id: format!("{step_request_id}::board"),
                what: ActionKind::Board,
            });
        }
    }

    // 先把本地确定性指令分配 ID 并入列（即使随后发现 fail_now，也不要落库半截：
    // 这里在确定失败时会丢弃本步的全部已收集项，见下）。
    if fail_now.is_some() {
        // 本步失败：清掉本步已受理项（调用方会中止后续步骤）。
        // ⚠️ 占座之类的副作用要回收。
        if let Some(crate::protocol::InteractionIntent::Sit { seat_id }) = interaction.as_ref() {
            let _ = store.release_seat(run_id, seat_id, &req.character_id);
        }
        let why = fail_now.unwrap_or_default();
        let outcome = StepOutcome {
            step_index: i,
            request_id: step_request_id.clone(),
            status: "failed".into(),
            skipped,
            accepted: Vec::new(),
            routed_to: Vec::new(),
            reason: Some(why.clone()),
        };
        return Err((outcome, why));
    }

    // 落 ID
    let mut step_cmd_ids: Vec<String> = Vec::new();
    for (reply_suffix, body) in local_cmds {
        let id = next_command_id(store, run_id);
        let reply = reply_suffix.map(|s| format!("{s}"));
        let cmd = crate::protocol::SceneCommand {
            id: id.clone(),
            reply_id: reply.clone(),
            time: crate::protocol::now_rfc3339(),
            body,
        };
        let json = serde_json::to_string(&cmd).unwrap_or_default();
        new_commands.push((id.clone(), reply, json));
        built_commands.push(cmd);
        step_cmd_ids.push(id);
    }
    // 复用的动作也要给 PlayMotion 指令分配 ID——但上面 local_cmds 里已有 PlayMotion 的 entry；
    // 令牌登记按「本步发出的指令」全部入 inflight，这样下一步会等它们完成。
    for id in &step_cmd_ids {
        ctx.inflight.push((TokenKind::Command, id.clone()));
        // 2026-12-19 复审修复：记下指令 id → 步骤下标，异步失败时能回写对应步的结果。
        ctx.command_steps.insert(id.clone(), i);
    }
    // 复用的动作/生成的动作：生成的那条在上面的 motion 分支已 push (Motion, step_request_id)。

    // 本步若被「全部跳过」（什么也没受理、但有 skipped 原因）：标 skipped，不算失败。
    let status = if accepted.is_empty() && !skipped.is_empty() {
        "skipped".to_string()
    } else if accepted.is_empty() && !relayed_this_step {
        // 没有任何受理项（比如只发了 relay 但无 speech 字段？不可能——relay 由 speech/touch 触发，
        // 它们本身也会进 accepted；touch 没有 accepted 时仍计 accepted）。
        "skipped".to_string()
    } else {
        "accepted".to_string()
    };

    Ok(StepOutcome {
        step_index: i,
        request_id: step_request_id.clone(),
        status,
        skipped,
        accepted,
        routed_to: Vec::new(),
        reason: None,
    })
}

/// 2026-12-17：steps 路径里的索引复用动作——锁外重定向成 rot-track 再下发 PlayMotion。
///
/// 令牌约定：apply_step_locked 里复用分支**没有**往 `ctx.inflight` 推 Motion 令牌
/// （那时还不知道目标资产 id，要等重定向完才能分配指令）。这条后台任务负责：
/// 1. 重定向；2. 拿锁分配指令 id、把 PlayMotion 追加给 Unity（落库 + 内存），
/// 3. 把 `(Command, id)` 推给该角色 ctx.inflight，让后续步骤等它到终态。
///
/// 失败：`on_motion_failed` 会按 `(Motion, step_request_id)` 匹配，但这条路径没有
/// Motion 令牌——所以失败时先补一条 inflight 标记再调它，保证剩余步骤真的被中止。
fn dispatch_step_reused_motion(
    st: Arc<AppState>,
    run_id: String,
    step_request_id: String,
    character_id: String,
    source_asset_id: String,
    gesture: Option<crate::protocol::Gesture>,
) {
    tokio::spawn(async move {
        let st2 = st.clone();
        let run2 = run_id.clone();
        let src2 = source_asset_id.clone();
        let ch2 = character_id.clone();
        let target = match tokio::task::spawn_blocking(move || {
            super::motion_delivery::retarget_for_character(&st2, &run2, &src2, &ch2)
        })
        .await
        {
            Ok(Ok(t)) => t,
            Ok(Err(reason)) => {
                // 先补一个 Motion 令牌，让 on_motion_failed 的匹配能生效并中止后续步骤。
                {
                    let mut ctxs = st.step_ctx.lock().unwrap_or_else(|p| p.into_inner());
                    if let Some(ctx) = ctxs.get_mut(&(run_id.clone(), character_id.clone())) {
                        if !ctx.inflight.iter().any(|(k, v)| *k == TokenKind::Motion && v == &step_request_id) {
                            ctx.inflight.push((TokenKind::Motion, step_request_id.clone()));
                        }
                    }
                }
                on_motion_failed(&st, &run_id, &step_request_id, &reason);
                return;
            }
            Err(e) => {
                on_motion_failed(&st, &run_id, &step_request_id, &format!("重定向任务异常：{e}"));
                return;
            }
        };
        let mut scenes = st.scenes.lock().expect("scenes 锁");
        let Some(rt) = scenes.get_mut(&run_id) else {
            return;
        };
        let id = match st.store.lock() {
            Ok(mut store) => next_command_id(&mut store, &run_id),
            Err(_) => format!("cmd-{}", super::state::uuid_like()),
        };
        let cmd = crate::protocol::SceneCommand {
            id: id.clone(),
            reply_id: Some(step_request_id.clone()),
            time: crate::protocol::now_rfc3339(),
            body: CommandBody::PlayMotion {
                gesture,
                character_id: character_id.clone(),
                motion_asset_id: target,
            },
        };
        // 先落库再发布到内存（与 commit_write 路径一致：重启后未回执的指令还能补拉）。
        if let Err(e) = st.store.lock().map(|store: std::sync::MutexGuard<'_, crate::store::Store>| {
            store.upsert_command(
                &run_id,
                &cmd.id,
                cmd.reply_id.as_deref(),
                &serde_json::to_string(&cmd).unwrap_or_default(),
            )
        }) {
            tracing::warn!("steps 复用动作指令落库任务异常：{e}");
        }
        rt.append_command(cmd);
        // 令牌：本步占位的是 (Motion, step_request_id)，换成这条 PlayMotion 指令，
        // 后续步骤等它到终态（CommandResult）才放行。
        let mut ctxs = st.step_ctx.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(ctx) = ctxs.get_mut(&(run_id.clone(), character_id.clone())) {
            let mut replaced = false;
            for t in ctx.inflight.iter_mut() {
                if t.0 == TokenKind::Motion && t.1 == step_request_id {
                    t.0 = TokenKind::Command;
                    t.1 = id.clone();
                    replaced = true;
                    break;
                }
            }
            if !replaced {
                ctx.inflight.push((TokenKind::Command, id.clone()));
            }
        }
    });
}

/// 把动作作业派给模型（后台）。成功后由既有 `dispatch_motion` 的同款逻辑回填。
fn dispatch_step_motion(
    st: Arc<AppState>,
    run_id: String,
    jobs: Vec<(crate::motion::MotionJob, Vec<String>, String, Option<crate::protocol::Gesture>)>,
) {
    if jobs.is_empty() {
        return;
    }
    for (job, tags, prompt, gesture) in jobs {
        let st2 = st.clone();
        let run_id2 = run_id.clone();
        let step_request_id = job.request_id.clone();
        let character_id = job.character_id.clone();
        tokio::spawn(async move {
            let lane = {
                let mut scenes = st2.scenes.lock().expect("scenes 锁");
                let mut lane = 0u8;
                if let Some(rt) = scenes.get_mut(&run_id2) {
                    rt.motion.mark_generating(&step_request_id);
                    lane = super::tools::lane_for_character(rt, &character_id);
                }
                lane
            };
            let Some(adapter) = st2.adapter.clone() else {
                on_motion_failed(&st2, &run_id2, &step_request_id, "动作模块未接通");
                return;
            };
            match adapter.generate_motion_on(lane, &prompt, job.posture, job.frames).await {
                crate::models::JobOutcome::Ok(m) => {
                    // ① 源 BVH 落盘为 MotionSource + 登记索引。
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
                            on_motion_failed(
                                &st2,
                                &run_id2,
                                &step_request_id,
                                &format!("源动作包 {} 落盘失败：{e}", m.asset_id),
                            );
                            return;
                        }
                        let entry = crate::protocol::MotionIndexEntry {
                            motion_asset_id: m.asset_id.clone(),
                            prompt: prompt.clone(),
                            tags,
                            posture: job.posture,
                            source_skeleton: m.source_skeleton.clone(),
                            duration_ms: m.duration_ms,
                            model_config: Some(crate::models::ModelRole::Motion.as_str().into()),
                            created_at: crate::protocol::now_rfc3339(),
                        };
                        if let Err(e) = store.insert_motion(&entry) {
                            tracing::warn!("动作 {} 登记索引失败：{e}", m.asset_id);
                        }
                    }
                    // ② 按角色重定向 BVH → rot-track（MotionTarget）。失败 ⇒ 作业 Failed + 中止后续步骤。
                    // 2026-12-18 评审 M2：重定向是同步读盘 + 算骨架 + 写盘，不能占着 Tokio 异步线程跑，
                    // 移进 spawn_blocking（与索引复用分支同款）；失败语义不变：Err / 任务异常都走 on_motion_failed。
                    let st_rt = st2.clone();
                    let run_rt = run_id2.clone();
                    let src_rt = m.asset_id.clone();
                    let ch_rt = character_id.clone();
                    let target = match tokio::task::spawn_blocking(move || {
                        super::motion_delivery::retarget_for_character(&st_rt, &run_rt, &src_rt, &ch_rt)
                    })
                    .await
                    {
                        Ok(Ok(t)) => t,
                        Ok(Err(reason)) => {
                            tracing::warn!("动作 {} 重定向失败：{reason}", m.asset_id);
                            on_motion_failed(&st2, &run_id2, &step_request_id, &reason);
                            return;
                        }
                        Err(e) => {
                            let reason = format!("重定向任务异常：{e}");
                            tracing::warn!("动作 {} 重定向任务异常：{e}", m.asset_id);
                            on_motion_failed(&st2, &run_id2, &step_request_id, &reason);
                            return;
                        }
                    };
                    // ③ 推进作业状态，下发 PlayMotion（motionAssetId 指向目标 rot-track）。
                    let mut scenes = st2.scenes.lock().expect("scenes 锁");
                    if let Some(rt) = scenes.get_mut(&run_id2) {
                        rt.motion.mark_generated(&step_request_id, &m.asset_id);
                        rt.motion.mark_retargeted(&step_request_id, &target);
                        let id = match st2.store.lock() {
                            Ok(mut store) => next_command_id(&mut store, &run_id2),
                            Err(_) => format!("cmd-{}", super::state::uuid_like()),
                        };
                        rt.append_command(crate::protocol::SceneCommand {
                            id: id.clone(),
                            reply_id: Some(step_request_id.clone()),
                            time: crate::protocol::now_rfc3339(),
                            body: CommandBody::PlayMotion {
                                gesture,
                                character_id: character_id.clone(),
                                motion_asset_id: target,
                            },
                        });
                        // 令牌从 Motion 换成这条 PlayMotion 指令（完成后再放行下一步）。
                        // 注意：锁顺序 先 scenes 后 step_ctx，和 on_command_terminal 一致。
                        let mut ctxs = st2.step_ctx.lock().unwrap_or_else(|p| p.into_inner());
                        if let Some(ctx) = ctxs.get_mut(&(run_id2.clone(), character_id.clone())) {
                            if let Some(pos) = ctx
                                .inflight
                                .iter()
                                .position(|(k, v)| *k == TokenKind::Motion && v == &step_request_id)
                            {
                                ctx.inflight[pos] = (TokenKind::Command, id.clone());
                            }
                        }
                    }
                }
                other => {
                    let reason = format!("动作生成失败：{:?}", other.error_code());
                    on_motion_failed(&st2, &run_id2, &step_request_id, &reason);
                }
            }
        });
    }
}

/// 动作生成失败：标作业失败 + 中止该角色整轮剩余步骤。
pub(super) fn on_motion_failed(st: &Arc<AppState>, run_id: &str, request_id: &str, reason: &str) {
    tracing::warn!("动作作业 {request_id} 失败：{reason}");
    {
        let mut scenes = st.scenes.lock().expect("scenes 锁");
        if let Some(rt) = scenes.get_mut(run_id) {
            rt.motion.fail(request_id, reason);
        }
    }
    let mut ctxs = st.step_ctx.lock().unwrap_or_else(|p| p.into_inner());
    let mut aborted_for: Option<String> = None;
    let mut continue_chars: Vec<(String, String)> = Vec::new();
    for ((rid, ch), ctx) in ctxs.iter_mut() {
        if rid == run_id
            && ctx
                .inflight
                .iter()
                .any(|(k, v)| *k == TokenKind::Motion && v == request_id)
        {
            if ctx.continue_on_error {
                // 继续执行后续步骤：只摘掉这个失败的动作令牌，后面照常放行。
                ctx.inflight
                    .retain(|(k, v)| !(*k == TokenKind::Motion && v == request_id));
                let ch_reason = format!("动作生成失败：{reason}");
                if let Some(o) = ctx.outcomes.iter_mut().find(|o| o.request_id == request_id) {
                    o.status = "failed".into();
                    o.reason = Some(ch_reason.clone());
                }
                continue_chars.push((ch.clone(), ctx.request_id.clone()));
            } else {
                abort(ctx, format!("动作生成失败（{request_id}）：{reason}；后续步骤中止"));
                ctx.remaining.clear();
                aborted_for = Some(ch.clone());
            }
        }
    }
    drop(ctxs);
    for (character, request_id) in continue_chars {
        let st2 = st.clone();
        let run2 = run_id.to_string();
        tokio::spawn(async move {
            release_next_steps(&st2, &run2, &character, &request_id).await;
        });
    }
    if let Some(ch) = aborted_for {
        st.god.push(
            "steps",
            format!("{ch} 的 steps 序列因动作生成失败而中止：{reason}"),
            serde_json::json!({ "characterId": ch, "requestId": request_id, "reason": reason }),
        );
    }
}

/// Unity 回报某条指令终态时调用（由 `http/scene.rs::handle_immediate` 转发）。
///
/// 释放对应的令牌；某角色一轮 steps 的全部令牌清空后，按顺序放行下一批步骤。
pub(super) async fn on_command_terminal(
    st: &Arc<AppState>,
    run_id: &str,
    command_id: &str,
    status: CommandStatus,
    detail: Option<&str>,
) {
    let failed = matches!(status, CommandStatus::Failed | CommandStatus::Expired);
    let mut to_release: Vec<(String, String)> = Vec::new(); // (character, request_id)
    let mut aborted_chars: Vec<(String, String)> = Vec::new();
    let mut continued_notes: Vec<(String, String)> = Vec::new();
    let mut speak_done: Vec<String> = Vec::new();
    {
        let mut ctxs = st.step_ctx.lock().unwrap_or_else(|p| p.into_inner());
        for ((rid, ch), ctx) in ctxs.iter_mut() {
            if rid != run_id {
                continue;
            }
            let before = ctx.inflight.len();
            ctx.inflight
                .retain(|(k, v)| !(*k == TokenKind::Command && v == command_id));
            if ctx.inflight.len() == before {
                continue;
            }
            if failed {
                // 2026-12-19 复审修复：异步失败要回写对应步的结果（原来 continue_on_error 只记上帝视角，
                // ctx.outcomes 里那步仍是 accepted）。
                let ch_reason = detail.unwrap_or("执行失败").to_string();
                if let Some(step_index) = ctx.command_steps.get(command_id).copied() {
                    if let Some(o) = ctx.outcomes.iter_mut().find(|o| o.step_index == step_index) {
                        o.status = "failed".into();
                        o.reason = Some(format!("指令 {command_id} 执行失败：{ch_reason}"));
                    }
                }
                if ctx.continue_on_error {
                    // 2026-12-19：continue_on_error=true 时某条指令失败只记原因，
                    // 后续步骤照常放行（不再中止）。
                    continued_notes.push((ch.clone(), format!("{command_id}: {ch_reason}")));
                    if ctx.inflight.is_empty() && !ctx.aborted && !ctx.remaining.is_empty() {
                        // 复审修复：直接推入待放行列表，不再用单值变量覆盖同批多角色。
                        to_release.push((ch.clone(), ctx.request_id.clone()));
                    }
                } else {
                    abort(
                        ctx,
                        format!(
                            "指令 {command_id} 执行失败（{ch_reason}）；后续步骤中止"
                        ),
                    );
                    ctx.remaining.clear();
                    aborted_chars.push((ch.clone(), ch_reason));
                }
            } else if ctx.inflight.is_empty() && !ctx.aborted && !ctx.remaining.is_empty() {
                // 复审修复：直接推入待放行列表，不再用单值变量覆盖同批多角色。
                to_release.push((ch.clone(), ctx.request_id.clone()));
            }
        }
    }
    for (ch, reason) in aborted_chars {
        st.god.push(
            "steps",
            format!("{ch} 的 steps 序列中止：{reason}"),
            serde_json::json!({ "characterId": ch, "commandId": command_id, "reason": reason }),
        );
    }
    for (ch, reason) in continued_notes {
        st.god.push(
            "steps",
            format!("{ch} 的某步失败但继续执行后续步骤：{reason}"),
            serde_json::json!({ "characterId": ch, "commandId": command_id, "reason": reason, "continued": true }),
        );
    }
    for (character, request_id) in to_release {
        release_next_steps(st, run_id, &character, &request_id).await;
    }
    let _ = &mut speak_done;
}

/// 分句组令牌是否还有未终态的分句（`<base>::s{n}`）。
///
/// 2026-12-17 二轮退修（分句首播）：`on_speech_terminal` 在每句终态时调用；组令牌 `<base>::speech{i}`
/// 应等该组全部句子都到终态（Completed/Cancelled/Failed）才释放，之后才放行下一步。
fn group_still_playing(st: &Arc<AppState>, base: &str) -> bool {
    let scenes = st.scenes.lock().expect("scenes 锁");
    let Some((run_id, rt)) = scenes.iter().next() else {
        return false;
    };
    let _ = run_id;
    let prefix = format!("{base}::s");
    // SpeechQueue 不暴露遍历全部 reply，用 get 逐个序号查（分句数很小，上限 64）。
    for n in 0..64u32 {
        let id = format!("{prefix}{n}");
        if let Some(r) = rt.speech.get(&id) {
            if !r.state.is_terminal() {
                return true;
            }
        }
    }
    false
}

/// 语音（TTS 播放）到终态时调用：释放对应 Speech 令牌并尝试放行下一批。
pub(super) async fn on_speech_terminal(st: &Arc<AppState>, run_id: &str, reply_id: &str) {
    // 2026-12-17 二轮退修（分句首播）：一条 steps 发言被拆成 `<base>::speech{i}::s0`, `::s1`…
    // 多个 Reply 逐句播放；令牌登记在 `<base>::speech{i}` 上，因此任一句（实际是最后一句）终态时，
    // 都要把「<base>::speech{i}」与「<base>::speech{i}::s*」视为同一组令牌来匹配。
    let mut to_release: Vec<(String, String)> = Vec::new();
    // 先算「这一句所在的组还有没有未终态的分句」——**必须在拿 step_ctx 锁之前**算
    // （scenes→step_ctx 才是全仓锁序，反过来会在并发放行时死锁）。
    // 分句 reply_id 形态：`<base>::speech{i}::s{n}`；组令牌登记为 `<base>::speech{i}`。
    let group_base: Option<String> = reply_id
        .rsplit_once("::s")
        .and_then(|(b, n)| {
            if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) && b.contains("::speech") {
                Some(b.to_string())
            } else {
                None
            }
        });
    let group_alive = group_base
        .as_deref()
        .map(|b| group_still_playing(st, b))
        .unwrap_or(false);
    {
        let mut ctxs = st.step_ctx.lock().unwrap_or_else(|p| p.into_inner());
        for ((rid, ch), ctx) in ctxs.iter_mut() {
            if rid != run_id {
                continue;
            }
            let before = ctx.inflight.len();
            ctx.inflight.retain(|(k, v)| {
                if *k != TokenKind::Speech {
                    return true;
                }
                if v == reply_id {
                    return false;
                }
                // 2026-12-17 二轮退修（分句首播）：组令牌 `<base>::speech{i}` 等该组全部分句终态才释放。
                if let Some(base) = group_base.as_deref() {
                    if v == base && base != reply_id {
                        return group_alive;
                    }
                }
                true
            });
            if ctx.inflight.len() != before && ctx.inflight.is_empty() && !ctx.aborted && !ctx.remaining.is_empty()
            {
                to_release.push((ch.clone(), ctx.request_id.clone()));
            }
        }
    }
    for (character, request_id) in to_release {
        release_next_steps(st, run_id, &character, &request_id).await;
    }
}

/// 放行某角色 ctx 里下一批（通常一步，若它没有异步令牌则继续往后）。
async fn release_next_steps(st: &Arc<AppState>, run_id: &str, character: &str, request_id: &str) {
    loop {
        let jobs: Vec<crate::speech_pump::SynthesisJob>;
        let mut motion_jobs = Vec::new();
        let mut motion_reuse: Vec<(String, String, String, Option<crate::protocol::Gesture>)> = Vec::new();
        let mut relays: Vec<RelayPlan> = Vec::new();
        let released_any;
        let aborted;
        {
            let mut scenes = st.scenes.lock().expect("scenes 锁");
            let mut store = st.store.lock().expect("store 锁");
            let Some(_rt) = scenes.get(run_id).map(|_| ()) else {
                return;
            };
            let mut ctxs = st.step_ctx.lock().unwrap_or_else(|p| p.into_inner());
            let Some(ctx) = ctxs.get_mut(&(run_id.to_string(), character.to_string())) else {
                return;
            };
            if ctx.request_id != request_id {
                return;
            }
            if ctx.aborted || !ctx.inflight.is_empty() || ctx.remaining.is_empty() {
                return;
            }
            // 取出下一步（画板步骤的 PNG 已在 start_steps_write 持锁前渲染好并存进 QueuedStep.board_png）
            let qs = ctx.remaining.pop_front().expect("刚判非空");
            // 构造该步的「合成请求」：复用 apply_step_locked。需要 base Read/WriteRequest：
            let req = WriteRequest {
                character_id: character.to_string(),
                request_id: request_id.to_string(),
                reply_id: Some(ctx.reply_id.clone()),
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
                board: None,
                card_action: None,
            };
            let switches = st.switches_now();
            let mut new_commands = Vec::new();
            let mut built_commands = Vec::new();
            let mut new_replies = Vec::new();
            let mut board_to_save = None;
            let mut card_outcome = None;
            let mut card_start_wake = None;
            let applied = apply_step_locked(
                st.as_ref(),
                &switches,
                run_id,
                &mut scenes,
                &mut store,
                ctx,
                &req,
                &qs,
                &mut new_commands,
                &mut built_commands,
                &mut new_replies,
                &mut motion_jobs,
                &mut motion_reuse,
                &mut relays,
                &mut board_to_save,
                &mut card_outcome,
                &mut card_start_wake,
            );
            let aborted_now = match applied {
                Ok(outcome) => {
                    // 2026-12-16：后续步骤里若带 lookAt 且被受理，更新该角色的主动注视记录
                    // （多步时后面的 lookAt 覆盖前面；"none" 清记录）。
                    if outcome.accepted.iter().any(|a| a.what == ActionKind::LookAt) {
                        if let Some(raw) = qs.step.look_at.as_deref() {
                            let t = raw.trim();
                            if !t.is_empty() {
                                let rt = scenes.get_mut(run_id).expect("存在");
                                if t.eq_ignore_ascii_case("none") {
                                    rt.active_look_at.remove(character);
                                } else {
                                    rt.active_look_at.insert(character.to_string(), t.to_string());
                                }
                            }
                        }
                    }
                    ctx.outcomes.push(outcome);
                    ctx.started_through = Some(qs.step_index);
                    false
                }
                Err((outcome, why)) => {
                    let at = outcome.step_index;
                    let will_continue = ctx.continue_on_error;
                    ctx.outcomes.push(outcome);
                    ctx.started_through = Some(qs.step_index);
                    if !will_continue {
                        abort(ctx, why.clone());
                        while let Some(rest) = ctx.remaining.pop_front() {
                            ctx.outcomes.push(StepOutcome {
                                step_index: rest.step_index,
                                request_id: rest.step_request_id.clone(),
                                status: "cancelled".into(),
                                skipped: Vec::new(),
                                accepted: Vec::new(),
                                routed_to: Vec::new(),
                                reason: Some(format!("前序步骤（第 {at} 步）失败已中止：{why}")),
                            });
                        }
                    }
                    !will_continue
                }
            };
            aborted = aborted_now;
            released_any = true;
            // 落库：指令 + 发言（同事务）。画板顺带写。
            if !new_commands.is_empty() || !new_replies.is_empty() || board_to_save.is_some() || card_outcome.is_some() {
                let fp = format!("steps-{request_id}-{}", qs.step_index);
                let response_json = serde_json::to_string(&WriteResponse {
                    reply_id: req.reply_id.clone().unwrap_or_default(),
                    accepted: Vec::new(),
                    steps: Vec::new(),
                })
                .unwrap_or_default();
                if let Err(e) = store.commit_write(crate::store::WriteCommit {
                    scene_run_id: run_id,
                    caller: character,
                    request_id: &format!("{request_id}::release::{}", qs.step_index),
                    fingerprint: &fp,
                    response_json: &response_json,
                    commands: &new_commands,
                    replies: &new_replies,
                    board: board_to_save.clone(),
                }) {
                    tracing::error!("steps 放行落库失败：{e}");
                }
            }
            let rt = scenes.get_mut(run_id).expect("存在");
            for r in &new_replies {
                if let Err(e) = rt.speech.submit(r.clone()) {
                    tracing::warn!("放行发言入队失败：{e}");
                }
            }
            for c in &built_commands {
                rt.append_command(c.clone());
            }
            let (_d, j) = rt.pump_speech(run_id, &mut store);
            jobs = j;
        }
        dispatch_step_motion(st.clone(), run_id.to_string(), motion_jobs);
        for (step_request_id, character_id, source_asset_id, gesture) in motion_reuse {
            dispatch_step_reused_motion(st.clone(), run_id.to_string(), step_request_id, character_id, source_asset_id, gesture);
        }
        for r in relays {
            if r.kind == RelayKind::Speech {
                let _ = crate::utterance::deliver_utterance(
                    st,
                    crate::utterance::UtteranceInput {
                        scene_run_id: run_id.to_string(),
                        event_id: format!("write-speech-{}", super::state::uuid_like()),
                        speaker_id: character.to_string(),
                        text: r.text.clone(),
                        emotion: None,
                        origin: r.origin,
                        listeners: None,
                        action: r.action.clone(),
                        expression: r.expression.clone(),
                        origin_event_id: Some(format!("write-speech-{}", super::state::uuid_like())),
                        // AI 定向 @：兼容旧单人 speech.to 字符串与新多人数组。
                        direct_to: r.target.clone(),
                        direct_targets: r.targets.clone(),
                        gaze: None,
                        recent: None,
                    },
                )
                .await;
            }
        }
        if !jobs.is_empty() {
            super::tools::fill_response_with_synthesis(st.clone(), run_id.to_string(), WriteResponse {
                reply_id: String::new(),
                accepted: Vec::new(),
                steps: Vec::new(),
            }, jobs)
            .await;
        }
        let more = {
            let ctxs = st.step_ctx.lock().unwrap_or_else(|p| p.into_inner());
            match ctxs.get(&(run_id.to_string(), character.to_string())) {
                Some(c) => !c.aborted && c.inflight.is_empty() && !c.remaining.is_empty(),
                None => false,
            }
        };
        if aborted || !released_any || !more {
            break;
        }
    }
}
