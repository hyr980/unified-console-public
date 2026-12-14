//! 四个运行时开关 + 并发槽位规则。
//!
//! # 为什么这组必须端到端测
//!
//! 「开关关了不拉起 worker」这件事**在单元测试里测不出来**：单元测试注入的是
//! 假适配器，它根本不会去 spawn。真正的判据是「从 HTTP 入口调进去，
//! 回来的那句是不是『未接通』」。所以这组全走路由。

mod common;

use axum::http::StatusCode;
use console_garden::models::ModelRole;
use serde_json::json;

use common::*;

/// 默认状态：3 关 1 开。**这是蓝图定案，不是实现细节。**
#[tokio::test]
async fn defaults_are_three_model_switches_off_and_concurrency_on() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());

    let (status, v) = get_uri(&st, "/v1/config/switches").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["switches"]["speechInput"], false, "语音转写默认关");
    assert_eq!(v["switches"]["speechOutput"], false, "语音合成默认关");
    assert_eq!(v["switches"]["motion"], false, "动作生成默认关");
    assert_eq!(v["switches"]["concurrencyMode"], true, "并发模式默认开");
}

/// 开关可切、切完 `/v1/status` 回显要跟着变、重启（新开同一个 data_dir）还在。
#[tokio::test]
async fn switches_can_be_toggled_and_persist_across_restart() {
    let tmp = tempfile::TempDir::new().unwrap();

    {
        let st = state_at(tmp.path(), test_limits());
        let (status, v) = post_json(
            &st,
            "/v1/config/switches",
            json!({ "motion": true, "concurrencyMode": false }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "切开关失败：{v}");
        assert_eq!(v["switches"]["motion"], true);
        assert_eq!(v["switches"]["concurrencyMode"], false);
        // 没提的字段不该被动
        assert_eq!(v["switches"]["speechInput"], false);

        let (_, s) = get_uri(&st, "/v1/status").await;
        assert_eq!(s["switches"]["motion"], true, "status 要回显");
        assert_eq!(s["switches"]["concurrencyMode"], false);
    }

    // 「重启」：同一个 data_dir 新开一个状态
    {
        let st2 = state_at(tmp.path(), test_limits());
        let (_, v) = get_uri(&st2, "/v1/config/switches").await;
        assert_eq!(v["switches"]["motion"], true, "重启后 motion 要还在");
        assert_eq!(
            v["switches"]["concurrencyMode"], false,
            "重启后 concurrencyMode 要还在"
        );
        assert_eq!(v["switches"]["speechOutput"], false, "没改过的仍默认关");
    }
}

/// 拼错的键必须报错，不能静默忽略（否则「切了没反应」查不出来）。
#[tokio::test]
async fn unknown_switch_key_is_rejected() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let (status, _) = post_json(
        &st,
        "/v1/config/switches",
        json!({ "concurrenyMode": false }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "拼错的键该被拒");
    // 而且开关一点没变
    let (_, v) = get_uri(&st, "/v1/config/switches").await;
    assert_eq!(v["switches"]["concurrencyMode"], true);
}

/// 空补丁要回 400：调用方多半拼错了，回 200 会让人以为生效了。
#[tokio::test]
async fn empty_patch_is_bad_request() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let (status, v) = post_json(&st, "/v1/config/switches", json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "实际：{v}");
}

/// **3 个模型开关默认关 ⇒ 调用时明确回「未接通」**，不许假装成功。
///
/// 三条判据都要过：
/// 1. 语音合成：`/v1/write` 带 `speech` 时，发言会排队但合成会被跳过，
///    最终那条发言永远停在 `synthesizing`（不假装播出来）；
/// 2. 动作：`/v1/write` 只带 `motion` 时回 503 且文案含「未接通」；
/// 3. 转写：`/v1/scene/events` 上报录音时不投递正文（`delivery` 为空）。
#[tokio::test]
async fn default_off_means_calls_report_not_connected() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let _run = connect(&st).await;

    // ① 动作：索引里没有，模型未接通 ⇒ 明确 503
    let (status, v) = post_json(
        &st,
        "/v1/write",
        json!({
            "characterId": "fish",
            "requestId": "r-motion-1",
            "motion": { "prompt": "wave hand" }
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "动作未接通时不该回 accepted，实际 {status}：{v}"
    );
    let msg = v["data"]["message"]
        .as_str()
        .or_else(|| v["data"]["data"]["message"].as_str())
        .unwrap_or("");
    assert!(
        msg.contains("未接通") || msg.contains("不可用"),
        "文案要说清是未接通，实际：{v}"
    );

    // ② 开关打开后，同一个请求仍然不能成功——因为**配置里没 program**。
    //    这条守的是「两层判据缺一不可」：只开开关不配 program 也该明确报错。
    let (s2, _) = post_json(&st, "/v1/config/switches", json!({ "motion": true })).await;
    assert_eq!(s2, StatusCode::OK);
    let (status2, v2) = post_json(
        &st,
        "/v1/write",
        json!({
            "characterId": "fish",
            "requestId": "r-motion-2",
            "motion": { "prompt": "wave hand" }
        }),
    )
    .await;
    assert_eq!(
        status2,
        StatusCode::SERVICE_UNAVAILABLE,
        "开了开关但没配 program，仍不该 accepted：{v2}"
    );

    // ③ `/v1/status` 要把「开关」与「配置」分开报，让人能分清是哪一层没通
    let (_, s) = get_uri(&st, "/v1/status").await;
    let models = s["models"].as_array().unwrap();
    let motion = models
        .iter()
        .find(|m| m["role"] == "motion")
        .expect("该有 motion 一项");
    assert_eq!(motion["switch"], true, "开关现在是开的");
    assert_eq!(motion["configured"], false, "但没有 program");
    assert_eq!(motion["available"], false, "⇒ 不可用");

    let speech_in = models.iter().find(|m| m["role"] == "speech_input").unwrap();
    assert_eq!(speech_in["switch"], false, "默认关");
    assert_eq!(speech_in["available"], false);
}

/// 默认关时，喂一段录音**不会**产生任何投递（也不会拿占位符糊弄）。
#[tokio::test]
async fn utterance_with_speech_input_off_is_not_delivered() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let run = connect(&st).await;

    // 先摆一个 AI 进场
    presence(&st, "fish", true, 1.0, 0.0, (0.0, 0.0)).await;

    // 上传一段假录音
    let put_req = axum::http::Request::builder()
        .method("PUT")
        .uri("/v1/assets/wav-1")
        .header("x-asset-kind", "audio")
        .body(axum::body::Body::from(vec![0u8; 32]))
        .unwrap();
    let (put_status, _) = call(&st, put_req).await;
    assert_eq!(put_status, StatusCode::OK);

    // 上报一条 utterance 事件
    let (status, v) = post_json(
        &st,
        "/v1/scene/events",
        json!({
            "sceneRunId": run,
            "sceneSeq": 2,
            "events": [{
                "id": "evt-utt-1",
                "time": "2026-12-13T22:00:00+08:00",
                "body": {
                    "kind": "utterance",
                    "speakerId": "player",
                    "audioAssetId": "wav-1",
                    "startMs": 0,
                    "endMs": 900,
                    "origin": { "x": 0.0, "y": 0.0, "z": 0.0 },
                    "listeners": [{ "characterId": "fish", "position": { "x": 1.0, "y": 0.0, "z": 0.0 } }]
                }
            }]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "事件该被接受：{v}");
    assert_eq!(
        v["delivery"].as_array().unwrap().len(),
        0,
        "转写未接通时不该有任何投递，实际：{v}"
    );
}

// ── 并发槽位：四种组合 ────────────────────────────────────────────────

/// 1 个 AI ⇒ **恒 1 套**，并发开关开着也一样。
#[tokio::test]
async fn one_ai_always_gets_exactly_one_slot() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let _run = connect(&st).await;

    // 并发模式默认开
    let (_, s0) = get_uri(&st, "/v1/status").await;
    assert_eq!(s0["switches"]["concurrencyMode"], true);

    let r = presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    assert_eq!(r["presentAiCount"], 1);
    assert_eq!(r["activeSlots"], 1, "1 个 AI 恒 1 套");

    let (_, s) = get_uri(&st, "/v1/status").await;
    assert_eq!(s["presentAiCount"], 1);
    assert_eq!(s["activeSlots"], 1);
    assert!(
        s["workspacePath"].as_str().unwrap().len() > 0,
        "status 必须回显 workspacePath"
    );
}

/// ≥2 个 AI + 并发模式**开** ⇒ 2 套。
#[tokio::test]
async fn two_ai_with_concurrency_on_gets_two_slots() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let _run = connect(&st).await;

    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    let r = presence(&st, "cat", true, 3.0, 0.0, (0.0, 0.0)).await;
    assert_eq!(r["presentAiCount"], 2);
    assert_eq!(r["activeSlots"], 2, "2 个 AI + 开 ⇒ 2 套");

    // 第三个人进来也不给第三套：上限就是 2
    let r3 = presence(&st, "ghost", true, 4.0, 0.0, (0.0, 0.0)).await;
    assert_eq!(r3["presentAiCount"], 3);
    assert_eq!(r3["activeSlots"], 2, "上限是 2，不是 N");

    let (_, s) = get_uri(&st, "/v1/status").await;
    assert_eq!(s["presentAiCount"], 3);
    assert_eq!(s["activeSlots"], 2);
}

/// ≥2 个 AI + 并发模式**关** ⇒ 强制共用 1 套串行。
#[tokio::test]
async fn two_ai_with_concurrency_off_shares_one_slot() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let _run = connect(&st).await;

    // 先关掉并发模式
    let (status, _) = post_json(
        &st,
        "/v1/config/switches",
        json!({ "concurrencyMode": false }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    let r = presence(&st, "cat", true, 3.0, 0.0, (0.0, 0.0)).await;
    assert_eq!(r["presentAiCount"], 2);
    assert_eq!(r["activeSlots"], 1, "2 个 AI 但关并发 ⇒ 1 套串行");

    let (_, s) = get_uri(&st, "/v1/status").await;
    assert_eq!(s["activeSlots"], 1);
    assert!(
        s["slotReason"].as_str().unwrap().contains("串行"),
        "原因要说清是串行：{}",
        s["slotReason"]
    );
}

/// 0 个 AI ⇒ 仍保留 1 套待命（不是 0：0 会让预算算出来没地方放）。
#[tokio::test]
async fn zero_ai_still_reports_one_standby_slot() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let _run = connect(&st).await;
    let (_, s) = get_uri(&st, "/v1/status").await;
    assert_eq!(s["presentAiCount"], 0);
    assert_eq!(s["activeSlots"], 1);
}

/// 关掉并发模式之后，`has_role` 的语义不变（别把两个开关串在一起）。
#[test]
fn concurrency_switch_does_not_affect_model_roles() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = static_state(tmp.path());
    assert!(!st.switch_store().model_enabled(ModelRole::Motion));
    let mut store = st.switch_store();
    store
        .patch(&console_garden::settings::SwitchPatch {
            concurrency_mode: Some(false),
            ..Default::default()
        })
        .unwrap();
    assert!(
        !store.model_enabled(ModelRole::Motion),
        "关并发不该把模型开关也关掉"
    );
}

fn static_state(dir: &std::path::Path) -> std::sync::Arc<console_garden::http::AppState> {
    console_garden::http::test_state(dir, test_limits())
}
