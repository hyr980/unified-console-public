//! tester2 增量验证：/api/media_call 新只读 op 的权限拒绝、参数校验与媒体契约样例。
//! 真实隔离 console-media 二进制 + 本进程假桌面 + 合成数据；无真实外发/投稿/点赞/唤醒。
//! 运行：`cargo test -p console-media --test tester2_e2e`。

use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TOKEN: &str = "tester2-media-internal-token-0123456789";
const DESKTOP_TOKEN: &str = "tester2-desktop-token-0123456789";
const ROSTER: &[&str] = &["alpha", "beta", "gamma", "delta"];

fn find_bytes(h: &[u8], n: &[u8]) -> Option<usize> {
    h.windows(n.len()).position(|w| w == n)
}

async fn serve_http<F>(f: F) -> u16
where
    F: Fn(&str, &str, &HashMap<String, String>, &[u8]) -> (u16, Value) + Send + Sync + 'static,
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
                        if let Some(pos) = find_bytes(&buf, b"\r\n\r\n") {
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
                let Some(pos) = find_bytes(&buf, b"\r\n\r\n") else { return };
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
                let (status, out) = f(&method, &path, &headers, &body);
                let bytes = out.to_string().into_bytes();
                let head = format!("HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len());
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&bytes).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    port
}

#[derive(Default)]
struct Sim {
    eval_calls: Mutex<Vec<String>>,
    upstream_deny: AtomicBool,
}

struct Harness {
    child: Child,
    base: String,
    sim: Arc<Sim>,
    client: reqwest::Client,
}

impl Drop for Harness {
    fn drop(&mut self) { let _ = self.child.kill(); let _ = self.child.wait(); }
}

impl Harness {
    fn intr(&self) -> Vec<(&'static str, String)> { vec![("x-console-internal", TOKEN.to_string())] }
    fn member(&self, id: &str) -> Vec<(&'static str, String)> {
        vec![("x-console-internal", TOKEN.to_string()), ("x-console-member", id.to_string())]
    }
    async fn post(&self, path: &str, hdr: &[(&str, String)], body: Value) -> (u16, Value) {
        let mut rb = self.client.post(format!("{}{}", self.base, path));
        for (k, v) in hdr { rb = rb.header(*k, v.as_str()); }
        let r = rb.json(&body).send().await.unwrap();
        let st = r.status().as_u16();
        (st, r.json::<Value>().await.unwrap_or(json!({"__nonjson": true})))
    }
    async fn call_as(&self, member: &str, body: Value) -> Value {
        self.post("/api/media_call", &self.member(member), body).await.1
    }
}

async fn setup() -> Harness {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let tmpdir = std::env::temp_dir().join(format!("uc-tester2-e2e-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&tmpdir);
    std::fs::create_dir_all(tmpdir.join("control")).unwrap();
    std::fs::write(tmpdir.join("control").join("internal.token"), TOKEN).unwrap();
    std::fs::create_dir_all(tmpdir.join("data").join("control")).unwrap();
    std::fs::write(tmpdir.join("data").join("control").join("internal.token"), TOKEN).unwrap();

    let sim = Arc::new(Sim::default());
    let s2 = sim.clone();
    let desktop_port = serve_http(move |_m, path, _h, body| {
        if path != "/cmd" { return (404, json!({"ok": false})); }
        let b: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        if b["token"].as_str() != Some(DESKTOP_TOKEN) { return (401, json!({"ok": false})); }
        let cmd = b["cmd"].as_str().unwrap_or("");
        let result: Value = if cmd == "instances" {
            json!({"ok": true, "data": {"bili": {"alive": true, "url": "http://127.0.0.1:18421/bili/", "zone": "public", "accountId": "10001"}}})
        } else if cmd == "eval" {
            s2.eval_calls.lock().unwrap().push(b["args"]["script"].as_str().unwrap_or("").to_string());
            let script = b["args"]["script"].as_str().unwrap_or("");
            let v = if script.contains("/x/web-interface/nav") {
                // account_identity 固定脚本：返回当前登录的稳定账号（与假桌面 instances 一致：10001）
                json!({"ok": true, "data": {"accountId": "10001", "name": "合成B站号", "avatar": ""}})
            } else if s2.upstream_deny.load(Ordering::SeqCst) {
                json!({"ok": false, "code": "upstream-code--412", "missing_reason": "合成上游风控拒绝"})
            } else {
                json!({"ok": true, "data": {"items": [{"bvid": "BV1xx411c7mD", "title": "合成主页作品"}]}})
            };
            json!({"ok": true, "data": {"result": serde_json::to_string(&v.to_string()).unwrap()}})
        } else {
            json!({"ok": false, "code": "unknown-cmd"})
        };
        (200, result)
    }).await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let exe = env!("CARGO_BIN_EXE_console-media");
    let child = Command::new(exe)
        .env("MEDIA_PORT", port.to_string())
        .env("MEDIA_DATA_DIR", tmpdir.join("data"))
        .env("CONSOLE_DATA_ROOT", &tmpdir)
        .env("MEDIA_P4_SYNTHETIC_QUERIES", "")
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
    let h = Harness { child, base, sim, client };
    let (st, v) = h.post("/api/desktop/register", &h.intr(), json!({"url": format!("http://127.0.0.1:{desktop_port}"), "token": DESKTOP_TOKEN})).await;
    assert_eq!(st, 200, "{v}");
    let (st, _) = h.post("/internal/heartbeat", &h.intr(), json!({"roster": ROSTER})).await;
    assert_eq!(st, 200);
    h
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn media_call_new_ops_permission_args_and_p4_gate_samples() {
    let h = setup().await;
    // 默认全 deny：合法参数下三个新 op 与 p4:messages_list 均 policy-deny，且不得发起上游 eval
    let valid = vec![
        ("user_videos", json!({"mid": "20002"})),
        ("comments_replies", json!({"bvid": "BV1xx411c7mD", "rootId": "90001"})),
        ("video_seek", json!({"bvid": "BV1xx411c7mD", "atSec": 37.0})),
        ("p4:messages_list", json!({})),
    ];
    for (op, args) in &valid {
        let v = h.call_as("alpha", json!({"platform": "bili", "op": op, "args": args})).await;
        assert!(v["code"] == "policy-deny" || v["code"] == "platform-disabled", "{op}: {v}");
    }
    assert!(h.sim.eval_calls.lock().unwrap().is_empty(), "默认拒绝不得发起上游 eval");

    // 授予 alpha public_browse + private_content + interact，beta 仅 public_browse
    let (st, cfg) = h.post("/api/config", &h.intr(), json!({"platforms": {"bili": {
        "enabled": true,
        "members": {
            "alpha": {"permissions": {"public_browse": "allow", "private_content": "allow", "interact": "allow"}},
            "beta": {"permissions": {"public_browse": "allow"}}
        }
    }}})).await;
    assert_eq!(st, 200, "{cfg}");
    // 本人账号 10001 经服务端核验绑定（假桌面当前登录 10001）；通用 /api/config 直接写 ownerUids 会被拒
    let (st, ob) = h.post("/api/owner/bind", &h.intr(), json!({"platform": "bili", "ownerUids": ["10001"]})).await;
    assert_eq!(st, 200, "{ob}");
    let (st, c) = h.post("/api/instance/confirm_account", &h.intr(), json!({"platform": "bili"})).await;
    assert_eq!(st, 200, "{c}");
    assert_eq!(c["ok"], true, "{c}");

    // 参数白名单校验：非法 mid / 缺 rootId / 非法 atSec / 缺 bvid
    for bad in [
        json!({"platform": "bili", "op": "user_videos", "args": {"mid": "abc;alert(1)"}}),
        json!({"platform": "bili", "op": "comments_replies", "args": {"bvid": "BV1xx411c7mD"}}),
        json!({"platform": "bili", "op": "video_seek", "args": {"bvid": "BV1xx411c7mD", "atSec": -1}}),
        json!({"platform": "bili", "op": "video_seek", "args": {"atSec": 37.0}}),
    ] {
        let v = h.call_as("alpha", bad.clone()).await;
        assert_eq!(v["code"], "bad-args", "{bad}: {v}");
    }
    // beta 无 interact → video_seek policy-deny；无 private_content → p4:messages_list policy-deny
    let v = h.call_as("beta", json!({"platform": "bili", "op": "video_seek", "args": {"bvid": "BV1xx411c7mD", "atSec": 37.0}})).await;
    assert_eq!(v["code"], "policy-deny", "{v}");
    let v = h.call_as("beta", json!({"platform": "bili", "op": "p4:messages_list", "args": {}})).await;
    assert_eq!(v["code"], "policy-deny", "{v}");
    let v = h.call_as("beta", json!({"platform": "bili", "op": "p4:group_list", "args": {}})).await;
    assert_eq!(v["code"], "policy-deny", "{v}");

    // alpha 有 private_content 但 P4 默认未验证 → capability-unverified，不发起上游 eval
    let before = h.sim.eval_calls.lock().unwrap().len();
    for (op, args) in [
        ("p4:messages_list", json!({})),
        ("p4:group_list", json!({})),
        ("p4:danmaku", json!({"cid": "12345"})),
    ] {
        let v = h.call_as("alpha", json!({"platform": "bili", "op": op, "args": args})).await;
        assert_eq!(v["code"], "capability-unverified", "{op}: {v}");
        assert_eq!(v["verification"], "unverified", "{op}: {v}");
    }
    assert_eq!(h.sim.eval_calls.lock().unwrap().len(), before, "P4 未验证不得发起上游 eval");

    // user_videos / comments_replies 走只读闸门并命中合成上游；上游风控拒绝时如实失败
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "user_videos", "args": {"mid": "20002"}})).await;
    assert_eq!(v["ok"], true, "{v}");
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "comments_replies", "args": {"bvid": "BV1xx411c7mD", "rootId": "90001"}})).await;
    assert_eq!(v["ok"], true, "{v}");
    h.sim.upstream_deny.store(true, Ordering::SeqCst);
    let v = h.call_as("alpha", json!({"platform": "bili", "op": "user_videos", "args": {"mid": "20002"}})).await;
    assert_eq!(v["ok"], false, "{v}");
    assert!(v["code"].as_str().unwrap().starts_with("upstream-code"), "{v}");
    h.sim.upstream_deny.store(false, Ordering::SeqCst);

    // send_message / publish 不在 MCP media_call 枚举内；按 MCP 契约仅列出 13 个只读/受控 op
    for op in ["send_message", "publish"] {
        let v = h.call_as("alpha", json!({"platform": "bili", "op": op, "args": {}})).await;
        assert_eq!(v["code"], "unsupported-op", "{op}: {v}");
    }
}
