//! Explicit offline native history projection. No live caller, no change to current body.
use crate::{MemoryStore, MemoryError, Result, Prefix};
use rusqlite::{params,OptionalExtension,TransactionBehavior};
use sha2::{Digest,Sha256};

#[derive(Debug,Clone)]
pub struct VerifiedHistoryRow {
    pub source_row_id:i64,
    pub version_no:i64,
    pub body:String,
    pub archive_time_ms:i64,
    pub exact_source_json:String,
}

impl MemoryStore {
    pub fn project_verified_native_history(&mut self,object_id:i64,source_db:&str,source_parent:&str,
        old_current:i64,evidence:&str,rows:&[VerifiedHistoryRow])->Result<()> {
        let fail=|s:&str|MemoryError::Conflict(format!("native history {source_db}:{source_parent}: {s}"));
        if evidence.trim().is_empty() || old_current<1 || rows.iter().any(|r|
            r.source_row_id<=0 || r.version_no<=0 || r.version_no>=old_current ||
            r.archive_time_ms<=0 || r.archive_time_ms>self.now_ms() || r.exact_source_json.is_empty()) {
            return Err(fail("invalid source evidence/version/time"));
        }
        let mut ordered:Vec<_>=rows.iter().collect();
        ordered.sort_by_key(|r|r.version_no);
        if ordered.windows(2).any(|r|r[0].version_no==r[1].version_no) {
            return Err(fail("duplicate source version"));
        }
        self.core.execute_batch("CREATE TABLE IF NOT EXISTS lane4_native_history_groups(
            object_internal_id INTEGER PRIMARY KEY,source_db TEXT NOT NULL,source_parent TEXT NOT NULL,
            old_current INTEGER NOT NULL,evidence_ref TEXT NOT NULL,initial_version_id INTEGER NOT NULL,
            current_version_id INTEGER NOT NULL,at_projection_revision INTEGER NOT NULL,source_rows INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS lane4_native_history_rows(
            version_internal_id INTEGER PRIMARY KEY,object_internal_id INTEGER NOT NULL,source_row_id INTEGER NOT NULL,
            source_version INTEGER NOT NULL,archive_time_ms INTEGER NOT NULL,source_json_sha256 TEXT NOT NULL,
            evidence_ref TEXT NOT NULL,UNIQUE(object_internal_id,source_version));")?;
        let object=self.get_object(object_id)?.ok_or_else(||fail("missing target"))?;
        if object.forgotten || object.current_version_internal_id.is_none() {
            return Err(fail("target forgotten or lacks current version"));
        }
        let current=object.current_version_internal_id.unwrap();
        let initial:i64=self.core.query_row("SELECT version_internal_id FROM migration_source_keys
            WHERE reserved_internal_id=?1 AND source_db=?2 AND old_id=?3 AND kind='object' AND state='mapped'",
            params![object_id,source_db,source_parent],|r|r.get(0))?;
        let group:Option<(String,String,i64,String,i64,i64,i64,i64)>=self.core.query_row(
            "SELECT source_db,source_parent,old_current,evidence_ref,initial_version_id,current_version_id,
             at_projection_revision,source_rows FROM lane4_native_history_groups WHERE object_internal_id=?1",
            [object_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?))).optional()?;
        if let Some(g)=group{
            if g!=(source_db.into(),source_parent.into(),old_current,evidence.into(),initial,current,
                   object.content_revision,rows.len() as i64){return Err(fail("group replay mismatch"));}
            let initial_no:i64=self.core.query_row("SELECT version_no FROM versions WHERE internal_id=?1 AND object_internal_id=?2",params![initial,object_id],|r|r.get(0))?;
            if initial_no!=old_current{return Err(fail("initial native number mismatch"));}
            for row in ordered {
                let exact:bool=self.core.query_row("SELECT EXISTS(SELECT 1 FROM lane4_native_history_rows h
                    JOIN versions v ON v.internal_id=h.version_internal_id JOIN commits c ON c.internal_id=v.commit_internal_id
                    WHERE h.object_internal_id=?1 AND h.source_row_id=?2 AND h.source_version=?3 AND h.archive_time_ms=?4
                    AND h.source_json_sha256=?5 AND h.evidence_ref=?6 AND v.object_internal_id=?1 AND v.version_no=?3
                    AND v.event_time_ms=?4 AND v.body=?7 AND c.created_at_ms=v.created_at_ms)",
                    params![object_id,row.source_row_id,row.version_no,row.archive_time_ms,Sha256::digest(row.exact_source_json.as_bytes()).iter().map(|b|format!("{b:02x}")).collect::<String>(),evidence,row.body],|r|r.get(0))?;
                if !exact{return Err(fail("historical target replay mismatch"));}
            }
            return Ok(())
        }
        let existing:Vec<_>={
            let mut s=self.core.prepare("SELECT internal_id,version_no FROM versions WHERE object_internal_id=?1 ORDER BY version_no")?;
            let result=s.query_map([object_id],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?)))?.collect::<std::result::Result<Vec<_>,_>>()?;
            result
        };
        if existing.first()!=Some(&(initial,1)) || existing.last().map(|r|r.0)!=Some(current) ||
            existing.iter().enumerate().any(|(i,r)|r.1!=i as i64+1) ||
            old_current.checked_add(existing.len() as i64).is_none(){
            return Err(fail("native current chain cannot safely renumber"));
        }
        // IDs are durably issued before the core transaction; failure burns, never reuses.
        let cm=self.allocate(Prefix::Cm)?;
        let mut ids=Vec::with_capacity(ordered.len());
        for r in &ordered {ids.push(self.allocate_historical_display(Prefix::Vr,r.archive_time_ms)?);}
        let now=self.now_ms();
        let tx=self.core.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let unchanged:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM content_objects WHERE internal_id=?1
            AND current_version_internal_id=?2 AND content_revision=?3 AND forgotten=0)",
            params![object_id,current,object.content_revision],|r|r.get(0))?;
        if !unchanged{return Err(fail("target changed during projection"));}
        tx.execute("INSERT INTO commits(internal_id,display_id,created_at_ms,note) VALUES(?1,?2,?3,?4)",
            params![cm.internal_id,cm.display_id,now,format!("offline verified historical import {source_db}:{source_parent}")])?;
        tx.execute("UPDATE versions SET version_no=version_no+?1 WHERE object_internal_id=?2",params![old_current-1,object_id])?;
        for (row,id) in ordered.into_iter().zip(ids){
            tx.execute("INSERT INTO versions(internal_id,display_id,object_internal_id,version_no,body,created_at_ms,commit_internal_id,event_time_ms)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",params![id.internal_id,id.display_id,object_id,row.version_no,row.body,now,cm.internal_id,row.archive_time_ms])?;
            tx.execute("INSERT INTO lane4_native_history_rows VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![id.internal_id,object_id,row.source_row_id,row.version_no,row.archive_time_ms,Sha256::digest(row.exact_source_json.as_bytes()).iter().map(|b|format!("{b:02x}")).collect::<String>(),evidence])?;
        }
        tx.execute("INSERT INTO lane4_native_history_groups VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![object_id,source_db,source_parent,old_current,evidence,initial,current,object.content_revision,rows.len() as i64])?;
        tx.commit()?;
        Ok(())
    }
}
