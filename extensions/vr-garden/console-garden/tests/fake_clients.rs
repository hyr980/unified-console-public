//! 伪 Unity + 伪宿主：走真实 HTTP 路由，验证接单、回执、去重和重连。
//!
//! 这一层刻意不碰模型子进程——架构稿的实现顺序第 1 步就是
//! 「用伪 Unity、伪宿主和伪模型验证花园连接、重连、事件收发、读写和资源拉取」。
//! 需要模型的用例注入 `tests/common` 里的假适配器。

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::FakeAdapter;
use console_garden::http::{router, AppState};
use serde_json::{json, Value};
use tower::util::ServiceExt;

fn state() -> (Arc<AppState>, tempfile::TempDir) {
    state_with(None)
}

fn state_with(
    adapter: Option<console_garden::http::SharedAdapter>,
) -> (Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().expect("临时目录");
    // ⚠️ 改造点：字面量改成 `common::state_with_roles`。
    let roles = if adapter.is_some() {
        console_garden::models::ModelRole::all().to_vec()
    } else {
        Vec::new()
    };
    let st = common::state_with_roles(dir.path(), common::test_limits(), adapter, roles);
    (st, dir)
}

async fn call(st: &Arc<AppState>, mut req: Request<Body>) -> (StatusCode, Value) {
    // ⚠️ 必须手动塞 `ConnectInfo`：`/v1/scene/connect` 与 `POST /v1/config/switches`
    //    用 `ConnectInfo<SocketAddr>` 判来源（本机 / 局域网）。真跑服务时 axum 从
    //    TCP 连接里填它；走 `oneshot` 的内存路由没有连接 ⇒ 提取器失败 ⇒ **每个请求 500**。
    //    2026-12-14 实撞：加鉴权后本文件 33 条一起红，响应体不是 JSON，
    //    表现却像业务逻辑坏了（`unwrap_or(json!(null))` 把 500 的空体吞成了 null）。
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

async fn get_bytes(st: &Arc<AppState>, uri: &str) -> (StatusCode, Vec<u8>) {
    let mut req = Request::builder()
        .method("GET")
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    // 同 `call`：手动补 ConnectInfo，否则 500。
    req.extensions_mut().insert(axum::extract::ConnectInfo(
        std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
    ));
    let res = router(st.clone()).oneshot(req).await.expect("路由");
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 8 * 1024 * 1024)
        .await
        .expect("读 body");
    (status, bytes.to_vec())
}

async fn put_bytes(
    st: &Arc<AppState>,
    path: &str,
    kind: &str,
    body: Vec<u8>,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("PUT")
        .uri(path)
        .header("x-asset-kind", kind)
        .body(Body::from(body))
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

fn state_event(run: &str, id: &str, seq: u64, x: f64, characters: Value) -> Value {
    json!({
        "sceneRunId": run,
        "sceneSeq": seq,
        "events": [{
            "id": id,
            "time": "2026-11-26T10:00:00+08:00",
            "body": {
                "kind": "state",
                "sceneSeq": seq,
                "player": { "position": { "x": x, "y": 0.0, "z": 0.0 }, "yaw": 0.0 },
                "characters": characters
            }
        }]
    })
}

fn utterance_event(run: &str, id: &str, seq: u64, asset: &str, listeners: Value) -> Value {
    json!({
        "sceneRunId": run,
        "sceneSeq": seq,
        "events": [{
            "id": id,
            "time": "2026-11-26T10:00:00+08:00",
            "body": {
                "kind": "utterance",
                "speakerId": "player",
                "audioAssetId": asset,
                "startMs": 0,
                "endMs": 900,
                "origin": { "x": 0.0, "y": 0.0, "z": 0.0 },
                "listeners": listeners
            }
        }]
    })
}

// ---------------------------------------------------------------------------
// 连接与重连
// ---------------------------------------------------------------------------

#[tokio::test]
async fn connect_creates_instance_with_player_only() {
    let (st, _d) = state();
    let run = connect(&st).await;
    assert!(run.starts_with("garden-"));

    let (code, body) = get_uri(&st, &format!("/v1/scene/commands?scene_run_id={run}")).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(
        body["commands"].as_array().unwrap().len(),
        0,
        "开场没有指令"
    );
}

#[tokio::test]
async fn reconnect_resumes_same_instance_and_snapshot() {
    let (st, _d) = state();
    let run = connect(&st).await;

    let ev = state_event(
        &run,
        "e1",
        3,
        1.0,
        json!([{
            "characterId": "fish",
            "present": true,
            "transform": { "position": { "x": 4.0, "y": 0.0, "z": 6.0 }, "yaw": 0.0 },
            "posture": "standing"
        }]),
    );
    let (code, body) = post_json(&st, "/v1/scene/events", ev).await;
    assert_eq!(code, StatusCode::OK, "推状态应成功：{body}");

    let (code, body) = post_json(&st, "/v1/scene/connect", json!({ "sceneRunId": run })).await;
    assert_eq!(code, StatusCode::OK);
    assert!(body["resumed"].as_bool().unwrap(), "应识别为重连");
    assert_eq!(body["sceneRunId"], run);
    assert_eq!(body["snapshot"]["sceneSeq"], 3);
}

#[tokio::test]
async fn restart_rebuilds_scene_state_and_pending_commands() {
    // 守的是 codex 指出的「进程重启恢复和指令状态有缺口」。
    let dir = tempfile::TempDir::new().expect("临时目录");
    let path = dir.path().to_path_buf();

    let run = {
        let (st, _d) = state_at(&path);
        let run = connect(&st).await;
        common::bind_host(&st, "fish", "s1");
        let (code, _) = post_json(
            &st,
            "/v1/write",
            json!({
                "characterId": "fish",
                "requestId": "move-1",
                "moveTo": { "x": 3.0, "y": 0.0, "z": 4.0 }
            }),
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        run
    };

    // 模拟进程重启：同一个数据目录重开一个服务实例
    let (st2, _d2) = state_at(&path);
    let (code, body) = post_json(&st2, "/v1/scene/connect", json!({ "sceneRunId": run })).await;
    assert_eq!(code, StatusCode::OK, "重启后应用原 ID 重连：{body}");
    assert!(body["resumed"].as_bool().unwrap());
    let pending = body["pendingCommandIds"].as_array().unwrap();
    assert_eq!(pending.len(), 1, "未确认的指令必须回放：{body}");
    assert!(
        body["cursor"].as_u64().unwrap() >= 1,
        "游标要从持久化计数器恢复，不能是 0：{body}"
    );
}

fn state_at(path: &std::path::Path) -> (Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().expect("临时目录");
    // ⚠️ 注意这里用的是 **`path`** 而不是 `dir.path()`：
    //    这条测试验的是「进程重启后从同一个库里恢复游标」，
    //    所以 `Store` 必须开在调用方给的那个持久路径上。
    //    `state_with_roles` 内部用传入的路径开库，正好满足。
    let st = common::state_with_roles(path, common::test_limits(), None, Vec::new());
    (st, dir)
}

#[tokio::test]
async fn command_ids_do_not_repeat_after_restart() {
    let dir = tempfile::TempDir::new().expect("临时目录");
    let path = dir.path().to_path_buf();

    let (run, first_id) = {
        let (st, _d) = state_at(&path);
        let run = connect(&st).await;
        common::bind_host(&st, "fish", "s1");
        post_json(
            &st,
            "/v1/write",
            json!({ "characterId": "fish", "requestId": "m1", "moveTo": { "x": 1.0, "y": 0.0, "z": 0.0 } }),
        )
        .await;
        let (_, body) = get_uri(&st, &format!("/v1/scene/commands?scene_run_id={run}")).await;
        let id = body["commands"][0]["id"].as_str().unwrap().to_string();
        (run, id)
    };

    let (st2, _d2) = state_at(&path);
    post_json(&st2, "/v1/scene/connect", json!({ "sceneRunId": run })).await;
    let (_, body) = post_json(
        &st2,
        "/v1/write",
        json!({ "characterId": "fish", "requestId": "m2", "moveTo": { "x": 2.0, "y": 0.0, "z": 0.0 } }),
    )
    .await;
    let second = body["accepted"][0]["requestId"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(
        first_id, second,
        "重启后新指令不能复用旧 ID（旧的 {first_id}，新的 {second}）"
    );
}

// ---------------------------------------------------------------------------
// 事件去重
// ---------------------------------------------------------------------------

#[tokio::test]
async fn duplicate_event_is_acked_but_applied_once() {
    let (st, _d) = state();
    let run = connect(&st).await;

    let ev = json!({
        "sceneRunId": run,
        "sceneSeq": 1,
        "events": [{
            "id": "dup-1",
            "time": "2026-11-26T10:00:00+08:00",
            "body": { "kind": "touch", "characterId": "fish" }
        }]
    });

    let (code, first) = post_json(&st, "/v1/scene/events", ev.clone()).await;
    assert_eq!(code, StatusCode::OK, "{first}");
    assert_eq!(first["accepted"][0], "dup-1");

    let (code, second) = post_json(&st, "/v1/scene/events", ev).await;
    assert_eq!(code, StatusCode::OK);
    assert!(second["accepted"].as_array().unwrap().is_empty());
    assert_eq!(second["duplicates"][0], "dup-1");
}

#[tokio::test]
async fn same_event_id_with_different_content_is_conflict_not_db_error() {
    let (st, _d) = state();
    let run = connect(&st).await;

    let mk = |character: &str| {
        json!({
            "sceneRunId": run,
            "sceneSeq": 1,
            "events": [{
                "id": "conflict-1",
                "time": "2026-11-26T10:00:00+08:00",
                "body": { "kind": "touch", "characterId": character }
            }]
        })
    };

    post_json(&st, "/v1/scene/events", mk("fish")).await;
    let (code, body) = post_json(&st, "/v1/scene/events", mk("cat")).await;
    assert_eq!(code, StatusCode::CONFLICT, "内容冲突要回 409：{body}");
    assert_eq!(body["data"]["code"], "conflict");
}

#[tokio::test]
async fn event_retry_after_dedup_write_still_applies_once() {
    // 守「去重记录了但快照没写成，重试被当重复丢掉」那个坑。
    let (st, _d) = state();
    let run = connect(&st).await;
    let ev = state_event(&run, "s1", 4, 2.5, json!([]));

    let (code, first) = post_json(&st, "/v1/scene/events", ev.clone()).await;
    assert_eq!(code, StatusCode::OK, "{first}");
    let (code, second) = post_json(&st, "/v1/scene/events", ev).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(second["duplicates"][0], "s1", "第二次应认成重复");

    // 状态已生效，没丢
    let (_, body) = post_json(&st, "/v1/scene/connect", json!({ "sceneRunId": run })).await;
    assert_eq!(body["snapshot"]["sceneSeq"], 4);
    assert_eq!(body["snapshot"]["player"]["position"]["x"], 2.5);
}

#[tokio::test]
async fn stale_state_snapshot_does_not_roll_back_scene() {
    let (st, _d) = state();
    let run = connect(&st).await;
    post_json(
        &st,
        "/v1/scene/events",
        state_event(&run, "s5", 5, 5.0, json!([])),
    )
    .await;
    post_json(
        &st,
        "/v1/scene/events",
        state_event(&run, "s3", 3, 3.0, json!([])),
    )
    .await;

    let (_, body) = post_json(&st, "/v1/scene/connect", json!({ "sceneRunId": run })).await;
    assert_eq!(body["snapshot"]["sceneSeq"], 5, "旧快照不该覆盖新的");
    assert_eq!(body["snapshot"]["player"]["position"]["x"], 5.0);
}

#[tokio::test]
async fn unknown_instance_is_404() {
    let (st, _d) = state();
    let (code, body) = post_json(
        &st,
        "/v1/scene/events",
        json!({ "sceneRunId": "garden-nope", "sceneSeq": 1, "events": [] }),
    )
    .await;
    assert_eq!(code, StatusCode::NOT_FOUND);
    assert_eq!(body["data"]["code"], "not_found");
}

// ---------------------------------------------------------------------------
// 写请求去重
// ---------------------------------------------------------------------------

#[tokio::test]
async fn identical_write_retry_returns_same_receipt_not_new_command() {
    // 守的是 codex 指出的「写入重试会重复下发」。
    let (st, _d) = state();
    let run = connect(&st).await;
    common::bind_host(&st, "fish", "s1");

    let body = json!({
        "characterId": "fish",
        "requestId": "move-1",
        "moveTo": { "x": 3.0, "y": 0.0, "z": 4.0 }
    });

    let (code, first) = post_json(&st, "/v1/write", body.clone()).await;
    assert_eq!(code, StatusCode::OK, "{first}");
    let first_id = first["accepted"][0]["requestId"]
        .as_str()
        .unwrap()
        .to_string();

    let (code, second) = post_json(&st, "/v1/write", body.clone()).await;
    assert_eq!(code, StatusCode::OK);
    let second_id = second["accepted"][0]["requestId"].as_str().unwrap();
    assert_eq!(
        first_id, second_id,
        "同内容重试必须回同一指令 ID，不能新建 cmd-2"
    );

    // 重试不该产生第二条指令
    let (_, body) = get_uri(&st, &format!("/v1/scene/commands?scene_run_id={run}")).await;
    assert_eq!(
        body["commands"].as_array().unwrap().len(),
        1,
        "重试不能重复下发：{body}"
    );
}

#[tokio::test]
async fn same_request_id_different_content_is_conflict() {
    let (st, _d) = state();
    let _run = connect(&st).await;
    common::bind_host(&st, "fish", "s1");

    let (code, _) = post_json(
        &st,
        "/v1/write",
        json!({ "characterId": "fish", "requestId": "r1", "moveTo": { "x": 1.0, "y": 0.0, "z": 0.0 } }),
    )
    .await;
    assert_eq!(code, StatusCode::OK);

    let (code, body) = post_json(
        &st,
        "/v1/write",
        json!({ "characterId": "fish", "requestId": "r1", "moveTo": { "x": 9.0, "y": 0.0, "z": 9.0 } }),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT, "同 ID 不同内容要报冲突：{body}");
    assert_eq!(body["data"]["code"], "conflict");
}

#[tokio::test]
async fn different_characters_can_reuse_same_request_id() {
    let (st, _d) = state();
    let _run = connect(&st).await;
    for who in ["fish", "cat"] {
        common::bind_host(&st, who, &format!("h-{who}"));
    }

    for who in ["fish", "cat"] {
        let (code, body) = post_json(
            &st,
            "/v1/write",
            json!({ "characterId": who, "requestId": "same-id", "moveTo": { "x": 1.0, "y": 0.0, "z": 0.0 } }),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{who} 应能用自己的 requestId：{body}");
    }
}

#[tokio::test]
async fn mixed_request_partial_failure_leaves_no_half_state() {
    // 座位被别人占了，整个请求要拒绝，不能留下已排队的语音。
    let (st, _d) = state();
    let run = connect(&st).await;
    for who in ["fish", "cat"] {
        common::bind_host(&st, who, &format!("h-{who}"));
    }

    // fish 先坐下
    let (code, _) = post_json(
        &st,
        "/v1/write",
        json!({
            "characterId": "fish",
            "requestId": "fish-sit",
            "interaction": { "op": "sit", "seatId": "seat-1" }
        }),
    )
    .await;
    assert_eq!(code, StatusCode::OK);

    // cat 想边说话边坐同一个座位
    let (code, body) = post_json(
        &st,
        "/v1/write",
        json!({
            "characterId": "cat",
            "requestId": "cat-mixed",
            "speech": { "text": "我也想坐" },
            "interaction": { "op": "sit", "seatId": "seat-1" }
        }),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT);
    assert_eq!(body["data"]["code"], "seat_occupied");

    // 语音不该被排队。
    //
    // ⚠️ 原版读 `/v1/hosts/events` 看有没有事件。那条端点已删，
    //    改成直接看**发言队列**里有没有 cat 的那条——这才是「半截副作用」
    //    真正会落到的位置（原版绕到宿主事件流是间接的）。
    {
        let scenes = st.scenes.lock().unwrap();
        let rt = scenes.get(&run).expect("实例该还在");
        assert_eq!(
            rt.speech.pending(),
            0,
            "座位被占导致整个请求失败时，语音一句都不该进队列"
        );
    }
    // 顺带确认没留下 requestId=cat-mixed 的回执（下一句不带 speech 也不会被当成重复）
    let (code, _) = post_json(
        &st,
        "/v1/write",
        json!({
            "characterId": "cat",
            "requestId": "cat-mixed-retry",
            "speech": { "text": "我换个座位" }
        }),
    )
    .await;
    assert_eq!(
        code,
        StatusCode::OK,
        "重试该能成功（说明上一轮没留半截状态）"
    );
}

#[tokio::test]
async fn write_without_actions_is_bad_request() {
    let (st, _d) = state();
    let _run = connect(&st).await;
    let (code, body) = post_json(
        &st,
        "/v1/write",
        json!({ "characterId": "fish", "requestId": "empty-1" }),
    )
    .await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    assert_eq!(body["data"]["code"], "bad_request");
}

#[tokio::test]
async fn motion_without_model_reports_unavailable_not_accepted() {
    // 守的是 codex 复现的「动作未接通却回 accepted」。
    let (st, _d) = state();
    let _run = connect(&st).await;
    common::bind_host(&st, "fish", "s1");

    let (code, body) = post_json(
        &st,
        "/v1/write",
        json!({
            "characterId": "fish",
            "requestId": "motion-1",
            "motion": { "prompt": "wave right hand" }
        }),
    )
    .await;
    assert_eq!(
        code,
        StatusCode::SERVICE_UNAVAILABLE,
        "模型没接就不该假装受理：{body}"
    );
    assert_eq!(body["data"]["code"], "host_not_ready");
}

#[tokio::test]
async fn motion_failure_does_not_block_speech_in_same_request() {
    // 动作不可用，但同一次回复里的台词照常受理。
    let (st, _d) = state();
    let _run = connect(&st).await;
    common::bind_host(&st, "fish", "s1");

    let (code, body) = post_json(
        &st,
        "/v1/write",
        json!({
            "characterId": "fish",
            "requestId": "mixed-1",
            "speech": { "text": "我挥不了手，但能说话" },
            "motion": { "prompt": "wave right hand" }
        }),
    )
    .await;
    assert_eq!(
        code,
        StatusCode::OK,
        "语音已经受理就该成功，动作失败不拖累台词：{body}"
    );
    let accepted = body["accepted"].as_array().unwrap();
    assert_eq!(accepted.len(), 1, "只有语音一项：{accepted:?}");
    assert_eq!(accepted[0]["what"], "speech");
}

// ---------------------------------------------------------------------------
// 座位
// ---------------------------------------------------------------------------

#[tokio::test]
async fn seat_race_returns_seat_occupied() {
    let (st, _d) = state();
    let _run = connect(&st).await;
    for who in ["fish", "cat"] {
        common::bind_host(&st, who, &format!("host-{who}"));
    }

    let sit = |who: &str| {
        json!({
            "characterId": who,
            "requestId": format!("{who}-sit-1"),
            "interaction": { "op": "sit", "seatId": "seat-1" }
        })
    };

    let (code, body) = post_json(&st, "/v1/write", sit("fish")).await;
    assert_eq!(code, StatusCode::OK, "fish 先坐应成功：{body}");

    let (code, body) = post_json(&st, "/v1/write", sit("cat")).await;
    assert_eq!(code, StatusCode::CONFLICT);
    assert_eq!(body["data"]["code"], "seat_occupied");
}

#[tokio::test]
async fn same_character_reoccupying_seat_is_idempotent() {
    let (st, _d) = state();
    let _run = connect(&st).await;
    common::bind_host(&st, "fish", "s1");

    for attempt in 0..2 {
        let (code, body) = post_json(
            &st,
            "/v1/write",
            json!({
                "characterId": "fish",
                "requestId": format!("sit-{attempt}"),
                "interaction": { "op": "sit", "seatId": "seat-1" }
            }),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "第 {attempt} 次该成功：{body}");
    }
}

#[tokio::test]
async fn enter_without_host_reports_host_offline() {
    let (st, _d) = state();
    let _run = connect(&st).await;
    let (code, body) = post_json(
        &st,
        "/v1/write",
        json!({ "characterId": "nobody", "requestId": "enter-1", "interaction": { "op": "enter" } }),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT);
    assert_eq!(body["data"]["code"], "host_offline");
}

// ---------------------------------------------------------------------------
// 触碰通知与逐角色历史
//
// ⚠️ 原 `host_event_stream_delivers_once_and_ack_advances` 与
//    `ack_keeps_history_readable_per_character` 都建在已删的
//    `/v1/hosts/{events,ack}` 上，下面两条是**改写版**：
//    判据保持不变（「被碰一次只通知一次」「历史逐角色隔离且不因回执消失」），
//    执行路径换成还活着的 HTTP 入口。
// ---------------------------------------------------------------------------

/// 被碰一次，只该推**一条**唤醒给被碰的那个角色。
#[tokio::test]
async fn touch_notifies_the_touched_character_exactly_once() {
    let (st, _d) = state();
    let (plugin, hits) = common::spawn_fake_plugin("test-token").await;
    let run = connect(&st).await;
    common::bind(&st, "fish", "garden", "sess-fish", &plugin);

    let (code, body) = post_json(
        &st,
        "/v1/scene/events",
        json!({
            "sceneRunId": run,
            "sceneSeq": 1,
            "events": [{
                "id": "touch-1",
                "time": "2026-11-26T10:00:00+08:00",
                "body": { "kind": "touch", "characterId": "fish" }
            }]
        }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");

    let got = hits.lock().unwrap();
    assert_eq!(got.len(), 1, "被碰一次只该推一条唤醒：{got:?}");
    assert_eq!(got[0]["purpose"], "garden");
    assert_eq!(got[0]["sessionId"], "sess-fish");
    let text = got[0]["text"].as_str().unwrap();
    assert!(text.contains("碰"), "该说清是被碰了：\n{text}");
}

/// 历史逐角色隔离，且不该被清理删掉（都没回执）。
#[tokio::test]
async fn history_is_per_character_and_survives_prune() {
    let (st, _d) = state();
    let run = connect(&st).await;

    // 直接往库里写两条各自的历史。这些用例验的是**读**与**保留**，
    // 不是投递——投递那条路由已由 `hearing.rs` 与上面几条覆盖。
    //
    // ⚠️ 正文必须是**完整合法**的 `HostEventBody` JSON。`/v1/read` 会
    //    `serde_json::from_str::<HostEventBody>` 再 `filter_map` 掉解析失败的条目——
    //    少一个 `speakerName` 不会报错，只会让那条历史**静默消失**，
    //    表现成「entries 是空数组」。我第一版就是这么写的，被这条断言抓住。
    {
        let store = st.store.lock().unwrap();
        store
            .push_history(
                &run,
                "fish",
                1,
                "e-fish",
                r#"{"kind":"heard","speakerName":"玩家","text":"只有fish听见","addressed":false}"#,
            )
            .unwrap();
        store
            .push_history(
                &run,
                "cat",
                1,
                "e-cat",
                r#"{"kind":"heard","speakerName":"玩家","text":"只有cat听见","addressed":false}"#,
            )
            .unwrap();
    }

    let (code, body) = post_json(
        &st,
        "/v1/read",
        json!({ "characterId": "fish", "query": { "kind": "history" } }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let entries = body["payload"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "fish 只该有自己那 1 条：{body}");
    let s = serde_json::to_string(&entries[0]).unwrap();
    assert!(s.contains("只有fish听见"), "实际：{s}");
    assert!(!s.contains("只有cat听见"), "不许串读别人的历史：{s}");

    // prune 一条都不该删（都没回执）
    {
        let store = st.store.lock().unwrap();
        let (_, deleted) = store.prune(20_000, 64).unwrap();
        assert_eq!(deleted, 0, "未回执的历史不该被清理删掉");
    }
}

#[tokio::test]
async fn history_is_scoped_to_reader() {
    let (st, _d) = state();
    let _run = connect(&st).await;
    common::bind_host(&st, "fish", "s1");

    post_json(
        &st,
        "/v1/scene/events",
        json!({
            "sceneRunId": _run,
            "sceneSeq": 1,
            "events": [{
                "id": "t1",
                "time": "2026-11-26T10:00:00+08:00",
                "body": { "kind": "touch", "characterId": "fish" }
            }]
        }),
    )
    .await;

    // 没绑定过的角色读不到 fish 的历史
    let (code, body) = post_json(
        &st,
        "/v1/read",
        json!({ "characterId": "stranger", "query": { "kind": "history" } }),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    assert!(
        body["payload"]["entries"].as_array().unwrap().is_empty(),
        "别人读不到我的历史：{body}"
    );
}

// ---------------------------------------------------------------------------
// 指令
// ---------------------------------------------------------------------------

#[tokio::test]
async fn commands_are_replayed_on_reconnect_until_terminal() {
    let (st, _d) = state();
    let run = connect(&st).await;
    common::bind_host(&st, "fish", "s1");

    post_json(
        &st,
        "/v1/write",
        json!({ "characterId": "fish", "requestId": "move-1", "moveTo": { "x": 3.0, "y": 0.0, "z": 4.0 } }),
    )
    .await;

    let (_, body) = get_uri(&st, &format!("/v1/scene/commands?scene_run_id={run}")).await;
    let cmd_id = body["commands"][0]["id"].as_str().unwrap().to_string();

    // accepted 后仍挂着
    post_json(
        &st,
        "/v1/scene/events",
        json!({
            "sceneRunId": run,
            "sceneSeq": 2,
            "events": [{
                "id": "res-accepted",
                "time": "2026-11-26T10:00:01+08:00",
                "body": { "kind": "command_result", "requestId": cmd_id, "status": "accepted" }
            }]
        }),
    )
    .await;
    let (_, body) = post_json(&st, "/v1/scene/connect", json!({ "sceneRunId": run })).await;
    assert!(
        body["pendingCommandIds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(cmd_id.as_str())),
        "accepted 的指令重连仍要回放：{body}"
    );

    // started 后仍挂着
    post_json(
        &st,
        "/v1/scene/events",
        json!({
            "sceneRunId": run,
            "sceneSeq": 3,
            "events": [{
                "id": "res-started",
                "time": "2026-11-26T10:00:02+08:00",
                "body": { "kind": "command_result", "requestId": cmd_id, "status": "started" }
            }]
        }),
    )
    .await;
    let (_, body) = post_json(&st, "/v1/scene/connect", json!({ "sceneRunId": run })).await;
    assert!(
        body["pendingCommandIds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(cmd_id.as_str())),
        "started 的指令重连仍要回放：{body}"
    );

    // done 后移除
    post_json(
        &st,
        "/v1/scene/events",
        json!({
            "sceneRunId": run,
            "sceneSeq": 4,
            "events": [{
                "id": "res-done",
                "time": "2026-11-26T10:00:03+08:00",
                "body": { "kind": "command_result", "requestId": cmd_id, "status": "done" }
            }]
        }),
    )
    .await;
    let (_, body) = post_json(&st, "/v1/scene/connect", json!({ "sceneRunId": run })).await;
    assert!(
        !body["pendingCommandIds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(cmd_id.as_str())),
        "done 之后不该再回放：{body}"
    );
}

// ---------------------------------------------------------------------------
// 资源
// ---------------------------------------------------------------------------

#[tokio::test]
async fn asset_upload_then_read_returns_same_bytes() {
    let (st, _d) = state();
    let _run = connect(&st).await;
    let (code, _) = put_bytes(&st, "/v1/assets/a1", "image", vec![1, 2, 3, 4]).await;
    assert_eq!(code, StatusCode::OK);

    let (code, bytes) = get_bytes(&st, "/v1/assets/a1").await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(bytes, vec![1u8, 2, 3, 4]);
}

#[tokio::test]
async fn missing_asset_is_404() {
    let (st, _d) = state();
    let _run = connect(&st).await;
    let (code, bytes) = get_bytes(&st, "/v1/assets/nope").await;
    assert_eq!(code, StatusCode::NOT_FOUND);
    let v: Value = serde_json::from_slice(&bytes).unwrap_or(json!(null));
    assert_eq!(v["data"]["code"], "asset_denied");
}

// ---------------------------------------------------------------------------
// 听觉路由（需要注入假适配器才有正文）
//
// ⚠️ 这四条原来都是「拉 `/v1/hosts/events` 看出来了什么」。那条端点已删，
//    所以判据改成**看 `/v1/scene/events` 的回包**：改造后它带一个
//    `delivery` 字段，逐条列出「哪个事件、唤醒了几个人、听到了/旁听了/送不到」。
//    这正好是原来那个「拉事件列表」想知道的同一件事，而且不依赖任何已删端点。
// ---------------------------------------------------------------------------

/// 没接模型 ⇒ 不投递、不留占位符。
#[tokio::test]
async fn utterance_without_model_is_not_routed_as_placeholder() {
    // 守的是「假模型把『（待转写）』当正文路由出去」。
    //
    // ⚠️ 注意这里的 `state()` 三个开关是关的（默认），所以
    //    `require_adapter` 会明确回「未接通」，`transcribe_one` 回 None。
    let (st, _d) = state(); // 无适配器
    let run = connect(&st).await;
    common::bind_host(&st, "near", "s1");
    put_bytes(&st, "/v1/assets/rec-1", "audio", vec![0u8; 32]).await;

    let (code, body) = post_json(
        &st,
        "/v1/scene/events",
        utterance_event(
            &run,
            "utt-1",
            1,
            "rec-1",
            json!([{ "characterId": "near", "position": { "x": 2.0, "y": 0.0, "z": 0.0 } }]),
        ),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert!(
        body["delivery"].as_array().unwrap().is_empty(),
        "没接模型就不该投递任何正文：{body}"
    );
    // 反向判据：尤其不许出现占位符被当正文
    let s = body.to_string();
    assert!(!s.contains("待转写"), "不许拿占位符当正文：{s}");
}

/// 5 米内收到**真转写结果**；15 米外一条都没有。
#[tokio::test]
async fn proximity_routing_uses_real_transcript() {
    let adapter = FakeAdapter::ok("near，你好啊");
    let (st, _d) = state_with(Some(adapter.clone()));
    // ⚠️ 这条验的是**按距离路由**（2 米听见、10 米听不清）。
    //    2026-12-14（二审 P0-1）之后 `hearingRouting` 默认 false = 全场可闻，
    //    所以这里必须显式打开，否则验的就不是这条规则了。
    //    开关失效的守门测试在 `tests/hearing_switch.rs`。
    common::set_hearing_routing(&st, true);
    let (plugin, hits) = common::spawn_fake_plugin("test-token").await;
    let run = connect(&st).await;
    for who in ["near", "far"] {
        common::bind(&st, who, "garden", &format!("sess-{who}"), &plugin);
    }
    put_bytes(&st, "/v1/assets/rec-1", "audio", vec![0u8; 32]).await;

    let (code, body) = post_json(
        &st,
        "/v1/scene/events",
        utterance_event(
            &run,
            "utt-1",
            1,
            "rec-1",
            json!([
                { "characterId": "near", "position": { "x": 2.0, "y": 0.0, "z": 0.0 } },
                { "characterId": "far", "position": { "x": 30.0, "y": 0.0, "z": 0.0 } }
            ]),
        ),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");

    let d = &body["delivery"][0];
    assert_eq!(d["heard"], json!(["near"]), "2 米该听到：{body}");
    assert_eq!(d["wokeCount"], 1, "仅唤醒被点名的近处成员（near）：{body}");

    // 真推出去的正文里必须是**真转写**，不是占位符
    {
        let h = hits.lock().unwrap();
        assert_eq!(h.len(), 1, "只推了一条");
        let text = h[0]["text"].as_str().unwrap();
        assert!(text.contains("near，你好啊"), "必须是真转写结果：\n{text}");
    }

    // far 在 15 米外，不该有任何唤醒
    assert!(
        !d["heard"].as_array().unwrap().contains(&json!("far")),
        "15 米外不该听到：{body}"
    );
}

/// 同一段录音只转写一次（去重必须仍在事务里生效）。
#[tokio::test]
async fn same_utterance_is_transcribed_once() {
    let adapter = FakeAdapter::ok("说一句");
    let (st, _d) = state_with(Some(adapter.clone()));
    let run = connect(&st).await;
    common::bind_host(&st, "near", "s1");
    put_bytes(&st, "/v1/assets/rec-dup", "audio", vec![0u8; 32]).await;

    let ev = utterance_event(
        &run,
        "utt-dup",
        1,
        "rec-dup",
        json!([{ "characterId": "near", "position": { "x": 2.0, "y": 0.0, "z": 0.0 } }]),
    );
    post_json(&st, "/v1/scene/events", ev.clone()).await;
    post_json(&st, "/v1/scene/events", ev).await;

    assert_eq!(
        adapter
            .transcribe_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        1,
        "同一段录音只该转写一次"
    );
}

/// 10 米的角色：第 5 次玩家发言才提醒，且只提醒一次。
#[tokio::test]
async fn mid_distance_nudge_fires_once_at_fifth_utterance() {
    let adapter = FakeAdapter::ok("说点什么");
    let (st, _d) = state_with(Some(adapter));
    // 中距离旁听提醒只在按距离路由时产生（全场可闻时所有人都听得到原话，
    // 再给"听不清"的提醒是自相矛盾）。所以这里必须打开 hearingRouting。
    common::set_hearing_routing(&st, true);
    let (plugin, hits) = common::spawn_fake_plugin("test-token").await;
    let run = connect(&st).await;
    common::bind(&st, "mid", "garden", "s-mid", &plugin);

    let mid = json!([{ "characterId": "mid", "position": { "x": 10.0, "y": 0.0, "z": 0.0 } }]);
    let mut nudged_total = 0usize;
    for i in 0..5 {
        let asset = format!("rec-{i}");
        put_bytes(&st, &format!("/v1/assets/{asset}"), "audio", vec![0u8; 32]).await;
        let (_, body) = post_json(
            &st,
            "/v1/scene/events",
            utterance_event(&run, &format!("utt-{i}"), i + 1, &asset, mid.clone()),
        )
        .await;
        nudged_total += body["delivery"][0]["nudged"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0);
    }
    // 2026-12-17 联调优化：5–15 米旁听提醒默认静默（`silentMidNudge=true`）——
    // 只计数/记历史，不推会话；nudged 恒 0，hits 为空，但计数仍累计到 5 触发过提醒逻辑。
    assert_eq!(nudged_total, 0, "默认静默：旁听提醒不进会话");
    let h = hits.lock().unwrap();
    assert!(h.is_empty(), "默认静默时一条提醒唤醒都不该有，实际 {} 条", h.len());
    drop(h);

    // 打开旧行为开关（可回退验证）：第 5 次才提醒，且只提醒一次，不给原话。
    let (st2, _d2) = state_with(Some(FakeAdapter::ok("说点什么")));
    common::set_hearing_routing(&st2, true);
    let (plugin2, hits2) = common::spawn_fake_plugin("test-token").await;
    let _run2 = common::connect(&st2).await;
    let (_, optv) = post_json(&st2, "/v1/debug/link-opt", json!({ "silentMidNudge": false })).await;
    assert_eq!(optv["linkOpt"]["silentMidNudge"], json!(false), "回退开关应已生效：{optv}");
    common::bind(&st2, "mid", "garden", "s-mid", &plugin2);
    common::presence(&st2, "mid", true, 10.0, 0.0, (0.0, 0.0)).await;
    let mut nudged_total2 = 0usize;
    for i in 0..5 {
        let (_, v) = post_json(
            &st2,
            "/v1/debug/player-speech",
            json!({ "text": "说点什么", "position": [0.0, 0.0], "originEventId": format!("orig-{i}") }),
        )
        .await;
        nudged_total2 += v["nudged"].as_array().map(|a| a.len()).unwrap_or(0);
    }
    assert_eq!(nudged_total2, 1, "旧行为：第 5 次才提醒，全程只提醒一次");
    let h2 = hits2.lock().unwrap();
    assert_eq!(h2.len(), 1, "只该推一条提醒");
    let text = h2[0]["text"].as_str().unwrap();
    assert!(text.contains("听不清具体内容"), "该是提醒话术：\n{text}");
    assert!(!text.contains("说点什么"), "5–15 米不给原话：\n{text}");
}

/// 转写失败 ⇒ 一条都不投递。
#[tokio::test]
async fn failed_transcription_routes_nothing() {
    let adapter = FakeAdapter::failing();
    let (st, _d) = state_with(Some(adapter));
    let run = connect(&st).await;
    common::bind_host(&st, "near", "s1");
    put_bytes(&st, "/v1/assets/rec-fail", "audio", vec![0u8; 32]).await;

    let (code, body) = post_json(
        &st,
        "/v1/scene/events",
        utterance_event(
            &run,
            "utt-fail",
            1,
            "rec-fail",
            json!([{ "characterId": "near", "position": { "x": 2.0, "y": 0.0, "z": 0.0 } }]),
        ),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert!(
        body["delivery"].as_array().unwrap().is_empty(),
        "转写失败不投递：{body}"
    );
}

// ---------------------------------------------------------------------------
// 停播、取景、动作队列满、去重清理
// ---------------------------------------------------------------------------

/// 手动停播：队列里那条被置 `Cancelled`，并发出一条 `StopSpeech` 指令。
#[tokio::test]
async fn stop_speech_cancels_queued_reply_and_emits_command() {
    let (st, _d) = state_with(Some(common::FakeAdapter::ok("要说的话")));
    let run = connect(&st).await;
    common::bind_host(&st, "fish", "s1");

    // 先提交一条发言（会走合成，停在 Ready 或 Playing）。
    let (code, body) = post_json(
        &st,
        "/v1/write",
        json!({
            "characterId": "fish",
            "requestId": "talk-1",
            "speech": { "text": "说一句会被打断的话" }
        }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "先得有一条发言：{body}");
    let rid = body["replyId"].as_str().expect("replyId").to_string();

    // 再发停播。指定 replyId。
    let (code, body) = post_json(
        &st,
        "/v1/write",
        json!({
            "characterId": "fish",
            "requestId": "stop-1",
            "stopSpeech": { "replyId": rid }
        }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "停播该受理：{body}");

    // 队列里那条必须已经不在终态之外了。
    {
        let scenes = st.scenes.lock().expect("scenes 锁");
        let rt = scenes.get(&run).expect("实例");
        // 队列内的键带 `::speech` 后缀；WriteResponse 回的是不带后缀的那个。
        let key = format!("{rid}::speech");
        let reply = rt
            .speech
            .get(&key)
            .or_else(|| rt.speech.get(&rid))
            .unwrap_or_else(|| panic!("停播后该还能查到这条（已终结但还在表里）：{key}"));
        assert!(
            reply.state.is_terminal(),
            "被停的发言该已终结，实际 {:?}",
            reply.state
        );
        assert_eq!(
            reply.state,
            console_garden::protocol::ReplyState::Cancelled,
            "手动停播该置 Cancelled"
        );
    }

    // 拉指令，该有一条 StopSpeech。
    let (_, body) = get_uri(
        &st,
        &format!("/v1/scene/commands?scene_run_id={run}&after=0"),
    )
    .await;
    let cmds = body["commands"].as_array().expect("commands 数组");
    let has_stop = cmds.iter().any(|c| c["body"]["kind"] == "stop_speech");
    assert!(has_stop, "该下发一条 stop_speech：{body}");
}

/// 没有在播的发言时停播要报错，不能回空 accepted。
#[tokio::test]
async fn stop_speech_with_nothing_playing_is_conflict() {
    let (st, _d) = state();
    let _run = connect(&st).await;
    common::bind_host(&st, "fish", "s1");

    let (code, body) = post_json(
        &st,
        "/v1/write",
        json!({ "characterId": "fish", "requestId": "stop-none", "stopSpeech": {} }),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT, "没东西可停要明确报冲突：{body}");
}

/// 取景：`read.other_view` 要真的下发一条 `CaptureFrame` 指令。
#[tokio::test]
async fn other_view_emits_capture_frame_command() {
    let (st, _d) = state();
    let run = connect(&st).await;

    let (code, body) = post_json(
        &st,
        "/v1/read",
        json!({ "characterId": "fish", "query": { "kind": "other_view" } }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "取景该受理：{body}");
    assert_eq!(body["payload"]["result"], "frame_pending");
    let cmd_id = body["payload"]["commandId"]
        .as_str()
        .expect("该回传取景指令 ID");
    let req_id = body["payload"]["requestId"]
        .as_str()
        .expect("该回传取景请求 ID");

    let (_, cmds) = get_uri(
        &st,
        &format!("/v1/scene/commands?scene_run_id={run}&after=0"),
    )
    .await;
    let list = cmds["commands"].as_array().expect("commands");
    let found = list.iter().find(|c| c["id"] == cmd_id);
    assert!(
        found.is_some(),
        "取景指令 {cmd_id} 该真的发给 Unity：{cmds}"
    );
    assert_eq!(found.unwrap()["body"]["kind"], "capture_frame");
    assert_eq!(
        found.unwrap()["body"]["requestId"], req_id,
        "下发给 Unity 的 capture_frame 必须带一致的 requestId"
    );
}

#[tokio::test]
async fn view_receipt_finishes_capture_and_returns_image_only_to_requester() {
    let (st, _d) = state();
    let run = connect(&st).await;
    let (_, read) = post_json(
        &st,
        "/v1/read",
        json!({"characterId": "fish", "query": {"kind": "query", "fields": ["view"]}}),
    ).await;
    let pending = &read["payload"]["pending"]["view"];
    let command_id = pending["commandId"].as_str().expect("取景指令 ID");
    let request_id = pending["requestId"].as_str().expect("取景请求 ID");
    let receipt = json!({
        "sceneRunId": run,
        "sceneSeq": 0,
        "events": [{"id": "frame-event", "time": "2026-12-29T00:00:00Z", "body": {
            "kind": "frame_captured", "commandId": command_id, "requestId": request_id,
            "assetId": "test-frame", "mimeType": "image/jpeg"
        }}]
    });
    let lookup = |who: &str| json!({
        "characterId": who,
        "query": {"kind": "query", "fields": ["view"], "viewRequestId": request_id}
    });

    let (status, _) = post_json(&st, "/v1/scene/events", receipt.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, waiting) = post_json(&st, "/v1/read", lookup("fish")).await;
    assert_eq!(waiting["payload"]["pending"]["view"]["status"], "pending");

    let bytes = vec![0xff, 0xd8, 0xff, 0xd9];
    let (status, _) = put_bytes(&st, "/v1/assets/test-frame", "image", bytes.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let mut mismatched = receipt.clone();
    mismatched["events"][0]["body"]["requestId"] = json!("wrong-request");
    let (status, _) = post_json(&st, "/v1/scene/events", mismatched).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, accepted) = post_json(&st, "/v1/scene/events", receipt.clone()).await;
    assert_eq!(status, StatusCode::OK, "{accepted}");
    assert_eq!(accepted["accepted"], json!(["frame-event"]));
    let (_, duplicate) = post_json(&st, "/v1/scene/events", receipt).await;
    assert_eq!(duplicate["duplicates"], json!(["frame-event"]));
    assert!(st.store.lock().unwrap().pending_commands(&run).unwrap()
        .iter().all(|(id, _, _)| id != command_id));

    let (_, photo) = post_json(&st, "/v1/read", lookup("fish")).await;
    assert_eq!(photo["payload"]["images"]["view"], json!({
        "mimeType": "image/jpeg", "data": "/9j/2Q=="
    }));
    let (_, denied) = post_json(&st, "/v1/read", lookup("cat")).await;
    assert_eq!(denied["payload"]["pending"]["view"]["status"], "not_found");
    assert!(denied["payload"]["images"].is_null());
}

/// 动作队列满了要回 busy，并且座位要退回去。
#[tokio::test]
async fn full_motion_queue_returns_busy_and_releases_seat() {
    let (st, _d) = state_with(Some(common::FakeAdapter::slow("占位", 5_000)));
    let run = connect(&st).await;
    common::bind_host(&st, "fish", "s1");

    // 塞满在途作业，顶到默认上限（`Limits::motion_queue` 默认 64）。
    //
    // 用一个块把锁圈起来：`MutexGuard` 不是 Send，只要它在 await 之前
    // 没被编译器确认释放，这个 async 函数就不满足 tokio::test 的约束。
    {
        let mut scenes = st.scenes.lock().expect("scenes 锁");
        let rt = scenes.get_mut(&run).expect("实例");
        for i in 0..64 {
            rt.motion.submit(
                &format!("filler-{i}"),
                "fish",
                "wave",
                console_garden::protocol::Posture::Standing,
            );
        }
        assert_eq!(rt.motion.inflight(), 64, "该正好塞满");
    }

    let (code, body) = post_json(
        &st,
        "/v1/write",
        json!({
            "characterId": "fish",
            "requestId": "motion-overflow",
            "interaction": { "op": "sit", "seatId": "bench-1" },
            "motion": { "prompt": "wave right hand" }
        }),
    )
    .await;
    assert_eq!(
        code,
        StatusCode::SERVICE_UNAVAILABLE,
        "动作队列满了该回忙碌：{body}"
    );
    assert_eq!(body["data"]["code"], "busy");

    // 座位必须退回去，不能被这个失败请求占着。
    let scenes = st.scenes.lock().expect("scenes 锁");
    let rt = scenes.get(&run).expect("实例");
    assert!(
        rt.scene
            .snapshot
            .characters
            .iter()
            .all(|c| c.seat_id.as_deref() != Some("bench-1")),
        "失败请求不该留下座位占用"
    );
}
