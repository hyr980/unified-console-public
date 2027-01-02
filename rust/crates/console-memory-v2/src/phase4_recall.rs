// SPDX-License-Identifier: GPL-3.0-only
//! 本轮注入的精确版本指针与跨库幂等展开。runtime.db 只保存指针和摘要，不复制正文。
use std::collections::BTreeSet;

use rusqlite::{params, Connection, OptionalExtension};
use sha1::{Digest, Sha1};

use super::{
    invalid, validate_non_empty, ExpandedRecallItem, RecallCurrentRequest, RecallCurrentResult,
    RecallTurnContext, RecordedRecallTurn,
};
use crate::recall_ext::{RecallPolicy, RecallScope};
use crate::workspace_path::same_scope;
use crate::{MemoryError, MemoryLayer, MemoryStore, Result};

/// 宿主实际注入时所读取的对象与版本。用于消除读取到记录之间发生编辑的歧义。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InjectedRecallVersion {
    pub object_internal_id: i64,
    pub version_internal_id: i64,
}

pub(super) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS runtime_recall_turn_versions (
 recall_id TEXT NOT NULL,
 item_index INTEGER NOT NULL,
 object_internal_id INTEGER NOT NULL,
 version_internal_id INTEGER,
 content_revision INTEGER,
 body_sha1 TEXT,
 scope_member TEXT,
 scope_workspace TEXT,
 visible_at_injection INTEGER NOT NULL,
 PRIMARY KEY(recall_id,item_index)
);
CREATE TABLE IF NOT EXISTS runtime_recall_turn_scopes (
 recall_id TEXT PRIMARY KEY,
 workspace_internal_id INTEGER,
 expired INTEGER NOT NULL DEFAULT 0
);
"#;

struct RuntimeTx<'a> {
    conn: &'a Connection,
    done: bool,
}
impl<'a> RuntimeTx<'a> {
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
impl Drop for RuntimeTx<'_> {
    fn drop(&mut self) {
        if !self.done {
            let _ = self.conn.execute_batch("ROLLBACK");
        }
    }
}

fn digest(body: &str) -> String {
    Sha1::digest(body.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn encode_key(parts: &[&str]) -> String {
    parts.iter().map(|p| format!("{}:{};", p.len(), p)).collect()
}

fn ambiguous(msg: impl Into<String>) -> MemoryError {
    MemoryError::Conflict(msg.into())
}

#[derive(Debug)]
struct Turn {
    recall_id: String,
    host: String,
    member: String,
    workspace: String,
    session_id: String,
    turn_id: String,
    created_at_ms: i64,
    expires_at_ms: Option<i64>,
}

fn map_turn(r: &rusqlite::Row<'_>) -> rusqlite::Result<Turn> {
    Ok(Turn {
        recall_id: r.get(0)?,
        host: r.get(1)?,
        member: r.get(2)?,
        workspace: r.get(3)?,
        session_id: r.get(4)?,
        turn_id: r.get(5)?,
        created_at_ms: r.get(6)?,
        expires_at_ms: r.get(7)?,
    })
}

const TURN_SELECT: &str = "SELECT recall_id,host,member,workspace,session_id,turn_id,created_at_ms,expires_at_ms
 FROM runtime_recall_turns";

#[derive(Debug)]
struct Pointer {
    object: i64,
    version: Option<i64>,
    hash: Option<String>,
    scope_member: Option<String>,
    scope_workspace: Option<String>,
    visible: bool,
}

enum Resolved {
    Body(String),
    Unavailable,
}


impl MemoryStore {
    /// 兼容并行版本：将其运行库中的正文副本转换为精确版本指针。
    /// 只有记录的版本、对象和正文完全一致时才迁移；无法确认的条目保持拒绝。
    pub(super) fn p4_migrate_copied_recall_snapshots(&mut self) -> Result<()> {
        let cols: Vec<String> = {
            let mut stmt = self.runtime().prepare("PRAGMA table_info(runtime_recall_turn_items)")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(1))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            rows
        };
        if !["recorded_version_id", "recorded_revision", "recorded_body"]
            .iter().all(|c| cols.iter().any(|x| x == c))
        {
            return Ok(());
        }
        let pending: bool = self.runtime().query_row(
            "SELECT EXISTS(SELECT 1 FROM runtime_recall_turn_items WHERE recorded_body IS NOT NULL)",
            [], |r| r.get(0),
        )?;
        if !pending {
            return Ok(());
        }
        self.ensure_content_reads_allowed()?;
        let tx = RuntimeTx::begin(self.runtime())?;
        let rows: Vec<(String, i64, i64, Option<i64>, Option<i64>, String, String, String)> = {
            let mut stmt = self.runtime().prepare(
                "SELECT i.recall_id,i.item_index,i.object_internal_id,i.recorded_version_id,
                        i.recorded_revision,i.recorded_body,t.member,t.workspace
                 FROM runtime_recall_turn_items i
                 JOIN runtime_recall_turns t ON t.recall_id=i.recall_id
                 WHERE i.recorded_body IS NOT NULL",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?))
            })?.collect::<std::result::Result<Vec<_>, _>>()?;
            rows
        };
        for (rid, idx, object, version, revision, body, member, workspace) in rows {
            if let Some(version) = version {
                if !self.is_forgotten(object)? {
                    if let Some(v) = self.get_version(version)? {
                        if v.object_internal_id == object && v.body.as_deref() == Some(body.as_str()) {
                            let stored: Option<String> = self.core().query_row(
                                "SELECT workspace FROM memory_layer_scope WHERE object_internal_id=?1 AND member=?2",
                                params![object, member], |r| r.get(0),
                            ).optional()?;
                            if let Some(stored) = stored {
                                if self.p4_scope_matches(&member, &workspace, &stored)? {
                                    self.runtime().execute(
                                        "INSERT OR IGNORE INTO runtime_recall_turn_versions(
                                         recall_id,item_index,object_internal_id,version_internal_id,content_revision,
                                         body_sha1,scope_member,scope_workspace,visible_at_injection)
                                         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,1)",
                                        params![rid,idx,object,version,revision,digest(&body),member,stored],
                                    )?;
                                }
                            }
                        }
                    }
                }
            }
        }
        self.runtime().execute(
            "UPDATE runtime_recall_turn_items SET recorded_body=NULL WHERE recorded_body IS NOT NULL",
            [],
        )?;
        tx.commit()?;
        self.runtime().execute_batch("PRAGMA secure_delete=ON;")?;
        crate::store::scrub_core_wal_and_freelist(self.runtime())?;
        Ok(())
    }
}

impl MemoryStore {
    fn p4_turn_workspace_matches(&self, member: &str, a: &str, b: &str) -> Result<bool> {
        if a == b {
            return Ok(true);
        }
        let ra = self.p4_recall_scope(member, a)?;
        let rb = self.p4_recall_scope(member, b)?;
        match (ra, rb) {
            (Some(x), Some(y)) => Ok(x.0 == y.0),
            (None, None) => same_scope(a, b),
            _ => Ok(false),
        }
    }

    fn p4_matching_turns(
        &self, host: &str, member: &str, workspace: &str, session: &str, turn: &str,
    ) -> Result<Vec<Turn>> {
        let sql = format!(
            "{TURN_SELECT} WHERE host=?1 AND member=?2 AND session_id=?3 AND turn_id=?4 ORDER BY created_at_ms,recall_id"
        );
        let mut stmt = self.runtime().prepare(&sql)?;
        let rows = stmt
            .query_map(params![host, member, session, turn], map_turn)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut out = Vec::new();
        for row in rows {
            if self.p4_turn_workspace_matches(member, &row.workspace, workspace)? {
                out.push(row);
            }
        }
        Ok(out)
    }

    /// #160 记录本轮实际注入的召回结果快照到 runtime.db（被动注入不加热；零命中也必须落盘以防沿用上一轮）。
    /// 绑定记录时每个对象的精确版本。宿主若在读取与记录之间可能并发编辑，应使用
    /// record_injected_recall_versions 传入实际注入的版本。
    pub fn record_injected_recall_turn(
        &mut self,
        ctx: &RecallTurnContext,
        hit_object_ids: &[i64],
        expires_at_ms: Option<i64>,
    ) -> Result<RecordedRecallTurn> {
        let items: Vec<(i64, Option<i64>)> = hit_object_ids.iter().map(|&id| (id, None)).collect();
        self.p4_record_injected(ctx, &items, expires_at_ms)
    }

    /// 记录宿主明确提供的实际注入版本。版本不存在或不属于该对象时拒绝。
    pub fn record_injected_recall_versions(
        &mut self,
        ctx: &RecallTurnContext,
        items: &[InjectedRecallVersion],
        expires_at_ms: Option<i64>,
    ) -> Result<RecordedRecallTurn> {
        let items: Vec<(i64, Option<i64>)> = items
            .iter()
            .map(|i| (i.object_internal_id, Some(i.version_internal_id)))
            .collect();
        self.p4_record_injected(ctx, &items, expires_at_ms)
    }

    fn p4_record_injected(
        &mut self,
        ctx: &RecallTurnContext,
        items: &[(i64, Option<i64>)],
        expires_at_ms: Option<i64>,
    ) -> Result<RecordedRecallTurn> {
        self.init_phase4()?;
        self.ensure_content_reads_allowed()?;
        let host = validate_non_empty("host", &ctx.host)?;
        let member = validate_non_empty("member", &ctx.member)?;
        let workspace = validate_non_empty("workspace", &ctx.workspace)?;
        let session = validate_non_empty("session_id", &ctx.session_id)?;
        let turn = validate_non_empty("turn_id", &ctx.turn_id)?;

        let tx = RuntimeTx::begin(self.runtime())?;
        let now = self.now_ms();
        let registered = self.p4_recall_scope(member, workspace)?;
        if let Some((_, _, _, archived, allowed)) = &registered {
            if !*allowed {
                return Err(MemoryError::Forbidden("member has no access to this workspace".into()));
            }
            if *archived {
                return Err(MemoryError::Conflict("current workspace is archived".into()));
            }
        }

        let mut seq: i64 = self.runtime().query_row(
            "SELECT COUNT(*) + 1 FROM runtime_recall_turns", [], |r| r.get(0),
        )?;
        let recall_id = loop {
            let candidate = format!("RC-{now}-{seq:04}");
            let used: bool = self.runtime().query_row(
                "SELECT EXISTS(SELECT 1 FROM runtime_recall_turns WHERE recall_id=?1)",
                [&candidate], |r| r.get(0),
            )?;
            let used_core: bool = self.core().query_row(
                "SELECT EXISTS(SELECT 1 FROM recall_expansion_ledger WHERE recall_id=?1)",
                [&candidate], |r| r.get(0),
            )?;
            if !used && !used_core {
                break candidate;
            }
            seq += 1;
        };

        let old = self.p4_matching_turns(host, member, workspace, session, turn)?;
        for old in old {
            // 旧运行库中已经展开过的条目，在替换轮次前迁移到核心幂等账本。
            let expanded: Vec<i64> = {
                let mut stmt = self.runtime().prepare(
                    "SELECT object_internal_id FROM runtime_recall_expansions WHERE recall_id=?1",
                )?;
                let rows = stmt.query_map([&old.recall_id], |r| r.get::<_, i64>(0))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                rows
            };
            for id in expanded {
                if !self.is_forgotten(id)? {
                    let key = self.p4_expansion_key(&old)?;
                    self.core().execute(
                        "INSERT OR IGNORE INTO recall_expansion_ledger
                         (recall_id,object_internal_id,turn_key,expanded_at_ms,heated,heat)
                         VALUES (?1,?2,?3,?4,0,0)",
                        params![old.recall_id, id, key, now],
                    )?;
                }
            }
            for table in [
                "runtime_recall_turn_items",
                "runtime_recall_turn_versions",
                "runtime_recall_turn_scopes",
                "runtime_recall_expansions",
                "runtime_recall_turns",
            ] {
                self.runtime().execute(
                    &format!("DELETE FROM {table} WHERE recall_id=?1"),
                    [&old.recall_id],
                )?;
            }
        }

        self.runtime().execute(
            "INSERT INTO runtime_recall_turns(
                recall_id,host,member,workspace,session_id,turn_id,created_at_ms,expires_at_ms
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![recall_id, host, member, workspace, session, turn, now, expires_at_ms],
        )?;
        self.runtime().execute(
            "INSERT INTO runtime_recall_turn_scopes(recall_id,workspace_internal_id,expired) VALUES (?1,?2,0)",
            params![recall_id, registered.as_ref().map(|r| r.0)],
        )?;

        for (idx, &(object, explicit)) in items.iter().enumerate() {
            // 单条 SQL 读取一致的对象、版本和归属快照。
            let row: Option<(Option<i64>, i64, Option<String>, Option<String>, bool,
                             Option<String>, Option<String>, Option<i64>)> = self.core().query_row(
                "SELECT v.internal_id,o.content_revision,o.body,v.body,
                        (o.deleted<>0 OR o.forgotten<>0),
                        s.member,s.workspace,v.object_internal_id
                 FROM content_objects o
                 LEFT JOIN versions v ON v.internal_id=COALESCE(?2,o.current_version_internal_id)
                 LEFT JOIN memory_layer_scope s ON s.object_internal_id=o.internal_id
                 WHERE o.internal_id=?1",
                params![object, explicit],
                |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?)),
            ).optional()?;

            let forgotten = self.is_forgotten(object)?;
            let mut pointer = Pointer {
                object,
                version: None,
                hash: None,
                scope_member: None,
                scope_workspace: None,
                visible: false,
            };
            let mut revision = None;
            if let Some((version, rev, current_body, version_body, unavailable, sm, sw, owner)) = row {
                revision = Some(rev);
                pointer.scope_member = sm.clone();
                pointer.scope_workspace = sw.clone();
                if let Some(v) = explicit {
                    if version != Some(v) || owner != Some(object) || version_body.is_none()
                        || unavailable || forgotten
                    {
                        return Err(ambiguous(format!(
                            "injected version {v} is unavailable or does not belong to memory {object}"
                        )));
                    }
                }
                let scope_ok = match (&sm, &sw) {
                    (Some(m), Some(w)) if m == member && m!="shared" => self.p4_scope_matches(member, workspace, w)?,
                    (Some(m), Some(_)) if m=="shared" => crate::recall_service_scope::shared_visible(self,object,
                        &crate::recall_service_scope::ServiceScope{member:member.to_string(),workspace:workspace.to_string()})?,
                    _ => false,
                };
                if !unavailable && !forgotten && current_body.is_some() && scope_ok
                    && !crate::st_semantic_guard::pending_st_semantic_review(self,object,version)? {
                    if let (Some(v), Some(vb)) = (version, version_body.as_ref()) {
                        if owner == Some(object)
                            && (explicit.is_some() || current_body.as_ref() == Some(vb))
                        {
                            pointer.version = Some(v);
                            pointer.hash = Some(digest(vb));
                            pointer.visible = true;
                        }
                    }
                }
                if explicit.is_some() && !pointer.visible {
                    return Err(MemoryError::Forbidden(
                        "injected version is outside the requested member/workspace scope".into(),
                    ));
                }
            } else if explicit.is_some() {
                return Err(MemoryError::NotFound(format!("memory {object} not found")));
            }

            self.runtime().execute(
                "INSERT INTO runtime_recall_turn_items(recall_id,item_index,object_internal_id)
                 VALUES (?1,?2,?3)",
                params![recall_id, (idx + 1) as i64, object],
            )?;
            self.runtime().execute(
                "INSERT INTO runtime_recall_turn_versions(
                    recall_id,item_index,object_internal_id,version_internal_id,content_revision,
                    body_sha1,scope_member,scope_workspace,visible_at_injection)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![
                    recall_id, (idx + 1) as i64, pointer.object, pointer.version, revision,
                    pointer.hash, pointer.scope_member, pointer.scope_workspace,
                    pointer.visible as i64
                ],
            )?;
        }
        // 实际注入表示一次会话活动；被动记录不加热。
        self.add_memory_activity_at(now)?;
        tx.commit()?;
        Ok(RecordedRecallTurn {
            recall_id,
            item_count: items.len(),
            created_at_ms: now,
            expires_at_ms,
        })
    }

    fn p4_expansion_key(&self, t: &Turn) -> Result<String> {
        let ws = match self.p4_recall_scope(&t.member, &t.workspace)? {
            Some((_, stable, _, _, _)) => stable,
            None => {
                if crate::workspace_path::normalize_abs_path(&t.workspace).is_ok() {
                    crate::workspace_path::key(&t.workspace)?
                } else {
                    t.workspace.clone()
                }
            }
        };
        Ok(encode_key(&[&t.host, &t.member, &ws, &t.session_id, &t.turn_id]))
    }

    fn p4_resolve_injected(
        &self,
        turn: &Turn,
        idx: usize,
        obj_id: i64,
        policy: &RecallPolicy,
    ) -> Result<Resolved> {
        let now = self.now_ms();
        if self.is_forgotten(obj_id)? || crate::st_semantic_guard::pending_st_semantic_review(self,obj_id,None)? {
            return Ok(Resolved::Unavailable);
        }
        let Some(obj) = self.get_object(obj_id)? else {
            return Ok(Resolved::Unavailable);
        };
        if obj.deleted || obj.forgotten || obj.body.is_none() {
            return Ok(Resolved::Unavailable);
        }
        let stored: Option<(String,String)> = self.core().query_row(
            "SELECT member,workspace FROM memory_layer_scope WHERE object_internal_id=?1 AND (member=?2 OR member='shared')",
            params![obj_id, turn.member], |r| Ok((r.get(0)?,r.get(1)?)),
        ).optional()?;
        let Some((owner,stored)) = stored else {
            return Ok(Resolved::Unavailable);
        };
        let visible=if owner=="shared"{crate::recall_service_scope::shared_visible(self,obj_id,&crate::recall_service_scope::ServiceScope{
            member:turn.member.clone(),workspace:turn.workspace.clone()})?}else{self.p4_scope_matches(&turn.member,&turn.workspace,&stored)?};
        if !visible {
            return Ok(Resolved::Unavailable);
        }
        let registered = self.p4_recall_scope(&turn.member, &turn.workspace)?;
        if let Some((wid, _, _, archived, allowed)) = &registered {
            let workspace_obj = self.get_object(*wid)?;
            if !*allowed || *archived
                || workspace_obj.map_or(true, |w| w.deleted || w.forgotten)
            {
                return Ok(Resolved::Unavailable);
            }
        }
        let snapshot_ws: Option<(Option<i64>, bool)> = self.runtime().query_row(
            "SELECT workspace_internal_id,expired FROM runtime_recall_turn_scopes WHERE recall_id=?1",
            [&turn.recall_id], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
        ).optional()?;
        if let Some((Some(original), _)) = snapshot_ws {
            if registered.as_ref().map(|r| r.0) != Some(original) {
                return Ok(Resolved::Unavailable);
            }
        }
        if crate::recall_ext::expansion_expired(self, &obj, now, policy)? {
            return Ok(Resolved::Unavailable);
        }
        if MemoryLayer::from_prefix(obj.prefix).is_none() {
            return Ok(Resolved::Unavailable);
        }

        let pointer: Option<Pointer> = self.runtime().query_row(
            "SELECT object_internal_id,version_internal_id,body_sha1,scope_member,scope_workspace,visible_at_injection
             FROM runtime_recall_turn_versions WHERE recall_id=?1 AND item_index=?2",
            params![turn.recall_id, idx as i64],
            |r| Ok(Pointer {
                object: r.get(0)?,
                version: r.get(1)?,
                hash: r.get(2)?,
                scope_member: r.get(3)?,
                scope_workspace: r.get(4)?,
                visible: r.get::<_, i64>(5)? != 0,
            }),
        ).optional()?;
        let Some(pointer) = pointer else {
            return Err(ambiguous(format!(
                "recall snapshot {} item {idx} has no injected version; refusing to substitute current content",
                turn.recall_id
            )));
        };
        if pointer.object != obj_id {
            return Err(ambiguous("recall snapshot item does not match its version pointer"));
        }
        if !pointer.visible {
            return Err(ambiguous(format!(
                "recall snapshot {} item {idx} was not verifiably injected; refusing to substitute content",
                turn.recall_id
            )));
        }
        if pointer.scope_member.as_deref() != Some(owner.as_str()) {
            return Ok(Resolved::Unavailable);
        }
        let Some(original_scope) = pointer.scope_workspace.as_deref() else {
            return Err(ambiguous("recall snapshot has no original scope"));
        };
        let current_registered = self.p4_recall_scope(&turn.member, &stored)?;
        let same_original = if original_scope == stored {
            true
        } else if let Some((_, stable, path, _, _)) = &current_registered {
            original_scope == *stable || same_scope(original_scope, path)?
        } else {
            same_scope(original_scope, &stored)?
        };
        if !same_original {
            return Ok(Resolved::Unavailable);
        }

        let (Some(version_id), Some(expected_hash)) = (pointer.version, pointer.hash) else {
            return Err(ambiguous("recall snapshot version pointer is incomplete"));
        };
        if crate::st_semantic_guard::pending_st_semantic_review(self,obj_id,Some(version_id))? {return Ok(Resolved::Unavailable)}
        let Some(version) = self.get_version(version_id)? else {
            return Err(ambiguous(format!(
                "injected version {version_id} is missing; refusing to substitute current content"
            )));
        };
        if version.object_internal_id != obj_id {
            return Err(ambiguous("injected version belongs to a different memory"));
        }
        let Some(body) = version.body else {
            return Ok(Resolved::Unavailable);
        };
        if digest(&body) != expected_hash {
            return Err(ambiguous(format!(
                "injected version {version_id} has changed; refusing to substitute content"
            )));
        }
        Ok(Resolved::Body(body))
    }

    fn p4_check_turn_time(&self, turn: &Turn) -> Result<bool> {
        let now = self.now_ms();
        if now < 0 {
            return Err(invalid("service timestamp must be non-negative"));
        }
        if now < turn.created_at_ms {
            return Err(MemoryError::Conflict(
                "service clock precedes recorded recall turn".into(),
            ));
        }
        let marked: bool = self.runtime().query_row(
            "SELECT COALESCE((SELECT expired FROM runtime_recall_turn_scopes WHERE recall_id=?1),0)",
            [&turn.recall_id], |r| r.get::<_, i64>(0),
        )? != 0;
        Ok(marked || turn.expires_at_ms.map_or(false, |exp| now >= exp))
    }

    fn p4_lookup_turn(&self, req: &RecallCurrentRequest) -> Result<Turn> {
        let host = validate_non_empty("host", &req.host)?;
        let member = validate_non_empty("member", &req.member)?;
        let workspace = validate_non_empty("workspace", &req.workspace)?;
        let session = validate_non_empty("session_id", &req.session_id)?;
        match (&req.recall_id, &req.turn_id) {
            (Some(rid), tid) => {
                let sql = format!("{TURN_SELECT} WHERE recall_id=?1");
                let turn = self.runtime().query_row(&sql, [rid], map_turn).optional()?
                    .ok_or_else(|| MemoryError::NotFound(format!("recallId not found: {rid}")))?;
                if turn.host != host || turn.member != member || turn.session_id != session
                    || !self.p4_turn_workspace_matches(member, &turn.workspace, workspace)?
                {
                    return Err(MemoryError::Forbidden(
                        "recallId does not match caller host/member/workspace/session scope".into(),
                    ));
                }
                if let Some(tid) = tid {
                    if *tid != turn.turn_id {
                        return Err(MemoryError::Forbidden(
                            "recallId does not match requested turn".into(),
                        ));
                    }
                }
                Ok(turn)
            }
            (None, Some(tid)) => {
                let mut turns = self.p4_matching_turns(host, member, workspace, session, tid)?;
                match turns.len() {
                    0 => Err(MemoryError::NotFound(
                        "no injected recall turn recorded for this host/member/workspace/session/turn".into(),
                    )),
                    1 => Ok(turns.remove(0)),
                    _ => Err(ambiguous("ambiguous recall lookup: multiple injected turns; provide recallId")),
                }
            }
            (None, None) => Err(invalid("ambiguous recall lookup: provide turn_id or recall_id")),
        }
    }

    /// #160 memory_recall_current：只读取本轮注入时记录的精确版本，绝不重新搜库。
    pub fn memory_recall_current(
        &mut self,
        req: &RecallCurrentRequest,
        policy: &RecallPolicy,
    ) -> Result<RecallCurrentResult> {
        self.init_phase4()?;
        self.ensure_content_reads_allowed()?;
        self.runtime().execute_batch("BEGIN IMMEDIATE")?;
        // 回调式作用域保证任何提前返回都释放运行库事务。
        let mut guard = RuntimeGuard { store: self as *mut MemoryStore, active: true };
        let out = self.memory_recall_current_inner(req, policy);
        guard.active = false;
        match out {
            Ok(v) => {
                if !self.runtime().is_autocommit() {
                    if let Err(e) = self.runtime().execute_batch("COMMIT") {
                        let _ = self.runtime().execute_batch("ROLLBACK");
                        return Err(e.into());
                    }
                }
                Ok(v)
            }
            Err(e) => {
                if !self.runtime().is_autocommit() {
                    let _ = self.runtime().execute_batch("ROLLBACK");
                }
                Err(e)
            }
        }
    }

    fn memory_recall_current_inner(
        &mut self,
        req: &RecallCurrentRequest,
        policy: &RecallPolicy,
    ) -> Result<RecallCurrentResult> {
        let turn = self.p4_lookup_turn(req)?;
        let registered = self.p4_recall_scope(&turn.member, &turn.workspace)?;
        if let Some((wid, _, _, archived, allowed)) = &registered {
            if !*allowed {
                return Err(MemoryError::Forbidden("member has no access to this workspace".into()));
            }
            if *archived {
                return Err(MemoryError::Conflict("current workspace is archived".into()));
            }
            let w = self.get_object(*wid)?;
            if w.map_or(true, |o| o.deleted || o.forgotten) {
                return Err(MemoryError::Forbidden("current workspace is unavailable".into()));
            }
        }
        let original: Option<Option<i64>> = self.runtime().query_row(
            "SELECT workspace_internal_id FROM runtime_recall_turn_scopes WHERE recall_id=?1",
            [&turn.recall_id], |r| r.get(0),
        ).optional()?;
        if let Some(Some(original)) = original {
            if registered.as_ref().map(|r| r.0) != Some(original) {
                return Err(MemoryError::Forbidden(
                    "workspace identity changed since this recall turn was injected".into(),
                ));
            }
        }

        if self.p4_check_turn_time(&turn)? {
            self.runtime().execute(
                "INSERT INTO runtime_recall_turn_scopes(recall_id,workspace_internal_id,expired)
                 VALUES (?1,?2,1)
                 ON CONFLICT(recall_id) DO UPDATE SET expired=1",
                params![turn.recall_id, registered.as_ref().map(|r| r.0)],
            )?;
            self.runtime().execute_batch("COMMIT")?;
            return Err(MemoryError::Conflict(format!(
                "recall snapshot {} has expired", turn.recall_id
            )));
        }
        policy.validate()?;
        let generation = self.ensure_content_reads_allowed()?;

        let all_items: Vec<(usize, i64)> = {
            let mut stmt = self.runtime().prepare(
                "SELECT item_index,object_internal_id FROM runtime_recall_turn_items
                 WHERE recall_id=?1 ORDER BY item_index ASC",
            )?;
            let rows = stmt.query_map([&turn.recall_id], |r| {
                Ok((r.get::<_, i64>(0)? as usize, r.get::<_, i64>(1)?))
            })?.collect::<std::result::Result<Vec<_>, _>>()?;
            rows
        };
        let selected: Vec<usize> = match &req.items {
            Some(sel) => {
                let mut seen = BTreeSet::new();
                let mut ordered = Vec::new();
                for &idx in sel {
                    if idx == 0 || idx > all_items.len() {
                        if all_items.is_empty() {
                            return Err(invalid("item index out of range for empty turn"));
                        }
                        return Err(invalid(format!(
                            "items index {idx} out of 1-based range 1..={}", all_items.len()
                        )));
                    }
                    if seen.insert(idx) {
                        ordered.push(idx);
                    }
                }
                ordered
            }
            None => all_items.iter().map(|(i, _)| *i).collect(),
        };

        // 先解析全部所选条目；任何版本歧义都在加热前拒绝。
        let mut ready = Vec::new();
        let mut filtered_unavailable = 0usize;
        for idx in selected {
            let Some(&(_, obj_id)) = all_items.iter().find(|(i, _)| *i == idx) else {
                return Err(invalid("invalid recall item index"));
            };
            match self.p4_resolve_injected(&turn, idx, obj_id, policy)? {
                Resolved::Body(_) => ready.push((idx, obj_id)),
                Resolved::Unavailable => filtered_unavailable += 1,
            }
        }

        let scope = RecallScope::new(turn.member.clone(), Some(&turn.workspace));
        let turn_key = self.p4_expansion_key(&turn)?;
        let mut expanded = Vec::new();
        for (idx, obj_id) in ready {
            if self.p4_check_turn_time(&turn)? {
                // 已发生的核心加热保留在幂等账本中；过期状态也要持久化。
                self.runtime().execute(
                    "INSERT INTO runtime_recall_turn_scopes(recall_id,workspace_internal_id,expired)
                     VALUES (?1,?2,1)
                     ON CONFLICT(recall_id) DO UPDATE SET expired=1",
                    params![turn.recall_id, registered.as_ref().map(|r| r.0)],
                )?;
                self.runtime().execute_batch("COMMIT")?;
                return Err(MemoryError::Conflict(format!(
                    "recall snapshot {} has expired", turn.recall_id
                )));
            }
            if matches!(self.p4_resolve_injected(&turn, idx, obj_id, policy)?, Resolved::Unavailable) {
                filtered_unavailable += 1;
                continue;
            }
            let legacy_expanded: bool = self.runtime().query_row(
                "SELECT EXISTS(SELECT 1 FROM runtime_recall_expansions
                 WHERE recall_id=?1 AND object_internal_id=?2)",
                params![turn.recall_id, obj_id], |r| r.get(0),
            )?;
            let expansion = crate::recall_ext::ExpansionKey {
                recall_id: &turn.recall_id,
                turn_key: &turn_key,
                legacy_expanded,
            };
            let shared=crate::recall_service_scope::shared_visible(self,obj_id,&crate::recall_service_scope::ServiceScope{
                member:turn.member.clone(),workspace:turn.workspace.clone()})?;
            let outcome=if shared {
                // A read by a different member may expand the pinned version, not
                // heat/modify the separately maintained shared pool.
                let obj=self.get_object(obj_id)?.ok_or_else(||MemoryError::NotFound("shared object unavailable".into()))?;
                crate::recall_ext::AccessOutcome{internal_id:obj_id,heat:obj.heat,temperature:None,
                    expires_at_ms:None,deduped_in_session:true}
            } else {
                crate::recall_ext::access_for_expansion(self, &scope, obj_id, policy, &expansion)?
            };
            let now = self.now_ms();
            self.runtime().execute(
                "INSERT OR IGNORE INTO runtime_recall_expansions(recall_id,object_internal_id,expanded_at_ms)
                 VALUES (?1,?2,?3)",
                params![turn.recall_id, obj_id, now],
            )?;
            let obj = self.get_object(obj_id)?
                .ok_or_else(|| MemoryError::NotFound(format!("memory {obj_id}")))?;
            let Resolved::Body(body) = self.p4_resolve_injected(&turn, idx, obj_id, policy)? else {
                filtered_unavailable += 1;
                continue;
            };
            let Some(layer) = MemoryLayer::from_prefix(obj.prefix) else {
                filtered_unavailable += 1;
                continue;
            };
            expanded.push(ExpandedRecallItem {
                index: idx,
                internal_id: obj.internal_id,
                display_id: obj.display_id,
                layer,
                body,
                heated_this_call: !outcome.deduped_in_session,
                heat: outcome.heat,
            });
        }

        if self.ensure_content_reads_allowed()? != generation {
            return Err(MemoryError::Conflict(
                "forget state changed while expanding recall; retry".into(),
            ));
        }
        if self.p4_check_turn_time(&turn)? {
            self.runtime().execute(
                "INSERT INTO runtime_recall_turn_scopes(recall_id,workspace_internal_id,expired)
                 VALUES (?1,?2,1)
                 ON CONFLICT(recall_id) DO UPDATE SET expired=1",
                params![turn.recall_id, registered.as_ref().map(|r| r.0)],
            )?;
            self.runtime().execute_batch("COMMIT")?;
            return Err(MemoryError::Conflict(format!(
                "recall snapshot {} has expired", turn.recall_id
            )));
        }
        let mut final_items = Vec::new();
        for item in expanded {
            match self.p4_resolve_injected(&turn, item.index, item.internal_id, policy)? {
                Resolved::Body(body) if body == item.body => final_items.push(item),
                Resolved::Body(_) => return Err(ambiguous("injected content changed during expansion")),
                Resolved::Unavailable => filtered_unavailable += 1,
            }
        }
        self.runtime().execute_batch("COMMIT")?;
        Ok(RecallCurrentResult {
            recall_id: turn.recall_id,
            items: final_items,
            filtered_unavailable,
        })
    }
}

/// 仅用于 panic 时回滚；正常路径在返回前解除。
struct RuntimeGuard {
    store: *mut MemoryStore,
    active: bool,
}
impl Drop for RuntimeGuard {
    fn drop(&mut self) {
        if self.active {
            // Safety: guard 仅存在于持有 &mut MemoryStore 的调用期间。
            let store = unsafe { &*self.store };
            if !store.runtime().is_autocommit() {
                let _ = store.runtime().execute_batch("ROLLBACK");
            }
        }
    }
}
