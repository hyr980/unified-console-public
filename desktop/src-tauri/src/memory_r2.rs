use super::{probe_supervisor, BackendState};
use serde_json::{json, Value};
use std::{io::Read, path::Path, time::Duration};

fn desktop_token(root:&str)->Result<String,String>{
    let path=Path::new(root).join("control/memory-v2-desktop.token");
    if !path.is_absolute(){return Err("本机记忆授权路径无效".into())}
    let mut text=String::new();
    std::fs::File::open(path).map_err(|_|"未配置本机用户记忆授权")?.take(1025).read_to_string(&mut text).map_err(|_|"本机用户授权不可读取")?;
    let token=text.trim();
    if token.len()<32||token.len()>512||!token.bytes().all(|c|c.is_ascii_alphanumeric()||b"_.-~".contains(&c)){return Err("本机用户授权无效".into())}
    Ok(token.into())
}
fn trusted_window(label:&str,url:&reqwest::Url)->bool{
    if label!="main" || !url.username().is_empty() || url.password().is_some(){return false}
    match (url.scheme(),url.host_str(),url.port()){
        ("tauri",Some("localhost"),None)|("http"|"https",Some("tauri.localhost"),None)=>true,
        ("http",Some("127.0.0.1"),Some(1420)) if cfg!(debug_assertions)=>true,
        _=>false
    }
}
fn field<'a>(v:&'a Value,k:&str)->Result<&'a str,String>{v[k].as_str().filter(|s|!s.trim().is_empty()).ok_or_else(||format!("缺少 {k}"))}
fn filters(a:&Value)->Value{
    // Strictly data filters. Empty means all; ignore legacy profile/path/selector.
    let mut v=json!({});
    for k in ["member","workspace"]{
        if let Some(s)=a[k].as_str().filter(|s|!s.is_empty()){
            if k!="member"||s!="本机用户"{v[k]=json!(s);}
        }
    }
    v
}
fn route(op:&str,a:&Value)->Result<(String,Option<Value>),String>{
    let offset=a["offset"].as_u64().unwrap_or(0);
    let id=||field(a,"id").and_then(|s|if s.len()<=128&&s.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'-'){Ok(s)}else{Err("无效记忆 ID".into())});
    let mut url=reqwest::Url::parse("http://localhost/").unwrap();
    let mut post=None;
    let path=match op{
        "profiles"=>return Ok(("profile".into(),None)),
        "overview"|"graph"=>return Ok(("graph".into(),None)),
        "runtime"=>return Ok(("runtime".into(),None)),
        "spaces"=>{post=Some(json!({}));"maintenance/workspace_list".into()},
        "handover"=>{post=Some(filters(a));"maintenance/handover_list".into()},
        "maintenance"=>{let mut p=filters(a);if let Some(k)=a["kind"].as_str(){p["taskKind"]=json!(k);}post=Some(p);"maintenance/maintenance_inspect".into()},
        "maintenanceCandidates"|"maintenanceEnqueue"|"maintenanceResume"=>{
            let mut p=json!({});
            let fields:&[&str]=match op{
              "maintenanceCandidates"=>&["kind","member","workspace"],
              "maintenanceEnqueue"=>&["kind","member","workspace","requestId","candidates"],
              _=>&["batchId","member","workspace","taskKind","reason","evidenceRefs"],
            };
            for k in fields{let value=a.get(*k).ok_or_else(||format!("缺少 {k}"))?;p[*k]=value.clone();}
            post=Some(p);
            match op{"maintenanceCandidates"=>"maintenance/maintenance_task_candidates".into(),"maintenanceEnqueue"=>"maintenance/maintenance_task_create".into(),_=>"maintenance/maintenance_conflict_resume".into()}
        },
        "evidence"|"topicEvents"|"get"=>{
            url.query_pairs_mut().append_pair("id",id()?);
            let endpoint=match op{"evidence"=>"episodic/evidence","topicEvents"=>"topic/events",_=>"get"};
            return Ok((format!("{endpoint}?{}",url.query().unwrap()),None))
        },
        "list"|"transcript"=>{
            let mut q=url.query_pairs_mut();
            if op=="list"{
                q.append_pair("layer",field(a,"layer")?).append_pair("includeCold","true");
                if let Some(v)=a["includeArchived"].as_bool(){q.append_pair("includeArchived",if v{"true"}else{"false"});}
            }
            if let Ok(v)=field(a,"query"){q.append_pair("query",v);}
            let f=filters(a);
            for k in ["member","workspace"]{if let Some(v)=f[k].as_str(){q.append_pair(k,v);}}
            if op=="list"{"list".into()}else{"transcript/search".into()}
        },
        "history"|"lineage"=>{
            if op=="lineage"{url.query_pairs_mut().append_pair("includeArchived","true");}
            format!("items/{}/{op}",id()?)
        },
        "edit"|"restore"=>{
            let mut data=json!({"expectedVersion":a["version"].as_i64().ok_or("缺少版本")?,"expectedRevision":a["revision"].as_i64().ok_or("缺少修订号")?});
            let path=if op=="edit"{data["id"]=json!(id()?);data["body"]=json!(field(a,"body")?);"edit".into()}
            else{data["historyId"]=json!(field(a,"historyId")?);format!("items/{}/history/restore",id()?)};
            post=Some(data);path
        },
        _=>return Err("不支持的记忆操作".into()),
    };
    if post.is_some(){return Ok((path,post))}
    url.query_pairs_mut().append_pair("limit",if op=="list"&&a["bulk"]==true{"100"}else{"30"}).append_pair("offset",&offset.to_string());
    Ok((format!("{path}?{}",url.query().unwrap()),None))
}
fn recall_settings_path(root:&str)->Result<std::path::PathBuf,String>{
    let p=Path::new(root);if !p.is_absolute(){return Err("invalid local data root".into())}
    Ok(p.join("memory").join("recall-host-settings.json"))
}
fn supported_recall_member(id:&str)->bool{matches!(id,"codex"|"fish"|"antigravity")}
fn read_recall_settings(path:&Path)->Result<Value,String>{
    let raw=match std::fs::read(path){Ok(v)=>v,Err(e) if e.kind()==std::io::ErrorKind::NotFound=>return Ok(json!({"version":1,"members":{}})),Err(_)=>return Err("cannot read recall settings".into())};
    if raw.len()>65536{return Err("invalid recall settings".into())}
    let doc:Value=serde_json::from_slice(&raw).map_err(|_|"invalid recall settings")?;
    if doc["version"]!=1||!doc["members"].as_object().is_some_and(|m|m.iter().all(|(k,v)|supported_recall_member(k)&&v.is_boolean())){
        return Err("invalid recall settings; preserved unchanged".into())
    }
    Ok(doc)
}
fn recall_settings(root:&str,change:Option<(&str,bool)>)->Result<Value,String>{
    use std::io::Write;
    let path=recall_settings_path(root)?;
    if let Some((member,enabled))=change{
        if !supported_recall_member(member){return Err("unsupported recall member".into())}
        let parent=path.parent().ok_or("invalid local data root")?;
        std::fs::create_dir_all(parent).map_err(|_|"cannot create recall settings folder")?;
        // Same lock path as the former backend. Native files are atomically replaced;
        // no fallback to the obsolete memory HTTP service.
        let lock=std::fs::OpenOptions::new().create(true).read(true).write(true).open(path.with_extension("json.lock")).map_err(|_|"cannot lock recall settings")?;
        lock.try_lock().map_err(|_|"recall settings are busy; retry")?;
        let mut doc=read_recall_settings(&path)?;
        doc["members"][member]=json!(enabled);
        let mut random=[0u8;16];getrandom::fill(&mut random).map_err(|_|"cannot create temporary settings file")?;
        let suffix=random.iter().map(|b|format!("{b:02x}")).collect::<String>();
        let temp=parent.join(format!("recall-host-settings.{suffix}.tmp"));
        let bytes=serde_json::to_vec_pretty(&doc).map_err(|_|"cannot encode recall settings")?;
        let write=(||->std::io::Result<()>{
            let mut file=std::fs::OpenOptions::new().write(true).create_new(true).open(&temp)?;
            file.write_all(&bytes)?;file.sync_all()?;drop(file);
            std::fs::rename(&temp,&path)
        })();
        if write.is_err(){let _=std::fs::remove_file(&temp);return Err("cannot atomically persist recall settings".into())}
        let saved=read_recall_settings(&path)?;
        if saved["members"][member]!=enabled{return Err("recall settings readback disagrees".into())}
        return Ok(json!({"ok":true,"members":saved["members"]}))
    }
    let doc=read_recall_settings(&path)?;
    Ok(json!({"ok":true,"members":doc["members"]}))
}
#[tauri::command]
pub async fn memory_r2(window:tauri::WebviewWindow,state:tauri::State<'_,BackendState>,op:String,args:Value)->Result<Value,String>{
    let current=window.url().map_err(|_|"无法确认本机界面来源")?;
    if !trusted_window(window.label(),&current){return Err("非法窗口或页面来源".into())}
    let cfg=state.config.lock().map_err(|_|"配置不可用")?.clone();
    if matches!(op.as_str(),"recallSettings"|"recallSettingSave"){
        if !probe_supervisor(&state.client,&cfg,&state.probe_cache).await?{return Err("local UC backend not verified".into())}
        // Same dedicated local owner file gate; token never crosses into WebView.
        let _=desktop_token(&cfg.data_root)?;
        return if op=="recallSettings"{recall_settings(&cfg.data_root,None)}else{
            let member=field(&args,"memberId")?;
            let enabled=args["enabled"].as_bool().ok_or("enabled must be a boolean")?;
            recall_settings(&cfg.data_root,Some((member,enabled)))
        };
    }
    let (path,post)=route(&op,&args)?;
    if !probe_supervisor(&state.client,&cfg,&state.probe_cache).await?{return Err("当前 UC 后台未就绪".into())}
    let token=desktop_token(&cfg.data_root)?;
    let base=format!("http://127.0.0.1:{}",cfg.memory_port);
    let client=reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(if matches!(op.as_str(),"overview"|"graph"|"runtime"){90}else{30}))
        .build().map_err(|_|"无法连接记忆库")?;
    let url=format!("{base}/v2/desktop/{path}");
    let req=if let Some(v)=post{client.post(url).json(&v)}else{client.get(url)};
    let resp=req.bearer_auth(token).send().await.map_err(|_|"记忆库连接中断，请刷新核对结果")?;
    let status=resp.status();
    let data=resp.json::<Value>().await.map_err(|_|format!("记忆库响应无效 ({status})"))?;
    if !status.is_success()||data["ok"]!=true{return Err(data["error"].as_str().unwrap_or("记忆库操作失败").into())}
    if op=="profiles"{return Ok(data["profiles"].clone())}
    Ok(data.get("result").cloned().unwrap_or(data))
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn filters_do_not_select_credentials(){
        let (p,_)=route("list",&json!({"profile":"codex","selector":"WS-bad","path":"D:/fake","workspace":"","layer":"permanent"})).unwrap();
        assert_eq!(p,"list?layer=permanent&includeCold=true&limit=30&offset=0");
        let (_,body)=route("handover",&json!({"profile":"codex","workspace":"","member":"alice"})).unwrap();
        assert_eq!(body,Some(json!({"member":"alice"})));
        assert!(route("forget",&json!({})).is_err());
        assert!(route("get",&json!({"id":"../remove"})).is_err());
    }
    #[test]fn window_requires_local_main_origin(){
        for (label,url,ok) in [
            ("main","http://tauri.localhost/",true),("main","tauri://localhost/",true),
            ("other","http://tauri.localhost/",false),("main","http://tauri.localhost.evil/",false),
            ("main","https://evil.example/",false),("main","http://127.0.0.1:19411/",false)
        ]{assert_eq!(trusted_window(label,&reqwest::Url::parse(url).unwrap()),ok);}
    }
    #[test]fn recall_settings_persist_only_known_member_and_preserve_fields(){
        let d=tempfile::TempDir::new().unwrap();let root=d.path().to_str().unwrap();
        assert_eq!(recall_settings(root,None).unwrap()["members"],json!({}));
        assert!(recall_settings(root,Some(("dot",true))).is_err());
        let p=recall_settings_path(root).unwrap();std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p,r#"{"version":1,"members":{"fish":false},"extension":"preserve"}"#).unwrap();
        assert_eq!(recall_settings(root,Some(("codex",true))).unwrap()["members"],json!({"fish":false,"codex":true}));
        assert_eq!(read_recall_settings(&p).unwrap()["extension"],"preserve");
        std::fs::write(&p,"{").unwrap();assert!(recall_settings(root,Some(("fish",true))).is_err());
        assert_eq!(std::fs::read_to_string(p).unwrap(),"{");
    }
    #[test]fn dedicated_private_file_only(){
        let d=tempfile::TempDir::new().unwrap();std::fs::create_dir(d.path().join("control")).unwrap();
        std::fs::write(d.path().join("control/memory-v2-local-host-credentials.json"),"fake-agent").unwrap();
        let path=d.path().to_str().unwrap();assert!(desktop_token(path).is_err());
        std::fs::write(d.path().join("control/memory-v2-desktop.token"),"synthetic-desktop-credential-00000000000").unwrap();
        assert_eq!(desktop_token(path).unwrap(),"synthetic-desktop-credential-00000000000");
    }
}

