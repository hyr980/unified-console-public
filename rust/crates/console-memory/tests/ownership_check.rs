// `agent_key` 落库的集成测试（走真实 HTTP，不 mock 路由器）。
//
// ⚠️ 为什么必须有：`agent_key` 是**私有可见性的唯一判据**（旧 Node `visibility.mjs:60`）。
//    Rust 版原来那条 INSERT **压根没写这一列** ⇒ 落库永远是 `''`，
//    而 `''` 在判据里被当成"大家都能看" ⇒ **私有隔离根本没生效，且不报错**。
//    实测抓到的现象：fish 写的条目，codex 拿 id 直接读到了正文。
//
// 判据必须两边都验：
//   ① 正面：作者读得到自己写的
//   ② 反面：别人读不到
// 只验 ① 的话，"谁都能读"和"只有我能读"分不出来。
//
// ⚠️ 用真实 HTTP 而不是 mock：这条链路的坑（鉴权头、JSON 形状、状态码）
//    全在真实请求里，mock 掉就测不到了。

use console_memory::db::MemoryPaths;
use console_memory::http_api::{build_router, MemoryState};
use serde_json::{json, Value};
use std::path::PathBuf;
use tempfile::TempDir;

/// 起一个真实监听端口的内存态服务，返回 (TempDir, 基址, internal_token)
async fn spawn_memory() -> (TempDir, String, String) {
    let tmp = TempDir::new().unwrap();
    let root: PathBuf = tmp.path().to_path_buf();
    let tok = console_shared::env::mint_internal_token(&root);
    let paths = MemoryPaths::new(root.join("memory"), root.clone());
    let st = MemoryState::open(paths).expect("建 MemoryState 失败");
    let app = build_router(st);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    // 等它真的起来
    for _ in 0..50 {
        if reqwest::get(format!("http://127.0.0.1:{port}/health")).await.is_ok() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    (tmp, format!("http://127.0.0.1:{port}"), tok)
}

async fn post_json(base: &str, path: &str, body: Value) -> Value {
    let r = reqwest::Client::new()
        .post(format!("{base}{path}"))
        .json(&body)
        .send()
        .await
        .expect("请求失败");
    r.json().await.unwrap_or(json!({}))
}

async fn get_json(base: &str, path: &str) -> (u16, Value) {
    let r = reqwest::Client::new()
        .get(format!("{base}{path}"))
        .send()
        .await
        .expect("请求失败");
    let code = r.status().as_u16();
    (code, r.json().await.unwrap_or(json!({})))
}

fn id_of(w: &Value) -> i64 {
    w.get("data")
        .and_then(|d| d.get("id"))
        .and_then(|v| v.as_i64())
        .or_else(|| w.get("id").and_then(|v| v.as_i64()))
        .expect("写入没返回 id")
}

async fn get_json_with_headers(base: &str, path: &str, hdrs: &[(&str, &str)]) -> (u16, Value) {
    let mut req = reqwest::Client::new().get(format!("{base}{path}"));
    for (k, v) in hdrs {
        req = req.header(*k, *v);
    }
    let r = req.send().await.expect("请求失败");
    let code = r.status().as_u16();
    (code, r.json().await.unwrap_or(json!({})))
}

#[tokio::test]
async fn 私有条目的作者存进了_agent_key() {
    let (_tmp, base, _tok) = spawn_memory().await;

    let w = post_json(
        &base,
        "/remember",
        json!({
            "agent": "fish",
            "text": "私有隔离验证条目，够长能过校验",
            "category": "实测",
            "scope": "workspace",
        }),
    )
    .await;
    let id = id_of(&w);

    // ① 作者读得到，且 agentKey 真的是作者
    let (s1, mine) = get_json(&base, &format!("/get?id={id}&domain=memory&agent=fish")).await;
    assert_eq!(s1, 200, "作者自己读不到：{mine:?}");
    assert_eq!(
        mine.get("agentKey").and_then(|v| v.as_str()),
        Some("fish"),
        "agent_key 没存成作者 —— 这正是原来那个洞：存空串等于谁都能看"
    );

    // ② 别人读不到（这条才是私有隔离真正的判据）
    let (s2, other) = get_json(&base, &format!("/get?id={id}&domain=memory&agent=codex")).await;
    assert_ne!(s2, 200, "别人读到了私有条目：{other:?}");
}

#[tokio::test]
async fn 全局条目谁都读得到() {
    // 反面判据的对照：`scope='user-global'` **本来就该全局可见**。
    // 没有这一条，"全部拒绝"也会被当成"隔离生效"。
    let (_tmp, base, _tok) = spawn_memory().await;

    let w = post_json(
        &base,
        "/remember",
        json!({
            "agent": "fish",
            "text": "全局条目验证，这条本来就该大家能看",
            "category": "实测",
            "scope": "user-global",
        }),
    )
    .await;
    let id = id_of(&w);

    let (s, other) = get_json(&base, &format!("/get?id={id}&domain=memory&agent=codex")).await;
    assert_eq!(s, 200, "user-global 的条目别人应该能读：{other:?}");
}

#[tokio::test]
async fn 无身份调用不能绕过私有隔离_仅可信内部凭条可跨作者查看() {
    let (_tmp, base, tok) = spawn_memory().await;

    let priv_w = post_json(
        &base,
        "/remember",
        json!({
            "agent": "fish",
            "text": "私有条目：未报身份且无内部凭条时禁止直接读取",
            "category": "实测",
            "scope": "workspace",
        }),
    )
    .await;
    let priv_id = id_of(&priv_w);

    let glob_w = post_json(
        &base,
        "/remember",
        json!({
            "agent": "fish",
            "text": "全局条目：未报身份时仍允许读取 user-global",
            "category": "实测",
            "scope": "user-global",
        }),
    )
    .await;
    let glob_id = id_of(&glob_w);

    // 1. 无身份且无内部凭条 -> 私有条目 404，全局条目 200
    let (s_priv_anon, v_priv_anon) = get_json(&base, &format!("/get?id={priv_id}&domain=memory")).await;
    assert_eq!(s_priv_anon, 404, "无身份调用不应绕过私有隔离：{v_priv_anon:?}");

    let (s_glob_anon, v_glob_anon) = get_json(&base, &format!("/get?id={glob_id}&domain=memory")).await;
    assert_eq!(s_glob_anon, 200, "无身份调用仍应能读全局条目：{v_glob_anon:?}");

    // 2. 伪造内部凭条 -> 仍 404
    let (s_bad_tok, _) = get_json_with_headers(
        &base,
        &format!("/get?id={priv_id}&domain=memory"),
        &[("x-console-internal", "wrong-token")],
    )
    .await;
    assert_eq!(s_bad_tok, 404, "伪造内部凭条不应读取私有条目");

    // 3. 合法桌面 UI / 内部凭条（无 agent） -> 200
    let (s_ui, v_ui) = get_json_with_headers(
        &base,
        &format!("/get?id={priv_id}&domain=memory"),
        &[("x-console-internal", &tok)],
    )
    .await;
    assert_eq!(s_ui, 200, "持有有效 x-console-internal 的可信 UI 应可读私有条目：{v_ui:?}");

    // 4. 合法内部凭条 + 他人 x-mem3-agent -> 仍按显式调用者身份隔离（404）
    let (s_other_hdr, _) = get_json_with_headers(
        &base,
        &format!("/get?id={priv_id}&domain=memory"),
        &[("x-console-internal", &tok), ("x-mem3-agent", "codex")],
    )
    .await;
    assert_eq!(s_other_hdr, 404, "显式携带他人 x-mem3-agent 时仍须隔离");
}
