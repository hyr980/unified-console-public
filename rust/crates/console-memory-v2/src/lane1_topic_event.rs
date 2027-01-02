//! Lane 1 (TE-01): Episodic draft review workflow, cross-layer event anchors,
//! and Topic Tree (multi-topic, parent-child, aliases, merge, split).
//!
//! Hard invariant (#160 §6):
//! - Linking an object to a topic or cross-layer event anchor NEVER expands visibility.
//!   A caller only ever sees shared items or items owned by the caller within authorized workspaces.
//! - Episodic drafts are NOT formal `EP` objects and do NOT participate in unified vector
//!   indexing or daily episodic recall until explicitly approved.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use console_memory_v2::{MemoryError, MemoryStore, Prefix, Result, WriteContext};
use rusqlite::{params, OptionalExtension};

pub const LANE1_TOPIC_EVENT_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS lane1_episodic_drafts (
    draft_id INTEGER PRIMARY KEY AUTOINCREMENT,
    owner_member TEXT NOT NULL,
    workspace TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    cues TEXT NOT NULL DEFAULT '',
    source_refs TEXT NOT NULL DEFAULT '',
    emotion_snapshot TEXT,
    status TEXT NOT NULL CHECK (status IN ('draft', 'approved', 'rejected')) DEFAULT 'draft',
    formal_object_id INTEGER,
    reviewer TEXT,
    review_note TEXT,
    created_at_ms INTEGER NOT NULL,
    reviewed_at_ms INTEGER
);

CREATE TABLE IF NOT EXISTS lane1_episodic_meta (
    object_internal_id INTEGER PRIMARY KEY,
    owner_member TEXT NOT NULL,
    title TEXT NOT NULL,
    cues TEXT NOT NULL DEFAULT '',
    source_refs TEXT NOT NULL DEFAULT '',
    emotion_snapshot TEXT,
    is_formal INTEGER NOT NULL DEFAULT 1,
    created_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS lane1_event_anchors (
    event_id INTEGER PRIMARY KEY AUTOINCREMENT,
    display_id TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    summary TEXT NOT NULL DEFAULT '',
    event_time_ms INTEGER NOT NULL,
    workspace TEXT NOT NULL DEFAULT '',
    created_by TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS lane1_event_links (
    event_id INTEGER NOT NULL,
    target_kind TEXT NOT NULL CHECK (target_kind IN ('TX', 'ST', 'LT', 'EP', 'PM')),
    target_id INTEGER NOT NULL,
    owner_member TEXT NOT NULL,
    workspace TEXT NOT NULL DEFAULT '',
    visibility TEXT NOT NULL CHECK (visibility IN ('private', 'shared')) DEFAULT 'private',
    linked_at_ms INTEGER NOT NULL,
    PRIMARY KEY (event_id, target_kind, target_id)
);

CREATE TABLE IF NOT EXISTS memory_shared_event_scope (
    event_id INTEGER PRIMARY KEY,
    visibility TEXT NOT NULL CHECK(visibility='workspace'),
    source_evidence_ref TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS lane1_event_parents (
    child_event_id INTEGER PRIMARY KEY,
    parent_event_id INTEGER NOT NULL,
    linked_at_ms INTEGER NOT NULL,
    source_evidence_ref TEXT NOT NULL,
    CHECK(child_event_id<>parent_event_id)
);
CREATE TRIGGER IF NOT EXISTS lane1_event_delete_scope_cleanup AFTER DELETE ON lane1_event_anchors
BEGIN
    DELETE FROM memory_shared_event_scope WHERE event_id=OLD.event_id;
    DELETE FROM lane1_event_parents WHERE child_event_id=OLD.event_id OR parent_event_id=OLD.event_id;
    DELETE FROM lane1_event_links WHERE event_id=OLD.event_id;
END;
CREATE TABLE IF NOT EXISTS lane1_topics (
    topic_id INTEGER PRIMARY KEY AUTOINCREMENT,
    display_id TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    parent_topic_id INTEGER,
    merged_into_topic_id INTEGER,
    created_by TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS lane1_topic_aliases (
    alias_norm TEXT PRIMARY KEY,
    alias_display TEXT NOT NULL,
    topic_id INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS lane1_object_topics (
    object_internal_id INTEGER NOT NULL,
    topic_id INTEGER NOT NULL,
    linked_at_ms INTEGER NOT NULL,
    PRIMARY KEY (object_internal_id, topic_id)
);

CREATE TRIGGER IF NOT EXISTS lane1_te_forget_cleanup
AFTER UPDATE OF forgotten ON content_objects
WHEN NEW.forgotten = 1
BEGIN
    DELETE FROM lane1_episodic_meta WHERE object_internal_id = NEW.internal_id;
    DELETE FROM lane1_object_topics WHERE object_internal_id = NEW.internal_id;
    DELETE FROM lane1_event_links WHERE target_id = NEW.internal_id AND target_kind != 'TX';
END;
"#;

pub fn init_topic_event_tables(store: &MemoryStore) -> Result<()> {
    store.core().execute_batch(LANE1_TOPIC_EVENT_SCHEMA)?;
    Ok(())
}

// ============================================================================
// 1. Episodic Draft Review Workflow
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DraftStatus {
    Draft,
    Approved,
    Rejected,
}

impl DraftStatus {
    fn parse(s: &str) -> Self {
        match s {
            "approved" => Self::Approved,
            "rejected" => Self::Rejected,
            _ => Self::Draft,
        }
    }
}

#[derive(Debug, Clone)]
pub struct EpisodicDraftInput {
    pub owner_member: String,
    pub workspace: String,
    pub title: String,
    pub body: String,
    pub cues: Vec<String>,
    pub source_refs: Vec<String>,
    pub emotion_snapshot: Option<String>,
}

#[derive(Debug, Clone)]
pub struct EpisodicDraft {
    pub draft_id: i64,
    pub owner_member: String,
    pub workspace: String,
    pub title: String,
    pub body: String,
    pub cues: Vec<String>,
    pub source_refs: Vec<String>,
    pub emotion_snapshot: Option<String>,
    pub status: DraftStatus,
    pub formal_object_id: Option<i64>,
    pub reviewer: Option<String>,
    pub review_note: Option<String>,
}

#[derive(Debug, Clone)]
pub enum DraftReviewDecision {
    Approve { note: Option<String> },
    Reject { reason: String },
}

pub fn create_episodic_draft(
    store: &MemoryStore,
    input: &EpisodicDraftInput,
    now_ms: i64,
) -> Result<EpisodicDraft> {
    init_topic_event_tables(store)?;
    if input.owner_member.trim().is_empty() {
        return Err(MemoryError::InvalidArgument(
            "episodic draft requires owner_member (first-person perspective)".into(),
        ));
    }
    if input.title.trim().is_empty() || input.body.trim().is_empty() {
        return Err(MemoryError::InvalidArgument(
            "episodic draft requires non-empty title and body".into(),
        ));
    }
    let cues_joined = join_list(&input.cues);
    let refs_joined = join_list(&input.source_refs);
    store.core().execute(
        "INSERT INTO lane1_episodic_drafts
         (owner_member, workspace, title, body, cues, source_refs, emotion_snapshot, status, created_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'draft', ?8)",
        params![
            input.owner_member.trim(),
            input.workspace.trim(),
            input.title.trim(),
            input.body.trim(),
            cues_joined,
            refs_joined,
            input.emotion_snapshot,
            now_ms,
        ],
    )?;
    let draft_id = store.core().last_insert_rowid();
    get_episodic_draft(store, draft_id)?
        .ok_or_else(|| MemoryError::NotFound("created episodic draft not found".into()))
}

pub fn get_episodic_draft(store: &MemoryStore, draft_id: i64) -> Result<Option<EpisodicDraft>> {
    init_topic_event_tables(store)?;
    store
        .core()
        .query_row(
            "SELECT draft_id, owner_member, workspace, title, body, cues, source_refs,
                    emotion_snapshot, status, formal_object_id, reviewer, review_note
             FROM lane1_episodic_drafts WHERE draft_id = ?1",
            params![draft_id],
            |r| {
                Ok(EpisodicDraft {
                    draft_id: r.get(0)?,
                    owner_member: r.get(1)?,
                    workspace: r.get(2)?,
                    title: r.get(3)?,
                    body: r.get(4)?,
                    cues: split_list(&r.get::<_, String>(5)?),
                    source_refs: split_list(&r.get::<_, String>(6)?),
                    emotion_snapshot: r.get(7)?,
                    status: DraftStatus::parse(&r.get::<_, String>(8)?),
                    formal_object_id: r.get(9)?,
                    reviewer: r.get(10)?,
                    review_note: r.get(11)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
}

/// Review an episodic draft.
/// - Approve: creates a formal `EP` object in `core.db` scoped to `owner_member` and records `lane1_episodic_meta`.
/// - Reject: marks draft rejected; no formal `EP` is created.
pub fn review_episodic_draft(
    store: &mut MemoryStore,
    draft_id: i64,
    reviewer: &str,
    decision: DraftReviewDecision,
    ctx: &WriteContext,
    now_ms: i64,
) -> Result<EpisodicDraft> {
    init_topic_event_tables(store)?;
    if reviewer.trim().is_empty() {
        return Err(MemoryError::InvalidArgument("reviewer must not be empty".into()));
    }
    let draft = get_episodic_draft(store, draft_id)?
        .ok_or_else(|| MemoryError::NotFound(format!("episodic draft {draft_id} not found")))?;
    if draft.status != DraftStatus::Draft {
        return Err(MemoryError::Conflict(format!(
            "episodic draft {draft_id} already reviewed"
        )));
    }

    match decision {
        DraftReviewDecision::Reject { reason } => {
            let changed=store.core().execute(
                "UPDATE lane1_episodic_drafts
                 SET status = 'rejected', reviewer = ?1, review_note = ?2, reviewed_at_ms = ?3
                 WHERE draft_id = ?4 AND status='draft'",
                params![reviewer.trim(), reason.trim(), now_ms, draft_id],
            )?;
            if changed!=1 { return Err(MemoryError::Conflict("episodic draft already reviewed".into())); }
        }
        DraftReviewDecision::Approve { note } => {
            let formal_body = format!("{}：{}", draft.title, draft.body);
            // Creating a formal EP, adding its actual reviewed metadata,
            // registering review eligibility and marking the selected draft
            // approved must be one transaction, with a compare-and-set on the
            // exact unchanged draft. An injected SQL failure cannot orphan an EP.
            store.create_object_in_scope_with_hook(
                Prefix::Ep,
                &formal_body,
                &draft.owner_member,
                &draft.workspace,
                ctx,
                |conn, formal_id| {
                    let changed=conn.execute(
                        "UPDATE lane1_episodic_drafts
                         SET status = 'approved', formal_object_id = ?1, reviewer = ?2, review_note = ?3, reviewed_at_ms = ?4
                         WHERE draft_id = ?5 AND status='draft' AND owner_member=?6 AND workspace=?7
                           AND title=?8 AND body=?9 AND cues=?10 AND source_refs=?11 AND emotion_snapshot IS ?12",
                        params![formal_id, reviewer.trim(), note, now_ms, draft_id,
                            draft.owner_member,draft.workspace,draft.title,draft.body,
                            join_list(&draft.cues),join_list(&draft.source_refs),draft.emotion_snapshot],
                    )?;
                    if changed!=1 { return Err(MemoryError::Conflict("episodic draft changed or already reviewed".into())); }
                    conn.execute(
                        "INSERT INTO lane1_episodic_meta
                         (object_internal_id, owner_member, title, cues, source_refs, emotion_snapshot, is_formal, created_at_ms)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7)",
                        params![formal_id,draft.owner_member,draft.title,join_list(&draft.cues),
                            join_list(&draft.source_refs),draft.emotion_snapshot,now_ms],
                    )?;
                    crate::lane2_maint::register_fresh_memory_on_conn(
                        conn,formal_id,draft.owner_member.trim(),draft.workspace.trim(),now_ms,
                    )
                },
            )?;
        }
    }

    get_episodic_draft(store, draft_id)?
        .ok_or_else(|| MemoryError::NotFound("reviewed episodic draft not found".into()))
}

// ============================================================================
// 2. Cross-Layer Event Anchors (Visibility Never Expanded)
// ============================================================================

#[derive(Debug, Clone)]
pub struct EventAnchor {
    pub event_id: i64,
    pub display_id: String,
    pub title: String,
    pub summary: String,
    pub event_time_ms: i64,
    pub workspace: String,
    pub created_by: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventLink {
    pub event_id: i64,
    pub target_kind: String,
    pub target_id: i64,
    pub owner_member: String,
    pub workspace: String,
    pub visibility: String,
}

pub fn create_event_anchor(
    store: &mut MemoryStore,
    title: &str,
    summary: &str,
    event_time_ms: i64,
    workspace: &str,
    created_by: &str,
    now_ms: i64,
) -> Result<EventAnchor> {
    init_topic_event_tables(store)?;
    if title.trim().is_empty() {
        return Err(MemoryError::InvalidArgument("event title must not be empty".into()));
    }
    let issued = store.allocate(Prefix::Ev)?;
    store.core().execute(
        "INSERT INTO lane1_event_anchors
         (display_id, title, summary, event_time_ms, workspace, created_by, created_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            issued.display_id,
            title.trim(),
            summary.trim(),
            event_time_ms,
            workspace.trim(),
            created_by.trim(),
            now_ms,
        ],
    )?;
    let event_id = store.core().last_insert_rowid();
    Ok(EventAnchor {
        event_id,
        display_id: issued.display_id,
        title: title.trim().to_string(),
        summary: summary.trim().to_string(),
        event_time_ms,
        workspace: workspace.trim().to_string(),
        created_by: created_by.trim().to_string(),
    })
}

/// Offline migration marker. Shared event means exact registered workspace,
/// never a shared EP/TX nor a grant to any caller.
pub fn register_legacy_shared_event_scope(store:&MemoryStore,event_id:i64,source_evidence_ref:&str)->Result<()> {
    init_topic_event_tables(store)?;
    if source_evidence_ref.trim().is_empty() {return Err(MemoryError::InvalidArgument("missing legacy shared event evidence".into()));}
    let valid:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane1_event_anchors e JOIN phase4_workspaces w ON w.scope_key=e.workspace WHERE e.event_id=?1 AND e.created_by='shared' AND e.workspace<>'' AND w.archived=0 AND NOT EXISTS(SELECT 1 FROM content_objects c WHERE c.display_id=e.display_id AND (c.prefix<>'EV' OR c.deleted<>0 OR c.forgotten<>0 OR NOT EXISTS(SELECT 1 FROM memory_layer_scope m WHERE m.object_internal_id=c.internal_id AND m.member='shared' AND m.workspace=e.workspace))))",[event_id],|r|r.get(0))?;
    if !valid{return Err(MemoryError::Forbidden("shared event must have an exact active registered workspace".into()));}
    store.core().execute("INSERT INTO memory_shared_event_scope VALUES(?1,'workspace',?2) ON CONFLICT(event_id) DO NOTHING",params![event_id,source_evidence_ref])?;
    let same:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_shared_event_scope WHERE event_id=?1 AND visibility='workspace' AND source_evidence_ref=?2)",params![event_id,source_evidence_ref],|r|r.get(0))?;
    if !same{return Err(MemoryError::Conflict("shared event evidence changed".into()));}Ok(())
}

/// Actual R2 parent edge only between two exact same-scope event anchors.
/// Link creation does not alter either anchor permission; source identity stays
/// explicit. Conflicting or cyclic edges must remain migration ledger gaps.
pub fn attach_event_parent(store:&MemoryStore,child_event_id:i64,parent_event_id:i64,linked_at_ms:i64,source_evidence_ref:&str)->Result<()> {
    init_topic_event_tables(store)?;
    if child_event_id==parent_event_id||linked_at_ms<=0||source_evidence_ref.trim().is_empty(){return Err(MemoryError::InvalidArgument("invalid event parent evidence".into()));}
    let tx=store.core().unchecked_transaction()?;
    let scope=|id:i64|->Result<Option<(String,String,bool)>>{Ok(tx.query_row("SELECT e.created_by,e.workspace,EXISTS(SELECT 1 FROM memory_shared_event_scope s WHERE s.event_id=e.event_id AND s.visibility='workspace' AND TRIM(s.source_evidence_ref)<>'') FROM lane1_event_anchors e WHERE e.event_id=?1",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?)};
    let (Some(child),Some(parent))=(scope(child_event_id)?,scope(parent_event_id)?) else{return Err(MemoryError::NotFound("event parent endpoint missing".into()))};
    if child!=parent||child.0.trim().is_empty()||child.1.trim().is_empty()||(child.0=="shared"&&!child.2){return Err(MemoryError::Forbidden("parent event differs in proven owner/workspace scope".into()));}
    let mut seen=BTreeSet::from([child_event_id]);let mut next=Some(parent_event_id);
    while let Some(id)=next{if !seen.insert(id){return Err(MemoryError::Conflict("event parent cycle".into()));}next=tx.query_row("SELECT parent_event_id FROM lane1_event_parents WHERE child_event_id=?1",[id],|r|r.get(0)).optional()?;}
    tx.execute("INSERT INTO lane1_event_parents VALUES(?1,?2,?3,?4) ON CONFLICT(child_event_id) DO NOTHING",params![child_event_id,parent_event_id,linked_at_ms,source_evidence_ref])?;
    let same:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM lane1_event_parents WHERE child_event_id=?1 AND parent_event_id=?2 AND linked_at_ms=?3 AND source_evidence_ref=?4)",params![child_event_id,parent_event_id,linked_at_ms,source_evidence_ref],|r|r.get(0))?;
    if !same{return Err(MemoryError::Conflict("event parent evidence changed".into()));}tx.commit()?;Ok(())
}

pub fn visible_event_parent(store:&MemoryStore,child_event_id:i64,actor_member:&str,allowed_workspaces:&[&str])->Result<Option<String>> {
    init_topic_event_tables(store)?;
    if !crate::recall_service_scope::event_in_workspaces(store,child_event_id,actor_member,allowed_workspaces)? {return Ok(None);}
    let parent:Option<(i64,String)>=store.core().query_row("SELECT e.event_id,e.display_id FROM lane1_event_parents p JOIN lane1_event_anchors e ON e.event_id=p.parent_event_id JOIN lane1_event_anchors c ON c.event_id=p.child_event_id WHERE p.child_event_id=?1 AND c.created_by=e.created_by AND c.workspace=e.workspace",[child_event_id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    if let Some((id,display))=parent{if crate::recall_service_scope::event_in_workspaces(store,id,actor_member,allowed_workspaces)? {return Ok(Some(display));}}
    Ok(None)
}
pub fn link_item_to_event(
    store: &MemoryStore,
    event_id: i64,
    target_kind: &str,
    target_id: i64,
    owner_member: &str,
    workspace: &str,
    visibility: &str,
    now_ms: i64,
) -> Result<()> {
    init_topic_event_tables(store)?;
    if !matches!(target_kind, "TX" | "ST" | "LT" | "EP" | "PM") {
        return Err(MemoryError::InvalidArgument(format!(
            "unsupported event link target_kind: {target_kind}"
        )));
    }
    if !matches!(visibility, "private" | "shared") {
        return Err(MemoryError::InvalidArgument(format!(
            "visibility must be private or shared, got {visibility}"
        )));
    }
    store.core().execute(
        "INSERT OR REPLACE INTO lane1_event_links
         (event_id, target_kind, target_id, owner_member, workspace, visibility, linked_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            event_id,
            target_kind,
            target_id,
            owner_member.trim(),
            workspace.trim(),
            visibility,
            now_ms,
        ],
    )?;
    Ok(())
}

/// Query cross-layer links under an event anchor, strictly filtered by actor visibility.
/// Association NEVER expands visibility: private items of other members are NEVER returned.
pub fn query_event_links_for_actor(
    store: &MemoryStore,
    event_id: i64,
    actor_member: &str,
    allowed_workspaces: &[&str],
) -> Result<Vec<EventLink>> {
    init_topic_event_tables(store)?;
    if !crate::recall_service_scope::event_in_workspaces(store,event_id,actor_member,allowed_workspaces)? {return Ok(Vec::new());}
    let event_ws:String=store.core().query_row("SELECT workspace FROM lane1_event_anchors WHERE event_id=?1",[event_id],|r|r.get(0))?;
    let mut stmt = store.core().prepare(
        "SELECT event_id, target_kind, target_id, owner_member, workspace, visibility
         FROM lane1_event_links
         WHERE event_id = ?1
         ORDER BY target_kind ASC, target_id ASC",
    )?;
    let rows = stmt.query_map(params![event_id], |r| {
        Ok(EventLink {
            event_id: r.get(0)?,
            target_kind: r.get(1)?,
            target_id: r.get(2)?,
            owner_member: r.get(3)?,
            workspace: r.get(4)?,
            visibility: r.get(5)?,
        })
    })?;

    let mut visible = Vec::new();
    for row in rows {
        let link = row?;
        // The anchor, the declared link scope, and the actual target must all
        // agree. An association does not confer permission to a foreign target.
        let ordinary=matches!(link.target_kind.as_str(),"ST"|"LT"|"PM");
        let global_shared=ordinary&&link.visibility=="shared"&&link.owner_member=="shared"&&link.workspace.is_empty();
        if link.workspace!=event_ws&&!global_shared{continue;}
        let caller=crate::recall_service_scope::ServiceScope{member:actor_member.into(),workspace:event_ws.clone()};
        if link.target_kind=="TX" {
            if link.visibility!="private"||link.owner_member!=actor_member||crate::recall_service_scope::transcript(store,link.target_id,&caller)?.is_none()||!crate::recall_service_scope::allow_transcript(store,link.target_id)? {continue;}
        } else {
            let actual:Option<(String,String,String)>=store.core().query_row("SELECT o.prefix,s.member,s.workspace FROM content_objects o JOIN memory_layer_scope s ON s.object_internal_id=o.internal_id WHERE o.internal_id=?1 AND o.deleted=0 AND o.forgotten=0",[link.target_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
            if actual.as_ref()!=Some(&(link.target_kind.clone(),link.owner_member.clone(),link.workspace.clone())){continue;}
            let shared_ok=ordinary&&link.visibility=="shared"&&link.owner_member=="shared"&&crate::recall_service_scope::shared_visible(store,link.target_id,&caller)?;
            if !shared_ok&&(link.visibility!="private"||link.owner_member!=actor_member){continue;}
            if link.target_kind=="EP" {let formal:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane1_episodic_meta WHERE object_internal_id=?1 AND owner_member=?2 AND is_formal=1)",params![link.target_id,actor_member],|r|r.get(0))?;if !formal{continue;}}
            if crate::recall_service_scope::object(store,link.target_id,&caller,false)?.is_none()||!crate::recall_service_scope::allow_object(store,link.target_id)?{continue;}
        }
        visible.push(link);
    }
    Ok(visible)
}

// ============================================================================
// 3. Topic Tree (Multi-Topic, Parent-Child, Aliases, Merge, Split)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopicNode {
    pub topic_id: i64,
    pub display_id: String,
    pub name: String,
    pub parent_topic_id: Option<i64>,
    pub merged_into_topic_id: Option<i64>,
    pub aliases: Vec<String>,
}

pub fn create_topic(
    store: &mut MemoryStore,
    name: &str,
    parent_topic_id: Option<i64>,
    aliases: &[&str],
    created_by: &str,
    now_ms: i64,
) -> Result<TopicNode> {
    init_topic_event_tables(store)?;
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(MemoryError::InvalidArgument("topic name must not be empty".into()));
    }
    if let Some(pid) = parent_topic_id {
        if get_topic(store, pid)?.is_none() {
            return Err(MemoryError::NotFound(format!("parent topic {pid} not found")));
        }
    }
    let issued = store.allocate(Prefix::Tp)?;
    store.core().execute(
        "INSERT INTO lane1_topics (display_id, name, parent_topic_id, created_by, created_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![issued.display_id, trimmed, parent_topic_id, created_by.trim(), now_ms],
    )?;
    let topic_id = store.core().last_insert_rowid();
    for a in aliases {
        add_topic_alias(store, topic_id, a, now_ms)?;
    }
    get_topic(store, topic_id)?
        .ok_or_else(|| MemoryError::NotFound("created topic not found".into()))
}

pub fn add_topic_alias(
    store: &MemoryStore,
    topic_id: i64,
    alias: &str,
    now_ms: i64,
) -> Result<()> {
    init_topic_event_tables(store)?;
    let norm = normalize_alias(alias);
    if norm.is_empty() {
        return Err(MemoryError::InvalidArgument("alias must not be empty".into()));
    }
    store.core().execute(
        "INSERT OR REPLACE INTO lane1_topic_aliases (alias_norm, alias_display, topic_id, created_at_ms)
         VALUES (?1, ?2, ?3, ?4)",
        params![norm, alias.trim(), topic_id, now_ms],
    )?;
    Ok(())
}

pub fn get_topic(store: &MemoryStore, topic_id: i64) -> Result<Option<TopicNode>> {
    init_topic_event_tables(store)?;
    let row: Option<(i64, String, String, Option<i64>, Option<i64>)> = store
        .core()
        .query_row(
            "SELECT topic_id, display_id, name, parent_topic_id, merged_into_topic_id
             FROM lane1_topics WHERE topic_id = ?1",
            params![topic_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((id, display_id, name, parent_topic_id, merged_into_topic_id)) = row else {
        return Ok(None);
    };
    let mut stmt = store.core().prepare(
        "SELECT alias_display FROM lane1_topic_aliases WHERE topic_id = ?1 ORDER BY alias_norm ASC",
    )?;
    let aliases = stmt
        .query_map(params![id], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(Some(TopicNode {
        topic_id: id,
        display_id,
        name,
        parent_topic_id,
        merged_into_topic_id,
        aliases,
    }))
}

/// Resolve a topic by canonical name or alias, following any `merged_into_topic_id` redirect.
pub fn resolve_topic(store: &MemoryStore, name_or_alias: &str) -> Result<Option<TopicNode>> {
    init_topic_event_tables(store)?;
    let norm = normalize_alias(name_or_alias);
    if norm.is_empty() {
        return Ok(None);
    }
    let direct: Option<i64> = store
        .core()
        .query_row(
            "SELECT topic_id FROM lane1_topics WHERE LOWER(TRIM(name)) = ?1 ORDER BY topic_id ASC LIMIT 1",
            params![norm],
            |r| r.get(0),
        )
        .optional()?;
    let mut current_id = match direct {
        Some(id) => id,
        None => {
            let via_alias: Option<i64> = store
                .core()
                .query_row(
                    "SELECT topic_id FROM lane1_topic_aliases WHERE alias_norm = ?1",
                    params![norm],
                    |r| r.get(0),
                )
                .optional()?;
            match via_alias {
                Some(id) => id,
                None => return Ok(None),
            }
        }
    };
    // Follow merge chain safely
    let mut visited = BTreeSet::new();
    while visited.insert(current_id) {
        let next: Option<i64> = store
            .core()
            .query_row(
                "SELECT merged_into_topic_id FROM lane1_topics WHERE topic_id = ?1",
                params![current_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        match next {
            Some(target) => current_id = target,
            None => break,
        }
    }
    get_topic(store, current_id)
}

/// Reparent a topic with strict cycle detection.
pub fn reparent_topic(
    store: &MemoryStore,
    topic_id: i64,
    new_parent_id: Option<i64>,
) -> Result<()> {
    init_topic_event_tables(store)?;
    if let Some(pid) = new_parent_id {
        if pid == topic_id {
            return Err(MemoryError::Conflict("topic cannot be its own parent".into()));
        }
        let descendants = list_topic_subtree_ids(store, topic_id)?;
        if descendants.contains(&pid) {
            return Err(MemoryError::Conflict(
                "reparenting would create a cycle in topic tree".into(),
            ));
        }
    }
    store.core().execute(
        "UPDATE lane1_topics SET parent_topic_id = ?1 WHERE topic_id = ?2",
        params![new_parent_id, topic_id],
    )?;
    Ok(())
}

/// Attach multiple topics to a single content object.
pub fn assign_object_topics(
    store: &MemoryStore,
    object_internal_id: i64,
    topic_ids: &[i64],
    now_ms: i64,
) -> Result<()> {
    init_topic_event_tables(store)?;
    for &tid in topic_ids {
        store.core().execute(
            "INSERT OR REPLACE INTO lane1_object_topics (object_internal_id, topic_id, linked_at_ms)
             VALUES (?1, ?2, ?3)",
            params![object_internal_id, tid, now_ms],
        )?;
    }
    Ok(())
}

pub fn list_object_topics(store: &MemoryStore, object_internal_id: i64) -> Result<Vec<i64>> {
    init_topic_event_tables(store)?;
    let mut stmt = store.core().prepare(
        "SELECT topic_id FROM lane1_object_topics WHERE object_internal_id = ?1 ORDER BY topic_id ASC",
    )?;
    let ids = stmt
        .query_map(params![object_internal_id], |r| r.get::<_, i64>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(ids)
}

/// Merge `source_topic_id` into `target_topic_id`:
/// - Reparents source's children to target (rejecting cycles)
/// - Migrates object-topic links and aliases to target
/// - Registers source's canonical name as an alias of target
/// - Marks source as `merged_into_topic_id = target_topic_id`
pub fn merge_topics(
    store: &MemoryStore,
    source_topic_id: i64,
    target_topic_id: i64,
    now_ms: i64,
) -> Result<()> {
    init_topic_event_tables(store)?;
    if source_topic_id == target_topic_id {
        return Err(MemoryError::InvalidArgument(
            "cannot merge a topic into itself".into(),
        ));
    }
    let source = get_topic(store, source_topic_id)?
        .ok_or_else(|| MemoryError::NotFound(format!("source topic {source_topic_id} not found")))?;
    let _target = get_topic(store, target_topic_id)?
        .ok_or_else(|| MemoryError::NotFound(format!("target topic {target_topic_id} not found")))?;

    // If target is a descendant of source, reparenting source's children to target would cycle unless target is lifted
    let source_subtree = list_topic_subtree_ids(store, source_topic_id)?;
    let target_is_descendant = source_subtree.contains(&target_topic_id);

    let conn = store.core();
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let res: Result<()> = (|| {
        if target_is_descendant {
            conn.execute(
                "UPDATE lane1_topics SET parent_topic_id = ?1 WHERE topic_id = ?2",
                params![source.parent_topic_id, target_topic_id],
            )?;
        }

        // Reparent source's remaining children to target
        conn.execute(
            "UPDATE lane1_topics SET parent_topic_id = ?1
             WHERE parent_topic_id = ?2 AND topic_id != ?1",
            params![target_topic_id, source_topic_id],
        )?;

        // Move object links
        conn.execute(
            "INSERT OR IGNORE INTO lane1_object_topics (object_internal_id, topic_id, linked_at_ms)
             SELECT object_internal_id, ?1, ?2 FROM lane1_object_topics WHERE topic_id = ?3",
            params![target_topic_id, now_ms, source_topic_id],
        )?;
        conn.execute(
            "DELETE FROM lane1_object_topics WHERE topic_id = ?1",
            params![source_topic_id],
        )?;

        // Move aliases + register source's canonical name as alias of target
        conn.execute(
            "UPDATE lane1_topic_aliases SET topic_id = ?1 WHERE topic_id = ?2",
            params![target_topic_id, source_topic_id],
        )?;
        let src_norm = normalize_alias(&source.name);
        if !src_norm.is_empty() {
            conn.execute(
                "INSERT OR REPLACE INTO lane1_topic_aliases (alias_norm, alias_display, topic_id, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4)",
                params![src_norm, source.name, target_topic_id, now_ms],
            )?;
        }

        conn.execute(
            "UPDATE lane1_topics SET merged_into_topic_id = ?1, parent_topic_id = NULL WHERE topic_id = ?2",
            params![target_topic_id, source_topic_id],
        )?;
        Ok(())
    })();
    match res {
        Ok(()) => conn.execute_batch("COMMIT")?,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e);
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct TopicSplitTarget {
    pub name: String,
    pub aliases: Vec<String>,
    pub object_ids: Vec<i64>,
}

/// Split a source topic into multiple new child topics under the source topic (or its parent),
/// reassigning the specified object links and aliases cleanly.
pub fn split_topic(
    store: &mut MemoryStore,
    source_topic_id: i64,
    as_children_of_source: bool,
    targets: &[TopicSplitTarget],
    actor: &str,
    now_ms: i64,
) -> Result<Vec<TopicNode>> {
    init_topic_event_tables(store)?;
    if targets.len() < 2 {
        return Err(MemoryError::InvalidArgument(
            "split_topic requires at least 2 target topics".into(),
        ));
    }
    let source = get_topic(store, source_topic_id)?
        .ok_or_else(|| MemoryError::NotFound(format!("source topic {source_topic_id} not found")))?;
    let parent_id = if as_children_of_source {
        Some(source.topic_id)
    } else {
        source.parent_topic_id
    };

    let mut created = Vec::with_capacity(targets.len());
    for spec in targets {
        let alias_refs: Vec<&str> = spec.aliases.iter().map(|s| s.as_str()).collect();
        let node = create_topic(store, &spec.name, parent_id, &alias_refs, actor, now_ms)?;
        for &oid in &spec.object_ids {
            store.core().execute(
                "DELETE FROM lane1_object_topics WHERE object_internal_id = ?1 AND topic_id = ?2",
                params![oid, source_topic_id],
            )?;
            store.core().execute(
                "INSERT OR REPLACE INTO lane1_object_topics (object_internal_id, topic_id, linked_at_ms)
                 VALUES (?1, ?2, ?3)",
                params![oid, node.topic_id, now_ms],
            )?;
        }
        created.push(node);
    }
    Ok(created)
}

/// Return `root_topic_id` plus all active descendant topic IDs.
pub fn list_topic_subtree_ids(store: &MemoryStore, root_topic_id: i64) -> Result<BTreeSet<i64>> {
    init_topic_event_tables(store)?;
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    visited.insert(root_topic_id);
    queue.push_back(root_topic_id);

    while let Some(curr) = queue.pop_front() {
        let mut stmt = store.core().prepare(
            "SELECT topic_id FROM lane1_topics
             WHERE parent_topic_id = ?1 AND merged_into_topic_id IS NULL",
        )?;
        let children: Vec<i64> = stmt
            .query_map(params![curr], |r| r.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for child in children {
            if visited.insert(child) {
                queue.push_back(child);
            }
        }
    }
    Ok(visited)
}

/// Find objects linked to `topic_id` (or its descendants when `include_descendants = true`),
/// strictly filtered by caller visibility (member scope + workspace).
/// Association NEVER expands visibility!
pub fn find_objects_by_topic_for_actor(
    store: &MemoryStore,
    topic_id: i64,
    include_descendants: bool,
    actor_member: &str,
    allowed_workspaces: &[&str],
) -> Result<Vec<i64>> {
    init_topic_event_tables(store)?;
    let topic_ids = if include_descendants {
        list_topic_subtree_ids(store, topic_id)?
    } else {
        BTreeSet::from([topic_id])
    };
    let mut candidate_ids = BTreeSet::new();
    for tid in topic_ids {
        let mut stmt = store.core().prepare(
            "SELECT object_internal_id FROM lane1_object_topics WHERE topic_id = ?1",
        )?;
        let rows = stmt.query_map(params![tid], |r| r.get::<_, i64>(0))?;
        for r in rows {
            candidate_ids.insert(r?);
        }
    }

    let mut visible = Vec::new();
    for oid in candidate_ids {
        let row: Option<(i64, i64, Option<String>, Option<String>)> = store
            .core()
            .query_row(
                "SELECT co.deleted, co.forgotten, mls.member, mls.workspace
                 FROM content_objects co
                 LEFT JOIN memory_layer_scope mls ON mls.object_internal_id = co.internal_id
                 WHERE co.internal_id = ?1",
                params![oid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((deleted, forgotten, owner_opt, ws_opt)) = row else {
            continue;
        };
        if deleted != 0 || forgotten != 0 {
            continue;
        }
        let owner = owner_opt.unwrap_or_default();
        let ws = ws_opt.unwrap_or_default();
        let ws_ok = ws.is_empty() || allowed_workspaces.iter().any(|w| *w == ws);
        let member_ok = owner == actor_member && owner!="shared";
        let shared_ok = owner=="shared" && console_memory_v2::recall_service_scope::shared_in_workspaces(store,oid,actor_member,allowed_workspaces)?;
        if (ws_ok && member_ok) || shared_ok {
            if !console_memory_v2::recall_service_scope::allow_object(store, oid)? { continue; }
            visible.push(oid);
        }
    }
    Ok(visible)
}

/// Helper for recall candidate expansion: find visible object IDs related to query text/tokens via topics or events.
pub fn expand_candidates_by_topics_and_events(
    store: &MemoryStore,
    cleaned_query_text: &str,
    query_tokens: &[String],
    actor_member: &str,
    allowed_workspaces: &[&str],
) -> Result<BTreeMap<i64, Vec<String>>> {
    init_topic_event_tables(store)?;
    let mut hits: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    let mut matched_topic_ids = BTreeSet::new();

    // 1a. Exact token match (canonical name or alias)
    for tok in query_tokens {
        if let Some(topic) = resolve_topic(store, tok)? {
            matched_topic_ids.insert((topic.topic_id, topic.name));
        }
    }

    // 1b. Substring match of topic names & aliases (len >= 2) in cleaned_query_text
    let q_lower = cleaned_query_text.to_lowercase();
    if !q_lower.is_empty() {
        let mut t_stmt = store.core().prepare(
            "SELECT topic_id, name FROM lane1_topics WHERE merged_into_topic_id IS NULL",
        )?;
        let topic_rows: Vec<(i64, String)> = t_stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for (tid, name) in topic_rows {
            let n = name.trim().to_lowercase();
            if n.chars().count() >= 2 && q_lower.contains(&n) {
                matched_topic_ids.insert((tid, name));
            }
        }
        let mut a_stmt = store
            .core()
            .prepare("SELECT alias_norm, topic_id FROM lane1_topic_aliases")?;
        let alias_rows: Vec<(String, i64)> = a_stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for (alias_norm, tid) in alias_rows {
            if alias_norm.chars().count() >= 2 && q_lower.contains(&alias_norm) {
                if let Some(resolved) = get_topic(store, tid)? {
                    let final_topic = match resolved.merged_into_topic_id {
                        Some(_) => resolve_topic(store, &alias_norm)?.unwrap_or(resolved),
                        None => resolved,
                    };
                    matched_topic_ids.insert((final_topic.topic_id, final_topic.name));
                }
            }
        }
    }

    for (tid, tname) in matched_topic_ids {
        if !console_memory_v2::recall_service_scope::allow_topic(store, tid)? { continue; }
        let oids = find_objects_by_topic_for_actor(
            store,
            tid,
            true,
            actor_member,
            allowed_workspaces,
        )?;
        for oid in oids {
            hits.entry(oid)
                .or_default()
                .push(format!("topic:{tname}"));
        }
    }

    // 2. Event anchor match (title/summary contains token -> visible links)
    let mut stmt = store
        .core()
        .prepare("SELECT event_id, title, summary FROM lane1_event_anchors")?;
    let events: Vec<(i64, String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for (eid, title, summary) in events {
        if !console_memory_v2::recall_service_scope::allow_event(store, eid)? { continue; }
        let hay = format!("{} {}", title.to_lowercase(), summary.to_lowercase());
        if query_tokens
            .iter()
            .any(|t| !t.is_empty() && hay.contains(&t.to_lowercase()))
        {
            let links = query_event_links_for_actor(store, eid, actor_member, allowed_workspaces)?;
            for l in links {
                if l.target_kind != "TX" {
                    hits.entry(l.target_id)
                        .or_default()
                        .push(format!("event:{title}"));
                }
            }
        }
    }
    Ok(hits)
}

fn normalize_alias(s: &str) -> String {
    s.trim().to_lowercase()
}

fn join_list(items: &[String]) -> String {
    items
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn split_list(raw: &str) -> Vec<String> {
    raw.split('\n')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}


