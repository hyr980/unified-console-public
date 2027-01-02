use std::sync::Arc;
use console_memory_v2::phase4::RecallTurnContext;
use console_memory_v2::{Clock, ForgetAuthorization, MemoryStore, Prefix, WriteContext};
use tempfile::TempDir;

#[derive(Debug)]
struct FixedClock;
impl Clock for FixedClock {
    fn now_ms(&self) -> i64 { 1_798_770_907_000 }
}

fn contains(path: &std::path::Path, marker: &str) -> bool {
    if !path.exists() { return false; }
    let bytes = std::fs::read(path).unwrap();
    bytes.windows(marker.len()).any(|w| w == marker.as_bytes())
}

#[test]
fn legacy_runtime_body_copy_is_removed_from_db_and_wal_after_forget_sync() {
    let d = TempDir::new().unwrap();
    let a = TempDir::new().unwrap();
    let mut s = MemoryStore::open_with_anchor(d.path(), a.path(), Arc::new(FixedClock)).unwrap();
    let ws = "D:\\synthetic\\project";
    let marker = "synthetic-legacy-runtime-body-residue";
    let id = s.create_object_in_scope(Prefix::Lt, marker, "synthetic", ws, &WriteContext::default()).unwrap().objects[0].internal_id;
    s.record_injected_recall_turn(&RecallTurnContext {
        host: "synthetic-host".into(),
        member: "synthetic".into(),
        workspace: ws.into(),
        session_id: "s".into(),
        turn_id: "t".into(),
    }, &[id], Some(1_798_770_967_000)).unwrap();
    s.runtime().execute(
        "UPDATE runtime_recall_turn_items SET recorded_body=?1 WHERE object_internal_id=?2",
        rusqlite::params![marker, id],
    ).unwrap();
    let before: i64 = s.runtime().query_row(
        "SELECT count(*) FROM runtime_recall_turn_items WHERE recorded_body=?1",
        [marker],
        |r| r.get(0),
    ).unwrap();
    assert_eq!(before, 1);
    s.forget_permanently(id, &ForgetAuthorization { explicit: true, authorized_by: "synthetic-owner".into() }).unwrap();
    s.sync_tombstones().unwrap();
    let n: i64 = s.runtime().query_row(
        "SELECT count(*) FROM runtime_recall_turn_items WHERE recorded_body=?1",
        [marker],
        |r| r.get(0),
    ).unwrap();
    assert_eq!(n, 0, "legacy runtime body copy remains");
    let db = d.path().join("runtime.db");
    let wal = d.path().join("runtime.db-wal");
    assert!(!contains(&db, marker), "runtime.db still contains forgotten body");
    assert!(!contains(&wal, marker), "runtime WAL still contains forgotten body");
}
