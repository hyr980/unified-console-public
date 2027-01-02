use console_memory_v2_service::parse_loopback_bind;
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


#[test]
fn desktop_owner_isolation_and_lifecycle(){
    use console_memory_v2::{MemoryStore,Prefix,SystemClock};
    use console_memory_v2::lane_onnx::artifact_sha256;
    use console_memory_v2::lane2_maint as mt;
    use std::sync::Arc;
    let tmp=TempDir::new().unwrap();let data=tmp.path().join("data");let anchor=tmp.path().join("anchors");
    let (wa,wb,first,bm,vr)={
        let mut s=MemoryStore::open_with_anchor(&data,&anchor,Arc::new(SystemClock)).unwrap();
        let pa=tmp.path().join("alpha");let pb=tmp.path().join("beta");
        std::fs::create_dir_all(&pa).unwrap();std::fs::create_dir_all(&pb).unwrap();
        let a=s.create_workspace("alice",pa.to_str().unwrap(),"alpha").unwrap();
        let b=s.create_workspace("bob",pb.to_str().unwrap(),"beta").unwrap();
        let first=s.create_workspace_memory("alice",a.internal_id,Prefix::St,"synthetic alice memory").unwrap();
        let bm=s.create_workspace_memory("bob",b.internal_id,Prefix::St,"synthetic bob memory").unwrap();
        let vr=s.get_version(bm.version_internal_id.unwrap()).unwrap().unwrap().display_id;
        s.set_heat(first.internal_id,0.2).unwrap();
        let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        s.core().execute("INSERT OR REPLACE INTO lane1_heat(object_internal_id,updated_at_ms,last_heat) VALUES(?1,?2,0.2)",rusqlite::params![first.internal_id,now]).unwrap();
        mt::register_memory_for_maintenance(&mut s,first.internal_id,"alice",&a.display_id,true,now).unwrap();
        s.core().execute("INSERT INTO lane2_maint_batches(batch_id,lease_id,fencing_token,grant_id,actor_member,actor_session_id,bucket_member,bucket_workspace,task_kind,decision_kind,reason,evidence_refs,item_count,char_count,status,started_at_ms,finished_at_ms) VALUES('held-fixture','past-lease',1,'past-grant','bob','past-session','bob',?1,'review','conflict_hold','synthetic conflict','[]',1,10,'completed',?2,?2)",rusqlite::params![b.display_id,now]).unwrap();
        s.core().execute("INSERT INTO lane2_maint_conflict_holds(batch_id,idempotency_key,task_kind,bucket_key,item_id,item_version,held_at_ms) VALUES('held-fixture','synthetic-held-pin','review','synthetic-bucket',?1,'synthetic-pin',?2)",rusqlite::params![bm.internal_id,now]).unwrap();
        (a.display_id,b.display_id,first.display_id,bm.display_id,vr)
    };
    let ready=tmp.path().join("ready");let registry=tmp.path().join("registry.json");
    let alice="synthetic-alice-credential-000000001";
    let sup="synthetic-supervisor-credential-00003";
    let desktop="synthetic-desktop-credential-00000004";
    let reg=json!({"schemaVersion":1,"desktopTokenSha256":artifact_sha256(desktop.as_bytes()),"allowedOrigins":["http://tauri.localhost"],"principals":[{"id":"a","tokenSha256":artifact_sha256(alice.as_bytes()),"member":"alice","workspace":wa,"kind":"ordinary","allowWrite":true}]});
    std::fs::write(&registry,reg.to_string()).unwrap();
    let mut child=ChildGuard::new(Command::new(env!("CARGO_BIN_EXE_console-memory-v2-http"))
      .args(["--bind","127.0.0.1:0","--data-dir"]).arg(&data).arg("--anchor-dir").arg(&anchor).arg("--ready-file").arg(&ready)
      .env("UC_MEMORY_V2_PRINCIPALS_FILE",&registry).env("UC_MEMORY_V2_SUPERVISOR_TOKEN",sup)
      .env_remove("UC_MEMORY_V2_SUPERVISOR_TOKEN_FILE").stdout(Stdio::null()).spawn().unwrap());
    let deadline=Instant::now()+Duration::from_secs(15);
    let addr=loop{assert!(Instant::now()<deadline,"startup timeout");if let Ok(s)=std::fs::read_to_string(&ready){if let Some(a)=s.trim().strip_prefix("http://"){break a.to_string()}}
      assert!(child.child.try_wait().unwrap().is_none(),"service quit before readiness");std::thread::sleep(Duration::from_millis(25));};
    let aa=format!("Bearer {alice}");let dd=format!("Bearer {desktop}");let ss=format!("Bearer {sup}");
    let a=[("Authorization",aa.as_str())];let d=[("Authorization",dd.as_str())];let sup=[("Authorization",ss.as_str())];
    let req=|method:&str,target:&str,body:Value| {let payload=if method=="GET"{String::new()}else{body.to_string()};let r=send_http(&addr,method,&format!("/v2/desktop/{target}"),&d,&payload);assert_eq!(r.status,200,"{target}: {}",r.body);r.json()};
    assert_eq!(req("GET","profile",json!(null))["profiles"][0]["key"],"desktop");
    assert_eq!(req("POST","maintenance/workspace_list",json!({}))["workspaces"].as_array().unwrap().len(),2);
    assert_eq!(send_http(&addr,"GET","/v2/desktop/list",&a,"").status,401);
    assert_eq!(send_http(&addr,"GET","/v2/desktop/list",&sup,"").status,401);
    assert_eq!(send_http(&addr,"GET","/v2/list",&d,"").status,401);
    assert!(send_http(&addr,"GET",&format!("/v2/get?id={bm}"),&a,"").status>=400);
    let list=req("GET","list?limit=100",json!(null)).to_string();
    assert!(list.contains(&bm)&&list.contains(&first),"{list}");
    let filtered=req("GET",&format!("list?workspace={wb}&member=bob"),json!(null)).to_string();
    assert!(filtered.contains(&bm)&&!filtered.contains(&first),"{filtered}");
    let v=req("GET",&format!("get?id={bm}"),json!(null));
    let edit=json!({"id":bm,"body":"synthetic owner corrected","expectedVersion":v["version"],"expectedRevision":v["revision"]});
    assert_eq!(send_http(&addr,"POST","/v2/desktop/edit",&d,&json!({"id":bm,"body":"missing CAS"}).to_string()).status,400);
    let v=req("POST","edit",edit.clone())["item"].clone();
    assert_eq!(send_http(&addr,"POST","/v2/desktop/edit",&d,&edit.to_string()).status,409);
    let restore=json!({"historyId":vr,"expectedVersion":v["version"],"expectedRevision":v["revision"]});
    req("POST",&format!("items/{bm}/history/restore"),restore);
    assert_eq!(req("GET",&format!("get?id={bm}"),json!(null))["body"],"synthetic bob memory");
    let denied=[("Authorization",dd.as_str()),("Origin","http://tauri.localhost")];
    assert!(send_http(&addr,"OPTIONS","/v2/desktop/list",&denied,"").status>=400);
    assert!(send_http(&addr,"GET","/v2/desktop/list",&denied,"").status>=400);
    assert!(send_http(&addr,"GET","/v2/desktop/list",&[d[0],("X-UC-Member","bob")],"").status>=400);
    assert!(send_http(&addr,"POST","/v2/desktop/mcp",&d,"{}").status>=400);
    assert!(send_http(&addr,"POST","/v2/desktop/maintenance/maintenance_lease_acquire",&d,"{}").status>=400);
    let ins=req("POST","maintenance/maintenance_inspect",json!({}));
    assert_eq!(ins["holds"][0]["batchId"],"held-fixture","{ins}");
    let hold=json!({"batchId":"held-fixture","member":"bob","workspace":wb,"taskKind":"review","reason":"synthetic owner confirmed evidence","evidenceRefs":["synthetic-source"]});
    let mut wrong=hold.clone();wrong["workspace"]=json!(wa);
    assert_eq!(send_http(&addr,"POST","/v2/desktop/maintenance/maintenance_conflict_resume",&d,&wrong.to_string()).status,404);
    let r=req("POST","maintenance/maintenance_conflict_resume",hold.clone());
    assert_eq!(r["resumedItems"],1);assert_eq!(r["automaticStarted"],false);
    assert_eq!(send_http(&addr,"POST","/v2/desktop/maintenance/maintenance_conflict_resume",&d,&hold.to_string()).status,404);
    let pins=req("POST","maintenance/maintenance_task_candidates",json!({"kind":"consolidate","member":"alice","workspace":wa}));
    let pin=pins["items"][0].clone();assert_eq!(pin["id"],first,"{pins}");
    let enqueue=json!({"kind":"consolidate","member":"alice","workspace":wa,"requestId":"owner-fixture","candidates":[pin]});
    assert_eq!(req("POST","maintenance/maintenance_task_create",enqueue.clone())["automaticStarted"],false);
    req("POST","maintenance/maintenance_task_create",enqueue);
    let dashboard=req("POST","maintenance/maintenance_inspect",json!({}));
    assert_eq!(dashboard["activeLease"],false);
    assert_eq!(dashboard["policy"]["editable"],false);
    assert_eq!(dashboard["policy"]["consolidateMinCandidates"],100);
    assert_eq!(dashboard["receipts"][0]["requestId"],"desktop:owner-fixture");
    assert_eq!(dashboard["receipts"][0]["pendingCount"],1);
    assert_eq!(dashboard["batches"][0]["batchId"],"held-fixture");
    let filtered=req("POST","maintenance/maintenance_inspect",json!({"workspace":wb,"taskKind":"review"}));
    assert_eq!(filtered["receipts"],json!([]));assert_eq!(filtered["batches"][0]["batchId"],"held-fixture");
    let filtered=req("POST","maintenance/maintenance_inspect",json!({"workspace":wa,"taskKind":"consolidate"}));
    assert_eq!(filtered["batches"],json!([]));assert_eq!(filtered["receipts"][0]["requestId"],"desktop:owner-fixture");
    assert_eq!(send_http(&addr,"POST","/internal/supervisor/shutdown",&sup,"").status,200);
    assert!(child.child.wait().unwrap().success());
    let s=MemoryStore::open_with_anchor(&data,&anchor,Arc::new(SystemClock)).unwrap();
    let owner:String=s.core().query_row("SELECT actor_member FROM lane2_maint_manual_requests WHERE request_id='desktop:owner-fixture'",[],|r|r.get(0)).unwrap();
    assert_eq!(owner,"desktop-owner");
    let resumed:String=s.core().query_row("SELECT resumed_by FROM lane2_maint_conflict_holds WHERE batch_id='held-fixture'",[],|r|r.get(0)).unwrap();
    assert_eq!(resumed,"desktop-owner");
}







