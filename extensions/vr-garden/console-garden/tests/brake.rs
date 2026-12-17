//! 防 AI 聊没完的 3/8/10 句刹车（端到端）。
//!
//! # 这组测的是什么
//!
//! 单元测试（`src/brake.rs`）钉住了状态机的边界。这里钉的是
//! **接线**：刹车真的接在投递链上了吗？被拦下的角色是真的没收到唤醒吗？
//! 软提示真的出现在简报末尾了吗？
//!
//! # 两种档位的摆法
//!
//! - **有玩家在场档**：玩家在 5 米内（原点），两个 AI 也在 5 米内。
//!   所有 AI 加起来的 AI 发言累计到第 3 句就该停 AI→AI。
//! - **只有 AI 自聊档**：玩家站到 30 米外（离开听觉圈）。AI 第 8 句起带软提示，
//!   第 10 句熔断。
//!
//! ⚠️ 档位判据是「**玩家离发言点**的水平距离 ≤ 5 米」（见
//! `routing::HEARING_NEAR_M`），不是「玩家离每个收件人」。这点在
//! `brake::BrakeMode::from_player_distance` 的注释里也写了。

mod common;

use axum::http::StatusCode;
use serde_json::json;

use common::*;

/// 造一个「两个 AI 互相能听见、玩家在 5 米内」的现场。
async fn arena_with_player_near(st: &std::sync::Arc<console_garden::http::AppState>) -> String {
    let run = connect(st).await;
    // 玩家在原点
    presence(st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    presence(st, "cat", true, 3.0, 0.0, (0.0, 0.0)).await;
    run
}

/// 造一个「两个 AI 互相能听见、玩家在 30 米外」的现场。
async fn arena_ai_only(st: &std::sync::Arc<console_garden::http::AppState>) -> String {
    let run = connect(st).await;
    presence(st, "fish", true, 2.0, 0.0, (30.0, 0.0)).await;
    presence(st, "cat", true, 3.0, 0.0, (30.0, 0.0)).await;
    run
}

/// 让某个 AI 对某个目标定向说一句（走同一个调试入口，靠 `speakerId`+`directTo` 表达定向 @）。
///
/// 2026-12-17 联调优化后：AI 普通发言只记旁听历史、不唤醒也不占刹车计数；
/// 只有**定向 @**（`directTo`）才直转目标一次并计入 3/8/10 共享刹车。
async fn ai_says(
    st: &std::sync::Arc<console_garden::http::AppState>,
    who: &str,
    text: &str,
    at: (f64, f64),
) -> serde_json::Value {
    ai_says_to(st, who, text, at, if who == "fish" { "cat" } else { "fish" }).await
}

async fn ai_says_to(
    st: &std::sync::Arc<console_garden::http::AppState>,
    who: &str,
    text: &str,
    at: (f64, f64),
    to: &str,
) -> serde_json::Value {
    let (status, v) = post_json(
        st,
        "/v1/debug/player-speech",
        json!({ "speakerId": who, "text": text, "position": [at.0, at.1], "directTo": to }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "AI 定向发言失败：{v}");
    v
}

// ── 有玩家在场档：3 句就停 ────────────────────────────────────────────

/// 前 2 句 AI→AI 放行，**第 3 句起被拦**。
#[tokio::test]
async fn with_player_present_ai_to_ai_stops_at_the_third_line() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let (_host, hits) = spawn_fake_plugin("test-token").await;
    let _run = arena_with_player_near(&st).await;

    bind(&st, "fish", "garden", "sess-fish", &_host);
    bind(&st, "cat", "garden", "sess-cat", &_host);

    // fish 说第 1 句：cat 该收到（fish 自己不该收到自己）
    let v1 = ai_says(&st, "fish", "你看这朵花", (2.0, 0.0)).await;
    assert_eq!(v1["heard"], json!(["cat"]), "第 1 句该到 cat：{v1}");
    assert_eq!(v1["brakeBlocked"], json!([]), "第 1 句不该被拦");
    assert_eq!(v1["wokeCount"], 1);

    // cat 说第 2 句：fish 该收到
    let v2 = ai_says(&st, "cat", "嗯，有点蔫", (3.0, 0.0)).await;
    assert_eq!(v2["heard"], json!(["fish"]), "第 2 句该到 fish：{v2}");
    assert_eq!(v2["brakeBlocked"], json!([]));

    // fish 说第 3 句：**被刹车拦下，没人收到**
    let v3 = ai_says(&st, "fish", "可能是水少了", (2.0, 0.0)).await;
    assert_eq!(v3["heard"], json!(["cat"]), "路由层面仍确认 cat 听得到");
    assert_eq!(
        v3["brakeBlocked"],
        json!(["cat"]),
        "但第 3 句该被刹车拦下：{v3}"
    );
    assert_eq!(v3["wokeCount"], 0, "拦下的不该真发唤醒");
    assert!(
        v3["brakeReason"].as_str().unwrap().contains("3 句"),
        "原因要说清是 3 句阈值：{}",
        v3["brakeReason"]
    );

    // 只该有 2 条唤醒（第 1、2 句），第 3 句一条都不许发
    assert_eq!(
        hits.lock().unwrap().len(),
        2,
        "第 3 句被拦就不该有第 3 条唤醒"
    );
}

/// 玩家一开口立刻清零，AI→AI 重新可用。
#[tokio::test]
async fn player_speaking_resets_the_three_line_counter() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let (_host, _hits) = spawn_fake_plugin("test-token").await;
    let _run = arena_with_player_near(&st).await;
    bind(&st, "fish", "garden", "sess-fish", &_host);
    bind(&st, "cat", "garden", "sess-cat", &_host);

    // 先把三句额度用完
    ai_says(&st, "fish", "1", (2.0, 0.0)).await;
    ai_says(&st, "cat", "2", (3.0, 0.0)).await;
    let blocked = ai_says(&st, "fish", "3", (2.0, 0.0)).await;
    assert!(!blocked["brakeBlocked"].as_array().unwrap().is_empty());

    // 玩家开口（在原点，5 米内）
    let (status, pv) = post_json(
        &st,
        "/v1/debug/player-speech",
        json!({ "text": "你们别争了", "position": [0.0, 0.0] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pv}");
    assert_eq!(pv["brakeReason"], "玩家发言，刹车计数清零");

    // 现在 AI 又能说了
    let after = ai_says(&st, "fish", "好的", (2.0, 0.0)).await;
    assert_eq!(after["brakeBlocked"], json!([]), "清零后该放行：{after}");
    assert_eq!(after["wokeCount"], 1);
}

// ── 只有 AI 自聊档：8 句软提示、10 句熔断 ─────────────────────────────

/// 第 1–7 句不带提示，第 8、9 句带软提示，第 10 句熔断。
#[tokio::test]
async fn ai_only_hints_at_eight_and_hard_cuts_at_ten() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let (host, hits) = spawn_fake_plugin("test-token").await;
    let _run = arena_ai_only(&st).await;
    bind(&st, "fish", "garden", "sess-fish", &host);
    bind(&st, "cat", "garden", "sess-cat", &host);

    // 交替说，1..=7 句：都不带提示、都放行
    for i in 1..=7u32 {
        let (who, at) = if i % 2 == 1 {
            ("fish", (2.0, 0.0))
        } else {
            ("cat", (3.0, 0.0))
        };
        let v = ai_says(&st, who, &format!("第{i}句"), at).await;
        assert_eq!(v["hint"], false, "第 {i} 句不该带软提示：{v}");
        assert_eq!(v["brakeBlocked"], json!([]), "第 {i} 句不该被拦：{v}");
    }

    // 第 8 句：带提示，仍放行
    let v8 = ai_says(&st, "fish", "第8句", (2.0, 0.0)).await;
    assert_eq!(v8["hint"], true, "第 8 句该带软提示：{v8}");
    assert_eq!(v8["brakeBlocked"], json!([]), "第 8 句仍放行");
    assert_eq!(v8["wokeCount"], 1);

    // 第 9 句：仍在「8 句起」范围内，带提示、放行
    let v9 = ai_says(&st, "cat", "第9句", (3.0, 0.0)).await;
    assert_eq!(v9["hint"], true, "第 9 句仍在 8 句起之内");

    // 第 10 句：硬熔断
    let v10 = ai_says(&st, "fish", "第10句", (2.0, 0.0)).await;
    assert!(
        !v10["brakeBlocked"].as_array().unwrap().is_empty(),
        "第 10 句该熔断：{v10}"
    );
    assert_eq!(v10["wokeCount"], 0, "熔断后不该发唤醒");
    assert!(
        v10["brakeReason"].as_str().unwrap().contains("熔断"),
        "原因要说清是熔断：{}",
        v10["brakeReason"]
    );

    // 熔断后继续说不放行
    let v11 = ai_says(&st, "cat", "第11句", (3.0, 0.0)).await;
    assert!(!v11["brakeBlocked"].as_array().unwrap().is_empty());

    // 真发出去的唤醒里，第 8、9 句的正文末尾必须带那句话术原文
    {
        let h = hits.lock().unwrap();
        // 1..=7 每句 1 条，8、9 各 1 条，10、11 不发 ⇒ 共 9 条
        assert_eq!(h.len(), 9, "实际发了 {} 条", h.len());
        let hint_text = console_garden::brake::SOFT_HINT_TEXT;
        // 第 8 条是第 8 句，第 9 条是第 9 句
        for idx in [7usize, 8usize] {
            let text = h[idx]["text"].as_str().unwrap();
            assert!(
                text.contains(hint_text),
                "第 {} 条应当带软提示，实际：\n{text}",
                idx + 1
            );
            assert!(text.ends_with(hint_text), "提示该在最末一行");
        }
        // 第 7 条（第 7 句）不该带
        assert!(!h[6]["text"].as_str().unwrap().contains(hint_text));
    }
}

/// 熔断后玩家走近 5 米内 ⇒ 解锁（文档给的「玩家走近重开」条件）。
#[tokio::test]
async fn player_approaching_reopens_the_hard_cut() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let (host, _hits) = spawn_fake_plugin("test-token").await;
    let _run = arena_ai_only(&st).await;
    bind(&st, "fish", "garden", "sess-fish", &host);
    bind(&st, "cat", "garden", "sess-cat", &host);

    // 说到熔断
    for i in 1..=10u32 {
        let (who, at) = if i % 2 == 1 {
            ("fish", (2.0, 0.0))
        } else {
            ("cat", (3.0, 0.0))
        };
        ai_says(&st, who, &format!("{i}"), at).await;
    }
    let still_blocked = ai_says(&st, "fish", "还说吗", (2.0, 0.0)).await;
    assert!(!still_blocked["brakeBlocked"].as_array().unwrap().is_empty());

    // 玩家走近到 1 米（presence 会触发 on_player_approached）
    presence(&st, "fish", true, 2.0, 0.0, (1.0, 0.0)).await;

    let after = ai_says(&st, "fish", "你来了", (2.0, 0.0)).await;
    assert_eq!(
        after["brakeBlocked"],
        json!([]),
        "玩家走近后该解锁：{after}"
    );
}

/// 刹车状态能在 `/v1/status` 里看到（排障时不用猜）。
#[tokio::test]
async fn brake_state_is_visible_in_status() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let (host, _hits) = spawn_fake_plugin("test-token").await;
    let _run = arena_with_player_near(&st).await;
    bind(&st, "fish", "garden", "sess-fish", &host);
    bind(&st, "cat", "garden", "sess-cat", &host);

    ai_says(&st, "fish", "一句", (2.0, 0.0)).await;
    ai_says(&st, "cat", "两句", (3.0, 0.0)).await;

    let (_, s) = get_uri(&st, "/v1/status").await;
    let scenes = s["scenes"].as_array().unwrap();
    assert_eq!(scenes.len(), 1);
    assert_eq!(scenes[0]["brakeCount"], 2, "应当记到第 2 句：{s}");
    assert_eq!(scenes[0]["brakeLatched"], false);
}
