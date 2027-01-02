// SPDX-License-Identifier: GPL-3.0-only
//! Lane 2 关键路径合成测试：覆盖 MT-01、WS-02、HO-02。
//! 以正式公开模块进行集成测试，避免重复编译内部事务实现。

use console_memory_v2::{lane2_maint, lane2_workspace_chain, lane2_auto_handover};

use std::sync::Arc;

use console_memory_v2::{
    Clock, FormalCaptureInput, MemoryError, MemoryStore, PayloadExclusionKind, Prefix, SourceStatus,
    UtteranceOrigin, WriteContext,
};
use lane2_auto_handover::*;
use lane2_maint::*;
use lane2_workspace_chain::*;
use tempfile::TempDir;

struct FixedClock(i64);
impl Clock for FixedClock {
    fn now_ms(&self) -> i64 {
        self.0
    }
}

fn open_isolated(now_ms: i64) -> (TempDir, MemoryStore) {
    let dir = TempDir::new().expect("tempdir");
    let anchor = dir.path().join("anchor");
    let data = dir.path().join("data");
    let mut store = MemoryStore::open_with_anchor(&data, &anchor, Arc::new(FixedClock(now_ms)))
        .expect("open store");
    init_lane2_maint(&mut store).expect("init maint");
    init_lane2_workspace_chain(&mut store).expect("init ws chain");
    init_lane2_auto_handover(&mut store).expect("init auto handover");
    (dir, store)
}

fn insert_tx(
    store: &mut MemoryStore,
    member: &str,
    workspace: &str,
    session_id: &str,
    uid: &str,
    body: &str,
    created_at_ms: i64,
) -> i64 {
    let outcome = store
        .capture_formal_synthetic(&FormalCaptureInput {
            body: body.into(),
            host: "synthetic-host".into(),
            member: member.into(),
            workspace: workspace.into(),
            session_id: session_id.into(),
            source_uid: uid.into(),
            role: "user".into(),
            sequence: None,
            source_offset: None,
            source_version: "v1".into(),
            source_status: SourceStatus::Active,
            event_time_ms: Some(created_at_ms),
            time_source: Some("synthetic".into()),
            origin: UtteranceOrigin::ActualSpeech,
            freeze_cutoff_ms: None,
            payload_kind: PayloadExclusionKind::Allowed,
        })
        .expect("capture formal synthetic");
    // 调整 created_at_ms 以便精确验证 6 小时等时间阈值
    store
        .transcript()
        .execute(
            "UPDATE transcript_entries SET created_at_ms = ?1 WHERE internal_id = ?2",
            rusqlite::params![created_at_ms, outcome.transcript_internal_id],
        )
        .expect("adjust transcript created_at_ms");
    outcome.transcript_internal_id
}

fn grant_all(
    store: &mut MemoryStore,
    grant_id: &str,
    member: &str,
    session_id: &str,
    now_ms: i64,
) -> MaintainerCredentials {
    grant_maintainer(
        store,
        &MaintainerGrantInput {
            grant_id: grant_id.into(),
            member: member.into(),
            allowed_session_id: session_id.into(),
            scope_member: None,
            scope_workspace: None,
            allowed_actions: vec!["*".into()],
            granted_by: "owner-synthetic".into(),
            granted_at_ms: now_ms,
            expires_at_ms: None,
        },
    )
    .expect("grant maintainer");
    MaintainerCredentials {
        grant_id: grant_id.into(),
        member: member.into(),
        session_id: session_id.into(),
    }
}

// ============================================================================
// MT-01: 维护调度、lease、专门授权、阈值、公平/可续/幂等、独立复核时间
// ============================================================================

#[test]
fn mt01_hourly_poll_idle_does_not_claim_lease_and_no_maintainer_does_not_block_normal_use() {
    let t0 = 1_800_000_000_000i64;
    let (_dir, mut store) = open_isolated(t0);
    let policy = MaintenancePolicy::default();
    let creds = grant_all(&mut store, "grant-1", "alice", "sess-maint-alice", t0);

    // 1. 仅 3 条原话、1 个会话、刚产生：未达 12条/3会话/6h 阈值 -> 每小时查返回 Idle，不领 lease
    for i in 0..3 {
        insert_tx(&mut store, "alice", "ws-a", "s1", &format!("u{i}"), "hello", t0);
    }
    let out = hourly_poll_and_claim(
        &mut store,
        &HourlyPollRequest {
            poll_key: "hourly-global".into(),
            lease_key: "global-maint".into(),
            now_ms: t0,
            force_check: false,
            maintainer: Some(creds.clone()),
        },
        &policy,
    )
    .expect("poll idle");
    assert!(matches!(out, HourlyPollOutcome::Idle { .. }));

    // 确认未产生任何 lease 记录
    let lease_count: i64 = store
        .core()
        .query_row("SELECT COUNT(*) FROM lane2_maint_leases", [], |r| r.get(0))
        .unwrap();
    assert_eq!(lease_count, 0, "idle poll must not acquire a lease");

    // 2. 未满 1 小时再查 -> TooSoon
    let too_soon = hourly_poll_and_claim(
        &mut store,
        &HourlyPollRequest {
            poll_key: "hourly-global".into(),
            lease_key: "global-maint".into(),
            now_ms: t0 + HOUR_MS - 1_000,
            force_check: false,
            maintainer: Some(creds.clone()),
        },
        &policy,
    )
    .expect("too soon");
    assert!(matches!(too_soon, HourlyPollOutcome::TooSoon { .. }));

    // 3. 满 6 小时后触发提取，但无维护者配置（maintainer: None）-> WorkPendingNoMaintainer，不影响正常读写
    let no_maint = hourly_poll_and_claim(
        &mut store,
        &HourlyPollRequest {
            poll_key: "hourly-global".into(),
            lease_key: "global-maint".into(),
            now_ms: t0 + 6 * HOUR_MS,
            force_check: false,
            maintainer: None,
        },
        &policy,
    )
    .expect("no maintainer should not error");
    assert!(matches!(
        no_maint,
        HourlyPollOutcome::WorkPendingNoMaintainer { .. }
    ));

    // 正常写入记忆完全不受无维护者影响
    let commit = store
        .create_object(Prefix::St, "normal user memory works", &WriteContext::default())
        .expect("normal write succeeds without maintainer");
    assert!(commit.objects[0].display_id.starts_with("ST-"));
}

#[test]
fn mt01_dedicated_maintainer_authorization_same_member_different_session_and_revocation() {
    let t0 = 1_800_000_000_000i64;
    let (_dir, mut store) = open_isolated(t0);
    let policy = MaintenancePolicy::default();

    // 同身份 alice，专门授权只绑定维护会话 sess-maint-alice
    let maint_creds = grant_all(&mut store, "grant-alice", "alice", "sess-maint-alice", t0);

    // 准备 12 条原话触发提取
    for i in 0..12 {
        insert_tx(&mut store, "alice", "ws-a", "s1", &format!("u{i}"), "data", t0);
    }

    // 日用会话（同身份 alice，但会话是 sess-daily-alice）试图领活 -> Forbidden
    let daily_creds = MaintainerCredentials {
        grant_id: "grant-alice".into(),
        member: "alice".into(),
        session_id: "sess-daily-alice".into(),
    };
    let err = hourly_poll_and_claim(
        &mut store,
        &HourlyPollRequest {
            poll_key: "p1".into(),
            lease_key: "l1".into(),
            now_ms: t0,
            force_check: true,
            maintainer: Some(daily_creds),
        },
        &policy,
    )
    .unwrap_err();
    assert!(matches!(err, MemoryError::Forbidden(_)));

    // 专门维护会话领活 -> Claimed
    let ok = hourly_poll_and_claim(
        &mut store,
        &HourlyPollRequest {
            poll_key: "p1".into(),
            lease_key: "l1".into(),
            now_ms: t0,
            force_check: true,
            maintainer: Some(maint_creds.clone()),
        },
        &policy,
    )
    .expect("dedicated maintainer session succeeds");
    assert!(matches!(ok, HourlyPollOutcome::Claimed { .. }));

    // 撤销专门授权后 -> Forbidden
    revoke_maintainer_grant(&mut store, "grant-alice", t0 + 1000).expect("revoke");
    let err2 = authorize_maintainer(
        &store,
        &maint_creds,
        "extract",
        Some("alice"),
        Some("ws-a"),
        t0 + 2000,
    )
    .unwrap_err();
    assert!(matches!(err2, MemoryError::Forbidden(_)));
}

#[test]
fn mt01_lease_exclusivity_renewal_expiry_takeover_and_fencing_token_protection() {
    let t0 = 1_800_000_000_000i64;
    let (_dir, mut store) = open_isolated(t0);
    let c1 = grant_all(&mut store, "g1", "alice", "sess-m1", t0);
    let c2 = grant_all(&mut store, "g2", "bob", "sess-m2", t0);

    let lease1 = acquire_lease(&mut store, "global", &c1, t0, 60_000).expect("acquire 1");
    assert_eq!(lease1.fencing_token, 1);

    // 并发抢占未过期租约 -> Conflict
    let conflict = acquire_lease(&mut store, "global", &c2, t0 + 30_000, 60_000).unwrap_err();
    assert!(matches!(conflict, MemoryError::Conflict(_)));

    // 续期成功
    let renewed = renew_lease(&mut store, &lease1.lease_id, lease1.fencing_token, t0 + 40_000, 60_000)
        .expect("renew");
    assert_eq!(renewed.expires_at_ms, t0 + 100_000);

    // 过期后由 c2 安全接管，fencing_token 严格递增
    let lease2 = acquire_lease(&mut store, "global", &c2, t0 + 100_001, 60_000).expect("takeover");
    assert_eq!(lease2.fencing_token, 2);

    // 旧持有人携带旧 lease/fencing_token 尝试续期或验证 -> 被拒绝（防脑裂）
    let stale_err = verify_active_lease(&store, &lease1.lease_id, lease1.fencing_token, t0 + 100_002)
        .unwrap_err();
    assert!(matches!(stale_err, MemoryError::Conflict(_)));

    // 显式释放 lease2 后可立即再次领取，fencing_token=3
    release_lease(&mut store, &lease2.lease_id, lease2.fencing_token, t0 + 110_000)
        .expect("release");
    let lease3 = acquire_lease(&mut store, "global", &c1, t0 + 110_001, 60_000).expect("reacquire");
    assert_eq!(lease3.fencing_token, 3);
}

#[test]
fn mt01_extract_thresholds_12_entries_3_sessions_6h_and_batch_caps_60_entries_24000_chars() {
    let t0 = 1_800_000_000_000i64;
    let (_dir, mut store) = open_isolated(t0);
    let policy = MaintenancePolicy::default();

    // 触发条件 1: 3 个不同会话（即使只有 3 条原话、刚产生）
    insert_tx(&mut store, "u1", "ws-sess", "s1", "a1", "hi", t0);
    insert_tx(&mut store, "u1", "ws-sess", "s2", "a2", "hi", t0);
    let s_before = inspect_maintenance_work(&store, &policy, t0).unwrap();
    assert!(!s_before.buckets[0].extract_ready, "2 sessions must not trigger");
    insert_tx(&mut store, "u1", "ws-sess", "s3", "a3", "hi", t0);
    let s_after = inspect_maintenance_work(&store, &policy, t0).unwrap();
    assert!(s_after.buckets[0].extract_ready, "3 sessions must trigger");

    // 触发条件 2: 12 条原话（单会话）
    for i in 0..11 {
        insert_tx(&mut store, "u2", "ws-cnt", "s1", &format!("b{i}"), "msg", t0);
    }
    let b_before = inspect_maintenance_work(&store, &policy, t0)
        .unwrap()
        .buckets
        .into_iter()
        .find(|b| b.member == "u2")
        .unwrap();
    assert!(!b_before.extract_ready, "11 entries must not trigger");
    insert_tx(&mut store, "u2", "ws-cnt", "s1", "b11", "msg", t0);
    let b_after = inspect_maintenance_work(&store, &policy, t0)
        .unwrap()
        .buckets
        .into_iter()
        .find(|b| b.member == "u2")
        .unwrap();
    assert!(b_after.extract_ready, "12 entries must trigger");

    // 批次上限 A: 75 条短原话 -> 单批严格截断在 60 条且 has_more=true
    for i in 0..75 {
        insert_tx(&mut store, "u3", "ws-cap60", "s1", &format!("c{i}"), "short", t0);
    }
    let plan60 = plan_extract_batch(&store, "u3", "ws-cap60", &policy).unwrap();
    assert_eq!(plan60.items.len(), 60);
    assert!(plan60.has_more);

    // 批次上限 B: 每条 5000 字，共 10 条 -> 4 条 = 20000 字 <= 24000，第 5 条会超 24000 字 -> 截断在 4 条且 has_more=true
    let chunk_5k = "测".repeat(5_000);
    for i in 0..10 {
        insert_tx(&mut store, "u4", "ws-cap24k", "s1", &format!("d{i}"), &chunk_5k, t0);
    }
    let plan24k = plan_extract_batch(&store, "u4", "ws-cap24k", &policy).unwrap();
    assert_eq!(plan24k.items.len(), 4);
    assert_eq!(plan24k.total_chars, 20_000);
    assert!(plan24k.total_chars <= 24_000);
    assert!(plan24k.has_more);
}

#[test]
fn mt01_draft_fallback_6h_cap_6_consolidate_100_or_7d_and_review_20_or_7d_cap_20() {
    let t0 = 1_800_000_000_000i64;
    let (_dir, mut store) = open_isolated(t0);
    let policy = MaintenancePolicy::default();

    // 1. 草稿 6h 兜底，每批最多 6 条
    for i in 0..9 {
        enqueue_episodic_draft(&mut store, "m1", "ws1", "s1", &format!("draft {i}"), t0).unwrap();
    }
    let s_5h = inspect_maintenance_work(&store, &policy, t0 + 5 * HOUR_MS).unwrap();
    assert_eq!(s_5h.total_ready_buckets, 0, "drafts < 6h must not trigger");
    let s_6h = inspect_maintenance_work(&store, &policy, t0 + 6 * HOUR_MS).unwrap();
    assert!(s_6h.buckets[0].draft_fallback_ready);
    let draft_plan = plan_draft_fallback_batch(&store, "m1", "ws1", &policy, t0 + 6 * HOUR_MS).unwrap();
    assert_eq!(draft_plan.items.len(), 6, "draft fallback capped at 6 per batch");
    assert!(draft_plan.has_more);

    // 2. 整合：100 条触发 OR 最早合格候选等待 7 天触发
    register_memory_for_maintenance(&mut store, 9001, "m2", "ws-7d", true, t0).unwrap();
    let c_6d = inspect_maintenance_work(&store, &policy, t0 + 6 * DAY_MS)
        .unwrap()
        .buckets
        .into_iter()
        .find(|b| b.member == "m2")
        .unwrap();
    assert!(!c_6d.consolidate_ready, "1 candidate at 6d must not trigger consolidate");
    let c_7d = inspect_maintenance_work(&store, &policy, t0 + 7 * DAY_MS)
        .unwrap()
        .buckets
        .into_iter()
        .find(|b| b.member == "m2")
        .unwrap();
    assert!(c_7d.consolidate_ready, "1 candidate at 7d must trigger consolidate");

    for id in 10_000..10_100 {
        register_memory_for_maintenance(&mut store, id, "m3", "ws-100", true, t0).unwrap();
    }
    let c_100 = inspect_maintenance_work(&store, &policy, t0)
        .unwrap()
        .buckets
        .into_iter()
        .find(|b| b.member == "m3")
        .unwrap();
    assert!(c_100.consolidate_ready, "100 candidates must trigger consolidate immediately");

    // 3. 复核：新增 20 条或 7 天触发，每批最多 20 条
    for id in 20_000..20_025 {
        register_memory_for_maintenance(&mut store, id, "m4", "ws-rev", false, t0).unwrap();
    }
    let r_25 = inspect_maintenance_work(&store, &policy, t0)
        .unwrap()
        .buckets
        .into_iter()
        .find(|b| b.member == "m4")
        .unwrap();
    assert!(r_25.review_ready, "25 new items must trigger review");
    let rev_plan = plan_review_batch(&store, "m4", "ws-rev", &policy).unwrap();
    assert_eq!(rev_plan.items.len(), 20, "review batch capped at 20");
    assert!(rev_plan.has_more);
}

#[test]
fn mt01_fairness_across_members_and_workspaces_resumable_and_idempotent() {
    let t0 = 1_800_000_000_000i64;
    let (_dir, mut store) = open_isolated(t0);
    let policy = MaintenancePolicy::default();
    let creds = grant_all(&mut store, "g-fair", "maint-bot", "sess-maint", t0);

    // 两个桶同时有大批量未提取原话：alice/ws1 有 70 条，bob/ws2 有 15 条
    for i in 0..70 {
        insert_tx(&mut store, "alice", "ws1", "s1", &format!("a-{i}"), "alice text", t0);
    }
    for i in 0..15 {
        insert_tx(&mut store, "bob", "ws2", "s1", &format!("b-{i}"), "bob text", t0);
    }

    // 第 1 轮：alice/ws1 先被选中（按字典序均未服务过），执行首批 60 条
    let claim1 = hourly_poll_and_claim(
        &mut store,
        &HourlyPollRequest {
            poll_key: "fair-poll".into(),
            lease_key: "fair-lease".into(),
            now_ms: t0,
            force_check: true,
            maintainer: Some(creds.clone()),
        },
        &policy,
    )
    .unwrap();
    let (lease1, assign1) = match claim1 {
        HourlyPollOutcome::Claimed { lease, assignment, .. } => (lease, assignment),
        other => panic!("expected Claimed, got {other:?}"),
    };
    assert_eq!(assign1.member, "alice");
    let plan_a1 = plan_extract_batch(&store, "alice", "ws1", &policy).unwrap();
    assert_eq!(plan_a1.items.len(), 60);
    assert!(plan_a1.has_more);

    let batch_req = CommitMaintenanceBatchRequest {
        batch_id: "batch-alice-1".into(),
        lease_id: lease1.lease_id.clone(),
        fencing_token: lease1.fencing_token,
        credentials: creds.clone(),
        member: "alice".into(),
        workspace: "ws1".into(),
        task_kind: MaintenanceTaskKind::Extract,
        decision_kind: MaintenanceDecisionKind::NoMemory,
        reason: "synthetic inputs with no durable information".into(),
        evidence_refs: vec!["tx-range:a-0..a-59".into()],
        items: plan_a1.items.clone(),
        now_ms: t0 + 1_000,
    };
    let rec1 = commit_maintenance_batch(&mut store, &batch_req).unwrap();
    assert_eq!(rec1.newly_applied_items, 60);
    assert_eq!(rec1.skipped_idempotent_items, 0);

    // 幂等重放同一 batch_id：不会重复应用
    let replay = commit_maintenance_batch(&mut store, &batch_req).unwrap();
    assert_eq!(replay.newly_applied_items, 0);
    assert_eq!(replay.skipped_idempotent_items, 60);

    // 新 batch_id 但包含已处理条目：条目级幂等跳过
    let mut overlap_req = batch_req.clone();
    overlap_req.batch_id = "batch-alice-overlap".into();
    let overlap = commit_maintenance_batch(&mut store, &overlap_req).unwrap();
    assert_eq!(overlap.newly_applied_items, 0);
    assert_eq!(overlap.skipped_idempotent_items, 60);

    release_lease(&mut store, &lease1.lease_id, lease1.fencing_token, t0 + 2_000).unwrap();

    // 第 2 轮：即使 alice 还有 10 条（若满 6h 也 ready），公平调度必须优先轮到尚未服务的 bob/ws2！
    let claim2 = hourly_poll_and_claim(
        &mut store,
        &HourlyPollRequest {
            poll_key: "fair-poll".into(),
            lease_key: "fair-lease".into(),
            now_ms: t0 + 6 * HOUR_MS,
            force_check: true,
            maintainer: Some(creds.clone()),
        },
        &policy,
    )
    .unwrap();
    let (lease2, assign2) = match claim2 {
        HourlyPollOutcome::Claimed { lease, assignment, .. } => (lease, assignment),
        other => panic!("expected Claimed for bob, got {other:?}"),
    };
    assert_eq!(assign2.member, "bob", "fair scheduling must serve bob before serving alice twice");

    // 验证 alice 的可续性：只剩后 10 条，不再重复前 60 条
    let plan_a2 = plan_extract_batch(&store, "alice", "ws1", &policy).unwrap();
    assert_eq!(plan_a2.items.len(), 10);
    assert!(!plan_a2.has_more);
    release_lease(&mut store, &lease2.lease_id, lease2.fencing_token, t0 + 6 * HOUR_MS + 1000).unwrap();
}

#[test]
fn mt01_review_time_strictly_independent_from_access_heat_and_stale_transcript_or_branch_triggers_review() {
    let t0 = 1_800_000_000_000i64;
    let (_dir, mut store) = open_isolated(t0);
    let policy = MaintenancePolicy::default();
    let creds = grant_all(&mut store, "g-rev", "maint-bot", "sess-maint", t0);

    // 创建一条记忆和一条原话，并绑定引用
    let mem = store
        .create_object(Prefix::Lt, "architecture decision v1", &WriteContext::default())
        .unwrap()
        .objects
        .remove(0);
    let tx_id = insert_tx(&mut store, "alice", "ws1", "s1", "uid-tx-1", "original utterance", t0);
    register_memory_for_maintenance(&mut store, mem.internal_id, "alice", "ws1", false, t0).unwrap();
    bind_memory_transcript_ref(
        &mut store,
        mem.internal_id,
        tx_id,
        "uid-tx-1",
        "v1",
        "active",
        Some("branch-main"),
        t0,
    )
    .unwrap();

    // 1. 大量访问/加热，绝不改变 last_reviewed_at_ms
    store.set_heat(mem.internal_id, 0.77).unwrap();
    store.record_read(mem.internal_id, Some("alice")).unwrap();
    let state_after_read = get_memory_review_state(&store, mem.internal_id).unwrap().unwrap();
    assert_eq!(state_after_read.last_reviewed_at_ms, None, "access/heat must NOT set last_reviewed_at_ms");
    let read_log_before: i64 = store
        .core()
        .query_row("SELECT COUNT(*) FROM read_log WHERE object_internal_id = ?1", [mem.internal_id], |r| r.get(0))
        .unwrap();

    // 2. 原话发生编辑（source_version 变化）-> 自动标待复核
    store
        .transcript()
        .execute(
            "UPDATE formal_capture_sources SET source_version = 'v2-edited' WHERE transcript_internal_id = ?1",
            [tx_id],
        )
        .unwrap();
    let stale_hits = detect_stale_transcript_references(&mut store, t0 + 5_000).unwrap();
    assert_eq!(stale_hits.len(), 1);
    assert_eq!(stale_hits[0].memory_internal_id, mem.internal_id);

    let summary = inspect_maintenance_work(&store, &policy, t0 + 5_000).unwrap();
    let b = summary.buckets.iter().find(|b| b.member == "alice").unwrap();
    assert!(b.review_ready, "stale transcript ref must trigger review");
    assert_eq!(b.pending_review_stale_items, 1);

    // 3. 执行复核提交：更新 last_reviewed_at_ms，但绝不改变 heat 或新增 read_log
    let lease = acquire_lease(&mut store, "rev-lease", &creds, t0 + 6_000, 60_000).unwrap();
    let plan = plan_review_batch(&store, "alice", "ws1", &policy).unwrap();
    assert_eq!(plan.items.len(), 1);
    commit_maintenance_batch(
        &mut store,
        &CommitMaintenanceBatchRequest {
            batch_id: "batch-rev-1".into(),
            lease_id: lease.lease_id.clone(),
            fencing_token: lease.fencing_token,
            credentials: creds.clone(),
            member: "alice".into(),
            workspace: "ws1".into(),
            task_kind: MaintenanceTaskKind::Review,
            decision_kind: MaintenanceDecisionKind::Correction,
            reason: "verified against edited transcript v2".into(),
            evidence_refs: vec!["uid-tx-1@v2-edited".into()],
            items: plan.items,
            now_ms: t0 + 7_000,
        },
    )
    .unwrap();

    let state_after_rev = get_memory_review_state(&store, mem.internal_id).unwrap().unwrap();
    assert_eq!(state_after_rev.last_reviewed_at_ms, Some(t0 + 7_000));
    assert!(!state_after_rev.needs_review);
    let obj_after_rev = store.get_object(mem.internal_id).unwrap().unwrap();
    assert!((obj_after_rev.heat - 0.77).abs() < 1e-9, "review must NOT alter access heat");
    let read_log_after: i64 = store
        .core()
        .query_row("SELECT COUNT(*) FROM read_log WHERE object_internal_id = ?1", [mem.internal_id], |r| r.get(0))
        .unwrap();
    assert_eq!(read_log_before, read_log_after, "review must NOT write read_log");

    // 4. 分支变化再次标待复核
    let branch_marked = mark_transcript_branch_changed(&mut store, "uid-tx-1", "branch-alt", t0 + 8_000).unwrap();
    assert_eq!(branch_marked, 1);
    let state_branch = get_memory_review_state(&store, mem.internal_id).unwrap().unwrap();
    assert!(state_branch.needs_review);
}

// ============================================================================
// WS-02: 完整工作区解析链
// ============================================================================

#[test]
fn ws02_full_four_level_resolution_chain_precedence() {
    let t0 = 1_800_000_000_000i64;
    let (dir, mut store) = open_isolated(t0);

    let p_exp = dir.path().join("proj-explicit");
    let p_ses = dir.path().join("proj-session");
    let p_rm = dir.path().join("proj-room");
    let p_def = dir.path().join("proj-default");
    for p in [&p_exp, &p_ses, &p_rm, &p_def] {
        std::fs::create_dir_all(p).unwrap();
    }

    let ws_exp = store.create_workspace("alice", p_exp.to_str().unwrap(), "Explicit").unwrap();
    let ws_ses = store.create_workspace("alice", p_ses.to_str().unwrap(), "Session").unwrap();
    let ws_rm = store.create_workspace("alice", p_rm.to_str().unwrap(), "Room").unwrap();
    let ws_def = store.create_workspace("alice", p_def.to_str().unwrap(), "Default").unwrap();

    bind_session_workspace(&mut store, "alice", "host-1", "sess-1", ws_ses.internal_id, t0).unwrap();
    bind_room_workspace(&mut store, "alice", "host-1", "room-1", ws_rm.internal_id, t0).unwrap();
    store.select_workspace("alice", ws_def.internal_id).unwrap();

    // Level 1: 显式路径优先于会话、房间、默认
    let r1 = resolve_workspace_chain(
        &store,
        &WorkspaceResolutionRequest {
            actor: "alice".into(),
            host: Some("host-1".into()),
            explicit_path: Some(p_exp.to_str().unwrap().into()),
            session_id: Some("sess-1".into()),
            directed_room_id: Some("room-1".into()),
            operation: WorkspaceOperationKind::ProjectScoped,
        },
    )
    .unwrap();
    match r1 {
        ResolvedWorkspaceScope::Workspace { workspace, source, .. } => {
            assert_eq!(workspace.internal_id, ws_exp.internal_id);
            assert_eq!(source, WorkspaceResolutionSource::ExplicitPath);
        }
        other => panic!("unexpected {other:?}"),
    }

    // Level 2: 无显式路径 -> 命中会话绑定
    let r2 = resolve_workspace_chain(
        &store,
        &WorkspaceResolutionRequest {
            actor: "alice".into(),
            host: Some("host-1".into()),
            explicit_path: None,
            session_id: Some("sess-1".into()),
            directed_room_id: Some("room-1".into()),
            operation: WorkspaceOperationKind::ProjectScoped,
        },
    )
    .unwrap();
    match r2 {
        ResolvedWorkspaceScope::Workspace { workspace, source, .. } => {
            assert_eq!(workspace.internal_id, ws_ses.internal_id);
            assert_eq!(source, WorkspaceResolutionSource::SessionBinding);
        }
        other => panic!("unexpected {other:?}"),
    }

    // Level 3: 无会话绑定 -> 命中定向消息房间
    let r3 = resolve_workspace_chain(
        &store,
        &WorkspaceResolutionRequest {
            actor: "alice".into(),
            host: Some("host-1".into()),
            explicit_path: None,
            session_id: Some("sess-unbound".into()),
            directed_room_id: Some("room-1".into()),
            operation: WorkspaceOperationKind::ProjectScoped,
        },
    )
    .unwrap();
    match r3 {
        ResolvedWorkspaceScope::Workspace { workspace, source, .. } => {
            assert_eq!(workspace.internal_id, ws_rm.internal_id);
            assert_eq!(source, WorkspaceResolutionSource::DirectedMessageRoom);
        }
        other => panic!("unexpected {other:?}"),
    }

    // Level 4: 无房间绑定 -> 命中成员默认
    let r4 = resolve_workspace_chain(
        &store,
        &WorkspaceResolutionRequest {
            actor: "alice".into(),
            host: Some("host-1".into()),
            explicit_path: None,
            session_id: Some("sess-unbound".into()),
            directed_room_id: Some("room-unbound".into()),
            operation: WorkspaceOperationKind::ProjectScoped,
        },
    )
    .unwrap();
    match r4 {
        ResolvedWorkspaceScope::Workspace { workspace, source, .. } => {
            assert_eq!(workspace.internal_id, ws_def.internal_id);
            assert_eq!(source, WorkspaceResolutionSource::MemberDefault);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn ws02_missing_workspace_fails_project_scoped_never_guesses_across_projects_and_allows_global_only() {
    let t0 = 1_800_000_000_000i64;
    let (dir, mut store) = open_isolated(t0);

    // alice 拥有两个已注册工作区，但没有设置默认工作区，也没有会话/房间绑定
    let p1 = dir.path().join("alpha");
    let p2 = dir.path().join("beta");
    std::fs::create_dir_all(&p1).unwrap();
    std::fs::create_dir_all(&p2).unwrap();
    store.create_workspace("alice", p1.to_str().unwrap(), "Alpha").unwrap();
    store.create_workspace("alice", p2.to_str().unwrap(), "Beta").unwrap();

    // 项目级操作 -> 必须报缺工作区，绝不跨项目猜 Alpha 或 Beta
    let err = resolve_workspace_chain(
        &store,
        &WorkspaceResolutionRequest {
            actor: "alice".into(),
            host: Some("host-1".into()),
            explicit_path: None,
            session_id: Some("sess-none".into()),
            directed_room_id: Some("room-none".into()),
            operation: WorkspaceOperationKind::ProjectScoped,
        },
    )
    .unwrap_err();
    assert!(matches!(err, MemoryError::NotFound(_)));

    // 全局操作 -> 允许 GlobalOnly
    let global = resolve_workspace_chain(
        &store,
        &WorkspaceResolutionRequest {
            actor: "alice".into(),
            host: Some("host-1".into()),
            explicit_path: None,
            session_id: None,
            directed_room_id: None,
            operation: WorkspaceOperationKind::GlobalOnly,
        },
    )
    .unwrap();
    assert!(matches!(global, ResolvedWorkspaceScope::GlobalOnly { .. }));
}

#[test]
fn ws02_explicit_unknown_or_revoked_or_archived_binding_fails_closed_without_guessing() {
    let t0 = 1_800_000_000_000i64;
    let (dir, mut store) = open_isolated(t0);

    let p1 = dir.path().join("proj1");
    let p2 = dir.path().join("proj2");
    let p_unreg = dir.path().join("unregistered");
    for p in [&p1, &p2, &p_unreg] {
        std::fs::create_dir_all(p).unwrap();
    }
    let ws1 = store.create_workspace("alice", p1.to_str().unwrap(), "P1").unwrap();
    let ws2 = store.create_workspace("alice", p2.to_str().unwrap(), "P2").unwrap();
    store.add_workspace_member("alice", ws1.internal_id, "bob").unwrap();
    store.select_workspace("alice", ws2.internal_id).unwrap();
    bind_session_workspace(&mut store, "bob", "host-1", "sess-bob", ws1.internal_id, t0).unwrap();

    // 1. 显式传入未注册路径 -> 直接 NotFound，绝不回退到成员默认 ws2
    let e_unreg = resolve_workspace_chain(
        &store,
        &WorkspaceResolutionRequest {
            actor: "alice".into(),
            host: Some("host-1".into()),
            explicit_path: Some(p_unreg.to_str().unwrap().into()),
            session_id: None,
            directed_room_id: None,
            operation: WorkspaceOperationKind::ProjectScoped,
        },
    )
    .unwrap_err();
    assert!(matches!(e_unreg, MemoryError::NotFound(_)));

    // 2. bob 被撤权后，会话仍指向 ws1 -> fail-closed Forbidden
    store.remove_workspace_member("alice", ws1.internal_id, "bob").unwrap();
    let e_revoked = resolve_workspace_chain(
        &store,
        &WorkspaceResolutionRequest {
            actor: "bob".into(),
            host: Some("host-1".into()),
            explicit_path: None,
            session_id: Some("sess-bob".into()),
            directed_room_id: None,
            operation: WorkspaceOperationKind::ProjectScoped,
        },
    )
    .unwrap_err();
    assert!(matches!(e_revoked, MemoryError::Forbidden(_)));

    // 3. ws2 被归档后，默认指向 ws2 -> fail-closed Conflict
    store.set_workspace_archived("alice", ws2.internal_id, true).unwrap();
    let e_arch = resolve_workspace_chain(
        &store,
        &WorkspaceResolutionRequest {
            actor: "alice".into(),
            host: None,
            explicit_path: None,
            session_id: None,
            directed_room_id: None,
            operation: WorkspaceOperationKind::ProjectScoped,
        },
    )
    .unwrap_err();
    assert!(matches!(e_arch, MemoryError::Conflict(_)));
}

// ============================================================================
// HO-02: 自动换会话交接状态机
// ============================================================================

struct MockTransport {
    new_session_id: String,
    mode: MockMode,
    captured_payload: Option<HandoverDeliveryPayload>,
}

enum MockMode {
    AckOk,
    NoAck,
    WrongVersionAck,
    TransportError,
}

impl SessionSwitchTransport for MockTransport {
    fn open_and_deliver(
        &mut self,
        payload: &HandoverDeliveryPayload,
    ) -> std::result::Result<(String, Option<NewSessionReceiptAck>), String> {
        self.captured_payload = Some(payload.clone());
        match self.mode {
            MockMode::AckOk => Ok((
                self.new_session_id.clone(),
                Some(NewSessionReceiptAck {
                    transition_id: payload.transition_id.clone(),
                    new_host_session_id: self.new_session_id.clone(),
                    handover_display_id: payload.handover_display_id.clone(),
                    handover_version_no: payload.handover_version_no,
                    protocol_tag: payload.protocol_tag.clone(),
                    source_identity: payload.source_identity.clone(),
                }),
            )),
            MockMode::NoAck => Ok((self.new_session_id.clone(), None)),
            MockMode::WrongVersionAck => Ok((
                self.new_session_id.clone(),
                Some(NewSessionReceiptAck {
                    transition_id: payload.transition_id.clone(),
                    new_host_session_id: self.new_session_id.clone(),
                    handover_display_id: payload.handover_display_id.clone(),
                    handover_version_no: payload.handover_version_no + 99,
                    protocol_tag: payload.protocol_tag.clone(),
                    source_identity: payload.source_identity.clone(),
                }),
            )),
            MockMode::TransportError => Err("synthetic host channel closed".into()),
        }
    }
}

#[test]
fn ho02_auto_handover_pins_id_and_version_delivers_body_preserves_protocol_and_rebinds_only_after_ack() {
    let t0 = 1_800_000_000_000i64;
    let (dir, mut store) = open_isolated(t0);
    let p = dir.path().join("ws-ho");
    std::fs::create_dir_all(&p).unwrap();
    let ws = store.create_workspace("alice", p.to_str().unwrap(), "HO").unwrap();

    // 发布交接 v1，再更新出 v2；我们显式固定 v1 验证不会漂移到 v2
    let ho = store
        .publish_handover("alice", p.to_str().unwrap(), "handover body v1")
        .unwrap();
    store
        .update_body(ho.internal_id, "handover body v2", &WriteContext::default())
        .unwrap();

    // 绑定旧会话（daily）以及另一个用途（maintainer）验证用途隔离
    set_host_session_binding(&mut store, "host-x", "alice", "daily", Some(ws.internal_id), "old-sess-01", t0).unwrap();
    set_host_session_binding(&mut store, "host-x", "alice", "maintainer", Some(ws.internal_id), "maint-sess-01", t0).unwrap();
    bind_session_workspace(&mut store, "alice", "host-x", "old-sess-01", ws.internal_id, t0).unwrap();

    let req = BeginAutoHandoverRequest {
        transition_id: "tr-001".into(),
        host: "host-x".into(),
        member: "alice".into(),
        purpose: "daily".into(),
        workspace_id: ws.internal_id,
        handover_internal_id: ho.internal_id,
        handover_version_no: Some(1),
        capabilities: HostHandoverCapabilities {
            supports_auto_session_switch: true,
            supports_direct_body_delivery: true,
            supports_delivery_ack: true,
            protocol_tag: "synthetic-proto-v2".into(),
            source_identity: "host-x:alice:origin".into(),
        },
        now_ms: t0 + 1_000,
    };

    // 1. begin_auto_handover 固定 HO 编号与 v1 正文，此时绝不换绑
    let begun = begin_auto_handover(&mut store, &req).unwrap();
    assert_eq!(begun.payload.handover_display_id, ho.display_id);
    assert_eq!(begun.payload.handover_version_no, 1);
    assert_eq!(begun.payload.body, "handover body v1");
    assert_eq!(begun.payload.protocol_tag, "synthetic-proto-v2");
    assert_eq!(begun.payload.source_identity, "host-x:alice:origin");
    assert_eq!(
        get_host_session_binding(&store, "host-x", "alice", "daily")
            .unwrap()
            .unwrap()
            .active_host_session_id,
        "old-sess-01"
    );

    // 2. record_new_session_dispatch 后仍保持旧绑定
    let dispatched = record_new_session_dispatch(&mut store, "tr-001", "new-sess-02", t0 + 2_000).unwrap();
    assert_eq!(dispatched.state, HandoverTransitionState::Dispatched);
    assert_eq!(
        get_host_session_binding(&store, "host-x", "alice", "daily")
            .unwrap()
            .unwrap()
            .active_host_session_id,
        "old-sess-01"
    );

    // 3. 确认新会话接收后原子换绑 daily，且展示旧 -> 新宿主会话 ID，不影响 maintainer 用途
    let rebound = confirm_new_session_receipt_and_rebind(
        &mut store,
        &NewSessionReceiptAck {
            transition_id: "tr-001".into(),
            new_host_session_id: "new-sess-02".into(),
            handover_display_id: ho.display_id.clone(),
            handover_version_no: 1,
            protocol_tag: "synthetic-proto-v2".into(),
            source_identity: "host-x:alice:origin".into(),
        },
        t0 + 3_000,
    )
    .unwrap();
    assert_eq!(rebound.state, HandoverTransitionState::Rebound);
    assert!(rebound.display_summary().contains("old-sess-01 -> new-sess-02"));
    assert!(rebound.display_summary().contains(&ho.display_id));

    assert_eq!(
        get_host_session_binding(&store, "host-x", "alice", "daily")
            .unwrap()
            .unwrap()
            .active_host_session_id,
        "new-sess-02"
    );
    assert_eq!(
        get_host_session_binding(&store, "host-x", "alice", "maintainer")
            .unwrap()
            .unwrap()
            .active_host_session_id,
        "maint-sess-01",
        "rebinding daily must not affect maintainer session"
    );

    // 验证 WS-02 会话工作区绑定也自动同步到了新会话
    let ws_new = resolve_workspace_chain(
        &store,
        &WorkspaceResolutionRequest {
            actor: "alice".into(),
            host: Some("host-x".into()),
            explicit_path: None,
            session_id: Some("new-sess-02".into()),
            directed_room_id: None,
            operation: WorkspaceOperationKind::ProjectScoped,
        },
    )
    .unwrap();
    match ws_new {
        ResolvedWorkspaceScope::Workspace { workspace, source, .. } => {
            assert_eq!(workspace.internal_id, ws.internal_id);
            assert_eq!(source, WorkspaceResolutionSource::SessionBinding);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn ho02_failure_or_bad_ack_keeps_old_binding_and_missing_capability_falls_back_to_manual() {
    let t0 = 1_800_000_000_000i64;
    let (dir, mut store) = open_isolated(t0);
    let p = dir.path().join("ws-ho-fail");
    std::fs::create_dir_all(&p).unwrap();
    let ws = store.create_workspace("alice", p.to_str().unwrap(), "HOFail").unwrap();
    let ho = store
        .publish_handover("alice", p.to_str().unwrap(), "handover latest body")
        .unwrap();
    set_host_session_binding(&mut store, "host-y", "alice", "daily", Some(ws.internal_id), "old-sess-keep", t0).unwrap();

    // Case A: 缺能力（不支持 delivery_ack）-> FallbackManual，保持旧绑定
    let manual_req = BeginAutoHandoverRequest {
        transition_id: "tr-manual".into(),
        host: "host-y".into(),
        member: "alice".into(),
        purpose: "daily".into(),
        workspace_id: ws.internal_id,
        handover_internal_id: ho.internal_id,
        handover_version_no: None,
        capabilities: HostHandoverCapabilities {
            supports_auto_session_switch: true,
            supports_direct_body_delivery: true,
            supports_delivery_ack: false,
            protocol_tag: "mcp-only-v1".into(),
            source_identity: "host-y:alice".into(),
        },
        now_ms: t0 + 1_000,
    };
    let mut mock_unused = MockTransport {
        new_session_id: "never-called".into(),
        mode: MockMode::AckOk,
        captured_payload: None,
    };
    let res_manual = execute_auto_handover_with_transport(&mut store, &manual_req, &mut mock_unused, t0 + 1_500).unwrap();
    assert_eq!(res_manual.state, HandoverTransitionState::FallbackManual);
    assert!(mock_unused.captured_payload.is_none(), "missing capability must not dispatch");
    assert_eq!(
        get_host_session_binding(&store, "host-y", "alice", "daily")
            .unwrap()
            .unwrap()
            .active_host_session_id,
        "old-sess-keep"
    );

    // Case B: 新会话未确认接收（NoAck）-> FailedKeptOld，保持旧绑定
    let mut base_req = manual_req.clone();
    base_req.capabilities.supports_delivery_ack = true;
    base_req.transition_id = "tr-noack".into();
    let mut mock_noack = MockTransport {
        new_session_id: "new-noack".into(),
        mode: MockMode::NoAck,
        captured_payload: None,
    };
    let res_noack = execute_auto_handover_with_transport(&mut store, &base_req, &mut mock_noack, t0 + 2_000).unwrap();
    assert_eq!(res_noack.state, HandoverTransitionState::FailedKeptOld);
    assert_eq!(
        get_host_session_binding(&store, "host-y", "alice", "daily")
            .unwrap()
            .unwrap()
            .active_host_session_id,
        "old-sess-keep"
    );

    // Case C: 回执版本号不匹配（WrongVersionAck）-> FailedKeptOld，保持旧绑定
    base_req.transition_id = "tr-badver".into();
    let mut mock_badver = MockTransport {
        new_session_id: "new-badver".into(),
        mode: MockMode::WrongVersionAck,
        captured_payload: None,
    };
    let res_badver = execute_auto_handover_with_transport(&mut store, &base_req, &mut mock_badver, t0 + 3_000).unwrap();
    assert_eq!(res_badver.state, HandoverTransitionState::FailedKeptOld);
    assert_eq!(
        get_host_session_binding(&store, "host-y", "alice", "daily")
            .unwrap()
            .unwrap()
            .active_host_session_id,
        "old-sess-keep"
    );

    // Case D: 传输失败（TransportError）-> FailedKeptOld，保持旧绑定
    base_req.transition_id = "tr-err".into();
    let mut mock_err = MockTransport {
        new_session_id: "new-err".into(),
        mode: MockMode::TransportError,
        captured_payload: None,
    };
    let res_err = execute_auto_handover_with_transport(&mut store, &base_req, &mut mock_err, t0 + 4_000).unwrap();
    assert_eq!(res_err.state, HandoverTransitionState::FailedKeptOld);
    assert_eq!(
        get_host_session_binding(&store, "host-y", "alice", "daily")
            .unwrap()
            .unwrap()
            .active_host_session_id,
        "old-sess-keep"
    );

    // Case E: 正常回执（AckOk）-> Rebound
    base_req.transition_id = "tr-ok".into();
    let mut mock_ok = MockTransport {
        new_session_id: "new-sess-ok".into(),
        mode: MockMode::AckOk,
        captured_payload: None,
    };
    let res_ok = execute_auto_handover_with_transport(&mut store, &base_req, &mut mock_ok, t0 + 5_000).unwrap();
    assert_eq!(res_ok.state, HandoverTransitionState::Rebound);
    assert_eq!(
        get_host_session_binding(&store, "host-y", "alice", "daily")
            .unwrap()
            .unwrap()
            .active_host_session_id,
        "new-sess-ok"
    );

    let history = list_handover_transitions(&store, "host-y", "alice", Some("daily")).unwrap();
    assert_eq!(history.len(), 5);
}
