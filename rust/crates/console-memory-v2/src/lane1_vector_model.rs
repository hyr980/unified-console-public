//! Lane 1 (VEC-01): Local unified vector model management, fingerprinting,
//! eligibility enforcement, pausable/resumable staging rebuild, verified atomic switch,
//! and explicit lexical fallback boundary.
//!
//! Reference tracked legacy sources:
//! - `console-shared/src/env.rs` (`EmbeddingConfig`)
//! - `console-memory/src/encoder.rs` (`model_fingerprint`, model/runtime discovery)
//! - `console-memory/src/embedding_migration.rs` (stage path safety, prepare/resume, snapshot verification, activate)
//! - `console-memory/src/vector.rs` (cold vector release & eligibility)
//!
//! Hard boundaries:
//! - ONLY Long-Term Hot (`LT`, non-cold, non-archived, non-deleted, non-forgotten) and
//!   Formal Episodic (`EP`, approved, non-archived, non-deleted, non-forgotten) participate
//!   in the unified vector model.
//! - Hash/CJK lexical feature vectors (`synthetic-lexical-fallback-v1`) are explicitly
//!   classified as `VectorBackendKind::LexicalKeywordFallback` and can NEVER masquerade
//!   as the local unified ONNX vector model.
//! - Never scans real user data directories or daily model caches; only inspects the
//!   caller-supplied isolated `models_root`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use console_memory_v2::recall_ext::{normalize_vector, OFFLINE_VECTOR_SPACE};
use console_memory_v2::{MemoryError, MemoryStore, Result};
use rusqlite::{params, Connection, OptionalExtension};
use sha1::{Digest, Sha1};

pub const DEFAULT_EMBED_MODEL: &str = "bge-small-zh-v1.5";
pub const FINGERPRINT_DOMAIN_TAG: &[u8] = b"uc-embedding-cls-l2-512-v1";

pub const LANE1_VECTOR_MODEL_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS lane1_embedding_index_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    fingerprint TEXT NOT NULL,
    dim INTEGER NOT NULL,
    provider TEXT NOT NULL,
    device_id INTEGER,
    model_dir TEXT NOT NULL,
    switched_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS lane1_unified_vectors (
    object_internal_id INTEGER PRIMARY KEY,
    prefix TEXT NOT NULL CHECK (prefix IN ('LT', 'EP')),
    content_hash TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    dim INTEGER NOT NULL,
    vector BLOB NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS lane1_object_archive_state (
    object_internal_id INTEGER PRIMARY KEY,
    archived INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL
);

-- Maintenance writes cold transition state even when an index is already active.

CREATE TRIGGER IF NOT EXISTS lane1_unified_vec_cold_insert
AFTER INSERT ON lane1_cold_state
WHEN NEW.is_cold <> 0
BEGIN
    DELETE FROM lane1_unified_vectors WHERE object_internal_id = NEW.object_internal_id AND prefix = 'LT';
END;
CREATE TRIGGER IF NOT EXISTS lane1_unified_vec_cold_update
AFTER UPDATE OF is_cold ON lane1_cold_state
WHEN NEW.is_cold <> 0
BEGIN
    DELETE FROM lane1_unified_vectors WHERE object_internal_id = NEW.object_internal_id AND prefix = 'LT';
END;
CREATE TRIGGER IF NOT EXISTS lane1_unified_vec_soft_delete
AFTER UPDATE OF deleted ON content_objects
WHEN NEW.deleted = 1
BEGIN
    DELETE FROM lane1_unified_vectors WHERE object_internal_id = NEW.internal_id;
END;
CREATE TRIGGER IF NOT EXISTS lane1_unified_vec_forget
AFTER UPDATE OF forgotten ON content_objects
WHEN NEW.forgotten = 1
BEGIN
    DELETE FROM lane1_unified_vectors WHERE object_internal_id = NEW.internal_id;
    DELETE FROM lane1_object_archive_state WHERE object_internal_id = NEW.internal_id;
END;

CREATE TRIGGER IF NOT EXISTS lane1_unified_vec_delete
AFTER DELETE ON content_objects
BEGIN
    DELETE FROM lane1_unified_vectors WHERE object_internal_id = OLD.internal_id;
    DELETE FROM lane1_object_archive_state WHERE object_internal_id = OLD.internal_id;
END;
"#;

pub fn init_vector_model_tables(store: &MemoryStore) -> Result<()> {
    console_memory_v2::recall_ext::ensure_schema(store.core())?;
    store.core().execute_batch(LANE1_VECTOR_MODEL_SCHEMA)?;
    Ok(())
}

/// Explicitly distinguishes real local unified ONNX vector search from lexical/keyword fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VectorBackendKind {
    UnifiedOnnxModel {
        fingerprint: String,
        dim: usize,
        provider: String,
        device_id: Option<i32>,
    },
    LexicalKeywordFallback {
        space: String,
        reason: String,
    },
}

impl VectorBackendKind {
    pub fn is_unified_model(&self) -> bool {
        matches!(self, VectorBackendKind::UnifiedOnnxModel { .. })
    }

    pub fn lexical_fallback(reason: impl Into<String>) -> Self {
        VectorBackendKind::LexicalKeywordFallback {
            space: OFFLINE_VECTOR_SPACE.to_string(),
            reason: reason.into(),
        }
    }
}

/// Local embedding model configuration (aligned with legacy `EmbeddingConfig`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalEmbeddingConfig {
    pub model_dir: Option<PathBuf>,
    pub model_file: Option<PathBuf>,
    pub runtime_dll: Option<PathBuf>,
    pub provider: String,
    pub device_id: Option<i32>,
    pub migration_stage: Option<PathBuf>,
}

impl Default for LocalEmbeddingConfig {
    fn default() -> Self {
        Self {
            model_dir: None,
            model_file: None,
            runtime_dll: None,
            provider: "cpu".to_string(),
            device_id: None,
            migration_stage: None,
        }
    }
}

impl LocalEmbeddingConfig {
    /// Load `embedding-config.json` from an isolated `models_root`.
    /// Does not inspect environment globals pointing to daily-use caches unless caller passes explicit config.
    pub fn load_from_root(models_root: &Path) -> Result<Self> {
        let cfg_path = models_root.join("embedding-config.json");
        if !cfg_path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&cfg_path)?;
        Self::parse_json(&raw)
    }

    /// Minimal strict flat JSON object parser (no extra crate dependency required).
    pub fn parse_json(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
            return Err(MemoryError::InvalidArgument(
                "embedding-config.json must be a JSON object".into(),
            ));
        }
        let inner = &trimmed[1..trimmed.len() - 1];
        let mut cfg = Self::default();
        let pairs = split_top_level_json_pairs(inner)?;
        for (key, val) in pairs {
            match key.as_str() {
                "modelDir" => cfg.model_dir = parse_opt_json_string(&val)?.map(PathBuf::from),
                "modelFile" => cfg.model_file = parse_opt_json_string(&val)?.map(PathBuf::from),
                "runtimeDll" => cfg.runtime_dll = parse_opt_json_string(&val)?.map(PathBuf::from),
                "provider" => {
                    if let Some(p) = parse_opt_json_string(&val)? {
                        cfg.provider = p.to_ascii_lowercase();
                    }
                }
                "deviceId" => {
                    let v = val.trim();
                    if v == "null" {
                        cfg.device_id = None;
                    } else {
                        let parsed: i32 = v.parse().map_err(|_| {
                            MemoryError::InvalidArgument(format!("invalid deviceId: {v}"))
                        })?;
                        cfg.device_id = Some(parsed);
                    }
                }
                "migrationStage" => {
                    cfg.migration_stage = parse_opt_json_string(&val)?.map(PathBuf::from)
                }
                other => {
                    return Err(MemoryError::InvalidArgument(format!(
                        "unknown embedding config field: {other}"
                    )));
                }
            }
        }
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        let p = self.provider.to_ascii_lowercase();
        if p != "cpu" && p != "directml" {
            return Err(MemoryError::InvalidArgument(
                "provider must be cpu or directml".into(),
            ));
        }
        if self.device_id.is_some_and(|v| v < 0) {
            return Err(MemoryError::InvalidArgument(
                "deviceId must be nonnegative".into(),
            ));
        }
        Ok(())
    }

    pub fn directory(&self, models_root: &Path) -> PathBuf {
        let rel = self
            .model_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from(DEFAULT_EMBED_MODEL));
        models_root.join(rel)
    }

    pub fn resolve_files(&self, models_root: &Path) -> Result<(PathBuf, PathBuf)> {
        let dir = self.directory(models_root);
        let file = if let Some(p) = &self.model_file {
            dir.join(p)
        } else {
            let names = if dir.file_name().and_then(|s| s.to_str()) == Some(DEFAULT_EMBED_MODEL) {
                ["model_quantized.onnx", "model_fp16.onnx", "model.onnx"]
            } else {
                ["model_fp16.onnx", "model.onnx", "model_quantized.onnx"]
            };
            names
                .iter()
                .map(|n| dir.join("onnx").join(n))
                .find(|p| p.is_file())
                .unwrap_or_else(|| dir.join("onnx").join(names[0]))
        };
        let tok = dir.join("tokenizer.json");
        if !file.is_file() {
            return Err(MemoryError::NotFound(format!(
                "missing ONNX model file: {}",
                file.display()
            )));
        }
        if !tok.is_file() {
            return Err(MemoryError::NotFound(format!(
                "missing tokenizer file: {}",
                tok.display()
            )));
        }
        Ok((file, tok))
    }

    pub fn resolve_runtime_dll(&self, models_root: &Path) -> Option<PathBuf> {
        let dll_name = if cfg!(windows) {
            "onnxruntime.dll"
        } else {
            "libonnxruntime.so"
        };
        if let Some(rel) = &self.runtime_dll {
            let candidate = models_root.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        let in_root = models_root.join(dll_name);
        if in_root.is_file() {
            return Some(in_root);
        }
        None
    }
}

/// Content fingerprint matching legacy `encoder::model_fingerprint`:
/// `sha1("uc-embedding-cls-l2-512-v1" || len(onnx) || onnx_bytes || len(tok) || tok_bytes)`.
pub fn model_fingerprint(models_root: &Path, cfg: &LocalEmbeddingConfig) -> Result<String> {
    let (model, tok) = cfg.resolve_files(models_root)?;
    let mut h = Sha1::new();
    h.update(FINGERPRINT_DOMAIN_TAG);
    let mut buf = vec![0u8; 64 * 1024];
    for p in [model, tok] {
        let mut f = fs::File::open(&p)?;
        let len = f.metadata()?.len();
        h.update(len.to_le_bytes());
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
    }
    Ok(format!("sha1:{}", hex_encode(&h.finalize())))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelAvailability {
    FilesReady {
        model_path: PathBuf,
        tokenizer_path: PathBuf,
        runtime_dll: Option<PathBuf>,
        fingerprint: String,
        provider: String,
        device_id: Option<i32>,
    },
    MissingFallbackToLexical {
        reason: String,
        fallback_backend: VectorBackendKind,
    },
}

/// Inspects an isolated `models_root` to check whether local ONNX artifacts exist.
/// When absent, returns `MissingFallbackToLexical` (never silently claims unified model is ready).
pub fn probe_local_model(models_root: &Path) -> ModelAvailability {
    let cfg = match LocalEmbeddingConfig::load_from_root(models_root) {
        Ok(c) => c,
        Err(e) => {
            let reason = format!("invalid embedding config: {e}");
            return ModelAvailability::MissingFallbackToLexical {
                fallback_backend: VectorBackendKind::lexical_fallback(reason.clone()),
                reason,
            };
        }
    };
    let (model_path, tokenizer_path) = match cfg.resolve_files(models_root) {
        Ok(pair) => pair,
        Err(e) => {
            let reason = format!("{e}");
            return ModelAvailability::MissingFallbackToLexical {
                fallback_backend: VectorBackendKind::lexical_fallback(reason.clone()),
                reason,
            };
        }
    };
    let fingerprint = match model_fingerprint(models_root, &cfg) {
        Ok(fp) => fp,
        Err(e) => {
            let reason = format!("fingerprint failed: {e}");
            return ModelAvailability::MissingFallbackToLexical {
                fallback_backend: VectorBackendKind::lexical_fallback(reason.clone()),
                reason,
            };
        }
    };
    let runtime_dll = cfg.resolve_runtime_dll(models_root);
    ModelAvailability::FilesReady {
        model_path,
        tokenizer_path,
        runtime_dll,
        fingerprint,
        provider: cfg.provider,
        device_id: cfg.device_id,
    }
}

/// Validate that `stage` is a safe relative path under `models_root` (blocks path traversal / absolute / drive paths).
pub fn validate_stage_path(models_root: &Path, stage: &Path) -> Result<PathBuf> {
    if stage.as_os_str().is_empty() || stage.to_str().is_some_and(|s| s.trim().is_empty()) {
        return Err(MemoryError::InvalidArgument(
            "migration_stage must not be empty".into(),
        ));
    }
    if stage.is_absolute() {
        return Err(MemoryError::InvalidArgument(
            "migration_stage must be a relative path".into(),
        ));
    }
    if let Some(s) = stage.to_str() {
        let bytes = s.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return Err(MemoryError::InvalidArgument(
                "migration_stage must not contain a drive prefix".into(),
            ));
        }
    }
    let mut normalized = PathBuf::new();
    for comp in stage.components() {
        match comp {
            Component::Normal(seg) => normalized.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(MemoryError::InvalidArgument(
                    "migration_stage must not escape models_root".into(),
                ));
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(MemoryError::InvalidArgument(
            "migration_stage must resolve to a file inside models_root".into(),
        ));
    }
    Ok(models_root.join(normalized))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VectorEligibility {
    Eligible { prefix: String },
    Ineligible { reason: &'static str },
}

/// Mark an object archived (archived objects exit daily recall and are ineligible for unified vectors).
pub fn set_object_archived(
    store: &MemoryStore,
    object_internal_id: i64,
    archived: bool,
    now_ms: i64,
) -> Result<()> {
    init_vector_model_tables(store)?;
    store.core().execute(
        "INSERT INTO lane1_object_archive_state (object_internal_id, archived, updated_at_ms)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(object_internal_id) DO UPDATE SET
            archived = excluded.archived,
            updated_at_ms = excluded.updated_at_ms",
        params![object_internal_id, i64::from(archived), now_ms],
    )?;
    if archived {
        store.core().execute(
            "DELETE FROM lane1_unified_vectors WHERE object_internal_id = ?1",
            params![object_internal_id],
        )?;
    }
    Ok(())
}

/// Strict #160 eligibility check: ONLY Long-Term Hot (LT) and Formal Episodic (EP) are eligible.
pub fn check_vector_eligibility(
    store: &MemoryStore,
    object_internal_id: i64,
) -> Result<VectorEligibility> {
    init_vector_model_tables(store)?;
    check_vector_eligibility_initialized(store, object_internal_id)
}

pub(crate) fn check_vector_eligibility_initialized(
    store: &MemoryStore,
    object_internal_id: i64,
) -> Result<VectorEligibility> {
    let row: Option<(String, Option<String>, i64, i64, f64)> = store
        .core()
        .query_row(
            "SELECT prefix, body, deleted, forgotten, heat FROM content_objects WHERE internal_id = ?1",
            params![object_internal_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((prefix, body, deleted, forgotten, heat)) = row else {
        return Ok(VectorEligibility::Ineligible {
            reason: "object_not_found",
        });
    };
    if deleted != 0 {
        return Ok(VectorEligibility::Ineligible { reason: "deleted" });
    }
    if forgotten != 0 {
        return Ok(VectorEligibility::Ineligible {
            reason: "forgotten",
        });
    }
    if body.as_deref().unwrap_or("").trim().is_empty() {
        return Ok(VectorEligibility::Ineligible {
            reason: "empty_body",
        });
    }
    let archived: i64 = store
        .core()
        .query_row(
            "SELECT COALESCE((SELECT archived FROM lane1_object_archive_state WHERE object_internal_id = ?1), 0)",
            params![object_internal_id],
            |r| r.get(0),
        )?;
    if archived != 0 {
        return Ok(VectorEligibility::Ineligible { reason: "archived" });
    }

    // Old migration rows lacking an actual searchable scope are not model inputs.
    let scope: Option<(String, String)> = store.core().query_row(
        "SELECT member, workspace FROM memory_layer_scope WHERE object_internal_id=?1",
        [object_internal_id], |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional()?;
    if matches!(prefix.as_str(), "LT" | "EP") {
        let scoped = matches!(&scope, Some((member, workspace)) if !member.trim().is_empty() && !workspace.trim().is_empty());
        // A proven user-global shared ordinary LT is deliberately workspace-free.
        // It still has authoritative shared visibility evidence; a missing/unknown
        // scope and all private EP remain ineligible without exact workspace.
        let global_shared_lt = prefix == "LT" && matches!(&scope, Some((m,w)) if m=="shared"&&w.is_empty())
            && table_exists(store.core(),"memory_shared_scope")?
            && store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_shared_scope WHERE object_internal_id=?1 AND visibility='user-global' AND TRIM(evidence_ref)<>'')",[object_internal_id],|r|r.get::<_,bool>(0))?;
        if !scoped && !global_shared_lt { return Ok(VectorEligibility::Ineligible { reason: "unresolved_scope" }); }
    }
    if table_exists(store.core(), "lane4_read_projection")? {
        let unresolved: bool = store.core().query_row(
            "SELECT EXISTS(SELECT 1 FROM lane4_read_projection WHERE target_internal_id=?1 AND projection_kind='scope' AND state<>'materialized')
              AND NOT EXISTS(SELECT 1 FROM lane4_read_projection WHERE target_internal_id=?1 AND projection_kind='scope' AND state='materialized')",
            [object_internal_id], |r| r.get(0),
        )?;
        if unresolved {
            return Ok(VectorEligibility::Ineligible { reason: "unresolved_scope" });
        }
    }
    match prefix.as_str() {
        "LT" => {
            // Check cold state if lane1_cold_state exists
            let is_cold: i64 = if table_exists(store.core(), "lane1_cold_state")? {
                store.core().query_row(
                    "SELECT COALESCE((SELECT is_cold FROM lane1_cold_state WHERE object_internal_id = ?1), 0)",
                    params![object_internal_id],
                    |r| r.get(0),
                )?
            } else {
                0
            };
            let importance: i64 = if table_exists(store.core(), "lane1_importance")? {
                store.core().query_row(
                    "SELECT COALESCE((SELECT importance FROM lane1_importance WHERE object_internal_id=?1), 3)",
                    [object_internal_id], |r| r.get(0),
                )?
            } else { 3 };
            // Without a persisted cold marker, the R2 default heat policy still applies.
            // A persisted cold marker remains authoritative until maintenance reheats it.
            let policy = console_memory_v2::recall_ext::RecallPolicy::default();
            // Migrated rows with unknown thermal provenance cannot become hot just because
            // they have a high default/stored importance. Require the actual projected rows,
            // their current heat to agree, and a coherent lifecycle state.
            let migrated: bool = store.core().query_row(
                "SELECT EXISTS(SELECT 1 FROM offline_id_map m JOIN content_objects o
                  ON o.internal_id=m.new_internal_id AND o.display_id=m.new_display_id
                  WHERE o.internal_id=?1)",
                [object_internal_id], |r| r.get(0),
            )?;
            if migrated {
                let state: Option<(f64, i64, i64, i64)> = store.core().query_row(
                    "SELECT h.last_heat, h.updated_at_ms, i.importance, c.is_cold
                     FROM lane1_heat h JOIN lane1_importance i ON i.object_internal_id=h.object_internal_id
                     JOIN lane1_cold_state c ON c.object_internal_id=h.object_internal_id
                     WHERE h.object_internal_id=?1",
                    [object_internal_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                ).optional()?;
                let Some((known_heat, known_at, known_importance, known_cold)) = state else {
                    return Ok(VectorEligibility::Ineligible { reason: "unknown_thermal_state" });
                };
                if known_at <= 0 || !known_heat.is_finite() || known_heat < 0.0
                    || !heat.is_finite() || (known_heat - heat).abs() > 1e-8
                    || !(1..=5).contains(&known_importance) || !(0..=1).contains(&known_cold)
                    || known_importance != importance || known_cold != is_cold
                    || (known_importance >= 4 && known_cold != 0)
                    || (known_importance < 4 && known_cold != 0
                        && known_heat / policy.max_heat >= policy.long_term_reheat_threshold) {
                    return Ok(VectorEligibility::Ineligible { reason: "inconsistent_thermal_state" });
                }
                if table_exists(store.core(), "lane4_read_projection")? {
                    let unresolved_thermal: bool = store.core().query_row(
                        "SELECT EXISTS(SELECT 1 FROM lane4_read_projection WHERE target_internal_id=?1 AND projection_kind='thermal' AND state<>'materialized')
                         AND NOT EXISTS(SELECT 1 FROM lane4_read_projection WHERE target_internal_id=?1 AND projection_kind='thermal' AND state='materialized')",
                        [object_internal_id], |r| r.get(0),
                    )?;
                    if unresolved_thermal {
                        return Ok(VectorEligibility::Ineligible { reason: "unknown_thermal_state" });
                    }
                }
            }
            // All scoped LT, not only imported ones, use the authoritative R2
            // thermal witness and effective-time hysteresis. Missing evidence cannot
            // become hot from a default, and elapsed effective hours affect eligibility.
            let Some(obj) = store.get_object(object_internal_id)? else {
                return Ok(VectorEligibility::Ineligible { reason: "unresolved_scope" });
            };
            match console_memory_v2::recall_ext::thermal_snapshot(store, &obj, store.now_ms(), &policy)? {
                Some((_, console_memory_v2::Temperature::Hot)) => Ok(VectorEligibility::Eligible { prefix }),
                Some((_, console_memory_v2::Temperature::Cold)) => Ok(VectorEligibility::Ineligible { reason: "long_term_cold" }),
                _ => Ok(VectorEligibility::Ineligible { reason: "unknown_thermal_state" }),
            }
        }
        "EP" => {
            // An EP prefix alone is not proof of a reviewed formal episode.
            let is_formal = if table_exists(store.core(), "lane1_episodic_meta")? {
                store.core().query_row(
                    "SELECT EXISTS(SELECT 1 FROM lane1_episodic_meta
                      WHERE object_internal_id=?1 AND is_formal=1 AND owner_member=?2)",
                    params![object_internal_id, scope.as_ref().map(|v| v.0.as_str()).unwrap_or("")],
                    |r| r.get::<_, bool>(0),
                )?
            } else { false };
            if !is_formal {
                return Ok(VectorEligibility::Ineligible { reason: "episodic_draft" });
            }
            Ok(VectorEligibility::Eligible { prefix })
        }
        "ST" => Ok(VectorEligibility::Ineligible {
            reason: "short_term_never_vectorized",
        }),
        "PM" => Ok(VectorEligibility::Ineligible {
            reason: "permanent_never_vectorized",
        }),
        "TX" => Ok(VectorEligibility::Ineligible {
            reason: "transcript_never_vectorized",
        }),
        "EV" | "TP" => Ok(VectorEligibility::Ineligible {
            reason: "topic_or_event_never_vectorized",
        }),
        _ => Ok(VectorEligibility::Ineligible {
            reason: "unsupported_prefix",
        }),
    }
}

/// Release unified vectors for any LT objects that have turned cold (preserving lexical/topic/event retrieval).
pub fn release_cold_vectors(store: &MemoryStore) -> Result<usize> {
    init_vector_model_tables(store)?;
    if !table_exists(store.core(), "lane1_cold_state")? {
        return Ok(0);
    }
    let deleted = store.core().execute(
        "DELETE FROM lane1_unified_vectors
         WHERE prefix = 'LT'
           AND object_internal_id IN (
               SELECT object_internal_id FROM lane1_cold_state WHERE is_cold != 0
           )",
        [],
    )?;
    Ok(deleted)
}

#[derive(Debug, Clone)]
pub struct EligibleSource {
    pub object_internal_id: i64,
    pub prefix: String,
    pub text: String,
    pub content_hash: String,
}

/// Snapshot all currently eligible sources (LT Hot + Formal EP) deterministically.
pub fn collect_eligible_sources(store: &MemoryStore) -> Result<BTreeMap<i64, EligibleSource>> {
    collect_eligible_sources_until(store, None)
}

/// Optional deadline for the recall channel's live verification scan.
pub fn collect_eligible_sources_until(store: &MemoryStore, deadline: Option<std::time::Instant>) -> Result<BTreeMap<i64, EligibleSource>> {
    init_vector_model_tables(store)?;
    let mut stmt = store.core().prepare(
        "SELECT internal_id, prefix, body FROM content_objects
         WHERE prefix IN ('LT', 'EP') AND deleted = 0 AND forgotten = 0
         ORDER BY internal_id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })?;
    let mut out = BTreeMap::new();
    for row in rows {
        if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
            return Err(MemoryError::Conflict("ONNX index validation timed out".into()));
        }
        let (id, prefix, body_opt) = row?;
        if matches!(
            check_vector_eligibility_initialized(store, id)?,
            VectorEligibility::Eligible { .. }
        ) {
            let text = body_opt.unwrap_or_default();
            let content_hash = sha1_hex(format!("{prefix} {text}").as_bytes());
            out.insert(
                id,
                EligibleSource {
                    object_internal_id: id,
                    prefix,
                    text,
                    content_hash,
                },
            );
        }
    }
    Ok(out)
}

/// Pluggable encoder interface for local unified vector model (real ONNX or synthetic test fixture).
pub trait VectorEncoder {
    fn encode(&self, text: &str) -> Result<Vec<f32>>;
    fn provider(&self) -> &str;
    fn device_id(&self) -> Option<i32>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagePrepareReport {
    pub fingerprint: String,
    pub dim: usize,
    pub total_eligible: usize,
    pub encoded_this_step: usize,
    pub reused_from_stage: usize,
    pub remaining: usize,
    pub complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveIndexState {
    pub fingerprint: String,
    pub dim: usize,
    pub provider: String,
    pub device_id: Option<i32>,
    pub model_dir: String,
    pub switched_at_ms: i64,
    pub vector_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivateOutcome {
    Switched(ActiveIndexState),
    SnapshotMismatch(String),
}

/// Pausable / resumable staging rebuild step.
/// - `max_items_per_step = Some(n)` pauses after encoding at most `n` new items (reused items don't consume budget).
/// - Refuses to overwrite a non-staging SQLite DB.
/// - Refuses to mix stages from a different model fingerprint or dimension.
pub fn prepare_rebuild_step(
    store: &MemoryStore,
    stage_path: &Path,
    models_root: &Path,
    encoder: &dyn VectorEncoder,
    max_items_per_step: Option<usize>,
) -> Result<StagePrepareReport> {
    init_vector_model_tables(store)?;
    let cfg = LocalEmbeddingConfig::load_from_root(models_root)?;
    let fingerprint = model_fingerprint(models_root, &cfg)?;

    let warm = encoder.encode("向量索引维度确认")?;
    let dim = warm.len();
    if dim == 0 || !is_valid_f32_vec(&warm) {
        return Err(MemoryError::InvalidArgument(
            "encoder produced invalid warm-up vector".into(),
        ));
    }

    let sources = collect_eligible_sources(store)?;

    let stage = Connection::open(stage_path)?;
    stage.busy_timeout(std::time::Duration::from_secs(15))?;
    let table_count: i64 = stage.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
        [],
        |r| r.get(0),
    )?;
    let has_stage_meta = table_exists(&stage, "stage_meta")?;
    if table_count > 0 && !has_stage_meta {
        return Err(MemoryError::Conflict(
            "refusing to overwrite a non-staging DB".into(),
        ));
    }

    stage.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE IF NOT EXISTS stage_meta (
             id INTEGER PRIMARY KEY CHECK (id = 1),
             fingerprint TEXT NOT NULL,
             dim INTEGER NOT NULL,
             complete INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS stage_vectors (
             object_internal_id INTEGER PRIMARY KEY,
             prefix TEXT NOT NULL,
             content_hash TEXT NOT NULL,
             dim INTEGER NOT NULL,
             vec BLOB NOT NULL
         );",
    )?;

    let existing_meta: Option<(String, i64, i64)> = stage
        .query_row(
            "SELECT fingerprint, dim, complete FROM stage_meta WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if let Some((old_fp, old_dim, _)) = &existing_meta {
        if old_fp != &fingerprint || *old_dim != dim as i64 {
            return Err(MemoryError::Conflict(
                "stage belongs to another model fingerprint or dimension; use a new stage path"
                    .into(),
            ));
        }
    }

    stage.execute(
        "INSERT INTO stage_meta (id, fingerprint, dim, complete)
         VALUES (1, ?1, ?2, 0)
         ON CONFLICT(id) DO UPDATE SET complete = 0",
        params![fingerprint, dim as i64],
    )?;

    // Sort by text length to avoid repeated dynamic shape reallocations (matching legacy).
    let mut ordered: Vec<&EligibleSource> = sources.values().collect();
    ordered.sort_by_key(|s| (s.text.chars().count(), s.object_internal_id));

    let mut reused = 0usize;
    let mut encoded = 0usize;
    let mut remaining = 0usize;
    let live_ids: BTreeSet<i64> = sources.keys().copied().collect();

    for src in ordered {
        let existing: Option<(String, i64, Vec<u8>)> = stage
            .query_row(
                "SELECT content_hash, dim, vec FROM stage_vectors WHERE object_internal_id = ?1",
                params![src.object_internal_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((h, d, blob)) = existing {
            if h == src.content_hash && d == dim as i64 && is_valid_packed_vec(&blob, dim) {
                reused += 1;
                continue;
            }
        }
        if max_items_per_step.is_some_and(|limit| encoded >= limit) {
            remaining += 1;
            continue;
        }
        let raw_vec = encoder.encode(&src.text)?;
        if raw_vec.len() != dim || !is_valid_f32_vec(&raw_vec) {
            return Err(MemoryError::InvalidArgument(
                "invalid or mixed-dimension embedding".into(),
            ));
        }
        let normed: Vec<f32> = normalize_vector(&raw_vec.iter().map(|&x| f64::from(x)).collect::<Vec<_>>())?
            .into_iter()
            .map(|x| x as f32)
            .collect();
        let blob = pack_f32(&normed);
        stage.execute(
            "INSERT INTO stage_vectors (object_internal_id, prefix, content_hash, dim, vec)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(object_internal_id) DO UPDATE SET
                 prefix = excluded.prefix,
                 content_hash = excluded.content_hash,
                 dim = excluded.dim,
                 vec = excluded.vec",
            params![src.object_internal_id, src.prefix, src.content_hash, dim as i64, blob],
        )?;
        encoded += 1;
    }

    // Prune stale vectors that are no longer eligible
    let mut staged_ids_stmt = stage.prepare("SELECT object_internal_id FROM stage_vectors")?;
    let staged_ids: Vec<i64> = staged_ids_stmt
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    drop(staged_ids_stmt);
    for id in staged_ids {
        if !live_ids.contains(&id) {
            stage.execute(
                "DELETE FROM stage_vectors WHERE object_internal_id = ?1",
                params![id],
            )?;
        }
    }

    let complete = remaining == 0;
    if complete {
        stage.execute("UPDATE stage_meta SET complete = 1 WHERE id = 1", [])?;
    }

    Ok(StagePrepareReport {
        fingerprint,
        dim,
        total_eligible: sources.len(),
        encoded_this_step: encoded,
        reused_from_stage: reused,
        remaining,
        complete,
    })
}

/// Verify staged vectors against live eligible snapshot and atomically switch active unified index.
/// If live data diverged or stage is incomplete/mismatched, keeps old index untouched and returns `SnapshotMismatch`.
pub fn verify_and_activate_stage(
    store: &MemoryStore,
    stage_path: &Path,
    models_root: &Path,
    now_ms: i64,
) -> Result<ActivateOutcome> {
    init_vector_model_tables(store)?;
    let cfg = LocalEmbeddingConfig::load_from_root(models_root)?;
    let live_fp = model_fingerprint(models_root, &cfg)?;

    if !stage_path.is_file() {
        return Ok(ActivateOutcome::SnapshotMismatch(
            "stage database does not exist".into(),
        ));
    }
    let stage = Connection::open(stage_path)?;
    if !table_exists(&stage, "stage_meta")? || !table_exists(&stage, "stage_vectors")? {
        return Ok(ActivateOutcome::SnapshotMismatch(
            "stage database is missing stage_meta or stage_vectors".into(),
        ));
    }
    let meta: Option<(String, i64, i64)> = stage
        .query_row(
            "SELECT fingerprint, dim, complete FROM stage_meta WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((stage_fp, stage_dim, complete)) = meta else {
        return Ok(ActivateOutcome::SnapshotMismatch(
            "stage_meta row missing".into(),
        ));
    };
    if complete == 0 {
        return Ok(ActivateOutcome::SnapshotMismatch(
            "stage rebuild is not complete yet".into(),
        ));
    }
    if stage_fp != live_fp {
        return Ok(ActivateOutcome::SnapshotMismatch(format!(
            "model fingerprint mismatch: stage={stage_fp} live={live_fp}"
        )));
    }
    if stage_dim <= 0 {
        return Ok(ActivateOutcome::SnapshotMismatch(
            "stage dimension must be positive".into(),
        ));
    }
    let dim = stage_dim as usize;

    // Load all staged vectors
    let mut staged = BTreeMap::<i64, (String, String, Vec<u8>)>::new();
    {
        let mut stmt = stage.prepare(
            "SELECT object_internal_id, prefix, content_hash, dim, vec FROM stage_vectors",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, Vec<u8>>(4)?,
            ))
        })?;
        for row in rows {
            let (id, prefix, hash, d, vec_blob) = row?;
            if d != stage_dim || !is_valid_packed_vec(&vec_blob, dim) {
                return Ok(ActivateOutcome::SnapshotMismatch(format!(
                    "corrupted or mixed-dimension vector in stage for object {id}"
                )));
            }
            staged.insert(id, (prefix, hash, vec_blob));
        }
    }

    // Compare strictly against live eligible snapshot inside an IMMEDIATE transaction
    let conn = store.core();
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let tx_res: Result<ActivateOutcome> = (|| {
        let live_sources = collect_eligible_sources(store)?;
        if staged.len() != live_sources.len() {
            return Ok(ActivateOutcome::SnapshotMismatch(format!(
                "eligible object count diverged: stage={} live={}",
                staged.len(),
                live_sources.len()
            )));
        }
        for (id, src) in &live_sources {
            let Some((sp, sh, _)) = staged.get(id) else {
                return Ok(ActivateOutcome::SnapshotMismatch(format!(
                    "missing staged vector for live object {id}"
                )));
            };
            if sp != &src.prefix || sh != &src.content_hash {
                return Ok(ActivateOutcome::SnapshotMismatch(format!(
                    "content hash diverged for object {id}"
                )));
            }
        }

        // Atomic replacement of active unified vectors & state
        conn.execute("DELETE FROM lane1_unified_vectors", [])?;
        for (id, (prefix, hash, vec_blob)) in &staged {
            conn.execute(
                "INSERT INTO lane1_unified_vectors
                 (object_internal_id, prefix, content_hash, fingerprint, dim, vector, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![id, prefix, hash, stage_fp, stage_dim, vec_blob, now_ms],
            )?;
        }
        let model_dir_str = cfg
            .model_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from(DEFAULT_EMBED_MODEL))
            .to_string_lossy()
            .to_string();
        conn.execute(
            "INSERT INTO lane1_embedding_index_state
             (id, fingerprint, dim, provider, device_id, model_dir, switched_at_ms)
             VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET
                 fingerprint = excluded.fingerprint,
                 dim = excluded.dim,
                 provider = excluded.provider,
                 device_id = excluded.device_id,
                 model_dir = excluded.model_dir,
                 switched_at_ms = excluded.switched_at_ms",
            params![
                stage_fp,
                stage_dim,
                cfg.provider,
                if cfg.provider=="directml" { Some(cfg.device_id.unwrap_or(0)) } else { cfg.device_id },
                model_dir_str,
                now_ms
            ],
        )?;
        Ok(ActivateOutcome::Switched(ActiveIndexState {
            fingerprint: stage_fp.clone(),
            dim,
            provider: cfg.provider.clone(),
            device_id: if cfg.provider=="directml" { Some(cfg.device_id.unwrap_or(0)) } else { cfg.device_id },
            model_dir: model_dir_str,
            switched_at_ms: now_ms,
            vector_count: staged.len(),
        }))
    })();
    match tx_res {
        Ok(ActivateOutcome::Switched(state)) => {
            conn.execute_batch("COMMIT")?;
            return Ok(ActivateOutcome::Switched(state));
        }
        Ok(mismatch) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Ok(mismatch);
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e);
        }
    }


}

pub fn active_index_state(store: &MemoryStore) -> Result<Option<ActiveIndexState>> {
    init_vector_model_tables(store)?;
    let row: Option<(String, i64, String, Option<i32>, String, i64)> = store
        .core()
        .query_row(
            "SELECT fingerprint, dim, provider, device_id, model_dir, switched_at_ms
             FROM lane1_embedding_index_state WHERE id = 1",
            [],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;
    let Some((fingerprint, dim, provider, device_id, model_dir, switched_at_ms)) = row else {
        return Ok(None);
    };
    let count: i64 = store
        .core()
        .query_row("SELECT COUNT(*) FROM lane1_unified_vectors", [], |r| {
            r.get(0)
        })?;
    Ok(Some(ActiveIndexState {
        fingerprint,
        dim: dim as usize,
        provider,
        device_id,
        model_dir,
        switched_at_ms,
        vector_count: count as usize,
    }))
}

pub fn query_unified_vector(
    store: &MemoryStore,
    object_internal_id: i64,
) -> Result<Option<Vec<f32>>> {
    init_vector_model_tables(store)?;
    if !matches!(check_vector_eligibility_initialized(store, object_internal_id)?, VectorEligibility::Eligible { .. }) {
        return Ok(None);
    }
    let row: Option<(i64, Vec<u8>, String, String, String)> = store
        .core()
        .query_row(
            "SELECT v.dim, v.vector, v.content_hash, o.prefix, o.body
             FROM lane1_unified_vectors v
             JOIN lane1_embedding_index_state a ON a.id=1 AND v.fingerprint=a.fingerprint AND v.dim=a.dim
             JOIN content_objects o ON o.internal_id=v.object_internal_id AND o.prefix=v.prefix
             WHERE object_internal_id = ?1",
            params![object_internal_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((dim, blob, indexed_hash, prefix, body)) = row else {
        return Ok(None);
    };
    if indexed_hash != sha1_hex(format!("{prefix}\u{0}{body}").as_bytes())
        || dim <= 0 || !is_valid_packed_vec(&blob, dim as usize) {
        return Ok(None);
    }
    Ok(Some(unpack_f32(&blob)))
}

pub fn pack_f32(v: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 4);
    for &x in v {
        out.extend_from_slice(&x.to_le_bytes());
    }
    out
}

pub fn unpack_f32(blob: &[u8]) -> Vec<f32> {
    blob.chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

fn is_valid_f32_vec(v: &[f32]) -> bool {
    if v.is_empty() || v.iter().any(|x| !x.is_finite()) {
        return false;
    }
    let norm_sq: f64 = v.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
    norm_sq.is_finite() && norm_sq > 1e-12
}

fn is_valid_packed_vec(blob: &[u8], dim: usize) -> bool {
    if dim == 0 || blob.len() != dim * 4 {
        return false;
    }
    is_valid_f32_vec(&unpack_f32(blob))
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        params![name],
        |r| r.get(0),
    )?;
    Ok(exists)
}

pub(crate) fn sha1_hex(bytes: &[u8]) -> String {
    let mut h = Sha1::new();
    h.update(bytes);
    hex_encode(&h.finalize())
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn split_top_level_json_pairs(s: &str) -> Result<Vec<(String, String)>> {
    let mut pairs = Vec::new();
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(pairs);
    }
    let mut chars = trimmed.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        if chars.peek().is_none() {
            break;
        }
        let key = read_json_string(&mut chars)?;
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        if chars.next() != Some(':') {
            return Err(MemoryError::InvalidArgument(
                "expected ':' in embedding-config.json".into(),
            ));
        }
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let val = if chars.peek() == Some(&'"') {
            let s = read_json_string(&mut chars)?;
            let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
            format!("\"{escaped}\"")
        } else {
            let mut buf = String::new();
            while let Some(&c) = chars.peek() {
                if c == ',' {
                    break;
                }
                buf.push(c);
                chars.next();
            }
            buf.trim().to_string()
        };
        pairs.push((key, val));
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        match chars.peek() {
            Some(',') => {
                chars.next();
            }
            None => break,
            Some(other) => {
                return Err(MemoryError::InvalidArgument(format!(
                    "unexpected token '{other}' in embedding-config.json"
                )));
            }
        }
    }
    Ok(pairs)
}

fn read_json_string(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Result<String> {
    if chars.next() != Some('"') {
        return Err(MemoryError::InvalidArgument(
            "expected '\"' in embedding-config.json".into(),
        ));
    }
    let mut out = String::new();
    while let Some(c) = chars.next() {
        if c == '"' {
            return Ok(out);
        }
        if c == '\\' {
            let esc = chars.next().ok_or_else(|| {
                MemoryError::InvalidArgument("unterminated escape in JSON string".into())
            })?;
            match esc {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                other => out.push(other),
            }
        } else {
            out.push(c);
        }
    }
    Err(MemoryError::InvalidArgument(
        "unterminated string in embedding-config.json".into(),
    ))
}

fn parse_opt_json_string(val: &str) -> Result<Option<String>> {
    let v = val.trim();
    if v == "null" {
        return Ok(None);
    }
    let mut chars = v.chars().peekable();
    let s = read_json_string(&mut chars)?;
    if s.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(s))
    }
}
