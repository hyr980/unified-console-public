use std::sync::Arc;
use console_memory_v2::{BatchOp,Clock,ForgetAuthorization,MemoryStore,Prefix,UndoOutcome,WriteContext};
use tempfile::TempDir;
#[derive(Debug)] struct FixedClock;
impl Clock for FixedClock { fn now_ms(&self)->i64 {1798770907000} }
fn open(d:&TempDir)->MemoryStore {MemoryStore::open_with_clock(d.path(),Arc::new(FixedClock)).unwrap()}
fn create(s:&mut MemoryStore)->(i64,i64) {let r=s.create_object(Prefix::St,"synthetic-original",&WriteContext::default()).unwrap();(r.objects[0].internal_id,r.commit_internal_id)}
#[test] fn same_object_double_update_undo() {
 let d=TempDir::new().unwrap();let mut s=open(&d);let (id,_)=create(&mut s);
 let b=s.commit_batch(&[BatchOp::Update{internal_id:id,body:"synthetic-b".into()},BatchOp::Update{internal_id:id,body:"synthetic-c".into()}],&WriteContext::default());
 if let Ok(b)=b {assert!(matches!(s.undo_commit(b.commit_internal_id).unwrap(),UndoOutcome::Undone{..}));assert_eq!(s.get_object(id).unwrap().unwrap().body.as_deref(),Some("synthetic-original"));}
}
#[test] fn missing_witness_must_stop() {
 let d=TempDir::new().unwrap();{open(&d).allocate(Prefix::St).unwrap();}
 std::fs::remove_file(d.path().join("id-witness.db")).unwrap();
 if let Ok(mut s)=MemoryStore::open_with_clock(d.path(),Arc::new(FixedClock)){assert!(s.allocate(Prefix::St).is_err(),"missing witness allowed allocation");}
}
#[test] fn manual_commit_mirror() {
 let d=TempDir::new().unwrap();let mut s=open(&d);s.begin_business().unwrap();let issued=s.allocate(Prefix::St).unwrap();s.commit_business().unwrap();
 let n:i64=s.core().query_row("SELECT COUNT(*) FROM issued_ids WHERE internal_id=?1",[issued.internal_id],|r|r.get(0)).unwrap();assert_eq!(n,1,"committed ID missing from mirror");
}
#[test] fn repeated_undo_forgotten_not_new_success() {
 let d=TempDir::new().unwrap();let mut s=open(&d);let (id,c)=create(&mut s);s.forget_permanently(id,&ForgetAuthorization{explicit:true,authorized_by:"synthetic-owner".into()}).unwrap();
 let _=s.undo_commit(c);let second=s.undo_commit(c);assert!(!matches!(second,Ok(UndoOutcome::Undone{..})),"duplicate undo reports new success");
}
#[test] fn repeated_promote_consistent() {
 let d=TempDir::new().unwrap();let mut s=open(&d);let (id,_)=create(&mut s);let a=s.promote(id,Prefix::Lt).unwrap();
 if let Ok(_)=s.promote(id,Prefix::St){let b=s.promote(id,Prefix::Lt).expect("accepted previous reverse then failed alias cycle");assert_eq!(a,b);}
}
#[test] fn all_local_highwater_rollback_never_reissues() {
 let d=TempDir::new().unwrap();let backup=TempDir::new().unwrap();{let mut s=open(&d);s.allocate(Prefix::St).unwrap();}
 let files=["core.db","id-highwater.db","id-witness.db"];
 for f in files {std::fs::copy(d.path().join(f),backup.path().join(f)).unwrap();}
 let prior={let mut s=open(&d);s.allocate(Prefix::St).unwrap()};
 for f in files {std::fs::copy(backup.path().join(f),d.path().join(f)).unwrap();}
 if let Ok(mut s)=MemoryStore::open_with_clock(d.path(),Arc::new(FixedClock)){if let Ok(next)=s.allocate(Prefix::St){assert_ne!(next.display_id,prior.display_id,"whole snapshot rollback reused previously issued display ID");assert_ne!(next.internal_id,prior.internal_id);}}
}
