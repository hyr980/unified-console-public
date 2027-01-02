use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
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

fn spawn_http_server(
    data_dir: &Path,
    anchor_dir: &Path,
    extra_args: &[&str], enabled: bool,
) -> (ChildGuard, String) {
    let ready_file = data_dir.join("server-ready.txt");
    let _ = std::fs::remove_file(&ready_file);

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_console-memory-v2-http"));
    cmd.env("UC_MEMORY_V2_ENABLE_ISOLATED_HOST_CAPTURE",if enabled {"1"} else {"0"});
    cmd.arg("--bind")
        .arg("127.0.0.1:0")
        .arg("--data-dir")
        .arg(data_dir)
        .arg("--anchor-dir")
        .arg(anchor_dir)
        .arg("--member")
        .arg("alice")
        .arg("--workspace")
        .arg("ws-alpha")
        .arg("--ready-file")
        .arg(&ready_file)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    for a in extra_args {
        cmd.arg(a);
    }

    #[cfg(windows)] { use std::os::windows::process::CommandExt; cmd.creation_flags(0x0800_0000); }
    let child = cmd.spawn().expect("failed to spawn console-memory-v2-http");
    let guard = ChildGuard::new(child);

    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(content) = std::fs::read_to_string(&ready_file) {
            let url = content.trim();
            if let Some(addr) = url.strip_prefix("http://") {
                return (guard, addr.to_string());
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out waiting for HTTP server ready file");
}


#[path="../../console-memory-v2/src/lane_onnx_sha256.rs"]
mod capture_hash;
const SNAPSHOT:&str="/v2/capture/host-snapshot";
const STATUS:&str="/v2/capture/host-status";
const AUTH:&[(&str,&str)]=&[("Authorization","Bearer synthetic-capture-token")];
fn msg(ordinal:i64,id:&str,role:&str,text:&str,time:i64)->String{
    let stamp=if time==1797970087251 {"2026-12-22T20:08:07.251Z"} else {"2026-12-22T20:08:07.252Z"};
    json!({"type":"response_item","timestamp":stamp,"ordinal":ordinal,"payload":{
        "type":"message","id":id,"role":role,"content":[{"type":if role=="user"{"input_text"}else{"output_text"},"text":text}]
    }}).to_string()
}
fn envelope(line:usize,record:&str,body:&str)->Value {
    json!({"line":line,"recordSha256":capture_hash::sha256_hex(record),"envelope":body,"evidenceRef":"synthetic-office-proof"})
}
fn codex_req(text:&str,ev:Vec<Value>)->Value {
    json!({"host":"codex","sourceId":"codex-fixture","sessionId":"codex-session","encoding":"jsonl","snapshotText":text,"machineEvidence":ev})
}
fn capture_http(addr:&str,args:&Value)->HttpReply {
    send_http(addr,"POST",SNAPSHOT,AUTH,&args.to_string())
}
fn rows(path:&Path,sql:&str)->Vec<Vec<String>>{
    let conn=rusqlite::Connection::open_with_flags(path.join("transcript.db"),rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut stmt=conn.prepare(sql).unwrap();
    let n=stmt.column_count();
    stmt.query_map([],|r|{
        let mut out=Vec::new();
        for i in 0..n {
            let x=r.get_ref(i)?;
            out.push(match x {
              rusqlite::types::ValueRef::Text(b)=>String::from_utf8(b.to_vec()).unwrap(),
              rusqlite::types::ValueRef::Integer(i)=>i.to_string(),
              rusqlite::types::ValueRef::Null=>"NULL".into(),
              other=>panic!("unexpected {other:?}")
            });
        }
        Ok(out)
    }).unwrap().collect::<Result<Vec<_>,_>>().unwrap()
}

#[test]
fn http_codex_verified_capture_raw_boundary_and_partial_retry() {
    let tmp=TempDir::new().unwrap();
    let data=tmp.path().join("data");
    let (_srv,addr)=spawn_http_server(&data,&tmp.path().join("anchor"),
        &["--allow-write","--auth-token","synthetic-capture-token","--allow-header-scope"],true);
    let header=json!({"type":"session_meta","payload":{"id":"codex-session","cwd":"D:\\synthetic"}}).to_string();
    let pre=msg(1,"old","user","  old 😃\r\n保留  ",1797970087251);
    let quote=msg(2,"quote","user","我在引用【办公室唤醒｜msg_SYNTH】文字",1797970087252);
    let body="【办公室唤醒｜msg_SYNTH_TEST】 exact envelope";
    let machine=msg(3,"machine","user",body,1797970087252);
    let reply=msg(4,"reply","assistant","final answer",1797970087252);
    let mut text=format!("{header}\n{pre}\n{quote}\n{machine}\n{reply}\n");
    let ev=vec![envelope(4,&machine,body)];
    let status_args=json!({"host":"codex","sourceId":"codex-fixture","sessionId":"codex-session"});
    let args=codex_req(&text,ev.clone());
    assert_eq!(send_http(&addr,"POST",SNAPSHOT,&[],&args.to_string()).status,401);
    assert_eq!(send_http(&addr,"POST",SNAPSHOT,&[AUTH[0],("X-UC-Member","bob")],&args.to_string()).status,403);
    let mut invalid=args.clone(); invalid["member"]=json!("bob");
    assert_eq!(capture_http(&addr,&invalid).status,400);
    let mut invalid=args.clone();invalid["machineEvidence"][0]["recordSha256"]=json!("a".repeat(64));
    assert_eq!(capture_http(&addr,&invalid).status,409);
    let full=capture_http(&addr,&args);
    assert_eq!(full.status,200,"{}",full.body);
    assert_eq!(full.json()["scan"]["newIngested"],4);
    assert_eq!(full.json()["formalCommittedCursor"],4);
    assert_eq!(full.json()["scan"]["committedStreamByteOffset"],text.len());
    let data_rows=rows(&data,"SELECT f.source_uid,f.role,t.body,t.capture_mode,t.origin_classification,c.original_line,c.decoded_start,c.decoded_end,c.evidence_ref FROM formal_capture_sources f JOIN transcript_entries t ON f.transcript_internal_id=t.internal_id JOIN lane4_capture_source_coordinates c ON c.transcript_internal_id=t.internal_id ORDER BY f.source_offset");
    assert_eq!(data_rows.len(),4);
    assert_eq!(&data_rows[0][1..5],&["user","  old 😃\r\n保留  ","raw","actual_speech"]);
    assert_eq!(&data_rows[1][1..5],&["user","我在引用【办公室唤醒｜msg_SYNTH】文字","active","actual_speech"]);
    assert_eq!(&data_rows[2][1..5],&["machine",body,"raw","machine_injection"]);
    assert_eq!(data_rows[2][5],"4");
    assert_eq!(data_rows[2][6],(header.len()+pre.len()+quote.len()+3).to_string());
    assert_eq!(data_rows[2][8],"synthetic-office-proof");
    // A later snapshot cannot relabel an already proven machine signal as user.
    assert_eq!(capture_http(&addr,&codex_req(&text,vec![])).status,409);
    let partial=msg(5,"partial","user","last",1797970087252);
    text.push_str(&partial);
    let p=capture_http(&addr,&codex_req(&text,ev.clone()));
    assert_eq!(p.status,200,"{}",p.body);
    assert_eq!(p.json()["formalCommittedCursor"],4);
    assert_eq!(p.json()["incompleteLineBytes"],partial.len());
    text.push('\n');
    let complete=capture_http(&addr,&codex_req(&text,ev.clone()));
    assert_eq!(complete.status,200,"{}",complete.body);
    assert_eq!(complete.json()["formalCommittedCursor"],5);
    assert_eq!(complete.json()["scan"]["newIngested"],1);
    let replay=capture_http(&addr,&codex_req(&text,ev.clone()));
    assert_eq!(replay.json()["scan"]["newIngested"],0);
    assert_eq!(replay.json()["formalCommittedCursor"],5);
    let status=send_http(&addr,"POST",STATUS,AUTH,&status_args.to_string());
    assert_eq!(status.json()["formalCommittedCursor"],5);
    let mut wrong=codex_req(&text,ev);wrong["sourceId"]=json!("other-source");
    assert_eq!(capture_http(&addr,&wrong).status,409);
    let list=send_http(&addr,"POST","/mcp",AUTH,&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}).to_string());
    assert!(list.json()["result"]["tools"].as_array().unwrap().iter().any(|v|v["name"]=="memory_host_capture_snapshot"));
}

#[test]
fn http_agy_machine_exact_slice_and_no_system_prompt_leak() {
    let tmp=TempDir::new().unwrap();
    let data=tmp.path().join("data");
    let (_srv,addr)=spawn_http_server(&data,&tmp.path().join("anchor"),
        &["--allow-write","--auth-token","synthetic-capture-token"],true);
    let env="【办公室唤醒｜msg_SYNTH】 direct";
    let lines=vec![
        json!({"type":"SYSTEM_MESSAGE","source":"SYSTEM_SDK","step_index":1,"created_at":"2027-01-01T00:00:00Z","content":format!("private system prompt\n{env}\nother hidden metadata")}).to_string(),
        json!({"type":"USER_INPUT","source":"USER_EXPLICIT","step_index":2,"created_at":"2027-01-01T00:00:01Z","content":"<USER_REQUEST>\n  real 😃  \n</USER_REQUEST>\n<ADDITIONAL_METADATA>hidden</ADDITIONAL_METADATA>"}).to_string(),
        json!({"type":"PLANNER_RESPONSE","source":"MODEL","step_index":3,"created_at":"2027-01-01T00:00:02Z","content":"answer","thinking":"hidden reasoning"}).to_string(),
    ];
    let args=json!({"host":"antigravity","sourceId":"agy-fixture","sessionId":"agy-session","encoding":"jsonl",
        "snapshotText":format!("{}\n",lines.join("\n")),"machineEvidence":[envelope(1,&lines[0],env)]});
    let response=send_http(&addr,"POST","/mcp",AUTH,&json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"memory_call","arguments":{"tool":"memory_host_capture_snapshot","args":args}}}).to_string());
    assert_eq!(response.status,200,"{}",response.body);
    assert_eq!(response.json()["result"]["structuredContent"]["scan"]["newIngested"],3);
    let data_rows=rows(&data,"SELECT f.source_uid,f.role,t.body,t.capture_mode FROM formal_capture_sources f JOIN transcript_entries t ON f.transcript_internal_id=t.internal_id ORDER BY f.source_offset");
    assert_eq!(data_rows,vec![
        vec!["step:1","machine",env,"raw"],
        vec!["step:2","user","  real 😃  ","active"],
        vec!["step:3","assistant","answer","active"]
    ]);
    let mut other=args.clone();other["sessionId"]=json!("another-session");
    assert_eq!(capture_http(&addr,&other).status,409);
    let mut duplicate=args.clone();duplicate["sourceId"]=json!("different");duplicate["sessionId"]=json!("different");
    duplicate["snapshotText"]=json!(format!("{}\n{}\n",lines[1],lines[1]));
    duplicate["machineEvidence"]=json!([]);
    assert_eq!(capture_http(&addr,&duplicate).status,400);
    assert_eq!(rows(&data,"SELECT COUNT(*) FROM formal_capture_sources")[0][0],"3");
}

#[test]
fn disabled_or_unauthed_capture_is_not_advertised_or_allowed() {
    let tmp=TempDir::new().unwrap();
    let (_guard,addr)=spawn_http_server(&tmp.path().join("disabled"),&tmp.path().join("anchor1"),
        &["--allow-write","--auth-token","synthetic-capture-token"],false);
    let list=send_http(&addr,"POST","/mcp",AUTH,&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}).to_string());
    assert!(!list.json()["result"]["tools"].as_array().unwrap().iter().any(|v|v["name"]=="memory_host_capture_snapshot"));
    assert_eq!(capture_http(&addr,&codex_req("",vec![])).status,403);
    let (_guard2,addr2)=spawn_http_server(&tmp.path().join("notoken"),&tmp.path().join("anchor2"),&["--allow-write"],true);
    assert_eq!(send_http(&addr2,"POST",SNAPSHOT,&[],&codex_req("",vec![]).to_string()).status,403);
}

fn raw_frame(data:&[u8])->Vec<u8>{
    let mut b=vec![0x28,0xb5,0x2f,0xfd,0,0];let h=((data.len() as u32)<<3)|1;
    b.extend_from_slice(&h.to_le_bytes()[..3]);b.extend_from_slice(data);b
}
fn rpc(reader:&mut impl BufRead,writer:&mut impl Write,id:i64,method:&str,params:Value)->Value {
    writeln!(writer,"{}",json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})).unwrap();
    writer.flush().unwrap();
    let mut line=String::new();assert!(reader.read_line(&mut line).unwrap()>0,"MCP exited");
    let value:Value=serde_json::from_str(&line).unwrap();assert_eq!(value["id"],id);value
}
#[test]
fn stdio_dsh_zstd_verified_records_append_and_restart() {
    let tmp=TempDir::new().unwrap();
    let data=tmp.path().join("data");let anchor=tmp.path().join("anchor");
    let header=json!({"type":"session","version":4,"id":"dsh-session","cwd":"D:\\synthetic"}).to_string();
    let normal=json!({"type":"user/message","seq":1,"time":1797970087252i64,"data":{"id":"u1","source":{"kind":"user"},"content":"  DS 😃  "}}).to_string();
    let env="[office-wake:msg_SYNTH] body";
    let machine=json!({"type":"user/message","seq":2,"time":1797970087253i64,"data":{"id":"m2","source":{"kind":"user","rpcId":"console-wake-synth"},"content":env}}).to_string();
    let assistant=json!({"type":"assistant/message","seq":3,"time":1797970087254i64,"data":{"message":{"id":"a3","role":"assistant",
        "source":{"replayState":{"response":{"stopReason":"stop"}}},
        "content":[{"type":"reasoning","text":"hidden reasoning"},{"type":"text","text":"answer"}]}}}).to_string();
    let mut a=raw_frame(format!("{header}\n{normal}\n{machine}\n").as_bytes());
    let tail=raw_frame(format!("{assistant}\n").as_bytes());
    a.extend_from_slice(&tail[..tail.len()-2]);
    let mut command=Command::new(env!("CARGO_BIN_EXE_console-memory-v2-mcp"));
    command.env("UC_MEMORY_V2_ENABLE_ISOLATED_HOST_CAPTURE","1")
        .args(["--member","alice","--workspace","ws-alpha","--allow-write","--data-dir"]).arg(&data)
        .arg("--anchor-dir").arg(&anchor).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)] { use std::os::windows::process::CommandExt; command.creation_flags(0x0800_0000); }
    let mut spawn=||ChildGuard::new(command.spawn().unwrap());
    let args=|bytes:&[u8]|json!({"host":"dsh","sourceId":"synthetic-zstd","sessionId":"dsh-session","encoding":"zstd",
       "snapshotBytes":bytes,"expectedCwd":"D:\\synthetic","machineEvidence":[envelope(3,&machine,env)]});
    let call=|a:Value|json!({"name":"memory_host_capture_snapshot","arguments":a});
    {
        let mut guard=spawn();
        let mut w=guard.child.stdin.take().unwrap();let mut r=BufReader::new(guard.child.stdout.take().unwrap());
        let list=rpc(&mut r,&mut w,1,"tools/list",json!({}));
        assert!(list["result"]["tools"].as_array().unwrap().iter().any(|v|v["name"]=="memory_host_capture_snapshot"));
        let first=rpc(&mut r,&mut w,2,"tools/call",call(args(&a)));
        let report=&first["result"]["structuredContent"];
        assert_eq!(report["scan"]["newIngested"],2,"{first}");
        assert_eq!(report["formalCommittedCursor"],2);
        assert!(report["incompleteCompressedBytes"].as_u64().unwrap()>0);
    }
    a.extend_from_slice(&tail[tail.len()-2..]);
    {
        let mut guard=spawn();
        let mut w=guard.child.stdin.take().unwrap();let mut r=BufReader::new(guard.child.stdout.take().unwrap());
        let second=rpc(&mut r,&mut w,3,"tools/call",call(args(&a)));
        let report=&second["result"]["structuredContent"];
        assert_eq!(report["scan"]["newIngested"],1,"{second}");
        assert_eq!(report["formalCommittedCursor"],3);
        assert_eq!(report["completeCompressedOffset"],a.len());
        let again=rpc(&mut r,&mut w,4,"tools/call",call(args(&a)));
        assert_eq!(again["result"]["structuredContent"]["scan"]["newIngested"],0);
    }
    let data_rows=rows(&data,"SELECT f.role,t.body,t.capture_mode,c.original_line,c.decoded_start FROM formal_capture_sources f JOIN transcript_entries t ON f.transcript_internal_id=t.internal_id JOIN lane4_capture_source_coordinates c ON c.transcript_internal_id=t.internal_id ORDER BY f.source_offset");
    assert_eq!(data_rows.len(),3);
    assert_eq!(&data_rows[0][..4],&["user","  DS 😃  ","active","2"]);
    assert_eq!(&data_rows[1][..4],&["machine",env,"raw","3"]);
    assert_eq!(&data_rows[2][..4],&["assistant","answer","active","4"]);
}



#[test]
fn http_fault_after_formal_commit_requires_exact_pending_retry_and_lock() {
    let tmp=TempDir::new().unwrap();let data=tmp.path().join("data");let anchor=tmp.path().join("anchor");
    let options=&["--allow-write","--auth-token","synthetic-capture-token"];
    let header=json!({"type":"session_meta","payload":{"id":"codex-session"}}).to_string();
    let first=msg(1,"one","user","one",1797970087252);
    let second=msg(2,"two","assistant","two",1797970087252);
    let snapshot=format!("{header}\n{first}\n{second}\n");
    let base_args=codex_req(&snapshot,vec![]);
    let status_args=json!({"host":"codex","sourceId":"codex-fixture","sessionId":"codex-session"});
    {
        let (_service,addr)=spawn_http_server(&data,&anchor,options,true);
        let header_only=capture_http(&addr,&codex_req(&format!("{header}\n"),vec![]));
        assert_eq!(header_only.status,200,"{}",header_only.body);
        let db=rusqlite::Connection::open(data.join("transcript.db")).unwrap();
        db.execute_batch("CREATE TRIGGER fault_coordinate BEFORE INSERT ON lane4_capture_source_coordinates
            BEGIN SELECT RAISE(ABORT,'synthetic coordinate commit fault'); END;").unwrap();
        let failed=capture_http(&addr,&base_args);assert_eq!(failed.status,500,"{}",failed.body);
        let status=send_http(&addr,"POST",STATUS,AUTH,&status_args.to_string()).json();
        assert!(status["formalCommittedCursor"].is_null());
        assert_eq!(status["formalPendingCursor"],1);
        assert!(status["pendingPlan"]["snapshotSha256"].is_string());
        let changed=codex_req(&format!("{snapshot}\n"),vec![]);
        assert_eq!(capture_http(&addr,&changed).status,409);
        assert_eq!(rows(&data,"SELECT COUNT(*) FROM formal_capture_sources")[0][0],"1");
        db.execute_batch("DROP TRIGGER fault_coordinate").unwrap();
    }
    {
        let (_service,addr)=spawn_http_server(&data,&anchor,options,true);
        let lock=std::fs::OpenOptions::new().read(true).write(true).open(data.join("lane4-pushed-capture.lock")).unwrap();
        lock.lock().unwrap();
        assert_eq!(capture_http(&addr,&base_args).status,409);
        lock.unlock().unwrap();
        let resumed=capture_http(&addr,&base_args);
        assert_eq!(resumed.status,200,"{}",resumed.body);
        let r=resumed.json();assert_eq!(r["scan"]["replayed"],1);assert_eq!(r["scan"]["newIngested"],1);
        assert_eq!(r["formalCommittedCursor"],2);assert_eq!(r["formalPendingCursor"],2);
        let status=send_http(&addr,"POST",STATUS,AUTH,&status_args.to_string()).json();
        assert!(status["pendingPlan"].is_null());
        assert_eq!(rows(&data,"SELECT source_offset FROM formal_capture_sources ORDER BY source_offset"),vec![vec!["1"],vec!["2"]]);
        assert_eq!(rows(&data,"SELECT COUNT(*) FROM lane4_capture_source_coordinates")[0][0],"2");
    }
}

#[test]
fn http_rewrite_revert_and_truncation_do_not_resurrect_old_versions() {
    let tmp=TempDir::new().unwrap();let data=tmp.path().join("data");let anchor=tmp.path().join("anchor");
    let (_service,addr)=spawn_http_server(&data,&anchor,&["--allow-write","--auth-token","synthetic-capture-token"],true);
    let header=json!({"type":"session_meta","payload":{"id":"codex-session"}}).to_string();
    let first=msg(1,"one","user","original",1797970087252);
    let second=msg(2,"two","assistant","second",1797970087252);
    let rewritten=msg(1,"one","user","edited",1797970087252);
    let snapshot=format!("{header}\n{first}\n{second}\n");
    assert_eq!(capture_http(&addr,&codex_req(&snapshot,vec![])).status,200);
    let edit=capture_http(&addr,&codex_req(&format!("{header}\n{rewritten}\n{second}\n"),vec![]));
    assert_eq!(edit.status,200,"{}",edit.body);assert_eq!(edit.json()["scan"]["rewritten"],true);
    assert_eq!(edit.json()["scan"]["superseded"],1);
    let revert=capture_http(&addr,&codex_req(&snapshot,vec![]));assert_eq!(revert.status,200,"{}",revert.body);
    assert_eq!(revert.json()["scan"]["newIngested"],1);assert_eq!(revert.json()["formalCommittedCursor"],4);
    let truncate=capture_http(&addr,&codex_req(&format!("{header}\n{first}\n"),vec![]));
    assert_eq!(truncate.status,200,"{}",truncate.body);assert_eq!(truncate.json()["scan"]["truncated"],true);
    assert_eq!(truncate.json()["formalCommittedCursor"],4);
    let states=rows(&data,"SELECT source_status FROM formal_capture_sources WHERE source_uid='ord:2:id:two'");
    assert_eq!(states,vec![vec!["truncated"]]);
    let restored=capture_http(&addr,&codex_req(&snapshot,vec![]));assert_eq!(restored.status,200,"{}",restored.body);
    assert_eq!(restored.json()["formalCommittedCursor"],5);
    assert_eq!(rows(&data,"SELECT f.source_status,t.body FROM formal_capture_sources f JOIN transcript_entries t ON t.internal_id=f.transcript_internal_id WHERE source_uid='ord:1:id:one' ORDER BY f.source_offset"),
       vec![vec!["superseded","original"],vec!["superseded","edited"],vec!["active","original"]]);
    assert_eq!(rows(&data,"SELECT source_status FROM formal_capture_sources WHERE source_uid='ord:2:id:two' ORDER BY source_offset"),vec![vec!["truncated"],vec!["active"]]);
}


#[test]
fn http_native_dsh_explicit_fork_preserves_ancestors_and_replay_does_not_resurrect() {
    let tmp=TempDir::new().unwrap();let data=tmp.path().join("data");let anchor=tmp.path().join("anchor");
    let (_service,addr)=spawn_http_server(&data,&anchor,&["--allow-write","--auth-token","synthetic-capture-token"],true);
    let header=json!({"type":"session","version":4,"id":"dsh-branch","cwd":"D:\\synthetic"}).to_string();
    let user=|seq:i64,id:&str,parent:Option<&str>,branch:&str|json!({"type":"user/message","seq":seq,"time":1797970087252i64+seq,
        "branchId":branch,"parentId":parent,"data":{"id":id,"source":{"kind":"user"},"content":id}}).to_string();
    let u1=user(1,"root",None,"main");
    let u2=user(2,"pivot",Some("root"),"main");
    let u3=user(3,"old-child",Some("pivot"),"main");
    let u4=user(4,"old-descendant",Some("old-child"),"main");
    let fork=user(5,"new-child",Some("pivot"),"branch-b");
    let args=|raw:&str|json!({"host":"dsh","sourceId":"dsh-branch-fixture","sessionId":"dsh-branch","encoding":"jsonl","snapshotText":raw});
    let first=format!("{header}\n{u1}\n{u2}\n{u3}\n{u4}\n");
    let r=capture_http(&addr,&args(&first));assert_eq!(r.status,200,"{}",r.body);
    assert_eq!(r.json()["scan"]["newIngested"],4);
    let second=format!("{first}{fork}\n");
    let r=capture_http(&addr,&args(&second));assert_eq!(r.status,200,"{}",r.body);
    assert_eq!(r.json()["scan"]["branchSwitched"],true);
    assert_eq!(r.json()["scan"]["needsReview"],true);
    let sql="SELECT t.body,f.source_status FROM formal_capture_sources f JOIN transcript_entries t ON t.internal_id=f.transcript_internal_id ORDER BY f.source_offset";
    let expected=vec![vec!["root","active"],vec!["pivot","active"],vec!["old-child","superseded"],vec!["old-descendant","superseded"],vec!["new-child","active"]];
    assert_eq!(rows(&data,sql),expected);
    // A changed metadata header forces a full rescan without changing native
    // message records. Superseded branch descendants must stay historical.
    let new_head=json!({"type":"session","version":4,"id":"dsh-branch","cwd":"D:\\synthetic","marker":"metadata rewrite"}).to_string();
    let full=format!("{new_head}\n{u1}\n{u2}\n{u3}\n{u4}\n{fork}\n");
    let r=capture_http(&addr,&args(&full));assert_eq!(r.status,200,"{}",r.body);
    assert_eq!(r.json()["scan"]["newIngested"],0);
    assert_eq!(rows(&data,sql),expected);
}

#[test]
fn migrated_formal_rows_require_explicit_verified_continuation() {
    use console_memory_v2::{MemoryStore,SystemClock,FormalCaptureInput,SourceStatus,UtteranceOrigin,PayloadExclusionKind};
    use console_memory_v2::host_capture_adapter::{VerifiedContinuationProof,ContinuationRowProof,install_verified_continuation,snapshot_sha256};
    use console_memory_v2::lane4_host_capture::{HostCaptureConfig,HostKind};
    use std::sync::Arc;
    let tmp=TempDir::new().unwrap();
    let data=tmp.path().join("data"); let anchor=tmp.path().join("anchor");
    let header=json!({"type":"session_meta","payload":{"id":"codex-session","cwd":"D:\\synthetic"}}).to_string();
    let record=msg(1,"one","user","old",1797970087252);
    let text=format!("{header}\n{record}\n");
    let iid={
        let mut s=MemoryStore::open_with_anchor(&data,&anchor,Arc::new(SystemClock)).unwrap();
        let out=s.capture_formal_synthetic(&FormalCaptureInput{
            body:"old".into(),host:"codex".into(),member:"alice".into(),workspace:"ws-alpha".into(),session_id:"codex-session".into(),
            source_uid:"ord:1:id:one".into(),role:"user".into(),sequence:Some(1),source_offset:Some(5),
            source_version:"legacy-v1".into(),source_status:SourceStatus::Active,event_time_ms:Some(1797970087252),
            time_source:Some("legacy transcript_messages.ts_ms".into()),origin:UtteranceOrigin::ActualSpeech,freeze_cutoff_ms:None,payload_kind:PayloadExclusionKind::Allowed,
        }).unwrap();
        s.confirm_capture_cursor("codex","alice","ws-alpha","codex-session",5).unwrap();
        out.transcript_internal_id
    };
    let flags=["--allow-write","--auth-token","synthetic-capture-token"];
    {
        let (_srv,addr)=spawn_http_server(&data,&anchor,&flags,true);
        assert_eq!(capture_http(&addr,&codex_req(&text,vec![])).status,409);
    }
    {
        let s=MemoryStore::open_with_anchor(&data,&anchor,Arc::new(SystemClock)).unwrap();
        let mut proof=VerifiedContinuationProof{
            config:HostCaptureConfig{host:HostKind::Codex,member:"alice".into(),workspace:"ws-alpha".into(),session_id:"codex-session".into(),freeze_cutoff_ms:None,fail_after_n_ingests:None},
            source_id:"codex-fixture".into(),encoding:"jsonl".into(),expected_cwd:None,
            first_snapshot_sha256:snapshot_sha256(text.as_bytes()),first_evidence_sha256:snapshot_sha256(b"[]"),
            manifest_ref:"synthetic-migration-manifest".into(),host_cursor_evidence:"verified synthetic prior host cursor".into(),
            expected_committed_offset:Some(5),expected_pending_offset:Some(5),
            rows:vec![ContinuationRowProof{
                transcript_internal_id:iid,source_uid:"ord:1:id:one".into(),source_version:"legacy-v1".into(),source_offset:5,
                role:"user".into(),native_role:"user".into(),sequence:1,event_time_ms:1797970087252,
                stored_time_source:"legacy transcript_messages.ts_ms".into(),native_time_source:"codex_rollout.timestamp".into(),origin:"actual_speech".into(),
                body_sha256:snapshot_sha256(b"old"),record_sha256:snapshot_sha256(record.as_bytes()),
                original_line:2,decoded_start:(header.len()+1) as i64,decoded_end:text.len() as i64,identity_kind:"native".into(),machine_evidence_ref:None,
            }],
        };
        install_verified_continuation(&s,&proof).unwrap();
        install_verified_continuation(&s,&proof).unwrap();
        proof.rows[0].decoded_start+=1;
        assert!(install_verified_continuation(&s,&proof).is_err());
    }
    let (_srv,addr)=spawn_http_server(&data,&anchor,&flags,true);
    let next=format!("{text}{}\n",msg(2,"two","assistant","new",1797970087252));
    assert_eq!(capture_http(&addr,&codex_req(&next,vec![])).status,409);
    let out=capture_http(&addr,&codex_req(&text,vec![]));
    assert_eq!(out.status,200,"{}",out.body);
    assert_eq!(out.json()["scan"]["replayed"],1);
    assert_eq!(out.json()["formalCommittedCursor"],5);
    let out=capture_http(&addr,&codex_req(&next,vec![]));
    assert_eq!(out.status,200,"{}",out.body);
    assert_eq!(out.json()["scan"]["newIngested"],1);
    assert_eq!(out.json()["formalCommittedCursor"],6);
    assert_eq!(rows(&data,"SELECT source_uid,source_version,source_offset FROM formal_capture_sources ORDER BY source_offset")[0],
        vec!["ord:1:id:one","legacy-v1","5"]);
}

#[test]
fn codex_fallback_uid_matches_verified_legacy_byte_coordinate() {
    let tmp=TempDir::new().unwrap();let data=tmp.path().join("data");let anchor=tmp.path().join("anchor");
    let (_srv,addr)=spawn_http_server(&data,&anchor,&["--allow-write","--auth-token","synthetic-capture-token"],true);
    let head=json!({"type":"session_meta","payload":{"id":"codex-session","cwd":"D:\\synthetic"}}).to_string();
    let prior=msg(1,"one","user","unicode \u{4e2d}",1797970087252);
    let prefix=format!("{head}\n{prior}\n");
    let fallback=json!({"type":"response_item","timestamp":"2026-12-22T20:08:07.252Z","payload":{
        "type":"message","role":"user","content":[{"type":"input_text","text":"no ordinal"}]}}).to_string();
    let full=format!("{prefix}{fallback}\n");
    let r=capture_http(&addr,&codex_req(&full,vec![]));assert_eq!(r.status,200,"{}",r.body);
    assert_eq!(rows(&data,"SELECT f.source_uid,c.identity_kind FROM formal_capture_sources f JOIN lane4_capture_source_coordinates c ON f.transcript_internal_id=c.transcript_internal_id ORDER BY f.source_offset"),
        vec![vec!["ord:1:id:one".into(),"native".into()],vec![format!("ord:{}:id:",prefix.len()),"decoded_byte_offset_fallback".into()]]);
}
#[test]
fn registered_path_host_capture_is_canonical_and_no_alias_duplicate_or_unknown_write() {
    use console_memory_v2::{MemoryStore,SystemClock,FormalCaptureInput,SourceStatus,UtteranceOrigin,PayloadExclusionKind};
    use std::sync::Arc;
    let tmp=TempDir::new().unwrap();let data=tmp.path().join("data");let anchor=tmp.path().join("anchor");
    let path=tmp.path().join("synthetic-registered").to_string_lossy().replace('\\',"/");
    let stable={
        let mut s=MemoryStore::open_with_anchor(&data,&anchor,Arc::new(SystemClock)).unwrap();
        let w=s.create_workspace("alice",&path,"synthetic").unwrap();
        // Historical mistake: prior formal row stored under alias. Never silently duplicate it.
        s.capture_formal_synthetic(&FormalCaptureInput{body:"historical alias".into(),host:"codex".into(),member:"alice".into(),
            workspace:path.clone(),session_id:"codex-session".into(),source_uid:"ord:1:id:old".into(),role:"user".into(),sequence:Some(1),source_offset:Some(1),
            source_version:"legacy".into(),source_status:SourceStatus::Active,event_time_ms:Some(1797970087252),time_source:Some("synthetic".into()),origin:UtteranceOrigin::ActualSpeech,
            freeze_cutoff_ms:None,payload_kind:PayloadExclusionKind::Allowed}).unwrap();
        w.display_id
    };
    let flags=["--allow-write","--auth-token","synthetic-capture-token","--allow-header-scope","--workspace",path.as_str()];
    {
        let (_srv,addr)=spawn_http_server(&data,&anchor,&flags,true);
        let old_head=json!({"type":"session_meta","payload":{"id":"codex-session","cwd":path}}).to_string();
        let old=format!("{old_head}\n{}\n",msg(1,"old","user","historical alias",1797970087252));
        let r=capture_http(&addr,&codex_req(&old,vec![]));assert_eq!(r.status,409,"{}",r.body);
        let head=json!({"type":"session_meta","payload":{"id":"fresh-session","cwd":path}}).to_string();
        let text=format!("{head}\n{}\n{}\n",msg(1,"raw","user","pre-cutoff raw",1797970087251),msg(2,"real","user","canonical active",1797970087252));
        let input=json!({"host":"codex","sourceId":"fresh-fixture","sessionId":"fresh-session","encoding":"jsonl","snapshotText":text});
        let r=capture_http(&addr,&input);assert_eq!(r.status,200,"{}",r.body);
        assert_eq!(rows(&data,"SELECT f.workspace,t.capture_mode FROM formal_capture_sources f JOIN transcript_entries t ON f.transcript_internal_id=t.internal_id WHERE f.session_id='fresh-session' ORDER BY f.source_offset"),
            vec![vec![stable.clone(),"raw".into()],vec![stable.clone(),"active".into()]]);
        let raw=send_http(&addr,"POST","/v2/transcript/search",AUTH,&json!({"query":"pre-cutoff raw"}).to_string());
        assert_eq!(raw.status,200,"{}",raw.body);assert!(raw.body.contains("pre-cutoff raw"));
        let outsider=send_http(&addr,"GET","/v2/list",&[AUTH[0],("X-UC-Member","bob")],"");
        assert_eq!(outsider.status,403,"{}",outsider.body);
        let unknown=tmp.path().join("unknown").to_string_lossy().replace('\\',"/");
        assert_eq!(send_http(&addr,"POST","/v2/save",&[AUTH[0],("X-UC-Workspace",&unknown)],&json!({"body":"must not write"}).to_string()).status,403);
        assert_eq!(send_http(&addr,"POST","/v2/save",&[AUTH[0],("X-UC-Workspace","independent-unregistered")],&json!({"body":"must not write"}).to_string()).status,403);
        assert_eq!(send_http(&addr,"POST","/v2/maintenance/handover_publish",&[AUTH[0],("X-UC-Workspace",&unknown)],&json!({"workspace":path,"body":"must not write"}).to_string()).status,403);
        assert_eq!(send_http(&addr,"POST",SNAPSHOT,&[AUTH[0],("X-UC-Workspace",&stable)],&input.to_string()).status,403);
    }
    // A fixed canonical ID principal observes the exact same durable receipt.
    let flags=["--allow-write","--auth-token","synthetic-capture-token","--workspace",stable.as_str()];
    let (_srv,addr)=spawn_http_server(&data,&anchor,&flags,true);
    let status=send_http(&addr,"POST",STATUS,AUTH,&json!({"host":"codex","sourceId":"fresh-fixture","sessionId":"fresh-session"}).to_string());
    assert_eq!(status.status,200,"{}",status.body);assert_eq!(status.json()["formalCommittedCursor"],2);
}
#[test]
fn actual_migration_runner_to_offline_operator_continuation_http_first_and_mcp_append() {
    use console_memory_v2::offline_migrate::{run,Mode,RunnerArgs,run_host_continuation,ContinuationRunnerArgs};
    use console_memory_v2::{MemoryStore,SystemClock};
    use console_memory_v2::host_capture_adapter::snapshot_sha256 as sha;
    use std::{fs,sync::Arc};
    let tmp=TempDir::new().unwrap();let root=tmp.path();
    let src=root.join("legacy-copy");let hostcopy=root.join("host-copy");let dest=root.join("dest");let anchor=root.join("anchor");
    fs::create_dir(&src).unwrap();fs::create_dir(&hostcopy).unwrap();
    let ws=root.join("registered-synthetic").to_string_lossy().replace('\\',"/");
    let db=src.join("tx.sqlite");
    let c=rusqlite::Connection::open(&db).unwrap();
    c.execute_batch(include_str!("../../console-memory-v2/tests/fixtures/legacy_migration/tracked_transcripts.sql")).unwrap();
    c.execute_batch("DELETE FROM transcript_messages;DELETE FROM transcript_sessions;").unwrap();
    c.execute("INSERT INTO transcript_sessions(session_key,host,agent_id,session_id,workspace_key,msg_count,created_at,updated_at) VALUES('session','codex','alice','codex-session','legacy-ws',3,1797970087251,1797970087252)",[]).unwrap();
    let mut origins=vec![];
    for (id,seq,uid,body,ts,status,off) in [
        (101,1,"ord:1:id:pre","old raw",1797970087251i64,"active",100),
        (102,2,"ord:2:id:talk","old actual speech",1797970087252i64,"active",200),
        (103,3,"ord:3:id:inactive","known historical branch",1797970087252i64,"superseded",150),
    ]{
        let hash=sha(body.as_bytes());
        c.execute("INSERT INTO transcript_messages(id,session_key,host,agent_id,session_id,workspace_key,msg_seq,msg_uid,role,body,body_sha256,ts_ms,status,ingested_at) VALUES(?1,'session','codex','alice','codex-session','legacy-ws',?2,?3,'user',?4,?5,?6,?7,?6)",
            rusqlite::params![id,seq,uid,body,hash,ts,status]).unwrap();
        origins.push(json!({"source_db":"tx","old_id":id.to_string(),"source_uid":uid,"body_sha256":hash,"origin":"actual_speech","evidence_ref":format!("synthetic origin {id}"),"host_source_version":format!("legacy-v{id}"),"source_offset":off,"raw_only":status!="active"}));
    }
    drop(c);
    let b=fs::read(&db).unwrap();
    let head=json!({"type":"session_meta","payload":{"id":"codex-session","cwd":ws}}).to_string();
    let pre=msg(1,"pre","user","old raw",1797970087251);
    let talk=msg(2,"talk","user","old actual speech",1797970087252);
    // Original host file >4 MiB, without injecting tool output into formal speech.
    let noise=json!({"type":"response_item","payload":{"type":"function_call_output","output":"PRIVATE-TOOL-NOISE".repeat(4096)}}).to_string();
    let padding=format!("{noise}\n").repeat(80);
    let frozen=format!("{head}\n{padding}{pre}\n{talk}\n");
    assert!(frozen.len()>4*1024*1024);
    let first=format!("{frozen}{}\n",msg(4,"append","assistant","fresh append",1797970087252));
    fs::write(hostcopy.join("frozen.jsonl"),&frozen).unwrap();fs::write(hostcopy.join("first.jsonl"),&first).unwrap();
    // Run operator inspection on the copied prefix before migration.
    let prefix_plan=root.join("prefix-inspection.json");
    fs::write(hostcopy.join(".uc-r2-host-prefix-inspection-copy.json"),serde_json::to_vec(&json!({
        "schema_version":1,"source_copy":true,"host":"codex","session_id":"codex-session","snapshot_sha256":sha(frozen.as_bytes())
    })).unwrap()).unwrap();
    let prefix_body=json!({"schema_version":1,"host":"codex","member":"alice","stable_workspace_id":"WS-synthetic",
        "session_id":"codex-session","source_id":"codex-fixture","encoding":"jsonl","expected_cwd":ws,
        "frozen_cursor":frozen.len(),"cursor_coordinate":"raw_bytes",
        "snapshot":{"relative_path":"frozen.jsonl","sha256":sha(frozen.as_bytes()),"bytes":frozen.len()}});
    fs::write(&prefix_plan,serde_json::to_vec(&prefix_body).unwrap()).unwrap();
    let inspected=if let Ok(bin)=std::env::var("UC_R2_OPERATOR_CONTINUATION_TEST_BIN"){
        let p=std::process::Command::new(bin).args(["--mode","inspect-prefix","--prefix-plan"]).arg(&prefix_plan)
            .arg("--host-source-copy").arg(&hostcopy).output().unwrap();
        assert!(p.status.success(),"{}",String::from_utf8_lossy(&p.stderr));serde_json::from_slice::<Value>(&p.stdout).unwrap()
    }else{console_memory_v2::offline_migrate::inspect_host_prefix(&prefix_plan,&hostcopy).unwrap()};
    assert_eq!(inspected["nativeCandidateCount"],2);
    assert_eq!(inspected["nonCandidateNativeLines"],81);
    assert_eq!(inspected["records"][0]["uid"],"ord:1:id:pre");
    assert_eq!(inspected["records"][0]["bodySha256"],sha(b"old raw"));
    assert!(!inspected.to_string().contains("old raw")&&!inspected.to_string().contains("PRIVATE-TOOL-NOISE")&&!inspected.to_string().contains("registered-synthetic"));
    assert_eq!(inspected["formalOffsetsAndVersionsVerified"],false);
    let manifest=json!({"schema_version":1,"plan_id":"synthetic-continuation-run","migration_now_ms":1798790000000i64,"freeze_cutoff_ms":null,"batch_size":2,
        "sources":[{"label":"tx","relative_path":"tx.sqlite","bytes":b.len(),"sha256":sha(&b),
        "expected_tables":[{"table":"transcript_sessions","rows":1},{"table":"transcript_messages","rows":3}]}],
        "workspaces":[{"key":"ws","abs_path":ws,"display_name":"synthetic registered","owner":"alice","members":[],"evidence_ref":"synthetic exact registered workspace"}],
        "workspace_bindings":[{"source_db":"tx","legacy_workspace":"legacy-ws","workspace_key":"ws","evidence_ref":"synthetic exact binding"}],
        "origins":origins,"continuation_proofs":[{"host":"codex","member":"alice","workspace_key":"ws","session_id":"codex-session","committed_offset":frozen.len(),"evidence_ref":"synthetic frozen cursor"}]});
    let plan=src.join("plan.json");let raw=serde_json::to_vec_pretty(&manifest).unwrap();let plan_hash=sha(&raw);fs::write(&plan,&raw).unwrap();
    fs::write(src.join(".uc-r2-source-copy.json"),serde_json::to_vec(&json!({"schema_version":1,"plan_id":"synthetic-continuation-run","manifest_sha256":plan_hash,"source_copy":true})).unwrap()).unwrap();
    let out=run(RunnerArgs{mode:Mode::Apply,plan:plan.clone(),source_root:src.clone(),dest_root:dest.clone(),anchor_root:anchor.clone()}).unwrap();
    assert_eq!(out["continuationProofsPending"],1);
    let stable={
        let s=MemoryStore::open_with_anchor(dest.join("data"),&anchor,Arc::new(SystemClock)).unwrap();
        s.resolve_workspace_by_path(&ws).unwrap().unwrap().display_id
    };
    let receipt=fs::read(dest.join("migration-receipt.json")).unwrap();let receipt_sha=sha(&receipt);
    fs::write(hostcopy.join(".uc-r2-host-continuation-copy.json"),serde_json::to_vec(&json!({
        "schema_version":1,"plan_id":"synthetic-continuation-run","migration_manifest_sha256":plan_hash,"host":"codex","member":"alice","session_id":"codex-session",
        "source_copy":true,"evidence_ref":"synthetic frozen cursor"})).unwrap()).unwrap();
    let cp=root.join("continuation.json");
    let mut cp_body=json!({"schema_version":1,"plan_id":"synthetic-continuation-run","migration_manifest_sha256":plan_hash,"migration_receipt_sha256":receipt_sha,
        "expected_target_store_id":out["targetStoreId"],"host":"codex","member":"alice","workspace_key":"ws","stable_workspace_id":stable,"session_id":"codex-session","source_id":"codex-fixture","encoding":"jsonl","expected_cwd":ws,
        "frozen_cursor":frozen.len(),"cursor_coordinate":"raw_bytes","cursor_evidence_ref":"synthetic frozen cursor","expected_formal_committed_offset":null,"expected_formal_pending_offset":null,
        "frozen":{"relative_path":"frozen.jsonl","sha256":sha(frozen.as_bytes()),"bytes":frozen.len()},"first":{"relative_path":"first.jsonl","sha256":sha(first.as_bytes()),"bytes":first.len()},"operator_offline_evidence":"synthetic isolated stopped target"});
    fn write(p:&Path,v:&Value){fs::write(p,serde_json::to_vec_pretty(v).unwrap()).unwrap();}
    let validate=|apply|run_host_continuation(ContinuationRunnerArgs{migration_plan:plan.clone(),continuation_plan:cp.clone(),host_source_copy:hostcopy.clone(),dest_root:dest.clone(),anchor_root:anchor.clone(),apply});
    write(&cp,&cp_body);let preflight=validate(false).unwrap();assert_eq!(preflight["verifiedMigratedRows"],2);assert_eq!(preflight["freshAppendRows"],1);
    // Wrong original bytes, stale old cursor and unknown WS ID all fail without installing.
    let orig=cp_body.clone();cp_body["first"]["sha256"]=json!("a".repeat(64));write(&cp,&cp_body);assert!(validate(true).is_err());cp_body=orig.clone();
    cp_body["frozen_cursor"]=json!(frozen.len()-1);write(&cp,&cp_body);assert!(validate(true).is_err());cp_body=orig.clone();
    cp_body["expected_formal_committed_offset"]=json!(200);write(&cp,&cp_body);assert!(validate(true).is_err());cp_body=orig.clone();
    cp_body["stable_workspace_id"]=json!("WS-202701011234-999");write(&cp,&cp_body);assert!(validate(true).is_err());cp_body=orig.clone();
    let rewritten=first.replace("old actual speech","rewritten old body");fs::write(hostcopy.join("first.jsonl"),&rewritten).unwrap();
    cp_body["first"]["sha256"]=json!(sha(rewritten.as_bytes()));cp_body["first"]["bytes"]=json!(rewritten.len());
    write(&cp,&cp_body);assert!(validate(true).is_err());fs::write(hostcopy.join("first.jsonl"),&first).unwrap();cp_body=orig;
    write(&cp,&cp_body);
    let installed=if let Ok(bin)=std::env::var("UC_R2_OPERATOR_CONTINUATION_TEST_BIN"){
        let p=std::process::Command::new(bin).args(["--mode","apply","--migration-plan"]).arg(&plan).arg("--continuation-plan").arg(&cp)
            .arg("--host-source-copy").arg(&hostcopy).arg("--dest-root").arg(&dest).arg("--anchor").arg(&anchor).output().unwrap();
        assert!(p.status.success(),"{}",String::from_utf8_lossy(&p.stderr));serde_json::from_slice::<Value>(&p.stdout).unwrap()
    }else{validate(true).unwrap()};
    assert_eq!(installed["status"],"continuation-proof-installed");
    assert_eq!(validate(true).unwrap()["status"],"continuation-proof-installed");
    let data=dest.join("data");
    let flags=["--allow-write","--auth-token","synthetic-capture-token","--workspace",&ws];
    let args=|body:&str|{use base64::Engine;
        let mut x=codex_req(body,vec![]);
        x.as_object_mut().unwrap().remove("snapshotText");
        x["snapshotBase64"]=json!(base64::engine::general_purpose::STANDARD.encode(body.as_bytes()));x["expectedCwd"]=json!(ws);x};
    {
        let (_srv,addr)=spawn_http_server(&data,&anchor,&flags,true);
        assert_eq!(capture_http(&addr,&args(&frozen)).status,409);
        let r=capture_http(&addr,&args(&first));assert_eq!(r.status,200,"{}",r.body);
        assert_eq!(r.json()["scan"]["replayed"],2);assert_eq!(r.json()["scan"]["newIngested"],1);
        assert!(r.json()["formalCommittedCursor"].as_i64().unwrap()>200);
        let read=rows(&data,"SELECT f.source_uid,f.source_version,f.source_status,t.body FROM formal_capture_sources f JOIN transcript_entries t ON f.transcript_internal_id=t.internal_id ORDER BY f.transcript_internal_id");
        assert_eq!(read.len(),4);assert!(read.iter().any(|r|r[0]=="ord:3:id:inactive"&&r[2]=="superseded"));assert!(read.iter().any(|r|r[0]=="ord:2:id:talk"&&r[1]=="legacy-v102"));
    }
    let _guard=();
    let mut command=Command::new(env!("CARGO_BIN_EXE_console-memory-v2-mcp"));
    command.env("UC_MEMORY_V2_ENABLE_ISOLATED_HOST_CAPTURE","1").args(["--member","alice","--workspace",&stable,"--allow-write","--data-dir"]).arg(&data)
      .arg("--anchor-dir").arg(&anchor).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut guard=ChildGuard::new(command.spawn().unwrap());let mut w=guard.child.stdin.take().unwrap();let mut r=BufReader::new(guard.child.stdout.take().unwrap());
    let append=format!("{first}{}\n",msg(5,"final","user","next native append",1797970087252));
    let response=rpc(&mut r,&mut w,1,"tools/call",json!({"name":"memory_host_capture_snapshot","arguments":args(&append)}));
    assert_eq!(response["result"]["structuredContent"]["scan"]["newIngested"],1,"{response}");
    assert_eq!(rows(&data,"SELECT COUNT(*) FROM formal_capture_sources")[0][0],"5");
}
#[test]
fn operator_migration_native_agy_and_dsh_zstd_continuation() {
    use console_memory_v2::offline_migrate::{run,Mode,RunnerArgs,run_host_continuation,ContinuationRunnerArgs};
    use console_memory_v2::{MemoryStore,SystemClock};
    use console_memory_v2::host_capture_adapter::snapshot_sha256 as sha;
    use std::{fs,sync::Arc};
    for host in ["antigravity","dsh"]{
        let tmp=TempDir::new().unwrap();let root=tmp.path();let src=root.join("legacy-copy");let hostcopy=root.join("host-copy");
        let dest=root.join("dest");let anchor=root.join("anchor");fs::create_dir(&src).unwrap();fs::create_dir(&hostcopy).unwrap();
        let ws=root.join("synthetic-native").to_string_lossy().replace('\\',"/");
        let session=format!("{host}-session");let source_id=format!("{host}-source");
        let (encoding,uid,old,new,cwd,ext)=if host=="antigravity"{
            let old=format!("{}\n",json!({"type":"USER_INPUT","source":"USER_EXPLICIT","step_index":1,"created_at":"2026-12-22T20:08:07.252Z","content":"<USER_REQUEST>old native</USER_REQUEST>"}));
            let new=format!("{}\n",json!({"type":"PLANNER_RESPONSE","source":"MODEL","step_index":2,"created_at":"2026-12-22T20:08:07.253Z","content":"fresh native","thinking":"excluded thinking"}));
            ("jsonl","step:1",old.into_bytes(),new.into_bytes(),None,"jsonl")
        }else{
            let head=json!({"type":"session","version":4,"id":session,"cwd":ws});
            let old=json!({"type":"user/message","seq":1,"time":1797970087252i64,"data":{"id":"u1","source":{"kind":"user"},"content":"old native"}});
            let new=json!({"type":"assistant/message","seq":2,"time":1797970087253i64,"data":{"message":{"id":"a2","role":"assistant","source":{"replayState":{"response":{"stopReason":"stop"}}},"content":[{"type":"text","text":"fresh native"}]}}});
            ("zstd","seq:1:id:u1",raw_frame(format!("{head}\n{old}\n").as_bytes()),raw_frame(format!("{new}\n").as_bytes()),Some(ws.clone()),"jsonl.zstd")
        };
        let frozen=old;let mut first=frozen.clone();first.extend_from_slice(&new);
        let frozen_path=format!("frozen.{ext}");let first_path=format!("first.{ext}");
        fs::write(hostcopy.join(&frozen_path),&frozen).unwrap();fs::write(hostcopy.join(&first_path),&first).unwrap();
        let db=src.join("tx.sqlite");let c=rusqlite::Connection::open(&db).unwrap();
        c.execute_batch(include_str!("../../console-memory-v2/tests/fixtures/legacy_migration/tracked_transcripts.sql")).unwrap();
        c.execute_batch("DELETE FROM transcript_messages;DELETE FROM transcript_sessions;").unwrap();
        c.execute("INSERT INTO transcript_sessions(session_key,host,agent_id,session_id,workspace_key,msg_count,created_at,updated_at) VALUES('session',?1,'alice',?2,'legacy-ws',1,1797970087252,1797970087252)",rusqlite::params![host,session]).unwrap();
        let bh=sha(b"old native");
        c.execute("INSERT INTO transcript_messages(id,session_key,host,agent_id,session_id,workspace_key,msg_seq,msg_uid,role,body,body_sha256,ts_ms,status,ingested_at) VALUES(101,'session',?1,'alice',?2,'legacy-ws',1,?3,'user','old native',?4,?5,'active',1797970087252)",rusqlite::params![host,session,uid,bh,if host=="antigravity"{1797970447252i64}else{1797970087252i64}]).unwrap();
        drop(c);let b=fs::read(&db).unwrap();
        let mut manifest=json!({"schema_version":1,"plan_id":"synthetic-native-continuation","migration_now_ms":1798790000000i64,"freeze_cutoff_ms":1798790000000i64,"batch_size":2,
            "sources":[{"label":"tx","relative_path":"tx.sqlite","bytes":b.len(),"sha256":sha(&b),"expected_tables":[{"table":"transcript_sessions","rows":1},{"table":"transcript_messages","rows":1}]}],
            "workspaces":[{"key":"ws","abs_path":ws,"display_name":"native synthetic","owner":"alice","members":[],"evidence_ref":"native registered"}],
            "workspace_bindings":[{"source_db":"tx","legacy_workspace":"legacy-ws","workspace_key":"ws","evidence_ref":"native registered binding"}],
            "origins":[{"source_db":"tx","old_id":"101","source_uid":uid,"body_sha256":bh,"origin":"actual_speech","evidence_ref":"explicit native origin","host_source_version":"legacy-native-v1","source_offset":10,"raw_only":false}],
            "continuation_proofs":[{"host":host,"member":"alice","workspace_key":"ws","session_id":session,"committed_offset":frozen.len(),"evidence_ref":"native frozen cursor"}]});
        if host=="antigravity"{let o=&mut manifest["origins"][0];o["verified_event_time_ms"]=json!(1797970087252i64);o["legacy_event_time_ms"]=json!(1797970447252i64);o["source_time_source"]=json!("agy_transcript.created_at");o["time_evidence_ref"]=json!("synthetic exact native created_at hash");o["verified_source_role"]=json!("user");o["verified_source_sequence"]=json!(1);}
        let plan=src.join("plan.json");let raw=serde_json::to_vec_pretty(&manifest).unwrap();let ph=sha(&raw);fs::write(&plan,&raw).unwrap();
        fs::write(src.join(".uc-r2-source-copy.json"),serde_json::to_vec(&json!({"schema_version":1,"plan_id":"synthetic-native-continuation","manifest_sha256":ph,"source_copy":true})).unwrap()).unwrap();
        let out=run(RunnerArgs{mode:Mode::Apply,plan:plan.clone(),source_root:src, dest_root:dest.clone(),anchor_root:anchor.clone()}).unwrap();
        let stable={let s=MemoryStore::open_with_anchor(dest.join("data"),&anchor,Arc::new(SystemClock)).unwrap();
            if host=="antigravity"{
                let actual:(i64,String)=s.transcript().query_row("SELECT event_time_ms,time_source FROM formal_capture_sources",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();assert_eq!(actual,(1797970087252i64,"agy_transcript.created_at".into()));
                let legacy:i64=s.core().query_row("SELECT legacy_event_time FROM lane4_tx_source_metadata",[],|r|r.get(0)).unwrap();assert_eq!(legacy,1797970447252i64);
            }
            s.resolve_workspace_by_path(&ws).unwrap().unwrap().display_id};
        fs::write(hostcopy.join(".uc-r2-host-continuation-copy.json"),serde_json::to_vec(&json!({"schema_version":1,"plan_id":"synthetic-native-continuation","migration_manifest_sha256":ph,"host":host,"member":"alice","session_id":session,"source_copy":true,"evidence_ref":"native frozen cursor"})).unwrap()).unwrap();
        let cp=root.join("continuation.json");let receipt=fs::read(dest.join("migration-receipt.json")).unwrap();
        fs::write(&cp,serde_json::to_vec_pretty(&json!({"schema_version":1,"plan_id":"synthetic-native-continuation","migration_manifest_sha256":ph,"migration_receipt_sha256":sha(&receipt),"expected_target_store_id":out["targetStoreId"],
            "host":host,"member":"alice","workspace_key":"ws","stable_workspace_id":stable,"session_id":session,"source_id":source_id,"encoding":encoding,"expected_cwd":cwd,
            "frozen_cursor":frozen.len(),"cursor_coordinate":"raw_bytes","cursor_evidence_ref":"native frozen cursor","expected_formal_committed_offset":null,"expected_formal_pending_offset":null,
            "frozen":{"relative_path":frozen_path,"sha256":sha(&frozen),"bytes":frozen.len()},"first":{"relative_path":first_path,"sha256":sha(&first),"bytes":first.len()},"operator_offline_evidence":"synthetic stopped target"})).unwrap()).unwrap();
        let installed=if let Ok(bin)=std::env::var("UC_R2_OPERATOR_CONTINUATION_TEST_BIN"){
            let p=Command::new(bin).args(["--mode","apply","--migration-plan"]).arg(&plan).arg("--continuation-plan").arg(&cp).arg("--host-source-copy").arg(&hostcopy).arg("--dest-root").arg(&dest).arg("--anchor").arg(&anchor).output().unwrap();
            assert!(p.status.success(),"{host} {}",String::from_utf8_lossy(&p.stderr));serde_json::from_slice::<Value>(&p.stdout).unwrap()
        } else {run_host_continuation(ContinuationRunnerArgs{migration_plan:plan,continuation_plan:cp,host_source_copy:hostcopy,dest_root:dest.clone(),anchor_root:anchor.clone(),apply:true}).unwrap()};
        assert_eq!(installed["verifiedMigratedRows"],1,"{host} {installed}");
        let data=dest.join("data");let (_srv,addr)=spawn_http_server(&data,&anchor,&["--allow-write","--auth-token","synthetic-capture-token","--workspace",&stable],true);
        let req=if host=="dsh"{json!({"host":host,"sourceId":source_id,"sessionId":session,"encoding":encoding,"snapshotBytes":first,"expectedCwd":ws})}
        else{json!({"host":host,"sourceId":source_id,"sessionId":session,"encoding":encoding,"snapshotText":String::from_utf8(first).unwrap()})};
        let got=capture_http(&addr,&req);assert_eq!(got.status,200,"{host} {}",got.body);
        assert_eq!(got.json()["scan"]["replayed"],1);assert_eq!(got.json()["scan"]["newIngested"],1);
        assert_eq!(rows(&data,"SELECT COUNT(*) FROM formal_capture_sources")[0][0],"2");
        assert_eq!(rows(&data,"SELECT source_version FROM formal_capture_sources WHERE source_offset=10")[0][0],"legacy-native-v1");
    }
}

#[test]
fn large_capture_raw_limit_rejects_and_ordinary_route_remains_small(){
    use base64::Engine;
    let tmp=TempDir::new().unwrap();
    let data=tmp.path().join("data");let anchor=tmp.path().join("anchor");
    let flags=["--allow-write","--auth-token","synthetic-capture-token","--workspace","synthetic"];
    let (_srv,addr)=spawn_http_server(&data,&anchor,&flags,true);
    let oversized=vec![b'x';console_memory_v2::host_capture_adapter::PUSH_MAX_RAW_BYTES+1];
    let args=json!({"host":"codex","sourceId":"cap-limit","sessionId":"cap-limit","encoding":"jsonl",
        "snapshotBase64":base64::engine::general_purpose::STANDARD.encode(&oversized)});
    let reply=capture_http(&addr,&args);
    assert_eq!(reply.status,400,"{}",reply.body);
    let small_over="x".repeat(console_memory_v2::compat::json::MAX_REQUEST_BYTES+1);
    assert_eq!(send_http(&addr,"POST","/unknown",AUTH,&small_over).status,413);
    // No token: reject before the large body need be sent.
    let mut stream=TcpStream::connect(&addr).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    write!(stream,"POST /v2/capture/host-snapshot HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: 16777216\r\n\r\n").unwrap();
    stream.flush().unwrap();
    let mut response=String::new();stream.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 401"),"{response}");
}

#[test]
fn codex_native_agents_wrapper_filtered_but_user_quotes_retained(){
    let tmp=TempDir::new().unwrap();let data=tmp.path().join("data");let anchor=tmp.path().join("anchor");
    let flags=["--allow-write","--auth-token","synthetic-capture-token","--workspace","synthetic"];
    let (_srv,addr)=spawn_http_server(&data,&anchor,&flags,true);
    let head=json!({"type":"session_meta","payload":{"id":"codex-session","cwd":"D:\\synthetic"}});
    let native="# AGENTS.md instructions for D:\\synthetic\n\n<INSTRUCTIONS>\nPRIVATE-AGENTS-CONTENTS\n</INSTRUCTIONS>";
    let ordinary="# AGENTS.md instructions for a sample\nHow do I write this file?";
    let quote=format!("Could you explain this example?\n{native}");
    let partial=format!("{native}\nI have a real user question");
    let tool=msg(1,"injected","user",native,1797970087252);
    let user=msg(2,"ordinary","user",ordinary,1797970087253);
    let quoted=msg(3,"quote","user",&quote,1797970087254);
    let trailing=msg(4,"trailing","user",&partial,1797970087255);
    let mut two:Value=serde_json::from_str(&msg(5,"injected-two","user",native,1797970087256)).unwrap();
    two["payload"]["content"].as_array_mut().unwrap().push(json!({"type":"input_text","text":"<environment_context>\nPRIVATE-ENV\n</environment_context>"}));
    let mut extra=two.clone();extra["ordinal"]=json!(6);extra["payload"]["id"]=json!("real-extra");
    extra["payload"]["content"].as_array_mut().unwrap().push(json!({"type":"input_text","text":"my actual request"}));
    let raw=format!("{head}\n{tool}\n{user}\n{quoted}\n{trailing}\n{two}\n{extra}\n");
    let a=console_memory_v2::host_capture_adapter::IsolatedHostCaptureAdapter::with_source(console_memory_v2::host_capture_adapter::PushedSnapshot{identity:"synthetic-agents-wrapper".into(),bytes:raw.as_bytes().to_vec()});
    let req=console_memory_v2::host_capture_adapter::CaptureRequest{relative_path:"synthetic.jsonl".into(),config:console_memory_v2::lane4_host_capture::HostCaptureConfig{host:console_memory_v2::lane4_host_capture::HostKind::Codex,member:"alice".into(),workspace:"synthetic".into(),session_id:"codex-session".into(),freeze_cutoff_ms:None,fail_after_n_ingests:None},options:Default::default()};
    let projection=a.inspect_verified(&req,&[]).unwrap();
    assert_eq!(projection.inspected_records.len(),4);
    assert!(projection.inspected_records.iter().all(|r|r.source_uid!="ord:1:id:injected"&&r.source_uid!="ord:5:id:injected-two"));
    let reply=capture_http(&addr,&codex_req(&raw,vec![]));assert_eq!(reply.status,200,"{}",reply.body);
    let entries=rows(&data,"SELECT f.source_uid,t.body FROM formal_capture_sources f JOIN transcript_entries t ON t.internal_id=f.transcript_internal_id ORDER BY f.transcript_internal_id");
    assert_eq!(entries.len(),4);
    assert_eq!(entries[0][1],ordinary);assert_eq!(entries[1][1],quote);assert_eq!(entries[2][1],partial);assert!(entries[3][1].ends_with("my actual request"));
}

#[test]
fn operator_dsh_verified_legacy_raw_exclusion_remains_immutable_on_append(){
    use console_memory_v2::offline_migrate::{run,Mode,RunnerArgs,run_host_continuation,ContinuationRunnerArgs};
    use console_memory_v2::{MemoryStore,SystemClock};
    use console_memory_v2::host_capture_adapter::snapshot_sha256 as sha;
    use std::{fs,sync::Arc};
    let tmp=TempDir::new().unwrap();let root=tmp.path();
    let src=root.join("legacy-copy");let hostcopy=root.join("host-copy");let dest=root.join("dest");let anchor=root.join("anchor");
    fs::create_dir(&src).unwrap();fs::create_dir(&hostcopy).unwrap();
    let ws=root.join("registered-synthetic").to_string_lossy().replace('\\',"/");
    let sid="dsh-legacy-raw";let source="native-dsh-source";
    let header=json!({"type":"session","version":4,"id":sid,"cwd":ws}).to_string();
    let old=json!({"type":"user/message","seq":1,"time":1797970087252i64,"data":{"id":"u1","source":{"kind":"user"},"content":"old normal"}}).to_string();
    let omitted=json!({"type":"user/message","seq":2,"time":1797970087253i64,"data":{"id":"legacy-item","source":{"kind":"user","rpcId":"office-v2-legacy-delivery"},"content":"old raw historical evidence"}}).to_string();
    let new=json!({"type":"user/message","seq":3,"time":1797970087254i64,"data":{"id":"u3","source":{"kind":"user"},"content":"new normal"}}).to_string();
    let base=format!("{header}\n{old}\n");
    let frozen=raw_frame(format!("{base}{omitted}\n").as_bytes());
    let first=frozen.clone(); // No new ordinary row at cutover: raw offset is highest.
    let exclusion=json!({"old_id":"102","source_uid":"seq:2:id:legacy-item","source_offset":500,"body_sha256":sha(b"old raw historical evidence"),"record_sha256":sha(omitted.as_bytes()),
        "original_line":3,"decoded_start":base.len(),"decoded_end":base.len()+omitted.len()+1,"evidence_ref":"synthetic operator native raw exclusion"});
    fs::write(hostcopy.join("frozen.jsonl.zstd"),&frozen).unwrap();fs::write(hostcopy.join("first.jsonl.zstd"),&first).unwrap();
    let db=src.join("tx.sqlite");let c=rusqlite::Connection::open(&db).unwrap();
    c.execute_batch(include_str!("../../console-memory-v2/tests/fixtures/legacy_migration/tracked_transcripts.sql")).unwrap();
    c.execute_batch("DELETE FROM transcript_messages;DELETE FROM transcript_sessions;").unwrap();
    c.execute("INSERT INTO transcript_sessions(session_key,host,agent_id,session_id,workspace_key,msg_count,created_at,updated_at) VALUES('session','dsh','alice',?1,'legacy-ws',2,1797970087252,1797970087253)",[sid]).unwrap();
    for (id,seq,uid,body,ts) in [(101,1,"seq:1:id:u1","old normal",1797970087252i64),(102,2,"seq:2:id:legacy-item","old raw historical evidence",1797970087253i64)]{
        c.execute("INSERT INTO transcript_messages(id,session_key,host,agent_id,session_id,workspace_key,msg_seq,msg_uid,role,body,body_sha256,ts_ms,status,ingested_at) VALUES(?1,'session','dsh','alice',?2,'legacy-ws',?3,?4,'user',?5,?6,?7,'active',?7)",
            rusqlite::params![id,sid,seq,uid,body,sha(body.as_bytes()),ts]).unwrap();
    }drop(c);let b=fs::read(&db).unwrap();
    let manifest=json!({"schema_version":1,"plan_id":"legacy-raw-continuation","migration_now_ms":1798790000000i64,"freeze_cutoff_ms":1798790000000i64,"batch_size":2,
      "sources":[{"label":"tx","relative_path":"tx.sqlite","bytes":b.len(),"sha256":sha(&b),"expected_tables":[{"table":"transcript_sessions","rows":1},{"table":"transcript_messages","rows":2}]}],
      "workspaces":[{"key":"ws","abs_path":ws,"display_name":"synthetic registered","owner":"alice","members":[],"evidence_ref":"registered native"}],
      "workspace_bindings":[{"source_db":"tx","legacy_workspace":"legacy-ws","workspace_key":"ws","evidence_ref":"registered legacy"}],
      "origins":[{"source_db":"tx","old_id":"101","source_uid":"seq:1:id:u1","body_sha256":sha(b"old normal"),"origin":"actual_speech","evidence_ref":"verified old ordinary","host_source_version":"old-v1","source_offset":10,"raw_only":false},
      {"source_db":"tx","old_id":"102","source_uid":"seq:2:id:legacy-item","body_sha256":sha(b"old raw historical evidence"),"origin":"actual_speech","evidence_ref":"verified old raw","host_source_version":"old-v2","source_offset":500,"raw_only":true}],
      "continuation_proofs":[{"host":"dsh","member":"alice","workspace_key":"ws","session_id":sid,"committed_offset":frozen.len(),"evidence_ref":"frozen cursor"}]});
    let plan=src.join("plan.json");let raw=serde_json::to_vec_pretty(&manifest).unwrap();let ph=sha(&raw);fs::write(&plan,&raw).unwrap();
    fs::write(src.join(".uc-r2-source-copy.json"),serde_json::to_vec(&json!({"schema_version":1,"plan_id":"legacy-raw-continuation","manifest_sha256":ph,"source_copy":true})).unwrap()).unwrap();
    let out=run(RunnerArgs{mode:Mode::Apply,plan:plan.clone(),source_root:src,dest_root:dest.clone(),anchor_root:anchor.clone()}).unwrap();
    let stable={let s=MemoryStore::open_with_anchor(dest.join("data"),&anchor,Arc::new(SystemClock)).unwrap();s.resolve_workspace_by_path(&ws).unwrap().unwrap().display_id};
    fs::write(hostcopy.join(".uc-r2-host-continuation-copy.json"),serde_json::to_vec(&json!({"schema_version":1,"plan_id":"legacy-raw-continuation","migration_manifest_sha256":ph,"host":"dsh","member":"alice","session_id":sid,"source_copy":true,"evidence_ref":"frozen cursor"})).unwrap()).unwrap();
    let cp=root.join("continuation.json");let receipt=fs::read(dest.join("migration-receipt.json")).unwrap();
    let mut body=json!({"schema_version":1,"plan_id":"legacy-raw-continuation","migration_manifest_sha256":ph,"migration_receipt_sha256":sha(&receipt),"expected_target_store_id":out["targetStoreId"],
      "host":"dsh","member":"alice","workspace_key":"ws","stable_workspace_id":stable,"session_id":sid,"source_id":source,"encoding":"zstd","expected_cwd":ws,
      "frozen_cursor":frozen.len(),"cursor_coordinate":"raw_bytes","cursor_evidence_ref":"frozen cursor","expected_formal_committed_offset":null,"expected_formal_pending_offset":null,
      "frozen":{"relative_path":"frozen.jsonl.zstd","sha256":sha(&frozen),"bytes":frozen.len()},"first":{"relative_path":"first.jsonl.zstd","sha256":sha(&first),"bytes":first.len()},"operator_offline_evidence":"synthetic stopped target"});
    let validate=|v:&Value,apply|{fs::write(&cp,serde_json::to_vec_pretty(v).unwrap()).unwrap();run_host_continuation(ContinuationRunnerArgs{migration_plan:plan.clone(),continuation_plan:cp.clone(),host_source_copy:hostcopy.clone(),dest_root:dest.clone(),anchor_root:anchor.clone(),apply})};
    assert!(validate(&body,false).is_err());
    body["legacy_raw_exclusions"]=json!([exclusion.clone()]);let good=body.clone();
    body["legacy_raw_exclusions"][0]["source_offset"]=json!(501);assert!(validate(&body,false).is_err());
    body=good.clone();body["legacy_raw_exclusions"][0]["record_sha256"]=json!("0".repeat(64));assert!(validate(&body,false).is_err());
    body=good.clone();body["legacy_raw_exclusions"][0]["old_id"]=json!("101");assert!(validate(&body,false).is_err());
    body=good;
    assert_eq!(validate(&body,false).unwrap()["verifiedLegacyRawExclusions"],1);
    let installed=if let Ok(bin)=std::env::var("UC_R2_OPERATOR_CONTINUATION_TEST_BIN"){let p=Command::new(bin).args(["--mode","apply","--migration-plan"]).arg(&plan).arg("--continuation-plan").arg(&cp).arg("--host-source-copy").arg(&hostcopy).arg("--dest-root").arg(&dest).arg("--anchor").arg(&anchor).output().unwrap();assert!(p.status.success(),"{}",String::from_utf8_lossy(&p.stderr));serde_json::from_slice::<Value>(&p.stdout).unwrap()}else{validate(&body,true).unwrap()};
    assert_eq!(installed["verifiedMigratedRows"],2);assert_eq!(installed["verifiedLegacyRawExclusions"],1);
    let data=dest.join("data");let (_srv,addr)=spawn_http_server(&data,&anchor,&["--allow-write","--auth-token","synthetic-capture-token","--workspace",&stable],true);
    let args=|raw:&[u8]|json!({"host":"dsh","sessionId":sid,"sourceId":source,"encoding":"zstd","snapshotBytes":raw,"expectedCwd":ws});
    let r=capture_http(&addr,&args(&first));assert_eq!(r.status,200,"{}",r.body);assert_eq!(r.json()["scan"]["newIngested"],0);assert_eq!(r.json()["scan"]["replayed"],1);
    assert_eq!(r.json()["formalCommittedCursor"],500);assert_eq!(r.json()["formalPendingCursor"],500);
    let mut first_append=first.clone();first_append.extend(raw_frame(format!("{new}\n").as_bytes()));
    let r=capture_http(&addr,&args(&first_append));assert_eq!(r.status,200,"{}",r.body);assert_eq!(r.json()["scan"]["newIngested"],1);assert!(r.json()["formalCommittedCursor"].as_i64().unwrap()>500);
    let next=json!({"type":"user/message","seq":4,"time":1797970087255i64,"data":{"id":"u4","source":{"kind":"user"},"content":"later normal"}});
    let mut appended=first_append.clone();appended.extend(raw_frame(format!("{next}\n").as_bytes()));
    let r=capture_http(&addr,&args(&appended));assert_eq!(r.status,200,"{}",r.body);assert_eq!(r.json()["scan"]["newIngested"],1);
    let before=rows(&data,"SELECT f.source_uid,f.source_status,t.capture_mode,t.origin_classification,f.source_version FROM formal_capture_sources f JOIN transcript_entries t ON t.internal_id=f.transcript_internal_id ORDER BY f.transcript_internal_id");
    assert_eq!(before.len(),4);assert_eq!(before[1],vec!["seq:2:id:legacy-item","active","raw","actual_speech","old-v2"]);
    let mut changed=raw_frame(format!("{base}{}\n",omitted.replace("old raw historical evidence","tampered")).as_bytes());changed.extend(raw_frame(format!("{new}\n").as_bytes()));
    assert_eq!(capture_http(&addr,&args(&changed)).status,409);
    let mut omitted_again=args(&appended);
    let proof_ref=format!("dsh-office-v2:{}:{}:{}",sha(b"legacy-delivery"),sha(b"legacy-msg"),sha(b"legacy-item"));
    omitted_again["machineEvidence"]=json!([{"line":3,"recordSha256":sha(omitted.as_bytes()),"envelope":"old raw historical evidence","evidenceRef":proof_ref}]);
    assert_eq!(capture_http(&addr,&omitted_again).status,409);
    let after=rows(&data,"SELECT f.source_uid,f.source_status,t.capture_mode,t.origin_classification,f.source_version FROM formal_capture_sources f JOIN transcript_entries t ON t.internal_id=f.transcript_internal_id ORDER BY f.transcript_internal_id");
    assert_eq!(after,before);
}
