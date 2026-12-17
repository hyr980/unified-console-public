use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use console_office::bridge::OfficeBridge;
use console_office::data::OfficeDataLayer;
use console_office::http_api::build_router;
use console_shared::env::mint_internal_token;
use console_shared::store::{write_json_atomic, ControlStore, FieldPatch};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio::net::TcpListener;

async fn spawn_office(tmp: &TempDir) -> (String, String, OfficeBridge) {
    let data_root = tmp.path().to_path_buf();
    let office_dir = data_root.join("office");
    let token = mint_internal_token(&data_root);
    let dl = OfficeDataLayer::new(office_dir, data_root);
    let bridge = OfficeBridge::new(dl, token.clone(), String::new(), 2000);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = build_router(bridge.clone(), port);
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://127.0.0.1:{port}"), token, bridge)
}

/// 假插件：**照真实插件规则校验凭条**。
///
/// ⚠️⚠️ 2026-12-07 补这段的原因（阻断：定向唤醒全废）。
///
///    真收端 `host/antigravity/lib/core.mjs:1441` 是全局闸门 —— 除 `GET /console/status`
///    外每个请求都先过 `verifyInternalRequest`：没带 `x-console-internal` 直接
///    401 `internal-token-required`「缺少 x-console-internal 发送方凭条」，
///    凭条对不上 403 `invalid-internal-token`。`/dsh-office/wake` 逃不掉。
///
///    而这个假插件原来是「什么都收，一律回 `{ok:true}`」⇒「推送成功」永远成立。
///    所以办公室漏带凭条时，所有测试仍然全绿，真链路上却一条都唤不醒。
///    这和 `/office/wake` 路径写错那次是**同一类判据失效**：假端点比真端点宽松。
#[derive(Clone)]
struct FakePlugin {
    hits: Arc<Mutex<Vec<Value>>>,
    token: String,
    up: Arc<std::sync::atomic::AtomicBool>,
}

async fn spawn_fake_plugin(token: String) -> (String, Arc<Mutex<Vec<Value>>>, Arc<std::sync::atomic::AtomicBool>) {
    let hits: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let up = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let st = FakePlugin {
        hits: hits.clone(),
        token,
        up: up.clone(),
    };
    let app = Router::new()
        .route(
            // 路径必须是真实插件认的那个：`/dsh-office/wake`（见 core.mjs:1470-1471、
            // host/plugin/lib/index.js:2182）。写成 `/office/wake` 与产品代码一起错，
            // 测试就永远绿。
            "/dsh-office/wake",
            post(
                |State(st): State<FakePlugin>,
                 headers: axum::http::HeaderMap,
                 Json(body): Json<Value>| async move {
                    // ① 验凭条 —— 与 core.mjs:1441 同一判据
                    let got = headers
                        .get("x-console-internal")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if got.is_empty() {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({
                                "ok": false,
                                "code": "internal-token-required",
                                "error": "缺少 x-console-internal 发送方凭条"
                            })),
                        );
                    }
                    if got != st.token {
                        return (
                            StatusCode::FORBIDDEN,
                            Json(json!({
                                "ok": false,
                                "code": "invalid-internal-token",
                                "error": "发送方凭条校验失败"
                            })),
                        );
                    }
                    // ② 凭条通过才记账
                    st.hits.lock().unwrap().push(body);
                    if st.up.load(std::sync::atomic::Ordering::SeqCst) {
                        (StatusCode::OK, Json(json!({ "ok": true, "sessionId": "sess-1" })))
                    } else {
                        (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": "down" })))
                    }
                },
            ),
        )
        .with_state(st);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("127.0.0.1:{}", addr.port()), hits, up)
}

#[tokio::test]
async fn office_auth_codex_queued_items_legacy_state_reassign_and_dot_wake() {
    let tmp = TempDir::new().unwrap();
    let office_dir = tmp.path().join("office");
    std::fs::create_dir_all(&office_dir).unwrap();

    // Seed legacy Node.js `bridge-state.json` using `"delivered"` key before boot!
    write_json_atomic(
        &office_dir.join("bridge-state.json"),
        &json!({
            "savedAt": "2026-12-05T00:00:00Z",
            "delivered": {
                "fish:legacy-already-sent": { "seq": 99, "targets": ["codex"] }
            }
        }),
    )
    .unwrap();
    // Enable Dot wake queue (persistent enqueue only, NO real email sent)
    write_json_atomic(&office_dir.join("dot-wake-config.json"), &json!({ "enabled": true })).unwrap();

    let (base, token, _bridge) = spawn_office(&tmp).await;
    let client = reqwest::Client::new();

    // 1. CORS & auth checks
    let cors_resp = client
        .get(format!("{base}/health"))
        .header("origin", "http://evil.example:9999")
        .send().await.unwrap();
    assert_eq!(cors_resp.status(), 403);

    let stale_resp = client
        .post(format!("{base}/api/call"))
        .header("x-console-internal", "wrong-token")
        .json(&json!({ "memberId": "fish", "tool": "get_members", "args": {} }))
        .send().await.unwrap();
    assert_eq!(stale_resp.status(), 401);

    // 2. Register fish, codex, dot + fake plugin
    let store = ControlStore::new(tmp.path());
    store.upsert_agent("fish", Some("大肥鱼"), None, None, None, None, None, None).unwrap();
    store.upsert_agent("dot", Some("Dot"), None, None, None, None, None, None).unwrap();

    // 假插件用的凭条 = 办公室手里的那个（`mint_internal_token` 同一份），
    // 这样只要办公室按规矩带凭条就能过，没带就必然 401。
    let (plugin_host, hits, plugin_up) = spawn_fake_plugin(token.clone()).await;

    let bad_qdb = tmp.path().join("broken_queue.sqlite");
    Connection::open(&bad_qdb).unwrap(); // missing queued_items table -> falls back to HTTP
    store
        .upsert_agent("codex", Some("Codex"), None, Some(&plugin_host), None, None, None, Some(&bad_qdb.to_string_lossy()))
        .unwrap();
    store.register_session("codex", "sess-codex-1", Some("/ws/a"), Some(&plugin_host)).unwrap();
    store
        .set_binding("codex", "office", "sess-codex-1", FieldPatch::Set(plugin_host.clone()), FieldPatch::Set("/ws/a".into()), None)
        .unwrap()
        .unwrap();

    // 3. Mismatched envelope.source != memberId MUST be rejected (not silently overwritten!)
    let bad_src = client
        .post(format!("{base}/api/message"))
        .header("x-console-internal", &token)
        .json(&json!({
            "memberId": "fish",
            "envelope": {
                "id": "m-bad-src",
                "source": "codex",
                "specversion": "1.0",
                "type": "chat.message",
                "to": ["dot"],
                "data": { "text": "spoof" }
            }
        }))
        .send().await.unwrap();
    assert_eq!(bad_src.status(), 400);

    // 4. Send message while plugin is DOWN -> silent -> retry when UP -> delivered -> 3rd time skipped
    let env = json!({
        "id": "m-retry-1",
        "source": "fish",
        "specversion": "1.0",
        "type": "chat.message",
        "to": ["codex"],
        "data": { "text": "hello codex" }
    });
    let r1: Value = client
        .post(format!("{base}/api/message"))
        .header("x-console-internal", &token)
        .json(&json!({ "memberId": "fish", "envelope": env }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(r1["data"]["silent"].as_array().unwrap().len(), 1);
    assert_eq!(hits.lock().unwrap().len(), 1);

    plugin_up.store(true, std::sync::atomic::Ordering::SeqCst);
    let r2: Value = client
        .post(format!("{base}/api/message"))
        .header("x-console-internal", &token)
        .json(&json!({ "memberId": "fish", "envelope": env }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(r2["duplicate"], true);
    assert_eq!(r2["data"]["delivered"].as_array().unwrap().len(), 1);
    assert_eq!(hits.lock().unwrap().len(), 2);

    // Verify bridge-state.json uses Node-compatible `"delivered"` key
    let st_raw: Value = serde_json::from_str(&std::fs::read_to_string(office_dir.join("bridge-state.json")).unwrap()).unwrap();
    assert!(st_raw.get("delivered").and_then(|v| v.get("fish:m-retry-1")).is_some());
    assert!(st_raw.get("delivered").and_then(|v| v.get("fish:legacy-already-sent")).is_some());

    // 5. 2026-12-18（#1534/#1535）：Codex 登记了 wakeQueueDb 也不再绕开插件直写——必须走插件判定。
    //    旧断言是「direct-queue 成功、绕开 HTTP、排队库多一行、queue_order 0 起」；新契约：
    //    · 插件照常收到 /dsh-office/wake（purpose=office、正文带 eventId/threadId 的寻址话术）
    //    · 排队库 good_qdb 一行都不多（不直写）
    //    · 回执 via=plugin-http；插件回的 ok:true 才记 delivered
    let good_qdb = tmp.path().join("good_queue.sqlite");
    {
        let c = Connection::open(&good_qdb).unwrap();
        c.execute_batch(
            "CREATE TABLE queued_items (
                id TEXT PRIMARY KEY,
                thread_id TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                queue_order INTEGER NOT NULL,
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL,
                UNIQUE(thread_id, queue_order)
            );",
        )
        .unwrap();
    }
    store
        .upsert_agent("codex", Some("Codex"), None, Some(&plugin_host), None, None, None, Some(&good_qdb.to_string_lossy()))
        .unwrap();
    let hits_before = hits.lock().unwrap().len();
    let r_direct: Value = client
        .post(format!("{base}/api/message"))
        .header("x-console-internal", &token)
        .json(&json!({
            "memberId": "fish",
            "envelope": {
                "id": "m-direct-1",
                "source": "fish",
                "specversion": "1.0",
                "type": "chat.message",
                "to": ["codex"],
                "data": { "text": "direct queue wake" }
            }
        }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(
        r_direct["data"]["delivered"][0]["via"], "plugin-http",
        "登记 wakeQueueDb 后也必须走插件判定，不得再 direct-queue 绕开：{r_direct}"
    );
    assert_eq!(
        r_direct["data"]["delivered"][0]["targetId"], "codex",
        "必须是 codex 被叫醒：{r_direct}"
    );
    let hits_after = hits.lock().unwrap().len();
    assert_eq!(hits_after, hits_before + 1, "插件应收到这一次推送（不再被 direct-queue 绕开）");
    // 插件收到的请求体：purpose=office、正文仍是办公室寻址话术（含 eventId 与 threadId）
    {
        let h = hits.lock().unwrap();
        let body = h.last().unwrap();
        assert_eq!(body["purpose"], "office", "办公室唤醒缺省 purpose 仍为 office：{body}");
        let txt = body["text"].as_str().unwrap_or("");
        assert!(txt.contains("office_call"), "办公室话术应仍要求 office_call 读正文：{txt}");
        assert!(txt.contains("eventId=fish:m-direct-1"), "正文应带 eventId：{txt}");
        // 办公室 HTTP 正文一直是 build_wake_text（不带 threadId）；会话由 sessionId 字段指明，
        // 空闲时由 Codex 插件自己拼成带 threadId= 的队列寻址话术。
        assert_eq!(body["sessionId"], "sess-codex-1", "请求体 sessionId 应指向办公室绑定会话：{body}");
        assert_eq!(body["msgId"], "m-direct-1");
        assert_eq!(body["eventId"], "fish:m-direct-1");
    }
    // 负判据：直写队列库必须原封不动（0 行）
    {
        let c = Connection::open(&good_qdb).unwrap();
        let n: i64 = c.query_row("SELECT COUNT(*) FROM queued_items", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "有 wakeQueueDb 也不得绕开插件直写 queued_items（应 0 行，实际 {n}）");
    }

    // 6. Task reassign appends a `task.assign` message & wakes new executor!
    let _ = client
        .post(format!("{base}/api/message"))
        .header("x-console-internal", &token)
        .json(&json!({
            "memberId": "fish",
            "envelope": {
                "id": "m-assign-1",
                "source": "fish",
                "specversion": "1.0",
                "type": "task.assign",
                "to": ["dot"],
                "data": {
                    "task": "T20261206-001",
                    "subtasks": [{ "id": "T20261206-001-1", "to": "dot", "desc": "核对队列" }]
                }
            }
        }))
        .send().await.unwrap();

    // Dot wake queue should have enqueued the message addressed to `dot`
    let dot_q: Value = serde_json::from_str(&std::fs::read_to_string(office_dir.join("dot-wake-queue.json")).unwrap()).unwrap();
    assert_eq!(dot_q["items"].as_array().unwrap().len(), 1);
    assert_eq!(dot_q["items"][0]["kind"], "direct");

    // Reassign T20261206-001-1 from dot -> codex -> wakes codex via direct-queue!
    let re_resp: Value = client
        .post(format!("{base}/api/call"))
        .header("x-console-internal", &token)
        .json(&json!({
            "memberId": "fish",
            "tool": "reassign",
            "args": { "task": "T20261206-001-1", "to": "codex" }
        }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(re_resp["ok"], true);
    assert_eq!(re_resp["data"]["delivered"][0]["targetId"], "codex");

    // 7. read_messages with `member` filter returns only relevant messages
    let filtered: Value = client
        .post(format!("{base}/api/call"))
        .header("x-console-internal", &token)
        .json(&json!({
            "memberId": "fish",
            "tool": "read_messages",
            "args": { "member": "dot" }
        }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(filtered["data"]["count"], 1);
}

/// 回归测试：**定向唤醒必须把发送方凭条带到插件那一步**。
///
/// 2026-12-07 真实故障：#1239 / #1240 都入账了，回执 `delivered` 空，
/// `silent` 里写着「缺少 x-console-internal 发送方凭条」。
/// 根因是 `deliver_to_target` 的 HTTP 推送没带这个头，而收端
/// `host/antigravity/lib/core.mjs:1441` 对除 `GET /console/status` 外的每个请求
/// 都先验凭条 ⇒ 真链路上一条都唤不醒。
///
/// 这个测试的三条判据对应现场要求：
///   ① 正常发送：能入账 + 只唤醒指定成员（别的不叫）
///   ② 唤醒失败：如实进 `silent`，绝不能报 `delivered`
///   ③ 补投原消息：不重复入账（seq 不变、账本行数不变）
#[tokio::test]
async fn direct_wake_carries_sender_token_and_never_reports_false_success() {
    let tmp = TempDir::new().unwrap();
    let office_dir = tmp.path().join("office");
    std::fs::create_dir_all(&office_dir).unwrap();

    let (base, token, _bridge) = spawn_office(&tmp).await;
    let client = reqwest::Client::new();

    let store = ControlStore::new(tmp.path());
    store.upsert_agent("fish", Some("大肥鱼"), None, None, None, None, None, None).unwrap();
    store.upsert_agent("antigravity", Some("猫猫"), None, None, None, None, None, None).unwrap();
    store.upsert_agent("codex", Some("Codex"), None, None, None, None, None, None).unwrap();

    // 假插件：凭条对了才记账，插件「关着」时回 500。
    let (plugin_host, hits, plugin_up) = spawn_fake_plugin(token.clone()).await;
    // 诊断：确认 bridge 生效的凭条与假插件期望的一致（只比长度与相等，不打印内容）
    {
        let on_disk = console_shared::env::read_internal_token(tmp.path());
        assert_eq!(
            on_disk.len(),
            token.len(),
            "磁盘上的凭条长度与 spawn_office 返回的不一致"
        );
        assert_eq!(on_disk, token, "磁盘凭条与返回的 token 必须一致");
    }
    store
        .upsert_agent("antigravity", Some("猫猫"), None, Some(&plugin_host), None, None, None, None)
        .unwrap();
    store
        .register_session("antigravity", "sess-cat-1", None, Some(&plugin_host))
        .unwrap();
    store
        .set_binding(
            "antigravity",
            "office",
            "sess-cat-1",
            FieldPatch::Set(plugin_host.clone()),
            FieldPatch::Set(String::new()),
            None,
        )
        .unwrap()
        .unwrap();
    // codex 故意不注册 host —— 不该被叫，也不该污染结果

    let env = json!({
        "id": "m-token-1",
        "source": "fish",
        "specversion": "1.0",
        "type": "chat.message",
        "to": ["antigravity"],
        "data": { "text": "只叫猫猫" }
    });

    // ① 插件关着 ⇒ 必须如实进 silent，delivered 必须空（不许假报成功）
    let r_down: Value = client
        .post(format!("{base}/api/message"))
        .header("x-console-internal", &token)
        .json(&json!({ "memberId": "fish", "envelope": env }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(
        r_down["data"]["delivered"].as_array().unwrap().len(),
        0,
        "插件没叫醒，delivered 必须为空；实际：{}",
        r_down["data"]["delivered"]
    );
    assert_eq!(
        r_down["data"]["silent"].as_array().unwrap().len(),
        1,
        "插件没叫醒，必须如实进 silent"
    );
    // 凭条对了 ⇒ 插件收到了这次推送（hits 记账在校验通过之后、状态判断之前）。
    // 这一步证明「凭条确实带过去了」，与插件自己 up/down 无关。
    assert_eq!(
        hits.lock().unwrap().len(),
        1,
        "凭条没带过去的话，插件会在验凭条那步就打回，根本记不到账"
    );

    // ② 插件起来 ⇒ 应当真叫醒，且只有 antigravity
    plugin_up.store(true, std::sync::atomic::Ordering::SeqCst);
    let r_up: Value = client
        .post(format!("{base}/api/message"))
        .header("x-console-internal", &token)
        .json(&json!({ "memberId": "fish", "envelope": env }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(
        r_up["data"]["delivered"].as_array().unwrap().len(),
        1,
        "凭条对了就该叫醒；实际 delivered={} silent={}",
        r_up["data"]["delivered"],
        r_up["data"]["silent"]
    );
    assert_eq!(r_up["data"]["delivered"][0]["targetId"], "antigravity");
    assert_eq!(r_up["data"]["delivered"][0]["wake"], true);
    // 只有 antigravity 一个人被叫 —— codex 没 host，绝不能混进 delivered
    assert!(
        !r_up["data"]["delivered"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["targetId"] == "codex"),
        "只该叫指定的成员，codex 不该被叫"
    );
    assert_eq!(
        hits.lock().unwrap().len(),
        2,
        "第①次(插件down) + 第②次(插件up) 各推一次"
    );

    // ③ 补投原消息 ⇒ 不重复入账：账本 seq 不变、行数不变
    let board = office_dir.join("board.jsonl");
    let lines_before = std::fs::read_to_string(&board).unwrap().lines().count();
    let seq_before = std::fs::read_to_string(office_dir.join("seq.txt")).unwrap().trim().to_string();

    let r_dup: Value = client
        .post(format!("{base}/api/message"))
        .header("x-console-internal", &token)
        .json(&json!({ "memberId": "fish", "envelope": env }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(r_dup["duplicate"], true, "同一封重发必须标 duplicate");

    let lines_after = std::fs::read_to_string(&board).unwrap().lines().count();
    let seq_after = std::fs::read_to_string(office_dir.join("seq.txt")).unwrap().trim().to_string();
    assert_eq!(lines_after, lines_before, "补投不许再多写一行账本");
    assert_eq!(seq_after, seq_before, "补投不许推进 seq");
    assert_eq!(
        hits.lock().unwrap().len(),
        2,
        "补投不许再推一次插件（已经叫醒过的按目标防重）"
    );
}