//! 私信监听后台循环的测试。
//!
//! ⚠️ 为什么必须有（复审阻断 B13）：Rust 版 `/api/im/watch` 只把 `watching = true`
//!    写进内存，**没有任何后台任务真的去轮询**。证据很直接：`ticks` 永远是 0。
//!    界面显示"正在监听"，实际一条也不会来 —— 它说自己醒着，其实在睡。
//!
//! 判据：开了监听之后 `ticks` **必须增长**。这是唯一能区分
//! "真的在跑"与"只是记了个标志"的观察点。

use console_bili::http_api::{build_router, BiliState};
use serde_json::{json, Value};
use std::path::PathBuf;
use tempfile::TempDir;

/// 起一套隔离的 bili 服务，返回基址与 state（要能观察 watch 状态）
async fn spawn_bili() -> (TempDir, String, BiliState) {
    let tmp = TempDir::new().unwrap();
    let root: PathBuf = tmp.path().to_path_buf();
    let data_dir = root.join("bili");
    std::fs::create_dir_all(&data_dir).unwrap();

    // 配置要显式打开 im 开关，否则严格校验会拒掉监听
    std::fs::write(
        data_dir.join("config.json"),
        json!({ "enabled": true, "im": true, "login": true, "recommend": true, "search": true, "watch": true }).to_string(),
    )
    .unwrap();

    let st = BiliState::new(data_dir, root, "http://127.0.0.1:1".to_string());
    let app = build_router(st.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (tmp, format!("http://127.0.0.1:{port}"), st)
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

async fn get_json(base: &str, path: &str) -> Value {
    // ⚠️ `/api/im/watch/state` 注册的是 POST（不是 GET）—— 第一版用 GET，
    //    拿到的是 405 的空 body，于是三条断言全红在一个跟代码无关的原因上。
    let r = reqwest::Client::new()
        .post(format!("{base}{path}"))
        .send()
        .await
        .expect("请求失败");
    r.json().await.unwrap_or(json!({}))
}

#[tokio::test]
async fn 开了监听之后ticks会涨() {
    let (_tmp, base, _st) = spawn_bili().await;

    // 用最短间隔（下限就是 15 秒，这里用 15000）
    let on = post_json(&base, "/api/im/watch", json!({ "on": true, "intervalMs": 15000 })).await;
    assert_eq!(on.get("ok").and_then(|v| v.as_bool()), Some(true), "开启监听失败：{on}");

    // ⚠️ 判据：等够一轮（15 秒）+ 余量
    //    上游是 127.0.0.1:1（连不上）⇒ 每轮都会失败，
    //    但**失败也算在跑**，所以 `lastTickAt` 会更新。
    //    用 `lastTickAt` 而不是 `ticks` 正因为这里拉不到数据：
    //    `ticks` 只统计成功的轮次，而"循环在跑"的证据是 `lastTickAt` 变化。
    let before = get_json(&base, "/api/im/watch/state").await;
    let before_at = before.get("lastTickAt").cloned().unwrap_or(Value::Null);

    tokio::time::sleep(std::time::Duration::from_secs(18)).await;

    let after = get_json(&base, "/api/im/watch/state").await;
    let after_at = after.get("lastTickAt").cloned().unwrap_or(Value::Null);

    assert!(
        after.get("watching").and_then(|v| v.as_bool()) == Some(true),
        "监听状态丢了：{after}"
    );
    assert_ne!(
        before_at, after_at,
        "开了监听但没有任何一轮巡检发生（lastTickAt 没变）—— \
         说明只是记了个标志、没有后台循环在跑。before={before_at:?} after={after_at:?}"
    );
}

#[tokio::test]
async fn 关掉之后不再跑() {
    let (_tmp, base, _st) = spawn_bili().await;

    post_json(&base, "/api/im/watch", json!({ "on": true, "intervalMs": 15000 })).await;

    // ⚠️ 先等**一轮真的跑完**，再关。
    //    第一版开启后立刻关，读到的 `lastTickAt` 还是 null，
    //    于是 `assert_eq!(null, null)` 过了、"循环没退出"却误判成失败 ——
    //    踩的是测试自己的竞态：关得太早，压根没有"关之前的状态"可比。
    tokio::time::sleep(std::time::Duration::from_secs(17)).await;
    let st1 = get_json(&base, "/api/im/watch/state").await;
    let at1 = st1.get("lastTickAt").cloned().unwrap_or(Value::Null);
    assert!(
        !at1.is_null(),
        "等了一轮却没有巡检记录，监听压根没起来：{st1}"
    );

    let off = post_json(&base, "/api/im/watch", json!({ "on": false })).await;
    assert_eq!(off.get("ok").and_then(|v| v.as_bool()), Some(true), "关闭失败：{off}");

    tokio::time::sleep(std::time::Duration::from_secs(18)).await;

    let st2 = get_json(&base, "/api/im/watch/state").await;
    let at2 = st2.get("lastTickAt").cloned().unwrap_or(Value::Null);

    assert_eq!(
        st2.get("watching").and_then(|v| v.as_bool()),
        Some(false),
        "关了之后 watching 还是 true：{st2}"
    );
    assert_eq!(
        at1, at2,
        "关掉监听之后还有巡检在跑（lastTickAt 变了）—— 循环没退出。关前={at1:?} 关后={at2:?}"
    );
}

#[tokio::test]
async fn 状态里能看到失败原因() {
    // ⚠️ 没有这一格，"监听一直失败"与"监听正常但没新消息"在状态里完全一样，
    //    排查时分不出来是"没消息"还是"根本连不上"。
    let (_tmp, base, _st) = spawn_bili().await;
    post_json(&base, "/api/im/watch", json!({ "on": true, "intervalMs": 15000 })).await;
    tokio::time::sleep(std::time::Duration::from_secs(17)).await;

    let st = get_json(&base, "/api/im/watch/state").await;
    // 这里上游确实连不上（127.0.0.1:1），所以 lastError 应当有值
    assert!(
        st.get("lastError").map(|v| !v.is_null()).unwrap_or(false),
        "连不上却没有任何错误记录：{st}"
    );
}

#[tokio::test]
async fn 严格配置没开会拒掉() {
    // 反面判据：配置没开 im 时必须明确拒绝，而不是"开了但什么都不做"
    let tmp = TempDir::new().unwrap();
    let root: PathBuf = tmp.path().to_path_buf();
    let data_dir = root.join("bili");
    std::fs::create_dir_all(&data_dir).unwrap();
    // 故意不写 config.json（严格校验会失败）
    let st = BiliState::new(data_dir, root, "http://127.0.0.1:1".to_string());
    let app = build_router(st);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base = format!("http://127.0.0.1:{port}");

    let r = post_json(&base, "/api/im/watch", json!({ "on": true })).await;
    assert_eq!(r.get("ok").and_then(|v| v.as_bool()), Some(false), "配置没开却放行了：{r}");
    assert_eq!(
        r.get("watching").and_then(|v| v.as_bool()),
        Some(false),
        "被拒了却把 watching 置成了 true：{r}"
    );
}
