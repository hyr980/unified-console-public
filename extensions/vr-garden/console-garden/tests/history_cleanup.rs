//! 历史清理：投递之后回执游标必须推进，否则 `host_history` 永不清理。

mod common;
use serde_json::json;

/// ⚠️ 这条守的是「拆掉 `/v1/hosts/ack` 之后游标没人推」那个洞。
///
/// 判据：同一次投递之后，`host_cursor.acked_seq` 必须等于刚写的那条 seq。
/// 不推进的话 `Store::prune` 永远删不掉历史（它的 SQL 要求
/// `seq <= acked_seq`），一场长会话能把库撑到几百 MB。
#[tokio::test]
async fn delivery_advances_the_history_ack_cursor() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = common::state_at(tmp.path(), common::test_limits());
    let _run = common::connect(&st).await;
    common::presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;

    let (code, v) = common::post_json(
        &st,
        "/v1/debug/player-speech",
        json!({ "text": "一句话", "position": [0.0, 0.0] }),
    )
    .await;
    assert_eq!(code, axum::http::StatusCode::OK, "{v}");
    assert_eq!(
        v["wokeCount"], 0,
        "没绑定时送不出去（但这不影响历史与游标）"
    );

    let store = st.store.lock().unwrap();
    let acked = store
        .host_acked_seq(v["sceneRunId"].as_str().unwrap(), "fish")
        .unwrap();
    assert!(acked >= 1, "投递后回执游标必须推进到至少 1，实际 {acked}");

    // 历史确实写进去了（游标推进不能是空转）
    let rows = store
        .history(v["sceneRunId"].as_str().unwrap(), "fish", None, 10)
        .unwrap();
    assert_eq!(rows.len(), 1, "该有一条历史：{rows:?}");
    assert_eq!(rows[0].0, acked, "游标该正好等于最后写的那条 seq");
}
