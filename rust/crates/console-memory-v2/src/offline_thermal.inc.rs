// Offline-only verified thermal import. Live interpretation belongs to recall_ext.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ThermalProof {
    pub source_db: String,
    pub source_table: String,
    pub old_id: String,
    pub source_body_sha1: String,
    pub member: String,
    pub workspace_key: String,
    pub layer: String,
    pub old_heat: f64,
    pub old_max_heat: f64,
    pub old_full_heat_base: f64,
    pub old_importance: Option<u8>,
    pub old_cold: Option<bool>,
    pub last_effective_anchor_ms: i64,
    pub freeze_cutoff_ms: i64,
    pub already_at_freeze: bool,
    pub effective_elapsed_hours: f64,
    pub old_half_life_effective_hours: Option<f64>,
    pub access_count: Option<i64>,
    pub last_access_ms: Option<i64>,
    pub source_policy_ref: String,
    pub evidence_ref: String,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThermalEvidenceFile {
    pub relative_path: String,
    pub bytes: u64,
    pub sha256: String,
}
fn verify_thermal_evidence_file(root: &Path, plan: &MigrationPlan) -> R<()> {
    match &plan.thermal_evidence_file {
        None if plan.thermal_proofs.is_empty() => Ok(()),
        None => Err(err(
            "verified thermal proofs require hash-bound copied evidence file",
        )),
        Some(f) => {
            if !hash_ok(&f.sha256) || f.bytes == 0 || f.bytes > 128 * 1024 * 1024 {
                return Err(err("thermal evidence file hash/size invalid"));
            }
            let raw = root.join(relpath(&f.relative_path)?);
            no_reparse(&raw)?;
            let p = fs::canonicalize(&raw)?;
            if !inside(&p, root) || !p.is_file() || fs::metadata(&p)?.len() != f.bytes {
                return Err(err("thermal evidence file escaped source root"));
            }
            let data = fs::read(&p)?;
            if data.len() as u64 != f.bytes || !hash_bytes(&data).eq_ignore_ascii_case(&f.sha256) {
                return Err(err("thermal evidence file hash or bytes mismatch"));
            }
            let records: Vec<ThermalProof> = serde_json::from_slice(&data)?;
            if records != plan.thermal_proofs {
                return Err(err("thermal evidence content differs from manifest proofs"));
            }
            Ok(())
        }
    }
}
const THERMAL_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS lane1_heat (
 object_internal_id INTEGER PRIMARY KEY,updated_at_ms INTEGER NOT NULL,
 last_heat REAL NOT NULL,access_count INTEGER NOT NULL DEFAULT 0,last_access_ms INTEGER);
CREATE TABLE IF NOT EXISTS lane1_importance (
 object_internal_id INTEGER PRIMARY KEY,importance INTEGER NOT NULL CHECK(importance BETWEEN 1 AND 5) DEFAULT 3);
CREATE TABLE IF NOT EXISTS lane1_cold_state (
 object_internal_id INTEGER PRIMARY KEY,is_cold INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS lane4_migration_thermal_ledger (
 source_db TEXT NOT NULL,source_table TEXT NOT NULL,old_id TEXT NOT NULL,
 target_internal_id INTEGER NOT NULL UNIQUE,source_body_sha1 TEXT NOT NULL,
 state TEXT NOT NULL CHECK(state IN ('verified','unknown')),
 proof_json TEXT,heat_ratio REAL,is_cold INTEGER,importance INTEGER,rebased_anchor_ms INTEGER,
 PRIMARY KEY(source_db,source_table,old_id));
"#;
type ThermalKey = (String, String, String);
fn thermal_value(p: &ThermalProof, plan: &MigrationPlan) -> R<(f64, Option<bool>)> {
    for s in [
        &p.member,
        &p.workspace_key,
        &p.source_policy_ref,
        &p.evidence_ref,
    ] {
        require(s)?;
    }
    if p.source_body_sha1.len() != 40
        || !p.source_body_sha1.bytes().all(|b| b.is_ascii_hexdigit())
        || !p.old_heat.is_finite()
        || !p.old_max_heat.is_finite()
        || p.old_max_heat <= 0.0
        || !p.old_full_heat_base.is_finite()
        || p.old_full_heat_base <= 0.0
        || p.old_full_heat_base > p.old_max_heat
        || p.old_heat < 0.0
        || p.old_heat > p.old_max_heat
        || !p.effective_elapsed_hours.is_finite()
        || p.effective_elapsed_hours < 0.0
        || p.last_effective_anchor_ms <= 0
        || p.last_effective_anchor_ms > p.freeze_cutoff_ms
        || Some(p.freeze_cutoff_ms) != plan.freeze_cutoff_ms
        || p.freeze_cutoff_ms > plan.migration_now_ms
        || p.old_importance.is_some_and(|i| !(1..=5).contains(&i))
        || p.access_count.is_some_and(|n| n < 0)
        || p.last_access_ms
            .is_some_and(|t| t <= 0 || t > p.freeze_cutoff_ms)
        || (p.already_at_freeze && p.effective_elapsed_hours != 0.0)
    {
        return Err(err("invalid or unsupported thermal evidence values"));
    }
    // Claimed effective elapsed hours cannot exceed wall duration; elapsed must be
    // operator-proven, not generated from wall time or from migration activity.
    if p.effective_elapsed_hours
        > ((p.freeze_cutoff_ms - p.last_effective_anchor_ms) as f64 / 3_600_000.0).ceil() + 1e-9
    {
        return Err(err("thermal elapsed hours exceed source interval"));
    }
    // The old cap can exceed its 100% reference base; never divide by cap.
    let ratio = p.old_heat / p.old_full_heat_base;
    let heat = match p.layer.as_str() {
        "short_term" | "long_term" if !p.already_at_freeze => {
            let half = p
                .old_half_life_effective_hours
                .ok_or_else(|| err("old thermal policy missing"))?;
            if !half.is_finite() || half <= 0.0 {
                return Err(err("old thermal half-life invalid"));
            }
            ratio * 2.0_f64.powf(-p.effective_elapsed_hours / half)
        }
        "short_term" | "long_term" | "episodic" => ratio,
        _ => return Err(err("unsupported thermal layer")),
    };
    // Rebase only after evaluating verified source decay; retain raw over-cap evidence.
    let heat = heat.min(1.0);
    let cold = if p.layer == "long_term" {
        let imp = p
            .old_importance
            .ok_or_else(|| err("LT importance evidence absent"))?;
        Some(if imp >= 4 || heat >= 0.20 {
            false
        } else if heat < 0.05 {
            true
        } else {
            p.old_cold
                .ok_or_else(|| err("LT hysteresis state unproven in 5-20% interval"))?
        })
    } else {
        None
    };
    Ok((heat, cold))
}
fn checked_lifecycle_marker(store: &MemoryStore, iid: i64) -> R<Option<(String, String)>> {
    use rusqlite::OptionalExtension;
    let row:Option<(String,String,i64,i64,i64,i64)>=store.core().query_row("SELECT p.new_layer,p.semantic_state,p.content_revision,p.version_internal_id,o.content_revision,o.current_version_internal_id FROM lane4_item_lifecycle_projection p JOIN content_objects o ON o.internal_id=p.target_internal_id WHERE p.target_internal_id=?1",[iid],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).optional()?;
    match row {
        Some((l, s, a, b, c, d)) if a == c && b == d => Ok(Some((l, s))),
        Some(_) => Err(err("lifecycle current revision/version mismatch")),
        None => Ok(None),
    }
}
fn import_thermal(
    store: &mut MemoryStore,
    plan: &MigrationPlan,
    caches: &[PathBuf],
    workspaces: &BTreeMap<String, i64>,
    create: bool,
) -> R<(usize, usize)> {
    use rusqlite::{params, OptionalExtension};
    if create {
        store.core().execute_batch(THERMAL_SCHEMA)?;
    }
    let mut proofs = BTreeMap::new();
    for p in &plan.thermal_proofs {
        thermal_value(p, plan)?;
        if proofs
            .insert(
                (
                    p.source_db.clone(),
                    p.source_table.clone(),
                    p.old_id.clone(),
                ),
                p,
            )
            .is_some()
        {
            return Err(err("duplicate thermal proof"));
        }
    }
    type Candidate = (ThermalKey, i64, String, String, String, f64);
    let candidates: Vec<Candidate> = {
        let mut q=store.core().prepare("SELECT d.source_db,d.source_table,d.old_id,d.new_internal_id,o.prefix,a.before_sha1,d.disposition,o.heat
 FROM lane4_migration_dispositions d JOIN content_objects o ON o.internal_id=d.new_internal_id
 JOIN lane4_migration_audit a ON a.batch_id=d.batch_id AND a.source_db=d.source_db AND a.source_table=d.source_table AND a.old_id=d.old_id AND a.action='migrate_object'
 WHERE d.active=1 AND d.disposition IN ('verbatim','corrected') AND d.target_status='active' AND d.legacy_status='active'
 AND o.prefix IN ('ST','LT','EP') AND o.deleted=0 AND o.forgotten=0
 AND NOT EXISTS(SELECT 1 FROM lane1_object_archive_state z WHERE z.object_internal_id=o.internal_id AND z.archived<>0)
 ORDER BY d.source_db,d.source_table,d.old_id")?;
        let out = q
            .query_map([], |r| {
                Ok((
                    (r.get(0)?, r.get(1)?, r.get(2)?),
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        out
    };
    let mut verified = 0;
    let mut unknown = 0;
    // Savepoint only covers offline forensic projection and actual thermal values;
    // prior migration is separately resumable. Validate then compare exact state.
    store
        .core()
        .execute_batch("SAVEPOINT offline_thermal_import")?;
    let result = (|| -> R<()> {
        for (key, iid, prefix, body_hash, disp, current_heat) in &candidates {
            let proof = proofs.remove(key);
            let old:Option<(String,Option<String>,Option<f64>,Option<i64>,Option<i64>,Option<i64>,String,i64)>=store.core().query_row(
  "SELECT state,proof_json,heat_ratio,is_cold,importance,rebased_anchor_ms,source_body_sha1,target_internal_id FROM lane4_migration_thermal_ledger WHERE source_db=?1 AND source_table=?2 AND old_id=?3",params![key.0,key.1,key.2],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?))).optional()?;
            let actual:Option<(i64,f64,i64,Option<i64>)>=store.core().query_row("SELECT updated_at_ms,last_heat,access_count,last_access_ms FROM lane1_heat WHERE object_internal_id=?1",[iid],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
            let importance: Option<i64> = store
                .core()
                .query_row(
                    "SELECT importance FROM lane1_importance WHERE object_internal_id=?1",
                    [iid],
                    |r| r.get(0),
                )
                .optional()?;
            let cold: Option<i64> = store
                .core()
                .query_row(
                    "SELECT is_cold FROM lane1_cold_state WHERE object_internal_id=?1",
                    [iid],
                    |r| r.get(0),
                )
                .optional()?;
            let (status, json, heat, cold_wanted, importance_wanted, anchor, access) = if let Some(
                p,
            ) = proof
            {
                let lifecycle = checked_lifecycle_marker(store, *iid)?;
                if (disp != "verbatim"
                    && !(disp == "corrected"
                        && lifecycle
                            .as_ref()
                            .is_some_and(|(_, s)| s == "verified_corrected")))
                    || !body_hash.eq_ignore_ascii_case(&p.source_body_sha1)
                    || !matches!(
                        (key.1.as_str(), prefix.as_str(), p.layer.as_str()),
                        ("items", "ST", "short_term")
                            | ("items", "LT", "long_term")
                            | ("episodic_items", "EP", "episodic")
                    )
                {
                    return Err(err("thermal source identity/type/status mismatch"));
                }
                let ix = plan
                    .sources
                    .iter()
                    .position(|source| source.label == p.source_db)
                    .ok_or_else(|| err("thermal source absent"))?;
                if key.1 == "items" {
                    let c =
                        Connection::open_with_flags(immutable_uri(&caches[ix])?, OpenFlags::SQLITE_OPEN_READ_ONLY|OpenFlags::SQLITE_OPEN_URI|OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
                    let tier: Option<String> =
                        c.query_row("SELECT tier FROM items WHERE id=?1", [&key.2], |r| r.get(0))?;
                    let valid = match prefix.as_str() {
                        "ST" => tier
                            .as_deref()
                            .is_some_and(|t| matches!(t, "short_term" | "short")),
                        "LT" => tier
                            .as_deref()
                            .is_some_and(|t| matches!(t, "long_term" | "long" | "dynamic")),
                        _ => false,
                    };
                    if !lifecycle
                        .as_ref()
                        .map(|(l, _)| l == &p.layer)
                        .unwrap_or(valid)
                    {
                        return Err(err(
                            "thermal source tier lacks explicit eligible classification",
                        ));
                    }
                }
                let ws = if p.workspace_key == "__user_global__" {
                    let valid:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_shared_scope WHERE object_internal_id=?1 AND visibility='user-global')",[iid],|r|r.get(0))?;
                    if p.member != "shared" || !valid {
                        return Err(err("thermal global scope lacks verified shared marker"));
                    }
                    String::new()
                } else if p.workspace_key == "__member_global__" {
                    let valid:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_shared_scope_source p WHERE p.source_db=?1)",[&p.source_db],|r|r.get(0))?;
                    let c =
                        Connection::open_with_flags(immutable_uri(&caches[ix])?, OpenFlags::SQLITE_OPEN_READ_ONLY|OpenFlags::SQLITE_OPEN_URI|OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
                    let (scope, owner): (String, Option<String>) = c.query_row(
                        "SELECT scope,agent_key FROM items WHERE id=?1",
                        [&key.2],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?;
                    if !valid
                        || scope != "agent-private"
                        || owner.as_deref() != Some(&p.member)
                        || p.member == "shared"
                    {
                        return Err(err("thermal private global scope lacks exact source proof"));
                    }
                    String::new()
                } else {
                    store
                        .get_workspace(*workspaces.get(&p.workspace_key).ok_or_else(|| {
                            err("thermal scope requires explicit registered workspace")
                        })?)?
                        .display_id
                };
                let scoped:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_layer_scope WHERE object_internal_id=?1 AND member=?2 AND workspace=?3 AND layer=?4)",params![iid,p.member,ws,p.layer],|r|r.get(0))?;
                if !scoped {
                    return Err(err("thermal actual scope mismatch"));
                }
                if prefix == "EP" {
                    let form:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane1_episodic_meta WHERE object_internal_id=?1 AND owner_member=?2 AND is_formal=1)",params![iid,p.member],|r|r.get(0))?;
                    if !form {
                        return Err(err("thermal EP lacks formal metadata"));
                    }
                }
                let (heat, cold) = thermal_value(p, plan)?;
                verified += 1;
                (
                    "verified",
                    Some(serde_json::to_string(p)?),
                    Some(heat),
                    cold.map(|b| i64::from(b)),
                    p.old_importance.map(i64::from),
                    Some(plan.migration_now_ms),
                    Some((p.access_count.unwrap_or(0), p.last_access_ms)),
                )
            } else {
                unknown += 1;
                ("unknown", None, None, None, None, None, None)
            };
            let intended = (
                status.to_owned(),
                json.clone(),
                heat,
                cold_wanted,
                importance_wanted,
                anchor,
                body_hash.clone(),
                *iid,
            );
            if let Some(old) = old {
                if old != intended {
                    return Err(err("thermal ledger differs on replay"));
                }
                let want = heat
                    .zip(anchor)
                    .zip(access)
                    .map(|((heat, anchor), (count, last))| (anchor, heat, count, last));
                if actual != want
                    || importance != importance_wanted
                    || cold != cold_wanted
                    || *current_heat != heat.unwrap_or(0.0)
                {
                    return Err(err("thermal actual target differs from immutable proof"));
                }
            } else {
                if !create
                    || actual.is_some()
                    || importance.is_some()
                    || cold.is_some()
                    || *current_heat != 0.0
                {
                    return Err(err("thermal state unplanned, missing or preexisting"));
                }
                if let Some(v) = heat {
                    let (count, last) =
                        access.ok_or_else(|| err("missing thermal access proof"))?;
                    store.core().execute(
                        "UPDATE content_objects SET heat=?1 WHERE internal_id=?2",
                        params![v, iid],
                    )?;
                    store.core().execute("INSERT INTO lane1_heat(object_internal_id,updated_at_ms,last_heat,access_count,last_access_ms) VALUES(?1,?2,?3,?4,?5)",params![iid,anchor,v,count,last])?;
                    if let Some(i) = importance_wanted {
                        store.core().execute("INSERT INTO lane1_importance(object_internal_id,importance) VALUES(?1,?2)",params![iid,i])?;
                    }
                    if let Some(c) = cold_wanted {
                        store.core().execute("INSERT INTO lane1_cold_state(object_internal_id,is_cold) VALUES(?1,?2)",params![iid,c])?;
                    }
                }
                store.core().execute("INSERT INTO lane4_migration_thermal_ledger(source_db,source_table,old_id,target_internal_id,source_body_sha1,state,proof_json,heat_ratio,is_cold,importance,rebased_anchor_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",params![key.0,key.1,key.2,iid,body_hash,status,json,heat,cold_wanted,importance_wanted,anchor])?;
            }
        }
        if !proofs.is_empty() {
            return Err(err("thermal proof lacks actual eligible target"));
        }
        let n: i64 = store.core().query_row(
            "SELECT count(*) FROM lane4_migration_thermal_ledger",
            [],
            |r| r.get(0),
        )?;
        if n != candidates.len() as i64 {
            return Err(err("orphan thermal ledger rows"));
        }
        Ok(())
    })();
    match result {
        Ok(()) => store
            .core()
            .execute_batch("RELEASE offline_thermal_import")?,
        Err(e) => {
            store.core().execute_batch(
                "ROLLBACK TO offline_thermal_import; RELEASE offline_thermal_import",
            )?;
            return Err(e);
        }
    }
    store.invalidate_object_cache();
    Ok((verified, unknown))
}
