//! 并发压测：验证慢推理不会堵死其他请求，且服务自身排队可测。
//!
//! codex 的要求是「加一轮 release 模式并发，记录发言和动作请求交错时
//! 控制台自身排队、回复延迟及 p95，把模拟推理的耗时单列」。
//!
//! 用法：`cargo run --release --bin wavebench`（或 `cargo test --release --test concurrency`）

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::FakeAdapter;
use console_garden::http::{router, AppState};
use serde_json::json;
use tower::util::ServiceExt;

/// 一次请求的耗时样本。
#[derive(Debug, Clone)]
struct Sample {
    ok: bool,
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn report(name: &str, mut samples: Vec<f64>) {
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
    if samples.is_empty() {
        println!("{name}: 无样本");
        return;
    }
    let sum: f64 = samples.iter().sum();
    let mean = sum / samples.len() as f64;
    println!(
        "{name}: n={} min={:.2}ms p50={:.2}ms p95={:.2}ms max={:.2}ms mean={:.2}ms",
        samples.len(),
        samples[0],
        pct(&samples, 0.50),
        pct(&samples, 0.95),
        samples[samples.len() - 1],
        mean
    );
}

async fn call(st: &Arc<AppState>, mut req: Request<Body>) -> (StatusCode, Vec<u8>) {
    // ⚠️ 必须手动塞 `ConnectInfo`：`/v1/scene/connect` 与 `POST /v1/config/switches`
    //    用 `ConnectInfo<SocketAddr>` 判来源。真跑服务时 axum 从 TCP 连接里填它，
    //    走 `oneshot` 的内存路由没有连接，提取器失败 ⇒ 500 ⇒ 响应体不是 JSON，
    //    于是测试挂在 `serde_json::from_slice` 上（报 "expected value"），
    //    看起来像业务坏了。
    //    2026-12-14 实撞：`tests/board.rs` 十条、本文件三条全挂。
    req.extensions_mut().insert(axum::extract::ConnectInfo(
        std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
    ));
    let res = router(st.clone()).oneshot(req).await.expect("路由");
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 8 * 1024 * 1024)
        .await
        .expect("body");
    (status, bytes.to_vec())
}

async fn post(st: &Arc<AppState>, path: &str, body: serde_json::Value) -> (StatusCode, Vec<u8>) {
    let req = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    call(st, req).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_transcription_does_not_block_other_requests() {
    // 假模型每次转写睡 200ms。这是「模拟推理耗时」，和下面的服务开销分开看。
    let inference_ms = 200u64;
    let adapter = FakeAdapter::slow("测试用正文", inference_ms);

    let dir = tempfile::TempDir::new().expect("临时目录");
    // ⚠️ 改造点：字面量改成 `common::state_with_roles`（新 AppState 多了 6 个字段）。
    let st = common::state_with_roles(
        dir.path(),
        common::test_limits(),
        Some(adapter.clone()),
        vec![console_garden::models::ModelRole::SpeechOutput],
    );

    // 建场景 + 绑宿主
    let (_, body) = post(
        &st,
        "/v1/scene/connect",
        json!({ "player": { "position": { "x": 0.0, "y": 0.0, "z": 0.0 }, "yaw": 0.0 } }),
    )
    .await;
    let run: String = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["sceneRunId"]
        .as_str()
        .unwrap()
        .to_string();
    common::bind_host(&st, "near", "s1");

    // 准备一段录音资源
    let req = Request::builder()
        .method("PUT")
        .uri("/v1/assets/rec-bench")
        .header("x-asset-kind", "audio")
        .body(Body::from(vec![0u8; 1024]))
        .unwrap();
    call(&st, req).await;

    // 起一个慢转写请求（不等待）
    let slow_handle = {
        let st2 = st.clone();
        let run2 = run.clone();
        tokio::spawn(async move {
            let ev = json!({
                "sceneRunId": run2,
                "sceneSeq": 1,
                "events": [{
                    "id": "bench-utt",
                    "time": "2026-11-26T10:00:00+08:00",
                    "body": {
                        "kind": "utterance",
                        "speakerId": "player",
                        "audioAssetId": "rec-bench",
                        "startMs": 0,
                        "endMs": 900,
                        "origin": { "x": 0.0, "y": 0.0, "z": 0.0 },
                        "listeners": [
                            { "characterId": "near", "position": { "x": 2.0, "y": 0.0, "z": 0.0 } }
                        ]
                    }
                }]
            });
            let t = Instant::now();
            let (code, _) = post(&st2, "/v1/scene/events", ev).await;
            (code, t.elapsed())
        })
    };

    // 慢转写还在跑的时候，打轻量请求，看能不能立刻回
    tokio::time::sleep(Duration::from_millis(50)).await;

    let mut health_samples = Vec::new();
    for _ in 0..20 {
        let t = Instant::now();
        let req = Request::builder()
            .method("GET")
            .uri("/healthz")
            .body(Body::empty())
            .unwrap();
        let (code, _) = call(&st, req).await;
        assert_eq!(code, StatusCode::OK);
        health_samples.push(t.elapsed().as_secs_f64() * 1000.0);
    }

    let mut read_samples = Vec::new();
    for _ in 0..10 {
        let t = Instant::now();
        let (code, _) = post(
            &st,
            "/v1/read",
            json!({ "characterId": "near", "query": { "kind": "history" } }),
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        read_samples.push(t.elapsed().as_secs_f64() * 1000.0);
    }

    let (slow_code, slow_elapsed) = slow_handle.await.expect("慢请求");
    assert_eq!(slow_code, StatusCode::OK);

    println!("\n=== 慢转写阻塞性验证（模拟推理 {inference_ms}ms）===");
    println!(
        "慢转写总耗时 {:.2}ms（含推理 {inference_ms}ms，服务开销约 {:.2}ms）",
        slow_elapsed.as_secs_f64() * 1000.0,
        slow_elapsed.as_secs_f64() * 1000.0 - inference_ms as f64
    );
    report("并发期间的 /healthz", health_samples.clone());
    report("并发期间的 /read", read_samples.clone());

    // 判据：慢推理进行中，轻量请求必须远快于推理耗时。
    // 如果持锁 await 了，这些会串行排到 200ms 之后。
    let max_health = health_samples.iter().cloned().fold(0.0_f64, f64::max);
    assert!(
        max_health < inference_ms as f64 / 2.0,
        "轻量请求被慢推理堵住了（最慢 {max_health:.2}ms，推理 {inference_ms}ms）——说明持锁 await 了"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interleaved_write_and_utterance_latency() {
    // 发言与动作请求交错，记录控制台自身排队与延迟。
    let dir = tempfile::TempDir::new().expect("临时目录");
    let st = common::state_with_roles(dir.path(), common::test_limits(), None, Vec::new());

    let (_, body) = post(
        &st,
        "/v1/scene/connect",
        json!({ "player": { "position": { "x": 0.0, "y": 0.0, "z": 0.0 }, "yaw": 0.0 } }),
    )
    .await;
    let _run: String = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["sceneRunId"]
        .as_str()
        .unwrap()
        .to_string();

    common::bind_host(&st, "fish", "s1");

    let mut write_samples = Vec::new();
    let mut scene_samples = Vec::new();
    let mut samples: Vec<Sample> = Vec::new();

    for i in 0..50 {
        // 写请求（发言）
        let t = Instant::now();
        let (code, _) = post(
            &st,
            "/v1/write",
            json!({
                "characterId": "fish",
                "requestId": format!("sp-{i}"),
                "speech": { "text": format!("第 {i} 句话") }
            }),
        )
        .await;
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        write_samples.push(ms);
        samples.push(Sample {
            ok: code == StatusCode::OK,
        });

        // 现场状态事件
        let t = Instant::now();
        let (code, _) = post(
            &st,
            "/v1/scene/events",
            json!({
                "sceneRunId": _run,
                "sceneSeq": i + 1,
                "events": [{
                    "id": format!("st-{i}"),
                    "time": "2026-11-26T10:00:00+08:00",
                    "body": {
                        "kind": "state",
                        "sceneSeq": i + 1,
                        "player": { "position": { "x": i as f64, "y": 0.0, "z": 0.0 }, "yaw": 0.0 },
                        "characters": []
                    }
                }]
            }),
        )
        .await;
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        scene_samples.push(ms);
        samples.push(Sample {
            ok: code == StatusCode::OK,
        });
    }

    let failed = samples.iter().filter(|s| !s.ok).count();
    assert_eq!(failed, 0, "压测里不该有失败请求");

    println!("\n=== 发言与动作请求交错（无模型，纯控制台开销）===");
    report("/v1/write", write_samples);
    report("/v1/scene/events", scene_samples);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_writes_are_serialized_safely() {
    // 并发提交，验证指令 ID 不重复、回执不串。
    let dir = tempfile::TempDir::new().expect("临时目录");
    let st = common::state_with_roles(dir.path(), common::test_limits(), None, Vec::new());

    let (_, body) = post(
        &st,
        "/v1/scene/connect",
        json!({ "player": { "position": { "x": 0.0, "y": 0.0, "z": 0.0 }, "yaw": 0.0 } }),
    )
    .await;
    let run: String = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["sceneRunId"]
        .as_str()
        .unwrap()
        .to_string();
    // ⚠️ 改造点：原来这里 `POST /v1/hosts/bind` 登记宿主。
    //    那条端点已删（绑定归 UC 控制面），而且这两条用例都只带 `moveTo`，
    //    根本不需要角色在场，所以整段删掉即可。
    let _ = &run;

    let mut handles = Vec::new();
    for i in 0..20 {
        let st2 = st.clone();
        handles.push(tokio::spawn(async move {
            let (code, body) = post(
                &st2,
                "/v1/write",
                json!({
                    "characterId": "fish",
                    "requestId": format!("concurrent-{i}"),
                    "moveTo": { "x": i as f64, "y": 0.0, "z": 0.0 }
                }),
            )
            .await;
            (code, body)
        }));
    }

    let mut ids = Vec::new();
    for h in handles {
        let (code, body) = h.await.expect("任务");
        assert_eq!(code, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        ids.push(v["accepted"][0]["requestId"].as_str().unwrap().to_string());
    }

    // 指令 ID 必须互不相同
    let mut sorted = ids.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), ids.len(), "并发下指令 ID 撞车了：{ids:?}");

    // 所有指令都要在挂起列表里
    let req = Request::builder()
        .method("GET")
        .uri(format!("/v1/scene/commands?scene_run_id={run}"))
        .body(Body::empty())
        .unwrap();
    let (_, body) = call(&st, req).await;
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        v["commands"].as_array().unwrap().len(),
        20,
        "20 条并发写应有 20 条指令"
    );
}
