use serde_json::{json,Value};
use std::{io::{Read,Write},net::TcpStream,process::{Child,Command,Stdio},time::{Duration,Instant}};
use tempfile::TempDir;
struct Guard(Child);impl Drop for Guard{fn drop(&mut self){let _=self.0.kill();let _=self.0.wait();}}
fn request(addr:&str,method:&str,path:&str,body:&str)->(u16,Value){
    let mut s=TcpStream::connect(addr).unwrap();s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    write!(s,"{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();s.flush().unwrap();
    let mut b=String::new();s.read_to_string(&mut b).unwrap();let (head,body)=b.split_once("\r\n\r\n").unwrap();
    let status=head.split_whitespace().nth(1).unwrap().parse().unwrap();(status,serde_json::from_str(body).unwrap())
}
#[test]
fn native_title_exact_http_and_mcp() {
    let tmp=TempDir::new().unwrap();let ready=tmp.path().join("ready.txt");
    let mut cmd=Command::new(env!("CARGO_BIN_EXE_console-memory-v2-http"));
    for (k,_) in std::env::vars_os(){if k.to_string_lossy().starts_with("UC_MEMORY_V2_")||k.to_string_lossy().starts_with("CONSOLE_"){cmd.env_remove(k);}}
    let _srv=Guard(cmd.args(["--bind","127.0.0.1:0","--data-dir"]).arg(tmp.path().join("data")).arg("--anchor-dir").arg(tmp.path().join("anchor")).args(["--member","alice","--workspace","ws-alpha","--allow-write","--ready-file"]).arg(&ready).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let start=Instant::now();let addr=loop{if let Ok(s)=std::fs::read_to_string(&ready){if let Some(a)=s.trim().strip_prefix("http://"){break a.to_owned()}}assert!(start.elapsed()<Duration::from_secs(15));std::thread::sleep(Duration::from_millis(20));};
    let (status,v)=request(&addr,"POST","/v2/remember",&json!({"body":"synthetic exact title\nbody"}).to_string());assert_eq!(status,200,"{v}");let id=v["item"]["id"].as_str().unwrap().to_owned();
    let (status,v)=request(&addr,"GET","/v2/get?title=synthetic%20exact%20title","");assert_eq!(status,200,"{v}");assert_eq!(v["id"],id);
    let (status,v)=request(&addr,"POST","/v2/mcp",&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}).to_string());assert_eq!(status,200);let t=v["result"]["tools"].as_array().unwrap().iter().find(|t|t["name"]=="memory_get").unwrap();assert_eq!(t["inputSchema"]["oneOf"],json!([{"required":["id"]},{"required":["title"]}]));
    let (status,v)=request(&addr,"POST","/v2/mcp",&json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"memory_get","arguments":{"title":"synthetic exact title"}}}).to_string());assert_eq!(status,200);assert_eq!(v["result"]["isError"],false,"{v}");let data:Value=serde_json::from_str(v["result"]["content"][0]["text"].as_str().unwrap()).unwrap();assert_eq!(data["id"],id);
    assert_eq!(request(&addr,"POST","/v2/remember",&json!({"body":"synthetic exact title\nsecond"}).to_string()).0,200);
    let (status,v)=request(&addr,"GET","/v2/get?title=synthetic%20exact%20title","");assert_eq!(status,409,"{v}");assert_eq!(v["code"],"ambiguous-title");assert!(!v.to_string().contains(&id));
    assert_eq!(request(&addr,"GET",&format!("/v2/get?id={id}"),"").0,200);
}
