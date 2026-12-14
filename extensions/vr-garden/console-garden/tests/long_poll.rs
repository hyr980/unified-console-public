//! 长轮询的行为验证：挂起、唤醒、超时、不漏通知。
//!
//! 这一层必须单独测：别的测试为了跑得快都把 `long_poll_ms` 关成 0，
//! 关掉之后长轮询退化成「立刻返回」，**一条挂起路径都没走到**。
//! 那样的话「配了 longPollMs 但没生效」这个 bug 就会一直藏着。
//!
//! 这里全部显式给一个短超时（几百毫秒），既不拖慢测试，又真的挂起。

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use console_garden::http::{router, AppState};
use console_garden::Limits;
use serde_json::{json, Value};
use tower::util::ServiceExt;

mod common;

fn state_with_long_poll(ms: u64) -> (Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().expect("临时目录");
    // ⚠️ 改造点：字面量改成 `common::state_with_roles`。
    let st = common::state_with_roles(
        dir.path(),
        Limits {
            long_poll_ms: ms,
            ..common::test_limits()
        },
        None,
        Vec::new(),
    );
    (st, dir)
}

async fn call(st: &Arc<AppState>, mut req: Request<Body>) -> (StatusCode, Value) {
    // 手动补 ConnectInfo：`/v1/scene/connect` 要用它判来源，而 oneshot 的内存路由
    // 没有 TCP 连接 ⇒ 提取器失败 ⇒ 500（2026-12-14 实撞）。
    req.extensions_mut().insert(axum::extract::ConnectInfo(
        std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
    ));
    let res = router(st.clone()).oneshot(req).await.expect("路由");
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 8 * 1024 * 1024)
        .await
        .expect("读响应体");
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

fn post(uri: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("构造请求")
}

fn get(uri: &str) -> Request<Body> {
    Request::builder()
        .method("GET")
        .uri(uri)
        .body(Body::empty())
        .expect("构造请求")
}

async fn connect(st: &Arc<AppState>) -> String {
    let (status, body) = call(
        st,
        post(
            "/v1/scene/connect",
            json!({"player": {"position": {"x": 0, "y": 0, "z": 0}, "yaw": 0}}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    body["sceneRunId"].as_str().expect("场景 ID").to_string()
}

/// 没指令时应该**挂住**到配置的上限，而不是立刻返回。
#[tokio::test]
async fn empty_command_queue_blocks_until_timeout() {
    let (st, _d) = state_with_long_poll(200);
    let run_id = connect(&st).await;

    let started = std::time::Instant::now();
    let (status, body) = call(
        &st,
        get(&format!("/v1/scene/commands?scene_run_id={run_id}&after=0")),
    )
    .await;
    let waited = started.elapsed();

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["commands"].as_array().map(|a| a.len()),
        Some(0),
        "没有指令时该返回空数组"
    );
    assert!(
        waited >= std::time::Duration::from_millis(180),
        "配了 200ms 长轮询就该真的挂住，实际只等了 {waited:?}——说明 longPollMs 没生效"
    );
}

/// 有指令时不该挂起，立刻回。
#[tokio::test]
async fn pending_command_returns_immediately() {
    let (st, _d) = state_with_long_poll(5_000);
    let run_id = connect(&st).await;

    // 塞一条指令进去，模拟「已经受理了一个写请求」。
    {
        let mut scenes = st.scenes.lock().expect("scenes 锁");
        let rt = scenes.get_mut(&run_id).expect("实例");
        rt.append_command(console_garden::protocol::SceneCommand {
            id: "cmd-1".into(),
            reply_id: None,
            time: console_garden::protocol::now_rfc3339(),
            body: console_garden::protocol::CommandBody::Stand {
                character_id: "fish".into(),
            },
        });
    }

    let started = std::time::Instant::now();
    let (status, body) = call(
        &st,
        get(&format!("/v1/scene/commands?scene_run_id={run_id}&after=0")),
    )
    .await;
    let waited = started.elapsed();

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["commands"].as_array().map(|a| a.len()),
        Some(1),
        "该拿到那一条指令"
    );
    assert!(
        waited < std::time::Duration::from_millis(1_000),
        "有指令就不该挂起，实际等了 {waited:?}"
    );
}

/// 挂起期间来指令：应该被唤醒，而不是等满超时。
#[tokio::test]
async fn waiting_request_wakes_up_when_command_arrives() {
    let (st, _d) = state_with_long_poll(10_000);
    let run_id = connect(&st).await;

    // 起一个请求，它会在里面挂住。
    let st2 = st.clone();
    let run_id2 = run_id.clone();
    let waiter = tokio::spawn(async move {
        let started = std::time::Instant::now();
        let (status, body) = call(
            &st2,
            get(&format!(
                "/v1/scene/commands?scene_run_id={run_id2}&after=0"
            )),
        )
        .await;
        (status, body, started.elapsed())
    });

    // 等它真的进到挂起状态，再发指令。
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    {
        let mut scenes = st.scenes.lock().expect("scenes 锁");
        let rt = scenes.get_mut(&run_id).expect("实例");
        rt.append_command(console_garden::protocol::SceneCommand {
            id: "cmd-7".into(),
            reply_id: None,
            time: console_garden::protocol::now_rfc3339(),
            body: console_garden::protocol::CommandBody::Stand {
                character_id: "fish".into(),
            },
        });
    }

    let (status, body, waited) = waiter.await.expect("等待方不应 panic");
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["commands"].as_array().map(|a| a.len()),
        Some(1),
        "唤醒后该拿到新指令"
    );
    assert!(
        waited < std::time::Duration::from_millis(2_000),
        "该被唤醒而不是等满 10 秒，实际等了 {waited:?}"
    );
}

/// `longPollMs = 0` 表示不挂起，立刻回。
#[tokio::test]
async fn zero_long_poll_returns_immediately() {
    let (st, _d) = state_with_long_poll(0);
    let run_id = connect(&st).await;

    let started = std::time::Instant::now();
    let (status, _body) = call(
        &st,
        get(&format!("/v1/scene/commands?scene_run_id={run_id}&after=0")),
    )
    .await;
    let waited = started.elapsed();

    assert_eq!(status, StatusCode::OK);
    assert!(
        waited < std::time::Duration::from_millis(500),
        "longPollMs=0 该立刻返回，实际等了 {waited:?}"
    );
}

/// ⚠️ 原用例 `host_event_stream_blocks_then_wakes` 已**删除**。
///
/// 它测的是 `GET /v1/hosts/events` 的挂起与唤醒，那条端点连同
/// `push_host_event` / `HostStream` 一起拆掉了（宿主不再来拉，改主动推）。
///
/// 但「长轮询挂起后能被新指令唤醒」这条**机制本身**仍然存在于
/// `GET /v1/scene/commands`（Unity 来领指令），而且那条正好是**保留**的。
/// 所以这里用同一条判据、换成还活着的端点重写——不是删掉覆盖面，
/// 是把它挪到真的有消费方的地方。
#[tokio::test]
async fn command_stream_blocks_then_wakes() {
    let (st, _d) = state_with_long_poll(10_000);
    let run_id = connect(&st).await;

    let st2 = st.clone();
    let run_id2 = run_id.clone();
    let waiter = tokio::spawn(async move {
        let started = std::time::Instant::now();
        let (status, body) = call(
            &st2,
            get(&format!(
                "/v1/scene/commands?scene_run_id={run_id2}&after=0"
            )),
        )
        .await;
        (status, body, started.elapsed())
    });

    // 让等待方先真的挂上（不然可能抢在挂起之前就补查，测不到唤醒路径）
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    {
        let mut scenes = st.scenes.lock().expect("scenes 锁");
        let rt = scenes.get_mut(&run_id).expect("实例");
        rt.push_command(
            "cmd-1".to_string(),
            console_garden::protocol::CommandBody::LookAt {
                character_id: "fish".into(),
                target: "player".into(),
            },
            None,
        );
    }

    let (status, body, waited) = waiter.await.expect("等待方不应 panic");
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["commands"].as_array().map(|a| a.len()),
        Some(1),
        "唤醒后该拿到那条指令：{body}"
    );
    assert_eq!(body["cursor"], 1, "游标该推进到 1：{body}");
    assert!(
        waited < std::time::Duration::from_millis(2_000),
        "该被唤醒而不是等满 10 秒，实际等了 {waited:?}"
    );
}

/// ⚠️ 原用例 `wait_false_skips_blocking` 已**删除**。
///
/// `wait=false` 是 `/v1/hosts/events` 的参数，那条端点已删。
/// `/v1/scene/commands` 没有这个参数——它用 `longPollMs = 0` 表达
/// 「别挂起」，而那条路径已由 `zero_long_poll_returns_immediately` 覆盖。
/// 留一个没有对应端点的用例只会变成永远编译不过的负担。

/// 长轮询挂起期间，别的请求不能被堵住。
///
/// 这条守的是「持锁 await」那个坑：整个服务只有一把 scenes 锁，
/// 一次挂起要是拿着锁，`/healthz` 之外的所有请求都会排队。
#[tokio::test]
async fn blocking_poll_does_not_stall_other_requests() {
    let (st, _d) = state_with_long_poll(3_000);
    let run_id = connect(&st).await;

    let st2 = st.clone();
    let run_id2 = run_id.clone();
    let waiter = tokio::spawn(async move {
        call(
            &st2,
            get(&format!(
                "/v1/scene/commands?scene_run_id={run_id2}&after=0"
            )),
        )
        .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    // 挂起还在进行中：这时候另起一个请求，应该飞快回来。
    let started = std::time::Instant::now();
    let (status, _) = call(&st, get("/healthz")).await;
    let waited = started.elapsed();
    assert_eq!(status, StatusCode::OK);
    assert!(
        waited < std::time::Duration::from_millis(300),
        "长轮询挂起期间 /healthz 应该立刻返回，实际等了 {waited:?}——多半是持锁 await"
    );

    // 收尾：别让任务悬着。
    waiter.abort();
}
