use console_memory::{
    db::MemoryPaths,
    http_api::{build_router, MemoryState},
};
use rusqlite::params;
use serde_json::{json, Value};
use tempfile::TempDir;

const AUTH: &str = "synthetic-test-maintenance-token-123456789";

async fn fixture() -> (TempDir, MemoryState, String) {
    let tmp = TempDir::new().unwrap();
    let paths = MemoryPaths::new(tmp.path().join("memory"), tmp.path().to_path_buf());
    let mut state = MemoryState::open(paths).unwrap();
    state.internal_token_env = "synthetic-test-admin-token".into();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let app = build_router(state.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (tmp, state, base)
}

fn config(tmp: &TempDir, agent: &str) {
    std::fs::write(
        tmp.path().join("maintenance-auth.json"),
        json!({"agentId":agent,"token":AUTH}).to_string(),
    )
    .unwrap();
}

async fn post(base: &str, path: &str, agent: &str, secret: &str, body: Value) -> (u16, Value) {
    let response = reqwest::Client::new()
        .post(format!("{base}{path}"))
        .header("x-mem3-agent", agent)
        .header("x-console-maintenance-token", secret)
        .header("x-console-internal", "synthetic-test-admin-token")
        .json(&body)
        .send()
        .await
        .unwrap();
    let code = response.status().as_u16();
    let result = response.json::<Value>().await.unwrap();
    (code, result)
}

#[tokio::test]
async fn static_categories_require_dedicated_dot_auth_and_register_idempotently() {
    let (tmp, state, base) = fixture().await;
    let reg = "/maint/category-register";
    let change = "/maint/static-reclassify";
    let register = json!({"name":"项目\\规范","description":"工程规范类目","dryRun":false});
    let reclassify = json!({"items":[{"id":1,"expectedVersion":1,"category":"项目\\规范"}]});
    for (path, body) in [(reg, register.clone()), (change, reclassify.clone())] {
        assert_eq!(post(&base, path, "dot", AUTH, body).await.0, 403); // absent policy
    }
    config(&tmp, "keeper");
    // H4: Any designated maintainer in maintenance-auth.json is authorized (not hardcoded to "dot"),
    // while non-designated callers (including "dot") are rejected.
    let keeper_preview = post(
        &base,
        reg,
        "keeper",
        AUTH,
        json!({"name":"项目\\规范","description":"工程规范类目","dryRun":true}),
    )
    .await;
    assert_eq!(keeper_preview.0, 200);
    assert_eq!(keeper_preview.1["wouldCreate"], true);
    assert_eq!(
        post(&base, reg, "dot", AUTH, register.clone()).await.0,
        403
    );
    config(&tmp, "dot");
    for (agent, token) in [("fish", AUTH), ("dot", ""), ("dot", "bad")] {
        assert_eq!(
            post(&base, reg, agent, token, register.clone()).await.0,
            403
        );
        assert_eq!(
            post(&base, change, agent, token, reclassify.clone())
                .await
                .0,
            403
        );
    }
    for name in ["交接\\test", "竞争档", "bad/slug", "项目\\.."] {
        let bad = json!({"name":name,"description":"验证","dryRun":false});
        assert_eq!(post(&base, reg, "dot", AUTH, bad).await.0, 400);
    }
    let preview = post(
        &base,
        reg,
        "dot",
        AUTH,
        json!({"name":"项目\\规范","description":"工程规范类目"}),
    )
    .await;
    assert_eq!(preview.0, 200);
    assert_eq!(preview.1["created"], false);
    assert_eq!(preview.1["wouldCreate"], true);
    {
        let db = state.main_db.lock().unwrap();
        // A pre-existing legacy category with no registry entry must be
        // compatible: register adds the row, does not rewrite items.
        db.execute("INSERT INTO items(rel,title,category,body,indexed_at,tier) VALUES ('legacy','legacy','项目\\规范','old body',123,'hot')",[]).unwrap();
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM categories", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
    let first = post(&base, reg, "dot", AUTH, register.clone()).await;
    assert_eq!(first.0, 200);
    assert_eq!(first.1["created"], true);
    let mut duplicate = register.clone();
    duplicate["description"] = json!("新说明不得覆盖");
    let second = post(&base, reg, "dot", AUTH, duplicate).await;
    assert_eq!(second.0, 200);
    assert_eq!(second.1["created"], false);
    assert_eq!(second.1["seq"], first.1["seq"]);
    let db = state.main_db.lock().unwrap();
    assert_eq!(
        db.query_row(
            "SELECT description FROM categories WHERE name='项目\\规范'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "工程规范类目"
    );
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM events WHERE type='category'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    assert_eq!(
        db.query_row("SELECT version FROM items WHERE rel='legacy'", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn reclassify_is_atomic_cas_and_vector_preserving() {
    let (tmp, state, base) = fixture().await;
    config(&tmp, "dot");
    let path = "/maint/static-reclassify";
    {
        let db = state.main_db.lock().unwrap();
        db.execute("INSERT INTO categories(seq,name,description,created_at) VALUES (1,'项目\\规范','分类',1)",[]).unwrap();
        for (id, scope, agent, tier, pinned, inject, status, origin, track, category, domain) in [
            (
                1,
                "workspace",
                "",
                "hot",
                0,
                "none",
                "active",
                "digest",
                "agent",
                "旧类",
                "memory",
            ),
            (
                2,
                "user-global",
                "",
                "cold",
                0,
                "none",
                "active",
                "digest",
                "agent",
                "旧类",
                "memory",
            ),
            (
                3,
                "agent-private",
                "fish",
                "hot",
                0,
                "none",
                "active",
                "digest",
                "agent",
                "旧类",
                "memory",
            ),
            (
                4,
                "workspace",
                "fish",
                "hot",
                0,
                "none",
                "active",
                "digest",
                "agent",
                "旧类",
                "memory",
            ),
            (
                5,
                "workspace",
                "",
                "dynamic",
                0,
                "none",
                "active",
                "pool",
                "agent",
                "竞争档",
                "memory",
            ),
            (
                6,
                "user-global",
                "",
                "hot",
                1,
                "none",
                "active",
                "digest",
                "agent",
                "旧类",
                "memory",
            ),
            (
                7,
                "user-global",
                "",
                "hot",
                0,
                "always",
                "active",
                "digest",
                "agent",
                "旧类",
                "memory",
            ),
            (
                8,
                "user-global",
                "",
                "hot",
                0,
                "none",
                "superseded",
                "digest",
                "agent",
                "旧类",
                "memory",
            ),
            (
                9,
                "user-global",
                "",
                "hot",
                0,
                "none",
                "active",
                "digest",
                "agent",
                "交接\\legacy",
                "memory",
            ),
            (
                10,
                "user-global",
                "",
                "hot",
                0,
                "none",
                "active",
                "digest",
                "persona",
                "旧类",
                "memory",
            ),
            (
                11,
                "workspace",
                "",
                "hot",
                0,
                "none",
                "active",
                "digest",
                "agent",
                "旧类",
                "handover",
            ),
            (
                12,
                "user-global",
                "",
                "hot",
                0,
                "none",
                "active",
                "digest",
                "agent",
                "旧类",
                "memory",
            ),
            (
                13,
                "user-global",
                "",
                "hot",
                0,
                "none",
                "active",
                "digest",
                "user",
                "旧类",
                "memory",
            ),
            (
                14,
                "user-global",
                "",
                "hot",
                0,
                "none",
                "active",
                "digest",
                "agent",
                "旧类",
                "memory",
            ),
            (
                15,
                "user-global",
                "",
                "hot",
                0,
                "none",
                "active",
                "digest",
                "agent",
                "永久层\\旧类",
                "memory",
            ),
        ] {
            db.execute(
                "INSERT INTO items(id,rel,title,category,summary,body,indexed_at,version,scope,agent_key,workspace_key,tier,pinned,inject_kind,status,origin,track,domain,source_space,author_id) VALUES (?1,?2,'synthetic',?3,'summary','body',321,2,?4,?5,'d:/test',?6,?7,?8,?9,?10,?11,?12,?13,'fish')",
                params![id,format!("item-{id}"),category,scope,agent,tier,pinned,inject,status,origin,track,domain,if id==14 {"origin-space"} else {""}],
            ).unwrap();
        }
        db.execute("INSERT INTO vectors(item_id,dim,vec,text_hash) VALUES (1,2,x'0000000000000000','fingerprint')",[]).unwrap();
        db.execute("INSERT INTO dream_pending(item_id,verdict,version_at,created_at,refreshed_at) VALUES (1,'rewrite',1,1,1),(12,'merge',2,1,1)",[]).unwrap();
    }
    let item =
        |id: i64, version: i64| json!({"id":id,"expectedVersion":version,"category":"项目\\规范"});
    for id in (3..=11).chain(13..=15) {
        let body = json!({"items":[item(1,2),item(id,2)],"dryRun":false});
        assert_eq!(post(&base, path, "dot", AUTH, body).await.0, 403);
    }
    let pending = json!({"items":[item(1,2),item(12,2)],"dryRun":false});
    let r = post(&base, path, "dot", AUTH, pending).await;
    assert_eq!(r.0, 409);
    assert_eq!(r.1["code"], "active-dream-pending");
    let stale = json!({"items":[item(1,2),item(2,1)],"dryRun":false});
    assert_eq!(post(&base, path, "dot", AUTH, stale).await.0, 409);
    assert_eq!(
        post(
            &base,
            path,
            "dot",
            AUTH,
            json!({"items":[item(1,2),item(1,2)],"dryRun":false})
        )
        .await
        .0,
        400
    );
    assert_eq!(post(&base,path,"dot",AUTH,json!({"items":[{"id":1,"expectedVersion":2,"category":"未注册","body":"tamper"}],"dryRun":false})).await.0,400);
    assert_eq!(
        post(
            &base,
            path,
            "dot",
            AUTH,
            json!({"items":[{"id":1,"expectedVersion":2,"category":"未注册"}],"dryRun":false})
        )
        .await
        .0,
        400
    );
    let preview = post(
        &base,
        path,
        "dot",
        AUTH,
        json!({"items":[item(1,2),item(2,2)]}),
    )
    .await;
    assert_eq!(preview.0, 200);
    assert_eq!(preview.1["wouldChange"], 2);
    assert_eq!(preview.1["changed"], 0);
    {
        let db = state.main_db.lock().unwrap();
        assert_eq!(
            db.query_row(
                "SELECT COUNT(*) FROM items WHERE category='项目\\规范'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM audit", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        // An audit failure must roll back the entire batch, including category
        // and pending mutations from the first item.
        db.execute_batch("CREATE TRIGGER fail_audit BEFORE INSERT ON audit WHEN NEW.item_id=2 BEGIN SELECT RAISE(ABORT,'synthetic failure'); END;").unwrap();
    }
    let apply = json!({"items":[item(1,2),item(2,2)],"dryRun":false});
    assert_eq!(post(&base, path, "dot", AUTH, apply.clone()).await.0, 500);
    {
        let db = state.main_db.lock().unwrap();
        assert_eq!(
            db.query_row(
                "SELECT COUNT(*) FROM items WHERE category='项目\\规范'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM dream_pending", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            2
        );
        db.execute_batch("DROP TRIGGER fail_audit;").unwrap();
    }
    let done = post(&base, path, "dot", AUTH, apply).await;
    assert_eq!(done.0, 200);
    assert_eq!(done.1["changed"], 2);
    assert_eq!(done.1["pendingCleared"], 1);
    let no_op = post(
        &base,
        path,
        "dot",
        AUTH,
        json!({"items":[item(1,3)],"dryRun":false}),
    )
    .await;
    assert_eq!(no_op.1["changed"], 0);
    let list = reqwest::Client::new()
        .get(format!("{base}/list"))
        .query(&[("domain", "memory"), ("category", "项目\\规范")])
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(list["items"].as_array().unwrap().len(), 2);
    let db = state.main_db.lock().unwrap();
    assert_eq!(db.query_row("SELECT category,body,summary,version,indexed_at,scope,workspace_key,track,origin,domain,source_space,author_id FROM items WHERE id=1",[],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,i64>(3)?,r.get::<_,i64>(4)?,r.get::<_,String>(5)?,r.get::<_,String>(6)?,r.get::<_,String>(7)?,r.get::<_,String>(8)?,r.get::<_,String>(9)?,r.get::<_,String>(10)?,r.get::<_,String>(11)?))).unwrap(),
        ("项目\\规范".into(),"body".into(),"summary".into(),3,321,"workspace".into(),"d:/test".into(),"agent".into(),"digest".into(),"memory".into(),"".into(),"fish".into()));
    assert_eq!(
        db.query_row(
            "SELECT dim,hex(vec),text_hash FROM vectors WHERE item_id=1",
            [],
            |r| Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?
            ))
        )
        .unwrap(),
        (2, "0000000000000000".into(), "fingerprint".into())
    );
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM audit WHERE action='reclassify'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        2
    );
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM dream_pending WHERE item_id=12",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
}
