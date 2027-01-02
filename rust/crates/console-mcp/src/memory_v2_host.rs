// SPDX-License-Identifier: GPL-3.0-only
//! Memory 2.0 host adapter used by Codex, Antigravity and the shared MCP entry points.
//!
//! Formal path talks only to explicit isolated v2 routes. It never falls back to
//! legacy /inject, /recall/unified, /transcript/ingest or numeric-ID routes.
//! The caller must set UC_MEMORY_V2_BASE_URL to an http loopback origin whose
//! port is not a reserved daily-use port. Missing configuration fails closed.

use serde_json::{json, Value};
use std::time::Duration;

const RESERVED_PORTS: &[u16] = &[
    1420, 8787, 19391, 19392, 19393, 19394, 19395, 19396, 19398, 19399, 29391,
];

pub fn is_display_id(value: &str) -> bool {
    let value = value.trim();
    let Some((prefix, rest)) = value.split_once('-') else {
        return false;
    };
    if !matches!(
        prefix,
        "TX" | "PM" | "ST" | "LT" | "EP" | "EV" | "TP" | "HO" | "VR" | "CM" | "WS"
    ) {
        return false;
    }
    let Some((stamp, seq)) = rest.split_once('-') else {
        return false;
    };
    stamp.len() == 12
        && stamp.bytes().all(|b| b.is_ascii_digit())
        && seq.len() >= 3
        && seq.bytes().all(|b| b.is_ascii_digit())
}

pub fn reject_legacy_id(value: &Value) -> bool {
    match value {
        Value::Number(_) => true,
        Value::String(s) => {
            let t = s.trim();
            !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit())
        }
        _ => false,
    }
}

pub fn resolve_isolated_base_url(base: &str) -> Result<String, String> {
    let base = base.trim();
    if base.is_empty() {
        return Err("UC_MEMORY_V2_BASE_URL is required; legacy memory routes are not the formal path".into());
    }
    let url = reqwest::Url::parse(base).map_err(|e| format!("invalid memory v2 baseUrl: {e}"))?;
    if !url.username().is_empty() || url.password().is_some() || url.path()!="/" || url.query().is_some() || url.fragment().is_some() {
        return Err("base URL must be a bare loopback origin".into());
    }
    if url.scheme() != "http" {
        return Err("only http loopback is allowed for isolated memory v2".into());
    }
    let host = url.host_str().unwrap_or("");
    if !matches!(host, "127.0.0.1" | "localhost" | "::1") {
        return Err("refusing non-loopback memory v2 host".into());
    }
    let port = url.port().unwrap_or(80);
    if RESERVED_PORTS.contains(&port) {
        return Err(format!("refusing reserved daily-use or development port {port}"));
    }
    Ok(url.origin().ascii_serialization())
}

#[derive(Clone)]
struct RequestIdentity { member:String, maintenance:bool, gateway:bool, root:std::path::PathBuf }
tokio::task_local! { static REQUEST_IDENTITY: RequestIdentity; }
tokio::task_local! { static WORKSPACE_HINT:(String,&'static str); }
pub async fn with_workspace_hint<T>(hint:Option<&str>,future:impl std::future::Future<Output=T>)->T {
    scoped_workspace_hint(hint,"explicit",future).await
}
pub async fn with_host_workspace_hint<T>(hint:Option<&str>,future:impl std::future::Future<Output=T>)->T {
    scoped_workspace_hint(hint,"host-context",future).await
}
async fn scoped_workspace_hint<T>(hint:Option<&str>,source:&'static str,future:impl std::future::Future<Output=T>)->T {
    match hint.filter(|v|!v.trim().is_empty()){
        Some(v)=>WORKSPACE_HINT.scope((v.to_string(),source),future).await,
        None=>future.await
    }
}
fn default_workspace(auth:&RequestAuth)->(String,&'static str){
    if let Ok(v)=WORKSPACE_HINT.try_with(Clone::clone){return v}
    if identity().is_some_and(|i|i.gateway){return (auth.workspace.clone(),"gateway-binding")}
    if identity().is_some_and(|i|i.maintenance){return (auth.workspace.clone(),"maintenance-binding")}
    if let Ok(v)=std::env::var("CONSOLE_WORKSPACE"){if absolute_workspace_path(&v){return (v,"host-current")}}
    (auth.workspace.clone(),"principal-initial")
}
fn absolute_workspace_path(v:&str)->bool{
    let p=v.as_bytes();v.starts_with('/')||v.starts_with("\\")||(p.len()>=3&&p[0].is_ascii_alphabetic()&&p[1]==b':'&&matches!(p[2],b'/'|b'\\'))
}

pub async fn with_request_identity<T>(member:&str, maintenance:bool, gateway:bool, root:&std::path::Path, future:impl std::future::Future<Output=T>)->T{
    REQUEST_IDENTITY.scope(RequestIdentity{member:member.into(),maintenance,gateway,root:root.into()},future).await
}
#[derive(serde::Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct GatewayBindings { schema_version:u32, bindings:Vec<GatewayBinding> }
#[derive(serde::Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct GatewayBinding { member:String,kind:String,workspace:String,token_file:std::path::PathBuf }
#[derive(serde::Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct LocalCredentials { schema_version:u32, hosts:std::collections::HashMap<String,std::collections::HashMap<String,String>> }
struct RequestAuth { member:String,workspace:String,token:String,base:String }
fn read_private(path:&std::path::Path,max:u64)->Result<String,String>{
    use std::io::Read;
    if !path.is_absolute(){return Err("private credential path must be absolute".into())}
    let mut out=String::new();
    std::fs::File::open(path).map_err(|_|"private credential unavailable")?.take(max+1).read_to_string(&mut out).map_err(|_|"private credential unreadable")?;
    if out.len() as u64>max{return Err("private credential exceeds size limit".into())}
    Ok(out)
}
fn token_file(path:&std::path::Path)->Result<String,String>{
    let s=read_private(path,4096)?; let token=s.trim();
    if token.is_empty() || !token.bytes().all(|b|b.is_ascii_alphanumeric()||b"_.-~".contains(&b)){return Err("invalid private credential".into())}
    Ok(token.into())
}
fn identity()->Option<RequestIdentity>{
    REQUEST_IDENTITY.try_with(Clone::clone).ok().or_else(||{
        let member=std::env::var("UC_MEMORY_V2_MEMBER").or_else(|_|std::env::var("CONSOLE_AGENT_ID")).ok()?;
        let member=if member=="dsh"{"fish".into()}else{member};
        let root=std::env::var_os("CONSOLE_DATA_ROOT").map(std::path::PathBuf::from).unwrap_or_default();
        Some(RequestIdentity{member,root,maintenance:false,gateway:false})
    })
}
fn request_auth()->Result<RequestAuth,String>{
    let identity=identity();
    let e=|k:&str|std::env::var(k).ok().filter(|s|!s.trim().is_empty());
    let base=e("UC_MEMORY_V2_BASE_URL");
    if let Some(id)=identity.as_ref().filter(|id|id.gateway){
        let path=std::env::var_os("UC_MEMORY_V2_GATEWAY_BINDINGS_FILE").map(std::path::PathBuf::from).unwrap_or_else(||id.root.join("control/memory-v2-gateway-bindings.json"));
        let cfg:GatewayBindings=serde_json::from_str(&read_private(&path,65536)?).map_err(|_|"invalid gateway credential bindings")?;
        if cfg.schema_version!=1{return Err("unsupported gateway credential bindings".into())}
        let kind=if id.maintenance{"maintenance"}else{"ordinary"};
        let mut matches=cfg.bindings.iter().filter(|v|v.member==id.member&&v.kind==kind);
        let binding=matches.next().ok_or("no gateway credential for authenticated member/profile")?;
        if matches.next().is_some()||binding.workspace.trim().is_empty(){return Err("ambiguous gateway credential".into())}
        return Ok(RequestAuth{member:id.member.clone(),workspace:binding.workspace.clone(),token:token_file(&binding.token_file)?,base:base.unwrap_or_else(||"http://127.0.0.1:19411".into())})
    }
    let maint=identity.as_ref().is_some_and(|i|i.maintenance);
    let (token_key,file_key)=if maint{("UC_MEMORY_V2_MAINT_TOKEN","UC_MEMORY_V2_MAINT_TOKEN_FILE")}else{("UC_MEMORY_V2_TOKEN","UC_MEMORY_V2_TOKEN_FILE")};
    let direct=e(token_key); let file=e(file_key);
    if direct.is_some()&&file.is_some(){return Err("conflicting memory credentials".into())}
    let expected=identity.as_ref().map(|i|i.member.as_str()).unwrap_or("");
    if e("UC_MEMORY_V2_MEMBER").is_some_and(|m|!expected.is_empty()&&m!=expected){return Err("memory credential member mismatch".into())}
    if direct.is_some()||file.is_some(){
        let token=match (direct,file){(Some(v),None)=>v,(None,Some(v))=>token_file(std::path::Path::new(&v))?,_=>unreachable!()};
        return Ok(RequestAuth{member:e("UC_MEMORY_V2_MEMBER").unwrap_or_else(||expected.into()),workspace:e("UC_MEMORY_V2_WORKSPACE").unwrap_or_default(),token,base:base.ok_or("memory base URL missing")?})
    }
    let id=identity.ok_or("memory caller identity missing")?;
    if id.member.is_empty()||id.root.as_os_str().is_empty(){return Err("memory caller identity missing".into())}
    let path=id.root.join("control/memory-v2-local-host-credentials.json");
    let cfg:LocalCredentials=serde_json::from_str(&read_private(&path,65536)?).map_err(|_|"invalid local host credentials")?;
    if cfg.schema_version!=1{return Err("unsupported local credentials".into())}
    let row=cfg.hosts.get(&id.member).or_else(||if id.member=="fish"{cfg.hosts.get("dsh")}else{None}).ok_or("no local member credential")?;
    if row.get("UC_MEMORY_V2_MEMBER")!=Some(&id.member){return Err("local credential member mismatch".into())}
    let workspace=row.get("UC_MEMORY_V2_WORKSPACE").filter(|v|!v.trim().is_empty()).ok_or("local workspace missing")?.clone();
    let token=token_file(std::path::Path::new(row.get(file_key).ok_or("local profile credential missing")?))?;
    Ok(RequestAuth{member:id.member,workspace,token,base:row.get("UC_MEMORY_V2_BASE_URL").cloned().or(base).ok_or("memory base URL missing")?})
}
pub fn configured_workspace()->String{request_auth().map(|v|default_workspace(&v).0).unwrap_or_default()}
pub fn configured_base_url()->Result<String,String>{resolve_isolated_base_url(&request_auth()?.base)}
async fn send_json(
    method: &str,
    path: &str,
    body: Option<&Value>,
    timeout_ms: u64,
) -> Result<(u16, Value), String> {
    let auth=request_auth()?;
    let base=resolve_isolated_base_url(&auth.base)?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_millis(timeout_ms))
        .build()
        .map_err(|e| e.to_string())?;
    let url = format!("{base}{path}");
    let mut req = if method == "GET" {
        client.get(url)
    } else {
        client.post(url)
    };
    req = req.header("content-type", "application/json");
    req=req.header("authorization",format!("Bearer {}",auth.token));
    if !auth.member.is_empty(){req=req.header("X-UC-Member",&auth.member);}
    let fallback=default_workspace(&auth);
    let (selected,source)=body.and_then(|b|b.get("expectedCwd")).and_then(Value::as_str).filter(|s|!s.trim().is_empty()).map(|s|(s,"capture-source")).unwrap_or((&fallback.0,fallback.1));
    if !selected.is_empty(){use base64::Engine;req=req.header("X-UC-Workspace-B64",base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(selected));}
    if let Some(body) = body {
        req = req.json(body);
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    let mut data = resp.json::<Value>().await.unwrap_or(Value::Null);
    if let Some(obj)=data.as_object_mut(){obj.insert("workspaceScopeSource".into(),json!(source));}
    Ok((status, data))
}

fn text_field(data: &Value, key: &str) -> String {
    data.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_string()
}

pub fn resident_text(data: &Value) -> String {
    ["systemOpening", "sharedText", "personalText"]
        .iter()
        .map(|k| text_field(data, k))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub fn kept_recall_items(data: &Value) -> (Vec<Value>, usize) {
    let mut kept = Vec::new();
    let mut dropped = 0usize;
    if let Some(items) = data.get("items").and_then(Value::as_array) {
        for it in items {
            let key = it
                .get("key")
                .and_then(Value::as_str)
                .or_else(|| it.get("id").and_then(Value::as_str))
                .unwrap_or("");
            if !is_display_id(key) {
                dropped += 1;
                continue;
            }
            let version = it
                .get("versionId")
                .and_then(Value::as_str)
                .filter(|v| is_display_id(v) && v.starts_with("VR-"));
            kept.push(json!({
                "key": key,
                "id": key,
                "versionId": version,
                "snapshotIndex": it.get("snapshotIndex").cloned().unwrap_or(Value::Null),
            }));
        }
    }
    (kept, dropped)
}

/// Legacy GET /inject -> GET /v2/recall-api/resident.
pub async fn opening_resident() -> Result<String, String> {
    let (status, data) = send_json("GET", "/v2/recall-api/resident", None, 1500).await?;
    if status != 200 || data.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(format!("resident opening failed with HTTP {status}"));
    }
    Ok(resident_text(&data))
}

pub struct RecallOutcome {
    pub ok: bool,
    pub formatted: String,
    pub items: Vec<Value>,
    pub dropped_legacy_ids: usize,
}

/// Legacy POST /recall/unified -> POST /v2/recall-api/full.
/// Does not forward mode/touch/agentId/workspaceKey/messageId.
pub async fn passive_recall(
    text: &str,
    session_id: &str,
    host: &str,
    turn_id: Option<&str>,
    record: bool,
) -> RecallOutcome {
    let query = text.trim();
    if query.is_empty() {
        return RecallOutcome { ok: false, formatted: String::new(), items: vec![], dropped_legacy_ids: 0 };
    }
    let mut body = json!({ "query": query, "limit": 8, "maxChars": 1000 });
    if !session_id.is_empty() {
        body["sessionId"] = json!(session_id);
    }
    if record {
        let Some(turn) = turn_id.filter(|s| !s.is_empty()) else {
            return RecallOutcome { ok: false, formatted: String::new(), items: vec![], dropped_legacy_ids: 0 };
        };
        if session_id.is_empty() || host.is_empty() {
            return RecallOutcome { ok: false, formatted: String::new(), items: vec![], dropped_legacy_ids: 0 };
        }
        body["record"] = json!(true);
        body["host"] = json!(host);
        body["turnId"] = json!(turn);
    }
    match send_json("POST", "/v2/recall-api/full", Some(&body), 1500).await {
        Ok((status, data)) if status == 200 && data.get("ok").and_then(Value::as_bool) == Some(true) => {
            let formatted = data
                .get("formatted")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            let (items, dropped) = kept_recall_items(&data);
            RecallOutcome { ok: true, formatted, items, dropped_legacy_ids: dropped }
        }
        _ => RecallOutcome { ok: false, formatted: String::new(), items: vec![], dropped_legacy_ids: 0 },
    }
}

/// Record items the host actually injected. This is not the legacy confirm route.
pub async fn record_injected(host: &str, session_id: &str, turn_id: &str, items: &[Value]) -> Result<Value, String> {
    if host.is_empty() || session_id.is_empty() || turn_id.is_empty() {
        return Err("record requires host, sessionId and turnId".into());
    }
    let mut clean = Vec::new();
    for it in items {
        let id = it
            .as_str()
            .or_else(|| it.get("id").and_then(Value::as_str))
            .or_else(|| it.get("key").and_then(Value::as_str))
            .unwrap_or("");
        // TX is raw evidence, not a versioned content object. Passing TX
        // to the v2 record endpoint aborts the entire snapshot.
        if !is_display_id(id) || id.starts_with("TX-") {continue;}
        let Some(v)=it.get("versionId").and_then(Value::as_str)
            .filter(|v|is_display_id(v)&&v.starts_with("VR-")) else{continue;};
        clean.push(json!({"id":id,"versionId":v}));
    }
    if clean.is_empty(){return Ok(json!({"ok":false,"skipped":"no versioned recall items"}));}
    let body = json!({ "host": host, "sessionId": session_id, "turnId": turn_id, "items": clean });
    let (status, data) = send_json("POST", "/v2/recall-api/record", Some(&body), 1500).await?;
    if status == 200 && data.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(data)
    } else {
        Err(format!("recall record failed with HTTP {status}"))
    }
}

pub async fn recall_current(host: &str, session_id: &str, turn_id: &str) -> Result<Value, String> {
    let mut body = json!({ "host": host, "sessionId": session_id });
    if !turn_id.is_empty() {
        body["turnId"] = json!(turn_id);
    }
    let (status, data) = send_json("POST", "/v2/recall-api/current", Some(&body), 1500).await?;
    if status != 200 || data.get("ok").and_then(Value::as_bool) != Some(true) {
        return Ok(json!({
            "ok": false,
            "status": status,
            "code": data.get("code").cloned().unwrap_or(Value::Null),
            "items": [],
        }));
    }
    let (items, dropped) = kept_recall_items(&data);
    Ok(json!({
        "ok": true,
        "recallId": data.get("recallId").cloned().unwrap_or(Value::Null),
        "items": items,
        "droppedLegacyIds": dropped,
    }))
}

pub async fn expand_get(id: &Value, session: Option<&str>) -> Result<Value, String> {
    if reject_legacy_id(id) {
        return Ok(json!({"ok": false, "code": "legacy-id-rejected", "error": "numeric memory id is not accepted"}));
    }
    let Some(id) = id.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(json!({"ok": false, "code": "bad-id", "error": "memory id must be a string display id"}));
    };
    if !is_display_id(id) {
        return Ok(json!({"ok": false, "code": "bad-id", "error": "memory id is not a v2 display id"}));
    }
    let path = format!("/v2/get?id={}", urlencoding::encode(id));
    // v2 get accepts only id, not legacy session/touch metadata.
    let _=session;
    let (status, data) = send_json("GET", &path, None, 5000).await?;
    if let Some(resp_id) = data.get("id") {
        if reject_legacy_id(resp_id) {
            return Ok(json!({"ok": false, "code": "legacy-id-rejected", "error": "service returned a numeric id"}));
        }
    }
    let mut out = data;
    if let Some(obj) = out.as_object_mut() {
        obj.insert("httpStatus".into(), json!(status));
        if session.is_some(){obj.insert("sessionApplied".into(),json!(false));}
    }
    Ok(out)
}

pub async fn expand_get_title(title: &str, session: Option<&str>) -> Result<Value, String> {
    if title.trim().is_empty() || title.chars().count()>80 || title.contains(['\r','\n']) {
        return Ok(json!({"ok":false,"code":"bad-title","error":"title must be the exact displayed title (1-80 characters)"}));
    }
    let path = format!("/v2/get?title={}",urlencoding::encode(title));
    let (status,mut data)=send_json("GET",&path,None,5000).await?;
    if let Some(id)=data.get("id") {if reject_legacy_id(id){return Ok(json!({"ok":false,"code":"legacy-id-rejected","error":"service returned a numeric id"}));}}
    if let Some(obj)=data.as_object_mut(){obj.insert("httpStatus".into(),json!(status));if session.is_some(){obj.insert("sessionApplied".into(),json!(false));}}
    Ok(data)
}

pub async fn search_recall(query: &str, session: Option<&str>, limit:Option<u64>) -> Result<Value, String> {
    let mut body = json!({ "query": query });
    if let Some(n)=limit{body["limit"]=json!(n);}
    // Extended recall does not accept legacy sessionId or update per-turn heat.
    // Keep exact scoped result bodies and string IDs, explicitly disclose this.
    let (status, data) = send_json("POST", "/v2/recall-api/extended", Some(&body), 8000).await?;
    let mut items=Vec::new();let mut dropped=0;
    if let Some(source)=data.get("items").and_then(Value::as_array){
        for item in source{
            let id=item.get("id").or_else(||item.get("key")).and_then(Value::as_str);
            if !id.is_some_and(is_display_id){dropped+=1;continue;}
            if item.get("versionId").is_some_and(|v|!v.is_null()&&!v.as_str().is_some_and(|x|is_display_id(x)&&x.starts_with("VR-"))){dropped+=1;continue;}
            items.push(item.clone());
        }
    }
    Ok(json!({
        "ok": status == 200 && data.get("ok").and_then(Value::as_bool) == Some(true),
        "items": items,
        "droppedLegacyIds": dropped,
        "mode": data.get("mode").cloned().unwrap_or(Value::Null),
        "sessionApplied":false,
        "legacySessionProvided":session.is_some(),
        "workspaceScopeSource":data.get("workspaceScopeSource").cloned().unwrap_or(Value::Null),
        "status": status,
        "code": data.get("code").cloned().unwrap_or(Value::Null),
    }))
}

fn unwrap_result(data: Value) -> Value {
    if let Some(result) = data.get("result").cloned() {
        let mut out = result;
        if let Some(obj) = out.as_object_mut() {
            obj.entry("ok".to_string()).or_insert(json!(true));
            if let Some(source)=data.get("workspaceScopeSource"){obj.insert("workspaceScopeSource".into(),source.clone());}
        }
        out
    } else {
        data
    }
}

pub async fn handover_publish(workspace: &str, body: &str) -> Result<Value, String> {
    if workspace.trim().is_empty() || body.trim().is_empty() {
        return Ok(json!({"ok": false, "code": "bad-args", "error": "handover_publish requires workspace and body"}));
    }
    let payload = json!({ "workspace": workspace, "body": body });
    let (status, data) = with_workspace_hint(Some(workspace),send_json("POST", "/v2/maintenance/handover_publish", Some(&payload), 8000)).await?;
    let mut out = unwrap_result(data);
    if let Some(id) = out.get("id").cloned() {
        if reject_legacy_id(&id) || id.as_str().map(|s| !is_display_id(s)).unwrap_or(true) {
            return Ok(json!({"ok": false, "code": "legacy-id-rejected", "error": "handover id is not a string display id"}));
        }
    }
    if let Some(obj) = out.as_object_mut() {
        obj.insert("httpStatus".into(), json!(status));
        if status != 200 {
            obj.insert("ok".into(), json!(false));
        }
    }
    Ok(out)
}

pub async fn handover_read(workspace: Option<&str>, agent: Option<&str>) -> Result<Value, String> {
    let mut payload = json!({});
    if let Some(ws) = workspace.filter(|s| !s.is_empty()) {
        payload["workspace"] = json!(ws);
    }
    if let Some(agent) = agent.filter(|s| !s.is_empty()) {
        payload["agent"] = json!(agent);
    }
    let (status, data) = with_workspace_hint(workspace,send_json("POST", "/v2/maintenance/handover_read", Some(&payload), 8000)).await?;
    let mut out = unwrap_result(data);
    if let Some(obj) = out.as_object_mut() {
        obj.insert("httpStatus".into(), json!(status));
    }
    Ok(out)
}

pub async fn maintenance_candidates(kind: &str) -> Result<Value, String> {
    if kind != "digest" && kind != "dream" {
        return Ok(json!({
            "ok": false,
            "code": "memory-v2-maintenance-kind-gap",
            "error": "maintenance_task_candidates accepts only digest or dream",
            "gap": true
        }));
    }
    let payload = json!({ "kind": kind });
    let (status, data) = send_json("POST", "/v2/maintenance/maintenance_task_candidates", Some(&payload), 8000).await?;
    let mut out = unwrap_result(data);
    if let Some(items) = out.get("items").and_then(Value::as_array) {
        for it in items {
            if it.get("id").map(reject_legacy_id).unwrap_or(false) {
                return Ok(json!({"ok": false, "code": "legacy-id-rejected"}));
            }
        }
    }
    if let Some(obj) = out.as_object_mut() {
        obj.insert("httpStatus".into(), json!(status));
    }
    Ok(out)
}

pub async fn maintenance_create(kind: &str, candidates: &Value, request_id: Option<&str>) -> Result<Value, String> {
    if kind != "digest" && kind != "dream" {
        return Ok(json!({
            "ok": false,
            "code": "memory-v2-maintenance-kind-gap",
            "gap": true
        }));
    }
    let mut payload = json!({ "kind": kind, "candidates": candidates });
    if let Some(request_id) = request_id.filter(|s| !s.is_empty()) {
        payload["requestId"] = json!(request_id);
    }
    let (status, data) = send_json("POST", "/v2/maintenance/maintenance_task_create", Some(&payload), 8000).await?;
    let mut out = unwrap_result(data);
    if let Some(obj) = out.as_object_mut() {
        obj.insert("httpStatus".into(), json!(status));
        obj.insert("leaseEquivalent".into(), json!(false));
        obj.insert(
            "gap".into(),
            json!("maintenance_task_create queues pinned candidates; it does not return a maint_claim lease token or job prompt"),
        );
    }
    Ok(out)
}

pub const SNAPSHOT_RAW_MAX:usize=16*1024*1024;
const SNAPSHOT_ENVELOPE_MAX:usize=24*1024*1024;
const SNAPSHOT_TEXT_MAX:usize=256*1024;

/// Read a stable, bounded byte snapshot. Never replace invalid UTF8 or allocate
/// based on an untrusted growing file. An append/rewrite during read retries.
pub fn read_native_snapshot(path:&std::path::Path)->Result<Vec<u8>,String>{
    use std::io::Read;
    let file=std::fs::File::open(path).map_err(|_|"snapshot open failed")?;
    let before=file.metadata().map_err(|_|"snapshot stat failed")?;
    if !before.is_file()||before.len()>SNAPSHOT_RAW_MAX as u64{return Err("snapshot raw size exceeds limit".into());}
    let mut bytes=Vec::with_capacity(before.len() as usize);
    (&file).take((SNAPSHOT_RAW_MAX+1) as u64).read_to_end(&mut bytes).map_err(|_|"snapshot read failed")?;
    let after=file.metadata().map_err(|_|"snapshot stat failed")?;
    if bytes.len()>SNAPSHOT_RAW_MAX||bytes.len() as u64!=before.len()||after.len()!=before.len()||after.modified().ok()!=before.modified().ok(){
        return Err("snapshot changed during read or exceeds cap".into());
    }
    Ok(bytes)
}

/// Explicit operator-pinned per-session evidence; never opens default host paths.
/// Exact native UID/line/hash asserted before service repeats native verification.
fn frozen_machine_evidence(input:&SnapshotInput<'_>,raw:&[u8])->Result<Vec<Value>,String>{
    let path=std::env::var("UC_MEMORY_V2_MACHINE_EVIDENCE_FILE").ok();
    let pin=std::env::var("UC_MEMORY_V2_MACHINE_EVIDENCE_SHA256").ok();
    if path.is_none()&&pin.is_none(){return Ok(vec![])}
    let blocked=||"machine evidence verification blocked".to_owned();
    let (Some(path),Some(pin))=(path,pin) else{return Err(blocked())};
    let p=std::path::Path::new(&path);
    if !p.is_absolute(){return Err(blocked())}
    for a in p.ancestors(){
        let m=std::fs::symlink_metadata(a).map_err(|_|blocked())?;
        if m.file_type().is_symlink(){return Err(blocked())}
        #[cfg(windows)] {use std::os::windows::fs::MetadataExt;if m.file_attributes()&0x400!=0{return Err(blocked())}}
    }
    let bytes=read_native_snapshot(p).map_err(|_|blocked())?;
    if crate::remote_gateway::sha256_hex(&bytes)!=pin{return Err(blocked())}
    let doc:Value=serde_json::from_slice(&bytes).map_err(|_|blocked())?;
    if doc["schemaVersion"].as_u64()!=Some(1){return Err(blocked())}
    let sessions=doc["sessions"].as_array().ok_or_else(blocked)?;
    let hits:Vec<_>=sessions.iter().filter(|s|s["host"].as_str()==Some(input.host)&&s["sessionId"].as_str()==Some(input.session_id)&&s["sourceId"].as_str()==Some(input.source_id)).collect();
    if hits.is_empty(){return Ok(vec![])}
    if hits.len()!=1||input.encoding!="jsonl"{return Err(blocked())}
    let records=hits[0]["records"].as_array().ok_or_else(blocked)?;
    if records.len()>4096{return Err(blocked())}
    let mut wanted=std::collections::BTreeMap::new();
    for r in records{
        let line=r["line"].as_u64().filter(|v|*v>0).ok_or_else(blocked)?;
        if wanted.insert(line,r).is_some(){return Err(blocked())}
    }
    let mut out=vec![];let mut offset=0usize;
    for (i,line) in raw.split_inclusive(|b|*b==b'\n').enumerate(){
        let start=offset;offset+=line.len();
        let Some(rec)=wanted.remove(&(i as u64+1)) else{continue};
        let line=line.strip_suffix(b"\n").ok_or_else(blocked)?;
        let v:Value=serde_json::from_slice(line).map_err(|_|blocked())?;
        let uid=match input.host{
            "codex" if v["type"]=="response_item"&&v["payload"]["type"]=="message"&&v["payload"]["role"]=="user"=>{
                format!("ord:{}:id:{}",v["ordinal"].as_i64().unwrap_or(start as i64),v["payload"]["id"].as_str().unwrap_or(""))
            },
            "antigravity" if v["type"]=="SYSTEM_MESSAGE"&&matches!(v["source"].as_str(),Some("SYSTEM"|"SYSTEM_SDK"))=>format!("step:{}",v["step_index"].as_i64().ok_or_else(blocked)?),
            _=>return Err(blocked()),
        };
        let hash=crate::remote_gateway::sha256_hex(line);
        let envelope=rec["envelope"].as_str().filter(|s|!s.trim().is_empty()&&s.len()<=16384).ok_or_else(blocked)?;
        let reference=rec["evidenceRef"].as_str().filter(|s|!s.trim().is_empty()&&s.len()<=256).ok_or_else(blocked)?;
        if rec["uid"].as_str()!=Some(&uid)||rec["recordSha256"].as_str()!=Some(&hash){return Err(blocked())}
        out.push(json!({"line":i+1,"recordSha256":hash,"envelope":envelope,"evidenceRef":reference}));
    }
    if !wanted.is_empty(){return Err(blocked())}
    Ok(out)
}
pub struct SnapshotInput<'a> {
    pub host: &'a str,
    pub session_id: &'a str,
    pub source_id: &'a str,
    pub encoding: &'a str,
    pub snapshot_text: Option<&'a str>,
    pub snapshot_bytes: Option<&'a [u8]>,
    pub expected_cwd: Option<&'a str>,
}

pub async fn capture_snapshot(input: SnapshotInput<'_>) -> Result<Value, String> {
    if !matches!(input.host, "codex" | "antigravity" | "dsh") {
        return Err("host must be codex, antigravity or dsh".into());
    }
    if input.session_id.trim().is_empty() || input.source_id.trim().is_empty() {
        return Err("sessionId and sourceId are required".into());
    }
    if input.source_id.contains('/') || input.source_id.contains('\\') {
        return Err("sourceId is opaque and must not be a path".into());
    }
    request_auth()?;
    let mut body = json!({
        "host": input.host,
        "sessionId": input.session_id,
        "sourceId": input.source_id,
        "encoding": input.encoding,
    });
    use base64::Engine;
    let raw = match (input.encoding,input.snapshot_text,input.snapshot_bytes){
        ("jsonl",Some(text),None)=>text.as_bytes(),
        ("jsonl",None,Some(bytes))=>bytes,
        ("zstd",None,Some(bytes)) if input.host!="antigravity"=>bytes,
        _=>return Err("encoding requires exactly one appropriate snapshot payload".into()),
    };
    if raw.len()>SNAPSHOT_RAW_MAX{return Err("snapshot exceeds raw capture cap".into());}
    let text=if input.encoding=="jsonl"&&raw.len()<=SNAPSHOT_TEXT_MAX{std::str::from_utf8(raw).ok()}else{None};
    if let Some(text)=text{body["snapshotText"]=json!(text)}
    else{body["snapshotBase64"]=json!(base64::engine::general_purpose::STANDARD.encode(raw));}
    if let Some(cwd) = input.expected_cwd.filter(|s| !s.trim().is_empty()) {
        body["expectedCwd"] = json!(cwd);
    }
    let evidence=frozen_machine_evidence(&input,raw)?;
    if !evidence.is_empty(){body["machineEvidence"]=json!(evidence);}
    if serde_json::to_vec(&body).map_err(|_|"capture envelope encoding failed")?.len()>SNAPSHOT_ENVELOPE_MAX{
        return Err("snapshot exceeds capture envelope cap".into());
    }
    let digest=crate::remote_gateway::sha256_hex(raw);
    let (status, data) = send_json("POST", "/v2/capture/host-snapshot", Some(&body), 15000).await?;
    let committed=data.get("committedDecodedOffset").and_then(Value::as_u64);
    let exact_full=if input.encoding=="jsonl"{
        data.get("compressed").and_then(Value::as_bool)==Some(false)&&committed==Some(raw.len() as u64)
    } else {
        data.get("compressed").and_then(Value::as_bool)==Some(true)
        &&data.get("completeCompressedOffset").and_then(Value::as_u64)==Some(raw.len() as u64)
        &&data.get("incompleteCompressedBytes").and_then(Value::as_u64)==Some(0)
        &&committed.is_some()&&committed==data.get("decodedBytes").and_then(Value::as_u64)
    };
    let ok = status == 200 && data.get("ok").and_then(Value::as_bool) == Some(true)
        &&data.get("host").and_then(Value::as_str)==Some(input.host)
        &&data.get("sessionId").and_then(Value::as_str)==Some(input.session_id)
        &&data.get("sourceId").and_then(Value::as_str)==Some(input.source_id)
        &&data.get("snapshotSha256").and_then(Value::as_str)==Some(digest.as_str())
        &&data.get("sourceBytes").and_then(Value::as_u64)==Some(raw.len() as u64)
        &&data.get("incompleteLineBytes").and_then(Value::as_u64)==Some(0)
        &&data.get("scan").is_some_and(Value::is_object)&&data.get("skippedReason")==Some(&Value::Null)
        &&data.get("formalCommittedCursor").is_some()&&data.get("formalCommittedCursor")==data.get("formalPendingCursor")
        &&exact_full;
    Ok(json!({
        "ok": ok,
        "status": status,
        "code": data.get("code").cloned().unwrap_or(Value::Null),
        "data": data,
    }))
}

pub async fn capture_status(host: &str, session_id: &str, source_id: &str) -> Result<Value, String> {
    let body = json!({ "host": host, "sessionId": session_id, "sourceId": source_id });
    let (status, data) = send_json("POST", "/v2/capture/host-status", Some(&body), 8000).await?;
    Ok(json!({
        "ok": status == 200 && data.get("ok").and_then(Value::as_bool) == Some(true),
        "status": status,
        "data": data,
        "archiveDeleteLifecycle": "gap: host-status reports cursor/receipt and is not legacy session-status archive/delete",
    }))
}


/// Explicit service v2 operations. No unrestricted route passthrough.
tokio::task_local! { static MAINT_PROFILE: (String,String,String); }

pub(crate) async fn with_maint_profile<T>(member:&str,base:String,token:String,future:impl std::future::Future<Output=T>)->T {
    MAINT_PROFILE.scope((member.to_owned(),base,token),future).await
}

pub async fn native_maintenance(name:&str,args:&Value)->Result<Value,String>{
    if !matches!(name,"maintenance_poll"|"maintenance_inspect"|"maintenance_lease_acquire"|
        "maintenance_lease_renew"|"maintenance_lease_release"|"maintenance_plan"|"maintenance_commit"|
        "handover_auto_begin"|"handover_auto_dispatch"|"handover_auto_confirm"|"handover_auto_fail"|
        "handover_auto_get"|"handover_auto_list"|"handover_session_get"){
        return Err("unsupported native v2 maintenance operation".into());
    }
    let (status,data)=if let Ok((member,base,token))=MAINT_PROFILE.try_with(Clone::clone){
        if !identity().is_some_and(|id|id.maintenance && !id.gateway && id.member==member)
            || !name.starts_with("maintenance_"){return Err("dedicated maintenance profile required".into())}
        let base=resolve_isolated_base_url(&base)?;
        let client=reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30)).build().map_err(|_|"maintenance client initialization failed")?;
        let response=client.post(format!("{base}/v2/maint-profile/{name}"))
            .bearer_auth(token).header("X-UC-Member",member).json(args).send().await
            .map_err(|_|"maintenance request interrupted; verify the batch receipt before retrying")?;
        (response.status().as_u16(),response.json::<Value>().await.map_err(|_|"invalid maintenance response")?)
    }else{send_json("POST",&format!("/v2/maintenance/{name}"),Some(args),15000).await?};
    let mut out=unwrap_result(data);
    if let Some(obj)=out.as_object_mut(){obj.insert("httpStatus".into(),json!(status));if status!=200{obj.insert("ok".into(),json!(false));}}
    Ok(out)
}
fn error(code:&str,message:&str)->Value{json!({"ok":false,"code":code,"error":message})}
pub fn workspace_argument(args:&Value)->Result<Option<&str>,Value>{
    let parse=|key:&str|->Result<Option<&str>,Value>{
        match args.get(key){
            None|Some(Value::Null)=>Ok(None),
            Some(Value::String(v)) if !v.is_empty()&&v.trim()==v&&!v.chars().any(char::is_control)=>Ok(Some(v.as_str())),
            _=>Err(error("bad-workspace","workspace must be a nonempty exact path or stable WS display ID"))
        }
    };
    let a=parse("workspace")?;let b=parse("ws")?;
    if let (Some(a),Some(b))=(a,b){
        // Only identical/equivalent Windows path spellings may appear simultaneously.
        let normalized=|v:&str| v.replace('\\',"/").trim_end_matches('/').to_lowercase();
        if a!=b&&!(absolute_workspace_path(a)&&absolute_workspace_path(b)&&a.as_bytes().get(1)==Some(&b':')&&b.as_bytes().get(1)==Some(&b':')&&normalized(a)==normalized(b)){
            return Err(error("scope-conflict","workspace and ws selectors conflict"))
        }
    }
    Ok(a.or(b))
}
pub async fn write_memory(args:&Value,pool:bool)->Result<Value,String>{
    let workspace=match workspace_argument(args){Ok(v)=>v,Err(e)=>return Ok(e)};
    let Some(map)=args.as_object() else{return Ok(error("bad-args","arguments must be object"))};
    let allowed=if pool {&["workspace","ws","kind","body","dryRun"][..]} else {&["domain","workspace","ws","body","text","prefix","dryRun","eventTimeMs","note"][..]};
    if map.keys().any(|k|!allowed.contains(&k.as_str())) {
        return Ok(error("v2-metadata-gap","unsupported legacy metadata; use native v2 body/prefix/note explicitly"));
    }
    // MCP `memory_write(domain="handover")` is intercepted in `server.rs` and routed to `handover_publish`;
    // direct calls to `write_memory` only accept `domain="memory"`.
    if !pool && args.get("domain").and_then(Value::as_str).is_some_and(|d|d!="memory") {
        return Ok(error("v2-domain-gap","use explicit v2 prefix to write memory; handover uses own endpoint"));
    }
    let mut body=json!({});
    for k in ["body","text","prefix","dryRun","eventTimeMs","note"]{if let Some(v)=args.get(k){body[k]=v.clone();}}
    if pool {
        let Some(kind)=args.get("kind").and_then(Value::as_str).filter(|k|matches!(*k,"rule"|"pitfall"|"fact"|"todo"|"work"|"said")) else{return Ok(error("bad-kind","pool requires explicit category"))};
        // Short-term is the explicit new layer. Preserve old category as the
        // version note, not a fabricated v2 taxonomy/category field.
        body["prefix"]=json!("ST");
        body["note"]=json!(format!("legacy pool category: {kind}"));
    }
    let (status,mut data)=with_workspace_hint(workspace,send_json("POST","/v2/save",Some(&body),10000)).await?;
    if let Some(o)=data.as_object_mut(){o.insert("httpStatus".into(),json!(status));if status!=200{o.insert("ok".into(),json!(false));}
        if pool&&status==200{o.insert("mappedTo".into(),json!("ST"));o.insert("legacyCategoryPreservedAsVersionNote".into(),json!(true));}}
    Ok(data)
}
pub async fn search_pool(args:&Value)->Result<Value,String>{
    let workspace=match workspace_argument(args){Ok(v)=>v,Err(e)=>return Ok(e)};
    if args.get("kind").is_some(){return Ok(error("v2-category-query-gap","legacy category filtering has no equivalent; search ST by text"));}
    let q=args.get("q").and_then(Value::as_str).unwrap_or("");
    let limit=args.get("limit").and_then(Value::as_u64).unwrap_or(20);
    let path=format!("/v2/list?layer=short_term&query={}&limit={limit}",urlencoding::encode(q));
    let (status,mut data)=with_workspace_hint(workspace,send_json("GET",&path,None,10000)).await?;
    if let Some(o)=data.as_object_mut(){o.insert("httpStatus".into(),json!(status));if status!=200{o.insert("ok".into(),json!(false));}}
    Ok(data)
}

/// Native list/edit/transcript/draft, explicitly validated; no old routes.
pub async fn native_memory(name:&str,args:&Value)->Result<Value,String>{
    let workspace=match workspace_argument(args){Ok(v)=>v,Err(e)=>return Ok(e)};
    let Some(map)=args.as_object() else{return Ok(error("bad-args","arguments must be object"))};
    let (method,path,keys)=match name{
        "memory_list"=>("GET","/v2/list",&["query","layer","includeCold","limit","offset","workspace","ws"][..]),
        "memory_edit"=>("POST","/v2/edit",&["id","body","append","replace","expectedVersion","expectedRevision","note","workspace","ws"][..]),
        "transcript_search"=>("POST","/v2/transcript/search",&["query","limit","offset","workspace","ws"][..]),
        "episodic_draft"=>("POST","/v2/maintenance/maintenance_draft_enqueue",&["workspace","ws","sessionId","body"][..]),
        _=>return Ok(error("memory-v2-gap","no equivalent native v2 route"))
    };
    if map.keys().any(|k|!keys.contains(&k.as_str())){return Ok(error("native-v2-required","unsupported legacy fields; use exact exposed v2 arguments"));}
    if name=="memory_edit" && !args.get("id").and_then(Value::as_str).is_some_and(is_display_id){return Ok(error("bad-id","string display ID required"));}
    let mut payload=args.clone();
    if name!="episodic_draft"{payload.as_object_mut().unwrap().remove("workspace");}
    else if let Some(ws)=workspace{payload["workspace"]=json!(ws);}
    payload.as_object_mut().unwrap().remove("ws");
    let mut path=path.to_string();
    if method=="GET"{
        let parts:Vec<_>=payload.as_object().unwrap().iter().map(|(k,v)| format!("{}={}",k,urlencoding::encode(&v.as_str().map(str::to_owned).unwrap_or_else(||v.to_string())))).collect();
        if !parts.is_empty(){path.push('?');path.push_str(&parts.join("&"));}
    }
    let (status,data)=with_workspace_hint(workspace,send_json(method,&path,if method=="GET"{None}else{Some(&payload)},15000)).await?;
    let mut out=if name=="episodic_draft"{unwrap_result(data)}else{data};
    if let Some(o)=out.as_object_mut(){o.insert("httpStatus".into(),json!(status));if status!=200{o.insert("ok".into(),json!(false));}}
    Ok(out)
}
pub async fn maintain_status()->Result<Value,String>{
    let mut states=serde_json::Map::new();
    for kind in ["extract","draft_fallback","consolidate","review"]{
        let state=native_maintenance("maintenance_inspect",&json!({"taskKind":kind})).await?;
        if state.get("ok").and_then(Value::as_bool)!=Some(true){return Ok(state);}
        states.insert(kind.into(),state);
    }
    Ok(json!({"ok":true,"nativeV2":true,"inspection":states}))
}
pub async fn maintain_claim(args:&Value)->Result<Value,String>{
    let Some(map)=args.as_object() else{return Ok(error("bad-args","arguments must be object"))};
    if map.keys().any(|k|!["kind","member","workspace","leaseId","fencingToken"].contains(&k.as_str())){
        return Ok(error("native-v2-required","old claim/task/force fields are not equivalent to v2 leases"));
    }
    let (Some(kind),Some(member),Some(workspace))=(args.get("kind").and_then(Value::as_str),args.get("member").and_then(Value::as_str),args.get("workspace").and_then(Value::as_str)) else{return Ok(error("bad-args","kind, member, workspace are required"))};
    if !matches!(kind,"extract"|"draft_fallback"|"consolidate"|"review"){return Ok(error("bad-kind","invalid native kind"))}
    let mut owned=false;
    let lease=match (args.get("leaseId"),args.get("fencingToken")){
        (Some(l),Some(f))=>json!({"leaseId":l,"fencingToken":f}),
        (None,None)=>{let l=native_maintenance("maintenance_lease_acquire",&json!({})).await?;if l.get("ok").and_then(Value::as_bool)!=Some(true){return Ok(l)}owned=true;l},
        _=>return Ok(error("bad-args","both leaseId and fencingToken required")),
    };
    let identity=json!({"leaseId":lease["leaseId"],"fencingToken":lease["fencingToken"]});
    let mut p=identity.clone();p["member"]=json!(member);p["workspace"]=json!(workspace);p["taskKind"]=json!(kind);
    let plan=native_maintenance("maintenance_plan",&p).await;
    let valid=plan.as_ref().is_ok_and(|x|x.get("ok").and_then(Value::as_bool)==Some(true));
    if !valid && owned {let _=native_maintenance("maintenance_lease_release",&identity).await;}
    let plan=plan?;
    if !valid{return Ok(plan)}
    Ok(json!({"ok":true,"nativeV2":true,"lease":lease,"plan":plan}))
}
pub async fn maintain_apply(args:&Value)->Result<Value,String>{
    let Some(map)=args.as_object() else{return Ok(error("bad-args","arguments must be object"))};
    if map.contains_key("taskId")||map.contains_key("token")||map.contains_key("result"){
        return Ok(error("native-v2-required","legacy taskId/token/result cannot be converted to native evidence and fencing"));
    }
    let mut payload=args.clone();
    let op=payload.as_object_mut().and_then(|m|m.remove("op")).unwrap_or(json!("apply"));
    let name=match op.as_str(){Some("apply")=>"maintenance_commit",Some("renew")=>"maintenance_lease_renew",Some("release")=>"maintenance_lease_release",_=>return Ok(error("bad-op","native apply, renew or release required"))};
    native_maintenance(name,&payload).await
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_ids_and_legacy_rejection() {
        assert!(is_display_id("ST-202701011629-002"));
        assert!(is_display_id("HO-202701011035-001"));
        assert!(!is_display_id("123"));
        assert!(!is_display_id("ST-1-1"));
        assert!(reject_legacy_id(&json!(12)));
        assert!(reject_legacy_id(&json!("42")));
        assert!(!reject_legacy_id(&json!("ST-202701011629-002")));
    }

    #[test]
    fn reserved_and_non_loopback_are_refused() {
        assert!(resolve_isolated_base_url("").is_err());
        assert!(resolve_isolated_base_url("http://127.0.0.1:19391").is_err());
        assert!(resolve_isolated_base_url("http://example.com:18080").is_err());
        assert_eq!(
            resolve_isolated_base_url("http://127.0.0.1:18080").unwrap(),
            "http://127.0.0.1:18080"
        );
    }
}
