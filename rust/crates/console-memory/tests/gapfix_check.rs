//! 2026-12-14 迁移漏项补齐的集成测试：/remember(dryRun/force/审类目)、/edit 字段与语义、/write 按路径填表、audit 落库。
//!
//! 只用临时目录里的真 HTTP 服务；判据读 SQLite，不信回执自报。

use console_memory::db::MemoryPaths;
use console_memory::http_api::{build_router, MemoryState};
use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::TempDir;

async fn spawn_memory() -> (TempDir, String, MemoryPaths) {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_path_buf();
    let paths = MemoryPaths::new(root.join("memory"), root.clone());
    let st = MemoryState::open(paths.clone()).expect("建 MemoryState 失败");
    let app = build_router(st);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    for _ in 0..50 {
        if reqwest::get(format!("http://127.0.0.1:{port}/health")).await.is_ok() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    (tmp, format!("http://127.0.0.1:{port}"), paths)
}

async fn post(base: &str, path: &str, body: Value) -> (u16, Value) {
    post_headers(base, path, body, &[]).await
}

async fn post_headers(base: &str, path: &str, body: Value, headers: &[(&str, &str)]) -> (u16, Value) {
    let mut req = reqwest::Client::new()
        .post(format!("{base}{path}"))
        .json(&body);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let r = req.send().await.expect("请求失败");
    let code = r.status().as_u16();
    (code, r.json().await.unwrap_or(json!({})))
}

async fn get_headers(base: &str, path: &str, headers: &[(&str, &str)]) -> (u16, Value) {
    let mut req = reqwest::Client::new().get(format!("{base}{path}"));
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let r = req.send().await.expect("请求失败");
    let code = r.status().as_u16();
    (code, r.json().await.unwrap_or(json!({})))
}

#[tokio::test]
async fn remember_creates_audit_and_supports_dryrun_and_force() {
    let (_tmp, base, paths) = spawn_memory().await;
    // 先建一个类目，供显式 category 使用
    {
        let c = Connection::open(paths.main_db()).unwrap();
        c.execute("INSERT INTO categories(seq,name,created_at) VALUES (1,'方法论',0),(2,'外部工具',0)", []).unwrap();
    }
    // dryRun：不落库、返回 mode=dry-run
    let (code, dry) = post(&base, "/remember", json!({"text":"这是一条用于测试 dryRun 的条目内容","domain":"memory","dryRun":true})).await;
    assert_eq!(code, 200, "{dry}");
    assert_eq!(dry["mode"], "dry-run");
    assert_eq!(dry["dryRun"], true);
    {
        let c = Connection::open(paths.main_db()).unwrap();
        let n: i64 = c.query_row("SELECT COUNT(*) FROM items WHERE domain='memory'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "dryRun 写库了");
    }
    // 真写
    let (code, created) = post(&base, "/remember", json!({"text":"这是第一条正式写入的方法论条目内容","domain":"memory","by":"tester"})).await;
    assert_eq!(code, 200, "{created}");
    assert_eq!(created["mode"], "created");
    assert_eq!(created["category"], "方法论");
    let id = created["id"].as_i64().unwrap();
    {
        let c = Connection::open(paths.main_db()).unwrap();
        let (action, actor, fields): (String, String, String) = c
            .query_row("SELECT action, actor, fields FROM audit WHERE item_id=? ORDER BY id DESC LIMIT 1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(action, "create");
        assert_eq!(actor, "tester");
        assert!(fields.contains("create"));
    }
    // force:true 且内容近乎相同（没有向量模型时也不会并，但 force 至少不报 merge）
    let (code, forced) = post(&base, "/remember", json!({"text":"这是第一条正式写入的方法论条目内容","domain":"memory","force":true})).await;
    assert_eq!(code, 200);
    assert_eq!(forced["mode"], "created", "force:true 不该并回：{forced}");
}

#[tokio::test]
async fn edit_supports_full_replace_append_fields_and_writes_audit() {
    let (_tmp, base, paths) = spawn_memory().await;
    {
        let c = Connection::open(paths.main_db()).unwrap();
        c.execute("INSERT INTO categories(seq,name,created_at) VALUES (1,'方法论',0)", []).unwrap();
    }
    let (_, w) = post(&base, "/remember", json!({"text":"alpha alpha beta 这是一条用于编辑测试的条目","domain":"memory","category":"方法论"})).await;
    let id = w["id"].as_i64().unwrap();
    // replace 全部命中（旧 editItem 语义：split/join 全局替换）
    let (code, r) = post(&base, "/edit", json!({"id":id, "replace":[{"find":"alpha","with":"ALPHA"}], "expectedVersion":1})).await;
    assert_eq!(code, 200, "{r}");
    assert_eq!(r["version"], 2);
    let body: String = Connection::open(paths.main_db()).unwrap()
        .query_row("SELECT body FROM items WHERE id=?", [id], |r| r.get(0)).unwrap();
    assert!(!body.contains("alpha "), "只换了第一处：{body}");
    assert!(body.contains("ALPHA ALPHA beta"), "应全部替换：{body}");
    // append 规范化 + 多字段
    let (code, r) = post(&base, "/edit", json!({
        "id": id, "append": "尾部追加", "summary":"新摘要", "aliases":["别名A"],
        "verified": true, "track":"user", "scope":"workspace", "pinned": true, "section": "组1",
        "injectKind":"index", "origin":"merged:test", "domain":"memory", "by":"editor", "note":"测试编辑"
    })).await;
    assert_eq!(code, 200, "{r}");
    let changed = r["changed"].as_array().unwrap();
    let has = |k: &str| changed.iter().any(|c| c.as_str() == Some(k));
    for k in ["append", "summary", "aliases", "verified", "track", "scope", "pinned", "section", "inject_kind", "origin", "domain"] {
        assert!(has(k), "changed 缺 {k}：{changed:?}");
    }
    let c = Connection::open(paths.main_db()).unwrap();
    let (body2, track, scope, pinned, inject, summary, ver): (String,String,String,i64,String,String,i64) = c.query_row(
        "SELECT body, track, scope, pinned, inject_kind, summary, version FROM items WHERE id=?", [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))).unwrap();
    assert!(body2.ends_with("\n\n尾部追加\n"), "append 未规范化：{body2:?}");
    assert_eq!((track.as_str(), scope.as_str(), pinned, inject.as_str()), ("user","workspace",1,"index"));
    assert_eq!(summary, "新摘要");
    assert_eq!(ver, 3);
    // audit 应有 update 记录
    let (action, actor, note): (String,String,String) = c.query_row(
        "SELECT action, actor, COALESCE(note,'') FROM audit WHERE item_id=? ORDER BY id DESC LIMIT 1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    assert_eq!((action.as_str(), actor.as_str(), note.as_str()), ("update", "editor", "测试编辑"));
    // 没给任何改动 → 400
    let (code, e) = post(&base, "/edit", json!({"id":id})).await;
    assert_eq!(code, 400, "{e}");
    // 非法状态 → 400
    let (code, _) = post(&base, "/edit", json!({"id":id, "status":"bogus"})).await;
    assert_eq!(code, 400);
}

#[tokio::test]
async fn write_by_path_routes_to_items_handover_and_memos() {
    let (_tmp, base, paths) = spawn_memory().await;
    // 缺 path
    let (code, e) = post(&base, "/write", json!({"text":"没有 path 的写入请求内容"})).await;
    assert_eq!(code, 400);
    assert!(e["error"].as_str().unwrap().contains("path 必填"), "{e}");
    // 未知路径
    let (code, e) = post(&base, "/write", json!({"path":"no/such","text":"未知路径写入测试内容"})).await;
    assert_eq!(code, 400);
    assert!(e["error"].as_str().unwrap().contains("没有这个目录"), "{e}");
    // 目录存在但不可写
    let (code, e) = post(&base, "/write", json!({"path":"dynamic","text":"不可写目录测试内容"})).await;
    assert_eq!(code, 400);
    assert!(e["error"].as_str().unwrap().contains("不是可以写入的表"), "{e}");
    // static/memory
    let (code, r) = post(&base, "/write", json!({"path":"static/memory","text":"按路径写入静态层记忆的一条内容"})).await;
    assert_eq!(code, 200, "{r}");
    assert_eq!(r["path"], "static/memory");
    assert_eq!(r["domain"], "memory");
    let id = r["id"].as_i64().unwrap();
    // static/handover 落 handover.db
    let (code, r) = post(&base, "/write", json!({"path":"static/handover","text":"按路径写入交接库的一条交接内容","workspace":"D:/work/projX"})).await;
    assert_eq!(code, 200, "{r}");
    assert_eq!(r["domain"], "handover");
    assert_eq!(r["category"], "交接\\projX");
    let hid = r["id"].as_i64().unwrap();
    assert!(hid > 1_000_000);
    {
        let h = Connection::open(paths.handover_db()).unwrap();
        let n: i64 = h.query_row("SELECT COUNT(*) FROM items WHERE id=?", [hid], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "handover 没写进交接库");
        let m = Connection::open(paths.main_db()).unwrap();
        let n2: i64 = m.query_row("SELECT COUNT(*) FROM items WHERE id=?", [id], |r| r.get(0)).unwrap();
        assert_eq!(n2, 1);
    }
    // dynamic/persona: 新建后 pinned=1 inject_kind='always'
    let (code, r) = post(&base, "/write", json!({"path":"dynamic/persona","text":"这是人设卡写入测试的一条内容","category":"方法论"})).await;
    assert_eq!(code, 200, "{r}");
    let pid = r["id"].as_i64().unwrap();
    {
        let m = Connection::open(paths.main_db()).unwrap();
        let (pinned, inject): (i64, String) = m.query_row("SELECT pinned, inject_kind FROM items WHERE id=?", [pid], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((pinned, inject.as_str()), (1, "always"));
    }
    // dynamic/builtin/agent：topic 校验 + 身份绑定 + 写进 memos
    // 缺身份拒绝（400）
    let (code, _) = post(&base, "/write", json!({"path":"dynamic/builtin/agent","text":"缺身份不该落库","topic":"红线"})).await;
    assert_eq!(code, 400);
    // 跨成员伪造 body.agentId 拒绝（403）
    let (code, _) = post_headers(
        &base,
        "/write",
        json!({"path":"dynamic/builtin/agent","text":"越权冒充 fish","topic":"红线","agentId":"fish"}),
        &[("x-mem3-agent", "codex")],
    )
    .await;
    assert_eq!(code, 403);
    // 带匹配 x-mem3-agent 正常落库
    let (code, r) = post_headers(
        &base,
        "/write",
        json!({"path":"dynamic/builtin/agent","text":"这是一条写进我的规矩永久档的内容","topic":"红线","agentId":"fish"}),
        &[("x-mem3-agent", "fish")],
    )
    .await;
    assert_eq!(code, 200, "{r}");
    assert_eq!(r["topic"], "红线");
    assert!(r["table"].as_str().unwrap().contains("memos@agents/fish.db"), "{r}");
    // 非法 topic
    let (code, e) = post_headers(
        &base,
        "/write",
        json!({"path":"dynamic/builtin/agent","text":"topic 不合法的写入测试内容","topic":"随便","agentId":"fish"}),
        &[("x-mem3-agent", "fish")],
    )
    .await;
    assert_eq!(code, 400, "{e}");
    assert!(e["error"].as_str().unwrap().contains("不合法"), "{e}");
    // dryRun memos 不落库
    let (code, r) = post_headers(
        &base,
        "/write",
        json!({"path":"dynamic/builtin/agent","text":"dryRun 的永久档内容不该落库","topic":"做事","agentId":"fish","dryRun":true}),
        &[("x-mem3-agent", "fish")],
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(r["dryRun"], true);

    // /get 认 x-mem3-agent 请求头：codex 不带 ?agent= 也不能偷看 fish 的私有条目
    let (_, priv_res) = post(
        &base,
        "/remember",
        json!({"agent":"fish","text":"fish 的私有工作区条目内容用于测试请求头隔离","category":"方法论","scope":"workspace"}),
    )
    .await;
    let priv_id = priv_res["id"].as_i64().unwrap();
    let (code, _) = get_headers(&base, &format!("/get?id={priv_id}&domain=memory"), &[("x-mem3-agent", "codex")]).await;
    assert_eq!(code, 404, "带 x-mem3-agent: codex 不应读到 fish 的私有条目");
    let (code, _) = get_headers(&base, &format!("/get?id={priv_id}&domain=memory&agent=fish"), &[("x-mem3-agent", "codex")]).await;
    assert_eq!(code, 404, "x-mem3-agent: codex 不能通过 ?agent=fish 伪造身份");
    let (code, _) = get_headers(&base, &format!("/get?id={priv_id}&domain=memory"), &[("x-mem3-agent", "fish")]).await;
    assert_eq!(code, 200);

    // /export 拒绝越界 outDir
    let (code, _) = post(&base, "/export", json!({"domain":"memory","outDir":"../outside_export"})).await;
    assert_eq!(code, 403);
}
