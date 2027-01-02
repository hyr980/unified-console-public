use console_memory_v2::{MemoryStore,SystemClock,lane4_legacy_migration::init_lane4_migration_tables};
use rusqlite::params;
use std::sync::Arc;
use std::time::Instant;
use tempfile::TempDir;

const INDEX:&str="idx_lane4_read_projection_target_kind_state";
const SQL:&str="SELECT EXISTS(SELECT 1 FROM lane4_read_projection WHERE target_internal_id=?1 AND projection_kind=?2 AND state<>'materialized') AND NOT EXISTS(SELECT 1 FROM lane4_read_projection WHERE target_internal_id=?1 AND projection_kind=?2 AND state='materialized')";
fn open(data:&TempDir,anchor:&TempDir)->MemoryStore{
    MemoryStore::open_with_anchor(data.path(),anchor.path(),Arc::new(SystemClock)).unwrap()
}
fn plan(s:&MemoryStore)->String{
    let mut p=s.core().prepare(&format!("EXPLAIN QUERY PLAN {SQL}")).unwrap();
    p.query_map(params![1,"scope"],|r|r.get::<_,String>(3)).unwrap()
        .collect::<Result<Vec<_>,_>>().unwrap().join(" | ")
}
fn indexed(s:&MemoryStore)->bool{
    s.core().query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name=?1)",[INDEX],|r|r.get(0)).unwrap()
}
fn checks(s:&MemoryStore)->Vec<bool>{
    let mut q=s.core().prepare(SQL).unwrap();
    (1..=3371).flat_map(|i|["scope","thermal"].map(move|k|(i,k)))
        .map(|(i,k)|q.query_row(params![i,k],|r|r.get::<_,bool>(0)).unwrap()).collect()
}
#[test]
fn migrated_projection_index_is_additive_and_idempotent_with_exact_scope_thermal_results(){
    let data=TempDir::new().unwrap();let anchor=TempDir::new().unwrap();
    let s=open(&data,&anchor);
    assert!(!indexed(&s),"fresh core must not create the migration ledger");
    init_lane4_migration_tables(&s).unwrap();assert!(indexed(&s),"fresh offline migration has index");
    s.core().execute_batch(&format!("DROP INDEX {INDEX};BEGIN;
        WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<3371)
        INSERT INTO lane4_read_projection SELECT 'mem','items',CAST(i AS TEXT),'scope',i,CASE WHEN i%673=0 THEN 'gap' ELSE 'materialized' END,'' FROM n;
        WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<3371)
        INSERT INTO lane4_read_projection SELECT 'mem','items',CAST(i AS TEXT),'thermal',i,CASE WHEN i%17=0 THEN 'gap' ELSE 'materialized' END,'' FROM n;
        WITH RECURSIVE n(i) AS (SELECT 43 UNION ALL SELECT i+43 FROM n WHERE i+43<=3371)
        INSERT INTO lane4_read_projection SELECT 'mem','items-old',CAST(i AS TEXT),'scope',i,'gap','retained conflict' FROM n;
        WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<25585)
        INSERT INTO lane4_read_projection SELECT 'tx','transcript_messages',CAST(i AS TEXT),'formal_capture',i+100000,'materialized','' FROM n;
        COMMIT;")).unwrap();
    let before_plan=plan(&s);assert!(before_plan.contains("SCAN lane4_read_projection")&&!before_plan.contains(INDEX));
    let t=Instant::now();let before=checks(&s);let old_ms=t.elapsed().as_millis();assert_eq!(before.len(),6742);
    assert_eq!(before.iter().filter(|x|**x).count(),203);
    let n:i64=s.core().query_row("SELECT COUNT(*) FROM lane4_read_projection",[],|r|r.get(0)).unwrap();assert_eq!(n,32405);
    drop(s);
    let t=Instant::now();let s=open(&data,&anchor);let reopen_ms=t.elapsed().as_millis();
    assert!(indexed(&s));let after_plan=plan(&s);
    assert!(after_plan.contains(INDEX)&&after_plan.contains("SEARCH")&&!after_plan.contains("SCAN lane4_read_projection"),"{after_plan}");
    let t=Instant::now();let after=checks(&s);let new_ms=t.elapsed().as_millis();
    assert_eq!(before,after);assert_eq!(s.core().query_row("SELECT COUNT(*) FROM lane4_read_projection",[],|r|r.get::<_,i64>(0)).unwrap(),n);
    println!("before plan={before_plan}; after plan={after_plan}; rows={n}, 6742 exact checks old={old_ms}ms new={new_ms}ms, actual reopen={reopen_ms}ms");
    drop(s);let s=open(&data,&anchor);assert_eq!(checks(&s),after);
    assert_eq!(s.core().query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name=?1",[INDEX],|r|r.get::<_,i64>(0)).unwrap(),1);
}
