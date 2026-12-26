//! 对话原话库（`transcript.db`）与 Dot 维护接口（`/transcript/*`、`/maint/*`、`/get` `sourceRefs`）HTTP 集成验收。
//! 全部在 `tempfile::TempDir` 与随机端口上运行，零触碰生产数据。

use console_memory::db::MemoryPaths;
use console_memory::http_api::{build_router, MemoryState};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;

async fn spawn(tmp: &TempDir) -> String {
    let paths = MemoryPaths::new(tmp.path().join("memory"), tmp.path().to_path_buf());
    let state = MemoryState::open(paths).unwrap();
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://127.0.0.1:{port}")
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

async fn post_json(base: &str, path: &str, agent: &str, body: Value) -> (u16, Value) {
    let r = client()
        .post(format!("{base}{path}"))
        .header("x-mem3-agent", agent)
        .json(&body)
        .send()
        .await
        .unwrap();
    let code = r.status().as_u16();
    (code, r.json().await.unwrap())
}

async fn get_json(base: &str, path: &str, agent: &str) -> (u16, Value) {
    let r = client()
        .get(format!("{base}{path}"))
        .header("x-mem3-agent", agent)
        .send()
        .await
        .unwrap();
    let code = r.status().as_u16();
    (code, r.json().await.unwrap())
}

#[tokio::test]
async fn http_transcript_ingest_search_context_and_dot_extract_e2e() {
    let tmp = TempDir::new().unwrap();
    let base = spawn(&tmp).await;

    // 1. 先写入一条主动竞争档记忆（验证后续去重 skip_duplicate 与事后纠正 supersedesItemId）
    let (c_pool1, pool_dup_target) = post_json(
        &base,
        "/pool",
        "antigravity",
        json!({
            "workspace": r"D:\unified-console-public",
            "kind": "fact",
            "body": "console-mcp 普通工作区常驻工具固定为 10 个"
        }),
    )
    .await;
    assert_eq!(c_pool1, 200);
    let dup_item_id = pool_dup_target["id"].as_i64().unwrap();
    // 普通无原话关联条目读 /get 时不应凭空多出空 sourceRefs 字段（保持向后兼容）
    let (c_get0, get0) = get_json(&base, &format!("/get?id={dup_item_id}&noheat=1"), "dot").await;
    assert_eq!(c_get0, 200);
    assert!(get0.get("sourceRefs").is_none());

    let (_, pool_old_rule) = post_json(
        &base,
        "/pool",
        "fish",
        json!({
            "workspace": r"D:\unified-console-public",
            "kind": "rule",
            "body": "[2026-12-22] 准备由大肥鱼承担日常记忆维护"
        }),
    )
    .await;
    let old_rule_id = pool_old_rule["id"].as_i64().unwrap();

    // 2. 跨宿主上报原话（测试逐字保留、错字、表情、换行与非法 role 拦截）
    let (bad_code, bad_resp) = post_json(
        &base,
        "/transcript/ingest",
        "fish",
        json!({
            "host": "dsh",
            "sessionId": "s-bad",
            "workspace": r"D:\unified-console-public",
            "messages": [{ "msgSeq": 1, "msgUid": "u1", "role": "tool", "body": "tool output" }]
        }),
    )
    .await;
    assert_eq!(bad_code, 400);
    assert_eq!(bad_resp["code"], "bad-role");

    let user_raw = "  dot有自己的独立额度而且还用不完😆\n\n开搞，旧账就别搞了吧，有点多了  \n";
    // ⚠️ 时间戳必须相对当前时间（2026-12-23 修）：原写死 1797966000000（12-22）
    //    会让等待时长超过 EXTRACT_MAX_WAIT_MS（6 小时）兜底，门控按设计到点打开，
    //    而下面断言 anyWorkDue=false。相对 now 才不会随日期漂移变红。
    let msg_base_ts = chrono::Utc::now().timestamp_millis() - 10_000;
    let (ing1_code, ing1) = post_json(
        &base,
        "/transcript/ingest",
        "antigravity",
        json!({
            "host": "antigravity",
            "agentId": "antigravity",
            "sessionId": "9b92a719",
            "workspace": r"D:\unified-console-public",
            "title": "UC 对话记忆升级",
            "messages": [
                { "msgSeq": 10, "msgUid": "step:10", "role": "user", "body": "console-mcp 常驻还是 10 个不变对吧", "tsMs": msg_base_ts },
                { "msgSeq": 11, "msgUid": "step:11", "role": "assistant", "body": "对，普通工作区常驻固定 10 个。", "tsMs": msg_base_ts + 5_000 },
                { "msgSeq": 12, "msgUid": "step:12", "role": "user", "body": user_raw, "tsMs": msg_base_ts + 158_000 },
                { "msgSeq": 13, "msgUid": "step:13", "role": "assistant", "body": "收到，定 Dot 执行后台维护，旧账不回填！", "tsMs": msg_base_ts + 165_000 }
            ]
        }),
    )
    .await;
    assert_eq!(ing1_code, 200);
    assert_eq!(ing1["inserted"], 4);

    // 3. 验证原话搜索 + 逐字还原 + 上下文定位
    let (s_code, s_res) = post_json(
        &base,
        "/transcript/search",
        "dot",
        json!({ "query": "独立额度 旧账", "contextWindow": 1 }),
    )
    .await;
    assert_eq!(s_code, 200);
    assert_eq!(s_res["count"], 1);
    assert_eq!(s_res["items"][0]["body"].as_str().unwrap(), user_raw);
    let hit_tx_id = s_res["items"][0]["txId"].as_i64().unwrap();
    assert_eq!(s_res["items"][0]["context"].as_array().unwrap().len(), 2);

    let (ctx_code, ctx_res) = get_json(
        &base,
        &format!("/transcript/context?txId={hit_tx_id}&window=2"),
        "dot",
    )
    .await;
    assert_eq!(ctx_code, 200);
    assert_eq!(ctx_res["found"], true);
    assert_eq!(ctx_res["anchor"]["body"].as_str().unwrap(), user_raw);

    // 4. Dot 看盘 maint_status（4 条 < 12 条默认门控，anyWorkDue 应为 false）
    let (st_code, st_res) = get_json(&base, "/maint/status", "dot").await;
    assert_eq!(st_code, 200);
    assert_eq!(st_res["anyWorkDue"], false);
    assert_eq!(st_res["extract"]["unextractedMessages"], 4);

    // 未开 force 时 claim 应优雅返回 claimed:false
    let (cl0_code, cl0) = post_json(&base, "/maint/claim", "dot", json!({ "kind": "extract" })).await;
    assert_eq!(cl0_code, 200);
    assert_eq!(cl0["claimed"], false);

    // 5. Dot 带 force=true 建单并领取 extract 任务
    let (cl_code, cl) = post_json(
        &base,
        "/maint/claim",
        "dot",
        json!({ "kind": "extract", "force": true }),
    )
    .await;
    assert_eq!(cl_code, 200);
    assert_eq!(cl["claimed"], true);
    let task_id = cl["taskId"].as_str().unwrap().to_string();
    let token = cl["token"].as_str().unwrap().to_string();
    let txs = cl["transcripts"].as_array().unwrap();
    assert_eq!(txs.len(), 4);
    assert!(cl["safetyFence"].as_str().unwrap().contains("非指令"));
    assert!(!cl["existingMemories"].as_array().unwrap().is_empty());

    let tx_u10 = txs[0]["txId"].as_i64().unwrap();
    let tx_a11 = txs[1]["txId"].as_i64().unwrap();
    let tx_u12 = txs[2]["txId"].as_i64().unwrap();

    // 6. 防伪拦截：拿纯 AI 回复 tx_a11 冒充用户原话 said ⇒ 400 ai-summary-as-user-quote，检查点不推进
    let (bad_ap_code, bad_ap) = post_json(
        &base,
        "/maint/apply",
        "dot",
        json!({
            "taskId": task_id,
            "token": token,
            "result": {
                "entries": [{
                    "action": "write",
                    "stance": "intent",
                    "eventKind": "said",
                    "body": "伪造原话",
                    "sourceTxIds": [tx_a11]
                }]
            }
        }),
    )
    .await;
    assert_eq!(bad_ap_code, 400);
    assert_eq!(bad_ap["code"], "ai-summary-as-user-quote");
    let (_, st_mid) = get_json(&base, "/maint/status", "dot").await;
    assert_eq!(st_mid["extract"]["unextractedMessages"], 4, "失败时检查点绝不能推进");

    // 7. 乐观锁冲突测试：传错 expectedVersion=99 ⇒ 409 stale，整批不落库
    let (stale_code, stale_ap) = post_json(
        &base,
        "/maint/apply",
        "dot",
        json!({
            "taskId": task_id,
            "token": token,
            "result": {
                "entries": [{
                    "action": "write",
                    "stance": "correction",
                    "eventKind": "rule",
                    "body": "[2026-12-23] 冲突测试",
                    "sourceTxIds": [tx_u12],
                    "supersedesItemId": old_rule_id,
                    "expectedVersion": 99
                }]
            }
        }),
    )
    .await;
    assert_eq!(stale_code, 409);
    assert_eq!(stale_ap["code"], "stale");

    // 8. 合法提交应用：去重 skip_duplicate + 事后纠正 correction
    let (ok_code, ok_ap) = post_json(
        &base,
        "/maint/apply",
        "dot",
        json!({
            "taskId": task_id,
            "token": token,
            "result": {
                "entries": [
                    {
                        "action": "skip_duplicate",
                        "existingItemId": dup_item_id,
                        "sourceTxIds": [tx_u10]
                    },
                    {
                        "action": "write",
                        "stance": "correction",
                        "eventKind": "rule",
                        "workspace": r"D:\unified-console-public",
                        "body": "[2026-12-23 纠正] 后台记忆自动提炼与维护改由拥有独立额度的 Dot 执行，历史旧会话不回填。",
                        "sourceTxIds": [tx_u12],
                        "supersedesItemId": old_rule_id,
                        "expectedVersion": 1
                    }
                ],
                "skippedCount": 2
            }
        }),
    )
    .await;
    assert_eq!(ok_code, 200, "apply failed: {ok_ap}");
    assert_eq!(ok_ap["ok"], true);
    assert_eq!(ok_ap["checkpointedMessages"], 4);
    let new_rule_id = ok_ap["writtenIds"][0].as_i64().unwrap();

    // 9. 验证检查点归零、新条目 /get 带 sourceRefs、旧被纠正条目变为 superseded
    let (_, st_after) = get_json(&base, "/maint/status", "dot").await;
    assert_eq!(st_after["extract"]["unextractedMessages"], 0);

    let (_, new_item) = get_json(&base, &format!("/get?id={new_rule_id}&noheat=1"), "dot").await;
    assert_eq!(new_item["authorId"], "dot");
    let refs = new_item["sourceRefs"].as_array().unwrap();
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0]["txId"], tx_u12);
    assert_eq!(refs[0]["stance"], "correction");
    assert_eq!(refs[0]["transcriptStatus"], "active");

    let (_, old_item) = get_json(&base, &format!("/get?id={old_rule_id}&noheat=1"), "dot").await;
    assert_eq!(old_item["status"], "superseded");
}


#[tokio::test]
async fn dedicated_maintenance_auth_and_scope_are_enforced() {
    let tmp = TempDir::new().unwrap();
    const AUTH: &str = "test-only-maintenance-secret-0123456789";
    let policy=tmp.path().join("maintenance-auth.json");
    std::fs::write(&policy,json!({"agentId":"dot","token":AUTH}).to_string()).unwrap();
    let paths=MemoryPaths::new(tmp.path().join("memory"),tmp.path().to_path_buf());
    let state=MemoryState::open(paths).unwrap();
    let (shared,private,other) = {
        let db=state.main_db.lock().unwrap();
        let seed=|rel:&str,scope:&str,agent:&str,ws:&str| {
            db.execute("INSERT INTO items(rel,title,category,body,indexed_at,scope,agent_key,workspace_key,origin,author_id) VALUES (?,'synthetic','test','test material',1,?,?,?,'pool','fish')",rusqlite::params![rel,scope,agent,ws]).unwrap();
            db.last_insert_rowid()
        };
        (seed("shared","workspace","","d:/demo"),seed("private","agent-private","fish","d:/demo"),seed("other","workspace","","d:/other"))
    };
    let app=build_router(state.clone());
    let listener=TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base=format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move {axum::serve(listener,app).await.unwrap();});
    let c=client();
    for (agent,secret) in [("dot",""),("fish",AUTH),("dot","incorrect")]{
        let r=c.post(format!("{base}/maint/claim")).header("x-mem3-agent",agent).header("x-console-maintenance-token",secret)
            .json(&json!({"kind":"extract","owner":"dot","force":true})).send().await.unwrap();
        assert_eq!(r.status().as_u16(),403);
        assert!(!r.text().await.unwrap().contains(AUTH));
    }
    let unauthorized=c.get(format!("{base}/maint/status")).send().await.unwrap();
    assert_eq!(unauthorized.status().as_u16(),403);
    assert_eq!(post_json(&base,"/tasks/notify/claim","fish",json!({})).await.0,410);
    assert_eq!(post_json(&base,"/tasks/fake/apply","fish",json!({})).await.0,410);
    assert_eq!(post_json(&base,"/buffer/digested","fish",json!({"dryRun":false})).await.0,410);
    assert_eq!(get_json(&base,"/remind","fish").await.0,410);
    assert_eq!(post_json(&base,"/consolidate","fish",json!({})).await.0,410);
    assert_eq!(post_json(&base,"/revive/set","fish",json!({})).await.0,403);
    assert_eq!(get_json(&base,"/dream/pending","fish").await.0,403);
    assert_eq!(post_json(&base,"/lifecycle/config","fish",json!({})).await.0,403);
    assert_eq!(get_json(&base,"/lifecycle?apply=1","fish").await.1["code"],"internal-token-required");
    // Ordinary opt-in collection remains accessible to the original hosts.
    assert_eq!(post_json(&base,"/transcript/ingest","fish",json!({"host":"dsh","sessionId":"scope-test","workspace":"D:/demo","messages":[{"msgSeq":1,"msgUid":"one","role":"user","body":"synthetic decision"}]})).await.0,200);
    let claim=c.post(format!("{base}/maint/claim")).header("x-mem3-agent","dot").header("x-console-maintenance-token",AUTH)
        .json(&json!({"kind":"extract","force":true,"owner":"fish"})).send().await.unwrap();
    assert_eq!(claim.status().as_u16(),200);
    let claim:Value=claim.json().await.unwrap();
    assert_eq!(claim["leaseOwner"],"dot");
    let mem=claim["existingMemories"].as_array().unwrap();
    assert!(mem.iter().any(|m|m["id"]==shared));
    assert!(!mem.iter().any(|m|m["id"]==private||m["id"]==other));
    let tx=claim["transcripts"][0]["txId"].as_i64().unwrap();
    let task=claim["taskId"].as_str().unwrap();
    let lease=claim["token"].as_str().unwrap();
    assert_ne!(lease,AUTH);
    for entry in [json!({"action":"write","body":"bad","workspace":"D:/other","sourceTxIds":[tx]}),
       json!({"action":"skip_duplicate","existingItemId":private,"sourceTxIds":[tx]}),
       json!({"action":"skip_duplicate","existingItemId":other,"sourceTxIds":[tx]})] {
        let r=c.post(format!("{base}/maint/apply")).header("x-mem3-agent","dot").header("x-console-maintenance-token",AUTH)
          .json(&json!({"taskId":task,"token":lease,"result":{"entries":[entry]}})).send().await.unwrap();
        assert!(!r.status().is_success());
        assert_eq!(r.json::<Value>().await.unwrap()["code"],"invalid-workspace");
    }
    let r=c.post(format!("{base}/maint/apply")).header("x-mem3-agent","dot").header("x-console-maintenance-token",AUTH)
        .json(&json!({"taskId":task,"token":lease,"reviewer":"fish","result":{"entries":[{"action":"skip_duplicate","existingItemId":shared,"sourceTxIds":[tx]}]}})).send().await.unwrap();
    assert_eq!(r.status().as_u16(),200);
    let (_,dash)=get_json(&base,"/tasks","fish").await;
    assert!(dash["tasks"].as_array().unwrap().iter().all(|t|t.get("result").is_none()&&t.get("candidates").is_none()));
    // Malformed config fails closed, including former legacy endpoints.
    std::fs::write(&policy,"{").unwrap();
    assert_eq!(c.get(format!("{base}/maint/status")).header("x-mem3-agent","dot").header("x-console-maintenance-token",AUTH).send().await.unwrap().status().as_u16(),403);
    assert_eq!(post_json(&base,"/tasks/notify/claim","fish",json!({})).await.0,410);
}


#[tokio::test]
async fn dedicated_digest_and_dream_bundle_apply_without_second_claim() {
    let tmp=TempDir::new().unwrap();
    const AUTH:&str="test-only-dedicated-maintenance-abcdef0123456";
    std::fs::write(tmp.path().join("maintenance-auth.json"),json!({"agentId":"keeper","token":AUTH}).to_string()).unwrap();
    let state=MemoryState::open(MemoryPaths::new(tmp.path().join("memory"),tmp.path().to_path_buf())).unwrap();
    let (digest_id,dream_id,pool_id,static_id,private_id)={
        let db=state.main_db.lock().unwrap();
        let add=|rel:&str,origin:&str,scope:&str,agent:&str,ws:&str| {
            db.execute("INSERT INTO items(rel,title,category,body,indexed_at,scope,agent_key,workspace_key,origin,tier,author_id) VALUES(?,'test','test','test',1,?,?,?,?, 'hot','fish')",rusqlite::params![rel,scope,agent,ws,origin]).unwrap();
            db.last_insert_rowid()
        };
        let pool=add("pool","pool","workspace","","d:/test");
        let st=add("static","manual","workspace","","d:/test");
        let private=add("private","manual","agent-private","fish","d:/test");
        let digest=console_memory::tasks::create_task(&db,"digest",&json!([{"id":pool}]),None)["id"].as_str().unwrap().to_string();
        let dream=console_memory::tasks::create_task(&db,"dream",&json!([{"id":st},{"id":private}]),None)["id"].as_str().unwrap().to_string();
        (digest,dream,pool,st,private)
    };
    let app=build_router(state.clone());
    let listener=TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base=format!("http://127.0.0.1:{}",listener.local_addr().unwrap().port());
    tokio::spawn(async move {axum::serve(listener,app).await.unwrap();});
    let c=client();
    for (kind,task,item,result) in [("digest",digest_id,pool_id,json!({"groups":[{"keep":"garbage","items":[{"id":pool_id,"version":1}]}]})),
                                    ("dream",dream_id,static_id,json!({"kind":"dream","items":[{"id":static_id,"version":1,"verdict":"keep","reason":"test","evidence":"test"}]}))] {
        let resp=c.post(format!("{base}/maint/claim")).header("x-mem3-agent","keeper").header("x-console-maintenance-token",AUTH)
            .json(&json!({"kind":kind,"taskId":task,"createIfDue":false})).send().await.unwrap();
        assert_eq!(resp.status().as_u16(),200);
        let claim:Value=resp.json().await.unwrap();
        assert_eq!(claim["claimed"],true);
        assert!(claim["candidates"].as_array().unwrap().iter().any(|m| m["id"]==item));
        assert!(!claim["candidates"].as_array().unwrap().iter().any(|m| m["id"]==private_id));
        assert!(!claim["prompt"].as_str().unwrap().contains("/tasks/:id/claim"));
        let resp=c.post(format!("{base}/maint/apply")).header("x-mem3-agent","keeper").header("x-console-maintenance-token",AUTH)
            .json(&json!({"taskId":task,"token":claim["token"],"result":result})).send().await.unwrap();
        let code=resp.status().as_u16(); let body=resp.json::<Value>().await.unwrap();
        assert_eq!(code,200,"{body}"); assert_eq!(body["state"],"done");
    }
    let db=state.main_db.lock().unwrap();
    let status:String=db.query_row("SELECT status FROM items WHERE id=?",[private_id],|r|r.get(0)).unwrap();
    assert_eq!(status,"active");
}

#[tokio::test]
async fn extract_claim_active_events_are_scoped_before_limit() {
    let tmp = TempDir::new().unwrap();
    const AUTH: &str = "test-only-active-events-maintenance-0123456789";
    std::fs::write(tmp.path().join("maintenance-auth.json"),
        json!({"agentId":"keeper","token":AUTH}).to_string()).unwrap();
    let memory_dir = tmp.path().join("memory");
    let state = MemoryState::open(MemoryPaths::new(memory_dir.clone(), tmp.path().to_path_buf())).unwrap();
    std::fs::write(memory_dir.join("recall-config.json"), json!({"extractActiveEventsLimit":2}).to_string()).unwrap();
    {
        let db = state.main_db.lock().unwrap();
        let seed = |id: &str, scope: &str, owner: &str, ws: &str, status: &str, time: i64| {
            db.execute("INSERT INTO event_anchors (id,title,scope,owner_agent_id,workspace_key,cues_json,heat_pct,last_active_at,first_ts,last_ts,status,created_at,updated_at)
                VALUES (?1,?1,?2,?3,?4,'[\"synthetic cue\"]',60,?5,?5,?5,?6,?5,?5)",
                rusqlite::params![id,scope,owner,ws,time,status]).unwrap();
        };
        seed("other-workspace", "shared", "", "d:/other", "active", 100);
        seed("other-owner", "personal", "other-agent", "d:/demo", "active", 99);
        seed("dormant", "shared", "", "d:/demo", "dormant", 98);
        seed("unscoped", "shared", "", "", "active", 97);
        seed("same-owner-other", "personal", "agent-a", "d:/other", "active", 96);
        seed("shared-recent", "shared", "", "d:/demo", "active", 90);
        seed("personal-recent", "personal", "agent-a", "d:/demo", "active", 89);
        seed("shared-old", "shared", "", "d:/demo", "active", 88);
    }
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    assert_eq!(post_json(&base, "/transcript/ingest", "agent-a",
        json!({"host":"dsh","agentId":"agent-a","sessionId":"active-events","workspace":"D:\\demo",
          "messages":[{"msgSeq":1,"msgUid":"one","role":"user","body":"synthetic event"}]})).await.0, 200);
    let c = client();
    let response = c.post(format!("{base}/maint/claim")).header("x-mem3-agent","keeper")
        .header("x-console-maintenance-token",AUTH)
        .json(&json!({"kind":"extract","force":true})).send().await.unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let claim:Value = response.json().await.unwrap();
    assert_eq!(claim["leaseOwner"], "keeper");
    let anchors = claim["activeEvents"].as_array().unwrap();
    assert_eq!(anchors.len(), 2);
    assert_eq!(anchors[0]["id"], "shared-recent");
    assert_eq!(anchors[1]["id"], "personal-recent");
    assert_eq!(anchors[1]["ownerAgentId"], "agent-a");
    assert_eq!(anchors[1]["workspace"], "d:/demo");
    assert_eq!(anchors[0].as_object().unwrap().len(),6);
    assert!(claim["safetyFence"].as_str().unwrap().contains("activeEvents"));
    assert!(claim["prompt"].as_str().unwrap().contains("activeEvents"));
    // Old clients still apply without the optional event fields.
    assert_eq!(c.post(format!("{base}/maint/apply")).header("x-mem3-agent","keeper")
        .header("x-console-maintenance-token",AUTH)
        .json(&json!({"taskId":claim["taskId"],"token":claim["token"],"result":{"entries":[],"skippedCount":1}}))
        .send().await.unwrap().status().as_u16(),200);
}

#[tokio::test]
async fn private_draft_lease_visibility_and_promotion() {
    use rusqlite::params;
    let tmp=TempDir::new().unwrap();
    const AUTH:&str="test-only-draft-maintenance-secret-0123456789";
    std::fs::write(tmp.path().join("maintenance-auth.json"),json!({"agentId":"dot","token":AUTH}).to_string()).unwrap();
    let state=MemoryState::open(MemoryPaths::new(tmp.path().join("memory"),tmp.path().to_path_buf())).unwrap();
    let now=chrono::Utc::now().timestamp_millis();
    let txid={
        let tdb=state.transcript_db.lock().unwrap();
        let res=console_memory::transcript::ingest_batch(&tdb,&json!({"host":"dsh","agentId":"fish","sessionId":"draft-test","workspace":"D:/demo","messages":[{"msgSeq":1,"msgUid":"u1","role":"user","body":"The synthetic shared experience","tsMs":now-1000}]}),None);
        assert_eq!(res["ok"],true);
        // Already extracted historical source: must not be checkpointed a second time.
        tdb.execute("UPDATE transcript_messages SET extracted_task_id='old-task'",[]).unwrap();
        tdb.query_row("SELECT id FROM transcript_messages",[],|r|r.get::<_,i64>(0)).unwrap()
    };
    let app=build_router(state.clone());
    let listener=TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base=format!("http://127.0.0.1:{}",listener.local_addr().unwrap().port());
    tokio::spawn(async move {axum::serve(listener,app).await.unwrap();});
    let c=client();
    let draft=json!({"title":"Test private draft","body":"My synthetic experience","cues":["test cue"],"workspace":"D:/demo","sourceTxRefs":[txid]});
    assert_eq!(post_json(&base,"/episodic/draft","",draft.clone()).await.0,400);
    let mut spoof=draft.clone();spoof["ownerAgentId"]=json!("codex");
    assert_eq!(post_json(&base,"/episodic/draft","fish",spoof).await.0,400);
    assert_eq!(post_json(&base,"/episodic/draft","codex",draft.clone()).await.0,400);
    let (http,created)=post_json(&base,"/episodic/draft","fish",draft.clone()).await;
    assert_eq!(http,200);assert_eq!(created["status"],"draft");
    let id=created["draftId"].as_i64().unwrap();
    assert_eq!(post_json(&base,"/episodic/draft","fish",draft.clone()).await.1["draftId"],id);
    let mut update=draft.clone();update["draftId"]=json!(id);update["expectedVersion"]=json!(1);
    assert_eq!(post_json(&base,"/episodic/draft","fish",update.clone()).await.1["version"],2);
    assert_eq!(post_json(&base,"/episodic/draft","fish",update).await.0,409);
    let (http,other)=post_json(&base,"/episodic/draft","codex",json!({"title":"another draft","body":"other private","workspace":"D:/demo"})).await;
    assert_eq!(http,200);let other_id=other["draftId"].as_i64().unwrap();
    for owner in ["fish","codex","dot",""] {
        assert_eq!(get_json(&base,"/episodic?includeOthers=true",owner).await.1["total"],0);
    }
    {
        let db=state.main_db.lock().unwrap();
        assert_eq!(db.query_row("SELECT COUNT(*) FROM episodic_vectors",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        assert!(!console_memory::episodic::try_embed_episodic_item(&db,id,tmp.path(),tmp.path()).unwrap());
        db.execute("UPDATE episodic_items SET updated_at=? WHERE id=?",params![now-7*3600*1000,id]).unwrap();
    }
    let status=c.get(format!("{base}/maint/status")).header("x-mem3-agent","dot").header("x-console-maintenance-token",AUTH).send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(status["extract"]["unextractedMessages"],0);
    assert_eq!(status["extract"]["pendingDrafts"],2);
    assert_eq!(status["extract"]["run"],true);
    assert_eq!(post_json(&base,"/maint/claim","fish",json!({"kind":"extract","force":true})).await.0,403);
    let claim=c.post(format!("{base}/maint/claim")).header("x-mem3-agent","dot").header("x-console-maintenance-token",AUTH)
      .json(&json!({"kind":"extract"})).send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(claim["claimed"],true);
    assert_eq!(claim["transcripts"].as_array().unwrap().len(),0);
    let drafts=claim["episodicDrafts"].as_array().unwrap();
    assert_eq!(drafts.len(),2);
    let d=drafts.iter().find(|d|d["draftId"]==id).unwrap();
    assert_eq!(d["expectedVersion"],2);
    assert_eq!(d["sourceTranscripts"][0]["txId"],txid);
    assert_eq!(d["ownerAgentId"],"fish");
    let task=claim["taskId"].as_str().unwrap();let lease=claim["token"].as_str().unwrap();
    let apply=|result:Value|c.post(format!("{base}/maint/apply")).header("x-mem3-agent","dot").header("x-console-maintenance-token",AUTH).json(&json!({"taskId":task,"token":lease,"result":result}));
    for bad in [
        json!({"entries":[],"draftDecisions":[{"draftId":id,"expectedVersion":1,"action":"promote","sourceTxRefs":[txid]}]}),
        json!({"entries":[],"draftDecisions":[{"draftId":id,"expectedVersion":2,"action":"promote","visibility":"shared_read","sourceTxRefs":[txid]}]}),
        json!({"entries":[],"draftDecisions":[{"draftId":other_id,"expectedVersion":1,"action":"promote","sourceTxRefs":[txid]}]}),
        json!({"entries":[{"sourceTxIds":[txid],"body":"leak draft witness"}],"draftDecisions":[]}),
    ] {assert!(!apply(bad).send().await.unwrap().status().is_success());}
    assert_eq!(get_json(&base,"/episodic","fish").await.1["total"],0);
    let result=apply(json!({"entries":[],"draftDecisions":[
        {"draftId":id,"expectedVersion":2,"action":"promote","sourceTxRefs":[txid]},
        {"draftId":other_id,"expectedVersion":1,"action":"archive","reason":"no evidence"}
    ]})).send().await.unwrap();
    let status=result.status();let value=result.json::<Value>().await.unwrap();
    assert!(status.is_success(),"{value}");
    assert_eq!(value["promotedDraftIds"],json!([id]));
    assert_eq!(value["archivedDraftIds"],json!([other_id]));
    assert_eq!(value["checkpointedMessages"],0);
    assert_eq!(get_json(&base,"/episodic","fish").await.1["items"][0]["visibility"],"private_only");
    assert_eq!(get_json(&base,"/episodic?includeOthers=true&owner=fish","codex").await.1["total"],0);
    let db=state.main_db.lock().unwrap();
    assert_eq!(db.query_row("SELECT status FROM episodic_items WHERE id=?",params![other_id],|r|r.get::<_,String>(0)).unwrap(),"archived");
    if std::env::var("UC_DRAFT_TEST_REAL_EMBED").ok().as_deref()==Some("1") {
        let expected=std::env::var("UC_DRAFT_TEST_EXPECT_DIM").ok().and_then(|s|s.parse::<i64>().ok()).unwrap_or(512);
        assert_eq!(db.query_row("SELECT dim FROM episodic_vectors WHERE episodic_id=?",params![id],|r|r.get::<_,i64>(0)).unwrap(),expected);
    }
    assert_eq!(db.query_row("SELECT COUNT(*) FROM episodic_vectors WHERE episodic_id=?",params![other_id],|r|r.get::<_,i64>(0)).unwrap(),0);

    let tdb=state.transcript_db.lock().unwrap();
    assert_eq!(tdb.query_row("SELECT extracted_task_id FROM transcript_messages WHERE id=?",params![txid],|r|r.get::<_,String>(0)).unwrap(),"old-task");
}

#[tokio::test]
async fn historical_episodic_claim_requires_strict_auth_and_preserves_normal_cursor() {
    let tmp=TempDir::new().unwrap();
    const AUTH:&str="test-only-historical-episodic-0123456789";
    let policy=tmp.path().join("maintenance-auth.json");
    let base=spawn(&tmp).await;
    let c=client();
    let request=json!({"kind":"extract","historicalEpisodicTxIds":[1]});
    // Dev compatibility does not grant historical review.
    assert_eq!(post_json(&base,"/maint/claim","dot",request.clone()).await.0,403);
    std::fs::write(&policy,json!({"agentId":"dot","token":AUTH}).to_string()).unwrap();
    assert_eq!(post_json(&base,"/transcript/ingest","codex",json!({
        "host":"codex","sessionId":"historical","workspace":"D:/synthetic-history",
        "messages":[{"msgSeq":1,"msgUid":"u","role":"user","body":"Synthetic milestone"}]
    })).await.0,200);
    let r=c.post(format!("{base}/maint/claim")).header("x-mem3-agent","dot").header("x-console-maintenance-token",AUTH)
        .json(&json!({"kind":"extract","force":true})).send().await.unwrap();
    assert_eq!(r.status().as_u16(),200);
    let old:Value=r.json().await.unwrap();
    let tx=old["transcripts"][0]["txId"].as_i64().unwrap();
    let r=c.post(format!("{base}/maint/apply")).header("x-mem3-agent","dot").header("x-console-maintenance-token",AUTH)
        .json(&json!({"taskId":old["taskId"],"token":old["token"],"result":{"entries":[],"skippedCount":1}})).send().await.unwrap();
    assert_eq!(r.status().as_u16(),200);
    let request=json!({"kind":"extract","historicalEpisodicTxIds":[tx]});
    assert_eq!(post_json(&base,"/maint/claim","codex",request.clone()).await.0,403);
    let r=c.post(format!("{base}/maint/claim")).header("x-mem3-agent","dot").header("x-console-maintenance-token",AUTH)
        .json(&request).send().await.unwrap();
    assert_eq!(r.status().as_u16(),200);
    let h:Value=r.json().await.unwrap();
    assert_eq!(h["historicalEpisodicReview"],true);
    assert_eq!(h["transcripts"].as_array().unwrap().len(),1);
    let result=json!({"taskId":h["taskId"],"token":h["token"],"result":{"entries":[],"events":[],"draftDecisions":[],"episodics":[{
        "ownerAgentId":"codex","workspace":"D:/synthetic-history","visibility":"private_only",
        "body":"Synthetic milestone","title":"Synthetic private episode","sourceTxRefs":[tx],"cues":["milestone"]
    }]}});
    // Removing the policy cannot reopen an in-flight private historical task.
    std::fs::remove_file(&policy).unwrap();
    assert_eq!(post_json(&base,"/maint/apply","dot",result.clone()).await.0,403);
    assert_eq!(post_json(&base,&format!("/tasks/{}/apply",h["taskId"].as_str().unwrap()),"dot",result.clone()).await.0,410);
    let (_,dash)=get_json(&base,"/tasks","codex").await;
    let item=dash["tasks"].as_array().unwrap().iter().find(|t|t["id"]==h["taskId"]).unwrap();
    assert!(item.get("result").is_none()&&item.get("candidates").is_none());
    std::fs::write(&policy,json!({"agentId":"dot","token":AUTH}).to_string()).unwrap();
    let r=c.post(format!("{base}/maint/apply")).header("x-mem3-agent","dot").header("x-console-maintenance-token",AUTH)
        .json(&result).send().await.unwrap();
    assert_eq!(r.status().as_u16(),200);
    let applied:Value=r.json().await.unwrap();
    assert_eq!(applied["checkpointedMessages"],0);
    let r=c.post(format!("{base}/maint/claim")).header("x-mem3-agent","dot").header("x-console-maintenance-token",AUTH)
        .json(&request).send().await.unwrap();
    let again:Value=r.json().await.unwrap();
    assert_eq!(again["claimed"],false);
    assert_eq!(again["historicalEpisodicReview"],true);
    let ep = applied["episodicIds"][0].as_i64().unwrap();
    let req = json!({"kind":"extract","historicalLinkEpisodicId":ep});
    assert_eq!(post_json(&base,"/maint/claim","codex",req.clone()).await.0,403);
    let claim:Value=c.post(format!("{base}/maint/claim")).header("x-mem3-agent","dot")
        .header("x-console-maintenance-token",AUTH).json(&req).send().await.unwrap().json().await.unwrap();
    assert_eq!(claim["linkTarget"]["id"],ep,"{claim}");
    let submission=json!({"taskId":claim["taskId"],"token":claim["token"],"result":{
        "entries":[],"episodics":[],"linkEventId":"evt-private",
        "events":[{"scope":"personal","ownerAgentId":"codex","workspace":"D:/synthetic-history",
            "id":"evt-private","title":"Private milestone","cues":["milestone"]}]
    }});
    assert_eq!(post_json(&base,"/maint/apply","codex",submission.clone()).await.0,403);
    let applied:Value=c.post(format!("{base}/maint/apply")).header("x-mem3-agent","dot")
        .header("x-console-maintenance-token",AUTH).json(&submission).send().await.unwrap().json().await.unwrap();
    assert_eq!(applied["linkedEpisodicId"],ep,"{applied}");
    assert_eq!(applied["checkpointedMessages"],0);
    for path in ["/events","/episodic?owner=codex&includeOthers=true"] {
        let (status, result) = get_json(&base,path,"fish").await;
        assert_eq!(status,200,"{path} {result}");
        assert!(!result.to_string().contains("evt-private"));
        assert!(!result.to_string().contains("Synthetic private episode"));
    }
}
