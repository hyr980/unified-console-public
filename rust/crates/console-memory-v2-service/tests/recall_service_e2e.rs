// SPDX-License-Identifier: GPL-3.0-only
//! Synthetic end-to-end tests starting isolated HTTP and MCP stdio processes.
use console_memory_v2::recall_ext::{CustomVector, RecallExt, RecallScope};
use console_memory_v2::*;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[derive(Clone)]
struct Obj {
    internal: i64,
    id: String,
    version: String,
}

struct Fixture {
    tmp: TempDir,
    st: Obj,
    lt: Obj,
    ep: Obj,
    pm: Obj,
    hidden: Vec<Obj>,
    tx: String,
    tx2: String,
    hidden_tx: String,
    topic: String,
    hidden_topic: String,
    event: String,
    hidden_event: String,
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn create(s: &mut MemoryStore, p: Prefix, body: &str, member: &str, ws: &str) -> Obj {
    let c = s
        .create_object_in_scope(p, body, member, ws, &WriteContext::default())
        .unwrap();
    let o = &c.objects[0];
    Obj {
        internal: o.internal_id,
        id: o.display_id.clone(),
        version: s
            .get_version(o.current_version_internal_id.unwrap())
            .unwrap()
            .unwrap()
            .display_id,
    }
}

impl Fixture {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let mut s = MemoryStore::open_with_anchor(
            tmp.path().join("data"),
            tmp.path().join("anchors"),
            Arc::new(SystemClock),
        )
        .unwrap();
        let st = create(
            &mut s,
            Prefix::St,
            "orchid synthetic short memory",
            "alice",
            "ws-alpha",
        );
        let lt = create(
            &mut s,
            Prefix::Lt,
            "orchid synthetic long memory",
            "alice",
            "ws-alpha",
        );
        let ep = create(
            &mut s,
            Prefix::Ep,
            "orchid synthetic episodic memory",
            "alice",
            "ws-alpha",
        );
        let pm = create(
            &mut s,
            Prefix::Pm,
            "Alice synthetic resident content",
            "alice",
            "ws-alpha",
        );
        s.set_heat(lt.internal, 100.0).unwrap();
        let hidden = vec![
            create(
                &mut s,
                Prefix::Ep,
                "orchid hiddenmembercontent",
                "bob",
                "ws-alpha",
            ),
            create(
                &mut s,
                Prefix::Ep,
                "orchid hiddenworkspacecontent",
                "alice",
                "ws-beta",
            ),
            create(
                &mut s,
                Prefix::Ep,
                "orchid hiddensharedcontent",
                "shared",
                "ws-alpha",
            ),
            create(
                &mut s,
                Prefix::Ep,
                "orchid hiddenunscopedcontent",
                "alice",
                "",
            ),
        ];
        // The fourth object is inserted as empty-workspace scope and must not leak.
        let t = now();
        let scope = RecallScope::new("alice", Some("ws-alpha"));
        s.set_recall_vector(
            &scope,
            lt.internal,
            &CustomVector {
                space: "synthetic-test-space".into(),
                values: vec![1.0, 0.0],
            },
        )
        .unwrap();

        use lane1_transcript_search::insert_synthetic_transcript_entry as tx;
        let (_, tx1) = tx(
            &mut s,
            "alice",
            "ws-alpha",
            "session-a",
            "user",
            "before orchidcontext",
            t - 3000,
            1,
        )
        .unwrap();
        let (conflict, _) = tx(
            &mut s,
            "alice",
            "ws-alpha",
            "session-a",
            "user",
            "conflictingtranscript",
            t - 2500,
            2,
        )
        .unwrap();
        let (_, tx2) = tx(
            &mut s,
            "alice",
            "ws-alpha",
            "session-a",
            "user",
            "orchid spoken testimony",
            t - 2000,
            3,
        )
        .unwrap();
        tx(
            &mut s,
            "shared",
            "ws-alpha",
            "session-a",
            "user",
            "orchid hidden shared transcript",
            t - 1000,
            4,
        )
        .unwrap();
        let (ht, hidden_tx) = tx(
            &mut s,
            "bob",
            "ws-alpha",
            "session-a",
            "user",
            "orchid hidden bob transcript",
            t - 500,
            5,
        )
        .unwrap();
        s.core().execute(
            "INSERT INTO offline_id_map (source_db,item_type,member,workspace,old_id,new_internal_id,new_display_id)
             VALUES ('synthetic','transcript','bob','ws-alpha','77',?1,'')",
            [conflict],
        ).unwrap();

        use lane1_topic_event::*;
        let parent = create_topic(&mut s, "botany", None, &[], "alice", t).unwrap();
        let topic = create_topic(
            &mut s,
            "flowers",
            Some(parent.topic_id),
            &["blooms"],
            "alice",
            t,
        )
        .unwrap();
        let hidden_topic =
            create_topic(&mut s, "hiddenbotopic", None, &["hiddenalias"], "bob", t).unwrap();
        assign_object_topics(&s, st.internal, &[topic.topic_id], t).unwrap();
        assign_object_topics(
            &s,
            hidden[0].internal,
            &[topic.topic_id, hidden_topic.topic_id],
            t,
        )
        .unwrap();
        let event = create_event_anchor(
            &mut s,
            "garden visit",
            "synthetic event",
            t,
            "ws-alpha",
            "alice",
            t,
        )
        .unwrap();
        let hidden_event = create_event_anchor(
            &mut s,
            "hiddenbobevent",
            "private event",
            t,
            "ws-alpha",
            "bob",
            t,
        )
        .unwrap();
        link_item_to_event(
            &s,
            event.event_id,
            "ST",
            st.internal,
            "alice",
            "ws-alpha",
            "private",
            t,
        )
        .unwrap();
        link_item_to_event(&s, event.event_id, "TX", ht, "bob", "ws-alpha", "shared", t).unwrap();
        link_item_to_event(
            &s,
            hidden_event.event_id,
            "LT",
            lt.internal,
            "alice",
            "ws-alpha",
            "private",
            t,
        )
        .unwrap();
        drop(s);
        Self {
            tmp,
            st,
            lt,
            ep,
            pm,
            hidden,
            tx: tx1,
            tx2,
            hidden_tx,
            topic: topic.display_id,
            hidden_topic: hidden_topic.display_id,
            event: event.display_id,
            hidden_event: hidden_event.display_id,
        }
    }
    fn data(&self) -> PathBuf {
        self.tmp.path().join("data")
    }
    fn anchors(&self) -> PathBuf {
        self.tmp.path().join("anchors")
    }

    fn command(&self, exe: &str, extra: &[&str]) -> Command {
        let mut c = Command::new(exe);
        c.arg("--data-dir")
            .arg(self.data())
            .arg("--anchor-dir")
            .arg(self.anchors())
            .args(["--member", "alice", "--workspace", "ws-alpha"])
            .args(extra)
            .env_remove("UC_MEMORY_V2_ANCHOR_DIR")
            .env_remove("UC_MEMORY_V2_DATA_DIR")
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        c
    }
    fn http(&self, extra: &[&str]) -> Http {
        let ready = self.tmp.path().join("ready.txt");
        let _ = std::fs::remove_file(&ready);
        let mut c = self.command(env!("CARGO_BIN_EXE_console-memory-v2-http"), extra);
        c.args(["--bind", "127.0.0.1:0", "--ready-file"])
            .arg(&ready);
        let mut p = Process(c.spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Ok(v) = std::fs::read_to_string(&ready) {
                if let Some(addr) = v.trim().strip_prefix("http://") {
                    assert!(addr.starts_with("127.0.0.1:"));
                    let port: u16 = addr.rsplit(':').next().unwrap().parse().unwrap();
                    assert!(![8787, 19395].contains(&port));
                    return Http {
                        addr: addr.to_string(),
                        _p: p,
                        auth: false,
                    };
                }
            }
            if let Some(status) = p.0.try_wait().unwrap() {
                panic!("HTTP process exited: {status}");
            }
            assert!(Instant::now() < deadline, "HTTP startup timeout");
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    fn mcp(&self, extra: &[&str]) -> Mcp {
        let mut c = self.command(env!("CARGO_BIN_EXE_console-memory-v2-mcp"), extra);
        c.stdin(Stdio::piped());
        let mut p = Process(c.spawn().unwrap());
        let input = p.0.stdin.take().unwrap();
        let output = BufReader::new(p.0.stdout.take().unwrap());
        Mcp {
            _p: p,
            input,
            output,
            seq: 0,
        }
    }
}

struct Http {
    addr: String,
    _p: Process,
    auth: bool,
}
impl Http {
    fn raw(
        &self,
        method: &str,
        path: &str,
        body: &str,
        extra: &[(&str, &str)],
    ) -> (u16, Value, HashMap<String, String>) {
        let mut stream = TcpStream::connect(&self.addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        let mut req=format!("{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",self.addr,body.len());
        if self.auth {
            req.push_str("Authorization: Bearer synthetic-token\r\n");
        }
        for (k, v) in extra {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        req.push_str(body);
        stream.write_all(req.as_bytes()).unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        let text = String::from_utf8(raw).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
        let headers: HashMap<String, String> = head
            .lines()
            .skip(1)
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_string()))
            .collect();
        let decoded = if headers
            .get("transfer-encoding")
            .map_or(false, |v| v.contains("chunked"))
        {
            let mut rest = body;
            let mut out = String::new();
            loop {
                let (n, tail) = rest.split_once("\r\n").unwrap();
                let n = usize::from_str_radix(n.trim(), 16).unwrap();
                if n == 0 {
                    break;
                }
                out.push_str(&tail[..n]);
                rest = &tail[n + 2..];
            }
            out
        } else {
            body.to_string()
        };
        let value = if decoded.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&decoded).unwrap_or_else(|e| panic!("{e}: {decoded}"))
        };
        (status, value, headers)
    }
    fn get(&self, path: &str) -> (u16, Value) {
        let (s, v, _) = self.raw("GET", path, "", &[]);
        (s, v)
    }
    fn post(&self, op: &str, v: Value) -> (u16, Value) {
        let path = if op.starts_with('/') {
            op.to_string()
        } else {
            format!("/v2/recall-api/{op}")
        };
        let (s, v, _) = self.raw("POST", &path, &v.to_string(), &[]);
        (s, v)
    }
    fn ok(&self, op: &str, v: Value) -> Value {
        let (s, v) = self.post(op, v);
        assert_eq!(s, 200, "POST {op}: {v}");
        v
    }
    fn get_ok(&self, path: &str) -> Value {
        let (s, v) = self.get(path);
        assert_eq!(s, 200, "GET {path}: {v}");
        v
    }
}

struct Mcp {
    _p: Process,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    seq: i64,
}
impl Mcp {
    fn send(&mut self, method: &str, params: Value) -> Value {
        self.seq += 1;
        let req = json!({"jsonrpc":"2.0","id":self.seq,"method":method,"params":params});
        writeln!(self.input, "{req}").unwrap();
        self.input.flush().unwrap();
        let mut line = String::new();
        assert!(self.output.read_line(&mut line).unwrap() > 0, "MCP closed");
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["id"], self.seq);
        v
    }
    fn call(&mut self, name: &str, args: Value) -> Value {
        self.send("tools/call", json!({"name":name,"arguments":args}))
    }
    fn ok(&mut self, name: &str, args: Value) -> Value {
        let v = self.call(name, args);
        assert_eq!(v["result"]["isError"], false, "MCP {name}: {v}");
        v["result"]["structuredContent"].clone()
    }
}

fn ids(v: &Value) -> Vec<String> {
    v["items"]
        .as_array()
        .unwrap_or_else(|| panic!("no items: {v}"))
        .iter()
        .map(|x| x["id"].as_str().unwrap().to_string())
        .collect()
}
fn no_hidden(f: &Fixture, v: &Value) {
    let text = v.to_string();
    for word in [
        "hiddenmembercontent",
        "hiddenworkspacecontent",
        "hiddensharedcontent",
        "hiddenunscopedcontent",
        "hiddenbotopic",
        "hiddenalias",
        "hiddenbobevent",
        "hidden shared transcript",
        "hidden bob transcript",
        "conflictingtranscript",
        "internal_id",
        "internalId",
        "object_internal_id",
    ] {
        assert!(!text.contains(word), "leaked {word}: {text}");
    }
    for h in &f.hidden {
        assert!(!text.contains(&h.id), "leaked hidden id: {text}");
    }
    assert!(
        !text.contains(&f.hidden_tx),
        "leaked hidden transcript: {text}"
    );
}

#[test]
fn http_recall_modules_return_scoped_synthetic_data() {
    let f = Fixture::new();
    let h = f.http(&[]);
    let routes = h.get_ok("/v2/recall-api");
    assert_eq!(routes["routes"].as_array().unwrap().len(), 7);

    let full = h.ok("full", json!({"query":"orchid","limit":8}));
    let got = ids(&full);
    for o in [&f.st, &f.lt, &f.ep] {
        assert!(got.contains(&o.id), "{full}");
    }
    assert!(got.contains(&f.tx2), "{full}");
    assert_eq!(full["vectorBackend"]["kind"], "lexical-keyword-fallback");
    no_hidden(&f, &full);

    let first = h.get_ok("/recall-api/full?query=orchid&sessionId=cooldown");
    assert!(!ids(&first).is_empty());
    let second = h.get_ok("/v2/recall-api/full?query=orchid&sessionId=cooldown");
    assert!(ids(&second).is_empty(), "{second}");
    let other = h.get_ok("/v2/recall-api/full?query=orchid&sessionId=another");
    assert_eq!(ids(&first), ids(&other));
    let noise = h.ok("full", json!({"query":"ok"}));
    assert_eq!(noise["skippedNoise"], true);

    let hidden_topic = h.ok("full", json!({"query":"hiddenbotopic hiddenbobevent"}));
    no_hidden(&f, &hidden_topic);
    assert!(ids(&hidden_topic).is_empty(), "{hidden_topic}");

    let ext = h.ok("extended", json!({"query":"orchid","includeCold":true}));
    assert!(!ids(&ext).is_empty());
    no_hidden(&f, &ext);
    let vector = h.ok(
        "extended",
        json!({"vector":{"space":"synthetic-test-space","values":[1.0,0.0]},"minSimilarity":0.5}),
    );
    assert!(ids(&vector).contains(&f.lt.id), "{vector}");
    assert_eq!(vector["mode"], "stored-custom-vector");
    no_hidden(&f, &vector);

    let tx = h.ok(
        "transcript",
        json!({"id":f.tx2,"contextWindow":3,"timeoutMs":2000}),
    );
    assert_eq!(ids(&tx), vec![f.tx2.clone()]);
    assert_eq!(tx["items"][0]["contextBefore"][0]["id"], f.tx);
    assert_eq!(tx["usedVectorSearch"], false);
    no_hidden(&f, &tx);
    let tx = h.get_ok("/v2/recall-api/transcript?query=orchid&speaker=user&timeoutMs=2000");
    assert_eq!(ids(&tx), vec![f.tx2.clone(), f.tx.clone()]);

    let resident = h.get_ok("/v2/recall-api/resident?personalSoftLimit=10");
    assert_eq!(resident["personalText"], "Alice synthetic resident content");
    assert_eq!(resident["personalBudget"]["status"], "over-limit");
    assert_eq!(resident["truncated"], false);
    assert_eq!(ids(&resident), vec![f.pm.id.clone()]);

    let topic = h.get_ok("/v2/recall-api/topic?name=blooms");
    assert_eq!(topic["topic"]["id"], f.topic);
    assert_eq!(ids(&topic), vec![f.st.id.clone()]);
    no_hidden(&f, &topic);
    let parent = h.get_ok("/v2/recall-api/topic?name=botany&includeDescendants=true");
    assert_eq!(ids(&parent), vec![f.st.id.clone()]);
    for path in [
        "/v2/recall-api/topic".to_string(),
        format!("/v2/recall-api/topic?memoryId={}", f.st.id),
        format!("/v2/recall-api/event?id={}", f.event),
        "/v2/recall-api/event".to_string(),
    ] {
        let v = h.get_ok(&path);
        assert!(!v["items"].as_array().unwrap().is_empty(), "{v}");
        no_hidden(&f, &v);
    }

    let vs = h.get_ok(&format!("/v2/recall-api/vector-status?id={}", f.lt.id));
    assert_eq!(vs["item"]["eligible"], true);
    assert_eq!(vs["serviceBackend"]["unified"], false);
    let vs = h.get_ok(&format!("/v2/recall-api/vector-status?id={}", f.st.id));
    assert_eq!(vs["item"]["eligible"], false);
    let vs = h.get_ok(&format!("/v2/recall-api/vector-status?id={}", f.tx));
    assert_eq!(vs["item"]["eligible"], false);

    for path in [
        format!("/v2/recall-api/topic?id={}", f.hidden_topic),
        "/v2/recall-api/topic?name=hiddenalias".to_string(),
        format!("/v2/recall-api/event?id={}", f.hidden_event),
        format!("/v2/recall-api/transcript?id={}", f.hidden_tx),
        format!("/v2/recall-api/vector-status?id={}", f.hidden[0].id),
    ] {
        assert_eq!(h.get(&path).0, 404, "{path}");
    }
    assert_eq!(
        h.post(
            "full",
            json!({"query":"orchid","record":true,"host":"h","sessionId":"s","turnId":"1"})
        )
        .0,
        403
    );
    assert_eq!(h.post("access", json!({"id":f.st.id})).0, 403);
    assert_eq!(
        h.post(
            "record",
            json!({"host":"h","sessionId":"s","turnId":"1","items":[]})
        )
        .0,
        403
    );
    assert_eq!(
        h.post("current", json!({"host":"h","sessionId":"s","turnId":"1"}))
            .0,
        403
    );
}

#[test]
fn http_snapshots_access_and_compatibility() {
    let f = Fixture::new();
    let h = f.http(&["--allow-write"]);
    let full = h.ok(
        "full",
        json!({
          "query":"orchid","record":true,"host":"synthetic-host","sessionId":"s1","turnId":"t1"
        }),
    );
    assert!(full["snapshot"]["recallId"].is_string(), "{full}");
    let rid = full["snapshot"]["recallId"].as_str().unwrap();
    let current = h.ok(
        "current",
        json!({"host":"synthetic-host","sessionId":"s1","recallId":rid}),
    );
    assert_eq!(ids(&current).len(), 3);
    no_hidden(&f, &current);

    let recorded = h.ok(
        "record",
        json!({
          "host":"synthetic-host","sessionId":"s1","turnId":"t2",
          "items":[{"id":f.st.id,"versionId":f.st.version},f.lt.id]
        }),
    );
    let rid = recorded["snapshot"]["recallId"]
        .as_str()
        .unwrap()
        .to_string();
    h.ok(
        "/v2/edit",
        json!({"id":f.st.id,"body":"edited orchid content"}),
    );
    let old = h.ok(
        "current",
        json!({"host":"synthetic-host","sessionId":"s1","recallId":rid,"items":[1]}),
    );
    assert_eq!(old["items"][0]["body"], "orchid synthetic short memory");
    assert_eq!(old["items"][0]["versionId"], f.st.version);
    assert_eq!(old["items"][0]["index"], 1);

    for args in [
        json!({"host":"other-host","sessionId":"s1","recallId":rid}),
        json!({"host":"synthetic-host","sessionId":"other","recallId":rid}),
        json!({"host":"synthetic-host","sessionId":"s1","turnId":"wrong","recallId":rid}),
    ] {
        assert_eq!(h.post("current", args).0, 404);
    }

    h.ok(
        "record",
        json!({"host":"synthetic-host","sessionId":"s1","turnId":"t2","items":[]}),
    );
    let empty = h.ok(
        "current",
        json!({"host":"synthetic-host","sessionId":"s1","turnId":"t2"}),
    );
    assert!(ids(&empty).is_empty());
    assert_eq!(
        h.post(
            "record",
            json!({"host":"h","sessionId":"s","turnId":"1","items":[f.hidden[0].id]})
        )
        .0,
        404
    );

    let access = h.ok("access", json!({"id":f.st.id,"sessionId":"s1"}));
    assert_eq!(access["item"]["id"], f.st.id);

    let promoted = h.ok("/v2/promote", json!({"id":f.st.id,"prefix":"LT"}));
    let new_id = promoted["item"]["id"].as_str().unwrap();
    let alias = h.get_ok(&format!("/v2/recall-api/vector-status?id={}", f.st.id));
    assert_eq!(alias["item"]["id"], new_id);

    // Existing compatibility routes retain their original behavior.
    assert_eq!(h.get_ok(&format!("/v2/get?id={}", f.st.id))["id"], new_id);
    assert_eq!(h.get_ok("/v2/recall?query=orchid")["ok"], true);
    assert_eq!(h.get("/v2/get?id=123").1["code"], "legacy-id-rejected");
    // The integrated maintenance namespace is available without changing recall routes.
    let maintenance = h.get_ok("/v2/maintenance");
    let operations = maintenance["result"]["operations"].as_array().unwrap();
    assert!(operations.iter().any(|o| o["name"] == "workspace_resolve"));
    assert!(!operations.iter().any(|o| o["name"] == "maintenance_grant"));
    assert_eq!(h.get("/v2/maintenance/not-a-supported-operation").0, 404);
    assert_eq!(h.get("/v2/recall-api/maintenance").0, 404);

    for path in ["/mcp", "/v2/mcp"] {
        let list = h.ok(path, json!({"jsonrpc":"2.0","id":90,"method":"tools/list"}));
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        for expected in ["memory_get", "memory_recall_current", "workspace_resolve"] {
            assert_eq!(
                names.iter().filter(|n| **n == expected).count(),
                1,
                "{path}: missing or duplicate {expected}: {names:?}"
            );
        }
        assert!(!names.contains(&"maintenance_grant"));
        let unique: std::collections::BTreeSet<_> = names.iter().collect();
        assert_eq!(unique.len(), names.len(), "{path}: duplicate MCP tools");
    }

    h.ok("/v2/remove", json!({"id":f.ep.id}));
    for op in ["full", "extended"] {
        let v = h.ok(op, json!({"query":"orchid"}));
        assert!(!ids(&v).contains(&f.ep.id), "{v}");
    }
}
#[test]
fn http_recall_validation_authentication_and_header_scope() {
    let f = Fixture::new();
    let mut h = f.http(&[
        "--allow-write",
        "--auth-token",
        "synthetic-token",
        "--allow-header-scope",
    ]);
    assert_eq!(h.get("/v2/recall-api/full?query=orchid").0, 401);
    assert_eq!(
        h.post(
            "/v2/mcp",
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})
        )
        .0,
        401
    );
    h.auth = true;

    for id in [json!(123), json!("123"), json!("tx:123")] {
        let (s, v) = h.post("vector-status", json!({"id":id}));
        assert_eq!(s, 405, "{v}");
        let (s, v) = h.post("transcript", json!({"id":id}));
        assert_eq!(s, 400, "{v}");
        assert_eq!(v["code"], "legacy-id-rejected");
    }
    assert_eq!(
        h.post(
            "record",
            json!({"host":"h","sessionId":"s","turnId":"1","items":[3]})
        )
        .1["code"],
        "legacy-id-rejected"
    );
    for args in [
        json!({"query":"orchid","workspace":"ws-beta"}),
        json!({"query":"orchid","member":"bob"}),
    ] {
        assert_eq!(h.post("full", args).0, 403);
    }
    for args in [
        json!({"query":"orchid","allowedWorkspaces":["ws-beta"]}),
        json!({"query":"orchid","limit":0}),
        json!({"query":"orchid","limit":9}),
        json!({"query":3}),
        json!({"query":"orchid","testTranscriptDelay":1}),
    ] {
        assert_eq!(h.post("full", args).0, 400);
    }
    for body in ["{", "[]", "{\"query\":\"a\",\"query\":\"b\"}"] {
        assert_eq!(h.raw("POST", "/v2/recall-api/full", body, &[]).0, 400);
    }
    assert_eq!(h.get("/v2/recall-api/full?query=a&query=b").0, 400);
    assert_eq!(h.get("/v2/recall-api/full?query=a&q=b").0, 400);
    assert_eq!(h.get("/v2/recall-api/full?query=%ZZ").0, 400);
    let (s, _, headers) = h.raw("DELETE", "/v2/recall-api/full", "", &[]);
    assert_eq!(s, 405);
    assert_eq!(headers.get("allow").map(String::as_str), Some("GET, POST"));

    let (s, bob, _) = h.raw(
        "POST",
        "/v2/recall-api/full",
        &json!({"query":"orchid"}).to_string(),
        &[("X-UC-Member", "bob")],
    );
    assert_eq!(s, 200);
    assert!(ids(&bob).contains(&f.hidden[0].id), "{bob}");
    assert!(!ids(&bob).contains(&f.st.id), "{bob}");

    let rpc = h.ok(
        "/v2/mcp",
        json!({"jsonrpc":"2.0","id":"http-1","method":"tools/call",
   "params":{"name":"memory_recall_topic","arguments":{"name":"flowers"}}}),
    );
    assert_eq!(rpc["id"], "http-1");
    assert_eq!(rpc["result"]["isError"], false, "{rpc}");
    assert_eq!(
        ids(&rpc["result"]["structuredContent"]),
        vec![f.st.id.clone()]
    );

    let (s,_,_)=h.raw("POST","/mcp",&json!({"jsonrpc":"2.0","method":"tools/call",
   "params":{"name":"memory_recall_record","arguments":{"host":"h","sessionId":"notify","turnId":"1","items":[]}}}).to_string(),&[]);
    assert_eq!(s, 204);
    assert_eq!(
        h.post(
            "current",
            json!({"host":"h","sessionId":"notify","turnId":"1"})
        )
        .0,
        404
    );
}

#[test]
fn mcp_stdio_registers_and_executes_all_recall_tools() {
    let f = Fixture::new();
    let mut m = f.mcp(&["--allow-write"]);
    let init = m.send("initialize", json!({}));
    assert_eq!(init["result"]["protocolVersion"], "2024-11-05");
    let list = m.send("tools/list", json!({}));
    let names: Vec<String> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    for n in [
        "memory_recall_full",
        "memory_recall_extended",
        "memory_recall_transcript",
        "memory_recall_resident",
        "memory_recall_topic",
        "memory_recall_event",
        "memory_recall_vector_status",
        "memory_recall_record",
        "memory_recall_current",
        "memory_recall_access",
        "memory_get",
        "recall",
        "transcript_search",
    ] {
        assert_eq!(
            names.iter().filter(|x| x.as_str() == n).count(),
            1,
            "{n}: {names:?}"
        );
    }
    let calls = vec![
        ("memory_recall_full", json!({"query":"orchid"})),
        ("memory_recall_extended", json!({"query":"orchid"})),
        (
            "memory_recall_transcript",
            json!({"query":"orchid","timeoutMs":2000}),
        ),
        ("memory_recall_resident", json!({})),
        ("memory_recall_topic", json!({"id":f.topic})),
        ("memory_recall_event", json!({"id":f.event})),
        ("memory_recall_vector_status", json!({"id":f.lt.id})),
    ];
    for (name, args) in calls {
        let v = m.ok(name, args);
        assert_eq!(v["ok"], true);
        no_hidden(&f, &v);
    }
    let r = m.ok(
        "memory_recall_record",
        json!({"host":"h","sessionId":"mcp","turnId":"1","items":[f.st.id]}),
    );
    let c = m.ok(
        "memory_recall_current",
        json!({"host":"h","sessionId":"mcp","turnId":"1","recallId":r["snapshot"]["recallId"]}),
    );
    assert_eq!(ids(&c), vec![f.st.id.clone()]);
    m.ok(
        "memory_recall_access",
        json!({"id":f.lt.id,"sessionId":"mcp"}),
    );

    let wrapped = m.ok(
        "memory_call",
        json!({"tool":"memory_recall_topic","args":{"name":"blooms"}}),
    );
    assert_eq!(ids(&wrapped), vec![f.st.id.clone()]);
    let legacy = m.call("memory_recall_transcript", json!({"id":9}));
    assert_eq!(legacy["result"]["isError"], true);
    assert_eq!(
        legacy["result"]["structuredContent"]["code"],
        "legacy-id-rejected"
    );
    let cross = m.call(
        "memory_recall_full",
        json!({"query":"orchid","workspace":"ws-beta"}),
    );
    assert_eq!(cross["result"]["structuredContent"]["code"], "forbidden");

    assert_eq!(m.ok("memory_get", json!({"id":f.st.id}))["id"], f.st.id);
    let old = m.call("memory_get", json!({"id":9}));
    assert_eq!(
        old["result"]["structuredContent"]["code"],
        "legacy-id-rejected"
    );
    assert_eq!(m.call("unknown_tool", json!({}))["error"]["code"], -32602);
    assert_eq!(
        m.call("memory_recall_full", json!([]))["error"]["code"],
        -32602
    );

    writeln!(m.input,"{}",json!({"jsonrpc":"2.0","method":"tools/call","params":{
   "name":"memory_recall_record","arguments":{"host":"h","sessionId":"notification","turnId":"1","items":[f.st.id]}
 }})).unwrap();
    m.input.flush().unwrap();
    m.send("ping", json!({}));
    let missing = m.call(
        "memory_recall_current",
        json!({"host":"h","sessionId":"notification","turnId":"1"}),
    );
    assert_eq!(missing["result"]["structuredContent"]["code"], "not-found");
    drop(m);

    // Persisted snapshot remains available to a new process.
    let mut read = f.mcp(&[]);
    let list = read.send("tools/list", json!({}));
    for t in list["result"]["tools"].as_array().unwrap() {
        assert_ne!(t["name"], "memory_recall_record");
        assert_ne!(t["name"], "memory_recall_current");
        assert_ne!(t["name"], "memory_recall_access");
    }
    let denied = read.call(
        "memory_recall_record",
        json!({"host":"h","sessionId":"mcp","turnId":"2","items":[]}),
    );
    assert_eq!(denied["result"]["structuredContent"]["code"], "forbidden");
    read.ok("memory_recall_resident", json!({}));
    drop(read);
    let mut again = f.mcp(&["--allow-write"]);
    let persisted = again.ok(
        "memory_recall_current",
        json!({"host":"h","sessionId":"mcp","turnId":"1"}),
    );
    assert_eq!(ids(&persisted), vec![f.st.id.clone()]);
}


#[test]
fn resident_includes_personal_and_shared_global_with_independent_budgets() {
    let tmp = TempDir::new().unwrap();
    let data = tmp.path().join("data");
    let anchors = tmp.path().join("anchors");
    let mut s = MemoryStore::open_with_anchor(&data, &anchors, Arc::new(SystemClock)).unwrap();
    let personal_current = create(&mut s, Prefix::Pm, "PERSONAL-CURRENT", "alice", "ws-alpha");
    let personal_global = create(&mut s, Prefix::Pm, "PERSONAL-GLOBAL", "alice", "");
    let personal_other_ws = create(&mut s, Prefix::Pm, "PERSONAL-OTHER-WS", "alice", "ws-beta");
    let bob_personal_global = create(&mut s, Prefix::Pm, "BOB-PRIVATE-GLOBAL", "bob", "");
    let bob_personal_current = create(&mut s, Prefix::Pm, "BOB-PRIVATE-CURRENT", "bob", "ws-alpha");
    let shared_current = create(&mut s, Prefix::Pm, "SHARED-CURRENT", "shared", "ws-alpha");
    let shared_global = create(&mut s, Prefix::Pm, "SHARED-GLOBAL", "shared", "");
    let shared_other_ws = create(&mut s, Prefix::Pm, "SHARED-OTHER-WS", "shared", "ws-beta");
    drop(s);

    let f = Fixture {
        tmp,
        st: personal_current.clone(),
        lt: personal_current.clone(),
        ep: personal_current.clone(),
        pm: personal_current.clone(),
        hidden: vec![],
        tx: String::new(),
        tx2: String::new(),
        hidden_tx: String::new(),
        topic: String::new(),
        hidden_topic: String::new(),
        event: String::new(),
        hidden_event: String::new(),
    };
    let _ = (
        &personal_other_ws,
        &bob_personal_global,
        &bob_personal_current,
        &shared_other_ws,
    );

    let mut h = f.http(&["--allow-header-scope"]);
    let alice = h.get_ok("/v2/recall-api/resident");
    let personal = alice["personalText"].as_str().unwrap_or("");
    let shared = alice["sharedText"].as_str().unwrap_or("");
    assert!(personal.contains("PERSONAL-CURRENT"), "{alice}");
    assert!(personal.contains("PERSONAL-GLOBAL"), "{alice}");
    assert!(!personal.contains("PERSONAL-OTHER-WS"), "{alice}");
    assert!(!personal.contains("BOB-PRIVATE"), "{alice}");
    assert!(!personal.contains("SHARED-"), "{alice}");
    assert!(shared.contains("SHARED-CURRENT"), "{alice}");
    assert!(shared.contains("SHARED-GLOBAL"), "{alice}");
    assert!(!shared.contains("SHARED-OTHER-WS"), "{alice}");
    assert!(!shared.contains("PERSONAL-"), "{alice}");
    assert!(!shared.contains("BOB-PRIVATE"), "{alice}");
    assert_eq!(alice["personalBudget"]["usedChars"], personal.chars().count());
    assert_eq!(alice["sharedBudget"]["usedChars"], shared.chars().count());
    assert_ne!(alice["personalBudget"]["usedChars"], alice["sharedBudget"]["usedChars"]);

    let (status, bob, _) = h.raw(
        "GET",
        "/v2/recall-api/resident",
        "",
        &[("X-UC-Member", "bob"), ("X-UC-Workspace", "ws-alpha")],
    );
    assert_eq!(status, 200, "{bob}");
    let bob_personal = bob["personalText"].as_str().unwrap_or("");
    let bob_shared = bob["sharedText"].as_str().unwrap_or("");
    assert!(bob_personal.contains("BOB-PRIVATE-GLOBAL"), "{bob}");
    assert!(bob_personal.contains("BOB-PRIVATE-CURRENT"), "{bob}");
    assert!(!bob_personal.contains("PERSONAL-"), "{bob}");
    assert!(!bob_personal.contains("SHARED-"), "{bob}");
    assert!(bob_shared.contains("SHARED-CURRENT"), "{bob}");
    assert!(bob_shared.contains("SHARED-GLOBAL"), "{bob}");
    assert!(!bob_shared.contains("BOB-PRIVATE"), "{bob}");
    assert!(!bob_shared.contains("PERSONAL-"), "{bob}");

    let denied = f.http(&["--auth-token", "synthetic-token"]);
    assert_eq!(denied.get("/v2/recall-api/resident").0, 401);

    let rpc = h.ok(
        "/v2/mcp",
        json!({"jsonrpc":"2.0","id":"resident-http","method":"tools/call",
          "params":{"name":"memory_recall_resident","arguments":{}}}),
    );
    let mcp_http = &rpc["result"]["structuredContent"];
    assert!(mcp_http["personalText"].as_str().unwrap_or("").contains("PERSONAL-GLOBAL"), "{rpc}");
    assert!(mcp_http["sharedText"].as_str().unwrap_or("").contains("SHARED-GLOBAL"), "{rpc}");

    let mut stdio = f.mcp(&[]);
    let via_stdio = stdio.ok("memory_recall_resident", json!({}));
    assert!(via_stdio["personalText"].as_str().unwrap_or("").contains("PERSONAL-GLOBAL"), "{via_stdio}");
    assert!(via_stdio["personalText"].as_str().unwrap_or("").contains("PERSONAL-CURRENT"), "{via_stdio}");
    assert!(via_stdio["sharedText"].as_str().unwrap_or("").contains("SHARED-GLOBAL"), "{via_stdio}");
    assert!(via_stdio["sharedText"].as_str().unwrap_or("").contains("SHARED-CURRENT"), "{via_stdio}");
    assert!(!via_stdio["personalText"].as_str().unwrap_or("").contains("SHARED-"), "{via_stdio}");
    assert!(!via_stdio["sharedText"].as_str().unwrap_or("").contains("PERSONAL-"), "{via_stdio}");
    assert!(!via_stdio["personalText"].as_str().unwrap_or("").contains("BOB-PRIVATE"), "{via_stdio}");
}
#[test]
fn legacy_shared_scope_fidelity_http_and_snapshots(){
    use console_memory_v2::recall_service_scope::register_legacy_shared_scope as mark;
    let f=Fixture::new();
    let mut s=MemoryStore::open_with_anchor(f.tmp.path().join("data"),f.tmp.path().join("anchors"),Arc::new(SystemClock)).unwrap();
    let wa=s.create_workspace("alice","C:/synthetic-shared-a","shared a").unwrap();
    let wb=s.create_workspace("alice","C:/synthetic-shared-b","shared b").unwrap();
    s.add_workspace_member("alice",wa.internal_id,"bob").unwrap();
    s.add_workspace_member("alice",wb.internal_id,"bob").unwrap();
    let a=create(&mut s,Prefix::St,"scopefixture workshared","shared",&wa.display_id);
    let b=create(&mut s,Prefix::St,"scopefixture blockedworkspace","shared",&wb.display_id);
    let g=create(&mut s,Prefix::St,"scopefixture globalshared","shared","");
    let e=create(&mut s,Prefix::Ep,"scopefixture private episode", "alice",&wa.display_id);
    let pseudo=create(&mut s,Prefix::Ep,"scopefixture pseudo shared episode", "shared",&wa.display_id);
    mark(&s,a.internal,&wa.display_id,"workspace","original writer","proof a").unwrap();
    mark(&s,b.internal,&wb.display_id,"workspace","","proof b").unwrap();
    mark(&s,g.internal,"","user-global","","proof g").unwrap();
    assert!(mark(&s,pseudo.internal,&wa.display_id,"workspace","","wrong").is_err());
    assert!(mark(&s,a.internal,&wa.display_id,"workspace","","changed proof").is_err());
    drop(s);
    let h=f.http(&["--allow-header-scope","--allow-write"]);
    let headers=[("X-UC-Member","bob"),("X-UC-Workspace",wa.display_id.as_str())];
    for x in [&a,&g] {
        let (code,v,_)=h.raw("GET",&format!("/v2/get?id={}",x.id),"",&headers);
        assert_eq!(code,200,"{v}");
        assert_eq!(v["member"],"shared");
        assert_ne!(v["ownerAgentId"],"bob");
    }
    for x in [&b,&e,&pseudo]{
        let (code,v,_)=h.raw("GET",&format!("/v2/get?id={}",x.id),"",&headers);
        assert_eq!(code,404,"{v}");
    }
    for endpoint in ["/v2/list?query=scopefixture","/v2/find?query=scopefixture","/v2/recall?query=scopefixture","/v2/recall-api/extended?query=scopefixture","/v2/recall-api/full?query=scopefixture"] {
        let(code,v,_)=h.raw("GET",endpoint,"",&headers);
        assert_eq!(code,200,"{endpoint} {v}");
        let got=ids(&v);
        assert!(got.contains(&a.id)&&got.contains(&g.id),"{endpoint} {v}");
        for x in [&b,&e,&pseudo]{assert!(!got.contains(&x.id),"{v}");}
    }
    let(code,v,_)=h.raw("POST","/v2/edit",&json!({"id":a.id,"body":"changed"}).to_string(),&headers);
    assert_eq!(code,403,"{v}");
    let(code,v,_)=h.raw("POST","/v2/recall-api/record",&json!({"host":"synth","sessionId":"scope","turnId":"one","items":[a.id,g.id]}).to_string(),&headers);
    assert_eq!(code,200,"{v}");
    let rid=v["snapshot"]["recallId"].as_str().unwrap();
    let(code,v,_)=h.raw("POST","/v2/recall-api/current",&json!({"host":"synth","sessionId":"scope","recallId":rid}).to_string(),&headers);
    assert_eq!(code,200,"{v}");
    assert_eq!(ids(&v).len(),2,"{v}");
    let outsider=[("X-UC-Member","outsider"),("X-UC-Workspace",wa.display_id.as_str())];
    let(code,_,_)=h.raw("GET",&format!("/v2/get?id={}",a.id),"",&outsider);
    assert_ne!(code,200);
    let independent=[("X-UC-Member","outsider"),("X-UC-Workspace","independent-unregistered")];
    let(code,v,_)=h.raw("GET",&format!("/v2/get?id={}",g.id),"",&independent);
    assert_eq!(code,200,"global shared requires no origin grant: {v}");
    let(code,_,_)=h.raw("GET",&format!("/v2/get?id={}",a.id),"",&independent);
    assert_ne!(code,200);
}
#[test]
fn member_global_memo_scope_http_owns_resident_and_query(){
    use console_memory_v2::recall_service_scope::{register_legacy_member_global_scope as mark,register_legacy_shared_scope as shared};
    let f=Fixture::new();
    let mut s=MemoryStore::open_with_anchor(f.tmp.path().join("data"),f.tmp.path().join("anchors"),Arc::new(SystemClock)).unwrap();
    let a=s.create_workspace("alice","C:/synthetic-memo-a","memo a").unwrap();
    let b=s.create_workspace("alice","C:/synthetic-memo-b","memo b").unwrap();
    s.add_workspace_member("alice",a.internal_id,"bob").unwrap();
    s.add_workspace_member("alice",b.internal_id,"bob").unwrap();
    let mine=create(&mut s,Prefix::Pm,"memofidelity alice-private","alice","");
    let other=create(&mut s,Prefix::Pm,"memofidelity bob-private","bob","");
    let global=create(&mut s,Prefix::Pm,"memofidelity shared-global","shared","");
    let unknown=create(&mut s,Prefix::Pm,"memofidelity unresolved","alice","");
    let st=create(&mut s,Prefix::St,"memofidelity st-hidden","alice","");
    let ep=create(&mut s,Prefix::Ep,"memofidelity ep-hidden","alice","");
    for x in [&mine,&other,&global,&unknown]{
        s.core().execute("INSERT INTO offline_id_map(source_db,item_type,old_id,new_internal_id,new_display_id) VALUES('synthetic-memos','memo',?1,?2,?1)",rusqlite::params![x.id,x.internal]).unwrap();
    }
    mark(&s,mine.internal,"alice","original writer","exact-user-bucket-private").unwrap();
    mark(&s,other.internal,"bob","","exact-agent-namespace").unwrap();
    shared(&s,global.internal,"","user-global","","exact-user-bucket-shared").unwrap();
    assert!(mark(&s,mine.internal,"bob","","wrong owner").is_err());
    assert!(mark(&s,st.internal,"alice","","wrong layer").is_err());
    assert!(mark(&s,ep.internal,"alice","","wrong layer").is_err());
    drop(s);
    let h=f.http(&["--allow-header-scope","--allow-write"]);
    for ws in [&a.display_id,&b.display_id] {
        for (member,own,hidden) in [("alice",&mine,&other),("bob",&other,&mine)] {
            let headers=[("X-UC-Member",member),("X-UC-Workspace",ws.as_str())];
            let(code,v,_)=h.raw("GET",&format!("/v2/get?id={}",own.id),"",&headers);
            assert_eq!(code,200,"{v}");
            assert_eq!(v["ownerAgentId"],member);
            assert_eq!(v["workspaceKey"],"");
            assert_eq!(v["sourceAuthor"],if member=="alice"{"original writer"}else{""});
            for x in [hidden,&unknown,&st,&ep]{
                let(code,v,_)=h.raw("GET",&format!("/v2/get?id={}",x.id),"",&headers);
                assert_eq!(code,404,"{v}");
            }
            let(code,v,_)=h.raw("GET","/v2/recall-api/resident","",&headers);
            assert_eq!(code,200,"{v}");
            let personal=v["personalText"].as_str().unwrap();
            let shared=v["sharedText"].as_str().unwrap();
            assert!(personal.contains(&format!("{member}-private"))&&!personal.contains("shared-global"),"{v}");
            assert!(!personal.contains("unresolved")&&!personal.contains("st-hidden")&&!personal.contains("ep-hidden"),"{v}");
            assert!(shared.contains("shared-global")&&!shared.contains("private"),"{v}");
            for endpoint in ["/v2/list?query=memofidelity","/v2/find?query=memofidelity","/v2/recall?query=memofidelity","/v2/recall-api/extended?query=memofidelity"]{
                let(code,v,_)=h.raw("GET",endpoint,"",&headers);
                assert_eq!(code,200,"{endpoint} {v}");
                let got=ids(&v);
                assert!(got.contains(&own.id)&&got.contains(&global.id),"{endpoint} {v}");
                for x in [hidden,&unknown,&st,&ep]{assert!(!got.contains(&x.id),"{endpoint} {v}")}
            }
        }
    }
    let outsider=[("X-UC-Member","outsider"),("X-UC-Workspace","independent")];
    let(code,_,_)=h.raw("GET",&format!("/v2/get?id={}",mine.id),"",&outsider);
    assert_ne!(code,200);
    let(code,v,_)=h.raw("GET",&format!("/v2/get?id={}",global.id),"",&outsider);
    assert_eq!(code,200,"{v}");
}

#[test]
fn http_shared_event_exact_grants_and_private_links() {
    use console_memory_v2::lane1_topic_event::*;
    let f=Fixture::new();
    let mut s=MemoryStore::open_with_anchor(f.data(),f.anchors(),Arc::new(SystemClock)).unwrap();
    let path=f.tmp.path().join("event-workspace");std::fs::create_dir_all(&path).unwrap();
    let ws=s.create_workspace("alice",path.to_str().unwrap(),"event workspace").unwrap();
    s.add_workspace_member("alice",ws.internal_id,"bob").unwrap();
    let t=now();let parent=create_event_anchor(&mut s,"synthetic parent","",t,&ws.display_id,"shared",t).unwrap();
    let event=create_event_anchor(&mut s,"synthetic child","",t,&ws.display_id,"shared",t).unwrap();
    register_legacy_shared_event_scope(&s,parent.event_id,"sealed synthetic evidence").unwrap();
    register_legacy_shared_event_scope(&s,event.event_id,"sealed synthetic evidence").unwrap();
    attach_event_parent(&s,event.event_id,parent.event_id,t,"synthetic legacy relation").unwrap();
    let ordinary=create(&mut s,Prefix::Lt,"shared through event","shared",&ws.display_id);
    console_memory_v2::recall_service_scope::register_legacy_shared_scope(&s,ordinary.internal,&ws.display_id,"workspace","alice","sealed synthetic evidence").unwrap();
    let private=create(&mut s,Prefix::Lt,"private through event","alice",&ws.display_id);
    link_item_to_event(&s,event.event_id,"LT",ordinary.internal,"shared",&ws.display_id,"shared",t).unwrap();
    link_item_to_event(&s,event.event_id,"LT",private.internal,"alice",&ws.display_id,"private",t).unwrap();
    drop(s);
    let h=f.http(&["--allow-header-scope"]);
    let route=format!("/v2/recall-api/event?id={}",event.display_id);
    let (status,bob,_)=h.raw("GET",&route,"",&[("X-UC-Member","bob"),("X-UC-Workspace",&ws.display_id)]);
    assert_eq!(status,200,"{bob}");assert_eq!(ids(&bob),vec![ordinary.id.clone()]);assert_eq!(bob["event"]["parentEventId"],parent.display_id);
    let (status,alice,_)=h.raw("GET",&route,"",&[("X-UC-Member","alice"),("X-UC-Workspace",&ws.display_id)]);
    assert_eq!(status,200,"{alice}");assert!(ids(&alice).contains(&private.id));assert!(ids(&alice).contains(&ordinary.id));
    let (status,_,_)=h.raw("GET",&route,"",&[("X-UC-Member","carol"),("X-UC-Workspace",&ws.display_id)]);assert_eq!(status,403);
    let (status,_,_)=h.raw("GET",&route,"",&[("X-UC-Member","bob"),("X-UC-Workspace","ws-alpha")]);assert_eq!(status,404);
}

#[test]
fn imported_pending_st_explicitly_readable_but_not_auto_recall_until_corrected(){
    let f=Fixture::new();
    let mut s=MemoryStore::open_with_anchor(f.tmp.path().join("data"),f.tmp.path().join("anchors"),Arc::new(SystemClock)).unwrap();
    let pending=create(&mut s,Prefix::St,"syntheticpending title. Old multi-sentence body.","alice","ws-alpha");
    let native=create(&mut s,Prefix::St,"syntheticpending native compliant sentence.","alice","ws-alpha");
    s.set_heat(pending.internal,0.21).unwrap();
    s.core().execute_batch("CREATE TABLE IF NOT EXISTS lane4_item_lifecycle_projection(
      target_internal_id INTEGER PRIMARY KEY,source_db TEXT NOT NULL,old_id TEXT NOT NULL,old_tier TEXT,old_event_kind TEXT,
      old_title TEXT NOT NULL,old_body TEXT,old_summary TEXT,new_layer TEXT NOT NULL,
      semantic_state TEXT NOT NULL CHECK(semantic_state IN ('pending_semantic_review','verified_corrected','not_applicable')),
      source_evidence_ref TEXT NOT NULL,correction_evidence_ref TEXT,content_revision INTEGER NOT NULL,version_internal_id INTEGER NOT NULL)").unwrap();
    let o=s.get_object(pending.internal).unwrap().unwrap();
    s.core().execute("INSERT INTO lane4_item_lifecycle_projection VALUES(?1,'synthetic','old1','lt','event','old title','old body',NULL,'short_term','pending_semantic_review','source proof',NULL,?2,?3)",
        rusqlite::params![pending.internal,o.content_revision,o.current_version_internal_id]).unwrap();
    drop(s);
    let h=f.http(&["--allow-write"]);
    let get=h.get_ok(&format!("/v2/get?id={}",pending.id));
    assert_eq!(get["pendingSemanticReview"],true);
    assert_eq!(get["body"],"syntheticpending title. Old multi-sentence body.");
    assert!((get["heat"].as_f64().unwrap()-0.21).abs()<0.01);
    for route in ["/v2/list?query=syntheticpending","/v2/find?query=syntheticpending"]{
       assert!(ids(&h.get_ok(route)).contains(&pending.id));
    }
    for route in ["/v2/recall?query=syntheticpending","/v2/recall-api/extended?query=syntheticpending","/v2/recall-api/full?query=syntheticpending"]{
        let values=h.get_ok(route);let got=ids(&values);
        assert!(!got.contains(&pending.id)&&got.contains(&native.id),"{route} {values}");
    }
    assert!(h.post("record",json!({"host":"synthetic","sessionId":"pending","turnId":"1","items":[pending.id]})).0>=400);
    assert!(h.post("/v2/promote",json!({"id":pending.id,"prefix":"LT"})).0>=400);
    // A normal edit is NOT an approved semantic correction. The old marker still blocks.
    h.ok("/v2/edit",json!({"id":pending.id,"body":"syntheticpending corrected single sentence."}));
    assert!(!ids(&h.get_ok("/v2/recall-api/full?query=syntheticpending")).contains(&pending.id));
    // Simulate the isolated migration-organizer's exact signed/evidenced acceptance.
    let s=MemoryStore::open_with_anchor(f.tmp.path().join("data"),f.tmp.path().join("anchors"),Arc::new(SystemClock)).unwrap();
    let o=s.get_object(pending.internal).unwrap().unwrap();
    s.core().execute("UPDATE lane4_item_lifecycle_projection SET semantic_state='verified_corrected',correction_evidence_ref='synthetic reviewed correction',content_revision=?1,version_internal_id=?2 WHERE target_internal_id=?3",
         rusqlite::params![o.content_revision,o.current_version_internal_id,pending.internal]).unwrap();
    drop(s);
    assert_eq!(h.get_ok(&format!("/v2/get?id={}",pending.id))["pendingSemanticReview"],false);
    for route in ["/v2/recall?query=syntheticpending","/v2/recall-api/extended?query=syntheticpending","/v2/recall-api/full?query=syntheticpending"]{
        assert!(ids(&h.get_ok(route)).contains(&pending.id),"{route}");
    }
    // Historical, noncompliant revision cannot be injected by manually pinning its old VR.
    assert!(h.post("record",json!({"host":"synthetic","sessionId":"pending","turnId":"2","items":[{"id":pending.id,"versionId":pending.version}]})).0>=400);
    assert_eq!(h.post("record",json!({"host":"synthetic","sessionId":"pending","turnId":"3","items":[pending.id]})).0,200);
    h.ok("/v2/edit",json!({"id":pending.id,"body":"syntheticpending different revision."}));
    assert_eq!(h.get_ok(&format!("/v2/get?id={}",pending.id))["pendingSemanticReview"],true);
    assert!(!ids(&h.get_ok("/v2/recall-api/full?query=syntheticpending")).contains(&pending.id));
}

#[test]
fn actual_native_history_http_and_mcp_scope_readonly_restore() {
    let f=Fixture::new();let mut s=MemoryStore::open_with_anchor(f.data(),f.anchors(),Arc::new(SystemClock)).unwrap();
    let p=f.tmp.path().join("history-project");let q=f.tmp.path().join("forbidden-project");std::fs::create_dir_all(&p).unwrap();std::fs::create_dir_all(&q).unwrap();
    let ws=s.create_workspace("alice",p.to_str().unwrap(),"history project").unwrap();s.add_workspace_member("alice",ws.internal_id,"bob").unwrap();let other=s.create_workspace("carol",q.to_str().unwrap(),"other project").unwrap();
    let t=now();let mut native=|old:&str,member:&str,workspace:&str,body:&str,previous:&str|->(String,String,String,i64){
        let m=s.import_synthetic_object(&SyntheticObjectMigrationInput{source_db:"synthetic-native-history".into(),item_type:"PM".into(),member:member.into(),workspace:workspace.into(),old_id:old.into(),prefix:Prefix::Pm,body:body.into(),event_time_ms:None,sort_times:SortTimeInputs::default(),provenance_kind:"synthetic".into(),provenance_ref:old.into(),provenance_detail:None,payload_kind:PayloadExclusionKind::Allowed}).unwrap();
        s.register_layer_scope(m.new_internal_id,member,workspace).unwrap();if member=="shared" {console_memory_v2::recall_service_scope::register_legacy_shared_scope(&s,m.new_internal_id,workspace,if workspace.is_empty(){"user-global"}else{"workspace"},"alice","synthetic verified shared source").unwrap();}else{console_memory_v2::recall_service_scope::register_legacy_member_global_scope(&s,m.new_internal_id,member,"alice","synthetic verified global PM scope").unwrap();}
        s.project_verified_native_history(m.new_internal_id,"synthetic-native-history",old,2,"synthetic exact native history",&[VerifiedHistoryRow{source_row_id:1,version_no:1,body:previous.into(),archive_time_ms:t-10000,exact_source_json:"{\"synthetic\":true}".into()}]).unwrap();
        let versions=s.list_versions(m.new_internal_id).unwrap();let o=s.get_object(m.new_internal_id).unwrap().unwrap();assert_eq!(o.body.as_deref(),Some(body));assert_eq!(o.current_version_internal_id,Some(versions[1].internal_id));(m.new_display_id,versions[0].display_id.clone(),versions[1].display_id.clone(),o.content_revision)
    };
    let (pm,old_vr,prior_vr,rev)=native("1","alice","","CURRENT_MEMBER_PM","OLD_MEMBER_PM");
    let (shared,shared_vr,_,_)=native("2","shared","","CURRENT_SHARED_PM","OLD_SHARED_PM");
    let (workspace_shared,workspace_vr,_,_)=native("3","shared",&ws.display_id,"CURRENT_WORKSPACE_PM","OLD_WORKSPACE_PM");
    let ep=create(&mut s,Prefix::Ep,"private episode", "alice",&ws.display_id);
    drop(s);
    let history=|id:&str|format!("/v2/items/{id}/history");let restore=|id:&str|format!("/v2/items/{id}/history/restore");
    let headers=[("X-UC-Member","alice"),("X-UC-Workspace",ws.display_id.as_str())];let bob=[("X-UC-Member","bob"),("X-UC-Workspace",ws.display_id.as_str())];let fallback=[("X-UC-Member","alice"),("X-UC-Workspace","unregistered-opaque")];let forbidden_ws=[("X-UC-Member","alice"),("X-UC-Workspace",other.display_id.as_str())];
    let h=f.http(&["--allow-header-scope","--allow-write"]);
    let (status,listed,_)=h.raw("GET",&history(&pm),"",&headers);assert_eq!(status,200,"{listed}");assert_eq!(listed["items"][0]["id"],old_vr);assert_eq!(listed["items"][0]["version"],1);assert_eq!(listed["items"][0]["current"],false);assert_eq!(listed["items"][0]["historicalImported"],true);assert_eq!(listed["items"][0]["archivedAt"],t-10000);assert_eq!(listed["items"][1]["current"],true);
    let (status,read,_)=h.raw("GET",&format!("/v2/get?id={old_vr}"),"",&headers);assert_eq!(status,200,"{read}");assert_eq!(read["body"],"OLD_MEMBER_PM");assert_eq!(read["current"],false);
    let (status,daily,_)=h.raw("GET","/v2/recall-api/full?query=OLD_MEMBER_PM","",&headers);assert_eq!(status,200,"{daily}");assert!(!daily["items"].as_array().unwrap().iter().any(|v|v["body"].as_str()==Some("OLD_MEMBER_PM")),"historical VR leaked into daily recall");
    let (status,_,_)=h.raw("POST",&restore(&pm),&json!({"historyId":old_vr}).to_string(),&headers);assert_eq!(status,403); // normal write without PM authority
    drop(h);let h=f.http(&["--allow-header-scope","--allow-permanent"]);
    for route in [history(&pm),format!("/v2/get?id={old_vr}"),history(&ep.id)]{assert_eq!(h.raw("GET",&route,"",&bob).0,404,"{route}");}
    assert_eq!(h.raw("GET",&history(&pm),"",&forbidden_ws).0,403);assert_eq!(h.raw("GET",&history(&pm),"",&fallback).0,200);assert_eq!(h.raw("GET",&history(&workspace_shared),"",&fallback).0,404);
    for (id,vr) in [(&shared,&shared_vr),(&workspace_shared,&workspace_vr)]{assert_eq!(h.raw("GET",&history(id),"",&bob).0,200);assert_eq!(h.raw("GET",&format!("/v2/get?id={vr}"),"",&bob).0,200);assert_eq!(h.raw("POST",&restore(id),&json!({"historyId":vr}).to_string(),&bob).0,403);}
    assert_eq!(h.raw("POST",&restore(&pm),&json!({"historyId":old_vr}).to_string(),&fallback).0,403);
    assert_eq!(h.raw("POST",&restore(&pm),&json!({"historyId":shared_vr}).to_string(),&headers).0,404);
    assert_eq!(h.raw("POST",&restore(&pm),&json!({"historyId":old_vr,"expectedRevision":rev+100}).to_string(),&headers).0,409);
    let (status,restored,_)=h.raw("POST",&restore(&pm),&json!({"historyId":old_vr,"expectedRevision":rev,"expectedVersion":2}).to_string(),&headers);assert_eq!(status,200,"{restored}");assert_eq!(restored["item"]["body"],"OLD_MEMBER_PM");assert_eq!(restored["item"]["version"],3);assert_ne!(restored["versionId"],old_vr);drop(h);
    let mut m=f.mcp(&["--member","alice","--workspace",ws.display_id.as_str(),"--allow-permanent"]);m.send("initialize",json!({}));let list=m.ok("memory_history",json!({"id":pm}));assert_eq!(list["items"].as_array().unwrap().len(),3);assert_eq!(list["items"][0]["current"],false);assert_eq!(list["items"][2]["current"],true);let vr=m.ok("memory_get",json!({"id":prior_vr}));assert_eq!(vr["body"],"CURRENT_MEMBER_PM");assert_eq!(vr["current"],false);let result=m.ok("memory_restore",json!({"id":pm,"historyId":prior_vr,"expectedVersion":3}));assert_eq!(result["item"]["version"],4);assert_eq!(result["item"]["body"],"CURRENT_MEMBER_PM");let denied=m.call("memory_restore",json!({"id":shared,"historyId":shared_vr}));assert_eq!(denied["result"]["isError"],true,"{denied}");drop(m);
    let mut b=f.mcp(&["--member","bob","--workspace",ws.display_id.as_str(),"--allow-permanent"]);b.send("initialize",json!({}));assert_eq!(b.call("memory_get",json!({"id":old_vr}))["result"]["isError"],true);assert_eq!(b.ok("memory_get",json!({"id":shared_vr}))["body"],"OLD_SHARED_PM");
}


#[test]
fn actual_legacy_lineage_http_mcp_both_endpoints_and_archival_opt_in(){
 use console_memory_v2::lane4_legacy_migration::{migrate_legacy_sqlite,MigrationPolicy,VerifiedLegacyWorkspaceBinding};
 let f=Fixture::new();let mut s=MemoryStore::open_with_anchor(f.data(),f.anchors(),Arc::new(SystemClock)).unwrap();
 let pa=f.tmp.path().join("lineage-a");let pb=f.tmp.path().join("lineage-b");std::fs::create_dir_all(&pa).unwrap();std::fs::create_dir_all(&pb).unwrap();let a=s.create_workspace("alice",pa.to_str().unwrap(),"lineage A").unwrap();s.add_workspace_member("alice",a.internal_id,"bob").unwrap();let b=s.create_workspace("carol",pb.to_str().unwrap(),"lineage B").unwrap();
 let src=f.tmp.path().join("synthetic-lineage.sqlite");let c=rusqlite::Connection::open(&src).unwrap();c.execute_batch("CREATE TABLE items(id INTEGER PRIMARY KEY,rel TEXT NOT NULL,title TEXT NOT NULL,category TEXT NOT NULL,mtime TEXT,summary TEXT,body TEXT,status TEXT NOT NULL DEFAULT 'active',version INTEGER NOT NULL DEFAULT 1,file_mtime INTEGER,indexed_at INTEGER,workspace_key TEXT,agent_key TEXT,domain TEXT,tier TEXT,inject_kind TEXT,event_at INTEGER,track TEXT,scope TEXT,author_id TEXT,author_name TEXT);CREATE TABLE links(src INTEGER NOT NULL,dst INTEGER NOT NULL,kind TEXT NOT NULL,created_at INTEGER,PRIMARY KEY(src,dst,kind));INSERT INTO items(id,rel,title,category,body,status,indexed_at,workspace_key,agent_key,track,scope) VALUES(1,'1','one','rule','lineage source','active',1790000000000,'old-a','alice','agent','workspace'),(2,'2','two','rule','archive lineage','superseded',1790000000000,'old-a','alice','agent','workspace'),(3,'3','three','rule','active lineage','active',1790000000000,'old-a','alice','agent','workspace'),(4,'4','four','rule','private Bob lineage','active',1790000000000,'old-a','bob','agent','workspace'),(5,'5','five','rule','foreign workspace lineage','active',1790000000000,'old-b','carol','agent','workspace');INSERT INTO links VALUES(1,2,'merged_into',1790000000000),(1,3,'same_incident',1790000000001),(3,1,'corrects',1790000000002),(1,4,'same_cluster',1790000000003),(1,5,'abstract_of',1790000000004),(1,99,'same_cluster',1790000000005),(1,3,'same_cluster',1790000000006),(1,3,'abstract_of',1790000000007);").unwrap();drop(c);
 let mut policy=MigrationPolicy{source_db_label:"synthetic-old-lineage".into(),migration_now_ms:now(),..Default::default()};for (legacy,w) in [("old-a",&a),("old-b",&b)]{policy.verified_workspace_bindings.insert((policy.source_db_label.clone(),legacy.into()),VerifiedLegacyWorkspaceBinding{workspace_internal_id:w.internal_id,abs_path:w.abs_path.clone(),evidence_ref:"synthetic exact workspace".into()});}migrate_legacy_sqlite(&mut s,&src,&policy).unwrap();
 let get=|old:&str|->String{s.core().query_row("SELECT new_display_id FROM lane4_migration_dispositions WHERE source_db='synthetic-old-lineage' AND source_table='items' AND old_id=?1 AND active=1",[old],|r|r.get(0)).unwrap()};let source=get("1");let archive=get("2");let active=get("3");let hidden=get("4");let other=get("5");drop(s);
 let route=|id:&str|format!("/v2/items/{id}/lineage");let headers=[("X-UC-Member","alice"),("X-UC-Workspace",a.display_id.as_str())];let bob=[("X-UC-Member","bob"),("X-UC-Workspace",a.display_id.as_str())];let h=f.http(&["--allow-header-scope"]);
 let (status,ordinary,_)=h.raw("GET",&route(&source),"",&headers);assert_eq!(status,200,"{ordinary}");assert_eq!(ordinary["items"].as_array().unwrap().len(),4,"{ordinary}");assert!(ordinary["items"].as_array().unwrap().iter().any(|x|x["sourceId"]==source&&x["targetId"]==active&&x["kind"]=="same_incident"));assert!(ordinary["items"].as_array().unwrap().iter().any(|x|x["sourceId"]==active&&x["targetId"]==source&&x["kind"]=="corrects"));
 let (status,all,_)=h.raw("GET",&format!("{}?includeArchived=true",route(&source)),"",&headers);assert_eq!(status,200,"{all}");assert_eq!(all["items"].as_array().unwrap().len(),5,"{all}");assert!(all["items"].as_array().unwrap().iter().any(|x|x["sourceId"]==source&&x["targetId"]==archive&&x["kind"]=="merged_into"&&x["targetArchived"]==true));assert!(all["items"].as_array().unwrap().iter().any(|x|x["kind"]=="same_cluster"));assert!(all["items"].as_array().unwrap().iter().any(|x|x["kind"]=="abstract_of"));assert!(!all.to_string().contains(&hidden));assert!(!all.to_string().contains(&other));assert!(!all.to_string().contains("missing_endpoint"));assert_eq!(h.raw("GET",&route(&archive),"",&headers).0,404);assert_eq!(h.raw("GET",&format!("{}?includeArchived=true",route(&archive)),"",&headers).0,200);assert_eq!(h.raw("GET",&route(&source),"",&bob).0,404);assert_eq!(h.raw("GET","/v2/items/1/lineage","",&headers).0,400);drop(h);
 let mut m=f.mcp(&["--member","alice","--workspace",a.display_id.as_str()]);m.send("initialize",json!({}));let v=m.ok("memory_lineage",json!({"id":source,"includeArchived":true}));assert_eq!(v["items"].as_array().unwrap().len(),5);assert_eq!(m.call("memory_lineage",json!({"id":1}))["result"]["isError"],true);drop(m);
 let mut bob_mcp=f.mcp(&["--member","bob","--workspace",a.display_id.as_str()]);bob_mcp.send("initialize",json!({}));assert_eq!(bob_mcp.call("memory_lineage",json!({"id":source,"includeArchived":true}))["result"]["isError"],true);drop(bob_mcp);
 // Corrupt a ledger new ID toward another visible object; exact disposition/ID mapping must suppress the edge, not guess.
 let c=rusqlite::Connection::open(f.data().join("core.db")).unwrap();c.execute("UPDATE lane4_migration_links SET dst_new_display_id=?1 WHERE source_db='synthetic-old-lineage' AND src_old_id='1' AND dst_old_id='3' AND rel_kind='same_incident'",[&archive]).unwrap();drop(c);
 let h=f.http(&["--allow-header-scope"]);let (status,v,_)=h.raw("GET",&format!("{}?includeArchived=true",route(&source)),"",&headers);assert_eq!(status,200,"{v}");assert_eq!(v["items"].as_array().unwrap().len(),4);assert!(!v["items"].as_array().unwrap().iter().any(|x|x["kind"]=="same_incident"));
}

#[test]
fn actual_legacy_transcript_lineage_requires_exact_proof_and_private_tx_visibility(){
    use console_memory_v2::lane4_legacy_migration::{migrate_legacy_sqlite,MigrationPolicy,VerifiedLegacyWorkspaceBinding,VerifiedLegacyTxOrigin};
    let f=Fixture::new();let mut s=MemoryStore::open_with_anchor(f.data(),f.anchors(),Arc::new(SystemClock)).unwrap();
    let pa=f.tmp.path().join("tx-lineage-a");let pb=f.tmp.path().join("tx-lineage-b");
    std::fs::create_dir_all(&pa).unwrap();std::fs::create_dir_all(&pb).unwrap();
    let a=s.create_workspace("alice",pa.to_str().unwrap(),"TX A").unwrap();
    s.add_workspace_member("alice",a.internal_id,"bob").unwrap();
    let b=s.create_workspace("carol",pb.to_str().unwrap(),"TX B").unwrap();
    let src=f.tmp.path().join("synthetic-tx-lineage.sqlite");let c=rusqlite::Connection::open(&src).unwrap();
    c.execute_batch("CREATE TABLE items(id INTEGER PRIMARY KEY,rel TEXT NOT NULL,title TEXT NOT NULL,category TEXT NOT NULL,mtime TEXT,summary TEXT,body TEXT,status TEXT NOT NULL DEFAULT 'active',version INTEGER NOT NULL DEFAULT 1,file_mtime INTEGER,indexed_at INTEGER NOT NULL,workspace_key TEXT,agent_key TEXT,domain TEXT,tier TEXT,inject_kind TEXT,event_at INTEGER,track TEXT,scope TEXT,author_id TEXT,author_name TEXT);
      CREATE TABLE transcript_sessions(session_key TEXT PRIMARY KEY,host TEXT NOT NULL,agent_id TEXT NOT NULL,session_id TEXT NOT NULL,workspace_key TEXT,msg_count INTEGER,created_at INTEGER,updated_at INTEGER);
      CREATE TABLE transcript_messages(id INTEGER PRIMARY KEY,session_key TEXT NOT NULL,host TEXT NOT NULL,agent_id TEXT NOT NULL,session_id TEXT NOT NULL,workspace_key TEXT,msg_seq INTEGER,msg_uid TEXT,role TEXT,body TEXT,body_sha256 TEXT,ts_ms INTEGER,status TEXT,ingested_at INTEGER);
      CREATE TABLE transcript_refs(item_id INTEGER NOT NULL,tx_id INTEGER NOT NULL,session_key TEXT NOT NULL,msg_uid TEXT NOT NULL,role TEXT NOT NULL,stance TEXT NOT NULL,excerpt TEXT,event_ts_ms INTEGER,created_at INTEGER,PRIMARY KEY(item_id,tx_id));").unwrap();
    c.execute("INSERT INTO items(id,rel,title,category,body,status,indexed_at,workspace_key,agent_key,track,scope,author_id) VALUES(1,'item/1','shared item','rule','visible shared source','active',1797970087252,?1,'','agent','workspace','original-writer')",[&a.display_id]).unwrap();
    c.execute("INSERT INTO items(id,rel,title,category,body,status,indexed_at,workspace_key,agent_key,track,scope,author_id) VALUES(2,'item/2','archived item','rule','archived shared source','superseded',1797970087252,?1,'','agent','workspace','original-writer')",[&a.display_id]).unwrap();
    let mut policy=MigrationPolicy{source_db_label:"synthetic-tx-lineage".into(),migration_now_ms:now(),
        shared_scope_evidence_ref:Some("synthetic exact old item visibility".into()),..Default::default()};
    for w in [&a,&b]{policy.verified_workspace_bindings.insert((policy.source_db_label.clone(),w.display_id.clone()),
       VerifiedLegacyWorkspaceBinding{workspace_internal_id:w.internal_id,abs_path:w.abs_path.clone(),evidence_ref:"synthetic exact scope binding".into()});}
    let t=1797970087252i64;
    for (old,member,ws,origin,verified,status,stance,wrong_ref,explicit_version) in [
        (101,"alice",&a.display_id,UtteranceOrigin::ActualSpeech,true,"active","decision",false,true),
        (102,"bob",&a.display_id,UtteranceOrigin::ActualSpeech,true,"active","fact",false,true),
        (103,"alice",&a.display_id,UtteranceOrigin::UnknownPurpose,false,"active","fact",false,false),
        (104,"alice",&a.display_id,UtteranceOrigin::MachineInjection,true,"active","intent",false,true),
        (105,"alice",&a.display_id,UtteranceOrigin::ActualSpeech,true,"superseded","correction",false,true),
        (106,"alice",&a.display_id,UtteranceOrigin::ActualSpeech,true,"active","proposal",true,true),
        (107,"carol",&b.display_id,UtteranceOrigin::ActualSpeech,true,"active","fact",false,true),
        (108,"alice",&a.display_id,UtteranceOrigin::ExplicitSource,true,"active","correction",false,false),
        (109,"alice",&a.display_id,UtteranceOrigin::ActualSpeech,true,"active","unapproved-stance",false,true)
    ] {
        let session=format!("old-session-{old}");let host_session=format!("native-session-{old}");let uid=format!("synthetic-old-uid-{old}");
        let body=format!("PROTECTED-SYNTHETIC-RAW-BODY-{old}");let hash=console_memory_v2::lane_onnx::artifact_sha256(body.as_bytes());
        c.execute("INSERT INTO transcript_sessions VALUES(?1,'synthetic-host',?2,?3,?4,1,?5,?5)",rusqlite::params![session,member,host_session,ws,t]).unwrap();
        c.execute("INSERT INTO transcript_messages VALUES(?1,?2,'synthetic-host',?3,?4,?5,1,?6,'user',?7,?8,?9,?10,?9)",
                  rusqlite::params![old,session,member,host_session,ws,uid,body,hash,t+old,status]).unwrap();
        let ref_session=if wrong_ref{"wrong-old-session"}else{&session};
        c.execute("INSERT INTO transcript_refs VALUES(1,?1,?2,?3,'user',?4,'NEVER-EXPOSE-EXCERPT',?5,?5)",rusqlite::params![old,ref_session,uid,stance,t+old]).unwrap();
        if old==101 {c.execute("INSERT INTO transcript_refs VALUES(2,?1,?2,?3,'user','decision','NEVER-EXPOSE-EXCERPT',?4,?4)",rusqlite::params![old,session,uid,t+old]).unwrap();}
        if verified {
            policy.verified_tx_origins.insert((policy.source_db_label.clone(),old.to_string()),VerifiedLegacyTxOrigin{
                source_uid:uid,body_sha256:hash,origin,evidence_ref:"synthetic exact source proof".into(),
                host_source_version:explicit_version.then(||format!("actual-version-{old}")),source_offset:Some(old*2),raw_only:true});
        }
    }
    drop(c);migrate_legacy_sqlite(&mut s,&src,&policy).unwrap();
    let get=|table:&str,old:i64|->(i64,String){s.core().query_row("SELECT new_internal_id,new_display_id FROM lane4_migration_dispositions WHERE source_db='synthetic-tx-lineage' AND source_table=?1 AND old_id=?2 AND active=1",rusqlite::params![table,old.to_string()],|r|Ok((r.get(0)?,r.get(1)?))).unwrap()};
    let source=get("items",1);let archive=get("items",2);let tx:Vec<_>=(101..=109).map(|i|get("transcript_messages",i)).collect();
    let before:i64=s.core().query_row("SELECT count(*) FROM lane2_memory_transcript_refs WHERE memory_internal_id IN (?1,?2)",rusqlite::params![source.0,archive.0],|r|r.get(0)).unwrap();
    assert_eq!(before,0,"shared→private references must never be materialized as maintenance bindings");
    let fcount:i64=s.core().query_row("SELECT count(*) FROM lane4_relation_projection p JOIN lane4_migration_links l ON l.id=p.link_id WHERE l.source_table='transcript_refs' AND p.state='gap'",[],|r|r.get(0)).unwrap();
    assert!(fcount>=9);drop(s);
    let route=|id:&str|format!("/v2/items/{id}/lineage?includeArchived=true");
    let alice=[("X-UC-Member","alice"),("X-UC-Workspace",a.display_id.as_str())];
    let bob=[("X-UC-Member","bob"),("X-UC-Workspace",a.display_id.as_str())];
    let carol=[("X-UC-Member","carol"),("X-UC-Workspace",b.display_id.as_str())];
    let h=f.http(&["--allow-header-scope"]);
    let(code,v,_)=h.raw("GET",&route(&source.1),"",&alice);assert_eq!(code,200,"{v}");
    let edges=v["items"].as_array().unwrap();assert_eq!(edges.len(),2,"{v}");
    assert!(edges.iter().any(|e|e["kind"]=="transcript_ref"&&e["stance"]=="decision"&&e["targetId"]==tx[0].1));
    assert!(edges.iter().any(|e|e["stance"]=="correction"&&e["targetId"]==tx[7].1));
    for hidden in [1usize,2,3,4,5,6,8]{assert!(!v.to_string().contains(&tx[hidden].1),"{v}");}
    for secret in ["PROTECTED-SYNTHETIC-RAW-BODY","NEVER-EXPOSE-EXCERPT","synthetic-old-uid","old-session","actual-version","synthetic-tx-lineage"]{assert!(!v.to_string().contains(secret),"{v}")}
    let(code,v,_)=h.raw("GET",&route(&source.1),"",&bob);assert_eq!(code,200,"{v}");
    assert_eq!(v["items"].as_array().unwrap().len(),1);assert_eq!(v["items"][0]["targetId"],tx[1].1);
    assert_eq!(h.raw("GET",&route(&source.1),"",&carol).0,404);
    assert_eq!(h.raw("GET",&format!("/v2/items/{}/lineage",archive.1),"",&alice).0,404);
    let(code,v,_)=h.raw("GET",&route(&archive.1),"",&alice);assert_eq!(code,200,"{v}");
    assert_eq!(v["items"].as_array().unwrap().len(),1);assert_eq!(v["items"][0]["sourceArchived"],true);drop(h);
    let mut m=f.mcp(&["--member","alice","--workspace",a.display_id.as_str()]);m.send("initialize",json!({}));
    let v=m.ok("memory_lineage",json!({"id":source.1,"includeArchived":true}));assert_eq!(v["items"].as_array().unwrap().len(),2);drop(m);
    // Stale formal version and exact old relation session evidence changes both fail closed.
    let s=MemoryStore::open_with_anchor(f.data(),f.anchors(),Arc::new(SystemClock)).unwrap();
    s.transcript().execute("UPDATE formal_capture_sources SET source_version='synthetic-edited-version' WHERE transcript_internal_id=?1",[tx[0].0]).unwrap();
    s.core().execute("UPDATE lane4_relation_tx_evidence SET session_key='tampered' WHERE link_id IN (SELECT id FROM lane4_migration_links WHERE dst_old_id='108')",[]).unwrap();
    let after:i64=s.core().query_row("SELECT count(*) FROM lane2_memory_transcript_refs WHERE memory_internal_id IN (?1,?2)",rusqlite::params![source.0,archive.0],|r|r.get(0)).unwrap();assert_eq!(after,0);drop(s);
    let h=f.http(&["--allow-header-scope"]);let(code,v,_)=h.raw("GET",&route(&source.1),"",&alice);assert_eq!(code,200,"{v}");
    assert!(v["items"].as_array().unwrap().is_empty(),"{v}");
}

#[test]
fn actual_automatic_full_emotion_is_bounded_and_never_substitutes_relevance(){
    let f=Fixture::new();
    let mut s=MemoryStore::open_with_anchor(f.data(),f.anchors(),Arc::new(SystemClock)).unwrap();
    let plain=create(&mut s,Prefix::Lt,"synthetic emotionrank identical","alice","ws-alpha");
    let emotional=create(&mut s,Prefix::Lt,"synthetic emotionrank identical","alice","ws-alpha");
    s.set_heat(plain.internal,0.8).unwrap();
    s.set_heat(emotional.internal,0.8).unwrap();
    s.record_emotion("alice","joy",1.0,Some(emotional.internal)).unwrap();
    drop(s);
    let h=f.http(&[]);
    let matching=h.ok("extended",json!({"query":"emotionrank","emotion":"joy","includeCold":true}));
    let scored=matching["items"].as_array().unwrap();
    let plain_hit=scored.iter().find(|x|x["id"]==plain.id).unwrap();
    let emotion_hit=scored.iter().find(|x|x["id"]==emotional.id).unwrap();
    assert!(emotion_hit["score"].as_f64().unwrap()>plain_hit["score"].as_f64().unwrap(),"{matching}");
    assert_eq!(emotion_hit["heat"],plain_hit["heat"]);
    let unrelated=h.ok("extended",json!({"query":"unrelatedworddoesnotexist","emotion":"joy","includeCold":true}));
    assert!(!ids(&unrelated).contains(&emotional.id),"{unrelated}");
    let assert_assist=|result:&Value| {
        let items=result["items"].as_array().unwrap();
        let p=items.iter().find(|x|x["id"]==plain.id).unwrap();
        let e=items.iter().find(|x|x["id"]==emotional.id).unwrap();
        let bonus=e["score"].as_f64().unwrap()-p["score"].as_f64().unwrap();
        assert!(bonus>0.0 && bonus<=0.050001,"{result}");
        assert!(e["reasons"].as_array().unwrap().contains(&json!("emotion_assist")));
        assert!(!p["reasons"].as_array().unwrap().contains(&json!("emotion_assist")));
    };
    assert_assist(&h.ok("full",json!({"query":"emotionrank","emotion":"joy"})));
    assert_assist(&h.ok("full",json!({"query":"emotionrank","limit":8})));
    let no_match=h.ok("full",json!({"query":"emotionrank","emotion":"anger"}));
    assert!(!no_match.to_string().contains("emotion_assist"),"{no_match}");
    let no_relevance=h.ok("full",json!({"query":"unrelatedworddoesnotexist","emotion":"joy"}));
    assert!(!ids(&no_relevance).contains(&emotional.id),"{no_relevance}");
    drop(h);
    let mut m=f.mcp(&[]);m.send("initialize",json!({}));
    let listed=m.send("tools/list",json!({}));
    let full=listed["result"]["tools"].as_array().unwrap().iter().find(|t|t["name"]=="memory_recall_full").unwrap();
    assert_eq!(full["inputSchema"]["properties"]["emotion"]["type"],"string");
    assert_assist(&m.ok("memory_recall_full",json!({"query":"emotionrank","emotion":"joy"})));
}

#[test]
fn actual_archived_object_is_explicit_readable_with_correct_status(){
    let f=Fixture::new();
    let mut s=MemoryStore::open_with_anchor(f.data(),f.anchors(),Arc::new(SystemClock)).unwrap();
    let active=create(&mut s,Prefix::St,"synthetic archivetestword live","alice","ws-alpha");
    let archived=create(&mut s,Prefix::St,"synthetic archivetestword archived","alice","ws-alpha");
    let deleted=create(&mut s,Prefix::St,"synthetic archivetestword deleted","alice","ws-alpha");
    console_memory_v2::lane1_vector_model::set_object_archived(&s,archived.internal,true,now()).unwrap();
    s.delete_object(deleted.internal).unwrap();drop(s);
    let h=f.http(&[]);
    let archived_item=h.get_ok(&format!("/v2/get?id={}",archived.id));
    assert_eq!(archived_item["status"],"archived"); 
    assert_eq!(archived_item["body"],"synthetic archivetestword archived");
    let full=h.ok("full",json!({"query":"archivetestword","limit":8}));
    assert!(ids(&full).contains(&active.id),"{full}");
    assert!(!ids(&full).contains(&archived.id)&&!ids(&full).contains(&deleted.id),"{full}");
    let daily=h.get_ok("/v2/list");assert!(!ids(&daily).contains(&archived.id)&&!ids(&daily).contains(&deleted.id),"{daily}");
    assert_eq!(h.get(&format!("/v2/get?id={}",deleted.id)).0,404);
    drop(h);
    let mut m=f.mcp(&[]);m.send("initialize",json!({}));
    assert_eq!(m.ok("memory_get",json!({"id":archived.id}))["status"],"archived");
}


#[test]
fn actual_full_transcript_cooldown_filters_before_limit_and_explicit_search_unchanged() {
    let f = Fixture::new();
    let mut quotes = Vec::new();
    {
        let mut s = MemoryStore::open_with_anchor(f.data(), f.anchors(), Arc::new(SystemClock)).unwrap();
        for i in 0..10 {
            quotes.push(lane1_transcript_search::insert_synthetic_transcript_entry(
                &mut s, "alice", "ws-alpha", "session-a", "user",
                &format!("juniper synthetic quote {i}"), now() - 10000 + i, i + 10,
            ).unwrap().1);
        }
    }
    let h = f.http(&[]);
    let explicit_before = ids(&h.ok("transcript", json!({"query":"juniper","limit":20})));
    assert_eq!(explicit_before.len(),10);
    let first = h.ok("full", json!({"query":"juniper","sessionId":"cooldown-recheck"}));
    let first_ids = ids(&first);
    assert_eq!(first_ids.len(),8,"{first}");
    let second = h.ok("full", json!({"query":"juniper","sessionId":"cooldown-recheck"}));
    let second_ids = ids(&second);
    let remaining: Vec<String> = quotes.iter().filter(|id| !first_ids.contains(id)).cloned().collect();
    assert_eq!(remaining.len(),2);
    assert_eq!(second_ids.len(),2,"eligible older transcripts hidden behind cooldown page: {second}");
    for id in &remaining {
        assert!(second_ids.contains(id), "eligible older transcript {id} missing: {second}");
    }
    assert!(second_ids.iter().all(|id| !first_ids.contains(id)));
    assert!(ids(&h.ok("full",json!({"query":"juniper","sessionId":"cooldown-recheck"}))).is_empty());
    assert_eq!(ids(&h.ok("transcript",json!({"query":"juniper","limit":20}))),explicit_before);
    let separate=h.ok("full",json!({"query":"juniper","sessionId":"cooldown-independent"}));
    assert_eq!(ids(&separate),first_ids);
    let immediate=h.ok("full",json!({"query":"juniper","sessionId":"cooldown-recheck","cooldownTurns":0}));
    assert_eq!(ids(&immediate),first_ids);
}

#[test]
fn graph_scopes_index_and_rejects_stale_vectors() {
    use console_memory_v2::lane1_vector_model as vm;
    let f = Fixture::new();
    let mut s = MemoryStore::open_with_anchor(f.tmp.path().join("data"),f.tmp.path().join("anchors"),Arc::new(SystemClock)).unwrap();
    let other=create(&mut s,Prefix::Lt,"graph other","bob","ws-alpha");
    let stale=create(&mut s,Prefix::Lt,"graph stale","alice","ws-alpha");
    let second=create(&mut s,Prefix::Lt,"graph visible","alice","ws-alpha");
    for o in [&other,&stale,&second] { s.set_heat(o.internal, 1.).unwrap(); }
    let sources=vm::collect_eligible_sources(&s).unwrap();
    s.core().execute("INSERT INTO lane1_embedding_index_state VALUES(1,'fixture',1024,'directml',0,'fixture',0)",[]).unwrap();
    for o in [&f.lt,&second,&other,&stale] {
        let mut v=vec![0f32;1024];
        v[0]=1.;
        if o.internal==second.internal { v[1]=0.5; }
        let hash=if o.internal==stale.internal{"stale"}else{&sources[&o.internal].content_hash};
        s.core().execute("INSERT INTO lane1_unified_vectors VALUES(?1,'LT',?2,'fixture',1024,?3,0)",rusqlite::params![o.internal,hash,vm::pack_f32(&v)]).unwrap();
    }
    use console_memory_v2::compat::{desktop_request,HttpRequest};
    let all=desktop_request(&mut s,HttpRequest{method:"GET",target:"/graph",body:""});
    assert_eq!(all.status,200);
    let union:Value=serde_json::from_str(&all.body).unwrap();
    assert_eq!(union["points"].as_array().unwrap().len(),3);
    assert_eq!(union["items"].as_array().unwrap().iter().filter(|r|r["id"]==f.lt.id).count(),1);
    assert!(union["items"].as_array().unwrap().iter().any(|r|r["id"]==other.id && r["member"]=="bob"));
    assert!(union["permanent"].as_array().unwrap().iter().any(|r|r["id"]==f.pm.id));
    drop(s);
    let h=f.http(&[]);
    let graph=h.get_ok("/v2/graph");
    let pts=graph["points"].as_array().unwrap();
    assert_eq!(pts.len(),2,"{graph}");
    assert!(!graph.to_string().contains(&other.id)&&!graph.to_string().contains(&stale.id));
    assert_eq!(pts[1]["links"][0]["id"],pts[0]["id"]);
    assert!((pts[1]["links"][0]["weight"].as_f64().unwrap()-0.894427).abs()<1e-5);
}
