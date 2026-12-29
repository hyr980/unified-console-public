//! 入站采集 / 回执对账 / 投稿审核回读 的专用隔离回归（#2075）。
//! 真实 console-media 二进制（仅监听 127.0.0.1 随机端口）+ 本进程假桌面 + 合成数据；不触网、不调真实唤醒、不动正式实例。
//! 覆盖：
//!   1) 默认关闭：不设 MEDIA_INBOUND_SYNTHETIC 时 /api/inbound/poll、/api/inbound/receipts、review-readback 一律 503 inbound-disabled
//!      且 /api/inbound/synthetic/feed 被拒（403 synthetic-only）。
//!   2) 合成模式：采集私信/评论/群聊 → 稳定 ID 去重（重复轮询、重启后仍去重）→ 收件到 P2 → 值班路由 → 可替换合成投递器（不调真实 deliver）。
//!   3) 手机已回：via_phone 取消待发任务；普通自发消息不取消。
//!   4) 回复与回执：prepare/complete 后，delivered 必须有平台观察证据（伪造被拒且不改状态）；unknown/failed 如实落状态；发送超时到点转 unknown（绝不重发），迟到的平台证据可改 replied。
//!   5) 投稿审核回读：只认采集到的平台观察（任务 ID + 标题一致）；推进阶段但不置 published=true；标题不一致/无观察被拒。
//!   6) 响应不泄露原始正文与昵称。

use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TOKEN: &str = "inbound-e2e-internal-token-0123456789";
const DESKTOP_TOKEN: &str = "inbound-e2e-desktop-token-0123456789";
const ROSTER: &[&str] = &["alpha", "beta"];
static SEQ: AtomicU64 = AtomicU64::new(0);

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
                for l in lines { if let Some((k, v)) = l.split_once(':') { headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string()); } }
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

fn json_resp(v: Value) -> (u16, String, Vec<u8>) { (200, "application/json".into(), v.to_string().into_bytes()) }

#[derive(Default)]
struct DesktopSim {
    /// 假桌面收到的 eval 脚本（验证真实模式只执行固定只读采集脚本）
    eval_scripts: Mutex<Vec<String>>,
    /// 真实模式入口：假桌面返回的采集结果（合成记录，仅测试用）
    real_collect: Mutex<Option<Value>>,
    /// 真实模式入口：假桌面返回的审核回读结果
    real_reviews: Mutex<Option<Value>>,
    /// 真实模式入口：是否让 eval 失败
    eval_fail: Mutex<Option<(String, String)>>,
    /// 假桌面当前登录账号（bili），默认 10001；可切换模拟换号。
    current_account: Mutex<String>,
}

impl DesktopSim {
    fn new() -> Self { Self { current_account: Mutex::new("10001".into()), ..Default::default() } }
    fn account(&self) -> String { self.current_account.lock().unwrap().clone() }
}

struct Harness {
    child: Child,
    base: String,
    client: reqwest::Client,
    data_root: std::path::PathBuf,
    desktop: Arc<DesktopSim>,
    desktop_port: u16,
    env: Vec<(&'static str, String)>,
}

impl Drop for Harness {
    fn drop(&mut self) { let _ = self.child.kill(); let _ = self.child.wait(); }
}

impl Harness {
    fn intr(&self) -> Vec<(&'static str, String)> { vec![("x-console-internal", TOKEN.to_string())] }
    fn member(&self, id: &str) -> Vec<(&'static str, String)> { vec![("x-console-internal", TOKEN.to_string()), ("x-console-member", id.to_string())] }
    async fn post(&self, path: &str, hdr: &[(&str, String)], body: Value) -> (u16, Value) {
        let mut rb = self.client.post(format!("{}{}", self.base, path));
        for (k, v) in hdr { rb = rb.header(*k, v.as_str()); }
        let r = rb.json(&body).send().await.unwrap();
        let st = r.status().as_u16();
        (st, r.json::<Value>().await.unwrap_or(json!({"__nonjson": true})))
    }
    fn set_account(&self, acc: &str) { *self.desktop.current_account.lock().unwrap() = acc.to_string(); }
    fn account(&self) -> String { self.desktop.account() }
    async fn get(&self, path: &str, hdr: &[(&str, String)]) -> (u16, Value) {
        let mut rb = self.client.get(format!("{}{}", self.base, path));
        for (k, v) in hdr { rb = rb.header(*k, v.as_str()); }
        let r = rb.send().await.unwrap();
        let st = r.status().as_u16();
        (st, r.json::<Value>().await.unwrap_or(json!({"__nonjson": true})))
    }
}

async fn spawn(env: &[(&'static str, String)], data_root: &std::path::Path, desktop_port: u16, desktop: Arc<DesktopSim>) -> Harness {
    let port = { let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap(); l.local_addr().unwrap().port() };
    let exe = env!("CARGO_BIN_EXE_console-media");
    let mut cmd = Command::new(exe);
    cmd.env("MEDIA_PORT", port.to_string())
        .env("MEDIA_DATA_DIR", data_root.join("data"))
        .env("CONSOLE_DATA_ROOT", data_root)
        .env("MEDIA_P4_SYNTHETIC_QUERIES", "")
        .env_remove("MEDIA_INBOUND_SYNTHETIC")
        .env_remove("MEDIA_INBOUND_REAL")
        .env_remove("MEDIA_INBOUND_SEND_TIMEOUT_MS")
        .env_remove("MEDIA_INBOUND_POLL_MS");
    for (k, v) in env { cmd.env(k, v); }
    let child = cmd.stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();
    let mut up = false;
    for _ in 0..100 {
        if let Ok(r) = client.get(format!("{base}/health")).send().await { if r.status().is_success() { up = true; break; } }
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
    }
    assert!(up, "console-media 没起来 {base}");
    let h = Harness { child, base, client, data_root: data_root.to_path_buf(), desktop: desktop.clone(), desktop_port, env: env.to_vec() };
    let (st, v) = h.post("/api/desktop/register", &h.intr(), json!({"url": format!("http://127.0.0.1:{desktop_port}"), "token": DESKTOP_TOKEN})).await;
    assert_eq!(st, 200, "{v}");
    let (st, _) = h.post("/internal/heartbeat", &h.intr(), json!({"roster": ROSTER})).await;
    assert_eq!(st, 200);
    h
}

async fn setup(env: &[(&'static str, String)]) -> Harness {
    let tmp = std::env::temp_dir().join(format!("uc-inbound-e2e-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("control")).unwrap();
    std::fs::write(tmp.join("control").join("internal.token"), TOKEN).unwrap();
    std::fs::create_dir_all(tmp.join("data").join("control")).unwrap();
    std::fs::write(tmp.join("data").join("control").join("internal.token"), TOKEN).unwrap();
    let sim = Arc::new(DesktopSim::new());
    let s2 = sim.clone();
    let desktop_port = serve_http(move |_m, path, _h, body| {
        if path != "/cmd" { return (404, "application/json".into(), b"{}".to_vec()); }
        let b: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        if b["token"].as_str() != Some(DESKTOP_TOKEN) { return (401, "application/json".into(), b"{}".to_vec()); }
        let cmd = b["cmd"].as_str().unwrap_or("");
        match cmd {
            "instances" => json_resp(json!({"ok": true, "data": {
                "bili": {"alive": true, "url": "http://127.0.0.1:18421/bili/", "zone": "public", "accountId": s2.account()},
                "douyin": {"alive": false, "url": "http://127.0.0.1:18421/douyin/", "zone": "public", "accountId": ""}
            }})),
            "eval" => {
                let script = b["args"]["script"].as_str().unwrap_or("").to_string();
                s2.eval_scripts.lock().unwrap().push(script.clone());
                if let Some((code, msg)) = s2.eval_fail.lock().unwrap().clone() {
                    return json_resp(json!({"ok": false, "code": code, "error": msg}));
                }
                let inner: Value = if script.contains("uc-inbound-collect-v1") && script.contains(",\"reviews\",\"creator\",null)") {
                    // 审核回读脚本（脚本尾参：platform,"reviews","creator",null）
                    s2.real_reviews.lock().unwrap().clone().unwrap_or_else(|| json!({"ok": true, "data": {"records": []}}))
                } else if script.contains("uc-inbound-collect-v1") && script.contains(",\"messages\",") {
                    s2.real_collect.lock().unwrap().clone().unwrap_or_else(|| json!({"ok": true, "data": {"records": []}}))
                } else if script.contains("/x/web-interface/nav") {
                    json!({"ok": true, "data": {"accountId": s2.account(), "name": "合成B站号", "avatar": ""}})
                } else if script.contains("const dispatched =") {
                    json!({"ok": true, "data": {"source": "page-dom", "receipt": "unknown", "unverified": true}})
                } else {
                    json!({"ok": false, "code": "adapter-exception", "missing_reason": "unknown script"})
                };
                let encoded = serde_json::to_string(&inner.to_string()).unwrap();
                json_resp(json!({"ok": true, "data": {"result": encoded}}))
            }
            "page_action" | "snapshot" => json_resp(json!({"ok": true, "data": {"ok": true, "nodes": []}})),
            _ => json_resp(json!({"ok": false, "code": "unknown-cmd", "error": cmd})),
        }
    }).await;
    let h = spawn(env, &tmp, desktop_port, sim).await;
    let _ = &h.desktop;
    h
}

async fn restart(h: Harness) -> Harness {
    let mut old = h;
    let _ = old.child.kill();
    let _ = old.child.wait();
    let data_root = old.data_root.clone();
    let env = old.env.clone();
    let dp = old.desktop_port;
    let sim = old.desktop.clone();
    drop(old);
    spawn(&env, &data_root, dp, sim).await
}

async fn configure_bili(h: &Harness) {
    // 启用 bili + alpha 值班 + 白名单 wl（notify/reply 允许，额度放宽）+ 群 g1 监听；经 owner/bind 核验绑定 10001。
    let (st, cfg) = h.post("/api/config", &h.intr(), json!({"platforms": {"bili": {
        "enabled": true, "dutyMember": "alpha",
        "members": {"alpha": {"permissions": {"public_browse": "allow", "send_message": "allow", "private_content": "allow"}}}
    }}})).await;
    assert_eq!(st, 200, "{cfg}");
    let (st, ob) = h.post("/api/owner/bind", &h.intr(), json!({"platform": "bili", "ownerUids": ["10001"]})).await;
    assert_eq!(st, 200, "{ob}");
    let (_, c) = h.post("/api/instance/confirm_account", &h.intr(), json!({"platform": "bili"})).await;
    assert_eq!(c["ok"], true, "{c}");
    let (st, pc) = h.post("/api/p2/config", &h.intr(), json!({"platform": "bili", "patch": {
        "watch": {"dm": true, "comments": true},
        "whitelist": {"wl": {"notify": true, "reply": true}},
        "replyLimits": {"perContactMax": 5, "windowSec": 3600, "cooldownSec": 0},
        "groups": {"g1": {"enabled": true, "wake": true, "holdMinutes": 5}},
        "commentRules": {"maxPerDay": 20, "perAuthorMaxRounds": 5, "cooldownSec": 0}
    }})).await;
    assert_eq!(st, 200, "{pc}");
}

fn dm_record(conv: &str, mid: &str, sender: &str, text: &str, ts: i64) -> Value {
    json!({"record": "dm", "conversation_id": conv, "message_id": mid, "sender_id": sender, "sender_name": "合成昵称", "text": text, "ts_ms": ts})
}

fn now_ms() -> i64 { chrono::Utc::now().timestamp_millis() }

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inbound_is_disabled_by_default_and_real_mode_is_gated() {
    let h = setup(&[]).await;
    configure_bili(&h).await;
    let (st, v) = h.get("/api/inbound/status", &h.intr()).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["mode"], "disabled");
    assert_eq!(v["listening"], false);
    for (path, body) in [
        ("/api/inbound/poll", json!({"platform": "bili"})),
        ("/api/inbound/receipts", json!({"platform": "bili", "taskId": "p2-bili-10001-1", "kind": "unknown"})),
        ("/api/creation/tasks/ct-bili-1/review-readback", json!({"platform": "bili"})),
    ] {
        let (st, v) = h.post(path, &h.intr(), body).await;
        assert_eq!(st, 503, "{path} 默认必须关闭：{v}");
        assert_eq!(v["code"], "inbound-disabled", "{path}: {v}");
    }
    let (st, v) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [dm_record("c1", "m1", "wl", "hi", now_ms())]})).await;
    assert_eq!(st, 403, "默认关闭时不能注入合成源：{v}");
    assert_eq!(v["code"], "synthetic-only");
    // 触发真实模式才会调 eval：默认关闭期间桌面端不应收到任何入站采集脚本
    assert!(h.desktop.eval_scripts.lock().unwrap().iter().all(|s| !s.contains("uc-inbound-collect-v1")), "默认关闭不得发起入站采集 eval");
    // 不带内部凭条一律 401
    let (st, _) = h.post("/api/inbound/poll", &[], json!({"platform": "bili"})).await;
    assert_eq!(st, 401);
    drop(h);

    // 真实入口（MEDIA_INBOUND_REAL=1）：仅执行固定只读采集脚本，经假桌面 eval 读合成结果；不触网、不调真实唤醒。
    let h = setup(&[("MEDIA_INBOUND_REAL", "1".into())]).await;
    configure_bili(&h).await;
    let (st, v) = h.get("/api/inbound/status", &h.intr()).await;
    assert_eq!(v["mode"], "real", "{v}");
    assert_eq!(v["listening"], true);
    // 未提供平台页面数据（合成桩返回空 records）→ 不报错、无任务，但确实执行了固定只读脚本
    let (st, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["ok"], true);
    assert_eq!(v["mode"], "real");
    assert_eq!(v["delivered"], Value::Null, "sanity");
    let scripts = h.desktop.eval_scripts.lock().unwrap().clone();
    assert!(scripts.iter().any(|s| s.contains("uc-inbound-collect-v1") && s.contains("scope === 'messages'")), "真实模式应执行固定采集脚本：{scripts:?}");
    // The released Bilibili collector includes exactly two read-only official GET endpoints.
    // Keep the write/network guard precise instead of forbidding even these authorized reads.
    for script in scripts.iter().filter(|s|s.contains("uc-inbound-collect-v1")) {
        assert!(script.contains("document.querySelectorAll") && !script.contains("submit(")
            && !script.contains("requestSubmit") && !script.contains("click(")
            && !script.contains("dispatchEvent(") && !script.contains("XMLHttpRequest")
            && !script.contains("sendBeacon("));
        let allowed = [
            "fetch('https://api.vc.bilibili.com/session_svr/v1/session_svr/get_sessions?session_type=1&group_fold=0&unfollow_fold=0&sort_rule=2&size=20&build=0&mobi_app=web', { credentials: 'include' })",
            "fetch('https://api.bilibili.com/x/msgfeed/reply?build=0&mobi_app=web', { credentials: 'include' })",
        ];
        assert_eq!(script.matches("fetch(").count(),allowed.len(),"unexpected network call");
        for call in allowed {assert!(script.contains(call),"unexpected collector request shape");}
    }
    // 真实模式下不得注入合成记录（合成源是测试专用）
    let (st, v) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": []})).await;
    assert_eq!(st, 403, "{v}");
    // 上一轮空 records 的首次轮询已经为该账号建立了基线；本轮真实收到合成页面记录 rm1 → 正常建任务。
    // 真实模式未接真实唤醒投递：如实记 queued / 未投递（不假装已送达、不调真实 deliver）。
    *h.desktop.real_collect.lock().unwrap() = Some(json!({"ok": true, "data": {"records": [
        {"record": "dm", "conversation_id": "c-real-1", "message_id": "rm1", "sender_id": "wl", "text": "合成来信", "ts_ms": now_ms()}
    ]}}));
    let (st, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["report"]["baseline"], false, "基线已在首次空轮询建立：{v}");
    let created = v["report"]["created"].as_array().unwrap();
    assert_eq!(created.len(), 1, "真实入口采集→P2 应建任务：{v}");
    assert_eq!(v["deliveries"][0]["outcome"], "queued", "真实模式未接真实唤醒投递，不得假装已送达：{v}");
    assert_eq!(v["deliveries"][0]["delivered"], false, "{v}");
    assert_eq!(v["deliveries"][0]["code"], "real-wake-disabled-by-default", "{v}");
    let task = v["tasks"].as_array().unwrap().iter().find(|t| t["id"] == created[0]).cloned().unwrap();
    assert_eq!(task["state"], "queued", "未投递 → 仍为 queued（不显示已唤醒）：{task}");
    assert_eq!(task["wakeCount"], 0);
    assert_eq!(task["target"], Value::Null, "未投递不应显示已分派目标：{task}");
    // 真实页面来源任务：P2 原始任务 JSON 的 source 必须是 real-page-dom（assigned.rs 只对真实来源放行真实回复）
    let (_, raw_tasks) = h.get("/api/p2/tasks?platform=bili&status=open", &h.intr()).await;
    let raw_real = raw_tasks["tasks"].as_array().unwrap().iter().find(|t| t["id"] == created[0]).cloned().unwrap();
    assert_eq!(raw_real["source"], "real-page-dom", "真实入口采集的任务 source 应为 real-page-dom：{raw_real}");
    drop(h);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn synthetic_collect_dedup_phone_reply_and_router() {
    let h = setup(&[("MEDIA_INBOUND_SYNTHETIC", "1".into())]).await;
    configure_bili(&h).await;
    let (st, v) = h.get("/api/inbound/status", &h.intr()).await;
    assert_eq!(v["mode"], "synthetic", "{v}");
    assert_eq!(v["synthetic"], true);
    let t0 = now_ms();
    // 1) 首轮 = 基线：历史私信只记已见，不建任务（不集中唤醒历史未读）
    let (st, v) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [
        dm_record("c1", "m0", "wl", "历史未读一", t0 - 5000),
        {"record": "comment", "work_id": "BV1xx411c7mD", "comment_id": "cm0", "author_id": "u2", "author_name": "合成", "text": "历史评论", "ts_ms": t0 - 4000},
    ]})).await;
    assert_eq!(st, 200, "{v}");
    let (st, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["report"]["baseline"], true, "首轮应为基线：{v}");
    assert!(v["report"]["created"].as_array().unwrap().is_empty(), "基线不建任务：{v}");
    assert_eq!(v["collected"]["records"], 2, "{v}");

    // 2) 正常轮询：新私信 → 建任务 + 值班路由到 alpha + 合成投递器到达；评论 → 独立任务；群聊未明确 @ 不唤醒
    let (st, v) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [
        dm_record("c1", "m1", "wl", "问一下进度", t0 + 1000),
        {"record": "comment", "work_id": "BV1xx411c7mD", "comment_id": "cm1", "author_id": "u2", "author_name": "合成", "text": "来评", "ts_ms": t0 + 1500},
        {"record": "group", "group_id": "g1", "message_id": "gm1", "sender_id": "u1", "sender_name": "甲", "text": "@全体成员 hi", "ts_ms": t0 + 2000, "mentions_account": false},
    ]})).await;
    assert_eq!(st, 200, "{v}");
    let (st, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["report"]["baseline"], false);
    let created: Vec<String> = v["report"]["created"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
    assert_eq!(created.len(), 2, "私信 + 评论各建一个任务；未明确 @ 的群消息不建：{v}");
    let tasks = v["tasks"].as_array().unwrap().clone();
    let dm_task = tasks.iter().find(|t| t["kind"] == "dm").cloned().expect("dm task");
    assert_eq!(dm_task["target"], "alpha", "{dm_task}");
    assert_eq!(dm_task["state"], "woken", "{dm_task}");
    assert_eq!(dm_task["wakeDelivery"], "delivered", "合成投递器默认 accept：{dm_task}");
    assert_eq!(dm_task.get("taskSource").map(|v| v.as_str()), Some(Some("synthetic-source")), "合成来源任务应标 synthetic-source（供 assigned.rs 来源门禁）：{dm_task}");
    // P2 任务原始 JSON 的 source 字段（assigned.rs 读它判定是否允许真实回复）：合成来源必须是 synthetic-source
    let (_, raw_tasks) = h.get("/api/p2/tasks?platform=bili&status=open", &h.intr()).await;
    let raw_dm = raw_tasks["tasks"].as_array().unwrap().iter().find(|t| t["id"] == dm_task["id"]).cloned().unwrap();
    assert_eq!(raw_dm["source"], "synthetic-source", "P2Task.source 合成来源：{raw_dm}");
    let cm_task = tasks.iter().find(|t| t["kind"] == "comment").cloned().expect("comment task");
    assert_eq!(cm_task["target"], "alpha", "{cm_task}");
    assert_eq!(v["deliveries"].as_array().unwrap().len(), 2, "{v}");
    assert!(v["deliveries"].as_array().unwrap().iter().all(|d| d["synthetic"] == true && d["delivered"] == true), "合成投递器：{v}");
    // 响应体不得包含原始正文/昵称
    let s = v.to_string();
    assert!(!s.contains("问一下进度") && !s.contains("合成昵称") && !s.contains("来评"), "poll 响应不得泄露原文/昵称：{s}");

    // 3) 重复轮询同一条（模拟平台重复返回）：按稳定 ID 去重，不重复建任务
    let (st, v) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [
        dm_record("c1", "m1", "wl", "问一下进度", t0 + 1000),
        {"record": "comment", "work_id": "BV1xx411c7mD", "comment_id": "cm1", "author_id": "u2", "author_name": "合成", "text": "来评", "ts_ms": t0 + 1500},
    ]})).await;
    assert_eq!(st, 200, "{v}");
    let (st, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(st, 200, "{v}");
    assert!(v["report"]["created"].as_array().unwrap().is_empty(), "重复记录不得重复建任务：{v}");
    assert!(v["report"]["ignored"].as_array().unwrap().iter().all(|i| i["reason"] == "duplicate"), "{v}");
    assert_eq!(v["collected"]["events"], 2, "{v}");

    // 4) 群聊：明确 @ 本账号才唤醒；同发言人保持窗口内免 @（合并/续期），换号/确认变化清空（已验证于既有测试，这里只验证采集链路）
    let (st, v) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [
        {"record": "group", "group_id": "g1", "message_id": "gm2", "sender_id": "u1", "sender_name": "甲", "text": "@本账号 看下", "ts_ms": t0 + 3000, "mentions_account": true},
    ]})).await;
    assert_eq!(st, 200, "{v}");
    let (st, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(st, 200, "{v}");
    let gt = v["tasks"].as_array().unwrap().iter().find(|t| t["kind"] == "group").cloned().expect("群明确 @ 应建任务");
    assert_eq!(gt["target"], "alpha", "{gt}");
    assert_eq!(v["collected"]["records"], 1);

    // 5) 采集脚本返回非法记录（坏稳定 ID / 无效时间）→ 被拒并计入 rejected，不建任务
    let (st, v) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [
        dm_record("c 1", "m-bad", "wl", "坏会话 ID", t0 + 4000),
        dm_record("c1", "m-bad-ts", "wl", "时间戳在未来太远", t0 + 86_400_000),
    ]})).await;
    assert_eq!(st, 200, "{v}");
    let (st, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["collected"]["events"], 0, "坏记录不得进 P2：{v}");
    assert_eq!(v["collected"]["rejected"], 2, "{v}");
    let rejected = v["rejected"].as_array().unwrap();
    assert!(rejected.iter().all(|r| r["code"] == "invalid-stable-id" || r["code"] == "invalid-timestamp"), "{rejected:?}");
    assert!(!v.to_string().contains("坏会话 ID"), "拒绝信息不得回显正文");

    // 6) 合成投递器可替换为失败：如实记 failed、任务退回 queued（不显示已唤醒）；用新会话 c2 避免并入前一条打开的合并窗口
    let (st, v) = h.post("/api/inbound/synthetic/sink", &h.intr(), json!({"mode": "fail", "code": "synthetic-wake-failed"})).await;
    assert_eq!(st, 200, "{v}");
    let (st, v) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [
        dm_record("c2", "m2", "wl", "第二条私信", t0 + 5000),
    ]})).await;
    assert_eq!(st, 200, "{v}");
    let (st, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["deliveries"][0]["outcome"], "failed", "{v}");
    assert_eq!(v["deliveries"][0]["delivered"], false, "{v}");
    let t = v["tasks"].as_array().unwrap().iter().find(|t| t["kind"] == "dm" && t["state"] == "queued").cloned().expect("投递失败应退回 queued");
    assert_eq!(t["wakeCount"], 0, "未送达不得显示已唤醒：{t}");
    assert!(t["notice"].as_str().unwrap_or("").contains("wake-failed:synthetic-wake-failed"), "{t}");

    // 7) 重启同一 data_root：去重状态持久化（同一条再 poll 仍是 duplicate）；synthetic 模式由环境变量继续。
    // 注意：authz 授权状态是进程内内存态，重启后需重新确认账号（与现有 /api/instance/confirm_account 契约一致；首次确认不算换号）。
    let h = restart(h).await;
    let (_, c) = h.post("/api/instance/confirm_account", &h.intr(), json!({"platform": "bili"})).await;
    assert_eq!(c["ok"], true, "重启后需重新确认当前账号：{c}");
    let (st, v) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [
        dm_record("c1", "m1", "wl", "问一下进度", t0 + 1000),
    ]})).await;
    assert_eq!(st, 200, "{v}");
    let (st, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(st, 200, "{v}");
    assert!(v["report"]["created"].as_array().unwrap().is_empty(), "重启后仍应按稳定 ID 去重：{v}");
    drop(h);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn synthetic_phone_reply_cancels_pending_and_receipts_need_platform_evidence() {
    let h = setup(&[("MEDIA_INBOUND_SYNTHETIC", "1".into()), ("MEDIA_INBOUND_SEND_TIMEOUT_MS", "400".into())]).await;
    configure_bili(&h).await;
    let t0 = now_ms();
    // 基线
    let (st, _) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [dm_record("c1", "m0", "wl", "旧事", t0 - 3000)]})).await;
    assert_eq!(st, 200);
    let (_, _) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    // 新来信 → 建任务
    let (st, _) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [dm_record("c1", "m1", "wl", "需要回复", t0 + 1000)]})).await;
    assert_eq!(st, 200);
    let (_, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    let tid = v["report"]["created"][0].as_str().unwrap().to_string();
    // 认领 → 预检进入 sending
    let (_, x) = h.post("/api/p2/claim", &h.member("alpha"), json!({"platform": "bili", "taskId": tid})).await;
    assert_eq!(x["ok"], true, "{x}");
    let (_, x) = h.post("/api/p2/prepare_reply", &h.member("alpha"), json!({"platform": "bili", "taskId": tid})).await;
    assert_eq!(x["ok"], true, "预检应通过（白名单回复允许、额度放宽）：{x}");

    // 回执：伪造 delivered（没有平台观察证据）→ 拒绝，任务保持 sending
    let (st, v) = h.post("/api/inbound/receipts", &h.intr(), json!({"platform": "bili", "taskId": tid, "kind": "delivered", "messageId": "forged-out-1"})).await;
    assert_eq!(st, 409, "无平台证据的 delivered 必须拒绝：{v}");
    assert_eq!(v["code"], "receipt-evidence-missing", "{v}");
    let (_, tk) = h.get("/api/p2/tasks?platform=bili&status=sending", &h.intr()).await;
    assert!(tk["tasks"].as_array().unwrap().iter().any(|t| t["id"] == tid.as_str()), "被拒后任务应仍在 sending：{tk}");

    // 未知回执（如网络超时）：如实置 unknown，不自动重发
    let (st, v) = h.post("/api/inbound/receipts", &h.intr(), json!({"platform": "bili", "taskId": tid, "kind": "unknown", "detail": "timeout"})).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["task"]["state"], "unknown", "{v}");
    assert!(v["task"]["notice"].as_str().unwrap_or("").contains("send-result-unknown"), "{v}");
    // 再次上报 unknown 幂等
    let (st, v) = h.post("/api/inbound/receipts", &h.intr(), json!({"platform": "bili", "taskId": tid, "kind": "unknown", "detail": "timeout"})).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["idempotent"], true, "{v}");
    // 向 unknown 任务自报 delivered（仍无证据）→ 仍拒绝，不能靠请求体洗白
    let (st, v) = h.post("/api/inbound/receipts", &h.intr(), json!({"platform": "bili", "taskId": tid, "kind": "delivered", "messageId": "forged-out-2"})).await;
    assert_eq!(st, 409, "{v}");
    assert_eq!(v["code"], "receipt-evidence-missing");

    // 平台侧真的观察到了本账号在该会话发出的同一消息（合成源里 from_self + message_id）→ 轮询采集后才有证据
    let (st, _) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [
        {"record": "dm", "conversation_id": "c1", "message_id": "out-real-1", "sender_id": "", "text": "我是alpha：已回复", "ts_ms": now_ms(), "from_self": true, "via_phone": false}
    ]})).await;
    assert_eq!(st, 200);
    let (_, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(v["collected"]["selfObserved"], 1, "自发消息应记为观察证据：{v}");
    assert!(v["report"]["created"].as_array().unwrap().is_empty(), "自发消息绝不作为新来信建任务：{v}");
    // 其他任务 ID / 其他会话的伪造仍然被拒
    let (st, v) = h.post("/api/inbound/receipts", &h.intr(), json!({"platform": "bili", "taskId": tid, "kind": "delivered", "messageId": "out-real-2"})).await;
    assert_eq!(st, 409, "证据的消息 ID 不同不得通过：{v}");
    // 迟到的平台证据：把因超时/未知而 unknown 的任务改回 replied（仅平台观察可）
    let (st, v) = h.post("/api/inbound/receipts", &h.intr(), json!({"platform": "bili", "taskId": tid, "kind": "delivered", "messageId": "out-real-1"})).await;
    assert_eq!(st, 200, "平台观察证据存在时应接受迟到送达：{v}");
    assert_eq!(v["kind"], "delivered", "{v}");
    assert_eq!(v["evidence"], "inbound-observation", "{v}");
    assert_eq!(v["task"]["state"], "replied", "{v}");
    assert_eq!(v["task"]["sentMessageId"], "out-real-1", "{v}");
    assert_eq!(v["task"]["notice"], "late-delivery-confirmed", "{v}");
    // 已 replied 的任务再次上报（无论 delivered 与否）都不能改写
    let (st, v) = h.post("/api/inbound/receipts", &h.intr(), json!({"platform": "bili", "taskId": tid, "kind": "delivered", "messageId": "out-real-1"})).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["ok"], false, "已结束任务不能再被回执改写：{v}");
    assert_eq!(v["code"], "not-awaiting-receipt", "{v}");

    // 手机已回：先来一条新私信建一个未结束任务（并入/新建均可），随后手机端自发消息（via_phone）取消该会话未结束任务。
    // 注意：m1 用的是 t0+1000（t0 为测试开始时刻），新来信时间必须晚于它，否则被 P2 判为乱序正确忽略。
    let t_new = now_ms() + 3000;
    let (st, _) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [dm_record("c1", "m2", "wl", "再问一个", t_new)]})).await;
    assert_eq!(st, 200);
    let (_, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert!(v["report"]["tasksTouched"].as_array().map(|a| !a.is_empty()).unwrap_or(false), "新来信应命中/新建会话任务：{v}");
    let (_, open_before) = h.get("/api/p2/tasks?platform=bili&status=open", &h.intr()).await;
    assert!(open_before["tasks"].as_array().unwrap().iter().any(|t| t["kind"] == "dm" && t["conversationId"] == "c1"), "c1 会话应有未结束任务：{open_before}");
    let (st, _) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [
        {"record": "dm", "conversation_id": "c1", "message_id": "phone-1", "sender_id": "", "text": "我在手机上回了", "ts_ms": t_new + 1000, "from_self": true, "via_phone": true}
    ]})).await;
    assert_eq!(st, 200);
    let (_, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(v["collected"]["selfObserved"], 1, "{v}");
    let (_, tk) = h.get("/api/p2/tasks?platform=bili&status=cancelled", &h.intr()).await;
    assert!(tk["tasks"].as_array().unwrap().iter().any(|t| t["kind"] == "dm" && t["notice"] == "phone-replied"), "手机已回应取消该会话未结束任务：{tk}");
    let (_, open_after) = h.get("/api/p2/tasks?platform=bili&status=open", &h.intr()).await;
    assert!(!open_after["tasks"].as_array().unwrap().iter().any(|t| t["kind"] == "dm" && t["conversationId"] == "c1"), "取消后该会话不应再有未结束任务：{open_after}");

    // 回执接口的校验：坏参数、未确认/跨平台账号、任务不存在
    // 未确认账号的平台（douyin 假桌面未登录）：先按账号门禁拒绝（不能把回执归到未确认账号）
    let (st, v) = h.post("/api/inbound/receipts", &h.intr(), json!({"platform": "douyin", "taskId": tid, "kind": "unknown"})).await;
    assert_eq!(st, 409, "未确认账号的平台不得登记回执：{v}");
    assert_eq!(v["code"], "account-unconfirmed", "{v}");
    // 已确认平台的未知任务 → 404 task-unknown
    let (st, v) = h.post("/api/inbound/receipts", &h.intr(), json!({"platform": "bili", "taskId": "p2-bili-10001-999", "kind": "unknown"})).await;
    assert_eq!(st, 404, "不存在的任务应 404：{v}");
    assert_eq!(v["code"], "task-unknown", "{v}");
    let (st, v) = h.post("/api/inbound/receipts", &h.intr(), json!({"platform": "bili", "taskId": tid, "kind": "bogus"})).await;
    assert_eq!(st, 400, "{v}");
    let (st, v) = h.post("/api/inbound/receipts", &h.intr(), json!({"platform": "bili", "taskId": tid, "kind": "delivered"})).await;
    assert_eq!(st, 200, "已结束任务先按状态拒绝（不泄露参数校验顺序）：{v}");
    assert_eq!(v["code"], "not-awaiting-receipt", "{v}");
    // 新建一个等待回执的任务（sending）来验证缺 messageId 的参数校验
    let t_new2 = now_ms() + 8000;
    let (st, _) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [dm_record("c9", "m9", "wl", "新会话要回复", t_new2)]})).await;
    assert_eq!(st, 200);
    let (_, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    let tid3 = v["report"]["created"].as_array().and_then(|a| a.first()).and_then(|x| x.as_str()).map(String::from).expect("新会话应建任务");
    let (_, x) = h.post("/api/p2/claim", &h.member("alpha"), json!({"platform": "bili", "taskId": tid3})).await;
    assert_eq!(x["ok"], true, "{x}");
    let (_, x) = h.post("/api/p2/prepare_reply", &h.member("alpha"), json!({"platform": "bili", "taskId": tid3})).await;
    assert_eq!(x["ok"], true, "{x}");
    let (st, v) = h.post("/api/inbound/receipts", &h.intr(), json!({"platform": "bili", "taskId": tid3, "kind": "delivered"})).await;
    assert_eq!(st, 400, "delivered 缺 messageId：{v}");
    assert_eq!(v["code"], "missing-message-id", "{v}");
    // failed 回执：如实置 manual（不自动重试）
    let (st, v) = h.post("/api/inbound/receipts", &h.intr(), json!({"platform": "bili", "taskId": tid3, "kind": "failed", "detail": "rejected"})).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["task"]["state"], "manual", "{v}");
    assert!(v["task"]["notice"].as_str().unwrap_or("").contains("send-failed:rejected"), "{v}");
    drop(h);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sending_timeout_becomes_unknown_never_resends_and_late_evidence_confirms() {
    // 发送超时（MEDIA_INBOUND_SEND_TIMEOUT_MS=200ms）：到点未见平台确认 → unknown（绝不重发）；之后平台证据迟到 → replied。
    let h = setup(&[("MEDIA_INBOUND_SYNTHETIC", "1".into()), ("MEDIA_INBOUND_SEND_TIMEOUT_MS", "200".into())]).await;
    configure_bili(&h).await;
    let t0 = now_ms();
    // 基线
    let (st, _) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [dm_record("c1", "m0", "wl", "旧事", t0 - 3000)]})).await;
    assert_eq!(st, 200);
    let (_, _) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    // 新来信 → 建任务 → 认领 → 预检进入 sending
    let (st, _) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [dm_record("c1", "m1", "wl", "要回复的来信", now_ms())]})).await;
    assert_eq!(st, 200);
    let (_, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    let tid = v["report"]["created"][0].as_str().unwrap().to_string();
    let (_, x) = h.post("/api/p2/claim", &h.member("alpha"), json!({"platform": "bili", "taskId": tid})).await;
    assert_eq!(x["ok"], true, "{x}");
    let (_, x) = h.post("/api/p2/prepare_reply", &h.member("alpha"), json!({"platform": "bili", "taskId": tid})).await;
    assert_eq!(x["ok"], true, "{x}");
    let (_, tk) = h.get("/api/p2/tasks?platform=bili&status=sending", &h.intr()).await;
    assert!(tk["tasks"].as_array().unwrap().iter().any(|t| t["id"] == tid.as_str()), "应进入 sending：{tk}");
    let (_, before) = h.get("/api/p2/tasks?platform=bili", &h.intr()).await;
    let attempts_before = before["tasks"].as_array().unwrap().iter().find(|t| t["id"] == tid.as_str()).unwrap()["replyAttempts"].as_u64().unwrap();

    // 等过超时窗口（200ms）再轮询：sending → unknown；不产生重发（replyAttempts 不变）
    tokio::time::sleep(std::time::Duration::from_millis(320)).await;
    let (st, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(st, 200, "{v}");
    assert!(v["expiredToUnknown"].as_array().unwrap().iter().any(|x| x == tid.as_str()), "超时任务应转 unknown：{v}");
    let (_, after) = h.get("/api/p2/tasks?platform=bili", &h.intr()).await;
    let t_after = after["tasks"].as_array().unwrap().iter().find(|t| t["id"] == tid.as_str()).unwrap().clone();
    assert_eq!(t_after["state"], "unknown", "{t_after}");
    assert!(t_after["notice"].as_str().unwrap_or("").contains("send-timeout-result-unknown"), "超时原因码：{t_after}");
    assert_eq!(t_after["replyAttempts"].as_u64().unwrap(), attempts_before, "超时绝不自动重发：{t_after}");
    // 超时后再次轮询：不会把它改回别的状态，也不会新建重复任务
    let (st, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(st, 200, "{v}");
    assert!(v["report"]["created"].as_array().unwrap().is_empty(), "超时任务不得靠轮询重发/重建：{v}");
    let (_, after2) = h.get("/api/p2/tasks?platform=bili", &h.intr()).await;
    assert_eq!(after2["tasks"].as_array().unwrap().iter().find(|t| t["id"] == tid.as_str()).unwrap()["state"], "unknown");
    // 无证据自报 delivered：仍拒绝
    let (st, v) = h.post("/api/inbound/receipts", &h.intr(), json!({"platform": "bili", "taskId": tid, "kind": "delivered", "messageId": "forged-late"})).await;
    assert_eq!(st, 409, "{v}");
    assert_eq!(v["code"], "receipt-evidence-missing", "{v}");
    // 平台观察证据迟到（本账号自发同会话同消息）→ 才可改为 replied，notice 标注迟到确认
    let (st, _) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [
        {"record": "dm", "conversation_id": "c1", "message_id": "late-out-1", "sender_id": "", "text": "我是alpha：已回复", "ts_ms": now_ms(), "from_self": true, "via_phone": false}
    ]})).await;
    assert_eq!(st, 200);
    let (_, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(v["collected"]["selfObserved"], 1, "{v}");
    let (st, v) = h.post("/api/inbound/receipts", &h.intr(), json!({"platform": "bili", "taskId": tid, "kind": "delivered", "messageId": "late-out-1"})).await;
    assert_eq!(st, 200, "超时后迟到的平台证据应接受：{v}");
    assert_eq!(v["task"]["state"], "replied", "{v}");
    assert_eq!(v["task"]["notice"], "late-delivery-confirmed", "{v}");
    assert_eq!(v["task"]["sentMessageId"], "late-out-1", "{v}");
    // 已 replied 的任务不再被超时/回执改写
    let (st, v) = h.post("/api/inbound/receipts", &h.intr(), json!({"platform": "bili", "taskId": tid, "kind": "unknown"})).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["ok"], false, "已 replied 的任务不能再被 unknown 改写：{v}");
    assert_eq!(v["code"], "not-sending", "{v}");
    drop(h);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn evidence_observed_before_timeout_is_still_valid_after_task_turns_unknown() {
    // 时序回归：平台证据在 sending 期间（超时之前）就被采集到，但 durable 回执在超时转 unknown 之后才提交。
    // 证据时间锚点是 sending_since_ms（进入 sending 的时刻），不是被超时改写的 updated_ms —— 超时前已观察到的证据必须仍有效。
    let h = setup(&[("MEDIA_INBOUND_SYNTHETIC", "1".into()), ("MEDIA_INBOUND_SEND_TIMEOUT_MS", "600".into())]).await;
    configure_bili(&h).await;
    let t0 = now_ms();
    let (st, _) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [dm_record("c1", "m0", "wl", "旧事", t0 - 3000)]})).await;
    assert_eq!(st, 200);
    let (_, _) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    let (st, _) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [dm_record("c1", "m1", "wl", "问一句", now_ms())]})).await;
    assert_eq!(st, 200);
    let (_, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    let tid = v["report"]["created"][0].as_str().unwrap().to_string();
    let (_, x) = h.post("/api/p2/claim", &h.member("alpha"), json!({"platform": "bili", "taskId": tid})).await;
    assert_eq!(x["ok"], true, "{x}");
    let (_, x) = h.post("/api/p2/prepare_reply", &h.member("alpha"), json!({"platform": "bili", "taskId": tid})).await;
    assert_eq!(x["ok"], true, "{x}");
    // 在 sending 期间、超时之前就采集到平台证据（自发同会话同 messageId）
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    let (st, _) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [
        {"record": "dm", "conversation_id": "c1", "message_id": "early-evidence-1", "sender_id": "", "text": "我是alpha：已回复", "ts_ms": now_ms(), "from_self": true, "via_phone": false}
    ]})).await;
    assert_eq!(st, 200);
    let (_, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(v["collected"]["selfObserved"], 1, "证据应已入库：{v}");
    assert!(v["expiredToUnknown"].as_array().map(|a| a.is_empty()).unwrap_or(true), "还没到超时：{v}");
    // 等过超时窗口：任务转 unknown（updated_ms 被改到超时时刻）
    tokio::time::sleep(std::time::Duration::from_millis(650)).await;
    let (_, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert!(v["expiredToUnknown"].as_array().unwrap().iter().any(|x| x == tid.as_str()), "超时应转 unknown：{v}");
    let (_, tk) = h.get("/api/p2/tasks?platform=bili", &h.intr()).await;
    let t = tk["tasks"].as_array().unwrap().iter().find(|t| t["id"] == tid.as_str()).unwrap().clone();
    assert_eq!(t["state"], "unknown", "{t}");
    // 现在才提交迟到的回执：证据是在超时之前（sending 期间）观察到的 → 必须接受（锚点= sending_since_ms，而非 updated_ms）
    let (st, v) = h.post("/api/inbound/receipts", &h.intr(), json!({"platform": "bili", "taskId": tid, "kind": "delivered", "messageId": "early-evidence-1"})).await;
    assert_eq!(st, 200, "超时前已观察到的平台证据在超时后仍应被接受（否则会被错判成证据缺失）：{v}");
    assert_eq!(v["task"]["state"], "replied", "{v}");
    assert_eq!(v["task"]["notice"], "late-delivery-confirmed", "{v}");
    assert_eq!(v["task"]["sentMessageId"], "early-evidence-1", "{v}");
    drop(h);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn creation_review_readback_advances_without_marking_published() {
    let h = setup(&[("MEDIA_INBOUND_SYNTHETIC", "1".into())]).await;
    configure_bili(&h).await;
    // 建投稿任务：planned → approve → submit → upload-precheck → 模拟推进到 submitted（已有平台提交记录）
    let (_, a) = h.post("/api/creation/tasks", &h.intr(), json!({"platform": "bili", "title": "合成审核回读投稿", "type": "视频", "member": "alpha"})).await;
    let cid = a["task"]["id"].as_str().unwrap().to_string();
    let (_, r) = h.post(&format!("/api/creation/tasks/{cid}/approve"), &h.intr(), json!({"platform": "bili", "taskId": cid, "approve": true, "member": "alpha"})).await;
    assert_eq!(r["task"]["stage"], "uc-approved", "{r}");
    let (_, r) = h.post(&format!("/api/creation/tasks/{cid}/submit"), &h.intr(), json!({"platform": "bili", "taskId": cid})).await;
    assert_eq!(r["task"]["stage"], "upload-precheck", "{r}");
    let (_, r) = h.post(&format!("/api/creation/tasks/{cid}/stage"), &h.intr(), json!({"platform": "bili", "taskId": cid, "stage": "submitted"})).await;
    assert_eq!(r["task"]["submitted"], true, "{r}");

    // 没有平台观察 → 拒绝推进（不凭调用方自报）
    let (st, v) = h.post(&format!("/api/creation/tasks/{cid}/review-readback"), &h.intr(), json!({"platform": "bili"})).await;
    assert_eq!(st, 409, "{v}");
    assert_eq!(v["code"], "review-observation-missing", "{v}");

    // 采集到平台审核观察：任务 ID 对但标题不一致 → 不推进
    let (st, _) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [
        {"record": "review", "task_id": cid, "title": "别人的标题", "status": "approved", "ts_ms": now_ms()}
    ]})).await;
    assert_eq!(st, 200);
    let (st, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["collected"]["reviews"], 1, "{v}");
    let (st, v) = h.post(&format!("/api/creation/tasks/{cid}/review-readback"), &h.intr(), json!({"platform": "bili"})).await;
    assert_eq!(st, 409, "标题不一致不得推进：{v}");
    assert_eq!(v["code"], "review-title-mismatch", "{v}");
    let (_, l) = h.get("/api/creation/tasks?platform=bili", &h.intr()).await;
    let t = l["items"].as_array().unwrap().iter().find(|t| t["id"] == cid.as_str()).cloned().unwrap();
    assert_eq!(t["stage"], "submitted", "未被推进：{t}");

    // 采集到正确的审核观察（标题一致）：submitted → reviewing，可逐步到 approved；published 仍为 false
    let (st, _) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [
        {"record": "review", "task_id": cid, "title": "合成审核回读投稿", "status": "reviewing", "ts_ms": now_ms()}
    ]})).await;
    assert_eq!(st, 200);
    let (_, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(v["collected"]["reviews"], 1, "{v}");
    let (st, v) = h.post(&format!("/api/creation/tasks/{cid}/review-readback"), &h.intr(), json!({"platform": "bili"})).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["advanced"], true, "{v}");
    assert_eq!(v["from"], "submitted", "{v}");
    assert_eq!(v["to"], "reviewing", "{v}");
    assert_eq!(v["task"]["stage"], "reviewing", "{v}");
    assert_eq!(v["task"]["published"], false, "回读不得把 published 置 true：{v}");
    assert_eq!(v["verification"], "unverified", "{v}");
    // 再次回读同一状态：幂等，不再推进
    let (st, v) = h.post(&format!("/api/creation/tasks/{cid}/review-readback"), &h.intr(), json!({"platform": "bili"})).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["advanced"], false, "{v}");
    assert_eq!(v["alreadyAt"], "reviewing", "{v}");
    // 平台回读 approved → 阶段 approved，但 published 仍 false（本接口不写 published）
    let (st, _) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [
        {"record": "review", "task_id": cid, "title": "合成审核回读投稿", "status": "approved", "platform_url": "https://www.bilibili.com/video/BV1xx411c7mD", "published_at": now_ms(), "ts_ms": now_ms()}
    ]})).await;
    assert_eq!(st, 200);
    let (_, _) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    let (st, v) = h.post(&format!("/api/creation/tasks/{cid}/review-readback"), &h.intr(), json!({"platform": "bili"})).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["to"], "approved", "{v}");
    assert_eq!(v["task"]["stage"], "approved", "{v}");
    assert_eq!(v["task"]["published"], false, "平台回读通过 ≠ 已发布；published 不得被置 true：{v}");
    assert_eq!(v["task"]["publishedAt"], Value::Null, "{v}");
    drop(h);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn poll_gate_pause_takeover_account_switch_and_source_snapshot() {
    // 覆盖 #2078：poll 中途换号重验、暂停、接管、账号未确认；以及 queue source 的 mixed/真实/合成快照。
    let h = setup(&[("MEDIA_INBOUND_SYNTHETIC", "1".into())]).await;
    configure_bili(&h).await;
    let t0 = now_ms();
    // 建立基线
    let (st, _) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [dm_record("c0", "m0", "wl", "历史", t0 - 2000)]})).await;
    assert_eq!(st, 200);
    let (_, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(v["report"]["baseline"], true, "{v}");
    // 初始空队列 → source=none
    let (_, snap) = h.get("/api/inbound/status", &h.intr()).await;
    assert_eq!(snap["queue"]["source"], "none", "{snap}");
    assert_eq!(snap["realWakeEnabled"], false, "真实唤醒默认关闭：{snap}");
    assert_eq!(snap["poller"]["running"], false, "未设 POLL_MS 不启动轮询器：{snap}");

    // 合成来源建任务 → 队列快照 synthetic-events-only
    let (st, _) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [dm_record("c1", "m1", "wl", "合成来信", t0 + 1000)]})).await;
    assert_eq!(st, 200);
    let (st, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["report"]["created"].as_array().unwrap().len(), 1, "{v}");
    let (_, tk) = h.get("/api/p2/tasks?platform=bili", &h.intr()).await;
    assert_eq!(tk["source"], "synthetic-events-only", "只有合成任务：{tk}");
    assert_eq!(tk["tasks"][0]["source"], "synthetic-source", "{tk}");
    let (_, cfg) = h.get("/api/p2/config", &h.intr()).await;
    assert_eq!(cfg["source"], "synthetic-events-only", "/api/p2/config source 应准确：{cfg}");
    let (_, pv) = h.get("/api/p2/view", &h.intr()).await;
    assert_eq!(pv["source"], "synthetic-events-only", "/api/p2/view source 应准确：{pv}");
    let (_, stj) = h.get("/api/inbound/status", &h.intr()).await;
    assert_eq!(stj["queue"]["source"], "synthetic-events-only", "{stj}");
    assert_eq!(stj["queue"]["counts"]["synthetic"], 1, "{stj}");
    assert_eq!(stj["queue"]["counts"]["real"], 0, "{stj}");

    // 暂停：poll 被拒 paused（不采集、不入库、不消耗合成队列）
    let (st, pc) = h.post("/api/p2/config", &h.intr(), json!({"platform": "bili", "patch": {}})).await;
    assert_eq!(st, 200, "{pc}");
    let (st, cfg) = h.post("/api/config", &h.intr(), json!({"platforms": {"bili": {"paused": true}}})).await;
    assert_eq!(st, 200, "{cfg}");
    let (st, _) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [dm_record("c1", "m2", "wl", "暂停时来信", now_ms() + 5000)]})).await;
    assert_eq!(st, 200);
    let (st, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(st, 409, "暂停时轮询应被拒：{v}");
    assert_eq!(v["code"], "paused", "{v}");
    assert_eq!(v["phase"], "before-collect", "{v}");
    // 合成队列未被取走（暂停不消耗）
    let (_, stj) = h.get("/api/inbound/status", &h.intr()).await;
    assert_eq!(stj["pendingSynthetic"], 1, "暂停轮询不得消耗待采集队列：{stj}");
    // 恢复
    let (st, _) = h.post("/api/config", &h.intr(), json!({"platforms": {"bili": {"paused": false}}})).await;
    assert_eq!(st, 200);

    // 人工接管：poll 被拒 human-control（不消耗队列、不建任务）
    let (_, tkv) = h.post("/api/instance/takeover", &h.intr(), json!({"platform": "bili"})).await;
    assert_eq!(tkv["ok"], true, "{tkv}");
    let (st, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(st, 409, "人工接管时轮询应被拒：{v}");
    assert_eq!(v["code"], "human-control", "{v}");
    let (_, stj) = h.get("/api/inbound/status", &h.intr()).await;
    assert_eq!(stj["pendingSynthetic"], 1, "接管期间不得消耗队列：{stj}");
    let (_, back) = h.post("/api/instance/give_back", &h.intr(), json!({"platform": "bili"})).await;
    assert_eq!(back["ok"], true, "{back}");

    // 账号未确认/换号：模拟桌面端报告账号切到 10002 → 同步后账号未确认 → poll 被拒 account-unconfirmed，队列保留
    h.set_account("10002");
    let _ = h.get("/api/instances", &h.intr()).await;
    let (st, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(st, 409, "换号未确认时轮询应被拒：{v}");
    assert_eq!(v["code"], "account-unconfirmed", "{v}");
    let (_, stj) = h.get("/api/inbound/status", &h.intr()).await;
    assert_eq!(stj["pendingSynthetic"], 1, "账号未确认期间不得消耗队列：{stj}");
    // 重新确认（换号后确认）：changed=true 会走换号清理；之后账号=10002，任务/归属属旧账号 10001 的历史仍保留（只读记录），
    // 但新的采集只归 10002 账号。
    let (_, c) = h.post("/api/instance/confirm_account", &h.intr(), json!({"platform": "bili"})).await;
    assert_eq!(c["changed"], true, "{c}");
    assert_eq!(c["account"], "10002", "{c}");
    let (st, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(st, 200, "重新确认后可按新账号采集：{v}");
    assert_eq!(v["account"], "10002", "{v}");
    assert_eq!(v["report"]["baseline"], true, "新账号首轮走基线（不把旧账号历史当新来信）：{v}");
    // 旧账号 10001 的任务仍在（记录保留），新账号 10002 的任务来源仍是合成
    let (_, tk) = h.get("/api/p2/tasks?platform=bili", &h.intr()).await;
    assert!(tk["tasks"].as_array().unwrap().iter().any(|t| t["account"] == "10001"), "旧账号任务记录保留：{tk}");
    assert!(tk["tasks"].as_array().unwrap().iter().all(|t| t["source"] == "synthetic-source"), "{tk}");
    drop(h);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_poller_runs_only_when_explicitly_configured_and_stops_on_exit() {
    // MEDIA_INBOUND_POLL_MS 显式设置（≥200）且模式已开启时才起后台轮询：自动采集合成队列 → 建任务（合成投递器），
    // 记录 rounds / last；进程被终止后循环随之结束（不残留、不真投递）。
    let h = setup(&[("MEDIA_INBOUND_SYNTHETIC", "1".into()), ("MEDIA_INBOUND_POLL_MS", "250".into()), ("MEDIA_INBOUND_POLL_PLATFORMS", "bili".into())]).await;
    configure_bili(&h).await;
    // 先等后台轮询器在配置完成后跑出一个「成功轮次」（poller.last.ok==true 且 lastError==null）：
    // 这轮空采集会建立该账号的基线（新账号首轮只记已见、零唤醒）。早于配置的轮次是错误轮次，不算基线。
    let mut baseline_done = false;
    let mut status = Value::Null;
    for _ in 0..60 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let (_, s) = h.get("/api/inbound/status", &h.intr()).await;
        status = s.clone();
        if s["poller"]["running"] == true && s["poller"]["lastError"].is_null() && s["poller"]["last"]["ok"] == true { baseline_done = true; break; }
    }
    assert!(baseline_done, "后台轮询器应在配置完成后成功轮询并建立基线：{status}");
    // 基线后再放入一条新合成记录；应被后台轮询器自动取走、建任务（不手动调用 /poll）。
    let t0 = now_ms();
    let (st, _) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [dm_record("c-bg", "m-bg", "wl", "后台轮询自动采集", t0 + 1000)]})).await;
    assert_eq!(st, 200);
    let mut created = false;
    for _ in 0..40 {
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        let (_, s) = h.get("/api/inbound/status", &h.intr()).await;
        status = s.clone();
        let (_, tk) = h.get("/api/p2/tasks?platform=bili", &h.intr()).await;
        if tk["tasks"].as_array().map(|a| a.iter().any(|t| t["references"].as_array().map(|r| r.iter().any(|x| x == "m-bg")).unwrap_or(false))).unwrap_or(false) { created = true; break; }
    }
    assert!(created, "后台轮询器应自动采集并建任务；status={status}");
    assert_eq!(status["poller"]["running"], true, "{status}");
    assert_eq!(status["poller"]["intervalMs"], 250, "{status}");
    assert_eq!(status["poller"]["platforms"], json!(["bili"]), "{status}");
    assert!(status["poller"]["rounds"].as_u64().unwrap() >= 1, "{status}");
    assert_eq!(status["poller"]["exitReason"], Value::Null, "运行中不应有退出原因：{status}");
    // 自动建的任务来源为合成，投递走合成投递器（delivered）而非真实投递
    let (_, tk) = h.get("/api/p2/tasks?platform=bili", &h.intr()).await;
    let t = tk["tasks"].as_array().unwrap().iter().find(|t| t["references"].as_array().map(|r| r.iter().any(|x| x == "m-bg")).unwrap_or(false)).cloned().unwrap();
    assert_eq!(t["source"], "synthetic-source", "{t}");
    assert_eq!(t["wakeDelivery"], "delivered", "合成轮询使用合成投递器：{t}");
    // 轮询器对暂停状态如实记录跳过/错误，不 panic、不建任务
    let (st, _) = h.post("/api/config", &h.intr(), json!({"platforms": {"bili": {"paused": true}}})).await;
    assert_eq!(st, 200);
    let (st, _) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [dm_record("c-p", "m-p", "wl", "暂停时", now_ms() + 3000)]})).await;
    assert_eq!(st, 200);
    let mut saw_paused = false;
    for _ in 0..30 {
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        let (_, s) = h.get("/api/inbound/status", &h.intr()).await;
        if s["poller"]["lastError"] == "paused" { saw_paused = true; status = s; break; }
    }
    assert!(saw_paused, "暂停时轮询器应记 lastError=paused 并跳过：{status}");
    assert!(status["poller"]["running"].as_bool().unwrap_or(false), "出错后轮询器仍继续运行：{status}");
    let (_, tk) = h.get("/api/p2/tasks?platform=bili", &h.intr()).await;
    assert!(!tk["tasks"].as_array().unwrap().iter().any(|t| t["references"].as_array().map(|r| r.iter().any(|x| x == "m-p")).unwrap_or(false)), "暂停期间轮询器不得建任务：{tk}");
    // 进程退出（drop kill）后循环不在测试进程里残留：由 Harness::drop 负责；这里直接验证 drop 后可正常结束
    drop(h);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_observation_is_account_scoped_and_readback_respects_gates() {
    // 审核观察按账号隔离：换号后旧账号的审核观察不能推进新账号；审核回读受暂停/接管/未确认闸门约束。
    let h = setup(&[("MEDIA_INBOUND_SYNTHETIC", "1".into())]).await;
    configure_bili(&h).await;
    // 建任务并推进到 submitted
    let (_, a) = h.post("/api/creation/tasks", &h.intr(), json!({"platform": "bili", "title": "账号隔离审核投稿", "type": "视频", "member": "alpha"})).await;
    let cid = a["task"]["id"].as_str().unwrap().to_string();
    let _ = h.post(&format!("/api/creation/tasks/{cid}/approve"), &h.intr(), json!({"platform": "bili", "taskId": cid, "approve": true, "member": "alpha"})).await;
    let _ = h.post(&format!("/api/creation/tasks/{cid}/submit"), &h.intr(), json!({"platform": "bili", "taskId": cid})).await;
    let (_, r) = h.post(&format!("/api/creation/tasks/{cid}/stage"), &h.intr(), json!({"platform": "bili", "taskId": cid, "stage": "submitted"})).await;
    assert_eq!(r["task"]["submitted"], true, "{r}");

    // 账号 10001 下采集到审核观察（标题一致、approved）
    let (st, _) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [
        {"record": "review", "task_id": cid, "title": "账号隔离审核投稿", "status": "approved", "ts_ms": now_ms()}
    ]})).await;
    assert_eq!(st, 200);
    let (_, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(v["collected"]["reviews"], 1, "{v}");

    // 暂停：审核回读被闸门拒绝（paused），不推进
    let _ = h.post("/api/config", &h.intr(), json!({"platforms": {"bili": {"paused": true}}})).await;
    let (st, v) = h.post(&format!("/api/creation/tasks/{cid}/review-readback"), &h.intr(), json!({"platform": "bili"})).await;
    assert_eq!(st, 409, "暂停时审核回读应被拒：{v}");
    assert_eq!(v["code"], "paused", "{v}");
    let _ = h.post("/api/config", &h.intr(), json!({"platforms": {"bili": {"paused": false}}})).await;
    // 人工接管：拒绝
    let _ = h.post("/api/instance/takeover", &h.intr(), json!({"platform": "bili"})).await;
    let (st, v) = h.post(&format!("/api/creation/tasks/{cid}/review-readback"), &h.intr(), json!({"platform": "bili"})).await;
    assert_eq!(st, 409, "人工接管时审核回读应被拒：{v}");
    assert_eq!(v["code"], "human-control", "{v}");
    let _ = h.post("/api/instance/give_back", &h.intr(), json!({"platform": "bili"})).await;

    // 换号到 10002（未确认）：审核回读被拒 account-unconfirmed
    h.set_account("10002");
    let _ = h.get("/api/instances", &h.intr()).await;
    let (st, v) = h.post(&format!("/api/creation/tasks/{cid}/review-readback"), &h.intr(), json!({"platform": "bili"})).await;
    assert_eq!(st, 409, "换号未确认时审核回读应被拒：{v}");
    assert_eq!(v["code"], "account-unconfirmed", "{v}");
    // 任务阶段未被推进（仍 submitted）
    let (_, l) = h.get("/api/creation/tasks?platform=bili", &h.intr()).await;
    assert_eq!(l["items"].as_array().unwrap().iter().find(|t| t["id"] == cid.as_str()).unwrap()["stage"], "submitted", "被拒期间不得推进：{l}");

    // 确认新账号 10002 后：旧账号 10001 的审核观察不得用来推进新账号任务 → review-observation-missing
    let (_, c) = h.post("/api/instance/confirm_account", &h.intr(), json!({"platform": "bili"})).await;
    assert_eq!(c["account"], "10002", "{c}");
    let (st, v) = h.post(&format!("/api/creation/tasks/{cid}/review-readback"), &h.intr(), json!({"platform": "bili"})).await;
    assert_eq!(st, 409, "旧账号的审核观察不得用于新账号：{v}");
    assert_eq!(v["code"], "review-observation-missing", "{v}");
    // 新账号 10002 采集到同任务同标题的观察后，才可推进
    let (st, _) = h.post("/api/inbound/synthetic/feed", &h.intr(), json!({"platform": "bili", "records": [
        {"record": "review", "task_id": cid, "title": "账号隔离审核投稿", "status": "reviewing", "ts_ms": now_ms()}
    ]})).await;
    assert_eq!(st, 200);
    let (_, v) = h.post("/api/inbound/poll", &h.intr(), json!({"platform": "bili", "online": ["alpha"]})).await;
    assert_eq!(v["account"], "10002", "{v}");
    assert_eq!(v["collected"]["reviews"], 1, "{v}");
    let (st, v) = h.post(&format!("/api/creation/tasks/{cid}/review-readback"), &h.intr(), json!({"platform": "bili"})).await;
    assert_eq!(st, 200, "当前账号的新观察可推进：{v}");
    assert_eq!(v["advanced"], true, "{v}");
    assert_eq!(v["to"], "reviewing", "{v}");
    assert_eq!(v["task"]["published"], false, "{v}");
    drop(h);
}
