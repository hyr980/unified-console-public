// Preserve exact legacy and derived source meta, independent of normalized formal status.
type TxSourceMeta = (String, String, Option<String>, Option<i64>, Option<i64>);
fn tx_source_meta(c: &Connection, old: &str, has_meta: bool) -> Result<TxSourceMeta> {
    let sql = if has_meta {
        "SELECT role,status,meta_json,ingested_at,ts_ms FROM transcript_messages WHERE id=?1"
    } else {
        "SELECT role,status,NULL,ingested_at,ts_ms FROM transcript_messages WHERE id=?1"
    };
    Ok(c.query_row(sql, [old], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })?)
}
fn record_tx_source_metadata(
    store: &MemoryStore,
    c: &Connection,
    db: &str,
    old: &str,
    iid: i64,
    has_meta: bool,
) -> Result<()> {
    let (role, status, meta, ingested, event) = tx_source_meta(c, old, has_meta)?;
    store.core().execute("INSERT INTO lane4_tx_source_metadata(transcript_internal_id,source_db,old_id,legacy_role,legacy_status,meta_json,legacy_ingested_at,legacy_event_time) VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(transcript_internal_id) DO NOTHING",params![iid,db,old,role,status,meta,ingested,event])?;
    if !verify_tx_source_metadata(store, c, db, old, iid, has_meta)? {
        return Err(MemoryError::Conflict(
            "transcript source metadata replay differs".into(),
        ));
    }
    Ok(())
}
fn verify_tx_source_metadata(
    store: &MemoryStore,
    c: &Connection,
    db: &str,
    old: &str,
    iid: i64,
    has_meta: bool,
) -> Result<bool> {
    let (role, status, meta, ingested, event) = tx_source_meta(c, old, has_meta)?;
    Ok(store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_tx_source_metadata WHERE transcript_internal_id=?1 AND source_db=?2 AND old_id=?3 AND legacy_role=?4 AND legacy_status=?5 AND meta_json IS ?6 AND legacy_ingested_at IS ?7 AND legacy_event_time IS ?8)",params![iid,db,old,role,status,meta,ingested,event],|r|r.get(0))?)
}
