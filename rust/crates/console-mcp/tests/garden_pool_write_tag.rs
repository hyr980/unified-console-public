//! `garden_pool_write` 打 VR 标签的**真链路**验收。
//!
//! 与 `garden_tools.rs` 的分工：那边用假端点验「转发 / 显隐 / 屏蔽」，
//! 这边要验的是**真 console-memory 后端**收到 MCP 发的请求后，
//! 条目是否真的带上了「来自 VR 空间」。
//!
//! ⚠️ 为什么必须用真后端：标签是**跨仓契约**（MCP 里的 `VR_SOURCE_SPACE_FIELD`/
//!    `VR_SOURCE_SPACE` 与 console-memory 的 `pool::SPACE_VR_GARDEN`）。
//!    用假端点只能证明"我们发了某个字段"，证明不了"那边认这个字段名"。
//!    这个文件就是那句"两边对上了"的证据；字段名任一边改动，它会立刻红。
//!
//! ⚠️ 全部用 `tempfile::TempDir`，绝不碰 `local/data/memory/mem.db`。

use console_mcp::server::McpServer;
use console_mcp::tools::GARDEN_POOL_WRITE;
use console_memory::db::MemoryPaths;
use console_memory::http_api::{build_router as build_memory, MemoryState};
use console_shared::env::{LocalLayout, Ports};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;

/// 起真 console-memory，返回它的端口。
async fn spawn_memory(data_root: &std::path::Path, token: String) -> u16 {
    let paths = MemoryPaths::new(data_root.join("memory"), data_root.to_path_buf());
    let mut state = MemoryState::open(paths).unwrap();
    state.internal_token_env = token;
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let app = build_memory(state);
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    port
}

/// 直接查后端的 `/pool`，拿全部条目。
async fn list_pool(base: &str) -> Value {
    // ⚠️ `no_proxy()` 必须：本机有全局代理时 reqwest 会把 127.0.0.1 也送代理，
    //    表现是莫名超时（看起来像后端没起）。仓库里别的 e2e 也这么处理。
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("{base}/pool"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn garden_pool_write_writes_are_tagged_as_vr_garden_by_real_backend() {
    let tmp = TempDir::new().unwrap();

    // 扩展目录：真实布局（`<root>/vr-garden/extension.json`），并把当前工作区设在花园里，
    // 这样 `garden_pool_write` 才会被加载且通过 dispatch 的守卫。
    let ext_root = tmp.path().join("extensions");
    let ext = ext_root.join("vr-garden");
    std::fs::create_dir_all(&ext).unwrap();
    std::fs::write(
        ext.join("extension.json"),
        r#"{"id":"vr-garden","name":"VR 花园","defaultPort":19390,"workspaceRel":"workspace"}"#,
    )
    .unwrap();
    let garden_ws = ext.join("workspace");
    std::fs::create_dir_all(&garden_ws).unwrap();

    std::env::set_var("UC_EXTENSIONS_DIR", &ext_root);
    std::env::set_var("CONSOLE_WORKSPACE", &garden_ws);
    // 花园后端不该被连：设一个没人听的端口，避免误连本机真跑着的 garden。
    std::env::set_var("GARDEN_PORT", "1");

    let data_root = tmp.path().join("local").join("data");
    let models_root = tmp.path().join("local").join("models");
    let layout = LocalLayout::from_roots(tmp.path().to_path_buf(), data_root.clone(), models_root);
    layout.ensure_dirs().unwrap();

    let token = "test-token".to_string();
    let mem_port = spawn_memory(&data_root, token.clone()).await;

    // control 指到一个没人听的端口：`garden_ctx` 会退回"只看路径特征"的判据，
    // 而这里工作区就在真实的 `extensions/vr-garden/workspace` 下，两边都命中。
    let ports = Ports {
        control: 1,
        office: 1,
        memory: mem_port,
        bili: 1,
        douyin: 1,
        git: 0,
    };
    let srv = McpServer::new("fish".into(), "fish".into(), String::new(), layout, ports);

    // ── 1. 带标记写入（garden_pool_write）──
    let r = srv
        .dispatch_tool(
            GARDEN_POOL_WRITE,
            &json!({
                "workspace": garden_ws.to_string_lossy(),
                "kind": "said",
                "body": "花园里说的那句话：这棵树真好看"
            }),
        )
        .await
        .expect("garden_pool_write 不该失败");
    assert_eq!(r["ok"], true, "写入应成功：{r}");
    assert_eq!(r["sourceSpace"], "vr-garden", "回执要有来源空间：{r}");
    assert_eq!(r["authorId"], "fish", "身份由 MCP 自动补：{r}");
    let vr_id = r["id"].as_i64().expect("要有 id");

    // ── 2. 后端里真的存了标记，并且带中文标签 ──
    let pool = list_pool(&format!("http://127.0.0.1:{mem_port}")).await;
    let items = pool["items"].as_array().unwrap();
    let hit = items
        .iter()
        .find(|it| it["id"] == vr_id)
        .unwrap_or_else(|| panic!("VR 条目必须出现在 /pool 里：{pool}"));
    assert_eq!(hit["sourceSpace"], "vr-garden", "后端存的标记：{hit}");
    assert_eq!(hit["spaceLabel"], "来自 VR 空间", "后端派生出的中文标签：{hit}");
    assert_eq!(hit["kind"], "said", "kind 不能被标记污染：{hit}");
    assert!(
        hit["body"].as_str().unwrap().contains("这棵树真好看"),
        "正文要原样，不能被前缀污染：{hit}"
    );

    // ── 3. **对照**：当前工作区就在花园里，所以普通 pool_write 会被 MCP 拦掉 ──
    //     ⚠️ 这条断言的位置很关键：它证明"拦"发生在 **dispatch_tool 层**（回 Err），
    //       而不是只在 handle_rpc 包一层 `ok:false`。两条路径都要拦得住 ——
    //       内部调用（比如 office_send_image 那类转发）走的是前者，模型走的是后者。
    let blocked = srv
        .dispatch_tool(
            "memory_call",
            &json!({
                "tool": "pool_write",
                "args": { "workspace": "通用", "kind": "fact", "body": "办公室这边的普通一条" }
            }),
        )
        .await;
    let err = blocked.expect_err("花园工作区里 dispatch 层也必须拦住 pool_write");
    assert_eq!(
        err.tool_code.as_deref(),
        Some("garden-use-garden-pool-write"),
        "拦掉的错误码要能被调用方分支：{}",
        err.message
    );
    assert!(
        err.message.contains(GARDEN_POOL_WRITE),
        "错误信息要点名改用哪个工具：{}",
        err.message
    );

    // 换到非花园上下文再写一次普通条目
    let office_ws = tmp.path().join("office-ws");
    std::fs::create_dir_all(&office_ws).unwrap();
    std::env::set_var("CONSOLE_WORKSPACE", &office_ws);
    // McpServer 的 garden 上下文有 1 秒缓存，直接重新构造一个新的最稳
    let layout2 = LocalLayout::from_roots(tmp.path().to_path_buf(), data_root.clone(), tmp.path().join("local/models"));
    let srv2 = McpServer::new(
        "fish".into(),
        "fish".into(),
        String::new(),
        layout2,
        Ports { control: 1, office: 1, memory: mem_port, bili: 1, douyin: 1, git: 0 },
    );
    let plain = srv2
        .dispatch_tool(
            "memory_call",
            &json!({
                "tool": "pool_write",
                "args": { "workspace": "通用", "kind": "fact", "body": "办公室这边的普通一条" }
            }),
        )
        .await
        .expect("普通 pool_write 该成功");
    assert_eq!(plain["ok"], true, "普通写入应成功：{plain}");
    assert!(
        plain.get("sourceSpace").is_none(),
        "普通写入不许凭空多来源标记：{plain}"
    );
    let plain_id = plain["id"].as_i64().unwrap();

    let pool = list_pool(&format!("http://127.0.0.1:{mem_port}")).await;
    let items = pool["items"].as_array().unwrap();
    let plain_row = items.iter().find(|it| it["id"] == plain_id).expect("普通条目要在");
    assert!(
        plain_row.get("spaceLabel").is_none(),
        "普通条目不该带 VR 标签（标签只来自花园工具）：{plain_row}"
    );

    // ── 4. 读记忆工具在花园工作区里 100% 正常 ──
    std::env::set_var("CONSOLE_WORKSPACE", &garden_ws);
    let layout3 = LocalLayout::from_roots(tmp.path().to_path_buf(), data_root.clone(), tmp.path().join("local/models"));
    let srv3 = McpServer::new(
        "fish".into(),
        "fish".into(),
        String::new(),
        layout3,
        Ports { control: 1, office: 1, memory: mem_port, bili: 1, douyin: 1, git: 0 },
    );
    let got = srv3
        .dispatch_tool("memory_call", &json!({ "tool": "pool_search", "args": {} }))
        .await
        .expect("花园工作区里 pool_search 必须照常");
    let ids: Vec<i64> = got["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|it| it["id"].as_i64())
        .collect();
    assert!(ids.contains(&vr_id), "花园工作区里也要能读到 VR 条目：{got}");
    assert!(ids.contains(&plain_id), "花园工作区里也要能读到普通条目：{got}");

    // memory_search（不同路由）同样零影响
    let searched = srv3
        .dispatch_tool("memory_search", &json!({ "query": "这棵树" }))
        .await
        .expect("memory_search 必须照常");
    assert!(
        searched.get("items").is_some(),
        "memory_search 的返回形状不该变：{searched}"
    );

    // 收尾：还原环境变量，别污染同进程后续（这个文件只有这一条测试）
    std::env::remove_var("GARDEN_PORT");
    std::env::remove_var("UC_EXTENSIONS_DIR");
    std::env::remove_var("CONSOLE_WORKSPACE");
}
