// SPDX-License-Identifier: GPL-3.0-only
//! Imported competition ST may retain a historic multi-sentence shape until
//! explicitly corrected. Explicit reads remain possible; auto recall never
//! treats these as compliant native ST.
use rusqlite::OptionalExtension;
use crate::{MemoryStore,Result};

pub fn table_exists(store:&MemoryStore)->Result<bool>{table_exists_conn(store.core())}
fn table_exists_conn(conn:&rusqlite::Connection)->Result<bool>{
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='lane4_item_lifecycle_projection')",[],|r|r.get(0))?)
}
/// If there is an opted-in imported lifecycle marker for this ST, only a
/// verified corrected *current* revision+VR and nonblank evidence release it.
pub fn pending_st_semantic_review(store:&MemoryStore,id:i64,requested_version:Option<i64>)->Result<bool>{
    pending_st_semantic_review_on_conn(store.core(),id,requested_version)
}
pub(crate) fn pending_st_semantic_review_on_conn(conn:&rusqlite::Connection,id:i64,requested_version:Option<i64>)->Result<bool>{
    if !table_exists_conn(conn)?{return Ok(false)}
    let row:Option<(String,String,String,Option<String>,i64,i64,i64,Option<i64>)>=conn.query_row(
        "SELECT p.new_layer,p.semantic_state,p.source_evidence_ref,p.correction_evidence_ref,p.content_revision,p.version_internal_id,
           o.content_revision,o.current_version_internal_id FROM lane4_item_lifecycle_projection p
           JOIN content_objects o ON o.internal_id=p.target_internal_id WHERE o.internal_id=?1 AND o.prefix='ST'",
        [id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?))).optional()?;
    let Some((layer,state,source,correction,revision,version,current_revision,current_version))=row else{return Ok(false)};
    Ok(!(layer=="short_term"&&state=="verified_corrected"&&!source.trim().is_empty()
      && correction.as_deref().is_some_and(|v|!v.trim().is_empty())
      && revision==current_revision&&Some(version)==current_version
      && requested_version.is_none_or(|v|v==version)))
}
