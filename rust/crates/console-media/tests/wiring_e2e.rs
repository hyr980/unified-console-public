//! 两线收口独立回归测试（真实 console-media 二进制 + 本进程假桌面 + 合成数据）。
//! 与 media_e2e.rs 完全独立：自带 Harness/假桌面，不修改既有测试。
//! 覆盖：只读 op 与 P4 闸门、interact_like/favorite 受控写、
//! browser_control wait/navigate/upload 与写动作拒绝、/api/config 新字段及重启保留、
//! owner/confirm_account 换绑清理、creation sync、p2 新策略（HTTP 层）。
//! 运行：`cargo test -p console-media --test wiring_e2e`。

use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TOKEN: &str = "wiring-test-internal-token-0123456789";
const DESKTOP_TOKEN: &str = "wiring-desktop-token-0123456789";
const ROSTER: &[&str] = &["alpha", "beta", "gamma", "delta"];

#[derive(Default)]
struct Sim {
    logged_in: AtomicBool,
    /// 假桌面当前账号（bili/douyin）
    accounts: Mutex<HashMap<String, String>>,
    alive: Mutex<HashMap<String, bool>>,
    /// 假桌面记录的调用（cmd, args）
    calls: Mutex<Vec<(String, Value)>>,
    /// 可控的 page_action 失败（如 upload-unavailable）
    page_action_fail: Mutex<Option<(String, String)>>,
    /// P4 合成端点拒绝开关
    upstream_deny: AtomicBool,
    _seq: AtomicU64,
}

impl Sim {
    fn new() -> Self {
        let s = Self::default();
        s.logged_in.store(true, Ordering::SeqCst);
        s.alive.lock().unwrap().insert("bili".into(), true);
        s.alive.lock().unwrap().insert("douyin".into(), true);
        s.accounts.lock().unwrap().insert("bili".into(), "10001".into());
        s.accounts.lock().unwrap().insert("douyin".into(), "dy-7001".into());
        s
    }
    fn calls_named(&self, cmd: &str) -> Vec<Value> {
        self.calls.lock().unwrap().iter().filter(|(c, _)| c == cmd).map(|(_, a)| a.clone()).collect()
    }
}

fn find(h: &[u8], n: &[u8]) -> Option<usize> {
    h.windows(n.len()).position(|w| w == n)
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

fn json_resp(v: Value) -> (u16, String, Vec<u8>) {
    (200, "application/json".into(), v.to_string().into_bytes())
}

fn param(script: &str, key: &str) -> String {
    let pat = format!("\"{key}\":");
    let Some(i) = script.find(&pat) else { return String::new() };
    let rest = &script[i + pat.len()..];
    if let Some(stripped) = rest.strip_prefix('"') {
        stripped.split('"').next().unwrap_or("").to_string()
    } else {
        rest.chars().take_while(|c| c.is_ascii_digit()).collect()
    }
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
    sim: Arc<Sim>,
    client: reqwest::Client,
    data_dir: std::path::PathBuf,
    desktop_port: u16,
    _wake_calls: Arc<Mutex<Vec<Value>>>,
    wake_host: String,
    p4_synthetic: bool,
}

impl Drop for Harness {
    fn drop(&mut self) { let _ = self.child.kill(); let _ = self.child.wait(); }
}

impl Harness {
    fn intr(&self) -> Vec<(&'static str, String)> { vec![("x-console-internal", TOKEN.to_string())] }
    fn member(&self, id: &str) -> Vec<(&'static str, String)> { vec![("x-console-internal", TOKEN.to_string()), ("x-console-member", id.to_string())] }
    async fn post(&self, path: &str, hdr: &[(&str, String)], body: Value) -> (u16, Value) {
        http(&self.client, "POST", &format!("{}{}", self.base, path), hdr, Some(body)).await
    }
    async fn get(&self, path: &str, hdr: &[(&str, String)]) -> (u16, Value) {
        http(&self.client, "GET", &format!("{}{}", self.base, path), hdr, None).await
    }
    async fn call_as(&self, member: &str, body: Value) -> Value {
        let (st, v) = self.post("/api/media_call", &self.member(member), body).await;
        assert_eq!(st, 200, "{v}");
        v
    }
    async fn ctl_as(&self, member: &str, body: Value) -> Value {
        let (st, v) = self.post("/api/browser_control", &self.member(member), body).await;
        assert_eq!(st, 200, "{v}");
        v
    }
    async fn config(&self, patch: Value) -> Value {
        let (st, v) = self.post("/api/config", &self.intr(), patch).await;
        assert_eq!(st, 200, "{v}");
        v
    }
    async fn config_get(&self) -> Value { self.get("/api/config", &self.intr()).await.1 }
    async fn confirm(&self, p: &str) -> Value { self.post("/api/instance/confirm_account", &self.intr(), json!({"platform": p})).await.1 }
    async fn decide(&self, id: &str, allow: bool) -> Value { self.post("/api/approval/decide", &self.intr(), json!({"id": id, "allow": allow})).await.1 }
    async fn p2post(&self, path: &str, member: Option<&str>, body: Value) -> (u16, Value) {
        let hdr = match member { Some(m) => self.member(m), None => self.intr() };
        self.post(&format!("/api/p2{path}"), &hdr, body).await
    }
    fn bind_media(&self, member: &str, session: &str) {
        let file = self.data_dir.join("control").join("bindings.json");
        let mut v: Value = std::fs::read_to_string(&file).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_else(|| json!({"bindings": []}));
        let arr = v.as_object_mut().unwrap().entry("bindings").or_insert(json!([])).as_array_mut().unwrap();
        arr.retain(|b| !(b["agentId"] == member && b["purpose"] == "media"));
        arr.push(json!({"agentId": member, "purpose": "media", "sessionId": session, "host": self.wake_host, "workspace": "", "version": 1, "boundAt": "2026-12-27T00:00:00Z"}));
        std::fs::write(&file, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    }
    async fn restart_same_data(mut self) -> Harness {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let port = { let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap(); l.local_addr().unwrap().port() };
        let exe = env!("CARGO_BIN_EXE_console-media");
        let data_root = self.data_dir.parent().unwrap().to_path_buf();
        let child = Command::new(exe)
            .env("UC_MEDIA_TEST_WAKE_RECEIVER", "1").env_remove("MEDIA_INBOUND_SYNTHETIC").env_remove("MEDIA_INBOUND_REAL").env("MEDIA_PORT", port.to_string())
            .env("MEDIA_DATA_DIR", &self.data_dir)
            .env("CONSOLE_DATA_ROOT", &data_root)
            .env("MEDIA_P4_SYNTHETIC_QUERIES", if self.p4_synthetic { "1" } else { "" })
            .stdout(Stdio::null()).stderr(Stdio::null())
            .spawn().unwrap();
        let base = format!("http://127.0.0.1:{port}");
        let mut up = false;
        for _ in 0..100 {
            if let Ok(r) = self.client.get(format!("{base}/health")).send().await { if r.status().is_success() { up = true; break; } }
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        }
        assert!(up, "重启后 console-media 没有起来");
        self.child = child;
        self.base = base;
        let desktop_port = self.desktop_port;
        let (st, v) = self.post("/api/desktop/register", &self.intr(), json!({"url": format!("http://127.0.0.1:{desktop_port}"), "token": DESKTOP_TOKEN})).await;
        assert_eq!(st, 200, "{v}");
        self
    }
}

async fn setup(p4_synthetic: bool) -> Harness { setup_with_inbox(p4_synthetic,false).await }
async fn setup_with_inbox(p4_synthetic: bool,inbox:bool) -> Harness {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let tmpdir = std::env::temp_dir().join(format!("uc-wiring-e2e-{}-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed), if p4_synthetic { "p4on" } else { "p4off" }));
    let _ = std::fs::remove_dir_all(&tmpdir);
    std::fs::create_dir_all(tmpdir.join("control")).unwrap();
    std::fs::write(tmpdir.join("control").join("internal.token"), TOKEN).unwrap();
    std::fs::create_dir_all(tmpdir.join("data").join("control")).unwrap();
    std::fs::write(tmpdir.join("data").join("control").join("internal.token"), TOKEN).unwrap();

    let wake_calls: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let wc = wake_calls.clone();
    let wake_port = serve_http(move |_m, path, headers, body| {
        if path != "/console/wake" { return (404, "application/json".into(), b"{}".to_vec()); }
        if headers.get("x-console-internal").map(|s| s.as_str()) != Some(TOKEN) { return (401, "application/json".into(), b"{}".to_vec()); }
        let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let sid = v["sessionId"].clone();
        wc.lock().unwrap().push(v);
        json_resp(json!({"ok": true, "delivered": true, "deliveryMode": "idle-queue-start", "sessionId": sid}))
    }).await;
    let wake_host = format!("127.0.0.1:{wake_port}");

    let sim = Arc::new(Sim::new());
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
                    out.insert(p.into(), json!({"alive": alive, "url": format!("http://127.0.0.1:18421/{p}/"), "zone": "public", "accountId": acc}));
                }
                json_resp(json!({"ok": true, "data": Value::Object(out)}))
            }
            "ensure" | "destroy" => {
                let p = args["platform"].as_str().unwrap_or("").to_string();
                s2.alive.lock().unwrap().insert(p.clone(), cmd == "ensure");
                json_resp(json!({"ok": true, "data": {"platform": p, "alive": cmd == "ensure", "dataKept": true}}))
            }
            "eval" => {
                let script = args["script"].as_str().unwrap_or("");
                let result: Value = if script.contains("/x/web-interface/nav") {
                    if s2.logged_in.load(Ordering::SeqCst) {
                        let acc = s2.accounts.lock().unwrap().get("bili").cloned().unwrap_or_else(|| "10001".into());
                        json!({"ok": true, "data": {"accountId": acc, "name": "合成B站号", "avatar": ""}})
                    } else { json!({"ok": false, "code": "not-logged-in", "missing_reason": "未登录或登录已失效"}) }
                } else if script.contains("user-watchlater-tab") {
                    // 抖音 account_identity 固定脚本：只有 /user/self 页有稳定 sec_uid
                    if s2.logged_in.load(Ordering::SeqCst) {
                        let acc = s2.accounts.lock().unwrap().get("douyin").cloned().unwrap_or_else(|| "dy-7001".into());
                        json!({"ok": true, "data": {"accountId": acc, "name": "合成抖音号", "avatar": ""}})
                    } else { json!({"ok": false, "code": "not-logged-in", "missing_reason": "未登录或登录已失效"}) }
                } else if script.contains("const dispatched =") {
                    json!({"ok":true,"data":{"source":"page-dom","receipt":"unknown","unverified":true}})
                } else if script.contains("/x/space/wbi/arc/search") {
                    let mid = param(script, "mid");
                    if s2.upstream_deny.load(Ordering::SeqCst) { json!({"ok": false, "code": "upstream-code--412", "missing_reason": "主页作品被风控拒绝"}) }
                    else { json!({"ok": true, "data": {"mid": mid, "items": [{"bvid": "BV1xx411c7mD", "title": "合成主页作品", "play": 42}], "cursor": null, "partial": false}}) }
                } else if script.contains("/x/v2/reply/reply") {
                    let root = param(script, "root");
                    if s2.upstream_deny.load(Ordering::SeqCst) { json!({"ok": false, "code": "upstream-code--412", "missing_reason": "楼中楼被风控拒绝"}) }
                    else { json!({"ok": true, "data": {"contentId": "BV1xx411c7mD", "rootId": root, "items": [{"id": "r1", "rootId": root, "author": {"id": "30009", "name": "合成回复者"}, "message": "合成楼中楼回复", "like": 2, "ctime": 1798310300}], "cursor": null, "partial": false}}) }
                } else if script.contains("/x/web-interface/view") {
                    let req_page = param(script, "page").parse::<u64>().unwrap_or(1).max(1);
                    // 新形状：作品详情脚本返回 contentId/aid/pages（分集 cid）；按请求 page 给出对应 cid。
                    json!({"ok": true, "data": {"contentId": "BV1xx411c7mD", "aid": "12345", "title": "合成作品", "page": req_page, "pageCount": 2,
                        "cid": if req_page == 2 { "275431" } else { "279786" },
                        "pages": [{"page": 1, "cid": "279786", "part": "一", "durationSec": 10}, {"page": 2, "cid": "275431", "part": "二", "durationSec": 12}]}})
                } else if script.contains("/x/im/session/v2/msg/sessions") {
                    if s2.upstream_deny.load(Ordering::SeqCst) { json!({"ok": false, "code": "upstream-code--412", "missing_reason": "私信会话接口被风控拒绝"}) }
                    else { json!({"ok": true, "data": {"session_list": [{"talker_id": "20001", "unread": 1}, {"group_id": "g-9001", "group_name": "合成群", "unread": 2}]}}) }
                } else if script.contains("interact-target-missing") || script.contains("like-button") || script.contains("favorite-button") {
                    // build_interact_script 的真实片段：点赞/收藏按钮点击（只记录在 calls，不改真实账号）
                    json!({"ok": true, "data": {"contentId": param(script, "id"), "action": if script.contains("favorite-button") { "interact_favorite" } else { "interact_like" }, "observedChange": true, "before": "off", "after": "on", "source": "page-dom", "unverified": true}})
                } else if script.contains("Adaptive grid layout") {
                    // video_storyboard 固定脚本：返回合法 1x1 PNG 供端到端验证双平台（bili/douyin）签发与超时透传
                    let bvid = param(script, "bvid");
                    let cid_val = if !bvid.is_empty() { bvid } else { param(script, "itemId") };
                    let is_douyin = args["platform"].as_str() == Some("douyin");
                    json!({
                        "ok": true, "partial": false,
                        "data": {
                            "contentId": cid_val, "durationSec": 180.0, "rangeStartSec": 3.6, "rangeEndSec": 176.4,
                            "cols": if is_douyin { 5 } else { 3 }, "rows": if is_douyin { 2 } else { 3 },
                            "width": 1280, "height": 748, "frameCount": 9,
                            "frames": [{"index": 1, "requestedSec": 3.6, "atSec": 3.6, "label": "00:03"}],
                            "mimeType": "image/png",
                            "dataBase64": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+ip1sAAAAASUVORK5CYII="
                        }
                    })
                } else if script.contains("Stitch already-captured watch frames") {
                    json!({
                        "ok": true,
                        "data": {
                            "cols": 2, "rows": 1, "width": 960, "height": 566,
                            "mimeType": "image/png",
                            "dataBase64": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+ip1sAAAAASUVORK5CYII="
                        }
                    })
                } else if script.contains("frame-too-large") {
                    let bvid = param(script, "bvid");
                    let cid_val = if !bvid.is_empty() { bvid } else { param(script, "itemId") };
                    json!({
                        "ok": true,
                        "data": {
                            "contentId": cid_val, "atSec": 5.0, "width": 480, "height": 270,
                            "mimeType": "image/png",
                            "dataBase64": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+ip1sAAAAASUVORK5CYII="
                        }
                    })
                } else if script.contains("video.duration") {
                    json!({"ok": false, "code": "wrong-page-origin", "missing_reason": "合成页面不是真实作品页（拒绝假成功）"})
                } else if script.contains("user-post-list") || script.contains("comment-reply-item") {
                    // 抖音 DOM 模板：合成页面没有已加载的主页/楼中楼 DOM，如实失败
                    json!({"ok": false, "code": "user-videos-empty", "missing_reason": "当前主页没有已加载的作品列表"})
                } else if script.contains("im-conversation-list") {
                    // 抖音私信会话 DOM 模板（合成页）：返回合成会话引用，不含正文
                    json!({"ok": true, "data": {"items": [{"conversationId": "dy-c1", "kind": "direct", "name": "合成会话"}], "cursor": null, "partial": true, "containsMessageBody": false, "source": "page-dom"}})
                } else if script.contains("im-group-list") {
                    // 抖音群聊列表 DOM 模板（合成页）：返回合成群引用，不含正文
                    json!({"ok": true, "data": {"items": [{"conversationId": "dy-g1", "name": "合成群"}], "cursor": null, "partial": true, "containsMessageBody": false, "source": "page-dom"}})
                } else if script.contains("/x/web-interface/search/type") {
                    json!({"ok": true, "data": {"items": [{"bvid": "BV1xx411c7mD", "title": "合成搜索", "author": "UP", "play": 1}]}})
                } else if script.contains("/x/web-interface/index/top/feed/rcmd") {
                    json!({"ok": true, "data": {"items": [{"bvid": "BV1xx411c7mD", "title": "合成推荐", "author": "UP"}]}})
                } else if script.contains("/x/v1/dm/list.so") {
                    json!({"ok": true, "data": {"items": [{"progressMs": 37000, "text": "合成弹幕"}]}})
                } else { json!({"ok": false, "code": "adapter-exception", "missing_reason": "unknown script"}) };
                let encoded = serde_json::to_string(&result.to_string()).unwrap();
                json_resp(json!({"ok": true, "data": {"result": encoded}}))
            }
            "page_action" => {
                if let Some((code, msg)) = s2.page_action_fail.lock().unwrap().clone() {
                    return json_resp(json!({"ok": false, "code": code, "error": msg}));
                }
                let act = args["action"].as_str().unwrap_or("").to_string();
                let params = args["params"].clone();
                json_resp(json!({"ok": true, "data": {"performed": act, "params": params, "zone": args["zone"], "pageEpoch": args["pageEpoch"], "readBack": {"action": act, "observed": true}}}))
            }
            "snapshot" => json_resp(json!({"ok": true, "data": {"url": "http://127.0.0.1:18421/bili/", "title": "合成页面", "nodes": []}})),
            _ => json_resp(json!({"ok": false, "code": "unknown-cmd", "error": cmd})),
        }
    }).await;

    let port = { let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap(); l.local_addr().unwrap().port() };
    let exe = env!("CARGO_BIN_EXE_console-media");
    let child = Command::new(exe)
        .env("UC_MEDIA_TEST_WAKE_RECEIVER", "1").env_remove("MEDIA_INBOUND_SYNTHETIC").env_remove("MEDIA_INBOUND_REAL").env("MEDIA_PORT", port.to_string())
        .env("MEDIA_DATA_DIR", tmpdir.join("data"))
        .env("MEDIA_INBOUND_SYNTHETIC", if inbox {"1"}else{""})
        .env_remove("MEDIA_INBOUND_REAL")
        .env("CONSOLE_DATA_ROOT", &tmpdir)
        .env("MEDIA_P4_SYNTHETIC_QUERIES", if p4_synthetic { "1" } else { "" })
        .stdout(Stdio::null()).stderr(Stdio::null())
        .spawn().unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();
    let mut up = false;
    for _ in 0..100 {
        if let Ok(r) = client.get(format!("{base}/health")).send().await { if r.status().is_success() { up = true; break; } }
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    }
    assert!(up, "console-media 没有在 {base} 起来");
    let h = Harness { child, base, sim, client, data_dir: tmpdir.join("data"), desktop_port, _wake_calls: wake_calls, wake_host, p4_synthetic };
    let (st, v) = h.post("/api/desktop/register", &h.intr(), json!({"url": format!("http://127.0.0.1:{desktop_port}"), "token": DESKTOP_TOKEN})).await;
    assert_eq!(st, 200, "{v}");
    let (st, _) = h.post("/internal/heartbeat", &h.intr(), json!({"roster": ROSTER})).await;
    assert_eq!(st, 200);
    h
}

/// 给所有参与成员授予 bili/douyin 常用权限并确认账号；返回 Harness。
async fn setup_granted(p4_synthetic: bool) -> Harness {
    let h = setup(p4_synthetic).await;
    let cfg = h.config(json!({"platforms": {
        "bili": {"enabled": true, "dutyMember": "alpha",
            "members": {
                "alpha": {"permissions": {"public_browse": "allow", "private_content": "allow", "page_control": "allow", "interact": "allow", "send_message": "allow"}},
                "beta": {"permissions": {"public_browse": "allow", "page_control": "allow", "interact": "ask"}},
                "gamma": {"permissions": {"public_browse": "allow"}},
                "delta": {"permissions": {"public_browse": "deny"}}
            }},
        "douyin": {"enabled": true,
            "members": {
                "alpha": {"permissions": {"public_browse": "allow", "private_content": "allow", "interact": "allow"}},
                "beta": {"permissions": {"public_browse": "allow"}}
            }}
    }})).await;
    assert_eq!(cfg["ok"], true, "{cfg}");
    // 本人账号经服务端核验绑定（当前假桌面登录：bili=10001、douyin=dy-7001）；通用 /api/config 直接写 ownerUids 会被拒。
    for (p, uid) in [("bili", "10001"), ("douyin", "dy-7001")] {
        let (st, ob) = h.post("/api/owner/bind", &h.intr(), json!({"platform": p, "ownerUids": [uid]})).await;
        assert_eq!(st, 200, "核验绑定 {p}/{uid} 失败：{ob}");
    }
    for p in ["bili", "douyin"] {
        let c = h.confirm(p).await;
        assert_eq!(c["ok"], true, "{c}");
    }
    h
}

// ─────────────────────────────────────────────────────────────────────────────
// 1. P4 闸门：p4:messages_list / p4:group_list 的 private_content 权限点，
//    P4 查询模板默认 capability-unverified，隔离回归模式下合成端点执行并标 syntheticRegression。
// ─────────────────────────────────────────────────────────────────────────────
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p4_private_content_gate_and_synthetic_queries() {
    // ── A. 默认（无 MEDIA_P4_SYNTHETIC_QUERIES）：一律 capability-unverified / policy-deny ──
    {
        let h = setup_granted(false).await;
        // gamma 有 public_browse=allow 但无 private_content → 先按权限点 policy-deny
        for op in ["p4:messages_list", "p4:group_list"] {
            let v = h.call_as("gamma", json!({"platform": "bili", "op": op})).await;
            assert_eq!(v["code"], "policy-deny", "{op}: {v}");
        }
        // alpha 有 private_content=allow，默认仍 capability-unverified（不发起 desktop eval）
        let before = h.sim.calls_named("eval").len();
        for (p, op) in [
            ("bili", "p4:user_videos"), ("bili", "p4:comments_replies"),
            ("bili", "p4:messages_list"), ("bili", "p4:group_list"),
            ("douyin", "p4:user_videos"), ("douyin", "p4:comments_replies"),
            ("douyin", "p4:messages_list"), ("douyin", "p4:group_list"),
        ] {
            let args = match op {
                "p4:user_videos" => if p == "bili" { json!({"mid": "20002"}) } else { json!({"userId": "MS4w123"}) },
                "p4:comments_replies" => if p == "bili" { json!({"bvid": "BV1xx411c7mD", "rootId": "90001"}) } else { json!({"itemId": "7123456789012345678", "rootId": "c1"}) },
                _ => json!({}),
            };
            let v = h.call_as("alpha", json!({"platform": p, "op": op, "args": args})).await;
            assert_eq!(v["ok"], false, "{p}/{op}: {v}");
            assert_eq!(v["code"], "capability-unverified", "{p}/{op}: {v}");
            assert_eq!(v["verification"], "unverified", "{p}/{op}: {v}");
        }
        assert_eq!(h.sim.calls_named("eval").len(), before, "默认不发起上游查询");
        // media_ops 中 p4 模板可见但 available=false 且带 capability-unverified 原因
        let ops = h.post("/api/media_ops", &h.member("alpha"), json!({"platform": "bili"})).await.1;
        let list = ops["platforms"]["bili"]["ops"].as_array().unwrap();
        for op in ["p4:user_videos", "p4:comments_replies", "p4:messages_list", "p4:group_list", "p4:danmaku"] {
            let e = list.iter().find(|o| o["op"] == op).unwrap_or_else(|| panic!("ops 应可见 {op}"));
            assert_eq!(e["available"], false, "{op}: {e}");
            assert!(e["unavailableReasons"].as_array().unwrap().iter().any(|r| r == "capability-unverified"), "{op}: {e}");
        }
        let ml = list.iter().find(|o| o["op"] == "p4:messages_list").unwrap();
        // p4:* 的权限点按 p4 登记表（messages_list/group_list 属 private_content），与只读闸门一致。
        assert_eq!(ml["permissionPoint"], "private_content", "ops_for 对 p4:* 的 permissionPoint 映射：{ml}");
        // 参数校验：p4:messages_list 实际由 p4 登记表按 private_content 闸门，无权限者 policy-deny
        let v = h.call_as("gamma", json!({"platform": "bili", "op": "p4:messages_list", "args": {"bogus": 1}})).await;
        assert_eq!(v["code"], "policy-deny", "{v}");
        drop(h);
    }
    // ── B. 隔离回归模式：合成端点执行并标 syntheticRegression=true；上游拒绝如实失败 ──
    {
        let h = setup_granted(true).await;
        let cases: Vec<(&str, &str, Value)> = vec![
            ("bili", "p4:user_videos", json!({"mid": "20002"})),
            ("bili", "p4:comments_replies", json!({"bvid": "BV1xx411c7mD", "rootId": "90001"})),
            ("bili", "p4:messages_list", json!({})),
            ("bili", "p4:group_list", json!({})),
            ("douyin", "p4:messages_list", json!({})),
            ("douyin", "p4:group_list", json!({})),
        ];
        for (p, op, args) in &cases {
            let v = h.call_as("alpha", json!({"platform": p, "op": op, "args": args})).await;
            assert_eq!(v["ok"], true, "{p}/{op}: {v}");
            assert_eq!(v["syntheticRegression"], true, "{p}/{op}: {v}");
            assert_eq!(v["verifiedOnRealSite"], false, "{p}/{op}: {v}");
            assert_eq!(v["source"], "synthetic-p4-script", "{p}/{op}: {v}");
        }
        let v = h.call_as("alpha", json!({"platform": "bili", "op": "p4:messages_list"})).await;
        // 合成假桌面的 bili 私信会话桩返回原始 session_list（未归一化成 items）；只校验不含正文且含会话引用。
        let ml = &v["data"];
        assert!(ml["containsMessageBody"] == false || ml.get("containsMessageBody").is_none(), "消息列表不含正文：{v}");
        assert!(ml.get("items").is_some() || ml.get("session_list").is_some(), "应含会话引用：{v}");
        let v = h.call_as("alpha", json!({"platform": "bili", "op": "p4:group_list"})).await;
        // 合成假桌面桩返回原始 session_list（含 group_id g-9001）；校验群引用存在即可（假桌面未做脚本内归一化）。
        assert!(v["ok"] == true, "{v}");
        assert!(v.to_string().contains("g-9001"), "应含合成群引用 g-9001：{v}");
        // 上游风控拒绝 → 如实失败，不假成功
        h.sim.upstream_deny.store(true, Ordering::SeqCst);
        let v = h.call_as("alpha", json!({"platform": "bili", "op": "p4:messages_list"})).await;
        assert_eq!(v["ok"], false, "{v}");
        assert!(v["code"].as_str().unwrap().starts_with("upstream-code"), "{v}");
        h.sim.upstream_deny.store(false, Ordering::SeqCst);
        // 无 private_content 权限者即使隔离回归模式也 policy-deny
        let v = h.call_as("beta", json!({"platform": "bili", "op": "p4:messages_list"})).await;
        assert_eq!(v["code"], "policy-deny", "{v}");
        drop(h);
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 2. 只读新 op + video_seek（权限/参数/上游结果，不假成功）+ 受控写 interact_like/favorite
// ─────────────────────────────────────────────────────────────────────────────
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn readonly_ops_video_seek_and_interact_writes() {
    let h = setup_granted(false).await;
    // 2.1 user_videos / comments_replies（B 站 mid / douyin userId、bvid+rootId / itemId+rootId）
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "user_videos", "args": {"mid": "20002"}})).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["data"]["items"][0]["bvid"], "BV1xx411c7mD");
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "comments_replies", "args": {"bvid": "BV1xx411c7mD", "rootId": "90001"}})).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["data"]["items"][0]["message"], "合成楼中楼回复");
    let v = h.call_as("alpha", json!({"platform": "douyin", "op": "user_videos", "args": {"userId": "MS4w123"}})).await;
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(v["code"], "user-videos-empty", "抖音合成页无此 DOM 则不假成功：{v}");
    // 参数白名单拒绝
    for bad in [
        json!({"platform": "bili", "op": "user_videos", "args": {"mid": "abc;alert(1)"}}),
        json!({"platform": "bili", "op": "comments_replies", "args": {"bvid": "BV1xx411c7mD"}}),
    ] {
        let v = h.call_as("alpha", bad.clone()).await;
        assert_eq!(v["code"], "bad-args", "{bad}: {v}");
    }
    let v = h.call_as("gamma", json!({"platform": "bili", "op": "user_videos", "args": {"mid": "20002"}})).await;
    assert_eq!(v["ok"], true, "{v}");
    let v = h.call_as("delta", json!({"platform": "bili", "op": "user_videos", "args": {"mid": "20002"}})).await;
    assert_eq!(v["code"], "policy-deny", "{v}");

    // 2.2 video_seek：权限点 interact；参数错误 bad-args；无权限 policy-deny；上游失败如实返回
    let v = h.call_as("gamma", json!({"platform": "bili", "op": "video_seek", "args": {"bvid": "BV1xx411c7mD", "atSec": 37.0}})).await;
    assert_eq!(v["code"], "policy-deny", "gamma 无 interact → {v}");
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "video_seek", "args": {"bvid": "BV1xx411c7mD", "atSec": -1}})).await;
    assert_eq!(v["code"], "bad-args", "{v}");
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "video_seek"})).await;
    assert_eq!(v["code"], "bad-args", "{v}");
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "video_seek", "args": {"bvid": "BV1xx411c7mD", "atSec": 37.0}})).await;
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(v["code"], "wrong-page-origin", "合成页没有真实播放器，不得假成功：{v}");

    // 2.3 send_message / publish 不在通用 media_call 可调用范围（绝不真发）
    for op in ["send_message", "publish"] {
        let v = h.call_as("alpha", json!({"platform": "bili", "op": op, "args": {}})).await;
        assert_eq!(v["code"], "unsupported-op", "{op}: {v}");
    }

    // 2.4 interact_like / interact_favorite：deny → ask → allow → paused → 人工接管
    // 互动写走 media_call：参数规范化后先经授权裁决（gamma 无 interact → policy-deny；beta interact=ask → approval-required）
    let before = h.sim.calls_named("eval").len();
    let v = h.call_as("gamma", json!({"platform": "bili", "op": "interact_like", "args": {"bvid": "BV1xx411c7mD"}})).await;
    assert_eq!(v["code"], "policy-deny", "无 interact 权限应 policy-deny：{v}");
    let v = h.call_as("beta", json!({"platform": "bili", "op": "interact_like", "args": {"bvid": "BV1xx411c7mD"}})).await;
    assert_eq!(v["code"], "approval-required", "interact=ask 应要求一次性批准：{v}");
    let first_aid = v["approvalId"].as_str().unwrap().to_string();
    // 缺参数 → bad-args
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "interact_like"})).await;
    assert_eq!(v["code"], "bad-args", "{v}");
    // beta 同参数再次请求 → 复用同一张待批单（approval-pending），拒绝后凭该单被拒
    let v = h.call_as("beta", json!({"platform": "bili", "op": "interact_like", "args": {"bvid": "BV1xx411c7mD"}})).await;
    assert_eq!(v["code"], "approval-pending", "同参数同页面待批单复用：{v}");
    let aid1 = first_aid;
    let d = h.decide(&aid1, false).await;
    assert_eq!(d["approval"]["status"], "denied", "{d}");
    let v = h.call_as("beta", json!({"platform": "bili", "op": "interact_like", "args": {"bvid": "BV1xx411c7mD"}, "approvalId": aid1})).await;
    assert_eq!(v["code"], "approval-denied", "{v}");
    assert_eq!(h.sim.calls_named("eval").len(), before, "未批准不得执行互动脚本");
    let v = h.call_as("beta", json!({"platform": "bili", "op": "interact_favorite", "args": {"bvid": "BV1xx411c7mD"}})).await;
    assert_eq!(v["code"], "approval-required", "{v}");
    let aid2 = v["approvalId"].as_str().unwrap().to_string();
    h.decide(&aid2, true).await;
    let v = h.call_as("beta", json!({"platform": "bili", "op": "interact_favorite", "args": {"bvid": "BV1xx411c7mD"}, "approvalId": aid2})).await;
    assert_eq!(v["ok"], true, "批准后一次性执行互动脚本：{v}");
    assert_eq!(v["data"]["action"], "interact_favorite", "{v}");
    let scripts: Vec<String> = h.sim.calls_named("eval").into_iter().filter_map(|a| a["script"].as_str().map(String::from)).collect();
    assert!(scripts.iter().any(|s| s.contains("favorite-button")), "必须走 build_interact_script 模板");
    // 批准再用一次 → approval-used
    let v = h.call_as("beta", json!({"platform": "bili", "op": "interact_favorite", "args": {"bvid": "BV1xx411c7mD"}, "approvalId": aid2})).await;
    assert_eq!(v["code"], "approval-used", "{v}");
    // alpha interact=allow → 直接执行 build_interact_script
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "interact_like", "args": {"bvid": "BV1xx411c7mD"}})).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["data"]["action"], "interact_like", "{v}");
    // 平台 paused → paused（只读保留）
    let _ = h.config(json!({"platforms": {"bili": {"paused": true}}})).await;
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "interact_like", "args": {"bvid": "BV1xx411c7mD"}})).await;
    assert_eq!(v["code"], "paused", "{v}");
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "video_detail", "args": {"bvid": "BV1xx411c7mD"}})).await;
    // 暂停只拦写操作：只读仍走上游（此假桌面桩对 /x/web-interface/view 返回合成 aid 数据，未归一化 title 等属桩的简化）
    assert_eq!(v["ok"], true, "暂停时只读仍走上游而不是 paused：{v}");
    assert_ne!(v["code"], "paused", "{v}");
    let _ = h.config(json!({"platforms": {"bili": {"paused": false}}})).await;
    // 人工接管 → human-has-control
    let t = h.post("/api/instance/takeover", &h.intr(), json!({"platform": "bili"})).await.1;
    assert_eq!(t["ok"], true, "{t}");
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "interact_like", "args": {"bvid": "BV1xx411c7mD"}})).await;
    assert_eq!(v["code"], "human-has-control", "{v}");
    let _ = h.post("/api/instance/give_back", &h.intr(), json!({"platform": "bili"})).await;
    drop(h);
}

// ─────────────────────────────────────────────────────────────────────────────
// 3. browser_control：wait/navigate/upload 与 send_message/publish 拒绝
// ─────────────────────────────────────────────────────────────────────────────
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_control_wait_navigate_upload_and_action_boundary() {
    let h = setup_granted(false).await;
    // 不接受 send_message / publish / interact_like 等写动作
    for bad in ["send_message", "publish", "interact_like", "account_identity"] {
        let v = h.ctl_as("alpha", json!({"platform": "bili", "action": bad})).await;
        assert_eq!(v["code"], "unsupported-action", "{bad}: {v}");
    }
    // wait 走 page_control，由假桌面 page_action 回 performed
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "wait", "args": {"ms": 300}})).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["data"]["performed"], "wait");
    assert_eq!(v["data"]["params"]["ms"], 300);
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "wait", "args": {"ms": 999999}})).await;
    assert_eq!(v["ok"], true);
    assert_eq!(v["data"]["params"]["ms"], 10_000, "wait 上限 10000ms：{v}");
    // navigate 只允许平台 https 域名，非白名单 / http / 带端口 → bad-args
    for bad_url in ["http://www.bilibili.com/", "https://evil.example/", "https://www.bilibili.com:8443/", "https://www.bilibili.com@evil.example/"] {
        let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "navigate", "args": {"url": bad_url}})).await;
        assert_eq!(v["code"], "bad-args", "{bad_url}: {v}");
    }
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "navigate", "args": {"url": "https://www.bilibili.com/video/BV1xx411c7mD"}})).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["data"]["performed"], "navigate");
    let v = h.ctl_as("alpha", json!({"platform": "douyin", "action": "navigate", "args": {"url": "https://creator.douyin.com/"}})).await;
    assert_eq!(v["ok"], true, "{v}");
    // upload：路径必须是绝对路径；假桌面拒绝 upload-unavailable 时如实失败，绝不伪造成功
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "upload", "args": {"path": "relative/file.mp4"}})).await;
    assert_eq!(v["code"], "bad-args", "{v}");
    *h.sim.page_action_fail.lock().unwrap() = Some(("upload-unavailable".into(), "当前后端未开放文件上传".into()));
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "upload", "args": {"path": "C:\\Users\\test\\video.mp4", "authorized": true}})).await;
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(v["code"], "approval-required", "{v}");
    let aid = v["approvalId"].as_str().unwrap();
    h.decide(aid, true).await;
    let v = h.ctl_as("alpha", json!({"platform":"bili","action":"upload","approvalId":aid,"args":{"path":r"C:\Users\test\video.mp4","authorized":true}})).await;
    assert_eq!(v["code"], "upload-unavailable", "{v}");
    *h.sim.page_action_fail.lock().unwrap() = None;
    // beta 的 interact=ask 且 page_control=allow：navigate/upload 权限点是 interact → approval-required
    let v = h.ctl_as("beta", json!({"platform": "bili", "action": "navigate", "args": {"url": "https://www.bilibili.com/"}})).await;
    assert_eq!(v["code"], "approval-required", "{v}");
    // 复杂页面能力：click 支持视口坐标 (x, y) 且拒负坐标；type 允许不传 selector 直接向当前焦点输入
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "click", "args": {"x": 320, "y": 480}})).await;
    assert_eq!(v["ok"], true, "click 坐标应放行：{v}");
    assert_eq!(v["data"]["params"]["x"], 320.0);
    assert_eq!(v["data"]["params"]["y"], 480.0);
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "click", "args": {"x": -10, "y": 20}})).await;
    assert_eq!(v["code"], "bad-args", "负坐标必须拒绝：{v}");
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "type", "args": {"text": "标题正文", "clear": true}})).await;
    assert_eq!(v["ok"], true, "无 selector 的焦点输入应放行：{v}");
    assert_eq!(v["data"]["params"]["text"], "标题正文");
    assert_eq!(v["data"]["params"]["clear"], true);
    // CDP 控件树直控：backendNodeId 支持 click / type，且 0 被拒
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "click", "args": {"backendNodeId": 42}})).await;
    assert_eq!(v["ok"], true, "backendNodeId 点击应放行：{v}");
    assert_eq!(v["data"]["params"]["backendNodeId"], 42);
    let v = h.ctl_as("alpha", json!({"platform": "bili", "action": "click", "args": {"backendNodeId": 0}})).await;
    assert_eq!(v["code"], "bad-args", "backendNodeId=0 必须拒绝：{v}");
    let v = h.ctl_as("alpha", json!({"platform": "douyin", "action": "type", "args": {"backendNodeId": 99, "text": "控件树打字"}})).await;
    assert_eq!(v["ok"], true, "backendNodeId 输入应放行：{v}");
    assert_eq!(v["data"]["params"]["backendNodeId"], 99);
    assert_eq!(v["data"]["params"]["text"], "控件树打字");
    drop(h);
}

// ─────────────────────────────────────────────────────────────────────────────
// 4. /api/config 新字段 + 重启保留
// ─────────────────────────────────────────────────────────────────────────────
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn config_new_fields_validation_and_restart_persistence() {
    let h = setup(false).await;
    // ownerUids 多账号去重；coinEnabled 仅 bili；coinDailyLimit -1/0/上限夹取；interaction 标量/增量 null 删键
    let cfg = h.config(json!({"platforms": {"bili": {
        "coinEnabled": true, "coinDailyLimit": -1,
        "interaction": {"policy/alpha/点赞/允许": true, "policy/alpha/投币/每日额度": 5}
    }}})).await;
    assert_eq!(cfg["ok"], true, "{cfg}");
    assert_eq!(cfg["platforms"]["bili"]["coinEnabled"], true);
    assert_eq!(cfg["platforms"]["bili"]["coinDailyLimit"], -1);
    // 本人账号只能经服务端核验绑定：通用 /api/config 新增/替换被拒
    let (st, bad) = h.post("/api/config", &h.intr(), json!({"platforms": {"bili": {"ownerUids": ["10001", "10001", "10002"]}}})).await;
    assert_eq!(st, 400, "通用配置不得直接新增本人账号：{bad}");
    assert_eq!(h.config_get().await["platforms"]["bili"]["ownerUids"], json!([]), "被拒不得写入");
    // 经 /api/owner/bind 可直接绑定个人稳定 UID（支持多账号去重，不必等于当前运营号）
    let (st, ob) = h.post("/api/owner/bind", &h.intr(), json!({"platform": "bili", "ownerUids": ["10001", "10001"]})).await;
    assert_eq!(st, 200, "{ob}");
    assert_eq!(ob["ownerUids"], json!(["10001"]), "去重：{ob}");
    let (st, ob2) = h.post("/api/owner/bind", &h.intr(), json!({"platform": "bili", "ownerUids": ["10001", "10002"]})).await;
    assert_eq!(st, 200, "支持绑定与当前运营号不同的私人号 UID：{ob2}");
    assert_eq!(ob2["ownerUids"], json!(["10001", "10002"]));
    let (st, bad) = h.post("/api/owner/bind", &h.intr(), json!({"platform": "bili", "ownerUids": ["0abc"]})).await;
    assert_eq!(st, 400, "非法 UID 格式必须拒绝：{bad}");
    // 纯移除（只删不增）经通用配置允许：清空后 ownerUids=[]
    let cfg = h.config(json!({"platforms": {"bili": {"ownerUids": []}}})).await;
    assert_eq!(cfg["ok"], true, "{cfg}");
    assert_eq!(cfg["platforms"]["bili"]["ownerUids"], json!([]));
    // 再经核验绑定回 10001，供后续断言
    let (st, _) = h.post("/api/owner/bind", &h.intr(), json!({"platform": "bili", "ownerUids": ["10001"]})).await;
    assert_eq!(st, 200);
    let (st, bad) = h.post("/api/config", &h.intr(), json!({"platforms": {"bili": {"ownerUids": ["0abc"]}}})).await;
    assert_eq!(st, 400, "{bad}");
    let (st, bad) = h.post("/api/config", &h.intr(), json!({"platforms": {"douyin": {"coinEnabled": true}}})).await;
    assert_eq!(st, 400, "{bad}");
    let cfg = h.config(json!({"platforms": {"bili": {"coinDailyLimit": 999999999}}})).await;
    assert_eq!(cfg["platforms"]["bili"]["coinDailyLimit"], 100_000, "上限夹取：{cfg}");
    let cfg = h.config(json!({"platforms": {"bili": {"coinDailyLimit": 0}}})).await;
    assert_eq!(cfg["platforms"]["bili"]["coinDailyLimit"], 0);
    let (st, bad) = h.post("/api/config", &h.intr(), json!({"platforms": {"bili": {"interaction": {"nested": {"a": 1}}}}})).await;
    assert_eq!(st, 400, "interaction 非标量拒绝：{bad}");
    let cfg = h.config(json!({"platforms": {"bili": {"interactionPatch": {"policy/alpha/点赞/允许": null, "policy/alpha/收藏/允许": false}}}})).await;
    assert_eq!(cfg["ok"], true, "{cfg}");
    assert_eq!(cfg["platforms"]["bili"]["interaction"]["policy/alpha/点赞/允许"], Value::Null);
    assert_eq!(cfg["platforms"]["bili"]["interaction"]["policy/alpha/收藏/允许"], false);
    let (st, bad) = h.post("/api/config", &h.intr(), json!({"platforms": {"bili": {"interactionPatch": {"bad": [1, 2]}}}})).await;
    assert_eq!(st, 400, "interactionPatch 非标量拒绝：{bad}");
    // 重启同一 data_dir：配置保留
    let h = h.restart_same_data().await;
    let g = h.config_get().await;
    assert_eq!(g["platforms"]["bili"]["ownerUids"], json!(["10001"]), "{g}");
    assert_eq!(g["platforms"]["bili"]["coinEnabled"], true);
    assert_eq!(g["platforms"]["bili"]["coinDailyLimit"], 0);
    assert_eq!(g["platforms"]["bili"]["interaction"]["policy/alpha/收藏/允许"], false);
    assert!(g["platforms"]["bili"]["interaction"].as_object().unwrap().get("policy/alpha/点赞/允许").is_none());
    drop(h);
}

// ─────────────────────────────────────────────────────────────────────────────
// 5. owner/verify、owner/label、owner/bind、instance/confirm_account 换号清理
// ─────────────────────────────────────────────────────────────────────────────
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_verify_bind_label_and_confirm_account_change() {
    let h = setup_granted(false).await;
    h.bind_media("alpha", "sess-alpha-media");
    // owner/label：读 office/address.json term，缺省「用户」
    let (_, l0) = h.get("/api/owner/label", &h.intr()).await;
    assert_eq!(l0["label"], "用户");
    std::fs::create_dir_all(h.data_dir.join("office")).unwrap();
    std::fs::write(h.data_dir.join("office").join("address.json"), r#"{"term":"老板"}"#).unwrap();
    let (_, l1) = h.get("/api/owner/label", &h.intr()).await;
    assert_eq!(l1["label"], "老板");
    // owner/verify：当前账号匹配才 verified:true；不匹配/未登录 verified:false
    let (_, v) = h.post("/api/owner/verify", &h.intr(), json!({"platform": "bili", "accountId": "10001"})).await;
    assert_eq!(v["verified"], true, "{v}");
    assert_eq!(v["source"], "platform-profile");
    let (_, v) = h.post("/api/owner/verify", &h.intr(), json!({"platform": "bili", "accountId": "99999"})).await;
    assert_eq!(v["verified"], false, "{v}");
    let (_, v) = h.post("/api/owner/verify", &h.intr(), json!({"platform": "douyin", "accountId": "dy-7001"})).await;
    assert_eq!(v["verified"], true, "抖音允许字母数字下划线连字符稳定 ID：{v}");
    h.sim.logged_in.store(false, Ordering::SeqCst);
    let (_, v) = h.post("/api/owner/verify", &h.intr(), json!({"platform": "bili", "accountId": "10001"})).await;
    assert_eq!(v["verified"], false, "未登录不得核验通过：{v}");
    h.sim.logged_in.store(true, Ordering::SeqCst);

    // 先造一条 p2 任务 + 一张待审批单，供 owner/bind 与 confirm_account 换号时验证清理
    let (_, _) = h.p2post("/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": []})).await;
    let (_, _) = h.p2post("/config", None, json!({"platform": "bili", "patch": {"watch": {"dm": true}, "whitelist": {"wl": {"notify": true, "reply": true}}, "mergeWindowMs": 1000}})).await;
    let now = chrono::Utc::now().timestamp_millis();
    let (_, v) = h.p2post("/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [
        {"type": "dm", "conversation_id": "c1", "message_id": "m1", "sender_id": "wl", "sender_name": "合成", "text": "在吗", "ts_ms": now}
    ]})).await;
    let tid = v["wakes"][0]["taskId"].as_str().unwrap().to_string();
    let av = h.ctl_as("beta", json!({"platform": "bili", "action": "click", "args": {"selector": "#x"}})).await;
    assert_eq!(av["code"], "approval-required", "{av}");
    let _aid = av["approvalId"].as_str().unwrap().to_string();
    // 让 alpha 取得 bili 页面操作租约，以便验证 owner/bind 与 confirm_account 的 sessions 清理
    let _ = h.ctl_as("alpha", json!({"platform": "bili", "action": "snapshot"})).await;
    // 换号核验：新增的 10002 必须与服务端读到的当前登录账号一致——把假桌面当前账号切成 10002 再绑定
    *h.sim.accounts.lock().unwrap().get_mut("bili").unwrap() = "10002".into();
    // 先验证「非法格式会被拒，且不写入、不作废」
    let (st, bad) = h.post("/api/owner/bind", &h.intr(), json!({"platform": "bili", "ownerUids": ["10001", "not-a-uid"]})).await;
    assert_eq!(st, 400, "非法格式必须拒绝：{bad}");
    assert_eq!(h.config_get().await["platforms"]["bili"]["ownerUids"], json!(["10001"]), "被拒后绑定不变");
    let (_, b) = h.post("/api/owner/bind", &h.intr(), json!({"platform": "bili", "ownerUids": ["10002"]})).await;
    assert_eq!(b["ok"], true, "当前登录已切到 10002，经核验后替换应通过：{b}");
    assert_eq!(b["changed"], true);
    assert_eq!(b["previousOwnerUids"], json!(["10001"]));
    assert_eq!(b["ownerUids"], json!(["10002"]));
    assert!(b["invalidated"]["pendingTasks"].as_u64().unwrap() >= 1, "{b}");
    assert_eq!(b["invalidated"]["approvals"].as_u64().unwrap(), 1, "{b}");
    assert_eq!(b["invalidated"]["sessions"].as_u64().unwrap(), 1, "{b}");
    let (_, tasks) = h.get("/api/p2/tasks?platform=bili&status=cancelled", &h.intr()).await;
    assert!(tasks["tasks"].as_array().unwrap().iter().any(|t| t["id"] == tid.as_str() && t["notice"] == "owner-changed"), "{tasks}");
    // 同值再绑：不变更、不作废
    let (_, b2) = h.post("/api/owner/bind", &h.intr(), json!({"platform": "bili", "ownerUids": ["10002"]})).await;
    assert_eq!(b2["changed"], false);
    assert_eq!(b2["invalidated"]["pendingTasks"], 0);

    // confirm_account：确认当前登录（10002）与上次确认（10001）不同 → changed:true + previousAccount/account/invalidated
    let c1 = h.confirm("bili").await;
    assert_eq!(c1["ok"], true, "{c1}");
    assert_eq!(c1["changed"], true, "换号后重新确认应标 changed：{c1}");
    assert_eq!(c1["previousAccount"], "10001");
    assert_eq!(c1["account"], "10002");
    // 再确认一次（账号未变）：不标 changed、不作废
    let c1b = h.confirm("bili").await;
    assert_eq!(c1b["ok"], true, "{c1b}");
    assert!(c1b.get("changed").is_none(), "账号未变再次确认不应标 changed：{c1b}");
    // 造一张新待审批单；再把账号切到 10009 后确认 → changed:true + 撤销新审批单
    let av2 = h.ctl_as("beta", json!({"platform": "bili", "action": "click", "args": {"selector": "#y"}})).await;
    assert_eq!(av2["code"], "approval-required", "{av2}");
    *h.sim.accounts.lock().unwrap().get_mut("bili").unwrap() = "10009".into();
    let c2 = h.confirm("bili").await;
    assert_eq!(c2["ok"], true, "{c2}");
    assert_eq!(c2["changed"], true, "{c2}");
    assert_eq!(c2["previousAccount"], "10002");
    assert_eq!(c2["account"], "10009");
    assert_eq!(c2["invalidated"]["approvals"].as_u64().unwrap(), 1, "{c2}");
    assert_eq!(c2["invalidated"]["sessions"].as_u64().unwrap(), 1, "{c2}");
    drop(h);
}

// ─────────────────────────────────────────────────────────────────────────────
// 6. creation sync 返回 synced:false / platform-readback-not-automated + 状态机冲突
// ─────────────────────────────────────────────────────────────────────────────
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn creation_sync_honest_readback_and_stage_conflicts() {
    let h = setup_granted(false).await;
    let (_, c) = h.post("/api/creation/tasks", &h.intr(), json!({"platform": "bili", "title": "合成投稿", "type": "视频", "member": "alpha"})).await;
    assert_eq!(c["task"]["stage"], "planned");
    let id = c["task"]["id"].as_str().unwrap().to_string();
    // sync 明确未自动回读，不伪造平台审核结果
    let (st, s) = h.post(&format!("/api/creation/tasks/{id}/sync"), &h.intr(), json!({"platform": "bili", "taskId": id})).await;
    assert_eq!(st, 200, "{s}");
    assert_eq!(s["ok"], true, "{s}");
    assert_eq!(s["synced"], false, "{s}");
    assert_eq!(s["code"], "platform-readback-not-automated", "{s}");
    assert_eq!(s["task"]["published"], false);
    // 非法 stage 参数 400；非法跳转 409
    let (st, bad) = h.post(&format!("/api/creation/tasks/{id}/stage"), &h.intr(), json!({"platform": "bili", "taskId": id, "stage": "uc-approved"})).await;
    assert_eq!(st, 400, "{bad}");
    let (st, bad) = h.post(&format!("/api/creation/tasks/{id}/stage"), &h.intr(), json!({"platform": "bili", "taskId": id, "stage": "reviewing"})).await;
    assert_eq!(st, 409, "{bad}");
    // 拒绝审批保持 planned
    let (_, a) = h.post(&format!("/api/creation/tasks/{id}/approve"), &h.intr(), json!({"platform": "bili", "taskId": id, "approve": false})).await;
    assert_eq!(a["task"]["stage"], "planned");
    assert_eq!(a["task"]["resultCode"], "uc-rejected");
    assert_eq!(a["task"]["published"], false);
    let (_, a) = h.post(&format!("/api/creation/tasks/{id}/approve"), &h.intr(), json!({"platform": "bili", "taskId": id, "approve": true, "member": "alpha"})).await;
    assert_eq!(a["task"]["stage"], "uc-approved");
    let (_, s) = h.post(&format!("/api/creation/tasks/{id}/submit"), &h.intr(), json!({"platform": "bili", "taskId": id})).await;
    assert_eq!(s["task"]["stage"], "upload-precheck");
    assert_eq!(s["task"]["submitted"], false);
    assert_eq!(s["task"]["published"], false);
    // 逐级推进至 approved，published 仍为 false
    for stage in ["submitted", "reviewing", "approved"] {
        let (st, r) = h.post(&format!("/api/creation/tasks/{id}/stage"), &h.intr(), json!({"platform": "bili", "taskId": id, "stage": stage})).await;
        assert_eq!(st, 200, "{r}");
        assert_eq!(r["task"]["stage"], stage);
        assert_eq!(r["task"]["published"], false, "平台通过也不伪造 published=true：{r}");
    }
    drop(h);
}

// ─────────────────────────────────────────────────────────────────────────────
// 7. P2 新策略（经 HTTP /api/p2/*）：按人覆盖限额、评论规则、群聊 @、本人私信、tasks 过滤
// ─────────────────────────────────────────────────────────────────────────────
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p2_wiring_policies_over_http() {
    let h = setup_granted(false).await;
    h.bind_media("alpha", "sess-alpha-media");
    let now = chrono::Utc::now().timestamp_millis();
    let dm = |id: &str, conv: &str, from: &str, text: &str, ts: i64| json!({"type": "dm", "conversation_id": conv, "message_id": id, "sender_id": from, "sender_name": "合成", "text": text, "ts_ms": ts});
    let comment = |id: &str, work: &str, author: &str, text: &str, ts: i64| json!({"type": "comment", "work_id": work, "comment_id": id, "author_id": author, "author_name": "合成", "text": text, "ts_ms": ts});
    let group = |id: &str, gid: &str, sender: &str, at: bool, ts: i64| json!({"type": "group", "group_id": gid, "message_id": id, "sender_id": sender, "sender_name": "合成", "text": "群消息", "ts_ms": ts, "mentions_account": at});

    // ── 7.1 白名单按人覆盖：全局 perContactMax=0 时仍能按人放行，超额 reply-limit-reached ──
    let (_, _) = h.p2post("/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": []})).await;
    let (_, c) = h.p2post("/config", None, json!({"platform": "bili", "patch": {
        "watch": {"dm": true},
        "whitelist": {"wl": {"notify": true, "reply": true, "perWindowMax": 1, "windowSec": 3600, "maxRounds": 1, "cooldownSec": 0}},
        "replyLimits": {"perContactMax": 0, "windowSec": 3600, "cooldownSec": 0},
        "mergeWindowMs": 0
    }})).await;
    assert_eq!(c["ok"], true, "{c}");
    let (_, v) = h.p2post("/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [dm("d1", "c1", "wl", "第一句", now + 1)]})).await;
    let tid1 = v["wakes"][0]["taskId"].as_str().unwrap().to_string();
    let (_, x) = h.p2post("/claim", Some("alpha"), json!({"platform": "bili", "taskId": tid1})).await;
    assert_eq!(x["ok"], true, "{x}");
    let (_, x) = h.p2post("/prepare_reply", Some("alpha"), json!({"platform": "bili", "taskId": tid1})).await;
    assert_eq!(x["ok"], true, "全局 perContactMax=0 但按人覆盖仍放行：{x}");
    let (_, x) = h.p2post("/complete_send", Some("alpha"), json!({"platform": "bili", "taskId": tid1, "outcome": "sent", "messageId": "o1", "rawText": "合成回复一"})).await;
    assert_eq!(x["ok"], true, "{x}");
    let (_, v) = h.p2post("/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [dm("d2", "c1", "wl", "第二句", now + 20_000)]})).await;
    let tid2 = v["wakes"][0]["taskId"].as_str().unwrap().to_string();
    let (_, _) = h.p2post("/claim", Some("alpha"), json!({"platform": "bili", "taskId": tid2})).await;
    let (_, x) = h.p2post("/prepare_reply", Some("alpha"), json!({"platform": "bili", "taskId": tid2})).await;
    assert_eq!(x["ok"], false);
    assert_eq!(x["code"], "reply-limit-reached", "{x}");

    // ── 7.2 评论规则：不要求 works/triggers，默认直接命中；maxPerDay / perAuthorMaxRounds / 可选过滤 ──
    let (_, _) = h.p2post("/config", None, json!({"platform": "bili", "patch": {
        "watch": {"comments": true},
        "commentRules": {"maxPerDay": 2, "perAuthorMaxRounds": 1, "cooldownSec": 0, "works": [], "triggers": []},
        "mergeWindowMs": 0
    }})).await;
    let t0 = now + 100_000;
    // 无需 works/triggers 即命中
    let (_, v) = h.p2post("/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [comment("cm1", "w-any", "author-1", "随便一句", t0)]})).await;
    assert_eq!(v["wakes"].as_array().unwrap().len(), 1, "默认直接命中评论：{v}");
    // 同作者超过 perAuthorMaxRounds=1 → comment-author-limit
    let (_, v) = h.p2post("/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [comment("cm2", "w-any", "author-1", "同人再评", t0 + 1000)]})).await;
    assert_eq!(v["report"]["ignored"][0]["reason"], "comment-author-limit", "{v}");
    // 换作者仍命中；再换作者超过 maxPerDay=2 → comment-daily-limit
    let (_, v) = h.p2post("/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [comment("cm3", "w-any", "author-2", "另一人", t0 + 2000)]})).await;
    assert_eq!(v["wakes"].as_array().unwrap().len(), 1, "{v}");
    let (_, v) = h.p2post("/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [comment("cm4", "w-any", "author-3", "超日限", t0 + 3000)]})).await;
    assert_eq!(v["report"]["ignored"][0]["reason"], "comment-daily-limit", "{v}");
    // 可选 works/triggers 过滤仍生效
    let (_, _) = h.p2post("/config", None, json!({"platform": "bili", "patch": {"commentRules": {"maxPerDay": 20, "works": ["w-1"], "triggers": ["第37秒"]}}})).await;
    let (_, v) = h.p2post("/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [comment("cm5", "w-2", "a9", "第37秒", t0 + 4000)]})).await;
    assert_eq!(v["report"]["ignored"][0]["reason"], "comment-work-out-of-scope", "{v}");
    let (_, v) = h.p2post("/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [comment("cm6", "w-1", "a9", "无关内容", t0 + 5000)]})).await;
    assert_eq!(v["report"]["ignored"][0]["reason"], "comment-no-trigger", "{v}");

    // ── 7.3 群聊事件：未配置忽略、未 @ 拒绝、明确 @ 唤醒、holdMinutes 续期、旁人不续期、超时需再 @、本人也须 @ ──
    let (_, _) = h.p2post("/config", None, json!({"platform": "bili", "patch": {
        "commentRules": {"works": [], "triggers": []},
        "groups": {"g1": {"enabled": true, "wake": true, "reply": false, "holdMinutes": 5}}
    }})).await;
    let tg = t0 + 200_000;
    let (_, v) = h.p2post("/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [group("g0-1", "g-other", "s1", true, tg)]})).await;
    assert_eq!(v["report"]["ignored"][0]["reason"], "group-not-configured", "{v}");
    let (_, v) = h.p2post("/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [group("g1-1", "g1", "s1", false, tg + 1)]})).await;
    assert_eq!(v["report"]["ignored"][0]["reason"], "group-mention-required", "{v}");
    let (_, v) = h.p2post("/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [group("g1-2", "g1", "s1", true, tg + 2)]})).await;
    assert_eq!(v["wakes"][0]["target"], "alpha", "明确 @ 唤醒值班员：{v}");
    // 同发言人 holdMinutes 内免 @ 仍能唤醒（用新 message_id 且超过 mergeWindowMs 以建新任务）
    let (_, v) = h.p2post("/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [group("g1-3", "g1", "s1", false, tg + 30_000)]})).await;
    assert_eq!(v["wakes"].as_array().unwrap().len(), 1, "同发言人窗口内免 @ 仍唤醒：{v}");
    // 旁人 s3 从未 @ 本账号：即使 s1 在窗口内 @ 过，s3 不 @ 仍不放行（旁人的 @ 不给 s3 续期）
    let (_, v) = h.p2post("/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [group("g1-4", "g1", "s3", false, tg + 31_000)]})).await;
    assert_eq!(v["report"]["ignored"][0]["reason"], "group-mention-required", "旁人的 @ 不给 s3 续期：{v}");
    // 超时（>5min）后 s1 需重新 @
    let (_, v) = h.p2post("/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [group("g1-6", "g1", "s1", false, tg + 360_000)]})).await;
    assert_eq!(v["report"]["ignored"][0]["reason"], "group-mention-required", "超时需重新 @：{v}");
    // 本人（ownerUids=10001）在群内不 @ 也不放行
    let (_, v) = h.p2post("/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [group("g1-7", "g1", "10001", false, tg + 370_000)]})).await;
    assert_eq!(v["report"]["ignored"][0]["reason"], "group-mention-required", "本人在群内也须明确 @：{v}");

    // ── 7.4 本人私信：免白名单/陌生人限制、owner=true、自动回复不受 perContactMax 限制；黑名单优先于本人 ──
    let owner_dm = dm("o-1", "c-owner", "10001", "帮我看看", now + 500_000);
    let (_, v) = h.p2post("/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [owner_dm]})).await;
    let ot = v["tasks"].as_array().unwrap().iter().find(|t| t["conversationId"] == "c-owner").cloned().expect("本人私信应建任务");
    assert_eq!(ot["owner"], true, "{ot}");
    let oid = ot["id"].as_str().unwrap().to_string();
    let (_, _) = h.p2post("/claim", Some("alpha"), json!({"platform": "bili", "taskId": oid})).await;
    let (_, x) = h.p2post("/prepare_reply", Some("alpha"), json!({"platform": "bili", "taskId": oid})).await;
    assert_eq!(x["ok"], true, "本人私信不受 perContactMax 限制：{x}");
    // 黑名单优先于本人
    let (_, _) = h.p2post("/config", None, json!({"platform": "bili", "patch": {"blacklist": ["10001"]}})).await;
    let (_, v) = h.p2post("/ingest", None, json!({"platform": "bili", "account": "acct-1", "online": ["alpha"], "events": [dm("o-2", "c-owner2", "10001", "被拉黑", now + 510_000)]})).await;
    assert_eq!(v["report"]["ignored"][0]["reason"], "blacklisted", "黑名单优先于本人：{v}");
    let (_, _) = h.p2post("/config", None, json!({"platform": "bili", "patch": {"blacklist": []}})).await;

    // ── 7.5 /api/p2/tasks 过滤 ──
    let (_, all) = h.get("/api/p2/tasks?platform=bili", &h.intr()).await;
    assert_eq!(all["ok"], true);
    assert!(all["tasks"].as_array().unwrap().iter().all(|t| t["platform"] == "bili"));
    let (_, open) = h.get("/api/p2/tasks?platform=bili&status=open", &h.intr()).await;
    assert!(open["tasks"].as_array().unwrap().iter().all(|t| t["state"] != "replied" && t["state"] != "cancelled"));
    let (_, canc) = h.get("/api/p2/tasks?platform=bili&status=cancelled", &h.intr()).await;
    assert_eq!(canc["tasks"].as_array().unwrap().len(), 0, "{canc}");
    drop(h);
}

#[tokio::test(flavor="multi_thread",worker_threads=2)]
async fn outbound_permissions_caps_targets_and_replays() {
    let h=setup_granted(false).await;
    let req=|op:&str,k:&str|json!({"platform":"bili","op":op,"args":{"requestId":k,"text":"合成","targetId":"10001","targetType":"dm","rootId":"72","amount":1,"bvid":"BV1xx411c7mD"}});
    for op in ["comment_post","comment_reply","dm_send","group_send","interact_coin","interact_share"]{
        let v=h.call_as("gamma",req(op,"denied")).await;
        assert_eq!(v["code"],"policy-deny","{op} {v}");
    }
    let v=h.call_as("alpha",req("interact_coin","disabled")).await;
    assert_eq!(v["missing_reason"],"coin-disabled","{v}");
    let v=h.call_as("alpha",req("group_send","missing")).await;
    assert_eq!(v["missing_reason"],"group-disabled","{v}");
    let c=h.config(json!({"platforms":{"bili":{"coinEnabled":true,"coinDailyLimit":1,"members":{"alpha":{"permissions":{"publish":"allow","send_message":"allow","private_content":"allow","interact":"allow"}}}}}})).await;
    assert_eq!(c["ok"],true,"{c}");
    let (_,plan)=h.post("/api/creation/tasks",&h.intr(),json!({"platform":"bili","title":"合成","type":"视频","member":"alpha"})).await;
    let id=plan["task"]["id"].as_str().unwrap();
    let submit=json!({"platform":"bili","op":"creation_submit","args":{"requestId":"upload1","creationId":id}});
    let v=h.call_as("alpha",submit.clone()).await;
    assert_eq!(v["missing_reason"],"creation-not-approved","{v}");
    for action in ["approve","submit"] {
        let (_,r)=h.post(&format!("/api/creation/tasks/{id}/{action}"),&h.intr(),json!({"platform":"bili","taskId":id,"approve":true})).await;
        assert_eq!(r["ok"],true,"{r}");
    }
    let v=h.call_as("alpha",submit.clone()).await;
    assert_eq!(v["data"]["unverified"],true,"{v}");
    let (_,r)=h.post(&format!("/api/creation/tasks/{id}/sync"),&h.intr(),json!({"platform":"bili","taskId":id})).await;
    assert_eq!(r["task"]["resultCode"],"platform-receipt-unknown","{r}");
    assert_eq!(r["task"]["published"],false);
    let v=h.call_as("alpha",submit).await;
    assert_eq!(v["missing_reason"],"duplicate-or-unknown","{v}");
    for op in ["dm_send","interact_share","comment_post","interact_coin"]{
        let v=h.call_as("alpha",req(op,op)).await;
        assert_eq!(v["data"]["unverified"],true,"{op} {v}");
        let r=h.call_as("alpha",req(op,op)).await;
        assert_eq!(r["missing_reason"],"duplicate-or-unknown","{op} {r}");
    }
    h.config(json!({"platforms":{"bili":{"interactionPatch":{"interaction/alpha/私信互动/主动发起私信":"禁止","interaction//点赞与收藏/点赞作品":"询问"}}}})).await;
    let v=h.call_as("alpha",req("dm_send","disabled-dm")).await;
    assert_eq!(v["code"],"policy-deny","{v}");
    let v=h.call_as("alpha",req("interact_like","review")).await;
    assert_eq!(v["code"],"approval-required","{v}");
    let v=h.call_as("alpha",req("interact_coin","second")).await;
    assert_eq!(v["missing_reason"],"daily-or-window-limit","{v}");
    h.config(json!({"platforms":{"bili":{"interactionPatch":{"commentEnabled":false}}}})).await;
    let v=h.call_as("alpha",req("comment_reply","blocked")).await;
    assert_eq!(v["code"],"comment-disabled","{v}");

    // A change of owner revokes approval but cannot prove that an earlier submission failed.
    h.config(json!({"platforms":{"bili":{"ownerUids":[]}}})).await;
    let (_,record)=h.post(&format!("/api/creation/tasks/{id}/sync"),&h.intr(),json!({"platform":"bili"})).await;
    assert_eq!(record["task"]["stage"], "planned", "{record}");
    assert_eq!(record["task"]["resultCode"],"platform-receipt-unknown","{record}");
    assert!(record["task"]["approvalId"].is_null());
    for action in ["approve","stage"] {
        let (status,r)=h.post(&format!("/api/creation/tasks/{id}/{action}"),&h.intr(),
            json!({"platform":"bili","taskId":id,"approve":true,"stage":"upload-precheck"})).await;
        assert_eq!(status,409,"{action}: {r}");
        assert!(r["error"].as_str().unwrap().contains("platform-receipt-unknown"),"{action}: {r}");
    }
}

#[tokio::test(flavor="multi_thread", worker_threads=2)]
async fn social_and_file_approvals_bound_to_contact_and_file(){
    let h=setup_granted(false).await;
    let call=|op:&str,target:&str|json!({"platform":"bili","op":op,"args":{"targetId":target,"requestId":op}});
    let v=h.call_as("alpha",call("follow","10001")).await;
    assert_eq!(v["missing_reason"],"owner-target-protected","{v}");
    let v=h.call_as("alpha",call("follow","20002")).await;
    assert_eq!(v["data"]["unverified"],true,"{v}");
    for op in ["unfollow","block_user","remove_follower"]{
        let v=h.call_as("alpha",call(op,"20002")).await;
        assert_eq!(v["code"],"approval-required","{v}");
    }
    let path=h.data_dir.join("fixture.png");
    let mut req=json!({"platform":"bili","op":"chat_attachment","args":{"targetId":"10001","targetType":"dm","requestId":"attach","path":path,"authorized":true}});
    let v=h.call_as("alpha",req.clone()).await;
    assert_eq!(v["code"],"approval-required","{v}");
    h.decide(v["approvalId"].as_str().unwrap(),true).await;
    req["approvalId"]=v["approvalId"].clone();
    req["args"]["targetId"]=json!("30003");
    let v=h.call_as("alpha",req.clone()).await;
    assert_eq!(v["code"],"approval-mismatch-or-stale","{v}");
    req["args"]["targetId"]=json!("10001");
    req["args"]["path"]=json!(h.data_dir.join("other.png"));
    let v=h.call_as("alpha",req.clone()).await;
    assert_eq!(v["code"],"approval-mismatch-or-stale","{v}");
    h.config(json!({"platforms":{"bili":{"interactionPatch":{"interaction//安静时段/启用免打扰":true,"interaction//安静时段/开始":"00:00","interaction//安静时段/结束":"00:00"}}}})).await;
    let v=h.call_as("alpha",call("follow","30003")).await;
    assert_eq!(v["missing_reason"],"quiet-hours","{v}");
}

#[tokio::test(flavor="multi_thread",worker_threads=2)]
async fn assigned_dm_flow_never_evaluates_send_in_synthetic_mode() {
    let h=setup_with_inbox(false,true).await;
    let perms=json!({"permissions":{"public_browse":"allow","private_content":"allow","send_message":"allow"}});
    h.config(json!({"platforms":{"bili":{"enabled":true,"dutyMember":"alpha","members":{"alpha":perms,"beta":perms}}}})).await;
    let v=h.confirm("bili").await;
    assert_eq!(v["ok"],true,"{v}");
    h.bind_media("alpha","sess-alpha-media");
    let (_,cfg)=h.p2post("/config",None,json!({"platform":"bili","patch":{"watch":{"dm":true},
        "whitelist":{"20002":{"notify":true,"reply":true,"perWindowMax":5,"windowSec":3600,"cooldownSec":0}}}})).await;
    assert_eq!(cfg["ok"],true,"{cfg}");
    let (status,_)=h.p2post("/ingest",None,json!({"platform":"bili","account":"10001","online":["alpha"],"events":[]})).await;
    assert_eq!(status,403);
    let poll=json!({"platform":"bili","online":["alpha"]});
    let (_,baseline)=h.post("/api/inbound/poll",&h.intr(),poll.clone()).await;
    assert_eq!(baseline["report"]["baseline"],true,"{baseline}");
    let (_,feed)=h.post("/api/inbound/synthetic/feed",&h.intr(),json!({"platform":"bili",
        "records":[{"record":"dm","conversation_id":"20002","message_id":"ref1","sender_id":"20002","sender_name":"anonymous","text":"example-secret","ts_ms":chrono::Utc::now().timestamp_millis()}]})).await;
    assert_eq!(feed["malformed"],0,"{feed}");
    let (_,v)=h.post("/api/inbound/poll",&h.intr(),poll).await;
    let task=v["deliveries"][0]["taskId"].as_str().unwrap_or_else(||panic!("missing task: {v}"));
    let list=json!({"platform":"bili","op":"assigned_tasks","args":{}});
    let v=h.call_as("beta",list.clone()).await;
    assert_eq!(v["data"]["items"],json!([]),"{v}");
    let v=h.call_as("alpha",list).await;
    assert_eq!(v["data"]["items"][0]["taskId"],task,"{v}");
    assert!(!v.to_string().contains("example-secret"));
    let before=h.sim.calls_named("eval").len();
    let mut req=json!({"platform":"bili","op":"dm_reply","args":{"taskId":task,"lastMessageId":"old","text":"test"}});
    let v=h.call_as("alpha",req.clone()).await;
    assert_eq!(v["code"],"stale-or-not-dm","{v}");
    req["args"]["lastMessageId"]=json!("ref1");
    let v=h.call_as("beta",req.clone()).await;
    assert_eq!(v["code"],"not-assigned","{v}");
    let v=h.call_as("alpha",req.clone()).await;
    assert_eq!(v["data"]["sent"],false,"{v}");
    assert_eq!(v["data"]["state"],"sending","{v}");
    let again=h.call_as("alpha",req).await;
    assert_eq!(again["ok"],false,"{again}");
    assert_eq!(h.sim.calls_named("eval").len(),before);
}

#[tokio::test]
async fn quota_notify_escalate_bind_and_consume_once() {
    let h = setup_granted(false).await;
    let policy = |mode: &str, cap: i64| json!({"platforms":{"bili":{"interactionPatch":{
        "interaction//点赞与收藏/每日作品点赞":cap,
        "interaction//点赞与收藏/最短间隔":0,
        "interaction//通用限制/超限处理":mode
    }}}});
    let req = |bv: &str| json!({"platform":"bili","op":"interact_like","args":{"bvid":bv}});
    assert_eq!(h.config(policy("通知",1)).await["ok"],true);
    let a = req("BV1xx411c7mD");
    let mut b = req("BV1xx411c7mE");
    assert_eq!(h.call_as("alpha",a.clone()).await["ok"],true);
    let n = h.sim.calls_named("eval").len();
    let denied = h.call_as("alpha",b.clone()).await;
    assert_eq!(denied["missing_reason"],"daily-or-window-limit","{denied}");
    assert!(denied["approvalId"].is_null());
    let (_,audit) = h.get("/api/audit",&h.intr()).await;
    assert!(audit["items"].as_array().unwrap().iter().any(|r| r["code"]=="quota-notified" && r["allowed"]==false));
    h.config(policy("申请审批",1)).await;
    let ask = h.call_as("alpha",b.clone()).await;
    assert_eq!(ask["code"],"approval-required","{ask}");
    let id = ask["approvalId"].as_str().unwrap();
    assert_eq!(h.call_as("alpha",b.clone()).await["approvalId"],id);
    assert_eq!(h.sim.calls_named("eval").len(),n);
    h.decide(id,true).await;
    let mut wrong = a.clone();
    wrong["approvalId"]=json!(id);
    assert_eq!(h.call_as("alpha",wrong).await["code"],"approval-mismatch-or-stale");
    b["approvalId"]=json!(id);
    let done = h.call_as("alpha",b.clone()).await;
    assert_eq!(done["ok"],true,"{done}");
    assert_eq!(h.call_as("alpha",b).await["code"],"approval-used");
    assert_eq!(h.sim.calls_named("eval").len(),n+1);
    let ask = h.call_as("alpha",a.clone()).await;
    let id = ask["approvalId"].as_str().unwrap();
    h.decide(id,false).await;
    let mut retry = a.clone();
    retry["approvalId"] = json!(id);
    assert_eq!(h.call_as("alpha",retry).await["code"],"approval-denied");
    let next = h.call_as("alpha",a.clone()).await;
    let next_id = next["approvalId"].as_str().unwrap();
    h.decide(next_id,true).await;
    h.config(policy("拦截",1)).await;
    let mut revoked = a.clone();
    revoked["approvalId"] = json!(next_id);
    assert_eq!(h.call_as("alpha",revoked).await["code"],"approval-revoked");
    h.config(policy("申请审批",0)).await;
    let denied = h.call_as("alpha",a).await;
    assert!(denied["approvalId"].is_null());
    assert_eq!(denied["ok"],false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn storyboard_and_composite_watch_work_on_both_bili_and_douyin() {
    let h = setup_granted(false).await;

    // 权限边界：delta 无 page_control → policy-deny；未给 douyin 开 page_control 前也被拒
    let deny = h.call_as("delta", json!({"platform":"bili","op":"video_storyboard","args":{"bvid":"BV1xx411c7mD"}})).await;
    assert_eq!(deny["code"], "policy-deny", "{deny}");
    let dy_deny = h.call_as("alpha", json!({"platform":"douyin","op":"video_storyboard","args":{"itemId":"7123456789012345678"}})).await;
    assert_eq!(dy_deny["code"], "policy-deny", "{dy_deny}");
    // 为 alpha 打开 douyin 的 page_control 权限以验证双平台一致
    let cfg_ok = h.config(json!({"platforms":{"douyin":{"members":{"alpha":{"permissions":{"public_browse":"allow","private_content":"allow","page_control":"allow","interact":"allow"}}}}}})).await;
    assert_eq!(cfg_ok["ok"], true, "{cfg_ok}");

    // 1) B 站 video_storyboard（带分集 page=2、区间 Zoom-In startSec/endSec）
    let b_sb = h.call_as("alpha", json!({
        "platform": "bili",
        "op": "video_storyboard",
        "args": {"bvid": "BV1xx411c7mD", "page": 2, "frames": 9, "startSec": 10, "endSec": 120}
    })).await;
    assert_eq!(b_sb["ok"], true, "{b_sb}");
    assert_eq!(b_sb["action"], "screenshot", "{b_sb}");
    let b_sid = b_sb["data"]["screenshotId"].as_str().unwrap_or("");
    assert!(!b_sid.is_empty(), "必须签发 screenshotId：{b_sb}");
    assert!(b_sb["data"].get("dataBase64").is_none(), "不得把原始 base64 留在业务回包里");
    let (_, b_shot) = h.post("/api/screenshot/fetch", &h.member("alpha"), json!({"id": b_sid})).await;
    assert_eq!(b_shot["ok"], true, "{b_shot}");
    let evals = h.sim.calls_named("eval");
    let b_eval = evals.iter().rev().find(|a| a["script"].as_str().unwrap_or("").contains("Adaptive grid layout")).unwrap();
    assert_eq!(b_eval["timeoutMs"], 28_000, "video_storyboard 必须透传 28s eval 超时：{b_eval}");
    assert!(b_eval["script"].as_str().unwrap().contains("\"cid\":\"275431\""), "B 站分集 cid 必须注入脚本");

    // 2) 抖音 video_storyboard（同步支持）
    let d_sb = h.call_as("alpha", json!({
        "platform": "douyin",
        "op": "video_storyboard",
        "args": {"itemId": "7123456789012345678", "frames": 9}
    })).await;
    assert_eq!(d_sb["ok"], true, "{d_sb}");
    assert_eq!(d_sb["action"], "screenshot", "{d_sb}");
    assert_eq!(d_sb["data"]["cols"], 5);
    assert_eq!(d_sb["data"]["rows"], 2);
    let d_sid = d_sb["data"]["screenshotId"].as_str().unwrap_or("");
    assert!(!d_sid.is_empty(), "{d_sb}");
    let (_, d_shot) = h.post("/api/screenshot/fetch", &h.member("alpha"), json!({"id": d_sid})).await;
    assert_eq!(d_shot["ok"], true, "{d_shot}");
    let d_eval = h.sim.calls_named("eval").into_iter().rev().find(|a| a["platform"] == "douyin" && a["script"].as_str().unwrap_or("").contains("Adaptive grid layout")).unwrap();
    assert_eq!(d_eval["timeoutMs"], 28_000, "{d_eval}");

    // 3) video_watch 双平台默认合成单张拼图（composite=true）与显式拆分（composite=false）
    for (plat, key, val) in [("bili", "bvid", "BV1xx411c7mD"), ("douyin", "itemId", "7123456789012345678")] {
        let w = h.call_as("alpha", json!({
            "platform": plat,
            "op": "video_watch",
            "args": { key: val, "segments": 2, "seconds": 2, "includeAudio": false }
        })).await;
        assert_eq!(w["ok"], true, "{plat}: {w}");
        assert_eq!(w["data"]["composite"], true, "{plat} 默认应合成单张拼图：{w}");
        assert!(w["data"]["screenshotId"].as_str().is_some_and(|s| !s.is_empty()), "{plat}: {w}");
        assert!(w["data"]["grid"]["cols"].as_u64().is_some(), "{plat}: {w}");
        assert!(w["data"]["segments"][0].get("screenshotId").is_none(), "拼图模式下分段不重复挂散图 screenshotId");
    }

    let split = h.call_as("alpha", json!({
        "platform": "douyin",
        "op": "video_watch",
        "args": { "itemId": "7123456789012345678", "segments": 2, "seconds": 2, "includeAudio": false, "composite": false }
    })).await;
    assert_eq!(split["ok"], true, "{split}");
    assert_eq!(split["data"]["composite"], false, "{split}");
    assert!(split["data"].get("screenshotId").is_none(), "composite=false 时不签顶层拼图");
    assert!(split["data"]["segments"][0]["screenshotId"].as_str().is_some_and(|s| !s.is_empty()), "{split}");
    assert!(split["data"]["segments"][1]["screenshotId"].as_str().is_some_and(|s| !s.is_empty()), "{split}");
}
