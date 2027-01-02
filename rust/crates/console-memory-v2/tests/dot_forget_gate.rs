use std::sync::Arc;
use console_memory_v2::{Clock,ForgetAuthorization,MemoryStore,Prefix,WriteContext};
use tempfile::TempDir;
#[derive(Debug)] struct FixedClock;
impl Clock for FixedClock {fn now_ms(&self)->i64{1798770907000}}
#[test] fn restored_core_missing_anchor_must_not_expose_forgotten_body(){
 let d=TempDir::new().unwrap();let backup=TempDir::new().unwrap();
 let (id,anchor)={let mut s=MemoryStore::open_with_clock(d.path(),Arc::new(FixedClock)).unwrap();let id=s.create_object(Prefix::Lt,"synthetic-forget-gate-marker",&WriteContext::default()).unwrap().objects[0].internal_id;let anchor=s.anchor_path().unwrap().to_owned();(id,anchor)};
 std::fs::copy(d.path().join("core.db"),backup.path().join("core.db")).unwrap();
 {let mut s=MemoryStore::open_with_clock(d.path(),Arc::new(FixedClock)).unwrap();s.forget_permanently(id,&ForgetAuthorization{explicit:true,authorized_by:"synthetic-owner".into()}).unwrap();}
 std::fs::copy(backup.path().join("core.db"),d.path().join("core.db")).unwrap();
 std::fs::remove_file(anchor).unwrap();
 if let Ok(s)=MemoryStore::open_with_clock(d.path(),Arc::new(FixedClock)){
   if let Ok(Some(o))=s.get_object(id){assert!(o.body.is_none(),"missing tombstone anchor exposed restored forgotten body");}
   if let Ok(v)=s.list_versions(id){assert!(v.iter().all(|x|x.body.is_none()),"missing tombstone anchor exposed forgotten version");}
 }
}
