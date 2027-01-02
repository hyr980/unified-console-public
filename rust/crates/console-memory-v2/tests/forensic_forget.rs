use console_memory_v2::{MemoryStore,SystemClock,ForgetAuthorization,CORE_FILE,TRANSCRIPT_FILE};
use console_memory_v2::lane4_legacy_migration::{migrate_legacy_sqlite,rollback_batch,MigrationPolicy};
use rusqlite::{params,Connection};
use sha2::{Digest,Sha256};
use std::{sync::Arc,path::{Path,PathBuf},fs};
use tempfile::TempDir;
const BODY:&str="SYNTH_FORENSIC_SECRET_A_OBJECT_867123";
const TX_BODY:&str="SYNTH_FORENSIC_SECRET_A_TX_867124";
const OTHER:&str="SYNTH_FORENSIC_KEEP_B_OBJECT_983234";
const OTHER_TX:&str="SYNTH_FORENSIC_KEEP_B_TX_983235";
const NOW:i64=1798790000000;
fn sha(text:&str)->String{Sha256::digest(text.as_bytes()).iter().map(|x|format!("{x:02x}")).collect()}
fn setup_source(path:&Path,body:&str,txbody:&str,ns:&str)->MigrationPolicy{
    let c=Connection::open(path).unwrap();c.execute_batch(include_str!("fixtures/legacy_migration/empty.sql")).unwrap();
    c.execute("INSERT INTO items(id,rel,title,category,summary,body,indexed_at,workspace_key,agent_key,scope,tier) VALUES(1,?1,?2,'rule',?3,?4,1790000000000,'ws','member','workspace','dynamic')",params![format!("{ns}/item"),format!("title_{body}"),format!("summary_{body}"),body]).unwrap();
    c.execute("INSERT INTO item_history(item_id,version,action,actor,reason,title,body,archived_at) VALUES(1,1,'update','member',?1,?2,?3,1790000002000)",params![format!("reason_{body}"),format!("old_title_{body}"),format!("old_body_{body}")]).unwrap();
    c.execute("INSERT INTO transcript_sessions(session_key,host,agent_id,session_id,workspace_key,created_at,updated_at) VALUES(?1,'codex','member',?1,'ws',1790000000000,1790000000000)",[ns]).unwrap();
    c.execute("INSERT INTO transcript_messages(id,session_key,host,agent_id,session_id,workspace_key,msg_seq,msg_uid,role,body,body_sha256,ts_ms,meta_json,ingested_at) VALUES(1,?1,'codex','member',?1,'ws',1,?1,'user',?2,?3,1797970087252,?4,1797970087253)",params![ns,txbody,sha(txbody),format!(r#"{{"secret":"{txbody}"}}"#)]).unwrap();
    let mut p=MigrationPolicy{source_db_label:ns.into(),migration_now_ms:NOW,legacy_item_lifecycle_evidence_ref:Some("synthetic lifecycle evidence".into()),..Default::default()};
    p.corrections.insert(("items".into(),"1".into()),(format!("corrected_{body}"),format!("corrected_reason_{body}")));
    p.correction_evidence_refs.insert(("items".into(),"1".into()),format!("evidence_{body}"));
    p
}
struct Rig{_tmp:TempDir,data:PathBuf,anchor:PathBuf,a:PathBuf,b:PathBuf,policy_a:MigrationPolicy,policy_b:MigrationPolicy}
impl Rig{
    fn new()->Self{
        let base=PathBuf::from(env!("CARGO_TARGET_TMPDIR"));fs::create_dir_all(&base).unwrap();
        let t=TempDir::new_in(&base).unwrap();let data=t.path().join("data");let anchor=t.path().join("anchor");let a=t.path().join("legacy-a.sqlite");let b=t.path().join("legacy-b.sqlite");
        let pa=setup_source(&a,BODY,TX_BODY,"legacy-a");let pb=setup_source(&b,OTHER,OTHER_TX,"legacy-b");
        Self{_tmp:t,data,anchor,a,b,policy_a:pa,policy_b:pb}
    }
    fn open(&self)->MemoryStore{MemoryStore::open_with_anchor(&self.data,&self.anchor,Arc::new(SystemClock)).unwrap()}
    fn id(s:&MemoryStore,db:&str,table:&str)->i64{s.core().query_row("SELECT new_internal_id FROM lane4_migration_dispositions WHERE source_db=?1 AND source_table=?2 AND old_id='1' AND active=1",params![db,table],|r|r.get(0)).unwrap()}
    fn import(&self,s:&mut MemoryStore){
        migrate_legacy_sqlite(s,&self.a,&self.policy_a).unwrap();migrate_legacy_sqlite(s,&self.b,&self.policy_b).unwrap();
    }
    fn check_bytes(&self,forbidden:&[&str],keep:&[&str]){
        for f in [CORE_FILE,TRANSCRIPT_FILE]{
            let mut bytes=Vec::new();
            for suffix in ["","-wal","-shm"]{let p=self.data.join(format!("{f}{suffix}"));if p.exists(){bytes.extend(fs::read(p).unwrap());}}
            for needle in forbidden{assert!(!bytes.windows(needle.len()).any(|w|w==needle.as_bytes()),"forbidden marker persisted in {f}");}
        }
        let core=fs::read(self.data.join(CORE_FILE)).unwrap();let tx=fs::read(self.data.join(TRANSCRIPT_FILE)).unwrap();
        for needle in keep{assert!(core.windows(needle.len()).chain(tx.windows(needle.len())).any(|w|w==needle.as_bytes()),"unrelated marker lost");}
    }
}
fn auth()->ForgetAuthorization{ForgetAuthorization{explicit:true,authorized_by:"synthetic owner".into()}}
#[test]
fn migrated_object_and_tx_forget_scrub_old_backup_and_namespace_isolation(){
    let r=Rig::new();let mut s=r.open();r.import(&mut s);
    let a=Rig::id(&s,"legacy-a","items");let at=Rig::id(&s,"legacy-a","transcript_messages");let b=Rig::id(&s,"legacy-b","items");let bt=Rig::id(&s,"legacy-b","transcript_messages");
    let saved_core=s.core().query_row("SELECT body_sha1 FROM lane4_migration_versions WHERE new_object_internal_id=?1",[a],|x|x.get::<_,String>(0)).unwrap();
    drop(s);
    let backup=r._tmp.path().join("old-backup");fs::create_dir(&backup).unwrap();
    for f in [CORE_FILE,TRANSCRIPT_FILE]{fs::copy(r.data.join(f),backup.join(f)).unwrap();}
    let mut s=r.open();
    s.forget_permanently(a,&auth()).unwrap();s.forget_transcript_permanently(at,&auth()).unwrap();
    assert!(s.get_object(a).unwrap().unwrap().body.is_none());assert!(s.get_transcript(at).unwrap().unwrap().body.is_none());
    assert!(s.get_object(b).unwrap().unwrap().body.unwrap().contains(OTHER));assert!(s.get_transcript(bt).unwrap().unwrap().body.unwrap().contains(OTHER_TX));
    let evidence:(String,String,String,String)=s.core().query_row("SELECT title,body,reason,body_sha1 FROM lane4_migration_versions WHERE new_object_internal_id=?1",[a],|x|Ok((x.get(0)?,x.get(1)?,x.get(2)?,x.get(3)?))).unwrap();
    assert_eq!(evidence,("[FORGOTTEN]".into(),"[FORGOTTEN]".into(),"[FORGOTTEN]".into(),saved_core.clone()));
    let meta:Option<String>=s.core().query_row("SELECT meta_json FROM lane4_tx_source_metadata WHERE transcript_internal_id=?1",[at],|x|x.get(0)).unwrap();assert!(meta.is_none());
    drop(s);r.check_bytes(&[BODY,TX_BODY],&[OTHER,OTHER_TX]);
    // Restore old data with newer independent anchor retained, not replace anchor.
    for f in [CORE_FILE,TRANSCRIPT_FILE]{fs::copy(backup.join(f),r.data.join(f)).unwrap();}
    let s=r.open(); assert!(s.get_object(a).unwrap().unwrap().body.is_none());assert!(s.get_transcript(at).unwrap().unwrap().body.is_none());drop(s);
    r.check_bytes(&[BODY,TX_BODY],&[OTHER,OTHER_TX]);
    // Simulate older binary that marked object forgotten but left forensic duplicates.
    let c=Connection::open(r.data.join(CORE_FILE)).unwrap();
    c.execute("UPDATE lane4_migration_versions SET body=?1 WHERE new_object_internal_id=?2",params![BODY,a]).unwrap();
    c.execute("UPDATE lane4_tx_source_metadata SET meta_json=?1 WHERE transcript_internal_id=?2",params![TX_BODY,at]).unwrap();
    drop(c);let s=r.open();drop(s);r.check_bytes(&[BODY,TX_BODY],&[OTHER,OTHER_TX]);
}
#[test]
fn forensic_fault_rolls_back_core_and_independent_tombstone_retries(){
    let r=Rig::new();let mut s=r.open();r.import(&mut s);
    let a=Rig::id(&s,"legacy-a","items");
    s.core().execute_batch("CREATE TRIGGER synthetic_forensic_fault BEFORE UPDATE ON lane4_migration_versions BEGIN SELECT RAISE(ABORT,'synthetic failure'); END").unwrap();
    assert!(s.forget_permanently(a,&auth()).is_err());
    // Core transaction must roll back all native writes. Independent tombstone
    // has already durably committed, so public reads mask even failed purge.
    let raw:Option<String>=s.core().query_row("SELECT body FROM content_objects WHERE internal_id=?1",[a],|x|x.get(0)).unwrap();
    assert!(raw.unwrap().contains(BODY));assert!(s.get_object(a).unwrap().unwrap().body.is_none());
    // Only anchor knows this forget after the fault, and same numeric ID in B is not blocked.
    assert!(migrate_legacy_sqlite(&mut s,&r.a,&r.policy_a).unwrap_err().to_string().contains("permanent forget"));
    migrate_legacy_sqlite(&mut s,&r.b,&r.policy_b).unwrap();
    s.core().execute_batch("DROP TRIGGER synthetic_forensic_fault").unwrap();drop(s);
    let s=r.open();assert!(s.get_object(a).unwrap().unwrap().body.is_none());drop(s);
    r.check_bytes(&[BODY],&[OTHER,OTHER_TX,TX_BODY]);
}

#[test]
fn forensic_scrub_follows_actual_retired_source_history_but_not_other_namespace(){
    let r=Rig::new();let mut s=r.open();
    let first=migrate_legacy_sqlite(&mut s,&r.a,&r.policy_a).unwrap();
    let old=Rig::id(&s,"legacy-a","items");
    rollback_batch(&mut s,first.batches[0].batch_id,"synthetic retire",NOW).unwrap();
    migrate_legacy_sqlite(&mut s,&r.a,&r.policy_a).unwrap();
    migrate_legacy_sqlite(&mut s,&r.b,&r.policy_b).unwrap();
    let active=Rig::id(&s,"legacy-a","items");assert_ne!(old,active);
    let old_body:String=s.core().query_row("SELECT body FROM lane4_migration_versions WHERE new_object_internal_id=?1 AND active=0",[old],|x|x.get(0)).unwrap();assert!(old_body.contains(BODY));
    s.forget_permanently(active,&auth()).unwrap();
    let forgotten:String=s.core().query_row("SELECT body FROM lane4_migration_versions WHERE new_object_internal_id=?1 AND active=0",[old],|x|x.get(0)).unwrap();assert_eq!(forgotten,"[FORGOTTEN]");
    let active_batch:i64=s.core().query_row("SELECT batch_id FROM lane4_migration_dispositions WHERE new_internal_id=?1 AND active=1",[active],|r|r.get(0)).unwrap();
    rollback_batch(&mut s,active_batch,"synthetic retire forgotten",NOW).unwrap();
    let active_count:i64=s.core().query_row("SELECT count(*) FROM lane4_migration_dispositions WHERE source_db='legacy-a' AND active=1",[],|r|r.get(0)).unwrap();assert_eq!(active_count,0);
    assert!(migrate_legacy_sqlite(&mut s,&r.a,&r.policy_a).unwrap_err().to_string().contains("permanent forget"));
    migrate_legacy_sqlite(&mut s,&r.b,&r.policy_b).unwrap();
    drop(s);r.check_bytes(&[BODY],&[OTHER,OTHER_TX,TX_BODY]);
}

#[test]
fn tx_forensic_fault_preserves_core_transaction_until_anchor_recovery(){
    let r=Rig::new();let mut s=r.open();r.import(&mut s);
    let id=Rig::id(&s,"legacy-a","transcript_messages");
    s.core().execute_batch("CREATE TRIGGER synthetic_tx_forensic_fault BEFORE UPDATE ON lane4_tx_source_metadata BEGIN SELECT RAISE(ABORT,'synthetic TX failure'); END").unwrap();
    assert!(s.forget_transcript_permanently(id,&auth()).is_err());
    let recorded:i64=s.core().query_row("SELECT count(*) FROM forget_records WHERE object_internal_id=?1",[id],|r|r.get(0)).unwrap();assert_eq!(recorded,0);
    let metadata:String=s.core().query_row("SELECT meta_json FROM lane4_tx_source_metadata WHERE transcript_internal_id=?1",[id],|r|r.get(0)).unwrap();assert!(metadata.contains(TX_BODY));
    assert!(s.get_transcript(id).unwrap().unwrap().body.is_none());
    s.core().execute_batch("DROP TRIGGER synthetic_tx_forensic_fault").unwrap();drop(s);
    let s=r.open();assert!(s.get_transcript(id).unwrap().unwrap().body.is_none());drop(s);
    r.check_bytes(&[TX_BODY],&[BODY,OTHER,OTHER_TX]);
}
