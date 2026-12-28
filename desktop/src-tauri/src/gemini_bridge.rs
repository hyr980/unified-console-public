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
