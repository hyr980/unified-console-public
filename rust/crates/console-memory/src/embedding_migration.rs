//! Explicit, resumable reindex staging. Never write mixed model spaces into a live index.
use crate::{backfill, encoder, sha256};
use console_shared::env::EmbeddingConfig;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path};

const META:&str="CREATE TABLE IF NOT EXISTS embedding_index_state(id INTEGER PRIMARY KEY CHECK(id=1), fingerprint TEXT NOT NULL, dim INTEGER NOT NULL)";
type Key = (String, i64);
#[derive(Debug)]
struct Source {
    text: String,
    hash: String,
}

/// Preserve historical static vectors for the graph, create missing active eligible vectors,
/// and exclude legacy vectors attached to pool/permanent/handover or draft rows.
fn sources(db: &Connection) -> Result<BTreeMap<Key, Source>, String> {
    let mut out = BTreeMap::new();
    let mut stmt=db.prepare("SELECT i.id,COALESCE(i.title,''),COALESCE(i.body,''),COALESCE(i.summary,''),COALESCE(i.aliases,'')
        FROM items i LEFT JOIN vectors v ON v.item_id=i.id
        WHERE COALESCE(i.domain,'memory')='memory' AND COALESCE(i.inject_kind,'none')<>'always'
          AND COALESCE(i.origin,'')<>'pool' AND (i.status='active' OR v.item_id IS NOT NULL)")
        .map_err(|e|e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    for row in rows {
        let (id, t, b, s, a) = row.map_err(|e| e.to_string())?;
        let text = backfill::build_item_index_text(&t, &b, &s, &a);
        if !text.trim().is_empty() {
            let hash = sha256::hash_index_text(&text);
            out.insert(("memory".into(), id), Source { text, hash });
        }
    }
    let mut stmt = db
        .prepare("SELECT id,title,body FROM episodic_items WHERE status='active'")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    for row in rows {
        let (id, t, b) = row.map_err(|e| e.to_string())?;
        let text = format!("{t} {b}").trim().to_owned();
        if !text.is_empty() {
            let hash = sha256::hash_index_text(&text);
            out.insert(("episodic".into(), id), Source { text, hash });
        }
    }
    Ok(out)
}

pub fn index_state(db: &Connection) -> Option<(String, i64)> {
    db.query_row(
        "SELECT fingerprint,dim FROM embedding_index_state WHERE id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .ok()
}
fn dimensions(db: &Connection) -> Result<Vec<i64>, String> {
    let mut s=db.prepare("SELECT DISTINCT dim FROM (SELECT dim FROM vectors UNION ALL SELECT dim FROM episodic_vectors)").map_err(|e|e.to_string())?;
    let rows = s.query_map([], |r| r.get(0)).map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}
fn write_state(db: &Connection, f: &str, dim: i64) -> Result<(), String> {
    db.execute_batch(META).map_err(|e| e.to_string())?;
    db.execute("INSERT INTO embedding_index_state(id,fingerprint,dim) VALUES(1,?,?) ON CONFLICT(id) DO UPDATE SET fingerprint=excluded.fingerprint,dim=excluded.dim",params![f,dim]).map_err(|e|e.to_string())?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivateError {
    /// Live source snapshot diverged from the staged snapshot; old index was safely kept.
    SnapshotMismatch(String),
    /// Fatal configuration, model, or database error; embedding should be disabled.
    Fatal(String),
}

impl std::fmt::Display for ActivateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SnapshotMismatch(msg) | Self::Fatal(msg) => f.write_str(msg),
        }
    }
}

fn validate_stage_path(models: &Path, stage: &Path) -> Result<std::path::PathBuf, String> {
    if stage.as_os_str().is_empty() || stage.to_str().is_some_and(|s| s.trim().is_empty()) {
        return Err("migration_stage must not be empty".into());
    }
    if stage.is_absolute() {
        return Err("migration_stage must be a relative path".into());
    }
    if let Some(s) = stage.to_str() {
        let bytes = s.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return Err("migration_stage must not contain a drive prefix".into());
        }
    }
    let mut has_normal = false;
    for comp in stage.components() {
        match comp {
            std::path::Component::Normal(_) => has_normal = true,
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => {
                return Err("migration_stage must not escape models_root".into());
            }
        }
    }
    if !has_normal {
        return Err("migration_stage must specify a file path".into());
    }
    let path = models.join(stage);
    if path.exists() {
        let root = models.canonicalize().map_err(|e| e.to_string())?;
        let actual = path.canonicalize().map_err(|e| e.to_string())?;
        if !actual.starts_with(&root) {
            return Err("migration_stage must not escape models_root".into());
        }
    }
    Ok(path)
}

fn stage_matches_snapshot(
    stage: &Connection,
    items: &BTreeMap<Key, Source>,
    dim: i64,
) -> Result<bool, String> {
    let cnt: i64 = stage
        .query_row("SELECT COUNT(*) FROM stage_vectors", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if cnt != items.len() as i64 {
        return Ok(false);
    }
    for ((kind, id), src) in items {
        let row: Option<(String, i64, Vec<u8>)> = stage
            .query_row(
                "SELECT hash,dim,vec FROM stage_vectors WHERE kind=? AND id=?",
                params![kind, id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if !row.is_some_and(|(h, d, v)| h == src.hash && d == dim && valid_vec(&v, dim)) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn stage_exists(stage: &Path, source: &Path) -> Result<(), String> {
    if stage.exists()
        && stage.canonicalize().map_err(|e| e.to_string())?
            == source.canonicalize().map_err(|e| e.to_string())?
    {
        return Err("staging DB must not be the live DB".into());
    }
    Ok(())
}
fn valid_vec(v: &[u8], dim: i64) -> bool {
    if dim <= 0 || dim > 65536 || v.len() != dim as usize * 4 {
        return false;
    }
    let d = crate::vector::blob_to_vec(v).unwrap_or_default();
    let norm = d.iter().map(|x| x * x).sum::<f32>();
    norm.is_finite() && (norm - 1.0).abs() < 0.02
}
fn pack(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// CLI path: snapshot the necessary text, encode locally, and persist only vectors/hashes to a separate DB.
/// Rerunning against a changed source reuses unchanged staged vectors.
pub fn prepare(
    source_db: &Path,
    stage_path: &Path,
    repo: &Path,
    models: &Path,
) -> Result<Value, String> {
    stage_exists(stage_path, source_db)?;
    let fingerprint = encoder::model_fingerprint(models)?;
    let db = Connection::open_with_flags(source_db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| e.to_string())?;
    db.busy_timeout(std::time::Duration::from_secs(15))
        .map_err(|e| e.to_string())?;
    db.execute_batch("BEGIN").map_err(|e| e.to_string())?;
    let items = sources(&db)?;
    db.execute_batch("COMMIT").map_err(|e| e.to_string())?;
    drop(db);
    let warm = encoder::encode(repo, models, "向量索引维度确认")?;
    let dim = warm.len() as i64;
    if dim <= 0 || !valid_vec(&pack(&warm), dim) {
        return Err("invalid warm-up vector".into());
    }
    let mut stage = Connection::open(stage_path).map_err(|e| e.to_string())?;
    stage
        .busy_timeout(std::time::Duration::from_secs(15))
        .map_err(|e| e.to_string())?;
    let tables: i64 = stage
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    let stage_meta: bool = stage
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='stage_meta' AND type='table')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if tables > 0 && !stage_meta {
        return Err("refusing to overwrite a non-staging DB".into());
    }
    stage.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE IF NOT EXISTS stage_meta(id INTEGER PRIMARY KEY CHECK(id=1),fingerprint TEXT,dim INTEGER,complete INTEGER);CREATE TABLE IF NOT EXISTS stage_vectors(kind TEXT,id INTEGER,hash TEXT,dim INTEGER,vec BLOB,PRIMARY KEY(kind,id));").map_err(|e|e.to_string())?;
    let old: Option<(String, i64, bool)> = stage
        .query_row(
            "SELECT fingerprint,dim,complete FROM stage_meta WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    if old
        .as_ref()
        .is_some_and(|(f, d, _)| f != &fingerprint || *d != dim)
    {
        return Err("stage belongs to another model; use a new stage path".into());
    }
    if old.as_ref().is_some_and(|(_, _, c)| *c) && stage_matches_snapshot(&stage, &items, dim)? {
        let count = items.len();
        return Ok(
            json!({"complete":true,"count":count,"reused":count,"dim":dim,"fingerprint":fingerprint,"runtime":encoder::status(repo,models)}),
        );
    }
    stage
        .execute(
            "INSERT INTO stage_meta VALUES(1,?,?,0) ON CONFLICT(id) DO UPDATE SET complete=0",
            params![fingerprint, dim],
        )
        .map_err(|e| e.to_string())?;
    let total = items.len();
    let mut done = 0;
    let mut reused = 0;
    let mut keep = std::collections::BTreeSet::new();
    // Sort by length to avoid repeatedly reinitializing dynamic GPU shapes.
    let mut ordered: Vec<_> = items.iter().collect();
    ordered.sort_by_key(|(_, src)| src.text.chars().count());
    for ((kind, id), src) in ordered {
        keep.insert((kind.clone(), *id));
        let old: Option<(String, i64, Vec<u8>)> = stage
            .query_row(
                "SELECT hash,dim,vec FROM stage_vectors WHERE kind=? AND id=?",
                params![kind, id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if old.is_some_and(|(h, d, v)| h == src.hash && d == dim && valid_vec(&v, dim)) {
            reused += 1;
        } else {
            let v = encoder::encode(repo, models, &src.text)?;
            let blob = pack(&v);
            if !valid_vec(&blob, dim) {
                return Err("invalid or mixed-dimension embedding".into());
            }
            stage.execute("INSERT INTO stage_vectors VALUES(?,?,?,?,?) ON CONFLICT(kind,id) DO UPDATE SET hash=excluded.hash,dim=excluded.dim,vec=excluded.vec",params![kind,id,src.hash,dim,blob]).map_err(|e|e.to_string())?;
        }
        done += 1;
        if done % 50 == 0 || done == total {
            eprintln!("reindex progress {done}/{total}, reused {reused}");
        }
    }
    let keys: Vec<Key> = {
        let mut s = stage
            .prepare("SELECT kind,id FROM stage_vectors")
            .map_err(|e| e.to_string())?;
        let rs = s
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| e.to_string())?;
        rs.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };
    let tx = stage
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    for (kind, id) in keys {
        if !keep.contains(&(kind.clone(), id)) {
            tx.execute(
                "DELETE FROM stage_vectors WHERE kind=? AND id=?",
                params![kind, id],
            )
            .map_err(|e| e.to_string())?;
        }
    }
    tx.execute("UPDATE stage_meta SET complete=1 WHERE id=1", [])
        .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(
        json!({"complete":true,"count":total,"reused":reused,"dim":dim,"fingerprint":fingerprint,"runtime":encoder::status(repo,models)}),
    )
}

/// Called at startup before serving requests. No original memory or other tables are replaced.
/// All current source hashes must match the staged snapshot, otherwise roll back entirely.
fn apply_stage(
    db: &Connection,
    stage_path: &Path,
    fingerprint: &str,
) -> Result<i64, ActivateError> {
    let stage = Connection::open_with_flags(stage_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| ActivateError::Fatal(e.to_string()))?;
    stage
        .execute_batch("BEGIN")
        .map_err(|e| ActivateError::Fatal(e.to_string()))?;
    let (f, dim, complete): (String, i64, bool) = stage
        .query_row(
            "SELECT fingerprint,dim,complete FROM stage_meta WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(|e| ActivateError::Fatal(e.to_string()))?;
    if f != fingerprint || !complete || dim <= 0 {
        return Err(ActivateError::Fatal(
            "stage incomplete or model fingerprint mismatch".into(),
        ));
    }
    db.execute_batch("BEGIN IMMEDIATE")
        .map_err(|e| ActivateError::Fatal(e.to_string()))?;
    let outcome = (|| {
        let current = sources(db).map_err(ActivateError::Fatal)?;
        let cnt: i64 = stage
            .query_row("SELECT COUNT(*) FROM stage_vectors", [], |r| r.get(0))
            .map_err(|e| ActivateError::Fatal(e.to_string()))?;
        if cnt != current.len() as i64 {
            return Err(ActivateError::SnapshotMismatch(
                "live source set changed; refresh stage".into(),
            ));
        }
        // Validate all first so stale/missing rows never destroy old index.
        let mut rows = Vec::with_capacity(current.len());
        for ((kind, id), src) in &current {
            let (hash, d, blob): (String, i64, Vec<u8>) = stage
                .query_row(
                    "SELECT hash,dim,vec FROM stage_vectors WHERE kind=? AND id=?",
                    params![kind, id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map_err(|_| {
                    ActivateError::SnapshotMismatch(
                        "source missing in stage; refresh stage".to_string(),
                    )
                })?;
            if hash != src.hash {
                return Err(ActivateError::SnapshotMismatch(
                    "live source changed; refresh stage".into(),
                ));
            }
            if d != dim || !valid_vec(&blob, dim) {
                return Err(ActivateError::Fatal(
                    "invalid vector in stage; refresh stage".into(),
                ));
            }
            rows.push((kind, id, hash, blob));
        }
        db.execute_batch("DELETE FROM vectors; DELETE FROM episodic_vectors;")
            .map_err(|e| ActivateError::Fatal(e.to_string()))?;
        for (kind, id, hash, blob) in rows {
            let sql = if kind == "memory" {
                "INSERT INTO vectors(item_id,dim,vec,text_hash) VALUES(?,?,?,?)"
            } else {
                "INSERT INTO episodic_vectors(episodic_id,dim,vec,text_hash) VALUES(?,?,?,?)"
            };
            db.execute(sql, params![id, dim, blob, hash])
                .map_err(|e| ActivateError::Fatal(e.to_string()))?;
        }
        write_state(db, fingerprint, dim).map_err(ActivateError::Fatal)?;
        db.execute_batch("COMMIT")
            .map_err(|e| ActivateError::Fatal(e.to_string()))?;
        Ok(dim)
    })();
    if outcome.is_err() {
        let _ = db.execute_batch("ROLLBACK");
    }
    outcome
}

pub fn activate(db: &Connection, models: &Path) -> Result<(), ActivateError> {
    let cfg = EmbeddingConfig::load(models).map_err(ActivateError::Fatal)?;
    let fingerprint = encoder::model_fingerprint(models).map_err(ActivateError::Fatal)?;
    let dims = dimensions(db).map_err(ActivateError::Fatal)?;
    match index_state(db) {
        Some((f, dim)) if f == fingerprint => {
            if dims.len() > 1 || dims.iter().any(|d| dim > 0 && *d != dim) {
                return Err(ActivateError::Fatal(
                    "mixed dimensions in stored index; rebuild required".into(),
                ));
            }
            if dim == 0 && dims.len() == 1 {
                write_state(db, &fingerprint, dims[0]).map_err(ActivateError::Fatal)?;
            }
            return Ok(());
        }
        None if cfg.is_legacy_default(models) && dims.iter().all(|d| *d == 512) => {
            write_state(db, &fingerprint, 512).map_err(ActivateError::Fatal)?;
            return Ok(());
        }
        None if dims.is_empty() && cfg.migration_stage.is_none() => {
            write_state(db, &fingerprint, 0).map_err(ActivateError::Fatal)?;
            return Ok(());
        }
        _ => {}
    }
    let stage = cfg.migration_stage.ok_or_else(|| {
        ActivateError::Fatal(
            "model/index mismatch; prepare a complete reindex stage before switching".into(),
        )
    })?;
    let stage_path = validate_stage_path(models, &stage).map_err(ActivateError::Fatal)?;
    apply_stage(db, &stage_path, &fingerprint)?;
    Ok(())
}

pub fn probe(repo: &Path, models: &Path, fixture: &Path) -> Result<Value, String> {
    let data: Value = serde_json::from_slice(&std::fs::read(fixture).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let cases = data.as_array().ok_or("probe fixture must be array")?;
    let start = std::time::Instant::now();
    let warm = encoder::encode(repo, models, "你好，统一控制台")?;
    let cold_ms = start.elapsed().as_millis();
    let mut results = Vec::new();
    let mut times = Vec::new();
    let settings = [
        ("legacy", 0.65, 0.68, 0.66),
        ("candidate_floor_60", 0.60, 0.68, 0.66),
        ("candidate_floor_55", 0.55, 0.68, 0.66),
        ("candidate_relaxed", 0.55, 0.66, 0.64),
    ];
    let mut shadow: Vec<(usize, usize, usize, usize)> = vec![(0, 0, 0, 0); settings.len()];

    for c in cases {
        let get = |k: &str| c[k].as_str().ok_or(format!("missing {k}"));
        let mut enc = |s: &str| {
            let t = std::time::Instant::now();
            let v = encoder::encode(repo, models, s);
            times.push(t.elapsed().as_secs_f64() * 1000.0);
            v
        };
        let q = enc(get("query")?)?;
        let is_episode = c["id"].as_str().unwrap_or("").starts_with("episodic");
        let pt = c["positiveTitle"].as_str().unwrap_or("正例经历");
        let nt = c["negativeTitle"].as_str().unwrap_or("反例经历");
        let pb = get("positive")?;
        let nb = get("negative")?;
        let index = |title: &str, body: &str| {
            if is_episode {
                format!("{title} {body}")
            } else {
                backfill::build_item_index_text(title, body, "", "")
            }
        };
        let p = enc(&index(pt, pb))?;
        let n = enc(&index(nt, nb))?;
        results.push(json!({"id":c["id"],"positive":crate::vector::cosine(&q,&p),"negative":crate::vector::cosine(&q,&n)}));
        // Replay actual recall core on synthetic two-candidate scope; never load live corpus.
        let db = Connection::open_in_memory().map_err(|e| e.to_string())?;
        db.execute_batch(crate::db::SCHEMA)
            .map_err(|e| e.to_string())?;
        for (id, title, body, v, cues) in [
            (
                1,
                pt,
                pb,
                &p,
                c.get("positiveCues").cloned().unwrap_or(json!([])),
            ),
            (
                2,
                nt,
                nb,
                &n,
                c.get("negativeCues").cloned().unwrap_or(json!([])),
            ),
        ] {
            if is_episode {
                db.execute("INSERT INTO episodic_items(id,owner_agent_id,visibility,workspace_key,title,body,cues_json,status,created_at,updated_at) VALUES(?,'test-agent','private_only','d:/shadow',?,?,?,'active',1,1)",params![id,title,body,cues.to_string()]).map_err(|e|e.to_string())?;
                crate::episodic::upsert_episodic_vector(&db, id, v, None)
                    .map_err(|e| e.to_string())?;
            } else {
                db.execute("INSERT INTO items(id,rel,title,category,body,status,indexed_at,scope,workspace_key,inject_kind) VALUES(?,? ,?,'test',?,'active',1,'workspace','d:/shadow','none')",params![id,format!("synthetic:{id}"),title,body]).map_err(|e|e.to_string())?;
                backfill::put_vector(&db, id, v, None).map_err(|e| e.to_string())?;
            }
        }
        for (i, (_, floor, tau_s, tau_e)) in settings.iter().enumerate() {
            let cfg = crate::recall_config::RecallConfig {
                enabled: true,
                static_semantic_floor: *floor,
                tau_static: *tau_s,
                tau_episodic: *tau_e,
                ..Default::default()
            };
            let req = crate::unified_recall::UnifiedRecallRequest {
                agent_id: "test-agent".into(),
                workspace_key: "d:/shadow".into(),
                text: get("query")?.into(),
                query_vec: Some(q.clone()),
                session_id: Some("synthetic".into()),
                ..Default::default()
            };
            let mut sessions = crate::unified_recall::UnifiedRecallSessionStore::default();
            let resp = crate::unified_recall::execute_unified_recall(
                &db,
                Path::new("__uc_shadow_fixture_only__"),
                &cfg,
                &mut sessions,
                &req,
            );
            let id = |x: &crate::unified_recall::UnifiedRecallItem| x.item_id.or(x.episodic_id);
            if resp.items.iter().any(|x| id(x) == Some(1)) {
                if is_episode {
                    shadow[i].1 += 1;
                } else {
                    shadow[i].0 += 1;
                }
            }
            if resp.items.iter().any(|x| id(x) == Some(2)) {
                shadow[i].2 += 1;
            }
            let short = crate::unified_recall::UnifiedRecallRequest {
                text: "好".into(),
                query_vec: None,
                ..req.clone()
            };
            let resp = crate::unified_recall::execute_unified_recall(
                &db,
                Path::new("__uc_shadow_fixture_only__"),
                &cfg,
                &mut sessions,
                &short,
            );
            if !resp.items.is_empty() {
                shadow[i].3 += 1;
            }
        }
    }
    times.sort_by(|a, b| a.total_cmp(b));
    let p95 = times
        .get((times.len() * 95 / 100).min(times.len().saturating_sub(1)))
        .copied()
        .unwrap_or(0.0);
    let mean = times.iter().sum::<f64>() / (times.len().max(1) as f64);
    #[cfg(feature = "onnx")]
    if std::env::var("MEM3_EMBED_PROFILE").is_ok() {
        let _ = encoder::finish_profile();
    }
    let shadow:Vec<Value>=settings.iter().zip(shadow).map(|((name,floor,ts,te),(s,e,fp,short))|json!({"policy":name,"floor":floor,"tauStatic":ts,"tauEpisodic":te,"staticHits":s,"episodicHits":e,"falseHits":fp,"shortHits":short})).collect();
    Ok(
        json!({"dim":warm.len(),"coldMs":cold_ms,"meanMs":mean,"p95Ms":p95,"results":results,"shadow":shadow,"runtime":encoder::status(repo,models)}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_or_mixed_stage_cannot_replace_old_index() {
        let tmp = tempfile::TempDir::new().unwrap();
        let db = crate::db::open_sqlite(&tmp.path().join("mem.db")).unwrap();
        for (id, status, origin, kind, domain) in [
            (1, "active", "", "none", "memory"),
            (2, "archived", "", "none", "memory"),
            (3, "active", "pool", "none", "memory"),
            (4, "active", "", "always", "memory"),
            (5, "active", "", "none", "handover"),
        ] {
            db.execute("INSERT INTO items(id,rel,title,category,body,status,origin,inject_kind,domain,indexed_at) VALUES(?,?,'title','test','body',?,?,?,?,1)",params![id,format!("m:{id}"),status,origin,kind,domain]).unwrap();
            crate::backfill::put_vector(&db, id, &[1.0, 0.0], None).unwrap();
        }
        db.execute("INSERT INTO episodic_items(id,owner_agent_id,visibility,workspace_key,title,body,status,created_at,updated_at) VALUES(1,'a','private_only','d:/test','title','body','active',1,1),(2,'a','private_only','d:/test','draft','body','draft',1,1)",[]).unwrap();
        crate::episodic::upsert_episodic_vector(&db, 1, &[1.0, 0.0], None).unwrap();
        write_state(&db, "old", 2).unwrap();
        let stage_path = tmp.path().join("stage.db");
        {
            let stage = Connection::open(&stage_path).unwrap();
            stage.execute_batch("CREATE TABLE stage_meta(id INTEGER PRIMARY KEY,fingerprint TEXT,dim INTEGER,complete INTEGER);CREATE TABLE stage_vectors(kind TEXT,id INTEGER,hash TEXT,dim INTEGER,vec BLOB,PRIMARY KEY(kind,id));INSERT INTO stage_meta VALUES(1,'new',3,1);").unwrap();
            let src = sources(&db).unwrap();
            assert_eq!(src.len(), 3);
            for ((kind, id), s) in src {
                stage
                    .execute(
                        "INSERT INTO stage_vectors VALUES(?,?,?,?,?)",
                        params![kind, id, s.hash, 3, pack(&[1.0, 0.0, 0.0])],
                    )
                    .unwrap();
            }
            stage
                .execute(
                    "UPDATE stage_vectors SET dim=2 WHERE id=1 AND kind='memory'",
                    [],
                )
                .unwrap();
        }
        assert!(matches!(
            apply_stage(&db, &stage_path, "new"),
            Err(ActivateError::Fatal(_))
        ));
        assert_eq!(dimensions(&db).unwrap(), vec![2]);
        assert_eq!(index_state(&db).unwrap(), ("old".into(), 2));
        let stage = Connection::open(&stage_path).unwrap();
        stage.execute("UPDATE stage_vectors SET dim=3", []).unwrap();
        db.execute("UPDATE items SET body='changed' WHERE id=1", [])
            .unwrap();
        assert!(matches!(
            apply_stage(&db, &stage_path, "new"),
            Err(ActivateError::SnapshotMismatch(_))
        ));
        assert_eq!(index_state(&db).unwrap().0, "old");
        db.execute("UPDATE items SET body='body' WHERE id=1", [])
            .unwrap();
        assert_eq!(apply_stage(&db, &stage_path, "new").unwrap(), 3);
        assert_eq!(dimensions(&db).unwrap(), vec![3]);
        assert_eq!(index_state(&db).unwrap(), ("new".into(), 3));
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM items", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            5
        );
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM vectors", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM episodic_vectors", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
    }

    #[test]
    fn validate_stage_path_rejects_escape_and_accepts_relative() {
        let models = Path::new("/models");
        assert!(validate_stage_path(models, Path::new("")).is_err());
        assert!(validate_stage_path(models, Path::new("   ")).is_err());
        assert!(validate_stage_path(models, Path::new(".")).is_err());
        assert!(validate_stage_path(models, Path::new("../stage.db")).is_err());
        assert!(validate_stage_path(models, Path::new("sub/../../stage.db")).is_err());
        assert!(validate_stage_path(models, Path::new("/tmp/stage.db")).is_err());
        assert!(validate_stage_path(models, Path::new(r"C:\tmp\stage.db")).is_err());
        assert!(validate_stage_path(models, Path::new("C:stage.db")).is_err());
        assert_eq!(
            validate_stage_path(models, Path::new("stages/v2.db")).unwrap(),
            models.join("stages/v2.db")
        );
    }

    #[test]
    fn stage_matches_snapshot_detects_matching_and_diverged_state() {
        let tmp = tempfile::TempDir::new().unwrap();
        let db = crate::db::open_sqlite(&tmp.path().join("mem.db")).unwrap();
        db.execute(
            "INSERT INTO items(id,rel,title,category,body,status,origin,inject_kind,domain,indexed_at) VALUES(1,'m:1','title','test','body','active','','none','memory',1)",
            [],
        )
        .unwrap();
        let items = sources(&db).unwrap();
        let stage = Connection::open(tmp.path().join("stage.db")).unwrap();
        stage
            .execute_batch("CREATE TABLE stage_vectors(kind TEXT,id INTEGER,hash TEXT,dim INTEGER,vec BLOB,PRIMARY KEY(kind,id));")
            .unwrap();
        for ((kind, id), src) in &items {
            stage
                .execute(
                    "INSERT INTO stage_vectors VALUES(?,?,?,?,?)",
                    params![kind, id, src.hash, 2, pack(&[1.0, 0.0])],
                )
                .unwrap();
        }
        assert!(stage_matches_snapshot(&stage, &items, 2).unwrap());
        assert!(!stage_matches_snapshot(&stage, &items, 3).unwrap());
        db.execute("UPDATE items SET body='updated' WHERE id=1", [])
            .unwrap();
        let updated = sources(&db).unwrap();
        assert!(!stage_matches_snapshot(&stage, &updated, 2).unwrap());
    }
}
