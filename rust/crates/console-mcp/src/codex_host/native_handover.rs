use serde_json::{json, Value};

/// Native R2 transition is the authoritative switch ledger. The host's old
/// local round only identifies the trigger and the already-written HO.
pub(crate) struct NativeHandover {
    pub transition_id: String,
    pub workspace: String,
    pub id: String,
    pub version_no: i64,
    pub protocol_tag: String,
    pub source_identity: String,
    pub prompt: String,
}

async fn invoke(workspace: &str, operation: &str, args: Value) -> Result<Value, String> {
    crate::memory_v2_host::with_workspace_hint(
        Some(workspace),
        crate::memory_v2_host::native_maintenance(operation, &args),
    ).await
}
fn accepted(v: &Value) -> bool {
    v["httpStatus"].as_u64() == Some(200) && v["ok"].as_bool() == Some(true)
}
fn field<'a>(v: &'a Value,k: &str) -> Result<&'a str,String> {
    v[k].as_str().filter(|s|!s.is_empty()).ok_or_else(||format!("native handover missing {k}"))
}
impl NativeHandover {
    pub(crate) async fn begin(host:&str, member:&str, purpose:&str, workspace:&str,
        old_session:&str, trigger:&str, id:&str, supports_ack:bool) -> Result<Self,String> {
        if !id.starts_with("HO-") || !crate::memory_v2_host::is_display_id(id) {
            return Err("native HO display ID required".into());
        }
        if [host,member,purpose,workspace,old_session,trigger].iter().any(|s|s.is_empty()) {
            return Err("native handover identity unavailable".into());
        }
        let source_identity=crate::remote_gateway::sha256_hex(
            serde_json::to_string(&[host,member,purpose,workspace,old_session,trigger,id]).map_err(|_|"handover identity encoding failed")?.as_bytes());
        let transition_id=format!("uc-ho-{source_identity}");
        let protocol_tag=format!("{host}-native-handover-v2");
        // A prior request may have created a host session even when its HTTP
        // response was lost. Never retry creation from a persisted transition.
        let existing=invoke(workspace,"handover_auto_get",json!({"transitionId":transition_id})).await?;
        if accepted(&existing) {
            return Err(format!("native handover already exists ({}); no duplicate session created",
                existing["state"].as_str().unwrap_or("unknown")));
        }
        if existing["httpStatus"].as_u64()!=Some(404) {
            return Err("native handover state unavailable; switch not attempted".into());
        }
        let v=invoke(workspace,"handover_auto_begin",json!({
            "transitionId":transition_id,"purpose":purpose,"workspace":workspace,"id":id,
            "capabilities":{"supportsAutoSessionSwitch":supports_ack,
              "supportsDirectBodyDelivery":supports_ack,"supportsDeliveryAck":supports_ack,
              "protocolTag":protocol_tag,"sourceIdentity":source_identity}
        })).await?;
        if !accepted(&v) { return Err("native handover begin rejected; old session kept".into()); }
        let t=&v["transition"];
        if field(t,"transitionId")?!=transition_id || field(t,"host")?!=host ||
            field(t,"member")?!=member || field(t,"purpose")?!=purpose ||
            field(t,"oldSessionId")?!=old_session || field(t,"id")?!=id ||
            field(t,"protocolTag")?!=protocol_tag || field(t,"sourceIdentity")?!=source_identity {
            // An accepted begin with a different authoritative old session is
            // not ours to switch; don't launch or overwrite it.
            return Err("native handover identity mismatch; switch not attempted".into());
        }
        if t["state"]=="fallback_manual" {
            return Err("native handover recorded manual fallback; host delivery acknowledgement unavailable".into());
        }
        if t["state"]!="pending_dispatch" || t["redacted"].as_bool()!=Some(false) {
            return Err("native handover is not dispatchable".into());
        }
        let version_no=t["versionNo"].as_i64().filter(|n|*n>0).ok_or("native handover version missing")?;
        let body=field(t,"body")?;
        let prompt=format!("[UC automatic handover v2 {transition_id} {id} v{version_no}]\n{body}");
        Ok(Self{transition_id,workspace:workspace.into(),id:id.into(),version_no,protocol_tag,source_identity,prompt})
    }
    pub(crate) async fn dispatch(&self,new_session:&str)->Result<(),String>{
        let v=invoke(&self.workspace,"handover_auto_dispatch",json!({"transitionId":self.transition_id,"newSessionId":new_session})).await?;
        if accepted(&v)&&v["state"]=="dispatched"&&v["transitionId"]==self.transition_id&&v["newSessionId"]==new_session{Ok(())}
        else{Err("native handover dispatch not confirmed".into())}
    }
    pub(crate) async fn confirm(&self,new_session:&str)->Result<(),String>{
        let v=invoke(&self.workspace,"handover_auto_confirm",json!({"transitionId":self.transition_id,"newSessionId":new_session,
            "id":self.id,"versionNo":self.version_no,"protocolTag":self.protocol_tag,"sourceIdentity":self.source_identity})).await;
        let valid=|v:&Value|accepted(v)&&v["state"]=="rebound"&&v["transitionId"]==self.transition_id&&v["newSessionId"]==new_session;
        if v.as_ref().is_ok_and(valid){return Ok(())}
        // A lost confirmation response may already have committed; inspect
        // rather than reporting success from the request or creating again.
        if invoke(&self.workspace,"handover_auto_get",json!({"transitionId":self.transition_id})).await.as_ref().is_ok_and(valid){return Ok(())}
        Err("native handover confirmation unverified; do not retry creation".into())
    }
    pub(crate) async fn fail(&self,reason:&str){
        let _=invoke(&self.workspace,"handover_auto_fail",json!({"transitionId":self.transition_id,"reason":reason})).await;
    }
}
