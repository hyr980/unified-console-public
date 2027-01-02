use console_memory_v2::lane4_host_capture;

use std::fs::OpenOptions;
use std::io::Write;
use std::sync::Arc;

use console_memory_v2::{MemoryStore, SystemClock};
use tempfile::TempDir;

use lane4_host_capture::{
    get_host_file_state, list_capture_anomalies, list_capture_branches, scan_host_session_file,
    HostCaptureConfig, HostKind,
};

fn open_test_store(tmp: &TempDir) -> MemoryStore {
    MemoryStore::open_with_anchor(
        tmp.path().join("v2-data"),
        tmp.path().join("v2-anchor"),
        Arc::new(SystemClock),
    )
    .expect("open test store")
}

#[test]
fn mg01_codex_full_incremental_partial_line_noise_and_machine_injection() {
    let tmp = TempDir::new().unwrap();
    let mut store = open_test_store(&tmp);
    let file = tmp.path().join("rollout.jsonl");

    // Initial file: noise (compacted, reasoning, function_call, developer, commentary, system block)
    // + real user message (with spaces & emoji) + an unverified quoted wake-like message + final assistant reply
    let initial_lines = [
        r#"{"timestamp":"2026-12-23T03:00:00Z","ordinal":1,"type":"compacted","payload":{"replacement_history":[{"body":"ignored"}]}}"#,
        r#"{"timestamp":"2026-12-23T03:00:01Z","ordinal":2,"type":"response_item","payload":{"type":"reasoning","content":"secret thought"}}"#,
        r#"{"timestamp":"2026-12-23T03:00:02Z","ordinal":3,"type":"response_item","payload":{"type":"function_call","name":"shell"}}"#,
        r#"{"timestamp":"2026-12-23T03:00:03Z","ordinal":4,"type":"response_item","payload":{"type":"message","role":"user","id":"u4","content":[{"type":"input_text","text":"  用户原话😆\n  保留缩进  "}]}}"#,
        r#"{"timestamp":"2026-12-23T03:00:04Z","ordinal":5,"type":"response_item","payload":{"type":"message","role":"user","id":"u5","content":[{"type":"input_text","text":"<permissions instructions> system block"}]}}"#,
        r#"{"timestamp":"2026-12-23T03:00:05Z","ordinal":6,"type":"response_item","payload":{"type":"message","role":"user","id":"u6","content":[{"type":"input_text","text":"【办公室唤醒｜msg_01TEST】请核对清单"}]}}"#,
        r#"{"timestamp":"2026-12-23T03:00:06Z","ordinal":7,"type":"response_item","payload":{"type":"message","role":"assistant","id":"a7","phase":"commentary","content":[{"type":"output_text","text":"中间播报"}]}}"#,
        r#"{"timestamp":"2026-12-23T03:00:07Z","ordinal":8,"type":"response_item","payload":{"type":"message","role":"assistant","id":"a8","phase":"final_answer","content":[{"type":"output_text","text":"正式回复正文"}]}}"#,
        r#"{"timestamp":"2026-12-23T03:00:08Z","ordinal":9,"type":"response_item","payload":{"type":"message","role":"developer","id":"d9","content":[{"type":"input_text","text":"dev prompt"}]}}"#,
    ];
    std::fs::write(&file, format!("{}
", initial_lines.join("
"))).unwrap();

    let cfg = HostCaptureConfig {
        host: HostKind::Codex,
        member: "codex-synth".into(),
        workspace: "ws-synth".into(),
        session_id: "sess-codex-1".into(),
        freeze_cutoff_ms: None,
        fail_after_n_ingests: None,
    };

    let out1 = scan_host_session_file(&mut store, &file, &cfg, 1_798_790_001_000).unwrap();
    assert_eq!(out1.new_ingested, 3); // u4, u6 (machine wake), a8
    assert_eq!(out1.filtered_noise, 6);
    assert_eq!(out1.partial_bytes_deferred, 0);
    assert!(!out1.needs_review);

    // The old scanner has no provenance sidecar. A user quoting an office marker
    // must retain the native role; only the strict verified adapter can label machine.
    let wake_role: String = store
        .transcript()
        .query_row(
            "SELECT role FROM formal_capture_sources WHERE source_uid = 'ord:6:id:u6'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(wake_role, "user", "body wording alone cannot classify a machine envelope");

    // Verify verbatim body preserved for u4 (spaces, newline, emoji)
    let u4_iid: i64 = store
        .transcript()
        .query_row(
            "SELECT transcript_internal_id FROM formal_capture_sources WHERE source_uid = 'ord:4:id:u4'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let u4_entry = store.get_transcript(u4_iid).unwrap().unwrap();
    assert_eq!(u4_entry.body.as_deref(), Some("  用户原话😆
  保留缩进  "));

    // Append a trailing PARTIAL line (no trailing newline) -> must defer and NOT advance cursor!
    let prev_offset = out1.committed_byte_offset;
    let partial_head = r#"{"timestamp":"2026-12-23T03:00:09Z","ordinal":10,"type":"response_item","payload":{"type":"message","role":"user","id":"u10","content":[{"type":"input_text","text":"半行"#;
    {
        let mut f = OpenOptions::new().append(true).open(&file).unwrap();
        f.write_all(partial_head.as_bytes()).unwrap();
    }
    let out2 = scan_host_session_file(&mut store, &file, &cfg, 1_798_790_002_000).unwrap();
    assert_eq!(out2.new_ingested, 0);
    assert_eq!(out2.partial_bytes_deferred, partial_head.len());
    assert_eq!(out2.committed_byte_offset, prev_offset);

    // Complete the partial line -> next scan ingests u10 cleanly!
    {
        let mut f = OpenOptions::new().append(true).open(&file).unwrap();
        f.write_all(concat!(r#"补全"}]}}"#, "\n").as_bytes()).unwrap();
    }
    let out3 = scan_host_session_file(&mut store, &file, &cfg, 1_798_790_003_000).unwrap();
    assert_eq!(out3.new_ingested, 1);
    assert_eq!(out3.partial_bytes_deferred, 0);
    assert!(out3.committed_byte_offset > prev_offset);
}

#[test]
fn mg01_antigravity_unwrap_and_cross_session_member_isolation() {
    let tmp = TempDir::new().unwrap();
    let mut store = open_test_store(&tmp);

    let agy_lines = [
        r#"{"step_index":0,"source":"SYSTEM_SDK","type":"SYSTEM_MESSAGE","created_at":"2026-12-23T03:00:00Z","content":"sys"}"#,
        r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-23T03:00:01Z","content":"<USER_REQUEST>\n完全相同的正文\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nx</ADDITIONAL_METADATA>"}"#,
        r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-23T03:00:02Z","content":"AGY正式回答","thinking":"绝不入库的内部推理"}"#,
    ];
    let file_a = tmp.path().join("agy-a.jsonl");
    let file_b = tmp.path().join("agy-b.jsonl");
    let body = format!("{}
", agy_lines.join("
"));
    std::fs::write(&file_a, &body).unwrap();
    std::fs::write(&file_b, &body).unwrap();

    let cfg_a = HostCaptureConfig {
        host: HostKind::Antigravity,
        member: "member-a".into(),
        workspace: "ws-1".into(),
        session_id: "agy-sess-1".into(),
        freeze_cutoff_ms: None,
        fail_after_n_ingests: None,
    };
    let cfg_b = HostCaptureConfig {
        host: HostKind::Antigravity,
        member: "member-b".into(),
        workspace: "ws-1".into(),
        session_id: "agy-sess-2".into(),
        freeze_cutoff_ms: None,
        fail_after_n_ingests: None,
    };

    let ra = scan_host_session_file(&mut store, &file_a, &cfg_a, 1_798_790_001_000).unwrap();
    let rb = scan_host_session_file(&mut store, &file_b, &cfg_b, 1_798_790_002_000).unwrap();
    assert_eq!(ra.new_ingested, 2);
    assert_eq!(rb.new_ingested, 2);

    // Identical text across different sessions/members MUST NOT merge!
    let count_same_text: i64 = store
        .transcript()
        .query_row(
            "SELECT COUNT(*) FROM transcript_entries WHERE body = '完全相同的正文'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count_same_text, 2);

    // Thinking must NEVER be stored
    let thinking_hits: i64 = store
        .transcript()
        .query_row(
            "SELECT COUNT(*) FROM transcript_entries WHERE body LIKE '%内部推理%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(thinking_hits, 0);
}

#[test]
fn mg01_file_truncation_and_inplace_rewrite_supersede_with_review_flag() {
    let tmp = TempDir::new().unwrap();
    let mut store = open_test_store(&tmp);
    let file = tmp.path().join("codex-anomaly.jsonl");

    let l1 = r#"{"timestamp":"2026-12-23T04:00:01Z","ordinal":1,"type":"response_item","payload":{"type":"message","role":"user","id":"m1","content":[{"type":"input_text","text":"第一条原话"}]}}"#;
    let l2 = r#"{"timestamp":"2026-12-23T04:00:02Z","ordinal":2,"type":"response_item","payload":{"type":"message","role":"assistant","id":"m2","content":[{"type":"output_text","text":"第二条原话"}]}}"#;
    std::fs::write(&file, format!("{l1}
{l2}
")).unwrap();

    let cfg = HostCaptureConfig {
        host: HostKind::Codex,
        member: "m1".into(),
        workspace: "ws1".into(),
        session_id: "sess-anom".into(),
        freeze_cutoff_ms: None,
        fail_after_n_ingests: None,
    };

    let s1 = scan_host_session_file(&mut store, &file, &cfg, 1_798_790_010_000).unwrap();
    assert_eq!(s1.new_ingested, 2);
    assert!(!s1.truncated && !s1.rewritten && !s1.needs_review);

    // 1) Truncate file back to just l1 (shorter than committed_byte_offset)
    std::fs::write(&file, format!("{l1}
")).unwrap();
    let s2 = scan_host_session_file(&mut store, &file, &cfg, 1_798_790_011_000).unwrap();
    assert!(s2.truncated);
    assert!(s2.needs_review);
    assert_eq!(s2.replayed, 1);
    assert_eq!(s2.new_ingested, 0);

    // 2) In-place rewrite: l1's body is altered AND l2 is appended so file_len >= committed_byte_offset
    let l1_rewritten = r#"{"timestamp":"2026-12-23T04:00:01Z","ordinal":1,"type":"response_item","payload":{"type":"message","role":"user","id":"m1","content":[{"type":"input_text","text":"第一条被改写后的原话"}]}}"#;
    std::fs::write(&file, format!("{l1_rewritten}
{l2}
")).unwrap();
    let s3 = scan_host_session_file(&mut store, &file, &cfg, 1_798_790_012_000).unwrap();
    assert!(s3.rewritten);
    assert!(s3.needs_review);
    assert_eq!(s3.superseded, 1);
    assert_eq!(s3.new_ingested, 1); // new version of m1
    assert_eq!(s3.replayed, 1); // m2 replayed idempotently

    let anomalies =
        list_capture_anomalies(&store, HostKind::Codex, "m1", "ws1", "sess-anom").unwrap();
    assert!(anomalies.iter().any(|a| a.kind == "truncated" && a.needs_review));
    assert!(anomalies.iter().any(|a| a.kind == "rewritten" && a.needs_review));

    // Both old (superseded) and new (active) versions of m1 must exist in formal_capture_sources
    let m1_versions: i64 = store
        .transcript()
        .query_row(
            "SELECT COUNT(*) FROM formal_capture_sources WHERE session_id = 'sess-anom' AND source_uid = 'ord:1:id:m1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(m1_versions, 2);
}

#[test]
fn mg01_dsh_branch_switch_and_fork_preserve_history_and_mark_review() {
    let tmp = TempDir::new().unwrap();
    let mut store = open_test_store(&tmp);
    let file = tmp.path().join("session.v4.jsonl");

    let initial = [
        r#"{"type":"session","version":4,"id":"dsh-1","cwd":"D:\\ws"}"#,
        r#"{"type":"message","id":"n1","parentId":null,"branchId":"main","role":"user","content":"起点问题","tsMs":1797970100000}"#,
        r#"{"type":"message","id":"n2","parentId":"n1","branchId":"main","role":"assistant","content":"主分支回答1","tsMs":1797970101000}"#,
        r#"{"type":"message","id":"n3","parentId":"n2","branchId":"main","role":"user","content":"主分支追问","tsMs":1797970102000}"#,
    ];
    std::fs::write(&file, format!("{}
", initial.join("
"))).unwrap();

    let cfg = HostCaptureConfig {
        host: HostKind::DeepSeekHarness,
        member: "dsh-synth".into(),
        workspace: "ws-dsh".into(),
        session_id: "dsh-1".into(),
        freeze_cutoff_ms: None,
        fail_after_n_ingests: None,
    };

    let r1 = scan_host_session_file(&mut store, &file, &cfg, 1_798_790_020_000).unwrap();
    assert_eq!(r1.new_ingested, 3);
    assert!(!r1.branch_switched);

    // Append a forked branch from n2 ("branch-b")
    {
        let mut f = OpenOptions::new().append(true).open(&file).unwrap();
        writeln!(
            f,
            r#"{{"type":"message","id":"n4","parentId":"n2","branchId":"branch-b","role":"user","content":"分支B的新追问","tsMs":1797970105000}}"#
        )
        .unwrap();
    }

    let r2 = scan_host_session_file(&mut store, &file, &cfg, 1_798_790_021_000).unwrap();
    assert!(r2.branch_switched);
    assert!(r2.needs_review);
    assert_eq!(r2.new_ingested, 1);

    let branches =
        list_capture_branches(&store, HostKind::DeepSeekHarness, "dsh-synth", "ws-dsh", "dsh-1")
            .unwrap();
    let n3 = branches.iter().find(|b| b.node_id == "n3").unwrap();
    let n4 = branches.iter().find(|b| b.node_id == "n4").unwrap();
    assert_eq!(n3.status, "superseded_branch");
    assert_eq!(n4.status, "active");

    // Original n3 transcript must still be preserved (never silently deleted!)
    let n3_tx = store.get_transcript(n3.transcript_internal_id).unwrap().unwrap();
    assert_eq!(n3_tx.body.as_deref(), Some("主分支追问"));
}

#[test]
fn mg01_cursor_never_advances_without_confirmed_ingest_and_recovers_idempotently() {
    let tmp = TempDir::new().unwrap();
    let mut store = open_test_store(&tmp);
    let file = tmp.path().join("codex-fault.jsonl");

    let lines = [
        r#"{"timestamp":"2026-12-23T05:00:01Z","ordinal":1,"type":"response_item","payload":{"type":"message","role":"user","id":"f1","content":[{"type":"input_text","text":"消息1"}]}}"#,
        r#"{"timestamp":"2026-12-23T05:00:02Z","ordinal":2,"type":"response_item","payload":{"type":"message","role":"assistant","id":"f2","content":[{"type":"output_text","text":"消息2"}]}}"#,
        r#"{"timestamp":"2026-12-23T05:00:03Z","ordinal":3,"type":"response_item","payload":{"type":"message","role":"user","id":"f3","content":[{"type":"input_text","text":"消息3"}]}}"#,
    ];
    std::fs::write(&file, format!("{}
", lines.join("
"))).unwrap();

    let faulty_cfg = HostCaptureConfig {
        host: HostKind::Codex,
        member: "m-fault".into(),
        workspace: "ws-fault".into(),
        session_id: "sess-fault".into(),
        freeze_cutoff_ms: None,
        fail_after_n_ingests: Some(1),
    };

    let err = scan_host_session_file(&mut store, &file, &faulty_cfg, 1_798_790_030_000);
    assert!(err.is_err(), "expected injected capture failure");

    // Cursor MUST NOT be confirmed and file state MUST NOT have advanced!
    let st_after_fail = get_host_file_state(
        &store,
        HostKind::Codex,
        "m-fault",
        "ws-fault",
        "sess-fault",
    )
    .unwrap();
    assert!(st_after_fail.is_none(), "file state must not advance on failed scan");

    let cursor_after_fail = store
        .capture_cursor("codex", "m-fault", "ws-fault", "sess-fault")
        .unwrap();
    assert_eq!(cursor_after_fail.committed_offset, None);
    assert!(cursor_after_fail.pending_offset.is_some());

    // Retry cleanly without fault injection: f1 replays idempotently, f2 & f3 ingest, cursor confirms!
    let clean_cfg = HostCaptureConfig {
        fail_after_n_ingests: None,
        ..faulty_cfg
    };
    let ok = scan_host_session_file(&mut store, &file, &clean_cfg, 1_798_790_031_000).unwrap();
    assert_eq!(ok.replayed, 1);
    assert_eq!(ok.new_ingested, 2);

    let cursor_after_ok = store
        .capture_cursor("codex", "m-fault", "ws-fault", "sess-fault")
        .unwrap();
    assert!(cursor_after_ok.committed_offset.is_some());
    assert_eq!(
        cursor_after_ok.committed_offset,
        Some(ok.monotonic_cursor_offset)
    );
}
