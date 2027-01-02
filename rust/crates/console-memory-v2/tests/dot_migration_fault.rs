use std::sync::Arc;
use console_memory_v2::{Clock,MemoryStore,Prefix,SortTimeInputs,SyntheticObjectMigrationInput,SyntheticTranscriptMigrationInput,TranscriptCaptureInput,UtteranceOrigin,PayloadExclusionKind,CaptureMode};
use tempfile::TempDir;
#[derive(Debug)] struct FixedClock;
impl Clock for FixedClock{fn now_ms(&self)->i64{1798770907000}}
fn store(d:&TempDir,a:&TempDir)->MemoryStore{MemoryStore::open_with_anchor(d.path(),a.path(),Arc::new(FixedClock)).unwrap()}
fn fault(s:&MemoryStore){s.core().execute_batch("CREATE TRIGGER synthetic_fault BEFORE INSERT ON offline_id_map BEGIN SELECT RAISE(ABORT,'synthetic interruption before mapping'); END;").unwrap();}
fn clear(s:&MemoryStore){s.core().execute_batch("DROP TRIGGER synthetic_fault;").unwrap();}
fn count(s:&MemoryStore,table:&str)->i64{let conn=if table=="transcript_entries"{s.transcript()}else{s.core()};conn.query_row(&format!("SELECT count(*) FROM {table}"),[],|r|r.get(0)).unwrap()}
fn capture(t:i64)->TranscriptCaptureInput{TranscriptCaptureInput{body:"synthetic-import-raw".into(),event_time_ms:t,origin:UtteranceOrigin::ActualSpeech,source_label:Some("synthetic-session".into()),freeze_cutoff_ms:None,payload_kind:PayloadExclusionKind::Allowed}}
#[test] fn migration_object_crash_before_map_retry_no_orphan(){
 let d=TempDir::new().unwrap();let a=TempDir::new().unwrap();let mut s=store(&d,&a);
 let i=SyntheticObjectMigrationInput{source_db:"synthetic-old".into(),item_type:"LT".into(),member:"synthetic-member".into(),workspace:"synthetic-ws".into(),old_id:"one".into(),prefix:Prefix::Lt,body:"synthetic-body".into(),event_time_ms:None,sort_times:SortTimeInputs::default(),provenance_kind:"synthetic".into(),provenance_ref:"one".into(),provenance_detail:None,payload_kind:PayloadExclusionKind::Allowed};
 fault(&s);assert!(s.import_synthetic_object(&i).is_err());clear(&s);drop(s);
 let mut s=store(&d,&a);s.import_synthetic_object(&i).unwrap();assert_eq!(count(&s,"content_objects"),1,"retry duplicated orphan object");assert_eq!(count(&s,"offline_id_map"),1);
}
#[test] fn migration_transcript_crash_before_map_retry_no_orphan(){
 let d=TempDir::new().unwrap();let a=TempDir::new().unwrap();let mut s=store(&d,&a);
 let i=SyntheticTranscriptMigrationInput{source_db:"synthetic-old".into(),item_type:"TX".into(),member:"synthetic-member".into(),workspace:"synthetic-ws".into(),old_id:"one".into(),capture:capture(1797970088000),provenance_kind:"synthetic".into(),provenance_ref:"one".into(),provenance_detail:None};
 fault(&s);assert!(s.import_synthetic_transcript(&i).is_err());clear(&s);drop(s);
 let mut s=store(&d,&a);s.import_synthetic_transcript(&i).unwrap();assert_eq!(count(&s,"transcript_entries"),1,"retry duplicated orphan transcript");assert_eq!(count(&s,"offline_id_map"),1);
}
#[test] fn precise_approved_cutoff(){
 let d=TempDir::new().unwrap();let a=TempDir::new().unwrap();let mut s=store(&d,&a);
 let raw=s.capture_transcript(&capture(1797970087251)).unwrap();assert_eq!(raw.capture_mode,CaptureMode::Raw);
 let active=s.capture_transcript(&capture(1797970087252)).unwrap();assert_eq!(active.capture_mode,CaptureMode::Active);
}
