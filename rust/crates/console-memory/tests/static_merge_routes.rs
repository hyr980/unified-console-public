use console_memory::{db::MemoryPaths,http_api::{build_router,MemoryState}};
use serde_json::{json,Value};
use tempfile::TempDir;
use tokio::net::TcpListener;

#[tokio::test]
async fn static_merge_route_requires_dedicated_dot_auth_and_atomic_versions() {
    let tmp=TempDir::new().unwrap();
    const TOKEN:&str="test-only-static-merge-authorization-0123456789";
    let auth_path=tmp.path().join("maintenance-auth.json");
    let mut st=MemoryState::open(MemoryPaths::new(tmp.path().join("memory"),tmp.path().to_path_buf())).unwrap();
    st.internal_token_env="test-only-internal".to_owned();
    {
        let db=st.main_db.lock().unwrap();
        db.execute_batch("
            INSERT INTO categories(seq,name) VALUES(1,'Example');
            INSERT INTO items(id,rel,title,category,body,indexed_at,scope,workspace_key,tier,track,inject_kind)
            VALUES(101,'a','old A','Example','first body',1,'workspace','d:/example','hot','agent','none'),
                  (102,'b','old B','Example','second body',1,'workspace','d:/example','hot','agent','none');
        ").unwrap();
    }
    let listener=TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url=format!("http://127.0.0.1:{}/maint/static-merge",listener.local_addr().unwrap().port());
    let app=build_router(st.clone());
    tokio::spawn(async move {axum::serve(listener,app).await.unwrap();});
    let c=reqwest::Client::new();
    let mut request=json!({"target":{"id":101,"version":1},"sources":[{"id":102,"version":1}],
        "title":"Combined","body":"first body and second body","summary":"both", "reason":"duplicate", "dryRun":true});
    let call=|agent:&str,token:&str,body:&Value| {
        c.post(&url).header("x-mem3-agent",agent).header("x-console-maintenance-token",token)
            .header("x-console-internal","test-only-internal").json(body).send()
    };
    assert_eq!(call("dot",TOKEN,&request).await.unwrap().status(),403); // config absent
    std::fs::write(&auth_path,json!({"agentId":"fish","token":TOKEN}).to_string()).unwrap();
    // H4: Designated maintainer ("fish") is authorized for dryRun, while non-designated ("dot") is rejected.
    assert_eq!(call("fish",TOKEN,&request).await.unwrap().status(),200);
    assert_eq!(call("dot",TOKEN,&request).await.unwrap().status(),403);
    std::fs::write(&auth_path,json!({"agentId":"dot","token":TOKEN}).to_string()).unwrap();
    assert_eq!(call("fish",TOKEN,&request).await.unwrap().status(),403);
    assert_eq!(call("dot","wrong",&request).await.unwrap().status(),403); // internal token not sufficient
    assert_eq!(c.post(url.replace("/maint/static-merge","/consolidate"))
        .header("x-console-internal","test-only-internal")
        .header("x-mem3-agent","dot").header("x-console-maintenance-token",TOKEN)
        .json(&json!({"ids":[101,102],"dryRun":false})).send().await.unwrap().status(),410);
    let preview:Value=call("dot",TOKEN,&request).await.unwrap().json().await.unwrap();
    assert_eq!(preview["dryRun"],true);
    {
        let db=st.main_db.lock().unwrap();
        assert_eq!(db.query_row("SELECT count(*) FROM items WHERE status='active'",[],|r|r.get::<_,i64>(0)).unwrap(),2);
        assert_eq!(db.query_row("SELECT count(*) FROM audit",[],|r|r.get::<_,i64>(0)).unwrap(),0);
    }
    request["dryRun"]=json!(false);
    request["sources"][0]["version"]=json!(99);
    assert_eq!(call("dot",TOKEN,&request).await.unwrap().status(),409);
    request["sources"][0]["version"]=json!(1);
    let resp:Value=call("dot",TOKEN,&request).await.unwrap().json().await.unwrap();
    assert_eq!(resp["target"]["id"],101);
    assert_eq!(resp["target"]["version"],2);
    assert_eq!(resp["reducedActive"],1);
    let db=st.main_db.lock().unwrap();
    assert_eq!(db.query_row("SELECT body FROM items WHERE id=101",[],|r|r.get::<_,String>(0)).unwrap(),"first body and second body");
    assert_eq!(db.query_row("SELECT status FROM items WHERE id=102",[],|r|r.get::<_,String>(0)).unwrap(),"superseded");
    assert_eq!(db.query_row("SELECT body FROM items WHERE id=102",[],|r|r.get::<_,String>(0)).unwrap(),"second body");
    assert_eq!(db.query_row("SELECT count(*) FROM audit WHERE actor='dot'",[],|r|r.get::<_,i64>(0)).unwrap(),2);
}
