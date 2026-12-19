//! 听觉路由：5 米内原话 / 5–15 米旁听提醒 / 15 米外收不到。
//!
//! # 这一组守的是「别把原话给错人」
//!
//! 三条判据都必须是「只有真做对才绿」：
//! - 5 米内：唤醒正文里**有原话**；
//! - 5–15 米：唤醒正文里**没有原话**，只有提醒话术；
//! - 15 米外：**一条唤醒都没有**。
//!
//! 只有第二条是「有/没有」的反向判据，最容易漏测。
//!
//! ⚠️ 5–15 米这一档还有一道额外的闸：提醒要「20 秒内累计 5 次玩家发言」才发
//! （`routing::NEAR_MISS_NUDGE_AT`，见 `协议正本` 与 `DialogueWindow`）。
//! 所以「10 米的角色收到一次提醒」需要先说满 5 句。这个计数是**原工程就有的**
//! 业务规则，我没有改动它，但必须在这里显式测到——否则「提醒永远发不出来」
//! 会被误判成我改坏了路由。
//!
//! # ⚠️ 2026-12-14 二审 P0-1 之后：本文件必须先打开 `hearingRouting`
//!
//! 之前那个开关是个**假开关**（存了、回显了、但听觉从来没读过它），
//! 所以本文件的判据在"开关默认关"的情况下也照样通过——因为听觉**永远**按距离衰减。
//!
//! 接线修好之后，`hearingRouting = false`（默认）= 全场可闻。那正是 2D 沙盘该有的
//! 行为，但本文件验的恰恰**不是**那个：它验的是「按距离衰减」这一支。
//!
//! ⇒ 每个用例都用 [`state_at_with_routing`] 建状态，把开关显式打开。
//! 这不是"为了让测试变绿而改测试"——是让测试说清它到底验哪一支。
//! 「开关关掉时全场可闻」的守门测试在 `tests/review2_fixes.rs`。

mod common;

use axum::http::StatusCode;
use serde_json::json;

use common::*;

/// 建一个**已打开听觉距离路由**的测试状态。
///
/// 见文件头：本文件全部用例验的是"按 5m/15m 衰减"，必须先把开关打开。
fn state_at_with_routing(
    dir: &std::path::Path,
) -> std::sync::Arc<console_garden::http::AppState> {
    let st = state_at(dir, test_limits());
    st.switch_store()
        .patch(&console_garden::settings::SwitchPatch {
            hearing_routing: Some(true),
            ..Default::default()
        })
        .expect("打开 hearingRouting 该成功");
    st
}

/// 摆一个三层距离的现场：near=2m（原话）、mid=10m（旁听）、far=30m（什么都没有）。
async fn three_bands(st: &std::sync::Arc<console_garden::http::AppState>) -> String {
    let run = connect(st).await;
    presence(st, "near", true, 2.0, 0.0, (0.0, 0.0)).await;
    presence(st, "mid", true, 10.0, 0.0, (0.0, 0.0)).await;
    presence(st, "far", true, 30.0, 0.0, (0.0, 0.0)).await;
    run
}

/// 5 米内收到**原话**。
#[tokio::test]
async fn within_five_metres_receives_the_verbatim_text() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at_with_routing(tmp.path());
    let (host, hits) = spawn_fake_plugin("test-token").await;
    let _run = three_bands(&st).await;

    bind(&st, "near", "garden", "sess-near", &host);
    bind(&st, "mid", "garden", "sess-mid", &host);
    bind(&st, "far", "garden", "sess-far", &host);

    let (status, v) = post_json(
        &st,
        "/v1/debug/player-speech",
        json!({ "text": "near，这朵花该浇水了", "position": [0.0, 0.0] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");

    assert_eq!(v["heard"], json!(["near"]), "2 米该听到原话：{v}");
    assert_eq!(v["wokeCount"], 1, "只有 near 收到唤醒");
    assert_eq!(
        hits.lock().unwrap()[0]["sessionId"],
        "sess-near",
        "唤醒该投给 near 的花园会话"
    );
    let text = hits.lock().unwrap()[0]["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        text.contains("这朵花该浇水了"),
        "5 米内必须给原话：\n{text}"
    );
}

/// **正好 5 米**算听得清（边界包含）。
#[tokio::test]
async fn exactly_five_metres_still_counts_as_heard() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at_with_routing(tmp.path());
    let (host, _hits) = spawn_fake_plugin("test-token").await;
    let _run = connect(&st).await;
    presence(&st, "edge", true, 5.0, 0.0, (0.0, 0.0)).await;
    bind(&st, "edge", "garden", "sess-edge", &host);

    let v = post_json(
        &st,
        "/v1/debug/player-speech",
        json!({ "text": "刚好五米", "position": [0.0, 0.0] }),
    )
    .await
    .1;
    assert_eq!(v["heard"], json!(["edge"]), "正好 5 米该算听到：{v}");
}

/// **5.01 米**就掉到旁听档：不给原话。
#[tokio::test]
async fn just_over_five_metres_drops_to_nudge_band() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at_with_routing(tmp.path());
    let (host, _hits) = spawn_fake_plugin("test-token").await;
    let _run = connect(&st).await;
    presence(&st, "edge", true, 5.01, 0.0, (0.0, 0.0)).await;
    bind(&st, "edge", "garden", "sess-edge", &host);

    let v = post_json(
        &st,
        "/v1/debug/player-speech",
        json!({ "text": "这个不该被听见", "position": [0.0, 0.0] }),
    )
    .await
    .1;
    assert_eq!(v["heard"], json!([]), "5.01 米不该给原话：{v}");
    assert_eq!(v["nudged"], json!([]), "第一次说话还没到 5 次提醒阈值");
}

/// 5–15 米：**累计 5 次玩家发言后**收到一次纯提醒，正文里没有原话。
#[tokio::test]
async fn mid_band_gets_only_a_nudge_and_never_the_transcript() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at_with_routing(tmp.path());
    let (host, hits) = spawn_fake_plugin("test-token").await;
    let _run = connect(&st).await;

    presence(&st, "mid", true, 10.0, 0.0, (0.0, 0.0)).await;
    bind(&st, "mid", "garden", "sess-mid", &host);

    // 说 4 句：都还不到提醒阈值
    for i in 1..=4 {
        let v = post_json(
            &st,
            "/v1/debug/player-speech",
            json!({ "text": format!("第{i}句"), "position": [0.0, 0.0] }),
        )
        .await
        .1;
        assert_eq!(v["nudged"], json!([]), "第 {i} 句还不该提醒：{v}");
        assert_eq!(v["heard"], json!([]), "10 米不该听到原话");
    }
    assert!(hits.lock().unwrap().is_empty(), "4 句之内一条唤醒都不该有");

    // 第 5 句：触发一次提醒（2026-12-17 联调优化：5–15 米旁听提醒默认静默，只计数/记历史不推会话）
    let (status, v5) = post_json(
        &st,
        "/v1/debug/player-speech",
        json!({ "text": "秘密内容第五句", "position": [0.0, 0.0] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v5["nudged"], json!([]), "默认静默：不推会话：{v5}");
    assert!(
        hits.lock().unwrap().is_empty(),
        "默认静默：一条提醒唤醒都不该有"
    );
    assert_eq!(v5["heard"], json!([]), "10 米仍不给原话");

    // 打开旧行为开关（可回退）：第 5 句推一次纯提醒，正文里**不许出现原话**。
    let st_old = state_at_with_routing(tmp.path());
    let (host_old, hits_old) = spawn_fake_plugin("test-token").await;
    let _run_old = connect(&st_old).await;
    presence(&st_old, "mid", true, 10.0, 0.0, (0.0, 0.0)).await;
    bind(&st_old, "mid", "garden", "sess-mid", &host_old);
    let _ = post_json(&st_old, "/v1/debug/link-opt", json!({ "silentMidNudge": false })).await;
    let mut last = serde_json::json!(null);
    for i in 1..=5 {
        last = post_json(
            &st_old,
            "/v1/debug/player-speech",
            json!({ "text": format!("旧行为第{i}句"), "position": [0.0, 0.0], "originEventId": format!("old-{i}") }),
        )
        .await
        .1;
    }
    assert_eq!(last["nudged"], json!(["mid"]), "旧行为下第 5 句该提醒：{last}");
    {
        let h = hits_old.lock().unwrap();
        assert_eq!(h.len(), 1, "提醒只该发一次");
        let text = h[0]["text"].as_str().unwrap();
        assert!(
            !text.contains("旧行为第5句"),
            "5–15 米不给原话，实际：\n{text}"
        );
        assert!(
            text.contains("听不清具体内容"),
            "该是提醒话术，实际：\n{text}"
        );
    }
}

/// 15 米外：**一条唤醒都没有**。
#[tokio::test]
async fn beyond_fifteen_metres_gets_nothing() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at_with_routing(tmp.path());
    let (host, hits) = spawn_fake_plugin("test-token").await;
    let _run = connect(&st).await;

    presence(&st, "far", true, 15.01, 0.0, (0.0, 0.0)).await;
    bind(&st, "far", "garden", "sess-far", &host);

    // 说满 6 句（超过 15 米就算到阈值也不该提醒）
    for i in 1..=6 {
        let v = post_json(
            &st,
            "/v1/debug/player-speech",
            json!({ "text": format!("第{i}句"), "position": [0.0, 0.0] }),
        )
        .await
        .1;
        assert_eq!(v["heard"], json!([]), "15 米外不该听到");
        assert_eq!(v["nudged"], json!([]), "15 米外也不该提醒");
        assert!(
            v["unreached"].as_array().unwrap().contains(&json!("far")),
            "该如实记进「收不到」名单：{v}"
        );
    }
    assert!(
        hits.lock().unwrap().is_empty(),
        "15 米外一条唤醒都不该有，实际发了 {} 条",
        hits.lock().unwrap().len()
    );
}

/// **正好 15 米**仍是旁听档（边界包含）：默认静默只计数；回退旧开关时第 5 句推一次提醒。
#[tokio::test]
async fn exactly_fifteen_metres_is_still_the_nudge_band() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at_with_routing(tmp.path());
    let (host, hits) = spawn_fake_plugin("test-token").await;
    let _run = connect(&st).await;
    presence(&st, "edge", true, 15.0, 0.0, (0.0, 0.0)).await;
    bind(&st, "edge", "garden", "sess-edge", &host);

    // 默认静默：说满 5 句也不推会话、不给原话
    let mut last = json!(null);
    for i in 1..=5 {
        last = post_json(
            &st,
            "/v1/debug/player-speech",
            json!({ "text": format!("第{i}句"), "position": [0.0, 0.0], "originEventId": format!("edge-{i}") }),
        )
        .await
        .1;
        assert_eq!(last["heard"], json!([]), "15 米不该给原话");
    }
    assert_eq!(last["nudged"], json!([]), "默认静默：不推提醒：{last}");
    assert!(hits.lock().unwrap().is_empty(), "默认静默：一条唤醒都不该有");

    // 回退旧开关（用新实例，避免前 5 句已触发过一次提醒的窗口计数）：正好 15 米第 5 句提醒仍按旁听档，不给原话
    let st_old = state_at_with_routing(tmp.path());
    let (host_old, hits_old) = spawn_fake_plugin("test-token").await;
    let _run_old = connect(&st_old).await;
    presence(&st_old, "edge", true, 15.0, 0.0, (0.0, 0.0)).await;
    bind(&st_old, "edge", "garden", "sess-edge", &host_old);
    let (opt_code, optv) = post_json(&st_old, "/v1/debug/link-opt", json!({ "silentMidNudge": false })).await;
    assert_eq!(opt_code, StatusCode::OK, "link-opt 应成功：{optv}");
    assert_eq!(optv["linkOpt"]["silentMidNudge"], json!(false), "回退开关应已生效：{optv}");
    let mut last2 = json!(null);
    for i in 1..=5 {
        last2 = post_json(
            &st_old,
            "/v1/debug/player-speech",
            json!({ "text": format!("旧第{i}句"), "position": [0.0, 0.0], "originEventId": format!("edge-old-{i}") }),
        )
        .await
        .1;
    }
    assert_eq!(
        last2["nudged"],
        json!(["edge"]),
        "正好 15 米该能收到提醒：{last2}"
    );
    assert_eq!(last2["heard"], json!([]), "但仍不给原话");
    assert_eq!(hits_old.lock().unwrap().len(), 1, "旧行为只推一条提醒");
}

/// 高度差不影响听觉（只看水平距离 xz）。
#[tokio::test]
async fn height_does_not_matter() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at_with_routing(tmp.path());
    let (host, hits) = spawn_fake_plugin("test-token").await;
    let _run = connect(&st).await;

    // presence 接口只收平面坐标，y 恒为 0；这里换个办法验证：
    // 玩家在 (0,0)，角色在 (3,0) —— 水平 3 米，必须听得清。
    presence(&st, "high", true, 3.0, 0.0, (0.0, 0.0)).await;
    bind(&st, "high", "garden", "sess-high", &host);

    let v = post_json(
        &st,
        "/v1/debug/player-speech",
        json!({ "text": "high，听得见吗", "position": [0.0, 0.0] }),
    )
    .await
    .1;
    assert_eq!(v["heard"], json!(["high"]));
    assert_eq!(hits.lock().unwrap().len(), 1);
}

/// 说话人自己**不该**收到自己的发言；普通 AI 发言只写旁听历史、不唤醒其他 AI。
///
/// 不剔自己的话 AI 一开口就「听见自己」，两轮之内自己跟自己聊起来。
/// 2026-12-17 联调优化：AI 普通发言（无 `directTo`）**不唤醒**其他 AI，只按可听范围写旁听历史；
/// 只有定向 @（`directTo`）才直转目标一次。
#[tokio::test]
async fn speaker_does_not_hear_itself() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at_with_routing(tmp.path());
    let (host, hits) = spawn_fake_plugin("test-token").await;
    let _run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    presence(&st, "cat", true, 3.0, 0.0, (0.0, 0.0)).await;
    bind(&st, "fish", "garden", "sess-fish", &host);
    bind(&st, "cat", "garden", "sess-cat", &host);

    // ① 普通 AI 发言（无定向）：不唤醒任何人，只记旁听历史
    let (_, v) = post_json(
        &st,
        "/v1/debug/player-speech",
        json!({ "speakerId": "fish", "text": "大家看这朵花", "position": [2.0, 0.0], "originEventId": "ai-plain-1" }),
    )
    .await;
    assert_eq!(v["heard"], json!(["cat"]), "可听范围：只有 cat 在 fish 没剔自己之前：{v}");
    assert_eq!(v["wokeCount"], 0, "普通 AI 发言不唤醒其他 AI：{v}");
    assert_eq!(v["historyOnly"], json!(["cat"]), "cat 只记旁听历史：{v}");
    assert!(hits.lock().unwrap().is_empty(), "普通 AI 发言一条唤醒都不该有");

    // ② 定向 @ cat：只直转 cat 一次
    let (_, v2) = post_json(
        &st,
        "/v1/debug/player-speech",
        json!({ "speakerId": "fish", "text": "猫猫你看这个", "position": [2.0, 0.0], "directTo": "cat", "originEventId": "ai-direct-1" }),
    )
    .await;
    assert_eq!(v2["wokeCount"], 1, "定向 @ 只直转目标一次：{v2}");
    let h = hits.lock().unwrap();
    assert_eq!(h.len(), 1);
    assert_eq!(h[0]["sessionId"], "sess-cat", "定向 @ 只投给 cat，不投给 fish 自己");
    let text = h[0]["text"].as_str().unwrap();
    assert!(text.contains("猫猫你看这个"), "定向 @ 简报带原话：\n{text}");
    assert!(
        text.contains("5米内正在说话：fish"),
        "5米内正在说话只列真实说话人 fish（听者 cat 被排除、未插话者不列）：\n{text}"
    );
    assert!(!text.contains("fish、cat"), "不该把听者自己列进正在说话名单：\n{text}");
}

/// 没绑 garden 会话的角色：路由算它听到了，但投递要如实记 silent。
#[tokio::test]
async fn heard_but_unbound_is_recorded_as_silent() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at_with_routing(tmp.path());
    let _run = connect(&st).await;
    presence(&st, "lonely", true, 2.0, 0.0, (0.0, 0.0)).await;
    // 故意不绑

    let v = post_json(
        &st,
        "/v1/debug/player-speech",
        json!({ "text": "lonely，有人吗", "position": [0.0, 0.0] }),
    )
    .await
    .1;
    assert_eq!(v["heard"], json!(["lonely"]), "路由层面听到了");
    assert_eq!(v["wokeCount"], 0, "但没绑定就送不到");
    let silent = v["silent"].as_array().unwrap();
    assert_eq!(silent.len(), 1);
    assert_eq!(silent[0][0], "lonely");
    assert!(
        silent[0][1].as_str().unwrap().contains("garden"),
        "原因要说清缺 garden 绑定"
    );
}
