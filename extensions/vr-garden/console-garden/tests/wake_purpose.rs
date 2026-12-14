//! 块 2 验收：**`purpose="garden"` 唤醒直塞人话简报**。
//!
//! # 这条测试要抓的是什么
//!
//! 改造前宿主是主动来拉的（`/v1/hosts/events` 长轮询 + `/v1/hosts/ack`）。
//! 改成主动推之后，最危险的失效模式不是「编译不过」，而是：
//!   · 推了，但 `purpose` 没发出去 ⇒ 收端当成 `office` 投进开发会话；
//!   · `purpose` 发了，但正文套了办公室模板（「请调 office_call」）⇒
//!     AI 去读一个空的花园账本，整条链路看起来成功但内容对不上；
//!   · 查错了绑定 ⇒ 投进 office 会话，开发上下文被 VR 内容污染。
//!
//! 三者都不会报错、不会崩，只是把数据推到错的地方。所以判据必须是
//! **「投给了谁」+「投了什么正文」**，不能只看 `ok:true`。
//!
//! # 判据设计（为什么这样才立得住）
//!
//! 假插件**照真实收端规则校验凭条**（见 `common::spawn_fake_plugin`），
//! 并且把收到的 `purpose` / `text` / `sessionId` 全部记账。于是：
//!   ① 投递器没把 purpose 发出去 ⇒ 记账里没有 garden ⇒ 断言失败
//!   ② 正文套了办公室模板 ⇒ 记账 text 里会出现 `office_call` ⇒ 断言失败
//!   ③ 查错了绑定 ⇒ 记账 sessionId 会是 office 那个 ⇒ 断言失败
//!
//! 三条都是「只有真做对才会出现的证据」，而不是「假端点什么都收所以永远绿」。

mod common;

use axum::http::StatusCode;
use console_garden::wake_bridge::{deliver_garden_brief, GardenWake, WakeReport};
use serde_json::json;

use common::*;

/// 同一个 agent 同时有 office 与 garden 两条绑定时，花园唤醒必须落 garden 会话。
#[tokio::test]
async fn garden_brief_lands_in_garden_session_with_purpose_and_verbatim_text() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());

    let token = "test-token";
    let (plugin_host, hits) = spawn_fake_plugin(token).await;

    // 两条绑定，同一个 agent，指向不同会话、不同用途。
    bind(&st, "fish", "office", "sess-office-1", &plugin_host);
    bind(&st, "fish", "garden", "sess-garden-1", &plugin_host);

    // 三～四行人话简报（真实渲染器的产物形状）。
    let brief = "【VR花园·fish】14:03:21\n\
                 玩家（2.3m，位置(1.2, -3.4)，语气：好奇）说：「你过来帮我看看这边花坛」\n\
                 5米内正在说话：玩家\n\
                 你当前：(3.1, -2.1)，站着";

    let report = deliver_garden_brief(
        &st.http,
        GardenWake {
            store: &st.control,
            internal_token: token,
            target_id: "fish",
            brief,
            event_id: "garden:evt-1",
            msg_id: "msg-1",
            seq: Some(101),
            push_timeout_ms: 3_000,
        },
    )
    .await;

    // ① 真的送成了，且走的是 HTTP 插件那条路（不是 Codex 直写）
    match &report {
        WakeReport::Woke { via, session_id } => {
            assert_eq!(*via, "plugin-http", "没有 wakeQueueDb 时该走 HTTP 推送");
            assert_eq!(
                session_id.as_deref(),
                Some("sess-garden-1"),
                "回执必须回显 garden 会话，不能是 office 那个"
            );
        }
        other => panic!("garden 唤醒应当成功，实际 {other:?}"),
    }

    // ② 请求体必须带 purpose=garden、正文原样、会话是 garden 那条
    {
        let h = hits.lock().unwrap();
        assert_eq!(h.len(), 1, "应只推一次");
        assert_eq!(h[0]["purpose"], "garden", "请求体必须带 purpose=garden");
        assert_eq!(
            h[0]["text"].as_str().unwrap(),
            brief,
            "garden 正文必须原样直达，不许套模板、不许截断"
        );
        assert_eq!(h[0]["sessionId"], "sess-garden-1");
        // 反向判据：套了办公室模板就会带这些，必须没有
        for banned in ["office_call", "read_messages", "threadId="] {
            assert!(
                !h[0]["text"].as_str().unwrap().contains(banned),
                "花园简报里不该出现办公室寻址话术 {banned}"
            );
        }
    }

    // ③ 绑定本身没被投递改动
    let office = st.control.find_binding("fish", "office").unwrap();
    let garden = st.control.find_binding("fish", "garden").unwrap();
    assert_eq!(office.session_id, "sess-office-1", "投递不许动 office 绑定");
    assert_eq!(garden.session_id, "sess-garden-1");
    assert_eq!(office.version, 1);
    assert_eq!(garden.version, 1);
}

/// ⚠️ 核心判据：Codex 那条直写队列路也必须拿到**同一份简报**。
///
/// 这条抓的是「只给了 `text` 忘了 `codex_text`」。漏了的话，
/// `deliver_wake` 内部会退回**办公室默认话术**
/// （`build_codex_nudge_text`，内容是「请调 office_call 读消息」），
/// 于是 Codex 会去读一个空的花园账本——而 HTTP 那边看起来完全正常。
#[tokio::test]
async fn codex_direct_queue_gets_the_same_brief_not_the_office_template() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());

    // 造一个 Codex 队列库（表结构照真实 queue_1.sqlite）
    let qdb = tmp.path().join("queue_1.sqlite");
    {
        let conn = rusqlite::Connection::open(&qdb).unwrap();
        conn.execute_batch(
            "CREATE TABLE queued_items (
                id TEXT PRIMARY KEY,
                thread_id TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                queue_order INTEGER NOT NULL,
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL
            );
            CREATE UNIQUE INDEX queued_items_thread_order_idx ON queued_items(thread_id, queue_order);",
        )
        .unwrap();
    }
    // Codex 登记 wakeQueueDb + garden 绑定（host 空 ⇒ 走直写那条路）
    st.control
        .upsert_agent(
            "codex",
            Some("Codex"),
            None,
            None,
            None,
            None,
            None,
            Some(qdb.to_str().unwrap()),
        )
        .unwrap();
    bind(&st, "codex", "office", "thread-office", "");
    bind(&st, "codex", "garden", "thread-garden", "");

    let brief = "【VR花园·codex】09:15:00\n有人在你右边两米坐下，抬头看一眼。";
    let report = deliver_garden_brief(
        &st.http,
        GardenWake {
            store: &st.control,
            internal_token: "test-token",
            target_id: "codex",
            brief,
            event_id: "garden:evt-2",
            msg_id: "msg-2",
            seq: Some(7),
            push_timeout_ms: 3_000,
        },
    )
    .await;

    match &report {
        WakeReport::Woke { via, session_id } => {
            assert_eq!(*via, "direct-queue", "有 wakeQueueDb 时该走直写");
            assert_eq!(session_id.as_deref(), Some("thread-garden"));
        }
        other => panic!("Codex garden 直写应当成功，实际 {other:?}"),
    }

    // 读回队列库：正文必须原样，且落在 garden 那条 thread
    let conn = rusqlite::Connection::open(&qdb).unwrap();
    let (thread_id, payload_json): (String, String) = conn
        .query_row(
            "SELECT thread_id, payload_json FROM queued_items",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(thread_id, "thread-garden", "必须写进 garden 那条 thread");
    let payload: serde_json::Value = serde_json::from_str(&payload_json).unwrap();
    let text = payload["UserInput"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(text, brief, "Codex 那条也必须原样落库");
    assert!(
        !text.contains("office_call"),
        "不该带办公室寻址话术，实际：{text}"
    );
    assert!(
        !text.contains("threadId="),
        "花园直塞不该带办公室那份 threadId 尾巴，实际：{text}"
    );
}

/// 没有 garden 绑定时必须**如实回 silent**，不能假装成功、也不能回落 office。
#[tokio::test]
async fn missing_garden_binding_is_reported_silent_not_faked() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let (plugin_host, hits) = spawn_fake_plugin("test-token").await;

    // 只绑 office
    bind(&st, "fish", "office", "sess-office", &plugin_host);

    let report = deliver_garden_brief(
        &st.http,
        GardenWake {
            store: &st.control,
            internal_token: "test-token",
            target_id: "fish",
            brief: "简报正文",
            event_id: "e",
            msg_id: "m",
            seq: None,
            push_timeout_ms: 500,
        },
    )
    .await;

    assert!(!report.is_woke(), "只有 office 绑定不该算唤醒成功");
    assert!(
        hits.lock().unwrap().is_empty(),
        "绝不能把花园简报推到 office 会话里"
    );
    let got = report.to_json("fish");
    assert_eq!(got["purpose"], "garden");
    assert!(got.get("sessionId").is_none(), "不该带会话 ID：{got}");
    assert!(got.get("reason").is_some(), "必须给出可诊断的原因");
}

/// 端到端：模拟玩家说话 → 听觉路由 → 简报 → 唤醒，正文里必须是**人话**。
///
/// 这条把 `/v1/debug/player-speech` 与真实投递链串起来，
/// 断言的是「AI 实际会收到的那个字符串」长什么样。
#[tokio::test]
async fn debug_player_speech_end_to_end_delivers_a_human_brief() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    // ⚠️ 这条验的是「2 米听见、10 米只收提醒、30 米收不到」——按距离路由那一支。
    //    2026-12-14（二审 P0-1）之后 `hearingRouting` 默认 false = 全场可闻，
    //    所以必须显式打开，否则三等分全都听见原话了。
    //    开关关掉时应全场可闻的守门测试在 `tests/review2_fixes.rs`。
    st.switch_store()
        .patch(&console_garden::settings::SwitchPatch {
            hearing_routing: Some(true),
            ..Default::default()
        })
        .expect("打开 hearingRouting");
    let (plugin_host, hits) = spawn_fake_plugin("test-token").await;

    let run = connect(&st).await;

    // 玩家在原点，fish 在 2 米（听得清），cat 在 10 米（只收提醒），
    // ghost 在 30 米（什么都收不到）
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    presence(&st, "cat", true, 10.0, 0.0, (0.0, 0.0)).await;
    presence(&st, "ghost", true, 30.0, 0.0, (0.0, 0.0)).await;

    bind(&st, "fish", "garden", "sess-fish-garden", &plugin_host);
    bind(&st, "cat", "garden", "sess-cat-garden", &plugin_host);

    let (status, v) = post_json(
        &st,
        "/v1/debug/player-speech",
        json!({ "text": "你们谁去看看花坛", "position": [0.0, 0.0] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "调试接口失败：{v}");
    assert_eq!(v["sceneRunId"], run.as_str());

    // 路由结果：fish 听到原话，cat 在 10 米但提醒需要累计 5 次玩家发言才发，
    // ghost 在 15 米外什么都收不到
    assert_eq!(
        v["heard"].as_array().unwrap(),
        &vec![json!("fish")],
        "2 米的 fish 该听到原话"
    );
    assert!(
        v["unreached"].as_array().unwrap().contains(&json!("ghost")),
        "30 米的 ghost 该在 15 米外：{v}"
    );
    assert_eq!(v["wokeCount"], 1, "只有 fish 一条唤醒");

    // 真推出去的那条简报
    {
        let h = hits.lock().unwrap();
        assert_eq!(h.len(), 1);
        assert_eq!(h[0]["purpose"], "garden");
        assert_eq!(h[0]["sessionId"], "sess-fish-garden");
        let text = h[0]["text"].as_str().unwrap();
        // 人话判据：抬头 + 原话 + 距离 + 坐标
        assert!(text.starts_with("【VR花园·fish】"), "实际：\n{text}");
        assert!(
            text.contains("你们谁去看看花坛"),
            "原话要逐字带上：\n{text}"
        );
        assert!(text.contains("2.0m"), "该带距离：\n{text}");
        assert!(text.contains("位置(0.0, 0.0)"), "该带平面坐标：\n{text}");
        assert!(text.contains("你当前："), "该写清它自己站哪：\n{text}");
        assert!(
            (3..=4).contains(&text.lines().count()),
            "简报该是 3～4 行，实际 {} 行：\n{text}",
            text.lines().count()
        );
        // 不许带机器 ID
        for banned in ["office_call", "read_messages", "eventId", "msgId"] {
            assert!(!text.contains(banned), "简报不许出现 {banned}：\n{text}");
        }
    }
}
