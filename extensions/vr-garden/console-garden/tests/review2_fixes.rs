//! 二审（2026-12-14）七项修复的守门测试。
//!
//! # 为什么单开一个文件
//!
//! 这七条都是「原来漏了接线 / 漏了一个状态清理」的缺陷，共同点是
//! **功能看起来在工作、也没有报错**：
//!
//! | # | 缺陷 | 不修的表现 |
//! | --- | --- | --- |
//! | P0-1 | `hearingRouting` 假开关 | 开关能切，听觉一点不变 |
//! | P0-2 | 2D→VR 无接管 / 双写位置 | 戴头显一进，沙盘里的人全没了；两边抢写坐标 |
//! | P0-3 | 局域网可多设备握手 | 任何一台设备打一次 connect 就能操控花园 |
//! | P1-4 | `/v1/status` 不跑惰性超时 | 超 30 秒的呼叫永远是僵尸；同一人输出两条 |
//! | P1-5 | `enter` 不清 `calling` | AI 已进场，界面还显示"呼叫中" |
//! | P1-6 | 叫地主阶段给出牌指令 | AI 照着发 play，被裁判拒，白跑一轮 |
//! | P1-7 | `map` 读进程环境变量 | 测试互相串；没设变量时静默用内置地图 |
//!
//! 每一条都对应一个「改回去必须红」的断言。只测"修好之后是对的"是不够的——
//! 那样的测试在实现写错但恰好输出对的情况下照样绿。

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::extract::ConnectInfo;
use common::call_from;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::Arc;
use tower::util::ServiceExt;

use console_garden::http::AppState;

fn loopback() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 40001))
}
fn lan_a() -> SocketAddr {
    SocketAddr::from(([192, 168, 1, 50], 40001))
}
fn lan_b() -> SocketAddr {
    SocketAddr::from(([192, 168, 1, 51], 40001))
}

fn post(path: &str, body: Value) -> Request<Body> {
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

fn state() -> (Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().unwrap();
    let st = common::state_at(dir.path(), common::test_limits());
    (st, dir)
}

/// 带假转写适配器的状态。
///
/// ⚠️ 听觉测试**必须**有它：`/v1/scene/events` 收到 `Utterance` 后要走转写，
///    转写不可用时整条投递链直接 return（`delivery: []`），
///    于是一条听力断言都验不出来，还会让人误以为"路由没生效"。
fn state_with_ears() -> (Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().unwrap();
    let adapter = common::FakeAdapter::ok("这是转写出来的原话");
    let roles = console_garden::models::ModelRole::all().to_vec();
    let st = common::state_with_roles(
        dir.path(),
        common::test_limits(),
        Some(adapter),
        roles,
    );
    (st, dir)
}

// ===========================================================================
// P0-1：hearingRouting 真的生效
// ===========================================================================

/// **开关关着（默认）⇒ 20 米外也听到完整原话。**
///
/// 改回"无条件按距离衰减"这条必红。
#[tokio::test]
async fn hearing_routing_off_makes_everyone_hear_the_full_text() {
    let (st, _d) = state_with_ears();
    let run = connect(&st).await;
    bind_many(&st, &["a20"], "garden");
    // a20 放在 20 米外（远超 15 米）
    presence(&st, "a20", 20.0, 0.0, 0.0, 0.0).await;

    // 默认 hearingRouting = false
    assert!(
        !st.switches_now().hearing_routing,
        "前置条件：默认必须是关的"
    );

    let body = player_says_at(&st, &run, "utt-off", "我说了很长的一句话", &[("a20", 20.0, 0.0)]).await;
    let heard = body["delivery"][0]["heard"].as_array().cloned().unwrap_or_default();
    assert!(
        heard.iter().any(|v| v == "a20"),
        "hearingRouting=false 时 20 米外也该听到原话，实际：{body}"
    );
}

/// **开关打开 ⇒ 20 米外静音（什么也收不到）。**
///
/// 和上一条成对：只有两条都在，才能证明"开关真的起作用了"而不是碰巧。
#[tokio::test]
async fn hearing_routing_on_silences_far_listeners() {
    let (st, _d) = state_with_ears();
    let run = connect(&st).await;
    bind_many(&st, &["a20"], "garden");
    presence(&st, "a20", 20.0, 0.0, 0.0, 0.0).await;
    common::set_hearing_routing(&st, true);

    let body = player_says_at(&st, &run, "utt-on", "我说了很长的一句话", &[("a20", 20.0, 0.0)]).await;
    let heard = body["delivery"][0]["heard"].as_array().cloned().unwrap_or_default();
    let nudged = body["delivery"][0]["nudged"].as_array().cloned().unwrap_or_default();
    assert!(
        !heard.iter().any(|v| v == "a20"),
        "hearingRouting=true 时 20 米外不该听到原话：{body}"
    );
    assert!(
        !nudged.iter().any(|v| v == "a20"),
        "20 米已超 15 米，连『听不清』提醒都不该有：{body}"
    );
    // ⚠️ 断言「不在 heard 里」就够，**不要**断言它出现在 `silent` 里：
    //    15 米外走的是 `Perception::Nothing`，那条分支按设计什么都不投也不记 ——
    //    `silent` 记的是「该送到但没送到」（比如宿主没绑），不是「本来就不该听见」。
    //    两者的运维含义完全不同：前者要查绑定，后者是正常行为。
}

/// **5-15 米：开关关着时给原话、不再给"听不清"提醒。**
///
/// 这一条抓的是另一种写错：只在 `Heard` 分支加了开关判断，
/// `NearMissNudge` 那条还照旧发。那种实现下，10 米外的人会同时收到
/// 完整原话和"听不清具体内容"—— 自相矛盾。
#[tokio::test]
async fn hearing_off_does_not_produce_near_miss_nudges() {
    let (st, _d) = state_with_ears();
    let run = connect(&st).await;
    bind_many(&st, &["m10"], "garden");
    presence(&st, "m10", 10.0, 0.0, 0.0, 0.0).await;

    let body = player_says_at(&st, &run, "utt-mid", "中间距离那句话", &[("m10", 10.0, 0.0)]).await;
    let nudged = body["delivery"][0]["nudged"].as_array().cloned().unwrap_or_default();
    let heard = body["delivery"][0]["heard"].as_array().cloned().unwrap_or_default();
    assert!(
        !nudged.iter().any(|v| v == "m10"),
        "全场可闻时不该再发『听不清』提醒（自相矛盾）：{body}"
    );
    assert!(
        heard.iter().any(|v| v == "m10"),
        "10 米外该直接听到原话：{body}"
    );
}

// ===========================================================================
// P0-3：局域网单 VR 独占绑定
// ===========================================================================

/// **A 机器握手后，B 机器连 connect 都要被 403。**
///
/// 这条是安全缺口的核心守门：改回"永远放行"必红。
#[tokio::test]
async fn second_lan_device_is_rejected_while_one_holds_the_binding() {
    let (st, _d) = state();

    // A 握手成功
    let (code, v) = call_from(&st, post("/v1/scene/connect", json!({})), lan_a()).await;
    assert_eq!(code, StatusCode::OK, "第一台该能握手：{v}");
    let tok_a = v["vrToken"].as_str().expect("该发令牌").to_string();

    // B 再来 ⇒ 403
    let (code, v) = call_from(&st, post("/v1/scene/connect", json!({})), lan_b()).await;
    assert_eq!(
        code,
        StatusCode::FORBIDDEN,
        "第二台设备握手必须被拒（否则局域网任何机器都能操控花园）：{v}"
    );
    let msg = v.to_string();
    assert!(
        msg.contains("192.168.1.50"),
        "报错要说清是谁占着：{msg}"
    );

    // A 的令牌仍然有效
    let (code, _) = call_from(
        &st,
        with_token(get("/v1/status"), &tok_a),
        lan_a(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "占位者不受影响");
}

/// **同一台机器重连 ⇒ 换发新令牌，不作废绑定能力。**
///
/// 这条守的是"独占不要做得太狠"：VR 断线重连是常态，拒掉会让用户
/// "什么都没改就连不上了"。
#[tokio::test]
async fn same_device_reconnect_is_allowed_and_rotates_the_token() {
    let (st, _d) = state();
    let (_, v1) = call_from(&st, post("/v1/scene/connect", json!({})), lan_a()).await;
    let t1 = v1["vrToken"].as_str().unwrap().to_string();
    let run = v1["sceneRunId"].as_str().unwrap().to_string();

    let (code, v2) = call_from(
        &st,
        post("/v1/scene/connect", json!({ "sceneRunId": run })),
        lan_a(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "同一台重连必须放行：{v2}");
    let t2 = v2["vrToken"].as_str().expect("重连也发新令牌").to_string();
    assert_ne!(t1, t2, "重连要换发");

    // 旧令牌失效、新令牌可用
    assert!(
        call_from(&st, with_token(get("/v1/status"), &t1), lan_a())
            .await
            .0
            == StatusCode::FORBIDDEN,
        "旧令牌该立刻失效"
    );
    assert_eq!(
        call_from(&st, with_token(get("/v1/status"), &t2), lan_a())
            .await
            .0,
        StatusCode::OK
    );
}

/// **断开之后，另一台设备才能连。**
#[tokio::test]
async fn disconnect_releases_the_binding_for_another_device() {
    let (st, _d) = state();
    let (_, v) = call_from(&st, post("/v1/scene/connect", json!({})), lan_a()).await;
    let tok = v["vrToken"].as_str().unwrap().to_string();

    // B 此时被拒
    assert_eq!(
        call_from(&st, post("/v1/scene/connect", json!({})), lan_b())
            .await
            .0,
        StatusCode::FORBIDDEN
    );

    // A 自己断开（局域网设备可以断自己）
    let (code, v) = call_from(&st, with_token(post("/v1/scene/disconnect", json!({})), &tok), lan_a()).await;
    assert_eq!(code, StatusCode::OK, "占位者该能断自己：{v}");
    assert_eq!(v["authority"], "sandbox", "断开后权威该回沙盘");

    // B 现在能连
    let (code, v) = call_from(&st, post("/v1/scene/connect", json!({})), lan_b()).await;
    assert_eq!(code, StatusCode::OK, "断开后另一台该能连：{v}");
}

/// 本机随时能断（不要求令牌：那是操作者在控制台点按钮）。
#[tokio::test]
async fn loopback_can_always_disconnect() {
    let (st, _d) = state();
    call_from(&st, post("/v1/scene/connect", json!({})), lan_a()).await;
    let (code, v) = call_from(&st, post("/v1/scene/disconnect", json!({})), loopback()).await;
    assert_eq!(code, StatusCode::OK, "本机该能强制断开：{v}");
    assert_eq!(v["released"], "192.168.1.50");
}

// ===========================================================================
// P0-2：2D → VR 无缝接管 + 单一位置权威
// ===========================================================================

/// **沙盘里摆好人，VR 不传 sceneRunId 连进来 ⇒ 接管原实例、角色全在。**
///
/// 改回"无条件新建空实例"必红。
#[tokio::test]
async fn vr_takes_over_the_sandbox_scene_and_keeps_characters() {
    let (st, _d) = state();
    // 本机沙盘开一场，摆两个人
    let (_, v) = call_from(&st, post("/v1/scene/connect", json!({})), loopback()).await;
    let sandbox_run = v["sceneRunId"].as_str().unwrap().to_string();
    // ⚠️ 显式带上 sceneRunId：不传会用"最活跃的那个"，
    //    而这条测试的整个要点就是「确认写进的是沙盘那一场」。
    presence_in(&st, &sandbox_run, "near", 3.0, -2.0, 0.0, 0.0).await;
    presence_in(&st, &sandbox_run, "mid", -8.0, 6.0, 0.0, 0.0).await;

    // VR（局域网）不传 sceneRunId 直接连
    let (code, v) = call_from(
        &st,
        post(
            "/v1/scene/connect",
            json!({ "player": { "position": { "x": 1.0, "y": 0.0, "z": 2.0 }, "yaw": 90.0 } }),
        ),
        lan_a(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "VR 该能接管：{v}");

    assert_eq!(
        v["sceneRunId"].as_str().unwrap(),
        sandbox_run,
        "必须接管**同一个**实例，不是新开一个：{v}"
    );
    assert_eq!(v["resumed"], true, "接管语义上是 resumed：{v}");

    let chars = v["snapshot"]["characters"].as_array().unwrap();
    let ids: Vec<&str> = chars.iter().filter_map(|c| c["characterId"].as_str()).collect();
    assert!(ids.contains(&"near"), "接管后 near 该还在：{ids:?}");
    assert!(ids.contains(&"mid"), "接管后 mid 该还在：{ids:?}");
    // 坐标原样保留（这里只看 near 的 x，证明没被清零）
    let near = chars.iter().find(|c| c["characterId"] == "near").unwrap();
    assert_eq!(near["transform"]["position"]["x"], 3.0, "坐标不该被重置");

    // 玩家落点换成了 VR 报的那个
    assert_eq!(v["snapshot"]["player"]["position"]["x"], 1.0);
    assert_eq!(v["snapshot"]["player"]["yaw"], 90.0);

    // 权威切到 vr
    let (_, s) = call_from(&st, get("/v1/status"), loopback()).await;
    let scene = s["scenes"].as_array().unwrap().iter().find(|x| x["sceneRunId"] == sandbox_run.as_str()).unwrap();
    assert_eq!(scene["spatialAuthority"], "vr", "接管后权威该是 vr：{s}");
}

/// **没有在场角色时，VR 不传 sceneRunId ⇒ 正常新开，不接管空实例。**
#[tokio::test]
async fn vr_does_not_take_over_an_empty_sandbox_scene() {
    let (st, _d) = state();
    let (_, v) = call_from(&st, post("/v1/scene/connect", json!({})), loopback()).await;
    let sandbox_run = v["sceneRunId"].as_str().unwrap().to_string();

    let (code, v) = call_from(&st, post("/v1/scene/connect", json!({})), lan_a()).await;
    assert_eq!(code, StatusCode::OK);
    assert_ne!(
        v["sceneRunId"].as_str().unwrap(),
        sandbox_run,
        "空实例不该被接管（白占一个 sceneRunId 且让沙盘看到来历不明的实例）：{v}"
    );
}

/// **本机回环 Unity 不传 sceneRunId 连接时，也接管已有在场角色的沙盘实例。**
///
/// 2026-12-16：之前只有局域网 VR 走接管分支，本机回环「连接 UC」会新开一个空实例，
/// 沙盘里已经 enter 的角色在新实例里全都不在场。
#[tokio::test]
async fn loopback_connect_takes_over_active_sandbox_scene_with_present_characters() {
    let (st, _d) = state();
    // 本机沙盘开场，摆两个人。
    let (code, v) = call_from(&st, post("/v1/scene/connect", json!({})), loopback()).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    assert_eq!(v["resumed"], false, "第一次是新开：{v}");
    let sandbox_run = v["sceneRunId"].as_str().unwrap().to_string();
    presence_in(&st, &sandbox_run, "fish", 3.0, -2.0, 1.0, 2.0).await;
    presence_in(&st, &sandbox_run, "cat", -8.0, 6.0, 1.0, 2.0).await;

    // 本机回环 Unity 点「连接 UC」：不带 sceneRunId、不带 player。
    let (code, v) = call_from(&st, post("/v1/scene/connect", json!({})), loopback()).await;
    assert_eq!(code, StatusCode::OK, "回环该能接管：{v}");
    assert_eq!(
        v["sceneRunId"].as_str().unwrap(),
        sandbox_run,
        "必须复用同一个实例，不是新开：{v}"
    );
    assert_eq!(v["resumed"], true, "接管语义上是 resumed：{v}");
    assert!(v.get("vrToken").is_none(), "本机不发令牌：{v}");
    let chars = v["snapshot"]["characters"].as_array().unwrap();
    let ids: Vec<&str> = chars.iter().filter_map(|c| c["characterId"].as_str()).collect();
    assert!(
        ids.contains(&"fish") && ids.contains(&"cat"),
        "原在场角色必须还在：{ids:?}"
    );
    // 未显式带 player 时，不能把沙盘里原有玩家落点拽回原点。
    let px = v["snapshot"]["player"]["position"]["x"].as_f64().unwrap();
    assert!((px - 1.0).abs() < 1e-9, "未带 player 时应保留沙盘玩家位置：{px}");

    // 空间权威保持 sandbox：回环是操作者自己，2D 沙盘仍能继续写坐标。
    let (_, s) = call_from(&st, get("/v1/status"), loopback()).await;
    let scene = s["scenes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["sceneRunId"] == sandbox_run.as_str())
        .unwrap();
    assert_eq!(
        scene["spatialAuthority"], "sandbox",
        "回环接管不该切到 VR 权威：{s}"
    );
    let (code, v) = call_from(
        &st,
        post(
            "/v1/debug/presence",
            json!({
                "characterId": "fish",
                "present": true,
                "position": [9.0, 9.0],
                "playerPosition": [1.0, 2.0],
            }),
        ),
        loopback(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "权威仍是 sandbox，沙盘该能继续写坐标：{v}");

    // 显式带了 player 时按新落点更新；再次 connect 仍复用同一实例。
    let (code, v2) = call_from(
        &st,
        post(
            "/v1/scene/connect",
            json!({ "player": { "position": { "x": 5.0, "y": 0.0, "z": 6.0 }, "yaw": 90.0 } }),
        ),
        loopback(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v2}");
    assert_eq!(v2["sceneRunId"].as_str().unwrap(), sandbox_run, "再次连接不新开：{v2}");
    let px2 = v2["snapshot"]["player"]["position"]["x"].as_f64().unwrap();
    assert!((px2 - 5.0).abs() < 1e-9, "显式 player 应更新落点：{px2}");
}

/// **权威是 vr 时，本机写坐标被 409 拒，但发话仍然可用。**
///
/// 这条同时守住"位置单一权威"和"备用文字发话不能被砍掉"两件事。
#[tokio::test]
async fn position_writes_are_rejected_under_vr_authority_but_speech_still_works() {
    let (st, _d) = state();
    let (_, v) = call_from(&st, post("/v1/scene/connect", json!({})), loopback()).await;
    let run = v["sceneRunId"].as_str().unwrap().to_string();
    presence(&st, "near", 3.0, -2.0, 0.0, 0.0).await;
    // VR 接管
    call_from(&st, post("/v1/scene/connect", json!({})), lan_a()).await;

    // 改角色坐标 ⇒ 409
    let (code, body) = call_from(
        &st,
        post(
            "/v1/debug/presence",
            json!({
                "sceneRunId": run,
                "characterId": "near",
                "present": true,
                "position": [9.0, 9.0]
            }),
        ),
        loopback(),
    )
    .await;
    assert_eq!(
        code,
        StatusCode::CONFLICT,
        "VR 权威下沙盘不许写坐标：{body}"
    );

    // 改玩家坐标 ⇒ 也 409
    let (code, body) = call_from(
        &st,
        post(
            "/v1/debug/presence",
            json!({
                "sceneRunId": run,
                "characterId": "near",
                "present": true,
                "playerPosition": [5.0, 5.0]
            }),
        ),
        loopback(),
    )
    .await;
    assert_eq!(
        code,
        StatusCode::CONFLICT,
        "VR 权威下沙盘不许改玩家坐标：{body}"
    );

    // 只改在场标记（不带坐标）⇒ 放行。那是名单不是坐标。
    let (code, body) = call_from(
        &st,
        post(
            "/v1/debug/presence",
            json!({
                "sceneRunId": run,
                "characterId": "near",
                "present": false
            }),
        ),
        loopback(),
    )
    .await;
    assert_eq!(
        code,
        StatusCode::OK,
        "只改在场标记不该被挡（坐标才是权威问题）：{body}"
    );

    // 备用文字发话 ⇒ 仍然可用
    let (code, body) = call_from(
        &st,
        post(
            "/v1/debug/player-speech",
            json!({ "sceneRunId": run, "text": "VR 里打字不方便，我用文字说" }),
        ),
        loopback(),
    )
    .await;
    assert_eq!(
        code,
        StatusCode::OK,
        "备用文字发话在 VR 权威下必须仍可用：{body}"
    );
}

/// 断开 VR ⇒ 权威切回沙盘，本机又能写坐标。
#[tokio::test]
async fn authority_returns_to_sandbox_after_vr_disconnects() {
    let (st, _d) = state();
    let (_, v) = call_from(&st, post("/v1/scene/connect", json!({})), loopback()).await;
    let run = v["sceneRunId"].as_str().unwrap().to_string();
    presence(&st, "near", 3.0, -2.0, 0.0, 0.0).await;
    call_from(&st, post("/v1/scene/connect", json!({})), lan_a()).await;

    // 此时被拒
    assert_eq!(
        call_from(
            &st,
            post(
                "/v1/debug/presence",
                json!({"sceneRunId": run, "characterId": "near", "present": true, "position": [1.0, 1.0]}),
            ),
            loopback()
        )
        .await
        .0,
        StatusCode::CONFLICT
    );

    // 断开
    call_from(&st, post("/v1/scene/disconnect", json!({})), loopback()).await;

    // 现在能写了
    let (code, body) = call_from(
        &st,
        post(
            "/v1/debug/presence",
            json!({"sceneRunId": run, "characterId": "near", "present": true, "position": [1.0, 1.0]}),
        ),
        loopback(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "断开后沙盘该重新能写坐标：{body}");
}

// ===========================================================================
// P1-4：/v1/status 跑惰性超时 + 去重
// ===========================================================================

/// **呼叫超时后查 `/v1/status`，该角色不再是 `calling`。**
#[tokio::test]
async fn status_runs_the_lazy_timeout_instead_of_showing_zombies() {
    let (st, _d) = state();
    let run = connect(&st).await;
    bind_many(&st, &["fish"], "garden");

    // 直接塞一个很久以前的呼叫（不通过接口，免得要等 30 秒）
    {
        let mut scenes = st.scenes.lock().unwrap();
        let rt = scenes.get_mut(&run).unwrap();
        rt.calling.insert(
            "fish".into(),
            console_garden::http::call::CallingEntry {
                // 远超 30 秒
                at_ms: 0,
                event_id: "e-old".into(),
            },
        );
    }

    let (_, s) = call_from(&st, get("/v1/status"), loopback()).await;
    let scene = s["scenes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["sceneRunId"] == run.as_str())
        .unwrap();
    let presence = scene["presence"].as_array().unwrap();
    assert!(
        !presence
            .iter()
            .any(|p| p["characterId"] == "fish" && p["state"] == "calling"),
        "超时的呼叫不该还在 status 里显示 calling（僵尸）：{s}"
    );

    // 内存里也该被真清掉，不只是不显示
    let scenes = st.scenes.lock().unwrap();
    assert!(
        scenes.get(&run).unwrap().calling.is_empty(),
        "过期条目要被真删掉，不能只是过滤掉"
    );
}

/// **同一角色既 present 又在 calling 时，只输出一条（present 压过）。**
#[tokio::test]
async fn status_dedupes_a_character_that_is_both_present_and_calling() {
    let (st, _d) = state();
    let run = connect(&st).await;
    presence(&st, "fish", 1.0, 0.0, 0.0, 0.0).await;
    // 同时塞一个**未过期**的呼叫（用当前时刻，别让它被超时清掉）
    {
        let now = console_garden::http::call::now_ms();
        let mut scenes = st.scenes.lock().unwrap();
        let rt = scenes.get_mut(&run).unwrap();
        rt.calling.insert(
            "fish".into(),
            console_garden::http::call::CallingEntry {
                at_ms: now,
                event_id: "e-now".into(),
            },
        );
    }

    let (_, s) = call_from(&st, get("/v1/status"), loopback()).await;
    let scene = s["scenes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["sceneRunId"] == run.as_str())
        .unwrap();
    let hits: Vec<&Value> = scene["presence"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["characterId"] == "fish")
        .collect();
    assert_eq!(hits.len(), 1, "同一角色只该出一条，实际：{hits:?}");
    assert_eq!(
        hits[0]["state"], "present",
        "在场地压过呼叫中（人都到了还显示呼叫中会让人再点一次）"
    );
}

// ===========================================================================
// P1-5：enter/leave 清 calling
// ===========================================================================

/// **AI 调 `enter=true` 之后，`calling` 立刻消失。**
///
/// `clear_calling` 全局零调用时这条必红。
#[tokio::test]
async fn enter_clears_the_calling_marker() {
    let (st, _d) = state();
    let run = connect(&st).await;
    bind_many(&st, &["fish"], "garden");
    // 塞一个未过期的呼叫
    {
        let now = console_garden::http::call::now_ms();
        let mut scenes = st.scenes.lock().unwrap();
        scenes.get_mut(&run).unwrap().calling.insert(
            "fish".into(),
            console_garden::http::call::CallingEntry {
                at_ms: now,
                event_id: "e1".into(),
            },
        );
    }

    // AI 响应呼叫进场
    let (code, body) = call_from(
        &st,
        post(
            "/v1/write",
            json!({"characterId":"fish","requestId":"enter-1","interaction":{"op":"enter"}}),
        ),
        loopback(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "enter 该受理：{body}");

    let scenes = st.scenes.lock().unwrap();
    assert!(
        scenes.get(&run).unwrap().calling.is_empty(),
        "enter 之后 calling 必须被清掉（否则界面一直显示呼叫中）"
    );
}

/// `leave=true` 也清（否则叫一个刚走的人会显示"已经在叫了"）。
#[tokio::test]
async fn leave_also_clears_the_calling_marker() {
    let (st, _d) = state();
    let run = connect(&st).await;
    bind_many(&st, &["fish"], "garden");
    {
        let now = console_garden::http::call::now_ms();
        let mut scenes = st.scenes.lock().unwrap();
        scenes.get_mut(&run).unwrap().calling.insert(
            "fish".into(),
            console_garden::http::call::CallingEntry {
                at_ms: now,
                event_id: "e1".into(),
            },
        );
    }
    let (code, body) = call_from(
        &st,
        post(
            "/v1/write",
            json!({"characterId":"fish","requestId":"leave-1","interaction":{"op":"leave"}}),
        ),
        loopback(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "leave 该受理：{body}");
    let scenes = st.scenes.lock().unwrap();
    assert!(
        scenes.get(&run).unwrap().calling.is_empty(),
        "leave 之后 calling 也该清"
    );
}

/// **沙盘权威下 `enter=true` 要当场变成 present（不等 Unity 回报）。**
///
/// 这条抓的是 P1-5 的后半句：纯电脑端联调时根本没有 Unity，
/// 只签 `SetPresence` 指令的话那条指令永远没人执行 ⇒
/// 「AI 说我进来了」之后它一直不在场，谁也叫不动它。
#[tokio::test]
async fn enter_marks_present_immediately_under_sandbox_authority() {
    let (st, _d) = state();
    let run = connect(&st).await;
    crate::bind_many(&st, &["fish"], "garden");

    let (code, body) = call_from(
        &st,
        post(
            "/v1/write",
            json!({"characterId":"fish","requestId":"enter-p","interaction":{"op":"enter"}}),
        ),
        loopback(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "enter 该受理：{body}");

    let scenes = st.scenes.lock().unwrap();
    let rt = scenes.get(&run).unwrap();
    assert_eq!(
        rt.scene.present.get("fish").copied(),
        Some(true),
        "沙盘权威下 enter 必须当场置为在场（没有 Unity 来回报）"
    );
}

/// **VR 权威下 `enter=true` 不本地抢改在场态。**
///
/// 抢改的后果是「闪一下又变回去」：本地先置 present，Unity 下一帧报 absent，
/// 表现是角色在名单里反复跳。
#[tokio::test]
async fn enter_does_not_fake_presence_under_vr_authority() {
    let (st, _d) = state();
    let _run = connect(&st).await;
    crate::bind_many(&st, &["fish"], "garden");
    // VR 接管（权威切 vr）
    call_from(&st, post("/v1/scene/connect", json!({})), lan_a()).await;

    let (code, body) = call_from(
        &st,
        post(
            "/v1/write",
            json!({"characterId":"fish","requestId":"enter-vr","interaction":{"op":"enter"}}),
        ),
        loopback(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "enter 该受理：{body}");

    // 找一个 authority 是 vr 的实例，确认 fish 没被本地置 present
    let scenes = st.scenes.lock().unwrap();
    let vr_rt = scenes
        .values()
        .find(|r| r.scene.authority == console_garden::scene::SpatialAuthority::Vr)
        .expect("该有一个 vr 权威的实例");
    assert_ne!(
        vr_rt.scene.present.get("fish").copied(),
        Some(true),
        "VR 权威下不该本地抢改在场态（会跟 Unity 下一帧打架）"
    );
}

// ===========================================================================
// P1-7：map 读实例自己的 data_dir
// ===========================================================================

/// **`scene-map.json` 放在实例的 data_dir 里，`garden_read(map)` 就该读到它。**
///
/// 改回读 `GARDEN_DATA_DIR` 环境变量时，这条会因为读不到而回落到内置地图（边界仍是 12）。
#[tokio::test]
async fn map_reads_the_instance_data_dir_not_the_process_env() {
    let (st, dir) = state();
    // 写一个**明显不同**的场景清单到这个实例的目录
    let custom = json!({
        "bounds": { "minX": -50.0, "maxX": 50.0, "minZ": -50.0, "maxZ": 50.0, "gridStepM": 5.0 },
        "walkable": [{ "minX": -40.0, "maxX": 40.0, "minZ": -40.0, "maxZ": 40.0 }],
        "obstacles": [],
        "landmarks": [{ "name": "自定义地标", "position": { "x": 0.0, "y": 0.0, "z": 0.0 } }],
        "seats": [],
        "board": null
    });
    std::fs::write(
        dir.path().join("scene-map.json"),
        serde_json::to_vec_pretty(&custom).unwrap(),
    )
    .unwrap();

    let run = connect(&st).await;
    let (code, v) = call_from(
        &st,
        post(
            "/v1/read",
            json!({ "characterId": "fish", "query": { "kind": "map" } }),
        ),
        loopback(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "地图该能读：{v}");
    let bounds = &v["payload"]["bounds"];
    assert_eq!(
        bounds["maxX"], 50.0,
        "必须读到实例自己 data_dir 里的 scene-map.json（回落到内置的话会是 12）：{v}"
    );
    assert_eq!(bounds["gridStepM"], 5.0);
    let _ = run;
}

// ===========================================================================
// 小工具
// ===========================================================================

fn with_token(mut req: Request<Body>, token: &str) -> Request<Body> {
    req.headers_mut().insert(
        "x-vr-token",
        axum::http::HeaderValue::from_str(token).expect("合法头值"),
    );
    req
}

/// 本机连一个实例，返回 sceneRunId。
async fn connect(st: &Arc<AppState>) -> String {
    let (code, v) = call_from(
        st,
        post(
            "/v1/scene/connect",
            json!({ "player": { "position": { "x": 0.0, "y": 0.0, "z": 0.0 }, "yaw": 0.0 } }),
        ),
        loopback(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "建实例失败：{v}");
    v["sceneRunId"].as_str().unwrap().to_string()
}

/// 摆一个角色进场（本机调试接口），显式指定实例。
async fn presence_in(
    st: &Arc<AppState>,
    run: &str,
    who: &str,
    x: f64,
    z: f64,
    px: f64,
    pz: f64,
) {
    let (code, v) = call_from(
        st,
        post(
            "/v1/debug/presence",
            json!({
                "sceneRunId": run,
                "characterId": who,
                "present": true,
                "position": [x, z],
                "playerPosition": [px, pz],
            }),
        ),
        loopback(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "摆 {who} 失败：{v}");
}

/// 摆一个角色进场（本机调试接口）。
async fn presence(
    st: &Arc<AppState>,
    who: &str,
    x: f64,
    z: f64,
    px: f64,
    pz: f64,
) {
    let (code, v) = call_from(
        st,
        post(
            "/v1/debug/presence",
            json!({
                "characterId": who,
                "present": true,
                "position": [x, z],
                "playerPosition": [px, pz],
            }),
        ),
        loopback(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "摆 {who} 失败：{v}");
}

/// 玩家说一句话，返回 `/v1/scene/events` 的回包。
async fn player_says(
    st: &Arc<AppState>,
    run: &str,
    event_id: &str,
    text: &str,
) -> Value {
    player_says_at(st, run, event_id, text, &[]).await
}

/// 玩家说一句话，并给出**当时现场的听众位置**。
///
/// ⚠️ `listeners` 是**必填数组**（不是 `Option`）：协议里它是
///    `listeners: Vec<CharacterSample>`。这条链按它算距离，
///    传空数组等于"当时没人听见"，路由结果自然是 `heard: []`。
///    所以每条听力测试都要把在场角色的坐标塞进来。
async fn player_says_at(
    st: &Arc<AppState>,
    run: &str,
    event_id: &str,
    text: &str,
    listeners: &[(&str, f64, f64)],
) -> Value {
    // 先放一段假录音（转写走假适配器，这里只需要资产存在）
    let asset = format!("rec-{event_id}");
    let req = Request::builder()
        .method("PUT")
        .uri(format!("/v1/assets/{asset}"))
        .header("content-type", "audio/wav")
        .header("x-asset-kind", "audio")
        .body(Body::from(vec![0u8; 32]))
        .unwrap();
    let mut req = req;
    req.extensions_mut().insert(ConnectInfo(loopback()));
    let res = console_garden::http::router(st.clone())
        .oneshot(req)
        .await
        .expect("路由");
    assert!(
        res.status().is_success(),
        "上传录音失败：{}",
        res.status()
    );

    let (code, body) = call_from(
        st,
        post(
            "/v1/scene/events",
            json!({
                "sceneRunId": run,
                "sceneSeq": 1,
                "events": [{
                    "id": event_id,
                    "time": "2026-12-14T00:00:00+08:00",
                    "body": {
                        "kind": "utterance",
                        "speakerId": "player",
                        "audioAssetId": asset,
                        "startMs": 0,
                        "endMs": 1000,
                        "origin": { "x": 0.0, "y": 0.0, "z": 0.0 },
                        // ⚠️ `listeners` 是**必填数组**（协议里是 `Vec<CharacterSample>`，
                        //    不是 `Option`）。传空等于"当时没人听见"，
                        //    路由结果自然是 `heard: []`，看着像开关没生效。
                        "listeners": listeners
                            .iter()
                            .map(|(id, x, z)| json!({
                                "characterId": id,
                                "position": { "x": x, "y": 0.0, "z": z },
                            }))
                            .collect::<Vec<_>>()
                    }
                }]
            }),
        ),
        loopback(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "发言事件该受理：{body}");
    let _ = text;
    body
}

/// 给若干角色写 garden 绑定（不需要真插件：路由阶段只查绑定存在）。
fn bind_many(st: &Arc<AppState>, who: &[&str], purpose: &str) {
    for w in who {
        common::bind(st, w, purpose, &format!("sess-{w}"), "");
    }
}
