//! Explicit local operator configuration. Normal HTTP/MCP clients cannot supply model paths,
//! start workers, build indexes, or select execution providers.
use console_memory_v2::lane1_full_recall::{
    execute_full_recall, FullRecallOutcome, FullRecallRequest, RecallSessionState,
};
use console_memory_v2::lane1_vector_model::{VectorBackendKind, VectorEncoder};
use console_memory_v2::lane_onnx::{self, IsolatedOnnx, OnnxLoad, OnnxOptions};
use console_memory_v2::{MemoryError, MemoryStore, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

pub const MODEL_ROOT_ENV: &str = "UC_MEMORY_V2_ONNX_MODELS_ROOT";
pub const WORKER_ENV: &str = "UC_MEMORY_V2_ONNX_WORKER";
pub const PROVIDER_ENV: &str = "UC_MEMORY_V2_ONNX_PROVIDER";
pub const TIMEOUT_ENV: &str = "UC_MEMORY_V2_ONNX_TIMEOUT_MS";
const DEFAULT_TIMEOUT_MS: u64 = 10_000;

/// Explicit provider must match model configuration; never replace DirectML with CPU.
pub fn explicit_provider_options(
    models_root: &Path,
    worker: &Path,
    provider: &str,
    timeout_ms: u64,
) -> Result<OnnxOptions> {
    if !matches!(provider,"cpu"|"directml") {
        return Err(MemoryError::InvalidArgument(
            "requested ONNX provider unsupported: cpu or directml only".into(),
        ));
    }
    if !models_root.is_absolute() || !worker.is_absolute() {
        return Err(MemoryError::InvalidArgument(
            "ONNX models root and trusted worker must be absolute operator paths".into(),
        ));
    }
    if !(10..=60_000).contains(&timeout_ms) {
        return Err(MemoryError::InvalidArgument("ONNX timeout must be 10..60000 ms".into()));
    }
    if OnnxOptions::configured_provider(models_root)? != provider { return Err(MemoryError::InvalidArgument("requested provider does not match verified configuration".into())); }
    let mut opts = OnnxOptions::from_manifest(models_root, worker)?;
    opts.timeout = Duration::from_millis(timeout_ms);
    Ok(opts)
}

struct Runtime {
    models_root: PathBuf,
    loaded: OnnxLoad,
    requested: String,
}
static MODELS: OnceLock<Mutex<HashMap<PathBuf, Arc<Runtime>>>> = OnceLock::new();

fn models() -> &'static Mutex<HashMap<PathBuf, Arc<Runtime>>> {
    MODELS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn fallback(reason: impl Into<String>) -> VectorBackendKind {
    VectorBackendKind::lexical_fallback(reason)
}

/// Error reasons returned to normal clients deliberately omit absolute paths, SQL and text.
fn safe_reason(reason: &str) -> String {
    let lower = reason.to_ascii_lowercase();
    let label = if (lower.contains("assigned to the default cpu ep") && lower.contains("fallback")) || lower.contains("cpu fallback prohibited") {
        "DirectML model graph requires CPU node placement; CPU fallback prohibited"
    } else if lower.contains("directml placement proof") || lower.contains("directml cpu node") {
        "DirectML GPU placement or CPU shape-only proof failed"
    } else if lower.contains("directml gpu placement") {
        "DirectML GPU placement or CPU shape-only proof failed"
    } else if lower.contains("unsupported") || lower.contains("cpu only") {
        "requested ONNX provider unsupported"
    } else if lower.contains("timeout") || lower.contains("timed out") {
        "local ONNX inference or startup timed out"
    } else if lower.contains("no active unified") {
        "no active verified ONNX index"
    } else if lower.contains("index") || lower.contains("stale") {
        "ONNX index unavailable or stale; rebuild required"
    } else if lower.contains("missing") || lower.contains("not found") {
        "local ONNX artifacts or worker missing"
    } else if lower.contains("disabled") || lower.contains("not configured") {
        "local ONNX model not configured"
    } else if lower.contains("incomplete") {
        "explicit ONNX operator configuration incomplete"
    } else {
        "local ONNX worker or artifacts unavailable or unverified"
    };
    label.into()
}

fn sanitize(backend: VectorBackendKind) -> VectorBackendKind {
    match backend {
        VectorBackendKind::LexicalKeywordFallback { reason, .. } => fallback(safe_reason(&reason)),
        other => other,
    }
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Start an optional isolated worker at service startup, not on a normal request.
/// No explicit model configuration means no path probing and no model loading.
/// Return fallback instead of refusing to open an otherwise healthy memory service.
pub fn attach(store: &MemoryStore) -> Result<()> {
    let root = env_path(MODEL_ROOT_ENV);
    let worker = env_path(WORKER_ENV);
    let provider = std::env::var(PROVIDER_ENV).ok();
    let timeout_raw = std::env::var(TIMEOUT_ENV).ok();
    if root.is_none() && worker.is_none() && provider.is_none() && timeout_raw.is_none() {
        return Ok(());
    }
    let requested = match provider.as_deref() {
        Some("cpu") => "cpu",
        Some("directml") => "directml",
        Some(_) => "unsupported",
        None => "unspecified",
    }.to_string();
    let models_root = root.clone().unwrap_or_default();
    let loaded = match (root, worker, provider) {
        (Some(root), Some(worker), Some(provider)) => {
            let timeout = timeout_raw.as_deref().map(str::parse::<u64>)
                .transpose().map_err(|_| MemoryError::InvalidArgument("invalid ONNX timeout".into()));
            match timeout.and_then(|ms| explicit_provider_options(
                &root, &worker, &provider, ms.unwrap_or(DEFAULT_TIMEOUT_MS)
            )).and_then(|opts| IsolatedOnnx::start(&opts)) {
                Ok(encoder) => OnnxLoad::Ready(encoder),
                Err(err) => OnnxLoad::Fallback(fallback(safe_reason(&err.to_string()))),
            }
        }
        _ => OnnxLoad::Fallback(fallback("explicit ONNX operator configuration incomplete")),
    };
    models().lock().map_err(|_| MemoryError::Conflict("ONNX service state unavailable".into()))?
        .insert(store.root().to_path_buf(), Arc::new(Runtime { models_root, loaded, requested }));
    Ok(())
}

fn runtime(store: &MemoryStore) -> Result<Option<Arc<Runtime>>> {
    Ok(models().lock()
        .map_err(|_| MemoryError::Conflict("ONNX service state unavailable".into()))?
        .get(store.root()).cloned())
}

/// Exposed for clean process shutdown / in-process embedding. Do not use as an MCP tool.
pub fn detach(store_root: &Path) {
    if let Ok(mut states) = models().lock() {
        states.remove(store_root);
    }
}

pub fn requested_provider(store: &MemoryStore) -> Result<Option<String>> {
    Ok(runtime(store)?.map(|r| r.requested.clone()))
}

pub fn recall(
    store: &MemoryStore,
    state: &mut RecallSessionState,
    req: &FullRecallRequest,
) -> Result<FullRecallOutcome> {
    let mut out = if let Some(runtime) = runtime(store)? {
        lane_onnx::recall(store, state, req, &runtime.models_root, &runtime.loaded)?
    } else {
        let mut lexical = execute_full_recall(store, state, req, None)?;
        lexical.vector_backend = fallback("local ONNX model not configured");
        lexical
    };
    out.vector_backend = sanitize(out.vector_backend);
    Ok(out)
}

/// Supervisor liveness checks must not scan every vector on each heartbeat.
/// Actual recall/vector-status uses `backend` and verifies the complete index.
pub fn supervisor_backend(store: &MemoryStore) -> Result<VectorBackendKind> {
    let Some(runtime) = runtime(store)? else { return Ok(fallback("local ONNX model not configured")); };
    match &runtime.loaded {
        OnnxLoad::Fallback(kind) => Ok(sanitize(kind.clone())),
        OnnxLoad::Ready(encoder) => {
            let active = console_memory_v2::lane1_vector_model::active_index_state(store)?;
            if !active.as_ref().is_some_and(|a| a.fingerprint == encoder.fingerprint() && a.dim == encoder.dimension() && a.provider == encoder.provider() && a.device_id == encoder.device_id()) {
                return Ok(fallback("no active verified ONNX index"));
            }
            Ok(encoder.backend().unwrap_or_else(|e| fallback(safe_reason(&e.to_string()))))
        }
    }
}

pub enum QueryEncodeOutcome {
    Ready(Vec<f32>, VectorBackendKind),
    Fallback(Option<String>),
}

pub fn encode_query_if_ready(
    store: &MemoryStore,
    query: &str,
) -> Result<QueryEncodeOutcome> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(QueryEncodeOutcome::Fallback(None));
    }
    let Some(runtime) = runtime(store)? else {
        return Ok(QueryEncodeOutcome::Fallback(None));
    };
    let OnnxLoad::Ready(encoder) = &runtime.loaded else {
        return Ok(QueryEncodeOutcome::Fallback(None));
    };
    match encoder.check_active_index(store, &runtime.models_root) {
        Ok(()) => {}
        Err(
            err @ (MemoryError::Sqlite(_)
            | MemoryError::ContentReadBlocked(_)
            | MemoryError::Forbidden(_)
            | MemoryError::AllocatorUnsafe(_)),
        ) => return Err(err),
        Err(err) => {
            return Ok(QueryEncodeOutcome::Fallback(Some(safe_reason(
                &err.to_string(),
            ))));
        }
    }
    match (encoder.encode(trimmed), encoder.backend()) {
        (Ok(vec), Ok(kind)) if !vec.is_empty() => {
            Ok(QueryEncodeOutcome::Ready(vec, sanitize(kind)))
        }
        (Err(err), _) | (_, Err(err)) => Ok(QueryEncodeOutcome::Fallback(Some(safe_reason(
            &err.to_string(),
        )))),
        (Ok(_), Ok(_)) => Ok(QueryEncodeOutcome::Fallback(Some(
            "ONNX query encoder returned empty vector".into(),
        ))),
    }
}

pub fn backend(store: &MemoryStore) -> Result<VectorBackendKind> {
    let Some(runtime) = runtime(store)? else {
        return Ok(fallback("local ONNX model not configured"));
    };
    match &runtime.loaded {
        OnnxLoad::Fallback(kind) => Ok(sanitize(kind.clone())),
        OnnxLoad::Ready(encoder) => {
            let check = encoder.check_active_index(store, &runtime.models_root)
                .and_then(|_| encoder.backend());
            match check {
                Ok(kind) => Ok(kind),
                // Content read/authorization/storage errors are not disguised as model failure.
                Err(err @ (MemoryError::Sqlite(_) | MemoryError::ContentReadBlocked(_)
                    | MemoryError::Forbidden(_) | MemoryError::AllocatorUnsafe(_))) => Err(err),
                Err(err) => Ok(fallback(safe_reason(&err.to_string()))),
            }
        }
    }
}
