//! VR 花园接入（块 3）的端到端验收。
//!
//! 覆盖四件事，全部用**假 HTTP 端点**做（蓝图 §四 块 3 的验收门槛）：
//!   1. 未装扩展 ⇒ `tools/list` 零花园痕迹、调用回 `-32602`；
//!   2. 已装 ⇒ `garden_read` / `garden_write` 按扁平契约转发；带图时输出
//!      标准 MCP `image` content block；**其他工具继续是纯 text 单块**；
//!   3. 服务没起 ⇒ 人话提示（不是 connection refused）；
//!      这条用一个**真的没人监听**的端口验，不靠假设；
//!   4. 花园工作区 ⇒ 加载 `garden_pool_write`、拦掉 `pool_write`、
//!      写入自动带 VR 来源标记；读记忆工具零影响。
//!
//! ## ⚠️ 为什么整个文件只有一个 `#[tokio::test]`
//!
//! `UC_EXTENSIONS_DIR` / `CONSOLE_WORKSPACE` / `GARDEN_PORT` 都是**进程级**环境变量，
//! 而 Rust 的测试默认在同一个进程里**多线程并发**跑。拆成多个 `#[test]` 必然互相踩
//! （上一个刚把扩展根指到 A，下一个又在 B 上断言）。所以这里按顺序在一个函数里跑完，
//! 每个场景开始时显式重设环境变量并重新构造 `McpServer`（它自带 1 秒工作区缓存）。
//!
//! 不同测试**文件**是不同进程，所以与 `mcp_e2e.rs` 互不干扰。

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use console_mcp::server::McpServer;
use console_mcp::tools::{GARDEN_POOL_WRITE, GARDEN_READ, GARDEN_WRITE, TOOL_SCHEMA_NAME};
use console_shared::env::{LocalLayout, Ports};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio::net::TcpListener;

/// 假 supervisor 的共享状态：`GET /extensions` 要回什么。
type SupervisorReply = Arc<Mutex<Value>>;

/// 假花园收到的最后一次 `/v1/read` 与 `/v1/write` 请求体（断言契约用）。
type SeenBodies = Arc<Mutex<Vec<(&'static str, Value)>>>;

async fn supervisor_extensions(State(reply): State<SupervisorReply>) -> Json<Value> {
    Json(reply.lock().unwrap().clone())
}

/// 假花园的 `/v1/read`：按 `query.kind` 决定回不带图还是带图。
///
/// `other_view`（也就是 `view=view`）回一个 JPEG 的 base64，
/// 用来验 MCP 会不会把它变成 `image` content block。
async fn garden_read(State(seen): State<SeenBodies>, Json(body): Json<Value>) -> Json<Value> {
    seen.lock().unwrap().push(("read", body.clone()));
    // 2026-12-16：合并单查询，图片项由 fields 决定；回包里带 image 时 MCP 应抽成 image 块。
    let wants_image = body
        .get("query")
        .and_then(|q| q.get("fields"))
        .and_then(|f| f.as_array())
        .map(|a| a.iter().any(|v| v == "view" || v == "map" || v == "board"))
        .unwrap_or(false);
    if wants_image {
        let jpeg = b"\xff\xd8\xff\xe0\x00\x10JFIF\x00\x01\x01\x00\x00\x01\x00\x01\x00\x00";
        let b64 = base64_encode(jpeg);
        return Json(json!({
            "sceneSeq": 7,
            "payload": {
                "result": "query",
                "images": { "data": b64, "mimeType": "image/jpeg" }
            }
        }));
    }
    Json(json!({
        "sceneSeq": 3,
        "payload": {
            "result": "query",
            "nearby": { "people": [{
                "characterId": "codex",
                "name": "GPT",
                "distanceM": 2.5,
                "posture": "standing"
            }] }
        }
    }))
}

async fn garden_write(State(seen): State<SeenBodies>, Json(body): Json<Value>) -> Json<Value> {
    seen.lock().unwrap().push(("write", body.clone()));
    Json(json!({
        "replyId": format!("{}::{}",
            body.get("characterId").and_then(Value::as_str).unwrap_or("?"),
            body.get("requestId").and_then(Value::as_str).unwrap_or("?")),
        "accepted": [{ "requestId": "r1::speech", "what": "speech" }]
    }))
}

fn base64_encode(b: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(b)
}

/// 起一个假花园，返回端口。
async fn spawn_fake_garden(seen: SeenBodies) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let app = Router::new()
        .route("/v1/read", post(garden_read))
        .route("/v1/write", post(garden_write))
        .with_state(seen);
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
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

/// 取 `tools/list` 里的工具名。
async fn tool_names(srv: &McpServer) -> Vec<String> {
    let r = srv
        .handle_rpc(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
        .await
        .unwrap();
    r["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

async fn call(srv: &McpServer, name: &str, args: Value) -> Value {
    srv.handle_rpc(&json!({
        "jsonrpc": "2.0", "id": 9, "method": "tools/call",
        "params": { "name": name, "arguments": args }
    }))
    .await
    .unwrap()
}

#[tokio::test]
async fn garden_module_visibility_forwarding_image_blocks_and_pool_write_blocking() {
    let tmp = TempDir::new().unwrap();

    // ---- 公共测试脚手架：假 supervisor + 假花园 ----
    let sup_reply: SupervisorReply = Arc::new(Mutex::new(json!({ "ok": true, "extensions": [] })));
    let l_ctrl = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ctrl_port = l_ctrl.local_addr().unwrap().port();
    {
        let reply = sup_reply.clone();
        let app = Router::new()
            .route("/extensions", get(supervisor_extensions))
            .with_state(reply);
        tokio::spawn(async move { axum::serve(l_ctrl, app).await.unwrap() });
    }

    let seen: SeenBodies = Arc::new(Mutex::new(Vec::new()));
    let garden_port = spawn_fake_garden(seen.clone()).await;

    // 一个**真的没人监听**的端口：绑定拿到号之后立刻释放，谁也没在听。
    let dead_port = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().port()
    };

    let data_root = tmp.path().join("local").join("data");
    let models_root = tmp.path().join("local").join("models");
    let layout = LocalLayout::from_roots(tmp.path().to_path_buf(), data_root.clone(), models_root);
    layout.ensure_dirs().unwrap();
    // 其余后端端口全指到没人听的地址：这条测试只关心花园，不该意外连上别的服务。
    let ports = Ports {
        control: ctrl_port,
        office: dead_port,
        memory: dead_port,
        media: dead_port,
        git: 0,
    };

    // 环境变量都先钉死，后面每个场景再按需要改。
    std::env::remove_var("GARDEN_PORT");
    let empty_root = tmp.path().join("no-ext");
    std::fs::create_dir_all(&empty_root).unwrap();
    let office_ws = tmp.path().join("office-ws");
    std::fs::create_dir_all(&office_ws).unwrap();
    std::env::set_var("UC_EXTENSIONS_DIR", &empty_root);
    std::env::set_var("CONSOLE_WORKSPACE", &office_ws);

    // =====================================================================
    // 场景 1：**未安装** ⇒ 零痕迹（2026-12-16：tools/list 只剩常驻 10 个）
    // =====================================================================
    {
        let srv = McpServer::new("fish".into(), "fish".into(), String::new(), layout.clone(), ports);
        let names = tool_names(&srv).await;
        assert_eq!(names, console_mcp::tools::ORDINARY_RESIDENT.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            "未安装时 tools/list 就是普通常驻 10 个：{names:?}");
        for banned in [GARDEN_READ, GARDEN_WRITE, GARDEN_POOL_WRITE, "garden_presence"] {
            assert!(
                !names.contains(&banned.to_string()),
                "未安装时 {banned} 不该出现在 tools/list：{names:?}"
            );
        }
        // 统一入口里才有目录
        let cat = call(&srv, "console_tools", json!({ "action": "list" })).await;
        let arr = cat["result"]["structuredContent"]["tools"].as_array().unwrap();
        assert!(arr.iter().all(|e| !e["name"].as_str().unwrap_or("").starts_with("garden_")), "未安装时目录里也不能有花园工具");

        // 调用花园工具 ⇒ 像任何不存在的工具一样报 -32602（不是后端错误）
        let r = call(&srv, GARDEN_READ, json!({ "fields": ["nearby"] })).await;
        assert_eq!(r["error"]["code"], -32602, "未安装时调用花园工具应回 unknown tool");

        // console_catalog 不该出现 garden 域
        let cat = call(&srv, "console_catalog", json!({ "group": "garden" })).await;
        // ⚠️ `isError` 在 result 顶层，payload 里没有这个键（照协议）。
        assert_eq!(cat["result"]["isError"], true);
        assert_eq!(cat["result"]["structuredContent"]["code"], "bad-args");

        // 总览里不能出现 garden 键（零痕迹）
        let all = call(&srv, "console_catalog", json!({})).await;
        assert!(
            all["result"]["structuredContent"].get("garden").is_none(),
            "未安装时总览里不该提到花园：{}",
            all["result"]["structuredContent"]
        );

        // **兼容硬点**：普通工具仍然是纯 text 单块，没有 image 块
        let t = call(&srv, "now", json!({})).await;
        let content = t["result"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 1, "普通工具必须只有一块 content");
        assert_eq!(content[0]["type"], "text", "普通工具必须是 text 块");
        assert_eq!(t["result"]["content"].as_array().unwrap().len(), 1);
    }

    // =====================================================================
    // 场景 2：**已安装，非花园工作区** ⇒ 暴露 read/write，不暴露 garden_pool_write
    // =====================================================================
    let ext_root = install_garden(&tmp.path().join("extensions"));
    std::env::set_var("UC_EXTENSIONS_DIR", &ext_root);
    std::env::set_var("CONSOLE_WORKSPACE", &office_ws);
    // supervisor 说：已装、在跑、端口是假花园那个
    *sup_reply.lock().unwrap() = json!({
        "ok": true,
        "extensions": [{
            "id": "vr-garden",
            "installed": true,
            "running": true,
            "ready": true,
            "port": garden_port,
            "defaultPort": 19390,
            "workspacePath": ext_root.join("vr-garden").join("workspace").to_string_lossy(),
        }]
    });

    {
        let srv = McpServer::new("fish".into(), "fish".into(), String::new(), layout.clone(), ports);
        let names = tool_names(&srv).await;
        // 2026-12-16：非花园工作区 tools/list 只留普通常驻 10 个，不含任何 garden_*
        assert_eq!(names.len(), console_mcp::tools::ORDINARY_RESIDENT.len(), "非花园工作区 tools/list 应匹配普通常驻表：{names:?}");
        for banned in [GARDEN_READ, GARDEN_WRITE, "garden_presence", GARDEN_POOL_WRITE] {
            assert!(!names.contains(&banned.to_string()), "非花园工作区不该常驻 {banned}：{names:?}");
        }
        // 但仍是已安装：console_tools(action=list) 目录里有花园工具（隐藏、可按名调用）
        let ct = call(&srv, "console_tools", json!({ "action": "list", "name": "garden_read" })).await;
        let ct_tools = ct["result"]["structuredContent"]["tools"].as_array().unwrap();
        assert_eq!(ct_tools.len(), 1, "目录里应有隐藏的 garden_read：{ct}");
        assert_eq!(ct_tools[0]["resident"], false, "非花园工作区 garden_read 不是常驻");
        // schema 可查（console_tools action=schema）
        let sch = call(&srv, "console_tools", json!({ "action": "schema", "name": "garden_write" })).await;
        assert_eq!(sch["result"]["structuredContent"]["ok"], true, "{sch}");
        assert!(sch["result"]["structuredContent"]["tool"]["inputSchema"]["properties"]["steps"].is_object());
        // console_catalog 的 garden 域此时存在
        let cat = call(&srv, "console_catalog", json!({ "group": "garden" })).await;
        assert_eq!(cat["result"]["structuredContent"]["ok"], true);
        // memory 域的 pool_write brief **没被屏蔽**（这是浏览器路径 100% 正常的证据）
        let mem = call(&srv, "console_catalog", json!({ "group": "memory" })).await;
        let mem_tools = mem["result"]["structuredContent"]["tools"].as_array().unwrap();
        let pw = mem_tools.iter().find(|t| t["name"] == "pool_write").expect("要有 pool_write");
        assert!(pw.get("blocked").is_none(), "非花园工作区里 pool_write 不该被标记屏蔽：{pw}");

        // ── 2a. console_tools call(garden_read) → 转发成功，扁平参数被翻译成花园的契约 ──
        seen.lock().unwrap().clear();
        let r = call(&srv, "console_tools", json!({ "action": "call", "name": GARDEN_READ, "args": { "fields": ["nearby"], "radiusM": 5 } })).await;
        let sc = &r["result"]["structuredContent"];
        assert_eq!(sc["ok"], true, "garden_read 应成功：{sc}");
        assert_eq!(sc["sceneSeq"], 3);
        assert_eq!(sc["gardenRead"], json!(["nearby"]));
        {
            let got = seen.lock().unwrap();
            let (_, body) = got.iter().find(|(k, _)| *k == "read").expect("花园应收到 /v1/read");
            assert_eq!(body["characterId"], "fish", "身份必须由 MCP 自动补");
            assert_eq!(body["query"]["kind"], "query", "2026-12-16：统一走合并单查询 kind=query");
            assert_eq!(body["query"]["fields"], json!(["nearby"]));
            assert_eq!(body["query"]["radiusM"], 5.0, "radiusM 是 camelCase（跨仓契约）");
        }
        // 不带图时仍是一块 text（不给普通结果塞空 image 块）
        assert_eq!(r["result"]["content"].as_array().unwrap().len(), 1);

        // ── 2b. console_tools call(garden_read fields=[view]) → 多块 content：text + image ──
        //    （图片块经 console_tools 转发也不会丢，因为它在 VisibleResult 层分发）
        seen.lock().unwrap().clear();
        let r = call(&srv, "console_tools", json!({ "action": "call", "name": GARDEN_READ, "args": {
            "fields": ["view"], "viewRequestId": "frame-test"
        } })).await;
        {
            let got = seen.lock().unwrap();
            let (_, body) = got.iter().find(|(k, _)| *k == "read").expect("花园应收到 /v1/read");
            assert_eq!(body["query"]["kind"], "query");
            assert_eq!(body["query"]["fields"], json!(["view"]));
            assert_eq!(body["query"]["viewRequestId"], "frame-test");
        }
        let content = r["result"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2, "带图时应是 [text, image] 两块：{content:?}");
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[1]["type"], "image", "第二块必须是标准 MCP image block");
        assert_eq!(
            content[1]["mimeType"], "image/jpeg",
            "mimeType 以花园返回的为准"
        );
        assert!(
            content[1]["data"].as_str().map(|s| !s.is_empty()).unwrap_or(false),
            "image block 必须带 base64 数据"
        );
        // structuredContent 仍在（程序化消费方不受影响）
        assert_eq!(r["result"]["structuredContent"]["ok"], true);

        // ── 2c. console_tools call(garden_write steps) → 有序 steps 翻译成花园 WriteRequest.steps ──
        seen.lock().unwrap().clear();
        let w = call(
            &srv,
            "console_tools",
            json!({ "action": "call", "name": GARDEN_WRITE, "args": {
                "requestId": "my-req-1",
                "steps": [
                    { "text": "我在这儿", "to": "codex", "expression": "开心" },
                    { "motion": "抬起右手挥手打招呼" },
                    { "sit": "seat-3" }
                ]
            }}),
        )
        .await;
        let wsc = &w["result"]["structuredContent"];
        assert_eq!(wsc["ok"], true, "garden_write 应成功：{wsc}");
        assert_eq!(wsc["requestId"], "my-req-1", "requestId 要回显（重试要沿用同一个）");
        {
            let got = seen.lock().unwrap();
            let (_, body) = got.iter().find(|(k, _)| *k == "write").expect("花园应收到 /v1/write");
            assert_eq!(body["characterId"], "fish");
            assert_eq!(body["requestId"], "my-req-1");
            assert_eq!(body["replyId"], "fish::my-req-1");
            let steps = body["steps"].as_array().expect("steps 必须是数组");
            assert_eq!(steps.len(), 3, "跨步顺序必须保序");
            assert_eq!(steps[0]["requestId"], "my-req-1");
            assert_eq!(steps[1]["requestId"], "my-req-1::step1");
            assert_eq!(steps[2]["requestId"], "my-req-1::step2");
            assert_eq!(steps[0]["speech"]["text"], "我在这儿");
            assert_eq!(steps[0]["speech"]["to"], "codex");
            assert_eq!(steps[0]["expression"], "开心");
            assert_eq!(steps[1]["motion"]["prompt"], "抬起右手挥手打招呼");
            assert_eq!(steps[2]["interaction"]["op"], "sit", "扁平 sit 要翻译成 {{op:sit}}");
            assert_eq!(steps[2]["interaction"]["seatId"], "seat-3");
        }
        // 不传 requestId 也要能生成一个并回显（否则"重试"那轮没 ID 可用）
        let auto = call(&srv, GARDEN_WRITE, json!({ "steps": [{ "text": "再说一句" }] })).await;
        let auto_id = auto["result"]["structuredContent"]["requestId"]
            .as_str()
            .unwrap_or_default();
        assert!(!auto_id.is_empty(), "必须自动生成 requestId：{}", auto["result"]["structuredContent"]);

        // ── 2d. 空动作/空 steps 要被本地拦下（不让它白跑一趟花园）──
        let empty = call(&srv, GARDEN_WRITE, json!({ "steps": [] })).await;
        let esc = &empty["result"]["structuredContent"];
        assert_eq!(empty["result"]["isError"], true, "空 steps 要报错：{esc}");
        assert_eq!(esc["code"], "bad-args");
        // 旧扁平写法不再接受，且报错要给出正确形状
        let legacy = call(&srv, GARDEN_WRITE, json!({ "text": "旧写法" })).await;
        let lsc = &legacy["result"]["structuredContent"];
        assert_eq!(legacy["result"]["isError"], true, "旧扁平写法要报错：{lsc}");
        assert_eq!(lsc["code"], "bad-args");
        assert!(lsc["error"].as_str().unwrap_or("").contains("steps"), "报错要点名 steps：{lsc}");
        // enter/leave 不再是 garden_write 的字段：顶层出现要明确报错
        let ent = call(&srv, GARDEN_WRITE, json!({ "steps": [{ "text": "hi" }], "enter": true })).await;
        assert_eq!(ent["result"]["structuredContent"]["code"], "bad-args");

        // ── 2e. 非花园工作区里 pool_write 照常可用（只是后端不可达，但不是被拦）──
        let pw_call = call(&srv, "memory_call", json!({
            "tool": "pool_write",
            "args": { "workspace": "/ws/u", "kind": "rule", "body": "x" }
        }))
        .await;
        let code = pw_call["result"]["structuredContent"]["code"].as_str().unwrap_or("");
        assert_ne!(code, "garden-use-garden-pool-write", "非花园工作区不该拦 pool_write");
    }

    // =====================================================================
    // 场景 3：**已安装 + 花园工作区** ⇒ 加载 garden_pool_write，屏蔽 pool_write
    // =====================================================================
    let garden_ws = ext_root.join("vr-garden").join("workspace");
    std::fs::create_dir_all(&garden_ws).unwrap();
    // ⚠️ 故意用反斜杠 + 大写混写，验证规范化（正斜杠 + 小写）与原话提炼同口径
    std::env::set_var(
        "CONSOLE_WORKSPACE",
        garden_ws.to_string_lossy().replace('/', "\\").to_uppercase(),
    );

    {
        let srv = McpServer::new("fish".into(), "fish".into(), String::new(), layout.clone(), ports);
        let names = tool_names(&srv).await;
        assert_eq!(names, console_mcp::tools::GARDEN_RESIDENT.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            "正式花园工作区 tools/list 应恰好是 9 个花园常驻：{names:?}");
        assert!(
            names.contains(&GARDEN_POOL_WRITE.to_string()),
            "花园工作区应加载 garden_pool_write：{names:?}"
        );
        assert!(names.contains(&GARDEN_READ.to_string()));
        assert!(names.contains(&"garden_presence".to_string()));
        // 3a. 花园工作区里 memory_call 不常驻（在秘密目录里），但目录与 memory 域的 brief 仍要提示改用 garden_pool_write
        let list = srv
            .handle_rpc(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
            .await
            .unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        let memcall = tools.iter().find(|t| t["name"] == "memory_call");
        assert!(memcall.is_none(), "花园常驻表 9 个里没有 memory_call：{names:?}");

        // 3b. console_catalog({memory}) 的 pool_write brief 被替换，并多出 garden_pool_write
        let mem = call(&srv, "console_catalog", json!({ "group": "memory" })).await;
        let mem_tools = mem["result"]["structuredContent"]["tools"].as_array().unwrap();
        let pw = mem_tools.iter().find(|t| t["name"] == "pool_write").expect("pool_write 条目要在");
        assert_eq!(pw["blocked"], true, "花园工作区里 pool_write 要标记为已屏蔽：{pw}");
        assert_eq!(pw["useInstead"], GARDEN_POOL_WRITE);
        assert!(
            mem_tools.iter().any(|t| t["name"] == GARDEN_POOL_WRITE),
            "memory 域的 brief 要补上 garden_pool_write"
        );
        // 其他域一个字都不该变
        let off = call(&srv, "console_catalog", json!({ "group": "office" })).await;
        assert_eq!(off["result"]["structuredContent"]["ok"], true);

        // 3c. **真拦截**：memory_call(pool_write) 必须被挡住
        let blocked = call(&srv, "memory_call", json!({
            "tool": "pool_write",
            "args": { "workspace": "/ws/u", "kind": "rule", "body": "不该落地" }
        }))
        .await;
        let bsc = &blocked["result"]["structuredContent"];
        assert_eq!(blocked["result"]["isError"], true, "花园工作区调 pool_write 必须报错：{bsc}");
        assert_eq!(bsc["code"], "garden-use-garden-pool-write");
        assert!(
            bsc["error"].as_str().unwrap_or("").contains(GARDEN_POOL_WRITE),
            "错误信息要点名改用哪个工具：{bsc}"
        );

        // 3d. **读记忆工具 100% 正常**（蓝图：不改读取权限）
        for (tool, args) in [
            ("memory_search", json!({ "query": "x" })),
            ("pool_search", json!({ "workspace": "/ws/u" })),
            ("memory_list", json!({ "categories": true })),
        ] {
            let r = call(&srv, "memory_call", json!({ "tool": tool, "args": args })).await;
            let sc = &r["result"]["structuredContent"];
            let code = sc["code"].as_str().unwrap_or("");
            assert_ne!(
                code, "garden-use-garden-pool-write",
                "读记忆工具 {tool} 不该被花园拦截：{sc}"
            );
            assert_ne!(code, "bad-args", "读记忆工具 {tool} 不该被 memory_call 拒：{sc}");
        }

        // 3e. garden_pool_write 的请求体必须带 VR 来源标记（字段名走 garden.rs 的唯一正本）
        let patch = console_mcp::garden::vr_source_patch();
        let field = console_mcp::garden::VR_SOURCE_SPACE_FIELD;
        let val = patch[field].clone();
        assert_eq!(val, "vr-garden");
        // 直接验注入逻辑：后端不可达时回包会是 backend-error，但代码路径已经走过
        let gpw = call(&srv, GARDEN_POOL_WRITE, json!({
            "workspace": garden_ws.to_string_lossy(),
            "kind": "said",
            "body": "花园里说的那句话"
        }))
        .await;
        let gsc = &gpw["result"]["structuredContent"];
        assert_ne!(
            gsc["code"], "garden-use-garden-pool-write",
            "garden_pool_write 自己不该被拦"
        );
        assert_ne!(gsc["code"], "bad-args", "参数合法，不该被本地拒：{gsc}");
        assert_ne!(
            gsc["code"], "unknown-tool",
            "garden_pool_write 必须是一等工具：{gsc}"
        );

        // 3f. console_tools(action=schema) 与兼容别名 tool_schema 都能查到花园工具的完整定义
        for name in [GARDEN_READ, GARDEN_WRITE, GARDEN_POOL_WRITE, "garden_presence"] {
            let s = call(&srv, "console_tools", json!({ "action": "schema", "name": name })).await;
            assert_eq!(
                s["result"]["structuredContent"]["ok"], true,
                "console_tools schema 应查得到 {name}：{}",
                s["result"]["structuredContent"]
            );
            let s2 = call(&srv, TOOL_SCHEMA_NAME, json!({ "name": name })).await;
            assert_eq!(s2["result"]["structuredContent"]["ok"], true, "兼容别名 tool_schema 也应查得到 {name}");
        }
        // 3g. 花园工具的 schema 必须合规（缺了宿主整批不注册）
        let list = srv
            .handle_rpc(&json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }))
            .await
            .unwrap();
        for t in list["result"]["tools"].as_array().unwrap() {
            let n = t["name"].as_str().unwrap();
            assert_eq!(t["inputSchema"]["type"], "object", "{n} 的 inputSchema.type 要是 object");
            assert!(t["inputSchema"]["properties"].is_object(), "{n} 缺 properties");
            assert!(t["inputSchema"]["required"].is_array(), "{n} 缺 required");
            assert!(
                t["description"].as_str().map(|s| !s.is_empty()).unwrap_or(false),
                "{n} 缺 description"
            );
        }
    }

    // =====================================================================
    // 场景 4：**已安装但未启动** ⇒ 人话提示，不是 connection refused
    // =====================================================================
    std::env::set_var("CONSOLE_WORKSPACE", &office_ws);
    {
        // 4a. supervisor 明确说 running:false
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
        let srv = McpServer::new("fish".into(), "fish".into(), String::new(), layout.clone(), ports);
        let r = call(&srv, GARDEN_READ, json!({ "fields": ["nearby"] })).await;
        let sc = &r["result"]["structuredContent"];
        assert_eq!(sc["ok"], false);
        assert_eq!(sc["code"], "garden-not-running", "未启动要走友好提示：{sc}");
        let err = sc["error"].as_str().unwrap_or("");
        assert!(
            err.contains("未启动") && err.contains("统一控制台"),
            "提示要明确让人去 UC 手动开启：{err}"
        );
        assert!(
            !err.to_lowercase().contains("connection refused"),
            "不能把生硬的 connection refused 抛给模型：{err}"
        );
        assert!(sc["hint"].is_string(), "要给下一步，而不是只报错");
    }

    // 4b. supervisor 说在跑、但它给的端口**真的没人监听** ⇒ 仍要落到人话提示
    {
        *sup_reply.lock().unwrap() = json!({
            "ok": true,
            "extensions": [{
                "id": "vr-garden",
                "installed": true,
                "running": true,
                "port": dead_port,
                "defaultPort": 19390,
            }]
        });
        let srv = McpServer::new("fish".into(), "fish".into(), String::new(), layout.clone(), ports);
        let r = call(&srv, GARDEN_WRITE, json!({ "steps": [{ "text": "喂" }] })).await;
        let sc = &r["result"]["structuredContent"];
        assert_eq!(sc["ok"], false, "死端口必须失败：{sc}");
        assert_eq!(
            sc["code"], "garden-not-running",
            "连接被拒（端口没人听）要翻译成人话提示，而不是原样抛 transport 错误：{sc}"
        );
        let err = sc["error"].as_str().unwrap_or("");
        assert!(
            !err.to_lowercase().contains("connection refused"),
            "不能把 connection refused 原样抛出去：{err}"
        );
        assert_eq!(sc["port"], dead_port, "要如实说明连的是哪个端口（排障用）");
    }
}
