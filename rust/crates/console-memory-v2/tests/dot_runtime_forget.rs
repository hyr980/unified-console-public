use std::sync::Arc;
use console_memory_v2::{Clock,MemoryStore,Prefix,WriteContext,ForgetAuthorization};
use console_memory_v2::phase4::RecallTurnContext;
use tempfile::TempDir;
#[derive(Debug)]struct FixedClock;
impl Clock for FixedClock{fn now_ms(&self)->i64{1798770907000}}
#[test]fn permanent_forget_must_remove_runtime_recall_body(){
let d=TempDir::new().unwrap();let a=TempDir::new().unwrap();
let mut s=MemoryStore::open_with_anchor(d.path(),a.path(),Arc::new(FixedClock)).unwrap();
let ws="D:\\synthetic\\project";let marker="synthetic-forget-recall-body";
let id=s.create_object_in_scope(Prefix::Lt,marker,"synthetic",ws,&WriteContext::default()).unwrap().objects[0].internal_id;
s.record_injected_recall_turn(&RecallTurnContext{host:"synthetic-host".into(),member:"synthetic".into(),workspace:ws.into(),session_id:"s".into(),turn_id:"t".into()},&[id],Some(1798770967000)).unwrap();
s.forget_permanently(id,&ForgetAuthorization{explicit:true,authorized_by:"synthetic-owner".into()}).unwrap();
s.sync_tombstones().unwrap();
let n:i64=s.runtime().query_row("SELECT count(*) FROM runtime_recall_turn_items WHERE recorded_body=?1",[marker],|r|r.get(0)).unwrap();
assert_eq!(n,0,"forgotten body remains in runtime recall snapshot");
}

