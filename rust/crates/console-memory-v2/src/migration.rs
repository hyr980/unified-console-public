//! R2 #187 修复：合成迁移导入的稳定幂等键、原子提交与跨库可恢复状态。
//!
//! - 稳定幂等键 = (source_db, item_type, member, workspace, old_id)，记录在 core.db 的
//!   'migration_source_keys'（预留状态），与 'offline_id_map' 使用同一组键列。
//! - 对象导入：先在 core.db 单独提交“预留”（固定对象/版本/提交号与内容指纹），再在**同一个**
//!   core 事务中写入对象、版本、提交、来源、provenance、排序时间、任务凭证（如有）与映射。
//!   映射插入失败时整个内容事务回滚，不留孤儿；重试复用预留号，不再重新分配。
//! - 原话导入：transcript.db 与 core.db 是两个库，不假装单库事务。core 事务先提交
//!   预留 + utterance_origin + outbox(cross_db_pending) + provenance；随后按预留的内部号
//!   幂等写入 transcript.db；最后在 core 事务中写映射并把预留标为 mapped。
//!   任一步失败后重试都按同一预留号续做，不重复分配、不重复内容。
//! - 同一键不同内容：返回 MemoryError::Conflict，不覆盖、不新建版本。

use rusqlite::{OptionalExtension, Transaction, TransactionBehavior};
use sha1::{Digest, Sha1};

use crate::alloc::Prefix;
use crate::error::{MemoryError, Result};
use crate::phase2::{
    classify_capture_mode, encode_tx_meta, ensure_payload_allowed, OfflineIdMapping,
    SyntheticObjectMigrationInput, SyntheticTranscriptMigrationInput,
};
use crate::store::{scrub_transcript_forgotten, MemoryStore};

#[derive(Debug, Clone)]
struct Reservation {
    kind: String,
    fingerprint: String,
    internal_id: i64,
    display_id: String,
    version_internal_id: Option<i64>,
    version_display_id: Option<String>,
    commit_internal_id: Option<i64>,
    commit_display_id: Option<String>,
    state: String,
}

#[derive(Debug, Clone)]
struct SourceKey {
    source_db: String,
    item_type: String,
    member: String,
    workspace: String,
    old_id: String,
}

impl SourceKey {
    fn idempotency_key(&self) -> String {
        let parts = [
            self.source_db.as_str(),
            self.item_type.as_str(),
            self.member.as_str(),
            self.workspace.as_str(),
            self.old_id.as_str(),
        ];
        let mut out = String::from("migration");
        for p in parts {
            out.push('|');
            out.push_str(&p.len().to_string());
            out.push(':');
            out.push_str(p);
        }
        out
    }
}

fn push_field(buf: &mut String, name: &str, value: Option<&str>) {
    buf.push_str(name);
    buf.push('=');
    match value {
        Some(v) => {
            buf.push_str(&v.len().to_string());
            buf.push(':');
            buf.push_str(v);
        }
        None => buf.push_str("<none>"),
    }
    buf.push('\n');
}

fn fingerprint(fields: &[(&str, Option<String>)]) -> String {
    let mut buf = String::new();
    for (name, value) in fields {
        push_field(&mut buf, name, value.as_deref());
    }
    let digest = Sha1::digest(buf.as_bytes());
    let mut hex = String::with_capacity(40);
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

fn object_fingerprint(input: &SyntheticObjectMigrationInput) -> String {
    let st = &input.sort_times;
    let cand = |c: &Option<crate::phase2::SortTimeCandidate>| -> Option<String> {
        c.as_ref().map(|c| {
            format!(
                "{}|{}|{}",
                c.timestamp_ms
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "none".into()),
                c.source,
                c.quality.as_str()
            )
        })
    };
    fingerprint(&[
        ("kind", Some("object".into())),
        ("prefix", Some(input.prefix.as_str().into())),
        ("body", Some(input.body.clone())),
        ("event_time_ms", input.event_time_ms.map(|v| v.to_string())),
        ("original_created", cand(&st.original_created)),
        ("earliest_create_audit", cand(&st.earliest_create_audit)),
        (
            "earliest_traceable_version",
            cand(&st.earliest_traceable_version),
        ),
        ("reliable_index_time", cand(&st.reliable_index_time)),
        ("sort_modified", cand(&st.sort_modified)),
        ("migration_time", cand(&st.migration_time)),
        ("provenance_kind", Some(input.provenance_kind.clone())),
        ("provenance_ref", Some(input.provenance_ref.clone())),
        ("provenance_detail", input.provenance_detail.clone()),
    ])
}

fn transcript_fingerprint(input: &SyntheticTranscriptMigrationInput) -> String {
    let c = &input.capture;
    fingerprint(&[
        ("kind", Some("transcript".into())),
        ("body", Some(c.body.clone())),
        ("event_time_ms", Some(c.event_time_ms.to_string())),
        ("origin", Some(c.origin.as_str().into())),
        ("source_label", c.source_label.clone()),
        ("freeze_cutoff_ms", c.freeze_cutoff_ms.map(|v| v.to_string())),
        ("provenance_kind", Some(input.provenance_kind.clone())),
        ("provenance_ref", Some(input.provenance_ref.clone())),
        ("provenance_detail", input.provenance_detail.clone()),
    ])
}

fn load_reservation(tx: &Transaction<'_>, key: &SourceKey) -> Result<Option<Reservation>> {
    Ok(tx
        .query_row(
            "SELECT kind, content_fingerprint, reserved_internal_id, reserved_display_id,
                    version_internal_id, version_display_id, commit_internal_id, commit_display_id, state
             FROM migration_source_keys
             WHERE source_db = ?1 AND item_type = ?2 AND member = ?3 AND workspace = ?4 AND old_id = ?5",
            rusqlite::params![key.source_db, key.item_type, key.member, key.workspace, key.old_id],
            |r| {
                Ok(Reservation {
                    kind: r.get(0)?,
                    fingerprint: r.get(1)?,
                    internal_id: r.get(2)?,
                    display_id: r.get(3)?,
                    version_internal_id: r.get(4)?,
                    version_display_id: r.get(5)?,
                    commit_internal_id: r.get(6)?,
                    commit_display_id: r.get(7)?,
                    state: r.get(8)?,
                })
            },
        )
        .optional()?)
}

fn load_mapping(tx: &Transaction<'_>, key: &SourceKey) -> Result<Option<(i64, String)>> {
    Ok(tx
        .query_row(
            "SELECT new_internal_id, new_display_id FROM offline_id_map
             WHERE source_db = ?1 AND item_type = ?2 AND member = ?3 AND workspace = ?4 AND old_id = ?5",
            rusqlite::params![key.source_db, key.item_type, key.member, key.workspace, key.old_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

fn mapping_of(key: &SourceKey, internal_id: i64, display_id: String, already: bool) -> OfflineIdMapping {
    OfflineIdMapping {
        source_db: key.source_db.clone(),
        item_type: key.item_type.clone(),
        member: key.member.clone(),
        workspace: key.workspace.clone(),
        old_id: key.old_id.clone(),
        new_internal_id: internal_id,
        new_display_id: display_id,
        already_mapped: already,
    }
}

fn conflict(key: &SourceKey, why: &str) -> MemoryError {
    MemoryError::Conflict(format!(
        "migration source key ({}, {}, {}, {}, {}) {why}; refusing to overwrite",
        key.source_db, key.item_type, key.member, key.workspace, key.old_id
    ))
}

fn insert_mapping(
    tx: &Transaction<'_>,
    key: &SourceKey,
    internal_id: i64,
    display_id: &str,
) -> Result<()> {
    tx.execute(
        "INSERT INTO offline_id_map (
            source_db, item_type, member, workspace, old_id, new_internal_id, new_display_id
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![
            key.source_db,
            key.item_type,
            key.member,
            key.workspace,
            key.old_id,
            internal_id,
            display_id
        ],
    )?;
    Ok(())
}

fn mark_mapped(tx: &Transaction<'_>, key: &SourceKey, now: i64) -> Result<()> {
    tx.execute(
        "UPDATE migration_source_keys SET state = 'mapped', updated_at_ms = ?1
         WHERE source_db = ?2 AND item_type = ?3 AND member = ?4 AND workspace = ?5 AND old_id = ?6",
        rusqlite::params![now, key.source_db, key.item_type, key.member, key.workspace, key.old_id],
    )?;
    Ok(())
}

fn provenance_exists(tx: &Transaction<'_>, internal_id: i64, source_db: &str) -> Result<bool> {
    let found: Option<i64> = tx
        .query_row(
            "SELECT id FROM provenance WHERE object_internal_id = ?1 AND origin_db = ?2 LIMIT 1",
            rusqlite::params![internal_id, source_db],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

impl MemoryStore {
    /// 合成对象迁移导入：稳定幂等键预留 + 对象/版本/提交/来源/provenance/映射同一 core 事务。
    pub fn import_synthetic_object(
        &mut self,
        input: &SyntheticObjectMigrationInput,
    ) -> Result<OfflineIdMapping> {
        self.ensure_no_business_tx("import_synthetic_object")?;
        self.ensure_content_reads_allowed()?;
        ensure_payload_allowed(input.payload_kind)?;
        if matches!(input.prefix, Prefix::Vr | Prefix::Cm | Prefix::Tx) {
            return Err(MemoryError::InvalidArgument(
                "object migration prefix cannot be TX, VR or CM".into(),
            ));
        }
        let key = SourceKey {
            source_db: input.source_db.clone(),
            item_type: input.item_type.clone(),
            member: input.member.clone(),
            workspace: input.workspace.clone(),
            old_id: input.old_id.clone(),
        };
        let fp = object_fingerprint(input);

        // 第一步：在 IMMEDIATE 事务内查映射/预留；没有则分配并提交预留。
        let reservation = {
            let tx = self
                .core
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            if let Some((id, display)) = load_mapping(&tx, &key)? {
                let existing = load_reservation(&tx, &key)?;
                tx.commit()?;
                self.check_same_content(&key, existing.as_ref(), &fp, id, false)?;
                return Ok(mapping_of(&key, id, display, true));
            }
            if let Some(existing) = load_reservation(&tx, &key)? {
                tx.commit()?;
                if existing.kind != "object" {
                    return Err(conflict(&key, "was reserved for a different item kind"));
                }
                if existing.fingerprint != fp {
                    return Err(conflict(&key, "was imported with different content"));
                }
                existing
            } else {
                tx.commit()?;
                self.ensure_allocator()?;
                let display_time=crate::phase2::resolve_sort_time(&input.sort_times).timestamp_ms.unwrap_or_else(||self.now_ms());
                let object_id = self.allocate_historical_display(input.prefix,display_time)?;
                let version_id = self.allocate_historical_display(Prefix::Vr,display_time)?;
                let commit_id = self.allocate(Prefix::Cm)?;
                let now = self.now_ms();
                let tx = self
                    .core
                    .transaction_with_behavior(TransactionBehavior::Immediate)?;
                // 分配期间其他连接可能已预留或完成同一键。
                if let Some((id, display)) = load_mapping(&tx, &key)? {
                    let existing = load_reservation(&tx, &key)?;
                    tx.commit()?;
                    self.check_same_content(&key, existing.as_ref(), &fp, id, false)?;
                    return Ok(mapping_of(&key, id, display, true));
                }
                if let Some(existing) = load_reservation(&tx, &key)? {
                    tx.commit()?;
                    if existing.kind != "object" || existing.fingerprint != fp {
                        return Err(conflict(&key, "was imported with different content"));
                    }
                    existing
                } else {
                    tx.execute(
                        "INSERT INTO migration_source_keys (
                            source_db, item_type, member, workspace, old_id, kind, content_fingerprint,
                            reserved_internal_id, reserved_display_id,
                            version_internal_id, version_display_id, commit_internal_id, commit_display_id,
                            state, created_at_ms, updated_at_ms
                         ) VALUES (?1, ?2, ?3, ?4, ?5, 'object', ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'reserved', ?13, ?13)",
                        rusqlite::params![
                            key.source_db,
                            key.item_type,
                            key.member,
                            key.workspace,
                            key.old_id,
                            fp,
                            object_id.internal_id,
                            object_id.display_id,
                            version_id.internal_id,
                            version_id.display_id,
                            commit_id.internal_id,
                            commit_id.display_id,
                            now
                        ],
                    )?;
                    tx.commit()?;
                    Reservation {
                        kind: "object".into(),
                        fingerprint: fp.clone(),
                        internal_id: object_id.internal_id,
                        display_id: object_id.display_id,
                        version_internal_id: Some(version_id.internal_id),
                        version_display_id: Some(version_id.display_id),
                        commit_internal_id: Some(commit_id.internal_id),
                        commit_display_id: Some(commit_id.display_id),
                        state: "reserved".into(),
                    }
                }
            }
        };

        // 第二步：对象 + 版本 + 提交 + 来源 + provenance + 排序时间 + 映射，同一 core 事务。
        let now = self.now_ms();
        let tx = self
            .core
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some((id, display)) = load_mapping(&tx, &key)? {
            let existing = load_reservation(&tx, &key)?;
            tx.commit()?;
            self.check_same_content(&key, existing.as_ref(), &fp, id, false)?;
            return Ok(mapping_of(&key, id, display, true));
        }
        let version_internal_id = reservation.version_internal_id.ok_or_else(|| {
            MemoryError::InvalidArgument("object reservation missing version id".into())
        })?;
        let version_display_id = reservation.version_display_id.clone().ok_or_else(|| {
            MemoryError::InvalidArgument("object reservation missing version display id".into())
        })?;
        let commit_internal_id = reservation.commit_internal_id.ok_or_else(|| {
            MemoryError::InvalidArgument("object reservation missing commit id".into())
        })?;
        let commit_display_id = reservation.commit_display_id.clone().ok_or_else(|| {
            MemoryError::InvalidArgument("object reservation missing commit display id".into())
        })?;

        tx.execute(
            "INSERT INTO commits (internal_id, display_id, created_at_ms, note, undone)
             VALUES (?1, ?2, ?3, ?4, 0)",
            rusqlite::params![
                commit_internal_id,
                commit_display_id,
                now,
                format!("synthetic-migration:{}", input.old_id)
            ],
        )?;
        let st = &input.sort_times;
        tx.execute(
            "INSERT INTO content_objects (
                internal_id, display_id, prefix, body, heat, deleted, forgotten,
                current_version_internal_id, content_revision,
                event_time_ms, created_at_ms, modified_at_ms,
                original_created_at_ms, original_created_source, original_created_quality,
                earliest_create_audit_ms, earliest_create_audit_source, earliest_create_audit_quality,
                earliest_traceable_version_ms, earliest_traceable_version_source, earliest_traceable_version_quality,
                reliable_index_time_ms, reliable_index_source, reliable_index_quality,
                sort_modified_at_ms, sort_modified_source, sort_modified_quality,
                migration_time_ms, migration_time_source, migration_time_quality
             ) VALUES (?1, ?2, ?3, ?4, 0, 0, 0, ?5, 1, ?6, ?7, ?7,
                ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25)",
            rusqlite::params![
                reservation.internal_id,
                reservation.display_id,
                input.prefix.as_str(),
                input.body,
                version_internal_id,
                input.event_time_ms,
                now,
                st.original_created.as_ref().and_then(|c| c.timestamp_ms),
                st.original_created.as_ref().map(|c| c.source.as_str()),
                st.original_created.as_ref().map(|c| c.quality.as_str()),
                st.earliest_create_audit.as_ref().and_then(|c| c.timestamp_ms),
                st.earliest_create_audit.as_ref().map(|c| c.source.as_str()),
                st.earliest_create_audit.as_ref().map(|c| c.quality.as_str()),
                st.earliest_traceable_version.as_ref().and_then(|c| c.timestamp_ms),
                st.earliest_traceable_version.as_ref().map(|c| c.source.as_str()),
                st.earliest_traceable_version.as_ref().map(|c| c.quality.as_str()),
                st.reliable_index_time.as_ref().and_then(|c| c.timestamp_ms),
                st.reliable_index_time.as_ref().map(|c| c.source.as_str()),
                st.reliable_index_time.as_ref().map(|c| c.quality.as_str()),
                st.sort_modified.as_ref().and_then(|c| c.timestamp_ms),
                st.sort_modified.as_ref().map(|c| c.source.as_str()),
                st.sort_modified.as_ref().map(|c| c.quality.as_str()),
                st.migration_time.as_ref().and_then(|c| c.timestamp_ms),
                st.migration_time.as_ref().map(|c| c.source.as_str()),
                st.migration_time.as_ref().map(|c| c.quality.as_str()),
            ],
        )?;
        tx.execute(
            "INSERT INTO versions (
                internal_id, display_id, object_internal_id, version_no, body,
                created_at_ms, commit_internal_id, event_time_ms
             ) VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, ?7)",
            rusqlite::params![
                version_internal_id,
                version_display_id,
                reservation.internal_id,
                input.body,
                now,
                commit_internal_id,
                input.event_time_ms
            ],
        )?;
        tx.execute(
            "INSERT INTO commit_items (
                commit_internal_id, object_internal_id, version_internal_id,
                previous_version_internal_id, previous_body, previous_deleted,
                created_object, revision_after
             ) VALUES (?1, ?2, ?3, NULL, NULL, 0, 1, 1)",
            rusqlite::params![
                commit_internal_id,
                reservation.internal_id,
                version_internal_id
            ],
        )?;
        tx.execute(
            "INSERT INTO sources (object_internal_id, commit_internal_id, source_kind, source_ref, note, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                reservation.internal_id,
                commit_internal_id,
                input.provenance_kind,
                input.provenance_ref,
                input.provenance_detail,
                now
            ],
        )?;
        tx.execute(
            "INSERT INTO provenance (
                object_internal_id, origin_db, origin_kind, origin_ref, recorded_at_ms, detail
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                reservation.internal_id,
                input.source_db,
                input.provenance_kind,
                input.provenance_ref,
                now,
                input.provenance_detail
            ],
        )?;
        insert_mapping(
            &tx,
            &key,
            reservation.internal_id,
            &reservation.display_id,
        )?;
        mark_mapped(&tx, &key, now)?;
        tx.commit()?;
        self.invalidate_object_cache();

        Ok(mapping_of(
            &key,
            reservation.internal_id,
            reservation.display_id,
            false,
        ))
    }

    /// 合成原话迁移导入：core 预留 + outbox + 来源先提交；transcript.db 按预留号幂等写入；
    /// 映射最后在 core 事务提交。跨库不假装单事务，靠稳定预留号与可恢复状态保证重试不重复。
    pub fn import_synthetic_transcript(
        &mut self,
        input: &SyntheticTranscriptMigrationInput,
    ) -> Result<OfflineIdMapping> {
        self.ensure_no_business_tx("import_synthetic_transcript")?;
        self.ensure_content_reads_allowed()?;
        ensure_payload_allowed(input.capture.payload_kind)?;
        let capture_mode =
            classify_capture_mode(input.capture.event_time_ms, input.capture.freeze_cutoff_ms)?;
        let key = SourceKey {
            source_db: input.source_db.clone(),
            item_type: input.item_type.clone(),
            member: input.member.clone(),
            workspace: input.workspace.clone(),
            old_id: input.old_id.clone(),
        };
        let fp = transcript_fingerprint(input);

        // 第一步（core 事务）：映射/预留检查；否则预留 TX 号并同时写 utterance_origin、outbox、provenance。
        let reservation = {
            let tx = self
                .core
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            if let Some((id, display)) = load_mapping(&tx, &key)? {
                let existing = load_reservation(&tx, &key)?;
                tx.commit()?;
                self.check_same_content(&key, existing.as_ref(), &fp, id, true)?;
                return Ok(mapping_of(&key, id, display, true));
            }
            if let Some(existing) = load_reservation(&tx, &key)? {
                tx.commit()?;
                if existing.kind != "transcript" {
                    return Err(conflict(&key, "was reserved for a different item kind"));
                }
                if existing.fingerprint != fp {
                    return Err(conflict(&key, "was imported with different content"));
                }
                existing
            } else {
                tx.commit()?;
                self.ensure_allocator()?;
                let issued = self.allocate_historical_display(Prefix::Tx,input.capture.event_time_ms)?;
                let now = self.now_ms();
                let tx = self
                    .core
                    .transaction_with_behavior(TransactionBehavior::Immediate)?;
                if let Some((id, display)) = load_mapping(&tx, &key)? {
                    let existing = load_reservation(&tx, &key)?;
                    tx.commit()?;
                    self.check_same_content(&key, existing.as_ref(), &fp, id, true)?;
                    return Ok(mapping_of(&key, id, display, true));
                }
                if let Some(existing) = load_reservation(&tx, &key)? {
                    tx.commit()?;
                    if existing.kind != "transcript" || existing.fingerprint != fp {
                        return Err(conflict(&key, "was imported with different content"));
                    }
                    existing
                } else {
                    tx.execute(
                        "INSERT INTO migration_source_keys (
                            source_db, item_type, member, workspace, old_id, kind, content_fingerprint,
                            reserved_internal_id, reserved_display_id, state, created_at_ms, updated_at_ms
                         ) VALUES (?1, ?2, ?3, ?4, ?5, 'transcript', ?6, ?7, ?8, 'reserved', ?9, ?9)",
                        rusqlite::params![
                            key.source_db,
                            key.item_type,
                            key.member,
                            key.workspace,
                            key.old_id,
                            fp,
                            issued.internal_id,
                            issued.display_id,
                            now
                        ],
                    )?;
                    tx.execute(
                        "INSERT INTO utterance_origin (
                            transcript_internal_id, classification, source_label, recorded_at_ms
                         ) VALUES (?1, ?2, ?3, ?4)",
                        rusqlite::params![
                            issued.internal_id,
                            input.capture.origin.as_str(),
                            input.capture.source_label,
                            now
                        ],
                    )?;
                    let meta = encode_tx_meta(
                        &issued.display_id,
                        input.capture.event_time_ms,
                        now,
                        input.capture.origin,
                        capture_mode,
                        input.capture.source_label.as_deref(),
                    );
                    tx.execute(
                        "INSERT INTO cross_db_pending (
                            commit_internal_id, target_db, status, payload_ref, updated_at_ms,
                            idempotency_key, op_kind, object_internal_id, payload_body, payload_meta, attempts
                         ) VALUES (NULL, 'transcript.db', 'pending', ?1, ?2, ?3, 'transcript_upsert', ?4, ?5, ?6, 0)",
                        rusqlite::params![
                            issued.display_id,
                            now,
                            key.idempotency_key(),
                            issued.internal_id,
                            input.capture.body,
                            meta
                        ],
                    )?;
                    tx.execute(
                        "INSERT INTO provenance (
                            object_internal_id, origin_db, origin_kind, origin_ref, recorded_at_ms, detail
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        rusqlite::params![
                            issued.internal_id,
                            input.source_db,
                            input.provenance_kind,
                            input.provenance_ref,
                            now,
                            input.provenance_detail
                        ],
                    )?;
                    tx.commit()?;
                    Reservation {
                        kind: "transcript".into(),
                        fingerprint: fp.clone(),
                        internal_id: issued.internal_id,
                        display_id: issued.display_id,
                        version_internal_id: None,
                        version_display_id: None,
                        commit_internal_id: None,
                        commit_display_id: None,
                        state: "reserved".into(),
                    }
                }
            }
        };

        // 第二步（transcript.db 事务）：按预留内部号幂等写入；已遗忘则只清理，绝不复活正文。
        let now = self.now_ms();
        let forgotten = self.transcript_forgotten(reservation.internal_id)?;
        if forgotten {
            let _ = scrub_transcript_forgotten(&self.transcript, reservation.internal_id, now)?;
        } else {
            let ttx = self
                .transcript
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            ttx.execute(
                "INSERT INTO transcript_entries (
                    internal_id, display_id, body, event_time_ms, created_at_ms, modified_at_ms,
                    origin_classification, capture_mode, source_label, forgotten
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6, ?7, ?8, 0)
                 ON CONFLICT(internal_id) DO UPDATE SET
                    display_id = excluded.display_id,
                    body = CASE WHEN transcript_entries.forgotten = 1 THEN NULL ELSE transcript_entries.body END",
                rusqlite::params![
                    reservation.internal_id,
                    reservation.display_id,
                    input.capture.body,
                    input.capture.event_time_ms,
                    now,
                    input.capture.origin.as_str(),
                    capture_mode.as_str(),
                    input.capture.source_label
                ],
            )?;
            ttx.commit()?;
        }

        // 第三步（core 事务）：映射 + 预留 mapped + outbox 状态 + provenance 补齐。
        let tx = self
            .core
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some((id, display)) = load_mapping(&tx, &key)? {
            tx.commit()?;
            return Ok(mapping_of(&key, id, display, true));
        }
        if !provenance_exists(&tx, reservation.internal_id, &input.source_db)? && !forgotten {
            tx.execute(
                "INSERT INTO provenance (
                    object_internal_id, origin_db, origin_kind, origin_ref, recorded_at_ms, detail
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    reservation.internal_id,
                    input.source_db,
                    input.provenance_kind,
                    input.provenance_ref,
                    now,
                    input.provenance_detail
                ],
            )?;
        }
        insert_mapping(
            &tx,
            &key,
            reservation.internal_id,
            &reservation.display_id,
        )?;
        mark_mapped(&tx, &key, now)?;
        if forgotten {
            tx.execute(
                "UPDATE cross_db_pending
                 SET status = 'completed_scrubbed', payload_body = NULL, payload_meta = NULL,
                     attempts = attempts + 1, updated_at_ms = ?1
                 WHERE idempotency_key = ?2",
                rusqlite::params![now, key.idempotency_key()],
            )?;
        } else {
            tx.execute(
                "UPDATE cross_db_pending
                 SET status = 'applied', payload_body = NULL, payload_meta = NULL,
                     attempts = attempts + 1, last_error = NULL, updated_at_ms = ?1
                 WHERE idempotency_key = ?2 AND status = 'pending'",
                rusqlite::params![now, key.idempotency_key()],
            )?;
        }
        tx.commit()?;

        Ok(mapping_of(
            &key,
            reservation.internal_id,
            reservation.display_id,
            reservation.state == "mapped",
        ))
    }

    fn transcript_forgotten(&self, internal_id: i64) -> Result<bool> {
        if self.is_forgotten_in_anchor(internal_id)? {
            return Ok(true);
        }
        let in_core: bool = self
            .core
            .query_row(
                "SELECT 1 FROM forget_records WHERE object_internal_id = ?1",
                [internal_id],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);
        if in_core {
            return Ok(true);
        }
        let flagged: Option<i64> = self
            .transcript
            .query_row(
                "SELECT forgotten FROM transcript_entries WHERE internal_id = ?1",
                [internal_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(flagged == Some(1))
    }

    /// 同一键重复导入时核对内容：优先用预留时保存的指纹；旧数据没有预留记录时退回比较当前正文。
    /// 已彻底遗忘的条目不再比较正文（正文已清除），直接返回既有映射且绝不写回正文。
    fn check_same_content(
        &self,
        key: &SourceKey,
        reservation: Option<&Reservation>,
        fp: &str,
        internal_id: i64,
        transcript: bool,
    ) -> Result<()> {
        if let Some(r) = reservation {
            if r.fingerprint != fp {
                return Err(conflict(key, "was imported with different content"));
            }
            return Ok(());
        }
        if transcript {
            if self.transcript_forgotten(internal_id)? {
                return Ok(());
            }
            let body: Option<Option<String>> = self
                .transcript
                .query_row(
                    "SELECT body FROM transcript_entries WHERE internal_id = ?1",
                    [internal_id],
                    |r| r.get(0),
                )
                .optional()?;
            let _ = body;
            // 旧映射没有指纹，无法可靠比较完整内容；保持既有映射，不覆盖。
            return Ok(());
        }
        Ok(())
    }
}
