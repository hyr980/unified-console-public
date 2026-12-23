use console_memory::db::MemoryPaths;
use console_memory::http_api::{build_router, MemoryState};
use console_shared::env::mint_internal_token;
use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;

async fn spawn_memory(tmp: &TempDir) -> (String, MemoryPaths, String) {
    let token = mint_internal_token(tmp.path());
    let paths = MemoryPaths::new(tmp.path().join("memory"), tmp.path().to_path_buf());
    let mut state = MemoryState::open(paths.clone()).unwrap();
    state.internal_token_env = token.clone();
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://127.0.0.1:{port}"), paths, token)
}

#[tokio::test]
async fn memory_handover_auth_buckets_dream_and_emotion_compat() {
    let tmp = TempDir::new().unwrap();
    let (base, paths, token) = spawn_memory(&tmp).await;
    let client = reqwest::Client::new();

    // 1. Handover physical separation, 1M ID floor, workspace aliases/headers & author isolation
    let h_fish: Value = client
        .post(format!("{base}/remember"))
        .header("x-mem3-agent", "fish")
        .header("x-console-workspace", "/work/unified-console")
        .json(&json!({
            "text": "本轮已完成 Rust 后端基线核对，下一步写单测并验收",
            "domain": "handover"
        }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(h_fish["ok"], true);
    assert_eq!(h_fish["category"], "交接\\unified-console");
    assert_eq!(h_fish["table"], "items@handover.db(handover)");
    assert_eq!(h_fish["author"], "fish");
    let h_fish_id = h_fish["id"].as_i64().unwrap();
    assert!(h_fish_id > 1_000_000);

    // 2026-12-20：中文工作区路径经 x-console-workspace 头（MCP 侧 URL 编码后）写入，后端须解码还原。
    let h_cn: Value = client
        .post(format!("{base}/remember"))
        .header("x-mem3-agent", "fish")
        .header("x-console-workspace", urlencoding::encode(r"D:\unity\unity项目\vr-aichat").into_owned())
        .json(&json!({
            "text": "中文工作区路径经编码头写入的交接",
            "domain": "handover"
        }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(h_cn["ok"], true, "{h_cn}");
    assert_eq!(h_cn["category"], "交接\\vr-aichat");
    let h_cn_search: Value = client
        .get(format!("{base}/recall?q=中文工作区&domain=handover&mine=1&workspace={}", urlencoding::encode(r"D:\unity\unity项目\vr-aichat")))
        .header("x-mem3-agent", "fish")
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(h_cn_search["items"].as_array().unwrap().len(), 1, "{h_cn_search}");

    let h_codex: Value = client
        .post(format!("{base}/remember"))
        .header("x-mem3-agent", "codex")
        .json(&json!({
            "text": "本轮已完成 Rust 后端基线核对，codex 自己的交接记录",
            "domain": "handover",
            "ws": "/work/unified-console"
        }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(h_codex["ok"], true);
    assert_eq!(h_codex["category"], "交接\\unified-console");
    assert_ne!(h_codex["id"], h_fish["id"]);

    let ho_search: Value = client
        .get(format!("{base}/recall?q=Rust&domain=handover&mine=1&workspace=/work/unified-console"))
        .header("x-mem3-agent", "fish")
        .send().await.unwrap().json().await.unwrap();
    let ho_items = ho_search["items"].as_array().unwrap();
    assert_eq!(ho_items.len(), 1);
    assert_eq!(ho_items[0]["authorId"], "fish");

    let inj_fish: Value = client
        .get(format!("{base}/inject"))
        .header("x-mem3-agent", "fish")
        .send().await.unwrap().json().await.unwrap();
    assert!(!inj_fish["text"].as_str().unwrap().contains("Rust 后端基线核对"));

    // 2. Defensive authorization checks on /bucket/* and /agent/budget (matching Node.js index.mjs)
    // 2a. Anonymous read/write on agent & user buckets rejected with 400 no-identity
    let anon_read = client.get(format!("{base}/bucket/agent/list")).send().await.unwrap();
    assert_eq!(anon_read.status(), 400);
    let anon_user_write = client
        .post(format!("{base}/bucket/user/save"))
        .json(&json!({ "topic": "t", "content": "c" }))
        .send().await.unwrap();
    assert_eq!(anon_user_write.status(), 400);
    let anon_budget = client.get(format!("{base}/agent/budget")).send().await.unwrap();
    assert_eq!(anon_budget.status(), 400);

    // 2b. Cross-agent ?agentId=codex WITHOUT internal token rejected with 403 internal-token-required (both read & write!)
    let cross_read = client
        .get(format!("{base}/bucket/agent/list?agentId=codex"))
        .header("x-mem3-agent", "fish")
        .send().await.unwrap();
    assert_eq!(cross_read.status(), 403);
    let cross_write = client
        .post(format!("{base}/bucket/agent/save?agentId=codex"))
        .header("x-mem3-agent", "fish")
        .json(&json!({ "topic": "红线", "content": "越权写入" }))
        .send().await.unwrap();
    assert_eq!(cross_write.status(), 403);
    assert!(!paths.agent_db("codex").exists());

    // 2c. Admin ?agentId=codex WITH valid x-console-internal token succeeds
    let admin_budget = client
        .get(format!("{base}/agent/budget?agent=codex"))
        .header("x-console-internal", &token)
        .send().await.unwrap();
    assert_eq!(admin_budget.status(), 200);
    let admin_budget_json: Value = admin_budget.json().await.unwrap();
    assert_eq!(admin_budget_json["source"], "default");
    assert_eq!(admin_budget_json["defaultChars"], 8000);

    // 2d. Self write to own bucket succeeds & returns `bucket` + `stats`, bumps fish version only
    let v_codex_before: Value = client
        .get(format!("{base}/inject"))
        .header("x-mem3-agent", "codex")
        .send().await.unwrap().json().await.unwrap();
    let v_fish_before = inj_fish["version"].as_str().unwrap().to_string();

    let own_save: Value = client
        .post(format!("{base}/bucket/agent/save"))
        .header("x-mem3-agent", "fish")
        .json(&json!({ "topic": "人设", "content": "fish 专属永久规则" }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(own_save["ok"], true);
    assert_eq!(own_save["bucket"], "agent");
    assert_eq!(own_save["stats"]["active"], 1);

    let v_fish_after: Value = client
        .get(format!("{base}/inject?since={v_fish_before}"))
        .header("x-mem3-agent", "fish")
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(v_fish_after["needInject"], true);
    assert!(v_fish_after["text"].as_str().unwrap().contains("fish 专属永久规则"));

    let v_codex_after: Value = client
        .get(format!("{base}/inject?since={}", v_codex_before["version"].as_str().unwrap()))
        .header("x-mem3-agent", "codex")
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(v_codex_after["needInject"], false);

    // 3. Optimistic lock on /edit + Dream verdicts (revive / rewrite / merge+mergeWith / keep / archive)
    let m1: Value = client
        .post(format!("{base}/remember"))
        .header("x-mem3-agent", "fish")
        .json(&json!({ "text": "这是一条稳定的方法论知识条目用于测试乐观锁", "domain": "memory" }))
        .send().await.unwrap().json().await.unwrap();
    let m1_id = m1["id"].as_i64().unwrap();
    let m2: Value = client
        .post(format!("{base}/remember"))
        .header("x-mem3-agent", "fish")
        .json(&json!({ "text": "这是第二条知识条目用于测试做梦 rewrite 落待办", "domain": "memory" }))
        .send().await.unwrap().json().await.unwrap();
    let m2_id = m2["id"].as_i64().unwrap();

    let e_ok = client
        .post(format!("{base}/edit"))
        .json(&json!({ "id": m1_id, "append": " v2", "expectedVersion": 1 }))
        .send().await.unwrap();
    assert_eq!(e_ok.status(), 200);
    let e_conflict = client
        .post(format!("{base}/edit"))
        .json(&json!({ "id": m1_id, "append": " stale", "expectedVersion": 1 }))
        .send().await.unwrap();
    assert_eq!(e_conflict.status(), 409);

    let t1: Value = client
        .post(format!("{base}/tasks/create"))
        .json(&json!({ "kind": "dream", "candidates": [m1_id, m2_id] }))
        .send().await.unwrap().json().await.unwrap();
    let tid = t1["id"].as_str().unwrap();
    let claim: Value = client
        .post(format!("{base}/tasks/{tid}/claim"))
        .header("x-mem3-agent", "fish")
        .send().await.unwrap().json().await.unwrap();
    let ctok = claim["token"].as_str().unwrap();

    // Legacy invalid verdict ("deferred" is a status, not a verdict!) rejected with 400
    let bad_sub = client
        .post(format!("{base}/tasks/{tid}/submit"))
        .json(&json!({ "token": ctok, "result": { "items": [{ "id": m1_id, "verdict": "deferred" }] } }))
        .send().await.unwrap();
    assert_eq!(bad_sub.status(), 400);

    // merge without mergeWith rejected with 400
    let bad_merge = client
        .post(format!("{base}/tasks/{tid}/submit"))
        .json(&json!({ "token": ctok, "result": { "items": [{ "id": m1_id, "verdict": "merge" }] } }))
        .send().await.unwrap();
    assert_eq!(bad_merge.status(), 400);

    // Valid submit with `revive` + `rewrite` -> apply transitions to `done`, sets revive_window & dream_pending
    let ok_sub = client
        .post(format!("{base}/tasks/{tid}/submit"))
        .json(&json!({
            "token": ctok,
            "result": {
                "items": [
                    { "id": m1_id, "verdict": "revive", "reason": "重要" },
                    { "id": m2_id, "verdict": "rewrite", "reason": "需要重写精简" }
                ]
            }
        }))
        .send().await.unwrap();
    assert_eq!(ok_sub.status(), 200);

    let applied: Value = client
        .post(format!("{base}/tasks/{tid}/apply"))
        .header("x-mem3-agent", "fish")
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(applied["state"], "done");
    assert_eq!(applied["revived"], 1);
    assert_eq!(applied["deferred"], 1);

    let dp: Value = client.get(format!("{base}/dream/pending")).send().await.unwrap().json().await.unwrap();
    assert_eq!(dp["count"], 1);
    assert_eq!(dp["items"][0]["itemId"], m2_id);
    assert_eq!(dp["items"][0]["verdict"], "rewrite");

    let rec: Value = client
        .get(format!("{base}/recall?q=乐观锁&domain=memory"))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(rec["items"][0]["revived"], true);
    assert!(rec["block"].as_str().unwrap().contains("[回升↑]"));
}

#[tokio::test]
async fn memory_opens_legacy_nodejs_sqlite_databases_without_data_loss() {
    let tmp = TempDir::new().unwrap();
    let mem_dir = tmp.path().join("memory");
    std::fs::create_dir_all(mem_dir.join("emotion")).unwrap();

    // 1. Seed a legacy Node.js `mem.db` using exact Node.js table DDLs & rows
    {
        let conn = Connection::open(mem_dir.join("mem.db")).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE items (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              rel TEXT NOT NULL UNIQUE,
              title TEXT NOT NULL,
              category TEXT NOT NULL,
              summary TEXT,
              body TEXT,
              status TEXT NOT NULL DEFAULT 'active',
              version INTEGER NOT NULL DEFAULT 1,
              indexed_at INTEGER NOT NULL
            );
            INSERT INTO items (id, rel, title, category, summary, body, indexed_at)
            VALUES (42, 'mem://legacy-42', '旧库知识条目', '方法论', '旧摘要', '旧正文内容包含关键词兼容性', 1700000000000);

            CREATE TABLE revive_window (
              item_id INTEGER PRIMARY KEY,
              until INTEGER NOT NULL,
              task_id TEXT,
              verdict TEXT,
              reason TEXT,
              reviewer TEXT,
              created_at INTEGER NOT NULL,
              refreshed_at INTEGER
            );
            INSERT INTO revive_window (item_id, until, task_id, verdict, reason, reviewer, created_at)
            VALUES (42, 4102444800000, 'dream-old-1', 'revive', '旧复活', 'fish', 1700000000000);

            CREATE TABLE dream_pending (
              item_id INTEGER PRIMARY KEY,
              verdict TEXT NOT NULL,
              task_id TEXT,
              version_at INTEGER NOT NULL,
              reason TEXT,
              reviewer TEXT,
              created_at INTEGER NOT NULL,
              refreshed_at INTEGER
            );
            INSERT INTO dream_pending (item_id, verdict, task_id, version_at, reason, reviewer, created_at)
            VALUES (42, 'rewrite', 'dream-old-1', 1, '旧待办', 'fish', 1700000000000);

            CREATE TABLE maint_tasks (
              id TEXT PRIMARY KEY,
              kind TEXT NOT NULL,
              state TEXT NOT NULL,
              candidates TEXT,
              total INTEGER NOT NULL DEFAULT 0,
              dedupe_key TEXT,
              lease_owner TEXT,
              lease_token TEXT,
              lease_until INTEGER,
              attempts INTEGER NOT NULL DEFAULT 0,
              result TEXT,
              error TEXT,
              created_at INTEGER NOT NULL,
              updated_at INTEGER NOT NULL,
              finished_at INTEGER
            );
            INSERT INTO maint_tasks (id, kind, state, candidates, total, attempts, created_at, updated_at, finished_at)
            VALUES ('dream-old-1', 'dream', 'done', '[42]', 1, 1, 1700000000000, 1700000001000, 1700000001000);

            CREATE TABLE maint_notify (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              task_id TEXT NOT NULL,
              kind TEXT NOT NULL,
              created_at INTEGER NOT NULL,
              delivered_at INTEGER,
              attempts INTEGER NOT NULL DEFAULT 0,
              last_error TEXT
            );
            INSERT INTO maint_notify (task_id, kind, created_at, delivered_at)
            VALUES ('dream-old-1', 'dream', 1700000000000, 1700000001000);
            "#,
        )
        .unwrap();
    }

    // 2. Seed a legacy Node.js `emotion/fish.db` with exact 4-table schema
    {
        let econn = Connection::open(mem_dir.join("emotion").join("fish.db")).unwrap();
        econn
            .execute_batch(
                r#"
                CREATE TABLE emo2_rounds (
                  id INTEGER PRIMARY KEY AUTOINCREMENT,
                  round_id TEXT, session_id TEXT, wall_at INTEGER NOT NULL,
                  steps INTEGER DEFAULT 0, tool_calls INTEGER DEFAULT 0, tool_fails INTEGER DEFAULT 0,
                  dominance REAL
                );
                INSERT INTO emo2_rounds (round_id, session_id, wall_at, steps, tool_calls, dominance)
                VALUES ('r1', 's1', 1700000000000, 4, 3, 0.35);

                CREATE TABLE emo2_mood (
                  id INTEGER PRIMARY KEY AUTOINCREMENT,
                  wall_at INTEGER NOT NULL, valence REAL NOT NULL, arousal REAL NOT NULL, label TEXT
                );
                INSERT INTO emo2_mood (wall_at, valence, arousal, label)
                VALUES (1700000000000, 0.55, 0.42, '畅快');

                CREATE TABLE emo2_relation (
                  id INTEGER PRIMARY KEY AUTOINCREMENT,
                  wall_at INTEGER NOT NULL, affinity REAL, trust REAL, felt_valued REAL, guilt REAL
                );
                INSERT INTO emo2_relation (wall_at, affinity, trust, felt_valued, guilt)
                VALUES (1700000000000, 0.6, 0.8, 0.5, 0.0);

                CREATE TABLE emo2_episodes (
                  id TEXT PRIMARY KEY, owner TEXT NOT NULL, en TEXT NOT NULL, category TEXT NOT NULL,
                  valence REAL NOT NULL, arousal REAL NOT NULL, importance REAL NOT NULL,
                  amp0 REAL NOT NULL, tau_h REAL NOT NULL, t0 INTEGER NOT NULL, created_at INTEGER NOT NULL
                );
                INSERT INTO emo2_episodes (id, owner, en, category, valence, arousal, importance, amp0, tau_h, t0, created_at)
                VALUES ('ep-old-1', 'self', 'pride', 'PA', 0.6, 0.3, 0.5, 0.4, 10.0, 1700000000000, 1700000000000);
                "#,
            )
            .unwrap();
    }

    // 3. Seed a legacy `user.db` WITHOUT owner_agent/shared columns
    {
        let uconn = Connection::open(mem_dir.join("user.db")).unwrap();
        uconn
            .execute_batch(
                r#"
                CREATE TABLE memos (
                  id INTEGER PRIMARY KEY AUTOINCREMENT,
                  topic TEXT NOT NULL,
                  content TEXT NOT NULL,
                  created_at INTEGER NOT NULL,
                  status TEXT NOT NULL DEFAULT 'active'
                );
                INSERT INTO memos (topic, content, created_at) VALUES ('老偏好', '存量无归属记录', 1700000000000);
                "#,
            )
            .unwrap();
    }

    // Open with Rust MemoryState and verify every legacy table works with zero errors & zero data loss!
    let paths = MemoryPaths::new(mem_dir, tmp.path().to_path_buf());
    let state = MemoryState::open(paths).unwrap();
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let client = reqwest::Client::new();

    let rec: Value = client
        .get(format!("{base}/recall?q=兼容性&domain=memory"))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(rec["items"][0]["id"], 42);
    assert_eq!(rec["items"][0]["revived"], true, "must read legacy revive_window");

    let dp: Value = client.get(format!("{base}/dream/pending")).send().await.unwrap().json().await.unwrap();
    assert_eq!(dp["count"], 1);
    assert_eq!(dp["items"][0]["verdict"], "rewrite");

    let tlist: Value = client.get(format!("{base}/tasks")).send().await.unwrap().json().await.unwrap();
    assert_eq!(tlist["count"], 1);
    assert_eq!(tlist["tasks"][0]["id"], "dream-old-1");
    assert_eq!(tlist["tasks"][0]["state"], "done");

    let emo: Value = client
        .get(format!("{base}/emotion2/state"))
        .header("x-mem3-agent", "fish")
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(emo["hasData"], true, "must read legacy emo2_mood/emo2_rounds/emo2_episodes");
    assert_eq!(emo["rounds"], 1);
    assert_eq!(emo["episodes"], 1);
    assert_eq!(emo["state"]["mood"], "畅快");

    // Legacy user.db migrates cleanly without dropping old row.
    //
    // ⚠️⚠️ 2026-12-06 改（复审发现，阻断 A2）。原来这里断言的是
    //      `items.len() == 0, "unowned legacy row must not leak"`
    //    —— 也就是**把 bug 的现状写成了期望值**：老条目 owner 为空、可见性规则判"谁都不给"
    //    ⇒ 连写它的人都读不到。旧 Node 的 `migrate()` 有一条回填
    //      （`buckets.mjs:123-128` `UPDATE memos SET owner_agent='fish' WHERE owner_agent=''`），
    //    Rust 漏了 ⇒ 存量条目对所有人静默消失。
    //
    //    正确判据是**相反**的：老的无主条目在迁移后应当归属 `fish` 并被 `fish` 读到；
    //    而**别人**仍然读不到（这才是"私有隔离"的意思）。
    let ulist: Value = client
        .get(format!("{base}/bucket/user/list"))
        .header("x-mem3-agent", "fish")
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(ulist["ok"], true);
    assert_eq!(ulist["stats"]["total"], 1, "legacy row must be preserved");
    assert_eq!(
        ulist["items"].as_array().unwrap().len(),
        1,
        "老的无主条目应在迁移后归回 fish（旧 Node 的回填行为），而不是藏起来"
    );

    // 对照：别的 agent 仍然读不到这条（私有隔离不能被回填破坏）
    let other: Value = client
        .get(format!("{base}/bucket/user/list"))
        .header("x-mem3-agent", "codex")
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(
        other["items"].as_array().unwrap().len(),
        0,
        "回填只归给使用者本人，不能把私有条目泄露给别人"
    );
}

#[tokio::test]
async fn digest_http_writes_result_and_closes_once() {
    let tmp = TempDir::new().unwrap();
    let (base, paths, _) = spawn_memory(&tmp).await;
    let db = Connection::open(paths.main_db()).unwrap();
    db.execute_batch("INSERT INTO categories(seq,name,created_at) VALUES(9999,'Demo digest',0);
        INSERT INTO items(rel,title,category,indexed_at,origin) VALUES('test://digest-http','raw','Demo digest',0,'pool');").unwrap();
    let src = db.last_insert_rowid();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let create: Value = client.post(format!("{base}/tasks/create"))
        .json(&json!({"kind":"digest","candidates":[src]})).send().await.unwrap().json().await.unwrap();
    let id = create["id"].as_str().unwrap();
    let root = format!("{base}/tasks/{id}");
    let claim: Value = client.post(format!("{root}/claim")).header("x-mem3-agent","demo")
        .send().await.unwrap().json().await.unwrap();
    let token = claim["token"].as_str().unwrap();
    let plan = json!({"groups":[{"keep":"event","items":[{"id":src,"version":1}],"title":"Digest through HTTP","body":"A verified summary","category":"Demo digest"}]});
    let submitted: Value = client.post(format!("{root}/submit")).json(&json!({"token":token,"result":plan}))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(submitted["state"],"pending_apply");
    let early = client.post(format!("{root}/complete")).send().await.unwrap();
    assert_eq!(early.status(),409);
    let applied: Value = client.post(format!("{root}/apply")).send().await.unwrap().json().await.unwrap();
    assert_eq!(applied["state"],"done");
    let dst = applied["writtenIds"][0].as_i64().unwrap();
    let body: String = db.query_row("SELECT body FROM items WHERE id=?",[dst],|r|r.get(0)).unwrap();
    assert_eq!(body,"A verified summary");
    let late: Value = client.post(format!("{root}/complete")).send().await.unwrap().json().await.unwrap();
    assert_eq!(late["alreadyApplied"],true);
}

// A new session can use both services without loading the full handbook.
#[tokio::test]
async fn fixed_opening_guides_all_hosts_through_memory_and_office() {
    let tmp = TempDir::new().unwrap();
    let (base, _, _) = spawn_memory(&tmp).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut common = None;
    for agent in ["fish", "antigravity", "codex"] {
        let result: Value = client
            .get(format!("{base}/inject"))
            .header("x-mem3-agent", agent)
            .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
        let prompt = &result["builtinPrompts"][0];
        assert_eq!(prompt["source"], "prompts/opening.md");
        assert_eq!(prompt["locked"], true);
        let content = prompt["content"].as_str().unwrap();
        assert!(result["text"].as_str().unwrap().contains(content));
        // ⚠️ 提示词在 b49ff8a / f733ef5 被有意精简：工具名换成了中文口径，
        //    这里不再逐个要求旧工具名出现，改查这版真正要交代的规矩。
        for phrase in [
            "console_status、console_whoami",
            "pool_search",
            "先登记再绑定",
            "expectedVersion",
            "原话采集与后台提炼独立运行",
            "不默认群发",
            "docs/Agent开工手册.md",
        ] {
            assert!(content.contains(phrase), "{agent}: missing {phrase}");
        }
        if let Some(expected) = &common {
            assert_eq!(content, expected);
        } else {
            common = Some(content.to_string());
        }
        let unchanged: Value = client.get(format!("{base}/inject"))
            .header("x-mem3-agent", agent)
            .query(&[("since", result["version"].as_str().unwrap())])
            .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
        assert_eq!(unchanged["needInject"], false);
    }
}
