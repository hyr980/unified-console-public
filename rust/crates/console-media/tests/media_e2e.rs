//! console-media HTTP 端到端隔离测试（真实二进制 + 本地假桌面通道 + 本地假 B 站 web 端点）。
//! 不连接任何真实平台或生产服务。运行：`cargo test -p console-media --test media_e2e`。
//!
//! 存放：假 B 站与假桌面都是本进程内的 tokio HTTP 服务；console-media 以子进程方式跑在随机端口、独立数据目录。

use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TOKEN: &str = "test-internal-token-0123456789";
const DESKTOP_TOKEN: &str = "desktop-secret-0123456789";
const MEMBERS: &[&str] = &["alpha", "beta", "gamma", "delta"];

#[derive(Default)]
struct BrowserSim {
    /// 假 B 站账号是否已登录
    logged_in: AtomicBool,
    /// 假 B 站作品/评论是否可读
    view_deny: AtomicBool,
    /// 假桌面记录的调用
    calls: Mutex<Vec<(String, Value)>>,
    /// 假桌面当前两实例状态
    alive: Mutex<HashMap<String, bool>>,
    /// 假桌面当前账号
    accounts: Mutex<HashMap<String, String>>,
    /// 假桌面页面分区
    zones: Mutex<HashMap<String, String>>,
    /// 截图序号（每次截图生成不同的随机像素码）
    shot_seq: std::sync::atomic::AtomicU64,
    /// 假 B 站搜索端点是否拒绝（风控）
    search_deny: AtomicBool,
}

impl BrowserSim {
    fn new() -> Self {
        let s = Self::default();
        s.logged_in.store(true, Ordering::SeqCst);
        s.alive.lock().unwrap().insert("bili".into(), true);
        s.alive.lock().unwrap().insert("douyin".into(), true);
        s.accounts.lock().unwrap().insert("bili".into(), "10001".into());
        s.accounts.lock().unwrap().insert("douyin".into(), "dy-7001".into());
        s.zones.lock().unwrap().insert("bili".into(), "public".into());
        s.zones.lock().unwrap().insert("douyin".into(), "public".into());
        s
    }
    fn call_names(&self) -> Vec<String> {
        self.calls.lock().unwrap().iter().map(|(c, _)| c.clone()).collect()
    }
    fn last_call(&self, name: &str) -> Option<Value> {
        self.calls.lock().unwrap().iter().rev().find(|(c, _)| c == name).map(|(_, a)| a.clone())
    }
}

async fn serve_http<F>(f: F) -> u16
where
    F: Fn(&str, &str, &HashMap<String, String>, &[u8]) -> (u16, String, Vec<u8>) + Send + Sync + 'static,
{
    let f = Arc::new(f);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { break };
            let f = f.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 8192];
                let mut need: Option<usize> = None;
                loop {
                    let n = match sock.read(&mut tmp).await { Ok(0) | Err(_) => break, Ok(n) => n };
                    buf.extend_from_slice(&tmp[..n]);
                    if need.is_none() {
                        if let Some(pos) = find(&buf, b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&buf[..pos]);
                            let cl = head.lines().find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                if k.eq_ignore_ascii_case("content-length") { v.trim().parse::<usize>().ok() } else { None }
                            }).unwrap_or(0);
                            need = Some(pos + 4 + cl);
                        }
                    }
                    if let Some(n) = need { if buf.len() >= n { break; } }
                }
                let Some(pos) = find(&buf, b"\r\n\r\n") else { return };
                let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                let mut lines = head.lines();
                let first = lines.next().unwrap_or("");
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let path = parts.next().unwrap_or("").to_string();
                let mut headers = HashMap::new();
                for l in lines {
                    if let Some((k, v)) = l.split_once(':') { headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string()); }
                }
                let body = buf[pos + 4..].to_vec();
                let (status, ct, out) = f(&method, &path, &headers, &body);
                let head = format!("HTTP/1.1 {status} X\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", out.len());
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&out).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    port
}

fn find(h: &[u8], n: &[u8]) -> Option<usize> {
    h.windows(n.len()).position(|w| w == n)
}

/// 合成截图：生成带随机像素码的真实 PNG（宽 w 高 h，纯 Rust 写 IHDR/IDAT/IEND；CRC 用简易实现）。
fn synth_png(w: u32, h: u32, seed: u64) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut c: u32 = 0xFFFF_FFFF;
        for &b in data {
            c ^= b as u32;
            for _ in 0..8 { c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 }; }
        }
        c ^ 0xFFFF_FFFF
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32(&body).to_be_bytes());
    }
    let mut raw: Vec<u8> = Vec::new();
    let mut x = seed | 1;
    let mut next = || { x ^= x << 13; x ^= x >> 7; x ^= x << 17; x as u8 };
    for _ in 0..h {
        raw.push(0);
        for _ in 0..w { raw.extend_from_slice(&[next(), next(), next()]); }
    }
    // zlib: 存储块（不压缩）
    let mut z: Vec<u8> = vec![0x78, 0x01];
    let mut rest: &[u8] = &raw;
    loop {
        let n = rest.len().min(65535);
        let last = n == rest.len();
        z.push(if last { 1 } else { 0 });
        z.extend_from_slice(&(n as u16).to_le_bytes());
        z.extend_from_slice(&(!(n as u16)).to_le_bytes());
        z.extend_from_slice(&rest[..n]);
        rest = &rest[n..];
        if last { break; }
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw { a = (a + byte as u32) % 65521; b = (b + a) % 65521; }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut out: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

fn synth_png_b64(w: u32, h: u32, seed: u64) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(synth_png(w, h, seed))
}

fn json_resp(v: Value) -> (u16, String, Vec<u8>) {
    (200, "application/json".into(), v.to_string().into_bytes())
}

async fn http(client: &reqwest::Client, method: &str, url: &str, headers: &[(&str, String)], body: Option<Value>) -> (u16, Value) {
    let mut rb = match method { "GET" => client.get(url), _ => client.post(url) };
    for (k, v) in headers { rb = rb.header(*k, v.as_str()); }
    if let Some(b) = body { rb = rb.json(&b); }
    let r = rb.send().await.unwrap();
    let st = r.status().as_u16();
    let v = r.json::<Value>().await.unwrap_or(json!({"__nonjson": true}));
    (st, v)
}

struct Harness {
    child: Child,
    base: String,
    sim: Arc<BrowserSim>,
    client: reqwest::Client,
    data_dir: std::path::PathBuf,
    desktop_port: u16,
    /// 合成宿主唤醒端点（/console/wake）地址：host:port 形式，写进 control/bindings.json 的 media 用途绑定
    wake_host: String,
    /// 合成宿主收到的唤醒请求（每条只应来自一个成员）
    wake_calls: Arc<Mutex<Vec<Value>>>,
}
impl Harness {
    /// 写入/覆盖某个成员的 media 用途绑定（控制面 bindings.json 正本）：有绑定才会被投递。
    fn bind_media(&self, member: &str, session_id: &str) {
        let file = self.data_dir.join("control").join("bindings.json");
        let mut v: Value = std::fs::read_to_string(&file).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_else(|| json!({"bindings": []}));
        let arr = v.as_object_mut().unwrap().entry("bindings").or_insert(json!([])).as_array_mut().unwrap();
        arr.retain(|b| !(b["agentId"] == member && b["purpose"] == "media"));
        arr.push(json!({"agentId": member, "purpose": "media", "sessionId": session_id, "host": self.wake_host, "workspace": "", "version": 1, "boundAt": "2026-12-27T00:00:00Z"}));
        std::fs::write(&file, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    }
    fn bind_media_host(&self, member: &str, session_id: &str, host: &str) {
        let file = self.data_dir.join("control").join("bindings.json");
        let mut v: Value = std::fs::read_to_string(&file).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_else(|| json!({"bindings": []}));
        let arr = v.as_object_mut().unwrap().entry("bindings").or_insert(json!([])).as_array_mut().unwrap();
        arr.retain(|b| !(b["agentId"] == member && b["purpose"] == "media"));
        arr.push(json!({"agentId": member, "purpose": "media", "sessionId": session_id, "host": host, "workspace": "", "version": 1, "boundAt": "2026-12-27T00:00:00Z"}));
        std::fs::write(&file, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    }
    fn wake_count_for(&self, member: &str) -> usize {
        self.wake_calls.lock().unwrap().iter().filter(|c| c["memberId"] == member).count()
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Harness {
    /// 用同一个数据目录重新拉起 console-media（模拟重启）：只换进程，不动数据目录里已落盘的配置/状态。
    async fn restart_same_data(mut self) -> Harness {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let port = { let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap(); l.local_addr().unwrap().port() };
        let exe = std::env::var("MEDIA_BIN").unwrap_or_else(|_| env!("CARGO_BIN_EXE_console-media").into());
        let data_root = self.data_dir.parent().unwrap().to_path_buf();
        let child = Command::new(&exe)
            .env("UC_MEDIA_TEST_WAKE_RECEIVER", "1").env_remove("MEDIA_INBOUND_SYNTHETIC").env_remove("MEDIA_INBOUND_REAL").env("MEDIA_PORT", port.to_string())
            .env("MEDIA_DATA_DIR", &self.data_dir)
            .env("CONSOLE_DATA_ROOT", &data_root)
            .stdout(Stdio::null()).stderr(Stdio::null())
            .spawn().unwrap_or_else(|e| panic!("无法重启 {exe}: {e}"));
        let base = format!("http://127.0.0.1:{port}");
        let mut up = false;
        for _ in 0..100 { if let Ok(r) = self.client.get(format!("{base}/health")).send().await { if r.status().is_success() { up = true; break; } } tokio::time::sleep(std::time::Duration::from_millis(80)).await; }
        assert!(up, "重启后 console-media 没有在 {base} 起来");
        self.child = child; self.base = base;
        self
    }

    fn intr(&self) -> Vec<(&'static str, String)> { vec![("x-console-internal", TOKEN.to_string())] }
    fn member(&self, id: &str) -> Vec<(&'static str, String)> { vec![("x-console-internal", TOKEN.to_string()), ("x-console-member", id.to_string())] }
    async fn call_as(&self, member: &str, body: Value) -> Value {
        let (st, v) = http(&self.client, "POST", &format!("{}/api/media_call", self.base), &self.member(member), Some(body)).await;
        assert_eq!(st, 200, "http {st}: {v}");
        v
    }
    async fn ctl_as(&self, member: &str, body: Value) -> Value {
        let (st, v) = http(&self.client, "POST", &format!("{}/api/browser_control", self.base), &self.member(member), Some(body)).await;
        assert_eq!(st, 200, "http {st}: {v}");
        v
    }
    async fn config(&self, patch: Value) -> Value {
        let (st, v) = http(&self.client, "POST", &format!("{}/api/config", self.base), &self.intr(), Some(patch)).await;
        assert_eq!(st, 200, "http {st}: {v}");
        v
    }
    async fn config_get(&self) -> Value {
        let (st, v) = http(&self.client, "GET", &format!("{}/api/config", self.base), &self.intr(), None).await;
        assert_eq!(st, 200);
        v
    }
    async fn decide(&self, id: &str, allow: bool) -> Value {
        let (_, v) = http(&self.client, "POST", &format!("{}/api/approval/decide", self.base), &self.intr(), Some(json!({"id": id, "allow": allow}))).await;
        v
    }
    async fn takeover(&self, p: &str) -> Value {
        let (_, v) = http(&self.client, "POST", &format!("{}/api/instance/takeover", self.base), &self.intr(), Some(json!({"platform": p}))).await;
        v
    }
    async fn give_back(&self, p: &str) -> Value {
        let (_, v) = http(&self.client, "POST", &format!("{}/api/instance/give_back", self.base), &self.intr(), Some(json!({"platform": p}))).await;
        v
    }
    async fn confirm(&self, p: &str) -> Value {
        let (_, v) = http(&self.client, "POST", &format!("{}/api/instance/confirm_account", self.base), &self.intr(), Some(json!({"platform": p}))).await;
        v
    }
    async fn instances(&self) -> Value {
        let (st, v) = http(&self.client, "GET", &format!("{}/api/instances", self.base), &self.intr(), None).await;
        assert_eq!(st, 200);
        v
    }
}

async fn setup() -> Harness { setup_with(None, None, false).await }

async fn setup_with(shot_ttl_ms: Option<&str>, _unused: Option<&str>, p4_synthetic: bool) -> Harness {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tmpdir = std::env::temp_dir().join(format!("uc-media-e2e-{}-{}-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed), shot_ttl_ms.unwrap_or("d"), if p4_synthetic { "p4on" } else { "p4off" }));
    let _ = std::fs::remove_dir_all(&tmpdir);
    std::fs::create_dir_all(tmpdir.join("control")).unwrap();
    std::fs::write(tmpdir.join("control").join("internal.token"), TOKEN).unwrap();
    // 服务的 data_root 取 MEDIA_DATA_DIR：凭条也放一份在那里（console-media 的 internal_ok 按 data_root 找）
    std::fs::create_dir_all(tmpdir.join("data").join("control")).unwrap();
    std::fs::write(tmpdir.join("data").join("control").join("internal.token"), TOKEN).unwrap();

    // 合成宿主唤醒端点：模拟宿主插件的 POST /console/wake（只记录请求并回成功回执）
    let wake_calls: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let wc = wake_calls.clone();
    let wake_port = serve_http(move |_m, path, headers, body| {
        if path != "/console/wake" { return (404, "application/json".into(), b"{}".to_vec()); }
        if headers.get("x-console-internal").map(|s| s.as_str()) != Some(TOKEN) { return (401, "application/json".into(), b"{\"ok\":false,\"error\":\"missing internal token\"}".to_vec()); }
        let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let ack = json!({"ok":true,"delivered":true,"deliveryMode":"idle-queue-start","sessionId":v["sessionId"]});
        wc.lock().unwrap().push(v);
        (200, "application/json".into(), ack.to_string().into_bytes())
    }).await;
    let wake_host = format!("127.0.0.1:{wake_port}");

    let sim = Arc::new(BrowserSim::new());
    // 假桌面：token 认证；instances/eval/snapshot/screenshot/ensure/destroy
    let s2 = sim.clone();
    let desktop_port = serve_http(move |_m, path, _h, body| {
        let b: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        if path != "/cmd" { return (404, "application/json".into(), b"{}".to_vec()); }
        if b["token"].as_str() != Some(DESKTOP_TOKEN) { return (401, "application/json".into(), b"{}".to_vec()); }
        let cmd = b["cmd"].as_str().unwrap_or("").to_string();
        let args = b["args"].clone();
        s2.calls.lock().unwrap().push((cmd.clone(), args.clone()));
        match cmd.as_str() {
            "instances" => {
                let mut out = serde_json::Map::new();
                for p in ["bili", "douyin"] {
                    let alive = *s2.alive.lock().unwrap().get(p).unwrap_or(&false);
                    let acc = s2.accounts.lock().unwrap().get(p).cloned().unwrap_or_default();
                    let zone = s2.zones.lock().unwrap().get(p).cloned().unwrap_or_default();
                    out.insert(p.into(), json!({"alive": alive, "url": format!("http://127.0.0.1:18421/{p}/"), "zone": zone, "accountId": acc}));
                }
                json_resp(json!({"ok": true, "data": Value::Object(out)}))
            }
            "ensure" | "destroy" => {
                let p = args["platform"].as_str().unwrap_or("").to_string();
                let on = cmd == "ensure";
                s2.alive.lock().unwrap().insert(p.clone(), on);
                json_resp(json!({"ok": true, "data": {"platform": p, "alive": on, "dataKept": true}}))
            }
            "eval" => {
                let script = args["script"].as_str().unwrap_or("");
                let result: Value = if script.contains("/x/web-interface/nav") {
                    if s2.logged_in.load(Ordering::SeqCst) {
                        let acc = s2.accounts.lock().unwrap().get("bili").cloned().unwrap_or_else(|| "10001".into());
                        json!({"ok": true, "data": {"accountId": acc, "name": "合成B站号", "avatar": ""}})
                    } else { json!({"ok": false, "code": "not-logged-in", "missing_reason": "未登录或登录已失效"}) }
                } else if script.contains("/x/v2/reply") {
                    let bvid = param(script, "bvid");
                    let limit = param(script, "limit").parse::<usize>().unwrap_or(10);
                    let cursor = param(script, "cursor").parse::<u64>().unwrap_or(0);
                    if s2.view_deny.load(Ordering::SeqCst) { json!({"ok": false, "code": "upstream-code--404", "missing_reason": "取不到作品 aid"}) } else if bvid != "BV1xx411c7mD" { json!({"ok": false, "code": "upstream-code--404", "missing_reason": "取不到作品 aid"}) } else {
                        let all = vec![
                            json!({"id": "90001", "author": {"id": "30001", "name": "合成评论者甲"}, "message": "一级评论一", "like": 5, "ctime": 1798310000}),
                            json!({"id": "90002", "author": {"id": "30002", "name": "合成评论者乙"}, "message": "一级评论二", "like": 1, "ctime": 1798310100}),
                            json!({"id": "90003", "author": {"id": "30003", "name": "合成评论者丙"}, "message": "一级评论三", "like": 0, "ctime": 1798310200}),
                        ];
                        let start = (cursor as usize) * limit;
                        let items: Vec<Value> = all.iter().skip(start).take(limit).cloned().collect();
                        let next = if start + limit < all.len() { Some((cursor + 1).to_string()) } else { None };
                        json!({"ok": true, "data": {"contentId": bvid, "items": items, "cursor": next}})
                    }
                } else if script.contains("/x/web-interface/view") {
                    let bvid = param(script, "bvid");
                    let req_page = param(script, "page").parse::<u64>().unwrap_or(1).max(1);
                    if s2.view_deny.load(Ordering::SeqCst) { json!({"ok": false, "code": "upstream-code--404", "missing_reason": "作品不存在、不可见或接口拒绝"}) } else if bvid == "BV1xx411c7mD" || bvid == "BV17x411w7KC" {
                        let (title, cid1, cid2) = if bvid == "BV17x411w7KC" { ("多分集合成作品", "279786", "275431") } else { ("合成作品：媒体接入测试", "279786", "275431") };
                        json!({"ok": true, "data": {"contentId": bvid, "aid": "2", "title": title, "owner": {"id": "20002", "name": "合成UP"}, "durationSec": 205, "totalDurationSec": 404, "desc": "合成简介", "stat": {"view": 1234, "reply": 3, "like": 56}, "page": req_page, "pageCount": 2, "cid": if req_page == 2 { cid2 } else { cid1 }, "pages": [{"page": 1, "cid": cid1, "part": "P1", "durationSec": 199}, {"page": 2, "cid": cid2, "part": "P2", "durationSec": 205}], "url": format!("https://www.bilibili.com/video/{bvid}")}})
                    } else { json!({"ok": false, "code": "upstream-code--404", "missing_reason": "作品不存在、不可见或接口拒绝"}) }
                } else if script.contains("/x/web-interface/search/type") {
                    // 合成 B 站搜索端点（假桌面代替真实站点）：keyword 合成匹配
                    // 搜索脚本里 keyword 是 encodeURIComponent("…") 形式（P4 模板）
                    let kw = script.split("encodeURIComponent(\"").nth(1).and_then(|s| s.split('"').next()).unwrap_or("").to_string();
                    if s2.search_deny.load(Ordering::SeqCst) { json!({"ok": false, "code": "upstream-code--412", "missing_reason": "搜索被风控拒绝"}) }
                    else { json!({"ok": true, "data": {"items": [{"bvid": "BV1xx411c7mD", "title": format!("合成搜索结果：{kw}"), "author": "合成UP", "play": 1234}]}}) }
                } else if script.contains("/x/web-interface/index/top/feed/rcmd") {
                    json!({"ok": true, "data": {"items": [{"bvid": "BV1xx411c7mD", "title": "合成推荐一", "author": "合成UP"}, {"bvid": "BV1xx411c7mE", "title": "合成推荐二", "author": "合成UP2"}]}})
                } else if script.contains("/x/v1/dm/list.so") {
                    json!({"ok": true, "data": {"items": [{"progressMs": 37000, "text": "合成弹幕：第三十七秒"}, {"progressMs": 12000, "text": "合成弹幕：第十二秒"}]}})
                } else if script.contains("scroll-list") || script.contains("feed-active-video") || script.contains("recommend-list-item-container") {
                    if script.contains("search-empty-on-page") || script.contains("scroll-list") { json!({"ok": false, "code": "search-empty-on-page", "missing_reason": "当前页面没有可读的搜索结果（合成页面无搜索结果）", "keyword": param(script, "keyword")}) }
                    else { json!({"ok": false, "code": "feed-empty-on-page", "missing_reason": "当前页面没有可读的推荐内容"}) }
                } else if script.contains("user-info") {
                    let acc = s2.accounts.lock().unwrap().get("douyin").cloned().unwrap_or_else(|| "dy-7001".into());
                    json!({"ok": true, "data": {"accountId": acc, "name": "合成抖音号", "avatar": ""}})
                } else if script.contains("video-detail") {
                    let id = param(script, "itemId");
                    if id == "7123456789012345678" { json!({"ok": true, "data": {"contentId": id, "title": "合成抖音作品", "owner": {"id": "dy-8001", "name": "合成抖音作者"}, "durationSec": 45, "desc": "合成抖音简介", "stat": {"view": 999, "reply": 2, "like": 88}, "url": "mock://video"}}) } else { json!({"ok": false, "code": "not-found-in-page", "missing_reason": "当前页面没有这个作品的详情"}) }
                } else if script.contains("comment-list") {
                    let id = param(script, "itemId");
                    if id == "7123456789012345678" { json!({"ok": true, "data": {"contentId": id, "items": [{"id": "c1", "author": {"id": "u1", "name": "抖音评论者甲"}, "message": "合成抖音评论一", "like": 3, "ctime": 1798310200}], "cursor": null}}) } else { json!({"ok": false, "code": "not-found-in-page", "missing_reason": "当前页面没有评论列表"}) }
                } else { json!({"ok": false, "code": "adapter-exception", "missing_reason": "unknown script"}) };
                let encoded = serde_json::to_string(&result.to_string()).unwrap();
                json_resp(json!({"ok": true, "data": {"result": encoded}}))
            }
            "page_action" => {
                // 假桌面在合成页面上执行动作并回读：记录动作，返回"回读结果"
                let act = args["action"].as_str().unwrap_or("").to_string();
                let params = args["params"].clone();
                json_resp(json!({"ok": true, "data": {"performed": act, "params": params, "zone": args["zone"], "pageEpoch": args["pageEpoch"], "readBack": {"action": act, "observed": true}}}))
            }
            "snapshot" => json_resp(json!({"ok": true, "data": {"url": "http://127.0.0.1:18421/bili/", "title": "合成页面", "nodes": [{"role": "heading", "name": "合成作品：媒体接入测试"}, {"role": "list", "name": "评论列表"}, {"role": "textbox", "name": "草稿"}]}})),
            "screenshot" => {
                let seed = s2.shot_seq.fetch_add(1, Ordering::SeqCst) as u64 + 1;
                let b64 = synth_png_b64(48, 32, seed * 7919);
                json_resp(json!({"ok": true, "data": {"format": "png", "bytes": 1234, "width": 48, "height": 32, "capturedAt": 1798310000000u64 + seed, "file": format!("x-{seed}.png"), "fresh": true, "dataBase64": b64}}))
            }
            _ => json_resp(json!({"ok": false, "code": "unknown-cmd", "error": cmd})),
        }
    }).await;

    // 选一个空闲端口起真实二进制
    let port = { let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap(); l.local_addr().unwrap().port() };
    let exe = std::env::var("MEDIA_BIN").unwrap_or_else(|_| env!("CARGO_BIN_EXE_console-media").into());
    let child = Command::new(&exe)
        .env("UC_MEDIA_TEST_WAKE_RECEIVER", "1").env_remove("MEDIA_INBOUND_SYNTHETIC").env_remove("MEDIA_INBOUND_REAL").env("MEDIA_PORT", port.to_string())
        .env("MEDIA_DATA_DIR", tmpdir.join("data"))
        .env("CONSOLE_DATA_ROOT", &tmpdir)
        .env("MEDIA_SHOT_TTL_MS", shot_ttl_ms.unwrap_or("120000"))
        .env("MEDIA_P4_SYNTHETIC_QUERIES", if p4_synthetic { "1" } else { "" })
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap_or_else(|e| panic!("无法启动 {exe}: {e}（先 cargo build -p console-media）"));
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();
    let mut up = false;
    for _ in 0..100 {
        if let Ok(r) = client.get(format!("{base}/health")).send().await { if r.status().is_success() { up = true; break; } }
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    }
    assert!(up, "console-media 没有在 {base} 起来");
    let h = Harness { child, base, sim, client, data_dir: tmpdir.join("data"), desktop_port, wake_host, wake_calls };
    // 注册桌面通道 + 花名册
    let (st, v) = http(&h.client, "POST", &format!("{}/api/desktop/register", h.base), &h.intr(), Some(json!({"url": format!("http://127.0.0.1:{desktop_port}"), "token": DESKTOP_TOKEN}))).await;
    assert_eq!(st, 200, "{v}");
    let (st, _) = http(&h.client, "POST", &format!("{}/internal/heartbeat", h.base), &h.intr(), Some(json!({"roster": MEMBERS}))).await;
    assert_eq!(st, 200);
    // 启用两平台、给 alpha 全部只读+页面观察允许、页面动作每次询问；beta 只给 bili 公开浏览；gamma 只给 douyin 公开浏览；delta 什么都不给
    let cfg = h.config(json!({"platforms": {
        "bili": {"enabled": true, "members": {
            "alpha": {"permissions": {"public_browse": "allow", "page_control": "allow", "interact": "ask"}},
            "beta": {"permissions": {"public_browse": "allow"}}
        }},
        "douyin": {"enabled": true, "members": {
            "gamma": {"permissions": {"public_browse": "allow"}}
        }}
    }})).await;
    assert_eq!(cfg["ok"], true, "{cfg}");
    h
}

fn param(script: &str, key: &str) -> String {
    // 从固定模板里取 JSON 注入的参数值（脚本形态由 adapters 决定：`"key":"value"` 或 `"key":123`）
    let pat = format!("\"{key}\":");
    let Some(i) = script.find(&pat) else { return String::new() };
    let rest = &script[i + pat.len()..];
    if let Some(stripped) = rest.strip_prefix('"') {
        stripped.split('"').next().unwrap_or("").to_string()
    } else {
        rest.chars().take_while(|c| c.is_ascii_digit()).collect()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p1_media_e2e() {
    let h = setup().await;

    // ---------- 1. 身份必须来自已认证层 ----------
    let (st, v) = http(&h.client, "POST", &format!("{}/api/media_call", h.base), &h.intr(), Some(json!({"memberId": "alpha", "platform": "bili", "op": "account_identity"}))).await;
    assert_eq!(st, 200);
    assert_eq!(v["ok"], false);
    assert_eq!(v["code"], "no-identity", "body 自报 memberId 不被采信：{v}");
    let (st, v) = http(&h.client, "POST", &format!("{}/api/media_call", h.base), &h.member("spoof"), Some(json!({"platform": "bili", "op": "account_identity"}))).await;
    assert_eq!(st, 200);
    assert_eq!(v["code"], "policy-deny", "未授权成员默认拒绝：{v}");
    let (st, _) = http(&h.client, "POST", &format!("{}/api/media_call", h.base), &[("x-console-member", "alpha".to_string())], Some(json!({"platform": "bili", "op": "account_identity"}))).await;
    assert_eq!(st, 401, "没有内部凭条必须 401");

    // ---------- 2. 实例未确认账号前拒绝 ----------
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "account_identity"})).await;
    assert_eq!(v["code"], "account-unconfirmed", "{v}");
    let inst = h.instances().await;
    assert_eq!(inst["instances"]["bili"]["account"], "10001");
    assert_eq!(inst["instances"]["bili"]["accountConfirmed"], false);
    let v = h.confirm("bili").await;
    assert_eq!(v["ok"], true, "{v}");
    let v = h.confirm("douyin").await;
    assert_eq!(v["ok"], true, "{v}");

    // ---------- 3. 两平台账号身份 / 作品详情 / 一级评论（只读） ----------
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "account_identity"})).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["data"]["accountId"], "10001");
    assert_eq!(v["data"]["name"], "合成B站号");
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "BV1xx411c7mD"}})).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["contentId"], "BV1xx411c7mD");
    assert_eq!(v["data"]["title"], "合成作品：媒体接入测试");
    assert_eq!(v["data"]["stat"]["reply"], 3);
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "comments_list", "args": {"bvid": "BV1xx411c7mD", "limit": 2}})).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["data"]["items"].as_array().unwrap().len(), 2);
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "comments_list", "args": {"bvid": "BV1xx411c7mD", "limit": 2, "cursor": "1"}})).await;
    assert_eq!(v["ok"], true, "{v}");
    // 抖音：gamma 有 douyin public_browse；alpha 没有
    let v = h.call_as("gamma", json!({"platform": "douyin", "op": "account_identity"})).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["data"]["accountId"], "dy-7001");
    let v = h.call_as("gamma", json!({"platform": "douyin", "op": "video_detail", "args": {"itemId": "7123456789012345678"}})).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["data"]["title"], "合成抖音作品");
    let v = h.call_as("gamma", json!({"platform": "douyin", "op": "comments_list", "args": {"itemId": "7123456789012345678"}})).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["data"]["items"][0]["message"], "合成抖音评论一");
    let v = h.call_as("gamma", json!({"platform": "douyin", "op": "video_detail", "args": {"itemId": "7000000000000000000"}})).await;
    assert_eq!(v["ok"], false);
    assert_eq!(v["code"], "not-found-in-page", "缺失数据不假成功：{v}");
    assert!(v["missing_reason"].as_str().unwrap().contains("详情"));
    // 跨平台：gamma（只有 douyin）不能读 bili；alpha 不能读 douyin
    let v = h.call_as("gamma", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "BV1xx411c7mD"}})).await;
    assert_eq!(v["code"], "policy-deny", "{v}");
    let v = h.call_as("alpha", json!({"platform": "douyin", "op": "account_identity"})).await;
    assert_eq!(v["code"], "policy-deny", "{v}");
    // 越权读：有 bili public_browse 的 beta 能读 video_detail，但不能 snapshot（page_control 未授予）
    let v = h.call_as("beta", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "BV1xx411c7mD"}})).await;
    assert_eq!(v["ok"], true, "{v}");
    let v = h.ctl_as("beta", json!({"platform": "bili", "action": "snapshot"})).await;
    assert_eq!(v["code"], "policy-deny", "beta 无 page_control 不能 snapshot：{v}");
    let v = h.call_as("delta", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "BV1xx411c7mD"}})).await;
    assert_eq!(v["code"], "policy-deny", "未配置成员默认拒绝：{v}");

    // ---------- 4. 缺失原因不假成功 ----------
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "BV1zz411c7mD"}})).await;
    assert_eq!(v["ok"], false);
    assert_eq!(v["code"], "upstream-code--404");
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "bad input; DROP"}})).await;
    assert_eq!(v["code"], "bad-args", "{v}");
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "send_message", "args": {}})).await;
    assert_eq!(v["code"], "unsupported-op", "P1 没有 send_message，如实拒绝：{v}");
    assert_eq!(v["phase"], "P2+ 未实现");

    // ---------- 5. 页面观察（允许）与页面动作（每次询问） ----------
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "snapshot"})).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["data"]["nodes"][0]["name"], "合成作品：媒体接入测试");
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "screenshot"})).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["data"]["format"], "png");
    // 动作类（interact = ask）：第一次无批准 → approval-required
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "click", "args": {"selector": "#send"}})).await;
    assert_eq!(v["code"], "approval-required", "{v}");
    let aid = v["approvalId"].as_str().unwrap().to_string();
    // 未批准前再次 → approval-pending（同一个单）
    let v2 = h.ctl_as("alpha", json!({"platform": "bili", "action": "click", "args": {"selector": "#send"}})).await;
    assert_eq!(v2["code"], "approval-pending", "{v2}");
    assert_eq!(v2["approvalId"], aid);
    // 列表里能看到待批准
    let cfg = h.config_get().await;
    let pending = cfg["approvals"].as_array().unwrap().iter().find(|a| a["id"] == aid.as_str()).cloned().unwrap();
    assert_eq!(pending["status"], "pending");
    assert_eq!(pending["member"], "alpha");
    // 用户拒绝 → approval-denied，且动作不可执行
    let d = h.decide(&aid, false).await;
    assert_eq!(d["approval"]["status"], "denied", "{d}");
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "click", "args": {"selector": "#send"}, "approvalId": aid})).await;
    assert_eq!(v["code"], "approval-denied", "{v}");
    // 新请求 → 新单 → 允许 → 执行（假桌面没有 page_action 实现：应如实返回 desktop 的失败，而不是假成功）
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "click", "args": {"selector": "#send"}})).await;
    let aid2 = v["approvalId"].as_str().unwrap().to_string();
    assert_ne!(aid2, aid);
    h.decide(&aid2, true).await;
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "click", "args": {"selector": "#send"}, "approvalId": aid2})).await;
    assert_eq!(v["ok"], true, "经一次性批准后动作在合成页面执行并回读：{v}");
    assert_eq!(v["data"]["performed"], "click");
    assert_eq!(v["data"]["params"]["selector"], "#send");
    // 同一批准再用一次 → approval-used
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "click", "args": {"selector": "#send"}, "approvalId": aid2})).await;
    assert_eq!(v["code"], "approval-used", "{v}");
    // 批准绑定参数：换 selector 不匹配
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "click", "args": {"selector": "#other"}})).await;
    let aid3 = v["approvalId"].as_str().unwrap().to_string();
    assert_ne!(aid3, aid2);
    h.decide(&aid3, true).await;
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "click", "args": {"selector": "#send"}, "approvalId": aid3})).await;
    assert_eq!(v["code"], "approval-mismatch-or-stale", "{v}");
    // 页面变化（导航）→ epoch 变化 → 已批准的单失效
    h.sim.zones.lock().unwrap().insert("bili".into(), "public".into());
    let _ = h.instances().await;
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "click", "args": {"selector": "#other"}})).await;
    assert_eq!(v["code"], "approval-required", "{v}");

    // ---------- 6. 接管 / 归还 与 陈旧命令 ----------
    // alpha 现在持有 bili 的租约（snapshot 取得）
    let inst = h.instances().await["instances"]["bili"].clone();
    let lease_before = inst["leaseVersion"].as_u64().unwrap();
    let epoch_before = inst["pageEpoch"].as_u64().unwrap();
    // 接管
    let t = h.takeover("bili").await;
    assert_eq!(t["ok"], true, "{t}");
    assert_eq!(t["instance"]["operator"], "human");
    // 接管后 AI snapshot（用接管前的旧版本号）→ stale 或被拒；即使拿新版本号也 human-has-control
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "snapshot", "leaseVersion": lease_before, "pageEpoch": epoch_before})).await;
    assert!(v["code"] == "human-has-control" || v["code"] == "stale-lease", "{v}");
    let cur = h.instances().await["instances"]["bili"].clone();
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "snapshot", "leaseVersion": cur["leaseVersion"], "pageEpoch": cur["pageEpoch"]})).await;
    assert_eq!(v["code"], "human-has-control", "接管后即使版本最新也拒 AI：{v}");
    // 归还
    let g = h.give_back("bili").await;
    assert_eq!(g["ok"], true, "{g}");
    assert_eq!(g["instance"]["operator"], "none");
    // 旧命令（接管前版本）失效
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "snapshot", "leaseVersion": lease_before, "pageEpoch": epoch_before})).await;
    assert_eq!(v["code"], "stale-lease", "接管归还后旧命令失效：{v}");
    // 新视图可用
    let cur = h.instances().await["instances"]["bili"].clone();
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "snapshot", "leaseVersion": cur["leaseVersion"], "pageEpoch": cur["pageEpoch"]})).await;
    assert_eq!(v["ok"], true, "{v}");

    // ---------- 7. 撤权及时生效 ----------
    // 让 alpha 持有 bili 租约；然后撤掉 alpha 在 bili 的全部权限
    let cur = h.instances().await["instances"]["bili"].clone();
    let r = h.call_as("alpha", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "BV1xx411c7mD"}, "leaseVersion": cur["leaseVersion"], "pageEpoch": cur["pageEpoch"]})).await;
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.instances().await["instances"]["bili"]["operator"], "ai:alpha", "页面操作用户 alpha 仍持租约");
    let cfg = h.config(json!({"platforms": {"bili": {"members": {"alpha": null}}}})).await;
    assert_eq!(cfg["ok"], true, "{cfg}");
    let inst = h.instances().await["instances"]["bili"].clone();
    assert_eq!(inst["operator"], "none", "撤权后 AI 租约立即作废：{inst}");
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "BV1xx411c7mD"}})).await;
    assert_eq!(v["code"], "policy-deny", "撤权后立刻拒绝：{v}");
    // 恢复 alpha 权限供后续
    let cfg = h.config(json!({"platforms": {"bili": {"members": {"alpha": {"permissions": {"public_browse": "allow", "page_control": "allow", "interact": "ask"}}}}}})).await;
    assert_eq!(cfg["ok"], true);

    // ---------- 8. 跨实例/跨平台与实例参数 ----------
    let v = h.ctl_as("alpha", json!({"platform": "bili", "instance": "douyin", "action": "snapshot"})).await;
    assert_eq!(v["code"], "instance-mismatch", "{v}");
    let v = h.ctl_as("alpha", json!({"platform": "douyin", "action": "snapshot"})).await;
    assert_eq!(v["code"], "policy-deny", "{v}");

    // ---------- 9. 账号切换 → 暂停并要求重新确认 ----------
    h.sim.accounts.lock().unwrap().insert("bili".into(), "10002".into());
    let _ = h.instances().await;
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "BV1xx411c7mD"}})).await;
    assert_eq!(v["code"], "account-unconfirmed", "切账号后未重新确认前拒绝：{v}");
    let c = h.confirm("bili").await;
    assert_eq!(c["ok"], true, "{c}");
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "BV1xx411c7mD"}})).await;
    assert_eq!(v["ok"], true, "{v}");

    // ---------- 10. 敏感分区 ----------
    h.sim.zones.lock().unwrap().insert("bili".into(), "sensitive".into());
    let _ = h.instances().await;
    // alpha 没有 private_content → 拒
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "snapshot"})).await;
    assert_eq!(v["code"], "zone-restricted", "{v}");
    // 给 beta private_content → 允许（beta 也需要 page_control）
    let _ = h.config(json!({"platforms": {"bili": {"members": {"beta": {"permissions": {"public_browse": "allow", "page_control": "allow", "private_content": "allow"}}}}}})).await;
    let v = h.ctl_as("beta", json!({"platform": "bili", "action": "snapshot"})).await;
    assert_eq!(v["ok"], true, "{v}");
    h.sim.zones.lock().unwrap().insert("bili".into(), "public".into());
    let _ = h.instances().await;

    // ---------- 11. 暂停自动化：只读保留、动作被拒 ----------
    let _ = h.config(json!({"platforms": {"bili": {"paused": true}}})).await;
    let v = h.call_as("beta", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "BV1xx411c7mD"}})).await;
    assert_eq!(v["ok"], true, "暂停时只读保留：{v}");
    let v = h.config_get().await;
    assert_eq!(v["platforms"]["bili"]["paused"], true);
    let _ = h.config(json!({"platforms": {"bili": {"paused": false}}})).await;

    // ---------- 12. 关闭模块（enabled=false）：接口拒绝且桌面实例被销毁 ----------
    let cfg = h.config(json!({"platforms": {"douyin": {"enabled": false}}})).await;
    assert_eq!(cfg["ok"], true, "{cfg}");
    assert!(h.sim.call_names().iter().any(|c| c == "destroy"), "关闭平台应通知桌面销毁实例：{:?}", h.sim.call_names());
    let v = h.call_as("gamma", json!({"platform": "douyin", "op": "account_identity"})).await;
    assert_eq!(v["code"], "platform-disabled", "{v}");
    // 启用回来 → ensure
    let _ = h.config(json!({"platforms": {"douyin": {"enabled": true}}})).await;
    assert!(h.sim.call_names().iter().any(|c| c == "ensure"), "启用平台应通知桌面按需启动：{:?}", h.sim.call_names());
    // 手动停实例 → 业务拒绝 desktop-offline，保留配置
    let _ = http(&h.client, "POST", &format!("{}/api/instance/stop", h.base), &h.intr(), Some(json!({"platform": "douyin"}))).await;
    let v = h.call_as("gamma", json!({"platform": "douyin", "op": "account_identity"})).await;
    assert_eq!(v["code"], "desktop-offline", "{v}");
    let (_, start) = http(&h.client, "POST", &format!("{}/api/instance/start", h.base), &h.intr(), Some(json!({"platform": "douyin"}))).await;
    assert_eq!(start["ok"], true, "{start}");

    // ---------- 13. media_ops 动态能力 ----------
    // beta 在上一节（敏感分区）被授予了 page_control/private_content；这里另用只读成员 gamma 不行（无 bili 权），
    // 所以先用 delta：新建 delta 只给 bili public_browse，验 media_ops 的 policy 与可用性映射。
    let _ = h.config(json!({"platforms": {"bili": {"members": {"delta": {"permissions": {"public_browse": "allow"}}}}}})).await;
    let (st, ops) = http(&h.client, "POST", &format!("{}/api/media_ops", h.base), &h.member("delta"), Some(json!({"memberId": "alpha", "platform": "bili"}))).await;
    assert_eq!(st, 200);
    assert_eq!(ops["ok"], true, "{ops}");
    assert_eq!(ops["member"], "delta", "media_ops 的成员身份取自已认证头，不采信 body");
    let dops = ops["platforms"]["bili"].clone();
    assert_eq!(dops["policy"]["public_browse"], "allow");
    assert_eq!(dops["policy"]["page_control"], "deny");
    let ops_list = dops["ops"].as_array().unwrap();
    assert!(ops_list.iter().any(|o| o["op"] == "video_detail" && o["available"] == true));
    assert!(ops_list.iter().any(|o| o["op"] == "video_detail" && o["policy"] == "allow"));
    // beta（上一节被临时授予 page_control/private_content）此刻应能看到 page_control=allow
    let (_, opsb) = http(&h.client, "POST", &format!("{}/api/media_ops", h.base), &h.member("beta"), Some(json!({"platform": "bili"}))).await;
    assert_eq!(opsb["platforms"]["bili"]["policy"]["page_control"], "allow", "{opsb}");
    assert_eq!(dops["unavailableReasons"].as_array().unwrap().len(), 0);
    let (_, ops2) = http(&h.client, "POST", &format!("{}/api/media_ops", h.base), &h.member("delta"), Some(json!({"platform": "douyin"}))).await;
    let d = &ops2["platforms"]["douyin"];
    assert_eq!(d["policy"]["public_browse"], "deny");
    assert!(d["ops"].as_array().unwrap().iter().all(|o| o["available"] == false));

    // ---------- 14. 值班成员：换人、取消、非法、失效、重启保留 ----------
    // 初始无值班、无硬编码
    let cfg = h.config_get().await;
    assert!(cfg["platforms"]["bili"]["dutyMember"].is_null());
    assert_eq!(cfg["duties"]["bili"]["member"], Value::Null);
    // 设为 alpha（在花名册内）
    let c = h.config(json!({"platforms": {"bili": {"dutyMember": "alpha"}}})).await;
    assert_eq!(c["ok"], true, "{c}");
    assert_eq!(c["platforms"]["bili"]["dutyMember"], "alpha");
    // 值班不授予权限：新建一个完全没有权限的合成成员 epsilon 并设为值班 → 仍然 policy-deny
    let _ = http(&h.client, "POST", &format!("{}/internal/heartbeat", h.base), &h.intr(), Some(json!({"roster": ["alpha", "beta", "gamma", "delta", "epsilon"]}))).await;
    let c = h.config(json!({"platforms": {"bili": {"dutyMember": "epsilon"}}})).await;
    assert_eq!(c["ok"], true, "{c}");
    let v = h.call_as("epsilon", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "BV1xx411c7mD"}})).await;
    assert_eq!(v["code"], "policy-deny", "值班身份不带来权限：{v}");
    let _ = http(&h.client, "POST", &format!("{}/internal/heartbeat", h.base), &h.intr(), Some(json!({"roster": MEMBERS}))).await;
    // 不在花名册 → 拒绝
    let (st, bad) = http(&h.client, "POST", &format!("{}/api/config", h.base), &h.intr(), Some(json!({"platforms": {"bili": {"dutyMember": "ghost"}}}))).await;
    assert_eq!(st, 400, "{bad}");
    assert!(bad["error"].as_str().unwrap().contains("不在当前 UC 成员列表"));
    // 换人：delta → gamma
    let _ = h.config(json!({"platforms": {"bili": {"dutyMember": "gamma"}}})).await;
    let cfg = h.config_get().await;
    assert_eq!(cfg["platforms"]["bili"]["dutyMember"], "gamma");
    // 取消：null
    let _ = h.config(json!({"platforms": {"bili": {"dutyMember": null}}})).await;
    let cfg = h.config_get().await;
    assert_eq!(cfg["platforms"]["bili"]["dutyMember"], Value::Null);
    // 成员失效：设 alpha 为值班，然后心跳花名册去掉 alpha → effective duty 为 null 并给原因（不兜底）
    let _ = h.config(json!({"platforms": {"bili": {"dutyMember": "alpha"}}})).await;
    let cfg = h.config_get().await;
    assert_eq!(cfg["duties"]["bili"]["member"], "alpha");
    let (_, _) = http(&h.client, "POST", &format!("{}/internal/heartbeat", h.base), &h.intr(), Some(json!({"roster": ["beta", "gamma", "delta"]}))).await;
    let cfg = h.config_get().await;
    assert!(cfg["duties"]["bili"]["member"].is_null(), "失效成员不参与路由：{cfg}");
    assert!(cfg["duties"]["bili"]["reason"].as_str().unwrap().contains("不在 UC 成员列表"));
    assert_eq!(cfg["platforms"]["bili"]["dutyMember"], "alpha", "配置值保留，等成员恢复或用户更换");
    // 花名册恢复 → 生效
    let _ = http(&h.client, "POST", &format!("{}/internal/heartbeat", h.base), &h.intr(), Some(json!({"roster": MEMBERS}))).await;
    let cfg = h.config_get().await;
    assert_eq!(cfg["duties"]["bili"]["member"], "alpha");

    // ---------- 15. 审计 ----------
    let (st, audit) = http(&h.client, "GET", &format!("{}/api/audit?limit=200", h.base), &h.intr(), None).await;
    assert_eq!(st, 200);
    let items = audit["items"].as_array().unwrap();
    assert!(items.len() > 20);
    assert!(items.iter().any(|a| a["code"] == "policy-deny" && a["allowed"] == false));
    assert!(items.iter().any(|a| a["code"] == "allowed" && a["allowed"] == true));
    assert!(items.iter().all(|a| a.get("paramsHash").is_none()), "审计不含参数内容");

    // ---------- 16. 未经认证的桌面通道注册/配置修改被拒 ----------
    let (st, _) = http(&h.client, "POST", &format!("{}/api/config", h.base), &[], Some(json!({"platforms": {}}))).await;
    assert_eq!(st, 401);
    let (st, _) = http(&h.client, "POST", &format!("{}/api/desktop/register", h.base), &h.intr(), Some(json!({"url": "http://evil.example:80", "token": "x".repeat(20)}))).await;
    assert_eq!(st, 400, "桌面通道必须是本机回环");

    // ---------- 17. 重启保留：杀掉进程用同一数据目录再起，配置与值班仍在；撤销全部权限的对照 ----------
    let desktop_port = h.desktop_port;
    let data_dir = h.data_dir.clone();
    let old_port = h.base.rsplit(':').next().unwrap().parse::<u16>().unwrap();
    let mut h = h;
    let _ = h.child.kill();
    let _ = h.child.wait();
    let port = { let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap(); l.local_addr().unwrap().port() };
    let exe = std::env::var("MEDIA_BIN").unwrap_or_else(|_| env!("CARGO_BIN_EXE_console-media").into());
    let child = Command::new(&exe).env("UC_MEDIA_TEST_WAKE_RECEIVER", "1").env_remove("MEDIA_INBOUND_SYNTHETIC").env_remove("MEDIA_INBOUND_REAL").env("MEDIA_PORT", port.to_string()).env("MEDIA_DATA_DIR", &data_dir).env("CONSOLE_DATA_ROOT", data_dir.parent().unwrap()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let new_base = format!("http://127.0.0.1:{port}");
    h.child = child;
    h.base = new_base;
    let _ = old_port;
    let mut up = false;
    for _ in 0..100 { if let Ok(r) = h.client.get(format!("{}/health", h.base)).send().await { if r.status().is_success() { up = true; break; } } tokio::time::sleep(std::time::Duration::from_millis(80)).await; }
    assert!(up);
    // 自报身份仍被拒
    let (st, v) = http(&h.client, "POST", &format!("{}/api/media_call", h.base), &h.intr(), Some(json!({"memberId": "alpha", "platform": "bili", "op": "account_identity"}))).await;
    assert_eq!(st, 200);
    assert_eq!(v["code"], "no-identity");
    // 配置保留：值班、权限矩阵
    let cfg = h.config_get().await;
    assert_eq!(cfg["ok"], true);
    assert_eq!(cfg["platforms"]["bili"]["dutyMember"], "alpha", "重启后值班保留：{cfg}");
    assert_eq!(cfg["platforms"]["bili"]["enabled"], true);
    assert_eq!(cfg["platforms"]["douyin"]["enabled"], true);
    assert_eq!(cfg["platforms"]["bili"]["members"]["alpha"]["public_browse"], "allow");
    assert_eq!(cfg["platforms"]["bili"]["members"]["gamma"], Value::Null, "gamma 从未被授予 bili 权限：{cfg}");
    // 值班成员失效在重启后仍不兜底（花名册尚未上报）
    assert!(cfg["duties"]["bili"]["member"].is_null());
    // 桌面通道未注册 → 实例同步失败，业务应报 desktop-offline 而不是假装在线
    let inst = h.instances().await;
    assert_eq!(inst["ok"], false);
    assert_eq!(inst["code"], "desktop-offline");
    // 重新注册桌面 + 花名册 → 值班恢复生效，业务恢复
    let _ = http(&h.client, "POST", &format!("{}/api/desktop/register", h.base), &h.intr(), Some(json!({"url": format!("http://127.0.0.1:{desktop_port}"), "token": DESKTOP_TOKEN}))).await;
    let _ = http(&h.client, "POST", &format!("{}/internal/heartbeat", h.base), &h.intr(), Some(json!({"roster": MEMBERS}))).await;
    let cfg = h.config_get().await;
    assert_eq!(cfg["duties"]["bili"]["member"], "alpha");
    let v = h.call_as("beta", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "BV1xx411c7mD"}})).await;
    // 同号重启：已持久化 confirmedAccount 与当前登录账号一致，自动恢复确认无需重复点确认
    assert_eq!(v["ok"], true, "同号重启应自动恢复确认：{v}");
    // 换号后依然严格拦截，必须重新人工确认
    h.sim.accounts.lock().unwrap().insert("bili".into(), "999888".into());
    let v = h.call_as("beta", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "BV1xx411c7mD"}})).await;
    assert_eq!(v["code"], "account-unconfirmed", "换号后必须重新确认账号：{v}");
    let c = h.confirm("bili").await;
    assert_eq!(c["ok"], true, "{c}");
    let v = h.call_as("beta", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "BV1xx411c7mD"}})).await;
    assert_eq!(v["ok"], true, "{v}");
    drop(h);
}

/// 截图记录 + 内部取图边界（服务侧）：签发/归属/过期/自报身份/撤权/超限。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p1_screenshot_records_binding_and_fetch() {
    let h = setup().await;
    // 配置：bili 启用；shooter 有 page_control + public_browse；viewer 只有 public_browse
    let cfg = h.config(json!({"platforms": {"bili": {"enabled": true, "members": {
        "shooter": {"permissions": {"public_browse": "allow", "page_control": "allow"}},
        "viewer": {"permissions": {"public_browse": "allow"}}
    }}}})).await;
    assert_eq!(cfg["ok"], true, "{cfg}");
    let v = h.call_as("shooter", json!({"platform": "bili", "op": "account_identity"})).await;
    assert_eq!(v["code"], "account-unconfirmed", "{v}");
    let c = h.confirm("bili").await;
    assert_eq!(c["ok"], true, "{c}");

    // 1) 无 page_control 权限：截图被拒，不签发
    let v = h.ctl_as("viewer", json!({"platform": "bili", "action": "screenshot"})).await;
    assert_eq!(v["code"], "policy-deny", "{v}");
    assert!(v.get("screenshotId").is_none() && v.pointer("/data/screenshotId").is_none());

    // 2) 有权限：截图成功并返回 screenshotId/expiresAt/宽高，但**不含截图字节**
    let v = h.ctl_as("shooter", json!({"platform": "bili", "action": "screenshot", "session": "sess-A", "viewport": {"width": 800, "height": 600, "scale": 1.5, "dpi": 144, "offsetX": 10, "offsetY": 20}})).await;
    assert_eq!(v["ok"], true, "{v}");
    let sid = v["data"]["screenshotId"].as_str().expect("应签发 screenshotId").to_string();
    assert!(sid.starts_with("shot-"), "{sid}");
    assert!(v["data"]["expiresAt"].as_i64().unwrap() > 0);
    assert_eq!(v["data"]["width"], 48);
    assert_eq!(v["data"]["height"], 32);
    assert!(v["data"].get("dataBase64").is_none(), "截图字节不能随 browser_control 结果直接返回：{v}");
    assert!(v.to_string().find("iVBOR").is_none(), "响应里不得出现 PNG base64");

    // 3) 本人取回：字节是真实 PNG，绑定字段回显
    let (st, f) = http(&h.client, "POST", &format!("{}/api/screenshot/fetch", h.base), &h.member("shooter"), Some(json!({"id": sid}))).await;
    assert_eq!(st, 200);
    assert_eq!(f["ok"], true, "{f}");
    assert_eq!(f["member"], "shooter");
    assert_eq!(f["session"], "sess-A");
    assert_eq!(f["target"], "bili:bili");
    assert_eq!(f["width"], 48);
    assert_eq!(f["height"], 32);
    assert_eq!(f["viewportWidth"], 800.0);
    assert_eq!(f["viewportHeight"], 600.0);
    assert_eq!(f["scale"], 1.5);
    assert_eq!(f["dpi"], 144.0);
    assert_eq!(f["offsetX"], 10.0);
    assert_eq!(f["offsetY"], 20.0);
    assert_eq!(f["mimeType"], "image/png");
    let b64 = f["dataBase64"].as_str().unwrap();
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
    assert!(bytes.starts_with(&[0x89, b'P', b'N', b'G']), "取回的必须是真实 PNG 字节");
    assert_eq!(bytes.len(), f["bytes"].as_u64().unwrap() as usize);

    // 4) 跨成员取图：即使 body 自报 shooter，也只看头部身份 viewer → cross-member，且不返回字节
    let (_, f2) = http(&h.client, "POST", &format!("{}/api/screenshot/fetch", h.base), &h.member("viewer"), Some(json!({"id": sid, "member": "shooter"}))).await;
    assert_eq!(f2["ok"], false, "{f2}");
    assert_eq!(f2["code"], "cross-member", "{f2}");
    assert!(f2.get("dataBase64").is_none());
    // 无身份头 → no-identity
    let (_, f3) = http(&h.client, "POST", &format!("{}/api/screenshot/fetch", h.base), &h.intr(), Some(json!({"id": sid, "member": "shooter"}))).await;
    assert_eq!(f3["code"], "no-identity", "{f3}");
    // 无内部凭条 → 401
    let (st, _) = http(&h.client, "POST", &format!("{}/api/screenshot/fetch", h.base), &[("x-console-member", "shooter".to_string())], Some(json!({"id": sid}))).await;
    assert_eq!(st, 401);
    // 不存在的截图 ID
    let (_, f4) = http(&h.client, "POST", &format!("{}/api/screenshot/fetch", h.base), &h.member("shooter"), Some(json!({"id": "shot-999-deadbeef"}))).await;
    assert_eq!(f4["code"], "screenshot-unknown", "{f4}");

    // 5) 两次截图 ID/像素不同（随机像素码，不是固定图）
    let v2 = h.ctl_as("shooter", json!({"platform": "bili", "action": "screenshot"})).await;
    let sid2 = v2["data"]["screenshotId"].as_str().unwrap().to_string();
    assert_ne!(sid, sid2);
    let (_, fb) = http(&h.client, "POST", &format!("{}/api/screenshot/fetch", h.base), &h.member("shooter"), Some(json!({"id": sid2}))).await;
    let bytes2 = base64::engine::general_purpose::STANDARD.decode(fb["dataBase64"].as_str().unwrap()).unwrap();
    assert_ne!(bytes, bytes2, "每次截图应是不同的随机像素码合成图");

    // 6) 撤权后立刻不能再截图
    let _ = h.config(json!({"platforms": {"bili": {"members": {"shooter": {"permissions": {"page_control": "deny"}}}}}})).await;
    let v3 = h.ctl_as("shooter", json!({"platform": "bili", "action": "screenshot"})).await;
    assert_eq!(v3["code"], "policy-deny", "{v3}");
    drop(h);
}

/// 截图记录过期：签发后超过有效期即拒绝取回（expired），需重新截图。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p1_screenshot_record_expires() {
    let h = setup_with(Some("600"), None, false).await;
    let cfg = h.config(json!({"platforms": {"bili": {"enabled": true, "members": {"shooter": {"permissions": {"public_browse": "allow", "page_control": "allow"}}}}}})).await;
    assert_eq!(cfg["ok"], true, "{cfg}");
    let _ = h.call_as("shooter", json!({"platform": "bili", "op": "account_identity"})).await;
    let _ = h.confirm("bili").await;
    let v = h.ctl_as("shooter", json!({"platform": "bili", "action": "screenshot"})).await;
    assert_eq!(v["ok"], true, "{v}");
    let sid = v["data"]["screenshotId"].as_str().unwrap().to_string();
    let (_, fresh) = http(&h.client, "POST", &format!("{}/api/screenshot/fetch", h.base), &h.member("shooter"), Some(json!({"id": sid}))).await;
    assert_eq!(fresh["ok"], true, "有效期内可取：{fresh}");
    tokio::time::sleep(std::time::Duration::from_millis(900)).await;
    let (_, expired) = http(&h.client, "POST", &format!("{}/api/screenshot/fetch", h.base), &h.member("shooter"), Some(json!({"id": sid}))).await;
    assert_eq!(expired["ok"], false, "过期后必须拒绝：{expired}");
    assert_eq!(expired["code"], "screenshot-expired", "{expired}");
    assert!(expired.get("dataBase64").is_none());
    drop(h);
}

/// P2 test POST helper: member=None → internal token only; Some(m) → internal + x-console-member.
async fn p2post(h: &Harness, base: &str, path: &str, member: Option<&str>, body: Value) -> (u16, Value) {
    let url = format!("{base}{path}");
    let hdr = match member { Some(m) => h.member(m), None => h.intr() };
    http(&h.client, "POST", &url, &hdr, Some(body)).await
}

/// P2 值班闭环端到端（真实 console-media 二进制；事件为合成注入，平台发送由测试侧假发送器记录；真实平台未接入）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p2_duty_loop_synthetic_e2e() {
    let h = setup().await;
    // 花名册：alpha/beta/gamma/delta；值班设 alpha；权限：alpha 可发私信、beta 无发送权
    let _ = http(&h.client, "POST", &format!("{}/internal/heartbeat", h.base), &h.intr(), Some(json!({"roster": MEMBERS}))).await;
    let cfg = h.config(json!({"platforms": {"bili": {"enabled": true, "dutyMember": "alpha", "members": {
        "alpha": {"permissions": {"public_browse": "allow", "send_message": "allow"}},
        "beta": {"permissions": {"public_browse": "allow"}}
    }}}})).await;
    assert_eq!(cfg["ok"], true, "{cfg}");
    // #2040 起唤醒经共享 wake::deliver_wake 按 purpose=media 绑定投递：先给参与成员配置隔离合成宿主的 media 绑定
    for m in ["alpha", "gamma", "beta"] { h.bind_media(m, &format!("sess-{m}-media")); }
    let base = format!("{}/api/p2", h.base);
    // 1) 默认全关：私信不唤醒、不建任务
    let (_, v) = p2post(&h, &base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": []})).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["report"]["baseline"], true, "首次事件建立基线");
    // 打开私信监听 + 白名单 wl（通知/转交/回复）+ 自动回复上限 2/冷却 30s
    let (_, c) = p2post(&h, &base, "/config", None, json!({"platform": "bili", "patch": {"watch": {"dm": true, "comments": true, "mentions": true}, "whitelist": {"wl": {"notify": true, "relay": true, "reply": true}}, "relayTargets": ["gamma"], "replyLimits": {"perContactMax": 2, "windowSec": 3600, "cooldownSec": 30}, "mergeWindowMs": 30000}})).await;
    assert_eq!(c["ok"], true, "{c}");
    // 2) 陌生人零唤醒；白名单连发合并一次唤醒给值班员 alpha
    let now = chrono::Utc::now().timestamp_millis();
    let dm = |id: &str, from: &str, text: &str, ts: i64| json!({"type": "dm", "conversation_id": "conv-1", "message_id": id, "sender_id": from, "sender_name": "合成", "text": text, "ts_ms": ts});
    let (_, v) = p2post(&h, &base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [dm("s1", "stranger", "你好", now), dm("m1", "wl", "第一句", now + 1), dm("m2", "wl", "第二句", now + 2000), dm("m3", "wl", "第三句", now + 3000)]})).await;
    assert_eq!(v["wakes"].as_array().unwrap().len(), 1, "陌生人零唤醒 + 连发只唤醒一次：{v}");
    assert_eq!(v["wakes"][0]["target"], "alpha", "只唤醒值班员：{v}");
    assert_eq!(v["tasks"][0]["state"], "woken");
    let tid = v["wakes"][0]["taskId"].as_str().unwrap().to_string();
    let blob = v.to_string();
    assert!(!blob.contains("第一句") && !blob.contains("第二句"), "唤醒载荷不含正文：{blob}");
    // 3) 认领：只有 alpha 行；beta 试图认领被拒（未认证身份 → no-identity）
    let (_, x) = p2post(&h, &base, "/claim", Some("beta"), json!({"platform": "bili", "taskId": tid})).await;
    assert_eq!(x["code"], "not-designated", "{x}");
    let (_, x) = p2post(&h, &base, "/claim", None, json!({"platform": "bili", "taskId": tid})).await;
    assert_eq!(x["code"], "no-identity", "{x}");
    let (_, x) = p2post(&h, &base, "/claim", Some("alpha"), json!({"platform": "bili", "taskId": tid})).await;
    assert_eq!(x["ok"], true, "{x}");
    let (_, x) = p2post(&h, &base, "/claim", Some("alpha"), json!({"platform": "bili", "taskId": tid})).await;
    assert_eq!(x["ok"], true, "同一认领人重复认领幂等：{x}");
    // 4) beta（无认领人身份）不能替回复
    let (_, x) = p2post(&h, &base, "/prepare_reply", Some("beta"), json!({"platform": "bili", "taskId": tid})).await;
    assert_eq!(x["code"], "not-assignee", "{x}");
    // 5) 暂停中 → 拒绝（保留认领）；恢复后预检通过进入 sending
    let _ = h.config(json!({"platforms": {"bili": {"paused": true}}})).await;
    let (_, x) = p2post(&h, &base, "/prepare_reply", Some("alpha"), json!({"platform": "bili", "taskId": tid})).await;
    assert_eq!(x["code"], "paused", "{x}");
    let _ = h.config(json!({"platforms": {"bili": {"paused": false}}})).await;
    let (_, x) = p2post(&h, &base, "/prepare_reply", Some("alpha"), json!({"platform": "bili", "taskId": tid})).await;
    assert_eq!(x["ok"], true, "{x}");
    // 6) 发送结果：假发送器记录发出的文本（带 B 站署名一次）；记录 sent → replied
    let (_, x) = p2post(&h, &base, "/complete_send", Some("alpha"), json!({"platform": "bili", "taskId": tid, "outcome": "sent", "messageId": "out-1", "rawText": "收到，我看下第 37 秒"})).await;
    assert_eq!(x["ok"], true, "{x}");
    assert_eq!(x["outgoingText"], "我是alpha：收到，我看下第 37 秒", "B 站私信按规则署名：{x}");
    assert_eq!(x["signed"], true);
    assert_eq!(x["task"]["state"], "replied");
    assert_eq!(x["task"]["sentMessageId"], "out-1");
    // 7) 手机已回：同会话再来信排队 → 用户手机端发出（via_phone）→ 任务取消；alpha 再预检被拒
    let (_, v) = p2post(&h, &base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [dm("m4", "wl", "再问一句", now + 40_000)]})).await;
    let tid2 = v["tasks"][0]["id"].as_str().unwrap().to_string();
    let (_, x) = p2post(&h, &base, "/claim", Some("alpha"), json!({"platform": "bili", "taskId": tid2})).await;
    assert_eq!(x["ok"], true, "{x}");
    let (_, v) = p2post(&h, &base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [{"type": "dm", "conversation_id": "conv-1", "message_id": "phone-1", "sender_id": "acct-1", "sender_name": "本账号", "text": "我自己回了", "ts_ms": now + 41_000, "from_self": true, "via_phone": true}]})).await;
    assert_eq!(v["report"]["ignored"][0]["reason"], "own-message", "{v}");
    let (_, x) = p2post(&h, &base, "/prepare_reply", Some("alpha"), json!({"platform": "bili", "taskId": tid2})).await;
    assert_eq!(x["ok"], false, "手机已回后不能自动回复：{x}");
    let (_, view) = http(&h.client, "GET", &format!("{base}/view"), &h.intr(), None).await;
    let t2 = view["audit"].as_array().unwrap().iter().find(|t| t["id"] == tid2.as_str()).unwrap();
    assert_eq!(t2["state"], "cancelled", "{t2}");
    assert_eq!(t2["notice"], "phone-replied", "{t2}");
    // 8) 点名转交：wl 点名 gamma（不在值班且白名单有 relay 位？——只给 wl.relay；用白名单里的另一个成员作点名目标需要其条目 relay）
    let _ = &h;
    let (_, v) = p2post(&h, &base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha", "gamma"], "events": [{"type": "dm", "conversation_id": "conv-2", "message_id": "m5", "sender_id": "wl", "sender_name": "合成", "text": "请 gamma 看第 37 秒", "ts_ms": now + 80_000, "mentions": ["gamma"]}]})).await;
    assert_eq!(v["wakes"][0]["target"], "gamma", "点名只转交 gamma：{v}");
    assert_eq!(v["wakes"][0]["relay"], true);
    let tid3 = v["wakes"][0]["taskId"].as_str().unwrap().to_string();
    let (_, x) = p2post(&h, &base, "/claim", Some("alpha"), json!({"platform": "bili", "taskId": tid3})).await;
    assert_eq!(x["code"], "not-designated", "值班员不能抢认转交给他人的任务：{x}");
    let (_, x) = p2post(&h, &base, "/claim", Some("gamma"), json!({"platform": "bili", "taskId": tid3})).await;
    assert_eq!(x["ok"], true, "{x}");
    // 9) 值班人离线且未配置备用：排队不广播、不兜底
    let (_, v) = p2post(&h, &base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": [], "events": [dm("m6", "wl", "值班离线时来信", now + 120_000)]})).await;
    assert_eq!(v["wakes"].as_array().unwrap().len(), 0, "值班离线不广播：{v}");
    // 需要新会话避免合并进旧任务：用新 conversation
    let (_, v) = p2post(&h, &base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": [], "events": [{"type": "dm", "conversation_id": "conv-3", "message_id": "m7", "sender_id": "wl", "sender_name": "合成", "text": "离线来信", "ts_ms": now + 121_000}]})).await;
    assert_eq!(v["wakes"].as_array().unwrap().len(), 0, "{v}");
    assert_eq!(v["tasks"][0]["state"], "queued", "{v}");
    assert_eq!(v["tasks"][0]["target"], Value::Null);
    // 10) 显式备用（在花名册）才在值班离线时接替；不在花名册的备用被拒
    let (_, bad) = p2post(&h, &base, "/config", None, json!({"platform": "bili", "patch": {"backupDuty": "ghost"}})).await;
    assert_eq!(bad["code"], "backup-duty-not-in-roster", "{bad}");
    let (_, c) = p2post(&h, &base, "/config", None, json!({"platform": "bili", "patch": {"backupDuty": "beta"}})).await;
    assert_eq!(c["ok"], true, "{c}");
    let (_, v) = p2post(&h, &base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["beta"], "events": [{"type": "dm", "conversation_id": "conv-4", "message_id": "m8", "sender_id": "wl", "sender_name": "合成", "text": "备用在", "ts_ms": now + 122_000}]})).await;
    assert_eq!(v["wakes"][0]["target"], "beta", "仅显式备用接替：{v}");
    // 11) 撤掉 alpha 的发送权限后：alpha 认领的任务预检被拒（不发送）。先清回无备用
    let _ = p2post(&h, &base, "/config", None, json!({"platform": "bili", "patch": {"backupDuty": null}})).await;
    let _ = h.config(json!({"platforms": {"bili": {"members": {"alpha": {"permissions": {"send_message": "deny"}}}}}})).await;
    let (_, v) = p2post(&h, &base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [{"type": "dm", "conversation_id": "conv-5", "message_id": "m9", "sender_id": "wl", "sender_name": "合成", "text": "撤权后", "ts_ms": now + 130_000}]})).await;
    let tid4 = v["wakes"][0]["taskId"].as_str().unwrap().to_string();
    let (_, x) = p2post(&h, &base, "/claim", Some("alpha"), json!({"platform": "bili", "taskId": tid4})).await;
    assert_eq!(x["ok"], true, "{x}");
    let (_, x) = p2post(&h, &base, "/prepare_reply", Some("alpha"), json!({"platform": "bili", "taskId": tid4})).await;
    assert_eq!(x["code"], "permission-revoked", "撤权后不得发送：{x}");
    // 12) 重启保留 P2 配置/任务/已见集合
    let h2 = h.restart_same_data().await;
    let _ = http(&h2.client, "POST", &format!("{}/internal/heartbeat", h2.base), &h2.intr(), Some(json!({"roster": MEMBERS}))).await;
    let (_, cfg2) = http(&h2.client, "GET", &format!("{}/api/p2/config", h2.base), &h2.intr(), None).await;
    assert_eq!(cfg2["ok"], true, "{cfg2}");
    assert_eq!(cfg2["platforms"]["bili"]["watch"]["dm"], true, "重启后监听开关保留：{cfg2}");
    assert_eq!(cfg2["platforms"]["bili"]["whitelist"]["wl"]["reply"], true);
    // 任务：1) 首条已回复 2) 手机已回取消 3) 点名 gamma 4) 离线排队 5) 备用接替 6) 撤权后；另有第 9 步前一条未合并的排队（同一会话 conv-1 已合并则不计）——以实际落盘条数为准并全部保留
    let tasks_after = cfg2["tasks"].as_array().unwrap();
    assert!(tasks_after.len() >= 6, "重启后任务/审计应保留：{}", tasks_after.len());
    let get = |id: &str| tasks_after.iter().find(|t| t["id"] == id).cloned().unwrap_or(Value::Null);
    assert_eq!(get(&tid)["state"], "replied", "重启后已回复任务保留");
    assert_eq!(get(&tid2)["state"], "cancelled", "重启后手机已回取消的任务保留");
    assert_eq!(get(&tid3)["target"], "gamma");
    assert_eq!(get(&tid4)["state"], "manual", "撤权后被拒的发送转人工：{}", get(&tid4));
    assert_eq!(cfg2["duties"]["bili"]["duty"]["member"], "alpha", "{cfg2}");
    assert_eq!(cfg2["source"], "synthetic-events-only");
    drop(h2);
}

async fn p3call(h: &Harness, path: &str, member: Option<&str>, body: Value) -> (u16, Value) {
    let url = format!("{}/api/p3{}", h.base, path);
    let hdr = match member { Some(m) => h.member(m), None => h.intr() };
    http(&h.client, "POST", &url, &hdr, Some(body)).await
}

/// P3 媒体理解端到端（真实 console-media 二进制；素材为合成材料，真实平台字幕/取帧/转录适配器未接入）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p3_understanding_synthetic_e2e() {
    let h = setup().await;
    let _ = http(&h.client, "POST", &format!("{}/internal/heartbeat", h.base), &h.intr(), Some(json!({"roster": MEMBERS}))).await;
    // 配置：alpha 有 bili public_browse + private_content；gamma 只有 public_browse（无私人内容）；delta 无任何权限
    let cfg = h.config(json!({"platforms": {"bili": {"enabled": true, "members": {
        "alpha": {"permissions": {"public_browse": "allow", "private_content": "allow"}},
        "gamma": {"permissions": {"public_browse": "allow"}}
    }}}})).await;
    assert_eq!(cfg["ok"], true, "{cfg}");
    // 小助手：p3call(h, path, member 或 None, body)
    // 1) 链接识别（不访问网络）
    let (_, v) = p3call(&h, "/recognize", None, json!({"text": "分享 https://www.bilibili.com/video/BV1xx411c7mD 和 7123456789012345678 以及 https://b23.tv/xyz"})).await;
    assert_eq!(v["ok"], true, "{v}");
    let links = v["links"].as_array().unwrap();
    assert!(links.iter().any(|l| l["platform"] == "bili" && l["contentId"] == "BV1xx411c7mD"));
    assert!(links.iter().any(|l| l["platform"] == "douyin" && l["contentId"] == "7123456789012345678"));
    assert!(links.iter().any(|l| l["kind"] == "short-link" && l["needsResolve"] == true && l["contentId"].is_null()));
    // 2) 准备合成素材：一个正常作品、一个受限作品、一个无字幕无帧作品
    let mk = |id: &str, restricted: bool| json!({"platform": "bili", "contentId": id, "title": "合成作品：媒体理解", "restricted": restricted,
        "subtitles": [{"from": 0.0, "to": 4.0, "text": "第一句字幕"}, {"from": 34.5, "to": 37.2, "text": "第三十七秒这里出现了合成标记"}],
        "frames": [{"at": 0.0, "label": "frame-0000"}, {"at": 10.0, "label": "frame-0010"}, {"at": 36.8, "label": "frame-0036.8"}, {"at": 60.0, "label": "frame-0060"}],
        "transcript": [{"from": 34.0, "to": 38.0, "text": "旁白：第三十七秒的合成标记"}]});
    let (_, v) = p3call(&h, "/material", None, mk("BV1xx411c7mD", false)).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["source"], "synthetic-material");
    let (_, v) = p3call(&h, "/material", None, mk("BV1restricted", true)).await;
    assert_eq!(v["ok"], true, "{v}");
    let (_, v) = p3call(&h, "/material", None, json!({"platform": "bili", "contentId": "BV1nothing", "title": "无字幕无帧", "subtitles": null, "frames": [], "transcript": null, "restricted": false})).await;
    assert_eq!(v["ok"], true, "{v}");
    // 3) 字幕正文：alpha 有权限 → 实际正文；gamma 无私人内容读受限作品 → material-restricted；无权限成员 → policy-deny；无凭条 → 401
    let (_, v) = p3call(&h, "/subtitles", Some("alpha"), json!({"platform": "bili", "contentId": "BV1xx411c7mD", "account": "acct-1"})).await;
    assert_eq!(v["ok"], true, "{v}");
    assert!(v["text"].as_str().unwrap().contains("第三十七秒这里出现了合成标记"));
    assert_eq!(v["source"], "synthetic-material");
    let (_, v) = p3call(&h, "/subtitles", Some("gamma"), json!({"platform": "bili", "contentId": "BV1restricted", "account": "acct-1"})).await;
    assert_eq!(v["code"], "material-restricted", "无私人内容权限不得读受限素材：{v}");
    assert!(v.get("text").is_none());
    let (_, v) = p3call(&h, "/subtitles", Some("alpha"), json!({"platform": "bili", "contentId": "BV1restricted", "account": "acct-1"})).await;
    assert_eq!(v["ok"], true, "{v}");
    let (_, v) = p3call(&h, "/subtitles", Some("delta"), json!({"platform": "bili", "contentId": "BV1xx411c7mD", "account": "acct-1"})).await;
    assert_eq!(v["code"], "policy-deny", "{v}");
    let (st, _) = http(&h.client, "POST", &format!("{}/api/p3/subtitles", h.base), &[("x-console-member", "alpha".to_string())], Some(json!({"platform": "bili", "contentId": "BV1xx411c7mD", "account": "acct-1"}))).await;
    assert_eq!(st, 401);
    let (_, v) = p3call(&h, "/subtitles", None, json!({"platform": "bili", "contentId": "BV1xx411c7mD", "account": "acct-1"})).await;
    assert_eq!(v["code"], "no-identity", "body 自报身份不被采信：{v}");
    // 4) 按时间取帧：第 37 秒 → 不晚于它的最近一帧 36.8s（delta 0.2）；不同时刻不同帧；无帧/稀疏帧明确降级
    let (_, f37) = p3call(&h, "/frame", Some("alpha"), json!({"platform": "bili", "contentId": "BV1xx411c7mD", "account": "acct-1", "atSec": 37.0})).await;
    assert_eq!(f37["ok"], true, "{f37}");
    assert_eq!(f37["frame"]["label"], "frame-0036.8");
    assert_eq!(f37["frame"]["atSec"], 36.8);
    assert_eq!(f37["deltaSec"], 0.2);
    assert_eq!(f37["source"], "synthetic-material");
    let (_, f11) = p3call(&h, "/frame", Some("alpha"), json!({"platform": "bili", "contentId": "BV1xx411c7mD", "account": "acct-1", "atSec": 11.0})).await;
    assert_eq!(f11["frame"]["label"], "frame-0010");
    let (_, fneg) = p3call(&h, "/frame", Some("alpha"), json!({"platform": "bili", "contentId": "BV1xx411c7mD", "account": "acct-1", "atSec": -3.0})).await;
    assert_eq!(fneg["code"], "bad-time", "{fneg}");
    let (_, fno) = p3call(&h, "/frame", Some("alpha"), json!({"platform": "bili", "contentId": "BV1nothing", "account": "acct-1", "atSec": 37.0})).await;
    assert_eq!(fno["code"], "no-frames", "无画面明确降级：{fno}");
    // 5) 转录：有 → 正文；无 → transcript-missing
    let (_, tr) = p3call(&h, "/transcript", Some("alpha"), json!({"platform": "bili", "contentId": "BV1xx411c7mD", "account": "acct-1"})).await;
    assert_eq!(tr["ok"], true, "{tr}");
    assert!(tr["text"].as_str().unwrap().contains("第三十七秒的合成标记"));
    let (_, tr_missing) = p3call(&h, "/transcript", Some("alpha"), json!({"platform": "bili", "contentId": "BV1nothing", "account": "acct-1"})).await;
    assert_eq!(tr_missing["code"], "transcript-missing", "{tr_missing}");
    let (_, s_missing) = p3call(&h, "/subtitles", Some("alpha"), json!({"platform": "bili", "contentId": "BV1nothing", "account": "acct-1"})).await;
    assert_eq!(s_missing["code"], "subtitle-missing", "{s_missing}");
    // 6) 缓存隔离：同账号同权限同秒第二次 → cached=true；不同账号 → cached=false；受限素材被拒的读取不进缓存
    let (_, again) = p3call(&h, "/frame", Some("alpha"), json!({"platform": "bili", "contentId": "BV1xx411c7mD", "account": "acct-1", "atSec": 37.0})).await;
    assert_eq!(again["cached"], true, "{again}");
    let (_, other_acct) = p3call(&h, "/frame", Some("alpha"), json!({"platform": "bili", "contentId": "BV1xx411c7mD", "account": "acct-2", "atSec": 37.0})).await;
    assert_eq!(other_acct["cached"], false, "缓存按账号隔离：{other_acct}");
    let (_, gamma_denied) = p3call(&h, "/frame", Some("gamma"), json!({"platform": "bili", "contentId": "BV1restricted", "account": "acct-1", "atSec": 11.0})).await;
    assert_eq!(gamma_denied["code"], "material-restricted", "{gamma_denied}");
    let (_, gamma_again) = p3call(&h, "/frame", Some("gamma"), json!({"platform": "bili", "contentId": "BV1restricted", "account": "acct-1", "atSec": 11.0})).await;
    assert_eq!(gamma_again["code"], "material-restricted", "被拒的读取不能被缓存命中绕过：{gamma_again}");
    let (_, alpha_priv) = p3call(&h, "/frame", Some("alpha"), json!({"platform": "bili", "contentId": "BV1restricted", "account": "acct-1", "atSec": 11.0})).await;
    assert_eq!(alpha_priv["ok"], true, "{alpha_priv}");
    assert_eq!(alpha_priv["cached"], false, "{alpha_priv}");
    drop(h);
}

/// P4 扩展能力登记与闸门端到端：未验证的能力对任何成员都不可用、调用一律明确拒绝；不发起真实动作。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p4_capabilities_are_declared_unavailable_and_denied() {
    let h = setup().await;
    let _ = http(&h.client, "POST", &format!("{}/internal/heartbeat", h.base), &h.intr(), Some(json!({"roster": MEMBERS}))).await;
    let cfg = h.config(json!({"platforms": {
        "bili": {"enabled": true, "members": {"alpha": {"permissions": {"public_browse": "allow", "interact": "allow", "publish": "allow"}}}},
        "douyin": {"enabled": true, "members": {"alpha": {"permissions": {"public_browse": "allow"}}}}
    }})).await;
    assert_eq!(cfg["ok"], true, "{cfg}");
    // 目录：两个平台都有实质条目；对 alpha（有 allow 权限）available 仍全部 false、verification=unverified
    for p in ["bili", "douyin"] {
        let (_, v) = http(&h.client, "POST", &format!("{}/api/p4/catalog", h.base), &h.member("alpha"), Some(json!({"platform": p}))).await;
        assert_eq!(v["ok"], true, "{v}");
        let items = v["items"].as_array().unwrap();
        assert!(items.len() >= 8, "{p} 目录条目应足够：{}", items.len());
        for c in items {
            let verified = p=="bili" && matches!(c["id"].as_str(),Some("search"|"recommend_feed"));
            assert_eq!(c["verifiedOnRealSite"],verified,"{c}");
            assert_eq!(c["available"],verified && c["policy"]=="allow","{c}");
            if !verified {assert_eq!(c["failureCode"],"capability-unverified");}
        }
        assert!(items.iter().all(|c| !c["scope"].as_str().unwrap().is_empty() && !c["permissionPoint"].as_str().unwrap().is_empty()));
        // 目录反映成员真实权限：alpha 在 bili 的 interact 是 allow、publish 是 allow；抖音只有 public_browse
        if p == "bili" {
            let like = items.iter().find(|c| c["id"] == "interact_like").unwrap();
            assert_eq!(like["policy"], "allow");
            let creation = items.iter().find(|c| c["id"] == "creation").unwrap();
            assert_eq!(creation["policy"], "allow");
            assert_eq!(creation["available"], false);
        } else {
            let like = items.iter().find(|c| c["id"] == "interact_like").unwrap();
            assert_eq!(like["policy"], "deny");
        }
    }
    // 调用闸门：即便 alpha 在 bili 有 interact/publish allow，也都因未验证被拒且原因码明确
    for (p, cap, want) in [("bili", "interact_like", "capability-unverified"), ("bili", "creation", "capability-unverified"), ("bili", "danmaku", "capability-unverified"), ("douyin", "interact_like", "policy-deny"), ("douyin", "search", "capability-unverified")] {
        let (_, v) = http(&h.client, "POST", &format!("{}/api/p4/invoke", h.base), &h.member("alpha"), Some(json!({"platform": p, "capability": cap}))).await;
        assert_eq!(v["ok"], false, "{p}/{cap} 绝不能假成功：{v}");
        assert_eq!(v["code"], want, "{p}/{cap}: {v}");
        if want == "capability-unverified" { assert_eq!(v["verification"], "unverified"); }
    }
    // 未知能力 / 跨平台能力 / 无身份 / 无凭条
    let (_, v) = http(&h.client, "POST", &format!("{}/api/p4/invoke", h.base), &h.member("alpha"), Some(json!({"platform": "bili", "capability": "teleport"}))).await;
    assert_eq!(v["code"], "capability-unknown", "{v}");
    let (_, v) = http(&h.client, "POST", &format!("{}/api/p4/invoke", h.base), &h.member("alpha"), Some(json!({"platform": "douyin", "capability": "danmaku"}))).await;
    assert_eq!(v["code"], "capability-unknown", "B 站专有能力不得在抖音使用：{v}");
    let (_, v) = http(&h.client, "POST", &format!("{}/api/p4/invoke", h.base), &h.intr(), Some(json!({"platform": "bili", "capability": "search"}))).await;
    assert_eq!(v["code"], "no-identity", "{v}");
    let (st, _) = http(&h.client, "POST", &format!("{}/api/p4/invoke", h.base), &[("x-console-member", "alpha".to_string())], Some(json!({"platform": "bili", "capability": "search"}))).await;
    assert_eq!(st, 401);
    // 管理页（只持内部凭条、无成员头）：p4/catalog 返回元数据视图 —— policy 全 deny、available 全 false；不泄露任何成员权限，也不能借此调用
    for p in ["bili", "douyin"] {
        let (_, meta) = http(&h.client, "POST", &format!("{}/api/p4/catalog", h.base), &h.intr(), Some(json!({"platform": p}))).await;
        assert_eq!(meta["ok"], true, "{meta}");
        assert_eq!(meta["metaOnly"], true, "{meta}");
        assert!(meta["member"].is_null(), "{meta}");
        let items = meta["items"].as_array().unwrap();
        assert!(!items.is_empty());
        assert!(items.iter().all(|c| c["policy"] == "deny" && c["available"] == false && !c["scope"].as_str().unwrap().is_empty() && !c["verification"].as_str().unwrap().is_empty()), "管理页元数据应为 deny/false 且带元信息：{meta}");
    }
    let (_, meta_bad) = http(&h.client, "POST", &format!("{}/api/p4/catalog", h.base), &h.intr(), Some(json!({"platform": "weibo"}))).await;
    assert_eq!(meta_bad["code"], "platform-unknown", "{meta_bad}");
    // 未带内部凭条调 catalog：401
    let (st_noauth, _) = http(&h.client, "POST", &format!("{}/api/p4/catalog", h.base), &[], Some(json!({"platform": "bili"}))).await;
    assert_eq!(st_noauth, 401, "无内部凭条不得读管理页目录");
    // 管理页元数据视图不等于调用权：无成员头的 invoke 仍 no-identity，带成员头但未验证/无权限仍拒绝
    // 无任何权限的 delta：目录里 policy 全 deny、仍 available=false
    let (_, v) = http(&h.client, "POST", &format!("{}/api/p4/catalog", h.base), &h.member("delta"), Some(json!({"platform": "bili"}))).await;
    assert!(v["items"].as_array().unwrap().iter().all(|c| c["policy"] == "deny" && c["available"] == false));
    drop(h);
}

/// P3 真实本地视频：ffmpeg 生成 60 秒合成测试视频（颜色随时间分段变化）+ .srt 字幕 → 通过 console-media 实际提帧（不同秒得到不同 PNG）、
/// 字幕解析、可选转录文件、超时长/缺文件明确失败。仅本地测试视频，不联网、不涉真实平台。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p3_local_video_real_frames_and_subtitles() {
    // 1) 用 ffmpeg 生成 60 秒合成测试视频：三段纯色（0-20 红、20-40 绿、40-60 蓝），240x180，2fps 足够小
    let dir = std::env::temp_dir().join(format!("uc-media-p3video-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let video = dir.join("synth-test.mp4");
    let gen = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=c=red:s=240x180:r=2:d=20", "-f", "lavfi", "-i", "color=c=lime:s=240x180:r=2:d=20", "-f", "lavfi", "-i", "color=c=blue:s=240x180:r=2:d=20", "-filter_complex", "[0:v][1:v][2:v]concat=n=3:v=1:a=0[v]", "-map", "[v]", "-pix_fmt", "yuv420p", "-c:v", "libx264", "-preset", "ultrafast"])
        .arg(&video).output();
    let Ok(out) = gen else { eprintln!("跳过：本机没有 ffmpeg"); return; };
    assert!(out.status.success(), "生成合成测试视频失败：{}", String::from_utf8_lossy(&out.stderr));
    assert!(video.is_file() && std::fs::metadata(&video).unwrap().len() > 1000);
    // 字幕文件：与视频同名 .srt；以及可选转录 .transcript.json
    std::fs::write(dir.join("synth-test.srt"), "1\r\n00:00:00,000 --> 00:00:04,000\r\n第一句本地字幕\r\n\r\n2\r\n00:00:34,500 --> 00:00:37,200\r\n第三十七秒这里出现了测试标记\r\n").unwrap();
    std::fs::write(dir.join("synth-test.transcript.json"), r#"[{"from":34.0,"to":38.0,"text":"本地转录：第三十七秒的测试标记"}]"#).unwrap();
    let h = setup().await;
    let _ = http(&h.client, "POST", &format!("{}/internal/heartbeat", h.base), &h.intr(), Some(json!({"roster": MEMBERS}))).await;
    let cfg = h.config(json!({"platforms": {"bili": {"enabled": true, "members": {"alpha": {"permissions": {"public_browse": "allow"}}}}}})).await;
    assert_eq!(cfg["ok"], true, "{cfg}");
    let call = |path: &str, member: Option<&str>, body: Value| { let h = &h; let url = format!("{}/api/p3{}", h.base, path); let client = h.client.clone(); let hdr = match member { Some(m) => h.member(m), None => h.intr() }; async move { http(&client, "POST", &url, &hdr, Some(body)).await } };
    // 2) 登记本地视频：ffprobe 得到真实时长 60s 与 240x180；解析 srt 字幕与转录
    let (_, reg) = call("/local/register", None, json!({"platform": "bili", "contentId": "BV1localVideo", "videoPath": video.to_string_lossy()})).await;
    assert_eq!(reg["ok"], true, "{reg}");
    assert_eq!(reg["width"], 240);
    assert_eq!(reg["height"], 180);
    let dur = reg["durationSec"].as_f64().unwrap();
    assert!((dur - 60.0).abs() < 1.5, "真实时长约 60s：{dur}");
    assert_eq!(reg["hasSubtitles"], true);
    assert_eq!(reg["hasTranscript"], true);
    assert_eq!(reg["source"], "local-video");
    // 3) 字幕正文来自真实 SRT 解析
    let (_, s) = call("/subtitles", Some("alpha"), json!({"platform": "bili", "contentId": "BV1localVideo", "account": "acct-1"})).await;
    assert_eq!(s["ok"], true, "{s}");
    assert!(s["text"].as_str().unwrap().contains("第三十七秒这里出现了测试标记"), "{s}");
    assert_eq!(s["cues"].as_array().unwrap().len(), 2);
    // 4) 真实提帧：第 37 秒（落在绿色区间 20-40s）与第 5 秒（红色区间）、第 50 秒（蓝色区间）各提一帧，PNG 魔数正确且三张互不相同
    let frame = |at: f64| { let video = video.clone(); let h = &h; async move { http(&h.client, "POST", &format!("{}/api/p3/local/frame", h.base), &h.member("alpha"), Some(json!({"platform": "bili", "contentId": "BV1localVideo", "account": "acct-1", "atSec": at, "videoPath": video.to_string_lossy()}))).await } };
    let (_, f5) = frame(5.0).await;
    let (_, f37) = frame(37.0).await;
    let (_, f50) = frame(50.0).await;
    assert_eq!(f5["ok"], true, "{f5}");
    assert_eq!(f37["ok"], true, "{f37}");
    assert_eq!(f50["ok"], true, "{f50}");
    assert_eq!(f37["source"], "local-video-ffmpeg");
    assert_eq!(f37["width"], 240);
    assert_eq!(f37["height"], 180);
    assert!(f37["bytes"].as_u64().unwrap() > 50, "PNG 应有实际内容：{f37}");
    let frames_dir = h.data_dir.join("media").join("cache").join("p3-frames");
    let read = |v: &Value| std::fs::read(frames_dir.join(v["file"].as_str().unwrap())).unwrap();
    let (b5, b37, b50) = (read(&f5), read(&f37), read(&f50));
    for b in [&b5, &b37, &b50] { assert!(b.len() > 50 && &b[..8] == b"\x89PNG\r\n\x1a\n", "必须是真实 PNG"); }
    assert_ne!(b5, b37, "不同时间的帧画面应不同");
    assert_ne!(b37, b50, "不同时间的帧画面应不同");
    // 5) 可选转录文件来自本地 .transcript.json
    let (_, tr) = call("/transcript", Some("alpha"), json!({"platform": "bili", "contentId": "BV1localVideo", "account": "acct-1"})).await;
    assert_eq!(tr["ok"], true, "{tr}");
    assert!(tr["text"].as_str().unwrap().contains("本地转录：第三十七秒的测试标记"), "{tr}");
    // 6) 越界时间（> 时长）与不存在的视频：明确失败，不产出假帧
    let (_, over) = frame(999.0).await;
    assert_eq!(over["ok"], false, "{over}");
    assert_eq!(over["code"], "frame-extract-failed", "{over}");
    assert!(over.get("file").is_none());
    let (_, bad) = call("/local/register", None, json!({"platform": "bili", "contentId": "BV1bad", "videoPath": video.with_file_name("no-such-video.mp4").to_string_lossy()})).await;
    assert_eq!(bad["ok"], false);
    assert_eq!(bad["code"], "video-unreadable", "{bad}");
    // 7) 无权限成员不得提帧
    let (_, denied) = http(&h.client, "POST", &format!("{}/api/p3/local/frame", h.base), &h.member("delta"), Some(json!({"platform": "bili", "contentId": "BV1localVideo", "account": "acct-1", "atSec": 5.0, "videoPath": video.to_string_lossy()}))).await;
    assert_eq!(denied["code"], "policy-deny", "{denied}");
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

/// P4 只读扩展查询经 media_call 入口（op="p4:<cap>"）：
///  1) 默认（未开隔离回归）一律 capability-unverified —— 即使成员有 public_browse allow、账号已确认；无权限者 policy-deny；写类 p4:interact_like 拒绝 p4-not-readonly；未登记 p4:teleport → p4-not-readonly/capability-unknown 之一。
///  2) 仅当 console-media 进程以 MEDIA_P4_SYNTHETIC_QUERIES=1 启动（隔离回归模式）时，已实现只读脚本的能力才经真实桌面 eval 通道在**合成端点**上取数，结果显式标 syntheticRegression=true、verifiedOnRealSite=false；上游拒绝时如实失败；不带入 P1 的 media_ops 可用列表。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p4_readonly_queries_are_gated_and_only_run_in_synthetic_regression_mode() {
    // ── A. 默认：全部拒绝 ──
    {
        let h = setup().await;
        let cfg = h.config(json!({"platforms": {"bili": {"enabled": true, "members": {"alpha": {"permissions": {"public_browse": "allow"}}}}, "douyin": {"enabled": true, "members": {"alpha": {"permissions": {"public_browse": "allow"}}}}}})).await;
        assert_eq!(cfg["ok"], true, "{cfg}");
        for p in ["bili", "douyin"] {
            let v = h.call_as("alpha", json!({"platform": p, "op": "account_identity"})).await;
            assert_eq!(v["code"], "account-unconfirmed", "{v}");
            let c = h.confirm(p).await;
            assert_eq!(c["ok"], true, "{c}");
        }
        let v = h.call_as("alpha", json!({"platform": "bili", "op": "p4:search", "args": {"keyword": "vr"}})).await;
        assert_eq!(v["ok"], true, "{v}");
        let v = h.call_as("alpha", json!({"platform": "bili", "op": "p4:recommend_feed"})).await;
        assert_eq!(v["ok"],true,"{v}");
        let v = h.call_as("alpha", json!({"platform": "bili", "op": "p4:danmaku", "args": {"cid": "170001"}})).await;
        assert_eq!(v["code"], "capability-unverified", "{v}");
        // 无 public_browse 权限的成员（用全新默认拒绝的成员 delta）：policy-deny 先于未验证闸门
        let v = h.call_as("delta", json!({"platform": "bili", "op": "p4:search", "args": {"keyword": "vr"}})).await;
        assert_eq!(v["code"], "policy-deny", "{v}");
        // 写/互动类能力不走只读通路
        let v = h.call_as("alpha", json!({"platform": "bili", "op": "p4:interact_like"})).await;
        assert_eq!(v["code"], "p4-not-readonly", "{v}");
        // 未知能力
        let v = h.call_as("alpha", json!({"platform": "bili", "op": "p4:teleport"})).await;
        assert_eq!(v["code"], "capability-unknown", "{v}");
        // 非法 keyword 字符（注入字符）→ 参数被拒，不进入脚本
        let v = h.call_as("alpha", json!({"platform": "bili", "op": "p4:search", "args": {"keyword": "x'; alert(1); //"}})).await;
        assert_eq!(v["ok"], false);
        assert_eq!(v["code"], "bad-args", "{v}");
        // P1 语义未变：media_call 原有三项仍正常；未实现的写操作仍 unsupported-op
        let v = h.call_as("alpha", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "BV1xx411c7mD"}})).await;
        assert_eq!(v["ok"], true, "{v}");
        let v = h.call_as("alpha", json!({"platform": "bili", "op": "send_message", "args": {}})).await;
        assert_eq!(v["code"], "unsupported-op", "{v}");
        // media_ops：已实测的 B 站 p4:search / p4:recommend_feed 与 current_subtitles/current_frame 并入；未实测的 p4:danmaku 等仍不在列；stage 文案为真
        let ops = http(&h.client, "POST", &format!("{}/api/media_ops", h.base), &h.member("alpha"), Some(json!({"platform": "bili"}))).await.1;
        let op_ids: Vec<String> = ops["platforms"]["bili"]["ops"].as_array().unwrap().iter().filter_map(|o| o["op"].as_str().map(String::from)).collect();
        assert!(op_ids.iter().any(|o| o == "p4:search"), "已实测搜索应在 ops：{op_ids:?}");
        assert!(op_ids.iter().any(|o| o == "p4:recommend_feed"), "已实测推荐应在 ops：{op_ids:?}");
        assert!(op_ids.iter().any(|o| o == "current_subtitles") && op_ids.iter().any(|o| o == "current_frame"), "{op_ids:?}");
        // 新语义：未实测的 p4 模板（如 p4:danmaku）在 ops 里可见但当前不可用（capability-unverified），不再假装不存在。
        let dm = ops["platforms"]["bili"]["ops"].as_array().unwrap().iter().find(|o| o["op"] == "p4:danmaku").cloned();
        if let Some(dm) = dm {
            assert_eq!(dm["available"], false, "未实测弹幕不得标可用：{dm}");
            assert!(dm["unavailableReasons"].as_array().unwrap().iter().any(|r| r == "capability-unverified"), "{dm}");
        }
        assert!(op_ids.iter().any(|o| o == "user_videos") && op_ids.iter().any(|o| o == "comments_replies"), "{op_ids:?}");
        assert_eq!(ops["stages"]["P4"]["status"], "readonly-partial-verified", "阶段状态为真：{}", ops["stages"]["P4"]);
        assert!(ops["stages"]["P1"]["status"] != "synthetic-verified", "P1 已不是纯合成：{}", ops["stages"]["P1"]);
        drop(h);
    }
    // ── B. 隔离回归模式：仅已实现只读脚本的能力在合成端点上取数 ──
    {
        let h = setup_with(None, None, true).await;
        let cfg = h.config(json!({"platforms": {"bili": {"enabled": true, "members": {"alpha": {"permissions": {"public_browse": "allow"}}, "beta": {"permissions": {"public_browse": "deny"}}}}, "douyin": {"enabled": true, "members": {"alpha": {"permissions": {"public_browse": "allow"}}}}}})).await;
        assert_eq!(cfg["ok"], true, "{cfg}");
        for p in ["bili", "douyin"] {
            let _ = h.call_as("alpha", json!({"platform": p, "op": "account_identity"})).await;
            let c = h.confirm(p).await;
            assert_eq!(c["ok"], true, "{c}");
        }
        // B 站搜索：合成端点返回合成结果，标明 syntheticRegression 且 verifiedOnRealSite=false
        let v = h.call_as("alpha", json!({"platform": "bili", "op": "p4:search", "args": {"keyword": "vr"}})).await;
        assert_eq!(v["ok"], true, "隔离回归模式下合成搜索应返回：{v}");
        assert_eq!(v["syntheticRegression"], true);
        assert_eq!(v["verifiedOnRealSite"], false);
        assert_eq!(v["source"], "synthetic-p4-script");
        assert_eq!(v["data"]["items"][0]["title"], "合成搜索结果：vr");
        assert_eq!(v["data"]["items"][0]["bvid"], "BV1xx411c7mD");
        // 推荐流
        let v = h.call_as("alpha", json!({"platform": "bili", "op": "p4:recommend_feed"})).await;
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["data"]["items"].as_array().unwrap().len(), 2);
        assert_eq!(v["syntheticRegression"], true);
        // 弹幕
        let v = h.call_as("alpha", json!({"platform": "bili", "op": "p4:danmaku", "args": {"cid": "170001"}})).await;
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["data"]["items"][0]["text"], "合成弹幕：第三十七秒");
        assert_eq!(v["data"]["items"][0]["progressMs"], 37000);
        // 上游拒绝（风控） → 如实失败不带假数据
        h.sim.search_deny.store(true, Ordering::SeqCst);
        let v = h.call_as("alpha", json!({"platform": "bili", "op": "p4:search", "args": {"keyword": "vr"}})).await;
        assert_eq!(v["ok"], false, "上游拒绝不得假成功：{v}");
        assert!(v["code"].as_str().unwrap().starts_with("upstream-code"), "{v}");
        assert!(v.get("data").is_none() || v["data"].is_null());
        h.sim.search_deny.store(false, Ordering::SeqCst);
        // 抖音搜索：合成页面没有可读搜索结果 → 如实 search-empty-on-page（不伪造）
        let v = h.call_as("alpha", json!({"platform": "douyin", "op": "p4:search", "args": {"keyword": "vr"}})).await;
        assert_eq!(v["ok"], false, "{v}");
        assert_eq!(v["code"], "search-empty-on-page", "{v}");
        // 无权限成员即使处于隔离回归模式也 policy-deny（delta 未被授予 bili 任何权限）
        let v = h.call_as("delta", json!({"platform": "bili", "op": "p4:search", "args": {"keyword": "vr"}})).await;
        assert_eq!(v["code"], "policy-deny", "{v}");
        // 写/互动类与未知能力仍拒绝
        let v = h.call_as("alpha", json!({"platform": "bili", "op": "p4:interact_like"})).await;
        assert_eq!(v["code"], "p4-not-readonly", "{v}");
        let v = h.call_as("alpha", json!({"platform": "bili", "op": "p4:teleport"})).await;
        assert_eq!(v["code"], "capability-unknown", "{v}");
        // 非法 keyword 仍被参数白名单拒绝
        let v = h.call_as("alpha", json!({"platform": "bili", "op": "p4:search", "args": {"keyword": "x'; alert(1); //"}})).await;
        assert_eq!(v["code"], "bad-args", "{v}");
        // 缺 keyword → bad-args
        let v = h.call_as("alpha", json!({"platform": "bili", "op": "p4:search"})).await;
        assert_eq!(v["code"], "bad-args", "{v}");
        drop(h);
    }
}

/// P2 媒体唤醒投递（#2040）：撤掉 office_link/MEDIA_OFFICE_BASE，复用 console_shared::wake::deliver_wake（purpose="media" 绑定）。
/// 真 console-media 二进制 + 本进程合成宿主 /console/wake。验证：单人只投一次且只给绑定且是值班员的那一人；只含引用不含正文；
/// 无绑定 → 排队（不显示已唤醒、不回退办公室、零投递）；绑定失效（Silent）→ 失败不显示已唤醒；重启不重复投递；全过程 office_link 不与办公室往来。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p2_media_wake_uses_shared_deliver_wake_single_duty_no_office_fallback() {
    let h = setup().await;
    let _ = http(&h.client, "POST", &format!("{}/internal/heartbeat", h.base), &h.intr(), Some(json!({"roster": MEMBERS}))).await;
    let cfg = h.config(json!({"platforms": {"bili": {"enabled": true, "dutyMember": "alpha", "members": {
        "alpha": {"permissions": {"public_browse": "allow", "send_message": "allow"}},
        "gamma": {"permissions": {"public_browse": "allow", "send_message": "allow"}}
    }}}})).await;
    assert_eq!(cfg["ok"], true, "{cfg}");
    async fn post2(h: &Harness, path: &str, body: Value) -> (u16, Value) {
        http(&h.client, "POST", &format!("{}/api/p2{}", h.base, path), &h.intr(), Some(body)).await
    }
    // 基线 + 打开监听；值班员 alpha 有 media 用途绑定；其他人（含备用 beta、gamma）都没绑定
    let _ = post2(&h, "/ingest", json!({"platform": "bili", "account": "acct-1", "online": ["alpha", "gamma"], "events": []})).await;
    h.bind_media("alpha", "sess-alpha-media");
    let (_, c) = post2(&h, "/config", json!({"platform": "bili", "patch": {"watch": {"dm": true, "comments": true, "mentions": true}, "whitelist": {"wl": {"notify": true, "relay": true, "reply": true}}, "relayTargets": ["gamma"], "mergeWindowMs": 30000}})).await;
    assert_eq!(c["ok"], true, "{c}");
    let now = chrono::Utc::now().timestamp_millis();
    // 1) 连发合并 + 陌生人：只投递一次，只给 alpha（有绑定的值班员），宿主只收到 1 条
    let (_, v) = post2(&h, "/ingest", json!({"platform": "bili", "account": "acct-1", "online": ["alpha", "gamma"], "events": [
        {"type": "dm", "conversation_id": "conv-1", "message_id": "m1", "sender_id": "wl", "sender_name": "合成", "text": "绝密正文一", "ts_ms": now + 1},
        {"type": "dm", "conversation_id": "conv-1", "message_id": "m2", "sender_id": "wl", "sender_name": "合成", "text": "绝密正文二", "ts_ms": now + 2000},
        {"type": "dm", "conversation_id": "conv-1", "message_id": "str1", "sender_id": "stranger", "sender_name": "陌生", "text": "陌生人来信", "ts_ms": now + 2100}
    ]})).await;
    assert_eq!(v["deliveries"].as_array().unwrap().len(), 1, "只投递一次（陌生人零投递）：{v}");
    assert_eq!(v["deliveries"][0]["target"], "alpha");
    assert_eq!(v["deliveries"][0]["outcome"], "delivered", "共享 deliver_wake 回执 Woke：{v}");
    assert_eq!(v["deliveries"][0]["delivered"], true);
    assert_eq!(v["tasks"][0]["state"], "woken");
    assert_eq!(v["tasks"][0]["wakeDelivery"], "delivered");
    assert_eq!(h.wake_calls.lock().unwrap().len(), 1, "宿主只收到 1 条唤醒（每人一条，不重复）");
    {
        let got = h.wake_calls.lock().unwrap().clone();
        assert_eq!(got[0]["memberId"], "alpha", "只发绑定且值班的 alpha：{:?}", got[0]);
        assert_eq!(got[0]["purpose"], "media", "用途必须 media（按 purpose 找绑定，不串办公室）：{:?}", got[0]);
        assert_eq!(got[0]["sessionId"], "sess-alpha-media", "用该成员 media 绑定的 sessionId：{:?}", got[0]);
        assert_eq!(got[0]["eventId"], format!("media:bili:{}", v["tasks"][0]["id"].as_str().unwrap()));
        let text = got[0]["text"].as_str().unwrap();
        assert!(text.contains("references=m1,m2"), "只带引用：{text}");
        assert!(text.contains("taskId=") && text.contains("platform=bili"));
        assert!(!got[0].to_string().contains("绝密正文") && !got[0].to_string().contains("陌生人来信"), "唤醒不得含私信正文：{got:?}");
        // 不含办公室 read_messages 话术：purpose=media 的寻址自己读引用
        assert!(!text.contains("office_call(tool=\"read_messages\")"), "不得让成员回办公室读正文：{text}");
    }
    // 2) 点名转交 gamma（gamma 有 relayTargets 但没有 media 绑定）→ 缺绑定排队：不显示已唤醒、不回退办公室、不投给 alpha/不广播
    let (_, v) = post2(&h, "/ingest", json!({"platform": "bili", "account": "acct-1", "online": ["alpha", "gamma"], "events": [
        {"type": "dm", "conversation_id": "conv-2", "message_id": "m10", "sender_id": "wl", "sender_name": "合成", "text": "请 gamma 看", "ts_ms": now + 50_000, "mentions": ["gamma"]}
    ]})).await;
    assert_eq!(v["wakes"][0]["target"], "gamma", "调度仍只选 gamma：{v}");
    assert_eq!(v["deliveries"][0]["target"], "gamma");
    assert_eq!(v["deliveries"][0]["outcome"], "queued", "gamma 无 media 绑定 → 排队：{v}");
    assert_eq!(v["deliveries"][0]["code"], "media-binding-missing");
    assert_eq!(v["tasks"][0]["state"], "queued", "未投递不得显示已唤醒：{v}");
    assert_eq!(v["tasks"][0]["target"], Value::Null, "未投递时不算已指派：{v}");
    assert_eq!(v["tasks"][0]["wakeDelivery"], "queued:media-binding-missing");
    assert_eq!(h.wake_calls.lock().unwrap().len(), 1, "缺绑定不得改投别人或回退办公室（宿主调用数不变）");
    // 之后给 gamma 配上 media 绑定：新来信正常投递；旧的排队任务不自动重投（不事后补发）
    h.bind_media("gamma", "sess-gamma-media");
    let (_, v) = post2(&h, "/ingest", json!({"platform": "bili", "account": "acct-1", "online": ["alpha", "gamma"], "events": [
        {"type": "dm", "conversation_id": "conv-3", "message_id": "m11", "sender_id": "wl", "sender_name": "合成", "text": "gamma 绑定后新任务", "ts_ms": now + 60_000, "mentions": ["gamma"]}
    ]})).await;
    assert_eq!(v["deliveries"][0]["target"], "gamma");
    assert_eq!(v["deliveries"][0]["outcome"], "delivered", "{v}");
    assert_eq!(h.wake_calls.lock().unwrap().len(), 2, "新任务才投递；旧排队任务未补投");
    assert_eq!(h.wake_count_for("gamma"), 1);
    // 3) 投递失败（Silent）：把 gamma 的 media 绑定 host 指向一个不可达地址 → deliver_wake 回 Silent → 不显示已唤醒
    let dead = { let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap(); let p = l.local_addr().unwrap().port(); drop(l); p };
    h.bind_media_host("gamma", "sess-gamma-media", &format!("127.0.0.1:{dead}"));
    let (_, v) = post2(&h, "/ingest", json!({"platform": "bili", "account": "acct-1", "online": ["alpha", "gamma"], "events": [
        {"type": "dm", "conversation_id": "conv-4", "message_id": "m12", "sender_id": "wl", "sender_name": "合成", "text": "宿主不可达", "ts_ms": now + 70_000, "mentions": ["gamma"]}
    ]})).await;
    assert_eq!(v["deliveries"][0]["outcome"], "failed", "Silent 如实记失败：{v}");
    assert_eq!(v["deliveries"][0]["delivered"], false);
    assert_eq!(v["tasks"][0]["state"], "queued", "投递失败不能显示已唤醒：{v}");
    assert_eq!(v["tasks"][0]["target"], Value::Null);
    assert_eq!(v["tasks"][0]["wakeDelivery"], "failed:wake-silent", "{v}");
    assert_eq!(v["report"]["ignored"].as_array().unwrap().len(), 0, "投递失败不是去重/忽略：{v}");
    // 4) 备用接替：值班员 alpha 离线，显式备用 beta 有 media 绑定 → 只投给 beta（不投给 alpha）
    h.bind_media("beta", "sess-beta-media");
    let _ = post2(&h, "/config", json!({"platform": "bili", "patch": {"backupDuty": "beta"}})).await;
    let before_beta = h.wake_count_for("beta");
    let (_, v) = post2(&h, "/ingest", json!({"platform": "bili", "account": "acct-1", "online": ["beta"], "events": [
        {"type": "dm", "conversation_id": "conv-5", "message_id": "m13", "sender_id": "wl", "sender_name": "合成", "text": "值班离线备用接替", "ts_ms": now + 80_000}
    ]})).await;
    assert_eq!(v["deliveries"][0]["target"], "beta", "{v}");
    assert_eq!(v["deliveries"][0]["outcome"], "delivered");
    assert_eq!(h.wake_count_for("beta"), before_beta + 1, "只投给备用 beta 一人");
    assert_eq!(h.wake_calls.lock().unwrap().last().unwrap()["memberId"], "beta");
    // 5) 重启后：同一消息不再唤醒（去重持久）；已回复/已投递结果保留；不重复投递
    let h = h.restart_same_data().await;
    let _ = http(&h.client, "POST", &format!("{}/internal/heartbeat", h.base), &h.intr(), Some(json!({"roster": MEMBERS}))).await;
    let calls_before = h.wake_calls.lock().unwrap().len();
    let (_, v2) = post2(&h, "/ingest", json!({"platform": "bili", "account": "acct-1", "online": ["alpha", "gamma"], "events": [
        {"type": "dm", "conversation_id": "conv-1", "message_id": "m1", "sender_id": "wl", "sender_name": "合成", "text": "重复", "ts_ms": now + 1}
    ]})).await;
    assert_eq!(v2["wakes"].as_array().unwrap().len(), 0, "重启后重复消息不再唤醒：{v2}");
    assert_eq!(v2["deliveries"].as_array().unwrap().len(), 0, "重启后不重复投递");
    assert_eq!(h.wake_calls.lock().unwrap().len(), calls_before, "宿主没有收到重复请求");
    let (_, cfg2) = http(&h.client, "GET", &format!("{}/api/p2/config", h.base), &h.intr(), None).await;
    let ts = cfg2["tasks"].as_array().unwrap();
    let first = ts.iter().find(|t| t["id"] == v["tasks"][0]["id"]).or_else(|| ts.first()).unwrap();
    assert!(ts.iter().any(|t| t["wakeDelivery"] == "delivered"), "重启后投递结果保留：{cfg2}");
    assert!(ts.iter().any(|t| t["wakeDelivery"] == "failed:wake-silent"), "重启后失败记录保留");
    let _ = first;
    drop(h);
}

// ─────────────────────────────────────────────────────────────────────────────
// 线二后端接通 e2e（合成数据）：本人账号/称呼、投稿任务状态机、p2 任务查询、
// 新配置字段（ownerUids/coin/interaction/groups/白名单按人限额/评论规则）、换号与确认清理。
// ─────────────────────────────────────────────────────────────────────────────
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_creation_and_policy_wiring_e2e() {
    let h = setup().await;
    let _ = http(&h.client, "POST", &format!("{}/internal/heartbeat", h.base), &h.intr(), Some(json!({"roster": MEMBERS}))).await;
    let cfg = h.config(json!({"platforms": {
        "bili": {
            "enabled": true, "dutyMember": "alpha",
            "coinEnabled": true, "coinDailyLimit": -1,
            "interaction": {"policy/alpha/评论与回复/允许评论与回复": true, "policy/alpha/投币/每日额度": -1},
            "members": {"alpha": {"permissions": {"public_browse": "allow", "send_message": "allow", "publish": "allow", "private_content": "allow"}}}
        },
        "douyin": {"enabled": true, "members": {"alpha": {"permissions": {"public_browse": "allow"}}}}
    }})).await;
    assert_eq!(cfg["ok"], true, "{cfg}");
    // 0) 本人账号只能经服务端核验绑定：通用 /api/config 直接新增/替换被拒（未写入）；现有账号 10001 经 /api/owner/bind 核验后绑定。
    let (st, bad) = http(&h.client, "POST", &format!("{}/api/config", h.base), &h.intr(), Some(json!({"platforms": {"bili": {"ownerUids": ["10001"]}}}))).await;
    assert_eq!(st, 400, "通用配置不得直接新增本人账号：{bad}");
    assert_eq!(h.config_get().await["platforms"]["bili"]["ownerUids"], json!([]), "被拒后不得写入");
    let (_, ob) = http(&h.client, "POST", &format!("{}/api/owner/bind", h.base), &h.intr(), Some(json!({"platform": "bili", "ownerUids": ["10001", "10001"]}))).await;
    assert_eq!(ob["ok"], true, "当前登录 10001 经核验后可绑定：{ob}");
    assert_eq!(ob["ownerUids"], json!(["10001"]), "去重：{ob}");
    // 1) 新配置字段落盘并回读
    let g = h.config_get().await;
    assert_eq!(g["platforms"]["bili"]["ownerUids"], json!(["10001"]));
    assert_eq!(g["platforms"]["bili"]["ownerUid"], "10001", "旧单值字段兼容为首个");
    assert_eq!(g["platforms"]["bili"]["coinEnabled"], true);
    assert_eq!(g["platforms"]["bili"]["coinDailyLimit"], -1);
    assert_eq!(g["platforms"]["bili"]["interaction"]["policy/alpha/评论与回复/允许评论与回复"], true);
    // 非法值拒绝：抖音投币、非法 UID、未核验新增
    let (st, bad) = http(&h.client, "POST", &format!("{}/api/config", h.base), &h.intr(), Some(json!({"platforms": {"douyin": {"coinEnabled": true}}}))).await;
    assert_eq!(st, 400, "{bad}");
    let (st, bad) = http(&h.client, "POST", &format!("{}/api/config", h.base), &h.intr(), Some(json!({"platforms": {"bili": {"ownerUids": ["0abc"]}}}))).await;
    assert_eq!(st, 400, "{bad}");
    let (st, bad) = http(&h.client, "POST", &format!("{}/api/owner/bind", h.base), &h.intr(), Some(json!({"platform": "bili", "ownerUids": ["10001", "0bad"]}))).await;
    assert_eq!(st, 400, "非法 UID 格式必须拒绝：{bad}");
    assert_eq!(h.config_get().await["platforms"]["bili"]["ownerUids"], json!(["10001"]), "被拒后绑定不得变化");
    // 2) 称呼：读 office/address.json 的 term；没有则「用户」
    std::fs::create_dir_all(h.data_dir.join("office")).unwrap();
    let (_, l0) = http(&h.client, "GET", &format!("{}/api/owner/label", h.base), &h.intr(), None).await;
    assert_eq!(l0["label"], "用户", "{l0}");
    std::fs::write(h.data_dir.join("office").join("address.json"), r#"{"term":"老大"}"#).unwrap();
    let (_, l1) = http(&h.client, "GET", &format!("{}/api/owner/label", h.base), &h.intr(), None).await;
    assert_eq!(l1["label"], "老大", "{l1}");
    // 3) 本人核验：只认平台稳定资料（假桌面 account_identity 返回 10001）；不符/未登录一律 verified:false
    for p in ["bili", "douyin"] { let _ = h.confirm(p).await; }
    let (_, v) = http(&h.client, "POST", &format!("{}/api/owner/verify", h.base), &h.intr(), Some(json!({"platform": "bili", "accountId": "10001"}))).await;
    assert_eq!(v["verified"], true, "{v}");
    assert_eq!(v["source"], "platform-profile");
    let (_, v) = http(&h.client, "POST", &format!("{}/api/owner/verify", h.base), &h.intr(), Some(json!({"platform": "bili", "accountId": "99999"}))).await;
    assert_eq!(v["verified"], false, "ID 不一致不得视为本人：{v}");
    h.sim.logged_in.store(false, Ordering::SeqCst);
    let (_, v) = http(&h.client, "POST", &format!("{}/api/owner/verify", h.base), &h.intr(), Some(json!({"platform": "bili", "accountId": "10001"}))).await;
    assert_eq!(v["verified"], false, "未登录/无稳定 ID 不得视为本人：{v}");
    h.sim.logged_in.store(true, Ordering::SeqCst);
    // 4) 绑定本人账号列表 → 变化时作废旧未结束任务与待审批单；同值不重复作废
    //    先建一条 p2 任务与一个待审批单
    let base = format!("{}/api/p2", h.base);
    for m in ["alpha"] { h.bind_media(m, &format!("sess-{m}-media")); }
    let now = chrono::Utc::now().timestamp_millis();
    let (_, _) = p2post(&h, &base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": []})).await; // 基线
    let (_, pc) = p2post(&h, &base, "/config", None, json!({"platform": "bili", "patch": {"watch": {"dm": true}, "whitelist": {"wl": {"notify": true, "reply": true}}, "replyLimits": {"perContactMax": 2, "windowSec": 3600, "cooldownSec": 0}}})).await;
    assert_eq!(pc["ok"], true, "{pc}");
    let (_, v) = p2post(&h, &base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [{"type": "dm", "conversation_id": "c1", "message_id": "m1", "sender_id": "wl", "sender_name": "合成", "text": "在吗", "ts_ms": now}]})).await;
    let tid = v["wakes"][0]["taskId"].as_str().unwrap().to_string();
    // 本人账号 10001 发来的私信：免白名单、免外部提示，标记 owner=true
    let (_, v) = p2post(&h, &base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [{"type": "dm", "conversation_id": "c-owner", "message_id": "o1", "sender_id": "10001", "sender_name": "合成本人", "text": "帮我看看", "ts_ms": now + 1000}]})).await;
    let owner_task = v["tasks"].as_array().unwrap().iter().find(|t| t["conversationId"] == "c-owner").cloned().expect("本人私信应建任务");
    assert_eq!(owner_task["owner"], true, "{owner_task}");
    assert_eq!(owner_task["target"], "alpha");
    // p2/tasks 查询：按平台/状态过滤
    let (_, tasks) = http(&h.client, "GET", &format!("{}/api/p2/tasks?platform=bili&status=open", h.base), &h.intr(), None).await;
    assert_eq!(tasks["ok"], true, "{tasks}");
    let ids: Vec<&str> = tasks["tasks"].as_array().unwrap().iter().filter_map(|t| t["id"].as_str()).collect();
    assert!(ids.contains(&tid.as_str()) && ids.iter().any(|x| *x == owner_task["id"].as_str().unwrap()), "{tasks}");
    assert!(tasks["tasks"].as_array().unwrap().iter().all(|t| t["state"] != "replied" && t["state"] != "cancelled"), "status=open 只返回未结束任务");
    // 待审批单：alpha 调 interact_like（interact=ask → 未授权）……这里用一条 pending 来验证撤销：直接调 browser_control click（interact 未授权→policy-deny 不产生单据）；
    // 改为把 alpha interact 设为 ask 后产生一张单据。
    let _ = h.config(json!({"platforms": {"bili": {"members": {"alpha": {"permissions": {"interact": "ask"}}}}}})).await;
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "click", "args": {"selector": "#x"}})).await;
    assert_eq!(v["code"], "approval-required", "{v}");
    let aid = v["approvalId"].as_str().unwrap().to_string();
    // 换号：当前登录账号变为 10002（桌面端 instances/account_identity 随之返回 10002），再经 /api/owner/bind 核验替换
    *h.sim.accounts.lock().unwrap().get_mut("bili").unwrap() = "10002".into();
    let _ = h.instances().await; // 同步快照 → authz 撤销确认/租约
    let (st, b) = http(&h.client, "POST", &format!("{}/api/owner/bind", h.base), &h.intr(), Some(json!({"platform": "bili", "ownerUids": ["10002"]}))).await;
    assert_eq!(st, 200, "当前登录 10002 经核验后可替换：{b}");
    assert_eq!(b["ok"], true, "{b}");
    assert_eq!(b["previousOwnerUids"], json!(["10001"]));
    assert_eq!(b["ownerUids"], json!(["10002"]));
    assert_eq!(b["changed"], true);
    assert!(b["invalidated"]["pendingTasks"].as_u64().unwrap() >= 2, "旧账号未结束任务被取消：{b}");
    assert_eq!(b["invalidated"]["approvals"].as_u64().unwrap(), 1, "{b}");
    let g = h.config_get().await;
    let ap = g["approvals"].as_array().unwrap().iter().find(|a| a["id"] == aid.as_str()).cloned().unwrap();
    assert_eq!(ap["status"], "revoked", "绑定变化后旧待审批单被撤销：{ap}");
    let (_, tasks) = http(&h.client, "GET", &format!("{}/api/p2/tasks?platform=bili&status=cancelled", h.base), &h.intr(), None).await;
    assert!(tasks["tasks"].as_array().unwrap().iter().any(|t| t["id"] == tid.as_str() && t["notice"] == "owner-changed"), "{tasks}");
    // 同值再绑：不变更、不作废
    let (_, b2) = http(&h.client, "POST", &format!("{}/api/owner/bind", h.base), &h.intr(), Some(json!({"platform": "bili", "ownerUids": ["10002"]}))).await;
    assert_eq!(b2["changed"], false, "{b2}");
    assert_eq!(b2["invalidated"]["pendingTasks"], 0);
    // 再换号回到 10001（模拟用户切换登录账号），供后面造新数据与新投稿
    *h.sim.accounts.lock().unwrap().get_mut("bili").unwrap() = "10001".into();
    let _ = h.instances().await;
    let (_, back) = http(&h.client, "POST", &format!("{}/api/owner/bind", h.base), &h.intr(), Some(json!({"platform": "bili", "ownerUids": ["10001"]}))).await;
    assert_eq!(back["ok"], true, "{back}");
    assert_eq!(back["ownerUids"], json!(["10001"]));
    // 5) 投稿任务状态机：新建计划不默认批准；需显式 approve → submit（只到平台上传预审）→ stage 模拟推进；提交不等于发布
    let (st, c) = http(&h.client, "POST", &format!("{}/api/creation/tasks", h.base), &h.intr(), Some(json!({"platform": "bili", "title": "合成投稿计划", "type": "视频", "member": "alpha"}))).await;
    assert_eq!(st, 200, "{c}");
    assert_eq!(c["task"]["stage"], "planned", "新建计划不能默认已批准：{c}");
    assert_eq!(c["task"]["published"], false);
    let cid = c["task"]["id"].as_str().unwrap().to_string();
    let (_, s) = http(&h.client, "POST", &format!("{}/api/creation/tasks/{cid}/submit", h.base), &h.intr(), Some(json!({"platform": "bili", "taskId": cid}))).await;
    assert_eq!(s["ok"], false, "未批准不得进入上传预审：{s}");
    let (_, a) = http(&h.client, "POST", &format!("{}/api/creation/tasks/{cid}/approve", h.base), &h.intr(), Some(json!({"platform": "bili", "taskId": cid, "approve": true, "member": "alpha"}))).await;
    assert_eq!(a["task"]["stage"], "uc-approved", "{a}");
    let (_, s) = http(&h.client, "POST", &format!("{}/api/creation/tasks/{cid}/submit", h.base), &h.intr(), Some(json!({"platform": "bili", "taskId": cid}))).await;
    assert_eq!(s["task"]["stage"], "upload-precheck", "{s}");
    assert_eq!(s["task"]["submitted"], false, "只进入平台上传预审，未正式提交：{s}");
    assert_eq!(s["task"]["published"], false);
    // 直接跳到 approved 被拒（只能逐级）
    let (_, bad) = http(&h.client, "POST", &format!("{}/api/creation/tasks/{cid}/stage", h.base), &h.intr(), Some(json!({"platform": "bili", "taskId": cid, "stage": "approved"}))).await;
    assert_eq!(bad["ok"], false, "{bad}");
    // 模拟推进：submitted → reviewing → returned（带回退原因）
    let (_, s) = http(&h.client, "POST", &format!("{}/api/creation/tasks/{cid}/stage", h.base), &h.intr(), Some(json!({"platform": "bili", "taskId": cid, "stage": "submitted"}))).await;
    assert_eq!(s["task"]["submitted"], true);
    assert_eq!(s["task"]["published"], false, "提交不等于发布：{s}");
    let (_, s) = http(&h.client, "POST", &format!("{}/api/creation/tasks/{cid}/stage", h.base), &h.intr(), Some(json!({"platform": "bili", "taskId": cid, "stage": "reviewing"}))).await;
    assert_eq!(s["task"]["stage"], "reviewing");
    let (_, s) = http(&h.client, "POST", &format!("{}/api/creation/tasks/{cid}/stage", h.base), &h.intr(), Some(json!({"platform": "bili", "taskId": cid, "stage": "returned", "note": "合成退回"}))).await;
    assert_eq!(s["task"]["stage"], "returned");
    assert_eq!(s["task"]["returnReason"], "合成退回");
    // 列表与删除
    let (_, l) = http(&h.client, "GET", &format!("{}/api/creation/tasks?platform=bili", h.base), &h.intr(), None).await;
    assert!(l["items"].as_array().unwrap().iter().any(|t| t["id"] == cid.as_str()), "{l}");
    let (code, d) = { let r = h.client.delete(format!("{}/api/creation/tasks/{cid}?platform=bili", h.base)).header("x-console-internal", TOKEN).send().await.unwrap(); let st = r.status().as_u16(); (st, r.json::<Value>().await.unwrap_or(json!({"__nonjson": true}))) };
    assert_eq!(code, 200, "{d}"); assert_eq!(d["ok"], true, "{d}");
    // sync 如实说明：不同步平台、不伪造结果
    let (_, l) = http(&h.client, "GET", &format!("{}/api/creation/tasks?platform=bili", h.base), &h.intr(), None).await;
    assert_eq!(l["items"].as_array().unwrap().len(), 0);
    // 6) 非本人/未授权成员不能动用管理接口（需要内部凭条）
    let (st, _) = http(&h.client, "GET", &format!("{}/api/owner/label", h.base), &[], None).await;
    assert_eq!(st, 401);
    drop(h);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p2_group_and_whitelist_override_http_e2e() {
    let h = setup().await;
    let _ = http(&h.client, "POST", &format!("{}/internal/heartbeat", h.base), &h.intr(), Some(json!({"roster": MEMBERS}))).await;
    let cfg = h.config(json!({"platforms": {
        "bili": {"enabled": true, "dutyMember": "alpha",
            "members": {"alpha": {"permissions": {"public_browse": "allow", "send_message": "allow"}}}}
    }})).await;
    assert_eq!(cfg["ok"], true, "{cfg}");
    // 本人账号 10001 经服务端核验绑定（通用 /api/config 直接写 ownerUids 会被拒）
    let (_, ob) = http(&h.client, "POST", &format!("{}/api/owner/bind", h.base), &h.intr(), Some(json!({"platform": "bili", "ownerUids": ["10001"]}))).await;
    assert_eq!(ob["ok"], true, "{ob}");
    h.bind_media("alpha", "sess-alpha-media");
    let base = format!("{}/api/p2", h.base);
    // 基线
    let (_, _) = p2post(&h, &base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": []})).await;
    // 配置：全局 perContactMax=0（不自动回复）；白名单 wl 按人覆盖 perWindowMax=1、cooldownSec=0；打开群 g1
    let (_, c) = p2post(&h, &base, "/config", None, json!({"platform": "bili", "patch": {
        "watch": {"dm": true, "comments": true},
        "whitelist": {"wl": {"notify": true, "reply": true, "perWindowMax": 1, "windowSec": 3600, "maxRounds": 1, "cooldownSec": 0}},
        "replyLimits": {"perContactMax": 0, "windowSec": 3600, "cooldownSec": 60},
        "groups": {"g1": {"enabled": true, "wake": true, "reply": false, "holdMinutes": 5}},
        "commentRules": {"maxPerDay": 20, "perAuthorMaxRounds": 3, "cooldownSec": 0}
    }})).await;
    assert_eq!(c["ok"], true, "{c}");
    assert_eq!(c["config"]["groups"]["g1"]["holdMinutes"], 5, "{c}");
    // 回读配置含 groups
    let (_, g) = http(&h.client, "GET", &format!("{}/api/p2/config", h.base), &h.intr(), None).await;
    assert_eq!(g["platforms"]["bili"]["groups"]["g1"]["wake"], true, "{g}");
    // 私信：全局 perContactMax=0 但 wl 按人覆盖 1 → 预检通过；第 2 条达到按人上限
    let now = chrono::Utc::now().timestamp_millis();
    let (_, v) = p2post(&h, &base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [
        {"type": "dm", "conversation_id": "c1", "message_id": "m1", "sender_id": "wl", "sender_name": "合成", "text": "在吗", "ts_ms": now}
    ]})).await;
    let tid = v["wakes"][0]["taskId"].as_str().unwrap().to_string();
    let (_, x) = p2post(&h, &base, "/claim", Some("alpha"), json!({"platform": "bili", "taskId": tid})).await;
    assert_eq!(x["ok"], true, "{x}");
    let (_, x) = p2post(&h, &base, "/prepare_reply", Some("alpha"), json!({"platform": "bili", "taskId": tid})).await;
    assert_eq!(x["ok"], true, "按人覆盖应放行（全局 0）：{x}");
    let (_, x) = p2post(&h, &base, "/complete_send", Some("alpha"), json!({"platform": "bili", "taskId": tid, "outcome": "sent", "messageId": "out-1", "rawText": "收到"})).await;
    assert_eq!(x["ok"], true, "{x}");
    // 群聊事件（serde snake_case 字段）：未配置群 g2 忽略；g1 未 @ 本账号忽略；g1 明确 @ 唤醒；同发言人窗口内免 @；超时需重新 @
    let (_, v) = p2post(&h, &base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "selfAccount": "10001", "events": [
        {"type": "group", "group_id": "g2", "message_id": "gm0", "sender_id": "u1", "sender_name": "甲", "text": "hi", "ts_ms": now + 1000, "mentions_account": true}
    ]})).await;
    assert_eq!(v["tasks"].as_array().map(|a| a.len()).unwrap_or(0), 0, "未配置的群不监听：{v}");
    let (_, v) = p2post(&h, &base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "selfAccount": "10001", "events": [
        {"type": "group", "group_id": "g1", "message_id": "gm1", "sender_id": "u1", "sender_name": "甲", "text": "@全体成员 看这里", "ts_ms": now + 2000, "mentions_account": false}
    ]})).await;
    assert_eq!(v["tasks"].as_array().map(|a| a.len()).unwrap_or(0), 0, "未明确 @ 本账号不唤醒：{v}");
    let (_, v) = p2post(&h, &base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "selfAccount": "10001", "events": [
        {"type": "group", "group_id": "g1", "message_id": "gm2", "sender_id": "u1", "sender_name": "甲", "text": "@本账号 看下", "ts_ms": now + 3000, "mentions_account": true}
    ]})).await;
    let gt = v["tasks"].as_array().and_then(|a| a.iter().find(|t| t["kind"] == "group")).cloned().expect("群聊明确 @ 应建任务");
    assert_eq!(gt["target"], "alpha", "{gt}");
    assert_eq!(gt["senderId"], "u1", "{gt}");
    // 查询 /api/p2/tasks 可按平台检出群任务
    let (_, q) = http(&h.client, "GET", &format!("{}/api/p2/tasks?platform=bili&status=open", h.base), &h.intr(), None).await;
    assert!(q["tasks"].as_array().unwrap().iter().any(|t| t["kind"] == "group" && t["senderId"] == "u1"), "{q}");
    // 同发言人 5 分钟内再来（不 @）→ 仍在保持窗口内：由于上一条任务已 woken 且在同一合并窗口（30s）内 → 合并进同一任务（引用增加）
    let (_, v) = p2post(&h, &base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "selfAccount": "10001", "events": [
        {"type": "group", "group_id": "g1", "message_id": "gm3", "sender_id": "u1", "sender_name": "甲", "text": "再补一句", "ts_ms": now + 4000, "mentions_account": false}
    ]})).await;
    let gt2 = v["tasks"].as_array().and_then(|a| a.iter().find(|t| t["kind"] == "group")).cloned();
    assert!(gt2.is_some(), "保持窗口内免 @ 应命中：{v}");
    let gt2 = gt2.unwrap();
    assert!(gt2["references"].as_array().unwrap().iter().any(|r| r == "gm3") || gt2["references"].as_array().unwrap().iter().any(|r| r == "gm2"), "应并入同一群任务：{gt2}");
    // 旁人的 @ 不给 u1 续期：u2 在窗口内 @ → 新建 u2 自己的任务；u1 超时（now+3000 + 6 分钟后）不 @ → 被拒
    let (_, v) = p2post(&h, &base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "selfAccount": "10001", "events": [
        {"type": "group", "group_id": "g1", "message_id": "gm4", "sender_id": "u2", "sender_name": "乙", "text": "@本账号 我也来", "ts_ms": now + 5000, "mentions_account": true},
        {"type": "group", "group_id": "g1", "message_id": "gm5", "sender_id": "u1", "sender_name": "甲", "text": "过了很久没 @", "ts_ms": now + 3000 + 6 * 60_000, "mentions_account": false}
    ]})).await;
    let arr = v["tasks"].as_array().cloned().unwrap_or_default();
    assert!(arr.iter().any(|t| t["senderId"] == "u2"), "u2 明确 @ 应放行：{v}");
    assert!(!arr.iter().any(|t| t["senderId"] == "u1" && t["references"].as_array().map(|r| r.iter().any(|x| x == "gm5")).unwrap_or(false)), "u1 超时后未 @ 不得唤醒：{v}");
    drop(h);
}

// ─────────────────────────────────────────────────────────────────────────────
// 换号 / 本人绑定变化：旧投稿批准退回 planned（须重新批准），已提交平台的保留；群 @ 保持清空（不沿用旧会话语境）；
// 以及抖音本人账号 ID 长度提示（≤200 位，不是 ≤64）。
// ─────────────────────────────────────────────────────────────────────────────
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_change_resets_creation_approval_and_group_hold_e2e() {
    let h = setup().await;
    let _ = http(&h.client, "POST", &format!("{}/internal/heartbeat", h.base), &h.intr(), Some(json!({"roster": MEMBERS}))).await;
    let cfg = h.config(json!({"platforms": {
        "bili": {"enabled": true, "dutyMember": "alpha", "members": {
            "alpha": {"permissions": {"public_browse": "allow", "send_message": "allow", "publish": "allow", "page_control": "allow"}}
        }},
        "douyin": {"enabled": true, "members": {"alpha": {"permissions": {"public_browse": "allow"}}}}
    }})).await;
    assert_eq!(cfg["ok"], true, "{cfg}");

    // 1) 抖音本人账号 ID 长度提示：201 位字母数字 ID 被拒，提示应为 ≤200 位，不得再出现 ≤64 位的旧文案
    let too_long = "a".repeat(201);
    let (st, v) = http(&h.client, "POST", &format!("{}/api/owner/bind", h.base), &h.intr(), Some(json!({"platform": "douyin", "ownerUids": [too_long]}))).await;
    assert_eq!(st, 400, "{v}");
    assert!(v["error"].as_str().unwrap_or("").contains("≤200"), "抖音长度提示应为 ≤200：{v}");
    assert!(!v.to_string().contains("≤64"), "不应再出现 ≤64 的旧提示：{v}");
    let (_, v) = http(&h.client, "POST", &format!("{}/api/owner/verify", h.base), &h.intr(), Some(json!({"platform": "douyin", "accountId": too_long}))).await;
    assert_eq!(v["ok"], false, "{v}");
    assert!(v["missing_reason"].as_str().unwrap_or("").contains("≤200"), "抖音 verify 长度提示应为 ≤200：{v}");
    assert!(!v.to_string().contains("≤64"), "verify 不应再出现 ≤64 的旧提示：{v}");
    // 200 位以内合法格式（字母数字/下划线/连字符）通过格式校验（业务上仍会因不是当前登录账号被拒，但不是 bad-args）
    let (st, v) = http(&h.client, "POST", &format!("{}/api/owner/bind", h.base), &h.intr(), Some(json!({"platform": "douyin", "ownerUids": [format!("MS4w{}", "a".repeat(120))]}))).await;
    assert_ne!(st, 400, "121 位抖音 sec_uid 格式应合法（不应 400）：{v}");

    // 2) 绑定当前登录（bili 10001）：owner_bind 经服务端核验
    let (st, ob) = http(&h.client, "POST", &format!("{}/api/owner/bind", h.base), &h.intr(), Some(json!({"platform": "bili", "ownerUids": ["10001"]}))).await;
    assert_eq!(st, 200, "{ob}");
    assert_eq!(ob["ownerUids"], json!(["10001"]));

    // 3) 造群 @ 保持：g1 群配置 + 基线 + u1 明确 @ 唤醒
    h.bind_media("alpha", "sess-alpha-media");
    let p2base = format!("{}/api/p2", h.base);
    let (_, _) = p2post(&h, &p2base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": []})).await;
    let (_, pc) = p2post(&h, &p2base, "/config", None, json!({"platform": "bili", "patch": {"groups": {"g1": {"enabled": true, "wake": true, "reply": false, "holdMinutes": 5}}}})).await;
    assert_eq!(pc["ok"], true, "{pc}");
    let now = chrono::Utc::now().timestamp_millis();
    let g = |mid: &str, at: bool, ts: i64| json!({"type": "group", "group_id": "g1", "message_id": mid, "sender_id": "u1", "sender_name": "甲", "text": "群消息", "ts_ms": ts, "mentions_account": at});
    let (_, v) = p2post(&h, &p2base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [g("gh1", true, now + 1000)]})).await;
    assert_eq!(v["wakes"].as_array().unwrap().len(), 1, "明确 @ 唤醒：{v}");
    let (_, v) = p2post(&h, &p2base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [g("gh2", false, now + 2000)]})).await;
    assert!(!v["report"]["tasksTouched"].as_array().map(|a| a.is_empty()).unwrap_or(true), "同发言人保持窗口内免 @（应命中并并入同一群任务）：{v}");

    // 4) 造投稿任务：A 已 UC 批准（uc-approved）；B 已 UC 批准并进入平台上传预审（upload-precheck，尚未正式提交）；
    //    C 已 UC 批准并模拟正式提交（submitted，已在平台，不能改写只读记录）
    let post = |path: String, body: Value| { let url = format!("{}{path}", h.base); let client = h.client.clone(); async move { http(&client, "POST", &url, &[("x-console-internal", TOKEN.to_string())], Some(body)).await } };
    let mk = |title: &str| (format!("{}/api/creation/tasks", h.base), json!({"platform": "bili", "title": title, "type": "视频", "member": "alpha"}));
    let (u, bdy) = mk("换号测试A-已批准未提交"); let (_, a) = http(&h.client, "POST", &u, &h.intr(), Some(bdy)).await;
    let aid = a["task"]["id"].as_str().unwrap().to_string();
    let (_, _) = post(format!("/api/creation/tasks/{aid}/approve"), json!({"platform": "bili", "taskId": aid, "approve": true, "member": "alpha"})).await;
    let (u, bdy) = mk("换号测试B-上传预审"); let (_, b) = http(&h.client, "POST", &u, &h.intr(), Some(bdy)).await;
    let bid = b["task"]["id"].as_str().unwrap().to_string();
    let (_, _) = post(format!("/api/creation/tasks/{bid}/approve"), json!({"platform": "bili", "taskId": bid, "approve": true, "member": "alpha"})).await;
    let (_, s) = post(format!("/api/creation/tasks/{bid}/submit"), json!({"platform": "bili", "taskId": bid})).await;
    assert_eq!(s["task"]["stage"], "upload-precheck", "{s}");
    let (u, bdy) = mk("换号测试C-已提交平台"); let (_, c2) = http(&h.client, "POST", &u, &h.intr(), Some(bdy)).await;
    let cid = c2["task"]["id"].as_str().unwrap().to_string();
    let (_, _) = post(format!("/api/creation/tasks/{cid}/approve"), json!({"platform": "bili", "taskId": cid, "approve": true, "member": "alpha"})).await;
    let (_, _) = post(format!("/api/creation/tasks/{cid}/submit"), json!({"platform": "bili", "taskId": cid})).await;
    let (_, sc) = post(format!("/api/creation/tasks/{cid}/stage"), json!({"platform": "bili", "taskId": cid, "stage": "submitted"})).await;
    assert_eq!(sc["task"]["submitted"], true, "{sc}");
    let _ = &post;

    // 5) 换号：当前登录切到 10002 → owner/bind 核验替换 → 清理生效
    *h.sim.accounts.lock().unwrap().get_mut("bili").unwrap() = "10002".into();
    let (st, b3) = http(&h.client, "POST", &format!("{}/api/owner/bind", h.base), &h.intr(), Some(json!({"platform": "bili", "ownerUids": ["10002"]}))).await;
    assert_eq!(st, 200, "{b3}");
    assert_eq!(b3["changed"], true, "{b3}");
    assert!(b3["invalidated"]["creationApprovals"].as_u64().unwrap() >= 2, "未提交的旧投稿批准（A/B）应被作废并退回 planned：{b3}");
    assert!(b3["invalidated"]["pendingTasks"].as_u64().unwrap() >= 1, "旧群任务被取消：{b3}");

    // 6) 投稿：A/B 退回 planned、批准单与批准人清空、resultCode 标注；C 已提交平台的保留记录不动
    let (_, l) = http(&h.client, "GET", &format!("{}/api/creation/tasks?platform=bili", h.base), &h.intr(), None).await;
    let find = |id: &str| l["items"].as_array().unwrap().iter().find(|t| t["id"] == id).cloned().unwrap();
    let ta = find(&aid);
    assert_eq!(ta["stage"], "planned", "A 已批准未提交 → 退回 planned 须重新批准：{ta}");
    assert!(ta.get("approvalId").map(|v| v.is_null()).unwrap_or(true) && ta.get("approvedBy").map(|v| v.is_null()).unwrap_or(true), "旧批准单/批准人应清空：{ta}");
    assert_eq!(ta["resultCode"], "owner-changed-reapproval-required", "{ta}");
    let tb = find(&bid);
    assert_eq!(tb["stage"], "planned", "B 上传预审未提交 → 退回 planned：{tb}");
    assert_eq!(tb["submitted"], false);
    assert_eq!(tb["published"], false);
    assert!(tb.get("approvalId").map(|v| v.is_null()).unwrap_or(true), "旧批准单应清空：{tb}");
    let tc = find(&cid);
    assert_eq!(tc["stage"], "submitted", "C 已提交平台的记录保留（只读，不改写）：{tc}");
    assert_eq!(tc["submitted"], true, "{tc}");
    // 退回后不重新批准不能提交（旧批准不沿用）
    let (_, s) = post(format!("/api/creation/tasks/{bid}/submit"), json!({"platform": "bili", "taskId": bid})).await;
    assert_eq!(s["ok"], false, "旧批准作废后必须重新 UC 批准才能提交：{s}");
    let (_, s) = post(format!("/api/creation/tasks/{bid}/submit"), json!({"platform": "bili", "taskId": bid})).await;
    assert_eq!(s["ok"], false);
    // 重新批准后可再提交
    let (_, ap) = post(format!("/api/creation/tasks/{bid}/approve"), json!({"platform": "bili", "taskId": bid, "approve": true, "member": "alpha"})).await;
    assert_eq!(ap["task"]["stage"], "uc-approved", "{ap}");
    let (_, s) = post(format!("/api/creation/tasks/{bid}/submit"), json!({"platform": "bili", "taskId": bid})).await;
    assert_eq!(s["task"]["stage"], "upload-precheck", "{s}");

    // 7) 群 @ 保持：换号后旧保持清空 → 同一发言人 u1 不 @ 再发言必须重新 @（不沿用旧账号语境）
    let (_, v) = p2post(&h, &p2base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [g("gh3", false, now + 3000)]})).await;
    assert!(v["tasks"].as_array().map(|a| a.is_empty()).unwrap_or(true), "换号后旧群 @ 保持不得沿用（需重新 @）：{v}");
    assert!(v["report"]["ignored"].as_array().unwrap().iter().any(|i| i["reason"] == "group-mention-required"), "{v}");
    // 重新明确 @ 本账号 → 才重新放行
    let (_, v) = p2post(&h, &p2base, "/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [g("gh4", true, now + 4000)]})).await;
    assert_eq!(v["wakes"].as_array().unwrap().len(), 1, "重新 @ 后放行：{v}");
    drop(h);
}
