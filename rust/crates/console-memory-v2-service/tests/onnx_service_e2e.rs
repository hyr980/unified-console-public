// SPDX-License-Identifier: GPL-3.0-only
//! Real TCP + stdio ONNX integration. Only explicit public fixture and synthetic data.
use console_memory_v2::lane1_topic_event::{
    create_episodic_draft, review_episodic_draft, DraftReviewDecision, EpisodicDraftInput,
};
use console_memory_v2::lane1_vector_model as vm;
use console_memory_v2::{MemoryStore, Prefix, SystemClock, WriteContext};
use console_memory_v2_service::onnx_service::*;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;

struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct Fixture {
    tmp: TempDir,
    data: PathBuf,
    anchor: PathBuf,
    stage: PathBuf,
    hot: String,
    cold: String,
    formal: String,
    unformal: String,
    archived: String,
    st: String,
    pm: String,
    hidden: String,
    hidden_ws: String,
    tx: String,
}
fn add(s: &mut MemoryStore, p: Prefix, body: &str, member: &str, workspace: &str, heat: Option<f64>) -> (i64,String) {
    let o = s.create_object_in_scope(p, body, member, workspace, &WriteContext::default()).unwrap().objects.remove(0);
    if let Some(heat) = heat { s.set_heat(o.internal_id, heat).unwrap(); }
    (o.internal_id,o.display_id)
}
impl Fixture {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let data = tmp.path().join("data");
        let anchor = tmp.path().join("anchor");
        let stage = tmp.path().join("stage");
        std::fs::create_dir_all(&stage).unwrap();
        let mut s = MemoryStore::open_with_anchor(&data, &anchor, Arc::new(SystemClock)).unwrap();
        let (_,hot) = add(&mut s, Prefix::Lt, "花园里的花正在盛开", "alice","ws-a",Some(1.0));
        let (_,cold) = add(&mut s, Prefix::Lt, "花园里的花与冬季休眠", "alice","ws-a",Some(0.01));
        let (_,unformal) = add(&mut s, Prefix::Ep, "花园里的花但未正式审查", "alice","ws-a",None);
        let (archived_id,archived) = add(&mut s, Prefix::Lt, "花园里的花已经归档", "alice","ws-a",Some(1.0));
        vm::set_object_archived(&s,archived_id,true,123).unwrap();
        let (_,st) = add(&mut s, Prefix::St, "花园里的花短期", "alice","ws-a",None);
        let (_,pm) = add(&mut s, Prefix::Pm, "花园里的花常驻", "alice","ws-a",None);
        let (_,hidden) = add(&mut s, Prefix::Lt, "花园里的花另一成员秘密", "bob","ws-a",Some(1.0));
        let (_,hidden_ws) = add(&mut s, Prefix::Lt, "花园里的花另一工作区秘密", "alice","ws-b",Some(1.0));
        let draft = create_episodic_draft(&s,&EpisodicDraftInput {
            owner_member:"alice".into(),workspace:"ws-a".into(),title:"合成情景".into(),
            body:"我们在花园里欣赏开花的植物".into(),cues:vec!["花园".into()],source_refs:vec!["TX-1".into()],emotion_snapshot:None,
        },1005).unwrap();
        let id = review_episodic_draft(&mut s,draft.draft_id,"maintainer",
            DraftReviewDecision::Approve{note:None},&WriteContext::default(),1006).unwrap().formal_object_id.unwrap();
        let formal = s.get_object(id).unwrap().unwrap().display_id;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        let (_,tx) = console_memory_v2::lane1_transcript_search::insert_synthetic_transcript_entry(
            &mut s,"alice","ws-a","synthetic","user","花园里的花原话",now,1
        ).unwrap();
        drop(s);
        Self{tmp,data,anchor,stage,hot,cold,formal,unformal,archived,st,pm,hidden,hidden_ws,tx}
    }
    fn command(&self, binary: &str, mode: Option<(&Path,&Path,&str,u64)>) -> Command {
        let mut c = Command::new(binary);
        c.arg("--data-dir").arg(&self.data).arg("--anchor-dir").arg(&self.anchor)
            .args(["--member","alice","--workspace","ws-a"])
            .env_remove(MODEL_ROOT_ENV).env_remove(WORKER_ENV).env_remove(PROVIDER_ENV).env_remove(TIMEOUT_ENV).env_remove("UC_MEMORY_V2_DML_STRICT")
            .env_remove("UC_MEMORY_V2_DATA_DIR").env_remove("UC_MEMORY_V2_ANCHOR_DIR");
        if let Some((models,worker,provider,ms)) = mode {
            c.env(MODEL_ROOT_ENV,models).env(WORKER_ENV,worker)
                .env(PROVIDER_ENV,if provider=="directml-strict" {"directml"} else {provider}).env(TIMEOUT_ENV,ms.to_string());
            if provider=="directml-strict" { c.env("UC_MEMORY_V2_DML_STRICT","1"); }
        }
        c
    }
    fn http(&self, mode: Option<(&Path,&Path,&str,u64)>) -> Http {
        let ready = self.tmp.path().join("ready.txt");
        let _=std::fs::remove_file(&ready);
        let mut c=self.command(env!("CARGO_BIN_EXE_console-memory-v2-http"),mode);
        c.args(["--bind","127.0.0.1:0","--ready-file"]).arg(&ready)
            .args(["--auth-token","synthetic-only","--allow-header-scope"]);
        c.stdout(Stdio::null()).stderr(Stdio::null());
        let mut p=Running(c.spawn().unwrap());
        let deadline=Instant::now()+Duration::from_secs(120);
        loop {
            if let Ok(v)=std::fs::read_to_string(&ready) {
                if let Some(addr)=v.trim().strip_prefix("http://") {
                    assert!(addr.starts_with("127.0.0.1:"));
                    assert!(![8787,19395,19391].contains(&addr.rsplit(':').next().unwrap().parse::<u16>().unwrap()));
                    return Http{addr:addr.to_string(),_p:p};
                }
            }
            assert!(p.0.try_wait().unwrap().is_none(),"service exited");
            assert!(Instant::now()<deadline,"service startup exceeded deadline");
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    fn index(&self, op:&str, models:&Path, worker:&Path, extra:&[&str]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_console-memory-v2-vector-index"))
            .arg(op).arg("--data-dir").arg(&self.data).arg("--anchor-dir").arg(&self.anchor)
            .arg("--models-root").arg(models).arg("--worker").arg(worker)
            .arg("--stage-root").arg(&self.stage).args(["--stage","stage.db","--provider","cpu",
            "--timeout-ms","15000","--confirm-isolated-rebuild"]).args(extra)
            .output().unwrap()
    }
}
struct Http { addr:String, _p:Running }
impl Http {
    fn raw(&self, method:&str,path:&str,v:Option<Value>, headers:&str)->(u16,Value) {
        let mut stream=TcpStream::connect(&self.addr).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        stream.set_write_timeout(Some(Duration::from_secs(15))).unwrap();
        let body=v.map(|x| x.to_string()).unwrap_or_default();
        write!(stream,"{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{headers}\r\n{body}",self.addr,body.len()).unwrap();
        let mut raw=String::new();stream.read_to_string(&mut raw).unwrap();
        let (head,body)=raw.split_once("\r\n\r\n").unwrap();
        let code=head.split_whitespace().nth(1).unwrap().parse().unwrap();
        let decoded=if head.to_ascii_lowercase().contains("transfer-encoding: chunked"){
            let mut rest=body;let mut b=Vec::new();
            loop {let (n,tail)=rest.split_once("\r\n").unwrap();let n=usize::from_str_radix(n.trim(),16).unwrap();if n==0{break}b.extend_from_slice(&tail.as_bytes()[..n]);rest=&tail[n+2..];}
            String::from_utf8(b).unwrap()
        }else{body.to_string()};
        (code,serde_json::from_str(&decoded).unwrap())
    }
    fn ok(&self,method:&str,path:&str,v:Option<Value>)->Value {
        let (code,v)=self.raw(method,path,v,"Authorization: Bearer synthetic-only\r\n");
        assert_eq!(code,200,"{path}: {v}");v
    }
    fn full(&self,v:Value)->Value {self.ok("POST","/v2/recall-api/full",Some(v))}
    fn status(&self,id:&str)->Value {self.ok("GET",&format!("/v2/recall-api/vector-status?id={id}"),None)}
}
fn parsed(out:std::process::Output)->Value {
    assert!(out.status.success(),"{}",String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}
fn has_id(v:&Value,id:&str)->bool {
    v["items"].as_array().unwrap().iter().any(|i|i["id"]==id)
}
fn no_leak(f:&Fixture,v:&Value) {
    let s=v.to_string();
    for id in [&f.hidden,&f.hidden_ws,&f.archived] { assert!(!s.contains(id),"hidden/archived id leaked {s}");}
    assert!(!s.contains("秘密"));
}
fn semantic(f:&Fixture,v:&Value) {
    assert_eq!(v["vectorBackend"]["kind"],"unified-onnx","{v}");
    assert_eq!(v["vectorBackend"]["provider"],"cpu");
    assert_eq!(v["vectorBackend"]["dim"],512);
    assert!(v["vectorBackend"]["deviceId"].is_null());
    assert!(v["vectorBackend"]["fingerprint"].as_str().unwrap().starts_with("sha1:"));
    assert!(has_id(v,&f.hot),"hot LT missing {v}");
    let hot=v["items"].as_array().unwrap().iter().find(|i|i["id"]==f.hot).unwrap();
    assert!(hot["reasons"].as_array().unwrap().iter().any(|r|r.as_str().unwrap_or("").starts_with("unified_vec:")),"no real vector score {hot}");
    assert!(v["items"].as_array().unwrap().len()<=8);
    assert!(v["totalCharsWithFrame"].as_u64().unwrap()<=1000);
    for x in v["items"].as_array().unwrap() {
        if x["id"]==f.cold || x["id"]==f.st || x["id"]==f.tx || x["id"]==f.unformal {
            assert!(!x["reasons"].as_array().unwrap().iter().any(|r|r.as_str().unwrap_or("").starts_with("unified_vec:")));
        }
    }
    no_leak(f,v);
}
fn fixture_paths(f:&Fixture)->(PathBuf,PathBuf) {
    let src=PathBuf::from(std::env::var_os("UC_ONNX_TEST_FIXTURE").expect("fixture explicitly required"));
    let worker=PathBuf::from(std::env::var_os("UC_ONNX_TEST_WORKER").expect("real worker explicitly required"));
    let target=f.tmp.path().join("models");
    for rel in ["manifest.json","onnxruntime.dll","bge-small-zh-v1.5/config.json",
        "bge-small-zh-v1.5/special_tokens_map.json","bge-small-zh-v1.5/tokenizer_config.json",
        "bge-small-zh-v1.5/tokenizer.json","bge-small-zh-v1.5/onnx/model_quantized.onnx"] {
        let to=target.join(rel);std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::copy(src.join(rel),to).unwrap();
    }
    (target,worker)
}
#[test]
fn missing_model_and_unsupported_provider_are_lexical_without_probe() {
    let f=Fixture::new();
    let absent=f.tmp.path().join("absent-models");
    let worker=f.tmp.path().join("absent-worker.exe");
    for provider in ["cpu","directml","cuda"] {
        let h=f.http(Some((&absent,&worker,provider,25)));
        let v=h.full(json!({"query":"花园里的花正在盛开"}));
        assert_eq!(v["vectorBackend"]["kind"],"lexical-keyword-fallback","{v}");
        assert!(has_id(&v,&f.hot),"lexical channel must remain usable: {v}");
        assert!(has_id(&v,&f.st) || has_id(&v,&f.tx),"other channels must remain usable");
        no_leak(&f,&v);
        let status=h.status(&f.hot);
        assert_eq!(status["requestedProvider"],if provider=="cuda" {"unsupported"} else {provider});
        assert_eq!(status["serviceBackend"]["kind"],"lexical-keyword-fallback");
        if provider=="cuda" {
            assert!(status["serviceBackend"]["reason"].as_str().unwrap().contains("unsupported"));
        }
        assert!(!absent.exists());
    }
}
#[test]
#[ignore = "requires explicit local public BGE fixture and real worker path"]
fn real_model_index_resume_http_mcp_and_scope() {
    let f=Fixture::new();
    let (models,worker)=fixture_paths(&f);
    let r1=parsed(f.index("prepare",&models,&worker,&["--max-items","1"]));
    assert_eq!(r1["encoded"],1);assert_eq!(r1["complete"],false);
    assert_eq!(r1["totalEligible"],4,"only hot LT and formal EP, including scoped-out hot vectors: {r1}");
    assert!(!f.index("activate",&models,&worker,&[]).status.success(),"incomplete stage activated");
    let r2=parsed(f.index("prepare",&models,&worker,&["--max-items","64"]));
    assert_eq!(r2["reused"],1);assert_eq!(r2["complete"],true);
    let switched=parsed(f.index("activate",&models,&worker,&[]));
    assert_eq!(switched["vectorCount"],4);assert_eq!(switched["dim"],512);assert_eq!(switched["provider"],"cpu");

    {
        let h=f.http(Some((&models,&worker,"cpu",15000)));
        let (unauthorized,_)=h.raw("GET","/v2/recall-api/vector-status",None,"");
        assert_eq!(unauthorized,401);
        let v=h.full(json!({"query":"花园里的花正在盛开","sessionId":"onnx-synth"}));
        semantic(&f,&v);
        let next=h.full(json!({"query":"花园里的花正在盛开","sessionId":"onnx-synth"}));
        assert!(!has_id(&next,&f.hot),"six turn cooldown regressed {next}");
        let hot=h.status(&f.hot);assert_eq!(hot["item"]["eligible"],true);assert_eq!(hot["item"]["usableUnifiedVector"],true);
        assert_eq!(hot["serviceBackend"]["fingerprint"],switched["fingerprint"]);
        let ep=h.status(&f.formal);assert_eq!(ep["item"]["hasUnifiedVector"],true);
        for id in [&f.cold,&f.st,&f.pm,&f.tx,&f.unformal] {
            let s=h.status(id);assert_eq!(s["item"]["eligible"],false,"{s}");assert_eq!(s["item"]["hasUnifiedVector"],false);
        }
        for id in [&f.hidden,&f.hidden_ws,&f.archived] {
            let (code,_)=h.raw("GET",&format!("/v2/recall-api/vector-status?id={id}"),None,"Authorization: Bearer synthetic-only\r\n");
            assert_eq!(code,404);
        }
        let rpc=h.ok("POST","/v2/mcp",Some(json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"memory_recall_full","arguments":{"query":"花园里的花正在盛开"}}})));
        assert_eq!(rpc["result"]["isError"],false,"{rpc}");
        semantic(&f,&rpc["result"]["structuredContent"]);
    }
    // Separate actual MCP stdio process, same explicit synthetic store and pinned index.
    let mut cmd=f.command(env!("CARGO_BIN_EXE_console-memory-v2-mcp"),Some((&models,&worker,"cpu",15000)));
    let mut child=Running(cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap());
    let mut input=child.0.stdin.take().unwrap();
    let mut output=BufReader::new(child.0.stdout.take().unwrap());
    writeln!(input,"{}",json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"memory_recall_full","arguments":{"query":"花园里的花正在盛开"}}})).unwrap();
    input.flush().unwrap();
    let mut line=String::new();assert!(output.read_line(&mut line).unwrap()>0);
    let result:Value=serde_json::from_str(&line).unwrap();
    assert_eq!(result["result"]["isError"],false,"{result}");
    semantic(&f,&result["result"]["structuredContent"]);
    drop(input);
    drop(output);
    drop(child);
    // Protocol-only stall fixture, deliberately not inference. Proves the service wrapper
    // handles a worker that handshakes correctly but never answers a query.
    let stall_src=f.tmp.path().join("stall.rs");
    let stall_exe=f.tmp.path().join("stall.exe");
    let fingerprint=switched["fingerprint"].as_str().unwrap();
    std::fs::write(&stall_src,format!(
        "use std::io::{{BufRead,Write}}; fn main(){{println!(\"READY\\t{{}}\\t{}\\t512\",std::process::id());std::io::stdout().flush().unwrap();let mut l=String::new();std::io::stdin().lock().read_line(&mut l).unwrap();std::thread::sleep(std::time::Duration::from_secs(30));}}",
        fingerprint)).unwrap();
    let compile=Command::new("rustc").arg("--edition=2021").arg(&stall_src).arg("-o").arg(&stall_exe).output().unwrap();
    assert!(compile.status.success(),"{}",String::from_utf8_lossy(&compile.stderr));
    {
        let h=f.http(Some((&models,&stall_exe,"cpu",250)));
        let before=h.status(&f.hot);
        assert_eq!(before["serviceBackend"]["kind"],"unified-onnx","stall fixture needs initial verified handshake and index: {before}");
        let start=Instant::now();
        let v=h.full(json!({"query":"花园里的花正在盛开","sessionId":"timeout"}));
        assert!(start.elapsed()<Duration::from_secs(5),"stalled vector channel blocked all recall");
        assert_eq!(v["vectorBackend"]["kind"],"lexical-keyword-fallback","{v}");
        assert!(v["vectorBackend"]["reason"].as_str().unwrap().contains("timed out"),"{v}");
        assert!(has_id(&v,&f.hot),"LT lexical fallback lost");
        assert!(has_id(&v,&f.st) || has_id(&v,&f.tx),"other channels lost on vector deadline");
        assert_eq!(v["sessionTurn"],1);
        no_leak(&f,&v);
    }
}

#[test]
#[ignore = "explicit 1024 DirectML fixture + isolated real worker required"]
fn directml_strict_graph_failure_stays_lexical_http_mcp() {
    let f=Fixture::new();
    let models=PathBuf::from(std::env::var_os("UC_ONNX_TEST_DML_FIXTURE").unwrap());
    let worker=PathBuf::from(std::env::var_os("UC_ONNX_TEST_WORKER").unwrap());
    let cfg=console_memory_v2::lane_onnx::OnnxOptions::configured_provider(&models).unwrap();
    assert_eq!(cfg,"directml");
    {
        let h=f.http(Some((&models,&worker,"directml-strict",60000)));
        let status=h.status(&f.hot);
        assert_eq!(status["requestedProvider"],"directml");
        assert_eq!(status["serviceBackend"]["kind"],"lexical-keyword-fallback","{status}");
        assert_eq!(status["serviceBackend"]["reason"],"DirectML model graph requires CPU node placement; CPU fallback prohibited","{status}");
        let v=h.full(json!({"query":"园园夜幕花"}));
        assert_eq!(v["vectorBackend"]["kind"],"lexical-keyword-fallback","{v}");
        assert!(v["items"].is_array());
        let rpc=h.ok("POST","/v2/mcp",Some(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"memory_recall_full","arguments":{"query":"花园夜幕花"}}})));
        assert_eq!(rpc["result"]["isError"],false,"{rpc}");
        assert_eq!(rpc["result"]["structuredContent"]["vectorBackend"]["kind"],"lexical-keyword-fallback");
    }
    assert!(!f.stage.join("stage.db").exists());
}

#[test]
#[ignore = "explicit 1024 DirectML fixture + real worker required; no CPU substitute"]
fn real_directml_1024_index_http_mcp_stdio() {
    use console_memory_v2::lane_onnx::IsolatedOnnx;
    use console_memory_v2::lane1_vector_model::VectorEncoder;
    let f=Fixture::new();
    let models=PathBuf::from(std::env::var_os("UC_ONNX_TEST_DML_FIXTURE").unwrap());
    let worker=PathBuf::from(std::env::var_os("UC_ONNX_TEST_WORKER").unwrap());
    let opts=explicit_provider_options(&models,&worker,"directml",60000).unwrap();
    let enc=IsolatedOnnx::start(&opts).unwrap();
    assert_eq!(enc.dimension(),1024);
    assert_eq!(enc.provider(),"directml");
    assert_eq!(enc.device_id(),Some(0));
    println!("placement={:?}",enc.placement_evidence());
    let store=MemoryStore::open_with_anchor(&f.data,&f.anchor,Arc::new(SystemClock)).unwrap();
    let stage=Path::new("stage.db");
    let r1=enc.prepare_rebuild(&store,&models,&f.stage,stage,Some(1)).unwrap();
    assert_eq!(r1.encoded_this_step,1); assert!(!r1.complete); assert_eq!(r1.total_eligible,4);
    assert!(matches!(enc.activate(&store,&models,&f.stage,stage,123).unwrap(),vm::ActivateOutcome::SnapshotMismatch(_)));
    let r2=enc.prepare_rebuild(&store,&models,&f.stage,stage,Some(64)).unwrap();
    assert_eq!(r2.reused_from_stage,1); assert!(r2.complete);
    let a=enc.activate(&store,&models,&f.stage,stage,123).unwrap();
    let vm::ActivateOutcome::Switched(a)=a else { panic!("index not activated {a:?}"); };
    assert_eq!(a.dim,1024); assert_eq!(a.provider,"directml"); assert_eq!(a.device_id,Some(0)); assert_eq!(a.vector_count,4);
    println!("index activated: {a:?}");
    drop(store); enc.close(); drop(enc);
    let check=|v:&Value| {
        assert_eq!(v["vectorBackend"]["kind"],"unified-onnx","{v}");
        assert_eq!(v["vectorBackend"]["provider"],"directml");
        assert_eq!(v["vectorBackend"]["dim"],1024);
        assert_eq!(v["vectorBackend"]["deviceId"],0);
        assert_eq!(v["vectorBackend"]["fingerprint"],a.fingerprint);
        assert!(has_id(v,&f.hot),"hot missing: {v}");
        let hot=v["items"].as_array().unwrap().iter().find(|i|i["id"]==f.hot).unwrap();
        assert!(hot["reasons"].as_array().unwrap().iter().any(|r|r.as_str().unwrap_or("").starts_with("unified_vec:")));
        no_leak(&f,v);
    };
    let query="花园里的花正在盛开";
    {
        let h=f.http(Some((&models,&worker,"directml",60000)));
        check(&h.full(json!({"query":query})));
        let status=h.status(&f.hot); assert_eq!(status["item"]["usableUnifiedVector"],true);
        let rpc=h.ok("POST","/v2/mcp",Some(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"memory_recall_full","arguments":{"query":query}}})));
        assert_eq!(rpc["result"]["isError"],false,"{rpc}");
        check(&rpc["result"]["structuredContent"]);
        println!("TCP HTTP + HTTP MCP pass");
    }
    let mut cmd=f.command(env!("CARGO_BIN_EXE_console-memory-v2-mcp"),Some((&models,&worker,"directml",60000)));
    let mut child=Running(cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap());
    let mut input=child.0.stdin.take().unwrap(); let mut output=BufReader::new(child.0.stdout.take().unwrap());
    writeln!(input,"{}",json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"memory_recall_full","arguments":{"query":query}}})).unwrap();
    input.flush().unwrap(); let mut line=String::new(); assert!(output.read_line(&mut line).unwrap()>0);
    let result:Value=serde_json::from_str(&line).unwrap(); assert_eq!(result["result"]["isError"],false,"{result}");
    check(&result["result"]["structuredContent"]); println!("stdio MCP pass");
}
