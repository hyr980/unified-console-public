// SPDX-License-Identifier: GPL-3.0-only
//! Isolated synthetic ledger snapshots. No production paths or configuration.
use console_memory_v2::{Clock,MemoryStore,Prefix,CORE_FILE,HIGHWATER_FILE,WITNESS_FILE,TRANSCRIPT_FILE};
use rusqlite::{Connection,params};
use std::{sync::Arc,path::{Path,PathBuf},time::Instant};
use tempfile::TempDir;
struct Fixed;
impl Clock for Fixed {fn now_ms(&self)->i64{1_798_770_907_000}}
struct Fixture {data:TempDir,anchor:TempDir,anchor_path:PathBuf,minute:String}
impl Fixture {
    fn new()->Self{
        let data=TempDir::new().unwrap();let anchor=TempDir::new().unwrap();
        let mut s=MemoryStore::open_with_anchor(data.path(),anchor.path(),Arc::new(Fixed)).unwrap();
        let first=s.allocate(Prefix::Tx).unwrap();
        assert_eq!(first.internal_id,1);
        let anchor_path=s.anchor_path().unwrap().into();drop(s);
        Self{data,anchor,anchor_path,minute:first.minute_key}
    }
    fn open(&self)->MemoryStore{MemoryStore::open_with_anchor(self.data.path(),self.anchor.path(),Arc::new(Fixed)).unwrap()}
    fn paths(&self)->Vec<(PathBuf,&'static str,&'static str,&'static str)>{
        vec![(self.data.path().join(HIGHWATER_FILE),"issued_ledger","minute_highwater","hwm_meta"),
        (self.data.path().join(WITNESS_FILE),"issued_ledger","minute_highwater","hwm_meta"),
        (self.anchor_path.clone(),"anchor_issued_ledger","anchor_minute_highwater","anchor_meta"),
        (self.data.path().join(CORE_FILE),"issued_ids","allocator_mirror","allocator_state")]
    }
    fn seed(&self,n:i64,limit:usize){
        for (path,ledger,minutes,meta) in self.paths().into_iter().take(limit){
            let mut c=Connection::open(path).unwrap();let tx=c.transaction().unwrap();
            tx.execute(&format!("WITH RECURSIVE numbers(i) AS (SELECT 2 UNION ALL SELECT i+1 FROM numbers WHERE i<?1)
              INSERT INTO {ledger}(internal_id,display_id,prefix,minute_key,seq,issued_at_ms)
              SELECT i,'TX-'||?2||'-'||printf('%03d',i),'TX',?2,i,?3 FROM numbers"),params![n,self.minute,Fixed.now_ms()]).unwrap();
            tx.execute(&format!("UPDATE {minutes} SET last_seq=?1 WHERE minute_key=?2"),params![n,self.minute]).unwrap();
            tx.execute(&format!("UPDATE {meta} SET next_internal_id=?1,issued_total=?2 WHERE id=1"),params![n+1,n]).unwrap();
            tx.commit().unwrap();
        }
    }
    fn assert_ledgers(&self,n:i64){
        let mut all=None;
        for (path,ledger,minutes,meta) in self.paths(){
            let c=Connection::open(path).unwrap();
            let count:i64=c.query_row(&format!("SELECT COUNT(*) FROM {ledger}"),[],|r|r.get(0)).unwrap();
            let floor:(i64,i64)=c.query_row(&format!("SELECT next_internal_id,issued_total FROM {meta} WHERE id=1"),[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
            assert_eq!(count,n);assert_eq!(floor,(n+1,n));
            assert_eq!(c.query_row(&format!("SELECT last_seq FROM {minutes} WHERE minute_key=?1"),[&self.minute],|r|r.get::<_,i64>(0)).unwrap(),n);
            let mut st=c.prepare(&format!("SELECT internal_id,display_id,prefix,minute_key,seq,issued_at_ms FROM {ledger} ORDER BY internal_id")).unwrap();
            let rows=st.query_map([],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,i64>(4)?,r.get::<_,i64>(5)?))).unwrap().collect::<Result<Vec<_>,_>>().unwrap();
            if let Some(ref previous)=all{assert_eq!(&rows,previous)}else{all=Some(rows)}
        }
    }
}
fn forbid_writes(path:&Path,tables:&[&str]){
    let c=Connection::open(path).unwrap();
    for table in tables{for op in ["INSERT","UPDATE","DELETE"]{
        let when=if op=="INSERT" && ["allocator_state","hwm_meta","anchor_meta"].contains(table){
            format!("WHEN NOT EXISTS(SELECT 1 FROM {table} WHERE id=NEW.id)")
        }else{String::new()};
        c.execute_batch(&format!("CREATE TRIGGER guard_{table}_{op} BEFORE {op} ON {table} {when} BEGIN SELECT RAISE(ABORT,'healthy reopen wrote {table} {op}'); END;")).unwrap();
    }}
}
fn permit_writes(path:&Path,tables:&[&str]){
    let c=Connection::open(path).unwrap();
    for table in tables{for op in ["INSERT","UPDATE","DELETE"]{c.execute_batch(&format!("DROP TRIGGER guard_{table}_{op}")).unwrap();}}
}
#[test]
fn hundred_thousand_populated_ids_reopen_exact_no_rewrites(){
    let f=Fixture::new();let n=100_000;f.seed(n,4);
    let txc=Connection::open(f.data.path().join(TRANSCRIPT_FILE)).unwrap();
    txc.execute("WITH RECURSIVE numbers(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM numbers WHERE i<?1)
        INSERT INTO transcript_entries(internal_id,display_id,body,created_at_ms,modified_at_ms,origin_classification,capture_mode)
        SELECT i,'TX-'||?2||'-'||printf('%03d',i),'synthetic-raw-'||i,?3,?3,'unknown_purpose','raw' FROM numbers",
        params![n,f.minute,Fixed.now_ms()]).unwrap();drop(txc);
    f.assert_ledgers(n);
    for (path,ledger,minutes,meta) in f.paths(){forbid_writes(&path,&[ledger,minutes,meta])}
    let before=Instant::now();let s=f.open();
    let elapsed=before.elapsed();println!("100k exact full ledger+raw TX reopen = {:.3}s",elapsed.as_secs_f64());
    assert!(!s.is_allocator_blocked());assert_eq!(s.transcript().query_row("SELECT COUNT(*) FROM transcript_entries",[],|r|r.get::<_,i64>(0)).unwrap(),n);
    drop(s);f.assert_ledgers(n);
    for(path,l,m,h) in f.paths(){permit_writes(&path,&[l,m,h])}
    let mut s=f.open();let next=s.allocate(Prefix::Tx).unwrap();assert_eq!(next.internal_id,n+1);assert_eq!(next.seq,(n+1) as u64);
    drop(s);f.assert_ledgers(n+1);
}
#[test]
fn hwm_only_crash_gap_and_witness_only_tail_repair_in_order(){
    for latest in [1,2,3] {
        let f=Fixture::new();f.seed(300,latest);
        let mut s=f.open();assert!(!s.is_allocator_blocked());
        drop(s);f.assert_ledgers(300);
        s=f.open();let next=s.allocate(Prefix::Tx).unwrap();assert_eq!(next.internal_id,301);assert_eq!(next.seq,301);
        drop(s);f.assert_ledgers(301);
    }
}
#[test]
fn conflicting_tuple_and_anchor_ahead_missing_witness_stop_allocator(){
    for (index,sql) in [(1,"UPDATE issued_ledger SET issued_at_ms=issued_at_ms+1 WHERE internal_id=1"),
                        (2,"UPDATE anchor_issued_ledger SET issued_at_ms=issued_at_ms+1 WHERE internal_id=1"),
                        (3,"UPDATE issued_ids SET issued_at_ms=issued_at_ms+1 WHERE internal_id=1"),
                        (1,"DELETE FROM issued_ledger WHERE internal_id=1; UPDATE hwm_meta SET issued_total=0 WHERE id=1"),
                        (0,"DELETE FROM issued_ledger WHERE internal_id=1"),
                        (1,"UPDATE hwm_meta SET issued_total=0 WHERE id=1")]{
        let f=Fixture::new();let path=f.paths()[index].0.clone();
        let c=Connection::open(path).unwrap();c.execute_batch(sql).unwrap();drop(c);
        let mut s=f.open();assert!(s.is_allocator_blocked(),"conflict should block: {index} {sql}");
        assert!(s.allocate(Prefix::Tx).is_err());
    }
}
#[test]
fn failed_batch_repair_is_atomic_and_resume_never_reuses(){
    let f=Fixture::new();f.seed(100,1);
    let path=f.data.path().join(WITNESS_FILE);
    let c=Connection::open(&path).unwrap();c.execute_batch("CREATE TRIGGER fail_mid BEFORE INSERT ON issued_ledger WHEN NEW.internal_id=50 BEGIN SELECT RAISE(ABORT,'injected failure'); END;").unwrap();drop(c);
    assert!(MemoryStore::open_with_anchor(f.data.path(),f.anchor.path(),Arc::new(Fixed)).is_err());
    let c=Connection::open(&path).unwrap();assert_eq!(c.query_row("SELECT COUNT(*) FROM issued_ledger",[],|r|r.get::<_,i64>(0)).unwrap(),1);
    c.execute_batch("DROP TRIGGER fail_mid").unwrap();drop(c);
    let mut s=f.open();assert_eq!(s.allocate(Prefix::Tx).unwrap().internal_id,101);drop(s);f.assert_ledgers(101);
}

#[test]
fn concurrent_reopen_and_allocations_do_not_false_block_or_reuse(){
    let f=Arc::new(Fixture::new());
    let writer=Arc::clone(&f);
    let j=std::thread::spawn(move||{
        let mut s=writer.open();
        for _ in 0..40 {s.allocate(Prefix::Tx).unwrap();}
    });
    for _ in 0..8 {
        let mut s=f.open();assert!(!s.is_allocator_blocked());s.allocate(Prefix::Tx).unwrap();
    }
    j.join().unwrap();f.assert_ledgers(49);
}
