//! 逐角色感知历史（`host_history`）的回归测试。
//!
//! # ⚠️ 这个文件从 `tests/host_replay.rs` 改造而来，改了什么、为什么
//!
//! 原 `host_replay.rs` 整篇测的是**宿主长轮询回放**：
//! `GET /v1/hosts/events?after=N` 怎么把「内存流（未回执副本）」与
//! 「库里的权威历史」合并、游标怎么只跨过连续段、队列溢出怎么回退到历史。
//!
//! 那套机制**已经整个删掉**（蓝图把绑定与投递方向翻过来了：宿主不再来拉，
//! 改成 `purpose="garden"` 主动推）。所以原来那 5 条用例
//! （`restart_replays_old_history_...` / `ack_trims_memory_but_replay_...` /
//! `queue_overflow_falls_back_to_history_...` / `overflow_never_loses_an_event_...` /
//! `cursor_stops_at_first_gap_...`）**没有可测对象了**，删。
//!
//! 但原文件里有两条**不变量与传输方向无关**，在 UC 之后仍然必须成立，
//! 所以在这里用新接口重新钉住：
//!
//! 1. **逐角色隔离**：一个角色读历史不能读到别人的。
//!    （原来由内存流 + 库合并保证，现在由 `/v1/read` 的 `History` 查询保证。）
//! 2. **历史不因回执而消失**：`host_history` 是「它当时感知到了什么」的唯一凭证，
//!    回执只推进游标，不删历史。（原来在 `host_ack` 里保证，
//!    现在那条端点已删，这条不变量只能靠 `store` 层的 `prune` 语义守住——
//!    所以这里直接测 `prune` 不删未回执的历史。）
//!
//! 这是**降级保留**，不是等价迁移：原文件覆盖的「合并去重」「游标断档」这些
//! 具体机制现在都不存在，没法照搬。这一点在回报里写明了。

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use console_garden::http::AppState;
use serde_json::{json, Value};
use tower::util::ServiceExt;

mod common;

fn state_at(path: &std::path::Path) -> Arc<AppState> {
    // `long_poll_ms` 关成 0：这些用例打的是「拉一次就该有结果」。
    common::state_with_roles(
        path,
        console_garden::Limits {
            long_poll_ms: 0,
            ..common::test_limits()
        },
        None,
        Vec::new(),
    )
}

async fn call(st: &Arc<AppState>, mut req: Request<Body>) -> (StatusCode, Value) {
    // 手动补 ConnectInfo：`/v1/scene/connect` 要用它判来源；oneshot 的内存路由
    // 没有 TCP 连接 ⇒ 提取器失败 ⇒ 500（2026-12-14 实撞）。
    req.extensions_mut().insert(axum::extract::ConnectInfo(
        std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
    ));
    let res = console_garden::http::router(st.clone())
        .oneshot(req)
        .await
        .expect("路由");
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

async fn connect(st: &Arc<AppState>) -> String {
    let (code, body) = post_json(st, "/v1/scene/connect", json!({})).await;
    assert_eq!(code, StatusCode::OK, "建实例：{body}");
    body["sceneRunId"].as_str().unwrap().to_string()
}

/// 直接写一条该角色的历史（绕过投递：这些用例测的是**读**，不是**投**）。
fn seed_history(st: &Arc<AppState>, run: &str, who: &str, seq: u64, text: &str) {
    let body = json!({ "kind": "near_miss_nudge", "text": text }).to_string();
    let store = st.store.lock().expect("store 锁");
    store
        .push_history(run, who, seq, &format!("evt-{who}-{seq}"), &body)
        .expect("写历史");
}

/// **逐角色隔离**：一个角色读历史不能读到别人的。
///
/// 这是原 `history_is_scoped_to_reader` 的同类判据，
/// 在 `fake_clients.rs` 里也有一份；这里保留一条纯 store + HTTP 的窄版本，
/// 因为它是「VR 里谁听到了什么」这件事的**底线**：串了就是 AI 能听见
/// 不该听见的话。
#[tokio::test]
async fn history_is_scoped_to_the_reader() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path());
    let run = connect(&st).await;

    seed_history(&st, &run, "fish", 1, "只有 fish 听得到");
    seed_history(&st, &run, "cat", 1, "只有 cat 听得到");

    // fish 读自己的
    let (code, v) = post_json(
        &st,
        "/v1/read",
        json!({ "characterId": "fish", "query": { "kind": "history" } }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let entries = v["payload"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "fish 只有 1 条历史：{v}");
    let body = serde_json::to_string(&entries[0]).unwrap();
    assert!(body.contains("只有 fish 听得到"), "实际：{body}");
    assert!(
        !body.contains("只有 cat 听得到"),
        "不许读到别人的历史：{body}"
    );
}

/// **历史不因回执而消失**：`prune` 只删已回执且超出保留量的部分。
///
/// 原文件里这条由 `host_ack` 的行为保证（「只推进游标，绝不删历史」）。
/// 那条端点已删，现在这条不变量落在 `Store::prune` 上——所以直接测它。
#[tokio::test]
async fn prune_never_deletes_unacked_history() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path());
    let run = connect(&st).await;

    // 写 100 条，一条都没回执
    for seq in 1..=100u64 {
        seed_history(&st, &run, "fish", seq, &format!("第{seq}条"));
    }

    {
        let store = st.store.lock().expect("store 锁");
        // 只留 64 条（下限），但不该删任何一条——全都没回执
        let (_, deleted_history) = store.prune(20_000, 64).expect("清理");
        assert_eq!(deleted_history, 0, "未回执的历史一条都不许删");
        let rows = store.history(&run, "fish", None, 200).expect("读历史");
        assert_eq!(rows.len(), 100, "100 条该全在");
    }

    // 回执到 50 之后，再清理：50 之前且超出保留量的那些才该被删
    {
        let store = st.store.lock().expect("store 锁");
        store
            .set_host_acked_seq(&run, "fish", 50)
            .expect("推进游标");
        let (_, deleted_history) = store.prune(20_000, 64).expect("清理");
        // 100 条里留最近 64 条 ⇒ 删掉 seq 1..=36；其中已回执的是 1..=36（≤50）
        assert_eq!(deleted_history, 36, "该删 36 条");
        let rows = store.history(&run, "fish", None, 200).expect("读历史");
        assert_eq!(rows.len(), 64, "留 64 条");
        assert_eq!(rows[0].0, 37, "从 seq 37 起");
    }
}

/// 读数超过上限时要截断，不能一次把几万条全吐出来。
#[tokio::test]
async fn history_read_honours_the_limit() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path());
    let run = connect(&st).await;
    for seq in 1..=20u64 {
        seed_history(&st, &run, "fish", seq, &format!("第{seq}条"));
    }

    let (code, v) = post_json(
        &st,
        "/v1/read",
        json!({ "characterId": "fish", "query": { "kind": "history", "limit": 5 } }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let entries = v["payload"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 5, "该按 limit 截断：{v}");
    assert_eq!(entries[0]["seq"], 1, "从最早开始（升序）");
}

/// `sinceSeq` 只返回严格大于它的那些。
#[tokio::test]
async fn history_read_filters_by_since_seq() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path());
    let run = connect(&st).await;
    for seq in 1..=10u64 {
        seed_history(&st, &run, "fish", seq, &format!("第{seq}条"));
    }

    let (_, v) = post_json(
        &st,
        "/v1/read",
        json!({ "characterId": "fish", "query": { "kind": "history", "sinceSeq": 7 } }),
    )
    .await;
    let entries = v["payload"]["entries"].as_array().unwrap();
    // store 的 SQL 是 `seq >= since`，所以 7 也在里面
    assert!(
        entries.iter().all(|e| e["seq"].as_u64().unwrap() >= 7),
        "不该有小于 7 的：{v}"
    );
    assert_eq!(entries.len(), 4, "7..=10 共 4 条");
}
