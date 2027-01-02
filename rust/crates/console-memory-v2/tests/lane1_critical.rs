//! Independent critical-path tests for Lane 1 (VEC-01, TE-01, RC-04, RC-03, RC-02 full closure).
//! Uses #[path] to compile our lane1_* modules without modifying frozen lib.rs or Cargo.toml.

use console_memory_v2::lane1_vector_model;
use console_memory_v2::lane1_topic_event;
#[path = "../src/lane1_resident_budget.rs"]
mod lane1_resident_budget;
#[path = "../src/lane1_transcript_search.rs"]
mod lane1_transcript_search;
#[path = "../src/lane1_full_recall.rs"]
mod lane1_full_recall;

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use console_memory_v2::recall_ext::offline_text_vector;
use console_memory_v2::{
    MemoryError, MemoryStore, Prefix, SourceInput, SystemClock, TaskCredentialInput, WriteContext,
};
use tempfile::TempDir;

use lane1_full_recall::{
    clean_recall_input, execute_full_recall, FullRecallRequest, RecallChannel, RecallSessionState,
};
use lane1_resident_budget::{
    assemble_opening_context, validate_template_no_hardcoded_identity, OpeningIdentityContext,
    ResidentBudgetConfig, ResidentBudgetStatus, ResidentEntry, SystemOpeningTemplate,
};
use lane1_topic_event::{
    assign_object_topics, create_episodic_draft, create_event_anchor, create_topic,
    find_objects_by_topic_for_actor, link_item_to_event, list_object_topics, merge_topics,
    query_event_links_for_actor, reparent_topic, resolve_topic, review_episodic_draft, split_topic,
    DraftReviewDecision, DraftStatus, EpisodicDraftInput, TopicSplitTarget,
};
use lane1_transcript_search::{
    insert_synthetic_transcript_entry, transcript_search, TranscriptSearchRequest,
};
use lane1_vector_model::{
    active_index_state, check_vector_eligibility, model_fingerprint, prepare_rebuild_step,
    probe_local_model, query_unified_vector, release_cold_vectors, set_object_archived,
    validate_stage_path, verify_and_activate_stage, ActivateOutcome, LocalEmbeddingConfig,
    ModelAvailability, VectorEligibility, VectorEncoder,
};

fn open_isolated_store() -> (TempDir, MemoryStore) {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().join("data");
    let anchor = dir.path().join("anchor");
    let store = MemoryStore::open_with_anchor(&root, &anchor, Arc::new(SystemClock)).expect("open store");
    (dir, store)
}

fn write_ctx(actor: &str) -> WriteContext {
    WriteContext {
        sources: vec![SourceInput {
            source_kind: "synthetic".into(),
            source_ref: format!("synthetic:{actor}"),
            note: None,
        }],
        task_credential: Some(TaskCredentialInput {
            task_id: "lane1-critical-test".into(),
            actor: actor.into(),
            credential: "synthetic-harness".into(),
        }),
        note: Some("synthetic-lane1-test".into()),
        event_time_ms: Some(1000),
    }
}

fn create_synthetic_model_artifacts(models_root: &Path, onnx_bytes: &[u8], tok_bytes: &[u8]) {
    let onnx_dir = models_root.join("bge-small-zh-v1.5").join("onnx");
    fs::create_dir_all(&onnx_dir).unwrap();
    fs::write(onnx_dir.join("model_quantized.onnx"), onnx_bytes).unwrap();
    fs::write(
        models_root.join("bge-small-zh-v1.5").join("tokenizer.json"),
        tok_bytes,
    )
    .unwrap();
}

struct SyntheticFixedDimEncoder {
    dim: usize,
    provider: String,
    device_id: Option<i32>,
    calls: AtomicUsize,
}

impl SyntheticFixedDimEncoder {
    fn new(dim: usize) -> Self {
        Self {
            dim,
            provider: "cpu".into(),
            device_id: None,
            calls: AtomicUsize::new(0),
        }
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl VectorEncoder for SyntheticFixedDimEncoder {
    fn encode(&self, text: &str) -> console_memory_v2::Result<Vec<f32>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let base = offline_text_vector(text);
        let mut out = vec![0.0f32; self.dim];
        for (i, &val) in base.iter().enumerate() {
            out[i % self.dim] += val as f32;
        }
        // Ensure non-zero
        if out.iter().all(|x| x.abs() < 1e-9) {
            out[0] = 1.0;
        }
        Ok(out)
    }

    fn provider(&self) -> &str {
        &self.provider
    }

    fn device_id(&self) -> Option<i32> {
        self.device_id
    }
}

// ============================================================================
// VEC-01 Tests
// ============================================================================

#[test]
fn vec01_config_fingerprint_stage_path_and_missing_model_fallback() {
    let dir = TempDir::new().unwrap();
    let models_root = dir.path().join("models");
    fs::create_dir_all(&models_root).unwrap();

    // Missing model artifacts -> explicit lexical fallback (never claims unified model!)
    let avail = probe_local_model(&models_root);
    match avail {
        ModelAvailability::MissingFallbackToLexical {
            fallback_backend, ..
        } => {
            assert!(!fallback_backend.is_unified_model());
        }
        other => panic!("expected MissingFallbackToLexical, got {other:?}"),
    }

    // Stage path safety checks
    assert!(validate_stage_path(&models_root, Path::new("../escape.db")).is_err());
    assert!(validate_stage_path(&models_root, Path::new("C:\\abs.db")).is_err());
    assert!(validate_stage_path(&models_root, Path::new("")).is_err());
    let ok_stage = validate_stage_path(&models_root, Path::new("stages/rebuild.db")).unwrap();
    assert_eq!(ok_stage, models_root.join("stages/rebuild.db"));

    // Create synthetic ONNX + tokenizer artifacts and config
    create_synthetic_model_artifacts(&models_root, b"onnx-weights-v1", br#"{"vocab":1}"#);
    fs::write(
        models_root.join("embedding-config.json"),
        r#"{ "modelDir": "bge-small-zh-v1.5", "provider": "directml", "deviceId": 0 }"#,
    )
    .unwrap();

    let cfg = LocalEmbeddingConfig::load_from_root(&models_root).unwrap();
    assert_eq!(cfg.provider, "directml");
    assert_eq!(cfg.device_id, Some(0));

    let fp1 = model_fingerprint(&models_root, &cfg).unwrap();
    assert!(fp1.starts_with("sha1:"));
    assert_eq!(fp1.len(), 5 + 40);

    // Mutating weights changes fingerprint
    create_synthetic_model_artifacts(&models_root, b"onnx-weights-v2", br#"{"vocab":1}"#);
    let fp2 = model_fingerprint(&models_root, &cfg).unwrap();
    assert_ne!(fp1, fp2);

    // Invalid provider / negative deviceId rejected
    assert!(LocalEmbeddingConfig::parse_json(r#"{ "provider": "cuda" }"#).is_err());
    assert!(LocalEmbeddingConfig::parse_json(r#"{ "deviceId": -1 }"#).is_err());
}

#[test]
fn vec01_strict_eligibility_pausable_rebuild_verified_switch_and_cold_release() {
    let (dir, mut store) = open_isolated_store();
    let ctx = write_ctx("alice");
    let models_root = dir.path().join("models");
    create_synthetic_model_artifacts(&models_root, b"weights-v1", b"tok-v1");

    // Create objects across layers
    let lt1 = store
        .create_object_in_scope(Prefix::Lt, "长期热记忆：Rust 内存安全", "alice", "ws-a", &ctx)
        .unwrap()
        .objects[0].internal_id;
    let lt2 = store
        .create_object_in_scope(Prefix::Lt, "长期热记忆：Blender 场景渲染", "alice", "ws-a", &ctx)
        .unwrap()
        .objects[0].internal_id;
    let st1 = store
        .create_object_in_scope(Prefix::St, "短期记忆：待办事项", "alice", "ws-a", &ctx)
        .unwrap()
        .objects[0].internal_id;
    let pm1 = store
        .create_object_in_scope(Prefix::Pm, "常驻规则：中文交流", "alice", "ws-a", &ctx)
        .unwrap()
        .objects[0].internal_id;
    let ev1 = store
        .create_object_in_scope(Prefix::Ev, "事件锚点", "alice", "ws-a", &ctx)
        .unwrap()
        .objects[0].internal_id;

    store.set_heat(lt1, 1.0).unwrap();
    store.set_heat(lt2, 1.0).unwrap();

    // Formal EP via draft approval
    let draft = create_episodic_draft(
        &store,
        &EpisodicDraftInput {
            owner_member: "alice".into(),
            workspace: "ws-a".into(),
            title: "首次调试成功".into(),
            body: "我们一起跑通了隔离测试".into(),
            cues: vec!["调试".into()],
            source_refs: vec!["TX-1".into()],
            emotion_snapshot: Some("positive:0.7".into()),
        },
        1005,
    )
    .unwrap();
    let approved = review_episodic_draft(
        &mut store,
        draft.draft_id,
        "maintainer",
        DraftReviewDecision::Approve { note: None },
        &ctx,
        1006,
    )
    .unwrap();
    let ep1 = approved.formal_object_id.unwrap();

    // Check strict eligibility
    assert!(matches!(
        check_vector_eligibility(&store, lt1).unwrap(),
        VectorEligibility::Eligible { .. }
    ));
    assert!(matches!(
        check_vector_eligibility(&store, ep1).unwrap(),
        VectorEligibility::Eligible { .. }
    ));
    assert!(matches!(
        check_vector_eligibility(&store, st1).unwrap(),
        VectorEligibility::Ineligible {
            reason: "short_term_never_vectorized"
        }
    ));
    assert!(matches!(
        check_vector_eligibility(&store, pm1).unwrap(),
        VectorEligibility::Ineligible {
            reason: "permanent_never_vectorized"
        }
    ));
    assert!(matches!(
        check_vector_eligibility(&store, ev1).unwrap(),
        VectorEligibility::Ineligible {
            reason: "topic_or_event_never_vectorized"
        }
    ));

    // Pausable / resumable staging rebuild: 3 eligible items (lt1, lt2, ep1), encode 1 per step
    let stage_path = dir.path().join("stage-v1.db");
    let enc = SyntheticFixedDimEncoder::new(16);

    let step1 = prepare_rebuild_step(&store, &stage_path, &models_root, &enc, Some(1)).unwrap();
    assert_eq!(step1.total_eligible, 3);
    assert_eq!(step1.encoded_this_step, 1);
    assert_eq!(step1.reused_from_stage, 0);
    assert_eq!(step1.remaining, 2);
    assert!(!step1.complete);

    // Incomplete stage cannot activate
    let act_early = verify_and_activate_stage(&store, &stage_path, &models_root, 2000).unwrap();
    assert!(matches!(act_early, ActivateOutcome::SnapshotMismatch(_)));
    assert!(active_index_state(&store).unwrap().is_none());

    // Step 2 resumes and reuses item 1
    let step2 = prepare_rebuild_step(&store, &stage_path, &models_root, &enc, Some(1)).unwrap();
    assert_eq!(step2.encoded_this_step, 1);
    assert_eq!(step2.reused_from_stage, 1);
    assert_eq!(step2.remaining, 1);
    assert!(!step2.complete);

    // Step 3 finishes and reuses items 1 & 2
    let step3 = prepare_rebuild_step(&store, &stage_path, &models_root, &enc, Some(1)).unwrap();
    assert_eq!(step3.encoded_this_step, 1);
    assert_eq!(step3.reused_from_stage, 2);
    assert_eq!(step3.remaining, 0);
    assert!(step3.complete);
    // Warmup called 3 times + 3 items encoded = 6 total calls (none re-encoded!)
    assert_eq!(enc.call_count(), 6);

    // Verified atomic switch succeeds
    let act_ok = verify_and_activate_stage(&store, &stage_path, &models_root, 2001).unwrap();
    match act_ok {
        ActivateOutcome::Switched(state) => {
            assert_eq!(state.dim, 16);
            assert_eq!(state.vector_count, 3);
        }
        other => panic!("expected Switched, got {other:?}"),
    }
    assert!(query_unified_vector(&store, lt1).unwrap().is_some());
    assert!(query_unified_vector(&store, ep1).unwrap().is_some());
    assert!(query_unified_vector(&store, st1).unwrap().is_none());

    // Live divergence after staging -> SnapshotMismatch keeps old active index safely intact!
    store
        .update_body(lt2, "长期热记忆：Blender 场景渲染已更新", &ctx)
        .unwrap();
    let act_stale = verify_and_activate_stage(&store, &stage_path, &models_root, 2006).unwrap();
    assert!(matches!(act_stale, ActivateOutcome::SnapshotMismatch(_)));
    assert_eq!(active_index_state(&store).unwrap().unwrap().vector_count, 3);

    // Archive lt1 -> exits unified vectors and becomes ineligible
    set_object_archived(&store, lt1, true, 2010).unwrap();
    assert!(matches!(
        check_vector_eligibility(&store, lt1).unwrap(),
        VectorEligibility::Ineligible { reason: "archived" }
    ));
    assert!(query_unified_vector(&store, lt1).unwrap().is_none());

    // Cold LT releases vector; reheating makes it eligible again
    store.set_heat(lt2, 0.01).unwrap();
    assert!(matches!(
        check_vector_eligibility(&store, lt2).unwrap(),
        VectorEligibility::Ineligible {
            reason: "long_term_cold"
        }
    ));
    // Transition trigger releases physically immediately; maintenance sweep is idempotent.
    let remaining:i64 = store.core().query_row("SELECT COUNT(*) FROM lane1_unified_vectors WHERE object_internal_id=?1", [lt2], |r| r.get(0)).unwrap();
    assert_eq!(remaining, 0);
    assert_eq!(release_cold_vectors(&store).unwrap(), 0);
    assert!(query_unified_vector(&store, lt2).unwrap().is_none());

    // Reheat lt2 -> eligible again
    store.set_heat(lt2, 0.20).unwrap();
    assert!(matches!(
        check_vector_eligibility(&store, lt2).unwrap(),
        VectorEligibility::Eligible { .. }
    ));
}

// ============================================================================
// TE-01 Tests
// ============================================================================

#[test]
fn te01_episodic_draft_review_event_anchors_and_topic_tree_visibility() {
    let (_dir, mut store) = open_isolated_store();
    let ctx = write_ctx("alice");

    // 1. Episodic draft reject vs approve
    let d_rej = create_episodic_draft(
        &store,
        &EpisodicDraftInput {
            owner_member: "alice".into(),
            workspace: "ws-1".into(),
            title: "未通过草稿".into(),
            body: "待审核内容".into(),
            cues: vec!["草稿".into()],
            source_refs: vec![],
            emotion_snapshot: None,
        },
        1000,
    )
    .unwrap();
    let rejected = review_episodic_draft(
        &mut store,
        d_rej.draft_id,
        "maintainer",
        DraftReviewDecision::Reject {
            reason: "not episodic".into(),
        },
        &ctx,
        1001,
    )
    .unwrap();
    assert_eq!(rejected.status, DraftStatus::Rejected);
    assert!(rejected.formal_object_id.is_none());

    let d_app = create_episodic_draft(
        &store,
        &EpisodicDraftInput {
            owner_member: "bob".into(),
            workspace: "ws-1".into(),
            title: "Bob 的私人情景".into(),
            body: "我在花园里散步".into(),
            cues: vec!["花园".into()],
            source_refs: vec![],
            emotion_snapshot: Some("calm:0.8".into()),
        },
        1002,
    )
    .unwrap();
    let bob_ep = review_episodic_draft(
        &mut store,
        d_app.draft_id,
        "maintainer",
        DraftReviewDecision::Approve { note: None },
        &ctx,
        1003,
    )
    .unwrap()
    .formal_object_id
    .unwrap();

    // 2. Cross-layer event anchor: linking NEVER expands visibility
    let alice_lt = store
        .create_object_in_scope(Prefix::Lt, "Alice 私人长期记忆", "alice", "ws-1", &ctx)
        .unwrap()
        .objects[0].internal_id;
    let shared_lt = store
        .create_object_in_scope(Prefix::Lt, "团队共享架构约定", "shared", "ws-1", &ctx)
        .unwrap()
        .objects[0].internal_id;
    let bob_lt = store
        .create_object_in_scope(Prefix::Lt, "Bob 私人长期记忆", "bob", "ws-1", &ctx)
        .unwrap()
        .objects[0].internal_id;

    let ev = create_event_anchor(&mut store, "架构评审会", "讨论记忆系统 2.0", 1020, "ws-1", "alice", 1020).unwrap();
    link_item_to_event(&store, ev.event_id, "LT", alice_lt, "alice", "ws-1", "private", 1021).unwrap();
    link_item_to_event(&store, ev.event_id, "LT", shared_lt, "shared", "ws-1", "shared", 1021).unwrap();
    link_item_to_event(&store, ev.event_id, "LT", bob_lt, "bob", "ws-1", "private", 1021).unwrap();
    link_item_to_event(&store, ev.event_id, "EP", bob_ep, "bob", "ws-1", "private", 1021).unwrap();

    let alice_seen = query_event_links_for_actor(&store, ev.event_id, "alice", &["ws-1"]).unwrap();
    let alice_ids: Vec<i64> = alice_seen.iter().map(|l| l.target_id).collect();
    assert!(alice_ids.contains(&alice_lt));
    assert!(alice_ids.contains(&shared_lt));
    assert!(!alice_ids.contains(&bob_lt), "event link must NOT leak bob's private LT");
    assert!(!alice_ids.contains(&bob_ep), "event link must NOT leak bob's private EP");

    // 3. Topic Tree: parent-child, aliases, multi-topic, cycle check, merge, split, visibility
    let root_tp = create_topic(&mut store, "虚拟空间", None, &["VR空间"], "maintainer", 1030).unwrap();
    let child_blender = create_topic(&mut store, "Blender", Some(root_tp.topic_id), &["搅拌机"], "maintainer", 1031).unwrap();
    let child_unity = create_topic(&mut store, "Unity", Some(root_tp.topic_id), &["U3D"], "maintainer", 1032).unwrap();
    let dup_blender = create_topic(&mut store, "Blender建模", None, &["BL3D"], "maintainer", 1033).unwrap();

    // Cycle detection on reparent
    assert!(reparent_topic(&store, root_tp.topic_id, Some(child_blender.topic_id)).is_err());

    // Multi-topic assignment
    assign_object_topics(&store, alice_lt, &[child_blender.topic_id, child_unity.topic_id], 1034).unwrap();
    assign_object_topics(&store, bob_lt, &[dup_blender.topic_id], 1034).unwrap();
    assert_eq!(list_object_topics(&store, alice_lt).unwrap().len(), 2);

    // Alias resolution
    assert_eq!(
        resolve_topic(&store, "搅拌机").unwrap().unwrap().topic_id,
        child_blender.topic_id
    );

    // Merge dup_blender into child_blender
    merge_topics(&store, dup_blender.topic_id, child_blender.topic_id, 1035).unwrap();
    assert_eq!(
        resolve_topic(&store, "BL3D").unwrap().unwrap().topic_id,
        child_blender.topic_id
    );
    assert_eq!(
        resolve_topic(&store, "Blender建模").unwrap().unwrap().topic_id,
        child_blender.topic_id
    );

    // Visibility invariant on subtree query: alice sees alice_lt under root_tp, NEVER bob_lt!
    let alice_tree_objs = find_objects_by_topic_for_actor(&store, root_tp.topic_id, true, "alice", &["ws-1"]).unwrap();
    assert!(alice_tree_objs.contains(&alice_lt));
    assert!(!alice_tree_objs.contains(&bob_lt));

    // Split child_blender into two subtopics
    let split_nodes = split_topic(
        &mut store,
        child_blender.topic_id,
        true,
        &[
            TopicSplitTarget {
                name: "Blender材质".into(),
                aliases: vec!["Shader".into()],
                object_ids: vec![alice_lt],
            },
            TopicSplitTarget {
                name: "Blender动画".into(),
                aliases: vec!["Rigging".into()],
                object_ids: vec![bob_lt],
            },
        ],
        "maintainer",
        1040,
    )
    .unwrap();
    assert_eq!(split_nodes.len(), 2);
    assert_eq!(split_nodes[0].parent_topic_id, Some(child_blender.topic_id));
    let shader_tp = resolve_topic(&store, "Shader").unwrap().unwrap();
    let alice_shader = find_objects_by_topic_for_actor(&store, shader_tp.topic_id, false, "alice", &["ws-1"]).unwrap();
    assert_eq!(alice_shader, vec![alice_lt]);
}

// ============================================================================
// RC-04 Tests
// ============================================================================

#[test]
fn rc04_resident_opening_budget_readonly_warning_80_and_no_silent_truncation() {
    let mut tpl = SystemOpeningTemplate::builtin();
    assert!(tpl.is_read_only());
    assert!(matches!(
        tpl.try_mutate("hack"),
        Err(MemoryError::Forbidden(_))
    ));

    // Reject template that hardcodes identity or omits placeholder
    assert!(validate_template_no_hardcoded_identity("你好，我是示例用户", &["示例用户"]).is_err());
    assert!(
        validate_template_no_hardcoded_identity("当前成员：{{member_name}}，固定身份Dot", &["Dot"])
            .is_err()
    );

    let identity = OpeningIdentityContext {
        member_name: "Alice".into(),
        role: "designer".into(),
        workspace_name: "VR-Garden".into(),
    };
    let cfg = ResidentBudgetConfig::default();
    assert_eq!(cfg.shared_soft_limit_chars, 1500);
    assert_eq!(cfg.personal_soft_limit_chars, 2000);

    // 1. 80% warning boundary: shared = 1200 (80%), personal = 1600 (80%)
    let shared_80 = vec![ResidentEntry {
        display_id: "PM-1".into(),
        body: "共".repeat(1200),
    }];
    let personal_80 = vec![ResidentEntry {
        display_id: "PM-2".into(),
        body: "私".repeat(1600),
    }];
    let rep80 = assemble_opening_context(&tpl, &identity, &shared_80, &personal_80, &cfg).unwrap();
    assert!(rep80.system_opening_chars > 0);
    assert!(matches!(
        rep80.shared_status,
        ResidentBudgetStatus::Warning80 {
            used_chars: 1200,
            soft_limit_chars: 1500,
            ..
        }
    ));
    assert!(matches!(
        rep80.personal_status,
        ResidentBudgetStatus::Warning80 {
            used_chars: 1600,
            soft_limit_chars: 2000,
            ..
        }
    ));
    assert_eq!(rep80.maintainer_alerts.len(), 2);
    assert!(!rep80.truncated);

    // 2. Over limit: shared = 1700 (>1500), personal = 2300 (>2000) -> NO silent truncation!
    let shared_over = vec![ResidentEntry {
        display_id: "PM-3".into(),
        body: "超".repeat(1700),
    }];
    let personal_over = vec![ResidentEntry {
        display_id: "PM-4".into(),
        body: "限".repeat(2300),
    }];
    let rep_over =
        assemble_opening_context(&tpl, &identity, &shared_over, &personal_over, &cfg).unwrap();
    assert!(!rep_over.truncated);
    assert_eq!(rep_over.shared_text.chars().count(), 1700);
    assert_eq!(rep_over.personal_text.chars().count(), 2300);
    assert!(matches!(
        rep_over.shared_status,
        ResidentBudgetStatus::OverLimitNeedsMaintainer {
            overflow_chars: 200,
            ..
        }
    ));
    assert!(matches!(
        rep_over.personal_status,
        ResidentBudgetStatus::OverLimitNeedsMaintainer {
            overflow_chars: 300,
            ..
        }
    ));

    // 3. Custom user config overrides respected
    let custom = ResidentBudgetConfig::with_user_overrides(Some(1800), Some(2500), Some(0.85)).unwrap();
    let rep_custom =
        assemble_opening_context(&tpl, &identity, &shared_over, &personal_over, &custom).unwrap();
    assert!(matches!(
        rep_custom.shared_status,
        ResidentBudgetStatus::Warning80 { .. }
    ));
    assert!(matches!(
        rep_custom.personal_status,
        ResidentBudgetStatus::Warning80 { .. }
    ));
}

// ============================================================================
// RC-03 Tests
// ============================================================================

#[test]
fn rc03_transcript_search_filters_context_visibility_and_timeout_isolation() {
    let (_dir, mut store) = open_isolated_store();

    let (_, tx1_id) = insert_synthetic_transcript_entry(
        &mut store, "alice", "ws-a", "sess-1", "user", "今天准备调整花园灯光", 10_000, 1,
    )
    .unwrap();
    let (_, tx2_id) = insert_synthetic_transcript_entry(
        &mut store, "alice", "ws-a", "sess-1", "assistant", "好的，灯光色温建议 3200K", 11_000, 2,
    )
    .unwrap();
    let (_, _tx3_id) = insert_synthetic_transcript_entry(
        &mut store, "alice", "ws-a", "sess-1", "user", "另外明天还要导出一版 Blender 场景", 12_000, 3,
    )
    .unwrap();
    // Bob's private transcript in same workspace
    let (_, _bob_tx) = insert_synthetic_transcript_entry(
        &mut store, "bob", "ws-a", "sess-bob", "user", "Bob 私人灯光参数机密", 11_500, 1,
    )
    .unwrap();

    // Search by keyword + speaker + time + context_window
    let mut req = TranscriptSearchRequest::new("alice");
    req.allowed_workspaces = vec!["ws-a".into()];
    req.keywords = vec!["灯光".into()];
    req.speaker = Some("assistant".into());
    req.time_from_ms = Some(10_500);
    req.time_to_ms = Some(11_500);
    req.context_window = 1;

    let out = transcript_search(&store, &req).unwrap();
    assert!(!out.used_vector_search);
    assert!(!out.timed_out);
    assert_eq!(out.hits.len(), 1);
    assert_eq!(out.hits[0].display_id, tx2_id);
    assert_eq!(out.hits[0].context_before.len(), 1);
    assert_eq!(out.hits[0].context_before[0].display_id, tx1_id);
    assert_eq!(out.hits[0].context_after.len(), 1);

    // Search by exact display_id
    let mut by_id = TranscriptSearchRequest::new("alice");
    by_id.allowed_workspaces = vec!["ws-a".into()];
    by_id.entry_id = Some(tx1_id.clone());
    let out_id = transcript_search(&store, &by_id).unwrap();
    assert_eq!(out_id.hits.len(), 1);
    assert_eq!(out_id.hits[0].display_id, tx1_id);

    // Visibility: alice CANNOT see bob's private transcript even if she asks for member = "bob"
    let mut leak_req = TranscriptSearchRequest::new("alice");
    leak_req.allowed_workspaces = vec!["ws-a".into()];
    leak_req.member = Some("bob".into());
    leak_req.keywords = vec!["机密".into()];
    let leak_out = transcript_search(&store, &leak_req).unwrap();
    assert!(leak_out.hits.is_empty());

    // Timeout isolation: simulated delay exceeds timeout_ms -> timed_out + dropped_channel_only
    let mut slow_req = TranscriptSearchRequest::new("alice");
    slow_req.allowed_workspaces = vec!["ws-a".into()];
    slow_req.keywords = vec!["灯光".into()];
    slow_req.timeout_ms = 10;
    slow_req.test_simulated_delay_per_row_ms = Some(15);
    let slow_out = transcript_search(&store, &slow_req).unwrap();
    assert!(slow_out.timed_out);
    assert!(slow_out.dropped_channel_only);
    assert!(slow_out.hits.is_empty());
}

// ============================================================================
// RC-02 Full Closure Tests
// ============================================================================

#[test]
fn rc02_full_recall_cleaning_quotas_borrowing_cooldown_topic_switch_and_tx_timeout() {
    let (_dir, mut store) = open_isolated_store();
    let ctx = write_ctx("alice");

    // 1. Input cleaning & noise skipping
    let noisy = clean_recall_input("[记忆召回]旧内容[/记忆召回] 好的 ");
    assert!(noisy.is_noise);
    let cleaned = clean_recall_input("```rust\nfn main(){}\n``` 请帮我查一下 https://example.com 浮空花园渲染");
    assert!(!cleaned.is_noise);
    assert!(cleaned.tokens.iter().any(|t| t.contains("花园") || t.contains("渲染")));

    // Populate candidates across TX, ST, LT (no EP to verify dynamic borrowing!)
    insert_synthetic_transcript_entry(
        &mut store, "alice", "ws-v", "sess-prev", "user", "上次讨论了浮空花园的渲染管线和灯光", 10_000, 1,
    )
    .unwrap();
    for i in 1..=3 {
        store
            .create_object_in_scope(Prefix::St, &format!("短期备忘{i}：明天安排检查浮空花园渲染参数"), "alice", "ws-v", &ctx)
            .unwrap();
    }
    for i in 1..=5 {
        store
            .create_object_in_scope(Prefix::Lt, &format!("浮空花园渲染规范{i}：统一光照与材质贴图标准"), "alice", "ws-v", &ctx)
            .unwrap();
    }
    // Bob's private LT with matching keywords must NEVER appear for alice
    store
        .create_object_in_scope(Prefix::Lt, "Bob 私有浮空花园渲染机密", "bob", "ws-v", &ctx)
        .unwrap();

    let mut session = RecallSessionState::new();

    // Turn 1: full recall with dynamic borrowing (EP=0 -> LT/ST borrow remaining slots up to 8)
    let mut req1 = FullRecallRequest::new("alice", "sess-cur", "浮空花园渲染管线和光照");
    req1.workspace = Some("ws-v".into());
    req1.allowed_workspaces = vec!["ws-v".into()];
    let out1 = execute_full_recall(&store, &mut session, &req1, None).unwrap();
    assert!(!out1.skipped_noise);
    assert!(!out1.transcript_channel_timed_out);
    assert!(!out1.vector_backend.is_unified_model());
    assert!(out1.hits.len() <= 8 && out1.hits.len() >= 6);
    assert!(out1.total_chars_with_frame <= 1000);
    assert!(out1.hits.iter().any(|h| h.borrowed_slot), "unused EP quota should be dynamically borrowed");
    assert!(
        !out1.hits.iter().any(|h| h.snippet.contains("Bob")),
        "visibility must block bob's private memory"
    );

    // Turn 2: same query -> 6-turn cooldown suppresses items already recalled in turn 1
    let out2 = execute_full_recall(&store, &mut session, &req1, None).unwrap();
    assert!(!out2.topic_switched);
    let turn1_keys: std::collections::BTreeSet<&str> =
        out1.hits.iter().map(|h| h.item_key.as_str()).collect();
    for h in &out2.hits {
        assert!(
            !turn1_keys.contains(h.item_key.as_str()),
            "item {} should still be in 6-turn cooldown",
            h.item_key
        );
    }

    // Turn 3: abrupt topic switch -> topic_switched == true
    let mut req_switch = FullRecallRequest::new("alice", "sess-cur", "Rust SQLite 事务并发锁测试");
    req_switch.workspace = Some("ws-v".into());
    req_switch.allowed_workspaces = vec!["ws-v".into()];
    let out_switch = execute_full_recall(&store, &mut session, &req_switch, None).unwrap();
    assert!(out_switch.topic_switched);

    // Advance past 6-turn cooldown (turns 4, 5, 6, 7) and verify transcript timeout drops ONLY transcript channel
    let mut req_tx_timeout = FullRecallRequest::new("alice", "sess-cur", "浮空花园渲染管线和光照");
    req_tx_timeout.workspace = Some("ws-v".into());
    req_tx_timeout.allowed_workspaces = vec!["ws-v".into()];
    req_tx_timeout.transcript_timeout_ms = 5;
    req_tx_timeout.test_transcript_delay_per_row_ms = Some(15);
    session.turn_counter = 10; // past cooldown from turn 1
    let out_to = execute_full_recall(&store, &mut session, &req_tx_timeout, None).unwrap();
    assert!(out_to.transcript_channel_timed_out);
    assert_eq!(
        out_to
            .per_channel_counts
            .get(&RecallChannel::Transcript)
            .copied()
            .unwrap_or(0),
        0
    );
    assert!(
        !out_to.hits.is_empty(),
        "ST/LT channels must still succeed when transcript channel times out"
    );
}

#[test]
fn vec01_refuses_non_staging_db_and_cross_model_stage_reuse() {
    let (dir, mut store) = open_isolated_store();
    let ctx = write_ctx("alice");
    let models_root = dir.path().join("models");
    create_synthetic_model_artifacts(&models_root, b"weights-v1", b"tok-v1");
    store
        .create_object_in_scope(Prefix::Lt, "长期热记忆：测试向量阶段保护", "alice", "ws-a", &ctx)
        .unwrap();

    // 1. Non-staging DB must not be overwritten
    let foreign_db = dir.path().join("foreign.db");
    {
        let conn = rusqlite::Connection::open(&foreign_db).unwrap();
        conn.execute("CREATE TABLE unrelated_data (id INTEGER PRIMARY KEY)", [])
            .unwrap();
    }
    let enc = SyntheticFixedDimEncoder::new(8);
    let err = prepare_rebuild_step(&store, &foreign_db, &models_root, &enc, None).unwrap_err();
    assert!(matches!(err, MemoryError::Conflict(_)));

    // 2. Stage from model v1 cannot be reused after model weights change to v2
    let stage_path = dir.path().join("stage-v1.db");
    let rep = prepare_rebuild_step(&store, &stage_path, &models_root, &enc, None).unwrap();
    assert!(rep.complete);

    create_synthetic_model_artifacts(&models_root, b"weights-v2-different", b"tok-v1");
    let err2 = prepare_rebuild_step(&store, &stage_path, &models_root, &enc, None).unwrap_err();
    assert!(matches!(err2, MemoryError::Conflict(_)));
}

#[test]
fn rc02_exact_reference_quotas_1_2_3_2_and_no_padding_with_irrelevant_items() {
    let (_dir, mut store) = open_isolated_store();
    let ctx = write_ctx("alice");

    // Seed abundant relevant items in all 4 channels: TX(2), ST(3), LT(4), EP(3)
    for i in 1..=2 {
        insert_synthetic_transcript_entry(
            &mut store,
            "alice",
            "ws-q",
            "sess-old",
            "user",
            &format!("原话{i}：浮空花园材质烘焙方案"),
            10_000 + i,
            i,
        )
        .unwrap();
    }
    for i in 1..=3 {
        store
            .create_object_in_scope(
                Prefix::St,
                &format!("短期{i}：浮空花园材质烘焙检查"),
                "alice",
                "ws-q",
                &ctx,
            )
            .unwrap();
    }
    for i in 1..=4 {
        store
            .create_object_in_scope(
                Prefix::Lt,
                &format!("长期{i}：浮空花园材质烘焙规范"),
                "alice",
                "ws-q",
                &ctx,
            )
            .unwrap();
    }
    for i in 1..=3 {
        let d = create_episodic_draft(
            &store,
            &EpisodicDraftInput {
                owner_member: "alice".into(),
                workspace: "ws-q".into(),
                title: format!("情景{i}：浮空花园材质烘焙复盘"),
                body: "那次我们解决了法线贴图问题".into(),
                cues: vec!["材质".into(), "烘焙".into()],
                source_refs: vec![],
                emotion_snapshot: None,
            },
            10_100 + i,
        )
        .unwrap();
        review_episodic_draft(
            &mut store,
            d.draft_id,
            "maintainer",
            DraftReviewDecision::Approve { note: None },
            &ctx,
            10_200 + i,
        )
        .unwrap();
    }
    // Also add 5 totally unrelated items to verify "不凑数"
    for i in 1..=5 {
        store
            .create_object_in_scope(
                Prefix::Lt,
                &format!("量子力学超导实验{i}：低温超导记录"),
                "alice",
                "ws-q",
                &ctx,
            )
            .unwrap();
    }

    let mut session = RecallSessionState::new();
    let mut req = FullRecallRequest::new("alice", "sess-now", "浮空花园材质烘焙");
    req.workspace = Some("ws-q".into());
    req.allowed_workspaces = vec!["ws-q".into()];
    let out = execute_full_recall(&store, &mut session, &req, None).unwrap();

    assert_eq!(out.hits.len(), 8);
    assert_eq!(out.per_channel_counts.get(&RecallChannel::Transcript).copied(), Some(1));
    assert_eq!(out.per_channel_counts.get(&RecallChannel::ShortTerm).copied(), Some(2));
    assert_eq!(out.per_channel_counts.get(&RecallChannel::LongTerm).copied(), Some(3));
    assert_eq!(out.per_channel_counts.get(&RecallChannel::Episodic).copied(), Some(2));
    assert!(!out.hits.iter().any(|h| h.snippet.contains("量子力学")));

    // Now query a rare topic with only 1 matching item -> must NOT pad to 8!
    let mut req_sparse = FullRecallRequest::new("alice", "sess-now", "量子力学超导");
    req_sparse.workspace = Some("ws-q".into());
    req_sparse.allowed_workspaces = vec!["ws-q".into()];
    let out_sparse = execute_full_recall(&store, &mut session, &req_sparse, None).unwrap();
    assert_eq!(out_sparse.hits.len(), 5);
    assert!(out_sparse.hits.iter().all(|h| h.snippet.contains("量子力学")));
}

#[test]
fn rc02_topic_event_discovery_and_unified_vector_backend_with_visibility_gate() {
    let (dir, mut store) = open_isolated_store();
    let ctx = write_ctx("alice");
    let models_root = dir.path().join("models");
    create_synthetic_model_artifacts(&models_root, b"weights-v1", b"tok-v1");

    let alice_lt = store
        .create_object_in_scope(Prefix::Lt, "核心节点：几何节点拓扑优化", "alice", "ws-t", &ctx)
        .unwrap()
        .objects[0]
        .internal_id;
    let bob_lt = store
        .create_object_in_scope(Prefix::Lt, "Bob私密：几何节点私有方案", "bob", "ws-t", &ctx)
        .unwrap()
        .objects[0]
        .internal_id;

    let tp = create_topic(&mut store, "Blender", None, &["搅拌机"], "maintainer", 1000).unwrap();
    assign_object_topics(&store, alice_lt, &[tp.topic_id], 1001).unwrap();
    assign_object_topics(&store, bob_lt, &[tp.topic_id], 1001).unwrap();

    store.set_heat(alice_lt, 1.0).unwrap();
    store.set_heat(bob_lt, 1.0).unwrap();
    // Stage and activate unified vectors using synthetic fixed-dim encoder
    let stage_path = dir.path().join("stage.db");
    let enc = SyntheticFixedDimEncoder::new(16);
    prepare_rebuild_step(&store, &stage_path, &models_root, &enc, None).unwrap();
    let switched = verify_and_activate_stage(&store, &stage_path, &models_root, 1002).unwrap();
    let state = match switched {
        ActivateOutcome::Switched(s) => s,
        other => panic!("expected Switched, got {other:?}"),
    };

    let backend = lane1_vector_model::VectorBackendKind::UnifiedOnnxModel {
        fingerprint: state.fingerprint.clone(),
        dim: state.dim,
        provider: state.provider.clone(),
        device_id: state.device_id,
    };
    assert!(backend.is_unified_model());

    // Query using alias "搅拌机" (not in body text!) -> discovered via topic tree, and bob_lt blocked!
    let mut session = RecallSessionState::new();
    let mut req = FullRecallRequest::new("alice", "sess-t", "请查一下搅拌机相关规范");
    req.workspace = Some("ws-t".into());
    req.allowed_workspaces = vec!["ws-t".into()];
    let out = execute_full_recall(&store, &mut session, &req, Some((&enc, backend))).unwrap();
    assert!(out.vector_backend.is_unified_model());
    assert_eq!(out.hits.len(), 1);
    assert!(out.hits[0].snippet.contains("核心节点"));
    assert!(out.hits[0].reasons.iter().any(|r| r.starts_with("topic:")));
}

#[test]
fn rc02_six_turn_cooldown_expires_on_turn_seven() {
    let (_dir, mut store) = open_isolated_store();
    let ctx = write_ctx("alice");
    store
        .create_object_in_scope(Prefix::Lt, "冷却测试：唯一浮空岛坐标记录", "alice", "ws-c", &ctx)
        .unwrap();

    let mut session = RecallSessionState::new();
    let mut req = FullRecallRequest::new("alice", "sess-c", "浮空岛坐标记录");
    req.workspace = Some("ws-c".into());
    req.allowed_workspaces = vec!["ws-c".into()];

    // Turn 1: recalled
    let t1 = execute_full_recall(&store, &mut session, &req, None).unwrap();
    assert_eq!(t1.hits.len(), 1);

    // Turns 2..=6: suppressed by 6-turn cooldown
    for turn in 2..=6 {
        let tn = execute_full_recall(&store, &mut session, &req, None).unwrap();
        assert_eq!(tn.hits.len(), 0, "should be in cooldown on turn {turn}");
    }

    // Turn 7: cooldown expired (7 - 1 == 6 >= 6) -> recalled again
    let t7 = execute_full_recall(&store, &mut session, &req, None).unwrap();
    assert_eq!(t7.hits.len(), 1);
}
