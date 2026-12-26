//! Lightweight event anchors (`event_anchors`), cross-layer pointers (`event_links`),
//! and personal episodic memory (`episodic_items` / `episodic_vectors`).
//!
//! Design notes:
//! - Event anchors store sparse metadata and 2-4 high-discriminability cues only.
//! - Dormancy transitions reuse `lifecycle::effective_hours_between` and `decayed_pct`
//!   (no hardcoded calendar-day cutoff).
//! - Orphan `event_links` cleanup checks `mem.db` (`items` / `episodic_items`) and,
//!   when available, `transcript.db` (`transcript_messages`).
//! - `scope = 'shared'` anchors never accept private/emotional cues or direct links
//!   to personal episodic items; `personal -> shared` parent links are strictly one-way.
//! - `visibility = 'private_only'` episodic items are never returned to another viewer,
//!   even when `include_others = true`.

use crate::lifecycle::{self, LifecycleCfg};
use crate::pool;
use rand::Rng;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Private or emotional cue tokens forbidden inside `scope = 'shared'` event anchors.
const SHARED_FORBIDDEN_TERMS: &[&str] = &[
    "情绪",
    "心情",
    "难过",
    "伤心",
    "焦虑",
    "抑郁",
    "生气",
    "委屈",
    "崩溃",
    "想哭",
    "害怕",
    "孤独",
    "心累",
    "告白",
    "表白",
    "暗恋",
    "分手",
    "感情",
    "私密",
    "秘密",
    "隐私",
    "emo",
    "emotion",
    "emotional",
    "feeling",
    "anxious",
    "anxiety",
    "depressed",
    "sad",
    "angry",
    "lonely",
    "secret",
    "private",
    "intimate",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EventAnchor {
    pub id: String,
    pub title: String,
    pub scope: String,
    pub owner_agent_id: String,
    pub workspace_key: String,
    pub parent_event_id: Option<String>,
    pub cues: Vec<String>,
    pub heat_pct: f64,
    pub last_active_at: i64,
    pub first_ts: i64,
    pub last_ts: i64,
    pub status: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EpisodicItem {
    pub id: i64,
    pub owner_agent_id: String,
    pub visibility: String,
    pub workspace_key: String,
    pub event_id: Option<String>,
    pub title: String,
    pub body: String,
    pub cues: Vec<String>,
    pub source_tx_refs: Vec<i64>,
    pub emotion_source: String,
    pub emotion_snapshot: Option<Value>,
    pub status: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone)]
pub struct EventAnchorInput {
    pub id: Option<String>,
    pub title: String,
    pub scope: String,
    pub owner_agent_id: String,
    pub workspace_key: String,
    pub parent_event_id: Option<String>,
    pub cues: Vec<String>,
    pub heat_pct: f64,
    pub event_ts: i64,
}

#[derive(Debug, Clone)]
pub struct EpisodicItemInput {
    pub owner_agent_id: String,
    pub visibility: String,
    pub workspace_key: String,
    pub event_id: Option<String>,
    pub title: String,
    pub body: String,
    pub cues: Vec<String>,
    pub source_tx_refs: Vec<i64>,
    pub emotion_source: String,
    pub emotion_snapshot: Option<Value>,
}

/// Source transcript metadata required for Extract episodic validation.
#[derive(Debug, Clone)]
pub struct TxRefMeta {
    pub workspace_key: String,
    pub role: String,
    pub status: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DormantTickReport {
    pub checked: usize,
    pub transitioned: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrphanLinkReport {
    pub removed_items: usize,
    pub removed_episodics: usize,
    pub removed_transcripts: usize,
    pub skipped_transcripts: bool,
}

impl OrphanLinkReport {
    pub fn total_removed(&self) -> usize {
        self.removed_items + self.removed_episodics + self.removed_transcripts
    }
}

/// Hard validation rule: `scope = 'shared'` event anchors must not carry private or
/// emotional cues in their title or cue list.
pub fn validate_shared_event_cues(title: &str, cues: &[String]) -> Result<(), String> {
    let check_text = |text: &str, field: &str| -> Result<(), String> {
        let lower = text.to_lowercase();
        for term in SHARED_FORBIDDEN_TERMS {
            if lower.contains(term) {
                return Err(format!(
                    "shared 事件锚点禁止包含私密或情绪线索（{field} 命中禁用词 {term:?}）"
                ));
            }
        }
        Ok(())
    };
    check_text(title, "title")?;
    for (i, cue) in cues.iter().enumerate() {
        check_text(cue, &format!("cues[{i}]"))?;
    }
    Ok(())
}

/// Generate a compact, unique event anchor identifier (e.g. `evt_20261223_a1b2c3d4`).
pub fn generate_event_id(now_ms: i64) -> String {
    let dt = chrono::DateTime::from_timestamp_millis(now_ms).unwrap_or_else(chrono::Utc::now);
    let rnd: u32 = rand::thread_rng().gen();
    format!("evt_{}_{rnd:08x}", dt.format("%Y%m%d"))
}

fn parse_json_str_vec(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw).unwrap_or_default()
}

fn parse_json_i64_vec(raw: &str) -> Vec<i64> {
    serde_json::from_str::<Vec<i64>>(raw).unwrap_or_default()
}

fn lookup_event_scope(db: &Connection, event_id: &str) -> Option<String> {
    db.query_row(
        "SELECT scope FROM event_anchors WHERE id = ?",
        params![event_id],
        |r| r.get(0),
    )
    .ok()
}

pub(crate) fn check_anchor(
    db: &Connection, id: &str, scope: &str, owner: &str, workspace: &str,
) -> Result<(), String> {
    let ws = db.query_row(
        "SELECT workspace_key FROM event_anchors WHERE id=? AND scope=? AND owner_agent_id=?
         AND status IN ('active','dormant')",
        params![id, scope, owner], |r| r.get::<_, String>(0),
    ).map_err(|_| "事件不存在、已失效或归属不匹配".to_string())?;
    if pool::norm_workspace(&ws) != pool::norm_workspace(workspace) {
        return Err("事件与目标工作区不匹配".into());
    }
    Ok(())
}

/// Insert or update an event anchor. Updating an existing `dormant` anchor reactivates it
/// back to `active` and refreshes `last_active_at` / `heat_pct`.
///
/// Enforces:
/// - `scope = 'shared'` cannot contain private/emotional cues or set `parent_event_id`.
/// - `scope = 'personal'` requires non-empty `owner_agent_id`; if `parent_event_id` is set,
///   any existing parent anchor must have `scope = 'shared'` (one-way `personal -> shared`).
pub fn upsert_event_anchor(
    db: &Connection,
    input: &EventAnchorInput,
    now_ms: i64,
) -> Result<String, String> {
    let scope = input.scope.trim().to_lowercase();
    if scope != "shared" && scope != "personal" {
        return Err(format!(
            "非法事件作用域 scope={:?}（仅允许 shared / personal）",
            input.scope
        ));
    }
    let title = input.title.trim();
    if title.is_empty() {
        return Err("事件锚点 title 不能为空".to_string());
    }
    let cues: Vec<String> = input
        .cues
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let parent_event_id = input
        .parent_event_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if scope == "shared" {
        validate_shared_event_cues(title, &cues)?;
        if parent_event_id.is_some() {
            return Err(
                "shared 事件锚点不得设置 parentEventId（只允许 personal -> shared 单向关联）"
                    .to_string(),
            );
        }
    } else {
        if input.owner_agent_id.trim().is_empty() {
            return Err("personal 事件锚点必须填写 ownerAgentId".to_string());
        }
        if let Some(pid) = parent_event_id {
            check_anchor(db, pid, "shared", "", &input.workspace_key)?;
        }
    }

    let id = input
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| generate_event_id(now_ms));
    let cues_json = serde_json::to_string(&cues).map_err(|e| e.to_string())?;
    let event_ts = if input.event_ts > 0 {
        input.event_ts
    } else {
        now_ms
    };
    let heat_pct = if input.heat_pct > 0.0 {
        input.heat_pct
    } else {
        60.0
    };
    let owner = if scope == "shared" {
        ""
    } else {
        input.owner_agent_id.trim()
    };

    if lookup_event_scope(db, &id).is_some() {
        check_anchor(db, &id, &scope, owner, &input.workspace_key)?;
    }
    let changed = db.execute(
        "INSERT INTO event_anchors (
            id, title, scope, owner_agent_id, workspace_key, parent_event_id,
            cues_json, heat_pct, last_active_at, first_ts, last_ts, status, created_at, updated_at
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'active', ?, ?)
         ON CONFLICT(id) DO UPDATE SET
            title = excluded.title,
            scope = excluded.scope,
            owner_agent_id = excluded.owner_agent_id,
            workspace_key = CASE WHEN excluded.workspace_key != '' THEN excluded.workspace_key ELSE event_anchors.workspace_key END,
            parent_event_id = COALESCE(excluded.parent_event_id, event_anchors.parent_event_id),
            cues_json = CASE WHEN excluded.cues_json != '[]' THEN excluded.cues_json ELSE event_anchors.cues_json END,
            heat_pct = MAX(event_anchors.heat_pct, excluded.heat_pct),
            last_active_at = MAX(event_anchors.last_active_at, excluded.last_active_at),
            first_ts = MIN(event_anchors.first_ts, excluded.first_ts),
            last_ts = MAX(event_anchors.last_ts, excluded.last_ts),
            status = CASE WHEN event_anchors.status = 'dormant' THEN 'active' ELSE event_anchors.status END,
            updated_at = excluded.updated_at
         WHERE event_anchors.scope = excluded.scope
           AND event_anchors.owner_agent_id = excluded.owner_agent_id
           AND event_anchors.workspace_key = excluded.workspace_key
           AND event_anchors.status IN ('active','dormant')",
        params![
            id,
            title,
            scope,
            owner,
            input.workspace_key.trim(),
            parent_event_id,
            cues_json,
            heat_pct,
            now_ms,
            event_ts,
            event_ts,
            now_ms,
            now_ms
        ],
    )
    .map_err(|e| e.to_string())?;
    if changed != 1 { return Err("事件归属或状态冲突".into()); }
    Ok(id)
}

/// Reactivate a dormant event anchor when new evidence links to it.
pub fn touch_event_active(
    db: &Connection,
    event_id: &str,
    now_ms: i64,
    heat_floor: f64,
) -> rusqlite::Result<usize> {
    db.execute(
        "UPDATE event_anchors
            SET heat_pct = MAX(heat_pct, ?1),
                last_active_at = ?2,
                last_ts = MAX(last_ts, ?2),
                status = CASE WHEN status = 'dormant' THEN 'active' ELSE status END,
                updated_at = ?2
          WHERE id = ?3 AND status IN ('active', 'dormant')",
        params![heat_floor, now_ms, event_id],
    )
}

/// Create a cross-layer pointer in `event_links` (idempotent).
///
/// Hard isolation rule: `target_kind = 'episodic'` must never link directly to a
/// `scope = 'shared'` event anchor (use a `personal` event with `parent_event_id`).
pub fn link_event_target(
    db: &Connection,
    event_id: &str,
    target_kind: &str,
    target_id: &str,
    now_ms: i64,
) -> Result<(), String> {
    if !matches!(target_kind, "item" | "episodic" | "transcript") {
        return Err(format!("非法 target_kind={target_kind:?}"));
    }
    if target_kind == "episodic" {
        let (owner, ws) = db.query_row(
            "SELECT owner_agent_id, workspace_key FROM episodic_items WHERE id=? AND event_id=?",
            params![target_id, event_id], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)),
        ).map_err(|_| "情景目标或事件不匹配".to_string())?;
        check_anchor(db, event_id, "personal", &owner, &ws)?;
    } else if target_kind == "item" {
        let ws = db.query_row("SELECT COALESCE(workspace_key,'') FROM items WHERE id=?",
            params![target_id], |r| r.get::<_,String>(0)).map_err(|e| e.to_string())?;
        check_anchor(db, event_id, "shared", "", &ws)?;
    }
    db.execute(
        "INSERT OR IGNORE INTO event_links (event_id, target_kind, target_id, created_at)
         VALUES (?, ?, ?, ?)",
        params![event_id, target_kind, target_id, now_ms],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Insert a personal episodic item and optionally link it to a `personal` event anchor.
pub fn insert_episodic_item(
    db: &Connection,
    input: &EpisodicItemInput,
    now_ms: i64,
) -> Result<i64, String> {
    let owner = input.owner_agent_id.trim();
    if owner.is_empty() {
        return Err("episodic 条目必须填写 ownerAgentId".to_string());
    }
    let visibility = match input.visibility.trim() {
        "" | "shared_read" => "shared_read",
        "private_only" => "private_only",
        other => {
            return Err(format!(
                "非法 visibility={other:?}（仅允许 shared_read / private_only）"
            ))
        }
    };
    let emotion_source = match input.emotion_source.trim() {
        "" | "none" => "none",
        "recorded" => "recorded",
        "inferred" => "inferred",
        other => {
            return Err(format!(
                "非法 emotionSource={other:?}（仅允许 none / recorded / inferred）"
            ))
        }
    };
    let title = input.title.trim();
    let body = input.body.trim();
    if title.is_empty() || body.is_empty() {
        return Err("episodic 条目的 title 与 body 均不能为空".to_string());
    }
    let ev_id = input
        .event_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(eid) = ev_id {
        check_anchor(db, eid, "personal", owner, &input.workspace_key)?;
    }

    let cues_json = serde_json::to_string(&input.cues).map_err(|e| e.to_string())?;
    let tx_refs_json = serde_json::to_string(&input.source_tx_refs).map_err(|e| e.to_string())?;
    let emo_json = input
        .emotion_snapshot
        .as_ref()
        .filter(|v| !v.is_null())
        .map(Value::to_string);

    db.execute(
        "INSERT INTO episodic_items (
            owner_agent_id, visibility, workspace_key, event_id, title, body,
            cues_json, source_tx_refs_json, emotion_source, emotion_snapshot_json,
            status, created_at, updated_at
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'active', ?, ?)",
        params![
            owner,
            visibility,
            input.workspace_key.trim(),
            ev_id,
            title,
            body,
            cues_json,
            tx_refs_json,
            emotion_source,
            emo_json,
            now_ms,
            now_ms
        ],
    )
    .map_err(|e| e.to_string())?;
    let id = db.last_insert_rowid();
    if let Some(eid) = ev_id {
        link_event_target(db, eid, "episodic", &id.to_string(), now_ms)?;
    }
    Ok(id)
}

/// Insert or update an episodic item's vector in `episodic_vectors`.
/// Preserves any existing `text_hash` when `text_hash` is `None`.
pub fn upsert_episodic_vector(
    db: &Connection,
    episodic_id: i64,
    vec: &[f32],
    text_hash: Option<&str>,
) -> rusqlite::Result<()> {
    let mut blob = Vec::with_capacity(vec.len() * 4);
    for v in vec {
        blob.extend_from_slice(&v.to_le_bytes());
    }
    db.execute(
        "INSERT INTO episodic_vectors (episodic_id, dim, vec, text_hash)
         VALUES (?, ?, ?, ?)
         ON CONFLICT(episodic_id) DO UPDATE SET
             dim = excluded.dim,
             vec = excluded.vec,
             text_hash = COALESCE(excluded.text_hash, episodic_vectors.text_hash)",
        params![episodic_id, vec.len() as i64, blob, text_hash],
    )?;
    Ok(())
}

/// Read an episodic item's `title + body`, encode via BGE when available, and persist
/// the embedding into `episodic_vectors`. Gracefully returns `Ok(false)` when the
/// item is absent or the encoder/model is unavailable.
pub fn try_embed_episodic_item(
    db: &Connection,
    episodic_id: i64,
    repo_root: &std::path::Path,
    models_root: &std::path::Path,
) -> Result<bool, String> {
    let Ok((title, body)) = db.query_row(
        "SELECT title, body FROM episodic_items WHERE id = ? AND status = 'active'",
        params![episodic_id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    ) else {
        return Ok(false);
    };
    let combined = format!("{title} {body}");
    let trimmed = combined.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }
    let vec = match crate::encoder::encode(repo_root, models_root, trimmed) {
        Ok(v) => v,
        Err(_) => return Ok(false),
    };
    let hash = crate::sha256::hash_index_text(trimmed);
    upsert_episodic_vector(db, episodic_id, &vec, Some(&hash)).map_err(|e| e.to_string())?;
    Ok(true)
}

/// Fetch the most recently active event anchors for Extract claims.
pub fn list_active_events_for_extract(
    db: &Connection,
    workspaces: &BTreeSet<String>,
    owners: &BTreeSet<(String, String)>,
    limit: usize,
) -> Vec<EventAnchor> {
    if limit == 0 || workspaces.is_empty() {
        return Vec::new();
    }
    let Ok(mut stmt) = db.prepare(
        "SELECT id, title, scope, owner_agent_id, workspace_key, parent_event_id,
                cues_json, heat_pct, last_active_at, first_ts, last_ts, status,
                created_at, updated_at
           FROM event_anchors
          WHERE status = 'active'
          ORDER BY last_active_at DESC, updated_at DESC, id ASC",
    ) else {
        return Vec::new();
    };
    stmt.query_map([], |r| {
        let cues_raw: String = r.get(6)?;
        Ok(EventAnchor {
            id: r.get(0)?,
            title: r.get(1)?,
            scope: r.get(2)?,
            owner_agent_id: r.get(3)?,
            workspace_key: r.get(4)?,
            parent_event_id: r.get(5)?,
            cues: parse_json_str_vec(&cues_raw),
            heat_pct: r.get(7)?,
            last_active_at: r.get(8)?,
            first_ts: r.get(9)?,
            last_ts: r.get(10)?,
            status: r.get(11)?,
            created_at: r.get(12)?,
            updated_at: r.get(13)?,
        })
    })
    .map(|it| {
        it.flatten()
            .filter(|event| {
                let ws = pool::norm_workspace(&event.workspace_key);
                workspaces.contains(&ws)
                    && match event.scope.as_str() {
                        "shared" => validate_shared_event_cues(&event.title, &event.cues).is_ok(),
                        "personal" => owners.contains(&(ws, event.owner_agent_id.clone())),
                        _ => false,
                    }
            })
            .take(limit)
            .collect()
    })
    .unwrap_or_default()
}

/// Query episodic items obeying the visibility model:
/// - Default: strictly `owner_agent_id == viewer_agent_id`.
/// - Explicit cross-view (`owner_filter = Some(target)` where `target != viewer` or
///   `include_others = true`): permits other owners' items only when
///   `visibility = 'shared_read'`. `private_only` is never returned to another viewer.
pub fn query_episodic_items(
    db: &Connection,
    viewer_agent_id: &str,
    owner_filter: Option<&str>,
    include_others: bool,
    limit: usize,
) -> Vec<EpisodicItem> {
    if limit == 0 {
        return Vec::new();
    }
    let viewer = viewer_agent_id.trim();
    let target = owner_filter.map(str::trim).filter(|s| !s.is_empty());

    let (sql, p1) = if let Some(t) = target {
        if t == viewer {
            (
                "SELECT id, owner_agent_id, visibility, workspace_key, event_id, title, body,
                        cues_json, source_tx_refs_json, emotion_source, emotion_snapshot_json,
                        status, created_at, updated_at
                   FROM episodic_items
                  WHERE status = 'active' AND owner_agent_id = ?1
                  ORDER BY updated_at DESC, id DESC LIMIT ?2",
                t.to_string(),
            )
        } else {
            (
                "SELECT id, owner_agent_id, visibility, workspace_key, event_id, title, body,
                        cues_json, source_tx_refs_json, emotion_source, emotion_snapshot_json,
                        status, created_at, updated_at
                   FROM episodic_items
                  WHERE status = 'active' AND owner_agent_id = ?1 AND visibility = 'shared_read'
                  ORDER BY updated_at DESC, id DESC LIMIT ?2",
                t.to_string(),
            )
        }
    } else if include_others {
        (
            "SELECT id, owner_agent_id, visibility, workspace_key, event_id, title, body,
                    cues_json, source_tx_refs_json, emotion_source, emotion_snapshot_json,
                    status, created_at, updated_at
               FROM episodic_items
              WHERE status = 'active'
                AND (owner_agent_id = ?1 OR visibility = 'shared_read')
              ORDER BY updated_at DESC, id DESC LIMIT ?2",
            viewer.to_string(),
        )
    } else {
        (
            "SELECT id, owner_agent_id, visibility, workspace_key, event_id, title, body,
                    cues_json, source_tx_refs_json, emotion_source, emotion_snapshot_json,
                    status, created_at, updated_at
               FROM episodic_items
              WHERE status = 'active' AND owner_agent_id = ?1
              ORDER BY updated_at DESC, id DESC LIMIT ?2",
            viewer.to_string(),
        )
    };

    let Ok(mut stmt) = db.prepare(sql) else {
        return Vec::new();
    };
    stmt.query_map(params![p1, limit as i64], |r| {
        let cues_raw: String = r.get(7)?;
        let tx_raw: String = r.get(8)?;
        let emo_raw: Option<String> = r.get(10)?;
        Ok(EpisodicItem {
            id: r.get(0)?,
            owner_agent_id: r.get(1)?,
            visibility: r.get(2)?,
            workspace_key: r.get(3)?,
            event_id: if r.get::<_,String>(1)? == viewer { r.get(4)? } else { None },
            title: r.get(5)?,
            body: r.get(6)?,
            cues: parse_json_str_vec(&cues_raw),
            source_tx_refs: parse_json_i64_vec(&tx_raw),
            emotion_source: r.get(9)?,
            emotion_snapshot: emo_raw.and_then(|s| serde_json::from_str(&s).ok()),
            status: r.get(11)?,
            created_at: r.get(12)?,
            updated_at: r.get(13)?,
        })
    })
    .map(|it| it.flatten().collect())
    .unwrap_or_default()
}

/// Trusted local desktop (internal-token admin) query: returns both `shared_read`
/// and `private_only` episodic items, optionally filtered by `owner_filter`.
/// Never expose this path to ordinary agent callers.
pub fn query_episodic_items_admin(
    db: &Connection,
    owner_filter: Option<&str>,
    limit: usize,
) -> Vec<EpisodicItem> {
    if limit == 0 {
        return Vec::new();
    }
    let target = owner_filter.map(str::trim).filter(|s| !s.is_empty());
    let mapper = |r: &rusqlite::Row<'_>| {
        let cues_raw: String = r.get(7)?;
        let tx_raw: String = r.get(8)?;
        let emo_raw: Option<String> = r.get(10)?;
        Ok(EpisodicItem {
            id: r.get(0)?,
            owner_agent_id: r.get(1)?,
            visibility: r.get(2)?,
            workspace_key: r.get(3)?,
            event_id: r.get(4)?,
            title: r.get(5)?,
            body: r.get(6)?,
            cues: parse_json_str_vec(&cues_raw),
            source_tx_refs: parse_json_i64_vec(&tx_raw),
            emotion_source: r.get(9)?,
            emotion_snapshot: emo_raw.and_then(|s| serde_json::from_str(&s).ok()),
            status: r.get(11)?,
            created_at: r.get(12)?,
            updated_at: r.get(13)?,
        })
    };
    if let Some(owner) = target {
        let Ok(mut stmt) = db.prepare(
            "SELECT id, owner_agent_id, visibility, workspace_key, event_id, title, body,
                    cues_json, source_tx_refs_json, emotion_source, emotion_snapshot_json,
                    status, created_at, updated_at
               FROM episodic_items
              WHERE status = 'active' AND owner_agent_id = ?1
              ORDER BY updated_at DESC, id DESC LIMIT ?2",
        ) else {
            return Vec::new();
        };
        stmt.query_map(params![owner, limit as i64], mapper)
            .map(|it| it.flatten().collect())
            .unwrap_or_default()
    } else {
        let Ok(mut stmt) = db.prepare(
            "SELECT id, owner_agent_id, visibility, workspace_key, event_id, title, body,
                    cues_json, source_tx_refs_json, emotion_source, emotion_snapshot_json,
                    status, created_at, updated_at
               FROM episodic_items
              WHERE status = 'active'
              ORDER BY updated_at DESC, id DESC LIMIT ?1",
        ) else {
            return Vec::new();
        };
        stmt.query_map(params![limit as i64], mapper)
            .map(|it| it.flatten().collect())
            .unwrap_or_default()
    }
}

/// Evaluate active `event_anchors` using the existing competitive-tier heat decay and
/// effective active hours (`lifecycle::effective_hours_between`). Transitions anchors
/// whose realtime heat falls below `cfg.sink_pct` to `status = 'dormant'`.
pub fn tick_event_dormancy(
    db: &Connection,
    now_ms: i64,
    cfg: &LifecycleCfg,
) -> DormantTickReport {
    let mut report = DormantTickReport::default();
    let marks = lifecycle::active_hour_marks(db);
    let rows: Vec<(String, f64, i64)> = {
        let Ok(mut stmt) = db.prepare(
            "SELECT id, heat_pct, last_active_at FROM event_anchors WHERE status = 'active'",
        ) else {
            return report;
        };
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map(|it| it.flatten().collect())
            .unwrap_or_default()
    };

    for (id, heat_pct, last_active_at) in rows {
        report.checked += 1;
        let hours = lifecycle::effective_hours_between(&marks, last_active_at, now_ms);
        let realtime_heat = lifecycle::decayed_pct(Some(heat_pct), hours, cfg.half_life_hours);
        if realtime_heat < cfg.sink_pct {
            if let Ok(changed) = db.execute(
                "UPDATE event_anchors SET status = 'dormant', heat_pct = ?1, updated_at = ?2 WHERE id = ?3 AND status = 'active'",
                params![realtime_heat, now_ms, id],
            ) {
                report.transitioned += changed;
            }
        }
    }
    report
}

/// Low-frequency cleanup for orphan `event_links` rows whose target no longer exists
/// or is no longer `active`.
///
/// Checks `items` and `episodic_items` inside `main_db`, and checks `transcript_messages`
/// when `transcript_db` is available (gracefully skipping transcript links if `None`).
pub fn cleanup_orphan_event_links(
    main_db: &Connection,
    transcript_db: Option<&Connection>,
) -> OrphanLinkReport {
    let mut report = OrphanLinkReport::default();

    if let Ok(n) = main_db.execute(
        "DELETE FROM event_links
          WHERE target_kind = 'item'
            AND NOT EXISTS (
                SELECT 1 FROM items i
                 WHERE CAST(i.id AS TEXT) = event_links.target_id
                   AND i.status = 'active'
            )",
        [],
    ) {
        report.removed_items = n;
    }

    if let Ok(n) = main_db.execute(
        "DELETE FROM event_links
          WHERE target_kind = 'episodic'
            AND NOT EXISTS (
                SELECT 1 FROM episodic_items e
                 WHERE CAST(e.id AS TEXT) = event_links.target_id
                   AND e.status = 'active'
            )",
        [],
    ) {
        report.removed_episodics = n;
    }

    match transcript_db {
        None => report.skipped_transcripts = true,
        Some(tdb) => {
            let tx_targets: Vec<String> = {
                let Ok(mut stmt) = main_db.prepare(
                    "SELECT DISTINCT target_id FROM event_links WHERE target_kind = 'transcript'",
                ) else {
                    return report;
                };
                stmt.query_map([], |r| r.get::<_, String>(0))
                    .map(|it| it.flatten().collect())
                    .unwrap_or_default()
            };

            let mut active_ids = BTreeSet::new();
            let mut numeric_ids = Vec::new();
            for tid in &tx_targets {
                if let Ok(n) = tid.parse::<i64>() {
                    numeric_ids.push(n);
                }
            }
            for chunk in numeric_ids.chunks(200) {
                let placeholders = std::iter::repeat("?")
                    .take(chunk.len())
                    .collect::<Vec<_>>()
                    .join(",");
                let sql = format!(
                    "SELECT id FROM transcript_messages WHERE status = 'active' AND id IN ({placeholders})"
                );
                if let Ok(mut stmt) = tdb.prepare(&sql) {
                    let params_vec: Vec<&dyn rusqlite::ToSql> =
                        chunk.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
                    if let Ok(rows) =
                        stmt.query_map(params_vec.as_slice(), |r| r.get::<_, i64>(0))
                    {
                        for id in rows.flatten() {
                            active_ids.insert(id.to_string());
                        }
                    }
                }
            }

            for tid in tx_targets {
                if !active_ids.contains(&tid) {
                    if let Ok(n) = main_db.execute(
                        "DELETE FROM event_links WHERE target_kind = 'transcript' AND target_id = ?",
                        params![tid],
                    ) {
                        report.removed_transcripts += n;
                    }
                }
            }
        }
    }

    report
}

/// Pre-validated Extract `events` / `episodics` payload, ready to commit inside `mem.db`.
#[derive(Debug, Default)]
pub struct ValidatedExtractExtras {
    pub events: Vec<EventAnchorInput>,
    pub episodics: Vec<EpisodicItemInput>,
}

/// Pre-validate optional `events` and `episodics` arrays from `maint_apply` (Extract).
///
/// Rejects the entire batch atomically before any write if:
/// - A `scope = 'shared'` event anchor contains private/emotional cues or sets `parentEventId`.
/// - A `scope = 'personal'` event anchor lacks `ownerAgentId` or points `parentEventId` at a non-shared event.
/// - An `episodic` entry lacks valid `ownerAgentId`, `visibility`, or `workspace`.
/// - An `episodic` entry references a `scope = 'shared'` event anchor directly.
/// - Any `sourceTxRefs` item does not exist in `allowed_tx`, is not `active`, or crosses workspace boundaries.
/// - `emotionSource = 'recorded'` lacks first-party user/event evidence, or `emotionSource = 'none'` includes a snapshot.
pub fn validate_extract_extras(
    main_db: &Connection,
    result: &Value,
    default_workspace: &str,
    allowed_tx: &BTreeMap<i64, TxRefMeta>,
    now_ms: i64,
) -> Result<ValidatedExtractExtras, (String, String)> {
    let mut extras = ValidatedExtractExtras::default();
    let mut batch_event_scopes: BTreeMap<String, String> = BTreeMap::new();

    if let Some(raw_events) = result.get("events") {
        let Some(arr) = raw_events.as_array() else {
            return Err((
                "invalid-result".to_string(),
                "events 必须是数组".to_string(),
            ));
        };
        for (idx, ev) in arr.iter().enumerate() {
            let title = ev
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if title.is_empty() {
                return Err((
                    "invalid-result".to_string(),
                    format!("events[{idx}] title 不能为空"),
                ));
            }
            let scope = ev
                .get("scope")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_lowercase())
                .unwrap_or_else(|| "shared".to_string());
            if scope != "shared" && scope != "personal" {
                return Err((
                    "invalid-result".to_string(),
                    format!("events[{idx}] 非法 scope={scope:?}（仅允许 shared / personal）"),
                ));
            }
            let owner_agent_id = ev
                .get("ownerAgentId")
                .or_else(|| ev.get("owner_agent_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            let parent_event_id = ev
                .get("parentEventId")
                .or_else(|| ev.get("parent_event_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let cues: Vec<String> = ev
                .get("cues")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();

            if scope == "shared" {
                if let Err(msg) = validate_shared_event_cues(title, &cues) {
                    return Err((
                        "shared-event-private-cue".to_string(),
                        format!("events[{idx}] {msg}"),
                    ));
                }
                if parent_event_id.is_some() {
                    return Err((
                        "invalid-event-link".to_string(),
                        format!(
                            "events[{idx}] shared 事件不得设置 parentEventId（只允许 personal -> shared 单向指向）"
                        ),
                    ));
                }
            } else if owner_agent_id.is_empty() {
                return Err((
                    "invalid-result".to_string(),
                    format!("events[{idx}] personal 事件必须填写 ownerAgentId"),
                ));
            }

            let id = ev
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if let Some(ref eid) = id {
                batch_event_scopes.insert(eid.clone(), scope.clone());
            }

            let workspace_key = ev
                .get("workspaceKey")
                .or_else(|| ev.get("workspace"))
                .and_then(Value::as_str)
                .map(pool::norm_workspace)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| pool::norm_workspace(default_workspace));

            extras.events.push(EventAnchorInput {
                id,
                title: title.to_string(),
                scope,
                owner_agent_id,
                workspace_key,
                parent_event_id,
                cues,
                heat_pct: 60.0,
                event_ts: now_ms,
            });
        }

        // Second pass: validate parent_event_id direction against batch + DB.
        for (idx, ev) in extras.events.iter().enumerate() {
            if let Some(ref pid) = ev.parent_event_id {
                let p_scope = batch_event_scopes
                    .get(pid)
                    .cloned()
                    .or_else(|| lookup_event_scope(main_db, pid));
                match p_scope.as_deref() {
                    Some("shared") => {}
                    Some(other) => {
                        return Err((
                            "invalid-event-link".to_string(),
                            format!(
                                "events[{idx}] parentEventId={pid:?} 必须指向 shared 事件（实际 scope={other}）"
                            ),
                        ));
                    }
                    None => {
                        return Err((
                            "invalid-event-link".to_string(),
                            format!("events[{idx}] parentEventId={pid:?} 不存在"),
                        ));
                    }
                }
            }
        }
    }

    if let Some(raw_epi) = result.get("episodics") {
        let Some(arr) = raw_epi.as_array() else {
            return Err((
                "invalid-result".to_string(),
                "episodics 必须是数组".to_string(),
            ));
        };
        for (idx, ep) in arr.iter().enumerate() {
            let owner_agent_id = ep
                .get("ownerAgentId")
                .or_else(|| ep.get("owner_agent_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            if owner_agent_id.is_empty() {
                return Err((
                    "invalid-result".to_string(),
                    format!("episodics[{idx}] ownerAgentId 必填"),
                ));
            }
            let visibility = ep
                .get("visibility")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("shared_read")
                .to_string();
            if visibility != "shared_read" && visibility != "private_only" {
                return Err((
                    "invalid-result".to_string(),
                    format!("episodics[{idx}] 非法 visibility={visibility:?}"),
                ));
            }
            let title = ep
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            let body = ep
                .get("body")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            if title.is_empty() || body.is_empty() {
                return Err((
                    "invalid-result".to_string(),
                    format!("episodics[{idx}] title 与 body 必填"),
                ));
            }
            let workspace_raw = ep
                .get("workspaceKey")
                .or_else(|| ep.get("workspace"))
                .and_then(Value::as_str)
                .map(pool::norm_workspace)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| pool::norm_workspace(default_workspace));
            if workspace_raw.is_empty() || workspace_raw == "未分组工作区" {
                return Err((
                    "invalid-workspace".to_string(),
                    format!("episodics[{idx}] 缺少明确 workspace"),
                ));
            }

            let raw_refs = ep.get("sourceTxRefs").or_else(|| ep.get("source_tx_refs"));
            let mut source_tx_refs = Vec::new();
            let mut has_user_source = false;
            if let Some(val) = raw_refs {
                let Some(ref_arr) = val.as_array() else {
                    return Err((
                        "invalid-result".to_string(),
                        format!("episodics[{idx}] sourceTxRefs 必须是整数数组"),
                    ));
                };
                for r in ref_arr {
                    let Some(tid) = r.as_i64() else {
                        return Err((
                            "invalid-result".to_string(),
                            format!("episodics[{idx}] sourceTxRefs 项必须是整数"),
                        ));
                    };
                    let Some(meta) = allowed_tx.get(&tid) else {
                        return Err((
                            "invalid-result".to_string(),
                            format!("episodics[{idx}] sourceTxRefs 引用了不在本任务候选中的原话 txId={tid}"),
                        ));
                    };
                    if meta.status != "active" {
                        return Err((
                            "stale-transcript".to_string(),
                            format!(
                                "episodics[{idx}] sourceTxRefs 引用了非 active 原话 txId={tid}（status={}）",
                                meta.status
                            ),
                        ));
                    }
                    let tx_ws = pool::norm_workspace(&meta.workspace_key);
                    if tx_ws != workspace_raw {
                        return Err((
                            "invalid-workspace".to_string(),
                            format!(
                                "episodics[{idx}] sourceTxRefs txId={tid} 工作区不匹配（期望 {workspace_raw}，实际 {tx_ws}）"
                            ),
                        ));
                    }
                    if meta.role == "user" {
                        has_user_source = true;
                    }
                    if !source_tx_refs.contains(&tid) {
                        source_tx_refs.push(tid);
                    }
                }
            }

            let cues: Vec<String> = ep
                .get("cues")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();

            let emotion_source = ep
                .get("emotionSource")
                .or_else(|| ep.get("emotion_source"))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("none")
                .to_string();
            if !matches!(emotion_source.as_str(), "none" | "recorded" | "inferred") {
                return Err((
                    "invalid-emotion-source".to_string(),
                    format!("episodics[{idx}] 非法 emotionSource={emotion_source:?}"),
                ));
            }
            let emotion_snapshot = ep
                .get("emotionSnapshot")
                .or_else(|| ep.get("emotion_snapshot"))
                .filter(|v| !v.is_null())
                .cloned();

            match emotion_source.as_str() {
                "none" => {
                    if emotion_snapshot.is_some() {
                        return Err((
                            "invalid-emotion-source".to_string(),
                            format!(
                                "episodics[{idx}] emotionSource=none 时不应携带 emotionSnapshot（请显式标为 recorded 或 inferred）"
                            ),
                        ));
                    }
                }
                "recorded" => {
                    let has_first_party_snapshot = emotion_snapshot
                        .as_ref()
                        .and_then(|v| v.get("reportedBy").or_else(|| v.get("reporter")))
                        .and_then(Value::as_str)
                        .is_some_and(|r| r.trim() == owner_agent_id);
                    if !has_user_source && !has_first_party_snapshot {
                        return Err((
                            "invalid-emotion-source".to_string(),
                            format!(
                                "episodics[{idx}] emotionSource=recorded 必须有当事方报告或真实用户原话证据；第三方推断请使用 inferred"
                            ),
                        ));
                    }
                }
                "inferred" => {}
                _ => unreachable!(),
            }

            let event_id = ep
                .get("eventId")
                .or_else(|| ep.get("event_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if let Some(ref eid) = event_id {
                let ev_scope = batch_event_scopes
                    .get(eid)
                    .cloned()
                    .or_else(|| lookup_event_scope(main_db, eid));
                if ev_scope.as_deref() == Some("shared") {
                    return Err((
                        "shared-event-private-cue".to_string(),
                        format!(
                            "episodics[{idx}] 禁止直接挂载到 shared 事件锚点 ({eid})；请使用 personal 事件并通过 parentEventId 单向指向"
                        ),
                    ));
                }
            }

            extras.episodics.push(EpisodicItemInput {
                owner_agent_id,
                visibility,
                workspace_key: workspace_raw,
                event_id,
                title,
                body,
                cues,
                source_tx_refs,
                emotion_source,
                emotion_snapshot,
            });
        }
    }

    Ok(extras)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::SCHEMA;
    use crate::transcript::TRANSCRIPT_SCHEMA;
    use chrono::TimeZone;

    fn fresh_mem_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn
    }

    #[test]
    fn anchor_identity_is_immutable_and_parent_must_exist_in_same_workspace() {
        let db = fresh_mem_db();
        let mut ev = EventAnchorInput {
            id: Some("shared-1".into()), title: "Project".into(), scope: "shared".into(),
            owner_agent_id: String::new(), workspace_key: "ws".into(), parent_event_id: None,
            cues: vec![], heat_pct: 60.0, event_ts: 1,
        };
        upsert_event_anchor(&db,&ev,1).unwrap();
        ev.scope = "personal".into();
        ev.owner_agent_id = "codex".into();
        assert!(upsert_event_anchor(&db,&ev,2).is_err());
        ev.id = Some("private-1".into());
        ev.parent_event_id = Some("missing".into());
        assert!(upsert_event_anchor(&db,&ev,2).is_err());
        ev.parent_event_id = Some("shared-1".into());
        ev.workspace_key = "elsewhere".into();
        assert!(upsert_event_anchor(&db,&ev,2).is_err());
        ev.workspace_key = "ws".into();
        upsert_event_anchor(&db,&ev,2).unwrap();
        ev.owner_agent_id = "fish".into();
        assert!(upsert_event_anchor(&db,&ev,3).is_err());
        assert!(check_anchor(&db,"private-1","personal","codex","ws").is_ok());
    }

    #[test]
    fn shared_event_rejects_private_and_emotional_cues() {
        assert!(validate_shared_event_cues("模块重构联调", &["接口对齐".into(), "超时修复".into()]).is_ok());
        assert!(validate_shared_event_cues("深夜聊天", &["焦虑".into()]).is_err());
        assert!(validate_shared_event_cues("私密记录", &["配置".into()]).is_err());
        assert!(validate_shared_event_cues("Sync issue", &["feeling".into()]).is_err());
    }

    #[test]
    fn event_dormancy_uses_effective_hours_not_calendar_days() {
        let db = fresh_mem_db();
        let start = chrono::Local
            .with_ymd_and_hms(2026, 1, 1, 0, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        let later = start + 45 * 24 * 3600 * 1000;
        let ev_id = upsert_event_anchor(
            &db,
            &EventAnchorInput {
                id: Some("evt_test_1".into()),
                title: "重构索引层".into(),
                scope: "shared".into(),
                owner_agent_id: String::new(),
                workspace_key: "ws".into(),
                parent_event_id: None,
                cues: vec!["sqlite".into(), "索引".into()],
                heat_pct: 60.0,
                event_ts: start,
            },
            start,
        )
        .unwrap();

        for h in 1..=2 {
            db.execute(
                "INSERT INTO events (ts, type, payload) VALUES (?, 'read', '{}')",
                params![start + h * 3600 * 1000],
            )
            .unwrap();
        }
        let cfg = LifecycleCfg::default();
        let r1 = tick_event_dormancy(&db, later, &cfg);
        assert_eq!(r1.checked, 1);
        assert_eq!(r1.transitioned, 0);

        for h in 3..=120 {
            db.execute(
                "INSERT INTO events (ts, type, payload) VALUES (?, 'read', '{}')",
                params![start + h * 3600 * 1000],
            )
            .unwrap();
        }
        let r2 = tick_event_dormancy(&db, later, &cfg);
        assert_eq!(r2.checked, 1);
        assert_eq!(r2.transitioned, 1);
        let status: String = db
            .query_row("SELECT status FROM event_anchors WHERE id = ?", params![ev_id], |r| r.get(0))
            .unwrap();
        assert_eq!(status, "dormant");

        touch_event_active(&db, &ev_id, later + 1000, 60.0).unwrap();
        let status2: String = db
            .query_row("SELECT status FROM event_anchors WHERE id = ?", params![ev_id], |r| r.get(0))
            .unwrap();
        assert_eq!(status2, "active");
    }

    #[test]
    fn orphan_event_links_cleanup_handles_all_target_kinds() {
        let mdb = fresh_mem_db();
        let tdb = Connection::open_in_memory().unwrap();
        tdb.execute_batch(TRANSCRIPT_SCHEMA).unwrap();

        let now = 1_700_000_000_000i64;
        upsert_event_anchor(
            &mdb,
            &EventAnchorInput {
                id: Some("evt_shared".into()),
                title: "共享任务".into(),
                scope: "shared".into(),
                owner_agent_id: String::new(),
                workspace_key: "ws".into(),
                parent_event_id: None,
                cues: vec!["cleanup".into()],
                heat_pct: 60.0,
                event_ts: now,
            },
            now,
        )
        .unwrap();
        upsert_event_anchor(
            &mdb,
            &EventAnchorInput {
                id: Some("evt_personal".into()),
                title: "个人回忆".into(),
                scope: "personal".into(),
                owner_agent_id: "a1".into(),
                workspace_key: "ws".into(),
                parent_event_id: Some("evt_shared".into()),
                cues: vec!["回忆".into()],
                heat_pct: 60.0,
                event_ts: now,
            },
            now,
        )
        .unwrap();

        mdb.execute(
            "INSERT INTO items (rel, title, category, status, indexed_at, workspace_key) VALUES ('k1','t1','c','active',?,'ws')",
            params![now],
        )
        .unwrap();
        let live_item_id = mdb.last_insert_rowid();
        mdb.execute(
            "INSERT INTO items (rel, title, category, status, indexed_at, workspace_key) VALUES ('k2','t2','c','archived',?,'ws')",
            params![now],
        )
        .unwrap();
        let dead_item_id = mdb.last_insert_rowid();

        let _live_epi = insert_episodic_item(
            &mdb,
            &EpisodicItemInput {
                owner_agent_id: "a1".into(),
                visibility: "shared_read".into(),
                workspace_key: "ws".into(),
                event_id: Some("evt_personal".into()),
                title: "live".into(),
                body: "body".into(),
                cues: vec![],
                source_tx_refs: vec![],
                emotion_source: "none".into(),
                emotion_snapshot: None,
            },
            now,
        )
        .unwrap();
        let dead_epi = insert_episodic_item(
            &mdb,
            &EpisodicItemInput {
                owner_agent_id: "a1".into(),
                visibility: "shared_read".into(),
                workspace_key: "ws".into(),
                event_id: Some("evt_personal".into()),
                title: "dead".into(),
                body: "body".into(),
                cues: vec![],
                source_tx_refs: vec![],
                emotion_source: "none".into(),
                emotion_snapshot: None,
            },
            now,
        )
        .unwrap();
        mdb.execute(
            "UPDATE episodic_items SET status = 'archived' WHERE id = ?",
            params![dead_epi],
        )
        .unwrap();

        tdb.execute(
            "INSERT INTO transcript_messages (session_key, host, session_id, msg_seq, msg_uid, role, body, body_sha256, ts_ms, status, ingested_at)
             VALUES ('codex:s1','codex','s1',1,'u1','user','hi','h1',?,'active',?)",
            params![now, now],
        )
        .unwrap();
        let live_tx = tdb.last_insert_rowid();
        tdb.execute(
            "INSERT INTO transcript_messages (session_key, host, session_id, msg_seq, msg_uid, role, body, body_sha256, ts_ms, status, ingested_at)
             VALUES ('codex:s1','codex','s1',2,'u2','user','bye','h2',?,'deleted',?)",
            params![now, now],
        )
        .unwrap();
        let dead_tx = tdb.last_insert_rowid();

        link_event_target(&mdb, "evt_shared", "item", &live_item_id.to_string(), now).unwrap();
        link_event_target(&mdb, "evt_shared", "item", &dead_item_id.to_string(), now).unwrap();
        link_event_target(&mdb, "evt_shared", "transcript", &live_tx.to_string(), now).unwrap();
        link_event_target(&mdb, "evt_shared", "transcript", &dead_tx.to_string(), now).unwrap();
        link_event_target(&mdb, "evt_shared", "transcript", "999999", now).unwrap();

        let r_no_tdb = cleanup_orphan_event_links(&mdb, None);
        assert_eq!(r_no_tdb.removed_items, 1);
        assert_eq!(r_no_tdb.removed_episodics, 1);
        assert_eq!(r_no_tdb.removed_transcripts, 0);
        assert!(r_no_tdb.skipped_transcripts);

        let r_with_tdb = cleanup_orphan_event_links(&mdb, Some(&tdb));
        assert_eq!(r_with_tdb.removed_items, 0);
        assert_eq!(r_with_tdb.removed_episodics, 0);
        assert_eq!(r_with_tdb.removed_transcripts, 2);
        assert!(!r_with_tdb.skipped_transcripts);

        let remaining: i64 = mdb
            .query_row("SELECT COUNT(*) FROM event_links", [], |r| r.get(0))
            .unwrap();
        assert_eq!(remaining, 3);
    }
}
