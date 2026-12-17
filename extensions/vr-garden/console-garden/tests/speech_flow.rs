//! 发言队列的端到端验证：走真实 HTTP 路由驱动，再只读核对队列落点。
//!
//! **为什么需要「只读核对」**：发言队列在 HTTP 层没有读接口
//! （路由只有 connect / events / commands / hosts / read / write / assets），
//! `Reply` 状态无法从任何响应里看到。所以这里用 HTTP 做动作，
//! 再用 `AppState.scenes` 只读观察结果——不直接改队列状态，
//! 免得退化成 `src/speech.rs` 里单元测试的重复。
//!
//! **当前有一处结构性缺口**，几处用例是照现状写的，原因都写在用例注释里：
//! 发言提交后没有任何生产方把它推进到 `Ready` / `Playing`，
//! 也不会下发 `PlaySpeech` 指令。详见文末「已知缺口」两条 `#[ignore]` 用例。

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use console_garden::http::{router, AppState, SceneRuntime};
use console_garden::protocol::ReplyState;
use console_garden::Limits;
use serde_json::{json, Value};
use tower::util::ServiceExt;

mod common;

// ---------------------------------------------------------------------------
// 脚手架（照 tests/fake_clients.rs 的写法）
// ---------------------------------------------------------------------------

/// 起一个内存态服务，发言队列容量可调。
fn state(limits: Limits) -> (Arc<AppState>, tempfile::TempDir) {
    state_impl(limits, None)
}

/// 起一个服务，可注入模型适配器。
fn state_with_adapter(
    n: usize,
    adapter: Option<console_garden::http::SharedAdapter>,
) -> (Arc<AppState>, tempfile::TempDir) {
    state_impl(
        Limits {
            speech_queue: n,
            ..common::test_limits()
        },
        adapter,
    )
}

fn state_impl(
    limits: Limits,
    adapter: Option<console_garden::http::SharedAdapter>,
) -> (Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().expect("临时目录");
    // ⚠️ 改造点：原来这里直接写 `Arc::new(AppState { ..四个字段.. })`。
    //    新 `AppState` 多了 switches / control / internal_token / workspace_path /
    //    god / http 六个字段，字面量在六个测试文件里各抄一份不现实。
    //    统一收到 `common::state_with_roles`：传「配了哪些 program」，
    //    它顺手把对应开关也打开（原测试的语义是「配了即可用」）。
    let roles = if adapter.is_some() {
        console_garden::models::ModelRole::all().to_vec()
    } else {
        Vec::new()
    };
    let st = common::state_with_roles(dir.path(), limits, adapter, roles);
    (st, dir)
}

/// 发言队列容量为 `n` 的服务。
fn state_with_queue(n: usize) -> (Arc<AppState>, tempfile::TempDir) {
    state(Limits {
        speech_queue: n,
        ..common::test_limits()
    })
}

async fn call(st: &Arc<AppState>, mut req: Request<Body>) -> (StatusCode, Value) {
    // 手动补 ConnectInfo：`/v1/scene/connect` 要用它判来源；oneshot 的内存路由
    // 没有 TCP 连接 ⇒ 提取器失败 ⇒ 500（2026-12-14 实撞）。
    req.extensions_mut().insert(axum::extract::ConnectInfo(
        std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
    ));
    let res = router(st.clone()).oneshot(req).await.expect("路由");
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 8 * 1024 * 1024)
        .await
        .expect("读 body");
    let v: Value = if bytes.is_empty() {
        json!(null)
    } else {
        serde_json::from_slice(&bytes).unwrap_or(json!(null))
    };
    (status, v)
}

async fn post_json(st: &Arc<AppState>, path: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    call(st, req).await
}

async fn get_uri(st: &Arc<AppState>, uri: &str) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    call(st, req).await
}

async fn connect(st: &Arc<AppState>) -> String {
    let (code, body) = post_json(
        st,
        "/v1/scene/connect",
        json!({ "player": { "position": { "x": 0.0, "y": 0.0, "z": 0.0 }, "yaw": 0.0 } }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "连接应成功：{body}");
    body["sceneRunId"]
        .as_str()
        .expect("要有实例 ID")
        .to_string()
}

/// 给角色绑一个会话。
///
/// ⚠️ 改造点：原来调 `POST /v1/hosts/bind`，那条端点已删。
/// 现在直接把 `purpose="garden"` 绑定写进 `bindings.json`（绑定归 UC 控制面）。
/// 语义等价：这些用例只是要「这个角色有个会话能接活」。
fn bind(st: &Arc<AppState>, who: &str) {
    common::bind_host(st, who, &format!("sess-{who}"));
}

/// 提交一段发言。
async fn say(st: &Arc<AppState>, who: &str, req: &str, text: &str) -> (StatusCode, Value) {
    post_json(
        st,
        "/v1/write",
        json!({
            "characterId": who,
            "requestId": req,
            "speech": { "text": text }
        }),
    )
    .await
}

/// 推一批现场事件。
async fn push_events(st: &Arc<AppState>, run: &str, events: Value) -> (StatusCode, Value) {
    post_json(
        st,
        "/v1/scene/events",
        json!({ "sceneRunId": run, "sceneSeq": 1, "events": events }),
    )
    .await
}

/// 回报一段语音的播放进度。
async fn progress(st: &Arc<AppState>, run: &str, event_id: &str, reply_id: &str, state: &str) {
    let (code, body) = push_events(
        st,
        run,
        json!([{
            "id": event_id,
            "time": "2026-11-26T10:00:00+08:00",
            "body": {
                "kind": "speech_progress",
                "replyId": reply_id,
                "chunkIndex": 0,
                "state": state
            }
        }]),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "进度回报应成功：{body}");
}

// ---------------------------------------------------------------------------
// 只读核对：HTTP 层没有发言队列的读接口，这里直接看内存落点
// ---------------------------------------------------------------------------

fn with_rt<R>(st: &Arc<AppState>, f: impl FnOnce(&SceneRuntime) -> R) -> R {
    let scenes = st.scenes.lock().expect("scenes 锁");
    let rt = scenes.values().next().expect("应已有一个花园实例");
    f(rt)
}

/// 某条发言当前的状态。
fn reply_state(st: &Arc<AppState>, reply_id: &str) -> Option<ReplyState> {
    with_rt(st, |rt| rt.speech.get(reply_id).map(|r| r.state))
}

/// 队列里还没到终态的条数。
fn pending(st: &Arc<AppState>) -> usize {
    with_rt(st, |rt| rt.speech.pending())
}

/// 当前在播的那条。
fn playing(st: &Arc<AppState>) -> Option<String> {
    with_rt(st, |rt| rt.speech.playing().map(|r| r.reply_id.clone()))
}

/// 队列里的受理顺序（所有条目，含终态）。
fn queue_order(st: &Arc<AppState>) -> Vec<String> {
    with_rt(st, |rt| {
        let mut v: Vec<(u64, String)> = ["fish::s1::speech", "fish::s2::speech", "cat::s1::speech"]
            .iter()
            .filter_map(|id| rt.speech.get(id).map(|r| (r.order, r.reply_id.clone())))
            .collect();
        v.sort_by_key(|(o, _)| *o);
        v.into_iter().map(|(_, id)| id).collect()
    })
}

// ---------------------------------------------------------------------------
// 1. 提交发言确实进了队列
// ---------------------------------------------------------------------------

#[tokio::test]
async fn submitted_speech_lands_in_queue_as_queued() {
    let (st, _d) = state_with_queue(8);
    let _run = connect(&st).await;
    bind(&st, "fish");

    let (code, body) = say(&st, "fish", "s1", "第一句").await;
    assert_eq!(code, StatusCode::OK, "发言应受理：{body}");
    assert_eq!(body["accepted"][0]["what"], "speech");
    assert_eq!(
        body["accepted"][0]["requestId"], "fish::s1::speech",
        "受理回执要给出发言的稳定 ID，Unity 回进度时按它指回：{body}"
    );

    let reply_id = "fish::s1::speech";
    // pump 一提交就取去合成，所以这里直接是 synthesizing。Queued 只是入队瞬间的状态。
    assert_eq!(
        reply_state(&st, reply_id),
        Some(ReplyState::Synthesizing),
        "受理后立刻被合成驱动取走，进入 synthesizing"
    );
    with_rt(&st, |rt| {
        let r = rt.speech.get(reply_id).expect("队列里应有这条");
        assert_eq!(r.text, "第一句", "正文不能丢");
        assert_eq!(r.character_id, "fish", "归属要记住，停播时按角色找");
    });
    assert_eq!(pending(&st), 1);
}

// ---------------------------------------------------------------------------
// 2. 全场共用一个队列，容量上限真的生效
// ---------------------------------------------------------------------------

#[tokio::test]
async fn one_queue_for_all_characters_and_it_is_bounded() {
    let (st, _d) = state_with_queue(1);
    let _run = connect(&st).await;
    for who in ["fish", "cat"] {
        bind(&st, who);
    }

    let (code, body) = say(&st, "fish", "s1", "我先说").await;
    assert_eq!(code, StatusCode::OK, "容量 1，第一条应受理：{body}");

    // 队列是全场共用的：cat 不能另开一个自己的队列挤进来
    let (code, body) = say(&st, "cat", "s1", "我也要说").await;
    assert_eq!(
        code,
        StatusCode::SERVICE_UNAVAILABLE,
        "满了要回 503：{body}"
    );
    assert_eq!(body["data"]["code"], "busy", "错误码要是 busy：{body}");
    assert!(
        body["data"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains('1'),
        "报错要带上限，便于排查：{body}"
    );

    assert_eq!(pending(&st), 1, "被拒的那条不该入队");
    assert_eq!(
        reply_state(&st, "cat::s1::speech"),
        None,
        "被拒的发言不许在队列里留影子"
    );
}

// ---------------------------------------------------------------------------
// 3. 被拒的写请求不占发言位
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rejected_write_does_not_consume_a_speech_slot() {
    let (st, _d) = state_with_queue(1);
    let _run = connect(&st).await;
    bind(&st, "fish");

    // 没有任何可执行动作 → 400，不该留下排队痕迹
    let (code, body) = post_json(
        &st,
        "/v1/write",
        json!({ "characterId": "fish", "requestId": "empty" }),
    )
    .await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(pending(&st), 0, "失败的请求不该占位");

    // 容量 1 仍然可用
    let (code, body) = say(&st, "fish", "s1", "这才算第一句").await;
    assert_eq!(code, StatusCode::OK, "第一条该受理：{body}");
    assert_eq!(pending(&st), 1);
}

// ---------------------------------------------------------------------------
// 4. 同一 requestId 重试不重复占位
// ---------------------------------------------------------------------------

#[tokio::test]
async fn identical_retry_does_not_double_book() {
    let (st, _d) = state_with_queue(1);
    let _run = connect(&st).await;
    bind(&st, "fish");

    let (code, _) = say(&st, "fish", "s1", "说一次").await;
    assert_eq!(code, StatusCode::OK);

    // 原样重试：回同一回执，不新建队列条目
    let (code, body) = say(&st, "fish", "s1", "说一次").await;
    assert_eq!(code, StatusCode::OK, "重试应回放原回执：{body}");
    assert_eq!(
        body["accepted"][0]["requestId"], "fish::s1::speech",
        "重试要回同一个发言 ID：{body}"
    );
    assert_eq!(pending(&st), 1, "重试不能占第二个位置");

    // 位置只剩 0 个，新请求应被拒
    let (code, _) = say(&st, "fish", "s2", "第二句").await;
    assert_eq!(
        code,
        StatusCode::SERVICE_UNAVAILABLE,
        "位置已被第一条占着，新请求该回 busy"
    );
}

// ---------------------------------------------------------------------------
// 5. 手动停播：只取消这一条，不清别人
// ---------------------------------------------------------------------------

#[tokio::test]
async fn interrupted_cancels_that_reply_only() {
    let (st, _d) = state_with_queue(8);
    let run = connect(&st).await;
    bind(&st, "fish");

    say(&st, "fish", "s1", "会被打断的一句").await;
    say(&st, "fish", "s2", "还排着的一句").await;
    assert_eq!(pending(&st), 2);

    progress(&st, &run, "prog-1", "fish::s1::speech", "interrupted").await;

    assert_eq!(
        reply_state(&st, "fish::s1::speech"),
        Some(ReplyState::Cancelled),
        "被打断的这条要进终态 cancelled"
    );
    with_rt(&st, |rt| {
        let r = rt.speech.get("fish::s1::speech").expect("条目还在");
        assert!(r.chunks.is_empty(), "取消要清掉已合成的段——后续段不补播");
    });
    assert_eq!(
        reply_state(&st, "fish::s2::speech"),
        Some(ReplyState::Synthesizing),
        "别的发言不许被连带取消（它已被取去合成）"
    );
    assert_eq!(pending(&st), 1, "终态不再计入待处理");
}

// ---------------------------------------------------------------------------
// 6. 打错 ID 的停播不回滚别人
// ---------------------------------------------------------------------------

#[tokio::test]
async fn interrupted_for_unknown_reply_is_ignored() {
    let (st, _d) = state_with_queue(8);
    let run = connect(&st).await;
    bind(&st, "fish");

    say(&st, "fish", "s1", "别被误伤").await;

    progress(&st, &run, "prog-ghost", "nobody::x::speech", "interrupted").await;

    assert_eq!(
        reply_state(&st, "fish::s1::speech"),
        Some(ReplyState::Synthesizing),
        "不存在的 ID 不该取消到别人身上（它已被取去合成）"
    );
    assert_eq!(pending(&st), 1);
}

// ---------------------------------------------------------------------------
// 7. 两位角色各提交一段：都在队列里，但谁都没进播放
//
// 「一次只播一位」是队列的核心不变量，可它**在 HTTP 层验不到**：
// 没有任何生产方把发言推进 Ready/Playing，指令通道也不会下发 PlaySpeech。
// 所以这里只能验到「两位都排上了、按受理顺序、且当前无人播放」这一层。
// 目标行为留在文末 `full_round_trip_reaches_completed` 里。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn two_characters_queue_up_but_nothing_ever_plays() {
    let (st, _d) = state_with_queue(8);
    let run = connect(&st).await;
    for who in ["fish", "cat"] {
        bind(&st, who);
    }

    say(&st, "fish", "s1", "我先说").await;
    say(&st, "cat", "s1", "我接着说").await;

    assert_eq!(
        queue_order(&st),
        vec!["fish::s1::speech", "cat::s1::speech"],
        "按受理顺序排，先来的在前"
    );
    assert_eq!(pending(&st), 2);
    assert_eq!(playing(&st), None, "当前没有任何发言进到播放");

    // 指令通道里没有 PlaySpeech：发言还没走到下发那一步
    let (code, body) = get_uri(&st, &format!("/v1/scene/commands?scene_run_id={run}")).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let voice: Vec<&Value> = body["commands"]
        .as_array()
        .expect("commands 要是数组")
        .iter()
        .filter(|c| c["body"]["kind"] == "play_speech")
        .collect();
    assert!(
        voice.is_empty(),
        "现状：发言不会变成 PlaySpeech 指令（这一层还没接），实际下发 {voice:?}"
    );
}

// ---------------------------------------------------------------------------
// 8. 角色离场：只取消「在播」的那条，而现状没有在播
//
// `src/http/scene.rs` 里离场分支只在 `playing()` 非空时才 cancel，
// 播放位从来没被占过，所以这段逻辑当前走不到。用例照现状写，
// 不假装验证了「离场停播」。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn presence_leave_has_no_playing_speech_to_cancel() {
    let (st, _d) = state_with_queue(8);
    let run = connect(&st).await;
    bind(&st, "fish");

    say(&st, "fish", "s1", "排队中的话").await;
    assert_eq!(playing(&st), None, "前提：没有在播的发言");

    let (code, body) = push_events(
        &st,
        &run,
        json!([{
            "id": "presence-1",
            "time": "2026-11-26T10:00:01+08:00",
            "body": { "kind": "presence", "characterId": "fish", "present": false }
        }]),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "离场事件应受理：{body}");

    assert_eq!(playing(&st), None);
    assert_eq!(
        reply_state(&st, "fish::s1::speech"),
        Some(ReplyState::Synthesizing),
        "只处理在播那条，已进合成的发言不因离场被取消"
    );
    assert!(
        !with_rt(&st, |rt| rt
            .scene
            .present
            .get("fish")
            .copied()
            .unwrap_or(true)),
        "在场标记要跟上离场事件"
    );
}

// ---------------------------------------------------------------------------
// 已知缺口（目标行为）：修好后去掉 #[ignore] 即成为回归用例
// ---------------------------------------------------------------------------

#[tokio::test]
async fn full_round_trip_reaches_completed() {
    // 完整链路：提交发言 → 被取去合成 → 合成返回音频 → 下发 PlaySpeech
    //           → Unity 回报 started → completed → 终态。
    //
    // 需要注入假 TTS：没有模型时不该假装合成成功，
    // 那种情况下发言停在 Synthesizing 才是正确行为（另有用例守这个）。
    let adapter = common::FakeAdapter::ok("占位");
    let (st, _d) = state_with_adapter(8, Some(adapter));
    let run = connect(&st).await;
    bind(&st, "fish");

    say(&st, "fish", "s1", "一句话").await;
    let reply_id = "fish::s1::speech";

    // 2026-12-17 联调优化：写入回执异步返回（asyncTtsAck），后台合成完成后才下发 PlaySpeech。
    let mut cmd = serde_json::Value::Null;
    for _ in 0..100 {
        let (_, body) = get_uri(&st, &format!("/v1/scene/commands?scene_run_id={run}")).await;
        if let Some(found) = body["commands"]
            .as_array()
            .expect("commands 要是数组")
            .iter()
            .find(|c| c["body"]["kind"] == "play_speech")
            .cloned()
        {
            cmd = found;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(!cmd.is_null(), "没有下发 PlaySpeech，Unity 无从播放");
    assert_eq!(cmd["body"]["replyId"], reply_id);

    progress(&st, &run, "p1", reply_id, "started").await;
    assert_eq!(
        reply_state(&st, reply_id),
        Some(ReplyState::Playing),
        "started 之后应在播放"
    );
    progress(&st, &run, "p2", reply_id, "completed").await;
    assert_eq!(
        reply_state(&st, reply_id),
        Some(ReplyState::Completed),
        "completed 之后应到终态"
    );
    assert_eq!(playing(&st), None, "播完要释放播放位");
}

#[tokio::test]
async fn without_tts_speech_waits_rather_than_pretending() {
    // 没接 TTS 时：不能假装合成成功、也不能下发没有音频的播放指令。
    // 发言停在 Synthesizing，等模型接通。
    let (st, _d) = state_with_queue(8);
    let run = connect(&st).await;
    bind(&st, "fish");

    say(&st, "fish", "s1", "一句话").await;
    let reply_id = "fish::s1::speech";

    assert_eq!(
        reply_state(&st, reply_id),
        Some(ReplyState::Synthesizing),
        "等在合成阶段，不能自己蹦到 Ready"
    );
    let (_, body) = get_uri(&st, &format!("/v1/scene/commands?scene_run_id={run}")).await;
    assert!(
        body["commands"]
            .as_array()
            .expect("commands 要是数组")
            .iter()
            .all(|c| c["body"]["kind"] != "play_speech"),
        "没有音频就不该下发播放：{body}"
    );
}

#[tokio::test]
async fn cancelled_replies_release_queue_capacity() {
    // `SpeechQueue::submit` 用 `order.len() >= capacity` 判满，
    // 而终态条目只由 `sweep()` 清理，`sweep()` 在生产代码里没有调用方。
    // 后果：一条永不 sweep 的队列，累计提交满 capacity 次之后永久回 busy。
    let (st, _d) = state_with_queue(2);
    let run = connect(&st).await;
    bind(&st, "fish");

    say(&st, "fish", "s1", "第一句").await;
    say(&st, "fish", "s2", "第二句").await;
    progress(&st, &run, "p1", "fish::s1::speech", "interrupted").await;
    progress(&st, &run, "p2", "fish::s2::speech", "interrupted").await;

    assert_eq!(pending(&st), 0, "两条都已进终态");
    let (code, body) = say(&st, "fish", "s3", "取消之后该能说").await;
    assert_eq!(
        code,
        StatusCode::OK,
        "两条都取消了，队列该有空位，实际被拒：{body}"
    );
}
