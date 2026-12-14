//! 写库失败注入：用 SQLite 触发器让指定表的 INSERT 报错，
//! 验证「失败时接口报 500、数据没进库、撤掉故障后重试能成功」。
//!
//! 为什么需要真实注入：只测正常路径永远发现不了「先落盘再报成功」这类问题。
//! codex 用这招复现出了我把回执写入失败降级成日志的 bug。

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use console_garden::http::{router, AppState};
use console_garden::store::Store;
use rusqlite::Connection;
use serde_json::{json, Value};
use tower::util::ServiceExt;

mod common;

fn state_at(dir: &std::path::Path) -> Arc<AppState> {
    build(dir, &[])
}

/// 建服务，并在打开 Store **之前**挂好故障触发器。
///
/// 顺序很重要：SQLite 连接在创建时就固定了 schema 快照。
/// 先在已打开的连接之外 `CREATE TRIGGER`，那个连接看不到它，
/// 注入就静默失效了——不是触发器没建，是连接不认识。
/// 所以必须先建库、挂触发器、再打开 Store。
fn state_with_failures(dir: &std::path::Path, tables: &[&str]) -> Arc<AppState> {
    build(dir, tables)
}

fn build(dir: &std::path::Path, tables: &[&str]) -> Arc<AppState> {
    if !tables.is_empty() {
        // 先建库让表结构就绪（Store::open 会跑迁移）。
        drop(Store::open(dir).expect("建库"));
        for table in tables {
            let conn = Connection::open(dir.join("garden.db")).expect("开库");
            let sql = format!(
                r#"CREATE TRIGGER fail_{table} BEFORE INSERT ON {table}
                   BEGIN SELECT RAISE(ABORT, '注入的写库故障'); END;"#
            );
            conn.execute_batch(&sql).expect("挂触发器");
        }
    }

    // ⚠️ 改造点：改用 `common::state_with_roles`。
    //    原测试注入的是「写库失败」，跟模型开关无关，所以 roles 传空
    //    （三个开关保持默认关，正好也是部署缺省）。
    let _ = Store::open(dir).expect("库");
    common::state_with_roles(dir, common::test_limits(), None, Vec::new())
}

fn drop_trigger(dir: &std::path::Path, table: &str) {
    let conn = Connection::open(dir.join("garden.db")).expect("开库");
    conn.execute_batch(&format!("DROP TRIGGER IF EXISTS fail_{table};"))
        .expect("撤触发器");
}

/// 直接查库，看某张表有多少行。
fn count_rows(dir: &std::path::Path, table: &str) -> i64 {
    let conn = Connection::open(dir.join("garden.db")).expect("开库");
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .expect("数行")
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
        .expect("body");
    let v: Value = if bytes.is_empty() {
        json!(null)
    } else {
        serde_json::from_slice(&bytes).unwrap_or(json!(null))
    };
    (status, v)
}

async fn post(st: &Arc<AppState>, path: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    call(st, req).await
}

async fn connect(st: &Arc<AppState>) -> String {
    let (code, body) = post(
        st,
        "/v1/scene/connect",
        json!({ "player": { "position": { "x": 0.0, "y": 0.0, "z": 0.0 }, "yaw": 0.0 } }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "建实例：{body}");
    body["sceneRunId"].as_str().unwrap().to_string()
}

// ---------------------------------------------------------------------------

#[tokio::test]
async fn write_returns_500_when_receipt_insert_fails_and_writes_nothing() {
    // codex 复现的那个场景：回执写入失败，接口仍回 200。
    let dir = tempfile::TempDir::new().expect("临时目录");
    let st = state_with_failures(dir.path(), &["request_receipt"]);
    let run = connect(&st).await;
    common::bind_host(&st, "fish", "s1");

    let (code, body) = post(
        &st,
        "/v1/write",
        json!({
            "characterId": "fish",
            "requestId": "move-fail",
            "moveTo": { "x": 1.0, "y": 0.0, "z": 0.0 }
        }),
    )
    .await;

    assert_eq!(
        code,
        StatusCode::INTERNAL_SERVER_ERROR,
        "回执写不进去必须报错，不能假装成功：{body}"
    );
    assert_eq!(body["data"]["code"], "internal");
    assert!(
        body["data"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("可重试"),
        "要告诉调用方能不能重试：{body}"
    );

    // 关键：指令不能进库，也不能挂在挂起列表里
    assert_eq!(count_rows(dir.path(), "command"), 0, "失败时不该留下指令");

    let (_, cmds) = call(
        &st,
        Request::builder()
            .method("GET")
            .uri(format!("/v1/scene/commands?scene_run_id={run}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert!(
        cmds["commands"].as_array().unwrap().is_empty(),
        "失败时不该下发指令：{cmds}"
    );

    // 撤掉故障后同一个请求能成功
    drop_trigger(dir.path(), "request_receipt");
    let (code, body) = post(
        &st,
        "/v1/write",
        json!({
            "characterId": "fish",
            "requestId": "move-fail",
            "moveTo": { "x": 1.0, "y": 0.0, "z": 0.0 }
        }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "撤掉故障后重试该成功：{body}");
    assert_eq!(count_rows(dir.path(), "command"), 1, "这次该真写进去");
}

#[tokio::test]
async fn speech_persist_failure_leaves_queue_untouched() {
    // 发言落库失败：队列里不能留一条永远不会被播的空壳。
    let dir = tempfile::TempDir::new().expect("临时目录");
    let st = state_with_failures(dir.path(), &["reply"]);
    let _run = connect(&st).await;
    common::bind_host(&st, "fish", "s1");

    let (code, body) = post(
        &st,
        "/v1/write",
        json!({
            "characterId": "fish",
            "requestId": "speak-fail",
            "speech": { "text": "这句话应该进不去" }
        }),
    )
    .await;
    assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(count_rows(dir.path(), "reply"), 0, "发言不该进库");

    // 撤掉后重试能成
    drop_trigger(dir.path(), "reply");
    let (code, body) = post(
        &st,
        "/v1/write",
        json!({
            "characterId": "fish",
            "requestId": "speak-fail",
            "speech": { "text": "这句话应该进得去" }
        }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(count_rows(dir.path(), "reply"), 1);
}

#[tokio::test]
async fn scene_event_write_failure_can_be_retried() {
    // 事件落库失败：不能留下去重记录，否则重试会被当重复丢掉。
    //
    // 这里不能用 state_with_failures：`scene_snapshot` 在建实例时也会写，
    // 触发器一挂连 connect 都过不去。改成先建实例，再挂触发器重连。
    let dir = tempfile::TempDir::new().expect("临时目录");
    let run = {
        let st = state_at(dir.path());
        connect(&st).await
    };

    let st = state_with_failures(dir.path(), &["scene_snapshot"]);
    let (code, body) = post(&st, "/v1/scene/connect", json!({ "sceneRunId": run })).await;
    assert_eq!(
        code,
        StatusCode::OK,
        "此路径重建实例不写快照，重连应成功：{body}"
    );

    let ev = json!({
        "sceneRunId": run,
        "sceneSeq": 7,
        "events": [{
            "id": "state-1",
            "time": "2026-11-26T10:00:00+08:00",
            "body": {
                "kind": "state",
                "sceneSeq": 7,
                "player": { "position": { "x": 5.0, "y": 0.0, "z": 0.0 }, "yaw": 0.0 },
                "characters": []
            }
        }]
    });

    let (code, body) = post(&st, "/v1/scene/events", ev.clone()).await;
    assert_eq!(
        code,
        StatusCode::INTERNAL_SERVER_ERROR,
        "快照写不进去要报错：{body}"
    );
    assert_eq!(
        count_rows(dir.path(), "seen_event"),
        0,
        "落库失败时去重记录也必须回滚，否则重试会被当重复"
    );

    // 撤掉故障，同一事件重试必须被当成首次处理
    drop_trigger(dir.path(), "scene_snapshot");
    let (code, body) = post(&st, "/v1/scene/events", ev).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(
        body["accepted"][0], "state-1",
        "重试要算首次处理，不能是 duplicate：{body}"
    );
    assert_eq!(count_rows(dir.path(), "seen_event"), 1);
}

#[tokio::test]
async fn history_insert_failure_rolls_back_event() {
    // codex 二轮指出的：历史写入失败会吞事件（Touch 回 200 但历史不增）。
    //
    // 这个用例要「先跑一条正常的，再注入故障」，所以分两次建服务：
    // 第一次不带触发器推正常事件，第二次带触发器重连同一个库。
    let dir = tempfile::TempDir::new().expect("临时目录");

    // 阶段 1：正常通道
    let run = {
        let st = state_at(dir.path());
        let run = connect(&st).await;
        common::bind_host(&st, "fish", "s1");

        let ok_ev = json!({
            "sceneRunId": run,
            "sceneSeq": 1,
            "events": [{
                "id": "touch-ok",
                "time": "2026-11-26T10:00:00+08:00",
                "body": { "kind": "touch", "characterId": "fish" }
            }]
        });
        let (code, _) = post(&st, "/v1/scene/events", ok_ev).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(count_rows(dir.path(), "host_history"), 1, "第一条该写进去");
        run
    };

    // 阶段 2：带故障重连同一个库
    let st = state_with_failures(dir.path(), &["host_history"]);
    let (code, body) = post(&st, "/v1/scene/connect", json!({ "sceneRunId": run })).await;
    assert_eq!(code, StatusCode::OK, "重连：{body}");

    let fail_ev = json!({
        "sceneRunId": run,
        "sceneSeq": 2,
        "events": [{
            "id": "touch-fail",
            "time": "2026-11-26T10:00:01+08:00",
            "body": { "kind": "touch", "characterId": "fish" }
        }]
    });
    let (code, body) = post(&st, "/v1/scene/events", fail_ev.clone()).await;
    assert_eq!(
        code,
        StatusCode::INTERNAL_SERVER_ERROR,
        "历史写不进去要报错，不能回 200：{body}"
    );

    drop(st);

    // 阶段 3：撤掉故障重开，重试同一条必须能写进去
    // （说明去重记录也随事务回滚了，没被误记成「已处理」）
    drop_trigger(dir.path(), "host_history");
    let st = state_with_failures(dir.path(), &[]);
    let (code, body) = post(&st, "/v1/scene/connect", json!({ "sceneRunId": run })).await;
    assert_eq!(code, StatusCode::OK, "重连：{body}");

    let (code, body) = post(&st, "/v1/scene/events", fail_ev).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(body["accepted"][0], "touch-fail", "重试该算首次：{body}");
    assert_eq!(count_rows(dir.path(), "host_history"), 2, "两条历史都该在");
}
