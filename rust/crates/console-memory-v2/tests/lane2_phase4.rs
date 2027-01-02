// SPDX-License-Identifier: GPL-3.0-only
//! Lane 2 合成测试：严格按 R2 #160 契约验证工作区绝对路径/稳定ID/搬迁/复制防串库、
//! 工作交接按成员互读最新全文（无私人交接、不授私人原话/情景权限）、
//! memory_recall_current 本轮注入全文展开（不重搜、1-based、recallId 消歧、零命中不复用、撤权/遗忘过滤、主动展开同轮计热一次）。

use std::sync::{
    atomic::{AtomicI64, Ordering},
    Arc,
};

use console_memory_v2::phase4::{RecallCurrentRequest, RecallTurnContext};
use console_memory_v2::recall_ext::RecallPolicy;
use console_memory_v2::{Clock, ForgetAuthorization, MemoryError, MemoryStore, Prefix, WriteContext};
use tempfile::TempDir;

const T0: i64 = 1_767_225_600_000;

struct TestClock(AtomicI64);
impl TestClock {
    fn new(ms: i64) -> Arc<Self> {
        Arc::new(Self(AtomicI64::new(ms)))
    }
    fn advance(&self, ms: i64) -> i64 {
        self.0.fetch_add(ms, Ordering::SeqCst) + ms
    }
}
impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

fn open_store() -> (TempDir, TempDir, Arc<TestClock>, MemoryStore) {
    let root = TempDir::new().unwrap();
    let anchor = TempDir::new().unwrap();
    let clock = TestClock::new(T0);
    let store = MemoryStore::open_with_anchor(root.path(), anchor.path(), clock.clone()).unwrap();
    (root, anchor, clock, store)
}

#[test]
fn workspace_requires_abs_path_relocates_stably_clones_new_and_prevents_old_path_reuse_pollution() {
    let (_r, _a, _c, mut store) = open_store();

    // 拒绝相对路径
    assert!(store.create_workspace("alice", "relative/path", "Bad").is_err());

    // 绝对路径注册，不向用户目录塞文件
    let ws1 = store
        .create_workspace("alice", "D:\\projects\\garden-alpha", "Garden Alpha")
        .unwrap();
    assert!(ws1.display_id.starts_with("WS-"));
    assert_eq!(ws1.abs_path, "D:\\projects\\garden-alpha");
    assert_eq!(ws1.display_name, "Garden Alpha");

    // 显示名可改，ID 和路径不变
    let renamed = store.rename_workspace("alice", ws1.internal_id, "共在之境").unwrap();
    assert_eq!(renamed.internal_id, ws1.internal_id);
    assert_eq!(renamed.display_id, ws1.display_id);
    assert_eq!(renamed.abs_path, ws1.abs_path);
    assert_eq!(renamed.display_name, "共在之境");

    // 显式搬迁：保留稳定 WS 身份
    let moved = store
        .relocate_workspace("alice", ws1.internal_id, "E:\\moved\\garden-alpha")
        .unwrap();
    assert_eq!(moved.internal_id, ws1.internal_id);
    assert_eq!(moved.display_id, ws1.display_id);
    assert_eq!(moved.abs_path, "E:\\moved\\garden-alpha");

    // 旧路径复用：必须分配全新 WS ID，绝不串回已搬迁的 ws1
    let reused = store
        .create_workspace("alice", "D:\\projects\\garden-alpha", "New Project At Old Path")
        .unwrap();
    assert_ne!(reused.internal_id, ws1.internal_id);
    assert_ne!(reused.display_id, ws1.display_id);

    // 复制工作区默认新工作区 ID
    let cloned = store
        .clone_workspace_as_new("alice", ws1.internal_id, "E:\\moved\\garden-copy", "Garden Copy")
        .unwrap();
    assert_ne!(cloned.internal_id, ws1.internal_id);
    assert_ne!(cloned.display_id, ws1.display_id);
}

#[test]
fn handover_read_supports_cross_member_latest_full_text_without_private_grant() {
    let (_r, _a, clock, mut store) = open_store();
    let ws = store
        .create_workspace("alice", "D:\\projects\\uc", "UC")
        .unwrap();
    store.add_workspace_member("alice", ws.internal_id, "bob").unwrap();
    store.select_workspace("alice", ws.internal_id).unwrap();
    store.select_workspace("bob", ws.internal_id).unwrap();

    let h1 = store
        .publish_handover("alice", "D:\\projects\\uc", "交接 v1：完成 schema 设计")
        .unwrap();
    clock.advance(5_000);
    let h2 = store
        .publish_handover("alice", "D:\\projects\\uc", "交接 v2：完成 R2 契约对齐")
        .unwrap();
    assert_ne!(h1.internal_id, h2.internal_id);

    // 自己默认读自己和当前工作区的最新有效全文
    let self_read = store.handover_read("alice", None, None).unwrap();
    assert_eq!(self_read.display_id, h2.display_id);
    assert_eq!(self_read.body, "交接 v2：完成 R2 契约对齐");

    // 其他成员按成员卡 ID 与绝对路径直接互读最新工作交接全文（无需接受/私人交接流程）
    let cross_read = store
        .handover_read("bob", Some("alice"), Some("D:\\projects\\uc"))
        .unwrap();
    assert_eq!(cross_read.display_id, h2.display_id);
    assert_eq!(cross_read.body, "交接 v2：完成 R2 契约对齐");

    // 工作交接互读绝不授予 alice 的私人情景（EP）访问权
    let ep = store
        .create_object_in_scope(
            Prefix::Ep,
            "alice 私人情景",
            "alice",
            "D:\\projects\\uc",
            &WriteContext::default(),
        )
        .unwrap();
    let bob_hits = store
        .recall(&console_memory_v2::RecallQuery {
            member: "bob".into(),
            workspace: Some("D:\\projects\\uc".into()),
            text: Some("私人情景".into()),
            include_cold: true,
            limit: 10,
        })
        .unwrap();
    assert!(bob_hits.iter().all(|x| x.internal_id != ep.objects[0].internal_id));
}

#[test]
fn memory_recall_current_reads_injected_snapshot_1_based_isolated_and_heats_once() {
    let (_r, _a, clock, mut store) = open_store();
    let p = RecallPolicy::default();
    let ws = "D:\\projects\\uc";
    let m1 = store
        .create_object_in_scope(Prefix::Lt, "第一条注入记忆全文", "alice", ws, &WriteContext::default())
        .unwrap()
        .objects[0]
        .internal_id;
    let m2 = store
        .create_object_in_scope(Prefix::Lt, "第二条注入记忆全文", "alice", ws, &WriteContext::default())
        .unwrap()
        .objects[0]
        .internal_id;
    let m3 = store
        .create_object_in_scope(Prefix::Lt, "第三条注入记忆全文", "alice", ws, &WriteContext::default())
        .unwrap()
        .objects[0]
        .internal_id;
    // 未注入的库内记忆（验证绝不重搜库）
    let _uninjected = store
        .create_object_in_scope(Prefix::Lt, "未注入记忆不应该出现", "alice", ws, &WriteContext::default())
        .unwrap();
    store.set_heat(m1, 0.40).unwrap();
    store.set_heat(m2, 0.40).unwrap();
    store.set_heat(m3, 0.40).unwrap();

    // 记录轮次 t1 的实际注入（被动注入不加热！）
    let ctx1 = RecallTurnContext {
        host: "codex".into(),
        member: "alice".into(),
        workspace: ws.into(),
        session_id: "sess-a".into(),
        turn_id: "turn-1".into(),
    };
    let rec1 = store
        .record_injected_recall_turn(&ctx1, &[m1, m2, m3], Some(T0 + 60_000))
        .unwrap();
    assert!((store.get_object(m1).unwrap().unwrap().heat - 0.40).abs() < 1e-6);

    // items: [1, 3] 1-based 展开，且主动展开同轮同条计热一次
    let res1 = store
        .memory_recall_current(
            &RecallCurrentRequest {
                host: "codex".into(),
                member: "alice".into(),
                workspace: ws.into(),
                session_id: "sess-a".into(),
                turn_id: Some("turn-1".into()),
                recall_id: None,
                items: Some(vec![1, 3]),
                now_ms: T0 + 1_000,
            },
            &p,
        )
        .unwrap();
    assert_eq!(res1.items.len(), 2);
    assert_eq!(res1.items[0].index, 1);
    assert_eq!(res1.items[0].internal_id, m1);
    assert!(res1.items[0].heated_this_call);
    assert_eq!(res1.items[1].index, 3);
    assert_eq!(res1.items[1].internal_id, m3);
    assert!(res1.items[1].heated_this_call);
    let heat_after_first = res1.items[0].heat;
    assert!(heat_after_first > 0.40);

    // 同轮再次用 recallId 消歧展开第 1 条：不重复加热！
    let res1_again = store
        .memory_recall_current(
            &RecallCurrentRequest {
                host: "codex".into(),
                member: "alice".into(),
                workspace: ws.into(),
                session_id: "sess-a".into(),
                turn_id: None,
                recall_id: Some(rec1.recall_id.clone()),
                items: Some(vec![1]),
                now_ms: T0 + 2_000,
            },
            &p,
        )
        .unwrap();
    assert!(!res1_again.items[0].heated_this_call);
    assert!((res1_again.items[0].heat - heat_after_first).abs() < 1e-6);

    // 0-based 序号必须报错
    assert!(store
        .memory_recall_current(
            &RecallCurrentRequest {
                host: "codex".into(),
                member: "alice".into(),
                workspace: ws.into(),
                session_id: "sess-a".into(),
                turn_id: Some("turn-1".into()),
                recall_id: None,
                items: Some(vec![0]),
                now_ms: T0 + 2_000,
            },
            &p,
        )
        .is_err());

    // 轮次 t2 零命中：返回空，绝不沿用 t1！
    let ctx2 = RecallTurnContext {
        turn_id: "turn-2".into(),
        ..ctx1.clone()
    };
    let _rec2 = store.record_injected_recall_turn(&ctx2, &[], None).unwrap();
    let res2 = store
        .memory_recall_current(
            &RecallCurrentRequest {
                host: "codex".into(),
                member: "alice".into(),
                workspace: ws.into(),
                session_id: "sess-a".into(),
                turn_id: Some("turn-2".into()),
                recall_id: None,
                items: None,
                now_ms: T0 + 3_000,
            },
            &p,
        )
        .unwrap();
    assert!(res2.items.is_empty());

    // 歧义（既无 turn_id 也无 recall_id）拒绝；跨成员用他人 recallId 拒绝
    assert!(store
        .memory_recall_current(
            &RecallCurrentRequest {
                host: "codex".into(),
                member: "alice".into(),
                workspace: ws.into(),
                session_id: "sess-a".into(),
                turn_id: None,
                recall_id: None,
                items: None,
                now_ms: T0 + 3_000,
            },
            &p,
        )
        .is_err());
    let cross_err = store
        .memory_recall_current(
            &RecallCurrentRequest {
                host: "codex".into(),
                member: "bob".into(),
                workspace: ws.into(),
                session_id: "sess-a".into(),
                turn_id: None,
                recall_id: Some(rec1.recall_id.clone()),
                items: None,
                now_ms: T0 + 3_000,
            },
            &p,
        )
        .unwrap_err();
    assert!(matches!(cross_err, MemoryError::Forbidden(_)));

    // 彻底遗忘 m2 后再展开 t1：m2 绝不泄露
    store
        .forget_permanently(
            m2,
            &ForgetAuthorization {
                explicit: true,
                authorized_by: "alice".into(),
            },
        )
        .unwrap();
    let after_forget = store
        .memory_recall_current(
            &RecallCurrentRequest {
                host: "codex".into(),
                member: "alice".into(),
                workspace: ws.into(),
                session_id: "sess-a".into(),
                turn_id: None,
                recall_id: Some(rec1.recall_id.clone()),
                items: None,
                now_ms: T0 + 4_000,
            },
            &p,
        )
        .unwrap();
    assert!(after_forget.items.iter().all(|x| x.internal_id != m2));
    assert_eq!(after_forget.filtered_unavailable, 1);

    // 过期由服务时钟判断，调用方传入的 now_ms 不能把未过期快照判成过期。
    clock.advance(60_001);
    let exp_err = store
        .memory_recall_current(
            &RecallCurrentRequest {
                host: "codex".into(),
                member: "alice".into(),
                workspace: ws.into(),
                session_id: "sess-a".into(),
                turn_id: None,
                recall_id: Some(rec1.recall_id),
                items: None,
                now_ms: T0 + 60_001,
            },
            &p,
        )
        .unwrap_err();
    assert!(matches!(exp_err, MemoryError::Conflict(_)));
}

// 整合前 lane2 的 11 项测试，按 R2 #160 调整接口；维护类断言全部保留。
mod restored_lane2 {
use console_memory_v2::phase4::*;
use console_memory_v2::recall_ext::RecallPolicy;
use console_memory_v2::*;
use std::sync::Arc;
use tempfile::TempDir;

struct F {
    s: Option<MemoryStore>,
    d: TempDir,
    a: TempDir,
}
impl F {
    fn new() -> Self {
        let d = TempDir::new().unwrap();
        let a = TempDir::new().unwrap();
        let mut s =
            MemoryStore::open_with_anchor(d.path(), a.path(), Arc::new(SystemClock)).unwrap();
        s.init_phase4().unwrap();
        Self { s: Some(s), d, a }
    }
    fn s(&mut self) -> &mut MemoryStore {
        self.s.as_mut().unwrap()
    }
    fn re(&mut self) {
        self.s.take();
        let mut s =
            MemoryStore::open_with_anchor(self.d.path(), self.a.path(), Arc::new(SystemClock))
                .unwrap();
        s.init_phase4().unwrap();
        self.s = Some(s);
    }
    fn ws(&mut self, name: &str) -> i64 {
        let s = self.s();
        let w = s
            .create_workspace("alice", &format!("/synthetic/{name}"), name)
            .unwrap();
        s.add_workspace_member("alice", w.internal_id, "bob")
            .unwrap();
        s.add_workspace_member("alice", w.internal_id, "carol")
            .unwrap();
        s.select_workspace("alice", w.internal_id).unwrap();
        s.select_workspace("bob", w.internal_id).unwrap();
        w.internal_id
    }
}
fn forget() -> ForgetAuthorization {
    ForgetAuthorization {
        explicit: true,
        authorized_by: "synthetic-owner".into(),
    }
}
fn mem(s: &mut MemoryStore, w: i64, p: Prefix, b: &str) -> CurrentMemory {
    s.create_workspace_memory("alice", w, p, b).unwrap()
}
fn apply(
    s: &mut MemoryStore,
    w: i64,
    id: i64,
    action: MaintenanceAction,
) -> Result<MaintenanceOutcome> {
    let rev = s.get_object(id)?.unwrap().content_revision;
    s.maintain_memory(
        "alice",
        &MaintenanceRequest {
            workspace_internal_id: w,
            object_internal_id: id,
            expected_revision: rev,
            action,
        },
    )
}
fn input(w: i64, note: &str, ids: Vec<i64>) -> HandoverInput {
    HandoverInput {
        workspace_internal_id: w,
        note: note.into(),
        memory_ids: ids,
    }
}
fn hand(s: &mut MemoryStore, w: i64, ids: Vec<i64>) -> HandoverView {
    s.create_handover("alice", &input(w, "synthetic handover note", ids))
        .unwrap()
}
fn count(s: &MemoryStore, table: &str) -> i64 {
    s.core()
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

fn request(actor: &str, workspace: &str, turn: &str) -> RecallCurrentRequest {
    RecallCurrentRequest {
        host: "synthetic-host".into(),
        member: actor.into(),
        workspace: workspace.into(),
        session_id: "synthetic-session".into(),
        turn_id: Some(turn.into()),
        recall_id: None,
        items: None,
        now_ms: SystemClock.now_ms() + 1000,
    }
}

// 模拟宿主把指定命中记录为本轮注入，再读取该快照。
fn injected(
    s: &mut MemoryStore,
    actor: &str,
    w: i64,
    ids: &[i64],
) -> Result<RecallCurrentResult> {
    let path = s.get_workspace(w)?.abs_path;
    let turn: i64 = s
        .runtime()
        .query_row("SELECT COUNT(*) FROM runtime_recall_turns", [], |r| r.get(0))?;
    let turn = format!("turn-{turn}");
    s.record_injected_recall_turn(
        &RecallTurnContext {
            host: "synthetic-host".into(),
            member: actor.into(),
            workspace: path.clone(),
            session_id: "synthetic-session".into(),
            turn_id: turn.clone(),
        },
        ids,
        None,
    )?;
    s.memory_recall_current(&request(actor, &path, &turn), &RecallPolicy::default())
}

fn find_h(s: &MemoryStore, actor: &str, w: i64, id: i64) -> HandoverView {
    s.list_handovers(actor, w)
        .unwrap()
        .into_iter()
        .find(|h| h.internal_id == id)
        .unwrap()
}

#[test]
fn workspace_lifecycle_permissions_and_persistence() {
    let mut f = F::new();
    let w = f.ws("synthetic workspace");
    {
        let s = f.s();
        let view = s.get_workspace_for("alice", w).unwrap();
        assert!(view.display_id.starts_with("WS-"));
        assert_eq!(s.list_workspaces("bob").unwrap().len(), 1);
        assert!(s.list_workspaces("outsider").unwrap().is_empty());
        assert!(matches!(
            s.get_workspace_for("outsider", w),
            Err(MemoryError::Forbidden(_))
        ));
        assert!(s.add_workspace_member("bob", w, "outsider").is_err());
        assert!(s.remove_workspace_member("alice", w, "alice").is_err());
        let renamed = s
            .rename_workspace_if_revision("alice", w, "synthetic renamed", view.content_revision)
            .unwrap();
        assert_eq!(renamed.display_name, "synthetic renamed");
        assert_eq!(renamed.abs_path, view.abs_path);
        assert!(matches!(
            s.rename_workspace_if_revision("alice", w, "stale", view.content_revision),
            Err(MemoryError::Conflict(_))
        ));
        assert_eq!(s.version_count(w).unwrap(), 2);
    }
    f.re();
    let s = f.s();
    assert_eq!(
        s.current_workspace("alice").unwrap().unwrap().internal_id,
        w
    );
    let m = mem(s, w, Prefix::St, "before archive");
    s.set_workspace_archived("alice", w, true).unwrap();
    assert!(s.get_workspace_for("bob", w).unwrap().archived);
    assert!(s
        .create_workspace_memory("alice", w, Prefix::St, "blocked")
        .is_err());
    assert!(injected(s, "alice", w, &[m.internal_id]).is_err());
    assert!(s.select_workspace("alice", w).is_err());
    s.set_workspace_archived("alice", w, false).unwrap();
    s.remove_workspace_member("alice", w, "bob").unwrap();
    assert!(s.current_workspace("bob").unwrap().is_none());
    assert!(s.select_workspace("bob", w).is_err());
    s.clear_current_workspace("alice").unwrap();
    assert!(s.current_workspace("alice").unwrap().is_none());
}

#[test]
fn current_recall_isolates_members_workspaces_and_returns_current_versions() {
    let mut f = F::new();
    assert!(f
        .s()
        .memory_recall_current(
            &RecallCurrentRequest {
                turn_id: None,
                ..request("alice", "/synthetic/missing", "none")
            },
            &RecallPolicy::default()
        )
        .is_err());
    let w1 = f.ws("one");
    let w2 = f.ws("two");
    let s = f.s();
    let a = mem(s, w1, Prefix::St, "first old");
    let pm = mem(s, w1, Prefix::Pm, "permanent");
    let cold = mem(s, w1, Prefix::Lt, "cold memory");
    let other = mem(s, w2, Prefix::St, "other workspace");
    let bob = s
        .create_workspace_memory("bob", w1, Prefix::St, "bob private")
        .unwrap();
    s.select_workspace("alice", w1).unwrap();
    apply(
        s,
        w1,
        a.internal_id,
        MaintenanceAction::Update("first new".into()),
    )
    .unwrap();

    let all = [
        pm.internal_id,
        a.internal_id,
        other.internal_id,
        bob.internal_id,
    ];
    let r = injected(s, "alice", w1, &all).unwrap();
    assert_eq!(
        r.items.iter().map(|m| m.internal_id).collect::<Vec<_>>(),
        vec![pm.internal_id, a.internal_id]
    );
    assert_eq!(r.items[1].body, "first new");
    assert_eq!(r.filtered_unavailable, 2);
    assert_ne!(
        s.get_object(a.internal_id)
            .unwrap()
            .unwrap()
            .current_version_internal_id,
        a.version_internal_id
    );

    // 主动检索仍负责冷热筛选和文本匹配；本轮展开只读取注入快照。
    let path = s.get_workspace(w1).unwrap().abs_path;
    let hits = s
        .recall(&RecallQuery {
            member: "alice".into(),
            workspace: Some(path.clone()),
            text: None,
            include_cold: false,
            limit: 20,
        })
        .unwrap();
    let hit_ids: Vec<i64> = hits.iter().map(|h| h.internal_id).collect();
    assert!(hit_ids.contains(&pm.internal_id));
    assert!(hit_ids.contains(&a.internal_id));
    assert!(!hit_ids.contains(&cold.internal_id));
    assert!(!hit_ids.contains(&other.internal_id));
    assert!(!hit_ids.contains(&bob.internal_id));
    let hits = s
        .recall(&RecallQuery {
            member: "alice".into(),
            workspace: Some(path),
            text: Some("cold".into()),
            include_cold: true,
            limit: 20,
        })
        .unwrap();
    assert!(hits.iter().any(|h| h.internal_id == cold.internal_id));

    s.select_workspace("alice", w2).unwrap();
    // 切换当前工作区不会改写已注入轮次；显式读取第二工作区的快照。
    let r = injected(s, "alice", w2, &[other.internal_id]).unwrap();
    assert_eq!(
        r.items.iter().map(|m| m.body.as_str()).collect::<Vec<_>>(),
        vec!["other workspace"]
    );
    // 撤销成员资格后，已有快照也不能读取。
    assert!(injected(s, "bob", w1, &[bob.internal_id]).is_ok());
    let bob_turn = s.get_workspace(w1).unwrap().abs_path;
    s.record_injected_recall_turn(
        &RecallTurnContext {
            host: "synthetic-host".into(),
            member: "bob".into(),
            workspace: bob_turn.clone(),
            session_id: "synthetic-session".into(),
            turn_id: "revoke".into(),
        },
        &[bob.internal_id],
        None,
    )
    .unwrap();
    s.remove_workspace_member("alice", w1, "bob").unwrap();
    assert!(matches!(
        s.memory_recall_current(
            &request("bob", &bob_turn, "revoke"),
            &RecallPolicy::default()
        ),
        Err(MemoryError::Forbidden(_))
    ));
}

#[test]
fn creation_and_metadata_are_atomic_on_failure() {
    let mut f = F::new();
    let w = f.ws("atomic");
    let s = f.s();
    let before = (
        count(s, "content_objects"),
        count(s, "versions"),
        count(s, "commits"),
        count(s, "memory_layer_scope"),
    );
    s.core()
        .execute_batch(
            "CREATE TRIGGER synthetic_fail BEFORE INSERT ON memory_layer_scope
         BEGIN SELECT RAISE(ABORT,'synthetic failure'); END;",
        )
        .unwrap();
    assert!(s
        .create_workspace_memory("alice", w, Prefix::St, "must roll back")
        .is_err());
    let after = (
        count(s, "content_objects"),
        count(s, "versions"),
        count(s, "commits"),
        count(s, "memory_layer_scope"),
    );
    assert_eq!(before, after);
    assert_eq!(count(s, "phase4_intents"), 0);

    s.core()
        .execute_batch(
            "CREATE TRIGGER synthetic_fail_handover BEFORE INSERT ON phase4_work_handovers
         BEGIN SELECT RAISE(ABORT,'synthetic failure'); END;
         CREATE TRIGGER synthetic_fail_workspace BEFORE INSERT ON phase4_workspaces
         BEGIN SELECT RAISE(ABORT,'synthetic failure'); END;",
        )
        .unwrap();
    assert!(s
        .create_handover("alice", &input(w, "rollback handover", vec![]))
        .is_err());
    assert!(s
        .publish_handover("alice", "/synthetic/atomic", "rollback published handover")
        .is_err());
    assert!(s
        .create_workspace("alice", "/synthetic/rollback", "rollback workspace")
        .is_err());
    assert_eq!(
        before,
        (
            count(s, "content_objects"),
            count(s, "versions"),
            count(s, "commits"),
            count(s, "memory_layer_scope")
        )
    );
    assert_eq!(count(s, "phase4_intents"), 0);
}

#[test]
fn handover_read_mutual_without_acceptance_or_private_sharing() {
    let mut f = F::new();
    let w = f.ws("handover");
    let s = f.s();
    let m = mem(s, w, Prefix::St, "synthetic referenced memory");
    let ep = mem(s, w, Prefix::Ep, "alice private episode");
    let h = hand(s, w, vec![m.internal_id, ep.internal_id]);
    assert!(h.display_id.starts_with("HO-"));
    assert!(matches!(
        s.handover_read("outsider", Some("alice"), Some("/synthetic/handover")),
        Err(MemoryError::Forbidden(_))
    ));
    assert!(matches!(
        s.list_handovers("outsider", w),
        Err(MemoryError::Forbidden(_))
    ));
    let versions = s.version_count(h.internal_id).unwrap();

    // 工作区内任何成员无需接受即可读取最新全文。
    for actor in ["bob", "carol"] {
        let read = s
            .handover_read(actor, Some("alice"), Some("/synthetic/handover"))
            .unwrap();
        assert_eq!(read.display_id, h.display_id);
        assert_eq!(read.body, "synthetic handover note");
    }
    let author = find_h(s, "alice", w, h.internal_id);
    assert_eq!(author.memories[0].status, ReferenceStatus::Current);
    assert_eq!(s.version_count(h.internal_id).unwrap(), versions);

    assert!(s
        .update_handover("bob", h.internal_id, "unauthorized", h.content_revision)
        .is_err());
    let updated = s
        .update_handover(
            "alice",
            h.internal_id,
            "updated synthetic note",
            h.content_revision,
        )
        .unwrap();
    assert!(matches!(
        s.update_handover("alice", h.internal_id, "stale", h.content_revision),
        Err(MemoryError::Conflict(_))
    ));
    assert_eq!(
        s.handover_read("bob", Some("alice"), None).unwrap().body,
        "updated synthetic note"
    );
    // 允许作者继续更新，不存在接收方接受后关闭的流程。
    s.update_handover(
        "alice",
        h.internal_id,
        "second update",
        updated.content_revision,
    )
    .unwrap();

    assert!(injected(s, "bob", w, &[]).unwrap().items.is_empty());
    let denied = injected(s, "bob", w, &[m.internal_id, ep.internal_id]).unwrap();
    assert!(denied.items.is_empty());
    assert_eq!(denied.filtered_unavailable, 2);
    let bob_view = find_h(s, "bob", w, h.internal_id);
    assert!(bob_view.memories.iter().all(|r| r.current.is_none()));

    apply(
        s,
        w,
        m.internal_id,
        MaintenanceAction::Update("changed reference".into()),
    )
    .unwrap();
    let author = find_h(s, "alice", w, h.internal_id);
    assert_eq!(author.memories[0].status, ReferenceStatus::Changed);
    assert_eq!(
        author.memories[0].current.as_ref().unwrap().body,
        "changed reference"
    );

    s.remove_workspace_member("alice", w, "bob").unwrap();
    assert!(s
        .handover_read("bob", Some("alice"), Some("/synthetic/handover"))
        .is_err());
}

#[test]
fn unavailable_handovers_and_invalid_references() {
    let mut f = F::new();
    let w = f.ws("one");
    let other = f.ws("two");
    let s = f.s();
    let m = mem(s, other, Prefix::St, "other workspace");
    for ids in [vec![m.internal_id], vec![w]] {
        assert!(s
            .create_handover("alice", &input(w, "invalid", ids))
            .is_err());
    }
    assert!(s
        .create_handover("outsider", &input(w, "invalid", vec![]))
        .is_err());
    let h = hand(s, w, vec![]);
    let own = mem(s, w, Prefix::St, "own");
    assert!(s
        .create_handover(
            "alice",
            &input(w, "duplicates", vec![own.internal_id, own.internal_id])
        )
        .is_err());

    s.forget_permanently(h.internal_id, &forget()).unwrap();
    assert!(s
        .handover_read("bob", Some("alice"), Some("/synthetic/one"))
        .is_err());

    let h2 = hand(s, w, vec![]);
    s.remove_workspace_member("alice", w, "bob").unwrap();
    assert!(s.list_handovers("bob", w).is_err());
    assert!(s
        .handover_read("bob", Some("alice"), Some("/synthetic/one"))
        .is_err());
    assert_eq!(
        s.handover_read("alice", None, Some("/synthetic/one")).unwrap().internal_id,
        h2.internal_id
    );
    // 工作区交接属于工作区，不因某个成员离开而取消。
    s.add_workspace_member("alice", w, "bob").unwrap();
    let list = s.list_handovers("bob", w).unwrap();
    assert_eq!(
        list.iter().map(|x| x.internal_id).collect::<Vec<_>>(),
        vec![h2.internal_id]
    );
    s.set_workspace_archived("alice", w, true).unwrap();
    assert!(s
        .publish_handover("alice", "/synthetic/one", "archived")
        .is_err());
}

#[test]
fn permanent_forget_redacts_handovers_and_cannot_be_restored() {
    let mut f = F::new();
    let w = f.ws("forget");
    let (m, h);
    {
        let s = f.s();
        m = mem(s, w, Prefix::St, "synthetic secret memory");
        h = hand(s, w, vec![m.internal_id]);
        s.update_handover(
            "alice",
            h.internal_id,
            "synthetic derived secret",
            h.content_revision,
        )
        .unwrap();
        assert!(apply(
            s,
            w,
            m.internal_id,
            MaintenanceAction::Forget(ForgetAuthorization {
                explicit: false,
                authorized_by: "synthetic-owner".into()
            })
        )
        .is_err());
        apply(s, w, m.internal_id, MaintenanceAction::Forget(forget())).unwrap();
    }
    f.re();
    let s = f.s();
    let view = find_h(s, "bob", w, h.internal_id);
    assert!(view.redacted);
    assert!(view.note.is_none());
    assert_eq!(view.memories[0].status, ReferenceStatus::Forgotten);
    assert!(view.memories[0].current.is_none());
    assert!(s
        .handover_read("bob", Some("alice"), Some("/synthetic/forget"))
        .is_err());
    assert!(s
        .update_handover("alice", h.internal_id, "revive", view.content_revision)
        .is_err());
    assert!(s
        .list_versions(h.internal_id)
        .unwrap()
        .iter()
        .all(|v| v.body.is_none()));
    assert!(s
        .list_versions(m.internal_id)
        .unwrap()
        .iter()
        .all(|v| v.body.is_none()));
    let hv = s.list_versions(h.internal_id).unwrap()[0].internal_id;
    assert!(s
        .restore_version(h.internal_id, hv, &WriteContext::default())
        .is_err());
    assert!(s
        .update_body(h.internal_id, "try revive", &WriteContext::default())
        .is_err());
    assert!(apply(s, w, m.internal_id, MaintenanceAction::RestoreFromTrash).is_err());
    assert!(injected(s, "bob", w, &[m.internal_id])
        .unwrap()
        .items
        .is_empty());
    assert!(injected(s, "alice", w, &[m.internal_id])
        .unwrap()
        .items
        .is_empty());

    s.forget_permanently(h.internal_id, &forget()).unwrap();
    assert!(s.list_handovers("alice", w).unwrap().is_empty());
}

#[test]
fn external_tombstone_is_respected_by_already_open_connections() {
    let mut f = F::new();
    let w = f.ws("external");
    let s = f.s.as_mut().unwrap();
    let m = mem(s, w, Prefix::St, "synthetic external secret");
    let h = hand(s, w, vec![m.internal_id]);

    // 预先注入，验证外部遗忘后快照不再返回该内容。
    s.record_injected_recall_turn(
        &RecallTurnContext {
            host: "synthetic-host".into(),
            member: "alice".into(),
            workspace: "/synthetic/external".into(),
            session_id: "synthetic-session".into(),
            turn_id: "before".into(),
        },
        &[m.internal_id],
        None,
    )
    .unwrap();
    let mut second =
        MemoryStore::open_with_anchor(f.d.path(), f.a.path(), Arc::new(SystemClock)).unwrap();
    second.forget_permanently(m.internal_id, &forget()).unwrap();
    assert!(s
        .memory_recall_current(
            &request("alice", "/synthetic/external", "before"),
            &RecallPolicy::default()
        )
        .unwrap()
        .items
        .is_empty());
    assert!(find_h(s, "bob", w, h.internal_id).redacted);
    assert!(s
        .handover_read("bob", Some("alice"), Some("/synthetic/external"))
        .is_err());

    // 仅外部锚点存在墓碑（如恢复旧快照后）时，读取也必须屏蔽，维护负责清除。
    let m2 = mem(s, w, Prefix::Lt, "second synthetic secret");
    let h2 = hand(s, w, vec![m2.internal_id]);
    second
        .forget_permanently(m2.internal_id, &forget())
        .unwrap();
    s.core()
        .execute(
            "DELETE FROM forget_records WHERE object_internal_id=?1",
            [m2.internal_id],
        )
        .unwrap();
    s.core()
        .execute(
            "DELETE FROM phase4_redacted_handovers WHERE handover_id=?1",
            [h2.internal_id],
        )
        .unwrap();
    assert!(find_h(s, "alice", w, h2.internal_id).redacted);
    assert_eq!(
        s.inspect_maintenance()
            .unwrap()
            .dependent_handovers_needing_redaction,
        1
    );
    s.run_maintenance("synthetic-host").unwrap();
    assert_eq!(
        s.inspect_maintenance()
            .unwrap()
            .dependent_handovers_needing_redaction,
        0
    );
}

#[test]
fn maintenance_versions_recycle_heat_promotion_and_undo() {
    let mut f = F::new();
    let w = f.ws("maintenance");
    let s = f.s();
    let m = mem(s, w, Prefix::St, "v1");
    let id = m.internal_id;
    assert!(s
        .maintain_memory(
            "bob",
            &MaintenanceRequest {
                workspace_internal_id: w,
                object_internal_id: id,
                expected_revision: m.content_revision,
                action: MaintenanceAction::Update("unauthorized".into())
            }
        )
        .is_err());
    let out = apply(s, w, id, MaintenanceAction::Update("v2".into())).unwrap();
    let commit = match out {
        MaintenanceOutcome::Applied {
            commit_internal_id: Some(c),
            ..
        } => c,
        _ => panic!("expected commit"),
    };
    assert!(matches!(
        s.maintain_memory(
            "alice",
            &MaintenanceRequest {
                workspace_internal_id: w,
                object_internal_id: id,
                expected_revision: m.content_revision,
                action: MaintenanceAction::Trash
            }
        ),
        Err(MemoryError::Conflict(_))
    ));
    let undone = apply(s, w, id, MaintenanceAction::UndoCommit(commit)).unwrap();
    assert!(matches!(
        undone,
        MaintenanceOutcome::Undo(UndoOutcome::Undone { .. })
    ));
    assert_eq!(
        s.get_object(id).unwrap().unwrap().body.as_deref(),
        Some("v1")
    );

    apply(s, w, id, MaintenanceAction::Update("v3".into())).unwrap();
    apply(
        s,
        w,
        id,
        MaintenanceAction::RestoreVersion(m.version_internal_id.unwrap()),
    )
    .unwrap();
    assert_eq!(
        s.get_object(id).unwrap().unwrap().body.as_deref(),
        Some("v1")
    );
    assert!(matches!(
        apply(s, w, id, MaintenanceAction::UndoCommit(commit)).unwrap(),
        MaintenanceOutcome::Undo(UndoOutcome::AlreadyUndone { .. })
    ));

    let h = hand(s, w, vec![id]);
    apply(s, w, id, MaintenanceAction::Trash).unwrap();
    assert!(injected(s, "alice", w, &[id]).unwrap().items.is_empty());
    assert_eq!(
        find_h(s, "alice", w, h.internal_id).memories[0].status,
        ReferenceStatus::Unavailable
    );
    assert!(s.get_object(id).unwrap().unwrap().deleted);
    apply(s, w, id, MaintenanceAction::RestoreFromTrash).unwrap();
    assert!(!s.get_object(id).unwrap().unwrap().deleted);
    assert_eq!(
        injected(s, "alice", w, &[id]).unwrap().items[0].internal_id,
        id
    );

    let vc = s.version_count(id).unwrap();
    apply(s, w, id, MaintenanceAction::SetHeat(3.0)).unwrap();
    assert!(apply(s, w, id, MaintenanceAction::SetHeat(f64::NAN)).is_err());
    apply(s, w, id, MaintenanceAction::Promote(Prefix::Lt)).unwrap();
    assert_eq!(s.version_count(id).unwrap(), vc);
    assert_eq!(s.resolve_display_id(&m.display_id).unwrap(), Some(id));
    assert!(apply(s, w, id, MaintenanceAction::Promote(Prefix::Ws)).is_err());
    assert_eq!(s.inspect_maintenance().unwrap().stale_layer_scopes, 0);

    let later = apply(s, w, id, MaintenanceAction::Update("v4".into())).unwrap();
    let c = match later {
        MaintenanceOutcome::Applied {
            commit_internal_id: Some(c),
            ..
        } => c,
        _ => panic!("expected commit"),
    };
    apply(s, w, id, MaintenanceAction::Update("v5".into())).unwrap();
    assert!(matches!(
        apply(s, w, id, MaintenanceAction::UndoCommit(c)).unwrap(),
        MaintenanceOutcome::Undo(UndoOutcome::Conflict { .. })
    ));
    assert_eq!(
        s.get_object(id).unwrap().unwrap().body.as_deref(),
        Some("v5")
    );
}

#[test]
fn legacy_binding_and_undo_across_scopes() {
    let mut f = F::new();
    let w = f.ws("one");
    let w2 = f.ws("two");
    let s = f.s();
    let legacy = s
        .create_object(Prefix::St, "legacy synthetic", &WriteContext::default())
        .unwrap()
        .objects[0]
        .clone();
    s.register_layer_scope(legacy.internal_id, "alice", "")
        .unwrap();
    assert!(s
        .bind_unassigned_memory("bob", w, legacy.internal_id, legacy.content_revision)
        .is_err());
    s.bind_unassigned_memory("alice", w, legacy.internal_id, legacy.content_revision)
        .unwrap();
    assert!(s
        .bind_unassigned_memory("alice", w2, legacy.internal_id, legacy.content_revision)
        .is_err());
    let other = mem(s, w2, Prefix::St, "other");
    let batch = s
        .commit_batch(
            &[
                BatchOp::Update {
                    internal_id: legacy.internal_id,
                    body: "changed legacy".into(),
                },
                BatchOp::Update {
                    internal_id: other.internal_id,
                    body: "changed other".into(),
                },
            ],
            &WriteContext::default(),
        )
        .unwrap();
    assert!(matches!(
        apply(
            s,
            w,
            legacy.internal_id,
            MaintenanceAction::UndoCommit(batch.commit_internal_id)
        ),
        Err(MemoryError::Forbidden(_))
    ));
    assert_eq!(
        s.get_object(other.internal_id)
            .unwrap()
            .unwrap()
            .body
            .as_deref(),
        Some("changed other")
    );
}

#[test]
fn global_maintenance_reconciles_pending_and_records_failures() {
    let mut f = F::new();
    let w = f.ws("global");
    let s = f.s();
    let m = mem(s, w, Prefix::St, "synthetic");
    s.promote(m.internal_id, Prefix::Lt).unwrap();
    // Simulate a historical stale layer projection; new promotion itself
    // updates the scope atomically and must not manufacture this failure.
    s.core().execute(
        "UPDATE memory_layer_scope SET layer='short_term' WHERE object_internal_id=?1",
        [m.internal_id],
    ).unwrap();
    let t = s
        .capture_transcript_deferred(&TranscriptCaptureInput {
            body: "synthetic deferred transcript".into(),
            event_time_ms: FORMAL_ACTIVATION_BEIJING_MS + 10,
            origin: UtteranceOrigin::ActualSpeech,
            source_label: Some("synthetic".into()),
            freeze_cutoff_ms: None,
            payload_kind: PayloadExclusionKind::Allowed,
        })
        .unwrap();

    let before = s.inspect_maintenance().unwrap();
    assert!(before.core_integrity_ok && before.transcript_integrity_ok);
    assert_eq!(before.pending_cross_db, 1);
    assert_eq!(before.stale_layer_scopes, 1);
    assert!(s.list_maintenance_runs().unwrap().is_empty());

    s.core()
        .execute_batch(
            "CREATE TRIGGER synthetic_maintenance_fail BEFORE UPDATE ON memory_layer_scope
         BEGIN SELECT RAISE(ABORT,'synthetic maintenance failure'); END;",
        )
        .unwrap();
    assert!(s.run_maintenance("synthetic-host").is_err());
    let failed = &s.list_maintenance_runs().unwrap()[0];
    assert_eq!(failed.status, "failed");
    assert_eq!(failed.error_kind.as_deref(), Some("sqlite"));
    s.core()
        .execute_batch("DROP TRIGGER synthetic_maintenance_fail")
        .unwrap();

    let run = s.run_maintenance("synthetic-host").unwrap();
    assert_eq!(run.status, "completed");
    assert_eq!(run.remaining_pending, 0);
    assert_eq!(
        s.get_transcript(t.internal_id)
            .unwrap()
            .unwrap()
            .body
            .as_deref(),
        Some("synthetic deferred transcript")
    );
    assert_eq!(s.inspect_maintenance().unwrap().stale_layer_scopes, 0);
    assert_eq!(s.run_maintenance("synthetic-host").unwrap().applied, 0);

    s.core()
        .execute(
            "INSERT INTO cross_db_pending(target_db,status,updated_at_ms,idempotency_key,op_kind)
         VALUES ('unknown.db','pending',0,'synthetic-unknown','unknown')",
            [],
        )
        .unwrap();
    let incomplete = s.run_maintenance("synthetic-host").unwrap();
    assert_eq!(incomplete.status, "incomplete");
    assert_eq!(incomplete.remaining_pending, 1);
}



#[test]
fn tool_dispatch_uses_separate_actor_and_reads_fail_closed() {
    let mut f = F::new();
    let w = {
        let s = f.s();
        assert!(s
            .phase4_tool(
                "alice",
                Phase4ToolRequest::CreateWorkspace {
                    abs_path: "relative".into(),
                    name: "bad".into(),
                }
            )
            .is_err());
        let r = s
            .phase4_tool(
                "alice",
                Phase4ToolRequest::CreateWorkspace {
                    abs_path: "/synthetic/tool".into(),
                    name: "tool workspace".into(),
                },
            )
            .unwrap();
        let w = match r {
            Phase4ToolResponse::Workspace(Some(w)) => w,
            _ => panic!("expected workspace"),
        };
        s.phase4_tool(
            "alice",
            Phase4ToolRequest::SelectWorkspace {
                workspace_id: w.internal_id,
            },
        )
        .unwrap();
        s.phase4_tool(
            "alice",
            Phase4ToolRequest::AddWorkspaceMember {
                workspace_id: w.internal_id,
                member: "bob".into(),
            },
        )
        .unwrap();
        w.internal_id
    };
    let s = f.s();
    let m = mem(s, w, Prefix::St, "synthetic tool memory");
    let h = hand(s, w, vec![m.internal_id]);
    let read = || Phase4ToolRequest::HandoverRead {
        agent: Some("alice".into()),
        workspace: Some("/synthetic/tool".into()),
    };
    assert!(s.phase4_tool("carol", read()).is_err());
    match s.phase4_tool("bob", read()).unwrap() {
        Phase4ToolResponse::WorkHandover(v) => assert_eq!(v.internal_id, h.internal_id),
        other => panic!("unexpected response: {other:?}"),
    }

    s.record_injected_recall_turn(
        &RecallTurnContext {
            host: "synthetic-host".into(),
            member: "alice".into(),
            workspace: "/synthetic/tool".into(),
            session_id: "synthetic-session".into(),
            turn_id: "tool".into(),
        },
        &[m.internal_id],
        None,
    )
    .unwrap();
    let recall = || Phase4ToolRequest::MemoryRecallCurrent {
        request: request("alice", "/synthetic/tool", "tool"),
        policy: RecallPolicy::default(),
    };
    assert!(matches!(
        s.phase4_tool("bob", recall()),
        Err(MemoryError::Forbidden(_))
    ));
    match s.phase4_tool("alice", recall()).unwrap() {
        Phase4ToolResponse::Recall(r) => assert_eq!(r.items.len(), 1),
        _ => panic!("expected recall"),
    }
    match s
        .phase4_tool(
            "alice",
            Phase4ToolRequest::MaintainMemory(MaintenanceRequest {
                workspace_internal_id: w,
                object_internal_id: m.internal_id,
                expected_revision: m.content_revision,
                action: MaintenanceAction::SetHeat(0.5),
            }),
        )
        .unwrap()
    {
        Phase4ToolResponse::Maintenance(_) => {}
        other => panic!("unexpected response: {other:?}"),
    }

    let anchor = s.anchor_path().unwrap().to_path_buf();
    let moved = anchor.with_extension("synthetic-moved");
    f.s.take();
    std::fs::rename(&anchor, &moved).unwrap();
    match MemoryStore::open_with_anchor(f.d.path(), f.a.path(), Arc::new(SystemClock)) {
        Ok(mut s) => {
            assert!(matches!(
                s.memory_recall_current(
                    &request("alice", "/synthetic/tool", "tool"),
                    &RecallPolicy::default()
                ),
                Err(MemoryError::ContentReadBlocked(_))
            ));
            assert!(matches!(
                s.handover_read("bob", Some("alice"), Some("/synthetic/tool")),
                Err(MemoryError::ContentReadBlocked(_))
            ));
            assert!(matches!(
                s.phase4_tool("alice", Phase4ToolRequest::ListWorkspaces),
                Err(MemoryError::ContentReadBlocked(_))
            ));
        }
        Err(e) => {
            assert!(matches!(
                e,
                MemoryError::ContentReadBlocked(_) | MemoryError::AllocatorUnsafe(_)
            ));
        }
    }
    std::fs::rename(&moved, &anchor).unwrap();
}
}
