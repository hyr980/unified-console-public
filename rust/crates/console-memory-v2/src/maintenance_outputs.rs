//! Materialize maintenance decisions inside the same transaction as their source receipts.
use super::*;
use crate::{IssuedId, Prefix, SourceInput, WriteContext};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MaintenanceOutput {
    pub layer: String,
    pub body: String,
    pub source_ids: Vec<String>,
}

fn invalid(msg: &str) -> MemoryError {
    MemoryError::InvalidArgument(msg.into())
}

impl MaintenanceOutput {
    fn prefix(&self) -> Result<Prefix> {
        match self.layer.as_str() {
            "short_term" => Ok(Prefix::St),
            "long_term" => Ok(Prefix::Lt),
            "episodic" => Ok(Prefix::Ep),
            _ => Err(invalid("未知维护结果层级")),
        }
    }
}

pub(super) fn validate(
    req: &CommitMaintenanceBatchRequest,
    outputs: &[MaintenanceOutput],
) -> Result<()> {
    use MaintenanceDecisionKind as D;
    use MaintenanceTaskKind as K;
    if req.decision_kind == D::ConflictHold
        || (req.task_kind == K::Review
            && matches!(
                req.decision_kind,
                D::Review | D::Update | D::Correction | D::DifferentPerspective
            ))
        || (req.task_kind == K::Extract && req.decision_kind == D::NoMemory)
    {
        return if outputs.is_empty() {
            Ok(())
        } else {
            Err(invalid("当前决定不能同时写入新记忆"))
        };
    }
    if outputs.is_empty() || outputs.len() > 64 {
        return Err(invalid("必须提交 1–64 条实际维护结果 outputs"));
    }
    let mut bodies = HashSet::new();
    let mut bytes = 0;
    for o in outputs {
        match (req.task_kind, req.decision_kind, o.prefix()?) {
            (K::Extract, D::Extract, Prefix::St | Prefix::Ep)
            | (K::DraftFallback, D::DraftFallback, Prefix::Ep)
            | (K::Consolidate, D::Consolidate, Prefix::Lt) => {}
            _ => return Err(invalid("任务、决定和写入层级不匹配")),
        }
        bytes += o.body.len();
        if o.body.trim().is_empty()
            || o.body.contains('\0')
            || o.body.chars().count() > 16000
            || bytes > 262144
            || !bodies.insert((&o.layer, o.body.trim()))
        {
            return Err(invalid("维护正文为空、重复或过长"));
        }
        if o.source_ids.is_empty()
            || o.source_ids.len() > req.items.len()
            || o.source_ids.iter().collect::<HashSet<_>>().len() != o.source_ids.len()
        {
            return Err(invalid("每条结果必须提供不重复的 sourceIds"));
        }
    }
    Ok(())
}

pub(super) struct Reservation {
    commit: IssuedId,
    object: IssuedId,
    version: IssuedId,
}
pub(super) fn reserve(
    store: &mut MemoryStore,
    outputs: &[MaintenanceOutput],
) -> Result<Vec<Reservation>> {
    if outputs.iter().any(|o| o.layer == "episodic") {
        crate::lane1_topic_event::init_topic_event_tables(store)?
    }
    outputs
        .iter()
        .map(|o| {
            Ok(Reservation {
                commit: store.allocate(Prefix::Cm)?,
                object: store.allocate(o.prefix()?)?,
                version: store.allocate(Prefix::Vr)?,
            })
        })
        .collect()
}

pub(super) fn persist(
    store: &MemoryStore,
    req: &CommitMaintenanceBatchRequest,
    outputs: &[MaintenanceOutput],
    reserved: &[Reservation],
) -> Result<()> {
    let conn = store.core();
    if conn.is_autocommit() {
        return Err(invalid("维护结果必须在批次事务中写入"));
    }
    let mut sources = BTreeMap::new();
    for item in &req.items {
        sources.insert(
            receipt_display_id(store, req.task_kind, item.item_id)?,
            item,
        );
    }
    let mut covered = HashSet::new();
    for (i, (o, ids)) in outputs.iter().zip(reserved).enumerate() {
        let prefix = o.prefix()?;
        let id = ids.object.internal_id;
        let mut ctx = WriteContext {
            note: Some(format!(
                "maintenance {} by {}",
                req.batch_id, req.credentials.member
            )),
            ..Default::default()
        };
        for source in &o.source_ids {
            let item = sources
                .get(source)
                .ok_or_else(|| invalid("sourceIds 只能引用本批次已核验条目"))?;
            covered.insert(source);
            ctx.sources.push(SourceInput {
                source_kind: req.task_kind.as_str().into(),
                source_ref: source.clone(),
                note: Some(item.item_version.clone()),
            });
        }
        crate::store::insert_scoped_object(
            conn,
            prefix,
            &o.body,
            &req.member,
            &req.workspace,
            &ctx,
            &ids.commit,
            &ids.object,
            &ids.version,
            req.now_ms,
        )?;
        if prefix == Prefix::Ep {
            let title = o
                .body
                .trim()
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(80)
                .collect::<String>();
            conn.execute("INSERT INTO lane1_episodic_meta(object_internal_id,owner_member,title,source_refs,is_formal,created_at_ms) VALUES(?1,?2,?3,?4,1,?5)",
                params![id,req.member,title,o.source_ids.join("\n"),req.now_ms])?;
            register_fresh_memory_on_conn(conn, id, &req.member, &req.workspace, req.now_ms)?;
        }
        if req.task_kind == MaintenanceTaskKind::Extract {
            for source in &o.source_ids {
                let item = sources[source];
                let tx = crate::lane2_service_support::transcript_by_id(store, item.item_id)?
                    .ok_or_else(|| invalid("原话已不可用"))?;
                if tx.member != req.member
                    || tx.workspace != req.workspace
                    || tx.source_version != item.item_version
                    || tx.source_status != "active"
                {
                    return Err(MemoryError::Conflict("原话范围或版本已变化".into()));
                }
                conn.execute("INSERT INTO lane2_memory_transcript_refs(memory_internal_id,transcript_internal_id,source_uid,bound_source_version,bound_source_status,bound_at_ms,stale) VALUES(?1,?2,?3,?4,?5,?6,0)",
                    params![id,item.item_id,tx.source_uid,tx.source_version,tx.source_status,req.now_ms])?;
                if prefix == Prefix::Ep {
                    conn.execute("INSERT INTO episodic_evidence(episode_internal_id,transcript_internal_id,linked_at_ms) VALUES(?1,?2,?3)",params![id,item.item_id,req.now_ms])?;
                }
            }
        }
        conn.execute(
            "INSERT INTO lane2_maint_outputs(batch_id,ordinal,display_id) VALUES(?1,?2,?3)",
            params![req.batch_id, i as i64, ids.object.display_id],
        )?;
    }
    if covered.len() != sources.len() {
        return Err(invalid("存在没有对应结果的输入，请分批提交"));
    }
    Ok(())
}

pub fn output_receipts(store: &MemoryStore, batch: &str) -> Result<Vec<String>> {
    let mut q = store
        .core()
        .prepare("SELECT display_id FROM lane2_maint_outputs WHERE batch_id=?1 ORDER BY ordinal")?;
    let rows = q.query_map([batch], |r| r.get(0))?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}
