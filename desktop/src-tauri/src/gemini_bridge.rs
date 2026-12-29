//! Dedicated, local-only Gemini /agent attachment and office wake bridge.
#[path = "../../../rust/crates/console-shared/src/gemini_bridge.rs"]
mod wire;
use serde_json::{json, Value};
use std::{collections::{HashMap, VecDeque}, net::TcpListener, path::{Path,PathBuf}, sync::{Arc,Mutex}, time::{Duration,Instant}};
use tauri::{AppHandle, Manager};
use wire::{Outcome, Request};

const TTL: Duration=Duration::from_secs(90);
const MAX_JOBS:usize=8;
const MAX_HISTORY:usize=512;
const MAX_IPC_CONNS:usize=16;
const BUSY_BACKOFF:Duration=Duration::from_secs(2);
const SCRIPT:&str=include_str!("gemini_bridge.js");
#[derive(Clone)]
struct Job { req:Request, instance:u64, started:Instant, next_try:Instant }
struct Queue { pending:VecDeque<Job>, status:HashMap<String,Outcome>, order:VecDeque<String> }
impl Queue {
    fn new()->Self {Self{pending:VecDeque::new(),status:HashMap::new(),order:VecDeque::new()}}
    fn finish(&mut self,id:&str,out:Outcome) {
        self.status.insert(id.to_string(),out);
        self.order.push_back(id.to_string());
        while self.order.len()>MAX_HISTORY {if let Some(old)=self.order.pop_front(){self.status.remove(&old);}}
    }
    fn expire(&mut self,instance:Option<u64>, bridge:bool){
        let mut keep=VecDeque::new();
        while let Some(j)=self.pending.pop_front(){
            if Some(j.instance)!=instance || (j.req.kind=="wake" && !bridge) || j.started.elapsed()>TTL {
                self.finish(&j.req.id, if j.req.kind=="wake"{Outcome::Unavailable}else{Outcome::Dropped});
            }else{keep.push_back(j);}
        }
        self.pending=keep;
    }
}
fn instance(app:&AppHandle)->Option<u64>{
    let s=app.state::<crate::browser::BrowserState>().snapshot();
    (s.active && !s.is_loading && s.url.as_deref()==Some(wire::AGENT_URL) &&
        app.get_webview(crate::browser::BROWSER_WEBVIEW_LABEL).is_some()).then_some(s.instance_id)
}
fn mode(root:&Path)->&'static str{if wire::bridge_mode(root){"bridge"}else{"email"}}
#[tauri::command]
pub fn gemini_wake_mode_get(state:tauri::State<'_,crate::BackendState>)->Result<String,String>{
    let root=PathBuf::from(&state.config.lock().map_err(|_|"config unavailable")?.data_root);
    Ok(mode(&root).to_string())
}
#[tauri::command]
pub async fn gemini_wake_mode_set(state:tauri::State<'_,crate::BackendState>,webview:tauri::Webview,mode:String)->Result<String,String>{
    if webview.label()!="main" || !webview.url().ok().is_some_and(|u|crate::is_trusted_shell_origin(&u)) || !matches!(mode.as_str(),"email"|"bridge"){return Err("invalid wake mode".into());}
    let root=PathBuf::from(&state.config.lock().map_err(|_|"config unavailable")?.data_root);
    crate::write_text_atomic(&wire::mode_path(&root),&mode)?;
    Ok(mode)
}

// The approval policy is entirely local, independent of bridge/email mode, and
// editable only by the trusted UC shell. Missing or invalid config is disabled.
static CONFIRM_POLICY_LOCK:Mutex<()>=Mutex::new(());
const CONFIRM_COOLDOWN:Duration=Duration::from_millis(1500);
const CONFIRM_AUDIT_LIMIT:usize=200;
const SAFE_CONFIRM_ACTIONS:&[&str]=&[
    "查询状态","获取状态","查看状态","读取状态","查询工具列表","列出工具",
    "Get status","Read status","Check status","List tools",
];
#[derive(Clone,Debug,Default,serde::Serialize,serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmPolicy {
    enabled:bool,
    allowlist:Vec<ConfirmPair>,
}
#[derive(Clone,Debug,PartialEq,Eq,serde::Serialize,serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmPair {connector:String,summary:String}
#[derive(Clone,Debug,PartialEq,Eq,serde::Serialize,serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmButton {id:String,text:String}
#[derive(Clone,Debug,PartialEq,Eq,serde::Serialize,serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmCard {connector:String,summary:String,buttons:Vec<ConfirmButton>}

fn bounded_exact(s:&str,max:usize)->bool {
    !s.is_empty() && s.chars().count()<=max && s.trim()==s &&
    !s.chars().any(|c|c.is_control() || matches!(c,'*'|'?'|'\u{200b}'|'\u{202e}'|'\u{2066}'|'\u{2067}'|'\u{2068}'|'\u{2069}'))
}
fn valid_confirm_policy(policy:&ConfirmPolicy)->bool {
    policy.allowlist.len()<=32 && (!policy.enabled || !policy.allowlist.is_empty()) &&
    policy.allowlist.iter().enumerate().all(|(i,p)| bounded_exact(&p.connector,120) &&
        SAFE_CONFIRM_ACTIONS.contains(&p.summary.as_str()) &&
        !policy.allowlist[..i].contains(p))
}
fn policy_path(root:&Path)->PathBuf{root.join("desktop").join("gemini-auto-allow.json")}
fn confirm_audit_path(root:&Path)->PathBuf{root.join("desktop").join("gemini-auto-allow-audit.json")}
fn read_confirm_policy(root:&Path)->ConfirmPolicy {
    std::fs::read(policy_path(root)).ok().filter(|b|b.len()<=32*1024)
        .and_then(|b|serde_json::from_slice::<ConfirmPolicy>(&b).ok())
        .filter(valid_confirm_policy).unwrap_or_default()
}
fn allow_card(policy:&ConfirmPolicy,card:&ConfirmCard)->bool {
    valid_confirm_policy(policy) && policy.enabled && bounded_exact(&card.connector,120) &&
    SAFE_CONFIRM_ACTIONS.contains(&card.summary.as_str()) &&
    policy.allowlist.iter().any(|p| p.connector==card.connector && p.summary==card.summary) &&
    card.buttons.len()<=8 &&
    card.buttons.iter().filter(|b| b.id=="confirmation-secondary-button-1").count()==1 &&
    card.buttons.iter().any(|b| b.id=="confirmation-secondary-button-1" &&
        matches!(b.text.as_str(),"允许一次"|"Allow once"))
}
fn write_confirm_audit(root:&Path,card:&ConfirmCard,outcome:&str)->Result<(),String>{
    // Bounded card metadata only: no page bodies, credentials, arguments or image bytes.
    let path=confirm_audit_path(root);
    let mut history:Vec<Value>=match std::fs::read(&path) {
        Ok(b) if b.len()<=2*1024*1024=>serde_json::from_slice(&b).map_err(|_|"invalid confirmation audit")?,
        Ok(_)=>return Err("confirmation audit size exceeded".into()),
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>Vec::new(),
        Err(_)=>return Err("confirmation audit unavailable".into()),
    };
    let ts=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
    history.push(json!({"ts":ts,"connector":card.connector,"summary":card.summary,"buttons":card.buttons,"outcome":outcome}));
    if history.len()>CONFIRM_AUDIT_LIMIT {history.drain(..history.len()-CONFIRM_AUDIT_LIMIT);}
    crate::write_text_atomic(&path,&serde_json::to_string(&history).map_err(|_|"invalid audit")?)
}
fn trusted_policy_shell(webview:&tauri::Webview)->bool {
    webview.label()=="main" && webview.url().ok().is_some_and(|u|crate::is_trusted_shell_origin(&u))
}
#[tauri::command]
pub fn gemini_auto_allow_get(state:tauri::State<'_,crate::BackendState>,webview:tauri::Webview)->Result<Value,String>{
    if !trusted_policy_shell(&webview){return Err("untrusted shell".into());}
    let root=PathBuf::from(&state.config.lock().map_err(|_|"config unavailable")?.data_root);
    let _guard=CONFIRM_POLICY_LOCK.try_lock().map_err(|_|"confirmation policy unavailable")?;
    Ok(json!({"policy":read_confirm_policy(&root),"safeActions":SAFE_CONFIRM_ACTIONS}))
}
#[tauri::command]
pub async fn gemini_auto_allow_set(state:tauri::State<'_,crate::BackendState>,webview:tauri::Webview,policy:Value)->Result<Value,String>{
    if !trusted_policy_shell(&webview){return Err("untrusted shell".into());}
    let root=PathBuf::from(&state.config.lock().map_err(|_|"config unavailable")?.data_root);
    let policy:ConfirmPolicy=serde_json::from_value(policy).map_err(|_|"invalid confirmation policy")?;
    if !valid_confirm_policy(&policy){return Err("only exact read-only connector/action pairs are permitted".into());}
    // Serialize native policy edits with the final re-read and one-shot action.
    let _guard=CONFIRM_POLICY_LOCK.try_lock().map_err(|_|"confirmation policy unavailable")?;
    crate::write_text_atomic(&policy_path(&root),&serde_json::to_string_pretty(&policy).map_err(|_|"invalid policy")?)?;
    Ok(json!(policy))
}

#[derive(Default)]
struct ConfirmationGate {
    seen:Option<(u64,ConfirmCard)>,
    attempted_instance:Option<u64>,
    last_click:Option<Instant>,
}
impl ConfirmationGate {
    fn observe_none(&mut self) {self.seen=None;self.attempted_instance=None;}
    fn observe_new(&mut self,inst:u64,card:&ConfirmCard)->bool {
        if self.seen.as_ref().is_some_and(|(i,c)|*i==inst && c==card){return false;}
        self.seen=Some((inst,card.clone()));true
    }
    fn may_attempt(&self,inst:u64,now:Instant)->bool {
        self.attempted_instance!=Some(inst) &&
        self.last_click.is_none_or(|t|now.saturating_duration_since(t)>=CONFIRM_COOLDOWN)
    }
    fn attempted(&mut self,inst:u64,now:Instant){self.attempted_instance=Some(inst);self.last_click=Some(now);}
}
fn monitor_confirmations(app:AppHandle,root:PathBuf){
    let _=std::thread::Builder::new().name("uc-gemini-confirmation-observer".into()).spawn(move||{
        let mut gate=ConfirmationGate::default();
        loop {
            std::thread::sleep(Duration::from_millis(500));
            let Some(inst)=instance(&app) else{continue};
            let Ok(observed)=evaluate(&app,inst,json!({"op":"observe_confirmation"})) else{continue};
            // Only proven disappearance resets dedup; unknown/ambiguous states do not.
            if observed.get("state").and_then(Value::as_str)==Some("none"){gate.observe_none();continue;}
            if observed.get("state").and_then(Value::as_str)!=Some("observed"){continue;}
            let Ok(card)=serde_json::from_value::<ConfirmCard>(observed.get("card").cloned().unwrap_or(Value::Null)) else{continue};
            if card.connector.chars().count()>120 || card.summary.chars().count()>160 ||
                card.buttons.len()>8 || card.buttons.iter().any(|b|b.id.chars().count()>80 || b.text.chars().count()>80){continue;}
            if !gate.observe_new(inst,&card){continue;}
            let Ok(_guard)=CONFIRM_POLICY_LOCK.lock() else{continue};
            // Always record before any consideration of a click, even disabled.
            if write_confirm_audit(&root,&card,"observed").is_err(){continue;}
            if !allow_card(&read_confirm_policy(&root),&card) || instance(&app)!=Some(inst) ||
                !gate.may_attempt(inst,Instant::now()){continue;}
            if write_confirm_audit(&root,&card,"attempted").is_err(){continue;}
            gate.attempted(inst,Instant::now());
            // JS checks the exact card and button again in the exact Agent page.
            let result=evaluate(&app,inst,json!({"op":"allow_confirmation","expected":card}));
            let outcome=match result.ok().and_then(|v|v.get("state").and_then(Value::as_str).map(str::to_owned)).as_deref(){
                Some("clicked")=>"clicked",
                Some("blocked"|"none"|"unavailable"|"ambiguous")=>"blocked",
                _=>"uncertain",
            };
            let _=write_confirm_audit(&root,&card,outcome);
            // Never retry a click whose result was unknown; same card stays seen.
        }
    });
}

fn accept(queue:&mut Queue,app:&AppHandle,root:&Path,token:&str,mut req:Request)->Outcome{
    if !wire::token_eq(&req.token,token)||!wire::valid_id(&req.id){return Outcome::Unavailable;}
    // Do not keep a copy of the capability in a queued item.
    req.token.clear();
    let at=instance(app); let bridge=wire::bridge_mode(root);
    queue.expire(at,bridge);
    if let Some(o)=queue.status.get(&req.id){return *o;}
    let Some(inst)=at else{return Outcome::Unavailable};
    if req.text.is_empty()||req.text.len()>1600{return Outcome::Dropped;}
    match req.kind.as_str(){
        "wake" if bridge && (req.id.starts_with("office:") || req.id.starts_with("media:")) && req.images.is_empty()=>{},
        "image" if req.id.starts_with("image:") && wire::valid_images(&req.images)=>{
            use base64::Engine as _;
            for img in &req.images{
                let Ok(b)=base64::engine::general_purpose::STANDARD.decode(&img.data) else{return Outcome::Dropped};
                let ok=match img.mime_type.as_str(){
                    "image/png"=>b.starts_with(b"\x89PNG\r\n\x1a\n"),
                    "image/jpeg"=>b.starts_with(b"\xff\xd8\xff"),
                    "image/gif"=>b.starts_with(b"GIF87a")||b.starts_with(b"GIF89a"),
                    "image/webp"=>b.len()>=12&& &b[0..4]==b"RIFF"&& &b[8..12]==b"WEBP",
                    "video/webm"|"audio/webm"=>b.starts_with(b"\x1a\x45\xdf\xa3"),
                    "video/mp4"=>b.len()>=12&& &b[4..8]==b"ftyp",
                    "audio/wav"=>b.len()>=12&& &b[0..4]==b"RIFF"&& &b[8..12]==b"WAVE",
                    "audio/mpeg"=>b.starts_with(b"ID3") || (b.len()>=2 && b[0]==0xff && (b[1]&0xe0)==0xe0),
                    _=>false,
                };
                if !ok{return Outcome::Dropped}
            }
            let total=queue.pending.iter().flat_map(|j|&j.req.images).map(|i|i.data.len()).sum::<usize>();
            if total+req.images.iter().map(|i|i.data.len()).sum::<usize>()>wire::MAX_IMAGE_B64{return Outcome::Busy;}
        },
        _=>return Outcome::Unavailable,
    }
    if queue.pending.len()>=MAX_JOBS{return Outcome::Busy;}
    queue.status.insert(req.id.clone(),Outcome::Pending);
    let job=Job{req,instance:inst,started:Instant::now(),next_try:Instant::now()};
    // Visual continuation takes precedence over unrelated wake messages.
    if job.req.kind=="image"{let n=queue.pending.iter().take_while(|j|j.req.kind=="image").count();queue.pending.insert(n,job);}
    else{queue.pending.push_back(job);}
    Outcome::Pending
}
#[cfg(target_os="windows")]
fn evaluate(app:&AppHandle,inst:u64,req:Value)->Result<Value,String>{
    use webview2_com::ExecuteScriptCompletedHandler;
    use windows::core::HSTRING;
    if instance(app)!=Some(inst){return Err("page unavailable".into());}
    let wv=app.get_webview(crate::browser::BROWSER_WEBVIEW_LABEL).ok_or("missing webview")?;
    let script=SCRIPT.replace("__UC_BRIDGE_REQUEST__",&serde_json::to_string(&req).map_err(|_|"invalid request")?);
    let (tx,rx)=std::sync::mpsc::channel::<Result<String,String>>();
    wv.with_webview(move |pw|{
        let tx2=tx.clone();
        let r=(|| unsafe {
            let core=pw.controller().CoreWebView2().map_err(|_|"webview unavailable")?;
            let mut url=Default::default();
            core.Source(&mut url).map_err(|_|"source unavailable")?;
            if webview2_com::take_pwstr(url)!=wire::AGENT_URL{return Err("page changed");}
            core.ExecuteScript(&HSTRING::from(script),&ExecuteScriptCompletedHandler::create(Box::new(move |hr,s|{
                let _=tx2.send(hr.map(|_|s).map_err(|_|"script failed".into())); Ok(())
            }))).map_err(|_|"execute failed")?;
            Ok::<(),&str>(())
        })();
        if let Err(e)=r{let _=tx.send(Err(e.into()));}
    }).map_err(|_|"webview dispatch failed")?;
    let raw=rx.recv_timeout(Duration::from_secs(5)).map_err(|_|"script timeout")??;
    serde_json::from_str(&raw).map_err(|_|"invalid script reply".into())
}
#[cfg(not(target_os="windows"))]
fn evaluate(_: &AppHandle,_:u64,_:Value)->Result<Value,String>{Err("unsupported".into())}
fn call(app:&AppHandle,j:&Job,op:&str,images:bool)->Option<String>{
    let text=&j.req.text;
    let marker=if j.req.kind=="wake" && j.req.id.starts_with("office:"){format!("eventId=office-bridge-{}",j.req.id.trim_start_matches("office:"))}else{j.req.id.clone()};
    let mut req=json!({"op":op,"id":j.req.id,"text":text,"marker":marker,"count":j.req.images.len()});
    if images {req["images"]=json!(j.req.images);}
    evaluate(app,j.instance,req).ok()?.get("state")?.as_str().map(str::to_owned)
}
fn deliver(app:&AppHandle,root:&Path,j:&Job)->Outcome{
    if instance(app)!=Some(j.instance) || (j.req.kind=="wake" && !wire::bridge_mode(root)){return Outcome::Unavailable;}
    if j.req.kind=="image" && j.started.elapsed()<Duration::from_secs(1){return Outcome::Busy;} match call(app,j,"probe",false).as_deref(){Some("ready")=>{},Some("unavailable")=>return Outcome::Unavailable,_=>return Outcome::Busy}
    // Once preparation begins, never fall back to email or blindly retry a submission.
    if call(app,j,"prepare",true).as_deref()!=Some("prepared"){return Outcome::Uncertain;}
    let end=Instant::now()+Duration::from_secs(35);
    loop {
        if instance(app)!=Some(j.instance) || Instant::now()>end {return Outcome::Uncertain;}
        match call(app,j,"check",false).as_deref(){
            Some("prepared")=>break,
            Some("uploading")|Some("busy")=>std::thread::sleep(Duration::from_millis(300)),
            _=>return Outcome::Uncertain,
        }
    }
    if call(app,j,"send",false).as_deref()!=Some("clicked"){return Outcome::Uncertain;}
    let end=Instant::now()+Duration::from_secs(35);
    while Instant::now()<end{
        if instance(app)!=Some(j.instance){return Outcome::Uncertain;}
        if call(app,j,"confirm",false).as_deref()==Some("sent"){return Outcome::Sent;}
        std::thread::sleep(Duration::from_millis(350));
    }
    Outcome::Uncertain
}
pub fn start(app:AppHandle,root:PathBuf){
    // Bind before publishing the descriptor. No HTTP/CORS surface or public port.
    let Ok(listener)=TcpListener::bind(("127.0.0.1",0)) else{return};
    let Ok(port)=listener.local_addr().map(|a|a.port()) else{return};
    let mut random=[0u8;32]; if getrandom::fill(&mut random).is_err(){return;}
    let token=random.iter().map(|b|format!("{b:02x}")).collect::<String>();
    let runtime=wire::Runtime {port,epoch:format!("{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()),token:token.clone()};
    let Ok(serialized)=serde_json::to_string(&runtime) else{return};
    if crate::write_text_atomic(&wire::descriptor(&root),&serialized).is_err(){return;}
    monitor_confirmations(app.clone(),root.clone());
    let q=Arc::new(Mutex::new(Queue::new()));
    let (qa,aa,ra)=(q.clone(),app.clone(),root.clone());
    let active_conns=Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let _=std::thread::Builder::new().name("uc-gemini-bridge-ipc".into()).spawn(move||{
        for conn in listener.incoming(){
            let Ok(mut socket)=conn else{continue};
            if active_conns.load(std::sync::atomic::Ordering::Relaxed)>=MAX_IPC_CONNS {
                let _=wire::write_frame(&mut socket,&Outcome::Busy);
                continue;
            }
            active_conns.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
            let (qa,aa,ra,tk,cc)=(qa.clone(),aa.clone(),ra.clone(),token.clone(),active_conns.clone());
            let _=std::thread::Builder::new().name("uc-gemini-bridge-conn".into()).spawn(move||{
                let _=socket.set_read_timeout(Some(Duration::from_secs(2)));
                let _=socket.set_write_timeout(Some(Duration::from_secs(2)));
                if let Ok(req)=wire::read_frame::<Request>(&mut socket){
                    let result=match qa.lock(){Ok(mut q)=>accept(&mut q,&aa,&ra,&tk,req),Err(_)=>Outcome::Unavailable};
                    let _=wire::write_frame(&mut socket,&result);
                }
                cc.fetch_sub(1,std::sync::atomic::Ordering::Relaxed);
            });
        }
    });
    let _=std::thread::Builder::new().name("uc-gemini-bridge-delivery".into()).spawn(move||loop{
        std::thread::sleep(Duration::from_millis(300));
        let job={
            let Ok(mut guard)=q.lock() else{return};
            guard.expire(instance(&app),wire::bridge_mode(&root));
            let now=Instant::now();
            let Some(idx)=guard.pending.iter().position(|j| j.next_try<=now) else{continue};
            let Some(j)=guard.pending.remove(idx) else{continue};
            j
        };
        let result=deliver(&app,&root,&job);
        let Ok(mut guard)=q.lock() else{return};
        if result==Outcome::Busy && job.started.elapsed()<TTL && instance(&app)==Some(job.instance){
            let mut retry_job=job;
            retry_job.next_try=Instant::now()+BUSY_BACKOFF;
            guard.pending.push_back(retry_job);
        }else{
            guard.finish(&job.req.id,if result==Outcome::Unavailable && job.req.kind=="image"{Outcome::Dropped}else if result==Outcome::Busy{if job.req.kind=="wake"{Outcome::Unavailable}else{Outcome::Dropped}}else{result});
        }
    });
}

#[cfg(test)]
mod confirmation_tests {
    use super::*;
    fn pair(connector:&str,summary:&str)->ConfirmPair{ConfirmPair{connector:connector.into(),summary:summary.into()}}
    fn card(connector:&str,summary:&str,id:&str,text:&str)->ConfirmCard{
        ConfirmCard{connector:connector.into(),summary:summary.into(),buttons:vec![ConfirmButton{id:id.into(),text:text.into()}]}
    }
    #[test]
    fn exact_read_only_allowlist_fails_closed(){
        let c=card("Unified Console","查询状态","confirmation-secondary-button-1","允许一次");
        let mut p=ConfirmPolicy{enabled:false,allowlist:vec![pair("Unified Console","查询状态")]};
        assert!(!allow_card(&p,&c));p.enabled=true;assert!(allow_card(&p,&c));
        for blocked in [
            card("Google Tasks","删除任务","confirmation-secondary-button-1","允许一次"),
            card("Other","查询状态","confirmation-secondary-button-1","允许一次"),
            card("Unified Console","查询状态","confirmation-primary-button-0","允许一次"),
            card("Unified Console","查询状态","confirmation-secondary-button-1","始终允许"),
            card("","查询状态","confirmation-secondary-button-1","允许一次"),
        ]{assert!(!allow_card(&p,&blocked));}
        let mut duplicate=c.clone();duplicate.buttons.push(duplicate.buttons[0].clone());assert!(!allow_card(&p,&duplicate));
        p.allowlist=vec![pair("Google Tasks","删除任务")];assert!(!valid_confirm_policy(&p));
        p.allowlist=vec![pair("*","查询状态")];assert!(!valid_confirm_policy(&p));
    }
    #[test]
    fn dedup_and_cooldown_do_not_retry_unknown_or_drift(){
        let mut gate=ConfirmationGate::default();let now=Instant::now();
        let c=card("Unified Console","查询状态","confirmation-secondary-button-1","允许一次");
        assert!(gate.observe_new(1,&c));assert!(gate.may_attempt(1,now));
        gate.attempted(1,now);
        assert!(!gate.observe_new(1,&c));
        let mut changed=c.clone();changed.summary="读取状态".into();
        assert!(gate.observe_new(1,&changed));
        assert!(!gate.may_attempt(1,now+Duration::from_secs(10)));
        gate.observe_none();assert!(gate.observe_new(1,&c));
        assert!(!gate.may_attempt(1,now+Duration::from_millis(1499)));
        assert!(gate.may_attempt(1,now+Duration::from_millis(1500)));
    }
    #[test]
    fn corrupt_or_missing_policy_disabled_and_audit_bounded(){
        let root=tempfile::tempdir().unwrap();
        assert!(!read_confirm_policy(root.path()).enabled);
        crate::write_text_atomic(&policy_path(root.path()),r#"{"enabled":true,"allowlist":[{"connector":"Google Tasks","summary":"删除任务"}]}"#).unwrap();
        assert!(!read_confirm_policy(root.path()).enabled);
        let c=card("Unified Console","查询状态","confirmation-secondary-button-1","允许一次");
        for _ in 0..201 {write_confirm_audit(root.path(),&c,"observed").unwrap();}
        let entries:Vec<Value>=serde_json::from_slice(&std::fs::read(confirm_audit_path(root.path())).unwrap()).unwrap();
        assert_eq!(entries.len(),200);assert_eq!(entries[0]["outcome"],"observed");
    }
}
