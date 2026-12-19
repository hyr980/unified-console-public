// 真起一个假插件，验「purpose=garden 直塞」在**真端口**上也成立。
mod common;
use serde_json::json;

#[tokio::test]
async fn live_plugin_receives_garden_brief_over_real_http() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = common::state_at(tmp.path(), common::test_limits());
    let (plugin, hits) = common::spawn_fake_plugin("test-token").await;
    let _run = common::connect(&st).await;
    common::presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    common::bind(&st, "fish", "garden", "sess-garden", &plugin);

    let (code, v) = common::post_json(
        &st,
        "/v1/debug/player-speech",
        json!({ "text": "fish，过来看看这朵花", "position": [0.0, 0.0] }),
    )
    .await;
    assert_eq!(code, axum::http::StatusCode::OK, "{v}");
    assert_eq!(v["wokeCount"], 1, "该真推出去一条：{v}");

    let h = hits.lock().unwrap();
    assert_eq!(h.len(), 1);
    assert_eq!(h[0]["purpose"], "garden");
    assert_eq!(h[0]["sessionId"], "sess-garden");
    let text = h[0]["text"].as_str().unwrap();
    println!("--- 真端口收到的简报 ---\n{text}\n---");
    assert!(text.contains("过来看看这朵花"));
    assert!(!text.contains("office_call"));
}
