//! R2 #188 正式采集修复的补充合成回归：持久 outbox 恢复、不可恢复时拒绝确认、不可变来源字段核对、时间来源缺失。
//! 只用合成数据与临时目录；故障用 SQLite 触发器模拟。

use std::sync::Arc;

use console_memory_v2::{
    Clock, FormalCaptureInput, MemoryStore, PayloadExclusionKind, SourceStatus, UtteranceOrigin,
    FORMAL_ACTIVATION_BEIJING_MS,
};
use tempfile::TempDir;

#[derive(Debug)]
struct FixedClock;
impl Clock for FixedClock {
    fn now_ms(&self) -> i64 {
        1_798_770_907_000
    }
}

fn store(d: &TempDir, a: &TempDir) -> MemoryStore {
    MemoryStore::open_with_anchor(d.path(), a.path(), Arc::new(FixedClock)).unwrap()
}

fn input() -> FormalCaptureInput {
    FormalCaptureInput {
        body: "synthetic-body".into(),
        host: "host".into(),
        member: "m".into(),
        workspace: "w".into(),
        session_id: "s".into(),
        source_uid: "u".into(),
        role: "user".into(),
        sequence: Some(1),
        source_offset: Some(10),
        source_version: "v1".into(),
        source_status: SourceStatus::Active,
        event_time_ms: Some(FORMAL_ACTIVATION_BEIJING_MS + 1),
        time_source: Some("synthetic-clock".into()),
        origin: UtteranceOrigin::ActualSpeech,
        freeze_cutoff_ms: None,
        payload_kind: PayloadExclusionKind::Allowed,
    }
}

fn origin_count(s: &MemoryStore, id: i64) -> i64 {
    s.core()
        .query_row(
            "SELECT count(*) FROM utterance_origin WHERE transcript_internal_id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap()
}

fn source_id(s: &MemoryStore) -> i64 {
    s.transcript()
        .query_row(
            "SELECT transcript_internal_id FROM formal_capture_sources WHERE source_uid = 'u'",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

fn interrupt_origin(s: &MemoryStore) {
    s.core()
        .execute_batch(
            "CREATE TRIGGER synthetic_origin_fault BEFORE INSERT ON utterance_origin BEGIN SELECT RAISE(ABORT,'synthetic interruption'); END;",
        )
        .unwrap();
}

#[test]
fn reopen_recovers_origin_from_outbox_and_confirm_requires_provenance() {
    let d = TempDir::new().unwrap();
    let a = TempDir::new().unwrap();
    let mut s = store(&d, &a);
    interrupt_origin(&s);
    assert!(s.capture_formal_synthetic(&input()).is_err());
    let id = source_id(&s);
    assert_eq!(origin_count(&s, id), 0);
    let status: String = s
        .transcript()
        .query_row(
            "SELECT status FROM formal_capture_outbox WHERE transcript_internal_id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(status, "pending", "outbox must be durable after the interruption");
    // 故障仍在时，确认不得成功。
    assert!(s.confirm_capture_cursor("host", "m", "w", "s", 10).is_err());
    assert_eq!(s.capture_cursor("host", "m", "w", "s").unwrap().committed_offset, None);
    s.core().execute_batch("DROP TRIGGER synthetic_origin_fault;").unwrap();
    drop(s);

    // 重开时按 outbox 补写 utterance_origin，不需要重放。
    let mut s = store(&d, &a);
    assert_eq!(origin_count(&s, id), 1);
    let status: String = s
        .transcript()
        .query_row(
            "SELECT status FROM formal_capture_outbox WHERE transcript_internal_id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(status, "applied");
    let replay = s.capture_formal_synthetic(&input()).unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.transcript_internal_id, id);
    let c = s.confirm_capture_cursor("host", "m", "w", "s", 10).unwrap();
    assert_eq!(c.committed_offset, Some(10));
    let n: i64 = s
        .transcript()
        .query_row("SELECT count(*) FROM transcript_entries", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1, "recovery must not duplicate the transcript row");
}

#[test]
fn unrecoverable_provenance_blocks_replay_and_confirm() {
    let d = TempDir::new().unwrap();
    let a = TempDir::new().unwrap();
    let mut s = store(&d, &a);
    interrupt_origin(&s);
    assert!(s.capture_formal_synthetic(&input()).is_err());
    let id = source_id(&s);
    s.core().execute_batch("DROP TRIGGER synthetic_origin_fault;").unwrap();
    // 模拟持久记录中没有任何可用来源分类：不能猜测补写。
    s.transcript()
        .execute("DELETE FROM formal_capture_outbox WHERE transcript_internal_id = ?1", [id])
        .unwrap();
    s.transcript()
        .execute(
            "UPDATE transcript_entries SET origin_classification = NULL WHERE internal_id = ?1",
            [id],
        )
        .unwrap();
    drop(s);

    let mut s = store(&d, &a);
    assert_eq!(origin_count(&s, id), 0);
    assert!(s.capture_formal_synthetic(&input()).is_err(), "replay must not succeed without provenance");
    assert!(s.confirm_capture_cursor("host", "m", "w", "s", 10).is_err());
    assert_eq!(s.capture_cursor("host", "m", "w", "s").unwrap().committed_offset, None);
    assert_eq!(origin_count(&s, id), 0);
}

#[test]
fn replay_compares_all_immutable_source_fields() {
    let d = TempDir::new().unwrap();
    let a = TempDir::new().unwrap();
    let mut s = store(&d, &a);
    s.capture_formal_synthetic(&input()).unwrap();

    let mut seq_only = input();
    seq_only.sequence = Some(1000);
    assert!(s.capture_formal_synthetic(&seq_only).is_err());

    let mut offset_only = input();
    offset_only.source_offset = Some(1000);
    assert!(s.capture_formal_synthetic(&offset_only).is_err());

    let mut role = input();
    role.role = "assistant".into();
    assert!(s.capture_formal_synthetic(&role).is_err());

    let mut time = input();
    time.event_time_ms = Some(FORMAL_ACTIVATION_BEIJING_MS + 2);
    assert!(s.capture_formal_synthetic(&time).is_err());

    let mut ts = input();
    ts.time_source = Some("other-clock".into());
    assert!(s.capture_formal_synthetic(&ts).is_err());

    let mut origin = input();
    origin.origin = UtteranceOrigin::ExplicitSource;
    assert!(s.capture_formal_synthetic(&origin).is_err());

    let c = s.capture_cursor("host", "m", "w", "s").unwrap();
    assert_eq!(c.pending_offset, Some(10));
    let stored: (Option<i64>, Option<i64>) = s
        .transcript()
        .query_row(
            "SELECT sequence, source_offset FROM formal_capture_sources WHERE source_uid = 'u'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(stored, (Some(1), Some(10)));

    // 完全相同的重放仍然幂等。
    let same = s.capture_formal_synthetic(&input()).unwrap();
    assert!(same.replayed);

    // 来源状态是生命周期状态：deleted 仍按原行为记录。
    let mut deleted = input();
    deleted.source_status = SourceStatus::Deleted;
    let del = s.capture_formal_synthetic(&deleted).unwrap();
    assert_eq!(del.source_status, SourceStatus::Deleted);
}

#[test]
fn blank_time_source_is_rejected_and_nothing_is_written() {
    let d = TempDir::new().unwrap();
    let a = TempDir::new().unwrap();
    let mut s = store(&d, &a);
    let mut blank = input();
    blank.time_source = Some("   ".into());
    assert!(s.capture_formal_synthetic(&blank).is_err());
    let mut missing = input();
    missing.time_source = None;
    assert!(s.capture_formal_synthetic(&missing).is_err());
    let n: i64 = s
        .transcript()
        .query_row("SELECT count(*) FROM formal_capture_sources", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
    assert_eq!(s.capture_cursor("host", "m", "w", "s").unwrap().pending_offset, None);
}

#[test]
fn confirm_is_blocked_while_another_capture_in_cursor_lacks_origin() {
    let d = TempDir::new().unwrap();
    let a = TempDir::new().unwrap();
    let mut s = store(&d, &a);
    s.capture_formal_synthetic(&input()).unwrap();
    assert_eq!(s.capture_cursor("host", "m", "w", "s").unwrap().pending_offset, Some(10));
    interrupt_origin(&s);
    let mut second = input();
    second.source_uid = "u2".into();
    second.sequence = Some(2);
    second.source_offset = Some(20);
    assert!(s.capture_formal_synthetic(&second).is_err());
    // pending 仍为 10，但同一 cursor 下 u2 缺 utterance_origin：确认 10 必须被拒绝。
    assert!(s.confirm_capture_cursor("host", "m", "w", "s", 10).is_err());
    assert_eq!(s.capture_cursor("host", "m", "w", "s").unwrap().committed_offset, None);
    s.core().execute_batch("DROP TRIGGER synthetic_origin_fault;").unwrap();
    let c = s.confirm_capture_cursor("host", "m", "w", "s", 10).unwrap();
    assert_eq!(c.committed_offset, Some(10));
    let missing: i64 = s
        .transcript()
        .query_row(
            "SELECT count(*) FROM formal_capture_sources f WHERE NOT EXISTS (SELECT 1 FROM formal_capture_sources)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(missing, 0);
    let origins: i64 = s
        .core()
        .query_row("SELECT count(*) FROM utterance_origin", [], |r| r.get(0))
        .unwrap();
    assert_eq!(origins, 2);
}
