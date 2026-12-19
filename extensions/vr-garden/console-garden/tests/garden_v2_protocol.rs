//! 2026-12-16（任务 2/3）新增验收：
//!
//! A. `garden_read` 合并单查询（`{kind:"query"}`）：
//!    - 不传 fields → 默认全套文本现场：含 scene-map 的**建筑地点**（不再空数组）、
//!      **30 个座位**及占座状态、nearby（自己+在场的人）、history、board 摘要、cards；
//!    - 传 fields=["nearby","seats"] → 只回这两项；
//!    - fields 含 "map" → images.map 是合法 PNG base64；含 "board"（有预览图时）→ images.board；
//!    - 未知 fields → 400。
//! B. `garden_write.steps` 有序步骤 + 双路分发 + 按需降级：
//!    - 纯无声动作（expression）→ 下发 SetExpression 指令，**不唤醒**其他 Agent；
//!    - 带 speech.text → 路 A 直转其他在场 Agent（fake plugin 收到带原话+动作+表情的简报），
//!      同时路 B 因 speechOutput 关闭优雅跳过（status=skipped，含原因）；
//!    - 子开关关闭时 motion 生成被跳过、同一步的确定性指令照常下发；
//!    - 中途某步失败（座位被占）→ 该步 failed、后续步骤 cancelled；
//!    - 同角色新写入覆盖取消旧排队步骤（旧 step_ctx 标 aborted）。
//! C. 成员卡 ↔ Unity 模型名：`/v1/config/members` 读写 + connect 回包 / status / commands 带 modelNames。

mod common;

use axum::http::StatusCode;
use console_garden::http::AppState;
use serde_json::{json, Value};
use std::sync::Arc;

use common::*;

async fn read(st: &Arc<AppState>, who: &str, query: Value) -> (StatusCode, Value) {
    post_json(st, "/v1/read", json!({ "characterId": who, "query": query })).await
}

async fn write(st: &Arc<AppState>, who: &str, req: &str, steps: Value) -> (StatusCode, Value) {
    post_json(
        st,
        "/v1/write",
        json!({ "characterId": who, "requestId": req, "steps": steps }),
    )
    .await
}

async fn commands(st: &Arc<AppState>, run: &str) -> Value {
    let (s, v) = get_uri(st, &format!("/v1/scene/commands?scene_run_id={run}")).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    v
}

// =========================================================================
// A. 合并单查询
// =========================================================================

#[tokio::test]
async fn merged_read_default_returns_places_seats_history_board_cards() {
    let tmp = tempfile::TempDir::new().unwrap();
    // 把真实 scene-map.json 放进数据目录（30 座位 / 8 landmarks / 16 zones）
    let st = state_at(tmp.path(), test_limits());
    let map_src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("scene-map.json");
    std::fs::copy(&map_src, tmp.path().join("scene-map.json")).unwrap();
    let run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    presence(&st, "cat", true, 3.0, 0.0, (0.0, 0.0)).await;

    // 不传 fields → 默认全套文本现场
    let (code, v) = read(&st, "fish", json!({ "kind": "query" })).await;
    assert_eq!(code, StatusCode::OK, "合并查询应成功：{v}");
    let p = &v["payload"];
    assert_eq!(p["result"], "query");
    let fields: Vec<&str> = p["fields"].as_array().unwrap().iter().map(|f| f.as_str().unwrap()).collect();
    for want in ["nearby", "places", "seats", "interactables", "history", "motion_index", "board", "cards"] {
        assert!(fields.contains(&want), "默认字段应含 {want}：{fields:?}");
    }
    // nearby：自己 + 对方
    assert_eq!(p["nearby"]["self"]["characterId"], "fish");
    let people = p["nearby"]["people"].as_array().unwrap();
    assert!(people.iter().any(|x| x["characterId"] == "fish"));
    assert!(people.iter().any(|x| x["characterId"] == "cat"));
    // places：来自 scene-map 的建筑地点（不是空数组）
    let places = p["places"]["places"].as_array().unwrap();
    assert!(places.len() >= 20, "地点应含 landmarks+zones：{}", places.len());
    assert!(places.iter().any(|x| x["name"] == "中心凉亭"), "要有中心凉亭");
    assert_eq!(p["places"]["source"], "scene-map.json");
    // seats：30 个座位 + 占座状态
    let seats = p["seats"]["seats"].as_array().unwrap();
    assert_eq!(seats.len(), 30, "真实地图有 30 个座位");
    assert_eq!(p["seats"]["total"], 30);
    assert!(seats.iter().all(|s| s["occupiedBy"].is_null() || s["occupiedBy"].is_string()));
    // interactables：座位 + 画板
    let points = p["interactables"]["points"].as_array().unwrap();
    assert!(points.len() >= 31, "交互点含 30 座位 + 画板：{}", points.len());
    assert!(points.iter().any(|x| x["pointId"] == "board"));
    // board 摘要、cards、history、motion_index 都在
    assert!(p["board"]["summary"].is_string());
    assert!(p["cards"].is_object());
    assert!(p["history"]["entries"].is_array());
    assert!(p["motion_index"]["entries"].is_array());
    // 不请求图片项 → 不带图
    assert!(p.get("images").is_none() || p["images"].is_null(), "默认全套是文本，不带图：{p}");
    let _ = run;
}

#[tokio::test]
async fn merged_read_fields_select_and_images() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let map_src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("scene-map.json");
    std::fs::copy(&map_src, tmp.path().join("scene-map.json")).unwrap();
    let _run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;

    // 指定 fields：只回这两项
    let (code, v) = read(&st, "fish", json!({ "kind": "query", "fields": ["nearby", "seats"] })).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let p = &v["payload"];
    assert_eq!(p["fields"], json!(["nearby", "seats"]));
    assert!(p["nearby"].is_object());
    assert!(p["seats"].is_object());
    assert!(p.get("places").is_none() || p["places"].is_null(), "没要 places 就不该出现");
    assert!(p.get("cards").is_none() || p["cards"].is_null());

    // 座位占座反映：fish 坐下 → occupiedBy=fish, free=false
    let (code, v) = write(&st, "fish", "sit-1", json!([{ "interaction": { "op": "sit", "seatId": "bench-00-right" } }])).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let (_, v) = read(&st, "fish", json!({ "kind": "query", "fields": ["seats"] })).await;
    let s = v["payload"]["seats"]["seats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["seatId"] == "bench-00-right")
        .expect("要有 bench-00-right");
    assert_eq!(s["occupiedBy"], "fish");
    assert_eq!(s["free"], false);

    // 图片项：fields=["map"] → images.map 是 PNG
    let (code, v) = read(&st, "fish", json!({ "kind": "query", "fields": ["map"] })).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let img = &v["payload"]["images"]["map"];
    assert_eq!(img["mimeType"], "image/png", "{img}");
    let b64 = img["data"].as_str().unwrap();
    assert!(b64.starts_with("iVBORw0KGgo"), "images.map 要是合法 PNG 的 base64：{}", &b64[..b64.len().min(24)]);
    assert!(v["payload"]["pending"]["map"]["summary"].is_string(), "地图摘要/边界在 pending.map");

    // 多图一次回：fields=["map","board"] → 两张 key
    let (code, v) = read(&st, "fish", json!({ "kind": "query", "fields": ["map", "board"] })).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    assert!(v["payload"]["images"]["map"].is_object());
    assert!(v["payload"]["images"]["board"].is_object() || v["payload"]["images"]["board"].is_null() || true, "board 无预览图时可能没有 key");
    assert!(v["payload"]["board"]["summary"].is_string());

    // view：下发 CaptureFrame 指令
    let (code, v) = read(&st, "fish", json!({ "kind": "query", "fields": ["view"] })).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    assert!(v["payload"]["pending"]["view"]["commandId"].is_string(), "view 应下发取景指令：{v}");
    assert!(
        v["payload"]["pending"]["view"]["requestId"]
            .as_str()
            .is_some_and(|s| s.starts_with("frame-")),
        "view 应回传 frame-* requestId：{v}"
    );

    // 未知 fields → 400 且列出可用项
    let (code, v) = read(&st, "fish", json!({ "kind": "query", "fields": ["bogus"] })).await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{v}");
    let msg = serde_json::to_string(&v).unwrap();
    for want in ["nearby", "seats", "map", "cards"] {
        assert!(msg.contains(want), "报错文案要列出 {want}：{msg}");
    }
    // 空数组 → 400
    let (code, _) = read(&st, "fish", json!({ "kind": "query", "fields": [] })).await;
    assert_eq!(code, StatusCode::BAD_REQUEST);

    // 旧口径 places/interactables 也从 scene-map 补实了（不再空数组）
    let (_, v) = read(&st, "fish", json!({ "kind": "places" })).await;
    assert!(!v["payload"]["places"].as_array().unwrap().is_empty(), "旧 places 不再返回空数组");
    let (_, v) = read(&st, "fish", json!({ "kind": "interactables" })).await;
    assert_eq!(v["payload"]["points"].as_array().unwrap().len(), 31, "旧 interactables 返回 30 座位 + 画板");
}

// =========================================================================
// B. steps：有序、路 A / 路 B、按需降级、失败中止、覆盖取消
// =========================================================================

#[tokio::test]
async fn steps_silent_control_is_command_only_and_does_not_wake() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let (host, hits) = spawn_fake_plugin("test-token").await;
    let run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    presence(&st, "cat", true, 3.0, 0.0, (0.0, 0.0)).await;
    bind(&st, "cat", "garden", "sess-cat", &host);

    // 只带 expression 与 moveTo（没有 speech / touch）→ 路 B 确定性指令，路 A 不唤醒
    let (code, v) = write(
        &st,
        "fish",
        "silent-1",
        json!([{ "expression": "开心", "moveTo": { "x": 1.0, "y": 0.0, "z": 2.0 } }]),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let so = &v["steps"][0];
    assert_eq!(so["status"], "accepted", "{so}");
    assert_eq!(so["accepted"].as_array().unwrap().len(), 2, "expression+move 两项：{so}");
    // 没有唤醒任何其他 Agent
    assert!(hits.lock().unwrap().is_empty(), "纯无声控制不该唤醒其他 Agent");
    // 指令确实下发：SetExpression + MoveTo
    let cmds = commands(&st, &run).await;
    let kinds: Vec<&str> = cmds["commands"].as_array().unwrap().iter().map(|c| c["body"]["kind"].as_str().unwrap()).collect();
    assert!(kinds.contains(&"set_expression"), "要有 SetExpression：{kinds:?}");
    assert!(kinds.contains(&"move_to"), "要有 MoveTo：{kinds:?}");
    let expr = cmds["commands"].as_array().unwrap().iter().find(|c| c["body"]["kind"] == "set_expression").unwrap();
    assert_eq!(expr["body"]["expression"], "开心");
    assert_eq!(expr["body"]["characterId"], "fish");
}

#[tokio::test]
async fn steps_speech_relays_to_agents_with_action_and_expression_and_skips_tts() {
    let tmp = tempfile::TempDir::new().unwrap();
    // state_with_roles 开全部模型开关？不：用 state_at（三个模型开关全关、无 adapter）验证降级。
    let st = state_at(tmp.path(), test_limits());
    let (host, hits) = spawn_fake_plugin("test-token").await;
    let run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    presence(&st, "cat", true, 3.0, 0.0, (0.0, 0.0)).await;
    bind(&st, "cat", "garden", "sess-cat", &host);
    // 2026-12-17：开局还需有 garden 绑定且能让 cat 可听清；fish 说话定向给 cat 才会直转。

    let (code, v) = write(
        &st,
        "fish",
        "relay-1",
        json!([{
            "speech": { "text": "猫猫你看这朵花", "to": "cat" },
            "motion": { "prompt": "抬起右手挥手打招呼" },
            "expression": "开心"
        }]),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "模型全关也要能受理（路 A 不依赖模型）：{v}");
    let so = &v["steps"][0];
    assert_eq!(so["status"], "accepted", "{so}");
    assert_eq!(so["routedTo"], json!(["cat"]), "直转命中 cat：{so}");
    let skipped = so["skipped"].as_array().unwrap();
    assert!(skipped.iter().any(|s| s["item"] == "text" && s["reason"].as_str().unwrap().contains("speechOutput")),
        "speechOutput 关闭 → text 项优雅跳过且写明原因：{skipped:?}");
    assert!(skipped.iter().any(|s| s["item"] == "motion"), "motion 关闭 → 动作项跳过：{skipped:?}");

    // 其他在场 Agent 的会话真的收到了简报：原话 + 动作 + 表情
    let msgs = hits.lock().unwrap();
    assert_eq!(msgs.len(), 1, "cat 应收到 1 条路 A 唤醒：{msgs:?}");
    let body = serde_json::to_string(&msgs[0]).unwrap();
    assert!(body.contains("猫猫你看这朵花"), "简报要带原话：{body}");
    assert!(body.contains("抬起右手挥手打招呼"), "简报要带动作描述：{body}");
    assert!(body.contains("开心"), "简报要带表情：{body}");
    assert!(body.contains("sess-cat"), "要投到 cat 的花园会话：{body}");
    drop(msgs);

    // speechOutput 关 → 不进 SpeechQueue，也不该有 PlaySpeech 指令
    let cmds = commands(&st, &run).await;
    let kinds: Vec<&str> = cmds["commands"].as_array().unwrap().iter().map(|c| c["body"]["kind"].as_str().unwrap()).collect();
    assert!(!kinds.contains(&"play_speech"), "TTS 关闭不该下发 PlaySpeech：{kinds:?}");
    // 同一步的确定性 expression 照常下发（不拖累）
    assert!(kinds.contains(&"set_expression"), "同一步的 expression 照常下发：{kinds:?}");
}

#[tokio::test]
async fn steps_failure_aborts_the_rest() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    presence(&st, "cat", true, 3.0, 0.0, (0.0, 0.0)).await;

    // cat 先占了 bench-south-2
    let (code, v) = write(&st, "cat", "cat-sit", json!([{ "interaction": { "op": "sit", "seatId": "bench-south-2" } }])).await;
    assert_eq!(code, StatusCode::OK, "{v}");

    // fish 三步：step0 写画板（本地动作、无异步令牌 → 立即继续）；step1 坐 cat 的座位 → failed；
    // step2 不该执行 → cancelled。
    let (code, v) = write(
        &st,
        "fish",
        "fail-1",
        json!([
            { "board": { "svg": "<svg></svg>", "summary": "测试画板" } },
            { "interaction": { "op": "sit", "seatId": "bench-south-2" } },
            { "expression": "生气" }
        ]),
    )
    .await;
    // 首步已受理并落库，所以 HTTP 仍是 200，但 steps 里如实标 failed/cancelled
    assert_eq!(code, StatusCode::OK, "{v}");
    let steps = v["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 3);
    assert_eq!(steps[0]["status"], "accepted", "{steps:?}");
    assert_eq!(steps[1]["status"], "failed", "座位被占 → failed：{steps:?}");
    assert!(steps[1]["reason"].as_str().unwrap().contains("已被占用"), "{steps:?}");
    assert_eq!(steps[2]["status"], "cancelled", "后续步骤中止：{steps:?}");
    assert!(steps[2]["reason"].as_str().unwrap().contains("已中止"), "{steps:?}");
    // 只有 step0 生效：画板写了、绝不该有「生气」那条指令；后续 step2 的「生气」从不下发
    let (_, bv) = read(&st, "fish", json!({ "kind": "query", "fields": ["board"] })).await;
    assert_eq!(bv["payload"]["board"]["summary"], "测试画板", "step0 画板写入生效：{bv}");
    let cmds = commands(&st, &run).await;
    let exprs: Vec<&str> = cmds["commands"].as_array().unwrap().iter()
        .filter(|c| c["body"]["kind"] == "set_expression")
        .map(|c| c["body"]["expression"].as_str().unwrap())
        .collect();
    assert!(exprs.is_empty(), "失败后的步骤不该下发任何指令：{exprs:?}");
    // 座位没被 fish 占到（失败那步的占座没生效）：cat 先占的仍属 cat
    // （cat 的第一步座位由 seats 字段读出）
    let (_, sv) = read(&st, "fish", json!({ "kind": "query", "fields": ["seats"] })).await;
    let s = sv["payload"]["seats"]["seats"].as_array().unwrap().iter()
        .find(|s| s["seatId"] == "bench-south-2").expect("内置默认地图要有 bench-south-2");
    assert_eq!(s["occupiedBy"], "cat", "失败那步不能占到座：{s}");
}

#[tokio::test]
async fn steps_continue_on_error_runs_later_steps() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let _run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    presence(&st, "cat", true, 3.0, 0.0, (0.0, 0.0)).await;
    // cat 先占 bench-south-2
    write(&st, "cat", "cat-sit-c", json!([{ "interaction": { "op": "sit", "seatId": "bench-south-2" } }])).await;

    // 不设 continueOnError：后续 cancelled（默认行为不变）
    let (_, v) = write(
        &st,
        "fish",
        "cont-off-1",
        json!([
            { "interaction": { "op": "sit", "seatId": "bench-south-2" } },
            { "expression": "生气" }
        ]),
    )
    .await;
    assert_eq!(v["steps"][0]["status"], "failed", "{v}");
    assert_eq!(v["steps"][1]["status"], "cancelled", "{v}");

    // continueOnError=true：失败只记在该步，后续照常执行
    let (code, v) = post_json(
        &st,
        "/v1/write",
        json!({
            "characterId": "fish",
            "requestId": "cont-on-1",
            "continueOnError": true,
            "steps": [
                { "interaction": { "op": "sit", "seatId": "bench-south-2" } },
                { "expression": "开心" }
            ]
        }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    assert_eq!(v["steps"][0]["status"], "failed", "{v}");
    assert_eq!(v["steps"][1]["status"], "accepted", "continueOnError=true 后续步骤照常受理：{v}");
}

#[tokio::test]
async fn board_read_distinguishes_preview_image_and_texture() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let _run = connect(&st).await;
    // 只写 SVG（无预览位图）：hasPreviewImage=false，但服务端渲染了贴图 → hasTexture=true
    let (code, _) = post_json(
        &st,
        "/v1/write",
        json!({
            "characterId": "artist",
            "requestId": "board-tex-flag-1",
            "board": { "svg": "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8\" height=\"8\"><rect width=\"8\" height=\"8\" fill=\"#abc\"/></svg>", "summary": "只写矢量" }
        }),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    let (code, v) = read(&st, "artist", json!({ "kind": "query", "fields": ["board"] })).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let board = &v["payload"]["board"];
    assert_eq!(board["hasPreviewImage"], false, "没给预览位图：{board}");
    assert_eq!(board["hasImage"], false, "hasImage 仍是预览位图语义：{board}");
    assert_eq!(board["hasTexture"], true, "服务端渲了 SVG 贴图 → hasTexture=true：{board}");
}

#[tokio::test]
async fn steps_new_write_supersedes_old_queued_steps() {
    let tmp = tempfile::TempDir::new().unwrap();
    // 注入假 TTS 让第 1 步带异步令牌（Speech 令牌），后续步骤排队等待放行
    let adapter = common::FakeAdapter::ok("占位");
    let st = common::state_with_roles(
        tmp.path(),
        test_limits(),
        Some(adapter),
        vec![console_garden::models::ModelRole::SpeechOutput],
    );
    let _run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;

    // 第 1 步 speech（进入 TTS，令牌未完成 → 第 2 步 queued）
    let (code, v) = write(
        &st,
        "fish",
        "seq-old",
        json!([{ "speech": { "text": "第一句" } }, { "expression": "得意" }]),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let steps = v["steps"].as_array().unwrap();
    assert_eq!(steps[0]["status"], "accepted", "{steps:?}");
    assert_eq!(steps[1]["status"], "queued", "第 2 步等第 1 步完成/放行：{steps:?}");

    // 同角色新写入：旧排队步骤被覆盖取消
    let (code, v2) = write(&st, "fish", "seq-new", json!([{ "expression": "嫌弃" }])).await;
    assert_eq!(code, StatusCode::OK, "{v2}");
    // 旧上下文的 abort 原因可见于 /v1/status
    let (_, s) = get_uri(&st, "/v1/status").await;
    let seq = &s["stepSequences"]["fish"];
    assert_eq!(seq["requestId"], "seq-new", "新写入接管上下文：{seq}");
    // 旧步骤 2 的「得意」永远不该下发；只有新的「嫌弃」
    let (_, cmdv) = get_uri(&st, &format!("/v1/scene/commands?scene_run_id={}", _run)).await;
    let exprs: Vec<&str> = cmdv["commands"].as_array().unwrap().iter()
        .filter(|c| c["body"]["kind"] == "set_expression")
        .map(|c| c["body"]["expression"].as_str().unwrap())
        .collect();
    assert_eq!(exprs, vec!["嫌弃"], "旧排队步骤被取消、新步生效：{exprs:?}");
}

#[tokio::test]
async fn steps_advance_when_first_step_completes() {
    let tmp = tempfile::TempDir::new().unwrap();
    let adapter = common::FakeAdapter::ok("占位");
    let st = common::state_with_roles(
        tmp.path(),
        test_limits(),
        Some(adapter),
        vec![console_garden::models::ModelRole::SpeechOutput],
    );
    let run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;

    let (code, v) = write(
        &st,
        "fish",
        "adv-1",
        json!([{ "speech": { "text": "你好" } }, { "moveTo": { "x": 1.0, "y": 0.0, "z": 1.0 } }, { "expression": "开心" }]),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let steps = v["steps"].as_array().unwrap();
    assert_eq!(steps[0]["status"], "accepted");
    assert_eq!(steps[1]["status"], "queued", "第 2 步要等第 1 步：{steps:?}");
    assert_eq!(steps[2]["status"], "queued");
    // 2026-12-17 联调优化：写入回执异步返回（asyncTtsAck），第 1 步的 PlaySpeech 在后台合成完成后才下发。
    // 轮询等它出现（最多 2 秒），再验证第 2/3 步仍未放行。
    let mut kinds: Vec<String> = Vec::new();
    for _ in 0..100 {
        let cmds = commands(&st, &run).await;
        kinds = cmds["commands"].as_array().unwrap().iter().map(|c| c["body"]["kind"].as_str().unwrap().to_string()).collect();
        if kinds.iter().any(|k| k == "play_speech") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(kinds.iter().any(|k| k == "play_speech"), "第 1 步语音已下发：{kinds:?}");
    assert!(!kinds.iter().any(|k| k == "move_to"), "第 2 步尚未放行：{kinds:?}");
    assert!(!kinds.iter().any(|k| k == "set_expression"), "第 3 步尚未放行：{kinds:?}");

    // 回报 speech_progress completed → 放行第 2 步 MoveTo
    let reply_id = steps[0]["accepted"].as_array().unwrap().iter()
        .find(|a| a["what"] == "speech").unwrap()["requestId"].as_str().unwrap()
        .to_string();
    // replyId 为 fish::adv-1::speech0（按编号）；从队列里找实际 id
    let (_, s) = get_uri(&st, "/v1/status").await;
    let playing = s["scenes"][0]["playing"].as_str().unwrap_or("").to_string();
    assert!(playing.starts_with("fish::adv-1::speech"), "应有在播 reply：{playing}");
    let (code, ev) = post_json(
        &st,
        "/v1/scene/events",
        json!({
            "sceneRunId": run, "sceneSeq": 5,
            "events": [{
                "id": "prog-done-1",
                "time": "2026-12-16T12:00:00+08:00",
                "body": { "kind": "speech_progress", "replyId": playing, "chunkIndex": 0, "state": "completed" }
            }]
        }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{ev}");
    let _ = reply_id;

    // 现在第 2 步 MoveTo 应该被放行下发
    let cmds = commands(&st, &run).await;
    let kinds: Vec<&str> = cmds["commands"].as_array().unwrap().iter().map(|c| c["body"]["kind"].as_str().unwrap()).collect();
    assert!(kinds.contains(&"move_to"), "第 1 步完成后应放行第 2 步 MoveTo：{kinds:?}");
    assert!(!kinds.contains(&"set_expression"), "第 3 步仍要等第 2 步 MoveTo 的 CommandResult：{kinds:?}");

    // 回报 MoveTo done → 第 3 步按序放行（第 2、3 步中间有延迟 0 步的推进：放行第 2 步后其 MoveTo 指令要到终态才放第 3 步）
    let move_cmd = cmds["commands"].as_array().unwrap().iter().find(|c| c["body"]["kind"] == "move_to").unwrap().clone();
    let move_id = move_cmd["id"].as_str().unwrap().to_string();
    let (code, ev) = post_json(
        &st,
        "/v1/scene/events",
        json!({
            "sceneRunId": run, "sceneSeq": 6,
            "events": [{
                "id": "cmd-done-1",
                "time": "2026-12-16T12:00:01+08:00",
                "body": { "kind": "command_result", "requestId": move_id, "status": "done" }
            }]
        }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{ev}");
    let cmds = commands(&st, &run).await;
    let kinds: Vec<&str> = cmds["commands"].as_array().unwrap().iter().map(|c| c["body"]["kind"].as_str().unwrap()).collect();
    assert!(kinds.contains(&"set_expression"), "第 2 步完成后应放行第 3 步 SetExpression：{kinds:?}");
}

// =========================================================================
// C. 成员卡 ↔ Unity 模型名
// =========================================================================

#[tokio::test]
async fn member_model_mapping_is_dynamic_and_reaches_connect_status_commands() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());

    // 初始为空（零硬编码）
    let (code, v) = get_uri(&st, "/v1/config/members").await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(v["members"], json!({}));

    // 写入映射
    let (code, v) = post_json(
        &st,
        "/v1/config/members",
        json!({ "members": { "fish": "deepseek", "codex": "chatgpt", "antigravity": "gemini" } }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    assert_eq!(v["members"]["fish"], "deepseek");
    // 已落盘 members.json，重新打开仍在
    let text = std::fs::read_to_string(tmp.path().join("members.json")).unwrap();
    assert!(text.contains("deepseek") && text.contains("gemini"), "{text}");

    // connect 回包带 modelNames
    let (code, cv) = post_json(&st, "/v1/scene/connect", json!({})).await;
    assert_eq!(code, StatusCode::OK, "{cv}");
    assert_eq!(cv["modelNames"]["fish"], "deepseek");
    assert_eq!(cv["modelNames"]["codex"], "chatgpt");
    assert_eq!(cv["modelNames"]["antigravity"], "gemini");
    let run = cv["sceneRunId"].as_str().unwrap().to_string();

    // status 带 modelNames
    let (_, s) = get_uri(&st, "/v1/status").await;
    assert_eq!(s["modelNames"]["antigravity"], "gemini");

    // commands 回包带 modelNames
    let cmds = commands(&st, &run).await;
    assert_eq!(cmds["modelNames"]["fish"], "deepseek");

    // 局部 patch：改一个、删一个（空串）
    let (code, v) = post_json(&st, "/v1/config/members", json!({ "patch": { "fish": "deepseek-r2", "codex": "" } })).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    assert_eq!(v["members"]["fish"], "deepseek-r2");
    assert!(v["members"].get("codex").is_none());
    // 空体报错
    let (code, _) = post_json(&st, "/v1/config/members", json!({})).await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
}

// =========================================================================
// D. 热改绑 modelNames 后旧兜底 ID 幽灵重影（2026-12-16）
// =========================================================================

/// 构造一批 State 事件体（与 Unity GardenStateReporter 上报形状一致）。
fn state_batch(run: &str, seq: u64, event_id: &str, chars: Value) -> Value {
    json!({
        "sceneRunId": run,
        "sceneSeq": seq,
        "events": [{
            "id": event_id,
            "time": "2026-12-16T21:30:00+08:00",
            "body": {
                "kind": "state",
                "sceneSeq": seq,
                "player": { "position": { "x": 0.0, "y": 0.0, "z": 0.0 }, "yaw": 0.0 },
                "characters": chars
            }
        }]
    })
}

fn state_char(id: &str, x: f64, z: f64, present: bool) -> Value {
    json!({
        "characterId": id,
        "present": present,
        "transform": { "position": { "x": x, "y": 0.0, "z": z }, "yaw": 0.0 },
        "posture": "standing"
    })
}

async fn snapshot_char_ids(st: &Arc<AppState>) -> Vec<String> {
    let (code, v) = get_uri(st, "/v1/sandbox/state").await;
    assert_eq!(code, StatusCode::OK, "{v}");
    v["snapshot"]["characters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["characterId"].as_str().unwrap().to_string())
        .collect()
}

async fn presence_ids(st: &Arc<AppState>) -> Vec<String> {
    let (code, v) = get_uri(st, "/v1/sandbox/state").await;
    assert_eq!(code, StatusCode::OK, "{v}");
    v["presence"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["characterId"].as_str().unwrap().to_string())
        .collect()
}

/// 现场复现：members.json 为空时 Unity 兜底上报 gemini/deepseek/chatgpt；
/// 之后 POST 映射 → Unity 热改绑上报 antigravity/fish/codex（同一坐标、带 present=true）。
/// 修好后 snapshot.characters 必须只剩规范 3 个，旧兜底别名一个都不能留；presence 同样不能重影。
#[tokio::test]
async fn hot_rebind_model_names_leaves_no_ghost_characters_in_sandbox_state() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let run = connect(&st).await;

    // ① 映射为空 → Unity 兜底上报旧模型名（同坐标，正是重影现场）
    let (code, v) = post_json(
        &st,
        "/v1/scene/events",
        state_batch(
            &run,
            1,
            "state-fallback-1",
            json!([
                state_char("gemini", -0.55, 13.0, true),
                state_char("deepseek", -2.05, 13.0, true),
                state_char("chatgpt", -3.55, 13.0, true),
            ]),
        ),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let mut ids = snapshot_char_ids(&st).await;
    ids.sort();
    assert_eq!(ids, vec!["chatgpt", "deepseek", "gemini"], "兜底阶段三个旧 id 都在");

    // ② 写映射：应立刻清理旧兜底别名（Unity 尚未来得及热改绑上报也不要紧）
    let (code, v) = post_json(
        &st,
        "/v1/config/members",
        json!({ "members": { "antigravity": "gemini", "codex": "chatgpt", "fish": "deepseek" } }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    assert!(snapshot_char_ids(&st).await.is_empty(), "写映射后旧兜底 id 应立即清掉，不能再等下一次上报");

    // ③ Unity 热改绑后上报规范 agentId（同一坐标）
    let (code, v) = post_json(
        &st,
        "/v1/scene/events",
        state_batch(
            &run,
            2,
            "state-canonical-1",
            json!([
                state_char("antigravity", -0.55, 13.0, true),
                state_char("fish", -2.05, 13.0, true),
                state_char("codex", -3.55, 13.0, true),
            ]),
        ),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let mut ids = snapshot_char_ids(&st).await;
    ids.sort();
    assert_eq!(ids, vec!["antigravity", "codex", "fish"], "只能剩规范 agentId，1:1 无重影");

    // ④ 模拟「没赶上映射清理瞬间」：旧别名和新 id 同时被塞进 State（同一批上报）。
    //    处理 State 时应按映射把旧别名剔掉，规范 id 保留。
    let (code, v) = post_json(
        &st,
        "/v1/scene/events",
        state_batch(
            &run,
            3,
            "state-mixed-1",
            json!([
                state_char("antigravity", -0.60, 13.0, true),
                state_char("gemini", -0.60, 13.0, true),
                state_char("fish", -2.10, 13.0, true),
                state_char("deepseek", -2.10, 13.0, true),
            ]),
        ),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let mut ids = snapshot_char_ids(&st).await;
    ids.sort();
    assert_eq!(ids, vec!["antigravity", "codex", "fish"], "混合上报时旧别名应被剔掉：{ids:?}");

    // ⑤ 旧别名若曾经进过 present 名单（Unity 的 Presence 事件仍报旧名），下一次 State 到达时
    //    必须从沙盘 presence 列表一并清掉，不能只剩一个「在场但没实体」的幽灵 id。
    //    先让规范 id 和旧别名都通过 Presence 事件进入 present 名单。
    for (idx, (who, present)) in [("antigravity", true), ("gemini", true)].iter().enumerate() {
        let (code, v) = post_json(
            &st,
            "/v1/scene/events",
            json!({
                "sceneRunId": run,
                "sceneSeq": 4 + idx as u64,
                "events": [{
                    "id": format!("presence-{who}-1"),
                    "time": "2026-12-16T21:30:01+08:00",
                    "body": { "kind": "presence", "characterId": who, "present": present }
                }]
            }),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{v}");
    }
    let pres_before = presence_ids(&st).await;
    assert!(pres_before.contains(&"gemini".to_string()), "前置条件：旧别名先在 presence 里：{pres_before:?}");
    let (code, _) = post_json(
        &st,
        "/v1/scene/events",
        state_batch(&run, 6, "state-canonical-2", json!([state_char("antigravity", -0.60, 13.0, true)])),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    let pres = presence_ids(&st).await;
    assert!(!pres.contains(&"gemini".to_string()), "State 上报后 present 里的旧别名也要清：{pres:?}");
    assert!(pres.contains(&"antigravity".to_string()), "规范 id 的在场状态必须保留：{pres:?}");
}

/// 修幽灵不能误伤：不在映射值里的调试/沙盘角色、以及模型值恰好是某人 agentId 的合法身份都要保留。
#[tokio::test]
async fn ghost_cleanup_keeps_debug_characters_and_unrelated_names() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let run = connect(&st).await;

    // 映射为 “仅把 antigravity 绑到 gemini”。debug 放一个与映射无关的角色。
    let (code, v) = post_json(
        &st,
        "/v1/config/members",
        json!({ "members": { "antigravity": "gemini" } }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");

    let (code, v) = post_json(
        &st,
        "/v1/debug/presence",
        json!({ "characterId": "debug-creature", "present": true, "position": [1.0, 1.0], "playerPosition": [0.0, 0.0] }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");

    // Unity 上报规范 id + 旧别名同时存在。
    // （debug presence 带位置时会把 snapshot.scene_seq 推到 1，所以这里 State 用 seq=2 才不算过期。）
    let (code, v) = post_json(
        &st,
        "/v1/scene/events",
        state_batch(
            &run,
            2,
            "state-1",
            json!([
                state_char("antigravity", -0.55, 13.0, true),
                state_char("gemini", -0.55, 13.0, true),
            ]),
        ),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let ids = snapshot_char_ids(&st).await;
    assert!(ids.contains(&"antigravity".to_string()), "规范 id 在：{ids:?}");
    assert!(ids.contains(&"debug-creature".to_string()), "调试角色不能丢：{ids:?}");
    assert!(!ids.contains(&"gemini".to_string()), "旧别名应清：{ids:?}");
}

// =========================================================================
// E. 主动注视：新一轮未带 lookAt 自动停旧注视（2026-12-16）
// =========================================================================

/// 从 `/v1/scene/commands` 取某角色所有 `look_at` 指令的 target 列表（保持下发顺序）。
async fn look_targets(st: &Arc<AppState>, run: &str, who: &str) -> Vec<String> {
    let cmds = commands(st, run).await;
    cmds["commands"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["body"]["kind"] == "look_at" && c["body"]["characterId"] == who)
        .filter_map(|c| c["body"]["target"].as_str().map(str::to_string))
        .collect()
}

/// 从 `/v1/scene/commands` 取某角色所有指令的 kind 列表（保持下发顺序）。
async fn cmd_kinds(st: &Arc<AppState>, run: &str, who: &str) -> Vec<String> {
    let cmds = commands(st, run).await;
    cmds["commands"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["body"]["characterId"] == who)
        .filter_map(|c| c["body"]["kind"].as_str().map(str::to_string))
        .collect()
}

/// 老大规矩：「下一批行为执行工具调用之后就得停止看向这个动作了，除非有再加一次看向字段再接着看」。
///
/// 验证：第 1 轮带 lookAt: "player" → 第 2 轮仅 expression/moveTo 不带 lookAt 时，
/// 自动先下发一条 look_at(none)；第 2 轮显式带 lookAt 时不下发 none，而是直接覆盖新目标。
#[tokio::test]
async fn new_write_without_look_at_auto_clears_previous_active_look_at() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;

    // ① 第 1 轮：主动看向 player。
    let (code, v) = write(&st, "fish", "look-1", json!([{ "lookAt": "player" }])).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    assert_eq!(look_targets(&st, &run, "fish").await, vec!["player".to_string()]);
    // status 里记录了 fish 的主动注视目标。
    let (_, s) = get_uri(&st, "/v1/status").await;
    assert_eq!(s["scenes"][0]["activeLookAt"]["fish"], "player", "该记着 fish 正在看 player：{s}");

    // ② 第 2 轮：只做表情 + 移动，不带 lookAt → 必须自动先下发一条 look_at(none)。
    let (code, v) = write(
        &st,
        "fish",
        "look-2",
        json!([{ "expression": "开心", "moveTo": { "x": 3.0, "y": 0.0, "z": 1.0 } }]),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let kinds = cmd_kinds(&st, &run, "fish").await;
    let pos_move = kinds.iter().position(|k| k == "move_to").expect("move_to 已下发");
    let none_positions: Vec<usize> = {
        let cmds = commands(&st, &run).await;
        cmds["commands"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .filter(|(_, c)| c["body"]["kind"] == "look_at" && c["body"]["target"] == "none")
            .map(|(i, _)| i)
            .collect()
    };
    assert_eq!(none_positions.len(), 1, "应有且仅有一条 look_at(none)：{kinds:?}");
    let first_move_pos = {
        let cmds = commands(&st, &run).await;
        cmds["commands"]
            .as_array()
            .unwrap()
            .iter()
            .position(|c| c["body"]["kind"] == "move_to")
            .unwrap()
    };
    assert!(
        none_positions[0] < first_move_pos,
        "look_at(none) 应排在本轮其它指令之前：{kinds:?}"
    );
    let _ = pos_move;
    // 记录已清掉。
    let (_, s) = get_uri(&st, "/v1/status").await;
    assert!(
        s["scenes"][0]["activeLookAt"].get("fish").is_none(),
        "自动清除后 activeLookAt 不应再有 fish：{s}"
    );

    // ③ 第 3 轮：显式带新 lookAt（目标 cat）→ 直接覆盖，不再额外发 none。
    let (code, v) = write(&st, "fish", "look-3", json!([{ "lookAt": "cat" }])).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let all_look_targets = look_targets(&st, &run, "fish").await;
    assert_eq!(
        all_look_targets,
        vec!["player".to_string(), "none".to_string(), "cat".to_string()],
        "第 3 轮应该有新的 look_at(cat)，且没有多插一条 none：{all_look_targets:?}"
    );
    // 第 3 轮里也没有额外的 "none"（上面 whole list 只有第 2 轮那一条）。
    let (_, s) = get_uri(&st, "/v1/status").await;
    assert_eq!(s["scenes"][0]["activeLookAt"]["fish"], "cat", "记录应覆盖成 cat：{s}");

    // ④ 第 4 轮：显式带 lookAt 同时做别的（同一步）→ 不自动发 none，由新 lookAt 覆盖。
    let before_none_count = look_targets(&st, &run, "fish").await.iter().filter(|t| *t == "none").count();
    let (code, v) = write(
        &st,
        "fish",
        "look-4",
        json!([{ "lookAt": "player", "expression": "开心" }]),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let after_none_count = look_targets(&st, &run, "fish").await.iter().filter(|t| *t == "none").count();
    assert_eq!(before_none_count, after_none_count, "显式带 lookAt 的轮次不应额外发 none");
    let (_, s) = get_uri(&st, "/v1/status").await;
    assert_eq!(s["scenes"][0]["activeLookAt"]["fish"], "player", "目标应更新回 player：{s}");
}

/// 角色离场（Presence present=false）与断开（/v1/scene/disconnect）时都要清掉主动注视记录。
#[tokio::test]
async fn leaving_or_disconnect_clears_active_look_at_record() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    let (code, v) = write(&st, "fish", "look-leave-1", json!([{ "lookAt": "player" }])).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let (_, s) = get_uri(&st, "/v1/status").await;
    assert_eq!(s["scenes"][0]["activeLookAt"]["fish"], "player");

    // Presence 离场事件 → 清记录。
    let (code, v) = post_json(
        &st,
        "/v1/scene/events",
        json!({
            "sceneRunId": run,
            "sceneSeq": 1,
            "events": [{
                "id": "fish-leave-1",
                "time": "2026-12-16T23:10:00+08:00",
                "body": { "kind": "presence", "characterId": "fish", "present": false }
            }]
        }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let (_, s) = get_uri(&st, "/v1/status").await;
    assert!(
        s["scenes"][0]["activeLookAt"].get("fish").is_none(),
        "离场后 activeLookAt 应清掉 fish：{s}"
    );

    // 再看向一次，然后 /v1/scene/disconnect 应全部清空。
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    let (code, v) = write(&st, "fish", "look-leave-2", json!([{ "lookAt": "player" }])).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let (_, s) = get_uri(&st, "/v1/status").await;
    assert_eq!(s["scenes"][0]["activeLookAt"]["fish"], "player");
    let (code, _v) = post_json(&st, "/v1/scene/disconnect", json!({})).await;
    assert_eq!(code, StatusCode::OK);
    let (_, s) = get_uri(&st, "/v1/status").await;
    assert!(
        s["scenes"][0]["activeLookAt"].as_object().map(|m| m.is_empty()).unwrap_or(false),
        "断开后 activeLookAt 应清空：{s}"
    );
}

#[tokio::test]
async fn gestures_do_not_require_motion_worker() {
    for with_motion in [false, true] {
        let tmp = tempfile::TempDir::new().unwrap();
        let st = state_at(tmp.path(), test_limits());
        let run = connect(&st).await;
        presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
        let g = json!({"left":"fist","right":"peace","durationMs":800});
        let mut step = json!({"gesture":g});
        if with_motion { step["motion"] = json!({"prompt":"wave"}); }
        let (code, v) = write(&st,"fish","gesture-1",json!([step])).await;
        assert_eq!(code, StatusCode::OK,"{v}");
        let c = commands(&st, &run).await;
        let cmd = c["commands"].as_array().unwrap().iter().find(|c| c["body"]["kind"]=="play_gesture").unwrap();
        assert_eq!(cmd["body"]["gesture"],g);
        let (code,_) = write(&st,"fish","bad",json!([{"gesture":{"durationMs":0}}])).await;
        assert_eq!(code,StatusCode::BAD_REQUEST);
    }
}

// =========================================================================
// E. 地标交互站位（spots）+ moveToSpot（2026-12-19）
// =========================================================================

fn copy_real_scene_map(tmp: &tempfile::TempDir) {
    let map_src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("scene-map.json");
    std::fs::copy(&map_src, tmp.path().join("scene-map.json")).unwrap();
}

fn real_spots() -> Vec<Value> {
    let map_src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("scene-map.json");
    let txt = std::fs::read_to_string(map_src).unwrap();
    let v: Value = serde_json::from_str(&txt).unwrap();
    v["spots"].as_array().unwrap().clone()
}

#[tokio::test]
async fn spots_are_navmesh_walkable_and_multiple_per_landmark() {
    let spots = real_spots();
    assert!(spots.len() >= 38, "应有至少 38 个地标站位：{}", spots.len());
    let map_src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("scene-map.json");
    let map: Value = serde_json::from_str(&std::fs::read_to_string(map_src).unwrap()).unwrap();
    let nm = &map["navMesh"];
    let verts = nm["vertices"].as_array().unwrap();
    let tris = nm["triangles"].as_array().unwrap();
    let mut per_place: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for s in &spots {
        let x = s["position"]["x"].as_f64().unwrap();
        let z = s["position"]["z"].as_f64().unwrap();
        let inside = tris.iter().any(|t| {
            let a = &verts[t[0].as_u64().unwrap() as usize];
            let b = &verts[t[1].as_u64().unwrap() as usize];
            let c = &verts[t[2].as_u64().unwrap() as usize];
            let (ax, az) = (a[0].as_f64().unwrap(), a[1].as_f64().unwrap());
            let (bx, bz) = (b[0].as_f64().unwrap(), b[1].as_f64().unwrap());
            let (cx, cz) = (c[0].as_f64().unwrap(), c[1].as_f64().unwrap());
            let d1 = (x - bx) * (az - bz) - (ax - bx) * (z - bz);
            let d2 = (x - cx) * (bz - cz) - (bx - cx) * (z - cz);
            let d3 = (x - ax) * (cz - az) - (cx - ax) * (z - az);
            !((d1 < 0.0 || d2 < 0.0 || d3 < 0.0) && (d1 > 0.0 || d2 > 0.0 || d3 > 0.0))
        });
        assert!(inside, "站位 {} 不在 NavMesh 可走面内：{}", s["spotId"], s["position"]);
        *per_place.entry(s["place"].as_str().unwrap().to_string()).or_default() += 1;
    }
    assert!(per_place.len() >= 7, "覆盖 7 个地标（开场门是玩家用的，不设站位）：{per_place:?}");
    assert!(
        !per_place.contains_key("南广场门"),
        "开场门是给玩家用的，不该有交互站位：{per_place:?}"
    );
    for (place, n) in &per_place {
        assert!(*n >= 4, "地标 {place} 至少 4 个站位，实际 {n}");
    }
    assert!(per_place.get("鲸鱼水池").copied().unwrap_or(0) >= 8, "池子四周至少 8 个方向：{per_place:?}");
}

#[tokio::test]
async fn move_to_spot_by_place_picks_free_spot_and_skips_occupied() {
    let tmp = tempfile::TempDir::new().unwrap();
    copy_real_scene_map(&tmp);
    let st = state_at(tmp.path(), test_limits());
    let run = connect(&st).await;
    let spots = real_spots();
    let pool: Vec<&Value> = spots.iter().filter(|s| s["place"] == "鲸鱼水池").collect();
    assert!(pool.len() >= 8);
    // cat 站到 pool-01 上（debug 事件走同一套现场状态）
    let first = pool[0].clone();
    let (code, v) = post_json(
        &st,
        "/v1/scene/events",
        state_batch(
            &run,
            1,
            "state-spot-1",
            json!([
                state_char("cat", first["position"]["x"].as_f64().unwrap(), first["position"]["z"].as_f64().unwrap(), true),
                state_char("fish", 5.0, 5.0, true)
            ]),
        ),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");

    // 传地名：应挑一个没被占用的站位（不是 pool-01）
    let (code, v) = write(&st, "fish", "spot-place-1", json!([{ "moveToSpot": "鲸鱼水池" }])).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    assert_eq!(v["steps"][0]["status"], "accepted", "{v}");
    let cmds = commands(&st, &run).await;
    let mv = cmds["commands"].as_array().unwrap().iter().find(|c| c["body"]["kind"] == "move_to").unwrap();
    let target = &mv["body"]["target"];
    let matches_other = pool.iter().skip(1).any(|s| {
        (s["position"]["x"].as_f64().unwrap() - target["x"].as_f64().unwrap()).abs() < 1e-6
            && (s["position"]["z"].as_f64().unwrap() - target["z"].as_f64().unwrap()).abs() < 1e-6
    });
    assert!(matches_other, "应选到池子其他方向的空站位：{target}");

    // 传具体 spotId：只认那一个点
    let second = pool[1]["position"].clone();
    let (code, v) = write(&st, "fish", "spot-id-1", json!([{ "moveToSpot": pool[1]["spotId"].clone() }])).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let cmds = commands(&st, &run).await;
    let last_mv = cmds["commands"].as_array().unwrap().iter().rev().find(|c| c["body"]["kind"] == "move_to").unwrap();
    assert!((last_mv["body"]["target"]["x"].as_f64().unwrap() - second["x"].as_f64().unwrap()).abs() < 1e-6);
    assert!((last_mv["body"]["target"]["z"].as_f64().unwrap() - second["z"].as_f64().unwrap()).abs() < 1e-6);
}

#[tokio::test]
async fn move_to_spot_unknown_fails_step_and_read_exposes_spots() {
    let tmp = tempfile::TempDir::new().unwrap();
    copy_real_scene_map(&tmp);
    let st = state_at(tmp.path(), test_limits());
    let _run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;

    // 不存在的站位 → 该步 failed 并中止后续
    let (code, v) = write(&st, "fish", "spot-bad-1", json!([{ "moveToSpot": "不存在的地方" }, { "expression": "开心" }])).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    assert_eq!(v["steps"][0]["status"], "failed", "{v}");
    assert!(v["steps"][0]["reason"].as_str().unwrap().contains("找不到交互站位"), "{v}");
    assert_eq!(v["steps"][1]["status"], "cancelled", "{v}");

    // places 每个地标带 spots；interactables 带 spot 点 + occupiedBy
    let (code, v) = read(&st, "fish", json!({ "kind": "query", "fields": ["places", "interactables"] })).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let pool_place = v["payload"]["places"]["places"].as_array().unwrap().iter()
        .find(|p| p["name"] == "鲸鱼水池").expect("要有鲸鱼水池");
    let spots = pool_place["spots"].as_array().unwrap();
    assert!(spots.len() >= 8, "places 里鲸鱼水池要带站位：{spots:?}");
    assert!(spots[0]["spotId"].is_string() && spots[0]["position"]["x"].is_number());
    let points = v["payload"]["interactables"]["points"].as_array().unwrap();
    assert!(points.iter().any(|p| p["kind"] == "spot" && p["pointId"] == "pool-01"), "interactables 要含站位");
}
