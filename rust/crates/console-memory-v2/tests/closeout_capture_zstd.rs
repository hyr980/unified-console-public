use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use console_memory_v2::host_capture_adapter::*;
use console_memory_v2::lane4_host_capture::{
    get_host_file_state, list_capture_anomalies, HostCaptureConfig, HostKind,
};
use console_memory_v2::zstd_frames::{decode_zstd_frames, DecodeLimits};
use console_memory_v2::{MemoryStore, SystemClock};
use tempfile::TempDir;

const NOW: i64 = 1_798_790_001_000;
const HEADER: &str = r#"{"type":"session","version":4,"id":"s1","cwd":"D:\\synthetic\\garden"}"#;

struct Fixture {
    tmp: TempDir,
    root: PathBuf,
    store: MemoryStore,
}

impl Fixture {
    fn new() -> Self {
        let tmp = TempDir::new_in(std::env::temp_dir()).unwrap();
        let root = tmp.path().join("source");
        fs::create_dir(&root).unwrap();
        let store = MemoryStore::open_with_anchor(
            tmp.path().join("data"),
            tmp.path().join("anchor"),
            Arc::new(SystemClock),
        )
        .unwrap();
        Self { tmp, root, store }
    }
    fn write(&self, name: &str, data: &[u8]) {
        fs::write(self.root.join(name), data).unwrap();
    }
    fn capture(&mut self, req: &CaptureRequest) -> console_memory_v2::Result<CaptureReport> {
        IsolatedHostCaptureAdapter::open(&self.root)
            .unwrap()
            .capture(&mut self.store, req, NOW)
    }
    fn bodies(&self) -> Vec<String> {
        let exists: i64 = self
            .store
            .transcript()
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='formal_capture_sources'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        if exists == 0 {
            return vec![];
        }
        let mut stmt = self
            .store
            .transcript()
            .prepare(
                "SELECT t.body FROM formal_capture_sources f
                 JOIN transcript_entries t ON t.internal_id = f.transcript_internal_id
                 ORDER BY f.transcript_internal_id",
            )
            .unwrap();
        let result = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        result
    }
}

fn req(host: HostKind, file: &str) -> CaptureRequest {
    CaptureRequest {
        relative_path: file.into(),
        config: HostCaptureConfig {
            host,
            member: "member-synth".into(),
            workspace: "ws-synth".into(),
            session_id: "s1".into(),
            freeze_cutoff_ms: None,
            fail_after_n_ingests: None,
        },
        options: CaptureOptions::default(),
    }
}

fn frame(s: &str) -> Vec<u8> {
    let mut e = zstd::stream::write::Encoder::new(Vec::new(), 3).unwrap();
    e.include_checksum(true).unwrap();
    e.write_all(s.as_bytes()).unwrap();
    e.finish().unwrap()
}

fn line(s: &str) -> String {
    format!("{s}\n")
}

fn user(seq: i64, text: &str) -> String {
    format!(
        "{{\"type\":\"user/message\",\"seq\":{seq},\"time\":1798790000000,\"data\":{{\"id\":\"u{seq}\",\"source\":{{\"kind\":\"user\"}},\"content\":{text}}}}}\n"
    )
}

fn raw_frame(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x00];
    let h = ((data.len() as u32) << 3) | 1;
    out.extend_from_slice(&h.to_le_bytes()[..3]);
    out.extend_from_slice(data);
    out
}

fn skip(data: &[u8]) -> Vec<u8> {
    let mut v = 0x184D_2A5Fu32.to_le_bytes().to_vec();
    v.extend_from_slice(&(data.len() as u32).to_le_bytes());
    v.extend_from_slice(data);
    v
}

fn decode(b: &[u8]) -> console_memory_v2::Result<console_memory_v2::zstd_frames::DecodedFrames> {
    decode_zstd_frames(b, &DecodeLimits::default())
}

#[test]
fn zstd_multiframe_skip_and_embedded_magic() {
    let payload = b"before\x28\xb5\x2f\xfd after\n";
    let mut bytes = skip(b"\x28\xb5\x2f\xfd");
    bytes.extend(raw_frame(payload));
    bytes.extend(frame(&"重复内容 🌿\n".repeat(1000)));
    bytes.extend(frame(""));
    // RLE block: one stored byte expands to five bytes.
    let h: u32 = (5 << 3) | (1 << 1) | 1;
    bytes.extend_from_slice(&[0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x00]);
    bytes.extend_from_slice(&h.to_le_bytes()[..3]);
    bytes.push(b'x');
    let d = decode(&bytes).unwrap();
    let mut expected = payload.to_vec();
    expected.extend("重复内容 🌿\n".repeat(1000).as_bytes());
    expected.extend_from_slice(b"xxxxx");
    assert_eq!(d.data, expected);
    assert_eq!(d.frame_count, 4);
    assert_eq!(d.skippable_frame_count, 1);
    assert_eq!(d.complete_input_offset, bytes.len());
    assert_eq!(d.trailing_bytes, 0);
}

#[test]
fn zstd_every_truncated_tail_is_deferred() {
    let first = frame("first\n");
    let second = frame("second frame with enough repeated repeated repeated text\n");
    for cut in 0..second.len() {
        let mut b = first.clone();
        b.extend_from_slice(&second[..cut]);
        let d = decode(&b).unwrap_or_else(|e| panic!("cut {cut}: {e:?}"));
        assert_eq!(d.data, b"first\n");
        assert_eq!(d.trailing_bytes, cut);
        assert_eq!(d.complete_input_offset, first.len());
    }
    let sk = skip(b"abc");
    for cut in 1..sk.len() {
        assert_eq!(decode(&sk[..cut]).unwrap().trailing_bytes, cut);
    }
}

#[test]
fn zstd_corruption_and_limits_are_errors() {
    let mut checksum = frame("checked content checked content\n");
    *checksum.last_mut().unwrap() ^= 1;
    assert!(decode(&checksum).is_err());
    assert!(decode(b"not zstd").is_err());
    assert!(decode(b"no").is_err());
    assert!(decode(&[0x28, 0xb5, 0x2f, 0xfd, 0, 0, 7, 0, 0]).is_err());

    // Dictionary flag = 1, dictionary id = 7.
    let dict = [0x28, 0xb5, 0x2f, 0xfd, 0x21, 7, 0, 1, 0, 0];
    assert!(decode(&dict).is_err());

    let compressed = frame(&"a".repeat(100_000));
    let mut limits = DecodeLimits::default();
    limits.max_output_bytes = 100_000;
    assert_eq!(
        decode_zstd_frames(&compressed, &limits).unwrap().data.len(),
        100_000
    );
    limits.max_output_bytes = 99_999;
    assert!(decode_zstd_frames(&compressed, &limits).is_err());

    limits = DecodeLimits::default();
    limits.max_input_bytes = 3;
    assert!(decode_zstd_frames(&compressed, &limits).is_err());

    limits = DecodeLimits::default();
    limits.max_frames = 1;
    let mut two = frame("a");
    two.extend(frame("b"));
    assert!(decode_zstd_frames(&two, &limits).is_err());

    // A streaming frame without declared content size still obeys the output limit.
    let streaming = frame(&"streamed ".repeat(2000));
    limits = DecodeLimits::default();
    limits.max_output_bytes = 100;
    assert!(decode_zstd_frames(&streaming, &limits).is_err());

    // Window descriptor: exponent 18 => 256 MiB window.
    let oversized_window = [0x28, 0xb5, 0x2f, 0xfd, 0, 18 << 3, 1, 0, 0];
    assert!(decode(&oversized_window).is_err());

    let bulk = zstd::bulk::compress(&vec![b'z'; 5000], 1).unwrap();
    limits = DecodeLimits::default();
    limits.max_output_bytes = 0;
    assert!(decode_zstd_frames(&bulk, &limits).is_err());
}

fn assistant(seq: i64) -> String {
    format!(
        "{{\"type\":\"assistant/message\",\"seq\":{seq},\"time\":\"2027-01-02T03:00:00Z\",\"data\":{{\"message\":{{\"id\":\"a{seq}\",\"role\":\"assistant\",\"source\":{{\"replayState\":{{\"response\":{{\"stopReason\":\"stop\"}}}}}},\"content\":[{{\"type\":\"reasoning\",\"text\":\"hidden\"}},{{\"type\":\"text\",\"text\":\"answer\"}},{{\"type\":\"tool-call\",\"text\":\"tool\"}}]}}}}}}\n"
    )
}

fn state(
    f: &Fixture,
    r: &CaptureRequest,
) -> Option<console_memory_v2::lane4_host_capture::HostFileState> {
    get_host_file_state(
        &f.store,
        r.config.host,
        &r.config.member,
        &r.config.workspace,
        &r.config.session_id,
    )
    .unwrap()
}

#[test]
fn dsh_compressed_incremental_split_utf8_and_replay() {
    let mut f = Fixture::new();
    let r = req(HostKind::DeepSeekHarness, "session.v4.jsonl.zstd");
    let assistant = assistant(2);
    let split = assistant.find("answer").unwrap();
    let mut bytes = frame(&format!(
        "{}{}",
        line(HEADER),
        user(1, r#""  中文🌿\n保留  ""#)
    ));
    bytes.extend(frame(&assistant[..split]));
    let pending = assistant[split..].to_string();
    bytes.extend(frame(&pending));
    // Last frame is currently incomplete.
    let third = user(3, r#""第三个""#);
    let chinese = third.find('第').unwrap() + 1;
    bytes.extend(frame_bytes(&third.as_bytes()[..chinese]));
    let last = frame_bytes(&third.as_bytes()[chinese..]);
    bytes.extend_from_slice(&last[..last.len() - 2]);
    f.write(&r.relative_path, &bytes);

    let out = f.capture(&r).unwrap();
    assert!(out.compressed);
    assert!(out.incomplete_compressed_bytes > 0);
    assert!(out.incomplete_line_bytes > 0);
    assert_eq!(out.scan.unwrap().new_ingested, 2);
    assert_eq!(f.bodies(), vec!["  中文🌿\n保留  ", "answer"]);
    assert_eq!(fs::read(f.root.join(&r.relative_path)).unwrap(), bytes);

    OpenOptions::new()
        .append(true)
        .open(f.root.join(&r.relative_path))
        .unwrap()
        .write_all(&last[last.len() - 2..])
        .unwrap();
    let out = f.capture(&r).unwrap();
    assert_eq!(out.incomplete_compressed_bytes, 0);
    assert_eq!(out.scan.unwrap().new_ingested, 1);
    assert_eq!(f.bodies().len(), 3);

    // Reopening the database preserves the checkpoint.
    let data = f.tmp.path().join("data");
    let anchor = f.tmp.path().join("anchor");
    let alternate = MemoryStore::open_with_anchor(
        f.tmp.path().join("alternate-data"),
        f.tmp.path().join("alternate-anchor"),
        Arc::new(SystemClock),
    )
    .unwrap();
    let previous = std::mem::replace(&mut f.store, alternate);
    drop(previous);
    f.store = MemoryStore::open_with_anchor(data, anchor, Arc::new(SystemClock)).unwrap();
    let replay = f.capture(&r).unwrap().scan.unwrap();
    assert_eq!(replay.new_ingested, 0);
    assert_eq!(f.bodies().len(), 3);
}

fn frame_bytes(b: &[u8]) -> Vec<u8> {
    zstd::bulk::compress(b, 3).unwrap()
}

#[test]
fn dsh_filtering_and_session_exclusions() {
    let mut f = Fixture::new();
    let r = req(HostKind::DeepSeekHarness, "session.v4.jsonl.zstd");
    let mut text = line(HEADER);
    text += &user(
        1,
        r#"["a",{"type":"text","text":"b"},{"type":"reasoning","text":"no"}]"#,
    );
    text += &user(2, r#""<environment_context>injected""#);
    text += r#"{"type":"user/message","seq":3,"time":1798790000000,"data":{"source":{"kind":"system"},"content":"system"}}
{"type":"user/message","seq":4,"time":1798790000000,"data":{"source":{"kind":"user","rpcId":"console-1"},"content":"rpc"}}
{"type":"assistant/message","seq":5,"time":1798790000000,"data":{"message":{"role":"assistant","source":{"replayState":{"response":{"stopReason":"tool-calls"}}},"content":[{"type":"text","text":"intermediate"}]}}}
{"type":"compaction/summary","seq":6,"data":{}}
"#;
    text += &user(7, r#""  escaped \"quote\" \\ and \u0001  ""#);
    f.write(&r.relative_path, &frame(&text));
    let out = f.capture(&r).unwrap();
    assert_eq!(out.scan.unwrap().new_ingested, 2);
    assert_eq!(f.bodies(), vec!["ab", "  escaped \"quote\" \\ and \u{1}  "]);

    for header in [
        r#"{"type":"session","version":4,"id":"s1","origin":"subagent"}"#,
        r#"{"type":"session","version":4,"id":"s1","parentSession":"parent"}"#,
        r#"{"type":"session","version":4,"id":"s1","cwd":"D:\\MAINTENANCE"}"#,
    ] {
        let mut g = Fixture::new();
        g.write(
            &r.relative_path,
            &frame(&(line(header) + &user(1, r#""skip""#))),
        );
        let out = g.capture(&r).unwrap();
        assert!(out.skipped_reason.is_some());
        assert!(out.scan.is_none());
        assert!(g.bodies().is_empty());
    }
}

#[test]
fn dsh_opt_in_fork_and_surface_replacement() {
    let mut f = Fixture::new();
    let mut r = req(HostKind::DeepSeekHarness, "session.v4.jsonl.zstd");
    r.options.include_related_sessions = true;
    let mut bytes = frame(
        &(line(r#"{"type":"session","version":4,"id":"s1","parentSession":"parent"}"#)
            + &user(1, r#""inherited""#)),
    );
    f.write(&r.relative_path, &bytes);
    assert_eq!(
        f.capture(&r).unwrap().skipped_reason.as_deref(),
        Some("pending_dsh_fork_boundary")
    );
    bytes.extend(frame(
        &(line(r#"{"type":"session/end-seed","seq":2,"data":{"inherited":true}}"#)
            + &user(3, r#""own""#)),
    ));
    f.write(&r.relative_path, &bytes);
    let out = f.capture(&r).unwrap();
    assert_eq!(out.inherited_events_filtered, 2);
    assert_eq!(f.bodies(), vec!["own"]);

    bytes.extend(frame(&line(
        r#"{"type":"session/title","seq":4,"surfaceOp":{"op":"replace","startSeq":3,"endSeq":3}}"#,
    )));
    f.write(&r.relative_path, &bytes);
    let out = f.capture(&r).unwrap().scan.unwrap();
    assert!(out.branch_switched && out.needs_review);
    let before = list_capture_anomalies_count(&f, &r);
    let again = f.capture(&r).unwrap().scan.unwrap();
    assert!(!again.branch_switched);
    assert!(again.needs_review);
    assert_eq!(list_capture_anomalies_count(&f, &r), before);
    assert_eq!(f.bodies(), vec!["own"]);
}

fn list_capture_anomalies_count(f: &Fixture, r: &CaptureRequest) -> usize {
    list_capture_anomalies(
        &f.store,
        r.config.host,
        &r.config.member,
        &r.config.workspace,
        &r.config.session_id,
    )
    .unwrap()
    .len()
}

#[test]
fn failures_preserve_checkpoint_and_retry_is_idempotent() {
    let mut f = Fixture::new();
    let mut r = req(HostKind::DeepSeekHarness, "session.v4.jsonl.zstd");
    let mut bytes = frame(&(line(HEADER) + &user(1, r#""one""#)));
    f.write(&r.relative_path, &bytes);
    f.capture(&r).unwrap();
    let before = state(&f, &r).unwrap();

    let mut corrupt = frame(&user(2, r#""two""#));
    *corrupt.last_mut().unwrap() ^= 0xff;
    let mut bad = bytes.clone();
    bad.extend(corrupt);
    f.write(&r.relative_path, &bad);
    assert!(f.capture(&r).is_err());
    assert_eq!(state(&f, &r).unwrap(), before);

    let mut malformed = bytes.clone();
    malformed.extend(frame("not-json\n"));
    f.write(&r.relative_path, &malformed);
    assert!(f.capture(&r).is_err());
    assert_eq!(state(&f, &r).unwrap(), before);

    let deep = format!("{}0{}\n", "[".repeat(200), "]".repeat(200));
    malformed = bytes.clone();
    malformed.extend(frame(&deep));
    f.write(&r.relative_path, &malformed);
    assert!(f.capture(&r).is_err());

    bytes.extend(frame(&(user(2, r#""two""#) + &user(3, r#""three""#))));
    f.write(&r.relative_path, &bytes);
    r.config.fail_after_n_ingests = Some(1);
    assert!(f.capture(&r).is_err());
    assert_eq!(
        state(&f, &r).unwrap().committed_byte_offset,
        before.committed_byte_offset
    );
    r.config.fail_after_n_ingests = None;
    let out = f.capture(&r).unwrap().scan.unwrap();
    assert_eq!(out.replayed, 1);
    assert_eq!(out.new_ingested, 1);
    assert_eq!(f.bodies(), vec!["one", "two", "three"]);

    f.write(
        &r.relative_path,
        &frame(&(line(HEADER) + &user(1, r#""changed""#))),
    );
    let out = f.capture(&r).unwrap().scan.unwrap();
    assert!(out.needs_review);
    assert!(out.rewritten || out.truncated);
    assert!(f.bodies().contains(&"one".to_string()));
    assert!(f.bodies().contains(&"changed".to_string()));

    f.write(&r.relative_path, b"");
    let out = f.capture(&r).unwrap().scan.unwrap();
    assert!(out.truncated && out.needs_review);
}

#[test]
fn identity_and_workspace_checks_and_source_binding() {
    let mut f = Fixture::new();
    let mut r = req(HostKind::DeepSeekHarness, "a.jsonl");
    let content = line(HEADER) + &user(1, r#""identity""#);
    f.write("a.jsonl", content.as_bytes());

    r.config.session_id = "other".into();
    assert!(f.capture(&r).is_err());
    r.config.session_id = "s1".into();
    r.options.expected_cwd = Some("D:\\synthetic\\other".into());
    assert!(f.capture(&r).is_err());
    assert!(f.bodies().is_empty());

    r.options.expected_cwd = Some("D:\\synthetic\\garden".into());
    assert_eq!(f.capture(&r).unwrap().scan.unwrap().new_ingested, 1);
    f.write("b.jsonl", content.as_bytes());
    r.relative_path = "b.jsonl".into();
    assert!(f.capture(&r).is_err());

    let mut g = Fixture::new();
    let missing = format!(
        "{}{}\n",
        line(HEADER),
        r#"{"type":"user/message","seq":1,"data":{"source":{"kind":"user"},"content":"no time"}}"#
    );
    g.write("a.jsonl", missing.as_bytes());
    r = req(HostKind::DeepSeekHarness, "a.jsonl");
    assert!(g.capture(&r).is_err());
    assert!(g.bodies().is_empty());
}

fn codex(text: &str) -> String {
    format!(
        "{}\n{}\n",
        r#"{"type":"session_meta","payload":{"id":"s1","cwd":"D:\\synthetic\\garden"}}"#,
        format!(
            r#"{{"timestamp":"2027-01-01T07:53:20Z","ordinal":1,"type":"response_item","payload":{{"type":"message","role":"user","id":"c1","content":[{{"type":"input_text","text":"{text}"}}]}}}}"#
        )
    )
}

#[test]
fn three_hosts_batch_and_legacy_plain_dsh() {
    let mut f = Fixture::new();
    f.write("codex.jsonl", codex("codex plain").as_bytes());
    f.write("agy.jsonl", line(
        r#"{"type":"USER_INPUT","source":"USER_EXPLICIT","step_index":1,"created_at":"2027-01-01T07:53:20Z","content":"antigravity"}"#,
    ).as_bytes());
    f.write("dsh.jsonl", line(
        r#"{"type":"message","id":"legacy","role":"user","content":"legacy dsh","tsMs":1798790000000}"#,
    ).as_bytes());
    f.write("compressed.jsonl.zst", &frame(&codex("codex compressed")));

    let mut z = req(HostKind::Codex, "compressed.jsonl.zst");
    z.config.member = "second-member".into();
    let requests = vec![
        req(HostKind::Codex, "codex.jsonl"),
        req(HostKind::Antigravity, "missing.jsonl"),
        req(HostKind::Antigravity, "agy.jsonl"),
        req(HostKind::DeepSeekHarness, "dsh.jsonl"),
        z,
    ];
    let adapter = IsolatedHostCaptureAdapter::open(&f.root).unwrap();
    let results = adapter.capture_batch(&mut f.store, &requests, NOW);
    assert!(results[1].is_err());
    for i in [0, 2, 3, 4] {
        assert_eq!(
            results[i]
                .as_ref()
                .unwrap()
                .scan
                .as_ref()
                .unwrap()
                .new_ingested,
            1
        );
    }
    assert_eq!(
        f.bodies(),
        vec![
            "codex plain",
            "antigravity",
            "legacy dsh",
            "codex compressed"
        ]
    );
}

#[test]
fn path_boundary_rejects_escape_and_links() {
    let mut f = Fixture::new();
    fs::write(f.tmp.path().join("outside.jsonl"), codex("outside")).unwrap();
    for path in [
        "../outside.jsonl",
        "..\\outside.jsonl",
        "/outside.jsonl",
        "C:\\outside.jsonl",
        "\\\\server\\share\\x.jsonl",
        "file.jsonl:stream",
        "NUL.jsonl",
        "",
    ] {
        assert!(f.capture(&req(HostKind::Codex, path)).is_err(), "{path}");
    }
    assert!(IsolatedHostCaptureAdapter::open(Path::new("relative")).is_err());

    let outside = f.tmp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("x.jsonl"), codex("outside")).unwrap();
    let link = f.root.join("linked");

    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .output()
            .unwrap();
        assert!(
            status.status.success(),
            "junction creation failed: {:?}",
            status
        );
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &link).unwrap();

    assert!(f.capture(&req(HostKind::Codex, "linked/x.jsonl")).is_err());
    assert!(IsolatedHostCaptureAdapter::open(&link).is_err());
    assert!(f.bodies().is_empty());

    #[cfg(windows)]
    fs::remove_dir(&link).unwrap();
    #[cfg(unix)]
    fs::remove_file(&link).unwrap();

    f.write("large.jsonl", codex("large").as_bytes());
    let mut limits = DecodeLimits::default();
    limits.max_input_bytes = 4;
    let adapter = IsolatedHostCaptureAdapter::open(&f.root)
        .unwrap()
        .with_limits(limits);
    assert!(adapter
        .capture(&mut f.store, &req(HostKind::Codex, "large.jsonl"), NOW)
        .is_err());
}

struct MemorySource(Vec<u8>);
impl HostCaptureSource for MemorySource {
    fn read_snapshot(
        &self,
        relative_path: &str,
        _max_bytes: usize,
    ) -> console_memory_v2::Result<HostSnapshot> {
        Ok(HostSnapshot {
            identity: format!("memory:{relative_path}"),
            bytes: self.0.clone(),
        })
    }
}

#[test]
fn independent_node_fixture_through_injected_source() {
    let mut f = Fixture::new();
    let data = include_bytes!("fixtures/capture-zstd/session.v4.jsonl.zstd");
    let adapter = IsolatedHostCaptureAdapter::with_source(MemorySource(data.to_vec()));
    let r = req(HostKind::DeepSeekHarness, "session.v4.jsonl.zstd");
    let out = adapter.capture(&mut f.store, &r, NOW).unwrap();
    assert_eq!(out.zstd_frames, 3);
    assert_eq!(out.scan.unwrap().new_ingested, 2);
    assert_eq!(
        f.bodies(),
        vec!["Node synthetic 用户", "Node synthetic answer"]
    );
}

#[test]
fn pending_initial_data_does_not_ingest() {
    let mut f = Fixture::new();
    let r = req(HostKind::DeepSeekHarness, "session.v4.jsonl.zstd");
    f.write(&r.relative_path, &[0x28, 0xb5]);
    let out = f.capture(&r).unwrap();
    assert_eq!(out.skipped_reason.as_deref(), Some("pending_first_line"));
    assert!(f.bodies().is_empty());
}

#[test]
fn verified_large_native_dsh_decoded_and_hard_zstd_cap(){
    let mut f=Fixture::new();
    let first=r#"{"type":"user/message","seq":1,"time":1797970087252,"data":{"id":"u1","source":{"kind":"user"},"content":"large fixture actual"}}"#;
    let noise=serde_json::json!({"type":"tool/result","data":{"body":"PRIVATE-FILTERED-NOISE".repeat(4096)}}).to_string();
    let mut text=format!("{HEADER}\n{first}\n");
    for _ in 0..120{text.push_str(&noise);text.push('\n');}
    assert!(text.len()>8*1024*1024);
    let compressed=frame(&text);
    let source=PushedSnapshot{identity:"synthetic-large-zstd".into(),bytes:compressed};
    let limits=DecodeLimits{max_input_bytes:PUSH_MAX_RAW_BYTES,max_output_bytes:PUSH_MAX_DECODED_BYTES,max_frames:16384,max_window_log:24};
    let a=IsolatedHostCaptureAdapter::with_source(source).with_limits(limits.clone());
    let r=req(HostKind::DeepSeekHarness,"fixture.jsonl.zstd");
    let inspected=a.inspect_verified(&r,&[]).unwrap();
    assert_eq!(inspected.decoded_bytes,text.len());
    assert_eq!(inspected.inspected_records.len(),1);
    let scan=a.capture_verified(&mut f.store,&r,NOW,&[]).unwrap();
    assert_eq!(scan.scan.unwrap().new_ingested,1);
    assert_eq!(f.bodies(),vec!["large fixture actual"]);
    // Compression bomb intentionally bounded during decompression, not allocated as a full plaintext fixture.
    let mut encoder=zstd::stream::write::Encoder::new(Vec::new(),1).unwrap();
    let chunk=vec![b'x';1024*1024];
    for _ in 0..65{encoder.write_all(&chunk).unwrap();}
    let bomb=encoder.finish().unwrap();
    assert!(bomb.len()<PUSH_MAX_RAW_BYTES);
    assert!(decode_zstd_frames(&bomb,&limits).is_err());
}
