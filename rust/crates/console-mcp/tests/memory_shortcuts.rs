//! 阶段 2（记忆库 `memory_call` 快捷入口 + `console-memory` 严格工作区检索）隔离验收测试。
//!
//! 全部使用 `tempfile::TempDir` + 内存/临时 SQLite + 虚拟成员（alice/bob），绝不碰 `local/` 真实数据。

use console_mcp::garden::GardenCtx;
use console_mcp::server::McpServer;
use console_mcp::tools::{
    tools_list_response_with_garden, CONSOLE_TOOLS, GARDEN_POOL_WRITE, GARDEN_RESIDENT,
    ORDINARY_RESIDENT,
};
use console_memory::db::MemoryPaths;
use console_memory::http_api::{build_router as build_memory, MemoryState};
use console_shared::env::{LocalLayout, Ports};
use serde_json::json;
use std::path::Path;
use std::sync::OnceLock;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::Mutex;

fn env_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

struct EnvGuard {
    saved_ws: Option<String>,
    saved_ext: Option<String>,
    saved_port: Option<String>,
}

impl EnvGuard {
    fn capture() -> Self {
        Self {
            saved_ws: std::env::var("CONSOLE_WORKSPACE").ok(),
            saved_ext: std::env::var("UC_EXTENSIONS_DIR").ok(),
            saved_port: std::env::var("GARDEN_PORT").ok(),
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.saved_ws {
            Some(v) => std::env::set_var("CONSOLE_WORKSPACE", v),
            None => std::env::remove_var("CONSOLE_WORKSPACE"),
        }
        match &self.saved_ext {
            Some(v) => std::env::set_var("UC_EXTENSIONS_DIR", v),
            None => std::env::remove_var("UC_EXTENSIONS_DIR"),
        }
        match &self.saved_port {
            Some(v) => std::env::set_var("GARDEN_PORT", v),
            None => std::env::remove_var("GARDEN_PORT"),
        }
    }
}

async fn spawn_memory(data_root: &Path, token: String) -> (u16, MemoryState) {
    let paths = MemoryPaths::new(data_root.join("memory"), data_root.to_path_buf());
    let mut state = MemoryState::open(paths).unwrap();
    state.internal_token_env = token;
    let clone_state = state.clone();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let app = build_memory(state);
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (port, clone_state)
}

fn make_server(agent_id: &str, tmp: &TempDir, mem_port: u16) -> McpServer {
    let data_root = tmp.path().join("local").join("data");
    let models_root = tmp.path().join("local").join("models");
    let layout = LocalLayout::from_roots(tmp.path().to_path_buf(), data_root, models_root);
    layout.ensure_dirs().unwrap();
    let ports = Ports {
        control: 1,
        office: 1,
        memory: mem_port,
        media: 1,
        git: 0,
    };
    McpServer::new(agent_id.into(), agent_id.into(), String::new(), layout, ports)
}

#[tokio::test]
async fn resume_recall_remember_strict_workspace_isolation_and_chinese_paths() {
    let _lock = env_lock().lock().await;
    let _env = EnvGuard::capture();
    std::env::remove_var("CONSOLE_WORKSPACE");
    std::env::remove_var("UC_EXTENSIONS_DIR");
    std::env::set_var("GARDEN_PORT", "1");

    let tmp = TempDir::new().unwrap();
    let empty_ext = tmp.path().join("empty_extensions");
    std::fs::create_dir_all(&empty_ext).unwrap();
    std::env::set_var("UC_EXTENSIONS_DIR", &empty_ext);
    let data_root = tmp.path().join("local").join("data");
    let (mem_port, mem_state) = spawn_memory(&data_root, "test-tok".into()).await;
    let alice = make_server("alice", &tmp, mem_port);
    let bob = make_server("bob", &tmp, mem_port);

    let ws_zh_win = r"D:\项目\中文目录\";
    let ws_zh_slash = "d:/项目/中文目录";
    let ws_other = r"D:\项目\另一项目";

    // 1. 无 workspace 且无 CONSOLE_WORKSPACE（仅有进程 cwd）-> 必须返回 workspace-required，绝不猜 cwd
    for call_args in [
        json!({ "tool": "resume", "args": {} }),
        json!({ "tool": "recall", "args": { "query": "验收" } }),
        json!({ "tool": "remember", "args": { "kind": "pitfall", "body": "敏感经验正文绝不回显" } }),
    ] {
        let r = alice.dispatch_tool("memory_call", &call_args).await.unwrap();
        assert_eq!(r["ok"], false, "无工作区应拒绝：{r}");
        assert_eq!(r["code"], "workspace-required", "应返回 workspace-required：{r}");
        assert_eq!(r["field"], "workspace", "应标明字段：{r}");
        assert!(r["example"].is_object(), "应给最短示例：{r}");
        let raw = r.to_string();
        assert!(
            !raw.contains("敏感经验正文绝不回显"),
            "报错响应不能回显记忆正文：{raw}"
        );
    }

    // 相对路径、冲突 workspace/ws -> workspace-required
    let rel_err = alice
        .dispatch_tool(
            "memory_call",
            &json!({ "tool": "resume", "args": { "workspace": "relative/path" } }),
        )
        .await
        .unwrap();
    assert_eq!(rel_err["code"], "workspace-required", "{rel_err}");

    let conflict_err = alice
        .dispatch_tool(
            "memory_call",
            &json!({ "tool": "resume", "args": { "workspace": ws_zh_win, "ws": ws_other } }),
        )
        .await
        .unwrap();
    assert_eq!(conflict_err["code"], "workspace-required", "{conflict_err}");

    // 2. 空工作区 resume -> 返回空，不跨作者/跨项目/跨共享记忆回退
    let empty_resume = alice
        .dispatch_tool(
            "memory_call",
            &json!({ "tool": "resume", "args": { "workspace": ws_zh_win } }),
        )
        .await
        .unwrap();
    assert_eq!(empty_resume["ok"], true, "{empty_resume}");
    assert_eq!(empty_resume["count"], 0, "{empty_resume}");
    assert_eq!(empty_resume["items"].as_array().unwrap().len(), 0);
    assert_eq!(empty_resume["workspace"], "d:/项目/中文目录");

    // 3. 写入多组对照数据：
    //    - alice 在 ws_zh_win 的交接（最新有效）
    //    - bob 在 ws_zh_win 的交接（同主题不同作者）
    //    - alice 在 ws_other 的交接（同主题不同项目）
    let h_alice_zh = alice
        .dispatch_tool(
            "memory_write",
            &json!({
                "domain": "handover",
                "workspace": ws_zh_win,
                "title": "中文目录验收交接",
                "text": "第一行摘要：最近验收已完成阶段一\n第二行正文：详细核对清单与遗留项。"
            }),
        )
        .await
        .unwrap();
    assert_eq!(h_alice_zh["ok"], true, "{h_alice_zh}");

    let h_bob_zh = bob
        .dispatch_tool(
            "memory_write",
            &json!({
                "domain": "handover",
                "workspace": ws_zh_win,
                "title": "Bob 的同目录验收交接",
                "text": "Bob 视角：最近验收发现另一条线索"
            }),
        )
        .await
        .unwrap();
    assert_eq!(h_bob_zh["ok"], true, "{h_bob_zh}");

    let h_alice_other = alice
        .dispatch_tool(
            "memory_write",
            &json!({
                "domain": "handover",
                "workspace": ws_other,
                "title": "另一项目验收交接",
                "text": "另一项目：最近验收通过"
            }),
        )
        .await
        .unwrap();
    assert_eq!(h_alice_other["ok"], true, "{h_alice_other}");

    // 4. 用不同斜杠与大小写（d:/项目/中文目录）调用 resume：命中 alice 自己的最新交接（1 次调用）
    let res1 = alice
        .dispatch_tool(
            "memory_call",
            &json!({ "tool": "resume", "args": { "workspace": ws_zh_slash } }),
        )
        .await
        .unwrap();
    assert_eq!(res1["ok"], true, "{res1}");
    assert_eq!(res1["count"], 1, "{res1}");
    let item0 = &res1["items"][0];
    assert_eq!(item0["title"], "中文目录验收交接");
    assert_eq!(item0["workspace"], "d:/项目/中文目录");
    assert!(item0["id"].as_i64().is_some());
    assert!(item0["version"].as_i64().is_some());
    assert!(item0.get("body").is_none(), "默认不带正文：{item0}");

    // 带 includeBody: true 同一次调用拿到正文
    let res_body = alice
        .dispatch_tool(
            "memory_call",
            &json!({ "tool": "resume", "args": { "workspace": ws_zh_slash, "includeBody": true } }),
        )
        .await
        .unwrap();
    assert_eq!(res_body["count"], 1, "{res_body}");
    assert!(
        res_body["items"][0]["body"]
            .as_str()
            .unwrap_or("")
            .contains("详细核对清单与遗留项"),
        "includeBody 应附带完整正文：{res_body}"
    );

    // 禁止通过 author/mine=false 跨作者 resume
    let spoof_resume = alice
        .dispatch_tool(
            "memory_call",
            &json!({ "tool": "resume", "args": { "workspace": ws_zh_slash, "mine": false } }),
        )
        .await
        .unwrap();
    assert_eq!(spoof_resume["code"], "identity-override-forbidden");

    // 5. remember 写入两条同主题但观点冲突的短期池经验（保留冲突，不改写旧条目、不晋升永久层）
    let rem1 = alice
        .dispatch_tool(
            "memory_call",
            &json!({
                "tool": "remember",
                "args": {
                    "workspace": ws_zh_win,
                    "kind": "pitfall",
                    "body": "最近验收方案A：超时阈值建议 5 秒"
                }
            }),
        )
        .await
        .unwrap();
    assert_eq!(rem1["ok"], true, "{rem1}");
    assert_eq!(rem1["workspace"], "d:/项目/中文目录");
    assert_eq!(rem1["storageTarget"], "pool");
    assert_eq!(rem1["tier"], "dynamic");
    assert_eq!(rem1["visibilityScope"], "workspace");
    assert_eq!(rem1["promotedToPermanent"], false);
    assert_eq!(rem1["rewroteExisting"], false);

    let rem2 = alice
        .dispatch_tool(
            "memory_call",
            &json!({
                "tool": "remember",
                "args": {
                    "workspace": ws_zh_slash,
                    "kind": "rule",
                    "body": "最近验收方案B：超时阈值改为 15 秒"
                }
            }),
        )
        .await
        .unwrap();
    assert_eq!(rem2["ok"], true, "{rem2}");

    // 另一项目写同主题池条目（不得混入当前工作区）
    let rem_other = alice
        .dispatch_tool(
            "memory_call",
            &json!({
                "tool": "remember",
                "args": {
                    "workspace": ws_other,
                    "kind": "fact",
                    "body": "另一项目最近验收记录：绝不该出现在中文目录检索中"
                }
            }),
        )
        .await
        .unwrap();
    assert_eq!(rem_other["ok"], true, "{rem_other}");

    // 直接往主库插入：
    //  a) 未知归属旧记录（workspace_key = ''）
    //  b) 通配记录（workspace_key = '*'）
    //  c) 当前工作区的停用记录（status = 'disabled'）
    {
        let db = mem_state.main_db.lock().unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        db.execute(
            &format!(
                "INSERT INTO items (rel, title, category, summary, body, status, version, domain, mtime, author_id, workspace_key, scope, origin, indexed_at) \
                 VALUES ('legacy/unknown.md', '未知归属旧记录', '共享', '最近验收未知归属内容', '最近验收未知归属内容', 'active', 1, 'memory', '2026-12-20', 'alice', '', 'user-global', 'manual', {now})"
            ),
            [],
        )
        .unwrap();
        db.execute(
            &format!(
                "INSERT INTO items (rel, title, category, summary, body, status, version, domain, mtime, author_id, workspace_key, scope, origin, indexed_at) \
                 VALUES ('pool/wildcard.md', '通配工作区记录', '竞争档', '最近验收通配内容', '最近验收通配内容', 'active', 1, 'memory', '2026-12-20', 'alice', '*', 'user-global', 'pool', {now})"
            ),
            [],
        )
        .unwrap();
        db.execute(
            &format!(
                "INSERT INTO items (rel, title, category, summary, body, status, version, domain, mtime, author_id, workspace_key, scope, origin, indexed_at) \
                 VALUES ('shared/disabled.md', '已停用记录', '共享', '最近验收停用内容', '最近验收停用内容', 'disabled', 1, 'memory', '2026-12-20', 'alice', 'd:/项目/中文目录', 'workspace', 'manual', {now})"
            ),
            [],
        )
        .unwrap();
    }

    // 6. 用宿主注入 CONSOLE_WORKSPACE（不显式传 workspace）调用 recall：
    std::env::set_var("CONSOLE_WORKSPACE", ws_zh_win);
    let rec = alice
        .dispatch_tool(
            "memory_call",
            &json!({ "tool": "recall", "args": { "query": "最近验收", "limit": 10 } }),
        )
        .await
        .unwrap();
    assert_eq!(rec["ok"], true, "{rec}");
    assert_eq!(rec["workspace"], "d:/项目/中文目录");
    let items = rec["items"].as_array().unwrap();
    let full_text = rec.to_string();

    // 两条冲突方案 + alice 自己的交接都应在结果里（共 3 条），保留冲突不合并
    assert!(full_text.contains("超时阈值建议 5 秒"), "应包含方案A：{rec}");
    assert!(full_text.contains("超时阈值改为 15 秒"), "应包含方案B：{rec}");
    assert!(full_text.contains("中文目录验收交接"), "应包含本人交接：{rec}");
    assert_eq!(items.len(), 3, "应严格只返回 3 条有效本工作区条目：{rec}");

    // 绝不包含：Bob 的交接、另一项目、未知归属旧记录、通配记录、已停用记录
    assert!(!full_text.contains("Bob"), "不得含他人交接：{rec}");
    assert!(!full_text.contains("另一项目"), "不得含其他项目：{rec}");
    assert!(!full_text.contains("未知归属"), "不得猜未知归属旧记录：{rec}");
    assert!(!full_text.contains("通配"), "不得混入通配记录：{rec}");
    assert!(!full_text.contains("停用"), "不得含停用记录：{rec}");

    // 每条都有摘要、来源、状态、版本、工作区
    for it in items {
        assert!(it["summary"].as_str().is_some_and(|s| !s.is_empty()), "{it}");
        assert!(it["source"].as_str().is_some_and(|s| !s.is_empty()), "{it}");
        assert_eq!(it["status"], "active", "{it}");
        assert!(it["version"].as_i64().is_some(), "{it}");
        assert_eq!(it["workspace"], "d:/项目/中文目录", "{it}");
    }

    // 7. remember 参数错误不回显正文 & 禁止覆盖 by
    let bad_kind = alice
        .dispatch_tool(
            "memory_call",
            &json!({ "tool": "remember", "args": { "kind": "invalid", "body": "绝密经验正文123" } }),
        )
        .await
        .unwrap();
    assert_eq!(bad_kind["ok"], false);
    assert_eq!(bad_kind["field"], "kind");
    assert!(bad_kind["example"].is_object());
    assert!(!bad_kind.to_string().contains("绝密经验正文123"));

    let spoof_by = alice
        .dispatch_tool(
            "memory_call",
            &json!({ "tool": "remember", "args": { "kind": "fact", "body": "x", "by": "bob" } }),
        )
        .await
        .unwrap();
    assert_eq!(spoof_by["code"], "identity-override-forbidden");
}

#[tokio::test]
async fn vr_garden_blocks_remember_without_alias_bypass() {
    let _lock = env_lock().lock().await;
    let _env = EnvGuard::capture();

    let tmp = TempDir::new().unwrap();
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
    std::env::set_var("GARDEN_PORT", "1");

    let data_root = tmp.path().join("local").join("data");
    let (mem_port, _state) = spawn_memory(&data_root, "tok".into()).await;
    let srv = make_server("alice", &tmp, mem_port);

    // 花园工作区调用 remember 必须被硬拦，返回 garden-use-garden-pool-write，不得绕过或静默改写
    let err = srv
        .dispatch_tool(
            "memory_call",
            &json!({
                "tool": "remember",
                "args": { "kind": "pitfall", "body": "试图绕过花园专用写入" }
            }),
        )
        .await
        .expect_err("花园工作区必须拦截 remember");
    assert_eq!(err.tool_code.as_deref(), Some("garden-use-garden-pool-write"));
    assert!(err.message.contains(GARDEN_POOL_WRITE), "{}", err.message);

    // schema 中也要标出 remember 已屏蔽且指明 garden_pool_write
    let schema = srv
        .dispatch_tool(
            "memory_call",
            &json!({ "tool": "schema", "args": { "name": "remember" } }),
        )
        .await
        .unwrap();
    assert_eq!(schema["ok"], true, "{schema}");
    assert_eq!(schema["tool"]["blocked"], true, "{schema}");
    assert_eq!(schema["tool"]["useInstead"], GARDEN_POOL_WRITE, "{schema}");
}

#[tokio::test]
async fn memory_schema_lazy_lookup_and_resident_metrics() {
    let _lock = env_lock().lock().await;
    let _env = EnvGuard::capture();
    std::env::remove_var("CONSOLE_WORKSPACE");
    std::env::remove_var("UC_EXTENSIONS_DIR");
    std::env::set_var("GARDEN_PORT", "1");

    let tmp = TempDir::new().unwrap();
    let empty_ext = tmp.path().join("empty_extensions");
    std::fs::create_dir_all(&empty_ext).unwrap();
    std::env::set_var("UC_EXTENSIONS_DIR", &empty_ext);
    let data_root = tmp.path().join("local").join("data");
    let (mem_port, _state) = spawn_memory(&data_root, "tok".into()).await;
    let srv = make_server("alice", &tmp, mem_port);

    // 1. memory_call({tool:"schema"}) 返回精简清单
    let list = srv
        .dispatch_tool("memory_call", &json!({ "tool": "schema", "args": {} }))
        .await
        .unwrap();
    assert_eq!(list["ok"], true, "{list}");
    let sc_names: Vec<&str> = list["shortcuts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["name"].as_str())
        .collect();
    assert_eq!(sc_names, vec!["resume", "recall", "remember", "schema"]);

    // 2. 按子项查询：memory_call({tool:"schema", args:{name:"recall"}}) 与 console_tools({action:"schema", name:"memory_call.recall"})
    let s1 = srv
        .dispatch_tool("memory_call", &json!({ "tool": "schema", "args": { "name": "recall" } }))
        .await
        .unwrap();
    assert_eq!(s1["ok"], true, "{s1}");
    assert_eq!(s1["tool"]["inputSchema"]["required"], json!(["query"]));

    let s2 = srv
        .dispatch_tool(
            CONSOLE_TOOLS,
            &json!({ "action": "schema", "name": "memory_call.recall" }),
        )
        .await
        .unwrap();
    assert_eq!(s2["ok"], true, "{s2}");
    assert_eq!(s2["tool"]["name"], "recall");

    // 3. 常驻工具集数量不变（普通 10 / 花园 9），且不再指向已移除目录提示
    let ordinary_tools = tools_list_response_with_garden("alice", &data_root, &GardenCtx::absent());
    let ordinary_names: Vec<&str> = ordinary_tools
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(ordinary_names, ORDINARY_RESIDENT.to_vec());

    let mc_def = ordinary_tools
        .iter()
        .find(|t| t["name"] == "memory_call")
        .unwrap();
    assert!(
        !mc_def["description"]
            .as_str()
            .unwrap()
            .contains("console_catalog"),
        "memory_call 描述不应再指向 console_catalog：{mc_def}"
    );

    let mut garden_ctx = GardenCtx::absent();
    garden_ctx.installed = true;
    garden_ctx.current_workspace = tmp
        .path()
        .join("extensions")
        .join("vr-garden")
        .join("workspace")
        .to_string_lossy()
        .to_string();
    let garden_tools = tools_list_response_with_garden("alice", &data_root, &garden_ctx);
    let garden_names: Vec<&str> = garden_tools
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(garden_names, GARDEN_RESIDENT.to_vec());

    let ordinary_bytes = serde_json::to_string(&ordinary_tools).unwrap().len();
    let garden_bytes = serde_json::to_string(&garden_tools).unwrap().len();
    let list_bytes = serde_json::to_string(&list).unwrap().len();
    let s1_bytes = serde_json::to_string(&s1).unwrap().len();
    eprintln!(
        "METRICS tools/list ordinary_utf8_bytes={ordinary_bytes} garden_utf8_bytes={garden_bytes} memory_schema_list_bytes={list_bytes} memory_schema_item_bytes={s1_bytes}"
    );
}

#[tokio::test]
async fn scoped_recall_propagates_db_errors_instead_of_empty_ok() {
    let _lock = env_lock().lock().await;
    let _env = EnvGuard::capture();
    std::env::remove_var("CONSOLE_WORKSPACE");
    std::env::set_var("GARDEN_PORT", "1");

    let tmp = TempDir::new().unwrap();
    let empty_ext = tmp.path().join("empty_extensions");
    std::fs::create_dir_all(&empty_ext).unwrap();
    std::env::set_var("UC_EXTENSIONS_DIR", &empty_ext);
    let data_root = tmp.path().join("local").join("data");
    let (mem_port, mem_state) = spawn_memory(&data_root, "tok".into()).await;
    let alice = make_server("alice", &tmp, mem_port);

    // 破坏交接库 items 表结构，验证 /scoped-recall 不会把 SQL prepare/query 错误吞成 ok:true 空结果
    {
        let hdb = mem_state.handover_db.lock().unwrap();
        hdb.execute("DROP TABLE items", []).unwrap();
    }

    let err = alice
        .dispatch_tool(
            "memory_call",
            &json!({
                "tool": "recall",
                "args": { "query": "验收", "workspace": r"D:\项目\中文目录" }
            }),
        )
        .await
        .expect_err("数据库表损坏时 scoped-recall 必须报错，不能吞成正常空结果");
    assert_eq!(err.status, Some(500), "应返回 500：{err:?}");
    let code = err
        .body
        .as_ref()
        .and_then(|b| b.get("code"))
        .and_then(|v| v.as_str());
    assert_eq!(code, Some("db-error"), "应返回 db-error：{err:?}");
}

#[tokio::test]
async fn resume_include_body_reports_get_failure_missing_body_and_version_mismatch() {
    use axum::extract::Query;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::get;
    use axum::{Json, Router};
    use std::collections::HashMap;

    let _lock = env_lock().lock().await;
    let _env = EnvGuard::capture();
    std::env::remove_var("CONSOLE_WORKSPACE");
    std::env::set_var("GARDEN_PORT", "1");

    let tmp = TempDir::new().unwrap();
    let empty_ext = tmp.path().join("empty_extensions");
    std::fs::create_dir_all(&empty_ext).unwrap();
    std::env::set_var("UC_EXTENSIONS_DIR", &empty_ext);

    // 假 memory HTTP 后端：通过不同工作区路径触发各类 /list 与 /get 异常
    let app = Router::new()
        .route(
            "/list",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                let ws = q.get("workspace").cloned().unwrap_or_default();
                let (id, ver_field): (i64, Option<serde_json::Value>) = if ws.contains("err500") {
                    (101, Some(json!(1)))
                } else if ws.contains("mismatch") {
                    (102, Some(json!(1)))
                } else if ws.contains("nobody") {
                    (103, Some(json!(1)))
                } else if ws.contains("get-no-id") {
                    (104, Some(json!(1)))
                } else if ws.contains("get-str-id") {
                    (105, Some(json!(1)))
                } else if ws.contains("list-no-ver") {
                    (106, None)
                } else if ws.contains("list-str-ver") {
                    (107, Some(json!("v1")))
                } else {
                    (108, Some(json!(1)))
                };
                let mut item = json!({
                    "id": id,
                    "title": "旧摘要标题",
                    "mtime": "2026-12-20",
                    "status": "active",
                    "summary": "v1 摘要内容",
                    "workspaceKey": ws,
                });
                if let Some(v) = ver_field {
                    item["version"] = v;
                }
                Json(json!({
                    "ok": true,
                    "domain": "handover",
                    "mine": true,
                    "workspace": ws,
                    "items": [item]
                }))
            }),
        )
        .route(
            "/get",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                match q.get("id").map(String::as_str) {
                    Some("101") => (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "ok": false, "error": "模拟后端 /get 故障" })),
                    )
                        .into_response(),
                    Some("102") => Json(json!({
                        "ok": true,
                        "id": 102,
                        "version": 2,
                        "body": "v2 新正文（绝不该拼到 v1 旧摘要上）"
                    }))
                    .into_response(),
                    Some("103") => Json(json!({
                        "ok": true,
                        "id": 103,
                        "version": 1
                    }))
                    .into_response(),
                    Some("104") => Json(json!({
                        "ok": true,
                        "version": 1,
                        "body": "缺失 id 的正文绝不能拼接"
                    }))
                    .into_response(),
                    Some("105") => Json(json!({
                        "ok": true,
                        "id": "105",
                        "version": 1,
                        "body": "非整数 id 的正文绝不能拼接"
                    }))
                    .into_response(),
                    Some("108") => Json(json!({
                        "ok": true,
                        "id": 108,
                        "body": "缺失 version 的正文绝不能拼接"
                    }))
                    .into_response(),
                    _ => Json(json!({
                        "ok": true,
                        "id": 106,
                        "version": 1,
                        "body": "摘要缺版本时不应拼接正文"
                    }))
                    .into_response(),
                }
            }),
        );

    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

    let alice = make_server("alice", &tmp, mock_port);

    // 负例 1：/get 返回 500 -> 明确返回 ok:false + resume-body-fetch-failed + partial:true
    let r1 = alice
        .dispatch_tool(
            "memory_call",
            &json!({ "tool": "resume", "args": { "workspace": r"D:\case\err500", "includeBody": true } }),
        )
        .await
        .unwrap();
    assert_eq!(r1["ok"], false, "{r1}");
    assert_eq!(r1["code"], "resume-body-fetch-failed", "{r1}");
    assert_eq!(r1["partial"], true, "{r1}");
    assert_eq!(r1["itemId"], 101, "{r1}");

    // 负例 2：/get 返回 version=2 与 /list 的 version=1 不一致 -> 明确报 resume-version-mismatch
    let r2 = alice
        .dispatch_tool(
            "memory_call",
            &json!({ "tool": "resume", "args": { "workspace": r"D:\case\mismatch", "includeBody": true } }),
        )
        .await
        .unwrap();
    assert_eq!(r2["ok"], false, "{r2}");
    assert_eq!(r2["code"], "resume-version-mismatch", "{r2}");
    assert_eq!(r2["expectedVersion"], 1, "{r2}");
    assert_eq!(r2["actualVersion"], 2, "{r2}");
    assert_eq!(r2["partial"], true, "{r2}");
    assert!(!r2.to_string().contains("v2 新正文"), "不得拼接不匹配的新正文：{r2}");

    // 负例 3：/get 成功但缺失 body 字段 -> 明确报 resume-body-missing
    let r3 = alice
        .dispatch_tool(
            "memory_call",
            &json!({ "tool": "resume", "args": { "workspace": r"D:\case\nobody", "includeBody": true } }),
        )
        .await
        .unwrap();
    assert_eq!(r3["ok"], false, "{r3}");
    assert_eq!(r3["code"], "resume-body-missing", "{r3}");
    assert_eq!(r3["partial"], true, "{r3}");

    // 负例 4：/get 缺 id -> 拒绝拼接，报 resume-version-mismatch
    let r4 = alice
        .dispatch_tool(
            "memory_call",
            &json!({ "tool": "resume", "args": { "workspace": r"D:\case\get-no-id", "includeBody": true } }),
        )
        .await
        .unwrap();
    assert_eq!(r4["ok"], false, "{r4}");
    assert_eq!(r4["code"], "resume-version-mismatch", "{r4}");
    assert_eq!(r4["partial"], true, "{r4}");
    assert!(!r4.to_string().contains("缺失 id 的正文"), "{r4}");

    // 负例 5：/get 返回非整数 id（字符串 "105"）-> 拒绝拼接，报 resume-version-mismatch
    let r5 = alice
        .dispatch_tool(
            "memory_call",
            &json!({ "tool": "resume", "args": { "workspace": r"D:\case\get-str-id", "includeBody": true } }),
        )
        .await
        .unwrap();
    assert_eq!(r5["ok"], false, "{r5}");
    assert_eq!(r5["code"], "resume-version-mismatch", "{r5}");
    assert_eq!(r5["partial"], true, "{r5}");
    assert!(!r5.to_string().contains("非整数 id 的正文"), "{r5}");

    // 负例 6：/list 缺 version -> 拒绝拼接，报 resume-version-mismatch
    let r6 = alice
        .dispatch_tool(
            "memory_call",
            &json!({ "tool": "resume", "args": { "workspace": r"D:\case\list-no-ver", "includeBody": true } }),
        )
        .await
        .unwrap();
    assert_eq!(r6["ok"], false, "{r6}");
    assert_eq!(r6["code"], "resume-version-mismatch", "{r6}");
    assert_eq!(r6["partial"], true, "{r6}");
    assert!(!r6.to_string().contains("摘要缺版本时不应拼接正文"), "{r6}");

    // 负例 7：/list 返回非整数 version（"v1"）-> 拒绝拼接，报 resume-version-mismatch
    let r7 = alice
        .dispatch_tool(
            "memory_call",
            &json!({ "tool": "resume", "args": { "workspace": r"D:\case\list-str-ver", "includeBody": true } }),
        )
        .await
        .unwrap();
    assert_eq!(r7["ok"], false, "{r7}");
    assert_eq!(r7["code"], "resume-version-mismatch", "{r7}");
    assert_eq!(r7["partial"], true, "{r7}");
    assert!(!r7.to_string().contains("摘要缺版本时不应拼接正文"), "{r7}");

    // 负例 8：/get 缺 version -> 拒绝拼接，报 resume-version-mismatch
    let r8 = alice
        .dispatch_tool(
            "memory_call",
            &json!({ "tool": "resume", "args": { "workspace": r"D:\case\get-no-ver", "includeBody": true } }),
        )
        .await
        .unwrap();
    assert_eq!(r8["ok"], false, "{r8}");
    assert_eq!(r8["code"], "resume-version-mismatch", "{r8}");
    assert_eq!(r8["partial"], true, "{r8}");
    assert!(!r8.to_string().contains("缺失 version 的正文"), "{r8}");
}

#[tokio::test]
async fn four_paths_fixed_sample_response_bytes_are_reproducible() {
    use console_office::bridge::OfficeBridge;
    use console_office::data::OfficeDataLayer;
    use console_office::http_api::build_router as build_office;
    use console_shared::store::ControlStore;
    use console_supervisor::server::{build_router as build_supervisor, SupervisorState};

    let _lock = env_lock().lock().await;
    let _env = EnvGuard::capture();
    std::env::remove_var("CONSOLE_WORKSPACE");
    std::env::set_var("GARDEN_PORT", "1");

    let tmp = TempDir::new().unwrap();
    let empty_ext = tmp.path().join("empty_extensions");
    std::fs::create_dir_all(&empty_ext).unwrap();
    std::env::set_var("UC_EXTENSIONS_DIR", &empty_ext);

    let data_root = tmp.path().join("local").join("data");
    let models_root = tmp.path().join("local").join("models");
    let layout = LocalLayout::from_roots(tmp.path().to_path_buf(), data_root.clone(), models_root);
    layout.ensure_dirs().unwrap();

    let l_ctrl = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l_off = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (mem_port, _mem_state) = spawn_memory(&data_root, "bench-tok".into()).await;
    let ports = Ports {
        control: l_ctrl.local_addr().unwrap().port(),
        office: l_off.local_addr().unwrap().port(),
        memory: mem_port,
        media: 1,
        git: 0,
    };

    let sup_state = SupervisorState::new(layout.clone(), ports, None);
    let token = sup_state.internal_token.clone();
    tokio::spawn(async move {
        axum::serve(l_ctrl, build_supervisor(sup_state)).await.unwrap();
    });

    let off_dl = OfficeDataLayer::new(data_root.join("office"), data_root.clone());
    let off_bridge = OfficeBridge::new(off_dl, token, String::new(), 1500);
    tokio::spawn(async move {
        axum::serve(l_off, build_office(off_bridge, ports.office)).await.unwrap();
    });

    let store = ControlStore::new(&data_root);
    let ws = r"D:\bench\uc-v1";
    for id in ["alice", "charlie"] {
        store
            .upsert_agent(id, Some(id), Some("test-model"), None, None, None, None, None)
            .unwrap();
    }
    store
        .register_session("charlie", "sess-charlie-bench", Some(ws), None)
        .unwrap();

    let srv = McpServer::new("charlie".into(), "charlie".into(), String::new(), layout, ports);

    // 预置工作区房间与 1 条固定交接条目（不计入 4 路径回包）
    let resolved_room = srv
        .dispatch_tool(
            "office_call",
            &json!({ "tool": "resolve_workspace", "args": { "path": ws, "create": true } }),
        )
        .await
        .unwrap();
    assert_eq!(resolved_room["ok"], true, "{resolved_room}");
    let room_id = resolved_room["room"]["id"].as_str().unwrap().to_string();
    let bound = srv
        .dispatch_tool(
            "console_bind_session",
            &json!({
                "purpose": "office",
                "roomId": &room_id,
                "sessionId": "sess-charlie-bench"
            }),
        )
        .await
        .unwrap();
    assert_eq!(bound["ok"], true, "{bound}");
    let seed = srv
        .dispatch_tool(
            "memory_write",
            &json!({
                "domain": "handover",
                "workspace": ws,
                "title": "固定样例交接",
                "text": "第一行摘要：阶段二已完成\n第二行正文：待复核清单。"
            }),
        )
        .await
        .unwrap();
    assert_eq!(seed["ok"], true, "{seed}");

    // 路径 1：发办公室消息（Office v2 office_call send）
    let p1 = srv
        .dispatch_tool(
            "office_call",
            &json!({
                "tool": "send",
                "args": {
                    "roomId": &room_id,
                    "sessionId": "sess-charlie-bench",
                    "body": "固定样例：请查收验收回执",
                    "mentions": [],
                    "replyPolicy": "none"
                }
            }),
        )
        .await
        .unwrap();
    assert_eq!(p1["ok"], true, "{p1}");
    let msg_id = p1["message"]["id"].as_str().unwrap().to_string();

    // 路径 2：读办公室消息（Office v2 office_call read_message）
    let p2 = srv
        .dispatch_tool(
            "office_call",
            &json!({ "tool": "read_message", "args": { "msgId": &msg_id } }),
        )
        .await
        .unwrap();
    assert_eq!(p2["ok"], true, "{p2}");

    // 路径 3a：恢复最近交接（默认摘要，不拉正文）
    let p3_summary = srv
        .dispatch_tool(
            "memory_call",
            &json!({ "tool": "resume", "args": { "workspace": ws } }),
        )
        .await
        .unwrap();
    assert_eq!(p3_summary["ok"], true, "{p3_summary}");

    // 路径 3b：恢复最近交接（includeBody: true）
    let p3_body = srv
        .dispatch_tool(
            "memory_call",
            &json!({ "tool": "resume", "args": { "workspace": ws, "includeBody": true } }),
        )
        .await
        .unwrap();
    assert_eq!(p3_body["ok"], true, "{p3_body}");

    // 路径 4：记一条短期池经验（memory_call remember -> POST /pool）
    let p4 = srv
        .dispatch_tool(
            "memory_call",
            &json!({
                "tool": "remember",
                "args": { "workspace": ws, "kind": "pitfall", "body": "固定样例经验：超时阈值 5 秒" }
            }),
        )
        .await
        .unwrap();
    assert_eq!(p4["ok"], true, "{p4}");

    // 测量口径：实际返回对象（serde_json::Value）紧凑 JSON 的 UTF-8 字节数，不含 JSON-RPC 协议封套
    let b1 = serde_json::to_string(&p1).unwrap().len();
    let b2 = serde_json::to_string(&p2).unwrap().len();
    let b3_summary = serde_json::to_string(&p3_summary).unwrap().len();
    let b3_body = serde_json::to_string(&p3_body).unwrap().len();
    let b4 = serde_json::to_string(&p4).unwrap().len();

    eprintln!(
        "FOUR_PATHS_COMPACT_JSON_BYTES (payload_only_no_jsonrpc_envelope): \
         office_v2_send={b1} office_v2_read={b2} memory_resume_summary={b3_summary} \
         memory_resume_body={b3_body} memory_remember={b4}"
    );

    assert!(b1 > 0 && b1 <= 768, "office_v2_send={b1} json={p1}");
    assert!(b2 > 0 && b2 <= 640, "office_v2_read={b2} json={p2}");
    assert!(b3_summary > 0 && b3_summary <= 320, "memory_resume_summary={b3_summary} json={p3_summary}");
    assert!(b3_body > b3_summary && b3_body <= 640, "memory_resume_body={b3_body} json={p3_body}");
    assert!(b4 > 0 && b4 <= 320, "memory_remember={b4} json={p4}");
}

#[tokio::test]
async fn episodic_draft_memory_call_uses_member_and_explicit_workspace() {
    let _lock=env_lock().lock().await;
    let _env=EnvGuard::capture();
    let tmp=TempDir::new().unwrap();
    let root=tmp.path().join("local").join("data");
    std::env::remove_var("CONSOLE_WORKSPACE");
    std::env::set_var("UC_EXTENSIONS_DIR",tmp.path().join("empty_extensions"));
    std::env::set_var("GARDEN_PORT","1");
    let (port,state)=spawn_memory(&root,"test-token".into()).await;
    let alice=make_server("alice",&tmp,port);
    let bob=make_server("bob",&tmp,port);
    let schema=alice.dispatch_tool("memory_call",&json!({"tool":"schema","args":{"name":"episodic_draft"}})).await.unwrap();
    assert!(schema.to_string().contains("episodic_draft"),"{schema}");
    let missing=alice.dispatch_tool("memory_call",&json!({"tool":"episodic_draft","args":{"title":"Draft","body":"Synthetic shared experience"}})).await.unwrap();
    assert_eq!(missing["code"],"workspace-required");
    std::env::set_var("CONSOLE_WORKSPACE","D:/demo");
    let created=alice.dispatch_tool("memory_call",&json!({"tool":"episodic_draft","args":{"title":"Draft","body":"Synthetic shared experience"}})).await.unwrap();
    assert_eq!(created["status"],"draft","{created}");
    let id=created["draftId"].as_i64().unwrap();
    // The other member cannot amend the original draft; even identical workspace & version isn't authorization.
    let attempt=bob.dispatch_tool("memory_call",&json!({"tool":"episodic_draft","args":{"workspace":"D:/demo","draftId":id,"expectedVersion":1,"title":"wrong","body":"wrong"}})).await;
    assert!(attempt.is_err() || attempt.unwrap()["ok"]==false);
    let db=state.main_db.lock().unwrap();
    let owner=db.query_row("SELECT owner_agent_id FROM episodic_items WHERE id=?",[id],|r|r.get::<_,String>(0)).unwrap();
    assert_eq!(owner,"alice");
    assert_eq!(db.query_row("SELECT COUNT(*) FROM episodic_vectors",[],|r|r.get::<_,i64>(0)).unwrap(),0);
}
