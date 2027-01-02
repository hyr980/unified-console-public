//! ONNX boundary tests. Real-model tests are opt-in and fail if their fixture is absent.
//! SPDX-License-Identifier: GPL-3.0-only

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use console_memory_v2::lane1_full_recall::{FullRecallRequest, RecallSessionState};
use console_memory_v2::lane1_topic_event::{
    create_episodic_draft, review_episodic_draft, DraftReviewDecision, EpisodicDraftInput,
};
use console_memory_v2::lane1_vector_model::{
    self as vm, ActivateOutcome, LocalEmbeddingConfig, VectorBackendKind, VectorEncoder,
};
use console_memory_v2::lane_onnx::{
    self as onnx, IsolatedOnnx, OnnxLoad, OnnxOptions, OnnxPins, VerifiedArtifacts,
};
use console_memory_v2::{
    MemoryError, MemoryStore, Prefix, SourceInput, SystemClock, TaskCredentialInput, WriteContext,
};
use tempfile::TempDir;

const MODEL: &str = "bge-small-zh-v1.5/onnx/model_quantized.onnx";
const TOKENIZER: &str = "bge-small-zh-v1.5/tokenizer.json";
const RUNTIME: &str = if cfg!(windows) {
    "onnxruntime.dll"
} else if cfg!(target_os = "macos") {
    "libonnxruntime.dylib"
} else {
    "libonnxruntime.so"
};

fn write_manifest(root: &Path) {
    let mut entries = Vec::new();
    for name in [MODEL, TOKENIZER, RUNTIME] {
        let data = fs::read(root.join(name)).unwrap();
        entries.push(format!(
            r#"{{"file":"{}","bytes":{},"sha256":"{}"}}"#,
            name,
            data.len(),
            onnx::artifact_sha256(&data)
        ));
    }
    fs::write(
        root.join("manifest.json"),
        format!("[{}]", entries.join(",")),
    )
    .unwrap();
}

fn synthetic() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("models");
    fs::create_dir_all(root.join("bge-small-zh-v1.5/onnx")).unwrap();
    fs::write(root.join(MODEL), b"synthetic-not-an-onnx-model").unwrap();
    fs::write(root.join(TOKENIZER), b"synthetic-not-a-tokenizer").unwrap();
    fs::write(root.join(RUNTIME), b"synthetic-not-a-runtime").unwrap();
    write_manifest(&root);
    (dir, root)
}

fn options(root: &Path, worker: &Path) -> OnnxOptions {
    OnnxOptions::from_manifest(root, worker).unwrap()
}

fn start_error(o: &OnnxOptions) -> String {
    match IsolatedOnnx::start(o) {
        Ok(_) => panic!("unexpected successful ONNX start"),
        Err(e) => e.to_string(),
    }
}

fn store(dir: &Path) -> MemoryStore {
    MemoryStore::open_with_anchor(dir.join("data"), dir.join("anchor"), Arc::new(SystemClock))
        .unwrap()
}

fn ctx() -> WriteContext {
    WriteContext {
        sources: vec![SourceInput {
            source_kind: "synthetic".into(),
            source_ref: "synthetic:onnx".into(),
            note: None,
        }],
        task_credential: Some(TaskCredentialInput {
            task_id: "onnx-test".into(),
            actor: "alice".into(),
            credential: "synthetic-harness".into(),
        }),
        note: Some("synthetic onnx test".into()),
        event_time_ms: Some(1000),
    }
}

fn add(s: &mut MemoryStore, prefix: Prefix, text: &str) -> i64 {
    let id = s.create_object_in_scope(prefix, text, "alice", "ws-a", &ctx())
        .unwrap()
        .objects[0]
        .internal_id;
    if prefix == Prefix::Lt { s.set_heat(id, 1.0).unwrap(); }
    id
}

fn request() -> FullRecallRequest {
    let mut r = FullRecallRequest::new("alice", "onnx-session", "花园里的花正在盛开");
    r.workspace = Some("ws-a".into());
    r
}

fn assert_fallback(loaded: &OnnxLoad, s: &MemoryStore, root: &Path, expected: &str) {
    let out = onnx::recall(s, &mut RecallSessionState::new(), &request(), root, loaded).unwrap();
    match out.vector_backend {
        VectorBackendKind::LexicalKeywordFallback { reason, .. } => {
            assert!(
                reason.contains(expected),
                "fallback reason: {reason}; expected {expected}"
            );
        }
        other => panic!("expected lexical fallback, got {other:?}"),
    }
    assert!(out
        .hits
        .iter()
        .all(|h| h.reasons.iter().all(|r| !r.starts_with("unified_vec:"))));
}

#[test]
fn missing_artifacts_and_worker_report_explicit_lexical_fallback() {
    let (dir, root) = synthetic();
    let s = store(dir.path());
    let worker = std::env::current_exe().unwrap();
    for file in [MODEL, TOKENIZER, RUNTIME] {
        let data = fs::read(root.join(file)).unwrap();
        fs::remove_file(root.join(file)).unwrap();
        let loaded = OnnxLoad::from_manifest(&root, &worker);
        assert!(matches!(loaded, OnnxLoad::Fallback(_)));
        assert_fallback(&loaded, &s, &root, "missing ONNX artifact");
        fs::write(root.join(file), data).unwrap();
    }
    let loaded = OnnxLoad::from_manifest(&root, &dir.path().join("absent-worker.exe"));
    assert_fallback(&loaded, &s, &root, "missing ONNX worker");
    let absent = dir.path().join("absent-models");
    assert_fallback(
        &OnnxLoad::from_manifest(&absent, &worker),
        &s,
        &absent,
        "missing ONNX artifact",
    );
    assert!(vm::active_index_state(&s).unwrap().is_none());
}

#[test]
fn explicit_missing_runtime_does_not_use_another_runtime() {
    let (_dir, root) = synthetic();
    fs::write(
        root.join("embedding-config.json"),
        r#"{"runtimeDll":"separate/onnxruntime.dll"}"#,
    )
    .unwrap();
    let loaded = OnnxLoad::from_manifest(&root, &std::env::current_exe().unwrap());
    match loaded {
        OnnxLoad::Fallback(VectorBackendKind::LexicalKeywordFallback { reason, .. }) => {
            assert!(reason.contains("separate"), "{reason}");
        }
        _ => panic!("explicit runtime unexpectedly fell back"),
    }
}

#[test]
fn verifies_each_artifact_and_rejects_manifest_mismatches() {
    let (_dir, root) = synthetic();
    let worker = std::env::current_exe().unwrap();
    let pins = OnnxPins::from_manifest(&root, Path::new("manifest.json")).unwrap();
    assert_eq!(
        onnx::artifact_sha256(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    {
        let verified = VerifiedArtifacts::load(&root, &pins).unwrap();
        assert_eq!(
            verified.fingerprint,
            vm::model_fingerprint(&root, &LocalEmbeddingConfig::default()).unwrap()
        );
    }
    for file in [MODEL, TOKENIZER, RUNTIME] {
        let original = fs::read(root.join(file)).unwrap();
        let mut changed = original.clone();
        changed[0] ^= 1;
        fs::write(root.join(file), &changed).unwrap();
        let error = start_error(&options(&root, &worker));
        assert!(error.contains("SHA-256 mismatch"), "{file}: {error}");
        changed.push(2);
        fs::write(root.join(file), &changed).unwrap();
        assert!(OnnxPins::from_manifest(&root, Path::new("manifest.json"))
            .unwrap_err()
            .to_string()
            .contains("size mismatch"));
        fs::write(root.join(file), original).unwrap();
    }
    let mut bad = options(&root, &worker);
    bad.pins.model = "invalid".into();
    assert!(start_error(&bad).contains("SHA-256 pin"));

    let manifest = fs::read_to_string(root.join("manifest.json")).unwrap();
    let first_end = manifest.find('}').unwrap();
    let first = &manifest[1..=first_end];
    fs::write(
        root.join("manifest.json"),
        format!("[{first},{}", &manifest[1..]),
    )
    .unwrap();
    assert!(OnnxPins::from_manifest(&root, Path::new("manifest.json"))
        .unwrap_err()
        .to_string()
        .contains("duplicate"));
    fs::write(root.join("manifest.json"), "[]").unwrap();
    assert!(OnnxPins::from_manifest(&root, Path::new("manifest.json")).is_err());
}

#[test]
fn rejects_paths_outside_root_and_unsupported_providers() {
    let (_dir, root) = synthetic();
    let pins = OnnxPins::from_manifest(&root, Path::new("manifest.json")).unwrap();
    for config in [
        r#"{"modelDir":"../models/bge-small-zh-v1.5"}"#,
        r#"{"modelDir":"C:/outside"}"#,
        r#"{"modelFile":"..\\tokenizer.json"}"#,
        r#"{"runtimeDll":"/outside/onnxruntime.dll"}"#,
        r#"{"runtimeDll":"onnxruntime.dll:alternate"}"#,
        r#"{"provider":"directml","deviceId":0}"#,
    ] {
        fs::write(root.join("embedding-config.json"), config).unwrap();
        assert!(
            VerifiedArtifacts::load(&root, &pins).is_err(),
            "accepted {config}"
        );
    }
    fs::remove_file(root.join("embedding-config.json")).unwrap();
    assert!(VerifiedArtifacts::load(&root, &pins).is_ok());
    let error = start_error(&options(&root, Path::new("relative-worker.exe")));
    assert!(error.contains("absolute path"));
}

#[test]
fn rejects_directory_links_or_junctions() {
    let (dir, root) = synthetic();
    let pins = OnnxPins::from_manifest(&root, Path::new("manifest.json")).unwrap();
    let outside = dir.path().join("outside");
    fs::rename(root.join("bge-small-zh-v1.5"), &outside).unwrap();
    let link = root.join("bge-small-zh-v1.5");
    #[cfg(windows)]
    {
        let status = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "could not create test junction");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &link).unwrap();

    let result = VerifiedArtifacts::load(&root, &pins);
    #[cfg(windows)]
    fs::remove_dir(&link).unwrap();
    #[cfg(unix)]
    fs::remove_file(&link).unwrap();
    let error = match result {
        Ok(_) => panic!("linked model directory was accepted"),
        Err(e) => e.to_string(),
    };
    assert!(error.contains("link or reparse point"), "{error}");
    assert!(outside.join("tokenizer.json").is_file());
}

/// Test-only protocol worker. It never performs or represents real inference.
fn protocol_worker() -> &'static PathBuf {
    static WORKER: OnceLock<PathBuf> = OnceLock::new();
    WORKER.get_or_init(|| {
        let dir =
            std::env::temp_dir().join(format!("uc-onnx-protocol-fixture-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("fixture.rs");
        let exe = dir.join(if cfg!(windows) {
            "fixture.exe"
        } else {
            "fixture"
        });
        fs::write(
            &source,
            r##"use std::io::{self, BufRead, Write};
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let root = std::path::PathBuf::from(&args[2]);
    let fp = std::fs::read_to_string(root.join("protocol-fingerprint")).unwrap();
    let mode = std::fs::read_to_string(root.join("protocol-mode")).unwrap();
    if std::env::vars_os().any(|(k, _)| {
        let k = k.to_string_lossy().to_ascii_uppercase();
        k != "SYSTEMROOT" && k != "WINDIR"
    }) {
        println!("ERR\tunexpected inherited environment");
        return;
    }
    if mode == "startup-hang" {
        std::thread::sleep(std::time::Duration::from_secs(30));
        return;
    }
    let ready_fp = if mode == "bad-handshake" { "sha1:wrong" } else { &fp };
    println!("READY\t{}\t{}\t2", std::process::id(), ready_fp);
    io::stdout().flush().unwrap();
    for line in io::stdin().lock().lines() {
        let line = line.unwrap();
        let seq = line.split('\t').next().unwrap();
        let one = format!("{:08x}", f32::to_bits(1.0).swap_bytes());
        match mode.as_str() {
            "hang" => std::thread::sleep(std::time::Duration::from_secs(30)),
            "crash" => std::process::exit(7),
            "wrong-model" => println!("VEC\t{seq}\tsha1:wrong\t{one}00000000"),
            "nan" => {
                let nan = format!("{:08x}", f32::NAN.to_bits().swap_bytes());
                println!("VEC\t{seq}\t{fp}\t{nan}00000000");
            }
            "oversized" => println!("{}", "x".repeat(300000)),
            _ => println!("VEC\t{seq}\t{fp}\t{one}00000000"),
        }
        io::stdout().flush().unwrap();
    }
}
"##,
        )
        .unwrap();
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let output = Command::new(rustc)
            .args(["--edition=2021", "--crate-name", "onnx_protocol_fixture"])
            .arg(&source)
            .arg("-o")
            .arg(&exe)
            .output()
            .expect("rustc is required to build the protocol test fixture");
        assert!(
            output.status.success(),
            "protocol fixture compilation failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        exe
    })
}

// All protocol cases run in one test so the generated fixture can be removed afterwards.
#[test]
fn protocol_failures_timeouts_and_environment_isolation() {
    let worker = protocol_worker().clone();
    for (mode, expected) in [
        ("ok", ""),
        ("startup-hang", "timed out"),
        ("bad-handshake", "handshake"),
        ("hang", "timed out"),
        ("crash", "ONNX worker"),
        ("wrong-model", "response identity mismatch"),
        ("nan", "invalid ONNX vector"),
        ("oversized", "oversized"),
    ] {
        let (dir, root) = synthetic();
        fs::write(root.join("protocol-mode"), mode).unwrap();
        let fp = vm::model_fingerprint(&root, &LocalEmbeddingConfig::default()).unwrap();
        fs::write(root.join("protocol-fingerprint"), fp).unwrap();
        let mut o = options(&root, &worker);
        o.timeout = Duration::from_secs(2);
        let started = Instant::now();
        let result = IsolatedOnnx::start(&o);
        if mode == "startup-hang" || mode == "bad-handshake" {
            let error = match result {
                Ok(_) => panic!("{mode} unexpectedly started"),
                Err(e) => e.to_string(),
            };
            assert!(error.contains(expected), "{mode}: {error}");
            continue;
        }
        let encoder = result.unwrap_or_else(|e| panic!("{mode}: {e}"));
        let pid = encoder.worker_pid();
        assert_ne!(pid, std::process::id());
        let encoded = encoder.encode("合成协议测试");
        if mode == "ok" {
            assert_eq!(encoded.unwrap(), vec![1.0, 0.0]);
            // Configuration changes invalidate the live instance permanently.
            fs::write(root.join("embedding-config.json"), r#"{"provider":"cpu"}"#).unwrap();
            let changed = encoder.encode("配置改变").unwrap_err().to_string();
            assert!(changed.contains("configuration changed"), "{changed}");
            fs::remove_file(root.join("embedding-config.json")).unwrap();
            assert!(encoder.encode("仍然关闭").is_err());
        } else {
            let error = encoded.unwrap_err().to_string();
            assert!(error.contains(expected), "{mode}: {error}");
            assert!(encoder.encode("再次请求").is_err());
            let s = store(dir.path());
            let loaded = OnnxLoad::Ready(encoder);
            let out = onnx::recall(
                &s,
                &mut RecallSessionState::new(),
                &request(),
                &root,
                &loaded,
            )
            .unwrap();
            assert!(!out.vector_backend.is_unified_model());
        }
        assert!(started.elapsed() < Duration::from_secs(15), "{mode}");
        assert_process_exited(pid);
    }
    if let Some(dir) = worker.parent() {
        let _ = fs::remove_dir_all(dir);
    }
}

fn assert_process_exited(pid: u32) {
    #[cfg(windows)]
    {
        let output = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            !text.contains(&format!("\"{pid}\"")),
            "worker {pid} is still running: {text}"
        );
    }
    #[cfg(target_os = "linux")]
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "worker {pid} is still running"
    );
    #[cfg(not(any(windows, target_os = "linux")))]
    let _ = pid;
}

#[cfg(feature = "onnx")]
fn real_worker() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_console-memory-v2-onnx"))
}

#[cfg(feature = "onnx")]
fn real_fixture() -> (TempDir, PathBuf) {
    let source = PathBuf::from(
        std::env::var_os("UC_ONNX_TEST_FIXTURE")
            .expect("set UC_ONNX_TEST_FIXTURE to an explicit local model fixture"),
    );
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("models");
    copy_model(&source, &root);
    (dir, root)
}

#[cfg(feature = "onnx")]
fn copy_model(source: &Path, root: &Path) {
    fs::create_dir_all(root.join("bge-small-zh-v1.5/onnx")).unwrap();
    for file in [MODEL, TOKENIZER, RUNTIME, "manifest.json"] {
        fs::copy(source.join(file), root.join(file)).unwrap();
    }
}

fn cosine(a: &[f32], b: &[f32]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(&x, &y)| f64::from(x) * f64::from(y))
        .sum()
}

#[cfg(feature = "onnx")]
#[test]
#[ignore = "requires local real weights and runtime via UC_ONNX_TEST_FIXTURE"]
fn real_onnx_rejects_corrupt_tokenizer_model_and_runtime() {
    let (dir, root) = real_fixture();
    let worker = real_worker();
    let s = store(dir.path());
    for file in [TOKENIZER, MODEL, RUNTIME] {
        let original = fs::read(root.join(file)).unwrap();
        let pinned = options(&root, &worker);
        let mut changed = original.clone();
        changed[0] ^= 1;
        fs::write(root.join(file), changed).unwrap();

        let error = start_error(&pinned);
        assert!(error.contains("SHA-256 mismatch"), "{file}: {error}");

        fs::write(root.join(file), b"corrupt artifact").unwrap();
        // Even matching caller-supplied hashes must not turn invalid bytes into
        // a successful model load.
        let original_manifest = fs::read(root.join("manifest.json")).unwrap();
        write_manifest(&root);
        let loaded = OnnxLoad::from_manifest(&root, &worker);
        assert!(matches!(loaded, OnnxLoad::Fallback(_)), "{file}");
        assert_fallback(&loaded, &s, &root, "ONNX worker");

        fs::write(root.join(file), original).unwrap();
        fs::write(root.join("manifest.json"), original_manifest).unwrap();
    }
    assert!(vm::active_index_state(&s).unwrap().is_none());
}

#[cfg(feature = "onnx")]
#[test]
#[ignore = "requires local real weights and runtime via UC_ONNX_TEST_FIXTURE"]
fn real_onnx_inference_index_recall_and_model_isolation() {
    let (dir, root) = real_fixture();
    let worker = real_worker();
    let mut s = store(dir.path());
    let flowers = add(&mut s, Prefix::Lt, "花园里的花正在盛开");
    let database = add(&mut s, Prefix::Lt, "数据库事务发生冲突时需要回滚");
    let short = add(&mut s, Prefix::St, "短期记忆：花园里的花");
    let permanent = add(&mut s, Prefix::Pm, "永久规则：使用中文");

    let draft = create_episodic_draft(
        &s,
        &EpisodicDraftInput {
            owner_member: "alice".into(),
            workspace: "ws-a".into(),
            title: "合成情景".into(),
            body: "我们在合成测试中参观了森林".into(),
            cues: vec!["森林".into()],
            source_refs: vec!["TX-1".into()],
            emotion_snapshot: Some("positive:0.5".into()),
        },
        1005,
    )
    .unwrap();
    let episode = review_episodic_draft(
        &mut s,
        draft.draft_id,
        "maintainer",
        DraftReviewDecision::Approve { note: None },
        &ctx(),
        1006,
    )
    .unwrap()
    .formal_object_id
    .unwrap();

    let a = IsolatedOnnx::start(&options(&root, &worker)).unwrap();
    assert_ne!(a.worker_pid(), std::process::id());
    assert_eq!(a.dimension(), 512);
    assert_eq!(a.provider(), "cpu");

    let v1 = a.encode("花园里的花正在盛开").unwrap();
    let repeat = a.encode("花园里的花正在盛开").unwrap();
    let similar = a.encode("花园里的花朵盛开了").unwrap();
    let different = a.encode("数据库事务发生冲突时需要回滚").unwrap();
    let long = a.encode(&"花园里的花朵".repeat(200)).unwrap();
    for v in [&v1, &repeat, &similar, &different, &long] {
        assert_eq!(v.len(), 512);
        assert!(v.iter().all(|x| x.is_finite()));
        assert!((cosine(v, v) - 1.0).abs() < 0.001);
    }
    assert!(cosine(&v1, &repeat) > 0.9999);
    assert!(cosine(&v1, &similar) > cosine(&v1, &different) + 0.2);
    assert!(a.encode("   ").is_err());
    assert!(a.encode(&"x".repeat(onnx::MAX_TEXT_BYTES + 1)).is_err());

    #[cfg(windows)]
    for file in [MODEL, TOKENIZER, RUNTIME] {
        assert!(
            fs::OpenOptions::new()
                .write(true)
                .open(root.join(file))
                .is_err(),
            "live worker allowed writing {file}"
        );
        assert!(
            fs::remove_file(root.join(file)).is_err(),
            "live worker allowed deleting {file}"
        );
    }

    // Second instance uses the same real weights with a different tokenizer
    // serialization, producing a distinct model identity without fake weights.
    let root_b = dir.path().join("models-b");
    copy_model(&root, &root_b);
    {
        use std::io::Write;
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(root_b.join(TOKENIZER))
            .unwrap();
        f.write_all(b"\n").unwrap();
    }
    write_manifest(&root_b);
    let b = IsolatedOnnx::start(&options(&root_b, &worker)).unwrap();
    assert_ne!(a.worker_pid(), b.worker_pid());
    assert_ne!(a.fingerprint(), b.fingerprint());
    let vb = b.encode("花园里的花正在盛开").unwrap();
    assert!(cosine(&v1, &vb) > 0.9999);

    let staging = dir.path().join("staging");
    fs::create_dir_all(&staging).unwrap();
    let stage = Path::new("index.db");
    assert!(a
        .prepare_rebuild(&s, &root_b, &staging, stage, None)
        .is_err());
    assert!(!staging.join(stage).exists());
    assert!(a.prepare_rebuild(&s, &root, &root, stage, None).is_err());
    assert!(a
        .prepare_rebuild(&s, &root, &staging, Path::new("../escape.db"), None)
        .is_err());

    let first = a
        .prepare_rebuild(&s, &root, &staging, stage, Some(1))
        .unwrap();
    assert_eq!(first.total_eligible, 3);
    assert_eq!(first.encoded_this_step, 1);
    assert!(!first.complete);
    assert!(matches!(
        a.activate(&s, &root, &staging, stage, 2000).unwrap(),
        ActivateOutcome::SnapshotMismatch(_)
    ));
    assert!(b
        .prepare_rebuild(&s, &root_b, &staging, stage, None)
        .is_err());

    let rest = a.prepare_rebuild(&s, &root, &staging, stage, None).unwrap();
    assert!(rest.complete);
    assert_eq!(rest.reused_from_stage, 1);
    assert!(b.activate(&s, &root_b, &staging, stage, 2001).is_err());
    match a.activate(&s, &root, &staging, stage, 2002).unwrap() {
        ActivateOutcome::Switched(state) => {
            assert_eq!(state.vector_count, 3);
            assert_eq!(state.fingerprint, a.fingerprint());
        }
        other => panic!("activation failed: {other:?}"),
    }
    for id in [short, permanent] {
        assert!(vm::query_unified_vector(&s, id).unwrap().is_none());
    }
    assert!(vm::query_unified_vector(&s, episode).unwrap().is_some());
    let ranked = a.similarities(&s, &root, "花园里的花正在盛开", 10).unwrap();
    assert_eq!(ranked[0].0, flowers);
    assert!(ranked.iter().any(|x| x.0 == database));
    assert!(b.check_active_index(&s, &root_b).is_err());

    let a_pid = a.worker_pid();
    let b_pid = b.worker_pid();
    let loaded_b = OnnxLoad::Ready(b);
    assert_fallback(&loaded_b, &s, &root_b, "another model");

    let loaded_a = OnnxLoad::Ready(a);
    let out = onnx::recall(
        &s,
        &mut RecallSessionState::new(),
        &request(),
        &root,
        &loaded_a,
    )
    .unwrap();
    assert!(out.vector_backend.is_unified_model());
    assert!(out
        .hits
        .iter()
        .any(|h| h.reasons.iter().any(|r| r.starts_with("unified_vec:"))));

    let mut denied = request();
    denied.caller_member.clear();
    assert!(matches!(
        onnx::recall(
            &s,
            &mut RecallSessionState::new(),
            &denied,
            &root,
            &loaded_a
        ),
        Err(MemoryError::Forbidden(_))
    ));

    let fp = vm::active_index_state(&s).unwrap().unwrap().fingerprint;
    s.core()
        .execute(
            "UPDATE lane1_unified_vectors SET fingerprint='sha1:mixed' WHERE object_internal_id=?1",
            [database],
        )
        .unwrap();
    assert_fallback(&loaded_a, &s, &root, "mixed or stale");
    s.core()
        .execute(
            "UPDATE lane1_unified_vectors SET fingerprint=?1 WHERE object_internal_id=?2",
            rusqlite::params![fp, database],
        )
        .unwrap();

    // Archiving removes the object's vector; the remaining index stays usable.
    vm::set_object_archived(&s, database, true, 3000).unwrap();
    if let OnnxLoad::Ready(a) = &loaded_a {
        a.check_active_index(&s, &root).unwrap();
        // Abruptly terminate only this test's worker to verify crash fallback.
        terminate_test_worker(a.worker_pid());
        assert!(a.encode("工作进程终止后的请求").is_err());
    }
    assert_fallback(&loaded_a, &s, &root, "ONNX worker");
    drop(loaded_a);
    assert_process_exited(a_pid);

    // Closing one instance does not affect the other.
    if let OnnxLoad::Ready(b) = &loaded_b {
        assert_eq!(b.encode("另一个隔离模型仍然可用").unwrap().len(), 512);
        b.close();
        assert!(b.encode("关闭后的请求").is_err());
    }
    drop(loaded_b);
    assert_process_exited(b_pid);

    // Releasing workers also releases Windows artifact locks.
    fs::OpenOptions::new()
        .write(true)
        .open(root.join(TOKENIZER))
        .unwrap();
}

#[cfg(feature = "onnx")]
fn terminate_test_worker(pid: u32) {
    #[cfg(windows)]
    let status = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/F"])
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    #[cfg(unix)]
    let status = Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success());
}
