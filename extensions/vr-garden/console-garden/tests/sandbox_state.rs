//! `GET /v1/sandbox/state` 契约与权限测试 + 2D 沙盘权威下的移动/落座/起身同步验证。

use axum::body::{to_bytes, Body};
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use std::net::SocketAddr;
use tower::ServiceExt;

use console_garden::http::{router, test_state};
use console_garden::Limits;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "garden-sandbox-state-{tag}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).unwrap();
    p
}

async fn call_json(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
    peer: SocketAddr,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    let req = match body {
        Some(v) => {
            builder = builder.header("content-type", "application/json");
            builder.body(Body::from(v.to_string())).unwrap()
        }
        None => builder.body(Body::empty()).unwrap(),
    };
    let mut req = req;
    req.extensions_mut().insert(ConnectInfo(peer));
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

#[tokio::test]
async fn sandbox_state_is_loopback_only_and_returns_geometry_seats_cards() {
    let dir = temp_dir("full");
    let st = test_state(&dir, Limits::default());
    let app = router(st);
    let loopback: SocketAddr = "127.0.0.1:50001".parse().unwrap();
    let lan: SocketAddr = "192.168.1.99:50001".parse().unwrap();

    // 局域网访问必须 403
    let (status, _) = call_json(&app, "GET", "/v1/sandbox/state", None, lan).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "局域网不能读沙盘快照");

    // 无活跃实例时仍返回内置地图几何
    let (status, empty) = call_json(&app, "GET", "/v1/sandbox/state", None, loopback).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(empty["ok"], json!(true));
    assert_eq!(empty["map"]["source"], json!("builtin"));
    assert!(empty["map"]["seats"].as_array().unwrap().len() >= 3);
    assert!(empty["activeSceneRunId"].is_null());

    // 连接沙盘实例并放置角色
    let (status, conn) = call_json(
        &app,
        "POST",
        "/v1/scene/connect",
        Some(json!({
            "player": { "position": { "x": 1.0, "y": 0.0, "z": -2.0 }, "yaw": 90.0 }
        })),
        loopback,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let run_id = conn["sceneRunId"].as_str().unwrap().to_string();

    let (status, _) = call_json(
        &app,
        "POST",
        "/v1/debug/presence",
        Some(json!({
            "sceneRunId": run_id,
            "characterId": "alpha",
            "present": true,
            "position": [3.0, 4.0]
        })),
        loopback,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 沙盘权威下玩家落座与角色移动立即同步到快照
    let (status, _) = call_json(
        &app,
        "POST",
        "/v1/write",
        Some(json!({
            "characterId": "player",
            "requestId": "sit-1",
            "interaction": { "op": "sit", "seatId": "card-seat-1" }
        })),
        loopback,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = call_json(
        &app,
        "POST",
        "/v1/write",
        Some(json!({
            "characterId": "alpha",
            "requestId": "mv-1",
            "moveTo": { "x": -5.0, "y": 0.0, "z": 2.0 }
        })),
        loopback,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, snap) = call_json(&app, "GET", "/v1/sandbox/state", None, loopback).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(snap["spatialAuthority"], json!("sandbox"));
    assert_eq!(snap["seatOccupants"]["card-seat-1"], json!("player"));
    let chars = snap["snapshot"]["characters"].as_array().unwrap();
    let alpha = chars.iter().find(|c| c["characterId"] == "alpha").unwrap();
    assert_eq!(alpha["transform"]["position"]["x"], json!(-5.0));
    assert_eq!(alpha["transform"]["position"]["z"], json!(2.0));

    // 玩家起身必须释放 seat 表
    let (status, _) = call_json(
        &app,
        "POST",
        "/v1/write",
        Some(json!({
            "characterId": "player",
            "requestId": "stand-1",
            "interaction": { "op": "stand" }
        })),
        loopback,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, after) = call_json(&app, "GET", "/v1/sandbox/state", None, loopback).await;
    assert_eq!(status, StatusCode::OK);
    assert!(after["seatOccupants"].get("card-seat-1").is_none());

    // 调试离场必须释放角色占着的座位
    let (status, _) = call_json(
        &app,
        "POST",
        "/v1/write",
        Some(json!({
            "characterId": "alpha",
            "requestId": "alpha-sit-1",
            "interaction": { "op": "sit", "seatId": "card-seat-2" }
        })),
        loopback,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = call_json(
        &app,
        "POST",
        "/v1/debug/presence",
        Some(json!({
            "sceneRunId": run_id,
            "characterId": "alpha",
            "present": false
        })),
        loopback,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, after_leave) = call_json(&app, "GET", "/v1/sandbox/state", None, loopback).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        after_leave["seatOccupants"].get("card-seat-2").is_none(),
        "角色离场后座位必须释放"
    );

    // 玩家通过 debug/player-speech 发言后不得把 "player" 污染进 presentAiCount / presence
    let (status, _) = call_json(
        &app,
        "POST",
        "/v1/debug/player-speech",
        Some(json!({
            "sceneRunId": run_id,
            "text": "大家好",
            "position": [2.0, 3.0]
        })),
        loopback,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, st_json) = call_json(&app, "GET", "/v1/status", None, loopback).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        st_json["presentAiCount"],
        json!(0),
        "玩家发言不应被算成在场 AI"
    );

    // 2D 沙盘下 AI 通过 write(speech) 说话应同步进入上帝视角 routed 事件
    let (status, _) = call_json(
        &app,
        "POST",
        "/v1/write",
        Some(json!({
            "characterId": "alpha",
            "requestId": "alpha-say-1",
            "speech": { "text": "我来了" }
        })),
        loopback,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, ev_json) = call_json(&app, "GET", "/v1/debug/events?after=0&limit=50", None, loopback).await;
    assert_eq!(status, StatusCode::OK);
    let evs = ev_json["events"].as_array().unwrap();
    assert!(
        evs.iter()
            .any(|e| e["kind"] == "routed" && e["data"]["speakerId"] == "alpha" && e["data"]["text"] == "我来了"),
        "沙盘 AI 发言应进入上帝视角事件流：{evs:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn sandbox_enter_spawns_character_and_card_fingerprint_rejects_mismatch() {
    let dir = temp_dir("enter-fp");
    let st = test_state(&dir, Limits::default());
    // 写入 purpose="garden" 绑定，使 beta 可以通过 enter=true 进场
    st.control
        .set_binding(
            "beta",
            "garden",
            "sess-beta",
            console_shared::store::FieldPatch::Set(String::new()),
            console_shared::store::FieldPatch::Set(st.workspace_path.clone()),
            None,
        )
        .expect("写绑定")
        .expect("无版本冲突");

    let app = router(st);
    let loopback: SocketAddr = "127.0.0.1:50002".parse().unwrap();

    let (status, _) = call_json(
        &app,
        "POST",
        "/v1/scene/connect",
        Some(json!({ "player": { "position": { "x": 0.0, "y": 0.0, "z": 0.0 }, "yaw": 0.0 } })),
        loopback,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // beta 响应呼叫直接 enter=true，之前不在 snapshot.characters 中
    let (status, _) = call_json(
        &app,
        "POST",
        "/v1/write",
        Some(json!({
            "characterId": "beta",
            "requestId": "beta-enter",
            "interaction": { "op": "enter" }
        })),
        loopback,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, snap) = call_json(&app, "GET", "/v1/sandbox/state", None, loopback).await;
    assert_eq!(status, StatusCode::OK);
    let chars = snap["snapshot"]["characters"].as_array().unwrap();
    let beta = chars.iter().find(|c| c["characterId"] == "beta");
    assert!(beta.is_some(), "enter=true 后 beta 必须落入 snapshot.characters");
    assert_eq!(beta.unwrap()["present"], json!(true));

    // beta 随后可以正常移动
    let (status, _) = call_json(
        &app,
        "POST",
        "/v1/write",
        Some(json!({
            "characterId": "beta",
            "requestId": "beta-move",
            "moveTo": { "x": 4.0, "y": 0.0, "z": -1.0 }
        })),
        loopback,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, snap2) = call_json(&app, "GET", "/v1/sandbox/state", None, loopback).await;
    assert_eq!(status, StatusCode::OK);
    let beta2 = snap2["snapshot"]["characters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["characterId"] == "beta")
        .unwrap();
    assert_eq!(beta2["transform"]["position"]["x"], json!(4.0));

    // 同 requestId 换不同的 cardAction 必须 409 Conflict（指纹需涵盖 card_action）
    let (status, _) = call_json(
        &app,
        "POST",
        "/v1/write",
        Some(json!({
            "characterId": "beta",
            "requestId": "dup-id",
            "interaction": { "op": "sit", "seatId": "card-seat-1" }
        })),
        loopback,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = call_json(
        &app,
        "POST",
        "/v1/write",
        Some(json!({
            "characterId": "beta",
            "requestId": "dup-id",
            "interaction": { "op": "sit", "seatId": "card-seat-1" },
            "cardAction": { "op": "bid" }
        })),
        loopback,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "指纹必须区分 cardAction 差异");

    let _ = std::fs::remove_dir_all(&dir);
}

/// 2026-12-16：2D 沙盘首次进场的默认落点必须与 Unity「南广场黑门前石板区品字形 3 点」1:1 对齐。
/// 前 3 位按到场顺序各取一点（左中 / 中偏下 / 右中），yaw=180（面向花园内部）；
/// 第 4 位起回退半径散开兜底，不叠在三点上。
#[tokio::test]
async fn sandbox_enter_default_spawn_matches_south_plaza_tri_points() {
    let dir = temp_dir("spawn-tri");
    let st = test_state(&dir, Limits::default());
    let ids = ["fish", "cat", "gpt", "beta"];
    for id in ids {
        st.control
            .set_binding(
                id,
                "garden",
                &format!("sess-{id}"),
                console_shared::store::FieldPatch::Set(String::new()),
                console_shared::store::FieldPatch::Set(st.workspace_path.clone()),
                None,
            )
            .expect("写绑定")
            .expect("无版本冲突");
    }
    let app = router(st);
    let loopback: SocketAddr = "127.0.0.1:50001".parse().unwrap();

    let (status, _) = call_json(
        &app,
        "POST",
        "/v1/scene/connect",
        Some(json!({ "player": { "position": { "x": 0.0, "y": 0.0, "z": 0.0 }, "yaw": 0.0 } })),
        loopback,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    for (i, id) in ids.iter().enumerate() {
        let (status, _) = call_json(
            &app,
            "POST",
            "/v1/write",
            Some(json!({
                "characterId": id,
                "requestId": format!("spawn-{i}"),
                "interaction": { "op": "enter" }
            })),
            loopback,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "enter {id} 应成功");
    }

    let (status, snap) = call_json(&app, "GET", "/v1/sandbox/state", None, loopback).await;
    assert_eq!(status, StatusCode::OK);
    let chars = snap["snapshot"]["characters"].as_array().unwrap();
    let find = |id: &str| -> (f64, f64, f64) {
        let c = chars.iter().find(|c| c["characterId"] == id).expect("应在场");
        (
            c["transform"]["position"]["x"].as_f64().unwrap(),
            c["transform"]["position"]["z"].as_f64().unwrap(),
            c["transform"]["yaw"].as_f64().unwrap(),
        )
    };
    // 前 3 位（按到场顺序）恰好是品字形三点，yaw=180
    let expect = [("fish", -3.40, 15.60), ("cat", -2.00, 14.30), ("gpt", -0.60, 15.60)];
    for (id, x, z) in expect {
        let (gx, gz, gyaw) = find(id);
        assert!((gx - x).abs() < 1e-6 && (gz - z).abs() < 1e-6, "{id} 应落品字点 ({x},{z})，实际 ({gx},{gz})");
        assert!((gyaw - 180.0).abs() < 1e-6, "{id} 应面向花园内部 yaw=180，实际 {gyaw}");
    }
    // 三点两两间距 ≥ 1.2m
    for (a, b) in [(expect[0], expect[1]), (expect[1], expect[2]), (expect[0], expect[2])] {
        let d = ((a.1 - b.1).powi(2) + (a.2 - b.2).powi(2)).sqrt();
        assert!(d >= 1.2, "{} 与 {} 间距 {d} 应 ≥ 1.2m", a.0, b.0);
    }
    // 第 4 位回退兜底：不在三点上且与三点都保持距离
    let (bx, bz, _) = find("beta");
    for (id, x, z) in expect {
        let d = ((bx - x).powi(2) + (bz - z).powi(2)).sqrt();
        assert!(d >= 0.9, "beta 兜底落点 ({bx},{bz}) 不应贴着 {id} 的品字点 ({x},{z}) d={d}");
    }

    let _ = std::fs::remove_dir_all(&dir);
}
