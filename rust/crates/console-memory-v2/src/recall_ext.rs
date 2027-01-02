// SPDX-License-Identifier: GPL-3.0-only
//! Lane 1：召回扩展、有效小时衰减、重要度分级、冷热切换、情绪辅助排序与预算/冷却控制（R2 #160 契约对齐）。
//!
//! 声明：本模块内置的 `offline_text_vector` 仅为确定性词/字符哈希合成与关键词降级实现，
//! **不是**本地统一向量模型。根据 #160 契约，只有长期热记忆（LT Hot）和正式情景（EP）参与统一向量模型；
//! 缺模型时降级为关键词/词法检索。所有时间均为调用方传入的 Unix 毫秒。

use std::collections::{BTreeMap, HashMap};

use rusqlite::{params, Connection, OptionalExtension};

use super::{
    ContentObject, MemoryError, MemoryLayer, MemoryStore, Prefix, RecallHit, Result, Temperature,
};

pub const MINUTE_MS: i64 = 60_000;
pub const HOUR_MS: i64 = 3_600_000;
pub const DAY_MS: i64 = 86_400_000;

/// #160 契约：默认半衰期 90 有效小时。
pub const DEFAULT_EFFECTIVE_HALF_LIFE_MS: i64 = 90 * HOUR_MS;
/// #160 契约：同会话 30 分钟重复保护。
pub const DEFAULT_SAME_SESSION_DEDUP_MS: i64 = 30 * MINUTE_MS;
/// #160 契约：短期记忆低于 30% 进入待整理。
pub const SHORT_TERM_CONSOLIDATION_THRESHOLD: f64 = 0.30;
/// #160 契约：长期重要度 1–3 低于 5% 转冷并释放向量。
pub const LONG_TERM_COLD_THRESHOLD: f64 = 0.05;
/// #160 契约：冷记忆回到 20% 及以上转热。
pub const LONG_TERM_REHEAT_THRESHOLD: f64 = 0.20;
/// #160 契约：每轮默认最多 8 条。
pub const DEFAULT_RECALL_LIMIT: usize = 8;
/// #160 契约：每轮最终含外框默认 1000 字符。
pub const DEFAULT_RECALL_CHAR_BUDGET: usize = 1000;
/// #160 契约：6 轮冷却。
pub const DEFAULT_COOLDOWN_TURNS: usize = 6;
/// #160 契约：普通重要度 1–5，默认 3。
pub const DEFAULT_IMPORTANCE: u8 = 3;

pub const OFFLINE_VECTOR_DIM: usize = 512;
/// 明确标注为合成/关键词降级空间，不冒充本地统一向量模型。
pub const OFFLINE_VECTOR_SPACE: &str = "synthetic-lexical-fallback-v1";
const MAX_DIM: usize = 4096;

/// 扩展表只保存在 core.db；首次写入时幂等创建。
pub const RECALL_EXT_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS lane1_vectors (
    object_internal_id INTEGER PRIMARY KEY,
    space TEXT NOT NULL,
    content_revision INTEGER NOT NULL,
    dimensions INTEGER NOT NULL,
    vector BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS lane1_expiry (
    object_internal_id INTEGER PRIMARY KEY,
    expires_at_ms INTEGER NOT NULL,
    expired_at_ms INTEGER
);
CREATE TABLE IF NOT EXISTS lane1_heat (
    object_internal_id INTEGER PRIMARY KEY,
    updated_at_ms INTEGER NOT NULL,
    last_heat REAL NOT NULL,
    access_count INTEGER NOT NULL DEFAULT 0,
    last_access_ms INTEGER
);
CREATE TABLE IF NOT EXISTS lane1_importance (
    object_internal_id INTEGER PRIMARY KEY,
    importance INTEGER NOT NULL CHECK(importance BETWEEN 1 AND 5) DEFAULT 3
);
CREATE TABLE IF NOT EXISTS lane1_cold_state (
    object_internal_id INTEGER PRIMARY KEY,
    is_cold INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS lane1_session_access (
    object_internal_id INTEGER NOT NULL,
    session_id TEXT NOT NULL,
    last_access_ms INTEGER NOT NULL,
    PRIMARY KEY(object_internal_id, session_id)
);
CREATE TRIGGER IF NOT EXISTS lane1_forget_vectors
AFTER UPDATE OF forgotten ON content_objects
WHEN NEW.forgotten = 1
BEGIN
    DELETE FROM lane1_vectors WHERE object_internal_id = NEW.internal_id;
    DELETE FROM lane1_expiry WHERE object_internal_id = NEW.internal_id;
    DELETE FROM lane1_heat WHERE object_internal_id = NEW.internal_id;
    DELETE FROM lane1_importance WHERE object_internal_id = NEW.internal_id;
    DELETE FROM lane1_cold_state WHERE object_internal_id = NEW.internal_id;
    DELETE FROM lane1_session_access WHERE object_internal_id = NEW.internal_id;
END;
CREATE TRIGGER IF NOT EXISTS lane1_delete_vectors
AFTER DELETE ON content_objects
BEGIN
    DELETE FROM lane1_vectors WHERE object_internal_id = OLD.internal_id;
    DELETE FROM lane1_expiry WHERE object_internal_id = OLD.internal_id;
    DELETE FROM lane1_heat WHERE object_internal_id = OLD.internal_id;
    DELETE FROM lane1_importance WHERE object_internal_id = OLD.internal_id;
    DELETE FROM lane1_cold_state WHERE object_internal_id = OLD.internal_id;
    DELETE FROM lane1_session_access WHERE object_internal_id = OLD.internal_id;
END;
"#;

fn invalid(msg: impl Into<String>) -> MemoryError {
    MemoryError::InvalidArgument(msg.into())
}

fn fnv1a(s: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30ff | 0x3400..=0x4dbf | 0x4e00..=0x9fff |
        0xac00..=0xd7af | 0xf900..=0xfaff | 0x20000..=0x2fa1f)
}

const CONCEPTS: &[&[&str]] = &[
    &["汽车", "轿车", "car", "cars", "automobile", "vehicle"],
    &["医生", "医师", "doctor", "physician"],
    &["医院", "hospital", "clinic"],
    &["猫", "猫咪", "小猫", "cat", "cats", "kitten"],
    &["狗", "狗狗", "小狗", "dog", "dogs", "puppy"],
    &["食物", "食品", "饭菜", "food", "meal"],
    &["电脑", "计算机", "computer", "laptop"],
    &["手机", "移动电话", "phone", "smartphone"],
    &["电影", "影片", "movie", "film", "cinema"],
    &["音乐", "music", "song", "歌曲"],
    &["旅行", "旅游", "travel", "trip", "journey"],
    &["学习", "读书", "study", "learn", "learning"],
    &["工作", "职业", "work", "job", "career"],
    &["朋友", "好友", "friend", "friends"],
    &["家庭", "家人", "family"],
    &["花园", "garden", "flowers", "花朵"],
    &["天气", "weather"],
    &["下雨", "降雨", "rain", "rainy", "rainfall"],
    &["高兴", "开心", "快乐", "happy", "joy", "joyful"],
    &["悲伤", "难过", "伤心", "sad", "sadness", "sorrow"],
];

/// 校验并返回 L2 归一化向量。拒绝空向量、零向量、NaN 和无穷值。
pub fn normalize_vector(v: &[f64]) -> Result<Vec<f64>> {
    if v.is_empty() || v.len() > MAX_DIM {
        return Err(invalid("vector dimension must be within 1..=4096"));
    }
    if v.iter().any(|x| !x.is_finite()) {
        return Err(invalid("vector contains a non-finite value"));
    }
    let scale = v.iter().fold(0.0f64, |a, x| a.max(x.abs()));
    if scale == 0.0 {
        return Err(invalid("zero vector has no direction"));
    }
    let norm = v.iter().map(|x| (x / scale).powi(2)).sum::<f64>().sqrt();
    Ok(v.iter().map(|x| (x / scale) / norm).collect())
}

pub fn cosine_similarity(a: &[f64], b: &[f64]) -> Result<f64> {
    if a.len() != b.len() {
        return Err(invalid("vector dimensions do not match"));
    }
    let a = normalize_vector(a)?;
    let b = normalize_vector(b)?;
    Ok(dot(&a, &b))
}

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter()
        .zip(b.iter())
        .map(|(x, y)| x * y)
        .sum::<f64>()
        .clamp(-1.0, 1.0)
}

/// 合成/关键词降级特征向量（非本地统一向量模型，仅在缺模型或合成单测时使用）。
pub fn offline_text_vector(text: &str) -> Vec<f64> {
    let mut vec = vec![0.0; OFFLINE_VECTOR_DIM];
    let lower = text.to_lowercase();
    fn add_feat(vec: &mut [f64], feature: &str, weight: f64) {
        let h = fnv1a(feature);
        let idx = (h as usize) % OFFLINE_VECTOR_DIM;
        let sign = if (h >> 63) == 0 { 1.0 } else { -1.0 };
        vec[idx] += sign * weight;
    }
    fn flush_ascii(vec: &mut [f64], buf: &mut String) {
        if buf.is_empty() {
            return;
        }
        add_feat(vec, &format!("w:{buf}"), 2.0);
        let chars: Vec<char> = buf.chars().collect();
        if chars.len() >= 3 {
            for win in chars.windows(3) {
                let g: String = win.iter().collect();
                add_feat(vec, &format!("g3:{g}"), 0.7);
            }
        }
        buf.clear();
    }
    fn flush_cjk(vec: &mut [f64], buf: &mut Vec<char>) {
        if buf.is_empty() {
            return;
        }
        for &ch in buf.iter() {
            add_feat(vec, &format!("c1:{ch}"), 1.0);
        }
        for win in buf.windows(2) {
            add_feat(vec, &format!("c2:{}{}", win[0], win[1]), 2.0);
        }
        buf.clear();
    }

    let mut ascii = String::new();
    let mut cjk = Vec::new();
    for ch in lower.chars() {
        if ch.is_ascii_alphanumeric() {
            flush_cjk(&mut vec, &mut cjk);
            ascii.push(ch);
        } else if is_cjk(ch) {
            flush_ascii(&mut vec, &mut ascii);
            cjk.push(ch);
        } else {
            flush_ascii(&mut vec, &mut ascii);
            flush_cjk(&mut vec, &mut cjk);
        }
    }
    flush_ascii(&mut vec, &mut ascii);
    flush_cjk(&mut vec, &mut cjk);

    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    for (id, group) in CONCEPTS.iter().enumerate() {
        let matched = group.iter().any(|term| {
            if term.is_ascii() {
                tokens.contains(term)
            } else {
                lower.contains(term)
            }
        });
        if matched {
            add_feat(&mut vec, &format!("concept:{id}"), 3.5);
        }
    }

    let norm = vec.iter().map(|x| x * x).sum::<f64>().sqrt();
    if norm > 0.0 && norm.is_finite() {
        for x in &mut vec {
            *x /= norm;
        }
    }
    vec
}

#[derive(Debug, Clone)]
pub struct CustomVector {
    pub space: String,
    pub values: Vec<f64>,
}

/// R2 #160 契约召回与冷热策略。
#[derive(Debug, Clone, PartialEq)]
pub struct RecallPolicy {
    /// 可选短期有效期限（默认 None，仅在写入者/提取者显式指定时生效）。
    pub short_term_ttl_ms: Option<i64>,
    /// 有效小时衰减半衰期（默认 90 有效小时）。
    pub heat_half_life_ms: i64,
    /// 同会话重复访问保护窗口（默认 30 分钟）。
    pub same_session_dedup_ms: i64,
    /// 短期记忆进入待整理的热度比例阈值（默认 30%）。
    pub short_term_consolidation_threshold: f64,
    /// 长期重要度 1–3 转冷比例阈值（默认 5%）。
    pub long_term_cold_threshold: f64,
    /// 冷记忆回热比例阈值（默认 20%）。
    pub long_term_reheat_threshold: f64,
    /// 主动展开/访问单次升温量（不受情绪放大）。
    pub access_heat_boost: f64,
    /// 热度上限（默认 1.0，使 30%/5%/20% 比例直观对应 0.30/0.05/0.20）。
    pub max_heat: f64,
    /// 情绪衰减半衰期（仅用于排序辅助分计算，不主导保留/删除/冷热）。
    pub emotion_half_life_ms: i64,
    pub heat_ranking_weight: f64,
    /// 情绪仅作排序辅助权重，不得突破相关性门槛，不得延缓冷热衰减。
    pub emotion_ranking_weight: f64,
    /// 每轮自召回默认最大条数（默认 8）。
    pub max_recall_items: usize,
    /// 每轮自召回最终含外框最大字符数（默认 1000）。
    pub max_recall_chars: usize,
    /// 自召回冷却轮数（默认 6 轮）。
    pub cooldown_turns: usize,
}

impl Default for RecallPolicy {
    fn default() -> Self {
        Self {
            short_term_ttl_ms: None,
            heat_half_life_ms: DEFAULT_EFFECTIVE_HALF_LIFE_MS,
            same_session_dedup_ms: DEFAULT_SAME_SESSION_DEDUP_MS,
            short_term_consolidation_threshold: SHORT_TERM_CONSOLIDATION_THRESHOLD,
            long_term_cold_threshold: LONG_TERM_COLD_THRESHOLD,
            long_term_reheat_threshold: LONG_TERM_REHEAT_THRESHOLD,
            access_heat_boost: 0.25,
            max_heat: 1.0,
            emotion_half_life_ms: 2 * DAY_MS,
            heat_ranking_weight: 0.10,
            emotion_ranking_weight: 0.05,
            max_recall_items: DEFAULT_RECALL_LIMIT,
            max_recall_chars: DEFAULT_RECALL_CHAR_BUDGET,
            cooldown_turns: DEFAULT_COOLDOWN_TURNS,
        }
    }
}

impl RecallPolicy {
    pub fn validate(&self) -> Result<()> {
        if let Some(ttl) = self.short_term_ttl_ms {
            if ttl <= 0 {
                return Err(invalid("optional short_term_ttl_ms must be positive"));
            }
        }
        if self.heat_half_life_ms <= 0 || self.emotion_half_life_ms <= 0 {
            return Err(invalid("half-lives must be positive"));
        }
        if self.same_session_dedup_ms < 0 {
            return Err(invalid("same_session_dedup_ms must be non-negative"));
        }
        for (name, value) in [
            ("short_term_consolidation_threshold", self.short_term_consolidation_threshold),
            ("long_term_cold_threshold", self.long_term_cold_threshold),
            ("long_term_reheat_threshold", self.long_term_reheat_threshold),
        ] {
            if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                return Err(invalid(format!("{name} must be within [0, 1]")));
            }
        }
        if self.long_term_reheat_threshold < self.long_term_cold_threshold {
            return Err(invalid("long_term_reheat_threshold must be >= long_term_cold_threshold"));
        }
        for (name, value) in [
            ("access_heat_boost", self.access_heat_boost),
            ("heat_ranking_weight", self.heat_ranking_weight),
            ("emotion_ranking_weight", self.emotion_ranking_weight),
        ] {
            if !value.is_finite() || !(0.0..=100.0).contains(&value) {
                return Err(invalid(format!("{name} must be within [0, 100]")));
            }
        }
        if !self.max_heat.is_finite() || self.max_heat <= 0.0 || self.max_heat > 1_000_000.0 {
            return Err(invalid("max_heat must be within (0, 1000000]"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecallScope {
    pub member: String,
    pub workspace: Option<String>,
}

impl RecallScope {
    pub fn new(member: impl Into<String>, workspace: Option<&str>) -> Self {
        Self {
            member: member.into(),
            workspace: workspace.map(str::to_string),
        }
    }
    fn validate(&self) -> Result<()> {
        if self.member.trim().is_empty() {
            return Err(invalid("member must not be empty"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct EmotionState {
    pub labels: BTreeMap<String, f64>,
    pub dominant: Option<(String, f64)>,
    pub valence: f64,
    pub arousal: f64,
    pub intensity: f64,
    pub unmapped_weight: f64,
    pub considered_records: usize,
}

fn emotion_coordinates(label: &str) -> Option<(f64, f64)> {
    Some(match label {
        "joy" | "happy" | "happiness" | "joyful" | "高兴" | "快乐" | "喜悦" | "开心" => {
            (0.8, 0.7)
        }
        "love" | "like" | "喜欢" | "爱" => (0.8, 0.5),
        "gratitude" | "感激" => (0.7, 0.3),
        "calm" | "平静" | "安心" => (0.3, 0.1),
        "neutral" | "中性" => (0.0, 0.0),
        "sad" | "sadness" | "悲伤" | "难过" | "伤心" => (-0.7, 0.3),
        "anger" | "angry" | "愤怒" | "生气" => (-0.8, 0.9),
        "fear" | "anxiety" | "anxious" | "恐惧" | "焦虑" | "害怕" => (-0.7, 0.9),
        "surprise" | "惊讶" => (0.0, 0.8),
        "disgust" | "厌恶" => (-0.7, 0.6),
        _ => return None,
    })
}

fn decay(age_ms: i64, half_life_ms: f64) -> f64 {
    if age_ms <= 0 {
        1.0
    } else {
        (-(age_ms as f64) / half_life_ms).exp2()
    }
}

#[derive(Debug, Clone)]
pub struct ExtendedRecallQuery {
    pub scope: RecallScope,
    pub text: Option<String>,
    /// 指定时仅检索同一自定义向量空间；否则使用统一 ONNX 向量（如传入）或合成/关键词降级路径。
    pub vector: Option<CustomVector>,
    /// 服务端已就绪的统一 ONNX 查询向量（用于 LT Hot / 正式 EP 语义检索，与词面召回互补）。
    pub unified_query_vector: Option<Vec<f32>>,
    /// 与该情绪标签一致的记忆获得排序辅助分（不突破相关性门槛）。
    pub emotion: Option<String>,
    pub include_cold: bool,
    pub min_similarity: f64,
    /// 默认 8 条（#160 契约）。
    pub limit: usize,
    /// 最终输出含外框字符预算（默认 1000，None 表示使用 policy.max_recall_chars）。
    pub max_chars: Option<usize>,
    /// 外框字符开销（计入总字符预算）。
    pub frame_overhead_chars: usize,
    /// 最近轮次已注入过的记忆 (object_internal_id -> 距今轮数)；小于 policy.cooldown_turns（默认 6）将被冷却跳过。
    pub recent_turn_hits: BTreeMap<i64, usize>,
}

impl ExtendedRecallQuery {
    pub fn new(scope: RecallScope, text: Option<&str>) -> Self {
        Self {
            scope,
            text: text.map(str::to_string),
            vector: None,
            unified_query_vector: None,
            emotion: None,
            include_cold: false,
            min_similarity: 0.20,
            limit: DEFAULT_RECALL_LIMIT,
            max_chars: Some(DEFAULT_RECALL_CHAR_BUDGET),
            frame_overhead_chars: 64,
            recent_turn_hits: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExtendedRecallHit {
    pub hit: RecallHit,
    pub similarity: f64,
    pub score: f64,
    pub importance: u8,
    pub expires_at_ms: Option<i64>,
    pub emotion: EmotionState,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HeatChange {
    pub internal_id: i64,
    pub previous_heat: f64,
    pub heat: f64,
    pub previous: Temperature,
    pub current: Temperature,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct MaintenanceReport {
    /// 仅包含显式设置了可选有效期限且已到期的短期记忆。
    pub expired: Vec<i64>,
    /// #160：短期记忆热度低于 30% 进入待整理队列。
    pub pending_consolidation: Vec<i64>,
    /// #160：长期重要度 1–3 转冷时释放向量的记忆 ID。
    pub vectors_released: Vec<i64>,
    pub heat_changes: Vec<HeatChange>,
    pub purged_forgotten: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AccessOutcome {
    pub internal_id: i64,
    pub heat: f64,
    pub temperature: Option<Temperature>,
    pub expires_at_ms: Option<i64>,
    pub deduped_in_session: bool,
}

fn check_time(ms: i64) -> Result<()> {
    if ms < 0 {
        return Err(invalid("timestamp must be non-negative"));
    }
    Ok(())
}

fn gate(s: &MemoryStore) -> Result<()> {
    s.ensure_content_reads_allowed().map(|_| ())
}

pub fn ensure_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(RECALL_EXT_SCHEMA)?;
    Ok(())
}

fn table_exists(conn: &Connection) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='lane1_cold_state'",
        [],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

fn effective_temperature(importance: u8, heat: f64, was_cold: bool, p: &RecallPolicy) -> Temperature {
    // #160：普通重要度 4–5 级不自动转冷。
    if importance >= 4 {
        return Temperature::Hot;
    }
    let ratio = if p.max_heat > 0.0 {
        heat / p.max_heat
    } else {
        0.0
    };
    if was_cold {
        if ratio >= p.long_term_reheat_threshold {
            Temperature::Hot
        } else {
            Temperature::Cold
        }
    } else if ratio < p.long_term_cold_threshold {
        Temperature::Cold
    } else {
        Temperature::Hot
    }
}

struct Tx<'a> {
    conn: &'a Connection,
    done: bool,
}

impl<'a> Tx<'a> {
    fn begin(conn: &'a Connection) -> Result<Self> {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        Ok(Self { conn, done: false })
    }
    fn commit(mut self) -> Result<()> {
        self.conn.execute_batch("COMMIT")?;
        self.done = true;
        Ok(())
    }
}

impl Drop for Tx<'_> {
    fn drop(&mut self) {
        if !self.done {
            let _ = self.conn.execute_batch("ROLLBACK");
        }
    }
}

fn atomic<T, F>(s: &mut MemoryStore, f: F) -> Result<T>
where
    F: FnOnce(&MemoryStore) -> Result<T>,
{
    gate(s)?;
    ensure_schema(s.core())?;
    let tx = Tx::begin(s.core())?;
    let out = f(s)?;
    tx.commit()?;
    Ok(out)
}

struct ScopedObject {
    obj: ContentObject,
    layer: MemoryLayer,
    member: String,
    workspace: String,
}

fn scope_includes(
    s: &MemoryStore, scope: &RecallScope, stored: &str,
) -> Result<bool> {
    let Some(requested) = &scope.workspace else {
        return Ok(true);
    };
    if stored == requested {
        return Ok(true);
    }
    if let Some((_, stable, path, archived, allowed)) = s.p4_recall_scope(&scope.member, requested)? {
        if archived || !allowed {
            return Ok(false);
        }
        if stored == stable {
            return Ok(true);
        }
        if crate::workspace_path::same_scope(stored, &path)? {
            return Ok(true);
        }
    }
    crate::workspace_path::same_scope(stored, requested)
}

fn scoped_ids(s: &MemoryStore, scope: &RecallScope) -> Result<Vec<(i64, String, String)>> {
    scope.validate()?;
    let registered = match &scope.workspace {
        Some(w) => s.p4_recall_scope(&scope.member, w)?,
        None => None,
    };
    if let Some((_, _, _, archived, allowed)) = registered {
        if archived || !allowed {
            return Ok(Vec::new());
        }
    }
    let mut stmt = s.core().prepare(
        "SELECT object_internal_id, member, workspace FROM memory_layer_scope
         WHERE member=?1 OR member='shared' ORDER BY object_internal_id",
    )?;
    let rows = stmt
        .query_map([&scope.member], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let any_workspace = s.p4_any_workspace()?;
    let mut cache = HashMap::new();
    let mut out = Vec::new();
    for row in rows {
        if row.1 == "shared" {
            if let Some(ref ws) = scope.workspace {
                let visible=crate::recall_service_scope::shared_visible(s,row.0,&crate::recall_service_scope::ServiceScope{member:scope.member.clone(),workspace:ws.clone()})?;
                if visible && crate::recall_service_scope::allow_object(s,row.0)? {out.push(row);}
            }
            continue;
        }
        if row.2.is_empty() {
            let pm:bool=s.core().query_row("SELECT EXISTS(SELECT 1 FROM content_objects WHERE internal_id=?1 AND prefix='PM')",[row.0],|r|r.get(0))?;
            if pm {
                if crate::recall_service_scope::member_global_visible(s,row.0,&crate::recall_service_scope::ServiceScope{
                    member:scope.member.clone(),workspace:scope.workspace.clone().unwrap_or_default()})? && crate::recall_service_scope::allow_object(s,row.0)? {
                    out.push(row);
                }
                continue;
            }
        }
        let allowed = match cache.get(&row.2) {
            Some(v) => *v,
            None => {
                let v = scope_includes(s, scope, &row.2)?
                    && (!any_workspace || s.p4_item_workspace_allowed(&scope.member, &row.2)?);
                cache.insert(row.2.clone(), v);
                v
            }
        };
        if allowed && crate::recall_service_scope::allow_exact_workspace(&row.2)
            && crate::recall_service_scope::allow_object(s, row.0)? {
            out.push(row);
        }
    }
    Ok(out)
}

fn valid_object(s: &MemoryStore, id: i64) -> Result<Option<(ContentObject, MemoryLayer)>> {
    let Some(obj) = s.get_object(id)? else {
        return Ok(None);
    };
    if obj.deleted || obj.forgotten || obj.body.is_none() || s.is_forgotten(id)? {
        return Ok(None);
    }
    let Some(layer) = MemoryLayer::from_prefix(obj.prefix) else {
        return Ok(None);
    };
    Ok(Some((obj, layer)))
}

fn candidates(s: &MemoryStore, scope: &RecallScope) -> Result<Vec<ScopedObject>> {
    let mut out = Vec::new();
    for (id, member, workspace) in scoped_ids(s, scope)? {
        if let Some((obj, layer)) = valid_object(s, id)? {
            out.push(ScopedObject {
                obj,
                layer,
                member,
                workspace,
            });
        }
    }
    Ok(out)
}

fn require_object(s: &MemoryStore, scope: &RecallScope, id: i64) -> Result<ScopedObject> {
    scope.validate()?;
    let row: Option<(String, String)> = s
        .core()
        .query_row(
            "SELECT member, workspace FROM memory_layer_scope
             WHERE object_internal_id=?1 AND member=?2",
            params![id, scope.member],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let denied = || MemoryError::NotFound(format!("memory {id} not found in requested scope"));
    let Some((member, workspace)) = row else {
        return Err(denied());
    };
    if let Some(requested) = &scope.workspace {
        if let Some((_, _, _, archived, allowed)) = s.p4_recall_scope(&scope.member, requested)? {
            if archived || !allowed {
                if crate::workspace_path::same_scope(&workspace, requested)? {
                    return Err(MemoryError::Forbidden(
                        "workspace is archived or member has no access".into(),
                    ));
                }
            }
        }
    }
    if !scope_includes(s, scope, &workspace)? {
        return Err(denied());
    }
    if !s.p4_item_workspace_allowed(&member, &workspace)? {
        return Err(MemoryError::Forbidden(
            "workspace is archived or member has no access".into(),
        ));
    }
    if s.is_forgotten(id)? {
        return Err(MemoryError::Forbidden(format!(
            "memory {id} was permanently forgotten"
        )));
    }
    let Some((obj, layer)) = valid_object(s, id)? else {
        return Err(MemoryError::NotFound(format!("memory {id} is unavailable")));
    };
    Ok(ScopedObject {
        obj,
        layer,
        member,
        workspace,
    })
}

fn read_importance(s: &MemoryStore, exists: bool, id: i64) -> Result<u8> {
    if !exists {
        return Ok(DEFAULT_IMPORTANCE);
    }
    let val: Option<i64> = s
        .core()
        .query_row(
            "SELECT importance FROM lane1_importance WHERE object_internal_id=?1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(val.map(|v| v.clamp(1, 5) as u8).unwrap_or(DEFAULT_IMPORTANCE))
}

fn read_is_cold(s: &MemoryStore, exists: bool, id: i64) -> Result<bool> {
    if !exists {
        return Ok(false);
    }
    let val: Option<i64> = s
        .core()
        .query_row(
            "SELECT is_cold FROM lane1_cold_state WHERE object_internal_id=?1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(val.unwrap_or(0) != 0)
}

fn write_is_cold(s: &MemoryStore, id: i64, is_cold: bool) -> Result<()> {
    s.core().execute(
        "INSERT INTO lane1_cold_state(object_internal_id, is_cold) VALUES (?1, ?2)
         ON CONFLICT(object_internal_id) DO UPDATE SET is_cold=excluded.is_cold",
        params![id, if is_cold { 1 } else { 0 }],
    )?;
    Ok(())
}

/// #160：短期有效期限为可选字段，仅当写入者/提取者显式设置或策略显式提供时生效。
fn expiry(
    s: &MemoryStore,
    exists: bool,
    obj: &ContentObject,
    p: &RecallPolicy,
) -> Result<Option<(i64, Option<i64>)>> {
    if obj.prefix != Prefix::St {
        return Ok(None);
    }
    if exists {
        let row: Option<(i64, Option<i64>)> = s
            .core()
            .query_row(
                "SELECT expires_at_ms, expired_at_ms FROM lane1_expiry WHERE object_internal_id=?1",
                [obj.internal_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if row.is_some() {
            return Ok(row);
        }
    }
    Ok(p.short_term_ttl_ms
        .map(|ttl| (obj.created_at_ms.saturating_add(ttl), None)))
}

fn expired(
    s: &MemoryStore,
    exists: bool,
    obj: &ContentObject,
    now: i64,
    p: &RecallPolicy,
) -> Result<bool> {
    Ok(match expiry(s, exists, obj, p)? {
        Some((at, marked)) => marked.is_some() || now >= at,
        None => false,
    })
}

#[derive(Debug, Clone)]
struct SourcedEmotion {
    source: Option<i64>,
    label: String,
    value: f64,
}

fn active_emotions(
    s: &MemoryStore,
    scope: &RecallScope,
    exists: bool,
    now: i64,
    p: &RecallPolicy,
) -> Result<Vec<SourcedEmotion>> {
    let records = s.list_emotions(&scope.member)?;
    let mut source_cache: HashMap<i64, bool> = HashMap::new();
    let mut out = Vec::new();
    for r in records {
        if r.recorded_at_ms > now || !r.intensity.is_finite() || r.intensity <= 0.0 {
            continue;
        }
        let label = r.label.trim().to_lowercase();
        if label.is_empty() {
            continue;
        }
        if let Some(id) = r.source_internal_id {
            let allowed = if let Some(v) = source_cache.get(&id) {
                *v
            } else {
                let allowed = if s.is_forgotten(id)? {
                    false
                } else if let Some(obj) = s.get_object(id)? {
                    if obj.deleted || obj.forgotten || expired(s, exists, &obj, now, p)? {
                        false
                    } else {
                        let owner: Option<(String, String)> = s
                            .core()
                            .query_row(
                                "SELECT member, workspace FROM memory_layer_scope WHERE object_internal_id=?1",
                                [id],
                                |r| Ok((r.get(0)?, r.get(1)?)),
                            )
                            .optional()?;
                        match owner {
                            Some((member, workspace)) => {
                                member == scope.member
                                    && match &scope.workspace {
                                        Some(w) => s.p4_scope_matches(&member, w, &workspace)?,
                                        None => s.p4_item_workspace_allowed(&member, &workspace)?,
                                    }
                            }
                            None => false,
                        }
                    }
                } else if let Some(t) = s.get_transcript(id)? {
                    if t.forgotten {
                        false
                    } else {
                        let mut stmt = s.transcript().prepare(
                            "SELECT member, workspace FROM formal_capture_sources WHERE transcript_internal_id=?1",
                        )?;
                        let origins = stmt
                            .query_map([id], |r| {
                                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                            })?
                            .collect::<std::result::Result<Vec<_>, _>>()?;
                        origins.iter().all(|(member, workspace)| {
                            member == &scope.member
                                && scope.workspace.as_ref().map_or(true, |w| w == workspace)
                        })
                    }
                } else {
                    false
                };
                source_cache.insert(id, allowed);
                allowed
            };
            if !allowed {
                continue;
            }
        }
        if !crate::recall_service_scope::allow_source(s, r.source_internal_id)? {
            continue;
        }
        let value = r.intensity.min(1.0)
            * decay(
                now.saturating_sub(r.recorded_at_ms),
                p.emotion_half_life_ms as f64,
            );
        if value > 1e-6 {
            out.push(SourcedEmotion {
                source: r.source_internal_id,
                label,
                value,
            });
        }
    }
    Ok(out)
}

fn aggregate<'a>(records: impl Iterator<Item = &'a SourcedEmotion>) -> EmotionState {
    let mut state = EmotionState::default();
    let mut mapped_weight = 0.0;
    let mut total_weight = 0.0;
    for r in records {
        state.considered_records += 1;
        *state.labels.entry(r.label.clone()).or_insert(0.0) += r.value;
        total_weight += r.value;
        if let Some((v, a)) = emotion_coordinates(&r.label) {
            state.valence += v * r.value;
            state.arousal += a * r.value;
            mapped_weight += r.value;
        } else {
            state.unmapped_weight += r.value;
        }
    }
    if mapped_weight > 0.0 {
        state.valence = (state.valence / mapped_weight).clamp(-1.0, 1.0);
        state.arousal = (state.arousal / mapped_weight).clamp(0.0, 1.0);
    }
    state.intensity = if total_weight > 0.0 {
        1.0 - (-total_weight).exp()
    } else {
        0.0
    };
    state.dominant = state
        .labels
        .iter()
        .max_by(|a, b| a.1.total_cmp(b.1).then_with(|| b.0.cmp(a.0)))
        .map(|(k, &v)| (k.clone(), v));
    state
}

/// Build one time-decayed, scope-checked source score map for automatic recall.
#[doc(hidden)]
pub fn full_recall_emotion_scores(
    store: &MemoryStore,
    scope: &RecallScope,
    label: Option<&str>,
) -> Result<BTreeMap<i64, f64>> {
    let policy = RecallPolicy::default();
    let now = store.now_ms();
    check_time(now)?;
    scope.validate()?;
    gate(store)?;
    let exists = table_exists(store.core())?;
    let label = label.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
    let mut totals: BTreeMap<i64, f64> = BTreeMap::new();
    for record in active_emotions(store, scope, exists, now, &policy)? {
        if let Some(id) = record.source {
            if label.as_ref().map_or(true, |l| *l == record.label) {
                *totals.entry(id).or_default() += record.value;
            }
        }
    }
    for v in totals.values_mut() {
        // Same intensity scaling as aggregate; an explicit label can never
        // accumulate a ranking bonus beyond the fixed policy cap.
        *v = if label.is_some() { v.clamp(0.0, 1.0) } else { 1.0 - (-*v).exp() };
        *v *= policy.emotion_ranking_weight.min(0.05);
    }
    Ok(totals)
}

fn memory_emotion(all: &[SourcedEmotion], id: i64) -> EmotionState {
    aggregate(all.iter().filter(|r| r.source == Some(id)))
}

#[derive(Debug, Clone, Copy)]
struct HeatTrack {
    updated_at_ms: i64,
    access_count: i64,
    last_access_ms: Option<i64>,
}

fn heat_track(s: &MemoryStore, exists: bool, id: i64) -> Result<Option<HeatTrack>> {
    if !exists {
        return Ok(None);
    }
    Ok(s.core()
        .query_row(
            "SELECT updated_at_ms, access_count, last_access_ms
             FROM lane1_heat WHERE object_internal_id=?1",
            [id],
            |r| {
                Ok(HeatTrack {
                    updated_at_ms: r.get(0)?,
                    access_count: r.get(1)?,
                    last_access_ms: r.get(2)?,
                })
            },
        )
        .optional()?)
}

/// #160 有效小时衰减：默认半衰期 90 有效小时，情绪**不**延缓热度衰减。
/// 适用于短期记忆（ST）和长期记忆（LT）；情景记忆（EP）不走普通冷热衰减。
fn projected_heat(
    s: &MemoryStore,
    exists: bool,
    obj: &ContentObject,
    now: i64,
    p: &RecallPolicy,
    strict: bool,
) -> Result<f64> {
    if !matches!(obj.prefix, Prefix::Lt | Prefix::St) {
        return Ok(obj.heat);
    }
    if !obj.heat.is_finite() || obj.heat < 0.0 {
        return Err(invalid(format!(
            "memory {} has invalid heat",
            obj.internal_id
        )));
    }
    let track = heat_track(s, exists, obj.internal_id)?;
    let base_time = track.map_or(obj.created_at_ms, |t| t.updated_at_ms);
    if strict && now < base_time {
        return Err(MemoryError::Conflict(format!(
            "clock moved backwards for memory {}",
            obj.internal_id
        )));
    }
    let half_life = p.heat_half_life_ms as f64;
    let heat = obj.heat * decay(crate::effective_time::elapsed_ms(s, base_time, now)?, half_life);
    Ok(if heat < 1e-12 { 0.0 } else { heat })
}

/// A verified thermal value requires the last_heat witness, not merely a
/// default content_objects.heat placeholder. In LT, require both the
/// importance and the previous hysteresis state. This function never writes.
pub fn thermal_snapshot(
    s: &MemoryStore,
    obj: &ContentObject,
    now_ms: i64,
    policy: &RecallPolicy,
) -> Result<Option<(f64, Temperature)>> {
    policy.validate()?;
    if obj.prefix != Prefix::Lt || !verified_heat(s, obj)? {
        return Ok(None);
    }
    let complete: bool = s.core().query_row(
        "SELECT COUNT(*)=2 FROM sqlite_master WHERE type='table' AND name IN ('lane1_importance','lane1_cold_state')",
        [], |r| r.get(0),
    )?;
    if !complete { return Ok(None); }
    let Some((importance, cold)) = s.core().query_row(
        "SELECT i.importance, c.is_cold FROM lane1_importance i
         JOIN lane1_cold_state c ON c.object_internal_id=i.object_internal_id
         WHERE i.object_internal_id=?1",
        [obj.internal_id],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
    ).optional()? else {
        return Ok(None);
    };
    if !(1..=5).contains(&importance) || !(0..=1).contains(&cold) {
        return Ok(None);
    }
    let heat = projected_heat(s, true, obj, now_ms, policy, false)?;
    Ok(Some((heat, effective_temperature(importance as u8, heat, cold != 0, policy))))
}

/// Project short-term heat only when the durable witness matches the object.
pub(crate) fn short_term_heat_snapshot(
    s: &MemoryStore, obj: &ContentObject, now_ms: i64, policy: &RecallPolicy,
) -> Result<Option<f64>> {
    if obj.prefix != Prefix::St || !verified_heat(s,obj)? { return Ok(None); }
    Ok(Some(projected_heat(s,true,obj,now_ms,policy,false)?))
}

/// Formal episode vectors need actual reviewed metadata and the same owner
/// as the independently checked scope; a bare EP id is not approval.
fn is_formal_episode(s:&MemoryStore,id:i64,owner:&str) -> Result<bool> {
    let exists:bool=s.core().query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='lane1_episodic_meta')",
        [], |r|r.get(0),
    )?;
    if !exists { return Ok(false); }
    Ok(s.core().query_row(
        "SELECT EXISTS(SELECT 1 FROM lane1_episodic_meta WHERE object_internal_id=?1
                        AND owner_member=?2 AND is_formal=1)",params![id,owner],|r|r.get(0),
    )?)
}

fn verified_heat(s: &MemoryStore, obj: &ContentObject) -> Result<bool> {
    if !obj.heat.is_finite() || obj.heat < 0.0 || !table_exists(s.core())? {
        return Ok(false);
    }
    // Require all schema tables, rather than assuming a partial legacy init.
    let heat_table: bool = s.core().query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='lane1_heat' AND type='table')",
        [], |r| r.get(0),
    )?;
    if !heat_table { return Ok(false); }
    let witness: Option<(i64, f64)> = s.core().query_row(
        "SELECT updated_at_ms, last_heat FROM lane1_heat WHERE object_internal_id=?1",
        [obj.internal_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional()?;
    Ok(witness.is_some_and(|(at, h)| at >= 0 && h.is_finite() && h >= 0.0 && h == obj.heat))
}

/// Called only for a newly allocated, explicitly scoped normal write.
/// Migration must supply its own verified historical witnesses instead.
pub(crate) fn initialize_fresh_thermal(
    conn: &Connection, id: i64, prefix: Prefix, now: i64,
) -> Result<()> {
    if !matches!(prefix, Prefix::St | Prefix::Lt) { return Ok(()); }
    ensure_schema(conn)?;
    let heat = RecallPolicy::default().max_heat;
    conn.execute("UPDATE content_objects SET heat=?1 WHERE internal_id=?2", params![heat,id])?;
    conn.execute(
        "INSERT INTO lane1_heat(object_internal_id,updated_at_ms,last_heat,access_count,last_access_ms)
         VALUES (?1,?2,?3,0,NULL)", params![id,now,heat],
    )?;
    if prefix == Prefix::Lt {
        conn.execute("INSERT INTO lane1_importance(object_internal_id,importance) VALUES (?1,?2)",
            params![id,DEFAULT_IMPORTANCE])?;
        conn.execute("INSERT INTO lane1_cold_state(object_internal_id,is_cold) VALUES (?1,0)", [id])?;
    }
    Ok(())
}

/// Promotion preserves the existing thermal witness, but only a verified ST
/// can establish the new LT importance/default marker. Unknown migration data
/// stays unknown until separately verified.
pub(crate) fn initialize_promoted_thermal(conn: &Connection,id:i64,old:Prefix,new:Prefix) -> Result<()> {
    if old != Prefix::St || new != Prefix::Lt { return Ok(()); }
    ensure_schema(conn)?;
    let known: Option<f64> = conn.query_row(
        "SELECT o.heat FROM content_objects o JOIN lane1_heat h ON h.object_internal_id=o.internal_id
         WHERE o.internal_id=?1 AND o.heat=h.last_heat AND o.heat>=0 AND h.updated_at_ms>=0",
        [id],|r|r.get(0),
    ).optional()?;
    if let Some(heat) = known.filter(|h|h.is_finite()) {
        let p = RecallPolicy::default();
        conn.execute("INSERT OR IGNORE INTO lane1_importance(object_internal_id,importance) VALUES (?1,?2)",
            params![id,DEFAULT_IMPORTANCE])?;
        let importance:i64 = conn.query_row("SELECT importance FROM lane1_importance WHERE object_internal_id=?1",[id],|r|r.get(0))?;
        if (1..=5).contains(&importance) {
            let cold=effective_temperature(importance as u8,heat,false,&p)==Temperature::Cold;
            conn.execute("INSERT OR IGNORE INTO lane1_cold_state(object_internal_id,is_cold) VALUES (?1,?2)",params![id,cold])?;
        }
    }
    Ok(())
}

/// An explicit operator heat write establishes the last_heat witness and uses
/// the same hysteresis as normal maintenance. No version or read event.
/// Register or refresh consolidation readiness only for an explicitly
/// admitted fresh ST row. The independent migration manifest controls old
/// records and is deliberately not inferred here.
fn sync_fresh_st_eligibility(
    s: &MemoryStore, id: i64, eligible: bool, now_ms: i64,
) -> Result<()> {
    let exists: bool = s.core().query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='lane2_maint_fresh_short_term')",
        [], |r| r.get(0),
    )?;
    if !exists { return Ok(()); }
    let scope: Option<(String,String)> = s.core().query_row(
        "SELECT x.member,x.workspace FROM memory_layer_scope x
         JOIN lane2_maint_fresh_short_term f ON f.memory_internal_id=x.object_internal_id
         WHERE x.object_internal_id=?1", [id], |r| Ok((r.get(0)?,r.get(1)?)),
    ).optional()?;
    if let Some((member,workspace)) = scope {
        crate::lane2_maint::register_thermal_st_candidate_on_conn(
            s.core(),id,&member,&workspace,eligible,now_ms,
        )?;
    }
    Ok(())
}

pub(crate) fn set_explicit_heat(s: &mut MemoryStore, id: i64, heat: f64) -> Result<()> {
    if !heat.is_finite() || heat < 0.0 || heat > 1_000_000.0 {
        return Err(invalid("heat must be finite and within 0..=1000000"));
    }
    atomic(s, |s| {
        let obj = s.get_object(id)?.ok_or_else(|| MemoryError::NotFound(format!("object {id}")))?;
        if obj.forgotten || s.is_forgotten(id)? { 
            return Err(MemoryError::NotFound(format!("object {id}")));
        }
        let now = s.now_ms();
        let p = RecallPolicy::default();
        let previous = heat_track(s, true, id)?;
        let prev_temp = thermal_snapshot(s, &obj, now, &p)?.map(|(_,temp)| temp);
        save_heat(s, id, now, heat, previous, false)?;
        if obj.prefix == Prefix::St {
            sync_fresh_st_eligibility(s,id,heat / p.max_heat < p.short_term_consolidation_threshold,now)?;
        }
        if obj.prefix == Prefix::Lt {
            let importance = read_importance(s, true, id)?;
            s.core().execute(
                "INSERT OR IGNORE INTO lane1_importance(object_internal_id,importance) VALUES (?1,?2)",
                params![id,importance])?;
            let cold = effective_temperature(importance, heat, prev_temp == Some(Temperature::Cold), &p)
                == Temperature::Cold;
            write_is_cold(s, id, cold)?;
            if cold {
                s.core().execute("DELETE FROM lane1_vectors WHERE object_internal_id=?1", [id])?;
            }
        }
        Ok(())
    })?;
    s.invalidate_object_cache();
    Ok(())
}

fn save_heat(
    s: &MemoryStore,
    id: i64,
    now: i64,
    heat: f64,
    previous: Option<HeatTrack>,
    accessed: bool,
) -> Result<()> {
    let old = previous.unwrap_or(HeatTrack {
        updated_at_ms: now,
        access_count: 0,
        last_access_ms: None,
    });
    s.core().execute(
        "UPDATE content_objects SET heat=?1 WHERE internal_id=?2 AND forgotten=0",
        params![heat, id],
    )?;
    s.core().execute(
        "INSERT INTO lane1_heat(object_internal_id, updated_at_ms, last_heat, access_count, last_access_ms)
         VALUES (?1,?2,?3,?4,?5)
         ON CONFLICT(object_internal_id) DO UPDATE SET
           updated_at_ms=excluded.updated_at_ms,
           last_heat=excluded.last_heat,
           access_count=excluded.access_count,
           last_access_ms=excluded.last_access_ms",
        params![
            id,
            now,
            heat,
            old.access_count.saturating_add(if accessed { 1 } else { 0 }),
            if accessed {
                Some(now)
            } else {
                old.last_access_ms
            }
        ],
    )?;
    Ok(())
}

fn validate_space(space: &str) -> Result<()> {
    if space.trim().is_empty() || space == OFFLINE_VECTOR_SPACE {
        return Err(invalid(
            "custom vector requires a non-empty, non-reserved space",
        ));
    }
    Ok(())
}

fn encode(v: &[f64]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 8);
    for x in v {
        out.extend_from_slice(&x.to_le_bytes());
    }
    out
}

fn saved_vector(
    s: &MemoryStore,
    exists: bool,
    obj: &ContentObject,
    space: &str,
) -> Result<Option<Vec<f64>>> {
    if !exists {
        return Ok(None);
    }
    let row: Option<(i64, i64, Vec<u8>)> = s
        .core()
        .query_row(
            "SELECT content_revision, dimensions, vector FROM lane1_vectors
             WHERE object_internal_id=?1 AND space=?2",
            params![obj.internal_id, space],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((revision, dimensions, bytes)) = row else {
        return Ok(None);
    };
    if revision != obj.content_revision {
        return Ok(None);
    }
    if dimensions <= 0 || dimensions > MAX_DIM as i64 || bytes.len() != dimensions as usize * 8 {
        return Err(MemoryError::Conflict(format!(
            "corrupt vector for memory {}",
            obj.internal_id
        )));
    }
    let values: Vec<f64> = bytes
        .chunks_exact(8)
        .map(|c| {
            let mut a = [0u8; 8];
            a.copy_from_slice(c);
            f64::from_le_bytes(a)
        })
        .collect();
    Ok(Some(normalize_vector(&values)?))
}

fn write_expiry(s: &MemoryStore, id: i64, at: i64) -> Result<()> {
    s.core().execute(
        "INSERT INTO lane1_expiry(object_internal_id, expires_at_ms, expired_at_ms)
         VALUES (?1,?2,NULL)
         ON CONFLICT(object_internal_id) DO UPDATE SET
           expires_at_ms=excluded.expires_at_ms, expired_at_ms=NULL",
        params![id, at],
    )?;
    Ok(())
}

fn purge_forgotten(s: &MemoryStore, scope: &RecallScope) -> Result<usize> {
    let mut ids: Vec<i64> = scoped_ids(s, scope)?.into_iter().map(|r| r.0).collect();
    {
        let mut stmt = s.core().prepare(
            "SELECT object_internal_id FROM (
                SELECT object_internal_id FROM lane1_vectors
                UNION SELECT object_internal_id FROM lane1_expiry
                UNION SELECT object_internal_id FROM lane1_heat
                UNION SELECT object_internal_id FROM lane1_importance
                UNION SELECT object_internal_id FROM lane1_cold_state
                UNION SELECT object_internal_id FROM lane1_session_access
             ) x
             WHERE NOT EXISTS (
                SELECT 1 FROM content_objects o WHERE o.internal_id=x.object_internal_id
             )",
        )?;
        for id in stmt.query_map([], |r| r.get::<_, i64>(0))? {
            ids.push(id?);
        }
    }
    ids.sort_unstable();
    ids.dedup();
    let mut count = 0;
    for id in ids {
        let forgotten = s.is_forgotten(id)?
            || match s.get_object(id)? {
                Some(o) => o.forgotten,
                None => true,
            };
        if forgotten {
            for table in [
                "lane1_vectors",
                "lane1_expiry",
                "lane1_heat",
                "lane1_importance",
                "lane1_cold_state",
                "lane1_session_access",
            ] {
                count += s.core().execute(
                    &format!("DELETE FROM {table} WHERE object_internal_id=?1"),
                    [id],
                )?;
            }
        }
    }
    Ok(count)
}

pub trait RecallExt {
    /// 仅长期热记忆（LT Hot）和正式情景（EP）有资格写入统一向量模型存储。
    fn set_recall_vector(
        &mut self,
        scope: &RecallScope,
        id: i64,
        vector: &CustomVector,
    ) -> Result<()>;
    fn remove_recall_vector(&mut self, scope: &RecallScope, id: i64) -> Result<()>;
    /// 设置普通重要度（1–5，默认 3；4–5 级长期记忆不自动转冷）。
    fn set_memory_importance(
        &mut self,
        scope: &RecallScope,
        id: i64,
        importance: u8,
    ) -> Result<()>;
    fn memory_importance(&self, id: i64) -> Result<u8>;
    /// 可选短期有效期限，由写入者或提取者按需设置。
    fn set_short_term_expiry(
        &mut self,
        scope: &RecallScope,
        id: i64,
        now_ms: i64,
        expires_at_ms: i64,
        policy: &RecallPolicy,
    ) -> Result<()>;
    fn maintain_recall(
        &mut self,
        scope: &RecallScope,
        now_ms: i64,
        policy: &RecallPolicy,
    ) -> Result<MaintenanceReport>;
    fn access_memory(
        &mut self,
        scope: &RecallScope,
        id: i64,
        now_ms: i64,
        policy: &RecallPolicy,
    ) -> Result<AccessOutcome>;
    /// 带会话 ID 的主动访问，执行同会话 30 分钟重复保护。
    fn access_memory_in_session(
        &mut self,
        scope: &RecallScope,
        id: i64,
        session_id: &str,
        now_ms: i64,
        policy: &RecallPolicy,
    ) -> Result<AccessOutcome>;
    fn compute_emotion(
        &self,
        scope: &RecallScope,
        source_id: Option<i64>,
        now_ms: i64,
        policy: &RecallPolicy,
    ) -> Result<EmotionState>;
    fn recall_extended(
        &self,
        query: &ExtendedRecallQuery,
        now_ms: i64,
        policy: &RecallPolicy,
    ) -> Result<Vec<ExtendedRecallHit>>;
}

impl RecallExt for MemoryStore {
    fn set_recall_vector(
        &mut self,
        scope: &RecallScope,
        id: i64,
        vector: &CustomVector,
    ) -> Result<()> {
        validate_space(&vector.space)?;
        let normalized = normalize_vector(&vector.values)?;
        atomic(self, |s| {
            let item = require_object(s, scope, id)?;
            // #160：只有长期热记忆（LT Hot）和正式情景（EP）参与统一向量模型。
            match item.layer {
                MemoryLayer::Episodic => {
                    if !is_formal_episode(s,id,&item.member)? {
                        return Err(invalid("only reviewed formal episodes can hold a vector"));
                    }
                }
                MemoryLayer::LongTerm => {
                    if thermal_snapshot(s, &item.obj, s.now_ms(), &RecallPolicy::default())?
                        .map(|(_,t)| t) != Some(Temperature::Hot)
                    {
                        return Err(invalid("only verified hot long-term memory can hold a vector"));
                    }
                }
                _ => {
                    return Err(invalid(
                        "only hot long-term memories (LT) and formal episodes (EP) participate in unified vector storage",
                    ));
                }
            }
            for other in scoped_ids(s, &RecallScope::new(scope.member.clone(), None))? {
                if other.0 == id {
                    continue;
                }
                if let Some((obj, _)) = valid_object(s, other.0)? {
                    if let Some(v) = saved_vector(s, true, &obj, &vector.space)? {
                        if v.len() != normalized.len() {
                            return Err(invalid("dimension mismatch within custom vector space"));
                        }
                    }
                }
            }
            s.core().execute(
                "INSERT INTO lane1_vectors(object_internal_id, space, content_revision, dimensions, vector)
                 VALUES (?1,?2,?3,?4,?5)
                 ON CONFLICT(object_internal_id) DO UPDATE SET
                   space=excluded.space,
                   content_revision=excluded.content_revision,
                   dimensions=excluded.dimensions,
                   vector=excluded.vector",
                params![
                    id,
                    vector.space,
                    item.obj.content_revision,
                    normalized.len() as i64,
                    encode(&normalized)
                ],
            )?;
            Ok(())
        })
    }

    fn remove_recall_vector(&mut self, scope: &RecallScope, id: i64) -> Result<()> {
        atomic(self, |s| {
            require_object(s, scope, id)?;
            s.core().execute(
                "DELETE FROM lane1_vectors WHERE object_internal_id=?1",
                [id],
            )?;
            Ok(())
        })
    }

    fn set_memory_importance(
        &mut self,
        scope: &RecallScope,
        id: i64,
        importance: u8,
    ) -> Result<()> {
        if !(1..=5).contains(&importance) {
            return Err(invalid("importance must be within 1..=5"));
        }
        atomic(self, |s| {
            let item = require_object(s, scope, id)?;
            let p = RecallPolicy::default();
            let prior = thermal_snapshot(s,&item.obj,s.now_ms(),&p)?;
            s.core().execute(
                "INSERT INTO lane1_importance(object_internal_id, importance) VALUES (?1, ?2)
                 ON CONFLICT(object_internal_id) DO UPDATE SET importance=excluded.importance",
                params![id, importance as i64],
            )?;
            if let Some((heat,temp)) = prior {
                let cold = effective_temperature(importance,heat,temp==Temperature::Cold,&p) == Temperature::Cold;
                write_is_cold(s, id, cold)?;
                if cold {
                    s.core().execute("DELETE FROM lane1_vectors WHERE object_internal_id=?1",[id])?;
                }
            }
            Ok(())
        })
    }

    fn memory_importance(&self, id: i64) -> Result<u8> {
        gate(self)?;
        let exists = table_exists(self.core())?;
        read_importance(self, exists, id)
    }

    fn set_short_term_expiry(
        &mut self,
        scope: &RecallScope,
        id: i64,
        now_ms: i64,
        expires_at_ms: i64,
        policy: &RecallPolicy,
    ) -> Result<()> {
        check_time(now_ms)?;
        policy.validate()?;
        atomic(self, |s| {
            let now_ms = s.now_ms();
            check_time(now_ms)?;
            let item = require_object(s, scope, id)?;
            if item.layer != MemoryLayer::ShortTerm {
                return Err(invalid("only short-term memories can set optional expiry"));
            }
            if now_ms < item.obj.created_at_ms {
                return Err(MemoryError::Conflict(
                    "timestamp precedes memory creation".into(),
                ));
            }
            if expired(s, true, &item.obj, now_ms, policy)? {
                return Err(MemoryError::Conflict(
                    "short-term memory has already expired".into(),
                ));
            }
            if expires_at_ms <= now_ms {
                return Err(invalid("expiry must be later than current time"));
            }
            write_expiry(s, id, expires_at_ms)
        })
    }

    fn maintain_recall(
        &mut self,
        scope: &RecallScope,
        now_ms: i64,
        policy: &RecallPolicy,
    ) -> Result<MaintenanceReport> {
        check_time(now_ms)?;
        policy.validate()?;
        scope.validate()?;
        atomic(self, |s| {
            let now_ms = s.now_ms();
            check_time(now_ms)?;
            let mut report = MaintenanceReport::default();
            report.purged_forgotten = purge_forgotten(s, scope)?;
            let items = candidates(s, scope)?;
            for item in &items {
                let id = item.obj.internal_id;
                if item.layer == MemoryLayer::ShortTerm {
                    if let Some((at, marked)) = expiry(s, true, &item.obj, policy)? {
                        if marked.is_some() {
                            continue;
                        }
                        if now_ms >= at {
                            s.core().execute(
                                "INSERT INTO lane1_expiry(object_internal_id, expires_at_ms, expired_at_ms)
                                 VALUES (?1,?2,?3)
                                 ON CONFLICT(object_internal_id) DO UPDATE SET expired_at_ms=excluded.expired_at_ms",
                                params![id, at, now_ms],
                            )?;
                            sync_fresh_st_eligibility(s,id,false,now_ms)?;
                            report.expired.push(id);
                            continue;
                        }
                    }
                    // #160：短期记忆沿用有效小时衰减，低于 30% 进入待整理。
                    // A missing or conflicting historical heat witness is not a zero heat.
                    if !verified_heat(s, &item.obj)? { continue; }
                    let heat = projected_heat(s, true, &item.obj, now_ms, policy, true)?;
                    let track = heat_track(s, true, id)?;
                    save_heat(s, id, now_ms, heat, track, false)?;
                    let ratio = heat / policy.max_heat;
                    sync_fresh_st_eligibility(s,id,ratio < policy.short_term_consolidation_threshold,now_ms)?;
                    if ratio < policy.short_term_consolidation_threshold {
                        report.pending_consolidation.push(id);
                    }
                } else if item.layer == MemoryLayer::LongTerm {
                    if thermal_snapshot(s, &item.obj, now_ms, policy)?.is_none() { continue; }
                    let importance = read_importance(s, true, id)?;
                    let was_cold = read_is_cold(s, true, id)?;
                    let prev_temp = effective_temperature(importance, item.obj.heat, was_cold, policy);
                    let heat = projected_heat(s, true, &item.obj, now_ms, policy, true)?;
                    let next_temp = effective_temperature(importance, heat, was_cold, policy);
                    let track = heat_track(s, true, id)?;
                    save_heat(s, id, now_ms, heat, track, false)?;
                    write_is_cold(s, id, next_temp == Temperature::Cold)?;
                    if next_temp == Temperature::Cold {
                        let deleted = s.core().execute(
                            "DELETE FROM lane1_vectors WHERE object_internal_id=?1",
                            [id],
                        )?;
                        if deleted > 0 {
                            report.vectors_released.push(id);
                        }
                    }
                    if heat != item.obj.heat || prev_temp != next_temp {
                        report.heat_changes.push(HeatChange {
                            internal_id: id,
                            previous_heat: item.obj.heat,
                            heat,
                            previous: prev_temp,
                            current: next_temp,
                        });
                    }
                }
            }
            Ok(report)
        })
    }

    fn access_memory(
        &mut self,
        scope: &RecallScope,
        id: i64,
        now_ms: i64,
        policy: &RecallPolicy,
    ) -> Result<AccessOutcome> {
        self.access_memory_in_session(scope, id, "", now_ms, policy)
    }

    fn access_memory_in_session(
        &mut self,
        scope: &RecallScope,
        id: i64,
        session_id: &str,
        now_ms: i64,
        policy: &RecallPolicy,
    ) -> Result<AccessOutcome> {
        check_time(now_ms)?;
        access_inner(self, scope, id, session_id, policy, None)
    }

    fn compute_emotion(
        &self,
        scope: &RecallScope,
        source_id: Option<i64>,
        now_ms: i64,
        policy: &RecallPolicy,
    ) -> Result<EmotionState> {
        check_time(now_ms)?;
        let now_ms = self.now_ms();
        check_time(now_ms)?;
        policy.validate()?;
        scope.validate()?;
        gate(self)?;
        let exists = table_exists(self.core())?;
        let all = active_emotions(self, scope, exists, now_ms, policy)?;
        Ok(match source_id {
            Some(id) => memory_emotion(&all, id),
            None => aggregate(all.iter()),
        })
    }

    fn recall_extended(
        &self,
        query: &ExtendedRecallQuery,
        now_ms: i64,
        policy: &RecallPolicy,
    ) -> Result<Vec<ExtendedRecallHit>> {
        check_time(now_ms)?;
        let now_ms = self.now_ms();
        check_time(now_ms)?;
        policy.validate()?;
        query.scope.validate()?;
        gate(self)?;
        if !query.min_similarity.is_finite() || !(-1.0..=1.0).contains(&query.min_similarity) {
            return Err(invalid("min_similarity must be within [-1, 1]"));
        }
        let text = query
            .text
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .unwrap_or("");
        let unified_query_vec = match &query.unified_query_vector {
            Some(v) if query.vector.is_none() && !v.is_empty() => {
                let norm: f64 = v.iter().map(|&x| (x as f64) * (x as f64)).sum::<f64>().sqrt();
                if norm.is_finite() && norm > 1e-12 {
                    Some(v.iter().map(|&x| (x as f64) / norm).collect::<Vec<f64>>())
                } else {
                    None
                }
            }
            _ => None,
        };
        let query_vector = if let Some(v) = &query.vector {
            validate_space(&v.space)?;
            Some(normalize_vector(&v.values)?)
        } else if !text.is_empty() {
            Some(offline_text_vector(text))
        } else {
            None
        };
        let lower_text = text.to_lowercase();
        let query_emotion = query
            .emotion
            .as_deref()
            .map(|e| e.trim().to_lowercase())
            .filter(|e| !e.is_empty());
        let exists = table_exists(self.core())?;
        let emotions = active_emotions(self, &query.scope, exists, now_ms, policy)?;
        let mut hits = Vec::new();

        for item in candidates(self, &query.scope)? {
            if crate::st_semantic_guard::pending_st_semantic_review(self,item.obj.internal_id,None)?{continue}
            let obj = &item.obj;
            let id = obj.internal_id;
            if expired(self, exists, obj, now_ms, policy)? {
                continue;
            }
            // #160：6 轮冷却（常驻记忆除外）。
            if item.layer != MemoryLayer::Permanent {
                if let Some(&turns_ago) = query.recent_turn_hits.get(&id) {
                    if turns_ago < policy.cooldown_turns {
                        continue;
                    }
                }
            }
            let body = obj.body.as_deref().unwrap_or("");
            let e = memory_emotion(&emotions, id);
            let importance = read_importance(self, exists, id)?;
            let (heat, temp) = if item.layer == MemoryLayer::LongTerm {
                match thermal_snapshot(self, obj, now_ms, policy)? {
                    Some((heat,temp)) => (heat, Some(temp)),
                    None => (0.0, Some(Temperature::Unknown)),
                }
            } else if item.layer == MemoryLayer::ShortTerm && !verified_heat(self, obj)? {
                (0.0, None)
            } else {
                (projected_heat(self, exists, obj, now_ms, policy, false)?, None)
            };
            if item.layer == MemoryLayer::LongTerm && temp != Some(Temperature::Hot) && !query.include_cold {
                continue;
            }
            let permanent = item.layer == MemoryLayer::Permanent;
            let mut similarity = 0.0;
            let mut eligible = true;
            let exact = query.vector.is_none()
                && !lower_text.is_empty()
                && body.to_lowercase().contains(&lower_text);

            if let Some(q) = &query_vector {
                eligible = false;
                if let Some(custom) = &query.vector {
                    // #160：自定义统一向量仅检索长期热记忆和正式情景。
                    if temp == Some(Temperature::Hot)
                        || (item.layer == MemoryLayer::Episodic && is_formal_episode(self,id,&item.member)?)
                    {
                        if let Some(v) = saved_vector(self, exists, obj, &custom.space)? {
                            if v.len() != q.len() {
                                return Err(invalid(
                                    "query dimension mismatch within custom vector space",
                                ));
                            }
                            similarity = dot(q, &v);
                            eligible = similarity >= query.min_similarity;
                        }
                    }
                } else {
                    let v = offline_text_vector(body);
                    let mut lexical_sim = 0.0;
                    if v.iter().any(|x| *x != 0.0) && q.iter().any(|x| *x != 0.0) {
                        lexical_sim = dot(q, &v);
                    }
                    let mut semantic_sim = 0.0;
                    if let Some(uq) = &unified_query_vec {
                        if temp == Some(Temperature::Hot)
                            || (item.layer == MemoryLayer::Episodic
                                && is_formal_episode(self, id, &item.member)?)
                        {
                            if let Some(uv) =
                                crate::lane1_vector_model::query_unified_vector(self, id)?
                            {
                                if uv.len() == uq.len() {
                                    let uv64: Vec<f64> = uv.into_iter().map(f64::from).collect();
                                    let uv_norm = uv64.iter().map(|x| x * x).sum::<f64>().sqrt();
                                    if uv_norm.is_finite() && uv_norm > 1e-12 {
                                        let cos: f64 = uq
                                            .iter()
                                            .zip(uv64.iter())
                                            .map(|(a, b)| a * (b / uv_norm))
                                            .sum();
                                        if cos.is_finite() {
                                            semantic_sim = cos;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    similarity = semantic_sim.max(lexical_sim);
                    eligible = exact || (similarity > 0.0 && similarity >= query.min_similarity);
                }
            }
            // #160：情绪不能突破相关性门槛。显式统一 ONNX 语义检索时不把无关永久层强行塞进结果。
            let semantic_mode = unified_query_vec.is_some();
            if !eligible && (!permanent || semantic_mode) {
                continue;
            }
            let heat_score = if heat.is_finite() && heat > 0.0 {
                heat / (heat + 1.0)
            } else {
                0.0
            };
            let emotion_score = match &query_emotion {
                Some(label) => e.labels.get(label).copied().unwrap_or(0.0),
                None => e.intensity,
            };
            let score = if query_vector.is_some() {
                similarity
                    + if exact { 0.25 } else { 0.0 }
                    + policy.heat_ranking_weight * heat_score
                    + policy.emotion_ranking_weight * emotion_score
            } else {
                policy.heat_ranking_weight * heat_score
                    + policy.emotion_ranking_weight * emotion_score
            };
            hits.push(ExtendedRecallHit {
                hit: RecallHit {
                    internal_id: id,
                    display_id: obj.display_id.clone(),
                    layer: item.layer,
                    temperature: temp,
                    body: body.to_string(),
                    heat,
                    member: item.member,
                    workspace: item.workspace,
                },
                similarity,
                score,
                importance,
                expires_at_ms: expiry(self, exists, obj, policy)?.map(|x| x.0),
                emotion: e,
            });
        }
        let semantic_mode = unified_query_vec.is_some();
        hits.sort_by(|a, b| {
            if semantic_mode {
                b.score
                    .total_cmp(&a.score)
                    .then(a.hit.internal_id.cmp(&b.hit.internal_id))
            } else {
                let ap = a.hit.layer != MemoryLayer::Permanent;
                let bp = b.hit.layer != MemoryLayer::Permanent;
                ap.cmp(&bp)
                    .then(b.score.total_cmp(&a.score))
                    .then(a.hit.internal_id.cmp(&b.hit.internal_id))
            }
        });

        let item_limit = if semantic_mode {
            query.limit.clamp(1, 20)
        } else {
            query.limit.min(policy.max_recall_items)
        };
        let char_budget = query.max_chars.unwrap_or(policy.max_recall_chars);
        let mut used_chars = query.frame_overhead_chars;
        let mut bounded = Vec::new();
        for mut hit in hits {
            if bounded.len() >= item_limit {
                break;
            }
            let overhead = hit.hit.display_id.chars().count() + 4;
            let body_chars = hit.hit.body.chars().count();
            let entry_chars = overhead + body_chars;
            if char_budget > 0 && used_chars + entry_chars > char_budget {
                if semantic_mode {
                    let per_item_cap = (char_budget / item_limit.max(1)).clamp(160, 600);
                    let remaining = char_budget.saturating_sub(used_chars + overhead);
                    let allow = remaining.min(per_item_cap);
                    if allow >= 48 {
                        let truncated: String = hit.hit.body.chars().take(allow.saturating_sub(1)).collect();
                        hit.hit.body = format!("{truncated}…");
                        used_chars += overhead + hit.hit.body.chars().count();
                        bounded.push(hit);
                    }
                }
                continue;
            }
            used_chars += entry_chars;
            bounded.push(hit);
        }
        Ok(bounded)
    }
}

pub(crate) struct ExpansionKey<'a> {
    pub recall_id: &'a str,
    pub turn_key: &'a str,
    pub legacy_expanded: bool,
}

pub(crate) fn expansion_expired(
    s: &MemoryStore,
    obj: &crate::ContentObject,
    now: i64,
    policy: &RecallPolicy,
) -> Result<bool> {
    expired(s, table_exists(s.core())?, obj, now, policy)
}

pub(crate) fn access_for_expansion(
    s: &mut MemoryStore,
    scope: &RecallScope,
    id: i64,
    policy: &RecallPolicy,
    expansion: &ExpansionKey<'_>,
) -> Result<AccessOutcome> {
    access_inner(s, scope, id, "", policy, Some(expansion))
}

fn access_inner(
    s: &mut MemoryStore,
    scope: &RecallScope,
    id: i64,
    session_id: &str,
    policy: &RecallPolicy,
    expansion: Option<&ExpansionKey<'_>>,
) -> Result<AccessOutcome> {
        policy.validate()?;
        atomic(s, |s| {
            let now_ms = s.now_ms();
            check_time(now_ms)?;
            let item = require_object(s, scope, id)?;
            if now_ms < item.obj.created_at_ms {
                return Err(MemoryError::Conflict(
                    "timestamp precedes memory creation".into(),
                ));
            }
            if expired(s, true, &item.obj, now_ms, policy)? {
                return Err(MemoryError::Conflict(
                    "short-term memory has already expired".into(),
                ));
            }
            if let Some(e) = expansion {
                let found: Option<i64> = s.core().query_row(
                    "SELECT 1 FROM recall_expansion_ledger
                     WHERE object_internal_id=?1 AND (recall_id=?2 OR turn_key=?3)",
                    params![id, e.recall_id, e.turn_key], |r| r.get(0),
                ).optional()?;
                if found.is_some() || e.legacy_expanded {
                    let heat = projected_heat(s, true, &item.obj, now_ms, policy, true)?;
                    if found.is_none() {
                        s.core().execute(
                            "INSERT INTO recall_expansion_ledger
                             (recall_id,object_internal_id,turn_key,expanded_at_ms,heated,heat)
                             VALUES (?1,?2,?3,?4,0,?5)",
                            params![e.recall_id,id,e.turn_key,now_ms,heat],
                        )?;
                    }
                    return Ok(AccessOutcome {
                        internal_id: id,
                        heat,
                        temperature: None,
                        expires_at_ms: expiry(s, true, &item.obj, policy)?.map(|x| x.0),
                        deduped_in_session: true,
                    });
                }
            }

            // #160：同会话 30 分钟重复保护。
            let mut deduped = false;
            if !session_id.trim().is_empty() && policy.same_session_dedup_ms > 0 {
                let last: Option<i64> = s
                    .core()
                    .query_row(
                        "SELECT last_access_ms FROM lane1_session_access
                         WHERE object_internal_id=?1 AND session_id=?2",
                        params![id, session_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(prev_ms) = last {
                    if now_ms >= prev_ms && now_ms.saturating_sub(prev_ms) < policy.same_session_dedup_ms {
                        deduped = true;
                    }
                }
            }

            let mut heat = item.obj.heat;
            let mut out_temp = None;
            let heat_known = if item.layer == MemoryLayer::LongTerm {
                thermal_snapshot(s, &item.obj, now_ms, policy)?.is_some()
            } else {
                verified_heat(s, &item.obj)?
            };
            if item.layer == MemoryLayer::LongTerm && !heat_known {
                out_temp = Some(Temperature::Unknown);
                heat = 0.0;
            }
            if matches!(item.layer, MemoryLayer::LongTerm | MemoryLayer::ShortTerm) && heat_known {
                heat = projected_heat(s, true, &item.obj, now_ms, policy, true)?;
                if !deduped && heat < policy.max_heat {
                    // #160：情绪不主导保留或放大加热。
                    heat = (heat + policy.access_heat_boost).min(policy.max_heat);
                }
                let track = heat_track(s, true, id)?;
                save_heat(s, id, now_ms, heat, track, !deduped)?;
                if item.layer == MemoryLayer::ShortTerm {
                    sync_fresh_st_eligibility(s,id,heat / policy.max_heat < policy.short_term_consolidation_threshold,now_ms)?;
                }
                if item.layer == MemoryLayer::LongTerm {
                    let importance = read_importance(s, true, id)?;
                    let was_cold = read_is_cold(s, true, id)?;
                    let next_temp = effective_temperature(importance, heat, was_cold, policy);
                    write_is_cold(s, id, next_temp == Temperature::Cold)?;
                    out_temp = Some(next_temp);
                }
            }
            if !session_id.trim().is_empty() && !deduped {
                s.core().execute(
                    "INSERT INTO lane1_session_access(object_internal_id, session_id, last_access_ms)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(object_internal_id, session_id) DO UPDATE SET last_access_ms=excluded.last_access_ms",
                    params![id, session_id, now_ms],
                )?;
            }
            s.core().execute(
                "INSERT INTO read_log(object_internal_id, read_at_ms, reader) VALUES (?1,?2,?3)",
                params![id, now_ms, scope.member],
            )?;
            if let Some(e) = expansion {
                s.core().execute(
                    "INSERT INTO recall_expansion_ledger
                     (recall_id,object_internal_id,turn_key,expanded_at_ms,heated,heat)
                     VALUES (?1,?2,?3,?4,?5,?6)",
                    params![e.recall_id,id,e.turn_key,now_ms,(!deduped && heat_known && matches!(item.layer, MemoryLayer::LongTerm | MemoryLayer::ShortTerm)) as i64,heat],
                )?;
            }
            Ok(AccessOutcome {
                internal_id: id,
                heat,
                temperature: out_temp,
                expires_at_ms: expiry(s, true, &item.obj, policy)?.map(|x| x.0),
                deduped_in_session: deduped,
            })
        })
}
