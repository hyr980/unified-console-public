//! 第三阶段与正式采集合成接口的隔离测试。只用合成数据与临时目录。

use std::sync::Arc;

use console_memory_v2::{
    CaptureMode, Clock, FormalCaptureInput, MemoryLayer, MemoryStore, PayloadExclusionKind, Prefix,
    RecallQuery, SourceStatus, TranscriptCaptureInput, UtteranceOrigin, WriteContext,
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

fn create(s: &mut MemoryStore, prefix: Prefix, body: &str, member: &str, ws: &str) -> i64 {
    let id = s
        .create_object(prefix, body, &WriteContext::default())
        .unwrap()
        .objects[0]
        .internal_id;
    s.register_layer_scope(id, member, ws).unwrap();
    id
}

#[test]
fn layers_temperature_episode_topic_emotion_and_recall() {
    let d = TempDir::new().unwrap();
    let a = TempDir::new().unwrap();
    let mut s = store(&d, &a);

    let pm = create(&mut s, Prefix::Pm, "synthetic-permanent", "m1", "ws");
    let st = create(&mut s, Prefix::St, "synthetic-short alpha", "m1", "ws");
    let hot = create(&mut s, Prefix::Lt, "synthetic-long alpha hot", "m1", "ws");
    let cold = create(&mut s, Prefix::Lt, "synthetic-long alpha cold", "m1", "ws");
    let ep = create(&mut s, Prefix::Ep, "synthetic-episode alpha", "m1", "ws");
    let tp = create(&mut s, Prefix::Tp, "synthetic-topic alpha", "m1", "ws");
    let ev = create(&mut s, Prefix::Ev, "synthetic-event alpha", "m1", "ws");
    let _other = create(&mut s, Prefix::Pm, "synthetic-other-member", "m2", "ws");

    assert_eq!(s.register_layer_scope(pm, "m1", "ws").unwrap(), MemoryLayer::Permanent);
    let versions_before = s.version_count(hot).unwrap();
    s.set_heat(hot, 5.0).unwrap();
    s.set_heat(cold, 0.02).unwrap(); // R2 <5% not obsolete absolute 1.0 threshold
    assert_eq!(s.version_count(hot).unwrap(), versions_before, "heat must not create versions");
    assert_eq!(s.long_term_temperature(hot).unwrap(), Some(console_memory_v2::Temperature::Hot));
    assert_eq!(s.long_term_temperature(cold).unwrap(), Some(console_memory_v2::Temperature::Cold));
    assert_eq!(s.long_term_temperature(st).unwrap(), None);

    // 情景证据：raw 原话只作为证据引用，保留 raw 标记。
    let raw = s
        .capture_transcript(&TranscriptCaptureInput {
            body: "synthetic-old-raw".into(),
            event_time_ms: FORMAL_ACTIVATION_BEIJING_MS - 1,
            origin: UtteranceOrigin::UnknownPurpose,
            source_label: Some("legacy".into()),
            freeze_cutoff_ms: None,
            payload_kind: PayloadExclusionKind::Allowed,
        })
        .unwrap();
    assert_eq!(raw.capture_mode, CaptureMode::Raw);
    s.link_episode_evidence(ep, raw.internal_id).unwrap();
    assert!(s.link_episode_evidence(st, raw.internal_id).is_err());
    let ev_rows = s.episode_evidence(ep).unwrap();
    assert_eq!(ev_rows.len(), 1);
    assert_eq!(ev_rows[0].1, "raw");

    s.attach_event_to_topic(ev, tp).unwrap();
    assert_eq!(s.topic_events(tp).unwrap(), vec![ev]);
    assert!(s.attach_event_to_topic(tp, ev).is_err());

    s.record_emotion("m1", "calm", 0.4, Some(ep)).unwrap();
    assert!(s.record_emotion("m1", "bad", 1.5, None).is_err());
    assert_eq!(s.list_emotions("m1").unwrap().len(), 1);
    assert!(d.path().join("emotion").join("emotion.db").exists());

    let hits = s
        .recall(&RecallQuery {
            member: "m1".into(),
            workspace: Some("ws".into()),
            text: Some("alpha".into()),
            include_cold: false,
            limit: 20,
        })
        .unwrap();
    let ids: Vec<i64> = hits.iter().map(|h| h.internal_id).collect();
    assert_eq!(ids[0], pm, "permanent memory is recalled first");
    assert!(ids.contains(&st) && ids.contains(&hot) && ids.contains(&ep));
    assert!(ids.contains(&tp) && ids.contains(&ev));
    assert!(!ids.contains(&cold), "cold long-term excluded by default");
    assert!(hits.iter().all(|h| h.member == "m1"));

    let with_cold = s
        .recall(&RecallQuery {
            member: "m1".into(),
            workspace: None,
            text: Some("alpha".into()),
            include_cold: true,
            limit: 20,
        })
        .unwrap();
    assert!(with_cold.iter().any(|h| h.internal_id == cold));

    // 遗忘后不再召回。
    s.forget_permanently(
        st,
        &console_memory_v2::ForgetAuthorization {
            explicit: true,
            authorized_by: "synthetic-owner".into(),
        },
    )
    .unwrap();
    let after = s
        .recall(&RecallQuery {
            member: "m1".into(),
            workspace: None,
            text: None,
            include_cold: true,
            limit: 20,
        })
        .unwrap();
    assert!(!after.iter().any(|h| h.internal_id == st));
}

fn formal(session: &str, uid: &str, version: &str, body: &str, offset: i64) -> FormalCaptureInput {
    FormalCaptureInput {
        body: body.into(),
        host: "synthetic-host".into(),
        member: "m1".into(),
        workspace: "ws".into(),
        session_id: session.into(),
        source_uid: uid.into(),
        role: "user".into(),
        sequence: Some(offset),
        source_offset: Some(offset),
        source_version: version.into(),
        source_status: SourceStatus::Active,
        event_time_ms: Some(FORMAL_ACTIVATION_BEIJING_MS + 10),
        time_source: Some("synthetic-host-clock".into()),
        origin: UtteranceOrigin::ActualSpeech,
        freeze_cutoff_ms: None,
        payload_kind: PayloadExclusionKind::Allowed,
    }
}

fn tx_count(s: &MemoryStore) -> i64 {
    s.transcript()
        .query_row("SELECT count(*) FROM transcript_entries", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn formal_capture_synthetic_identity_replay_rewrite_cursor_and_machine_role() {
    let d = TempDir::new().unwrap();
    let a = TempDir::new().unwrap();
    let mut s = store(&d, &a);

    let first = s.capture_formal_synthetic(&formal("s1", "u1", "v1", "same body", 10)).unwrap();
    assert!(!first.replayed);
    let replay = s.capture_formal_synthetic(&formal("s1", "u1", "v1", "same body", 10)).unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.transcript_internal_id, first.transcript_internal_id);
    assert_eq!(tx_count(&s), 1);

    // 同版本不同内容：显式冲突。
    assert!(s
        .capture_formal_synthetic(&formal("s1", "u1", "v1", "changed body", 10))
        .is_err());

    // 不按正文跨会话去重。
    let other_session = s.capture_formal_synthetic(&formal("s2", "u9", "v1", "same body", 1)).unwrap();
    assert_ne!(other_session.transcript_internal_id, first.transcript_internal_id);
    assert_eq!(tx_count(&s), 2);

    // 源改写：新版本，旧版本 superseded。
    let rewritten = s.capture_formal_synthetic(&formal("s1", "u1", "v2", "rewritten body", 11)).unwrap();
    assert_eq!(rewritten.superseded_previous, 1);
    let rows = s.list_formal_capture_sources("synthetic-host", "s1").unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].3, "superseded");
    assert_eq!(rows[1].3, "active");

    // 删除状态记录。
    let mut deleted = formal("s1", "u2", "v1", "to be deleted", 12);
    deleted.source_status = SourceStatus::Deleted;
    let del = s.capture_formal_synthetic(&deleted).unwrap();
    assert_eq!(del.source_status, SourceStatus::Deleted);

    // 机器信号不记为 user。
    let mut machine = formal("s1", "u3", "v1", "machine signal", 13);
    machine.origin = UtteranceOrigin::MachineInjection;
    machine.role = "user".into();
    let m = s.capture_formal_synthetic(&machine).unwrap();
    assert_eq!(m.recorded_role, "machine");

    // cursor 只在确认后前移。
    let c = s.capture_cursor("synthetic-host", "m1", "ws", "s1").unwrap();
    assert_eq!(c.committed_offset, None);
    assert_eq!(c.pending_offset, Some(13));
    assert!(s.confirm_capture_cursor("synthetic-host", "m1", "ws", "s1", 99).is_err());
    let c = s.confirm_capture_cursor("synthetic-host", "m1", "ws", "s1", 12).unwrap();
    assert_eq!(c.committed_offset, Some(12));
    assert!(s.confirm_capture_cursor("synthetic-host", "m1", "ws", "s1", 11).is_err());

    // 缺少时间不捏造。
    let mut no_time = formal("s1", "u4", "v1", "no time", 14);
    no_time.event_time_ms = None;
    assert!(s.capture_formal_synthetic(&no_time).is_err());
}
