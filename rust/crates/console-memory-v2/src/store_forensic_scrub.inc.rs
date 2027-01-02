// Migration forensic copies are not recall objects, but permanent forgetting must
// scrub them in the same durable core transaction. Source identity includes
// namespace + table + old ID and deliberately follows inactive migration mappings.
fn forensic_table(tx:&Transaction<'_>,name:&str)->Result<bool>{
    Ok(tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",[name],|r|r.get(0))?)
}
pub(crate) fn scrub_migrated_forensics_in_tx(tx:&Transaction<'_>,id:i64)->Result<usize>{
    let mut n=0usize;
    // Never use old numeric IDs alone. Without the disposition table only direct
    // globally allocated target IDs may prove ownership of a forensic copy.
    let mapped=forensic_table(tx,"lane4_migration_dispositions")?;
    if forensic_table(tx,"lane4_migration_versions")?{
        n+=tx.execute("UPDATE lane4_migration_versions SET title='[FORGOTTEN]',body='[FORGOTTEN]',reason='[FORGOTTEN]'
         WHERE new_object_internal_id=?1 AND (title!='[FORGOTTEN]' OR body!='[FORGOTTEN]' OR reason!='[FORGOTTEN]')",[id])?;
        if mapped{
            n+=tx.execute("UPDATE lane4_migration_versions AS h SET title='[FORGOTTEN]',body='[FORGOTTEN]',reason='[FORGOTTEN]'
            WHERE EXISTS(SELECT 1 FROM lane4_migration_dispositions d WHERE d.new_internal_id=?1 AND d.source_db=h.source_db
               AND d.old_id=h.old_parent_id AND ((d.source_table='items' AND h.source_table='item_history') OR (d.source_table='memos' AND h.source_table='memos_history')))
              AND (title!='[FORGOTTEN]' OR body!='[FORGOTTEN]' OR reason!='[FORGOTTEN]')",[id])?;
        }
    }
    if forensic_table(tx,"lane4_item_lifecycle_projection")?{
        n+=tx.execute("UPDATE lane4_item_lifecycle_projection SET old_title='[FORGOTTEN]',old_body=NULL,old_summary=NULL,
          source_evidence_ref='[FORGOTTEN]',correction_evidence_ref=NULL WHERE target_internal_id=?1
          AND (old_title!='[FORGOTTEN]' OR old_body IS NOT NULL OR old_summary IS NOT NULL OR source_evidence_ref!='[FORGOTTEN]' OR correction_evidence_ref IS NOT NULL)",[id])?;
        if mapped{
            n+=tx.execute("UPDATE lane4_item_lifecycle_projection AS p SET old_title='[FORGOTTEN]',old_body=NULL,old_summary=NULL,
            source_evidence_ref='[FORGOTTEN]',correction_evidence_ref=NULL WHERE EXISTS(SELECT 1 FROM lane4_migration_dispositions d
            WHERE d.new_internal_id=?1 AND d.source_db=p.source_db AND d.source_table='items' AND d.old_id=p.old_id)
            AND (old_title!='[FORGOTTEN]' OR old_body IS NOT NULL OR old_summary IS NOT NULL OR source_evidence_ref!='[FORGOTTEN]' OR correction_evidence_ref IS NOT NULL)",[id])?;
        }
    }
    if mapped{
        if forensic_table(tx,"lane4_item_correction_evidence")?{
            n+=tx.execute("UPDATE lane4_item_correction_evidence AS e SET corrected_body='[FORGOTTEN]',evidence_ref='[FORGOTTEN]'
                WHERE EXISTS(SELECT 1 FROM lane4_migration_dispositions d WHERE d.new_internal_id=?1 AND d.source_db=e.source_db AND d.source_table='items' AND d.old_id=e.old_id)
                AND (corrected_body!='[FORGOTTEN]' OR evidence_ref!='[FORGOTTEN]')",[id])?;
        }
        if forensic_table(tx,"lane4_migration_audit")?{
            n+=tx.execute("UPDATE lane4_migration_audit AS a SET note='[FORGOTTEN]' WHERE note!='[FORGOTTEN]'
              AND EXISTS(SELECT 1 FROM lane4_migration_dispositions d WHERE d.new_internal_id=?1 AND d.source_db=a.source_db AND d.source_table=a.source_table AND d.old_id=a.old_id)",[id])?;
        }
        // Includes aliases or retired batches of the exact source row. Keep
        // record_sha1, statuses, timestamps and identity, only erase free text.
        n+=tx.execute("UPDATE lane4_migration_dispositions AS a SET evidence_note='[FORGOTTEN]' WHERE evidence_note!='[FORGOTTEN]'
          AND EXISTS(SELECT 1 FROM lane4_migration_dispositions d WHERE d.new_internal_id=?1 AND d.source_db=a.source_db AND d.source_table=a.source_table AND d.old_id=a.old_id)",[id])?;
    }
    if forensic_table(tx,"lane4_tx_source_metadata")?{
        n+=tx.execute("UPDATE lane4_tx_source_metadata SET meta_json=NULL WHERE transcript_internal_id=?1 AND meta_json IS NOT NULL",[id])?;
        if mapped{
            n+=tx.execute("UPDATE lane4_tx_source_metadata AS t SET meta_json=NULL WHERE meta_json IS NOT NULL
              AND EXISTS(SELECT 1 FROM lane4_migration_dispositions d WHERE d.new_internal_id=?1 AND d.source_db=t.source_db AND d.source_table='transcript_messages' AND d.old_id=t.old_id)",[id])?;
        }
    }
    if forensic_table(tx,"lane4_tx_origin_ledger")?{
        n+=tx.execute("UPDATE lane4_tx_origin_ledger SET evidence_ref=NULL WHERE transcript_internal_id=?1 AND evidence_ref IS NOT NULL",[id])?;
        if mapped{
            n+=tx.execute("UPDATE lane4_tx_origin_ledger AS t SET evidence_ref=NULL WHERE evidence_ref IS NOT NULL
            AND EXISTS(SELECT 1 FROM lane4_migration_dispositions d WHERE d.new_internal_id=?1 AND d.source_db=t.source_db AND d.source_table='transcript_messages' AND d.old_id=t.old_id)",[id])?;
        }
    }
    if forensic_table(tx,"lane4_read_projection")?{
        n+=tx.execute("UPDATE lane4_read_projection SET detail='[FORGOTTEN]' WHERE target_internal_id=?1 AND detail!='[FORGOTTEN]'",[id])?;
    }
    if forensic_table(tx,"lane4_migration_thermal_ledger")?{
        n+=tx.execute("UPDATE lane4_migration_thermal_ledger SET proof_json=NULL WHERE target_internal_id=?1 AND proof_json IS NOT NULL",[id])?;
    }
    if forensic_table(tx,"lane4_category_membership")?{
        n+=tx.execute("UPDATE lane4_category_membership SET raw_category='[FORGOTTEN]',evidence_ref=NULL WHERE target_internal_id=?1 AND (raw_category!='[FORGOTTEN]' OR evidence_ref IS NOT NULL)",[id])?;
    }
    // New native history evidence is hash-only. Old experimental B backups may
    // still contain a source_json column; erase it too without guessing schema.
    if forensic_table(tx,"lane4_native_history_rows")?{
        let has_old_payload:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('lane4_native_history_rows') WHERE name='source_json')",[],|r|r.get(0))?;
        n+=tx.execute("UPDATE lane4_native_history_rows SET evidence_ref='[FORGOTTEN]' WHERE object_internal_id=?1 AND evidence_ref!='[FORGOTTEN]'",[id])?;
        if has_old_payload{
            n+=tx.execute("UPDATE lane4_native_history_rows SET source_json='[FORGOTTEN]' WHERE object_internal_id=?1 AND source_json!='[FORGOTTEN]'",[id])?;
        }
    }
    for (table,sql) in [
      ("lane4_tx_time_evidence","UPDATE lane4_tx_time_evidence SET time_evidence_ref='[FORGOTTEN]' WHERE transcript_internal_id=?1 AND time_evidence_ref!='[FORGOTTEN]'"),
      ("lane4_native_history_groups","UPDATE lane4_native_history_groups SET evidence_ref='[FORGOTTEN]' WHERE object_internal_id=?1 AND evidence_ref!='[FORGOTTEN]'"),
      ("lane4_native_history_status_snapshots","UPDATE lane4_native_history_status_snapshots SET evidence_ref='[FORGOTTEN]' WHERE object_internal_id=?1 AND evidence_ref!='[FORGOTTEN]'"),
      ("lane4_handover_scope_evidence","UPDATE lane4_handover_scope_evidence SET evidence_ref='[FORGOTTEN]' WHERE target_internal_id=?1 AND evidence_ref!='[FORGOTTEN]'"),
      ("lane4_memo_scope_evidence","UPDATE lane4_memo_scope_evidence SET evidence_ref='[FORGOTTEN]' WHERE target_internal_id=?1 AND evidence_ref!='[FORGOTTEN]'"),
      ("lane4_event_scope_evidence","UPDATE lane4_event_scope_evidence SET evidence_ref='[FORGOTTEN]' WHERE target_internal_id=?1 AND evidence_ref!='[FORGOTTEN]'"),
      ("lane4_resident_scope_evidence","UPDATE lane4_resident_scope_evidence SET evidence_ref='[FORGOTTEN]' WHERE target_internal_id=?1 AND evidence_ref!='[FORGOTTEN]'"),
      ("lane4_shared_scope_evidence","UPDATE lane4_shared_scope_evidence SET evidence_ref='[FORGOTTEN]' WHERE target_internal_id=?1 AND evidence_ref!='[FORGOTTEN]'"),
      ("memory_shared_scope","UPDATE memory_shared_scope SET evidence_ref=NULL WHERE object_internal_id=?1 AND evidence_ref IS NOT NULL"),
      ("memory_member_global_scope","UPDATE memory_member_global_scope SET evidence_ref='[FORGOTTEN]' WHERE object_internal_id=?1 AND evidence_ref!='[FORGOTTEN]'"),
    ]{if forensic_table(tx,table)?{n+=tx.execute(sql,[id])?;}}
    Ok(n)
}

// Whole-source sealed migration must never reconstruct an old source identity
// that has ever been mapped to a permanent forget. An independently restored
// target anchor takes precedence, including inactive dispositions.
impl MemoryStore {
    pub fn ensure_migration_source_not_forgotten(&self,source_db:&str)->Result<()> {
        self.ensure_content_reads_allowed()?;
        let exists:bool=self.core.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='lane4_migration_dispositions')",[],|r|r.get(0))?;
        if !exists{return Ok(())}
        let blocked:Option<(String,String)>=self.core.query_row(
          "SELECT d.source_table,d.old_id FROM lane4_migration_dispositions d JOIN forget_records f ON f.object_internal_id=d.new_internal_id WHERE d.source_db=?1 LIMIT 1",
          [source_db],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        let deny=|(table,old):(String,String)|MemoryError::Forbidden(format!("offline source protected by permanent forget: {source_db}/{table}/{old}; replay blocked"));
        if let Some(key)=blocked{return Err(deny(key))}
        let anchor=self.load_anchor_tombstone_ids()?;
        if anchor.is_empty(){return Ok(())}
        let mut q=self.core.prepare("SELECT source_table,old_id,new_internal_id FROM lane4_migration_dispositions WHERE source_db=?1 AND new_internal_id IS NOT NULL")?;
        let rows=q.query_map([source_db],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?)))?;
        for row in rows{
            let (table,old,id)=row?;
            if anchor.contains(&id){return Err(deny((table,old)))}
        }
        Ok(())
    }
}
