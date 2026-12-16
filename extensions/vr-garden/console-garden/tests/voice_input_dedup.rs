//! 上行录音按 wav 字节内容去重（2026-12-17，迁自旧 vr-backend/hear.js）。
//!
//! 验收点：
//! 1. 同一份 wav 内容在窗口内用**不同 eventId** 重复上报 ⇒ 只转写一次，第二次复用第一次结果并同样投递；
//! 2. 内容不同的录音 ⇒ 各自转写（去重按字节，不按文字）；
//! 3. 同一份 wav 并发到达（第一次还在转写中）⇒ 后到的等共用结果，只转写一次；
//! 4. 转写失败不缓存 ⇒ 同一份 wav 可以重试成功；
//! 5. 事件本身的 (scene, eventId) 去重仍然生效（原有行为不受影响）。

mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use console_garden::http::{router, AppState};
use serde_json::{json, Value};
use tower::util::ServiceExt;

fn state_with(adapter: Option<console_garden::http::SharedAdapter>) -> (Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().expect("临时目录");
    let roles = if adapter.is_some() {
        console_garden::models::ModelRole::all().to_vec()
    } else {
        Vec::new()
    };
    let st = common::state_with_roles(dir.path(), common::test_limits(), adapter, roles);
    (st, dir)
}

async fn call(st: &Arc<AppState>, mut req: Request<Body>) -> (StatusCode, Value) {
    req.extensions_mut().insert(ConnectInfo(std::net::SocketAddr::from(([127, 0, 0, 1], 0))));
    let res = router(st.clone()).oneshot(req).await.expect("路由");
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 8 * 1024 * 1024).await.expect("读 body");
    let v: Value = if bytes.is_empty() { json!(null) } else { serde_json::from_slice(&bytes).unwrap_or(json!(null)) };
    (status, v)
}

async fn put_bytes(st: &Arc<AppState>, path: &str, body: Vec<u8>) -> StatusCode {
    let req = Request::builder()
        .method("PUT")
        .uri(path)
        .header("x-asset-kind", "audio")
        .body(Body::from(body))
        .unwrap();
    call(st, req).await.0
}

async fn connect(st: &Arc<AppState>) -> String {
    let req = Request::builder()
        .method("POST")
        .uri("/v1/scene/connect")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "player": { "position": { "x": 0.0, "y": 0.0, "z": 0.0 }, "yaw": 0.0 } }).to_string(),
        ))
        .unwrap();
    let (code, body) = call(st, req).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    body["sceneRunId"].as_str().unwrap().to_string()
}

fn utterance(run: &str, id: &str, asset: &str) -> Request<Body> {
    let body = json!({
        "sceneRunId": run,
        "sceneSeq": 1,
        "events": [{
            "id": id,
            "time": "2026-12-17T02:00:00+08:00",
            "body": {
                "kind": "utterance",
                "speakerId": "player",
                "audioAssetId": asset,
                "startMs": 0,
                "endMs": 900,
                "origin": { "x": 0.0, "y": 0.0, "z": 0.0 },
                "listeners": [{
                    "characterId": "near",
                    "position": { "x": 2.0, "y": 0.0, "z": 0.0 }
                }]
            }
        }]
    });
    Request::builder()
        .method("POST")
        .uri("/v1/scene/events")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

async fn post_utterance(st: &Arc<AppState>, req: Request<Body>) -> (StatusCode, Value) {
    call(st, req).await
}

/// 1) 同一份 wav 内容、不同 eventId、不同 assetId 重复上报：只转写一次，第二次同样投递同一结果。
#[tokio::test]
async fn same_wav_bytes_different_events_transcribe_once_and_both_deliver() {
    let adapter = common::FakeAdapter::ok("你好呀");
    let (st, _d) = state_with(Some(adapter.clone()));
    let run = connect(&st).await;
    common::bind_host(&st, "near", "s1");

    let wav = b"RIFF-identical-wav-bytes".to_vec();
    assert_eq!(put_bytes(&st, "/v1/assets/rec-a", wav.clone()).await, StatusCode::OK);
    assert_eq!(put_bytes(&st, "/v1/assets/rec-b", wav).await, StatusCode::OK);

    let (c1, b1) = post_utterance(&st, utterance(&run, "utt-1", "rec-a")).await;
    assert_eq!(c1, StatusCode::OK, "{b1}");
    assert_eq!(b1["delivery"].as_array().unwrap().len(), 1, "第一次应投递：{b1}");
    assert_eq!(b1["delivery"][0]["heard"], json!(["near"]));

    // 第二次是新事件、新资产，但字节完全相同 ⇒ 去重命中：不再转写，但结果照样投递
    let (c2, b2) = post_utterance(&st, utterance(&run, "utt-2", "rec-b")).await;
    assert_eq!(c2, StatusCode::OK, "{b2}");
    assert_eq!(b2["delivery"].as_array().unwrap().len(), 1, "去重命中也要照常投递结果：{b2}");
    assert_eq!(b2["delivery"][0]["heard"], json!(["near"]));

    assert_eq!(
        adapter.transcribe_calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "同一份 wav 内容只该真正转写一次"
    );
}

/// 2) 内容不同（哪怕只差一个字节）⇒ 各自转写。
#[tokio::test]
async fn different_wav_bytes_are_transcribed_separately() {
    let adapter = common::FakeAdapter::ok("各说各的");
    let (st, _d) = state_with(Some(adapter.clone()));
    let run = connect(&st).await;
    common::bind_host(&st, "near", "s1");

    put_bytes(&st, "/v1/assets/rec-a", b"wav-content-A".to_vec()).await;
    put_bytes(&st, "/v1/assets/rec-b", b"wav-content-B".to_vec()).await;
    let (c1, b1) = post_utterance(&st, utterance(&run, "utt-a", "rec-a")).await;
    let (c2, b2) = post_utterance(&st, utterance(&run, "utt-b", "rec-b")).await;
    assert_eq!((c1, c2), (StatusCode::OK, StatusCode::OK), "{b1} {b2}");
    assert_eq!(b1["delivery"].as_array().unwrap().len(), 1);
    assert_eq!(b2["delivery"].as_array().unwrap().len(), 1);
    assert_eq!(
        adapter.transcribe_calls.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "两份不同内容的 wav 必须各转写一次"
    );
}

/// 3) 同一份 wav 并发到达（第一次转写耗时中）⇒ 后到者等共用结果，只转写一次，两边都投递。
#[tokio::test]
async fn concurrent_same_wav_waits_and_shares_single_transcription() {
    let adapter = common::FakeAdapter::slow("慢慢说", 200);
    let (st, _d) = state_with(Some(adapter.clone()));
    let run = connect(&st).await;
    common::bind_host(&st, "near", "s1");

    let wav = b"RIFF-concurrent-same".to_vec();
    put_bytes(&st, "/v1/assets/rec-a", wav.clone()).await;
    put_bytes(&st, "/v1/assets/rec-b", wav).await;

    let st1 = st.clone();
    let run1 = run.clone();
    let t1 = tokio::spawn(async move { post_utterance(&st1, utterance(&run1, "utt-a", "rec-a")).await });
    tokio::time::sleep(Duration::from_millis(30)).await; // 确保第一条已进入耗时转写
    let st2 = st.clone();
    let run2 = run.clone();
    let t2 = tokio::spawn(async move { post_utterance(&st2, utterance(&run2, "utt-b", "rec-b")).await });

    let (r1, r2) = tokio::time::timeout(Duration::from_secs(5), async { (t1.await.unwrap(), t2.await.unwrap()) })
        .await
        .expect("并发重复不该挂死");
    assert_eq!(r1.0, StatusCode::OK, "{}", r1.1);
    assert_eq!(r2.0, StatusCode::OK, "{}", r2.1);
    assert_eq!(r1.1["delivery"].as_array().unwrap().len(), 1, "{}", r1.1);
    assert_eq!(r2.1["delivery"].as_array().unwrap().len(), 1, "等共用结果的一方也应投递：{}", r2.1);
    assert_eq!(
        adapter.transcribe_calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "并发到达的同一份 wav 只该转写一次"
    );
}

/// 4) 失败不缓存：第一次转写失败不投递；之后同一份 wav 再来（模拟客户端重试）能重新转写并成功。
#[tokio::test]
async fn failed_transcription_is_not_cached_and_can_retry() {
    // FakeAdapter 的 fail 是固定值、没有「先失败后成功」开关；这里用两个阶段验证：
    // ① 失败适配器：同一份 wav 连来两次，每次都真的调用转写（说明失败没被缓存住），且都不投递；
    // ② 换一个成功适配器（新状态）则当然能成功——失败后占位已释放（见单元测试 failure_wakes_waiter...）。
    let adapter = common::FakeAdapter::failing();
    let (st, _d) = state_with(Some(adapter.clone()));
    let run = connect(&st).await;
    common::bind_host(&st, "near", "s1");
    put_bytes(&st, "/v1/assets/rec-x", b"RIFF-will-fail".to_vec()).await;

    let (c1, b1) = post_utterance(&st, utterance(&run, "utt-1", "rec-x")).await;
    let (c2, b2) = post_utterance(&st, utterance(&run, "utt-2", "rec-x")).await;
    assert_eq!((c1, c2), (StatusCode::OK, StatusCode::OK));
    assert!(b1["delivery"].as_array().unwrap().is_empty(), "失败不投递：{b1}");
    assert!(b2["delivery"].as_array().unwrap().is_empty(), "失败不投递：{b2}");
    assert_eq!(
        adapter.transcribe_calls.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "失败不缓存：同一份 wav 第二次必须重新尝试转写"
    );
}

/// 5) 原事件级去重仍然生效：同 (scene, eventId) 重发不会重新投递。
#[tokio::test]
async fn same_event_id_still_deduped_by_event_layer() {
    let adapter = common::FakeAdapter::ok("说一句");
    let (st, _d) = state_with(Some(adapter.clone()));
    let run = connect(&st).await;
    common::bind_host(&st, "near", "s1");
    put_bytes(&st, "/v1/assets/rec-1", b"RIFF-event-dedup".to_vec()).await;

    let (c1, b1) = post_utterance(&st, utterance(&run, "utt-same", "rec-1")).await;
    assert_eq!(c1, StatusCode::OK);
    assert_eq!(b1["delivery"].as_array().unwrap().len(), 1, "{b1}");
    let (c2, b2) = post_utterance(&st, utterance(&run, "utt-same", "rec-1")).await;
    assert_eq!(c2, StatusCode::OK);
    assert_eq!(b2["duplicates"], json!(["utt-same"]), "同 eventId 应被事件层去重：{b2}");
    assert!(b2["delivery"].as_array().unwrap().is_empty(), "重复事件不该再投递：{b2}");
    assert_eq!(adapter.transcribe_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}
