//! 块 1 验收：**同一个 agent 同时有 office 与 garden 两条绑定时，唤醒互不串线**。
//!
//! ## 这条测试要抓的是什么
//!
//! 改造前投递器把 `purpose` 写死成 `"office"`。改成可传 purpose 之后，最危险的
//! 失效模式不是"编译不过"，而是：
//!   · 传了 garden，但底层仍去读 office 那条绑定 ⇒ **花园简报投进了开发会话**
//!   · 直写 Codex 队列时用了 office 的 thread id ⇒ **两个上下文串味**
//!   · 回执里 sessionId 是 office 的 ⇒ 调用方以为成功，实际投错窗口
//! 三者都不会报错，也不会崩，只是把数据推到错的地方。所以判据必须是
//! **"投给了谁" + "投了什么正文"**，不能只看 `ok:true`。
//!
//! ## 判据设计（为什么这样才立得住）
//!
//! 假插件**照真实收端规则校验凭条**（`x-console-internal` 不对就 401/403），
//! 并且把收到的 `purpose` / `text` / `sessionId` 全部记账。于是：
//!   ① 如果投递器没把 purpose 发出去 ⇒ 记账里没有 garden ⇒ 断言失败
//!   ② 如果投递器正文套了办公室模板 ⇒ 记账 text 里会出现"office_call"⇒ 断言失败
//!   ③ 如果投递器查错了绑定 ⇒ 记账 sessionId 会是 office 那个 ⇒ 断言失败
//!
//! 三条都是"只有真做对才会出现的证据"，而不是"假端点什么都收所以永远绿"。

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use console_shared::store::{ControlStore, FieldPatch};
use console_shared::wake::{deliver_wake, DeliveryOutcome, DeliveryVia, WakeDelivery};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio::net::TcpListener;

#[derive(Clone)]
struct FakePlugin {
    hits: Arc<Mutex<Vec<Value>>>,
    token: String,
}

/// 假插件：**照真实规则拒**（与 `host/antigravity/lib/core.mjs` 的全局闸门同判据）。
async fn spawn_fake_plugin(token: String) -> (String, Arc<Mutex<Vec<Value>>>) {
    let hits: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let st = FakePlugin {
        hits: hits.clone(),
        token,
    };
    let app = Router::new()
        .route(
            "/console/wake",
            post(
                |State(st): State<FakePlugin>,
                 headers: axum::http::HeaderMap,
                 Json(body): Json<Value>| async move {
                    let got = headers
                        .get("x-console-internal")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if got.is_empty() {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({ "ok": false, "code": "internal-token-required" })),
                        );
                    }
                    if got != st.token {
                        return (
                            StatusCode::FORBIDDEN,
                            Json(json!({ "ok": false, "code": "invalid-internal-token" })),
                        );
                    }
                    st.hits.lock().unwrap().push(body.clone());
                    // 真实插件回的是**它实际绑定的那个会话**（`wake()` 的 `target.sessionId`），
                    // 所以这里回显请求体带来的 sessionId —— 写成固定串会让
                    // "投对会话"这条判据失效（假端点比真端点宽松，正是要避免的坑）。
                    let sid = body
                        .get("sessionId")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    // 2026-12-17：假插件按 purpose 回 deliveryMode——garden 走插话（steer），
                    // 与真实 DSH 插件（wake() 里 purpose==='garden' ? 'steer' : 'queue'）同口径。
                    let purpose = body
                        .get("purpose")
                        .and_then(|v| v.as_str())
                        .unwrap_or("office");
                    let mode = if purpose == "garden" { "steer" } else { "queue" };
                    (
                        StatusCode::OK,
                        Json(json!({ "ok": true, "sessionId": sid, "deliveryMode": mode })),
                    )
                },
            ),
        )
        .with_state(st);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("127.0.0.1:{}", addr.port()), hits)
}

/// 造一个 Codex 队列库（表结构照真实 `queue_1.sqlite`）。
fn seed_codex_queue_db(path: &std::path::Path) {
    let conn = rusqlite::Connection::open(path).unwrap();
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

fn read_queued(path: &std::path::Path) -> Vec<(String, String, i64)> {
    let conn = rusqlite::Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare("SELECT thread_id, payload_json, queue_order FROM queued_items ORDER BY queue_order")
        .unwrap();
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })
        .unwrap();
    rows.map(|r| r.unwrap()).collect()
}

#[tokio::test]
async fn garden_wake_hits_garden_binding_and_leaves_office_untouched() {
    let tmp = TempDir::new().unwrap();
    let data_root = tmp.path().to_path_buf();
    let store = ControlStore::new(&data_root);
    let token = "test-internal-token".to_string();

    let (plugin_host, hits) = spawn_fake_plugin(token.clone()).await;

    // 两条绑定**同一个 agent**，指向不同会话、不同用途。
    store
        .upsert_agent("fish", Some("大肥鱼"), None, Some(&plugin_host), None, None, None, None)
        .unwrap();
    for sid in ["sess-office-1", "sess-garden-1"] {
        store
            .register_session("fish", sid, None, Some(&plugin_host))
            .unwrap();
    }
    let office = store
        .set_binding(
            "fish",
            "office",
            "sess-office-1",
            FieldPatch::Set(plugin_host.clone()),
            FieldPatch::Set("D:/unity/unity项目/dsh-vrchatwork".into()),
            None,
        )
        .unwrap()
        .unwrap();
    let garden = store
        .set_binding(
            "fish",
            "garden",
            "sess-garden-1",
            FieldPatch::Set(plugin_host.clone()),
            FieldPatch::Set("D:/unified-console-public/extensions/vr-garden/workspace".into()),
            None,
        )
        .unwrap()
        .unwrap();
    assert_eq!(office.version, 1);
    assert_eq!(garden.version, 1);
    assert_ne!(office.session_id, garden.session_id);

    let client = reqwest::Client::new();
    let garden_text = "花园简报：老黄在你左边三米，正看着你。别念稿，直接接话。";

    // ── ① garden 直塞：正文必须原样、必须落 garden 会话、必须带 purpose=garden ──
    let out = deliver_wake(
        &client,
        WakeDelivery {
            store: &store,
            target_id: "fish",
            purpose: "garden",
            session_id: None,
            host: &plugin_host,
            text: garden_text,
            codex_text: Some(garden_text.to_string()),
            msg_id: "msg-garden-1",
            seq: Some(101),
            event_id: "garden:msg-garden-1",
            push_timeout_ms: 3000,
            internal_token: &token,
        },
    )
    .await;
    let DeliveryOutcome::Woke { via, delivered, .. } = &out else {
        panic!("garden 唤醒应当成功，实际：{out:?}");
    };
    assert_eq!(*via, DeliveryVia::PluginHttp);
    assert_eq!(delivered["purpose"], "garden", "回执必须回显 purpose=garden");
    assert_eq!(
        delivered["sessionId"], "sess-garden-1",
        "花园唤醒必须投到 garden 绑定那个会话"
    );
    // 2026-12-17：宿主回执的 deliveryMode（garden=steer 插话进当前轮）必须透传到 delivered。
    assert_eq!(
        delivered["deliveryMode"], "steer",
        "garden 唤醒回执应透传 deliveryMode=steer：{delivered}"
    );

    {
        let h = hits.lock().unwrap();
        assert_eq!(h.len(), 1, "应只推一次");
        assert_eq!(h[0]["purpose"], "garden", "请求体必须带 purpose=garden");
        assert_eq!(
            h[0]["text"].as_str().unwrap(),
            garden_text,
            "garden 正文必须原样直达，不许套模板"
        );
        assert_eq!(h[0]["sessionId"], "sess-garden-1");
        // 反向判据：套了办公室模板就会带这句，必须没有
        assert!(
            !h[0]["text"].as_str().unwrap().contains("office_call"),
            "garden 正文里不该出现办公室提醒模板的寻址话术"
        );
    }

    // ── ② office 唤起：必须落 office 会话、用办公室话术、purpose=office ──
    let office_text = "[办公室通知] 收到来自 antigravity 的新消息（seq=1, eventId=antigravity:m），请调 office_call read_messages 查看。";
    let out2 = deliver_wake(
        &client,
        WakeDelivery {
            store: &store,
            target_id: "fish",
            purpose: "office",
            session_id: None,
            host: &plugin_host,
            text: office_text,
            codex_text: None,
            msg_id: "m",
            seq: Some(1),
            event_id: "antigravity:m",
            push_timeout_ms: 3000,
            internal_token: &token,
        },
    )
    .await;
    assert!(matches!(out2, DeliveryOutcome::Woke { .. }), "office 唤醒应当成功");
    if let DeliveryOutcome::Woke { delivered, .. } = &out2 {
        assert_eq!(delivered["deliveryMode"], "queue", "office 唤醒保持 queue，不插话：{delivered}");
    }
    {
        let h = hits.lock().unwrap();
        assert_eq!(h.len(), 2);
        assert_eq!(h[1]["purpose"], "office");
        assert_eq!(
            h[1]["sessionId"], "sess-office-1",
            "office 唤醒必须投 office 会话，绝不能被 garden 那条顶掉"
        );
    }

    // ── ③ 绑定本身没被改动：两条都还在，版本不变 ──
    let after_office = store.find_binding("fish", "office").unwrap();
    let after_garden = store.find_binding("fish", "garden").unwrap();
    assert_eq!(after_office.version, 1, "投递不许动 office 绑定的版本");
    assert_eq!(after_garden.version, 1, "投递不许动 garden 绑定的版本");
    assert_eq!(after_office.session_id, "sess-office-1");
    assert_eq!(after_garden.session_id, "sess-garden-1");
}

#[tokio::test]
async fn purpose_defaults_to_office_so_legacy_callers_keep_working() {
    let tmp = TempDir::new().unwrap();
    let data_root = tmp.path().to_path_buf();
    let store = ControlStore::new(&data_root);
    let token = "t".to_string();
    let (plugin_host, hits) = spawn_fake_plugin(token.clone()).await;

    store
        .upsert_agent("antigravity", Some("猫猫"), None, Some(&plugin_host), None, None, None, None)
        .unwrap();
    store
        .register_session("antigravity", "sess-cat-office", None, Some(&plugin_host))
        .unwrap();
    store
        .set_binding(
            "antigravity",
            "office",
            "sess-cat-office",
            FieldPatch::Set(plugin_host.clone()),
            FieldPatch::Set(String::new()),
            None,
        )
        .unwrap()
        .unwrap();
    // 再挂一条 garden 绑定：如果缺省没回落到 office，就会被它抢走
    store
        .set_binding(
            "antigravity",
            "garden",
            "sess-cat-garden",
            FieldPatch::Set(plugin_host.clone()),
            FieldPatch::Set(String::new()),
            None,
        )
        .unwrap()
        .unwrap();

    // 旧调用方：purpose 传空（等价于改造前"根本没有这个参数"）
    let client = reqwest::Client::new();
    let out = deliver_wake(
        &client,
        WakeDelivery {
            store: &store,
            target_id: "antigravity",
            purpose: &console_shared::wake::normalize_purpose(None),
            session_id: None,
            host: &plugin_host,
            text: "旧话术",
            codex_text: None,
            msg_id: "m-legacy",
            seq: Some(9),
            event_id: "fish:m-legacy",
            push_timeout_ms: 3000,
            internal_token: &token,
        },
    )
    .await;
    let DeliveryOutcome::Woke { delivered, .. } = &out else {
        panic!("旧调用方必须照样成功，实际：{out:?}");
    };
    assert_eq!(delivered["sessionId"], "sess-cat-office", "缺省必须落 office");
    assert_eq!(delivered["purpose"], "office");
    assert_eq!(hits.lock().unwrap()[0]["sessionId"], "sess-cat-office");
}


/// 2026-12-18（#1534/#1535）：**Codex 登记了 wakeQueueDb 也不许绕开插件直写队列**。
///
/// 旧的 `codex_garden_wake_writes_text_verbatim_into_garden_thread` 断言的是
/// 「有 wakeQueueDb 就直写」，现在路由改了：两入口（office / garden）都必须 POST 给宿主插件，
/// 由插件问转发器忙闲后决定 steer / 空闲队列 / 不投。这里直接验证：
///   ① 登记 wakeQueueDb 后，office 与 garden 都走 plugin-http，**不会写 queue_1.sqlite**
///   ② garden 空闲回执是 idle-queue-start；插件返回 ok:false（忙时 steer 失败/状态未知）⇒ Silent，不直写
///   ③ 已有直写队列文件时，不因它的存在而双投或误报 delivered
#[tokio::test]
async fn codex_with_wake_queue_db_still_goes_through_plugin_and_never_double_writes() {
    use axum::routing::post;
    use axum::extract::State;

    #[derive(Clone)]
    struct Plugin {
        hits: Arc<Mutex<Vec<Value>>>,
        token: String,
        // 每次 wake 回什么：按调用顺序取（最后一项复用）
        replies: Arc<Mutex<Vec<Value>>>,
    }
    async fn wake(
        State(st): State<Plugin>,
        headers: axum::http::HeaderMap,
        Json(body): Json<Value>,
    ) -> (StatusCode, Json<Value>) {
        let got = headers.get("x-console-internal").and_then(|v| v.to_str().ok()).unwrap_or("").trim().to_string();
        if got != st.token {
            return (StatusCode::UNAUTHORIZED, Json(json!({ "ok": false, "code": "invalid-internal-token" })));
        }
        st.hits.lock().unwrap().push(body.clone());
        let mut q = st.replies.lock().unwrap();
        let reply = if q.len() > 1 { q.remove(0) } else { q.first().cloned().unwrap_or(json!({ "ok": true })) };
        (StatusCode::OK, Json(reply))
    }
    let hits: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let replies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(vec![]));
    let token = "t-plugin".to_string();
    let st = Plugin { hits: hits.clone(), token: token.clone(), replies: replies.clone() };
    let app = Router::new().route("/console/wake", post(wake)).with_state(st);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });

    let tmp = TempDir::new().unwrap();
    let data_root = tmp.path().to_path_buf();
    let store = ControlStore::new(&data_root);
    let qdb = data_root.join("queue_1.sqlite");
    seed_codex_queue_db(&qdb);
    // 队列里先放一条已有记录：用来验证「不会因直写而多出任何行」
    {
        let c = rusqlite::Connection::open(&qdb).unwrap();
        c.execute(
            "INSERT INTO queued_items (id, thread_id, payload_json, queue_order, created_at_ms, updated_at_ms) VALUES (?1, ?2, ?3, 0, 1, 1)",
            rusqlite::params!["pre-existing", "thread-preexisting", r#"{"UserInput":{"content":[{"type":"text","text":"old","text_elements":[]}],"client_id":"x"}}"#],
        ).unwrap();
    }

    // Codex 登记 wakeQueueDb + 两条绑定都挂了门牌号（统一走插件判定）
    store
        .upsert_agent("codex", Some("Codex"), None, Some(&host), None, None, None, Some(qdb.to_str().unwrap()))
        .unwrap();
    store.set_binding("codex", "office", "thread-office", FieldPatch::Set(host.clone()), FieldPatch::Keep, None).unwrap().unwrap();
    store.set_binding("codex", "garden", "thread-garden", FieldPatch::Set(host.clone()), FieldPatch::Keep, None).unwrap().unwrap();

    let client = reqwest::Client::new();
    let garden_text = "花园简报：有人在你右边两米坐下，抬头看一眼。";
    let office_text = "[办公室通知] 收到来自 antigravity 的新消息（seq=1, eventId=antigravity:m），请调 office_call read_messages 查看。";

    // ① garden 空闲：宿主回 idle-queue-start（这是插件已把消息写进队列并核实后的回执）
    replies.lock().unwrap().push(json!({ "ok": true, "delivered": true, "deliveryMode": "idle-queue-start", "sessionId": "thread-garden" }));
    let out = deliver_wake(&client, WakeDelivery {
        store: &store, target_id: "codex", purpose: "garden", session_id: None, host: &host,
        text: garden_text, codex_text: Some(garden_text.to_string()), msg_id: "msg-g", seq: Some(7),
        event_id: "garden:msg-g", push_timeout_ms: 3000, internal_token: &token,
    }).await;
    let DeliveryOutcome::Woke { via, delivered, .. } = &out else { panic!("garden 空闲应成功，实际 {out:?}"); };
    assert_eq!(*via, DeliveryVia::PluginHttp, "登记了 wakeQueueDb 也必须走插件，不能直写队列：{out:?}");
    assert_eq!(delivered["deliveryMode"], "idle-queue-start");
    assert_eq!(delivered["sessionId"], "thread-garden");
    { let h = hits.lock().unwrap(); assert_eq!(h.len(), 1, "只推一次给插件"); assert_eq!(h[0]["purpose"], "garden"); assert_eq!(h[0]["text"].as_str().unwrap(), garden_text, "garden 正文仍原样直达，不套办公室模板"); assert_eq!(h[0]["sessionId"], "thread-garden"); }

    // ② garden 忙时 steer 成功（deliveryMode=steer）：Woke 走 plugin-http，同样不写队列
    replies.lock().unwrap().clear();
    replies.lock().unwrap().push(json!({ "ok": true, "delivered": true, "deliveryMode": "steer", "sessionId": "thread-garden", "turnId": "turn-9" }));
    let out2 = deliver_wake(&client, WakeDelivery {
        store: &store, target_id: "codex", purpose: "garden", session_id: None, host: &host,
        text: garden_text, codex_text: Some(garden_text.to_string()), msg_id: "msg-g2", seq: Some(8),
        event_id: "garden:msg-g2", push_timeout_ms: 3000, internal_token: &token,
    }).await;
    let DeliveryOutcome::Woke { via, delivered, .. } = &out2 else { panic!("garden 忙时 steer 应成功，实际 {out2:?}"); };
    assert_eq!(*via, DeliveryVia::PluginHttp);
    assert_eq!(delivered["deliveryMode"], "steer", "steer 回执必须透传：{delivered}");

    // ③ 插件回 ok:false（忙时 steer 失败 / 状态未知）⇒ Silent，绝不可回落直写队列或报成功
    replies.lock().unwrap().clear();
    replies.lock().unwrap().push(json!({ "ok": false, "code": "steer-failed", "error": "expectedTurnId 不匹配；不写队列、不补发" }));
    let out3 = deliver_wake(&client, WakeDelivery {
        store: &store, target_id: "codex", purpose: "office", session_id: None, host: &host,
        text: office_text, codex_text: None, msg_id: "m-o1", seq: Some(9),
        event_id: "fish:m-o1", push_timeout_ms: 3000, internal_token: &token,
    }).await;
    assert!(matches!(out3, DeliveryOutcome::Silent { .. }), "插件回 ok:false 必须如实 Silent，实际 {out3:?}");

    // ④ office 空闲：回执透传，sessionId 是 office 绑定
    replies.lock().unwrap().clear();
    replies.lock().unwrap().push(json!({ "ok": true, "delivered": true, "deliveryMode": "idle-queue-start", "sessionId": "thread-office" }));
    let out4 = deliver_wake(&client, WakeDelivery {
        store: &store, target_id: "codex", purpose: "office", session_id: None, host: &host,
        text: office_text, codex_text: None, msg_id: "m-o2", seq: Some(10),
        event_id: "fish:m-o2", push_timeout_ms: 3000, internal_token: &token,
    }).await;
    let DeliveryOutcome::Woke { via, delivered, .. } = &out4 else { panic!("office 空闲应成功，实际 {out4:?}"); };
    assert_eq!(*via, DeliveryVia::PluginHttp);
    assert_eq!(delivered["sessionId"], "thread-office");
    assert_eq!(delivered["deliveryMode"], "idle-queue-start");

    // ⑤ 关键负判据：queue_1.sqlite 从头到尾只有那条预置记录，**没有**任何直写新增
    let rows = read_queued(&qdb);
    assert_eq!(rows.len(), 1, "登记 wakeQueueDb 也不得再绕开插件直写队列：{rows:?}");
    assert_eq!(rows[0].0, "thread-preexisting");

    // ⑥ 插件全挂（host 不可达）⇒ Silent，不直写、不误报
    let dead_host = "127.0.0.1:1";
    store.set_binding("codex", "office", "thread-office", FieldPatch::Set(dead_host.to_string()), FieldPatch::Keep, None).unwrap().unwrap();
    let out5 = deliver_wake(&client, WakeDelivery {
        store: &store, target_id: "codex", purpose: "office", session_id: None, host: dead_host,
        text: office_text, codex_text: None, msg_id: "m-o3", seq: Some(11),
        event_id: "fish:m-o3", push_timeout_ms: 800, internal_token: &token,
    }).await;
    assert!(matches!(out5, DeliveryOutcome::Silent { .. }), "插件不可达必须如实 Silent，实际 {out5:?}");
    let rows = read_queued(&qdb);
    assert_eq!(rows.len(), 1, "插件不可达时也不得回落直写队列：{rows:?}");
}

#[tokio::test]
async fn media_needs_exact_binding_and_registered_session() {
    use console_shared::wake::media_route;
    let tmp = TempDir::new().unwrap();
    let store = ControlStore::new(tmp.path());
    let token = "stub-token";
    let (host, hits) = spawn_fake_plugin(token.to_owned()).await;
    let client = reqwest::Client::new();
    let request = || WakeDelivery {
        store: &store, target_id: "alpha", purpose: "media", session_id: Some("actual"),
        host: &host, text: "media eventId=media:one", codex_text: None,
        msg_id: "one", seq: None, event_id: "media:one", push_timeout_ms: 3000,
        internal_token: token,
    };
    let bind = |purpose: &str, session: &str, addr| store.set_binding(
        "alpha", purpose, session, addr, FieldPatch::Keep, None,
    ).unwrap().unwrap();
    bind("office", "wrong", FieldPatch::Set(host.clone()));
    store.register_session("alpha", "wrong", None, Some(&host)).unwrap();
    store.register_session("beta", "actual", None, Some(&host)).unwrap();
    assert!(matches!(deliver_wake(&client, request()).await, DeliveryOutcome::Silent {..}));
    bind("media", "actual", FieldPatch::Keep);
    assert!(media_route(&store, "alpha").is_none());
    assert!(hits.lock().unwrap().is_empty());
    // A desktop listener may register its host on the agent alone.
    store.register_session("alpha", "actual", None, None).unwrap();
    store.upsert_agent("alpha", None, None, Some(&host), None, None, None, None).unwrap();
    assert_eq!(media_route(&store, "alpha").unwrap().host, host);
    store.register_session("alpha", "actual", None, Some(&host)).unwrap();
    assert_eq!(media_route(&store, "alpha").unwrap().host, host);
    assert!(matches!(deliver_wake(&client, request()).await, DeliveryOutcome::Woke {..}));
    bind("media", "other", FieldPatch::Set(host.clone()));
    assert!(matches!(deliver_wake(&client, request()).await, DeliveryOutcome::Silent {..}));
    for h in ["https://example.invalid:1234", "127.0.0.1:3456/other", "127.0.0.1:1@example.invalid:2"] {
        bind("media", "actual", FieldPatch::Set(h.into()));
        assert!(media_route(&store, "alpha").is_none());
    }
    let list = hits.lock().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["agentId"], "alpha");
    assert_eq!(list[0]["sessionId"], "actual");
    assert_eq!(list[0]["bindingVersion"], 1);
    assert_eq!(list[0]["purpose"], "media");
}

#[tokio::test]
async fn media_refuses_wrong_session_and_never_posts_to_legacy_path() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let tmp = TempDir::new().unwrap();
    let store = ControlStore::new(tmp.path());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = listener.local_addr().unwrap().to_string();
    let hits = Arc::new(AtomicUsize::new(0));
    let legacy_hits = hits.clone();
    let app = Router::new()
        .route("/console/wake", post(|Json(b): Json<Value>| async move {
            if b["eventId"] == "missing" {
                (StatusCode::NOT_FOUND, Json(json!({})))
            } else {
                (StatusCode::OK, Json(json!({"ok":true,"threadId":"wrong"})))
            }
        }))
        .route("/dsh-office/wake", post(move || async move {
            legacy_hits.fetch_add(1, Ordering::SeqCst);
            Json(json!({"ok": true}))
        }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    store.set_binding("alpha", "media", "expected", FieldPatch::Set(host.clone()),
        FieldPatch::Keep, None).unwrap().unwrap();
    for event_id in ["missing", "wrong"] {
        let outcome = deliver_wake(&reqwest::Client::new(), WakeDelivery {
            store: &store, target_id: "alpha", purpose: "media", session_id: Some("expected"),
            host: &host, text: "media reference", codex_text: None,
            msg_id: "one", seq: None, event_id, push_timeout_ms: 3000,
            internal_token: "stub-token",
        }).await;
        assert!(matches!(outcome, DeliveryOutcome::Silent {..}));
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}
