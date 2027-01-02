// SPDX-License-Identifier: GPL-3.0-only
//! Synthetic maintenance-service tests. All data lives in temporary directories.
use console_memory_v2::lane2_auto_handover as ho;
use console_memory_v2::lane2_maint as mt;
use console_memory_v2::lane2_workspace_chain as wc;
use console_memory_v2::*;
use console_memory_v2_service::maintenance::{self, MaintenanceContext};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{
    atomic::{AtomicI64, Ordering},
    Arc,
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

struct ChildGuard {
    child: Child,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self { child }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[allow(dead_code)]
struct HttpReply {
    status: u16,
    headers: HashMap<String, String>,
    body: String,
}

impl HttpReply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body)
            .unwrap_or_else(|e| panic!("invalid JSON body ({e}): {}", self.body))
    }
}

fn send_http(
    addr: &str,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> HttpReply {
    let mut stream =
        TcpStream::connect(addr).unwrap_or_else(|e| panic!("failed to connect to {addr}: {e}"));
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .unwrap();

    let mut req = format!(
        "{method} {target} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    let mut has_ct = false;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("content-type") {
            has_ct = true;
        }
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() && !has_ct {
        req.push_str("Content-Type: application/json\r\n");
    }
    req.push_str("\r\n");
    req.push_str(body);

    stream.write_all(req.as_bytes()).unwrap();
    stream.flush().unwrap();

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let text = String::from_utf8(raw).expect("HTTP response should be UTF-8");
    let (head, body_part) = text
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("malformed HTTP response: {text}"));
    let mut lines = head.split("\r\n");
    let status_line = lines.next().expect("missing status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("missing status code")
        .parse()
        .expect("invalid status code");
    let mut hdrs = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            hdrs.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let decoded_body = if hdrs
        .get("transfer-encoding")
        .map(|v| v.to_ascii_lowercase().contains("chunked"))
        .unwrap_or(false)
    {
        decode_chunked(body_part)
    } else {
        body_part.to_string()
    };
    HttpReply {
        status,
        headers: hdrs,
        body: decoded_body,
    }
}

fn decode_chunked(mut s: &str) -> String {
    let mut out = String::new();
    loop {
        let Some((len_hex, rest)) = s.split_once("\r\n") else {
            break;
        };
        let size = usize::from_str_radix(len_hex.trim(), 16).unwrap_or(0);
        if size == 0 {
            break;
        }
        out.push_str(&rest[..size]);
        s = &rest[size..];
        if let Some(after) = s.strip_prefix("\r\n") {
            s = after;
        }
    }
    out
}

struct Fixture {
    dir: TempDir,
    workspace: String,
    abs: String,
    wid: i64,
}
impl Fixture {
    fn data(&self) -> PathBuf {
        self.dir.path().join("data")
    }
    fn anchor(&self) -> PathBuf {
        self.dir.path().join("anchor")
    }
    fn open(&self) -> MemoryStore {
        MemoryStore::open_with_anchor(self.data(), self.anchor(), Arc::new(SystemClock)).unwrap()
    }
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let mut s = MemoryStore::open_with_anchor(
            dir.path().join("data"),
            dir.path().join("anchor"),
            Arc::new(SystemClock),
        )
        .unwrap();
        console_memory_v2::lane2_service_support::initialize(&mut s).unwrap();
        let abs = dir
            .path()
            .join("synthetic-project")
            .to_string_lossy()
            .replace('\\', "/");
        let w = s.create_workspace("alice", &abs, "合成工作区").unwrap();
        s.add_workspace_member("alice", w.internal_id, "bob")
            .unwrap();
        s.select_workspace("alice", w.internal_id).unwrap();
        s.select_workspace("bob", w.internal_id).unwrap();
        Self {
            dir,
            workspace: w.display_id,
            abs,
            wid: w.internal_id,
        }
    }
    fn http(&self, member: &str, extra: &[&str]) -> Http {
        let ready = self.dir.path().join(format!(
            "ready-{}.txt",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let child = cleaned(&mut Command::new(env!(
            "CARGO_BIN_EXE_console-memory-v2-http"
        )))
        .args(["--bind", "127.0.0.1:0", "--data-dir"])
        .arg(self.data())
        .arg("--anchor-dir")
        .arg(self.anchor())
        .args(["--member", member, "--workspace"])
        .arg(&self.abs)
        .arg("--ready-file")
        .arg(&ready)
        .args(extra)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
        let guard = ChildGuard::new(child);
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if let Ok(s) = std::fs::read_to_string(&ready) {
                if let Some(addr) = s.trim().strip_prefix("http://") {
                    return Http {
                        _guard: guard,
                        addr: addr.to_string(),
                    };
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("HTTP server did not start");
    }
    fn mcp(&self, member: &str, extra: &[&str]) -> Mcp {
        let mut child = cleaned(&mut Command::new(env!(
            "CARGO_BIN_EXE_console-memory-v2-mcp"
        )))
        .arg("--data-dir")
        .arg(self.data())
        .arg("--anchor-dir")
        .arg(self.anchor())
        .args(["--member", member, "--workspace"])
        .arg(&self.abs)
        .args(extra)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Mcp {
            _guard: ChildGuard::new(child),
            input,
            output,
            seq: 0,
        }
    }
}
fn cleaned(c: &mut Command) -> &mut Command {
    for k in [
        "UC_MEMORY_V2_DATA_DIR",
        "UC_MEMORY_V2_ANCHOR_DIR",
        "UC_MEMORY_V2_MEMBER",
        "UC_MEMORY_V2_WORKSPACE",
        "UC_MEMORY_V2_AUTH_TOKEN",
    ] {
        c.env_remove(k);
    }
    c
}
struct Http {
    _guard: ChildGuard,
    addr: String,
}
impl Http {
    fn raw(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let b = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        let r = send_http(&self.addr, method, path, &[], &b);
        (
            r.status,
            if r.body.is_empty() {
                Value::Null
            } else {
                r.json()
            },
        )
    }
    fn call(&self, name: &str, body: Value) -> (u16, Value) {
        self.raw("POST", &format!("/v2/maintenance/{name}"), body)
    }
    fn ok(&self, name: &str, body: Value) -> Value {
        let (status, v) = self.call(name, body);
        assert_eq!(status, 200, "{name}: {v}");
        v["result"].clone()
    }
    fn status(&self, expected: u16, name: &str, body: Value) -> Value {
        let (status, v) = self.call(name, body);
        assert_eq!(status, expected, "{name}: {v}");
        v
    }
}
struct Mcp {
    _guard: ChildGuard,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    seq: i64,
}
impl Mcp {
    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.seq += 1;
        let req = json!({"jsonrpc":"2.0","id":self.seq,"method":method,"params":params});
        writeln!(self.input, "{req}").unwrap();
        self.input.flush().unwrap();
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        let v: Value =
            serde_json::from_str(&line).unwrap_or_else(|e| panic!("bad MCP response {e}: {line}"));
        assert_eq!(v["id"], self.seq, "{v}");
        v
    }
    fn call(&mut self, name: &str, args: Value) -> (bool, Value) {
        let v = self.rpc("tools/call", json!({"name":name,"arguments":args}));
        assert!(v.get("error").is_none(), "{name}: {v}");
        (
            v["result"]["isError"].as_bool().unwrap(),
            v["result"]["structuredContent"].clone(),
        )
    }
    fn ok(&mut self, name: &str, args: Value) -> Value {
        let (failed, v) = self.call(name, args);
        assert!(!failed, "{name}: {v}");
        v["result"].clone()
    }
}
fn text(v: &Value) -> String {
    v.as_str().unwrap().to_string()
}
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn grant(s: &mut MemoryStore, id: &str, member: &str, session: &str, scope: Option<&str>, at: i64) {
    mt::grant_maintainer(
        s,
        &mt::MaintainerGrantInput {
            grant_id: id.into(),
            member: member.into(),
            allowed_session_id: session.into(),
            scope_member: scope.map(str::to_string),
            scope_workspace: None,
            allowed_actions: vec!["*".into()],
            granted_by: "synthetic-owner".into(),
            granted_at_ms: at,
            expires_at_ms: None,
        },
    )
    .unwrap();
}
fn capture(
    s: &mut MemoryStore,
    member: &str,
    workspace: &str,
    session: &str,
    uid: &str,
    body: &str,
    at: i64,
) -> FormalCaptureOutcome {
    s.capture_formal_synthetic(&FormalCaptureInput {
        body: body.into(),
        host: "synthetic-host".into(),
        member: member.into(),
        workspace: workspace.into(),
        session_id: session.into(),
        source_uid: uid.into(),
        role: "user".into(),
        sequence: None,
        source_offset: None,
        source_version: "v1".into(),
        source_status: SourceStatus::Active,
        event_time_ms: Some(at),
        time_source: Some("synthetic".into()),
        origin: UtteranceOrigin::ActualSpeech,
        freeze_cutoff_ms: None,
        payload_kind: PayloadExclusionKind::Allowed,
    })
    .unwrap()
}
fn submit_items(plan: &Value) -> Value {
    Value::Array(
        plan["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| {
                json!({
                    "id":i["id"], "itemVersion":i["itemVersion"]
                })
            })
            .collect(),
    )
}

#[test]
fn http_workspace_memory_and_shared_handovers() {
    let f = Fixture::new();
    let a = f.http("alice", &["--allow-write", "--allow-forget"]);
    let b = f.http("bob", &["--allow-write"]);
    let outsider = f.http("carol", &["--allow-write"]);

    let (code, list) = a.raw("GET", "/v2/maintenance", Value::Null);
    assert_eq!(code, 200);
    assert!(list["result"]["operations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|o| o["name"] == "handover_read"));
    assert_eq!(
        a.raw("GET", "/v2/maintenance/handover_read", Value::Null).0,
        405
    );
    a.status(404, "memory_recall_current", json!({}));
    a.status(404, "maintenance_grant", json!({}));
    a.status(400, "workspace_get", json!({"workspaceId":1}));
    a.status(400, "workspace_list", json!({"actor":"bob"}));
    let dup = send_http(
        &a.addr,
        "POST",
        "/v2/maintenance/workspace_get",
        &[],
        r#"{"workspaceId":"x","workspaceId":"y"}"#,
    );
    assert_eq!(dup.status, 400);

    let resolved = a.ok("workspace_resolve", json!({}));
    assert_eq!(resolved["workspace"]["id"], f.workspace);
    assert_eq!(resolved["source"], "member_default");
    outsider.status(403, "workspace_get", json!({"workspaceId":f.workspace}));
    assert_eq!(
        outsider.ok("workspace_resolve", json!({"globalOnly":true}))["source"],
        "global_only"
    );
    outsider.status(404, "workspace_resolve", json!({}));

    let w = a.ok("workspace_get", json!({"workspaceId":f.workspace}));
    let renamed = a.ok(
        "workspace_rename",
        json!({"workspaceId":f.workspace,"name":"新名称","expectedRevision":w["revision"]}),
    );
    assert_eq!(renamed["id"], f.workspace);
    a.status(
        409,
        "workspace_rename",
        json!({"workspaceId":f.workspace,"name":"冲突","expectedRevision":w["revision"]}),
    );
    b.status(
        403,
        "workspace_archive",
        json!({"workspaceId":f.workspace,"archived":true}),
    );

    a.status(
        403,
        "workspace_memory_create",
        json!({"workspaceId":f.workspace,"prefix":"PM","body":"常驻"}),
    );
    let m = a.ok(
        "workspace_memory_create",
        json!({"workspaceId":f.workspace,"prefix":"ST","body":"合成私人记忆"}),
    );
    let h = a.ok(
        "handover_publish",
        json!({"workspace":f.abs,"body":"合成交接全文","memoryIds":[m["id"]]}),
    );
    assert!(text(&h["id"]).starts_with("HO-"));
    let read = b.ok("handover_read", json!({"agent":"alice","workspace":f.abs}));
    assert_eq!(read["body"], "合成交接全文");
    let listed = b.ok("handover_list", json!({"workspaceId":f.workspace}));
    assert!(!listed.to_string().contains("合成私人记忆"));
    assert!(a
        .ok("handover_list", json!({"workspaceId":f.workspace}))
        .to_string()
        .contains("合成私人记忆"));
    outsider.status(
        403,
        "handover_read",
        json!({"agent":"alice","workspace":f.abs}),
    );
    b.status(
        403,
        "handover_update",
        json!({"id":h["id"],"body":"越权","expectedRevision":h["revision"]}),
    );
    let updated = a.ok(
        "handover_update",
        json!({"id":h["id"],"body":"更新后的交接","expectedRevision":h["revision"]}),
    );
    assert_eq!(a.ok("handover_read", json!({}))["body"], "更新后的交接");
    assert_eq!(updated["id"], h["id"]);

    let edit=a.ok("memory_maintain",json!({"workspaceId":f.workspace,"id":m["id"],"expectedRevision":m["revision"],"action":"update","body":"修改后的记忆"}));
    assert!(text(&edit["commitId"]).starts_with("CM-"));
    b.status(403,"memory_maintain",json!({"workspaceId":f.workspace,"id":m["id"],"expectedRevision":edit["revision"],"action":"trash"}));
    let trashed=a.ok("memory_maintain",json!({"workspaceId":f.workspace,"id":m["id"],"expectedRevision":edit["revision"],"action":"trash"}));
    assert_eq!(trashed["deleted"], true);
    let restored=a.ok("memory_maintain",json!({"workspaceId":f.workspace,"id":m["id"],"expectedRevision":trashed["revision"],"action":"restore_from_trash"}));
    assert_eq!(restored["deleted"], false);
    a.status(403,"memory_maintain",json!({"workspaceId":f.workspace,"id":m["id"],"expectedRevision":restored["revision"],"action":"forget","explicit":false}));
    let forgotten=a.ok("memory_maintain",json!({"workspaceId":f.workspace,"id":m["id"],"expectedRevision":restored["revision"],"action":"forget","explicit":true}));
    assert_eq!(forgotten["forgotten"], true);
    a.status(404, "handover_read", json!({}));

    a.ok(
        "workspace_archive",
        json!({"workspaceId":f.workspace,"archived":true}),
    );
    a.status(
        409,
        "workspace_memory_create",
        json!({"workspaceId":f.workspace,"prefix":"ST","body":"不可写"}),
    );
    a.ok(
        "workspace_archive",
        json!({"workspaceId":f.workspace,"archived":false}),
    );
    a.ok(
        "workspace_remove_member",
        json!({"workspaceId":f.workspace,"member":"bob"}),
    );
    b.status(404, "workspace_resolve", json!({}));
    b.status(403, "workspace_resolve", json!({"absPath":f.abs}));

    // Existing compatibility routes remain available.
    assert_eq!(a.raw("GET", "/v2/health", Value::Null).0, 200);
    let legacy = a.ok_compat();
    assert_eq!(legacy["result"]["isError"], false);
}
impl Http {
    fn ok_compat(&self) -> Value {
        let (status,v)=self.raw("POST","/v2/mcp",json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"memory_list","arguments":{}}}));
        assert_eq!(status, 200, "{v}");
        v
    }
}

#[test]
fn http_dedicated_maintenance_lease_commit_and_review() {
    let f = Fixture::new();
    let t = now();
    let tx;
    {
        let mut s = f.open();
        grant(&mut s, "grant-alice", "alice", "maint-session", None, t);
        let mut first = String::new();
        for i in 0..3 {
            let o = capture(
                &mut s,
                "alice",
                &f.workspace,
                &format!("session-{i}"),
                &format!("uid-{i}"),
                &format!("合成原话 {i}"),
                t,
            );
            if i == 0 {
                first = o.display_id;
            }
        }
        tx = first;
        capture(
            &mut s,
            "bob",
            &f.workspace,
            "bob-session",
            "bob-uid",
            "Bob 的合成原话",
            t,
        );
    }
    let daily = f.http("alice", &["--allow-write"]);
    daily.status(403, "maintenance_lease_acquire", json!({}));
    daily.status(
        400,
        "maintenance_lease_acquire",
        json!({"grantId":"grant-alice"}),
    );

    let auth = f.http(
        "alice",
        &[
            "--allow-write",
            "--maintainer-grant",
            "grant-alice",
            "--maintainer-session",
            "maint-session",
            "--auth-token",
            "synthetic-test-token",
        ],
    );
    let denied = send_http(
        &auth.addr,
        "POST",
        "/v2/maintenance/maintenance_poll",
        &[],
        "{}",
    );
    assert_eq!(denied.status, 401);
    drop(auth);

    let wrong = f.http(
        "alice",
        &[
            "--allow-write",
            "--maintainer-grant",
            "grant-alice",
            "--maintainer-session",
            "daily-session",
        ],
    );
    wrong.status(403, "maintenance_poll", json!({}));

    let m = f.http(
        "alice",
        &[
            "--allow-write",
            "--maintainer-grant",
            "grant-alice",
            "--maintainer-session",
            "maint-session",
        ],
    );
    let poll = m.ok("maintenance_poll", json!({}));
    assert_eq!(poll["status"], "claimed", "{poll}");
    assert_eq!(poll["assignment"]["taskKind"], "extract");
    assert_eq!(m.ok("maintenance_poll", json!({}))["status"], "too_soon");
    m.status(409, "maintenance_lease_acquire", json!({}));
    let lease = &poll["lease"];
    let lid = lease["leaseId"].clone();
    let fence = lease["fencingToken"].clone();
    let renewed = m.ok(
        "maintenance_lease_renew",
        json!({"leaseId":lid,"fencingToken":fence}),
    );
    assert_eq!(renewed["fencingToken"], fence);

    let plan_args = json!({"leaseId":lid,"fencingToken":fence,"member":"alice","workspace":f.abs,"taskKind":"extract"});
    let plan = m.ok("maintenance_plan", plan_args.clone());
    assert_eq!(plan["items"].as_array().unwrap().len(), 3);
    assert!(text(&plan["items"][0]["id"]).starts_with("TX-"));
    assert_eq!(plan["items"][0]["body"], "合成原话 0");

    let mut commit = json!({
        "batchId":"synthetic-batch-1","leaseId":lid,"fencingToken":fence,
        "member":"alice","workspace":f.workspace,"taskKind":"extract",
        "decisionKind":"extract","reason":"合成提取","evidenceRefs":[tx],
        "items":submit_items(&plan),
        "outputs":[{"layer":"short_term","body":"合成短期结果","sourceIds":plan["items"].as_array().unwrap().iter().map(|i|i["id"].clone()).collect::<Vec<_>>()},
                   {"layer":"episodic","body":"合成情景结果","sourceIds":[tx]}]
    });
    let mut empty=commit.clone(); empty.as_object_mut().unwrap().remove("outputs");
    m.status(400,"maintenance_commit",empty);
    let mut bad_source=commit.clone();bad_source["outputs"][1]["sourceIds"]=json!(["TX-not-a-candidate"]);
    m.status(400,"maintenance_commit",bad_source);
    let count_outputs=||f.open().core().query_row("SELECT COUNT(*) FROM content_objects WHERE body IN ('合成短期结果','合成情景结果')",[],|r|r.get::<_,i64>(0)).unwrap();
    assert_eq!(count_outputs(),0);
    let mut bad = commit.clone();
    bad["fencingToken"] = json!(fence.as_i64().unwrap() + 1);
    m.status(409, "maintenance_commit", bad);
    let mut bad = commit.clone();
    bad["evidenceRefs"] = json!([]);
    m.status(400, "maintenance_commit", bad);
    let mut bad = commit.clone();
    bad["items"][0]["itemVersion"] = json!("stale-version");
    m.status(409, "maintenance_commit", bad);
    let mut bad = commit.clone();
    bad["member"] = json!("bob");
    m.status(409, "maintenance_commit", bad);

    let done = m.ok("maintenance_commit", commit.clone());
    assert_eq!(done["newlyAppliedItems"], 3);
    let replay = m.ok("maintenance_commit", commit.clone());
    assert_eq!(replay["newlyAppliedItems"], 0);
    assert_eq!(replay["skippedIdempotentItems"], 3);
    assert_eq!(count_outputs(),2);
    assert_eq!(done["outputIds"],replay["outputIds"]);
    assert!(text(&done["outputIds"][0]).starts_with("ST-"));
    assert!(text(&done["outputIds"][1]).starts_with("EP-"));
    let mut changed=commit.clone();changed["outputs"][0]["body"]=json!("不同结果");
    m.status(409,"maintenance_commit",changed);
    {let s=f.open();let ep=s.resolve_display_id(&text(&done["outputIds"][1])).unwrap().unwrap();
    assert_eq!(s.episode_evidence(ep).unwrap().len(),1);}

    let mem = m.ok(
        "workspace_memory_create",
        json!({"workspaceId":f.workspace,"prefix":"LT","body":"待复核合成记忆"}),
    );
    m.ok(
        "maintenance_register_memory",
        json!({"id":mem["id"],"consolidationEligible":false}),
    );
    m.ok(
        "maintenance_bind_transcript",
        json!({"id":mem["id"],"transcriptId":tx}),
    );
    {
        let s = f.open();
        s.transcript()
            .execute(
                "UPDATE formal_capture_sources SET source_version='v2' WHERE display_id=?1",
                [&tx],
            )
            .unwrap();
    }
    let stale = m.ok("maintenance_detect_stale", json!({}));
    assert_eq!(stale["hits"].as_array().unwrap().len(), 3, "{stale}");
    assert_eq!(
        m.ok("maintenance_review_state", json!({"id":mem["id"]}))["review"]["needsReview"],
        true
    );

    let review_args=json!({"leaseId":lid,"fencingToken":fence,"member":"alice","workspace":f.workspace,"taskKind":"review"});
    let review=m.ok("maintenance_plan",review_args.clone());
    assert_eq!(review["items"].as_array().unwrap().len(), 3);
    // Source version changes without changing the memory body. The old review
    // plan must not clear stale evidence based on the previous source.
    {
        let s=f.open();
        s.transcript().execute("UPDATE formal_capture_sources SET source_version='v3' WHERE display_id=?1",[&tx]).unwrap();
    }
    let mut review_commit=json!({
            "batchId":"synthetic-review-1","leaseId":lid,"fencingToken":fence,
            "member":"alice","workspace":f.workspace,"taskKind":"review",
            "decisionKind":"review","reason":"合成复核","evidenceRefs":[tx],
            "items":submit_items(&review)
        });
    m.status(409,"maintenance_commit",review_commit.clone());
    let refreshed=m.ok("maintenance_plan",review_args);
    assert_ne!(refreshed["items"][0]["itemVersion"],review["items"][0]["itemVersion"]);
    review_commit["items"]=submit_items(&refreshed);
    m.ok("maintenance_commit",review_commit);
    {
        let s = f.open();
        let id = s.resolve_display_id(&text(&mem["id"])).unwrap().unwrap();
        let o = s.get_object(id).unwrap().unwrap();
        assert_eq!(o.heat, mem["heat"].as_f64().unwrap());
        assert_eq!(o.content_revision, mem["revision"].as_i64().unwrap());
    }
    let state = m.ok("maintenance_review_state", json!({"id":mem["id"]}));
    assert_eq!(state["review"]["needsReview"], false);
    assert_eq!(state["review"]["reviewCount"], 1);
    assert!(state["review"]["lastReviewedAtMs"].is_number());
    assert_eq!(
        m.ok(
            "maintenance_branch_changed",
            json!({"transcriptId":tx,"branchId":"synthetic-branch"})
        )["marked"],
        3
    );

    m.ok(
        "maintenance_lease_release",
        json!({"leaseId":lid,"fencingToken":fence}),
    );
    m.status(409, "maintenance_plan", plan_args);
    // Completed batch remains idempotently readable after release.
    assert_eq!(
        m.ok("maintenance_commit", commit.clone())["newlyAppliedItems"],
        0
    );
    commit["reason"] = json!("不同内容");
    m.status(409, "maintenance_commit", commit);

    {
        let mut s = f.open();
        mt::revoke_maintainer_grant(&mut s, "grant-alice", now()).unwrap();
    }
    m.status(403, "maintenance_lease_acquire", json!({}));
    assert_eq!(
        daily.ok("workspace_list", json!({}))["workspaces"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn mcp_stdio_maintenance_scope_and_automatic_handover() {
    let f = Fixture::new();
    let t = now();
    {
        let mut s = f.open();
        grant(&mut s, "scoped", "alice", "maint-session", Some("alice"), t);
        wc::bind_session_workspace(
            &mut s,
            "alice",
            "synthetic-host",
            "synthetic-session",
            f.wid,
            t,
        )
        .unwrap();
        s.clear_current_workspace("alice").unwrap();
        ho::set_host_session_binding(
            &mut s,
            "synthetic-host",
            "alice",
            "conversation",
            Some(f.wid),
            "old-session",
            t,
        )
        .unwrap();
        capture(
            &mut s,
            "bob",
            &f.workspace,
            "bob-session",
            "bob-secret",
            "Bob 的私人原话",
            t - 7 * mt::HOUR_MS,
        );
    }
    let mut m = f.mcp(
        "alice",
        &[
            "--allow-write",
            "--maintainer-grant",
            "scoped",
            "--maintainer-session",
            "maint-session",
            "--workspace-host",
            "synthetic-host",
            "--workspace-session",
            "synthetic-session",
        ],
    );
    let init = m.rpc("initialize", json!({}));
    assert!(init.get("result").is_some());
    let list = m.rpc("tools/list", json!({}));
    let names: Vec<String> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| text(&x["name"]))
        .collect();
    for n in [
        "memory_get",
        "handover_read",
        "workspace_resolve",
        "maintenance_poll",
        "handover_auto_confirm",
    ] {
        assert!(names.iter().any(|x| x == n), "missing {n}: {names:?}");
    }
    // The integrated service includes recall, but never exposes permission granting.
    assert!(!names.iter().any(|x| x == "maintenance_grant"));
    assert_eq!(
        names.iter().filter(|x| x.as_str() == "memory_recall_current").count(),
        1,
        "integrated recall tool missing or duplicated: {names:?}"
    );
    let unique: std::collections::BTreeSet<_> = names.iter().collect();
    assert_eq!(unique.len(), names.len(), "duplicate MCP tools: {names:?}");

    let resolved = m.ok("workspace_resolve", json!({}));
    assert_eq!(resolved["source"], "session_binding");
    let inspected = m.ok("maintenance_inspect", json!({"taskKind":"extract"}));
    assert_eq!(inspected["buckets"].as_array().unwrap().len(), 0);

    // Notification must not execute a write.
    writeln!(m.input,"{}",json!({"jsonrpc":"2.0","method":"tools/call","params":{"name":"handover_publish","arguments":{"workspace":f.abs,"body":"不应写入"}}})).unwrap();
    m.input.flush().unwrap();
    assert_eq!(
        m.ok("handover_list", json!({"workspaceId":f.workspace}))["handovers"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    let h = m.ok(
        "handover_publish",
        json!({"workspace":f.abs,"body":"固定版本交接"}),
    );
    let caps = json!({"supportsAutoSessionSwitch":true,"supportsDirectBodyDelivery":true,"supportsDeliveryAck":true,"protocolTag":"synthetic-protocol","sourceIdentity":"synthetic-source"});
    let begun=m.ok("handover_auto_begin",json!({"transitionId":"tr-1","purpose":"conversation","workspace":f.abs,"id":h["id"],"capabilities":caps}));
    assert_eq!(begun["transition"]["body"], "固定版本交接");
    assert_eq!(begun["transition"]["protocolTag"], "synthetic-protocol");
    assert_eq!(
        m.ok("handover_session_get", json!({"purpose":"conversation"}))["binding"]["sessionId"],
        "old-session"
    );

    let current = m.ok("handover_read", json!({}));
    m.ok(
        "handover_update",
        json!({"id":h["id"],"body":"后续版本","expectedRevision":current["revision"]}),
    );
    m.ok(
        "handover_auto_dispatch",
        json!({"transitionId":"tr-1","newSessionId":"new-session"}),
    );
    assert_eq!(
        m.ok("handover_session_get", json!({"purpose":"conversation"}))["binding"]["sessionId"],
        "old-session"
    );

    let mut bob = f.mcp(
        "bob",
        &["--allow-write", "--workspace-host", "synthetic-host"],
    );
    assert!(
        bob.call("handover_auto_get", json!({"transitionId":"tr-1"}))
            .0
    );

    let ack = json!({
        "transitionId":"tr-1","newSessionId":"new-session","id":h["id"],
        "versionNo":begun["transition"]["versionNo"],
        "protocolTag":"synthetic-protocol","sourceIdentity":"synthetic-source"
    });
    let mut bad = ack.clone();
    bad["protocolTag"] = json!("wrong-protocol");
    assert!(m.call("handover_auto_confirm", bad).0);
    assert_eq!(
        m.ok("handover_session_get", json!({"purpose":"conversation"}))["binding"]["sessionId"],
        "old-session"
    );
    let confirmed = m.ok("handover_auto_confirm", ack);
    assert_eq!(confirmed["state"], "rebound");
    assert_eq!(confirmed["body"], "固定版本交接");
    assert_eq!(
        m.ok("handover_session_get", json!({"purpose":"conversation"}))["binding"]["sessionId"],
        "new-session"
    );

    let manual = m.ok(
        "handover_auto_begin",
        json!({
            "transitionId":"tr-manual","purpose":"conversation","workspace":f.abs,"id":h["id"],
            "capabilities":{"protocolTag":"synthetic-protocol","sourceIdentity":"synthetic-source"}
        }),
    );
    assert_eq!(manual["transition"]["state"], "fallback_manual");
    m.ok("handover_auto_begin",json!({"transitionId":"tr-fail","purpose":"conversation","workspace":f.abs,"id":h["id"],"capabilities":caps}));
    assert_eq!(
        m.ok(
            "handover_auto_fail",
            json!({"transitionId":"tr-fail","reason":"合成失败"})
        )["state"],
        "failed_kept_old"
    );
    assert_eq!(
        m.ok("handover_session_get", json!({"purpose":"conversation"}))["binding"]["sessionId"],
        "new-session"
    );

    let lease = m.ok("maintenance_lease_acquire", json!({}));
    let (failed,v)=m.call("maintenance_plan",json!({"leaseId":lease["leaseId"],"fencingToken":lease["fencingToken"],"member":"bob","workspace":f.workspace,"taskKind":"extract"}));
    assert!(failed, "{v}");
    assert_eq!(v["code"], "forbidden");
    assert!(m.call("maintenance_detect_stale", json!({})).0);
    let wrapped=m.rpc("tools/call",json!({"name":"memory_call","arguments":{"tool":"maintenance_lease_release","args":{"leaseId":lease["leaseId"],"fencingToken":lease["fencingToken"]}}}));
    assert_eq!(wrapped["result"]["isError"], false, "{wrapped}");

    let legacy = m.rpc("tools/call", json!({"name":"memory_list","arguments":{}}));
    assert_eq!(legacy["result"]["isError"], false);
}

#[test]
fn readonly_and_missing_maintainer_leave_normal_reads_available() {
    let f = Fixture::new();
    {
        let mut s = f.open();
        s.publish_handover("alice", &f.abs, "仍可读取").unwrap();
        grant(&mut s, "g", "alice", "maint", None, now());
    }
    let ro = f.http("alice", &[]);
    ro.status(
        403,
        "workspace_memory_create",
        json!({"workspaceId":f.workspace,"prefix":"ST","body":"不可写"}),
    );
    let poll = ro.ok("maintenance_poll", json!({}));
    assert_eq!(poll["status"], "idle");
    assert!(poll["summary"].is_null());

    let mut ro_maint = f.mcp(
        "alice",
        &["--maintainer-grant", "g", "--maintainer-session", "maint"],
    );
    assert_eq!(
        ro_maint.call("maintenance_lease_acquire", json!({})).1["code"],
        "forbidden"
    );
    assert_eq!(
        ro_maint.call("maintenance_poll", json!({})).1["code"],
        "forbidden"
    );
    assert_eq!(ro_maint.ok("handover_read", json!({}))["body"], "仍可读取");

    let mut daily = f.mcp("alice", &[]);
    let list = daily.rpc("tools/list", json!({}));
    let names: Vec<_> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| text(&x["name"]))
        .collect();
    assert!(!names.iter().any(|n| n == "maintenance_commit"));
    assert_eq!(daily.ok("handover_read", json!({}))["body"], "仍可读取");

    let http = f.http(
        "alice",
        &[
            "--allow-header-scope",
            "--maintainer-grant",
            "g",
            "--maintainer-session",
            "maint",
            "--allow-write",
        ],
    );
    let r = send_http(
        &http.addr,
        "POST",
        "/v2/maintenance/maintenance_lease_acquire",
        &[("X-UC-Member", "bob")],
        "{}",
    );
    assert_eq!(r.status, 403, "{}", r.body);
    let r = send_http(
        &http.addr,
        "POST",
        "/v2/mcp",
        &[],
        &json!({"jsonrpc":"2.0","id":7,"method":"tools/list","params":{}}).to_string(),
    );
    assert_eq!(r.status, 200);
    assert!(r.json()["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "maintenance_commit"));
}

struct MutableClock(AtomicI64);
impl Clock for MutableClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

#[test]
fn isolated_hourly_adapter_uses_store_clock_and_expires_leases() {
    let dir = TempDir::new().unwrap();
    let t0 = 1_800_000_000_000i64;
    let clock = Arc::new(MutableClock(AtomicI64::new(t0)));
    let mut s = MemoryStore::open_with_anchor(
        dir.path().join("data"),
        dir.path().join("anchor"),
        clock.clone(),
    )
    .unwrap();
    let w = s
        .create_workspace("alice", "/synthetic/clock-project", "合成时钟工作区")
        .unwrap();
    let sdir = dir.path().to_path_buf();
    let mut args = vec![
        "--maintainer-grant".to_string(),
        "g".to_string(),
        "--maintainer-session".to_string(),
        "maint".to_string(),
    ]
    .into_iter();
    let mut ctx = MaintenanceContext::default();
    while let Some(a) = args.next() {
        assert!(ctx.parse_cli(&a, &mut args).unwrap());
    }
    let ctx = ctx.finish("alice", true, false, false).unwrap();
    let none = MaintenanceContext::for_member("alice");
    grant(&mut s, "g", "alice", "maint", None, t0);

    fn call(s: &mut MemoryStore, c: &MaintenanceContext, name: &str, args: Value) -> (u16, Value) {
        let r = maintenance::handle_http(
            s,
            c,
            "POST",
            &format!("/v2/maintenance/{name}"),
            &args.to_string(),
        )
        .unwrap();
        (r.status, serde_json::from_str(&r.body).unwrap())
    }
    let (st, v) = call(&mut s, &ctx, "maintenance_poll", json!({}));
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["result"]["status"], "idle");

    let draft = mt::enqueue_episodic_draft(
        &mut s,
        "alice",
        &w.display_id,
        "daily-session",
        "合成情景草稿",
        t0,
    )
    .unwrap();
    clock.0.store(t0 + mt::HOUR_MS, Ordering::SeqCst);
    assert_eq!(
        call(&mut s, &ctx, "maintenance_poll", json!({})).1["result"]["status"],
        "idle"
    );

    clock.0.store(t0 + 6 * mt::HOUR_MS, Ordering::SeqCst);
    let pending = call(&mut s, &none, "maintenance_poll", json!({}));
    assert_eq!(
        pending.1["result"]["status"], "work_pending_no_maintainer",
        "{}",
        pending.1
    );

    clock.0.store(t0 + 7 * mt::HOUR_MS, Ordering::SeqCst);
    let claimed = call(&mut s, &ctx, "maintenance_poll", json!({}));
    assert_eq!(claimed.1["result"]["status"], "claimed", "{}", claimed.1);
    let lease = &claimed.1["result"]["lease"];
    let plan_args = json!({"leaseId":lease["leaseId"],"fencingToken":lease["fencingToken"],"member":"alice","workspace":w.abs_path,"taskKind":"draft_fallback"});
    let plan = call(&mut s, &ctx, "maintenance_plan", plan_args.clone());
    assert_eq!(plan.0, 200, "{}", plan.1);
    assert_eq!(plan.1["result"]["items"][0]["id"], format!("draft-{draft}"));

    clock
        .0
        .store(t0 + 7 * mt::HOUR_MS + 16 * 60 * 1000, Ordering::SeqCst);
    assert_eq!(call(&mut s, &ctx, "maintenance_plan", plan_args).0, 409);
    let next = call(&mut s, &ctx, "maintenance_lease_acquire", json!({}));
    assert_eq!(next.0, 200, "{}", next.1);
    assert!(
        next.1["result"]["fencingToken"].as_i64().unwrap()
            > lease["fencingToken"].as_i64().unwrap()
    );
    let commit = json!({
        "batchId":"draft-batch","leaseId":next.1["result"]["leaseId"],
        "fencingToken":next.1["result"]["fencingToken"],"member":"alice",
        "workspace":w.display_id,"taskKind":"draft_fallback","decisionKind":"draft_fallback",
        "reason":"草稿超过六小时","evidenceRefs":["synthetic-evidence"],
        "outputs":[{"layer":"episodic","body":"合成草稿转正","sourceIds":[format!("draft-{draft}")]}],
        "items":submit_items(&plan.1["result"])
    });
    let done = call(&mut s, &ctx, "maintenance_commit", commit);
    assert_eq!(done.0, 200, "{}", done.1);

    clock
        .0
        .store(t0 + 7 * mt::HOUR_MS + 17 * 60 * 1000, Ordering::SeqCst);
    assert_eq!(
        call(&mut s, &ctx, "maintenance_poll", json!({})).1["result"]["status"],
        "too_soon"
    );
    assert!(sdir.exists());
}


fn explicit_synthetic_low_heat(s:&mut MemoryStore,id:i64){
    s.core().execute_batch("CREATE TABLE IF NOT EXISTS lane1_heat(object_internal_id INTEGER PRIMARY KEY,updated_at_ms INTEGER NOT NULL,last_heat REAL NOT NULL,access_count INTEGER NOT NULL DEFAULT 0,last_access_ms INTEGER);").unwrap();
    s.set_heat(id,0.2).unwrap();
    s.core().execute("INSERT OR REPLACE INTO lane1_heat(object_internal_id,updated_at_ms,last_heat) VALUES(?1,?2,0.2)",rusqlite::params![id,now()]).unwrap();
}
#[test]
fn manual_http_string_candidates_queue_exact_pins_and_replay() {
    let f=Fixture::new();
    let (st1,st2,cross,bob)={
        let mut s=f.open();
        grant(&mut s,"manual-grant","alice","manual-session",Some("alice"),now());
        let a=s.create_workspace_memory("alice",f.wid,Prefix::St,"synthetic digest first").unwrap();
        let b=s.create_workspace_memory("alice",f.wid,Prefix::St,"synthetic digest second").unwrap();
        let foreign=s.create_workspace_memory("bob",f.wid,Prefix::St,"synthetic bob private").unwrap();
        let other=s.create_workspace("alice",&format!("{}/other",f.abs),"another workspace").unwrap();
        let cross=s.create_workspace_memory("alice",other.internal_id,Prefix::St,"synthetic other workspace").unwrap();
        for (m,owner,ws) in [(&a,"alice",f.workspace.as_str()),(&b,"alice",f.workspace.as_str()),(&foreign,"bob",f.workspace.as_str()),(&cross,"alice",other.display_id.as_str())]{
            explicit_synthetic_low_heat(&mut s,m.internal_id);
            mt::register_memory_for_maintenance(&mut s,m.internal_id,owner,ws,true,now()).unwrap();
        }
        (a,b,cross,foreign)
    };
    let daily=f.http("alice",&["--allow-write"]);
    daily.status(403,"maintenance_task_candidates",json!({"kind":"digest"}));
    assert_eq!(daily.raw("POST","/tasks/create",json!({"kind":"digest","candidates":[{"id":st1.display_id}]})).0,403);
    drop(daily);
    let m=f.http("alice",&["--allow-write","--maintainer-grant","manual-grant","--maintainer-session","manual-session"]);
    let candidates=m.ok("maintenance_task_candidates",json!({"kind":"digest"}));
    let items=candidates["items"].as_array().unwrap();
    assert_eq!(items.len(),2,"{items:?}");
    assert!(items.iter().all(|v|v["id"].is_string() && v["versionId"].is_string() && v["itemVersion"].is_string()));
    let first=items.iter().find(|v|v["id"]==st1.display_id).unwrap().clone();
    let second=items.iter().find(|v|v["id"]==st2.display_id).unwrap().clone();
    assert_eq!(m.raw("POST","/tasks/create",json!({"kind":"digest","candidates":[{"id":12}]})).0,400);
    assert_eq!(m.raw("POST","/v2/tasks/create",json!({"kind":"digest","candidates":[{"id":"12"}]})).0,400);
    assert!(m.raw("POST","/tasks/create",json!({"kind":"digest","candidates":[{"id":cross.display_id}]})).0>=400);
    assert!(m.raw("POST","/tasks/create",json!({"kind":"digest","candidates":[{"id":bob.display_id}]})).0>=400);
    // Real SQLite fault before the second pin proves create is atomic.
    {
        let s=f.open();
        s.core().execute_batch("CREATE TRIGGER synthetic_pin_fault BEFORE INSERT ON lane2_maint_manual_items WHEN NEW.ordinal=1 BEGIN SELECT RAISE(ABORT,'synthetic internal pin failure'); END;").unwrap();
    }
    let fault=json!({"kind":"digest","requestId":"fixture-fault","candidates":[first.clone(),second.clone()]});
    assert_eq!(m.raw("POST","/tasks/create",fault).0,500);
    {
        let s=f.open();
        let requests:i64=s.core().query_row("SELECT COUNT(*) FROM lane2_maint_manual_requests",[],|r|r.get(0)).unwrap();
        let items:i64=s.core().query_row("SELECT COUNT(*) FROM lane2_maint_manual_items",[],|r|r.get(0)).unwrap();
        assert_eq!((requests,items),(0,0),"request and first pin cannot survive failed insert");
        s.core().execute_batch("DROP TRIGGER synthetic_pin_fault").unwrap();
    }
    let request=json!({"kind":"digest","requestId":"fixture-digest-1","candidates":[first.clone()]});
    let (status,result)=m.raw("POST","/tasks/create",request.clone());
    assert_eq!(status,200,"{result}");
    assert_eq!(result["result"]["status"],"queued");
    assert_eq!(result["result"]["pendingCount"],1);
    assert_eq!(m.raw("POST","/tasks/create",request.clone()).1["result"],result["result"]);
    assert_eq!(m.raw("POST","/tasks/create",json!({"kind":"digest","requestId":"fixture-digest-1","candidates":[second.clone()]})).0,409);
    {
        let s=f.open();
        let leases:i64=s.core().query_row("SELECT COUNT(*) FROM lane2_maint_leases",[],|r|r.get(0)).unwrap();
        assert_eq!(leases,0,"creation must not bypass scheduler lease");
        assert!(mt::get_memory_review_state(&s,st1.internal_id).unwrap().unwrap().consolidated_at_ms.is_none());
    }
    let poll=m.ok("maintenance_poll",json!({}));
    assert_eq!(poll["assignment"]["taskKind"],"consolidate","{poll}");
    assert_eq!(poll["assignment"]["workspace"],f.workspace);
    let lease=&poll["lease"];
    let plan_args=json!({"leaseId":lease["leaseId"],"fencingToken":lease["fencingToken"],"member":"alice","workspace":f.workspace,"taskKind":"consolidate"});
    let plan=m.ok("maintenance_plan",plan_args.clone());
    assert_eq!(plan["items"].as_array().unwrap().len(),1);
    assert_eq!(plan["items"][0]["id"],st1.display_id);
    assert_eq!(plan["items"][0]["itemVersion"],first["itemVersion"]);
    let commit=json!({
        "batchId":"fixture-consolidate-1","leaseId":lease["leaseId"],"fencingToken":lease["fencingToken"],
        "member":"alice","workspace":f.workspace,"taskKind":"consolidate","decisionKind":"consolidate",
        "outputs":[{"layer":"long_term","body":"合成整合结果","sourceIds":[plan["items"][0]["id"]]}],
        "reason":"explicit synthetic digest","evidenceRefs":["synthetic source evidence"],"items":submit_items(&plan)
    });
    {
        let s=f.open();
        s.core().execute_batch("CREATE TRIGGER synthetic_batch_fault BEFORE UPDATE OF status ON lane2_maint_batches WHEN NEW.status='completed' BEGIN SELECT RAISE(ABORT,'synthetic receipt fault'); END;").unwrap();
    }
    assert_eq!(m.call("maintenance_commit",commit.clone()).0,500);
    {
        let s=f.open();
        let receipts:i64=s.core().query_row("SELECT COUNT(*) FROM lane2_maint_batch_item_receipts",[],|r|r.get(0)).unwrap();
        let consumed:i64=s.core().query_row("SELECT COUNT(*) FROM lane2_maint_manual_items WHERE consumed_batch_id IS NOT NULL",[],|r|r.get(0)).unwrap();
        let completed=mt::get_memory_review_state(&s,st1.internal_id).unwrap().unwrap().consolidated_at_ms;
        assert_eq!(s.core().query_row("SELECT COUNT(*) FROM content_objects WHERE body='合成整合结果'",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        assert_eq!((receipts,consumed,completed),(0,0,None),"fault rolls back receipt, pin consumption and consolidation state");
        s.core().execute_batch("DROP TRIGGER synthetic_batch_fault").unwrap();
    }
    assert_eq!(m.ok("maintenance_commit",commit.clone())["newlyAppliedItems"],1);
    assert_eq!(m.ok("maintenance_commit",commit.clone())["newlyAppliedItems"],0);
    let mut wrong=commit.clone(); wrong["items"][0]["id"]=second["id"].clone();
    assert_eq!(m.call("maintenance_commit",wrong).0,409,"same item count is not replay equality");
    let mut wrong=commit.clone(); wrong["items"][0]["itemVersion"]=json!("other-version");
    assert_eq!(m.call("maintenance_commit",wrong).0,409);
    let completed=m.raw("POST","/tasks/create",request.clone()).1;
    assert_eq!(completed["result"]["status"],"completed");
    assert_eq!(completed["result"]["completedCount"],1);
    assert_eq!(m.call("maintenance_plan",plan_args).0,409,"remaining low-count ordinary work cannot bypass thresholds");
    {
        let s=f.open();
        let n:i64=s.core().query_row("SELECT COUNT(*) FROM lane2_maint_manual_requests",[],|r|r.get(0)).unwrap();
        assert_eq!(n,1);
        let processed:i64=s.core().query_row("SELECT COUNT(*) FROM lane2_maint_batch_item_receipts WHERE batch_id='fixture-consolidate-1'",[],|r|r.get(0)).unwrap();
        assert_eq!(processed,1);
        assert!(mt::get_memory_review_state(&s,st2.internal_id).unwrap().unwrap().consolidated_at_ms.is_none());
    }
}

#[test]
fn manual_stdio_dream_stale_pin_and_cross_scope_remain_nonmutating() {
    let f=Fixture::new();
    let (lt,archived)={
        let mut s=f.open();
        grant(&mut s,"review-grant","alice","review-session",Some("alice"),now());
        let lt=s.create_workspace_memory("alice",f.wid,Prefix::Lt,"synthetic review v1").unwrap();
        let archived=s.create_workspace_memory("alice",f.wid,Prefix::Lt,"synthetic archived").unwrap();
        for m in [&lt,&archived]{mt::register_memory_for_maintenance(&mut s,m.internal_id,"alice",&f.workspace,false,now()).unwrap();}
        s.core().execute_batch("CREATE TABLE IF NOT EXISTS lane1_object_archive_state(object_internal_id INTEGER PRIMARY KEY,archived INTEGER NOT NULL);").unwrap();
        s.core().execute("INSERT INTO lane1_object_archive_state(object_internal_id,archived) VALUES(?1,1)",[archived.internal_id]).unwrap();
        (lt,archived)
    };
    let mut daily=f.mcp("alice",&["--allow-write"]);
    assert!(daily.call("maintenance_task_create",json!({"kind":"dream","candidates":[{"id":lt.display_id,"version":1}]})).0);
    drop(daily);
    let mut m=f.mcp("alice",&["--allow-write","--maintainer-grant","review-grant","--maintainer-session","review-session"]);
    let candidates=m.ok("maintenance_task_candidates",json!({"kind":"dream"}));
    assert_eq!(candidates["items"].as_array().unwrap().len(),1,"archived is not a candidate");
    assert_ne!(candidates["items"][0]["id"],archived.display_id);
    let old=candidates["items"][0].clone();
    assert!(m.call("maintenance_task_create",json!({"kind":"dream","candidates":[{"id":lt.display_id}]})).0);
    let request=json!({"kind":"dream","requestId":"fixture-review-1","candidates":[old.clone()]});
    assert_eq!(m.ok("maintenance_task_create",request.clone())["status"],"queued");
    let poll=m.ok("maintenance_poll",json!({}));
    assert_eq!(poll["assignment"]["taskKind"],"review");
    let lease=&poll["lease"];
    let args=json!({"leaseId":lease["leaseId"],"fencingToken":lease["fencingToken"],"member":"alice","workspace":f.workspace,"taskKind":"review"});
    let plan=m.ok("maintenance_plan",args.clone());
    assert_eq!(plan["items"][0]["itemVersion"],old["itemVersion"]);
    {
        let mut s=f.open();
        s.update_body(lt.internal_id,"synthetic review v2",&WriteContext::default()).unwrap();
    }
    let commit=json!({
        "batchId":"stale-review","leaseId":lease["leaseId"],"fencingToken":lease["fencingToken"],
        "member":"alice","workspace":f.workspace,"taskKind":"review","decisionKind":"review",
        "reason":"stale synthetic pin","evidenceRefs":["synthetic evidence"],"items":submit_items(&plan)
    });
    assert!(m.call("maintenance_commit",commit).0);
    assert_eq!(m.ok("maintenance_task_create",request.clone())["status"],"stale");
    assert!(m.call("maintenance_task_create",json!({"kind":"dream","requestId":"fixture-review-2","candidates":[old]})).0);
    let new=m.ok("maintenance_task_candidates",json!({"kind":"dream"}))["items"][0].clone();
    assert_ne!(new["itemVersion"],plan["items"][0]["itemVersion"]);
    assert_eq!(m.ok("maintenance_task_create",json!({"kind":"dream","requestId":"fixture-review-2","candidates":[new]}))["pendingCount"],1);
    let new_plan=m.ok("maintenance_plan",args);
    assert_eq!(new_plan["items"].as_array().unwrap().len(),1);
    assert_ne!(new_plan["items"][0]["itemVersion"],plan["items"][0]["itemVersion"]);
}

#[test]
fn extraction_skips_unverified_origins_and_fair_claim_skips_unauthorized_head() {
    let f=Fixture::new();
    {
        let mut s=f.open();
        grant(&mut s,"bob-grant","bob","bob-maint",Some("bob"),now());
        for i in 0..3 {
            capture(&mut s,"alice",&f.workspace,&format!("a-s{i}"),&format!("a-{i}"),"synthetic actual alice",now());
        }
        for i in 0..3 {
            capture(&mut s,"bob",&f.workspace,&format!("b-s{i}"),&format!("b-{i}"),"synthetic actual bob",now());
        }
        for (i,origin) in ["machine_injection","unknown_purpose","actual_speech"].iter().enumerate(){
            let tx=capture(&mut s,"bob",&f.workspace,&format!("invalid-s{i}"),&format!("unknown-{i}"),"synthetic invalid provenance",now());
            // Deliberately model malformed old historical rows which still claim
            // active capture; no actual host or private account involved.
            s.transcript().execute("UPDATE transcript_entries SET origin_classification=?1,capture_mode='active' WHERE display_id=?2",rusqlite::params![origin,tx.display_id]).unwrap();
            let id=s.transcript().query_row("SELECT internal_id FROM transcript_entries WHERE display_id=?1",[&tx.display_id],|r|r.get::<_,i64>(0)).unwrap();
            if *origin=="actual_speech"{
                s.core().execute("DELETE FROM utterance_origin WHERE transcript_internal_id=?1",[id]).unwrap();
                s.transcript().execute("DELETE FROM formal_capture_outbox WHERE transcript_internal_id=?1",[id]).unwrap();
                s.transcript().execute("UPDATE transcript_entries SET origin_classification=NULL WHERE internal_id=?1",[id]).unwrap();
            }else{
                s.core().execute("UPDATE utterance_origin SET classification=?1 WHERE transcript_internal_id=?2",rusqlite::params![origin,id]).unwrap();
            }
        }
        let summary=mt::inspect_maintenance_work(&s,&mt::MaintenancePolicy::default(),now()).unwrap();
        assert_eq!(summary.buckets.iter().find(|b|b.member=="bob").unwrap().pending_extract_entries,3);
        assert_eq!(summary.buckets[0].member,"alice");
    }
    let mut m=f.mcp("bob",&["--allow-write","--maintainer-grant","bob-grant","--maintainer-session","bob-maint"]);
    let poll=m.ok("maintenance_poll",json!({}));
    assert_eq!(poll["assignment"]["member"],"bob","authorized second bucket cannot starve behind unauthorized fair head");
    let lease=&poll["lease"];
    let plan=m.ok("maintenance_plan",json!({"leaseId":lease["leaseId"],"fencingToken":lease["fencingToken"],"taskKind":"extract","member":"bob","workspace":f.workspace}));
    assert_eq!(plan["items"].as_array().unwrap().len(),3);
    assert!(plan["items"].as_array().unwrap().iter().all(|v|v["body"]=="synthetic actual bob"));
}

#[test]
fn migrated_unknown_heat_registration_cannot_be_forged_by_ui() {
    let f=Fixture::new();
    let migrated={
        let mut s=f.open();
        grant(&mut s,"migration-maint","alice","manifest-session",Some("alice"),now());
        let m=s.create_workspace_memory("alice",f.wid,Prefix::St,"synthetic legacy record default heat").unwrap();
        console_memory_v2::lane4_legacy_migration::init_lane4_migration_tables(&mut s).unwrap();
        // Explicit synthetic migrated disposition/scope witness. No real source.
        s.core().execute("INSERT INTO lane4_migration_dispositions(batch_id,source_db,source_table,old_id,member,workspace,disposition,new_internal_id,new_display_id,legacy_status,target_status,sort_time_tier,sort_time_quality,evidence_note)
          VALUES(1,'fixture','items','1','alice',?1,'verbatim',?2,?3,'active','active','legacy','approximate','fixture')",
          rusqlite::params![f.workspace,m.internal_id,m.display_id]).unwrap();
        s.core().execute("INSERT INTO lane4_read_projection VALUES('fixture','items','1','scope',?1,'materialized','fixture explicit scope')",[m.internal_id]).unwrap();
        // Simulate a legacy caller populating queue with no authoritative evidence.
        mt::register_memory_for_maintenance(&mut s,m.internal_id,"alice",&f.workspace,true,now()).unwrap();
        assert!(!mt::maintenance_candidate_admitted(&s,m.internal_id,"alice",&f.workspace).unwrap());
        m
    };
    let http=f.http("alice",&["--allow-write","--maintainer-grant","migration-maint","--maintainer-session","manifest-session"]);
    let candidates=http.ok("maintenance_task_candidates",json!({"kind":"digest"}));
    assert!(candidates["items"].as_array().unwrap().is_empty());
    http.status(403,"maintenance_register_memory",json!({"id":migrated.display_id,"consolidationEligible":true,"evidenceRef":"unverified user assertion"}));
    assert!(http.call("maintenance_task_create",json!({"kind":"digest","candidates":[{"id":migrated.display_id}]})).0>=400);
    {
        let mut s=f.open();
        // This is the isolated synthetic equivalent of a separately verified
        // manifest's evidence; the ordinary runtime cannot set this origin.
        assert!(mt::register_memory_for_maintenance_with_evidence(
            &mut s,migrated.internal_id,"alice",&f.workspace,true,
            "synthetic independently verified thermal eligibility manifest","verified_migration",now()).is_err());
        explicit_synthetic_low_heat(&mut s,migrated.internal_id);
        mt::register_memory_for_maintenance_with_evidence(
            &mut s,migrated.internal_id,"alice",&f.workspace,true,
            "synthetic independently verified thermal eligibility manifest","verified_migration",now()).unwrap();
        assert!(mt::maintenance_candidate_admitted(&s,migrated.internal_id,"alice",&f.workspace).unwrap());
        assert!(mt::register_memory_for_maintenance_with_evidence(
            &mut s,migrated.internal_id,"alice",&f.workspace,true,
            "different evidence","verified_migration",now()).is_err());
    }
    let candidates=http.ok("maintenance_task_candidates",json!({"kind":"digest"}));
    assert_eq!(candidates["items"][0]["id"],migrated.display_id);
}
#[test]
fn imported_pending_st_is_separate_authorized_organize_list_not_auto_digest(){
    let f=Fixture::new();
    let ids={
        let mut s=f.open();
        grant(&mut s,"semantic-maint","alice","semantic-session",Some("alice"),now());
        grant(&mut s,"semantic-global","alice","semantic-global-session",None,now());
        let pending=s.create_workspace_memory("alice",f.wid,Prefix::St,"old title. Multiple sentences.").unwrap();
        let fake=s.create_workspace_memory("alice",f.wid,Prefix::St,"unproven pending marker").unwrap();
        let private=s.create_workspace_memory("bob",f.wid,Prefix::St,"bob pending item").unwrap();
        let shared=s.create_object_in_scope(Prefix::St,"shared pending item","shared",&f.workspace,&WriteContext::default()).unwrap().objects.remove(0);
        console_memory_v2::recall_service_scope::register_legacy_shared_scope(&s,shared.internal_id,&f.workspace,"workspace","","source shared proof").unwrap();
        console_memory_v2::lane4_legacy_migration::init_lane4_migration_tables(&mut s).unwrap();
        s.core().execute_batch("CREATE TABLE IF NOT EXISTS lane4_item_lifecycle_projection(
          target_internal_id INTEGER PRIMARY KEY,source_db TEXT NOT NULL,old_id TEXT NOT NULL,old_tier TEXT,old_event_kind TEXT,
          old_title TEXT NOT NULL,old_body TEXT,old_summary TEXT,new_layer TEXT NOT NULL,
          semantic_state TEXT NOT NULL CHECK(semantic_state IN ('pending_semantic_review','verified_corrected','not_applicable')),
          source_evidence_ref TEXT NOT NULL,correction_evidence_ref TEXT,content_revision INTEGER NOT NULL,version_internal_id INTEGER NOT NULL)").unwrap();
        for (member,id,display,old,proof) in [("alice",pending.internal_id,&pending.display_id,"pending",true),("alice",fake.internal_id,&fake.display_id,"fake",false),("bob",private.internal_id,&private.display_id,"private",true),("shared",shared.internal_id,&shared.display_id,"shared",true)]{
            explicit_synthetic_low_heat(&mut s,id);
            if proof {
               s.core().execute("INSERT INTO lane4_migration_dispositions(batch_id,source_db,source_table,old_id,member,workspace,disposition,new_internal_id,new_display_id,legacy_status,target_status,sort_time_tier,sort_time_quality,evidence_note)
                 VALUES(1,'fixture','entries',?1,?2,?3,'verbatim',?4,?5,'active','active','legacy','approximate','fixture')",
                 rusqlite::params![old,member,f.workspace,id,display]).unwrap();
               s.core().execute("INSERT INTO lane4_read_projection VALUES('fixture','entries',?1,'scope',?2,'materialized','fixture explicit scope')",rusqlite::params![old,id]).unwrap();
            }
            let o=s.get_object(id).unwrap().unwrap();
            s.core().execute("INSERT INTO lane4_item_lifecycle_projection VALUES(?1,'fixture',?2,'lt','event','title','body',NULL,'short_term','pending_semantic_review','source witness',NULL,?3,?4)",
                rusqlite::params![id,old,o.content_revision,o.current_version_internal_id]).unwrap();
            mt::register_memory_for_maintenance(&mut s,id,member,&f.workspace,true,now()).unwrap();
            assert!(!mt::maintenance_candidate_admitted(&s,id,member,&f.workspace).unwrap());
        }
        assert!(mt::register_memory_for_maintenance_with_evidence(&mut s,pending.internal_id,"alice",&f.workspace,true,
             "synthetic verified migration","verified_migration",now()).is_err());
        (pending.display_id,fake.display_id,private.display_id,shared.display_id)
    };
    let http=f.http("alice",&["--allow-write","--maintainer-grant","semantic-maint","--maintainer-session","semantic-session"]);
    let ordinary=f.http("alice",&[]);
    assert!(ordinary.call("maintenance_pending_semantic_st",json!({})).0>=400);
    let found=http.ok("maintenance_pending_semantic_st",json!({}));
    assert_eq!(found["items"].as_array().unwrap().len(),1,"{found}");
    assert_eq!(found["items"][0]["id"],ids.0);
    assert_eq!(found["items"][0]["automaticDigestEligible"],false);
    assert!(http.call("maintenance_pending_semantic_st",json!({"member":"shared"})).0>=400);
    let global=f.http("alice",&["--allow-write","--maintainer-grant","semantic-global","--maintainer-session","semantic-global-session"]);
    let sh=global.ok("maintenance_pending_semantic_st",json!({"member":"shared"}));
    assert_eq!(sh["items"].as_array().unwrap().len(),1,"{sh}");
    assert_eq!(sh["items"][0]["id"],ids.3);
    assert!(global.call("maintenance_pending_semantic_st",json!({"member":"bob"})).0>=400);
    let digest=http.ok("maintenance_task_candidates",json!({"kind":"digest"}));
    assert!(digest["items"].as_array().unwrap().iter().all(|v|v["id"]!=ids.0&&v["id"]!=ids.1&&v["id"]!=ids.2));
    assert!(http.call("maintenance_task_create",json!({"kind":"digest","candidates":[{"id":ids.0}]})).0>=400);
}

#[test]
fn registry_native_scope_and_maintenance_lease_are_separate(){
    use console_memory_v2::lane_onnx::artifact_sha256;
    let f=Fixture::new();
    let second;
    {let mut st=f.open(); grant(&mut st,"grant-registry","alice","maint-registry",None,now());
    second=st.create_workspace("alice","D:/synthetic/第二","Second synthetic").unwrap().display_id;}
    let registry=f.dir.path().join("principal.json");let ready=f.dir.path().join("principal-ready");
    let ta="synthetic-native-alice-000000000000001";let tb="synthetic-native-bob-00000000000000002";
    let tm="synthetic-native-maint-000000000000003";let th="synthetic-native-health-00000000000004";
    let data=json!({"schemaVersion":1,"principals":[
        {"id":"a","tokenSha256":artifact_sha256(ta.as_bytes()),"member":"alice","workspace":f.workspace,"workspaceSelectors":[second,"D:/synthetic/第二"],"kind":"ordinary","allowWrite":true},
        {"id":"b","tokenSha256":artifact_sha256(tb.as_bytes()),"member":"bob","workspace":f.workspace,"workspaceSelectors":[second],"kind":"ordinary"},
        {"id":"m","tokenSha256":artifact_sha256(tm.as_bytes()),"member":"alice","workspace":f.workspace,"kind":"maintenance","allowWrite":true,"maintenance":{"grantId":"grant-registry","sessionId":"maint-registry"}}]});
    std::fs::write(registry.as_path(),data.to_string()).unwrap();
    let mut child=ChildGuard::new(cleaned(&mut Command::new(env!("CARGO_BIN_EXE_console-memory-v2-http")))
        .args(["--bind","127.0.0.1:0","--data-dir"]).arg(f.data()).arg("--anchor-dir").arg(f.anchor()).arg("--ready-file").arg(&ready)
        .env("UC_MEMORY_V2_PRINCIPALS_FILE",registry).env("UC_MEMORY_V2_SUPERVISOR_TOKEN",th)
        .env_remove("UC_MEMORY_V2_SUPERVISOR_TOKEN_FILE").stdout(Stdio::null()).spawn().unwrap());
    let deadline=Instant::now()+Duration::from_secs(15);
    let addr=loop{assert!(Instant::now()<deadline);if let Ok(s)=std::fs::read_to_string(&ready){if let Some(a)=s.trim().strip_prefix("http://"){break a.to_string()}}
        assert!(child.child.try_wait().unwrap().is_none());std::thread::sleep(Duration::from_millis(20));};
    let aa=format!("Bearer {ta}");let bb=format!("Bearer {tb}");let mm=format!("Bearer {tm}");let hh=format!("Bearer {th}");
    let a=[("Authorization",aa.as_str())];let b=[("Authorization",bb.as_str())];let m=[("Authorization",mm.as_str())];let h=[("Authorization",hh.as_str())];
    let r=send_http(&addr,"POST","/v2/remember",&a,&json!({"body":"Private synthetic single statement."}).to_string());
    assert_eq!(r.status,200,"{}",r.body);let id=r.json()["item"]["id"].as_str().unwrap().to_string();
    assert_eq!(send_http(&addr,"GET",&format!("/v2/get?id={id}"),&a,"").status,200);
    assert_ne!(send_http(&addr,"GET",&format!("/v2/get?id={id}"),&b,"").status,200);
    use base64::Engine;
    let alias=base64::engine::general_purpose::URL_SAFE_NO_PAD.encode("D:/synthetic/第二");
    let selected=send_http(&addr,"POST","/v2/remember",&[a[0],("X-UC-Workspace-B64",&alias)],&json!({"body":"Second exact authorized workspace."}).to_string());
    assert_eq!(selected.status,200,"{}",selected.body);
    assert_ne!(send_http(&addr,"GET","/v2/list",&[b[0],("X-UC-Workspace",&second)],"").status,200);
    let body="{}";
    assert_ne!(send_http(&addr,"POST","/v2/maintenance/maintenance_lease_acquire",&a,body).status,200);
    let lease=send_http(&addr,"POST","/v2/maintenance/maintenance_lease_acquire",&m,body);
    assert_eq!(lease.status,200,"{}",lease.body);let lease=lease.json()["result"].clone();
    assert_eq!(send_http(&addr,"GET","/internal/supervisor/health",&h,"").json()["maintenanceActive"],true);
    assert_eq!(send_http(&addr,"POST","/internal/supervisor/shutdown",&h,"").status,409);
    let release=send_http(&addr,"POST","/v2/maintenance/maintenance_lease_release",&m,&json!({"leaseId":lease["leaseId"],"fencingToken":lease["fencingToken"]}).to_string());
    assert_eq!(release.status,200,"{}",release.body);
    assert_eq!(send_http(&addr,"POST","/internal/supervisor/shutdown",&h,"").status,200);
}

// Diagnostic regression: asserts the REQUIRED safe behavior, expected to fail
// Regression for the repaired R2 maintainer, all synthetic isolated input.
#[test]
fn r2_diagnostic_daily_poll_cannot_starve_dedicated_maintainer() {
    let f=Fixture::new();
    {
        let mut s=f.open();
        mt::grant_maintainer(&mut s,&mt::MaintainerGrantInput {
            grant_id:"dot-synthetic".into(),member:"alice".into(),allowed_session_id:"maintenance-only".into(),
            scope_member:None,scope_workspace:None,allowed_actions:vec!["lease","extract","draft_fallback","consolidate","review"].into_iter().map(String::from).collect(),
            granted_by:"synthetic-owner".into(), granted_at_ms:now(), expires_at_ms:None
        }).unwrap();
        for i in 0..3 {
            capture(&mut s,"alice",&f.workspace,&format!("s-{i}"),&format!("tx-{i}"),"synthetic pending utterance",now());
        }
    }
    let daily=f.http("bob", &["--allow-write"]);
    let p=daily.ok("maintenance_poll",json!({}));
    assert_eq!(p["status"],"work_pending_no_maintainer");
    let dedicated=f.http("alice",&["--allow-write","--maintainer-grant","dot-synthetic","--maintainer-session","maintenance-only"]);
    let p=dedicated.ok("maintenance_poll",json!({}));
    assert_eq!(p["status"], "claimed","ordinary poll must not consume dedicated hourly window: {p}");
}
#[test]
fn r2_diagnostic_conflict_hold_keeps_work_pending() {
    let f=Fixture::new();
    {
        let mut s=f.open();
        mt::grant_maintainer(&mut s,&mt::MaintainerGrantInput {
            grant_id:"dot-synthetic".into(),member:"alice".into(),allowed_session_id:"maintenance-only".into(),
            scope_member:None,scope_workspace:None,allowed_actions:vec!["lease","extract","draft_fallback","consolidate","review"].into_iter().map(String::from).collect(),
            granted_by:"synthetic-owner".into(), granted_at_ms:now(), expires_at_ms:None
        }).unwrap();
        for i in 0..3 {
            capture(&mut s,"alice",&f.workspace,&format!("s-{i}"),&format!("tx-{i}"),"synthetic pending utterance",now());
        }
    }
    let m=f.http("alice",&["--allow-write","--maintainer-grant","dot-synthetic","--maintainer-session","maintenance-only"]);
    let p=m.ok("maintenance_poll",json!({}));
    assert_eq!(p["status"],"claimed");
    let l=&p["lease"];
    let args=json!({"leaseId":l["leaseId"],"fencingToken":l["fencingToken"],"member":"alice","workspace":f.workspace,"taskKind":"extract"});
    let plan=m.ok("maintenance_plan",args.clone());
    let commit=m.ok("maintenance_commit",json!({
        "batchId":"synthetic-conflict","leaseId":l["leaseId"],"fencingToken":l["fencingToken"],
        "member":"alice","workspace":f.workspace,"taskKind":"extract","decisionKind":"conflict_hold",
        "reason":"synthetic contradictory evidence, unresolved","evidenceRefs":["synthetic-evidence"],"items":submit_items(&plan)
    }));
    let s=f.open();
    let processed:i64=s.core().query_row("SELECT count(*) FROM lane2_maint_processed_items",[],|r| r.get(0)).unwrap();
    assert_eq!(processed,0,"conflict hold must not count as processed: {commit}");
    assert_eq!(commit["status"],"conflict_held");
    assert_eq!(commit["newlyAppliedItems"],0);
    for table in ["lane2_maint_checkpoints","lane2_maint_fairness"] {
        let n:i64=s.core().query_row(&format!("SELECT count(*) FROM {table}"),[],|r|r.get(0)).unwrap();
        assert_eq!(n,0);
    }
    drop(s);
    let scope=json!({"member":"alice","workspace":f.workspace,"taskKind":"extract"});
    let list=m.ok("maintenance_conflicts_list",scope.clone());
    assert_eq!(list["holds"][0]["pendingItems"],3);
    let inspect=m.ok("maintenance_inspect",json!({"taskKind":"extract"}));
    assert!(inspect["buckets"].as_array().unwrap().iter().all(|b|b["pendingExtractEntries"]==0));
    m.status(409,"maintenance_plan",args.clone()); // held-only group is not ready
    let daily=f.http("alice",&["--allow-write"]);
    daily.status(403,"maintenance_conflicts_list",scope);
    let resume=json!({"batchId":"synthetic-conflict","leaseId":l["leaseId"],"fencingToken":l["fencingToken"],"member":"alice","workspace":f.workspace,"taskKind":"extract","reason":"synthetic explicit user decision", "evidenceRefs":["synthetic-user-decision"]});
    let mut wrong=resume.clone();wrong["member"]=json!("bob");
    assert_eq!(m.call("maintenance_conflict_resume",wrong).0,404);
    assert_eq!(m.ok("maintenance_conflict_resume",resume)["resumedItems"],3);
    assert_eq!(m.ok("maintenance_plan",args)["items"].as_array().unwrap().len(),3);
}

#[test]
fn r2_conflict_hold_review_preserves_stale_and_resumes_explicitly() {
    let f=Fixture::new();
    {
        let mut s=f.open();
        mt::grant_maintainer(&mut s,&mt::MaintainerGrantInput {
            grant_id:"dot-synthetic".into(),member:"alice".into(),allowed_session_id:"maintenance-only".into(),
            scope_member:None,scope_workspace:None,allowed_actions:vec!["lease","extract","draft_fallback","consolidate","review"].into_iter().map(String::from).collect(),
            granted_by:"synthetic-owner".into(), granted_at_ms:now(), expires_at_ms:None
        }).unwrap();
    }
    let m=f.http("alice",&["--allow-write","--maintainer-grant","dot-synthetic","--maintainer-session","maintenance-only"]);
    let mem=m.ok("workspace_memory_create",json!({"workspaceId":f.workspace,"prefix":"LT","body":"synthetic memory"}));
    m.ok("maintenance_register_memory",json!({"id":mem["id"],"consolidationEligible":false}));
    {
        let s=f.open();
        let id=s.resolve_display_id(mem["id"].as_str().unwrap()).unwrap().unwrap();
        s.core().execute("UPDATE lane2_memory_review_state SET needs_review=1,needs_review_reason='synthetic stale evidence' WHERE memory_internal_id=?1",[id]).unwrap();
    }
    let p=m.ok("maintenance_poll",json!({}));
    assert_eq!(p["assignment"]["taskKind"],"review");
    let l=&p["lease"];
    let args=json!({"leaseId":l["leaseId"],"fencingToken":l["fencingToken"],"member":"alice","workspace":f.workspace,"taskKind":"review"});
    let plan=m.ok("maintenance_plan",args.clone());
    let commit=json!({"batchId":"synthetic-review-hold","leaseId":l["leaseId"],"fencingToken":l["fencingToken"],
        "member":"alice","workspace":f.workspace,"taskKind":"review","decisionKind":"conflict_hold",
        "reason":"synthetic unresolved review","evidenceRefs":["synthetic-evidence"],"items":submit_items(&plan)});
    assert_eq!(m.ok("maintenance_commit",commit.clone())["status"],"conflict_held");
    assert_eq!(m.ok("maintenance_commit",commit)["status"],"conflict_held");
    let review=m.ok("maintenance_review_state",json!({"id":mem["id"]}));
    assert_eq!(review["review"]["needsReview"],true);
    assert_eq!(review["review"]["reviewCount"],0);
    m.status(409,"maintenance_plan",args.clone()); // held-only group is not ready
    let r=m.ok("maintenance_conflict_resume",json!({"batchId":"synthetic-review-hold","leaseId":l["leaseId"],"fencingToken":l["fencingToken"],"member":"alice","workspace":f.workspace,"taskKind":"review","reason":"synthetic owner resolved","evidenceRefs":["synthetic-owner-confirmation"]}));
    assert_eq!(r["resumedItems"],1);
    assert_eq!(m.ok("maintenance_plan",args)["items"].as_array().unwrap().len(),1);
}


#[test]
fn r2_handover_bootstraps_only_from_trusted_writable_session() {
    let f = Fixture::new();
    let other = f.dir.path().join("other-project").to_string_lossy().replace('\\', "/");
    let (h, h_other) = {
        let mut s = f.open();
        let h = s.publish_handover("alice", &f.abs, "synthetic initial handover").unwrap();
        let w = s.create_workspace("alice", &other, "other synthetic project").unwrap();
        let h_other = s.publish_handover("alice", &other, "other synthetic handover").unwrap();
        wc::bind_session_workspace(&mut s, "alice", "synthetic-host", "trusted-session", f.wid, now()).unwrap();
        assert_ne!(w.internal_id, f.wid);
        (h, h_other)
    };
    let caps = json!({"supportsAutoSessionSwitch":true,"supportsDirectBodyDelivery":true,
        "supportsDeliveryAck":true,"protocolTag":"synthetic-protocol","sourceIdentity":"synthetic-source"});
    let begin = |tr: &str, ws: &str, id: &str| json!({
        "transitionId":tr,"purpose":"conversation","workspace":ws,"id":id,"capabilities":caps.clone()
    });
    {
        let mut readonly = f.mcp("alice", &["--workspace-host","synthetic-host","--workspace-session","trusted-session"]);
        readonly.rpc("initialize", json!({}));
        assert!(readonly.call("handover_auto_begin", begin("readonly", &f.abs, &h.display_id)).0);
        assert!(readonly.ok("handover_session_get", json!({"purpose":"conversation"}))["binding"].is_null());
    }
    {
        let mut missing = f.mcp("alice", &["--allow-write","--workspace-host","synthetic-host"]);
        missing.rpc("initialize", json!({}));
        assert!(missing.call("handover_auto_begin", begin("missing", &f.abs, &h.display_id)).0);
        assert!(missing.ok("handover_session_get", json!({"purpose":"conversation"}))["binding"].is_null());
    }
    let mut m = f.mcp("alice", &["--allow-write","--workspace-host","synthetic-host","--workspace-session","trusted-session"]);
    m.rpc("initialize", json!({}));
    assert!(m.ok("handover_session_get", json!({"purpose":"conversation"}))["binding"].is_null());

    // Invalid requests must not persist an initial binding.
    let mut invalid = begin("invalid", &f.abs, &h.display_id);
    invalid["versionNo"] = json!(999);
    assert!(m.call("handover_auto_begin", invalid).0);
    assert!(m.call("handover_auto_begin", begin("wrong-workspace", &other, &h_other.display_id)).0);
    assert!(m.ok("handover_session_get", json!({"purpose":"conversation"}))["binding"].is_null());

    let begun = m.ok("handover_auto_begin", begin("first", &f.abs, &h.display_id));
    assert_eq!(begun["transition"]["oldSessionId"], "trusted-session");
    assert_eq!(begun["transition"]["body"], "synthetic initial handover");
    assert_eq!(m.ok("handover_session_get", json!({"purpose":"conversation"}))["binding"]["sessionId"], "trusted-session");
    m.ok("handover_auto_dispatch", json!({"transitionId":"first","newSessionId":"next-session"}));
    m.ok("handover_auto_confirm", json!({"transitionId":"first","newSessionId":"next-session",
        "id":h.display_id,"versionNo":begun["transition"]["versionNo"],
        "protocolTag":"synthetic-protocol","sourceIdentity":"synthetic-source"}));

    // The startup session is now stale; it must never replace the confirmed binding.
    let second = m.ok("handover_auto_begin", begin("second", &f.abs, &h.display_id));
    assert_eq!(second["transition"]["oldSessionId"], "next-session");
    drop(m);
    let mut reopened = f.mcp("alice", &["--allow-write","--workspace-host","synthetic-host","--workspace-session","trusted-session"]);
    reopened.rpc("initialize", json!({}));
    assert_eq!(reopened.ok("handover_session_get", json!({"purpose":"conversation"}))["binding"]["sessionId"], "next-session");
}

#[test]
fn r2_handover_registry_bootstrap_needs_pinned_session_and_selected_workspace(){
    use console_memory_v2::lane_onnx::artifact_sha256;
    let f=Fixture::new();let native_session="trusted-session-http";
    let handover;let other_id;
    {
        let mut s=f.open();
        handover=s.publish_handover("alice",&f.abs,"synthetic verified initial handover").unwrap();
        other_id=s.create_workspace("alice",&format!("{}/other",f.abs),"Other workspace").unwrap().display_id;
        wc::bind_session_workspace(&mut s,"alice","synthetic-host",native_session,f.wid,now()).unwrap();
    }
    let tok="synthetic-handover-http-trusted-000000001";let no_session="synthetic-handover-no-session-0000000002";let sup="synthetic-handover-supervisor-00000003";
    let reg=f.dir.path().join("handover-principals.json");let ready=f.dir.path().join("handover-ready");
    std::fs::write(&reg,json!({"schemaVersion":1,"principals":[
        {"id":"trusted","tokenSha256":artifact_sha256(tok.as_bytes()),"member":"alice","workspace":f.workspace,"workspaceSelectors":[other_id],"kind":"ordinary","allowWrite":true,"workspaceHost":"synthetic-host","workspaceSession":native_session},
        {"id":"missing-session","tokenSha256":artifact_sha256(no_session.as_bytes()),"member":"alice","workspace":f.workspace,"kind":"ordinary","allowWrite":true,"workspaceHost":"synthetic-host"}
    ]}).to_string()).unwrap();
    let mut child=ChildGuard::new(cleaned(&mut Command::new(env!("CARGO_BIN_EXE_console-memory-v2-http")))
        .args(["--bind","127.0.0.1:0","--data-dir"]).arg(f.data()).arg("--anchor-dir").arg(f.anchor()).arg("--ready-file").arg(&ready)
        .env("UC_MEMORY_V2_PRINCIPALS_FILE",reg).env("UC_MEMORY_V2_SUPERVISOR_TOKEN",sup)
        .env_remove("UC_MEMORY_V2_SUPERVISOR_TOKEN_FILE").stdout(Stdio::null()).spawn().unwrap());
    let deadline=Instant::now()+Duration::from_secs(15);
    let addr=loop{assert!(Instant::now()<deadline);if let Ok(s)=std::fs::read_to_string(&ready){if let Some(a)=s.trim().strip_prefix("http://"){break a.to_string()}}
        assert!(child.child.try_wait().unwrap().is_none());std::thread::sleep(Duration::from_millis(20));};
    let a=format!("Bearer {tok}");let b=format!("Bearer {no_session}");
    let auth=[("Authorization",a.as_str())];let missing=[("Authorization",b.as_str())];
    let req=json!({"transitionId":"registry-first","purpose":"conversation","workspace":f.workspace,"id":handover.display_id,
        "capabilities":{"supportsAutoSessionSwitch":true,"supportsDirectBodyDelivery":true,"supportsDeliveryAck":true,"protocolTag":"synthetic-protocol","sourceIdentity":"synthetic-source"}});
    let begin="/v2/maintenance/handover_auto_begin";
    let read_binding=||send_http(&addr,"POST","/v2/maintenance/handover_session_get",&auth,&json!({"purpose":"conversation"}).to_string());
    assert!(read_binding().json()["result"]["binding"].is_null());
    assert_ne!(send_http(&addr,"POST",begin,&missing,&req.to_string()).status,200);
    let mut fake=req.clone();fake["sessionId"]=json!("forged");
    assert_ne!(send_http(&addr,"POST",begin,&auth,&fake.to_string()).status,200);
    assert_ne!(send_http(&addr,"POST",begin,&[auth[0],("X-UC-Workspace",&other_id)],&req.to_string()).status,200);
    assert!(read_binding().json()["result"]["binding"].is_null());
    let r=send_http(&addr,"POST",begin,&auth,&req.to_string());
    assert_eq!(r.status,200,"{}",r.body);
    assert_eq!(r.json()["result"]["transition"]["oldSessionId"],native_session);
    let dispatch=json!({"transitionId":"registry-first","newSessionId":"next-session"});
    assert_ne!(send_http(&addr,"POST","/v2/maintenance/handover_auto_dispatch",&[auth[0],("X-UC-Workspace",&other_id)],&dispatch.to_string()).status,200);
    assert_eq!(send_http(&addr,"POST","/v2/maintenance/handover_auto_dispatch",&auth,&dispatch.to_string()).status,200);
}

#[test]
fn static_principal_session_never_bootstraps_another_listed_workspace(){
    use console_memory_v2::lane_onnx::artifact_sha256;
    let f=Fixture::new();
    let (initial,alternate,alt_id,alt_path);
    {
        let mut s=f.open();
        initial=s.publish_handover("alice",&f.abs,"synthetic initial").unwrap();
        alt_path=format!("{}/alternate",f.abs);
        let w=s.create_workspace("alice",&alt_path,"Alternative authorized workspace").unwrap();
        alt_id=w.display_id;
        alternate=s.publish_handover("alice",&alt_path,"synthetic alternative").unwrap();
        // Intentionally no native host-session or session-workspace binding yet.
    }
    let token="synthetic-static-scope-session-0000000001";
    let sup="synthetic-static-scope-supervisor-0000002";
    let reg=f.dir.path().join("static-principal.json");let ready=f.dir.path().join("static-ready");
    std::fs::write(&reg,json!({"schemaVersion":1,"principals":[
        {"id":"trusted-static","tokenSha256":artifact_sha256(token.as_bytes()),"member":"alice","workspace":f.workspace,
         "workspaceSelectors":[f.abs,alt_id,alt_path],"kind":"ordinary","allowWrite":true,"workspaceHost":"synthetic-host",
         "workspaceSession":"proof-fixed-initial-session"}
    ]}).to_string()).unwrap();
    let mut child=ChildGuard::new(cleaned(&mut Command::new(env!("CARGO_BIN_EXE_console-memory-v2-http")))
        .args(["--bind","127.0.0.1:0","--data-dir"]).arg(f.data()).arg("--anchor-dir").arg(f.anchor()).arg("--ready-file").arg(&ready)
        .env("UC_MEMORY_V2_PRINCIPALS_FILE",reg).env("UC_MEMORY_V2_SUPERVISOR_TOKEN",sup)
        .env_remove("UC_MEMORY_V2_SUPERVISOR_TOKEN_FILE").stdout(Stdio::null()).spawn().unwrap());
    let deadline=Instant::now()+Duration::from_secs(15);
    let addr=loop {assert!(Instant::now()<deadline);if let Ok(s)=std::fs::read_to_string(&ready){if let Some(a)=s.trim().strip_prefix("http://"){break a.to_string()}}
        assert!(child.child.try_wait().unwrap().is_none());std::thread::sleep(Duration::from_millis(20));};
    let authorization=format!("Bearer {token}");let a=[("Authorization",authorization.as_str())];
    let request=|tr:&str,scope:&str,id:&str|json!({"transitionId":tr,"purpose":"conversation","workspace":scope,"id":id,
        "capabilities":{"supportsAutoSessionSwitch":true,"supportsDirectBodyDelivery":true,"supportsDeliveryAck":true,"protocolTag":"synthetic","sourceIdentity":"synthetic"}});
    let begin="/v2/maintenance/handover_auto_begin";
    let read_binding=||send_http(&addr,"POST","/v2/maintenance/handover_session_get",&a,&json!({"purpose":"conversation"}).to_string());
    assert!(read_binding().json()["result"]["binding"].is_null());
    let alt=send_http(&addr,"POST",begin,&[a[0],("X-UC-Workspace",&alt_id)],&request("alternate-first",&alt_id,&alternate.display_id).to_string());
    assert_ne!(alt.status,200,"static initial session incorrectly bound to alternate WS: {}",alt.body);
    assert!(read_binding().json()["result"]["binding"].is_null());
    // Alternate workspace remains genuinely authorized for normal reads.
    assert_eq!(send_http(&addr,"GET","/v2/list",&[a[0],("X-UC-Workspace",&alt_id)],"").status,200);
    // A verified alias of the initial fixed scope retains static session context.
    use base64::Engine;
    let initial_alias=base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(f.abs.as_bytes());
    let ok=send_http(&addr,"POST",begin,&[a[0],("X-UC-Workspace-B64",&initial_alias)],&request("initial-via-path",&f.abs,&initial.display_id).to_string());
    assert_eq!(ok.status,200,"{}",ok.body);
    assert_eq!(ok.json()["result"]["transition"]["oldSessionId"],"proof-fixed-initial-session");
    assert_eq!(read_binding().json()["result"]["binding"]["sessionId"],"proof-fixed-initial-session");
}

#[test]
fn dedicated_profile_uses_operator_binding_without_chat_grant() {
    use console_memory_v2::lane_onnx::artifact_sha256;
    let f=Fixture::new();
    let control=f.dir.path().join("control");
    std::fs::create_dir(&control).unwrap();
    let registry=control.join("memory-v2-principals.json");
    let binding=f.dir.path().join("maintenance-auth.json");
    let ready=f.dir.path().join("ready-maint");
    let user="ordinary-synthetic-credential-000000001";
    let secret="operator-synthetic-credential-000000001";
    let sup="supervisor-synthetic-credential-000000001";
    std::fs::write(&registry,json!({"schemaVersion":1,"principals":[
        {"id":"daily","member":"alice","workspace":f.workspace,"kind":"ordinary","tokenSha256":artifact_sha256(user.as_bytes())}
    ]}).to_string()).unwrap();
    std::fs::write(&binding,json!({"agentId":"operator","token":secret}).to_string()).unwrap();
    {
        let mut s=f.open();
        for i in 0..12 {
            capture(&mut s,"alice",&f.workspace,&format!("session-{i}"),&format!("uid-{i}"),&format!("synthetic item {i}"),now());
        }
    }
    let mut child=ChildGuard::new(cleaned(&mut Command::new(env!("CARGO_BIN_EXE_console-memory-v2-http")))
        .args(["--bind","127.0.0.1:0","--data-dir"]).arg(f.data()).arg("--anchor-dir").arg(f.anchor()).arg("--ready-file").arg(&ready)
        .env("UC_MEMORY_V2_PRINCIPALS_FILE",registry).env("UC_MEMORY_V2_SUPERVISOR_TOKEN",sup)
        .env_remove("UC_MEMORY_V2_SUPERVISOR_TOKEN_FILE").stdout(Stdio::null()).spawn().unwrap());
    let deadline=Instant::now()+Duration::from_secs(15);
    let addr=loop{assert!(Instant::now()<deadline);if let Ok(s)=std::fs::read_to_string(&ready){if let Some(a)=s.trim().strip_prefix("http://"){break a.to_string()}}
        assert!(child.child.try_wait().unwrap().is_none());std::thread::sleep(Duration::from_millis(20));};
    let auth=format!("Bearer {secret}");
    let headers=[("Authorization",auth.as_str()),("X-UC-Member","operator")];
    let request=|op:&str,args:Value|send_http(&addr,"POST",&format!("/v2/maint-profile/maintenance_{op}"),&headers,&args.to_string());
    let ok=|op:&str,args:Value|{let r=request(op,args);assert_eq!(r.status,200,"{}",r.body);r.json()["result"].clone()};
    let route="/v2/maint-profile/maintenance_lease_acquire";
    for (who,t) in [("operator",user),("operator",sup),("alice",secret)]{
        assert_eq!(send_http(&addr,"POST",route,&[("Authorization",&format!("Bearer {t}")),("X-UC-Member",who)],"{}").status,403);
    }
    assert_ne!(send_http(&addr,"GET","/v2/list",&headers,"").status,200);
    assert_eq!(send_http(&addr,"POST","/v2/maint-profile/edit",&headers,"{}").status,404);
    ok("inspect",json!({"taskKind":"extract"}));
    let lease=ok("lease_acquire",json!({}));
    let lock=json!({"leaseId":lease["leaseId"],"fencingToken":lease["fencingToken"]});
    let mut batch=lock.clone();
    batch["member"]=json!("alice");batch["workspace"]=json!(f.workspace);batch["taskKind"]=json!("extract");
    let plan=ok("plan",batch.clone());
    let first=&plan["items"][0];
    assert_eq!(first["body"],"synthetic item 0");
    batch["batchId"]=json!("profile-synthetic-01");
    batch["decisionKind"]=json!("extract");
    batch["items"]=json!([{"id":first["id"],"itemVersion":first["itemVersion"]}]);
    batch["reason"]=json!("synthetic extraction");
    batch["evidenceRefs"]=json!([first["id"]]);
    assert_eq!(request("commit",batch.clone()).status,400);
    batch["outputs"]=json!([{"layer":"short_term","body":"profile result","sourceIds":[first["id"]]}]);
    let receipt=ok("commit",batch.clone());
    assert_eq!(receipt["newlyAppliedItems"],1);
    ok("lease_release",lock);
    assert_eq!(ok("commit",batch.clone())["outputIds"],receipt["outputIds"]);
    {
        let s=f.open();
        let (m,w):(String,String)=s.core().query_row("SELECT m.member,m.workspace FROM memory_layer_scope m JOIN content_objects o ON m.object_internal_id=o.internal_id WHERE o.body='profile result'",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert_eq!((m,w),("alice".into(),f.workspace.clone()));
        assert_eq!(s.core().query_row("SELECT COUNT(*) FROM lane2_maintainer_grants WHERE member='operator'",[],|r|r.get::<_,i64>(0)).unwrap(),1);
    }
    std::fs::remove_file(binding).unwrap();
    assert_eq!(request("inspect",json!({"taskKind":"extract"})).status,403);
}
