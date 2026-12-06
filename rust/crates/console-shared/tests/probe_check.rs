// probe 判据的集成测试：健康响应必须 Ready，各种"不健康"必须不是 Ready。
//
// ⚠️ 为什么必须有：原来的 `identify()` 拿到 JSON 就往下走，只看 `service` / `dataRoot`。
//    实测——stub 返回 HTTP 503 + `{"ok":false}`，照样判 `phase=ready` 并记下 backendPid。
//    后果是后端"半死"时托管以为它好好的，既不重启也不报错。
//
// 判据要能区分正反：**同一套代码，喂健康数据必须 Ready，喂不健康数据必须 Down**。
// 只有一边过不算。

use console_shared::probe::{identify, ProbeState};
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;

/// 起一个只答 /health 的假服务，返回它的端口
async fn spawn_fake(status_line: &'static str, body: serde_json::Value) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let mut buf = [0u8; 4096];
            let _ = tokio::io::AsyncReadExt::read(&mut sock, &mut buf).await;
            let body_str = body.to_string();
            let resp = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_str.len(),
                body_str
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });
    port
}

/// 假数据根（探针要拿它跟响应里的 dataRoot 比对，不必真存在）
fn fake_root() -> std::path::PathBuf {
    std::path::PathBuf::from("D:/probe-test-root")
}

#[tokio::test]
async fn 健康响应判就绪() {
    // 正面：没有这一条，"永远判 Down"也会被当成"判据有效"
    let client = reqwest::Client::new();
    let root = fake_root();
    let port = spawn_fake(
        "200 OK",
        json!({ "ok": true, "service": "office-bridge", "pid": 1234, "dataRoot": "D:/probe-test-root" }),
    )
    .await;
    let p = identify(&client, port, "office-bridge", 2000, Some(&root)).await;
    assert!(
        matches!(p.state, ProbeState::Ready),
        "健康的 /health 必须判 Ready，实际 {:?}（{}）",
        p.state,
        p.detail
    );
}

#[tokio::test]
async fn http_503_不能判就绪() {
    // 这就是复审抓到的那个洞
    let client = reqwest::Client::new();
    let root = fake_root();
    let port = spawn_fake(
        "503 Service Unavailable",
        json!({ "ok": false, "service": "office-bridge", "pid": 1234, "dataRoot": "D:/probe-test-root" }),
    )
    .await;
    let p = identify(&client, port, "office-bridge", 2000, Some(&root)).await;
    assert!(
        !matches!(p.state, ProbeState::Ready),
        "HTTP 503 被判成 Ready 了（原来就是这样），实际 {:?}",
        p.state
    );
    assert!(matches!(p.state, ProbeState::Down), "503 应判 Down，实际 {:?}", p.state);
}

#[tokio::test]
async fn ok_false_不能判就绪() {
    // 200 但正文说 ok:false —— 半死的服务会这么回
    let client = reqwest::Client::new();
    let root = fake_root();
    let port = spawn_fake(
        "200 OK",
        json!({ "ok": false, "service": "office-bridge", "pid": 1234, "dataRoot": "D:/probe-test-root" }),
    )
    .await;
    let p = identify(&client, port, "office-bridge", 2000, Some(&root)).await;
    assert!(
        !matches!(p.state, ProbeState::Ready),
        "ok:false 被判成 Ready 了，实际 {:?}",
        p.state
    );
}

#[tokio::test]
async fn 服务名不符判占用() {
    // 原有的判据不能被破坏：端口上跑的是别人，要说清楚是"占用"而不是"就绪"
    let client = reqwest::Client::new();
    let root = fake_root();
    let port = spawn_fake("200 OK", json!({ "ok": true, "service": "someone-else", "pid": 1 })).await;
    let p = identify(&client, port, "office-bridge", 2000, Some(&root)).await;
    assert!(
        matches!(p.state, ProbeState::Foreign),
        "服务名不符应判 Foreign，实际 {:?}",
        p.state
    );
}
