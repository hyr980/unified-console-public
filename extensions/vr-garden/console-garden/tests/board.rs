//! 画板（`ReadQuery::Board` / `WriteRequest.board`）—— 块 4 前置补齐。
//!
//! # 为什么要有这组测试
//!
//! 蓝图 §三.4 要求 `garden_read(board)` **当轮直接出图 + SVG 源码**。
//! 块 3 做完时这条是缺口：花园侧 `ReadQuery` 只有 `Nearby/History/Places/
//! Interactables/OtherView`，根本没有 `Board`。这里补上并钉死三条判据。
//!
//! # 判据设计（必须是"只有真做对才绿"）
//!
//! 1. **没画过 = 明确空态**，不是一个空 svg。空 svg 会让 AI 以为板上真有一张空白画。
//! 2. **写完能读回，且三样都在**：summary / svg / image{data,mimeType}。
//!    少任何一样，"当轮直出图"就落空（缺 image 就没有 image 块；缺 svg 就丢了可编辑正本）。
//! 3. **只写 svg 时要如实清空图**，不能留着上一张旧图 ——
//!    svg 变了而图还是旧的，读的人会看到对不上的两张画，比没有图糟糕。
//!
//! ⚠️ 还有一条**反向判据**（最容易漏）：`image` 只给一半（有 data 没 mimeType）
//!    必须被拒（400），不能猜。半张图拼进 MCP `image` 块会让宿主渲染失败。

mod common;

use axum::http::StatusCode;
use serde_json::{json, Value};

use common::*;

/// 读画板（`POST /v1/read`，`ReadQuery` 用 `kind` 做 tag）。
async fn read_board(st: &std::sync::Arc<console_garden::http::AppState>, who: &str) -> Value {
    let (status, v) = post_json(
        st,
        "/v1/read",
        json!({ "characterId": who, "query": { "kind": "board" } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "读画板应 200：{v}");
    v
}

/// 写画板（`POST /v1/write`）。返回状态码 + 回包。
async fn write_board(
    st: &std::sync::Arc<console_garden::http::AppState>,
    who: &str,
    body: Value,
) -> (StatusCode, Value) {
    let mut req = body;
    if let Some(o) = req.as_object_mut() {
        o.insert("characterId".into(), json!(who));
    }
    post_json(st, "/v1/write", req).await
}

/// 一段能当 SVG 用的小图（内容不重要，判据是"能原样读回"）。
// ⚠️ 用 `r##"..."##` 而不是 `r#"..."#`：SVG 里有 `fill="#abc"`，
//    `"#` 会让 `r#"…"#` 提前结束（我第一次就写成那样，编译报在字符串末尾）。
const SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#abc"/></svg>"##;

/// 1x1 PNG 的 base64（真的是图，`push_b64` 那侧会校验得像图才收）。
const PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

/// 没画过 ⇒ 明确空态（`image` 为空、`svg` 为空、summary 里说清楚"还是空的"）。
#[tokio::test]
async fn empty_board_returns_explicit_empty_state_not_a_blank_svg() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let _run = connect(&st).await;

    let body = read_board(&st, "artist").await;
    // ⚠️ 读回包**没有 `ok` 字段**（成功由 HTTP 200 表达，read_board 里已经断言过了）。
    //    第一版我写成 `body["ok"] == true`，必然扑空 —— 那是测试错了。
    assert_eq!(
        body["sceneSeq"], 0,
        "新实例没有场景事件，seq 应为 0：{body}"
    );

    let payload = &body["payload"];
    // ⚠️ 实际形状是**扁平**的：`{"payload":{"result":"board","summary":...,"svg":...}}`，
    //    `result` 标类型，其余字段平铺（不是 `payload.board.{...}`）。
    //    我第一版按 externally-tagged 的嵌套结构写，全部断言都扑空 —— 那是测试错了，不是实现错。
    assert_eq!(
        payload["result"], "board",
        "payload.result 应当是 board，实际：{payload}"
    );
    let board = payload;
    assert_eq!(
        board["svg"], "",
        "没画过时 svg 必须为空，不能编一个空画：{board}"
    );
    assert!(
        board.get("image").is_none(),
        "没画过时不该有 image（skip_serializing_if 会省略它）：{board}"
    );
    let summary = board["summary"].as_str().unwrap_or("");
    assert!(
        summary.contains("空"),
        "summary 要如实说板是空的，实际：{summary}"
    );
}

/// 写入（带图）⇒ 读回时 summary/svg/image 三样齐全，且内容原样。
#[tokio::test]
async fn board_write_then_read_returns_svg_and_image_intact() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let _run = connect(&st).await;

    let w = write_board(
        &st,
        "artist",
        json!({
            "requestId": "board-write-1",
            "board": {
                "svg": SVG,
                "summary": "画了一朵蓝色的小花",
                "image": { "data": PNG_B64, "mimeType": "image/png" }
            }
        }),
    )
    .await
    .1;
    // ⚠️ 写回包是 `{accepted, replyId}`，**没有 `ok` 字段**（成功是靠 HTTP 200 表达的）。
    //    我第一版断言 `w["ok"] == true` 必然扑空 —— 又是测试错了。
    assert!(
        w["accepted"]
            .as_array()
            .map(|a| !a.is_empty())
            .unwrap_or(false),
        "写画板应受理（回包是 {{accepted,replyId}}，没有 ok 字段）：{w}"
    );

    let body = read_board(&st, "reader").await;
    let board = &body["payload"];
    assert_eq!(board["svg"], SVG, "svg 必须原样读回：{board}");
    assert_eq!(
        board["summary"], "画了一朵蓝色的小花",
        "summary 必须原样读回：{board}"
    );
    assert_eq!(
        board["image"]["data"], PNG_B64,
        "图像 base64 必须原样读回：{board}"
    );
    assert_eq!(
        board["image"]["mimeType"], "image/png",
        "mimeType 必须原样读回：{board}"
    );
}

/// 只写 svg、不带图 ⇒ 旧图必须被**清空**，不许留着唬人。
#[tokio::test]
async fn writing_svg_without_image_clears_the_previous_image() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let _run = connect(&st).await;

    // 先写一张带图的
    write_board(
        &st,
        "artist",
        json!({
            "requestId": "bw-1",
            "board": { "svg": SVG, "summary": "第一版", "image": { "data": PNG_B64, "mimeType": "image/png" } }
        }),
    ).await;
    let first = read_board(&st, "reader").await;
    assert!(first["payload"]["image"].is_object(), "第一版应当有图");

    // 再写一版纯矢量
    write_board(
        &st,
        "artist",
        json!({
            "requestId": "bw-2",
            "board": { "svg": "<svg><circle r=\"3\"/></svg>", "summary": "第二版纯矢量" }
        }),
    )
    .await;
    let second = read_board(&st, "reader").await;
    let board = &second["payload"];
    assert_eq!(
        board["svg"], "<svg><circle r=\"3\"/></svg>",
        "新 svg 要生效"
    );
    assert!(
        board.get("image").is_none(),
        "旧图必须被清掉 —— svg 变了图还是旧的比没有图更糟：{board}"
    );
}

/// 反向判据：预览图只给一半必须被拒，不许猜。
#[tokio::test]
async fn half_image_payload_is_rejected_not_guessed() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let _run = connect(&st).await;

    // 有 data 没 mimeType
    let r = write_board(
        &st,
        "artist",
        json!({
            "requestId": "bad-1",
            "board": { "svg": SVG, "image": { "data": PNG_B64, "mimeType": "" } }
        }),
    )
    .await
    .0;
    assert_eq!(
        r,
        StatusCode::BAD_REQUEST,
        "image 只有 data 没 mimeType 必须拒绝，不能猜"
    );

    // mimeType 不是 image/*
    let r2 = write_board(
        &st,
        "artist",
        json!({
            "requestId": "bad-2",
            "board": { "svg": SVG, "image": { "data": PNG_B64, "mimeType": "audio/wav" } }
        }),
    )
    .await
    .0;
    assert_eq!(
        r2,
        StatusCode::BAD_REQUEST,
        "mimeType 必须是 image/*，音频不能冒充预览图"
    );

    // 拒了就是拒了：板上不能留下半截状态
    let body = read_board(&st, "reader").await;
    assert_eq!(
        body["payload"]["svg"], "",
        "被拒的写入不该留下任何画板内容：{body}"
    );
}

/// 画板跨重启保留（存的是库，不是内存）。
///
/// ⚠️ 这条判据对应正本 `三方拓扑正本.md:109`「控制台存原 SVG（**重启自动恢复**）」
///    与 `PC控制台代码架构.md:84`「画板恢复上次保存的内容」。
///
/// ⚠️ 怎么才算"重启"：画板按 **scene_run_id 分区**（不同花园实例各有各的板子），
///    所以「同一个花园在进程重启后再连回来」必须用**同一个 sceneRunId** 重连，
///    而不是 `connect()` 新建一个实例 —— 换实例本来就该是另一块白板。
///    （我第一版就是新建实例去读，理所当然读到空板；那是测试理解错了分区语义。）
#[tokio::test]
async fn board_survives_restart() {
    let tmp = tempfile::TempDir::new().unwrap();
    let run_id;

    // 第一次启动：写入
    {
        let st = state_at(tmp.path(), test_limits());
        run_id = connect(&st).await;
        let (status, w) = write_board(
            &st,
            "artist",
            json!({
                "requestId": "persist-1",
                "board": { "svg": SVG, "summary": "重启后应该还在" }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "写入应成功：{w}");
    }

    // 第二次启动：同一个数据目录 + 同一个 sceneRunId 重连（等价于进程重启后花园再连回来）
    {
        let st = state_at(tmp.path(), test_limits());
        let (status, v) =
            post_json(&st, "/v1/scene/connect", json!({ "sceneRunId": run_id })).await;
        assert_eq!(status, StatusCode::OK, "重连应成功：{v}");
        assert_eq!(v["resumed"], true, "应当是恢复而不是新建：{v}");

        let body = read_board(&st, "reader").await;
        let board = &body["payload"];
        assert_eq!(
            board["svg"], SVG,
            "画板应当跨重启保留（正本要求「重启自动恢复」）：{board}"
        );
        assert_eq!(board["summary"], "重启后应该还在");
    }
}

/// 写画板与写发言互不干扰（同一 requestId 去重也覆盖 board）。
#[tokio::test]
async fn board_write_uses_same_request_id_dedup_as_other_writes() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let _run = connect(&st).await;

    let req = json!({
        "requestId": "dedup-1",
        "board": { "svg": SVG, "summary": "第一次" }
    });
    write_board(&st, "artist", req.clone()).await;

    // 同一 requestId、同样内容 ⇒ 回放原回执（同一份 accepted），不再写一遍
    let (again_status, again) = write_board(&st, "artist", req).await;
    assert_eq!(
        again_status,
        StatusCode::OK,
        "重复提交同样内容应回放而不是报错：{again}"
    );
    assert!(
        again["accepted"]
            .as_array()
            .map(|a| !a.is_empty())
            .unwrap_or(false),
        "回放也要给出 accepted：{again}"
    );

    // 同一 requestId、不同内容 ⇒ 409（重试请沿用原内容）
    let conflict = write_board(
        &st,
        "artist",
        json!({ "requestId": "dedup-1", "board": { "svg": "<svg/>", "summary": "换了内容" } }),
    )
    .await
    .0;
    assert_eq!(
        conflict,
        StatusCode::CONFLICT,
        "同一 requestId 换内容必须报冲突，不能静默覆盖"
    );
}

/// `accepted` 里要能看出"这条是写画板"。
#[tokio::test]
async fn board_write_is_reported_in_accepted_actions() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let _run = connect(&st).await;

    let w = write_board(
        &st,
        "artist",
        json!({ "requestId": "acc-1", "board": { "svg": SVG } }),
    )
    .await
    .1;
    let accepted = w["accepted"].as_array().expect("要有 accepted 数组");
    assert!(
        accepted.iter().any(|a| a["what"] == "board"),
        "accepted 里应有一条 what=board：{w}"
    );
}

/// `summary` 没给时要有默认描述，不能让读的人看到空字符串。
#[tokio::test]
async fn missing_summary_falls_back_to_a_truthful_default() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let _run = connect(&st).await;

    write_board(
        &st,
        "artist",
        json!({ "requestId": "nosum-1", "board": { "svg": SVG } }),
    )
    .await;
    let body = read_board(&st, "reader").await;
    let summary = body["payload"]["summary"].as_str().unwrap_or("");
    assert!(!summary.trim().is_empty(), "摘要不能为空：{body}");
    assert!(
        summary.contains("画板"),
        "默认摘要要说明这是画板更新，实际：{summary}"
    );
}

/// 画板按 `scene_run_id` 分区 —— 不同花园实例各有各的板子。
///
/// ⚠️⚠️ 这条测试的写法本身就说明了一件事（2026-12-14 实测）：
///    读接口走 `active_scene_key(&scenes)`，**永远取最活跃的那个实例**。
///    所以"新建一个实例后读画板"读到的不是新实例的板，而是**当前活跃实例**的板。
///    这是既有设计（多实例共存时总有一个"当前"花园），不是我改出来的。
///    ⇒ 想观察"分区"这件事，只能绕开读接口直接问库，不能靠 `read_board`。
///      硬用读接口去断言"新实例看不到旧板"，测的其实是 active 选择逻辑，不是分区语义。
#[tokio::test]
async fn board_is_scoped_per_scene_run() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());

    let run1 = connect(&st).await;
    let (w_status, w_body) = write_board(
        &st,
        "artist",
        json!({ "requestId": "scoped-1", "board": { "svg": SVG, "summary": "第一个实例画的" } }),
    )
    .await;
    assert_eq!(
        w_status,
        StatusCode::OK,
        "写第一个实例的画板应成功：{w_body}"
    );

    let run2 = connect(&st).await;
    assert_ne!(run1, run2, "两次 connect 应当是不同实例");

    // 直接问库：run1 有板、run2 没有。这才是在验"分区"。
    let store = st.store.lock().expect("store 锁");
    let b1 = store.load_board(&run1).expect("查 run1 画板");
    let b2 = store.load_board(&run2).expect("查 run2 画板");
    drop(store);

    assert!(b1.is_some(), "第一个实例写过，库里应当有它的板");
    assert_eq!(b1.unwrap().1, SVG, "run1 的 svg 应原样");
    assert!(
        b2.is_none(),
        "第二个实例没写过，库里不该有它的板（分区生效）"
    );
}

/// 读画板的回包形状要能被 `console-mcp` 的 `extract_image_blocks` 认出来。
///
/// ⚠️ 这是**跨仓契约**的守门测试：`console-mcp/src/garden.rs` 的
///    `push_object` 认的是 `data` + `mimeType` 这一对名字。
///    这里断言序列化后的键名正好是它们 —— 改名会静默丢图（不报错，只是没有 image 块），
///    所以必须在花园侧钉死。
#[tokio::test]
async fn board_payload_uses_the_field_names_console_mcp_expects() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let _run = connect(&st).await;

    write_board(
        &st,
        "artist",
        json!({
            "requestId": "shape-1",
            "board": { "svg": SVG, "image": { "data": PNG_B64, "mimeType": "image/png" } }
        }),
    )
    .await;
    let body: Value = read_board(&st, "reader").await;
    let image = &body["payload"]["image"];

    assert!(
        image.get("data").map(Value::is_string).unwrap_or(false),
        "image.data 必须是字符串（console-mcp 按这个名字取）：{image}"
    );
    assert!(
        image.get("mimeType").map(Value::is_string).unwrap_or(false),
        "image.mimeType 必须是字符串（console-mcp 按这个名字取）：{image}"
    );
    // 顺带确认没多出会误导的名字
    assert!(
        image.get("base64").is_none(),
        "别同时给 base64 和 data 两份，容易漂：{image}"
    );
}

// ---------------------------------------------------------------------------
// 2026-12-19 画板 SVG → PNG 贴图（Unity NW_SVG_Board_Canvas 贴图）
// ---------------------------------------------------------------------------

/// 取一份 GET /v1/assets/{id} 的原始字节。
async fn get_asset_bytes(st: &std::sync::Arc<console_garden::http::AppState>, id: &str) -> (StatusCode, Vec<u8>) {
    use tower::util::ServiceExt;
    let mut req = axum::http::Request::builder()
        .method("GET")
        .uri(format!("/v1/assets/{id}"))
        .body(axum::body::Body::empty())
        .unwrap();
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            0,
        ))));
    let res = console_garden::http::router(st.clone()).oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 8 * 1024 * 1024)
        .await
        .expect("body")
        .to_vec();
    (status, bytes)
}

/// 写画板只给 svg ⇒ 服务端渲染 PNG 贴图资源并下发 update_board 指令。
#[tokio::test]
async fn board_write_renders_png_texture_and_emits_update_board() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let run_id = connect(&st).await;

    let (status, w) = write_board(
        &st,
        "artist",
        json!({ "requestId": "tex-1", "board": { "svg": SVG, "summary": "贴图测试" } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "写画板应成功：{w}");

    // 库里画板有 revision 与 asset_id
    let (asset_id, revision) = {
        let store = st.store.lock().expect("store 锁");
        store
            .load_board_texture(&run_id)
            .expect("查画板贴图")
            .expect("写画板后应有贴图信息")
    };
    assert_eq!(revision, 1, "首次写画板 revision 应为 1");
    assert!(!asset_id.is_empty(), "asset_id 不能为空");

    // 资源能下载到 PNG（魔数校验）
    let (gstatus, bytes) = get_asset_bytes(&st, &asset_id).await;
    assert_eq!(gstatus, StatusCode::OK, "贴图资源应可下载");
    assert_eq!(
        &bytes[..8],
        &[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'],
        "贴图资源应是 PNG"
    );

    // 指令里有 update_board
    let (cstatus, cv) = get_uri(&st, &format!("/v1/scene/commands?scene_run_id={run_id}&after=0")).await;
    assert_eq!(cstatus, StatusCode::OK, "拉指令应成功：{cv}");
    let cmds = cv["commands"].as_array().expect("commands 数组");
    let ub = cmds
        .iter()
        .find(|c| c["body"]["kind"] == "update_board")
        .expect("应有 update_board 指令");
    assert_eq!(ub["body"]["revision"], 1);
    assert_eq!(ub["body"]["assetId"], asset_id);
}

/// 第二次写画板 ⇒ revision 递增、资产 id 变化。
#[tokio::test]
async fn board_texture_revision_increments_on_each_write() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let _run = connect(&st).await;

    write_board(&st, "artist", json!({ "requestId": "r1", "board": { "svg": SVG } })).await;
    write_board(
        &st,
        "artist",
        json!({ "requestId": "r2", "board": { "svg": "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"16\" height=\"16\"><rect width=\"16\" height=\"16\" fill=\"#f00\"/></svg>" } }),
    )
    .await;

    let (a2, rev2) = {
        let store = st.store.lock().expect("store 锁");
        store.load_board_texture(&_run).unwrap().unwrap()
    };
    assert_eq!(rev2, 2, "第二次写画板 revision 应到 2");
    let (gstatus, _) = get_asset_bytes(&st, &a2).await;
    assert_eq!(gstatus, StatusCode::OK);
}

/// connect 回包带 board（进园恢复贴图）。
#[tokio::test]
async fn connect_returns_board_texture_info() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let run_id = connect(&st).await;
    write_board(&st, "artist", json!({ "requestId": "cb-1", "board": { "svg": SVG } })).await;

    let (status, v) = post_json(&st, "/v1/scene/connect", json!({ "sceneRunId": run_id })).await;
    assert_eq!(status, StatusCode::OK, "重连应成功：{v}");
    assert_eq!(v["board"]["revision"], 1, "connect 应回画板 revision：{v}");
    assert!(
        v["board"]["assetId"].as_str().map(|s| !s.is_empty()).unwrap_or(false),
        "connect 应回画板 assetId：{v}"
    );
}

/// 坏 SVG 不炸服务：画板写入仍成功，只是不产生贴图（也不发 update_board）。
/// 2026-12-19 复审修复：渲染失败时 revision 不递增、沿用旧贴图、不下发 UpdateBoard。
#[tokio::test]
async fn broken_svg_does_not_break_board_write() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let run_id = connect(&st).await;

    // 先写一张好的，确认 revision=1、有贴图
    let (status, w) = write_board(
        &st,
        "artist",
        json!({ "requestId": "good-svg-1", "board": { "svg": SVG, "summary": "好图" } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{w}");
    let (old_asset, old_rev) = {
        let store = st.store.lock().expect("store 锁");
        store.load_board_texture(&run_id).unwrap().unwrap()
    };
    assert_eq!(old_rev, 1);

    // 再写坏 SVG：画板正文保存，但贴图/revision 不动，也不下发新的 update_board
    let (status, w) = write_board(
        &st,
        "artist",
        json!({ "requestId": "bad-svg-1", "board": { "svg": "<svg not-closed", "summary": "坏图" } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "坏 SVG 也应能写入画板：{w}");

    let body = read_board(&st, "reader").await;
    assert_eq!(body["payload"]["summary"], "坏图");

    let (asset2, rev2) = {
        let store = st.store.lock().expect("store 锁");
        store.load_board_texture(&run_id).unwrap().unwrap()
    };
    assert_eq!(rev2, old_rev, "渲染失败时 revision 不该递增：{rev2} vs {old_rev}");
    assert_eq!(asset2, old_asset, "渲染失败时沿用旧贴图 asset_id");

    let (cstatus, cv) = get_uri(&st, &format!("/v1/scene/commands?scene_run_id={run_id}&after=0")).await;
    assert_eq!(cstatus, StatusCode::OK);
    let ub_count = cv["commands"].as_array().unwrap().iter()
        .filter(|c| c["body"]["kind"] == "update_board")
        .count();
    assert_eq!(ub_count, 1, "坏 SVG 不该再发 update_board（只有第一次好图那一条）：{cv}");
}

/// 2026-12-20 审查 L1：带画板的重复请求在锁外渲染前命中回执缓存直接回放，不白渲染。
#[tokio::test]
async fn duplicate_board_write_replays_without_rerendering_svg() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let _run = connect(&st).await;

    let req = json!({ "requestId": "l1-1", "board": { "svg": SVG, "summary": "第一次" } });
    let (first_status, first) = write_board(&st, "artist", req.clone()).await;
    assert_eq!(first_status, StatusCode::OK, "{first}");

    // 第二次同内容：走快路径回放，结果与第一次一致（不再新增 update_board / revision）。
    let (second_status, second) = write_board(&st, "artist", req).await;
    assert_eq!(second_status, StatusCode::OK, "{second}");
    assert_eq!(second, first, "重复请求应回放同一回执");
    let (_, rev) = {
        let store = st.store.lock().expect("store 锁");
        store.load_board_texture(&_run).unwrap().unwrap()
    };
    assert_eq!(rev, 1, "重复请求不应推进 revision");

    // 同 requestId 换内容：快路径直接 409，不触发渲染。
    let (conflict, body) = write_board(
        &st,
        "artist",
        json!({ "requestId": "l1-1", "board": { "svg": "<svg/>", "summary": "换了内容" } }),
    )
    .await;
    assert_eq!(conflict, StatusCode::CONFLICT, "{body}");
}

/// 2026-12-20 审查 L2：业务校验（牌桌动作）被拒时，画板贴图不落盘、revision 不推进。
#[tokio::test]
async fn card_rejection_does_not_leak_board_texture_or_revision() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let run_id = connect(&st).await;

    // 没发牌（牌桌没开）时出牌请求被拒；同时带画板。
    let (status, w) = write_board(
        &st,
        "artist",
        json!({
            "requestId": "l2-1",
            "board": { "svg": SVG, "summary": "应被连带拒绝" },
            "cardAction": { "op": "pass" }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "牌桌未开局应被拒：{w}");

    let tex = {
        let store = st.store.lock().expect("store 锁");
        store.load_board_texture(&run_id).expect("查画板贴图")
    };
    assert!(tex.is_none(), "业务拒绝时不应留下贴图记录：{tex:?}");
    let rev = {
        let store = st.store.lock().expect("store 锁");
        store.counter(&run_id, "board-revision").unwrap_or(0)
    };
    assert_eq!(rev, 0, "业务拒绝时 revision 不应推进");
    let (_, cv) = get_uri(&st, &format!("/v1/scene/commands?scene_run_id={run_id}&after=0")).await;
    let ub_count = cv["commands"].as_array().unwrap().iter()
        .filter(|c| c["body"]["kind"] == "update_board")
        .count();
    assert_eq!(ub_count, 0, "业务拒绝时不应下发 update_board：{cv}");
}
