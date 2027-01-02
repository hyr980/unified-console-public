use std::sync::Arc;
use console_memory_v2::{Clock,MemoryStore,Prefix,WriteContext};
use console_memory_v2::phase4::{RecallTurnContext,RecallCurrentRequest};
use console_memory_v2::recall_ext::RecallPolicy;
use tempfile::TempDir;
const T:i64=1798770907000;
#[derive(Debug)]struct FixedClock;
impl Clock for FixedClock{fn now_ms(&self)->i64{T}}
fn store(d:&TempDir,a:&TempDir)->MemoryStore{MemoryStore::open_with_anchor(d.path(),a.path(),Arc::new(FixedClock)).unwrap()}
#[test]fn workspace_failed_registry_write_must_not_leave_orphan(){
let d=TempDir::new().unwrap();let a=TempDir::new().unwrap();let mut s=store(&d,&a);s.init_phase4().unwrap();
s.core().execute_batch("CREATE TRIGGER synthetic_ws_fault BEFORE INSERT ON phase4_workspaces BEGIN SELECT RAISE(ABORT,'synthetic interruption'); END;").unwrap();
assert!(s.create_workspace("synthetic","D:\\synthetic\\path","synthetic").is_err());
s.core().execute_batch("DROP TRIGGER synthetic_ws_fault;").unwrap();
s.create_workspace("synthetic","D:\\synthetic\\path","synthetic").unwrap();
let n:i64=s.core().query_row("SELECT count(*) FROM content_objects WHERE prefix='WS'",[],|r|r.get(0)).unwrap();assert_eq!(n,1,"orphan workspace object after registry fault");
}
#[test]fn equivalent_windows_path_must_not_create_two_workspaces(){
let d=TempDir::new().unwrap();let a=TempDir::new().unwrap();let mut s=store(&d,&a);
let first=s.create_workspace("synthetic","D:\\Synthetic\\Project","synthetic").unwrap();
let second=s.create_workspace("synthetic","d:/synthetic/project/","synthetic-alt");
assert!(second.is_err()||second.unwrap().internal_id==first.internal_id,"same Windows path registered with a second workspace identity");
}
#[test]fn recall_expansion_cannot_substitute_edited_body_for_injected_version(){
let d=TempDir::new().unwrap();let a=TempDir::new().unwrap();let mut s=store(&d,&a);let ws="D:\\synthetic\\project";let id=s.create_object_in_scope(Prefix::Lt,"injected-version","synthetic",ws,&WriteContext::default()).unwrap().objects[0].internal_id;
let ctx=RecallTurnContext{host:"synthetic-host".into(),member:"synthetic".into(),workspace:ws.into(),session_id:"s".into(),turn_id:"t".into()};
let rec=s.record_injected_recall_turn(&ctx,&[id],Some(T+60000)).unwrap();
s.update_body(id,"later-edited-version",&WriteContext::default()).unwrap();
let got=s.memory_recall_current(&RecallCurrentRequest{host:ctx.host,member:ctx.member,workspace:ctx.workspace,session_id:ctx.session_id,turn_id:Some(ctx.turn_id),recall_id:Some(rec.recall_id),items:None,now_ms:T+1000},&RecallPolicy::default());
assert!(got.is_err()||got.unwrap().items.iter().all(|x|x.body=="injected-version"),"recall_current returned text not injected in that turn");
}

