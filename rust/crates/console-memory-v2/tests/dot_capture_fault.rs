use std::sync::Arc;
use console_memory_v2::{Clock,MemoryStore,FormalCaptureInput,SourceStatus,UtteranceOrigin,PayloadExclusionKind,FORMAL_ACTIVATION_BEIJING_MS};
use tempfile::TempDir;
#[derive(Debug)]struct FixedClock;
impl Clock for FixedClock{fn now_ms(&self)->i64{1798770907000}}
fn store(d:&TempDir,a:&TempDir)->MemoryStore{MemoryStore::open_with_anchor(d.path(),a.path(),Arc::new(FixedClock)).unwrap()}
fn input()->FormalCaptureInput{FormalCaptureInput{body:"synthetic-body".into(),host:"host".into(),member:"m".into(),workspace:"w".into(),session_id:"s".into(),source_uid:"u".into(),role:"user".into(),sequence:Some(1),source_offset:Some(10),source_version:"v1".into(),source_status:SourceStatus::Active,event_time_ms:Some(FORMAL_ACTIVATION_BEIJING_MS+1),time_source:Some("synthetic-clock".into()),origin:UtteranceOrigin::ActualSpeech,freeze_cutoff_ms:None,payload_kind:PayloadExclusionKind::Allowed}}
#[test] fn capture_retry_must_restore_origin_before_cursor_confirm(){
let d=TempDir::new().unwrap();let a=TempDir::new().unwrap();let mut s=store(&d,&a);
s.core().execute_batch("CREATE TRIGGER synthetic_origin_fault BEFORE INSERT ON utterance_origin BEGIN SELECT RAISE(ABORT,'synthetic interruption'); END;").unwrap();
assert!(s.capture_formal_synthetic(&input()).is_err());
s.core().execute_batch("DROP TRIGGER synthetic_origin_fault;").unwrap();drop(s);
let mut s=store(&d,&a);let o=s.capture_formal_synthetic(&input()).unwrap();s.confirm_capture_cursor("host","m","w","s",10).unwrap();
let n:i64=s.core().query_row("SELECT count(*) FROM utterance_origin WHERE transcript_internal_id=?1",[o.transcript_internal_id],|r|r.get(0)).unwrap();
assert_eq!(n,1,"cursor confirmed without origin provenance");
}
#[test]fn changed_replay_offset_must_not_advance_cursor(){
let d=TempDir::new().unwrap();let a=TempDir::new().unwrap();let mut s=store(&d,&a);let mut i=input();s.capture_formal_synthetic(&i).unwrap();i.source_offset=Some(1000);i.sequence=Some(1000);
let r=s.capture_formal_synthetic(&i);
assert!(r.is_err()||s.capture_cursor("host","m","w","s").unwrap().pending_offset==Some(10),"same source version with changed metadata advanced pending cursor without new persisted provenance");
}
#[test]fn missing_time_source_must_not_accept(){
let d=TempDir::new().unwrap();let a=TempDir::new().unwrap();let mut s=store(&d,&a);let mut i=input();i.time_source=None;assert!(s.capture_formal_synthetic(&i).is_err(),"time source missing");
}

