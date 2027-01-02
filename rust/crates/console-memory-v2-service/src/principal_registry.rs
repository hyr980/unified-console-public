use crate::{CallerPolicy, ServiceConfig, maintenance::MaintenanceContext};
use axum::http::{HeaderMap,header};
use serde::Deserialize;
use std::{path::Path,sync::{Arc,Weak,Mutex,OnceLock,atomic::{AtomicBool,Ordering}},collections::HashSet};
use tokio::sync::Notify;

#[derive(Clone,Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct MaintenanceProof {
    grant_id:String, session_id:String,
}
#[derive(Clone,Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct Principal {
    id:String, token_sha256:String, member:String,
    workspace:String,
    #[serde(default)] workspace_selectors:Vec<String>,
    kind:String,
    #[serde(default)] allow_write:bool,
    #[serde(default)] allow_permanent:bool,
    #[serde(default)] allow_forget:bool,
    #[serde(default)] capture_host:Option<String>,
    #[serde(default)] workspace_host:Option<String>,
    #[serde(default)] workspace_session:Option<String>,
    #[serde(default)] workspace_room:Option<String>,
    #[serde(default)] maintenance:Option<MaintenanceProof>,
}
#[derive(Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct FileConfig {
    schema_version:u32, principals:Vec<Principal>,
    #[serde(default)] desktop_token_sha256:Option<String>,
    #[serde(default)] allowed_origins:Vec<String>,
}
pub struct PrincipalRegistry {
    config:FileConfig, health_hash:String,
    maint_path:Option<std::path::PathBuf>,
    pub(crate) shutdown:Notify,
    closing:AtomicBool,
    pub(crate) mileage:Mutex<Option<crate::mileage::Mileage>>,
}
pub(crate) struct Authorized {
    pub policy:CallerPolicy,
    pub maintenance:MaintenanceContext,
    pub capture_host:Option<String>,
    /// Initial principal workspace limits static session/room context. The
    /// selected per-request workspace can differ but cannot reuse this context.
    pub static_context_workspace:Option<String>,
}
fn digest(s:&str)->String{console_memory_v2::lane_onnx::artifact_sha256(s.as_bytes())}
fn safe_text(s:&str)->bool{!s.is_empty()&&s.len()<=1024&&s.trim()==s&&!s.chars().any(char::is_control)}
fn sha256(s:&str)->bool{s.len()==64&&s.bytes().all(|b|b.is_ascii_digit()||matches!(b,b'a'..=b'f'))}
fn equal(a:&str,b:&str)->bool{a.len()==b.len()&&a.as_bytes().iter().zip(b.as_bytes()).fold(0u8,|acc,(x,y)|acc|(x^y))==0}
fn token(s:&str)->bool{s.len()>=32&&s.len()<=512&&s.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'-'|b'_'|b'.'|b'~'))}
fn trusted_origin(o:&str)->bool{
    if matches!(o,"tauri://localhost"|"http://tauri.localhost"|"https://tauri.localhost"){return true}
    ["http://127.0.0.1:","http://localhost:","http://[::1]:"].iter().any(|prefix|o.strip_prefix(prefix).is_some_and(|port|port.parse::<u16>().is_ok_and(|p|p>0)&&port.bytes().all(|b|b.is_ascii_digit())))
}
pub fn load(path:&Path,supervisor_token:&str)->Result<Arc<PrincipalRegistry>,String>{
    if !token(supervisor_token){return Err("invalid dedicated supervisor token".into())}
    let bytes=std::fs::read(path).map_err(|_|"could not read private principal registry")?;
    if bytes.len()>1_048_576{return Err("principal registry exceeds size bound".into())}
    let c:FileConfig=serde_json::from_slice(&bytes).map_err(|_|"invalid principal registry JSON")?;
    if c.schema_version!=1||c.principals.is_empty()||c.principals.len()>1024{return Err("invalid registry version/principal count".into())}
    let health_hash=digest(supervisor_token);let mut hashes=HashSet::new();let mut ids=HashSet::new();
    if c.allowed_origins.iter().any(|o|!trusted_origin(o)){return Err("principal registry contains untrusted browser origin".into())}
    for p in &c.principals{
        if !safe_text(&p.id)||!safe_text(&p.member)||matches!(p.member.as_str(),"shared"|"desktop-owner"|"desktop-explicit-owner")||!safe_text(&p.workspace)
            ||!sha256(&p.token_sha256)||equal(&p.token_sha256,&health_hash)||!hashes.insert(&p.token_sha256)||!ids.insert(&p.id)
            ||!matches!(p.kind.as_str(),"ordinary"|"maintenance")
            ||(p.allow_permanent||p.allow_forget)&&!p.allow_write
            ||p.workspace_selectors.iter().any(|w|!safe_text(w))||p.workspace_selectors.len()>512 {
            return Err("invalid/duplicate principal or supervisor credential collision".into())
        }
        if let Some(host)=&p.capture_host{
            if p.kind!="ordinary"||!p.allow_write||!matches!(host.as_str(),"codex"|"antigravity"|"dsh"){
                return Err("capture needs dedicated trusted ordinary writer host".into())
            }
        }
        if (p.kind=="maintenance")!=p.maintenance.is_some() || p.maintenance.as_ref().is_some_and(|m|!safe_text(&m.grant_id)||!safe_text(&m.session_id)){
            return Err("maintenance principal must have its own existing grant and session".into())
        }
        if p.workspace_host.as_ref().is_some_and(|v|!safe_text(v))||p.workspace_session.as_ref().is_some_and(|v|!safe_text(v))||p.workspace_room.as_ref().is_some_and(|v|!safe_text(v))
            || (p.workspace_session.is_some()||p.workspace_room.is_some())&&p.workspace_host.is_none(){
            return Err("invalid workspace host context".into())
        }
    }
    if let Some(d)=&c.desktop_token_sha256{
        if !sha256(d)||equal(d,&health_hash)||c.principals.iter().any(|p|equal(d,&p.token_sha256)){return Err("desktop credential must be separate".into())}
    }
    // Only the conventional operator-controlled installation layout opts in.
    let maint_path=path.parent().filter(|dir|dir.ends_with("control")&&path.ends_with("memory-v2-principals.json"))
        .and_then(Path::parent).map(|root|root.join("maintenance-auth.json"));
    Ok(Arc::new(PrincipalRegistry{config:c,maint_path,health_hash,shutdown:Notify::new(),closing:AtomicBool::new(false),mileage:Mutex::new(None)}))
}
fn bearer(headers:&HeaderMap)->Option<&str>{
    let mut values=headers.get_all(header::AUTHORIZATION).iter();
    let v=values.next()?.to_str().ok()?.strip_prefix("Bearer ")?;
    if values.next().is_some()||!token(v){return None}Some(v)
}
fn optional_header<'a>(h:&'a HeaderMap,name:&str)->Result<Option<&'a str>,()>{
    let mut values=h.get_all(name).iter();let Some(v)=values.next() else{return Ok(None)};
    let s=v.to_str().map_err(|_|())?;if values.next().is_some()||!safe_text(s){return Err(())}Ok(Some(s))
}
/// Only equivalent spellings of an explicitly listed absolute Windows path.
    /// Do not resolve arbitrary path aliases or collapse dot/parent components here:
    /// the native registry independently validates membership and path identity.
pub(crate) fn selector_equivalent(a:&str,b:&str)->bool{
    if a==b{return true}
    fn absolute_windows_path(raw:&str)->Option<String>{
        let s=raw.replace('\\',"/");
        let bytes=s.as_bytes();
        let win=bytes.len()>=3&&bytes[0].is_ascii_alphabetic()&&bytes[1]==b':'&&bytes[2]==b'/';
        let unc=s.starts_with("//")&&!s.starts_with("//?/")&&!s.starts_with("//./");
        if !(win||unc)||s.split('/').any(|p|p=="."||p==".."){return None}
        Some(s.trim_end_matches('/').to_lowercase())
    }
    match (absolute_windows_path(a),absolute_windows_path(b)){(Some(x),Some(y))=>x==y,_=>false}
}
impl PrincipalRegistry {
    pub(crate) fn maint_profile(&self,h:&HeaderMap)->Option<(String,String)> {
        #[derive(Deserialize)]
        #[serde(rename_all="camelCase")]
        struct Config {agent_id:String,token:String}
        if ["origin","x-uc-workspace","x-uc-workspace-b64"].iter().any(|k|h.contains_key(*k)){return None}
        let member=optional_header(h,"x-uc-member").ok()??;
        let supplied=bearer(h)?;
        let path=self.maint_path.as_ref()?;
        let meta=std::fs::symlink_metadata(path).ok()?;
        if !meta.is_file()||meta.len()>16384{return None}
        let cfg:Config=serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        if cfg.agent_id!=member||matches!(member,"desktop-owner"|"desktop-explicit-owner"|"shared")||!token(&cfg.token){return None}
        let hash=digest(supplied);
        if !equal(&digest(&cfg.token),&hash)||equal(&hash,&self.health_hash)
            ||self.config.desktop_token_sha256.as_ref().is_some_and(|x|equal(x,&hash))
            ||self.config.principals.iter().any(|p|equal(&p.token_sha256,&hash)){return None}
        Some((member.to_owned(),format!("profile-{}",digest(&format!("uc-maint-v2/{member}/{hash}")))))
    }
    pub(crate) fn desktop(&self,h:&HeaderMap)->bool {
        if ["origin","x-uc-member","x-uc-workspace","x-uc-workspace-b64","x-uc-graph-authorization"].iter().any(|k|h.contains_key(*k)){return false}
        self.config.desktop_token_sha256.as_ref().is_some_and(|expected|bearer(h).is_some_and(|raw|equal(&digest(raw),expected)))
    }
    pub(crate) fn is_closing(&self)->bool{self.closing.load(Ordering::Acquire)}
    pub(crate) fn begin_close(&self){self.closing.store(true,Ordering::Release);self.shutdown.notify_one()}
    pub(crate) fn supervisor(&self,h:&HeaderMap)->bool{
        !h.contains_key(header::ORIGIN)&&!h.contains_key("x-uc-member")&&!h.contains_key("x-uc-workspace")&&!h.contains_key("x-uc-workspace-b64")
         &&bearer(h).is_some_and(|t|equal(&digest(t),&self.health_hash))
    }
    pub(crate) fn origin_allowed(&self,h:&HeaderMap)->bool{
        match optional_header(h,"origin"){Ok(None)=>true,Ok(Some(v))=>self.config.allowed_origins.iter().any(|o|o==v),Err(_)=>false}
    }
    /// Bearer is the principal, never a caller-selected member. A workspace selector
    /// is permitted only if the operator explicitly listed its exact name; existing
    /// native registry membership still applies to every request.
    pub(crate) fn authenticate(&self,h:&HeaderMap)->Result<Authorized,u16>{
        let raw=bearer(h).ok_or(401u16)?;let hash=digest(raw);
        let p=self.config.principals.iter().find(|p|equal(&p.token_sha256,&hash)).ok_or(401u16)?;
        let supplied_member=optional_header(h,"x-uc-member").map_err(|_|403u16)?;
        if supplied_member.is_some_and(|m|m!=p.member){return Err(403)}
        let plain=optional_header(h,"x-uc-workspace").map_err(|_|403u16)?;
        let mut encoded=h.get_all("x-uc-workspace-b64").iter();
        let decoded=if let Some(v)=encoded.next(){
            use base64::Engine;
            if plain.is_some()||encoded.next().is_some()||v.as_bytes().len()>4096{return Err(403)}
            let bytes=base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(v.as_bytes()).map_err(|_|403u16)?;
            let s=String::from_utf8(bytes).map_err(|_|403u16)?;
            if !safe_text(&s){return Err(403)}Some(s)
        }else{None};
        let workspace=plain.or(decoded.as_deref()).unwrap_or(&p.workspace);
        let listed=std::iter::once(&p.workspace).chain(p.workspace_selectors.iter()).find(|w|selector_equivalent(w,workspace)).ok_or(403u16)?;
        // Use the exact operator-listed selector, not the alternative caller spelling.
        let workspace=listed.as_str();
        let policy=CallerPolicy{member:p.member.clone(),workspace:workspace.into(),allow_write:p.allow_write,allow_permanent:p.allow_permanent,allow_forget:p.allow_forget,allow_offline_mapping:false};
        let mut maint=MaintenanceContext::for_member(&p.member).with_permissions(p.allow_write,p.allow_permanent,p.allow_forget).with_workspace(workspace);
        if let Some(m)=&p.maintenance{maint.maintainer_grant=Some(m.grant_id.clone());maint.maintainer_session=Some(m.session_id.clone())}
        maint.selectors=Some(std::iter::once(p.workspace.clone()).chain(p.workspace_selectors.iter().cloned()).collect());
        maint.host=p.workspace_host.clone();maint.session_id=p.workspace_session.clone();maint.room_id=p.workspace_room.clone();
        let static_context_workspace=(maint.session_id.is_some()||maint.room_id.is_some()).then(||p.workspace.clone());
        Ok(Authorized{policy,maintenance:maint,capture_host:p.capture_host.clone(),static_context_workspace})
    }
}

type Registry=Mutex<Vec<(Weak<ServiceConfig>,Arc<PrincipalRegistry>)>>;
fn registry()->&'static Registry{static R:OnceLock<Registry>=OnceLock::new();R.get_or_init(||Mutex::new(Vec::new()))}
pub fn attach(config:&Arc<ServiceConfig>,principals:Arc<PrincipalRegistry>)->Result<(),String>{
    if config.auth_token.is_some()||config.allow_header_scope{return Err("principal mode cannot be combined with legacy token/header override".into())}
    let mut r=registry().lock().map_err(|_|"principal registry lock poisoned")?;
    r.retain(|(w,_)|w.strong_count()>0&&!std::ptr::eq(w.as_ptr(),Arc::as_ptr(config)));
    r.push((Arc::downgrade(config),principals));Ok(())
}
pub(crate) fn get(config:&Arc<ServiceConfig>)->Option<Arc<PrincipalRegistry>>{
    registry().lock().expect("principal registry poisoned").iter().find(|(w,_)|std::ptr::eq(w.as_ptr(),Arc::as_ptr(config))).map(|(_,r)|r.clone())
}
