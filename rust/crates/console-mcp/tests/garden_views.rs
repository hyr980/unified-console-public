//! 阶段 B：`garden_read` 的 `map` / `cards`、`garden_write` 的 `cardAction`、
//! 以及 `garden-unreachable` 的分类修正。
//!
//! 分工：
//!   · `garden_tools.rs` 验「显隐 / 转发 / 屏蔽」的**老**契约，别动它；
//!   · `garden_pool_write_tag.rs` 验 VR 来源标记的真链路；
//!   · 这个文件只验本轮新加的东西：
//!       1. `view=map` / `view=cards` 被翻成正确的 `kind` 发到花园；
//!       2. `map` 回包里的 base64 **被抽成标准 MCP `image` 块**
//!          （`Map` 的图嵌在 `payload` 里、且和 `summary`/`bounds` 是兄弟字段，
//!           不像 `board` 那样自成一块 —— 这条是守门测试，缺了就会静默丢图）；
//!       3. `cardAction` 透传形状与本地校验（play 要牌、其它 op 不许带牌）；
//!       4. 只传 `cardAction` 不能被当成空请求拒掉（`has_action` 那段踩过的坑）；
//!       5. 花园的业务 404 归 `garden-not-found`，**不是** `garden-unreachable`；
//!       6. 真·传输失败仍归 `garden-unreachable`（防止把两种错误一起改了）；
//!       7. 「已安装未启动」仍是 `garden-not-running`（上一轮修好的，别退回）。
//!
//! ## ⚠️ 为什么整个文件只有一个 `#[tokio::test]`（与 `garden_tools.rs` 同一个理由）
//!
//! `UC_EXTENSIONS_DIR` / `CONSOLE_WORKSPACE` / `GARDEN_PORT` 都是**进程级**环境变量，
//! Rust 测试默认在同一进程里多线程并发跑。拆成多个 `#[test]` 必然互相踩
//! （上一个刚把扩展根指到 A，下一个又在 B 上断言）。所以按顺序在一个函数里跑完。
//! 不同测试**文件**是不同进程，所以与别的文件互不干扰。

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use console_mcp::server::McpServer;
use console_mcp::tools::{GARDEN_READ, GARDEN_WRITE, TOOL_SCHEMA_NAME};
use console_shared::env::{LocalLayout, Ports};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio::net::TcpListener;

/// 假花园对 `/v1/read` 的回应模式。
///
/// 为什么要有这个开关而不是给每个 `kind` 写死一种行为：本轮要验的是**错误分类**
/// （404 归 not-found、5xx 归 error），那必须能对**同一个请求**制造不同状态码，
/// 否则两种分类只能靠不同 kind 分开测，读起来就不像"同一个请求的不同结局"了。
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ReadMode {
    #[default]
    Ok,
    NotFound,
    BadRequest,
    Internal,
}

#[derive(Default)]
struct Fake {
    /// 收到的请求体（`("read"|"write", body)`）。
    seen: Vec<(&'static str, Value)>,
    read_mode: ReadMode,
}

type FakeState = Arc<Mutex<Fake>>;

async fn supervisor_extensions(State(reply): State<Arc<Mutex<Value>>>) -> Json<Value> {
    Json(reply.lock().unwrap().clone())
}

/// 花园的业务错误信封（形状照 `console-garden` 的 `Envelope<ErrorPayload>`：
/// `data.code` 是稳定机器码，`data.message` 是给人看的中文）。
fn garden_error_envelope(code: &str, message: &str) -> Value {
    json!({
        "version": 1,
        "id": "err-1",
        "type": "error",
        "time": "2026-12-14T12:00:00+08:00",
        "sceneRunId": "run-1",
        "data": { "code": code, "message": message }
    })
}

/// 1×1 的 PNG（base64）：够 `sniff_image_ext` 认出来，也够断言"数据原样带上了"。
const PNG_1X1: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

fn ok_read_payload(kind: &str) -> Value {
    // 2026-12-16：合并单查询。图片统一放 payload.images.[view|map|board]，文本各段是兄弟字段。
    //   - fields=[map]        → images.map 有图
    //   - fields=[cards]      → 纯文本牌桌，不带图
    //   - fields=[nearby]     → 纯文本
    let _ = kind;
    json!({
        "sceneSeq": 23,
        "payload": {
            "result": "query",
            "nearby": { "people": [] },
            "cards": { "phase": "playing", "myHand": ["3S", "10H"], "multiplier": 2 },
            "images": {
                "map": { "data": PNG_1X1, "mimeType": "image/png" }
            }
        }
    })
}

async fn garden_read(State(st): State<FakeState>, Json(body): Json<Value>) -> Response {
    let (mode, kind) = {
        let mut g = st.lock().unwrap();
        g.seen.push(("read", body.clone()));
        let kind = body
            .get("query")
            .and_then(|q| q.get("kind"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        (g.read_mode, kind)
    };
    match mode {
        ReadMode::Ok => Json(ok_read_payload(&kind)).into_response(),
        ReadMode::NotFound => (
            StatusCode::NOT_FOUND,
            Json(garden_error_envelope(
                "not_found",
                "牌桌还没开局，先坐下再说",
            )),
        )
            .into_response(),
        ReadMode::BadRequest => (
            StatusCode::BAD_REQUEST,
            Json(garden_error_envelope(
                "bad_request",
                "请求本身不合法：缺少 characterId",
            )),
        )
            .into_response(),
        ReadMode::Internal => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(garden_error_envelope("internal", "地图渲染失败")),
        )
            .into_response(),
    }
}

async fn garden_write(State(st): State<FakeState>, Json(body): Json<Value>) -> Response {
    st.lock().unwrap().seen.push(("write", body.clone()));
    Json(json!({
        "replyId": format!("{}::{}",
            body.get("characterId").and_then(Value::as_str).unwrap_or("?"),
            body.get("requestId").and_then(Value::as_str).unwrap_or("?")),
        "accepted": [{ "requestId": "r1", "what": "card" }]
    }))
    .into_response()
}

/// 起一个假花园，返回端口。
async fn spawn_fake_garden(st: FakeState) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let app = Router::new()
        .route("/v1/read", post(garden_read))
        .route("/v1/write", post(garden_write))
        .with_state(st);
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    port
}

/// 起一个「端口明明有人在听，但收到请求就立刻断开」的 TCP 桩。
///
/// ⚠️ 为什么要专门造这种东西：要验的是 `garden-unreachable`（**传输层失败**）。
///    如果直接拿一个没人监听的端口，会命中「已安装未启动」那条友好提示
///    （`garden-not-running`），根本验不到 `garden-unreachable`。
///    而这里端口在 listen、`port_listening()` 会说 true，只是响应永远拿不到 ——
///    正好是那条分支唯一能到达的条件。
async fn spawn_hangup_server() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            if let Ok((sock, _)) = l.accept().await {
                // 立刻关掉：reqwest 拿不到任何字节，报传输层错误（status = None）。
                drop(sock);
            }
        }
    });
    port
}

/// 写一个「已安装」的扩展目录，返回扩展根。
fn install_garden(root: &std::path::Path) -> std::path::PathBuf {
    let ext = root.join("vr-garden");
    std::fs::create_dir_all(&ext).unwrap();
    std::fs::write(
        ext.join("extension.json"),
        r#"{
            "id": "vr-garden",
            "name": "《共在之境》VR 花园",
            "version": "0.1.0",
            "entry": "console-garden.exe",
            "defaultPort": 19390,
            "healthPath": "/healthz",
            "workspaceRel": "workspace",
            "dataRel": "data",
            "enabled": false,
            "autostart": false
        }"#,
    )
    .unwrap();
    root.to_path_buf()
}

async fn call(srv: &McpServer, name: &str, args: Value) -> Value {
    srv.handle_rpc(&json!({
        "jsonrpc": "2.0", "id": 9, "method": "tools/call",
        "params": { "name": name, "arguments": args }
    }))
    .await
    .unwrap()
}

/// 取 `seen` 里最后一条指定方法收到的请求体。
fn last_body(st: &FakeState, which: &str) -> Value {
    let g = st.lock().unwrap();
    g.seen
        .iter()
        .rev()
        .find(|(k, _)| *k == which)
        .map(|(_, b)| b.clone())
        .unwrap_or(Value::Null)
}

fn clear_seen(st: &FakeState) {
    st.lock().unwrap().seen.clear();
}

fn set_read_mode(st: &FakeState, mode: ReadMode) {
    st.lock().unwrap().read_mode = mode;
}

#[tokio::test]
async fn garden_map_cards_card_action_and_error_classification() {
    let tmp = TempDir::new().unwrap();

    // ---- 脚手架：假 supervisor + 假花园 + 一个「在听但不回话」的端口 ----
    let sup_reply: Arc<Mutex<Value>> =
        Arc::new(Mutex::new(json!({ "ok": true, "extensions": [] })));
    let l_ctrl = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ctrl_port = l_ctrl.local_addr().unwrap().port();
    {
        let reply = sup_reply.clone();
        let app = Router::new()
            .route("/extensions", get(supervisor_extensions))
            .with_state(reply);
        tokio::spawn(async move { axum::serve(l_ctrl, app).await.unwrap() });
    }

    let fake: FakeState = Arc::new(Mutex::new(Fake::default()));
    let garden_port = spawn_fake_garden(fake.clone()).await;
    let hangup_port = spawn_hangup_server().await;

    // 一个真的没人监听的端口（绑定拿号后立刻释放）：用来验「已安装未启动」。
    let dead_port = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().port()
    };

    let data_root = tmp.path().join("local").join("data");
    let models_root = tmp.path().join("local").join("models");
    let layout = LocalLayout::from_roots(tmp.path().to_path_buf(), data_root.clone(), models_root);
    layout.ensure_dirs().unwrap();
    let ports = Ports {
        control: ctrl_port,
        office: dead_port,
        memory: dead_port,
        bili: dead_port,
        douyin: dead_port,
        git: 0,
    };

    let ext_root = install_garden(&tmp.path().join("extensions"));
    let office_ws = tmp.path().join("office-ws");
    std::fs::create_dir_all(&office_ws).unwrap();
    std::env::remove_var("GARDEN_PORT");
    std::env::set_var("UC_EXTENSIONS_DIR", &ext_root);
    std::env::set_var("CONSOLE_WORKSPACE", &office_ws);

    // 默认：supervisor 说花园在跑、端口就是假花园。
    let running_at = |port: u16| {
        json!({
            "ok": true,
            "extensions": [{
                "id": "vr-garden",
                "installed": true,
                "running": true,
                "ready": true,
                "port": port,
                "defaultPort": 19390,
                "workspacePath": ext_root.join("vr-garden").join("workspace").to_string_lossy(),
            }]
        })
    };
    *sup_reply.lock().unwrap() = running_at(garden_port);

    let srv = McpServer::new(
        "fish".into(),
        "fish".into(),
        String::new(),
        layout.clone(),
        ports,
    );

    // =====================================================================
    // 场景 1：`view=map` / `view=cards` 被翻成正确的 kind 发到花园
    // =====================================================================
    // 2026-12-16：非花园工作区里 garden_read 不在 tools/list，经 console_tools(action=call) 调用。
    clear_seen(&fake);
    let r = call(&srv, "console_tools", json!({ "action": "call", "name": GARDEN_READ, "args": { "fields": ["map"] } })).await;
    let sc = &r["result"]["structuredContent"];
    assert_eq!(sc["ok"], true, "garden_read(fields=[map]) 应成功：{sc}");
    assert_eq!(sc["gardenRead"], json!(["map"]));
    {
        let body = last_body(&fake, "read");
        assert_eq!(
            body["query"],
            json!({ "kind": "query", "fields": ["map"] }),
            "fields 要翻成 {{kind:query, fields:[…]}}（合并单查询）：{body}"
        );
        assert_eq!(body["characterId"], "fish", "身份由 MCP 自动补");
    }

    clear_seen(&fake);
    let r = call(&srv, "console_tools", json!({ "action": "call", "name": GARDEN_READ, "args": { "fields": ["cards"] } })).await;
    let sc = &r["result"]["structuredContent"];
    assert_eq!(sc["ok"], true, "garden_read(fields=[cards]) 应成功：{sc}");
    assert_eq!(sc["gardenRead"], json!(["cards"]));
    {
        let body = last_body(&fake, "read");
        assert_eq!(
            body["query"],
            json!({ "kind": "query", "fields": ["cards"] }),
            "fields=[cards] 要原样翻成 kind=query：{body}"
        );
    }
    // 牌桌状态是纯文本 ⇒ 不带 map 就抽不到图（即使假回包里 images.map 有图也不该主动塞）
    // ⚠️ 这里不验 MCP 侧过滤（图由花园按 fields 决定返回），只验证纯文本请求时请求体正确。

    // 未知 fields 项的报错文案必须列出可用项（否则模型照着改也改不对）
    let bad = call(&srv, GARDEN_READ, json!({ "fields": ["cardz"] })).await;
    let bsc = &bad["result"]["structuredContent"];
    assert_eq!(bad["result"]["isError"], true);
    assert_eq!(bsc["code"], "bad-args");
    let msg = bsc["error"].as_str().unwrap_or("");
    for want in ["map", "cards", "board", "nearby", "seats"] {
        assert!(msg.contains(want), "未知 fields 的文案里要列出 {want}：{msg}");
    }
    // radiusM / historyLimit 透传
    clear_seen(&fake);
    let _ = call(&srv, "console_tools", json!({ "action": "call", "name": GARDEN_READ, "args": { "fields": ["history", "nearby"], "radiusM": 8, "historyLimit": 3 } })).await;
    {
        let body = last_body(&fake, "read");
        assert_eq!(body["query"]["historyLimit"], 3, "historyLimit 默认 10，这里透传 3：{body}");
        assert_eq!(body["query"]["radiusM"], 8.0);
        assert_eq!(body["query"]["fields"], json!(["history", "nearby"]));
    }

    // =====================================================================
    // 场景 2：`view=map` 的图被抽成标准 MCP `image` 块（⚠️ 本轮守门测试）
    // =====================================================================
    //
    // `Map` 的 `image` 嵌在 `payload` 里、和 `summary`/`bounds` 做兄弟 ——
    // 抽取逻辑要是只认顶层 `image`，这里就会**静默不出图**（模型只看到一行 summary，
    // 根本不知道自己没拿到地图，也就没法据此挑坐标走过去）。
    let r = call(&srv, "console_tools", json!({ "action": "call", "name": GARDEN_READ, "args": { "fields": ["map"] } })).await;
    let content = r["result"]["content"].as_array().unwrap();
    assert_eq!(
        content.len(),
        2,
        "map 带图时应是 [text, image] 两块：{content:?}"
    );
    assert_eq!(content[0]["type"], "text");
    assert_eq!(
        content[1],
        json!({ "type": "image", "data": PNG_1X1, "mimeType": "image/png" }),
        "地图的 base64 必须原样变成标准 MCP image 块"
    );
    // text 块里仍要有 summary/bounds（不识图的宿主靠它兜底）
    let text = content[0]["text"].as_str().unwrap();
    assert!(text.contains("gardenRead") && text.contains("images"), "text 块要带结构化 payload（gardenRead/images）：{text}");

    // =====================================================================
    // 场景 3：`cardAction` 透传（play 带牌）
    // =====================================================================
    clear_seen(&fake);
    let w = call(
        &srv,
        GARDEN_WRITE,
        json!({ "steps": [{ "cardAction": { "op": "play", "cards": ["3S", "10H"] } }] }),
    )
    .await;
    let wsc = &w["result"]["structuredContent"];
    assert_eq!(
        w["result"]["isError"],
        Value::Null,
        "合法出牌不该报错：{wsc}"
    );
    assert_eq!(
        wsc["ok"], true,
        "只带 cardAction 的步骤也必须是一次有效调用：{wsc}"
    );
    {
        let body = last_body(&fake, "write");
        let step0 = &body["steps"][0];
        assert_eq!(
            step0["cardAction"],
            json!({ "op": "play", "cards": ["3S", "10H"] }),
            "出牌要原样透传成 {{op:play,cards:[…]}}：{body}"
        );
        assert!(
            step0.get("speech").is_none(),
            "没给 text 就别凭空造一条 speech：{body}"
        );
    }

    // 场景 4：**只传 cardAction 的其余 op** 也不能被当成空请求拒掉
    //        （`has_action` 清单漏一项就会这样，board 踩过一次、本轮 cardAction 又差点）
    for op in ["bid", "rob", "pass_bid", "pass"] {
        clear_seen(&fake);
        let w = call(&srv, GARDEN_WRITE, json!({ "steps": [{ "cardAction": { "op": op } }] })).await;
        let wsc = &w["result"]["structuredContent"];
        assert_eq!(
            wsc["ok"], true,
            "只传 cardAction.op={op} 必须能走到花园，不能被判成空请求：{wsc}"
        );
        let body = last_body(&fake, "write");
        assert_eq!(
            body["steps"][0]["cardAction"],
            json!({ "op": op }),
            "op={op} 要原样透传（snake_case 的 pass_bid 直接就是花园的 op 名）：{body}"
        );
    }

    // =====================================================================
    // 场景 5：非法 cardAction 一律 bad-args（能区分正反）
    // =====================================================================
    // 5a. `op=bid` 带 cards ⇒ **报错**，不许静默忽略
    //     （静默忽略会让模型以为叫地主的同时把牌摆上了桌）
    clear_seen(&fake);
    let r = call(
        &srv,
        GARDEN_WRITE,
        json!({ "steps": [{ "cardAction": { "op": "bid", "cards": ["3S"] } }] }),
    )
    .await;
    let sc = &r["result"]["structuredContent"];
    assert_eq!(r["result"]["isError"], true, "bid 带 cards 必须报错：{sc}");
    assert_eq!(sc["code"], "bad-args");
    assert!(
        last_body(&fake, "write").is_null(),
        "本地就该拦下，不许白跑一趟花园"
    );

    // 5b. `op=play` 不给 cards ⇒ bad-args
    let r = call(
        &srv,
        GARDEN_WRITE,
        json!({ "steps": [{ "cardAction": { "op": "play" } }] }),
    )
    .await;
    let sc = &r["result"]["structuredContent"];
    assert_eq!(
        r["result"]["isError"], true,
        "play 不带 cards 必须报错：{sc}"
    );
    assert_eq!(sc["code"], "bad-args");
    let msg = sc["error"].as_str().unwrap_or("");
    assert!(
        msg.contains("cards") && msg.contains("garden_read"),
        "文案要说清给什么、去哪儿查牌面码：{msg}"
    );

    // 5c. `op=play` 给空数组 ⇒ bad-args（空手牌出牌在花园那边也是非法牌型）
    let r = call(
        &srv,
        GARDEN_WRITE,
        json!({ "steps": [{ "cardAction": { "op": "play", "cards": [] } }] }),
    )
    .await;
    assert_eq!(r["result"]["isError"], true);
    assert_eq!(r["result"]["structuredContent"]["code"], "bad-args");

    // 5d. 不认识的 op ⇒ bad-args，且文案列出可用值
    let r = call(
        &srv,
        GARDEN_WRITE,
        json!({ "steps": [{ "cardAction": { "op": "passBid" } }] }),
    )
    .await;
    let sc = &r["result"]["structuredContent"];
    assert_eq!(
        r["result"]["isError"], true,
        "camelCase 的 passBid 不该被猜着接受：{sc}"
    );
    assert_eq!(sc["code"], "bad-args");
    let msg = sc["error"].as_str().unwrap_or("");
    assert!(
        msg.contains("pass_bid") && msg.contains("play"),
        "报错文案要列出可用的 op 全清单：{msg}"
    );

    // 5e. `cardAction` 不是对象 ⇒ bad-args
    let r = call(&srv, GARDEN_WRITE, json!({ "steps": [{ "cardAction": "bid" }] })).await;
    assert_eq!(r["result"]["isError"], true);
    assert_eq!(r["result"]["structuredContent"]["code"], "bad-args");

    // =====================================================================
    // 场景 6：花园的业务错误按状态码分类（404 ⇒ garden-not-found）
    // =====================================================================
    //
    // 上一轮的坑：花园**连得上、正常回了**业务 404（牌桌没开局 / 实例没连接），
    // MCP 却报「连不上后端」。分类错了会把人带去查网络，而模型会一直重试。
    set_read_mode(&fake, ReadMode::NotFound);
    let r = call(&srv, "console_tools", json!({ "action": "call", "name": GARDEN_READ, "args": { "fields": ["cards"] } })).await;
    let sc = &r["result"]["structuredContent"];
    // ⚠️ 花园这几类回包走的是 `ok:false`（与 `garden-not-running` 同一模式），
    //    不带 `isError` —— `isError` 只留给 `bad-args` 那种本地硬拒绝。
    assert_eq!(sc["ok"], false, "404 要如实报失败：{sc}");
    assert_eq!(
        r["result"]["isError"],
        Value::Null,
        "花园的业务错误不是本地参数错，不该打 isError：{sc}"
    );
    assert_eq!(
        sc["code"], "garden-not-found",
        "业务 404 要单独分类，不能混进 garden-unreachable：{sc}"
    );
    assert_eq!(sc["httpStatus"], 404);
    let err = sc["error"].as_str().unwrap_or("");
    assert!(
        err.contains("牌桌还没开局"),
        "文案要用花园自己给的那句话（它是具体的中文说明）：{err}"
    );
    assert!(!err.contains("连不上"), "连得上就不能说连不上：{err}");
    // 花园原始错误包必须带出来，调用方才能自己按 code 分支
    assert_eq!(
        sc["gardenError"]["data"]["code"], "not_found",
        "要带花园原始错误包：{sc}"
    );
    assert_eq!(
        sc["gardenCode"], "not_found",
        "机器码单独提一层更省事：{sc}"
    );

    // 6b. 其它 4xx ⇒ garden-bad-request
    set_read_mode(&fake, ReadMode::BadRequest);
    let r = call(&srv, GARDEN_READ, json!({ "fields": ["nearby"] })).await;
    let sc = &r["result"]["structuredContent"];
    assert_eq!(
        sc["code"], "garden-bad-request",
        "其它 4xx 归 bad-request：{sc}"
    );
    assert!(
        sc["error"].as_str().unwrap().contains("请求本身不合法"),
        "{sc}"
    );
    assert_eq!(sc["gardenError"]["data"]["code"], "bad_request");

    // 6c. 5xx ⇒ garden-error
    set_read_mode(&fake, ReadMode::Internal);
    let r = call(&srv, GARDEN_READ, json!({ "fields": ["map"] })).await;
    let sc = &r["result"]["structuredContent"];
    assert_eq!(sc["code"], "garden-error", "5xx 归 garden-error：{sc}");
    assert!(
        sc["error"].as_str().unwrap().contains("地图渲染失败"),
        "{sc}"
    );
    assert_eq!(sc["gardenError"]["data"]["code"], "internal");
    set_read_mode(&fake, ReadMode::Ok);

    // =====================================================================
    // 场景 7：**真·传输失败**仍是 garden-unreachable（防止把两种错误一起改了）
    // =====================================================================
    //
    // 口径：端口**在 listen**（`port_listening` 为 true）但响应永远拿不到，
    // 这时才该说"连不上后端"。端口没人听的情况归下一场景（已安装未启动）。
    *sup_reply.lock().unwrap() = running_at(hangup_port);
    let srv2 = McpServer::new(
        "fish".into(),
        "fish".into(),
        String::new(),
        layout.clone(),
        ports,
    );
    let r = call(&srv2, GARDEN_READ, json!({ "fields": ["cards"] })).await;
    let sc = &r["result"]["structuredContent"];
    assert_eq!(
        r["result"]["isError"],
        Value::Null,
        "这条走的是 ok:false 回包：{sc}"
    );
    assert_eq!(
        sc["code"], "garden-unreachable",
        "拿不到响应才是连不上：{sc}"
    );
    assert_eq!(sc["port"], hangup_port, "要如实说连的是哪个端口");
    assert!(
        sc.get("gardenError").is_none(),
        "传输失败没有花园错误包可带：{sc}"
    );

    // =====================================================================
    // 场景 8：「已安装未启动」保持原样（上一轮修好的，别退回）
    // =====================================================================
    *sup_reply.lock().unwrap() = json!({
        "ok": true,
        "extensions": [{
            "id": "vr-garden",
            "installed": true,
            "running": false,
            "port": 19390,
            "defaultPort": 19390,
        }]
    });
    let srv3 = McpServer::new(
        "fish".into(),
        "fish".into(),
        String::new(),
        layout.clone(),
        ports,
    );
    let r = call(&srv3, GARDEN_READ, json!({ "fields": ["cards"] })).await;
    let sc = &r["result"]["structuredContent"];
    assert_eq!(
        sc["code"], "garden-not-running",
        "已安装未启动要继续给「去 UC 开启」的人话提示：{sc}"
    );
    assert_eq!(sc["ok"], false);

    // =====================================================================
    // 场景 9：schema 里 `map` / `cards` / `cardAction` 都在（宿主靠它填参数）
    // =====================================================================
    *sup_reply.lock().unwrap() = running_at(garden_port);
    let srv4 = McpServer::new(
        "fish".into(),
        "fish".into(),
        String::new(),
        layout.clone(),
        ports,
    );
    let read_full = call(&srv4, "console_tools", json!({ "action": "schema", "name": GARDEN_READ })).await;
    let read_def = &read_full["result"]["structuredContent"]["tool"];
    let fields_enum: Vec<&str> = read_def["inputSchema"]["properties"]["fields"]["items"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    for want in ["map", "cards", "board", "nearby", "seats"] {
        assert!(fields_enum.contains(&want), "fields 枚举要含 {want}：{fields_enum:?}");
    }
    // ⚠️ 反向判据：schema 里不许写斗地主规则（规则会让每次 tools/list 都付 token，
    //    而且会话中途改描述会打掉三家宿主的 KV Cache）。
    let read_desc = read_def["description"].as_str().unwrap();
    assert!(
        !read_desc.contains("地主") && !read_desc.contains("炸弹"),
        "garden_read 的描述不该写玩法规则：{read_desc}"
    );

    // ⚠️ 完整定义走 console_tools(action=schema) 拿，不能读 tools/list：
    //    garden_write 现在在 steps[].cardAction 里。
    let full = call(&srv4, "console_tools", json!({ "action": "schema", "name": GARDEN_WRITE })).await;
    let write_def = &full["result"]["structuredContent"]["tool"];
    assert_eq!(
        write_def["name"], GARDEN_WRITE,
        "console_tools schema 要给完整定义：{write_def}"
    );
    let ca = &write_def["inputSchema"]["properties"]["steps"]["items"]["properties"]["cardAction"];
    assert!(
        ca.is_object(),
        "garden_write 的 steps 步骤 schema 要有 cardAction：{write_def}"
    );
    let ops: Vec<&str> = ca["properties"]["op"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        ops,
        vec!["bid", "rob", "pass_bid", "play", "pass"],
        "op 枚举要与花园的 CardActionIntent 逐字一致（snake_case）"
    );
    // schema 与翻译函数的 match 分支必须同口径：枚举里的每个值都要真能走通
    for op in ["bid", "rob", "pass_bid", "pass"] {
        let w = call(&srv4, GARDEN_WRITE, json!({ "steps": [{ "cardAction": { "op": op } }] })).await;
        assert_eq!(
            w["result"]["structuredContent"]["ok"], true,
            "schema 列出的 op={op} 必须真能透传（别让 schema 与 match 分支漂开）：{}",
            w["result"]["structuredContent"]
        );
    }
    // 反向：不在枚举里的值要被拒（别让 schema 说不行、实际却放行）
    let w = call(
        &srv4,
        GARDEN_WRITE,
        json!({ "steps": [{ "cardAction": { "op": "passBid" } }] }),
    )
    .await;
    assert_eq!(w["result"]["structuredContent"]["code"], "bad-args");
}
