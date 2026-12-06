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

/// 起一个真实监听端口的内存态服务，返回基址
async fn spawn_memory() -> (TempDir, String) {
    let tmp = TempDir::new().unwrap();
    let root: PathBuf = tmp.path().to_path_buf();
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
    (tmp, format!("http://127.0.0.1:{port}"))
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

#[tokio::test]
async fn 私有条目的作者存进了_agent_key() {
    let (_tmp, base) = spawn_memory().await;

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
    let (_tmp, base) = spawn_memory().await;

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
async fn 不报身份时维持原样() {
    // 界面/CLI 那条路不传 agent，收紧会让它们全部 404。
    // 这是故意留的兼容，不是漏判 —— 写成测试免得以后被"顺手收紧"改坏。
    let (_tmp, base) = spawn_memory().await;

    let w = post_json(
        &base,
        "/remember",
        json!({
            "agent": "fish",
            "text": "不报身份兼容验证条目",
            "category": "实测",
            "scope": "workspace",
        }),
    )
    .await;
    let id = id_of(&w);

    let (s, v) = get_json(&base, &format!("/get?id={id}&domain=memory")).await;
    assert_eq!(s, 200, "不报身份时应当照旧能读：{v:?}");
}
