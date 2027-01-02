// Actual remote gateway HTTP discovery/call; native backend is a separate
// operator-supplied R2 executable running only on isolated synthetic data.
use console_mcp::hub_modules::{HubModulesConfig,MOD_MEMORY};
use console_mcp::remote_gateway::{RemoteGatewayConfig,RemoteGatewayState,build_router,sha256_hex};
use console_mcp::server::McpServer;
use console_shared::env::{LocalLayout,Ports};
use serde_json::{json,Value};
use tempfile::TempDir;
use std::{fs,process::{Child,Command,Stdio},time::Duration};

struct ChildGuard(Child);
impl Drop for ChildGuard{fn drop(&mut self){let _=self.0.kill();let _=self.0.wait();}}
async fn rpc(client:&reqwest::Client,base:&str,token:&str,method:&str,params:Value)->Value{
    let r=client.post(format!("{base}/mcp")).bearer_auth(token).json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})).send().await.unwrap();
    assert_eq!(r.status(),200);r.json().await.unwrap()
}
fn payload(v:&Value)->Value{
    serde_json::from_str(v["result"]["content"][0]["text"].as_str().expect("native tool result")).unwrap()
}
async fn call(client:&reqwest::Client,base:&str,token:&str,name:&str,args:Value)->Value{
    rpc(client,base,token,"tools/call",json!({"name":name,"arguments":args})).await
}
#[tokio::test]
async fn gemini_remote_catalog_routes_real_ordinary_memory_and_keeps_scope(){
    let tmp=TempDir::new_in(env!("CARGO_MANIFEST_DIR")).unwrap();let root=tmp.path();
    let data=root.join("gateway-data");let models=root.join("models");fs::create_dir_all(&data).unwrap();fs::create_dir_all(&models).unwrap();
    let mut modules=HubModulesConfig::default();
    // Stale explicitly enabled legacy names must not survive discovery. New
    // ordinary routes remain available with the existing memory module grant.
    let m=modules.builtins.get_mut(MOD_MEMORY).unwrap();m.enabled=true;m.lazy=false;
    m.enabled_tools.extend(["transcript_search","transcript_context","episodic_draft","memory_budget","feel"].into_iter().map(str::to_owned));
    let mut cfg=RemoteGatewayConfig{enabled:true,bind_host:"127.0.0.1".into(),port:0,standard_agent_id:Some("gemini".into()),modules:Some(modules),..Default::default()};
    cfg.sync_legacy_flags_from_modules();cfg.save(&data).unwrap();
    let server=McpServer::new("gemini".into(),"synthetic gateway".into(),"synthetic".into(),LocalLayout{repo_root:root.into(),data_root:data.clone(),models_root:models},Ports::from_env());
    let state=RemoteGatewayState::new(server,cfg);
    let gateway_token="synthetic-gateway-ordinary-1234567890";state.register_ephemeral_bearer_token(gateway_token);
    let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();let base=format!("http://{}",listener.local_addr().unwrap());
    let gw=tokio::spawn(async move{let _=axum::serve(listener,build_router(state)).await;});
    let client=reqwest::Client::builder().no_proxy().build().unwrap();
    let list=rpc(&client,&base,gateway_token,"tools/list",json!({})).await;
    let all=list["result"]["tools"].as_array().unwrap();
    let find=|name:&str|all.iter().find(|d|d["name"]==name);
    for n in ["memory_call","memory_list","transcript_search","episodic_draft"]{assert!(find(n).is_some(),"{n} missing");}
    for n in ["maint_status","maint_claim","maint_apply","transcript_context","memory_budget","feel"]{assert!(find(n).is_none(),"{n} leaked");}
    let allowed=find("memory_call").unwrap()["inputSchema"]["properties"]["tool"]["enum"].as_array().unwrap();
    assert!(allowed.contains(&json!("transcript_search"))&&allowed.contains(&json!("episodic_draft")));
    let schema=payload(&call(&client,&base,gateway_token,"memory_call",json!({"tool":"schema"})).await);
    assert!(schema["extendedTools"].as_array().unwrap().iter().any(|d|d["name"]=="episodic_draft"));
    assert!(!schema.to_string().contains("handover_auto_begin"));
    for n in ["maint_claim","transcript_context","feel","handover_auto_dispatch"]{
        assert_eq!(call(&client,&base,gateway_token,"memory_call",json!({"tool":"schema","args":{"name":n}})).await["error"]["code"],-32602);
        assert_eq!(call(&client,&base,gateway_token,"memory_call",json!({"tool":n,"args":{}})).await["error"]["code"],-32602);
    }
    let draft=payload(&call(&client,&base,gateway_token,"memory_call",json!({"tool":"schema","args":{"name":"episodic_draft"}})).await);
    assert_eq!(draft["tool"]["inputSchema"]["required"],json!(["workspace","sessionId","body"]));
    let pool=payload(&call(&client,&base,gateway_token,"memory_call",json!({"tool":"schema","args":{"name":"pool_search"}})).await);
    assert!(pool["tool"]["inputSchema"]["properties"].get("kind").is_none());
    // Backend test is opt-in to avoid using any ambient daily service or
    // installed executable. The real HTTP process and token registry below
    // are fresh synthetic data, with no Gemini workspace grant.
    if let Ok(exe)=std::env::var("UC_R2_GATEWAY_TEST_NATIVE_HTTP_EXE"){
        let native_data=root.join("native-data");let anchor=root.join("native-anchor");let ready=root.join("native-ready.txt");
        let registry=root.join("principals.json");let principal_token="synthetic-gemini-native-token-1234567890";let setup_token="synthetic-native-setup-token-1234567890";let supervisor="synthetic-native-supervisor-token-1234567890";
        fs::write(&registry,serde_json::to_vec(&json!({"schemaVersion":1,"principals":[
            {"id":"gemini-ordinary","tokenSha256":sha256_hex(principal_token.as_bytes()),"member":"gemini","workspace":"gemini-opaque-synthetic","kind":"ordinary","allowWrite":false},
            {"id":"setup-ordinary","tokenSha256":sha256_hex(setup_token.as_bytes()),"member":"setup","workspace":"setup-opaque","kind":"ordinary","allowWrite":true}
        ]})).unwrap()).unwrap();
        let mut cmd=Command::new(exe);
        // No native or host credential/config is inherited.
        for (k,_) in std::env::vars_os(){if k.to_string_lossy().starts_with("UC_MEMORY_V2_")||k.to_string_lossy().starts_with("CONSOLE_"){cmd.env_remove(k);}}
        cmd.args(["--bind","127.0.0.1:0","--data-dir"]).arg(&native_data).arg("--anchor-dir").arg(&anchor).arg("--ready-file").arg(&ready)
          .env("UC_MEMORY_V2_PRINCIPALS_FILE",&registry).env("UC_MEMORY_V2_SUPERVISOR_TOKEN",supervisor).stdout(Stdio::null()).stderr(Stdio::null());
        let _backend=ChildGuard(cmd.spawn().unwrap());
        let native_base=tokio::time::timeout(Duration::from_secs(12),async{loop{if let Ok(s)=fs::read_to_string(&ready){if s.trim().starts_with("http://127.0.0.1:"){break s.trim().to_owned()}}tokio::time::sleep(Duration::from_millis(30)).await;}}).await.unwrap();
        let synthetic_ws=root.join("private-setup-workspace");fs::create_dir(&synthetic_ws).unwrap();
        let rr=client.post(format!("{native_base}/v2/maintenance/workspace_create")).bearer_auth(setup_token).json(&json!({"absPath":synthetic_ws,"name":"isolated other owner"})).send().await.unwrap();
        let sc=rr.status();let proof=rr.text().await.unwrap();assert_eq!(sc,200,"synthetic setup failed: {proof}");
        let token_file=root.join("gemini-token.txt");fs::write(&token_file,principal_token).unwrap();
        let binding=root.join("gateway-bindings.json");fs::write(&binding,serde_json::to_vec(&json!({"schemaVersion":1,"bindings":[{"member":"gemini","kind":"ordinary","workspace":"gemini-opaque-synthetic","tokenFile":token_file}]})).unwrap()).unwrap();
        std::env::set_var("UC_MEMORY_V2_BASE_URL",&native_base);std::env::set_var("UC_MEMORY_V2_GATEWAY_BINDINGS_FILE",&binding);
        let transcript=payload(&call(&client,&base,gateway_token,"memory_call",json!({"tool":"transcript_search","args":{"query":"synthetic"}})).await);
        assert_eq!(transcript["gatewayScopePolicy"]["workspaceGrant"],"not_established_by_query_result");
        // R2 may represent read-only raw search as a denied request or an empty
        // scoped result; the gateway must preserve either without any private body.
        if transcript["httpStatus"]==200{assert_eq!(transcript["items"],json!([]),"{transcript}");assert_eq!(transcript["total"],0);}else{assert_eq!(transcript["httpStatus"],403,"{transcript}");assert_eq!(transcript["ok"],false);}
        let draft=payload(&call(&client,&base,gateway_token,"memory_call",json!({"tool":"episodic_draft","args":{"workspace":"gemini-opaque-synthetic","sessionId":"synthetic-session","body":"synthetic should not write"}})).await);
        assert_eq!(draft["ok"],false,"{draft}");assert_eq!(draft["httpStatus"],403,"{draft}");
        let wrong=payload(&call(&client,&base,gateway_token,"memory_call",json!({"tool":"transcript_search","args":{"workspace":synthetic_ws,"query":"synthetic"}})).await);
        assert_eq!(wrong["ok"],false,"{wrong}");
        std::env::remove_var("UC_MEMORY_V2_BASE_URL");std::env::remove_var("UC_MEMORY_V2_GATEWAY_BINDINGS_FILE");
    }
    gw.abort();let _=gw.await;
}
