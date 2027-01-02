// SPDX-License-Identifier: GPL-3.0-only
//! R2 #7 synthetic handover regression tests. No real host is contacted.
use console_memory_v2::lane2_auto_handover::*;
use console_memory_v2::lane2_workspace_chain as wc;
use console_memory_v2::{MemoryError, MemoryStore, SystemClock};
use std::sync::Arc;
use tempfile::TempDir;

const T: i64 = 1_800_000_000_000;

struct Fixture {
    _dir: TempDir,
    store: MemoryStore,
    req: BeginAutoHandoverRequest,
    other_ws: i64,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let mut store = MemoryStore::open_with_anchor(
            dir.path().join("data"),
            dir.path().join("anchor"),
            Arc::new(SystemClock),
        )
        .unwrap();
        wc::init_lane2_workspace_chain(&mut store).unwrap();
        init_lane2_auto_handover(&mut store).unwrap();
        let p = dir.path().join("ws-a");
        let q = dir.path().join("ws-b");
        std::fs::create_dir_all(&p).unwrap();
        std::fs::create_dir_all(&q).unwrap();
        let a = store.create_workspace("alice", p.to_str().unwrap(), "A").unwrap();
        let b = store.create_workspace("bob", q.to_str().unwrap(), "B").unwrap();
        store.add_workspace_member("alice", a.internal_id, "bob").unwrap();
        let h = store
            .publish_handover("alice", p.to_str().unwrap(), "synthetic handover")
            .unwrap();
        let req = BeginAutoHandoverRequest {
            transition_id: "tr-synthetic".into(),
            host: "synthetic-host".into(),
            member: "alice".into(),
            purpose: "conversation".into(),
            workspace_id: a.internal_id,
            handover_internal_id: h.internal_id,
            handover_version_no: None,
            capabilities: HostHandoverCapabilities {
                supports_auto_session_switch: true,
                supports_direct_body_delivery: true,
                supports_delivery_ack: true,
                protocol_tag: "synthetic-protocol".into(),
                source_identity: "synthetic-source".into(),
            },
            now_ms: T,
        };
        Self {
            _dir: dir,
            store,
            req,
            other_ws: b.internal_id,
        }
    }

    fn bind_old(&mut self) {
        set_host_session_binding(
            &mut self.store,
            "synthetic-host",
            "alice",
            "conversation",
            Some(self.req.workspace_id),
            "old-session",
            T,
        )
        .unwrap();
    }

    fn dispatch(&mut self) -> NewSessionReceiptAck {
        let out = begin_auto_handover(&mut self.store, &self.req).unwrap();
        record_new_session_dispatch(
            &mut self.store,
            &self.req.transition_id,
            "target-session",
            T + 1,
        )
        .unwrap();
        NewSessionReceiptAck {
            transition_id: self.req.transition_id.clone(),
            new_host_session_id: "target-session".into(),
            handover_display_id: out.transition.handover_display_id,
            handover_version_no: out.transition.handover_version_no,
            protocol_tag: "synthetic-protocol".into(),
            source_identity: "synthetic-source".into(),
        }
    }

    fn active(&self) -> String {
        get_host_session_binding(&self.store, "synthetic-host", "alice", "conversation")
            .unwrap()
            .unwrap()
            .active_host_session_id
    }

    fn assert_not_rebound(&self) {
        assert_eq!(self.active(), "old-session");
        assert_eq!(
            get_handover_transition(&self.store, &self.req.transition_id)
                .unwrap()
                .unwrap()
                .state,
            HandoverTransitionState::Dispatched
        );
    }
}

#[test]
fn r2_handover_confirmation_preserves_existing_target_workspace() {
    let mut f = Fixture::new();
    f.bind_old();
    let other = f.other_ws;
    wc::bind_session_workspace(
        &mut f.store, "bob", "synthetic-host", "target-session", other, T,
    )
    .unwrap();
    let ack = f.dispatch();
    let result = confirm_new_session_receipt_and_rebind(&mut f.store, &ack, T + 2);
    assert!(matches!(result, Err(MemoryError::Conflict(_))), "{result:?}");
    f.assert_not_rebound();
    let workspace: i64 = f
        .store
        .core()
        .query_row(
            "SELECT workspace_id FROM lane2_session_workspace_bindings
             WHERE host='synthetic-host' AND session_id='target-session'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(workspace, other);
}

#[test]
fn r2_handover_confirmation_rejects_another_members_active_session() {
    let mut f = Fixture::new();
    f.bind_old();
    let ws = f.req.workspace_id;
    set_host_session_binding(
        &mut f.store, "synthetic-host", "bob", "conversation", Some(ws), "target-session", T,
    )
    .unwrap();
    let ack = f.dispatch();
    let result = confirm_new_session_receipt_and_rebind(&mut f.store, &ack, T + 2);
    assert!(matches!(result, Err(MemoryError::Conflict(_))), "{result:?}");
    f.assert_not_rebound();
    assert_eq!(
        get_host_session_binding(&f.store, "synthetic-host", "bob", "conversation")
            .unwrap()
            .unwrap()
            .active_host_session_id,
        "target-session"
    );
}

#[test]
fn r2_handover_confirmation_accepts_prebound_same_workspace() {
    let mut f = Fixture::new();
    f.bind_old();
    let ws = f.req.workspace_id;
    wc::bind_session_workspace(
        &mut f.store, "alice", "synthetic-host", "target-session", ws, T,
    )
    .unwrap();
    let ack = f.dispatch();
    let rebound = confirm_new_session_receipt_and_rebind(&mut f.store, &ack, T + 2).unwrap();
    assert_eq!(rebound.state, HandoverTransitionState::Rebound);
    assert_eq!(f.active(), "target-session");
}

#[test]
fn r2_handover_dispatch_and_failure_report_unapplied_transitions() {
    let mut f = Fixture::new();
    f.bind_old();
    begin_auto_handover(&mut f.store, &f.req).unwrap();
    // Emulate a state update that does not apply, as when another connection wins the race.
    f.store
        .core()
        .execute_batch(
            "CREATE TEMP TRIGGER ignore_dispatch BEFORE UPDATE ON lane2_session_handover_transitions
             BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
    let result =
        record_new_session_dispatch(&mut f.store, "tr-synthetic", "target-session", T + 1);
    assert!(matches!(result, Err(MemoryError::Conflict(_))), "{result:?}");
    f.store
        .core()
        .execute_batch("DROP TRIGGER ignore_dispatch;")
        .unwrap();

    record_new_session_dispatch(&mut f.store, "tr-synthetic", "target-session", T + 2).unwrap();
    // Simulate a concurrent confirmation completing before the failure update is written.
    f.store
        .core()
        .execute_batch(
            "CREATE TEMP TRIGGER confirm_before_failure
             BEFORE UPDATE OF failure_reason ON lane2_session_handover_transitions
             WHEN OLD.state = 'dispatched' AND NEW.state = 'failed_kept_old'
             BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
    let result = fail_handover_transition(&mut f.store, "tr-synthetic", "late failure", T + 3);
    assert!(matches!(result, Err(MemoryError::Conflict(_))), "{result:?}");
    f.assert_not_rebound();
}

#[test]
fn r2_handover_rejects_target_same_workspace_if_bound_by_other_member(){
    let mut f=Fixture::new();f.bind_old();let w=f.req.workspace_id;
    wc::bind_session_workspace(&mut f.store,"bob","synthetic-host","target-session",w,T).unwrap();
    let ack=f.dispatch();
    assert!(matches!(confirm_new_session_receipt_and_rebind(&mut f.store,&ack,T+2),Err(MemoryError::Conflict(_))));
    f.assert_not_rebound();
    let bound_by:String=f.store.core().query_row("SELECT bound_by FROM lane2_session_workspace_bindings WHERE host='synthetic-host' AND session_id='target-session'",[],|r|r.get(0)).unwrap();
    assert_eq!(bound_by,"bob");
}

#[test]
fn r2_handover_confirmation_is_atomic_if_transition_update_ignored(){
    let mut f=Fixture::new();f.bind_old();let ack=f.dispatch();
    f.store.core().execute_batch("CREATE TEMP TRIGGER ignore_confirm BEFORE UPDATE OF confirmed_at_ms ON lane2_session_handover_transitions BEGIN SELECT RAISE(IGNORE); END;").unwrap();
    assert!(matches!(confirm_new_session_receipt_and_rebind(&mut f.store,&ack,T+2),Err(MemoryError::Conflict(_))));
    f.assert_not_rebound();
    let exists:bool=f.store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane2_session_workspace_bindings WHERE host='synthetic-host' AND session_id='target-session')",[],|r|r.get(0)).unwrap();
    assert!(!exists,"failed confirmation must roll back target binding");
    f.store.core().execute_batch("DROP TRIGGER ignore_confirm;").unwrap();
    let result=confirm_new_session_receipt_and_rebind(&mut f.store,&ack,T+3).unwrap();
    assert_eq!(result.state,HandoverTransitionState::Rebound);
    assert!(matches!(fail_handover_transition(&mut f.store,"tr-synthetic","late",T+4),Err(MemoryError::Conflict(_))));
    assert_eq!(f.active(),"target-session");
    assert_eq!(get_handover_transition(&f.store,"tr-synthetic").unwrap().unwrap().state,HandoverTransitionState::Rebound);
}

#[test]
fn r2_handover_old_workspace_or_session_change_refuses_dispatch(){
    let mut f=Fixture::new();f.bind_old();
    begin_auto_handover(&mut f.store,&f.req).unwrap();
    set_host_session_binding(&mut f.store,"synthetic-host","alice","conversation",Some(f.other_ws),"old-session",T+1).unwrap();
    assert!(matches!(record_new_session_dispatch(&mut f.store,"tr-synthetic","target-session",T+2),Err(MemoryError::Conflict(_))));
    assert_eq!(get_handover_transition(&f.store,"tr-synthetic").unwrap().unwrap().state,HandoverTransitionState::PendingDispatch);
}
