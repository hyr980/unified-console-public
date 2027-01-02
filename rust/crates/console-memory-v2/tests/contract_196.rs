// SPDX-License-Identifier: GPL-3.0-only
//! Dot #196 契约回归：仅使用隔离临时目录和合成数据。
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicI64, Ordering},
    Arc, Barrier,
};

use console_memory_v2::phase4::{
    normalize_abs_path, InjectedRecallVersion, RecallCurrentRequest, RecallTurnContext,
};
use console_memory_v2::recall_ext::{
    ExtendedRecallQuery, RecallExt, RecallPolicy, RecallScope, HOUR_MS, MINUTE_MS,
};
use console_memory_v2::{
    Clock, ForgetAuthorization, MemoryError, MemoryStore, Prefix, WriteContext,
};
use tempfile::TempDir;

const T0: i64 = 1_767_225_600_000;
const WS: &str = r"D:\Synthetic\Project";

struct TestClock(AtomicI64);
impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

struct F {
    root: TempDir,
    anchor: TempDir,
    clock: Arc<TestClock>,
    s: MemoryStore,
}
impl F {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        let anchor = TempDir::new().unwrap();
        let clock = Arc::new(TestClock(AtomicI64::new(T0)));
        let s = MemoryStore::open_with_anchor(root.path(), anchor.path(), clock.clone()).unwrap();
        Self { root, anchor, clock, s }
    }
    fn other(&self) -> MemoryStore {
        MemoryStore::open_with_anchor(self.root.path(), self.anchor.path(), self.clock.clone()).unwrap()
    }
    fn advance(&self, ms: i64) -> i64 {
        self.clock.0.fetch_add(ms, Ordering::SeqCst) + ms
    }
    fn add(&mut self, prefix: Prefix, body: &str, ws: &str) -> i64 {
        let id = self.s
            .create_object_in_scope(prefix, body, "alice", ws, &WriteContext::default())
            .unwrap().objects[0].internal_id;
        self.s.set_heat(id, 0.4).unwrap();
        id
    }
    fn inject(&mut self, turn: &str, ws: &str, ids: &[i64], expires: Option<i64>) -> RecallCurrentRequest {
        let ctx = RecallTurnContext {
            host: "synthetic-host".into(),
            member: "alice".into(),
            workspace: ws.into(),
            session_id: "session".into(),
            turn_id: turn.into(),
        };
        let rec = self.s.record_injected_recall_turn(&ctx, ids, expires).unwrap();
        RecallCurrentRequest {
            host: ctx.host,
            member: ctx.member,
            workspace: ctx.workspace,
            session_id: ctx.session_id,
            turn_id: Some(ctx.turn_id),
            recall_id: Some(rec.recall_id),
            items: None,
            now_ms: self.clock.now_ms(),
        }
    }
}
fn count(s: &MemoryStore, sql: &str) -> i64 {
    s.core().query_row(sql, [], |r| r.get(0)).unwrap()
}
fn p() -> RecallPolicy {
    RecallPolicy::default()
}
fn text(p: &Path) -> String {
    p.to_str().unwrap().to_string()
}

#[test]
fn windows_lexical_equivalents_resolve_without_overwriting() {
    let mut f = F::new();
    let w = f.s.create_workspace("alice", WS, "original").unwrap();
    let aliases = [
        "d:/synthetic/project/",
        r"D:\\Synthetic\\Project",
        r"D:/Synthetic/./Project/.",
        r"D:\Synthetic\Other\..\Project",
        r"\\?\D:\Synthetic\Project",
        r"d:\SYNTHETIC\\project\\",
    ];
    for alias in aliases {
        let err = f.s.create_workspace("bob", alias, "overwrite");
        assert!(matches!(err, Err(MemoryError::Conflict(_))), "{alias}: {err:?}");
        assert_eq!(f.s.resolve_workspace_by_path(alias).unwrap().unwrap(), w, "{alias}");
    }
    assert_eq!(count(&f.s, "SELECT COUNT(*) FROM content_objects WHERE prefix='WS'"), 1);
    assert_eq!(f.s.get_workspace(w.internal_id).unwrap(), w);

    let other = f.s.create_workspace("alice", r"E:\Other", "other").unwrap();
    assert!(f.s.relocate_workspace("alice", other.internal_id, "d:/synthetic/project").is_err());
    assert!(f.s.clone_workspace_as_new("alice", w.internal_id, "d:/synthetic/./project/", "copy").is_err());
    assert_eq!(f.s.get_workspace(other.internal_id).unwrap(), other);

    f.s.relocate_workspace("alice", w.internal_id, "d:/synthetic/project/").unwrap();
    assert_eq!(f.s.get_workspace(w.internal_id).unwrap(), w);

    let m = f.add(Prefix::Lt, "alias scoped memory", "d:/synthetic/project");
    f.s.relocate_workspace("alice", w.internal_id, r"E:\Moved").unwrap();
    let scope: String = f.s.core().query_row(
        "SELECT workspace FROM memory_layer_scope WHERE object_internal_id=?1",
        [m], |r| r.get(0),
    ).unwrap();
    assert_eq!(scope, w.display_id);
    let reused = f.s.create_workspace("alice", "d:/synthetic/project/", "new owner").unwrap();
    assert_ne!(reused.internal_id, w.internal_id);
    let hits = f.s.recall_extended(
        &ExtendedRecallQuery::new(RecallScope::new("alice", Some(WS)), None), 0, &p(),
    ).unwrap();
    assert!(hits.iter().all(|h| h.hit.internal_id != m));

    assert_eq!(normalize_abs_path(r"d:/./").unwrap(), r"D:\");
    assert!(normalize_abs_path(r"D:\..\escape").is_err());
    assert!(normalize_abs_path(r"D:relative").is_err());
    let unc = f.s.create_workspace("alice", r"\\Server\Share\Folder\", "unc").unwrap();
    assert!(f.s.create_workspace("alice", r"\\?\UNC\server\share\.\folder", "dup").is_err());
    assert_eq!(
        f.s.resolve_workspace_by_path(r"\\server\share\other\..\folder").unwrap().unwrap().internal_id,
        unc.internal_id
    );
}

#[cfg(unix)]
#[test]
fn posix_paths_remain_case_sensitive() {
    let mut f = F::new();
    let a = f.s.create_workspace("alice", "/synthetic-ucm/Project", "a").unwrap();
    let b = f.s.create_workspace("alice", "/synthetic-ucm/project", "b").unwrap();
    assert_ne!(a.internal_id, b.internal_id);
    assert!(f.s.create_workspace("alice", "/synthetic-ucm/./Project///", "c").is_err());
}

#[test]
fn legacy_ambiguous_workspaces_are_rejected_and_left_unchanged() {
    let mut f = F::new();
    let a = f.s.create_workspace("alice", WS, "a").unwrap();
    let b = f.s.create_workspace("alice", r"E:\Second", "b").unwrap();
    // 模拟旧版本已经写入的重复登记。
    f.s.core().execute(
        "UPDATE phase4_workspaces SET abs_path='d:/synthetic/project' WHERE workspace_id=?1",
        [b.internal_id],
    ).unwrap();
    assert!(matches!(f.s.resolve_workspace_by_path(WS), Err(MemoryError::Conflict(_))));
    assert!(f.s.create_workspace("alice", WS, "c").is_err());
    assert_eq!(f.s.get_workspace(a.internal_id).unwrap().display_name, "a");
    assert_eq!(f.s.get_workspace(b.internal_id).unwrap().abs_path, "d:/synthetic/project");
    assert_eq!(count(&f.s, "SELECT COUNT(*) FROM phase4_workspaces"), 2);
}

#[test]
fn concurrent_equivalent_workspace_registration_creates_one_identity() {
    let f = F::new();
    let mut first = f.other();
    let mut second = f.other();
    first.init_phase4().unwrap();
    second.init_phase4().unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let handles: Vec<_> = [(first, WS), (second, "d:/synthetic/./project/")]
        .into_iter()
        .map(|(mut s, path)| {
            let b = barrier.clone();
            std::thread::spawn(move || {
                b.wait();
                s.create_workspace("alice", path, "synthetic").is_ok()
            })
        })
        .collect();
    let successes = handles.into_iter().map(|h| h.join().unwrap()).filter(|ok| *ok).count();
    assert_eq!(successes, 1);
    assert_eq!(count(&f.s, "SELECT COUNT(*) FROM phase4_workspaces"), 1);
    assert_eq!(count(&f.s, "SELECT COUNT(*) FROM content_objects WHERE prefix='WS'"), 1);
}

struct Link {
    path: PathBuf,
}
impl Link {
    fn new(target: &Path, path: PathBuf) -> Self {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, &path).unwrap();
        #[cfg(windows)]
        {
            let out = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&path)
                .arg(target)
                .output()
                .unwrap();
            assert!(out.status.success(), "junction creation failed: {:?}", out);
        }
        Self { path }
    }
}
impl Drop for Link {
    fn drop(&mut self) {
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.path);
        #[cfg(windows)]
        let _ = std::fs::remove_dir(&self.path);
    }
}

#[test]
fn filesystem_aliases_identify_existing_and_future_workspaces() {
    let mut f = F::new();
    let dir = TempDir::new().unwrap();
    let real = dir.path().join("Real");
    std::fs::create_dir(&real).unwrap();
    let link = Link::new(&real, dir.path().join("Alias"));

    let w = f.s.create_workspace("alice", &text(&real), "real").unwrap();
    let before = std::fs::read_dir(dir.path()).unwrap().count();
    assert!(matches!(
        f.s.create_workspace("bob", &text(&link.path), "overwrite"),
        Err(MemoryError::Conflict(_))
    ));
    assert_eq!(f.s.resolve_workspace_by_path(&text(&link.path)).unwrap().unwrap(), w);

    let future_real = real.join("future").join("child");
    let future_alias = link.path.join("future").join("child");
    let future = f.s.create_workspace("alice", &text(&future_alias), "future").unwrap();
    assert!(f.s.create_workspace("alice", &text(&future_real), "dup").is_err());
    assert_eq!(
        f.s.resolve_workspace_by_path(&text(&future_real)).unwrap().unwrap().internal_id,
        future.internal_id
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), before);
    assert!(!future_real.exists());

    let other_dir = dir.path().join("Distinct");
    std::fs::create_dir(&other_dir).unwrap();
    let distinct = f.s.create_workspace("alice", &text(&other_dir), "distinct").unwrap();
    assert!(f.s.relocate_workspace("alice", distinct.internal_id, &text(&link.path)).is_err());

    // 别名不能绕过工作区成员撤权。
    let m = f.add(Prefix::Lt, "member memory", &text(&link.path));
    let req = f.inject("alias", &text(&real), &[m], None);
    assert_eq!(f.s.memory_recall_current(&req, &p()).unwrap().items.len(), 1);
    f.s.core().execute(
        "DELETE FROM phase4_workspace_members WHERE workspace_id=?1 AND member='alice'",
        [w.internal_id],
    ).unwrap();
    let mut alias_req = req.clone();
    alias_req.workspace = text(&link.path);
    assert!(f.s.memory_recall_current(&alias_req, &p()).is_err());
    assert!(f.s.access_memory(
        &RecallScope::new("alice", Some(&text(&link.path))), m, T0, &p()
    ).unwrap_err().to_string().len() > 0);

    let dangling = dir.path().join("Gone");
    std::fs::create_dir(&dangling).unwrap();
    let broken = Link::new(&dangling, dir.path().join("Broken"));
    std::fs::remove_dir(&dangling).unwrap();
    assert!(f.s.create_workspace("alice", &text(&broken.path), "broken").is_err());
    drop(broken);
    drop(link);
}

#[cfg(windows)]
#[test]
fn windows_short_names_resolve_to_the_same_existing_directory() {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    #[link(name = "kernel32")]
    extern "system" {
        fn GetShortPathNameW(long: *const u16, short: *mut u16, len: u32) -> u32;
    }
    let mut f = F::new();
    let dir = TempDir::new().unwrap();
    let real = dir.path().join("Synthetic Long Directory Name");
    std::fs::create_dir(&real).unwrap();
    let input: Vec<u16> = real.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut out = vec![0u16; 1024];
    let n = unsafe { GetShortPathNameW(input.as_ptr(), out.as_mut_ptr(), out.len() as u32) };
    assert!(n > 0 && (n as usize) < out.len());
    let short = PathBuf::from(std::ffi::OsString::from_wide(&out[..n as usize]));
    let w = f.s.create_workspace("alice", &text(&real), "real").unwrap();
    assert!(f.s.create_workspace("alice", &text(&short), "duplicate").is_err());
    assert_eq!(f.s.resolve_workspace_by_path(&text(&short)).unwrap().unwrap(), w);
    let upper = text(&real).to_uppercase().replace('\\', "/") + "/";
    assert_eq!(f.s.resolve_workspace_by_path(&upper).unwrap().unwrap(), w);
}

#[test]
fn expansion_returns_exact_injected_version_after_edits_undo_and_reopen() {
    let mut f = F::new();
    let id = f.add(Prefix::Lt, "version one", WS);
    let v1 = f.s.get_object(id).unwrap().unwrap().current_version_internal_id.unwrap();
    let first = f.inject("one", WS, &[id], None);
    let edit = f.s.update_body(id, "version two", &WriteContext::default()).unwrap();
    let second = f.inject("two", WS, &[id], None);
    f.s.update_body(id, "version three", &WriteContext::default()).unwrap();

    let a = f.s.memory_recall_current(&first, &p()).unwrap();
    let b = f.s.memory_recall_current(&second, &p()).unwrap();
    assert_eq!(a.items[0].body, "version one");
    assert_eq!(b.items[0].body, "version two");

    let mut reopened = f.other();
    assert_eq!(reopened.memory_recall_current(&first, &p()).unwrap().items[0].body, "version one");

    // 宿主明确传入读取时的版本，即使记录前正文已改变也保存该版本。
    let ctx = RecallTurnContext {
        host: first.host.clone(),
        member: first.member.clone(),
        workspace: WS.into(),
        session_id: first.session_id.clone(),
        turn_id: "explicit".into(),
    };
    let rec = f.s.record_injected_recall_versions(
        &ctx,
        &[InjectedRecallVersion { object_internal_id: id, version_internal_id: v1 }],
        None,
    ).unwrap();
    let mut explicit = first.clone();
    explicit.turn_id = Some("explicit".into());
    explicit.recall_id = Some(rec.recall_id);
    assert_eq!(f.s.memory_recall_current(&explicit, &p()).unwrap().items[0].body, "version one");

    let other = f.add(Prefix::Lt, "other", WS);
    assert!(f.s.record_injected_recall_versions(
        &ctx,
        &[InjectedRecallVersion { object_internal_id: other, version_internal_id: v1 }],
        None,
    ).is_err());
    assert_eq!(f.s.memory_recall_current(&explicit, &p()).unwrap().items[0].body, "version one");

    let undo_id = f.add(Prefix::Lt, "before undo", WS);
    let edit2 = f.s.update_body(undo_id, "after undo target", &WriteContext::default()).unwrap();
    let undo_req = f.inject("undo", WS, &[undo_id], None);
    f.s.undo_commit(edit2.commit_internal_id).unwrap();
    assert_eq!(f.s.get_object(undo_id).unwrap().unwrap().body.as_deref(), Some("before undo"));
    assert_eq!(f.s.memory_recall_current(&undo_req, &p()).unwrap().items[0].body, "after undo target");
    let _ = edit;

    // runtime.db 不复制私密正文。
    let cols: Vec<String> = {
        let mut st = f.s.runtime().prepare("PRAGMA table_info(runtime_recall_turn_versions)").unwrap();
        let rows = st.query_map([], |r| r.get(1)).unwrap().map(|r| r.unwrap()).collect();
        rows
    };
    assert!(!cols.iter().any(|c| c == "body"));
}

#[test]
fn missing_or_legacy_version_pointers_refuse_before_any_heating() {
    let mut f = F::new();
    let a = f.add(Prefix::Lt, "a", WS);
    let b = f.add(Prefix::Lt, "b", WS);
    let req = f.inject("legacy", WS, &[a, b], None);
    f.s.runtime().execute(
        "DELETE FROM runtime_recall_turn_versions WHERE item_index=2", [],
    ).unwrap();
    assert!(matches!(f.s.memory_recall_current(&req, &p()), Err(MemoryError::Conflict(_))));
    assert_eq!(count(&f.s, "SELECT COUNT(*) FROM read_log"), 0);

    let req = f.inject("missing", WS, &[a], None);
    f.s.runtime().execute(
        "UPDATE runtime_recall_turn_versions SET version_internal_id=-100 WHERE recall_id=?1",
        [req.recall_id.as_ref().unwrap()],
    ).unwrap();
    assert!(matches!(f.s.memory_recall_current(&req, &p()), Err(MemoryError::Conflict(_))));
    assert_eq!(f.s.get_object(a).unwrap().unwrap().heat, 0.4);

    // 写入版本指针失败时，整轮记录回滚，旧轮次保留。
    let old = f.inject("rollback", WS, &[a], None);
    f.s.runtime().execute_batch(
        "CREATE TRIGGER synthetic_version_fault BEFORE INSERT ON runtime_recall_turn_versions
         BEGIN SELECT RAISE(ABORT,'synthetic version fault'); END;",
    ).unwrap();
    let ctx = RecallTurnContext {
        host: old.host.clone(), member: old.member.clone(), workspace: WS.into(),
        session_id: old.session_id.clone(), turn_id: "rollback".into(),
    };
    assert!(f.s.record_injected_recall_turn(&ctx, &[b], None).is_err());
    f.s.runtime().execute_batch("DROP TRIGGER synthetic_version_fault").unwrap();
    assert_eq!(f.s.memory_recall_current(&old, &p()).unwrap().items[0].body, "a");
}

#[test]
fn historical_expansion_still_honors_revocation_forget_deletion_and_expiry() {
    let mut f = F::new();
    let w = f.s.create_workspace("owner", WS, "workspace").unwrap();
    f.s.add_workspace_member("owner", w.internal_id, "alice").unwrap();
    let keep = f.add(Prefix::Lt, "keep", WS);
    let forget = f.add(Prefix::Lt, "forget", WS);
    let deleted = f.add(Prefix::Lt, "delete", WS);
    let expired = f.add(Prefix::St, "short", WS);
    let scope = RecallScope::new("alice", Some(WS));
    f.s.set_short_term_expiry(&scope, expired, T0, T0 + 1000, &p()).unwrap();
    let req = f.inject("protected", WS, &[keep, forget, deleted, expired], Some(T0 + 5000));

    f.s.forget_permanently(forget, &ForgetAuthorization {
        explicit: true, authorized_by: "alice".into(),
    }).unwrap();
    f.s.delete_object(deleted).unwrap();
    f.s.update_body(keep, "edited keep", &WriteContext::default()).unwrap();
    f.advance(1000);
    let mut forged = req.clone();
    forged.now_ms = T0;
    let got = f.s.memory_recall_current(&forged, &p()).unwrap();
    assert_eq!(got.items.iter().map(|i| i.body.as_str()).collect::<Vec<_>>(), vec!["keep"]);
    assert_eq!(got.filtered_unavailable, 3);

    f.s.remove_workspace_member("owner", w.internal_id, "alice").unwrap();
    let mut alias = forged.clone();
    alias.workspace = "d:/synthetic/project/".into();
    assert!(matches!(f.s.memory_recall_current(&alias, &p()), Err(MemoryError::Forbidden(_))));
    assert!(matches!(f.s.memory_recall_current(&forged, &p()), Err(MemoryError::Forbidden(_))));
    f.s.add_workspace_member("owner", w.internal_id, "alice").unwrap();

    f.advance(4000);
    assert!(matches!(f.s.memory_recall_current(&forged, &p()), Err(MemoryError::Conflict(_))));
    // 已观察到的过期不会因服务时钟短暂回拨而恢复。
    f.clock.0.store(T0 + 500, Ordering::SeqCst);
    assert!(f.s.memory_recall_current(&forged, &p()).is_err());
}

#[test]
fn caller_timestamps_cannot_change_service_expiry_or_maintenance() {
    let mut f = F::new();
    let st = f.add(Prefix::St, "short term", WS);
    let scope = RecallScope::new("alice", Some(WS));
    f.s.set_short_term_expiry(&scope, st, T0, T0 + 10 * MINUTE_MS, &p()).unwrap();
    let q = ExtendedRecallQuery::new(scope.clone(), None);

    // 调用方提前到未来，不能造成提前过期。
    let early = f.s.maintain_recall(&scope, T0 + 100 * HOUR_MS, &p()).unwrap();
    assert!(early.expired.is_empty());
    assert_eq!(f.s.recall_extended(&q, T0 + 100 * HOUR_MS, &p()).unwrap().len(), 1);
    let req = f.inject("future-caller", WS, &[st], Some(T0 + 20 * MINUTE_MS));
    let mut future = req.clone();
    future.now_ms = T0 + 100 * HOUR_MS;
    assert_eq!(f.s.memory_recall_current(&future, &p()).unwrap().items.len(), 1);

    f.advance(10 * MINUTE_MS);
    // 调用方回到过去，不能复活已过期记忆。
    assert!(f.s.recall_extended(&q, T0, &p()).unwrap().is_empty());
    assert!(f.s.access_memory(&scope, st, T0, &p()).is_err());
    assert!(f.s.set_short_term_expiry(&scope, st, T0, T0 + HOUR_MS, &p()).is_err());
    let mut past = req.clone();
    past.now_ms = T0;
    assert!(f.s.memory_recall_current(&past, &p()).unwrap().items.is_empty());
    let report = f.s.maintain_recall(&scope, T0, &p()).unwrap();
    assert_eq!(report.expired, vec![st]);
}

#[test]
fn cross_database_runtime_failure_retries_without_second_heating() {
    let mut f = F::new();
    let id = f.add(Prefix::Lt, "idempotent", WS);
    let req = f.inject("fault", WS, &[id, id], None);
    f.s.runtime().execute_batch(
        "CREATE TRIGGER synthetic_runtime_fault BEFORE INSERT ON runtime_recall_expansions
         BEGIN SELECT RAISE(ABORT,'synthetic runtime fault'); END;",
    ).unwrap();
    assert!(f.s.memory_recall_current(&req, &p()).is_err());
    let heated = f.s.get_object(id).unwrap().unwrap().heat;
    assert!((heated - 0.65).abs() < 1e-9);
    assert_eq!(count(&f.s, "SELECT COUNT(*) FROM recall_expansion_ledger"), 1);
    f.s.runtime().execute_batch("DROP TRIGGER synthetic_runtime_fault").unwrap();

    f.advance(31 * MINUTE_MS);
    let mut reopened = f.other();
    let retry = reopened.memory_recall_current(&req, &p()).unwrap();
    assert_eq!(retry.items.len(), 2);
    assert!(retry.items.iter().all(|i| !i.heated_this_call));
    assert!((f.s.get_object(id).unwrap().unwrap().heat - heated).abs() < 1e-9);

    // 同一逻辑轮次重新记录或使用等价工作区别名，也不能再次加热。
    f.advance(31 * MINUTE_MS);
    let replacement = f.inject("fault", "d:/synthetic/project/", &[id], None);
    let again = f.s.memory_recall_current(&replacement, &p()).unwrap();
    assert!(!again.items[0].heated_this_call);
    assert!((f.s.get_object(id).unwrap().unwrap().heat - heated).abs() < 1e-9);

    let next = f.inject("next-turn", WS, &[id], None);
    assert!(f.s.memory_recall_current(&next, &p()).unwrap().items[0].heated_this_call);
}

#[test]
fn core_ledger_failure_rolls_back_heating_and_concurrent_expansions_heat_once() {
    let mut f = F::new();
    let id = f.add(Prefix::Lt, "concurrent", WS);
    let req = f.inject("concurrent", WS, &[id], None);
    f.s.core().execute_batch(
        "CREATE TRIGGER synthetic_ledger_fault BEFORE INSERT ON recall_expansion_ledger
         BEGIN SELECT RAISE(ABORT,'synthetic ledger fault'); END;",
    ).unwrap();
    assert!(f.s.memory_recall_current(&req, &p()).is_err());
    assert_eq!(f.s.get_object(id).unwrap().unwrap().heat, 0.4);
    assert_eq!(count(&f.s, "SELECT COUNT(*) FROM read_log"), 0);
    f.s.core().execute_batch("DROP TRIGGER synthetic_ledger_fault").unwrap();

    let barrier = Arc::new(Barrier::new(4));
    let handles: Vec<_> = (0..4).map(|_| {
        let mut s = f.other();
        let req = req.clone();
        let b = barrier.clone();
        std::thread::spawn(move || {
            b.wait();
            s.memory_recall_current(&req, &p()).unwrap().items[0].heated_this_call
        })
    }).collect();
    let heated = handles.into_iter().map(|h| h.join().unwrap()).filter(|x| *x).count();
    assert_eq!(heated, 1);
    assert!((f.s.get_object(id).unwrap().unwrap().heat - 0.65).abs() < 1e-9);
    assert_eq!(count(&f.s, "SELECT COUNT(*) FROM read_log"), 1);

    f.s.forget_permanently(id, &ForgetAuthorization {
        explicit: true, authorized_by: "alice".into(),
    }).unwrap();
    assert_eq!(count(&f.s, "SELECT COUNT(*) FROM recall_expansion_ledger"), 0);
}

#[test]
fn heat_decays_only_over_distinct_active_hours() {
    let mut f = F::new();
    let id = f.add(Prefix::Lt, "effective time", WS);
    f.s.set_heat(id, 1.0).unwrap();
    let scope = RecallScope::new("alice", Some(WS));
    let mut q = ExtendedRecallQuery::new(scope.clone(), None);
    q.include_cold = true; q.text = Some("effective time".into());

    // 墙钟经过 30 天但没有活动：不衰减。维护本身也不计为活动。
    f.advance(30 * 24 * HOUR_MS);
    let idle = f.s.maintain_recall(&scope, T0, &p()).unwrap();
    assert!(idle.heat_changes.is_empty());
    assert_eq!(f.s.recall_extended(&q, T0, &p()).unwrap()[0].hit.heat, 1.0);
    assert_eq!(f.s.effective_hours_since(T0).unwrap(), 0);

    for hour in 1..=90 {
        f.advance(HOUR_MS);
        if hour % 2 == 0 {
            // 重复被动记录和重复活动在同一小时只算一次。
            f.s.record_read(id, Some("alice")).unwrap();
        } else {
            f.s.record_memory_activity().unwrap();
        }
        f.s.record_memory_activity().unwrap();
    }
    assert_eq!(f.s.effective_hours_since(T0).unwrap(), 90);
    let heat = f.s.recall_extended(&q, T0, &p()).unwrap()
        .into_iter().find(|h| h.hit.internal_id == id).unwrap().hit.heat;
    assert!((heat - 0.5).abs() < 1e-9, "{heat}");

    f.s.maintain_recall(&scope, 0, &p()).unwrap();
    assert!((f.s.get_object(id).unwrap().unwrap().heat - 0.5).abs() < 1e-9);
    let reopened = f.other();
    f.advance(100 * HOUR_MS);
    let heat = reopened.recall_extended(&q, 0, &p()).unwrap()
        .into_iter().find(|h| h.hit.internal_id == id).unwrap().hit.heat;
    assert!((heat - 0.5).abs() < 1e-9, "{heat}");
}
