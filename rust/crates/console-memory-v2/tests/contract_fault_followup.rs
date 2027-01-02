use std::sync::Arc;
use console_memory_v2::phase4::{RecallCurrentRequest, RecallTurnContext};
use console_memory_v2::recall_ext::RecallPolicy;
use console_memory_v2::{Clock, ForgetAuthorization, MemoryStore, Prefix, WriteContext};
use tempfile::TempDir;

const T: i64 = 1_798_770_907_000;

#[derive(Debug)]
struct FixedClock;
impl Clock for FixedClock {
    fn now_ms(&self) -> i64 { T }
}

fn store(d: &TempDir, a: &TempDir) -> MemoryStore {
    MemoryStore::open_with_anchor(d.path(), a.path(), Arc::new(FixedClock)).unwrap()
}

#[test]
fn dot_segment_windows_path_reuses_same_workspace_identity() {
    let d = TempDir::new().unwrap();
    let a = TempDir::new().unwrap();
    let mut s = store(&d, &a);
    let first = s.create_workspace("synthetic", r"D:\Synthetic\Project", "synthetic").unwrap();
    let second = s.create_workspace("synthetic", r"D:\Synthetic\.\Project\", "alt");
    assert!(second.is_err() || second.unwrap().internal_id == first.internal_id);
}

#[test]
fn caller_now_ms_cannot_expire_snapshot_before_service_clock() {
    let d = TempDir::new().unwrap();
    let a = TempDir::new().unwrap();
    let mut s = store(&d, &a);
    let ws = r"D:\synthetic\project";
    let id = s.create_object_in_scope(Prefix::Lt, "injected-version", "synthetic", ws, &WriteContext::default()).unwrap().objects[0].internal_id;
    let ctx = RecallTurnContext {
        host: "synthetic-host".into(),
        member: "synthetic".into(),
        workspace: ws.into(),
        session_id: "s".into(),
        turn_id: "t".into(),
    };
    let rec = s.record_injected_recall_turn(&ctx, &[id], Some(T + 60_000)).unwrap();
    let got = s.memory_recall_current(&RecallCurrentRequest {
        host: ctx.host,
        member: ctx.member,
        workspace: ctx.workspace,
        session_id: ctx.session_id,
        turn_id: Some(ctx.turn_id),
        recall_id: Some(rec.recall_id),
        items: None,
        now_ms: T + 60_001,
    }, &RecallPolicy::default()).unwrap();
    assert_eq!(got.items.len(), 1);
    assert_eq!(got.items[0].body, "injected-version");
}

#[test]
fn forgotten_injected_snapshot_is_not_returned_after_edit_protection() {
    let d = TempDir::new().unwrap();
    let a = TempDir::new().unwrap();
    let mut s = store(&d, &a);
    let ws = r"D:\synthetic\project";
    let id = s.create_object_in_scope(Prefix::Lt, "injected-version", "synthetic", ws, &WriteContext::default()).unwrap().objects[0].internal_id;
    let ctx = RecallTurnContext {
        host: "synthetic-host".into(),
        member: "synthetic".into(),
        workspace: ws.into(),
        session_id: "s".into(),
        turn_id: "t".into(),
    };
    let rec = s.record_injected_recall_turn(&ctx, &[id], None).unwrap();
    s.forget_permanently(id, &ForgetAuthorization { explicit: true, authorized_by: "synthetic".into() }).unwrap();
    let got = s.memory_recall_current(&RecallCurrentRequest {
        host: ctx.host,
        member: ctx.member,
        workspace: ctx.workspace,
        session_id: ctx.session_id,
        turn_id: Some(ctx.turn_id),
        recall_id: Some(rec.recall_id),
        items: None,
        now_ms: T,
    }, &RecallPolicy::default()).unwrap();
    assert!(got.items.iter().all(|item| item.internal_id != id));
}
