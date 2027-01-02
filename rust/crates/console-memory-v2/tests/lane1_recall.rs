// SPDX-License-Identifier: GPL-3.0-only
//! Lane 1 合成测试：严格按 R2 #160 契约验证有效小时衰减、可选短期期限、待整理阈值、
//! 重要度 1–5 与冷热迟滞、情绪仅辅助排序、同会话 30 分钟重复保护、向量资格、预算与 6 轮冷却。

use std::collections::BTreeMap;
use std::sync::{
    atomic::{AtomicI64, Ordering},
    Arc,
};

use console_memory_v2::recall_ext::{
    cosine_similarity, normalize_vector, offline_text_vector, CustomVector, ExtendedRecallQuery,
    RecallExt, RecallPolicy, RecallScope, DEFAULT_COOLDOWN_TURNS, DEFAULT_EFFECTIVE_HALF_LIFE_MS,
    DEFAULT_RECALL_CHAR_BUDGET, DEFAULT_RECALL_LIMIT, DEFAULT_SAME_SESSION_DEDUP_MS, HOUR_MS,
    MINUTE_MS, OFFLINE_VECTOR_SPACE,
};
use console_memory_v2::{
    Clock, ForgetAuthorization, MemoryError, MemoryStore, Prefix, Temperature, WriteContext,
};
use tempfile::TempDir;

const T0: i64 = 1_767_225_600_000;

struct TestClock(AtomicI64);
impl TestClock {
    fn new(ms: i64) -> Arc<Self> {
        Arc::new(Self(AtomicI64::new(ms)))
    }
    fn set(&self, ms: i64) {
        self.0.store(ms, Ordering::SeqCst);
    }
}
impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

struct Harness {
    _root: TempDir,
    _anchor: TempDir,
    store: MemoryStore,
    clock: Arc<TestClock>,
}

impl Harness {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        let anchor = TempDir::new().unwrap();
        let clock = TestClock::new(T0);
        let store = MemoryStore::open_with_anchor(root.path(), anchor.path(), clock.clone()).unwrap();
        Self {
            _root: root,
            _anchor: anchor,
            store,
            clock,
        }
    }
    fn at(&self, delta_ms: i64) -> i64 {
        let now = T0 + delta_ms;
        self.clock.set(now);
        now
    }

    fn active_until(&self, delta_ms: i64) -> i64 {
        let target = T0 + delta_ms;
        let mut current = self.clock.0.load(Ordering::SeqCst);
        while current + HOUR_MS <= target {
            current += HOUR_MS;
            self.clock.set(current);
            seed_activity(&self.store, current);
        }
        self.clock.set(target);
        target
    }
    fn add(&mut self, prefix: Prefix, body: &str, member: &str, workspace: &str) -> i64 {
        let out = self
            .store
            .create_object_in_scope(prefix, body, member, workspace, &WriteContext::default())
            .unwrap();
        out.objects[0].internal_id
    }
}

// 为仍验证原衰减阈值的测试生成合成活动小时；每小时一条。
fn seed_activity(store: &MemoryStore, at: i64) {
    let hour: i64 = store.core().query_row(
        "SELECT CAST(strftime('%s', strftime('%Y-%m-%d %H:00:00', (?1)/1000, 'unixepoch', 'localtime'), 'utc') AS INTEGER)*1000",
        [at], |r| r.get(0),
    ).unwrap();
    store.core().execute(
        "INSERT OR IGNORE INTO effective_activity_hours(hour_start_ms) VALUES (?1)",
        [hour],
    ).unwrap();
}

fn scope() -> RecallScope {
    RecallScope::new("alice", Some("D:\\work\\demo"))
}

#[test]
fn default_policy_matches_r2_160_contract() {
    let p = RecallPolicy::default();
    assert_eq!(p.short_term_ttl_ms, None);
    assert_eq!(p.heat_half_life_ms, DEFAULT_EFFECTIVE_HALF_LIFE_MS);
    assert_eq!(p.heat_half_life_ms, 90 * HOUR_MS);
    assert_eq!(p.same_session_dedup_ms, DEFAULT_SAME_SESSION_DEDUP_MS);
    assert_eq!(p.same_session_dedup_ms, 30 * MINUTE_MS);
    assert!((p.short_term_consolidation_threshold - 0.30).abs() < 1e-9);
    assert!((p.long_term_cold_threshold - 0.05).abs() < 1e-9);
    assert!((p.long_term_reheat_threshold - 0.20).abs() < 1e-9);
    assert_eq!(p.max_recall_items, DEFAULT_RECALL_LIMIT);
    assert_eq!(p.max_recall_items, 8);
    assert_eq!(p.max_recall_chars, DEFAULT_RECALL_CHAR_BUDGET);
    assert_eq!(p.max_recall_chars, 1000);
    assert_eq!(p.cooldown_turns, DEFAULT_COOLDOWN_TURNS);
    assert_eq!(p.cooldown_turns, 6);
    assert_eq!(OFFLINE_VECTOR_SPACE, "synthetic-lexical-fallback-v1");
}

#[test]
fn short_term_has_optional_expiry_and_enters_pending_consolidation_below_30_percent() {
    let mut h = Harness::new();
    let p = RecallPolicy::default();
    let st_no_ttl = h.add(Prefix::St, "明天上午十点开评审会", "alice", "D:\\work\\demo");
    let st_with_ttl = h.add(Prefix::St, "临时验证码提醒", "alice", "D:\\work\\demo");
    h.store.set_heat(st_no_ttl, 1.0).unwrap();
    h.store.set_heat(st_with_ttl, 1.0).unwrap();
    h.store
        .set_short_term_expiry(&scope(), st_with_ttl, T0, T0 + 12 * HOUR_MS, &p)
        .unwrap();

    // 24h 后：未设期限的短期记忆绝不强制过期；显式设 12h 的才过期。
    h.active_until(24 * HOUR_MS);
    let r24 = h.store.maintain_recall(&scope(), T0 + 24 * HOUR_MS, &p).unwrap();
    assert_eq!(r24.expired, vec![st_with_ttl]);
    assert!(r24.pending_consolidation.is_empty());

    // 180 有效小时（两个半衰期）后：热度 = 0.25 < 30%，进入待整理，而非被删除。
    h.active_until(180 * HOUR_MS);
    let r180 = h.store.maintain_recall(&scope(), T0 + 180 * HOUR_MS, &p).unwrap();
    assert!(r180.expired.is_empty());
    assert_eq!(r180.pending_consolidation, vec![st_no_ttl]);
}

#[test]
fn importance_1_to_3_cools_below_5_percent_releases_vector_and_reheats_at_20_percent() {
    let mut h = Harness::new();
    let p = RecallPolicy::default();
    let lt_imp3 = h.add(Prefix::Lt, "普通重要度长期记忆", "alice", "D:\\work\\demo");
    let lt_imp4 = h.add(Prefix::Lt, "高重要度长期记忆不自动转冷", "alice", "D:\\work\\demo");
    h.store.set_heat(lt_imp3, 1.0).unwrap();
    h.store.set_heat(lt_imp4, 1.0).unwrap();
    h.store.set_memory_importance(&scope(), lt_imp3, 3).unwrap();
    h.store.set_memory_importance(&scope(), lt_imp4, 4).unwrap();

    let vec = CustomVector {
        space: "unified-local-test".into(),
        values: vec![1.0, 0.0, 0.0],
    };
    h.store.set_recall_vector(&scope(), lt_imp3, &vec).unwrap();
    h.store.set_recall_vector(&scope(), lt_imp4, &vec).unwrap();

    // 5 个半衰期 (450h) 后热度 = 2^-5 = 0.03125 < 5%
    let t_cold = T0 + 450 * HOUR_MS;
    h.active_until(450 * HOUR_MS);
    let rep = h.store.maintain_recall(&scope(), t_cold, &p).unwrap();
    assert_eq!(rep.vectors_released, vec![lt_imp3]);
    let c3 = rep.heat_changes.iter().find(|c| c.internal_id == lt_imp3).unwrap();
    assert_eq!(c3.current, Temperature::Cold);
    let c4 = rep.heat_changes.iter().find(|c| c.internal_id == lt_imp4).unwrap();
    assert_eq!(c4.current, Temperature::Hot); // 4-5 级不自动转冷

    // 冷记忆不能写向量
    assert!(h.store.set_recall_vector(&scope(), lt_imp3, &vec).is_err());

    // 加热到 0.15 (< 20%) 仍保持冷态（迟滞）
    let mut small_boost = p.clone();
    small_boost.access_heat_boost = 0.10;
    h.active_until(450 * HOUR_MS + 1000);
    let a1 = h.store.access_memory_in_session(&scope(), lt_imp3, "sess-1", t_cold + 1000, &small_boost).unwrap();
    assert_eq!(a1.temperature, Some(Temperature::Cold));

    // 不同会话再次访问，达到 >= 20% 后转热，并允许重新编码向量
    h.active_until(450 * HOUR_MS + 2000);
    let a2 = h.store.access_memory_in_session(&scope(), lt_imp3, "sess-2", t_cold + 2000, &small_boost).unwrap();
    assert!(a2.heat >= 0.20);
    assert_eq!(a2.temperature, Some(Temperature::Hot));
    h.store.set_recall_vector(&scope(), lt_imp3, &vec).unwrap();
}

#[test]
fn emotion_only_assists_ranking_never_slows_decay_or_breaks_relevance_threshold() {
    let mut h = Harness::new();
    let p = RecallPolicy::default();
    let a = h.add(Prefix::Lt, "项目架构评审记录", "alice", "D:\\work\\demo");
    let b = h.add(Prefix::Lt, "项目架构评审记录", "alice", "D:\\work\\demo");
    let unrelated = h.add(Prefix::Lt, "今天中午吃了番茄炒蛋", "alice", "D:\\work\\demo");
    h.store.set_heat(a, 1.0).unwrap();
    h.store.set_heat(b, 1.0).unwrap();
    h.store.set_heat(unrelated, 1.0).unwrap();

    // 给 b 和 unrelated 记录强烈情绪
    h.store.record_emotion("alice", "joy", 1.0, Some(b)).unwrap();
    h.store.record_emotion("alice", "joy", 1.0, Some(unrelated)).unwrap();

    // 90 有效小时后，a 与 b 衰减完全一致（情绪不延缓热衰减！）
    h.active_until(90 * HOUR_MS);
    let rep = h.store.maintain_recall(&scope(), T0 + 90 * HOUR_MS, &p).unwrap();
    let ha = rep.heat_changes.iter().find(|c| c.internal_id == a).unwrap().heat;
    let hb = rep.heat_changes.iter().find(|c| c.internal_id == b).unwrap().heat;
    assert!((ha - 0.5).abs() < 1e-6);
    assert!((ha - hb).abs() < 1e-9);

    // 检索“项目架构评审”，b 因情绪辅助排序在 a 之前，但无关的 unrelated 不能靠情绪突破相关性门槛！
    let mut q = ExtendedRecallQuery::new(scope(), Some("项目架构评审"));
    q.emotion = Some("joy".into());
    q.min_similarity = 0.25;
    let hits = h.store.recall_extended(&q, T0 + 90 * HOUR_MS, &p).unwrap();
    let hit_ids: Vec<i64> = hits.iter().map(|x| x.hit.internal_id).collect();
    assert_eq!(hit_ids, vec![b, a]);
    assert!(!hit_ids.contains(&unrelated));
}

#[test]
fn same_session_30_min_repeat_protection_prevents_double_heating() {
    let mut h = Harness::new();
    let p = RecallPolicy::default();
    let lt = h.add(Prefix::Lt, "长期架构约束", "alice", "D:\\work\\demo");
    h.store.set_heat(lt, 0.40).unwrap();

    h.active_until(1000);
    let first = h.store.access_memory_in_session(&scope(), lt, "s1", T0 + 1000, &p).unwrap();
    assert!(!first.deduped_in_session);
    assert!((first.heat - 0.65).abs() < 1e-4);

    // 10 分钟后同会话重复访问：触发 30 分钟重复保护，不再加热
    h.active_until(10 * MINUTE_MS);
    let second = h.store.access_memory_in_session(&scope(), lt, "s1", T0 + 10 * MINUTE_MS, &p).unwrap();
    assert!(second.deduped_in_session);
    assert!(second.heat <= first.heat);

    // 31 分钟后同会话访问：保护窗口已过，允许再次加热
    h.active_until(31 * MINUTE_MS);
    let third = h.store.access_memory_in_session(&scope(), lt, "s1", T0 + 31 * MINUTE_MS, &p).unwrap();
    assert!(!third.deduped_in_session);
    assert!(third.heat > second.heat);
}

#[test]
fn only_hot_lt_and_formal_ep_are_eligible_for_unified_vector_storage() {
    let mut h = Harness::new();
    let st = h.add(Prefix::St, "短期一句正文", "alice", "D:\\work\\demo");
    let pm = h.add(Prefix::Pm, "常驻约束", "alice", "D:\\work\\demo");
    let lt = h.add(Prefix::Lt, "长期热记忆", "alice", "D:\\work\\demo");
    let ep = h.add(Prefix::Ep, "正式情景记录", "alice", "D:\\work\\demo");
    let v = CustomVector {
        space: "unified-local-test".into(),
        values: vec![0.6, 0.8],
    };
    assert!(h.store.set_recall_vector(&scope(), st, &v).is_err());
    assert!(h.store.set_recall_vector(&scope(), pm, &v).is_err());
    assert!(h.store.set_recall_vector(&scope(), lt, &v).is_ok());
    assert!(h.store.set_recall_vector(&scope(), ep, &v).is_err());
    // Actual formal review, not a fabricated EP row or direct vector flag.
    use console_memory_v2::lane1_topic_event::{
        create_episodic_draft, review_episodic_draft, EpisodicDraftInput, DraftReviewDecision,
    };
    let draft = create_episodic_draft(&h.store,&EpisodicDraftInput {
        owner_member:"alice".into(),workspace:r"D:\work\demo".into(),title:"synthetic reviewed EP".into(),
        body:"synthetic body".into(),cues:vec![],source_refs:vec![],emotion_snapshot:None,
    },T0).unwrap();
    let approved=review_episodic_draft(&mut h.store,draft.draft_id,"maintainer",
        DraftReviewDecision::Approve{note:None},&WriteContext::default(),T0).unwrap();
    assert!(h.store.set_recall_vector(&scope(),approved.formal_object_id.unwrap(),&v).is_ok());
}

#[test]
fn budget_8_items_1000_chars_with_frame_and_6_turn_cooldown() {
    let mut h = Harness::new();
    let p = RecallPolicy::default();
    let mut ids = Vec::new();
    for i in 0..12 {
        let body = format!("工作区约定条目 {i}：{}", "甲".repeat(80));
        let id = h.add(Prefix::Lt, &body, "alice", "D:\\work\\demo");
        h.store.set_heat(id, 0.8).unwrap();
        ids.push(id);
    }

    // 默认最多 8 条、含外框 1000 字符
    let mut q = ExtendedRecallQuery::new(scope(), Some("工作区约定条目"));
    q.recent_turn_hits = BTreeMap::from([(ids[0], 0), (ids[1], 5), (ids[2], 6)]);
    let hits = h.store.recall_extended(&q, T0 + 1000, &p).unwrap();
    assert!(hits.len() <= 8);
    let total_chars: usize = q.frame_overhead_chars
        + hits
            .iter()
            .map(|x| x.hit.display_id.chars().count() + x.hit.body.chars().count() + 4)
            .sum::<usize>();
    assert!(total_chars <= 1000);
    // ids[0] (0 turns ago) 和 ids[1] (5 turns ago) 在 6 轮冷却内，被跳过；ids[2] (6 turns ago) 已出冷却
    assert!(!hits.iter().any(|x| x.hit.internal_id == ids[0]));
    assert!(!hits.iter().any(|x| x.hit.internal_id == ids[1]));
}

#[test]
fn vector_math_and_forget_purging_invariants() {
    assert!(normalize_vector(&[]).is_err());
    assert!(normalize_vector(&[0.0, 0.0]).is_err());
    assert!(normalize_vector(&[f64::NAN]).is_err());
    let sim = cosine_similarity(&[1.0, 0.0], &[1.0, 0.0]).unwrap();
    assert!((sim - 1.0).abs() < 1e-9);
    let _ = offline_text_vector("测试合成词法降级");

    let mut h = Harness::new();
    let p = RecallPolicy::default();
    let lt = h.add(Prefix::Lt, "敏感长期内容", "alice", "D:\\work\\demo");
    let v = CustomVector {
        space: "unified-local-test".into(),
        values: vec![1.0, 0.0],
    };
    h.store.set_recall_vector(&scope(), lt, &v).unwrap();
    h.store
        .forget_permanently(
            lt,
            &ForgetAuthorization {
                explicit: true,
                authorized_by: "alice".into(),
            },
        )
        .unwrap();
    let err = h.store.access_memory(&scope(), lt, T0 + 1000, &p).unwrap_err();
    assert!(matches!(err, MemoryError::Forbidden(_)));
    let _ = h.at(2000);
}

mod restored_lane1 {
// SPDX-License-Identifier: GPL-3.0-only
//! 恢复整合前 lane1 的 15 项测试，过时断言按 R2 #160 调整。

#[allow(unused_imports)]
pub use console_memory_v2::*;

use console_memory_v2::recall_ext;

use std::sync::{
    atomic::{AtomicI64, Ordering},
    Arc,
};

use recall_ext::*;
use tempfile::TempDir;

const T0: i64 = 1_798_770_907_000;
const HOUR: i64 = 3_600_000;

struct TestClock(AtomicI64);
impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

struct Fixture {
    s: Option<MemoryStore>,
    d: TempDir,
    a: TempDir,
    clock: Arc<TestClock>,
}

impl Fixture {
    fn new() -> Self {
        let d = TempDir::new().unwrap();
        let a = TempDir::new().unwrap();
        let clock = Arc::new(TestClock(AtomicI64::new(T0)));
        let s = MemoryStore::open_with_anchor(d.path(), a.path(), clock.clone()).unwrap();
        Self {
            s: Some(s),
            d,
            a,
            clock,
        }
    }
    fn s(&mut self) -> Synced<'_> {
        Synced {
            s: self.s.as_mut().unwrap(),
            clock: self.clock.clone(),
        }
    }
    fn at(&mut self, offset: i64) -> i64 {
        self.clock.0.store(T0 + offset, Ordering::SeqCst);
        T0 + offset
    }
    fn create_in(&mut self, prefix: Prefix, body: &str, member: &str, ws: &str) -> i64 {
        let mut s = self.s();
        let id = s
            .create_object(prefix, body, &WriteContext::default())
            .unwrap()
            .objects[0]
            .internal_id;
        s.register_layer_scope(id, member, ws).unwrap();
        if prefix == Prefix::Lt {
            s.set_heat(id, 2.0).unwrap();
        }
        id
    }
    fn create(&mut self, prefix: Prefix, body: &str) -> i64 {
        self.create_in(prefix, body, "m1", "ws")
    }
    fn recall(&mut self, text: Option<&str>, now: i64) -> Vec<ExtendedRecallHit> {
        self.s()
            .recall_extended(&ExtendedRecallQuery::new(scope(), text), now, &p())
            .unwrap()
    }
    fn forget(&mut self, id: i64) {
        self.s()
            .forget_permanently(
                id,
                &ForgetAuthorization {
                    explicit: true,
                    authorized_by: "synthetic-owner".into(),
                },
            )
            .unwrap();
    }
    fn reopen(&mut self) {
        drop(self.s.take());
        self.s = Some(
            MemoryStore::open_with_anchor(self.d.path(), self.a.path(), self.clock.clone())
                .unwrap(),
        );
    }
    fn count(&mut self, sql: &str, id: i64) -> i64 {
        self.s().core().query_row(sql, [id], |r| r.get(0)).unwrap()
    }
}


struct Synced<'a> {
    s: &'a mut MemoryStore,
    clock: Arc<TestClock>,
}
impl std::ops::Deref for Synced<'_> {
    type Target = MemoryStore;
    fn deref(&self) -> &MemoryStore { self.s }
}
impl std::ops::DerefMut for Synced<'_> {
    fn deref_mut(&mut self) -> &mut MemoryStore { self.s }
}
impl Synced<'_> {
    fn sync(&self, to: i64) {
        if to < 0 {
            return;
        }
        let mut current = self.clock.0.load(Ordering::SeqCst);
        while current + HOUR <= to {
            current += HOUR;
            super::seed_activity(self.s, current);
        }
        self.clock.0.store(to, Ordering::SeqCst);
    }
    fn set_short_term_expiry(&mut self, scope: &RecallScope, id: i64, now: i64, expires: i64, p: &RecallPolicy) -> Result<()> {
        self.sync(now);
        RecallExt::set_short_term_expiry(self.s, scope, id, now, expires, p)
    }
    fn maintain_recall(&mut self, scope: &RecallScope, now: i64, p: &RecallPolicy) -> Result<MaintenanceReport> {
        self.sync(now);
        RecallExt::maintain_recall(self.s, scope, now, p)
    }
    fn access_memory(&mut self, scope: &RecallScope, id: i64, now: i64, p: &RecallPolicy) -> Result<AccessOutcome> {
        self.sync(now);
        RecallExt::access_memory(self.s, scope, id, now, p)
    }
    fn compute_emotion(&self, scope: &RecallScope, source: Option<i64>, now: i64, p: &RecallPolicy) -> Result<EmotionState> {
        self.sync(now);
        RecallExt::compute_emotion(self.s, scope, source, now, p)
    }
    fn recall_extended(&self, q: &ExtendedRecallQuery, now: i64, p: &RecallPolicy) -> Result<Vec<ExtendedRecallHit>> {
        self.sync(now);
        RecallExt::recall_extended(self.s, q, now, p)
    }
}

fn scope() -> RecallScope {
    RecallScope::new("m1", Some("ws"))
}
fn p() -> RecallPolicy {
    RecallPolicy::default()
}
fn ids(hits: &[ExtendedRecallHit]) -> Vec<i64> {
    hits.iter().map(|h| h.hit.internal_id).collect()
}
fn vec(space: &str, values: &[f64]) -> CustomVector {
    CustomVector {
        space: space.into(),
        values: values.to_vec(),
    }
}
fn close(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-9, "{a} != {b}");
}

#[test]
fn offline_vectors_are_deterministic_and_match_bilingual_concepts() {
    let a = offline_text_vector("汽车");
    assert_eq!(a, offline_text_vector("汽车"));
    assert_eq!(offline_text_vector("CAR"), offline_text_vector("car"));
    close(a.iter().map(|x| x * x).sum::<f64>(), 1.0);
    assert!(cosine_similarity(&a, &offline_text_vector("轿车")).unwrap() > 0.7);
    assert!(cosine_similarity(&a, &offline_text_vector("automobile")).unwrap() > 0.7);

    let mut f = Fixture::new();
    let car = f.create(Prefix::Lt, "昨天买了一辆轿车");
    let hospital = f.create(Prefix::Lt, "医院的医生正在工作");
    let pm = f.create(Prefix::Pm, "合成常驻信息");
    f.create_in(Prefix::Lt, "汽车", "m2", "ws");
    f.create_in(Prefix::Lt, "汽车", "m1", "other");
    let hits = f.recall(Some("汽车"), T0);
    assert_eq!(ids(&hits), vec![pm, car]);
    assert!(!ids(&hits).contains(&hospital));
    assert!(hits[1].similarity >= ExtendedRecallQuery::new(scope(), None).min_similarity);
    assert!(
        hits[1].similarity
            > cosine_similarity(&a, &offline_text_vector("医院的医生正在工作")).unwrap()
    );

    let mut q = ExtendedRecallQuery::new(scope(), Some("汽车"));
    q.limit = 0;
    assert!(f.s().recall_extended(&q, T0, &p()).unwrap().is_empty());
}

#[test]
fn reads_do_not_create_schema_or_reinforce_memory() {
    let mut f = Fixture::new();
    let id = f.create(Prefix::Lt, "synthetic cat");
    let count_tables = |s: &MemoryStore| -> i64 {
        s.core()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name LIKE 'lane1_%'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    let tables_before = count_tables(&*f.s());
    let before = f.s().core().total_changes();
    assert_eq!(ids(&f.recall(Some("cat"), T0)), vec![id]);
    f.s().compute_emotion(&scope(), None, T0, &p()).unwrap();
    let tables: i64 = f
        .s()
        .core()
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name LIKE 'lane1_%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tables, tables_before);
    assert_eq!(f.s().core().total_changes(), before);
    assert_eq!(
        f.count(
            "SELECT COUNT(*) FROM read_log WHERE object_internal_id=?1",
            id
        ),
        0
    );
}

#[test]
fn custom_vectors_rank_persist_and_become_stale_after_content_change() {
    let mut f = Fixture::new();
    let a = f.create(Prefix::Lt, "alpha");
    let b = f.create(Prefix::Lt, "beta");
    let c = f.create(Prefix::Lt, "gamma");
    let version = f.s().version_count(a).unwrap();
    f.s()
        .set_recall_vector(&scope(), a, &vec("synthetic", &[1.0, 0.0]))
        .unwrap();
    f.s()
        .set_recall_vector(&scope(), b, &vec("synthetic", &[0.8, 0.6]))
        .unwrap();
    f.s()
        .set_recall_vector(&scope(), c, &vec("other-space", &[1.0, 0.0]))
        .unwrap();
    assert_eq!(f.s().version_count(a).unwrap(), version);
    assert!(f
        .s()
        .set_recall_vector(&scope(), c, &vec("synthetic", &[1.0, 0.0, 0.0]))
        .is_err());

    f.reopen();
    let mut q = ExtendedRecallQuery::new(scope(), None);
    q.vector = Some(vec("synthetic", &[2.0, 0.0]));
    let hits = f.s().recall_extended(&q, T0, &p()).unwrap();
    assert_eq!(ids(&hits), vec![a, b]);
    close(hits[0].similarity, 1.0);
    close(hits[1].similarity, 0.8);

    f.s()
        .update_body(a, "changed alpha", &WriteContext::default())
        .unwrap();
    assert_eq!(ids(&f.s().recall_extended(&q, T0, &p()).unwrap()), vec![b]);
    f.s().remove_recall_vector(&scope(), b).unwrap();
    assert!(f.s().recall_extended(&q, T0, &p()).unwrap().is_empty());
}

#[test]
fn invalid_vectors_and_policies_are_rejected() {
    assert!(normalize_vector(&[]).is_err());
    assert!(normalize_vector(&[0.0, 0.0]).is_err());
    assert!(normalize_vector(&[f64::NAN]).is_err());
    assert!(normalize_vector(&[f64::INFINITY]).is_err());
    assert!(cosine_similarity(&[1.0], &[1.0, 2.0]).is_err());
    close(cosine_similarity(&[1.0, 0.0], &[-1.0, 0.0]).unwrap(), -1.0);
    close(cosine_similarity(&[f64::MAX], &[f64::MAX]).unwrap(), 1.0);

    let mut f = Fixture::new();
    let id = f.create(Prefix::Lt, "cat");
    assert!(f
        .s()
        .set_recall_vector(&scope(), id, &vec(OFFLINE_VECTOR_SPACE, &[1.0]))
        .is_err());
    let mut bad = p();
    bad.heat_half_life_ms = 0;
    assert!(f.s().maintain_recall(&scope(), T0, &bad).is_err());
    bad = p();
    bad.access_heat_boost = f64::NAN;
    assert!(bad.validate().is_err());
    assert!(f.s().maintain_recall(&scope(), -1, &p()).is_err());
}

#[test]
fn short_term_expiry_is_lazy_persistent_and_does_not_delete_content() {
    let mut f = Fixture::new();
    let st = f.create(Prefix::St, "synthetic expiry");
    let custom = f.create(Prefix::St, "synthetic custom");
    let pm = f.create(Prefix::Pm, "synthetic permanent");
    let versions = f.s().version_count(st).unwrap();
    f.s()
        .set_short_term_expiry(&scope(), st, T0, T0 + 2 * HOUR, &p())
        .unwrap();

    let before = f.recall(None, T0 + 2 * HOUR - 1);
    assert!(ids(&before).contains(&st));
    let at = T0 + 2 * HOUR;
    assert!(!ids(&f.recall(None, at)).contains(&st));
    assert!(f.s().access_memory(&scope(), st, at, &p()).is_err());
    assert!(f
        .s()
        .set_short_term_expiry(&scope(), st, at, at + HOUR, &p())
        .is_err());

    let report = f.s().maintain_recall(&scope(), at, &p()).unwrap();
    assert_eq!(report.expired, vec![st]);
    assert!(f
        .s()
        .maintain_recall(&scope(), at, &p())
        .unwrap()
        .expired
        .is_empty());
    f.reopen();
    assert!(!ids(&f.recall(None, at)).contains(&st));
    let obj = f.s().get_object(st).unwrap().unwrap();
    assert_eq!(obj.body.as_deref(), Some("synthetic expiry"));
    assert!(!obj.deleted && !obj.forgotten);
    assert_eq!(f.s().version_count(st).unwrap(), versions);

    // #160：没有显式期限的短期记忆不会默认过期。
    let day = f.s().maintain_recall(&scope(), T0 + DAY_MS, &p()).unwrap();
    assert!(day.expired.is_empty());
    let remaining = ids(&f.recall(None, T0 + DAY_MS));
    assert!(remaining.contains(&pm));
    assert!(remaining.contains(&custom));
    assert!(!remaining.contains(&st));

    // 显式配置全局期限后，未单独设置期限的短期记忆才会按该期限过期。
    let mut configured = p();
    configured.short_term_ttl_ms = Some(DAY_MS);
    let explicit = f
        .s()
        .maintain_recall(&scope(), T0 + DAY_MS, &configured)
        .unwrap();
    assert_eq!(explicit.expired, vec![custom]);
    assert_eq!(
        ids(&f
            .s()
            .recall_extended(&ExtendedRecallQuery::new(scope(), None), T0 + DAY_MS, &configured)
            .unwrap()),
        vec![pm]
    );
}

#[test]
fn short_term_renewal_and_promotion_prevent_expiry() {
    let mut f = Fixture::new();
    let st = f.create(Prefix::St, "synthetic renew");
    let promoted = f.create(Prefix::St, "synthetic promote");

    // 访问不会凭空产生有效期限。
    let out = f.s().access_memory(&scope(), st, T0 + 12 * HOUR, &p()).unwrap();
    assert_eq!(out.expires_at_ms, None);

    for id in [st, promoted] {
        f.s()
            .set_short_term_expiry(&scope(), id, T0 + 12 * HOUR, T0 + 36 * HOUR, &p())
            .unwrap();
    }
    f.s().promote(promoted, Prefix::Lt).unwrap();
    f.s().set_heat(promoted, 1.0).unwrap();
    let hits = f.recall(None, T0 + DAY_MS);
    assert!(ids(&hits).contains(&st));
    let promoted_hit = hits.iter().find(|h| h.hit.internal_id == promoted).unwrap();
    assert_eq!(promoted_hit.expires_at_ms, None);

    // 显式期限以写入者设定为准，访问不擅自延长。
    let out = f
        .s()
        .access_memory(&scope(), st, T0 + 30 * HOUR, &p())
        .unwrap();
    assert_eq!(out.expires_at_ms, Some(T0 + 36 * HOUR));
    f.s()
        .set_short_term_expiry(&scope(), st, T0 + 30 * HOUR, T0 + 40 * HOUR, &p())
        .unwrap();
    assert!(ids(&f.recall(None, T0 + 36 * HOUR)).contains(&st));
    let after = ids(&f.recall(None, T0 + 40 * HOUR));
    assert!(!after.contains(&st));
    assert!(after.contains(&promoted));
}

#[test]
fn long_term_heat_decays_to_cold_and_access_warms_without_versions() {
    let mut f = Fixture::new();
    let id = f.create(Prefix::Lt, "synthetic cat");
    f.s().set_heat(id, 1.0).unwrap();
    let versions = f.s().version_count(id).unwrap();
    let modified = f.s().get_object(id).unwrap().unwrap().modified_at_ms;
    let half = p().heat_half_life_ms;
    assert_eq!(half, 90 * HOUR);

    let h = f.recall(Some("cat"), T0 + half);
    close(h[0].hit.heat, 0.5);
    assert_eq!(h[0].hit.temperature, Some(Temperature::Hot));
    close(f.s().get_object(id).unwrap().unwrap().heat, 1.0);

    let later = T0 + 5 * half;
    assert!(f.recall(Some("cat"), later).is_empty());
    let mut q = ExtendedRecallQuery::new(scope(), Some("cat"));
    q.include_cold = true;
    let cold = f.s().recall_extended(&q, later, &p()).unwrap();
    close(cold[0].hit.heat, 0.03125);
    assert_eq!(cold[0].hit.temperature, Some(Temperature::Cold));

    let report = f.s().maintain_recall(&scope(), later, &p()).unwrap();
    assert_eq!(report.heat_changes.len(), 1);
    assert_eq!(report.heat_changes[0].previous, Temperature::Hot);
    assert_eq!(report.heat_changes[0].current, Temperature::Cold);
    assert!(f
        .s()
        .maintain_recall(&scope(), later, &p())
        .unwrap()
        .heat_changes
        .is_empty());

    let warm = f.s().access_memory(&scope(), id, later, &p()).unwrap();
    close(warm.heat, 0.28125);
    assert_eq!(warm.temperature, Some(Temperature::Hot));
    assert_eq!(ids(&f.recall(Some("cat"), later)), vec![id]);
    for _ in 0..20 {
        f.s().access_memory(&scope(), id, later, &p()).unwrap();
    }
    close(f.s().get_object(id).unwrap().unwrap().heat, p().max_heat);
    assert_eq!(f.s().version_count(id).unwrap(), versions);
    assert_eq!(
        f.s().get_object(id).unwrap().unwrap().modified_at_ms,
        modified
    );
}

#[test]
fn repeated_decay_is_equivalent_and_manual_heat_is_respected() {
    let mut f = Fixture::new();
    let a = f.create(Prefix::Lt, "cat a");
    let b = f.create(Prefix::Lt, "cat b");
    f.s().set_heat(a, 1.0).unwrap();
    f.s().set_heat(b, 1.0).unwrap();
    f.s().maintain_recall(&scope(), T0, &p()).unwrap();
    f.s()
        .maintain_recall(&scope(), T0 + 30 * HOUR, &p())
        .unwrap();
    f.s()
        .maintain_recall(&scope(), T0 + 90 * HOUR, &p())
        .unwrap();
    close(f.s().get_object(a).unwrap().unwrap().heat, 0.5);
    close(f.s().get_object(b).unwrap().unwrap().heat, 0.5);

    f.s().set_heat(a, 0.8).unwrap();
    f.s()
        .maintain_recall(&scope(), T0 + 180 * HOUR, &p())
        .unwrap();
    close(f.s().get_object(a).unwrap().unwrap().heat, 0.4);
    close(f.s().get_object(b).unwrap().unwrap().heat, 0.25);
}

#[test]
fn emotion_model_aggregates_decays_and_separates_members() {
    let mut f = Fixture::new();
    let id = f.create(Prefix::Lt, "synthetic memory");
    f.s().record_emotion("m1", "joy", 0.8, Some(id)).unwrap();
    f.s().record_emotion("m1", "Joy", 0.5, Some(id)).unwrap();
    f.s()
        .record_emotion("m1", "unknown-synthetic", 0.3, None)
        .unwrap();
    f.s().record_emotion("m2", "anger", 1.0, None).unwrap();

    let at = f.at(0);
    f.at(3 * DAY_MS);
    f.s().record_emotion("m1", "fear", 0.9, None).unwrap();

    let e = f.s().compute_emotion(&scope(), Some(id), at, &p()).unwrap();
    close(e.labels["joy"], 0.8 + 0.5);
    close(e.valence, 0.8);
    close(e.arousal, 0.7);
    assert_eq!(e.dominant.as_ref().unwrap().0, "joy");

    let all = f.s().compute_emotion(&scope(), None, T0, &p()).unwrap();
    assert_eq!(all.considered_records, 3);
    assert!(!all.labels.contains_key("anger"));
    assert!(!all.labels.contains_key("fear"));
    close(all.unmapped_weight, 0.3);

    let later = f
        .s()
        .compute_emotion(&scope(), Some(id), T0 + 2 * DAY_MS, &p())
        .unwrap();
    let decayed = 0.5f64.powf((2 * DAY_MS) as f64 / p().emotion_half_life_ms as f64);
    close(later.labels["joy"], (0.8 + 0.5) * decayed);
    assert!(later.labels["joy"] < e.labels["joy"]);
    let empty = f
        .s()
        .compute_emotion(&RecallScope::new("nobody", None), None, T0, &p())
        .unwrap();
    assert_eq!(empty, EmotionState::default());
}

#[test]
fn emotions_boost_matching_recall_without_changing_heat_decay() {
    let mut f = Fixture::new();
    let plain = f.create(Prefix::Lt, "synthetic cat");
    let emotional = f.create(Prefix::Lt, "synthetic cat");
    f.s()
        .record_emotion("m1", "joy", 1.0, Some(emotional))
        .unwrap();

    let mut q = ExtendedRecallQuery::new(scope(), Some("cat"));
    q.emotion = Some("joy".into());
    q.include_cold = true;
    let now = T0 + 2 * DAY_MS;
    let hits = f.s().recall_extended(&q, now, &p()).unwrap();
    assert_eq!(ids(&hits), vec![emotional, plain]);
    // #160：情绪只辅助排序，不改变热度衰减。
    close(hits[0].hit.heat, hits[1].hit.heat);
    assert!(hits[0].score > hits[1].score);

    let warm = f.s().access_memory(&scope(), emotional, now, &p()).unwrap();
    let plain_warm = f.s().access_memory(&scope(), plain, now, &p()).unwrap();
    close(warm.heat, plain_warm.heat);

    let unrelated = f.recall(Some("hospital"), now);
    assert!(
        unrelated.is_empty(),
        "emotion must not make unrelated memory relevant"
    );
}

#[test]
fn deleted_and_forgotten_memories_remove_derived_recall_data() {
    let mut f = Fixture::new();
    let a = f.create(Prefix::Lt, "synthetic cat");
    let b = f.create(Prefix::Lt, "synthetic cat");
    let st = f.create(Prefix::St, "synthetic cat");
    for id in [a, b, st] {
        let result = f
            .s()
            .set_recall_vector(&scope(), id, &vec("synthetic", &[1.0, 0.0]));
        if id == st {
            // #160：短期记忆不参与统一向量存储。
            assert!(matches!(result, Err(MemoryError::InvalidArgument(_))));
        } else {
            result.unwrap();
        }
        if id == st {
            f.s()
                .set_short_term_expiry(&scope(), st, T0, T0 + DAY_MS, &p())
                .unwrap();
        }
        f.s().record_emotion("m1", "joy", 0.8, Some(id)).unwrap();
    }
    f.s().access_memory(&scope(), a, T0, &p()).unwrap();
    f.s().access_memory(&scope(), st, T0, &p()).unwrap();
    f.s().delete_object(b).unwrap();
    f.forget(a);
    f.forget(st);

    assert!(f.recall(Some("cat"), T0).is_empty());
    let mut q = ExtendedRecallQuery::new(scope(), None);
    q.vector = Some(vec("synthetic", &[1.0, 0.0]));
    q.include_cold = true;
    assert!(f.s().recall_extended(&q, T0, &p()).unwrap().is_empty());

    for id in [a, st] {
        for table in ["lane1_vectors", "lane1_expiry", "lane1_heat"] {
            assert_eq!(
                f.count(
                    &format!("SELECT COUNT(*) FROM {table} WHERE object_internal_id=?1"),
                    id
                ),
                0
            );
        }
        assert!(matches!(
            f.s()
                .set_recall_vector(&scope(), id, &vec("synthetic", &[1.0, 0.0])),
            Err(MemoryError::Forbidden(_))
        ));
        assert!(f.s().access_memory(&scope(), id, T0, &p()).is_err());
    }
    assert_eq!(
        f.s().compute_emotion(&scope(), None, T0, &p()).unwrap(),
        EmotionState::default()
    );
}

#[test]
fn external_tombstones_override_recall_and_are_purged_by_maintenance() {
    let mut f = Fixture::new();
    let id = f.create(Prefix::Lt, "synthetic cat");
    f.s()
        .set_recall_vector(&scope(), id, &vec("synthetic", &[1.0, 0.0]))
        .unwrap();
    let anchor = f.s().anchor_path().unwrap().to_path_buf();
    let conn = rusqlite::Connection::open(anchor).unwrap();
    conn.execute(
        "INSERT INTO anchor_forget_tombstones(object_internal_id, display_id_at_forget, authorized_by, forgotten_at_ms)
         VALUES (?1, 'synthetic', 'synthetic-owner', ?2)",
        rusqlite::params![id, T0],
    )
    .unwrap();
    drop(conn);
    assert!(f.recall(Some("cat"), T0).is_empty());
    assert!(f.s().access_memory(&scope(), id, T0, &p()).is_err());
    let report = f.s().maintain_recall(&scope(), T0, &p()).unwrap();
    // Fresh scoped LT now records heat, importance and hysteresis evidence.
    // Purge all four rows (including old synthetic vector); none may survive.
    assert_eq!(report.purged_forgotten, 4);
    for table in ["lane1_vectors","lane1_heat","lane1_importance","lane1_cold_state"] {
        let count:i64=f.s().core().query_row(
            &format!("SELECT count(*) FROM {table} WHERE object_internal_id=?1"),[id],|r|r.get(0)
        ).unwrap();
        assert_eq!(count,0,"{table}");
    }
}

#[test]
fn scope_isolation_blocks_cross_member_and_cross_workspace_changes() {
    let mut f = Fixture::new();
    let other = f.create_in(Prefix::St, "synthetic cat", "m2", "ws");
    let other_ws = f.create_in(Prefix::Lt, "synthetic cat", "m1", "other");
    for id in [other, other_ws] {
        assert!(f.s().access_memory(&scope(), id, T0, &p()).is_err());
        assert!(f
            .s()
            .set_recall_vector(&scope(), id, &vec("synthetic", &[1.0]))
            .is_err());
    }
    assert!(f
        .s()
        .set_short_term_expiry(&scope(), other, T0, T0 + HOUR, &p())
        .is_err());
    let report = f
        .s()
        .maintain_recall(&scope(), T0 + 7 * DAY_MS, &p())
        .unwrap();
    assert!(report.expired.is_empty());
    assert!(report.heat_changes.is_empty());
    close(f.s().get_object(other_ws).unwrap().unwrap().heat, 2.0);

    f.s()
        .record_emotion("m1", "joy", 1.0, Some(other_ws))
        .unwrap();
    f.s().record_emotion("m1", "sad", 1.0, Some(other)).unwrap();
    assert_eq!(
        f.s().compute_emotion(&scope(), None, T0, &p()).unwrap(),
        EmotionState::default()
    );
}

#[test]
fn failed_maintenance_rolls_back_expiry_and_heat() {
    let mut f = Fixture::new();
    f.s().maintain_recall(&scope(), T0, &p()).unwrap();
    let st = f.create(Prefix::St, "short");
    let a = f.create(Prefix::Lt, "cat a");
    let b = f.create(Prefix::Lt, "cat b");
    f.s()
        .core()
        .execute_batch(&format!(
            "CREATE TRIGGER synthetic_fail BEFORE INSERT ON lane1_heat
             WHEN NEW.object_internal_id = {b}
             BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END;"
        ))
        .unwrap();
    let now = T0 + 5 * 90 * HOUR;
    let mut policy = p();
    policy.short_term_ttl_ms = Some(DAY_MS);
    assert!(f.s().maintain_recall(&scope(), now, &policy).is_err());
    close(f.s().get_object(a).unwrap().unwrap().heat, 2.0);
    close(f.s().get_object(b).unwrap().unwrap().heat, 2.0);
    assert_eq!(
        f.count(
            "SELECT COUNT(*) FROM lane1_expiry WHERE object_internal_id=?1",
            st
        ),
        0
    );
    f.s()
        .core()
        .execute_batch("DROP TRIGGER synthetic_fail")
        .unwrap();
    let r = f.s().maintain_recall(&scope(), now, &policy).unwrap();
    assert_eq!(r.expired, vec![st]);
    assert_eq!(r.heat_changes.len(), 2);

    assert!(matches!(
        f.s().maintain_recall(&scope(), T0, &p()),
        Err(MemoryError::Conflict(_))
    ));
    close(f.s().get_object(a).unwrap().unwrap().heat, 2.0 / 32.0);

    f.s().begin_business().unwrap();
    assert!(f.s().access_memory(&scope(), a, now, &p()).is_err());
    f.s().rollback_business().unwrap();
}

#[test]
fn missing_anchor_fails_closed() {
    let mut f = Fixture::new();
    let id = f.create(Prefix::Lt, "synthetic cat");
    let anchor = f.s().anchor_path().unwrap().to_path_buf();
    let moved = anchor.with_extension("synthetic-moved");
    let renamed = std::fs::rename(&anchor, &moved);
    if renamed.is_err() {
        // Windows 可能阻止移动已打开的 SQLite 文件；改为关闭后移动，再验证重开封锁。
        drop(f.s.take());
        std::fs::rename(&anchor, &moved).unwrap();
        let reopened = MemoryStore::open_with_anchor(f.d.path(), f.a.path(), f.clock.clone());
        match reopened {
            Ok(mut s) => {
                assert!(s
                    .recall_extended(&ExtendedRecallQuery::new(scope(), Some("cat")), T0, &p())
                    .is_err());
                assert!(s.compute_emotion(&scope(), None, T0, &p()).is_err());
                assert!(s.access_memory(&scope(), id, T0, &p()).is_err());
            }
            Err(_) => {}
        }
        std::fs::rename(&moved, &anchor).unwrap();
        return;
    }
    let recall = f
        .s()
        .recall_extended(&ExtendedRecallQuery::new(scope(), Some("cat")), T0, &p());
    let emotion = f.s().compute_emotion(&scope(), None, T0, &p());
    let access = f.s().access_memory(&scope(), id, T0, &p());
    std::fs::rename(&moved, &anchor).unwrap();
    assert!(matches!(recall, Err(MemoryError::ContentReadBlocked(_))));
    assert!(matches!(emotion, Err(MemoryError::ContentReadBlocked(_))));
    assert!(matches!(access, Err(MemoryError::ContentReadBlocked(_))));
}

}
