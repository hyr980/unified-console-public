//! 第三阶段（合成范围）：常驻、短期、长期冷热、情景、主题事件、情绪记录与召回。
//!
//! 只在隔离合成目录中工作，不接入日用宿主、HTTP/MCP/前端，不做真实迁移。
//! 规则：
//! - 层级由对象前缀决定：PM 常驻、ST 短期、LT 长期；情景 EP、事件 EV、主题 TP 单独登记。
//! - 热度变化不产生正文版本（沿用第一阶段 set_heat）。
//! - 长期记忆按热度阈值分为 hot / cold；召回默认不含 cold，显式 include_cold 才返回。
//! - 召回排除已删除、已彻底遗忘、敏感读取封锁时 fail closed。
//! - 原话只作为证据引用返回 capture_mode 与 origin；raw 原话不被重新提炼，machine_injection 不标为 user。

use std::path::PathBuf;

use rusqlite::Connection;

use crate::alloc::Prefix;
use crate::error::{MemoryError, Result};
use crate::schema::configure;
use crate::store::MemoryStore;

pub const EMOTION_DB_FILE: &str = "emotion.db";
/// R2 迟滞回热阈值（所有温度判断由 recall_ext 负责）。


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryLayer {
    Permanent,
    ShortTerm,
    LongTerm,
    Episodic,
    Event,
    Topic,
}

impl MemoryLayer {
    pub fn as_str(self) -> &'static str {
        match self {
            MemoryLayer::Permanent => "permanent",
            MemoryLayer::ShortTerm => "short_term",
            MemoryLayer::LongTerm => "long_term",
            MemoryLayer::Episodic => "episodic",
            MemoryLayer::Event => "event",
            MemoryLayer::Topic => "topic",
        }
    }

    pub fn from_prefix(prefix: Prefix) -> Option<Self> {
        match prefix {
            Prefix::Pm => Some(MemoryLayer::Permanent),
            Prefix::St => Some(MemoryLayer::ShortTerm),
            Prefix::Lt => Some(MemoryLayer::LongTerm),
            Prefix::Ep => Some(MemoryLayer::Episodic),
            Prefix::Ev => Some(MemoryLayer::Event),
            Prefix::Tp => Some(MemoryLayer::Topic),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Temperature {
    Hot,
    Cold,
    Unknown,
}

impl Temperature {
    pub fn as_str(self) -> &'static str {
        match self {
            Temperature::Hot => "hot",
            Temperature::Cold => "cold",
            Temperature::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RecallHit {
    pub internal_id: i64,
    pub display_id: String,
    pub layer: MemoryLayer,
    pub temperature: Option<Temperature>,
    pub body: String,
    pub heat: f64,
    pub member: String,
    pub workspace: String,
}

#[derive(Debug, Clone)]
pub struct RecallQuery {
    pub member: String,
    pub workspace: Option<String>,
    pub text: Option<String>,
    pub include_cold: bool,
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EmotionRecord {
    pub member: String,
    pub label: String,
    pub intensity: f64,
    pub source_internal_id: Option<i64>,
    pub recorded_at_ms: i64,
}

fn emotion_db_path(store: &MemoryStore) -> PathBuf {
    store.root().join(crate::EMOTION_DIR).join(EMOTION_DB_FILE)
}

fn open_emotion(store: &MemoryStore) -> Result<Connection> {
    let conn = Connection::open(emotion_db_path(store))?;
    configure(&conn)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS emotion_records (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            member TEXT NOT NULL,
            label TEXT NOT NULL,
            intensity REAL NOT NULL,
            source_internal_id INTEGER,
            recorded_at_ms INTEGER NOT NULL
        );",
    )?;
    Ok(conn)
}

impl MemoryStore {
    /// 登记对象所属成员/工作区。层级由前缀决定，不改变正文与版本。
    pub fn register_layer_scope(
        &mut self,
        internal_id: i64,
        member: &str,
        workspace: &str,
    ) -> Result<MemoryLayer> {
        self.ensure_no_business_tx("register_layer_scope")?;
        let obj = self
            .get_object(internal_id)?
            .ok_or_else(|| MemoryError::NotFound(format!("object {internal_id}")))?;
        let layer = MemoryLayer::from_prefix(obj.prefix).ok_or_else(|| {
            MemoryError::InvalidArgument(format!(
                "prefix {} is not a memory layer",
                obj.prefix.as_str()
            ))
        })?;
        self.core.execute(
            "INSERT INTO memory_layer_scope (object_internal_id, layer, member, workspace, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(object_internal_id) DO UPDATE SET
                layer = excluded.layer, member = excluded.member,
                workspace = excluded.workspace, updated_at_ms = excluded.updated_at_ms",
            rusqlite::params![internal_id, layer.as_str(), member, workspace, self.now_ms()],
        )?;
        Ok(layer)
    }

    /// 长期记忆冷热：非长期对象返回 None。
    pub fn long_term_temperature(&self, internal_id: i64) -> Result<Option<Temperature>> {
        let Some(obj) = self.get_object(internal_id)? else {
            return Ok(None);
        };
        if obj.prefix != Prefix::Lt {
            return Ok(None);
        }
        if obj.deleted || obj.forgotten || self.is_forgotten(internal_id)? {
            return Ok(None);
        }
        Ok(Some(crate::recall_ext::thermal_snapshot(
            self, &obj, self.now_ms(), &crate::recall_ext::RecallPolicy::default(),
        )?.map_or(Temperature::Unknown, |(_, temperature)| temperature)))
    }

    /// 情景记忆关联原话证据（只引用，不提炼）。
    pub fn link_episode_evidence(
        &mut self,
        episode_internal_id: i64,
        transcript_internal_id: i64,
    ) -> Result<()> {
        self.ensure_no_business_tx("link_episode_evidence")?;
        let ep = self
            .get_object(episode_internal_id)?
            .ok_or_else(|| MemoryError::NotFound(format!("object {episode_internal_id}")))?;
        if ep.prefix != Prefix::Ep {
            return Err(MemoryError::InvalidArgument(
                "episode evidence must be attached to an EP object".into(),
            ));
        }
        if self.get_transcript(transcript_internal_id)?.is_none() {
            return Err(MemoryError::NotFound(format!(
                "transcript {transcript_internal_id}"
            )));
        }
        self.core.execute(
            "INSERT OR IGNORE INTO episodic_evidence (episode_internal_id, transcript_internal_id, linked_at_ms)
             VALUES (?1, ?2, ?3)",
            rusqlite::params![episode_internal_id, transcript_internal_id, self.now_ms()],
        )?;
        Ok(())
    }

    /// 情景证据：返回 (transcript_internal_id, capture_mode, origin)，不返回提炼结果。
    pub fn episode_evidence(
        &self,
        episode_internal_id: i64,
    ) -> Result<Vec<(i64, String, Option<String>)>> {
        self.ensure_content_reads_allowed()?;
        let mut stmt = self.core.prepare(
            "SELECT transcript_internal_id FROM episodic_evidence
             WHERE episode_internal_id = ?1 ORDER BY transcript_internal_id",
        )?;
        let ids = stmt
            .query_map([episode_internal_id], |r| r.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut out = Vec::new();
        for id in ids {
            if let Some(t) = self.get_transcript(id)? {
                if t.forgotten {
                    continue;
                }
                out.push((
                    id,
                    t.capture_mode.as_str().to_string(),
                    t.origin.map(|o| o.as_str().to_string()),
                ));
            }
        }
        Ok(out)
    }

    /// 主题事件：把 EV 事件挂到 TP 主题下。
    pub fn attach_event_to_topic(
        &mut self,
        event_internal_id: i64,
        topic_internal_id: i64,
    ) -> Result<()> {
        self.ensure_no_business_tx("attach_event_to_topic")?;
        let ev = self
            .get_object(event_internal_id)?
            .ok_or_else(|| MemoryError::NotFound(format!("object {event_internal_id}")))?;
        let tp = self
            .get_object(topic_internal_id)?
            .ok_or_else(|| MemoryError::NotFound(format!("object {topic_internal_id}")))?;
        if ev.prefix != Prefix::Ev || tp.prefix != Prefix::Tp {
            return Err(MemoryError::InvalidArgument(
                "attach_event_to_topic requires an EV event and a TP topic".into(),
            ));
        }
        self.core.execute(
            "INSERT INTO topic_event_links (event_internal_id, topic_internal_id, linked_at_ms)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(event_internal_id) DO UPDATE SET topic_internal_id = excluded.topic_internal_id,
                linked_at_ms = excluded.linked_at_ms",
            rusqlite::params![event_internal_id, topic_internal_id, self.now_ms()],
        )?;
        Ok(())
    }

    pub fn topic_events(&self, topic_internal_id: i64) -> Result<Vec<i64>> {
        let mut stmt = self.core.prepare(
            "SELECT event_internal_id FROM topic_event_links WHERE topic_internal_id = ?1 ORDER BY event_internal_id",
        )?;
        let ids = stmt
            .query_map([topic_internal_id], |r| r.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(ids)
    }

    /// 情绪记录写入独立 emotion/ 目录下的 emotion.db。
    pub fn record_emotion(
        &mut self,
        member: &str,
        label: &str,
        intensity: f64,
        source_internal_id: Option<i64>,
    ) -> Result<()> {
        self.ensure_no_business_tx("record_emotion")?;
        if member.trim().is_empty() || label.trim().is_empty() {
            return Err(MemoryError::InvalidArgument(
                "emotion record requires member and label".into(),
            ));
        }
        if !(0.0..=1.0).contains(&intensity) {
            return Err(MemoryError::InvalidArgument(
                "emotion intensity must be within [0, 1]".into(),
            ));
        }
        if let Some(id) = source_internal_id {
            if self.is_forgotten(id)? || self.is_forgotten_in_anchor(id)? {
                return Err(MemoryError::Forbidden(format!(
                    "source {id} was permanently forgotten"
                )));
            }
        }
        let conn = open_emotion(self)?;
        conn.execute(
            "INSERT INTO emotion_records (member, label, intensity, source_internal_id, recorded_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![member, label, intensity, source_internal_id, self.now_ms()],
        )?;
        Ok(())
    }

    pub fn list_emotions(&self, member: &str) -> Result<Vec<EmotionRecord>> {
        let conn = open_emotion(self)?;
        let mut stmt = conn.prepare(
            "SELECT member, label, intensity, source_internal_id, recorded_at_ms
             FROM emotion_records WHERE member = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([member], |r| {
            Ok(EmotionRecord {
                member: r.get(0)?,
                label: r.get(1)?,
                intensity: r.get(2)?,
                source_internal_id: r.get(3)?,
                recorded_at_ms: r.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            let rec = r?;
            if let Some(id) = rec.source_internal_id {
                if self.is_forgotten(id)? || self.is_forgotten_in_anchor(id)? {
                    continue;
                }
            }
            out.push(rec);
        }
        Ok(out)
    }


fn object_archived_for_ordinary_read(store: &MemoryStore, id: i64) -> Result<bool> {
    let exists: bool = store.core().query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='lane1_object_archive_state')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(false);
    }
    let archived: bool = store.core().query_row(
        "SELECT EXISTS(SELECT 1 FROM lane1_object_archive_state WHERE object_internal_id=?1 AND archived<>0)",
        [id],
        |r| r.get(0),
    )?;
    Ok(archived)
}

    /// 合成召回：常驻优先，其次短期、长期 hot、情景、主题事件；cold 长期仅在 include_cold 时返回。
    pub fn recall(&self, query: &RecallQuery) -> Result<Vec<RecallHit>> {
        self.ensure_content_reads_allowed()?;
        let tombstones = self.load_anchor_tombstone_ids()?;
        let mut stmt = self.core.prepare(
            "SELECT o.internal_id, o.display_id, o.prefix, o.body, o.heat, s.layer, s.member, s.workspace
             FROM memory_layer_scope s
             JOIN content_objects o ON o.internal_id = s.object_internal_id
             WHERE (s.member = ?1 OR s.member='shared') AND o.deleted = 0 AND o.forgotten = 0 AND o.body IS NOT NULL
             ORDER BY o.internal_id",
        )?;
        let rows = stmt.query_map([&query.member], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, f64>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
            ))
        })?;
        let mut hits = Vec::new();
        for row in rows {
            let (id, display, prefix, body, heat, _layer, member, workspace) = row?;
            if tombstones.contains(&id) || crate::st_semantic_guard::pending_st_semantic_review(self,id,None)? {
                continue;
            }
            if Self::object_archived_for_ordinary_read(self, id)? {
                continue;
            }
            if member=="shared" {
                let Some(ws)=&query.workspace else{continue};
                if !crate::recall_service_scope::shared_visible(self,id,&crate::recall_service_scope::ServiceScope{
                    member:query.member.clone(),workspace:ws.clone()})? {continue}
            } else if prefix=="PM" && workspace.is_empty() {
                if !crate::recall_service_scope::member_global_visible(self,id,&crate::recall_service_scope::ServiceScope{
                    member:query.member.clone(),workspace:query.workspace.clone().unwrap_or_default()})? {continue}
            } else if let Some(ws) = &query.workspace {
                if !self.p4_scope_matches(&member, ws, &workspace)? {
                    continue;
                }
            } else if !self.p4_item_workspace_allowed(&member, &workspace)? {
                continue;
            }
            let Some(layer) = Prefix::parse(&prefix).ok().and_then(MemoryLayer::from_prefix) else {
                continue;
            };
            let (temperature, heat) = if layer == MemoryLayer::LongTerm {
                let Some(obj) = self.get_object(id)? else { continue; };
                match crate::recall_ext::thermal_snapshot(
                    self, &obj, self.now_ms(), &crate::recall_ext::RecallPolicy::default(),
                )? {
                    Some((projected, temperature)) => (Some(temperature), projected),
                    None => (Some(Temperature::Unknown), 0.0),
                }
            } else if layer == MemoryLayer::ShortTerm {
                let Some(obj) = self.get_object(id)? else { continue; };
                let heat = crate::recall_ext::short_term_heat_snapshot(
                    self,&obj,self.now_ms(),&crate::recall_ext::RecallPolicy::default(),
                )?.unwrap_or(0.0);
                (None,heat)
            } else {
                (None, heat)
            };
            if layer == MemoryLayer::LongTerm
                && temperature != Some(Temperature::Hot)
                && !query.include_cold
            {
                continue;
            }
            let always = layer == MemoryLayer::Permanent;
            if !always {
                if let Some(text) = &query.text {
                    if !text.is_empty() && !body.contains(text.as_str()) {
                        continue;
                    }
                }
            }
            hits.push(RecallHit {
                internal_id: id,
                display_id: display,
                layer,
                temperature,
                body,
                heat,
                member,
                workspace,
            });
        }
        let rank = |l: MemoryLayer| match l {
            MemoryLayer::Permanent => 0,
            MemoryLayer::ShortTerm => 1,
            MemoryLayer::LongTerm => 2,
            MemoryLayer::Episodic => 3,
            MemoryLayer::Event => 4,
            MemoryLayer::Topic => 5,
        };
        hits.sort_by(|a, b| {
            rank(a.layer)
                .cmp(&rank(b.layer))
                .then(b.heat.partial_cmp(&a.heat).unwrap_or(std::cmp::Ordering::Equal))
                .then(a.internal_id.cmp(&b.internal_id))
        });
        hits.truncate(query.limit.max(1));
        Ok(hits)
    }
}
