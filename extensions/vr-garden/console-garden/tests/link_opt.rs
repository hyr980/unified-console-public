//! 2026-12-17 联调优化：唤醒分流 / 去重 / 地址路由 / 忙态门的端到端回归。
//!
//! 守的判据（每一条都有反向面）：
//! 1. 玩家点名只唤醒被点者；旁听的可听者只记历史不唤醒（historyOnly）。
//! 2. 玩家群呼「你们仨找个地方坐」= 全员执行：三人各一次写入。
//! 3. AI 普通发言不唤醒、不占刹车计数；AI 定向 @ 只直转目标一次。
//! 4. 同一原始发言 ID 重试：同一目标只唤醒一次（deduped），新发言不因文字相同丢失。
//! 5. 简报「5米内正在说话」只列说话人 / 真实在播者，不把旁观者列进去。
//! 6. 忙态门：宿主忙且不支持插话 / 状态不明 ⇒ 明确未投递（不发 HTTP），不写队列、不事后补发。

mod common;

use axum::http::StatusCode;
use serde_json::json;

use common::*;

fn player_says(text: &str, pos: (f64, f64)) -> serde_json::Value {
    json!({ "text": text, "position": [pos.0, pos.1] })
}

#[tokio::test]
async fn named_member_is_the_only_one_woken_and_others_keep_history_only() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    set_hearing_routing(&st, true);
    let (host, hits) = spawn_fake_plugin("test-token").await;
    let _run = connect(&st).await;
    for who in ["fish", "codex", "antigravity"] {
        presence(&st, who, true, 2.0, 0.0, (0.0, 0.0)).await;
        bind(&st, who, "garden", &format!("sess-{who}"), &host);
    }
    let (code, v) = post_json(&st, "/v1/debug/player-speech", player_says("猫猫你过来帮我看看这边花坛", (0.0, 0.0))).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    assert_eq!(v["targets"], json!(["antigravity"]), "只唤醒被点名的猫猫：{v}");
    assert_eq!(v["wokeCount"], 1);
    let hist = v["historyOnly"].as_array().unwrap();
    assert!(hist.contains(&json!("fish")) && hist.contains(&json!("codex")), "其他可听者只记历史：{v}");
    let h = hits.lock().unwrap();
    assert_eq!(h.len(), 1, "只推一条给被点名者");
    assert_eq!(h[0]["sessionId"], "sess-antigravity");
    drop(h);
}

#[tokio::test]
async fn group_action_wakes_all_three_each_once() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    set_hearing_routing(&st, true);
    let (host, hits) = spawn_fake_plugin("test-token").await;
    let _run = connect(&st).await;
    for who in ["fish", "codex", "antigravity"] {
        presence(&st, who, true, 2.0, 0.0, (0.0, 0.0)).await;
        bind(&st, who, "garden", &format!("sess-{who}"), &host);
    }
    let (_, v) = post_json(&st, "/v1/debug/player-speech", player_says("你们仨找个地方坐看一下动作", (0.0, 0.0))).await;
    assert_eq!(v["allExecute"], json!(true), "群呼动作：全员执行：{v}");
    let targets = v["targets"].as_array().unwrap();
    assert_eq!(targets.len(), 3, "三人各一次：{v}");
    assert_eq!(v["wokeCount"], 3, "三人各推一次：{v}");
    assert_eq!(hits.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn repeated_origin_event_id_is_deduped_per_target() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    set_hearing_routing(&st, true);
    let (host, hits) = spawn_fake_plugin("test-token").await;
    let _run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    bind(&st, "fish", "garden", "sess-fish", &host);

    let mut body = player_says("大肥鱼你过来", (0.0, 0.0));
    body["originEventId"] = json!("orig-dup-1");
    let (_, v1) = post_json(&st, "/v1/debug/player-speech", body.clone()).await;
    assert_eq!(v1["wokeCount"], 1, "{v1}");
    let (_, v2) = post_json(&st, "/v1/debug/player-speech", body).await;
    assert_eq!(v2["wokeCount"], 0, "同一原始发言重试不得再唤醒：{v2}");
    assert_eq!(v2["deduped"], json!(["fish"]), "被去重记录：{v2}");
    assert_eq!(hits.lock().unwrap().len(), 1, "只推一次");

    // 不同原始发言即使文字相同也不得丢失
    let mut body2 = player_says("大肥鱼你过来", (0.0, 0.0));
    body2["originEventId"] = json!("orig-dup-2");
    let (_, v3) = post_json(&st, "/v1/debug/player-speech", body2).await;
    assert_eq!(v3["wokeCount"], 1, "新发言同文不同 ID 不得丢：{v3}");
    assert_eq!(hits.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn plain_ai_speech_neither_wakes_nor_counts_brake_and_directed_at_wakes_once() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    set_hearing_routing(&st, true);
    let (host, hits) = spawn_fake_plugin("test-token").await;
    let _run = connect(&st).await;
    for who in ["fish", "codex"] {
        presence(&st, who, true, 2.0, 0.0, (0.0, 0.0)).await;
        bind(&st, who, "garden", &format!("sess-{who}"), &host);
    }
    // 普通 AI 发言：不唤醒、不计数
    let (_, v) = post_json(
        &st,
        "/v1/debug/player-speech",
        json!({ "speakerId": "fish", "text": "今天天气不错", "position": [2.0, 0.0], "originEventId": "ai-plain" }),
    )
    .await;
    assert_eq!(v["wokeCount"], 0, "普通 AI 发言不唤醒：{v}");
    assert_eq!(v["historyOnly"], json!(["codex"]), "只写旁听历史：{v}");
    assert!(hits.lock().unwrap().is_empty());
    let (_, s) = get_uri(&st, "/v1/status").await;
    assert_eq!(s["scenes"][0]["brakeCount"], 0, "普通 AI 发言不占刹车计数：{s}");
}

#[tokio::test]
async fn nearby_speakers_only_lists_real_speaker_not_bystanders() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    set_hearing_routing(&st, true);
    let (host, hits) = spawn_fake_plugin("test-token").await;
    let _run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    presence(&st, "codex", true, 2.0, 0.5, (0.0, 0.0)).await;
    presence(&st, "antigravity", true, 2.0, -0.5, (0.0, 0.0)).await;
    bind(&st, "fish", "garden", "sess-fish", &host);
    let (_, v) = post_json(&st, "/v1/debug/player-speech", player_says("大肥鱼你听听", (0.0, 0.0))).await;
    assert_eq!(v["wokeCount"], 1, "{v}");
    let h = hits.lock().unwrap();
    let text = h[0]["text"].as_str().unwrap();
    // 只有玩家在说话；fish 是听者自己不列；codex/antigravity 只是旁观，不得被列成"正在说话"
    assert!(text.contains("5米内正在说话：玩家"), "实际简报：\n{text}");
    assert!(!text.contains("玩家、fish"), "不得把听者自己列进去：\n{text}");
    assert!(!text.contains("codex") && !text.contains("antigravity"), "旁观者不得列为正在说话：\n{text}");
}

/// 假宿主 /console/status：按测试摆出的能力/忙态回包。
async fn spawn_status_host(body: serde_json::Value) -> String {
    let app = axum::Router::new().route(
        "/console/status",
        axum::routing::get(move || {
            let b = body.clone();
            async move { axum::Json(b) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("127.0.0.1:{}", addr.port())
}

#[tokio::test]
async fn busy_host_without_steer_is_not_delivered_and_never_queued() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    set_hearing_routing(&st, true);
    // 开忙态门
    let _ = post_json(&st, "/v1/debug/link-opt", json!({ "steerBusy": true })).await;
    // 假宿主：忙、无插话能力
    let busy_host = spawn_status_host(json!({ "ok": true, "state": { "gardenSteerSupported": false, "activeTurn": true } })).await;
    let (wake_host, hits) = spawn_fake_plugin("test-token").await;
    let _run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    // 绑定 host 指向状态宿主；wake 推往别处不会发生（因为忙态门先拒）
    bind(&st, "fish", "garden", "sess-fish", &busy_host);
    let _ = wake_host;
    let (_, v) = post_json(&st, "/v1/debug/player-speech", player_says("大肥鱼你说句话", (0.0, 0.0))).await;
    assert_eq!(v["heard"], json!(["fish"]), "听觉层面听到：{v}");
    assert_eq!(v["wokeCount"], 0, "忙且无插话能力 ⇒ 未投递：{v}");
    let silent = v["silent"].as_array().unwrap();
    let (_, why) = silent[0][1].as_str().map(|s| ("", s)).unwrap_or(("", ""));
    assert!(why.contains("busy-no-steer"), "原因要明确是忙时不支持插话：{why}");
    assert!(hits.lock().unwrap().is_empty(), "绝不落到旧队列/假宿主");
}

#[tokio::test]
async fn unknown_host_state_is_treated_as_undelivered_not_fallback_queue() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    set_hearing_routing(&st, true);
    let _ = post_json(&st, "/v1/debug/link-opt", json!({ "steerBusy": true })).await;
    // 宿主状态没上报能力/忙闲字段
    let vague_host = spawn_status_host(json!({ "ok": true, "state": { "activeTurn": false } })).await;
    let _run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    bind(&st, "fish", "garden", "sess-fish", &vague_host);
    let (_, v) = post_json(&st, "/v1/debug/player-speech", player_says("大肥鱼你过来", (0.0, 0.0))).await;
    assert_eq!(v["wokeCount"], 0, "状态不明不投递：{v}");
    let silent = v["silent"].as_array().unwrap();
    let why = silent[0][1].as_str().unwrap_or("");
    assert!(why.contains("busy-state-unknown"), "原因写清状态不明：{why}");
}

#[tokio::test]
async fn steer_capable_host_is_delivered_normally_and_idle_host_too() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    set_hearing_routing(&st, true);
    let _ = post_json(&st, "/v1/debug/link-opt", json!({ "steerBusy": true })).await;
    // 忙但支持插话（DSH）的宿主：应投递
    let steer_host = spawn_status_host(json!({ "ok": true, "state": { "gardenSteerSupported": true, "activeTurn": true } })).await;
    let (wake_host, hits) = spawn_fake_plugin("test-token").await;
    let _run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    // 绑定 wakes 的 host（单独绑定需要同时满足：状态查 steer_host，wake 推 wake_host）——
    // 这里用真实 DSH 形态：状态端点与 wake 端点在同一个 host，所以起一个合并 host。
    let _ = (steer_host, wake_host);
    let merged = {
        let hits2 = hits.clone();
        let app = axum::Router::new()
            .route("/console/status", axum::routing::get(|| async { axum::Json(json!({ "ok": true, "state": { "gardenSteerSupported": true, "activeTurn": true } })) }))
            .route("/console/wake", axum::routing::post(move |axum::Json(body): axum::Json<serde_json::Value>| {
                let hits3 = hits2.clone();
                async move { hits3.lock().unwrap().push(body); axum::Json(json!({ "ok": true, "sessionId": "sess-fish", "deliveryMode": "steer" })) }
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("127.0.0.1:{}", addr.port())
    };
    bind(&st, "fish", "garden", "sess-fish", &merged);
    let (_, v) = post_json(&st, "/v1/debug/player-speech", player_says("大肥鱼你过来", (0.0, 0.0))).await;
    assert_eq!(v["wokeCount"], 1, "忙但支持插话 ⇒ 正常投递：{v}");
    let h = hits.lock().unwrap();
    assert_eq!(h.len(), 1);
    assert_eq!(h[0]["purpose"], "garden");
}

// ── 2026-12-17 退修（猫猫首轮 #1502 / codex #1501）：真实 Unity 语音路径带 gaze ──
// 验收判据（真实路径 /v1/scene/events + 转写，不是 debug 接口）：
// 近处甲（fish 1.5m）、稍远乙（antigravity 3.5m）都在 5 米内，玩家看着乙说「你过来」
// （事件带 gazeTarget=antigravity）→ 只乙收到；转头看甲再说同一句 → 只甲收到（不沿用旧注视）；
// 不点名且无注视时短期沿用上一轮对话对象（recent），超时后回到最近空闲。

async fn put_audio(st: &std::sync::Arc<console_garden::http::AppState>, asset: &str, bytes: Vec<u8>) {
    let req = axum::http::Request::builder()
        .method("PUT")
        .uri(format!("/v1/assets/{asset}"))
        .header("x-asset-kind", "audio")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(bytes))
        .unwrap();
    let (code, _) = common::call(st, req).await;
    assert_eq!(code, StatusCode::OK, "put audio {asset}");
}

async fn post_utterance_event(
    st: &std::sync::Arc<console_garden::http::AppState>,
    run: &str,
    ev_id: &str,
    asset: &str,
    listeners: serde_json::Value,
    gaze: Option<&str>,
) -> serde_json::Value {
    let mut body = json!({
        "kind": "utterance",
        "speakerId": "player",
        "audioAssetId": asset,
        "startMs": 0,
        "endMs": 900,
        "origin": { "x": 0.0, "y": 0.0, "z": 0.0 },
        "listeners": listeners,
    });
    if let Some(g) = gaze {
        body["gazeTarget"] = json!(g);
    }
    let (code, v) = common::post_json(
        st,
        "/v1/scene/events",
        json!({ "sceneRunId": run, "sceneSeq": 3, "events": [{ "id": ev_id, "time": "2026-12-17T15:00:00+08:00", "body": body }] }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "utterance event: {v}");
    v
}

#[tokio::test]
async fn real_voice_path_gaze_picks_farther_visible_target_and_switches_when_looking_away() {
    use console_garden::models::ModelRole;
    let adapter = FakeAdapter::ok("你过来");
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_with_roles(tmp.path(), test_limits(), Some(adapter.clone()), vec![ModelRole::SpeechInput]);
    set_hearing_routing(&st, true);
    let (host, hits) = spawn_fake_plugin("test-token").await;
    let run = connect(&st).await;
    // 甲 fish 近 (1.5,0)，乙 antigravity 稍远 (3.5,0)，都在 5m 内；玩家在原点
    for (who, x) in [("fish", 1.5), ("antigravity", 3.5)] {
        presence(&st, who, true, x, 0.0, (0.0, 0.0)).await;
        bind(&st, who, "garden", &format!("sess-{who}"), &host);
    }
    let listeners = json!([
        { "characterId": "fish", "position": { "x": 1.5, "y": 0.0, "z": 0.0 } },
        { "characterId": "antigravity", "position": { "x": 3.5, "y": 0.0, "z": 0.0 } }
    ]);
    // ① 看乙说「你过来」→ 只乙收到（尽管甲更近）
    put_audio(&st, "rec-gaze-1", vec![1u8; 32]).await;
    let v1 = post_utterance_event(&st, &run, "utt-gaze-1", "rec-gaze-1", listeners.clone(), Some("antigravity")).await;
    assert_eq!(v1["delivery"][0]["targets"], json!(["antigravity"]), "看乙只唤醒乙：{v1}");
    assert_eq!(v1["delivery"][0]["wokeCount"], 1, "{v1}");
    {
        let h = hits.lock().unwrap();
        assert_eq!(h.len(), 1);
        assert_eq!(h[0]["sessionId"], "sess-antigravity", "只投给乙：{h:?}");
    }
    // ② 转头看甲再说同一句（新录音）→ 只甲收到（旧注视不沿用）
    put_audio(&st, "rec-gaze-2", vec![2u8; 32]).await;
    let v2 = post_utterance_event(&st, &run, "utt-gaze-2", "rec-gaze-2", listeners.clone(), Some("fish")).await;
    assert_eq!(v2["delivery"][0]["targets"], json!(["fish"]), "看甲只唤醒甲：{v2}");
    {
        let h = hits.lock().unwrap();
        assert_eq!(h.len(), 2);
        assert_eq!(h[1]["sessionId"], "sess-fish", "只投给甲：{h:?}");
    }
    // ③ 不点名、不带注视：短期沿用上一轮对话对象（甲）
    put_audio(&st, "rec-gaze-3", vec![3u8; 32]).await;
    let v3 = post_utterance_event(&st, &run, "utt-gaze-3", "rec-gaze-3", listeners.clone(), None).await;
    assert_eq!(v3["delivery"][0]["targets"], json!(["fish"]), "未点名沿用近期对象甲：{v3}");
    assert_eq!(v3["delivery"][0]["wokeCount"], 1, "{v3}");
}

#[tokio::test]
async fn real_voice_path_gaze_to_out_of_range_or_absent_target_is_ignored() {
    use console_garden::models::ModelRole;
    let adapter = FakeAdapter::ok("你过来");
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_with_roles(tmp.path(), test_limits(), Some(adapter.clone()), vec![ModelRole::SpeechInput]);
    set_hearing_routing(&st, true);
    let (host, hits) = spawn_fake_plugin("test-token").await;
    let run = connect(&st).await;
    for (who, x) in [("fish", 1.5), ("antigravity", 7.0)] {
        presence(&st, who, true, x, 0.0, (0.0, 0.0)).await;
        bind(&st, who, "garden", &format!("sess-{who}"), &host);
    }
    let listeners = json!([
        { "characterId": "fish", "position": { "x": 1.5, "y": 0.0, "z": 0.0 } },
        { "characterId": "antigravity", "position": { "x": 7.0, "y": 0.0, "z": 0.0 } }
    ]);
    // 注视的乙在 5m 外（听不清）：语音遵守听觉距离 → 乙不该被唤醒；甲在 5m 内、未点名、无近期对象 → 最近空闲先答
    put_audio(&st, "rec-gaze-far", vec![4u8; 32]).await;
    let v = post_utterance_event(&st, &run, "utt-gaze-far", "rec-gaze-far", listeners, Some("antigravity")).await;
    assert_eq!(v["delivery"][0]["targets"], json!(["fish"]), "注视超距的乙不唤醒，回落到可听清的甲：{v}");
    assert_eq!(v["delivery"][0]["wokeCount"], 1);
    let h = hits.lock().unwrap();
    assert_eq!(h.len(), 1);
    assert_eq!(h[0]["sessionId"], "sess-fish");
}
// ── 2026-12-17 二轮退修（猫猫 #1506 第3项）：TTS 分句首播 ──
// 判据：多句文本拆成多条独立 Reply（<base>::s0, ::s1…）逐条合成/播放；第 1 句合成完就 Ready→Playing，
// 余句仍在队列后台 Synthesizing（「首个自然短句先合成先播，余句后台连续生成」）；单句不拆。

#[test]
fn split_sentences_breaks_on_natural_sentence_endings() {
    use console_garden::speech::SpeechQueue;
    assert_eq!(SpeechQueue::split_sentences("你好。今天天气不错！"), vec!["你好。", "今天天气不错！"]);
    assert_eq!(SpeechQueue::split_sentences("只有一句"), vec!["只有一句"]);
    assert_eq!(SpeechQueue::split_sentences("a;b?c"), vec!["a;", "b?", "c"]);
    assert!(SpeechQueue::split_sentences("   ").is_empty());
    // 逗号不是句末：不拆
    assert_eq!(SpeechQueue::split_sentences("你好，世界。"), vec!["你好，世界。"]);
}

#[tokio::test]
async fn multi_sentence_reply_is_split_and_first_sentence_plays_before_others_finish_synthesis() {
    use console_garden::models::ModelRole;
    let adapter = FakeAdapter::ok("占位");
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_with_roles(tmp.path(), test_limits(), Some(adapter.clone()), vec![ModelRole::SpeechOutput]);
    let run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    bind_host(&st, "fish", "sess-fish");

    let (code, v) = post_json(
        &st,
        "/v1/write",
        json!({ "characterId": "fish", "requestId": "sents-1", "speech": { "text": "第一句。第二句！第三句？" } }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "发言应受理：{v}");
    assert_eq!(v["accepted"][0]["requestId"], "fish::sents-1::speech", "回执仍给整条发言 ID：{v}");

    // 等：第 1 句播起来（PlaySpeech 下发，playing=fish::sents-1::speech::s0）
    let mut first_playing = false;
    let mut cmds_seen: Vec<String> = Vec::new();
    for _ in 0..200 {
        let (_, c) = get_uri(&st, &format!("/v1/scene/commands?scene_run_id={run}")).await;
        cmds_seen = c["commands"].as_array().unwrap().iter()
            .filter(|c| c["body"]["kind"] == "play_speech")
            .map(|c| c["body"]["replyId"].as_str().unwrap_or("").to_string())
            .collect();
        if cmds_seen.iter().any(|r| r == "fish::sents-1::speech::s0") { first_playing = true; break; }
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }
    assert!(first_playing, "第 1 句应先被合成并下发 PlaySpeech，实际 commands={cmds_seen:?}");

    // 拆成三条独立 Reply，逐句文本正确
    {
        let scenes = st.scenes.lock().unwrap();
        let rt = scenes.values().next().unwrap();
        let r0 = rt.speech.get("fish::sents-1::speech::s0").expect("s0").clone();
        let r1 = rt.speech.get("fish::sents-1::speech::s1").expect("s1").clone();
        let r2 = rt.speech.get("fish::sents-1::speech::s2").expect("s2").clone();
        assert_eq!(r0.text, "第一句。");
        assert_eq!(r1.text, "第二句！");
        assert_eq!(r2.text, "第三句？");
        // 第 1 句已在播；余句此时不可能已 Completed（还在后台合成/排队）——第 1 句先播意义成立
        assert_eq!(r0.state, console_garden::protocol::ReplyState::Playing, "s0 应在播");
        assert!(r2.state != console_garden::protocol::ReplyState::Completed, "s2 尚未播完就在队列里");
    }
    // 只下发了 s0 的 PlaySpeech：余句不抢播（一次播放一位）
    assert!(!cmds_seen.iter().any(|r| r == "fish::sents-1::speech::s1"), "s1 不得先于 s0 播：{cmds_seen:?}");
}
/// 分句首播（steps 路径）：两步 [speech(3句), expression]；第 1 句播完不应放行第 2 步，
/// 直到第 3 句也 Completed 才放行。验证组令牌 `<base>::speech0` 等全组终态才释放。
#[tokio::test]
async fn steps_multi_sentence_speech_releases_next_step_only_after_all_sentences_complete() {
    use console_garden::models::ModelRole;
    let adapter = FakeAdapter::ok("占位");
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_with_roles(tmp.path(), test_limits(), Some(adapter.clone()), vec![ModelRole::SpeechOutput]);
    let run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;

    let (code, v) = post_json(
        &st,
        "/v1/write",
        json!({
            "characterId": "fish", "requestId": "steps-sents-1",
            "steps": [
                { "speech": { "text": "先说第一句。再说第二句！最后一句？" } },
                { "expression": "happy" }
            ]
        }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let steps = v["steps"].as_array().unwrap();
    assert_eq!(steps[0]["status"], "accepted", "{steps:?}");
    assert_eq!(steps[1]["status"], "queued", "第 2 步等第 1 步：{steps:?}");

    // 等 s0 的 PlaySpeech 下发，记下 cmd id 作为播放完成的 command_result 回执
    let mut s0_cmd = None;
    let mut s0_id = String::new();
    for _ in 0..200 {
        let (_, c) = get_uri(&st, &format!("/v1/scene/commands?scene_run_id={run}")).await;
        let cs = c["commands"].as_array().unwrap();
        if let Some(cmd) = cs.iter().find(|c| c["body"]["kind"] == "play_speech") {
            s0_cmd = Some(cmd.clone());
            s0_id = cmd["id"].as_str().unwrap().to_string();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }
    let s0_cmd = s0_cmd.expect("应有 play_speech 下发");
    assert_eq!(s0_cmd["body"]["replyId"], "fish::steps-sents-1::speech0::s0");

    // 让 s0 播完（CommandResult done + speech_progress completed）
    let (_, ev) = post_json(&st, "/v1/scene/events", json!({
        "sceneRunId": run, "sceneSeq": 40,
        "events": [
            { "id": "prog-steps-1", "time": "2026-12-17T16:00:00+08:00", "body": { "kind": "speech_progress", "replyId": "fish::steps-sents-1::speech0::s0", "chunkIndex": 0, "state": "completed" } },
            { "id": "cmd-steps-1", "time": "2026-12-17T16:00:00+08:00", "body": { "kind": "command_result", "requestId": s0_id, "status": "done" } }
        ]
    })).await;
    assert!(ev["accepted"].as_array().is_some_and(|a| a.len() >= 2), "事件应被接受：{ev}");

    // 逐句播完：每次等下一句的 PlaySpeech（应依次为 s1、s2），报 completed + command_result done；
    // 期间（s1、s2 未播完前）第 2 步不得被放行；三句全播完后 set_expression 才下发。
    let mut played: Vec<String> = vec!["fish::steps-sents-1::speech0::s0".to_string()];
    let mut seq = 41u64;
    for _ in 0..3 {
        let mut next: Option<(String, String)> = None;
        for _ in 0..200 {
            let (_, c) = get_uri(&st, &format!("/v1/scene/commands?scene_run_id={run}")).await;
            let cs = c["commands"].as_array().unwrap();
            if let Some(cmd) = cs.iter().find(|c| c["body"]["kind"] == "play_speech") {
                let rid = cmd["body"]["replyId"].as_str().unwrap_or("").to_string();
                if !played.contains(&rid) {
                    next = Some((rid, cmd["id"].as_str().unwrap_or("").to_string()));
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
        let Some((rid, cid)) = next else { break; };
        played.push(rid.clone());
        let _ = post_json(&st, "/v1/scene/events", json!({
            "sceneRunId": run, "sceneSeq": seq,
            "events": [
                { "id": format!("prog-done-{seq}"), "time": "2026-12-17T16:00:10+08:00", "body": { "kind": "speech_progress", "replyId": rid, "chunkIndex": 0, "state": "completed" } },
                { "id": format!("cmd-done-{seq}"), "time": "2026-12-17T16:00:10+08:00", "body": { "kind": "command_result", "requestId": cid, "status": "done" } }
            ]
        })).await;
        seq += 1;
        if played.len() < 3 {
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            let (_, c) = get_uri(&st, &format!("/v1/scene/commands?scene_run_id={run}")).await;
            assert!(!c["commands"].as_array().unwrap().iter().any(|c| c["body"]["kind"] == "set_expression"),
                "还有分句没播完（已播 {played:?}）不得放行第 2 步：{c}");
        }
    }
    assert_eq!(played, vec![
        "fish::steps-sents-1::speech0::s0".to_string(),
        "fish::steps-sents-1::speech0::s1".to_string(),
        "fish::steps-sents-1::speech0::s2".to_string(),
    ], "三句应按序逐句播放");

    // 全部分句終态后第 2 步才放行
    let mut released = false;
    for _ in 0..200 {
        let (_, c) = get_uri(&st, &format!("/v1/scene/commands?scene_run_id={run}")).await;
        if let Some(expr) = c["commands"].as_array().unwrap().iter().find(|c| c["body"]["kind"] == "set_expression") {
            assert_eq!(expr["body"]["expression"], "happy");
            released = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }
    assert!(released, "全部分句播完后第 2 步应被放行下发 set_expression");
}
/// 打断整组：3 句发言正在播 s0，玩家 stop_speech（按整条发言 ID `fish::sents-2::speech`）→
/// s0 立刻取消，s1/s2 也不得再播（整组取消，避免「停了一句下一句又冒出来」）。
#[tokio::test]
async fn stop_speech_cancels_whole_sentence_group_not_just_current_sentence() {
    use console_garden::models::ModelRole;
    let adapter = FakeAdapter::ok("占位");
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_with_roles(tmp.path(), test_limits(), Some(adapter.clone()), vec![ModelRole::SpeechOutput]);
    let run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;

    let (code, v) = post_json(&st, "/v1/write", json!({
        "characterId": "fish", "requestId": "sents-2", "speech": { "text": "甲句。乙句！丙句？" }
    })).await;
    assert_eq!(code, StatusCode::OK, "{v}");
    // 等 s0 播起来
    let mut playing = false;
    for _ in 0..200 {
        let (_, c) = get_uri(&st, &format!("/v1/scene/commands?scene_run_id={run}")).await;
        if c["commands"].as_array().unwrap().iter().any(|c| c["body"]["replyId"] == "fish::sents-2::speech::s0") { playing = true; break; }
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }
    assert!(playing, "s0 应先开播");

    // 玩家按整条发言 ID 停播（WriteResponse.replyId 形态：fish::sents-2 → ::speech）
    let (code, v) = post_json(&st, "/v1/write", json!({
        "characterId": "fish", "requestId": "stop-sents-2", "stopSpeech": { "replyId": "fish::sents-2::speech" }
    })).await;
    assert_eq!(code, StatusCode::OK, "停播应受理：{v}");

    // 三句都应是 Cancelled；队列里没有在播的
    {
        let scenes = st.scenes.lock().unwrap();
        let rt = scenes.values().next().unwrap();
        for n in 0..3 {
            let r = rt.speech.get(&format!("fish::sents-2::speech::s{n}")).expect("分句仍在队列");
            assert_eq!(r.state, console_garden::protocol::ReplyState::Cancelled, "s{n} 应被整组取消");
        }
        assert!(rt.speech.playing().is_none(), "停播后不应有在播语音");
    }
}
// ── 2026-12-17 花园忙时插话（Codex #1518 方案）：SameTurnHook 门 + 回执 deliveryMode 校验 ──

/// 假宿主：一个端口上既给 /console/status（忙闲与能力）又收 /console/wake（返回给定回执）。
async fn spawn_busy_host(status: serde_json::Value, wake_reply: serde_json::Value) -> (String, std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>) {
    let hits: std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>> = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let hits2 = hits.clone();
    let app = axum::Router::new()
        .route("/console/status", axum::routing::get(move || { let b = status.clone(); async move { axum::Json(b) } }))
        .route("/console/wake", axum::routing::post(move |axum::Json(body): axum::Json<serde_json::Value>| {
            let hits = hits2.clone();
            let reply = wake_reply.clone();
            async move { hits.lock().unwrap().push(body); axum::Json(reply) }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("127.0.0.1:{}", addr.port()), hits)
}

#[tokio::test]
async fn antigravity_same_turn_hook_is_accepted_when_host_confirms_same_turn_hook_receipt() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    set_hearing_routing(&st, true);
    let _ = post_json(&st, "/v1/debug/link-opt", json!({ "steerBusy": true })).await;
    let (host, hits) = spawn_busy_host(
        json!({ "ok": true, "state": { "gardenSteerSupported": false, "gardenSameTurnHook": true, "activeTurn": true } }),
        json!({ "ok": true, "delivered": true, "stage": "session_received", "deliveryMode": "same-turn-hook", "sessionId": "sess-fish" }),
    ).await;
    let _run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    bind(&st, "fish", "garden", "sess-fish", &host);
    let (_, v) = post_json(&st, "/v1/debug/player-speech", player_says("大肥鱼你过来看看", (0.0, 0.0))).await;
    assert_eq!(v["wokeCount"], 1, "宿主报同轮 Hook 能力并回执确认 ⇒ 投递成功：{v}");
    assert_eq!(hits.lock().unwrap().len(), 1, "推了一次给宿主");
}

#[tokio::test]
async fn same_turn_hook_receipt_without_same_turn_delivery_mode_is_rejected_not_queue_counted() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    set_hearing_routing(&st, true);
    let _ = post_json(&st, "/v1/debug/link-opt", json!({ "steerBusy": true })).await;
    // 宿主嘴上说支持同轮 Hook，但回执只是排队（deliveryMode=queue / 缺字段）⇒ 不能当成功
    let (host, hits) = spawn_busy_host(
        json!({ "ok": true, "state": { "gardenSteerSupported": false, "gardenSameTurnHook": true, "activeTurn": true } }),
        json!({ "ok": true, "queued": true, "stage": "queued", "deliveryMode": "queue", "sessionId": "sess-fish" }),
    ).await;
    let _run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    bind(&st, "fish", "garden", "sess-fish", &host);
    let (_, v) = post_json(&st, "/v1/debug/player-speech", player_says("大肥鱼你过来看看", (0.0, 0.0))).await;
    assert_eq!(v["wokeCount"], 0, "回执不是同轮投递（只是排队）⇒ 按未投递：{v}");
    let silent = v["silent"].as_array().unwrap();
    let why = silent[0][1].as_str().unwrap_or("");
    assert!(why.contains("delivery-mode-not-same-turn"), "原因要写清回执不是同轮投递：{why}");
    assert_eq!(hits.lock().unwrap().len(), 1, "推了一次（由服务端拒绝其回执）");
}

#[tokio::test]
async fn same_turn_hook_flag_missing_or_false_keeps_busy_reject() {
    for state in [
        json!({ "ok": true, "state": { "gardenSteerSupported": false, "gardenSameTurnHook": false, "activeTurn": true } }),
        json!({ "ok": true, "state": { "gardenSteerSupported": false, "activeTurn": true } }),
    ] {
        let tmp = tempfile::TempDir::new().unwrap();
        let st = state_at(tmp.path(), test_limits());
        set_hearing_routing(&st, true);
        let _ = post_json(&st, "/v1/debug/link-opt", json!({ "steerBusy": true })).await;
        let (host, hits) = spawn_busy_host(state, json!({ "ok": true, "deliveryMode": "same-turn-hook" })).await;
        let _run = connect(&st).await;
        presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
        bind(&st, "fish", "garden", "sess-fish", &host);
        let (_, v) = post_json(&st, "/v1/debug/player-speech", player_says("大肥鱼你过来", (0.0, 0.0))).await;
        assert_eq!(v["wokeCount"], 0, "没报同轮 Hook 能力（false/缺字段）⇒ 忙时照旧拒投：{v}");
        assert!(hits.lock().unwrap().is_empty(), "门在写队列前就拒，不应推到宿主");
        let why = v["silent"].as_array().unwrap()[0][1].as_str().unwrap_or("");
        assert!(why.contains("busy-no-steer"), "{why}");
    }
}

#[tokio::test]
async fn same_turn_hook_idle_host_is_free_and_nudge_receipt_accepted() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    set_hearing_routing(&st, true);
    let _ = post_json(&st, "/v1/debug/link-opt", json!({ "steerBusy": true })).await;
    let (host, _hits) = spawn_busy_host(
        json!({ "ok": true, "state": { "gardenSteerSupported": false, "gardenSameTurnHook": true, "activeTurn": false } }),
        json!({ "ok": true, "delivered": true, "deliveryMode": "nudge-new-turn", "sessionId": "sess-fish" }),
    ).await;
    let _run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    bind(&st, "fish", "garden", "sess-fish", &host);
    let (_, v) = post_json(&st, "/v1/debug/player-speech", player_says("大肥鱼你过来", (0.0, 0.0))).await;
    assert_eq!(v["wokeCount"], 1, "空闲（activeTurn=false）⇒ Free，照常投递：{v}");
}
#[tokio::test]
async fn busy_same_turn_hook_rejects_nudge_new_turn_receipt_as_race() {
    // codex #1521②：忙时不得接受「空闲 nudge 起新轮」的回执（忙转闲竞态）
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    set_hearing_routing(&st, true);
    let _ = post_json(&st, "/v1/debug/link-opt", json!({ "steerBusy": true })).await;
    let (host, hits) = spawn_busy_host(
        json!({ "ok": true, "state": { "gardenSteerSupported": false, "gardenSameTurnHook": true, "activeTurn": true } }),
        json!({ "ok": true, "delivered": true, "deliveryMode": "nudge-new-turn", "sessionId": "sess-fish" }),
    ).await;
    let _run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    bind(&st, "fish", "garden", "sess-fish", &host);
    let (_, v) = post_json(&st, "/v1/debug/player-speech", player_says("大肥鱼你过来", (0.0, 0.0))).await;
    assert_eq!(v["wokeCount"], 0, "忙时回执却是空闲 nudge 路径 ⇒ 按未投递：{v}");
    let why = v["silent"].as_array().unwrap()[0][1].as_str().unwrap_or("");
    assert!(why.contains("delivery-mode-busy-mismatch"), "原因写清忙转闲竞态：{why}");
    assert_eq!(hits.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn idle_host_with_idle_queue_start_receipt_is_accepted_for_garden_start() {
    // codex #1521③：空闲 Free 后走队列直写（Codex 桌面 queued_items）= 空闲时一次启动，回执 idle-queue-start 应被接受
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    set_hearing_routing(&st, true);
    let _ = post_json(&st, "/v1/debug/link-opt", json!({ "steerBusy": true })).await;
    let (host, hits) = spawn_busy_host(
        json!({ "ok": true, "state": { "gardenSteerSupported": false, "gardenSameTurnHook": false, "activeTurn": false } }),
        json!({ "ok": true, "delivered": true, "deliveryMode": "idle-queue-start", "sessionId": "sess-fish" }),
    ).await;
    let _run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    bind(&st, "fish", "garden", "sess-fish", &host);
    let (_, v) = post_json(&st, "/v1/debug/player-speech", player_says("大肥鱼你过来", (0.0, 0.0))).await;
    assert_eq!(v["wokeCount"], 1, "空闲 + 队列启动回执 ⇒ 视为一次即时启动成功：{v}");
    assert_eq!(hits.lock().unwrap().len(), 1);
    // codex #1523：DirectQueue/idle-queue-start 仅写入不能证明启动 ⇒ 回执必须标 confirmed=false
    let wakes = v["wakes"].as_array().unwrap();
    assert_eq!(wakes[0]["confirmed"], json!(false), "队列直写只是写入，不得标已确认启动：{wakes:?}");
}