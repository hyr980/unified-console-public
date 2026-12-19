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
use axum::{Json, Router};
use console_garden::wake_bridge::{deliver_garden_brief, GardenWake, WakeReport};
use console_shared::store::ControlStore;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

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
        require_steer_when_busy: false,
        },
    )
    .await;

    // ① 真的送成了，且走的是 HTTP 插件那条路（不是 Codex 直写）
    match &report {
        WakeReport::Woke { via, session_id, delivery_confirmed } => {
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
        require_steer_when_busy: false,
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
        json!({ "text": "fish，去看看花坛", "position": [0.0, 0.0] }),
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
            text.contains("fish，去看看花坛"),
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

/// 2026-12-18（#1534/#1535）：**Codex 登记了 wakeQueueDb 也必须走插件 HTTP**，正文仍原样直达。
///
/// 旧用例 `codex_direct_queue_gets_the_same_brief_not_the_office_template` 断言的是
/// 「有 wakeQueueDb 时直写 queued_items」。路由改后：两入口都 POST 给宿主插件判定（忙 steer / 空闲队列 / 失败不投）。
/// 这条改为驱动假插件，验证：
///   ① 走 plugin-http，而不是 direct-queue（即使 Queue DB 存在也一行不写）
///   ② 请求体 purpose=garden、text 原样简报、不含办公室寻址话术
///   ③ 假插件回 idle-queue-start（空闲队列启动）⇒ Woke，delivery_confirmed=false（不能证明开了新一轮）
#[tokio::test]
async fn codex_with_wake_queue_db_goes_through_plugin_and_keeps_garden_brief() {
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());

    // 造一个 Codex 队列库并放一条哨兵行：验证这条链路以后不会再往里直写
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
        conn.execute(
            "INSERT INTO queued_items (id, thread_id, payload_json, queue_order, created_at_ms, updated_at_ms) VALUES ('sentinel','thread-sentinel','{}',0,1,1)",
            [],
        )
        .unwrap();
    }

    let token = "test-token";
    let (plugin_host, hits) = spawn_fake_plugin(token).await;

    // Codex 登记 wakeQueueDb + 门牌号（新路由下必须走插件）
    st.control
        .upsert_agent(
            "codex",
            Some("Codex"),
            None,
            Some(&plugin_host),
            None,
            None,
            None,
            Some(qdb.to_str().unwrap()),
        )
        .unwrap();
    bind(&st, "codex", "office", "thread-office", &plugin_host);
    bind(&st, "codex", "garden", "thread-garden", &plugin_host);

    let brief = "【VR花园·codex】09:15:00\n有人在你右边两米坐下，抬头看一眼。";
    let report = deliver_garden_brief(
        &st.http,
        GardenWake {
            store: &st.control,
            internal_token: token,
            target_id: "codex",
            brief,
            event_id: "garden:evt-2",
            msg_id: "msg-2",
            seq: Some(7),
            push_timeout_ms: 3_000,
            require_steer_when_busy: false,
        },
    )
    .await;

    match &report {
        WakeReport::Woke { via, session_id, delivery_confirmed } => {
            assert_eq!(*via, "plugin-http", "登记了 wakeQueueDb 也必须走插件判定（不再直写）：{report:?}");
            assert_eq!(session_id.as_deref(), Some("thread-garden"), "回执 sessionId 应为 garden 绑定会话");
            // 假插件只回 {ok:true, sessionId} 没有 deliveryMode ⇒ 回执无 deliveryMode ⇒ 未确认
            assert!(!*delivery_confirmed, "没有投递模式确认的回执不得标已确认：{report:?}");
        }
        other => panic!("Codex garden 应经插件投递成功，实际 {other:?}"),
    }

    // 请求体：purpose=garden、正文原样、sessionId 是 garden 那条
    {
        let h = hits.lock().unwrap();
        assert_eq!(h.len(), 1, "应只推一次给插件");
        assert_eq!(h[0]["purpose"], "garden", "请求体必须带 purpose=garden");
        assert_eq!(h[0]["text"].as_str().unwrap(), brief, "花园正文必须原样直达，不许套办公室模板");
        assert_eq!(h[0]["sessionId"], "thread-garden");
        for banned in ["office_call", "read_messages", "threadId="] {
            assert!(
                !h[0]["text"].as_str().unwrap().contains(banned),
                "花园简报里不该出现办公室寻址话术 {banned}"
            );
        }
    }

    // 负判据：直写队列库没被这条链路动过（仍只有哨兵行）
    let conn = rusqlite::Connection::open(&qdb).unwrap();
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM queued_items", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1, "登记 wakeQueueDb 也不得直写 queued_items（应仍只有哨兵 1 行，实际 {n}）");
}

/// 2026-12-18（#1535）新分派的核心回归：**宿主上报支持插话但当前空闲 ⇒ BusyGate::Free**，
/// 空闲通道回执 idle-queue-start 不得被误判成「忙转闲竞态」。
///
/// 背景：旧分派 `(steer=true, _) => SteerCapable` 把「支持插话」一律当忙；Codex 经转发器空闲时
/// 也报 gardenSteerSupported=true + activeTurn=false，旧逻辑会把合法空闲投递拦成 Silent。
/// 新分派：支持+空闲 → Free；支持+忙 → SteerCapable；支持+unknown → Unknown。
#[tokio::test]
async fn steer_capable_but_idle_is_free_and_accepts_idle_queue_start() {
    use axum::extract::State;
    use axum::routing::{get, post};
    use console_garden::wake_bridge::{garden_busy_gate, BusyGate};
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct Status {
        body: Value,
        hits: Arc<Mutex<Vec<Value>>>,
    }
    async fn status(State(s): State<Status>) -> Json<Value> {
        Json(s.body.clone())
    }
    async fn wake(State(s): State<Status>, Json(b): Json<Value>) -> (StatusCode, Json<Value>) {
        s.hits.lock().unwrap().push(b.clone());
        // 真实 Codex 插件空闲回执形状：idle-queue-start + delivered:true
        (StatusCode::OK, Json(json!({ "ok": true, "delivered": true, "deliveryMode": "idle-queue-start", "sessionId": b["sessionId"] })))
    }
    async fn spawn_status_plugin(body: Value) -> (String, Arc<Mutex<Vec<Value>>>) {
        let hits = Arc::new(Mutex::new(Vec::new()));
        let st = Status { body, hits: hits.clone() };
        let app = Router::new()
            .route("/console/status", get(status))
            .route("/console/wake", post(wake))
            .with_state(st);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        (format!("127.0.0.1:{}", addr.port()), hits)
    }

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let store = ControlStore::new(tempfile::TempDir::new().unwrap().path());

    // ① 支持插话 + 空闲 ⇒ Free
    let (h_free, _) = spawn_status_plugin(json!({ "ok": true, "state": { "gardenSteerSupported": true, "activeTurn": false } })).await;
    assert_eq!(
        garden_busy_gate(&client, &store, "codex", "t", "thread-garden", &h_free).await,
        BusyGate::Free,
        "支持插话但当前空闲必须归 Free（否则 idle-queue-start 会被误判成忙转闲竞态）"
    );
    // ② 支持插话 + 忙 ⇒ SteerCapable
    let (h_busy, _) = spawn_status_plugin(json!({ "ok": true, "state": { "gardenSteerSupported": true, "activeTurn": true } })).await;
    assert_eq!(
        garden_busy_gate(&client, &store, "codex", "t", "thread-garden", &h_busy).await,
        BusyGate::SteerCapable,
        "支持插话且确实忙才归 SteerCapable"
    );
    // ③ 支持插话 + 忙闲不明 ⇒ Unknown（不能当空闲）
    let (h_unknown, _) = spawn_status_plugin(json!({ "ok": true, "state": { "gardenSteerSupported": true, "activeTurn": null } })).await;
    match garden_busy_gate(&client, &store, "codex", "t", "thread-garden", &h_unknown).await {
        BusyGate::Unknown { .. } => {}
        other => panic!("支持插话但 activeTurn=null 必须 Unknown，实际 {other:?}"),
    }

    // ④ 端到端：支持插话但空闲的 Codex 插件，经 require_steer_when_busy=true 送花园简报 ⇒ 应 Woke（不是 Silent）
    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    let (h_ok, hits) = spawn_status_plugin(json!({ "ok": true, "state": { "gardenSteerSupported": true, "activeTurn": false } })).await;
    bind(&st, "codex", "garden", "thread-garden", &h_ok);
    let brief = "花园简报：空闲时投一条，走空闲队列。";
    let report = deliver_garden_brief(
        &st.http,
        GardenWake {
            store: &st.control,
            internal_token: "test-token",
            target_id: "codex",
            brief,
            event_id: "garden:evt-idle",
            msg_id: "msg-idle",
            seq: Some(1),
            push_timeout_ms: 3_000,
            require_steer_when_busy: true,
        },
    )
    .await;
    match &report {
        WakeReport::Woke { via, delivery_confirmed, .. } => {
            assert_eq!(*via, "plugin-http");
            assert!(!*delivery_confirmed, "空闲队列启动不算已确认新轮：{report:?}");
        }
        other => panic!("支持插话但空闲时，require_steer_when_busy=true 也不得拦截合法空闲投递，实际 {other:?}"),
    }
    assert_eq!(hits.lock().unwrap().len(), 1, "空闲时插件应收到一次 /console/wake");
}

/// 2026-12-18（#1535）：忙时只接受同轮（steer / same-turn-hook）。若忙时宿主回的是空闲通道回执，
/// 仍必须判成忙转闲竞态 ⇒ Silent、不补发。
#[tokio::test]
async fn busy_steer_capable_rejects_idle_queue_start_as_race() {
    use axum::extract::State;
    use axum::routing::{get, post};
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct St { hits: Arc<Mutex<Vec<Value>>> }
    async fn status() -> Json<Value> {
        Json(json!({ "ok": true, "state": { "gardenSteerSupported": true, "activeTurn": true } }))
    }
    async fn wake(State(s): State<St>, Json(b): Json<Value>) -> (StatusCode, Json<Value>) {
        s.hits.lock().unwrap().push(b.clone());
        // 宿主忙时却回了空闲通道（模拟忙转闲竞态）
        (StatusCode::OK, Json(json!({ "ok": true, "delivered": true, "deliveryMode": "idle-queue-start", "sessionId": "thread-garden" })))
    }
    let hits = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new().route("/console/status", get(status)).route("/console/wake", post(wake)).with_state(St { hits: hits.clone() });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });

    let tmp = tempfile::TempDir::new().unwrap();
    let st = state_at(tmp.path(), test_limits());
    bind(&st, "codex", "garden", "thread-garden", &host);
    let report = deliver_garden_brief(
        &st.http,
        GardenWake {
            store: &st.control,
            internal_token: "test-token",
            target_id: "codex",
            brief: "忙时投的一条",
            event_id: "garden:evt-race",
            msg_id: "msg-race",
            seq: Some(2),
            push_timeout_ms: 3_000,
            require_steer_when_busy: true,
        },
    )
    .await;
    match &report {
        WakeReport::Silent { reason } => assert!(reason.contains("delivery-mode-busy-mismatch"), "应是忙时收到空闲回执的竞态判定：{reason}"),
        other => panic!("忙时却收到 idle-queue-start 必须判为未投递，实际 {other:?}"),
    }
}
