//! 局域网鉴权的端到端回归（阶段 B，2026-12-14）。
//!
//! # 这一组守的是什么
//!
//! 阶段 B 把监听地址从「只绑回环」放开到「`lanEnabled` 时绑 `0.0.0.0`」。
//! 那条红线原来的依据是「这个进程没有鉴权面」，现在有鉴权面了，于是
//! **鉴权本身必须是可验证的**，不能只靠 `auth.rs` 里的单元测试——
//! 单元测试验的是 `LanAuth` 这个对象，验不到「路由有没有真用上它」。
//!
//! ⚠️ 加载信息怎么注入：`router()` 里的 handler 用 `ConnectInfo<SocketAddr>`，
//!    走 `oneshot` 内存路由时必须手动塞进请求扩展（见 `common::call_from`）。
//!    这一点本身就是个坑：不塞的话**每个请求都 500**，而报错长得像业务逻辑坏了。

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::call_from;
use serde_json::json;
use std::net::SocketAddr;
use std::sync::Arc;

use console_garden::http::AppState;

fn loopback() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 54321))
}
fn lan() -> SocketAddr {
    SocketAddr::from(([192, 168, 1, 50], 54321))
}
fn other_lan() -> SocketAddr {
    SocketAddr::from(([192, 168, 1, 51], 54321))
}

fn post(path: &str, body: serde_json::Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn get(path: &str) -> Request<Body> {
    Request::builder()
        .method("GET")
        .uri(path)
        .body(Body::empty())
        .unwrap()
}

/// 带令牌的 GET。
fn get_with_token(path: &str, token: &str) -> Request<Body> {
    Request::builder()
        .method("GET")
        .uri(path)
        .header("x-vr-token", token)
        .body(Body::empty())
        .unwrap()
}

fn state() -> (Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().unwrap();
    let st = common::state_at(dir.path(), common::test_limits());
    (st, dir)
}

/// **本机回环全放行**，且 connect 不给令牌。
///
/// 这条是「本机不该被自己挡住」的守门测试：加了鉴权之后最常见的低级错误
/// 就是连本机也要求令牌，于是桌面端一升级就整个用不了。
#[tokio::test]
async fn loopback_is_fully_allowed_and_gets_no_token() {
    let (st, _d) = state();
    let (code, v) = call_from(&st, post("/v1/scene/connect", json!({})), loopback()).await;
    assert_eq!(code, StatusCode::OK, "本机必须能直接连：{v}");
    assert!(
        v.get("vrToken").is_none(),
        "本机不该拿到令牌（回环本来就全放行，给了只会让 Unity 端多一套分支）：{v}"
    );
    let run = v["sceneRunId"].as_str().unwrap().to_string();

    // 本机可以直接读
    let (code, v) = call_from(
        &st,
        post("/v1/read", json!({"characterId":"fish","query":{"kind":"nearby","radiusM":5.0}})),
        loopback(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "本机读要放行：{v}");

    // 本机可以直接访问调试面
    let (code, _) = call_from(&st, get("/v1/debug/events"), loopback()).await;
    assert_eq!(code, StatusCode::OK, "本机要能进 /v1/debug/*");

    let _ = run;
}

/// 拒绝的两种码都算数。
///
/// ⚠️ 401 与 403 的区别是刻意的，不是随便挑的：
///   · 401 = 「你还没证明自己是谁」⇒ 去 `/v1/scene/connect` 握手；
///   · 403 = 「你证明了，但不够格 / 令牌不对」⇒ 换令牌或换台机器也没用。
/// 合成一种码会让 Unity 端没法决定"该不该重试握手"，所以测试也要求区分场景。
fn assert_denied(code: StatusCode, want: StatusCode, what: &str, body: &serde_json::Value) {
    assert_eq!(code, want, "{what}：{body}");
}

/// 没令牌 ⇒ 401（要指路），令牌错 ⇒ 403。
#[tokio::test]
async fn missing_token_is_401_and_wrong_token_is_403() {
    let (st, _d) = state();
    let (_, v) = call_from(&st, post("/v1/scene/connect", json!({})), lan()).await;
    let tok = v["vrToken"].as_str().unwrap().to_string();

    // 没给令牌
    let (code, body) = call_from(
        &st,
        post(
            "/v1/read",
            json!({"characterId":"fish","query":{"kind":"nearby","radiusM":5.0}}),
        ),
        lan(),
    )
    .await;
    assert_eq!(code, StatusCode::UNAUTHORIZED, "没给令牌该是 401：{body}");
    let msg = body.to_string();
    assert!(
        msg.contains("/v1/scene/connect"),
        "401 要告诉它去握手：{msg}"
    );

    // 给错令牌
    let (code, body) = call_from(
        &st,
        with_token(
            post(
                "/v1/read",
                json!({"characterId":"fish","query":{"kind":"nearby","radiusM":5.0}}),
            ),
            "vr-bogus-0",
        ),
        lan(),
    )
    .await;
    assert_eq!(code, StatusCode::FORBIDDEN, "令牌错该是 403：{body}");

    // 令牌对
    let (code, _) = call_from(
        &st,
        with_token(
            post(
                "/v1/read",
                json!({"characterId":"fish","query":{"kind":"nearby","radiusM":5.0}}),
            ),
            &tok,
        ),
        lan(),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
}

/// **没握手过的局域网 IP 一律 403**（除了 healthz 与 connect）。
#[tokio::test]
async fn unhandshaken_lan_ip_is_forbidden_everywhere_but_the_public_two() {
    let (st, _d) = state();

    // healthz 公开
    let (code, _) = call_from(&st, get("/healthz"), lan()).await;
    assert_eq!(code, StatusCode::OK, "healthz 必须无鉴权");

    // connect 是握手口，公开
    let (code, _) = call_from(&st, post("/v1/scene/connect", json!({})), lan()).await;
    assert_eq!(code, StatusCode::OK);

    // 其余一律拒绝（401 没给令牌 / 403 不够格，都算拒绝）
    for req in [
        post("/v1/read", json!({"characterId":"fish","query":{"kind":"board"}})),
        post("/v1/write", json!({"characterId":"fish","requestId":"r1"})),
        get("/v1/status"),
        get("/v1/scene/commands"),
    ] {
        let uri = req.uri().path().to_string();
        let (code, body) = call_from(&st, req, lan()).await;
        assert!(
            code == StatusCode::FORBIDDEN || code == StatusCode::UNAUTHORIZED,
            "{uri} 对未握手的局域网必须拒绝（401/403），实际 {code}：{body}"
        );
    }
}

/// **令牌绑 IP**：A 机器的令牌从 B 机器发 ⇒ 403。
#[tokio::test]
async fn token_from_one_lan_ip_does_not_work_from_another() {
    let (st, _d) = state();
    let (_, v) = call_from(&st, post("/v1/scene/connect", json!({})), lan()).await;
    let tok = v["vrToken"].as_str().unwrap().to_string();

    let (code, v) = call_from(
        &st,
        with_token(
            post(
                "/v1/read",
                json!({"characterId":"fish","query":{"kind":"nearby","radiusM":5.0}}),
            ),
            &tok,
        ),
        other_lan(),
    )
    .await;
    assert_eq!(
        code,
        StatusCode::FORBIDDEN,
        "换个 IP 用同一个令牌必须被拒（令牌绑 IP）：{v}"
    );
}

/// **局域网不能访问 `/v1/debug/*`**，哪怕令牌正确。
///
/// 这一整套能伪造玩家在场、凭空让角色开口。放给局域网等于给了个上帝按钮。
#[tokio::test]
async fn debug_endpoints_stay_loopback_only_even_with_a_valid_token() {
    let (st, _d) = state();
    let (_, v) = call_from(&st, post("/v1/scene/connect", json!({})), lan()).await;
    let tok = v["vrToken"].as_str().unwrap().to_string();

    for path in [
        "/v1/debug/presence",
        "/v1/debug/player-speech",
        "/v1/debug/events",
    ] {
        let req = Request::builder()
            .method("POST")
            .uri(path)
            .header("content-type", "application/json")
            .header("x-vr-token", &tok)
            .body(Body::from(json!({}).to_string()))
            .unwrap();
        let (code, _) = call_from(&st, req, lan()).await;
        assert_eq!(
            code,
            StatusCode::FORBIDDEN,
            "{path} 即便令牌正确也必须仅限本机"
        );
    }
}

/// **局域网不能改 `lanEnabled`**，那是权限自我扩张。
#[tokio::test]
async fn lan_client_cannot_toggle_lan_enabled() {
    let (st, _d) = state();
    let (_, v) = call_from(&st, post("/v1/scene/connect", json!({})), lan()).await;
    let tok = v["vrToken"].as_str().unwrap().to_string();

    // 改别的开关：允许
    let (code, _) = call_from(
        &st,
        with_token(
            post("/v1/config/switches", json!({"motion": true})),
            &tok,
        ),
        lan(),
    )
    .await;
    assert_eq!(
        code,
        StatusCode::OK,
        "局域网改普通开关应该被允许（需求明确要求）"
    );

    // 改 lanEnabled：拒绝
    let (code, v) = call_from(
        &st,
        with_token(
            post("/v1/config/switches", json!({"lanEnabled": true})),
            &tok,
        ),
        lan(),
    )
    .await;
    assert_eq!(
        code,
        StatusCode::FORBIDDEN,
        "局域网不许改 lanEnabled（等于让它把花园再开放给更多机器）：{v}"
    );

    // 本机改：允许
    let (code, _) = call_from(
        &st,
        post("/v1/config/switches", json!({"lanEnabled": true})),
        loopback(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "本机必须能改 lanEnabled");
}

/// 重连换发新令牌，旧的立刻作废（对局域网请求而言）。
#[tokio::test]
async fn reconnect_issues_a_new_token_and_kills_the_old_one() {
    let (st, _d) = state();
    let (_, v1) = call_from(&st, post("/v1/scene/connect", json!({})), lan()).await;
    let old = v1["vrToken"].as_str().unwrap().to_string();
    let run = v1["sceneRunId"].as_str().unwrap().to_string();

    // 用同一个 sceneRunId 重连
    let (_, v2) = call_from(
        &st,
        post("/v1/scene/connect", json!({ "sceneRunId": run })),
        lan(),
    )
    .await;
    let new = v2["vrToken"].as_str().expect("重连也要给新令牌").to_string();
    assert_ne!(old, new, "重连必须换发新令牌");

    // 旧令牌失效
    let (code, _) = call_from(
        &st,
        with_token(
            post(
                "/v1/read",
                json!({"characterId":"fish","query":{"kind":"nearby","radiusM":5.0}}),
            ),
            &old,
        ),
        lan(),
    )
    .await;
    assert_eq!(code, StatusCode::FORBIDDEN, "旧令牌必须立刻失效");

    // 新令牌可用
    let (code, _) = call_from(
        &st,
        with_token(
            post(
                "/v1/read",
                json!({"characterId":"fish","query":{"kind":"nearby","radiusM":5.0}}),
            ),
            &new,
        ),
        lan(),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
}

/// `Authorization: Bearer` 也认（Unity 侧 HTTP 客户端对自定义头支持不一）。
#[tokio::test]
async fn bearer_header_is_accepted_as_an_alternative() {
    let (st, _d) = state();
    let (_, v) = call_from(&st, post("/v1/scene/connect", json!({})), lan()).await;
    let tok = v["vrToken"].as_str().unwrap().to_string();

    let req = Request::builder()
        .method("POST")
        .uri("/v1/read")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {tok}"))
        .body(Body::from(
            json!({"characterId":"fish","query":{"kind":"nearby","radiusM":5.0}}).to_string(),
        ))
        .unwrap();
    let (code, v) = call_from(&st, req, lan()).await;
    assert_eq!(code, StatusCode::OK, "Bearer 头也要认：{v}");
}

/// `/v1/status` 回显握手客户端数，但**不回令牌本身**。
#[tokio::test]
async fn status_reports_bound_client_count_without_leaking_tokens() {
    let (st, _d) = state();
    let (_, v) = call_from(&st, post("/v1/scene/connect", json!({})), lan()).await;
    let tok = v["vrToken"].as_str().unwrap().to_string();

    let (code, st_json) = call_from(&st, get("/v1/status"), loopback()).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(st_json["lan"]["boundClients"], 1, "该报有一个客户端握手过");
    let body = st_json.to_string();
    assert!(
        !body.contains(&tok),
        "状态接口绝不能把令牌吐出来（它会进日志和截图）"
    );
}

// ── 小工具 ────────────────────────────────────────────────────────────

/// 给 request 加令牌头。
fn with_token(mut req: Request<Body>, token: &str) -> Request<Body> {
    let headers = req.headers_mut();
    headers.insert(
        "x-vr-token",
        axum::http::HeaderValue::from_str(token).expect("令牌该是合法头值"),
    );
    req
}

/// `get_with_token` 是上面 `with_token` 的便捷版，保留给可读性。
#[allow(dead_code)]
fn _unused_get_with_token(path: &str, token: &str) -> Request<Body> {
    get_with_token(path, token)
}

// ===========================================================================
// 2026-12-15 评审 H1/H2 回归（scene_connect 先写后校验 + bind_exclusive TOCTOU）
// ===========================================================================

/// **H1**：已有 VR 占位时，另一台局域网设备调用 connect 返回 403 后，
/// 活跃实例的玩家坐标、空间权威、实例数都保持不变；被拒的新设备不能篡改状态。
#[tokio::test]
async fn rejected_lan_connect_leaves_active_scene_untouched() {
    let (st, _d) = state();

    // 本机沙盘开一场，摆一个在场角色 → 之后 VR 会被接管到它
    let (code, v) = call_from(&st, post("/v1/scene/connect", json!({})), loopback()).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let sandbox_run = v["sceneRunId"].as_str().unwrap().to_string();
    let (code, _) = call_from(
        &st,
        post(
            "/v1/debug/presence",
            json!({
                "sceneRunId": sandbox_run,
                "characterId": "near",
                "present": true,
                "position": [3.0, -2.0]
            }),
        ),
        loopback(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "沙盘摆人失败");

    // VR A（第一台局域网）不传 sceneRunId 连接 → 接管沙盘实例，落点 (1,0,2)
    let (code, v) = call_from(
        &st,
        post(
            "/v1/scene/connect",
            json!({ "player": { "position": { "x": 1.0, "y": 0.0, "z": 2.0 }, "yaw": 90.0 } }),
        ),
        lan(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "第一台应能接管：{v}");

    // 记录此刻状态：权威应为 vr、玩家坐标 (1,0,2)、实例数 1
    let (_, status) = call_from(&st, get("/v1/status"), loopback()).await;
    let scenes_before = status["scenes"].as_array().unwrap().len();
    let scene_before = status["scenes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["sceneRunId"] == sandbox_run.as_str())
        .cloned()
        .expect("实例还在");
    let authority_before = scene_before["spatialAuthority"].clone();
    assert_eq!(authority_before, json!("vr"), "接管后权威应为 vr");

    // VR B（另一台局域网 IP）也来 connect，带一个恶意落点 (99,88) → 必须 403
    let (code, v) = call_from(
        &st,
        post(
            "/v1/scene/connect",
            json!({ "player": { "position": { "x": 99.0, "y": 0.0, "z": 88.0 }, "yaw": 180.0 } }),
        ),
        other_lan(),
    )
    .await;
    assert_eq!(
        code,
        StatusCode::FORBIDDEN,
        "占位期间第二台局域网必须 403：{v}"
    );

    // 被拒之后状态必须原样不变（H1 的核心断言）
    let (_, status2) = call_from(&st, get("/v1/status"), loopback()).await;
    let scenes_after = status2["scenes"].as_array().unwrap().len();
    assert_eq!(scenes_after, scenes_before, "被拒不应多出或减少实例");
    let scene_after = status2["scenes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["sceneRunId"] == sandbox_run.as_str())
        .cloned()
        .expect("原实例还在");
    assert_eq!(
        scene_after["spatialAuthority"], authority_before,
        "被拒不能把空间权威切走"
    );

    // 玩家落点：通过本机读沙盘快照核验（被拒的 (99,88) 绝不能写进去）
    let (_, sb) = call_from(&st, get("/v1/sandbox/state"), loopback()).await;
    let s2 = sb.to_string();
    assert!(
        !s2.contains("99.0") && !s2.contains("\"x\":99"),
        "被拒设备的玩家坐标不得被写入：{s2}"
    );
}

/// **H1**：已有 VR 占位后，另一台局域网 connect 被拒不得产生孤儿实例（不加 scenes.len）。
#[tokio::test]
async fn rejected_second_device_creates_no_orphan_scene() {
    let (st, _d) = state();

    // A 首次 connect（无沙盘在场角色）→ 新开一个实例
    let (code, v) = call_from(&st, post("/v1/scene/connect", json!({})), lan()).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let run_a = v["sceneRunId"].as_str().unwrap().to_string();

    let (_, status) = call_from(&st, get("/v1/status"), loopback()).await;
    let n_before = status["scenes"].as_array().unwrap().len();
    assert_eq!(n_before, 1, "A 连接后应恰有 1 个实例");

    // B 连接 → 403
    let (code, _) = call_from(&st, post("/v1/scene/connect", json!({})), other_lan()).await;
    assert_eq!(code, StatusCode::FORBIDDEN);

    // 实例数不变、A 的实例仍在
    let (_, status2) = call_from(&st, get("/v1/status"), loopback()).await;
    assert_eq!(
        status2["scenes"].as_array().unwrap().len(),
        n_before,
        "被拒的新设备不得留下孤儿实例"
    );
    assert!(
        status2["scenes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["sceneRunId"] == run_a.as_str()),
        "A 的实例必须还在"
    );
}

/// **H2**：两台不同局域网 IP 并发调用 `bind_exclusive`，只允许其中一台成功。
///
/// 旧实现是先检查（放锁）再 bind（重新加锁），并发下两台都能通过检查。
/// 用多线程同时起跑放大竞态窗口：若回退到旧实现，这个测试会偶发（甚至稳定）双成功。
#[test]
fn concurrent_bind_exclusive_allows_only_one_device() {
    use console_garden::auth::{BindOutcome, LanAuth};
    use std::net::IpAddr;
    use std::sync::{Arc, Barrier};

    for round in 0..50 {
        let auth = Arc::new(LanAuth::new());
        let barrier = Arc::new(Barrier::new(2));
        let ip_a: IpAddr = "192.168.1.50".parse().unwrap();
        let ip_b: IpAddr = "192.168.1.51".parse().unwrap();

        let mut handles = Vec::new();
        for (i, ip) in [ip_a, ip_b].into_iter().enumerate() {
            let auth = auth.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                auth.bind_exclusive(ip, format!("garden-{i}"), 1000 + i as u64)
            }));
        }
        let results: Vec<BindOutcome> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let bound = results
            .iter()
            .filter(|r| matches!(r, BindOutcome::Bound(_)))
            .count();
        let occupied = results
            .iter()
            .filter(|r| matches!(r, BindOutcome::OccupiedBy(_)))
            .count();
        assert_eq!(
            bound, 1,
            "round {round}: 并发 bind_exclusive 只能成功一台，实际 {results:?}"
        );
        assert_eq!(occupied, 1, "round {round}: 另一台应被 OccupiedBy");
        assert_eq!(
            auth.bound_count(),
            1,
            "round {round}: 最终只能有一台持有令牌"
        );
    }
}

