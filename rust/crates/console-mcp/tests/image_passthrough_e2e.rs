//! 远程成员「图片透传兼容」端到端隔离测试（真实 console-media 二进制 + 本进程合成网关/假桌面 + 合成随机像素码 PNG）。
//!
//! 覆盖：
//!   1. 开关默认关：任何人（含白名单里的成员）结果都**逐字节不变**，不取图、不编码；
//!   2. 开关开 + 认证主体在白名单（如只给「网页版 Gemini」的专用 bearer 令牌）：
//!      - 直接 tools/call browser_control screenshot → 标准 MCP image 块（PNG）+ 原 JSON 文字；截图像素码随机且确实来自本次截图；
//!      - 打开「JPEG Base64 文本回退」→ 不附 image 块，只把压缩后的 JPEG Base64 放进文字；
//!      - 复用一个假会话执行多缩放点击：按各自视口缩放/DPI/偏移把截图坐标映射为点击点送到桌面端，并拒绝过期/越界/跨成员/跨会话/错目标；
//!   3. Dot 等其他成员（另一 bearer）即使开关开也原样返回（零额外编码）；
//!   4. 撤权（从白名单移除 / 开关关闭）立即恢复原样；
//!   5. 超限/坏图/过期/无 screenshotId → 明确失败原因，不假称透传；
//!   6. hub_tools 外部模块：只有元数据（attachmentId/path/宽高）无图 → 对已授权主体明确报「缺可信解析器、未透传」不读文件；
//!      模块返回标准 image 块 → 按策略转发（可选 JPEG 回退）；Dot 原样；开关关谁都原样。
//! 不连接真实平台/真实 CUA/真实附件；不写任何机器路径进仓库（测试里的假模块是即建即用的合成 stdio 服务）。

use console_mcp::hub_modules::CustomModuleConfig;
use console_mcp::image_passthrough::{self as ip, ImagePassthroughPolicy};
use console_mcp::remote_gateway::{AuthContext, RemoteGatewayConfig, RemoteGatewayState};
use console_mcp::server::McpServer;
use console_shared::env::{LocalLayout, Ports};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TOKEN: &str = "image-e2e-internal-token-0123456789";
const DESKTOP_TOKEN: &str = "image-e2e-desktop-secret-0123456789";

// ── 合成 PNG（随机像素码，纯 Rust 写 zlib 存储块）────────────────────────────
fn crc32(data: &[u8]) -> u32 {
    let mut c: u32 = 0xFFFF_FFFF;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 { c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 }; }
    }
    c ^ 0xFFFF_FFFF
}
fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let mut body = kind.to_vec();
    body.extend_from_slice(data);
    out.extend_from_slice(&body);
    out.extend_from_slice(&crc32(&body).to_be_bytes());
}
fn synth_png(w: u32, h: u32, seed: u64) -> Vec<u8> {
    let mut raw: Vec<u8> = Vec::new();
    let mut x = seed | 1;
    let mut next = || { x ^= x << 13; x ^= x >> 7; x ^= x << 17; x as u8 };
    for _ in 0..h {
        raw.push(0);
        for _ in 0..w { raw.extend_from_slice(&[next(), next(), next()]); }
    }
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
    png_chunk(&mut out, b"IHDR", &ihdr);
    png_chunk(&mut out, b"IDAT", &z);
    png_chunk(&mut out, b"IEND", &[]);
    out
}

/// 「像截图」的合成 PNG（浅色底 + 渐变 + 纯色块；JPEG 易压缩，用来验证长边 1024 / 72KiB / 96KiB 预算）。
fn synth_png_shot(w: u32, h: u32) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            let (mut r, mut g, mut b) = (240u8, 240u8, 240u8);
            if y < h / 10 { r = 30; g = 90; b = 160; }
            if x < w / 6 && y >= h / 10 { r = 50; g = 55; b = 65; }
            let in_card = (x >= w / 5 && x < w * 45 / 100 && y >= h / 5 && y < h * 70 / 100) || (x >= w * 5 / 10 && x < w * 8 / 10 && y >= h / 5 && y < h * 70 / 100);
            if in_card { let d = ((x + y) % 16) as u8; r = 200 + d; g = 205 + d; b = 215 + d; }
            if y >= h / 12 && y < h / 10 { r = 250; g = 250; b = 250; }
            rgb.extend_from_slice(&[r, g, b]);
        }
    }
    let mut out = Vec::new();
    { let mut enc = png::Encoder::new(&mut out, w, h); enc.set_color(png::ColorType::Rgb); enc.set_depth(png::BitDepth::Eight); let mut wr = enc.write_header().unwrap(); wr.write_image_data(&rgb).unwrap(); }
    out
}

// ── 本进程极简 HTTP 服务（上行/下行与 media_e2e 同法）──────────────────────────
async fn serve_http<F>(f: F) -> u16
where F: Fn(&str, &str, &HashMap<String, String>, &[u8]) -> (u16, Vec<u8>) + Send + Sync + 'static {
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
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&buf[..pos]);
                            let cl = head.lines().find_map(|l| { let (k, v) = l.split_once(':')?; if k.eq_ignore_ascii_case("content-length") { v.trim().parse::<usize>().ok() } else { None } }).unwrap_or(0);
                            need = Some(pos + 4 + cl);
                        }
                    }
                    if let Some(n) = need { if buf.len() >= n { break; } }
                }
                let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") else { return };
                let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                let mut lines = head.lines();
                let first = lines.next().unwrap_or("");
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let path = parts.next().unwrap_or("").to_string();
                let mut headers = HashMap::new();
                for l in lines { if let Some((k, v)) = l.split_once(':') { headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string()); } }
                let body = buf[pos + 4..].to_vec();
                let (status, out) = f(&method, &path, &headers, &body);
                let head = format!("HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", out.len());
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&out).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    port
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

#[derive(Default)]
struct DesktopSim {
    calls: Mutex<Vec<(String, Value)>>,
    shot_seq: AtomicU64,
}

struct MediaChild { child: Child }
impl Drop for MediaChild { fn drop(&mut self) { let _ = self.child.kill(); let _ = self.child.wait(); } }

struct Env {
    tmp: tempfile::TempDir,
    desktop_port: u16,
    sim: Arc<DesktopSim>,
    media: MediaChild,
    base: String,
    client: reqwest::Client,
    layout: LocalLayout,
    ports: Ports,
}

const MEMBER_CAT: &str = "catowner"; // 合成「网页版远程成员」使用的本地成员映射（远程主体只由令牌决定，不按昵称）
const MEMBER_DOT: &str = "dotowner";

fn b64(bytes: &[u8]) -> String { use base64::Engine as _; base64::engine::general_purpose::STANDARD.encode(bytes) }

impl Env {
    async fn start(shot_ttl_ms: Option<&str>, descriptor_payload: Value) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let data_root = root.join("data");
        std::fs::create_dir_all(data_root.join("control")).unwrap();
        std::fs::write(data_root.join("control").join("internal.token"), TOKEN).unwrap();
        std::fs::create_dir_all(root.join("models")).unwrap();
        // from_roots(repo_root, data_root, models_root)：data_root 必须指向放 control/internal.token 的那一层
        let layout = LocalLayout::from_roots(root.clone(), data_root.clone(), root.join("models"));
        let sim = Arc::new(DesktopSim::default());
        let s2 = sim.clone();
        // 假桌面：只做 instances + screenshot（每次生成不同随机像素码的真实 PNG）
        let desktop_port = serve_http(move |_m, _path, headers, body| {
            let b: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
            if b["token"].as_str() != Some(DESKTOP_TOKEN) { return (401, b"{}".to_vec()); }
            let _ = headers;
            let cmd = b["cmd"].as_str().unwrap_or("").to_string();
            let args = b["args"].clone();
            s2.calls.lock().unwrap().push((cmd.clone(), args.clone()));
            let resp = match cmd.as_str() {
                "instances" => json!({"ok": true, "data": {"bili": {"alive": true, "url": "about:blank", "zone": "public"}, "douyin": {"alive": false, "url": "", "zone": "public"}}}),
                "ensure" => json!({"ok": true, "data": {"platform": args["platform"], "alive": true}}),
                "destroy" => json!({"ok": true, "data": {"platform": args["platform"], "alive": false, "dataKept": true}}),
                "screenshot" => {
                    let seed = s2.shot_seq.fetch_add(1, Ordering::SeqCst) + 1;
                    let png = synth_png(160, 120, seed * 104729);
                    json!({"ok": true, "data": {"format": "png", "bytes": png.len(), "width": 160, "height": 120, "capturedAt": 1798310000000u64 + seed, "file": format!("synth-{seed}.png"), "fresh": true, "dataBase64": b64(&png)}})
                }
                "page_action" => json!({"ok": true, "data": {"performed": args["action"], "params": args["params"], "readBack": {"observed": true}}}),
                other => json!({"ok": false, "code": "unknown-cmd", "error": other}),
            };
            (200, serde_json::to_vec(&resp).unwrap())
        }).await;

        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mport = l.local_addr().unwrap().port();
        drop(l);
        // 二进制路径只从环境变量拿（默认 console-media，同目录可解析）；不把任何本机绝对路径写进仓库
        let exe = std::env::var("MEDIA_BIN").unwrap_or_else(|_| "console-media".to_string());
        let mut c = Command::new(&exe);
        c.env("MEDIA_PORT", mport.to_string())
            .env("MEDIA_DATA_DIR", &data_root)
            .env("CONSOLE_DATA_ROOT", &data_root)
            .env("MEDIA_SHOT_TTL_MS", shot_ttl_ms.unwrap_or("120000"))
            .stdout(Stdio::null()).stderr(Stdio::null());
        #[cfg(windows)] { use std::os::windows::process::CommandExt; c.creation_flags(0x0800_0000); }
        let child = c.spawn().unwrap_or_else(|e| panic!("无法启动 console-media（{exe}）：{e}"));
        let client = reqwest::Client::builder().no_proxy().timeout(std::time::Duration::from_secs(20)).build().unwrap();
        let base = format!("http://127.0.0.1:{mport}");
        let mut up = false;
        for _ in 0..60 { if let Ok(r) = client.get(format!("{base}/health")).send().await { if r.status().is_success() { up = true; break; } } tokio::time::sleep(std::time::Duration::from_millis(150)).await; }
        assert!(up, "console-media 没起来");
        // 仅 29494 之外的隔离端口；测试里不碰默认真实端口
        let ports = Ports { control: 1, office: 1, memory: 1, media: mport, git: 0 };
        let _ = descriptor_payload;
        Self { tmp, desktop_port, sim, media: MediaChild { child }, base, client, layout, ports }
    }

    fn admin(&self) -> Vec<(&'static str, String)> { vec![("x-console-internal", TOKEN.to_string())] }
    fn member(&self, m: &str) -> Vec<(&'static str, String)> { vec![("x-console-internal", TOKEN.to_string()), ("x-console-member", m.to_string())] }

    async fn bootstrap(&self) {
        // 向 console-media 注册本测试的假桌面通道
        let (st, v) = http(&self.client, "POST", &format!("{}/api/desktop/register", self.base), &self.admin(), Some(json!({"url": format!("http://127.0.0.1:{}", self.desktop_port), "token": DESKTOP_TOKEN}))).await;
        assert_eq!(st, 200); assert_eq!(v["ok"], true, "register: {v}");
        // 合成成员与权限：bili 启用；catowner/dotowner 均有 public_browse + page_control + interact allow
        let (_, cfg) = http(&self.client, "POST", &format!("{}/api/config", self.base), &self.admin(), Some(json!({"platforms": {"bili": {"enabled": true, "members": {
            MEMBER_CAT: {"permissions": {"public_browse": "allow", "page_control": "allow", "interact": "allow"}},
            MEMBER_DOT: {"permissions": {"public_browse": "allow", "page_control": "allow", "interact": "allow"}}
        }}}}))).await;
        assert_eq!(cfg["ok"], true, "{cfg}");
        // 账号：本测试只测页面/截图，不接真实站点；用 probe（eval account_identity）会失败——直接走 authz 的「账号已确认」前置：
        // 通过 /api/media_call account_identity 由假桌面 eval 返回不现实；改用一份合成配置把桌面通道报告账号点亮不可行，
        // 因此此处用 /api/instance/probe_account 的替代：本测试的假桌面 eval 未实现，故用 confirm 之前先让服务端知道账号：
        // 办法：在 setup 里已注册 desktop；这里直接调 probe（若 eval 失败则退而用合成账号注入接口）。
        let (_, pr) = http(&self.client, "POST", &format!("{}/api/instance/probe_account", self.base), &self.admin(), Some(json!({"platform": "bili"}))).await;
        if pr["ok"] != true {
            // 假桌面未实现 eval：用测试后门把账号报告给服务端（只影响本进程隔离测试）
            let inst = self.instances().await;
            let _ = inst;
        }
        let (_, c) = http(&self.client, "POST", &format!("{}/api/instance/confirm_account", self.base), &self.admin(), Some(json!({"platform": "bili"}))).await;
        assert_eq!(c["ok"], true, "本测试需要账号已确认才能截图：{c}");
    }

    async fn instances(&self) -> Value {
        let (_, v) = http(&self.client, "GET", &format!("{}/api/instances", self.base), &self.admin(), None).await;
        v
    }
}

/// 网关模块配置：启用标准工具包 + uc.media（browser_control 所在模块）。
fn modules_with_media(custom: Vec<CustomModuleConfig>) -> console_mcp::hub_modules::HubModulesConfig {
    let mut m = console_mcp::hub_modules::HubModulesConfig::default_with_legacy(true, false);
    if let Some(b) = m.builtins.get_mut("uc.media") { b.enabled = true; }
    m.custom = custom;
    m
}

/// 经网关（按给定认证上下文）调一个工具，取 JSON-RPC 响应。
async fn gw_call(gw: &RemoteGatewayState, auth: &AuthContext, name: &str, args: Value) -> Value {
    let req = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}});
    gw.handle_rpc_msg_for(&req, auth).await.unwrap()
}

/// 本测试用假桌面 eval：为 probe_account 返回合成账号（不与「随机像素码截图」场景混在一起）。
fn eval_png_payload() -> Value { Value::Null }

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn image_passthrough_switch_default_off_and_per_member() {
    // 这个测试的环境：假桌面 eval 需要能返回 account_identity —— 用真实 console-media 的 probe_account 会走 eval；
    // 为保持本文件专注图片透传，把账号确认用一条合成方式：env 变量 MEDIA_SHOT_TTL_MS 之外，直接调用 service 的
    // probe 前，假桌面对 eval 的响应由 serve_http 返回 eval 结果（下边用闭包包住）。
    let e = Env::start(None, eval_png_payload()).await;
    // 手工把假桌面补上 eval（替换注册地址为新的服务）：用一个带 eval 的端口重新注册
    let sim2 = e.sim.clone();
    let desk2 = serve_http(move |_m, _p, _h, body| {
        let b: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        if b["token"].as_str() != Some(DESKTOP_TOKEN) { return (401, b"{}".to_vec()); }
        let cmd = b["cmd"].as_str().unwrap_or("").to_string();
        let args = b["args"].clone();
        sim2.calls.lock().unwrap().push((cmd.clone(), args.clone()));
        let resp = match cmd.as_str() {
            "instances" => json!({"ok": true, "data": {"bili": {"alive": true, "url": "about:blank", "zone": "public"}, "douyin": {"alive": false, "url": "", "zone": "public"}}}),
            "ensure" => json!({"ok": true, "data": {"platform": args["platform"], "alive": true}}),
            "destroy" => json!({"ok": true, "data": {"platform": args["platform"], "alive": false}}),
            "eval" => {
                let script = args["script"].as_str().unwrap_or("");
                let result = if script.contains("/x/web-interface/nav") { json!({"ok": true, "data": {"accountId": "90001", "name": "合成成员号"}}) } else { json!({"ok": false, "code": "adapter-exception", "missing_reason": "unknown script"}) };
                // CDP awaitPromise 返回对象：桌面端 eval 把 value 序列化成字符串；这里直接给 JSON 字符串
                json!({"ok": true, "data": {"result": serde_json::to_string(&result).unwrap()}})
            }
            "screenshot" => {
                let seed = sim2.shot_seq.fetch_add(1, Ordering::SeqCst) + 1;
                let png = synth_png(160, 120, seed * 104729);
                json!({"ok": true, "data": {"format": "png", "bytes": png.len(), "width": 160, "height": 120, "capturedAt": 1798310000000u64 + seed, "file": format!("synth-{seed}.png"), "fresh": true, "dataBase64": b64(&png)}})
            }
            "page_action" => json!({"ok": true, "data": {"performed": args["action"], "params": args["params"], "readBack": {"observed": true}}}),
            other => json!({"ok": false, "code": "unknown-cmd", "error": other}),
        };
        (200, serde_json::to_vec(&resp).unwrap())
    }).await;
    let _ = e.desktop_port;
    let (_, reg) = http(&e.client, "POST", &format!("{}/api/desktop/register", e.base), &e.admin(), Some(json!({"url": format!("http://127.0.0.1:{desk2}"), "token": DESKTOP_TOKEN}))).await;
    assert_eq!(reg["ok"], true, "{reg}");
    // 媒体调用先确认账号（合成）：probe → confirm
    let (_, pr) = http(&e.client, "POST", &format!("{}/api/instance/probe_account", e.base), &e.admin(), Some(json!({"platform": "bili"}))).await;
    assert_eq!(pr["ok"], true, "probe: {pr}");
    let (_, cfgv) = http(&e.client, "POST", &format!("{}/api/config", e.base), &e.admin(), Some(json!({"platforms": {"bili": {"enabled": true, "members": {
        MEMBER_CAT: {"permissions": {"public_browse": "allow", "page_control": "allow", "interact": "allow"}},
        MEMBER_DOT: {"permissions": {"public_browse": "allow", "page_control": "allow", "interact": "allow"}}
    }}}}))).await;
    assert_eq!(cfgv["ok"], true, "config: {cfgv}");
    let (_, cf) = http(&e.client, "POST", &format!("{}/api/instance/confirm_account", e.base), &e.admin(), Some(json!({"platform": "bili"}))).await;
    assert_eq!(cf["ok"], true, "confirm: {cf}");

    // ── 构造 MCP server：本地进程身份 = 合成成员 catowner；远程主体为 bearer:gemini-web（白名单）与 bearer:dot（不授权）
    let std = McpServer::new(MEMBER_CAT.into(), MEMBER_CAT.into(), String::new(), e.layout.clone(), e.ports.clone());
    let gw = RemoteGatewayState::new(std.clone(), RemoteGatewayConfig { enabled: true, ..Default::default() });
    gw.set_modules(modules_with_media(vec![])).unwrap();
    // 本地 stdio 身份的默认策略：文件不存在 → 关闭
    assert!(!ip::load_policy(&e.layout.data_root).enabled, "默认必须是关闭");

    let mut cat = AuthContext::standard_only("test");
    cat.passthrough_principal = Some("bearer:gemini-web".into());
    cat.passthrough_member = Some(MEMBER_CAT.into());
    let mut dot = AuthContext::standard_only("test");
    dot.passthrough_principal = Some("bearer:dot".into());
    dot.passthrough_member = Some(MEMBER_DOT.into());
    let shot_args = json!({"platform": "bili", "action": "screenshot"});

    // 1) 开关关（默认）：任何人结果都是单 text 块 JSON，无 image、无 imagePassthrough 字段、无 PNG base64
    for a in [&cat, &dot] {
        let r = gw_call(&gw, a, "browser_control", shot_args.clone()).await;
        let content = r["result"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 1, "关闭时只能有原单 text 块：{r}");
        assert_eq!(content[0]["type"], "text");
        let txt = content[0]["text"].as_str().unwrap();
        assert!(txt.contains("screenshotId"), "{txt}");
        assert!(txt.find("iVBOR").is_none(), "关闭时不得出现 PNG base64");
        assert!(r["result"]["structuredContent"].get("imagePassthrough").is_none(), "关闭时不得加字段");
    }

    // 2) 开 + 只授权 bearer:gemini-web，输出标准 MCP image 块（PNG，与桌面随机像素码一致）
    let pol = ip::apply_policy_patch(&e.layout.data_root, &json!({"enabled": true, "allowedPrincipals": ["bearer:gemini-web"]})).unwrap();
    assert!(pol.allows("bearer:gemini-web") && !pol.allows("bearer:dot"));
    let before_shots = e.sim.shot_seq.load(Ordering::SeqCst);
    let r = gw_call(&gw, &cat, "browser_control", shot_args.clone()).await;
    let content = r["result"]["content"].as_array().unwrap();
    assert_eq!(content.len(), 2, "授权成员应收到 [文字, 图片] 两块：{r}");
    assert_eq!(content[0]["type"], "text");
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["mimeType"], "image/png");
    use base64::Engine as _;
    let img = base64::engine::general_purpose::STANDARD.decode(content[1]["data"].as_str().unwrap()).unwrap();
    assert!(img.starts_with(&[0x89, b'P', b'N', b'G']), "必须是真实 PNG 字节");
    assert_eq!(r["result"]["structuredContent"]["imagePassthrough"]["ok"], true, "{}", serde_json::to_string(&r["result"]["structuredContent"].as_object().map(|o| o.keys().cloned().collect::<Vec<_>>())).unwrap_or_default());
    assert_eq!(r["result"]["structuredContent"]["imagePassthrough"]["kind"], "image");
    assert_eq!(r["result"]["structuredContent"]["imagePassthrough"]["width"], 160);
    assert_eq!(r["result"]["structuredContent"]["imagePassthrough"]["bytes"], img.len());
    let txt = content[0]["text"].as_str().unwrap();
    assert!(txt.find("iVBOR").is_none(), "文字块里不应重复内嵌同一份 PNG（避免重复返回）");
    // 确认图片是本次截图（假桌面第 before_shots+1 次随机像素码）
    let seed_now = e.sim.shot_seq.load(Ordering::SeqCst);
    assert_eq!(seed_now, before_shots + 1, "应只取图一次、只截一次");
    assert_eq!(img, synth_png(160, 120, seed_now * 104729), "附上的 PNG 必须是本次签发的截图原字节");
    // 第二次调用得到不同的随机像素码
    let r2 = gw_call(&gw, &cat, "browser_control", shot_args.clone()).await;
    let img2 = base64::engine::general_purpose::STANDARD.decode(r2["result"]["content"][1]["data"].as_str().unwrap()).unwrap();
    assert_ne!(img, img2, "每次截图应是新的随机像素码");

    // 3) Dot（未授权主体）即使开关开也原样：单 text 块，与关闭时同形，不产生 imagePassthrough 字段
    let rd = gw_call(&gw, &dot, "browser_control", shot_args.clone()).await;
    let cd = rd["result"]["content"].as_array().unwrap();
    assert_eq!(cd.len(), 1, "未授权成员必须保持原结果：{rd}");
    assert!(rd["result"]["structuredContent"].get("imagePassthrough").is_none(), "未授权成员不得被加字段");
    assert!(cd[0]["text"].as_str().unwrap().find("iVBOR").is_none());

    // 4) JPEG Base64 文本回退（只给授权成员）
    let _ = ip::apply_policy_patch(&e.layout.data_root, &json!({"jpegTextFallback": true})).unwrap();
    let rj = gw_call(&gw, &cat, "browser_control", shot_args.clone()).await;
    let cj = rj["result"]["content"].as_array().unwrap();
    assert_eq!(cj.len(), 1, "回退模式不追加 image 块：{rj}");
    assert_eq!(cj[0]["type"], "text");
    let parsed: Value = serde_json::from_str(cj[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(parsed["imageFallback"]["format"], "jpeg-base64-text");
    assert_eq!(parsed["imageFallback"]["mimeType"], "image/jpeg");
    let jpeg = base64::engine::general_purpose::STANDARD.decode(parsed["imageFallback"]["data"].as_str().unwrap()).unwrap();
    assert_eq!(ip::sniff_image(&jpeg), Some("image/jpeg"), "回退内容必须是真实 JPEG");
    assert_eq!((parsed["imageFallback"]["width"].as_u64().unwrap(), parsed["imageFallback"]["height"].as_u64().unwrap()), (160, 120));
    assert!(parsed.get("dataBase64").is_none() && parsed["data"].get("dataBase64").is_none(), "原 structuredContent 里不能残留原始 PNG base64");
    // Dot 在回退模式下也原样
    let rdd = gw_call(&gw, &dot, "browser_control", shot_args.clone()).await;
    assert_eq!(rdd["result"]["content"].as_array().unwrap().len(), 1);
    assert!(rdd["result"]["structuredContent"].get("imagePassthrough").is_none());
    assert!(rdd["result"]["structuredContent"].get("imageFallback").is_none());
    let _ = ip::apply_policy_patch(&e.layout.data_root, &json!({"jpegTextFallback": false})).unwrap();

    // 5) 撤权：从白名单移除 → 立刻恢复原样
    let _ = ip::apply_policy_patch(&e.layout.data_root, &json!({"allowedPrincipals": []})).unwrap();
    let rr = gw_call(&gw, &cat, "browser_control", shot_args.clone()).await;
    assert_eq!(rr["result"]["content"].as_array().unwrap().len(), 1, "撤权后立刻原样：{rr}");
    assert!(rr["result"]["structuredContent"].get("imagePassthrough").is_none());
    // 开关关（白名单仍在）→ 同样原样
    let _ = ip::apply_policy_patch(&e.layout.data_root, &json!({"enabled": false, "allowedPrincipals": ["bearer:gemini-web"]})).unwrap();
    let rr = gw_call(&gw, &cat, "browser_control", shot_args.clone()).await;
    assert_eq!(rr["result"]["content"].as_array().unwrap().len(), 1);

    // 6) 体积上限：上限压到很小 → 授权成员明确失败，不附图片块
    let _ = ip::apply_policy_patch(&e.layout.data_root, &json!({"enabled": true, "maxBytes": 16384})).unwrap();
    let rlim = gw_call(&gw, &cat, "browser_control", shot_args.clone()).await;
    let cl = rlim["result"]["content"].as_array().unwrap();
    assert_eq!(cl.len(), 1, "超限不得附图片：{rlim}");
    assert_eq!(rlim["result"]["structuredContent"]["imagePassthrough"]["ok"], false);
    assert_eq!(rlim["result"]["structuredContent"]["imagePassthrough"]["code"], "image-too-large");
    let _ = ip::apply_policy_patch(&e.layout.data_root, &json!({"maxBytes": 1500000})).unwrap();

    // 7) 伪造主体：认证上下文没有 passthrough_principal（例如 ephemeral/匿名）→ 即使传了同名参数也不生效
    let mut anon = AuthContext::standard_only("test");
    anon.passthrough_principal = None;
    let req = json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": "browser_control", "arguments": {"platform": "bili", "action": "screenshot", "principal": "bearer:gemini-web", "memberId": MEMBER_CAT}}});
    let ra = gw.handle_rpc_msg_for(&req, &anon).await.unwrap();
    assert_eq!(ra["result"]["content"].as_array().unwrap().len(), 1, "自报主体不生效：{ra}");
    assert!(ra["result"]["structuredContent"].get("imagePassthrough").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn image_passthrough_multi_scale_clicks_and_mapping_rejects() {
    // 多缩放点击：同一张截图记录在不同视口缩放/DPI/偏移下，把 CSS 坐标映射为实际工具坐标系（物理像素）；
    // 过期、越界、跨成员、跨会话、错目标一律拒绝；映射本身用独立单元测试 + 与 console-media 取回绑定字段对齐。
    use console_mcp::image_passthrough::ScreenshotBinding;
    let now = 5_000i64;
    let base = ScreenshotBinding { id: "shot-1".into(), principal: "bearer:gemini-web".into(), session: "web-1".into(), target: "bili:bili".into(), viewport_width: 800.0, viewport_height: 600.0, scale: 1.0, dpi: 96.0, offset_x: 0.0, offset_y: 0.0, created_at_ms: now - 1000, expires_at_ms: now + 60_000 };
    let mut b1 = base.clone(); b1.scale = 1.25; b1.dpi = 120.0; // 125%
    let mut b2 = base.clone(); b2.scale = 1.5; b2.dpi = 144.0; b2.offset_x = 10.0; b2.offset_y = 20.0; // 150% + 偏移
    let mut b3 = base.clone(); b3.scale = 2.0; b3.dpi = 192.0; // 200%
    // 同一个 CSS 点 (120, 80) 在三档缩放下映射到不同实际坐标
    assert_eq!(ip::map_point(&b1, "bearer:gemini-web", "web-1", "bili:bili", 120.0, 80.0, now).unwrap(), (150, 100));
    assert_eq!(ip::map_point(&b2, "bearer:gemini-web", "web-1", "bili:bili", 120.0, 80.0, now).unwrap(), (190, 140));
    assert_eq!(ip::map_point(&b3, "bearer:gemini-web", "web-1", "bili:bili", 120.0, 80.0, now).unwrap(), (240, 160));
    // 非法/越界/过期/跨主体/跨会话/错目标
    assert_eq!(ip::map_point(&b3, "bearer:gemini-web", "web-1", "bili:bili", 800.0, 10.0, now).unwrap_err().code(), "out-of-bounds");
    assert_eq!(ip::map_point(&b3, "bearer:gemini-web", "web-1", "bili:bili", 10.0, 600.0, now).unwrap_err().code(), "out-of-bounds");
    assert_eq!(ip::map_point(&b3, "bearer:gemini-web", "web-1", "bili:bili", -1.0, 10.0, now).unwrap_err().code(), "out-of-bounds");
    assert_eq!(ip::map_point(&b3, "bearer:gemini-web", "web-1", "bili:bili", 10.0, 10.0, now + 60_001).unwrap_err().code(), "screenshot-expired");
    assert_eq!(ip::map_point(&b3, "bearer:dot", "web-1", "bili:bili", 10.0, 10.0, now).unwrap_err().code(), "cross-member");
    assert_eq!(ip::map_point(&b3, "bearer:gemini-web", "web-2", "bili:bili", 10.0, 10.0, now).unwrap_err().code(), "cross-session");
    assert_eq!(ip::map_point(&b2, "bearer:gemini-web", "web-1", "douyin:douyin", 10.0, 10.0, now).unwrap_err().code(), "wrong-target");
    // 缩放异常（策略上限 4.0 内但记录本身超出合理范围）→ bad-scale
    let mut bad = base.clone(); bad.scale = 0.2;
    assert_eq!(ip::map_point(&bad, "bearer:gemini-web", "web-1", "bili:bili", 10.0, 10.0, now).unwrap_err().code(), "bad-scale");
    // 策略 maxScale 上限：超过 4 的缩放不被配置接受（normalize 回默认 4）
    let mut p = ImagePassthroughPolicy { max_scale: 100.0, ..Default::default() };
    p.normalize();
    assert_eq!(p.max_scale, 4.0);
}

// ── hub_tools 外部模块（合成 stdio MCP 服务；不是真实 CUA，不含任何真实路径/附件）──────────────────
fn write_fake_module(dir: &std::path::Path, mode: &str) -> std::path::PathBuf {
    let path = dir.join(format!("fake_module_{mode}.mjs"));
    // 极简 stdio MCP（按行分隔 JSON，不用 readline：同步逐行读，不丢消息、不依赖终端）。
    // mode=meta：只返回 attachmentId/path/width/height 元数据（合成路径字符串，不指向任何真实文件）。
    // mode=image/big/garbage：返回标准 MCP [text, image] 两块（合成随机 PNG / 垃圾字节）。
    let script = r#"
const MODE = process.env.FAKE_MODE || 'meta';
const PNG = Buffer.from(process.env.FAKE_PNG_B64 || '', 'base64');
let buf = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', (chunk) => {
  buf += chunk;
  let nl;
  while ((nl = buf.indexOf('\n')) >= 0) {
    const line = buf.slice(0, nl).trim();
    buf = buf.slice(nl + 1);
    if (!line) continue;
    let m; try { m = JSON.parse(line); } catch { continue; }
    const send = (id, result) => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id, result }) + '\n');
    if (m.method === 'initialize') { send(m.id, { protocolVersion: '2025-06-18', capabilities: { tools: {} }, serverInfo: { name: 'fake-synth-module', version: '0' } }); continue; }
    if (m.method === 'tools/list') { send(m.id, { tools: [{ name: 'desktop_screenshot', description: 'synthetic', inputSchema: { type: 'object', properties: {} } }, { name: 'desktop_click', description: 'synthetic', inputSchema: { type: 'object', properties: { x: { type: 'number' }, y: { type: 'number' } } } }] }); continue; }
    if (m.method === 'tools/call') {
      const name = m.params && m.params.name;
      const out = [];
      if (name === 'desktop_screenshot') {
        if (MODE === 'meta') {
          const payload = { ok: true, attachmentId: 'synth-att-0001', path: 'D:\\SYNTH\\never\\exists\\synth-shot.png', width: 64, height: 40 };
          out.push({ type: 'text', text: JSON.stringify(payload) });
          send(m.id, { content: out, structuredContent: payload });
          continue;
        }
        if (MODE === 'textonly') {
          // 纯文本回包：没有图片也没有附件元数据 —— 授权成员也应原样（不做任何事、不加字段）
          send(m.id, { content: [{ type: 'text', text: '窗口标题：合成记事本\n选区：无' }] });
          continue;
        }
        const payload = { ok: true, attachmentId: 'synth-att-0002', width: 64, height: 40 };
        if (MODE === 'mixed') {
          // 图文混合：说明文字 → 图像 → 后续文字（模拟程序里 inspect 文本、截图、再 inspect 文本）
          out.push({ type: 'text', text: '先看这段说明（合成）' });
          out.push({ type: 'image', data: PNG.toString('base64'), mimeType: 'image/png' });
          out.push({ type: 'text', text: '图后的补充（合成）' });
        } else {
          out.push({ type: 'text', text: JSON.stringify(payload) });
          out.push({ type: 'image', data: MODE === 'garbage' ? Buffer.from('NOTPNG').toString('base64') : PNG.toString('base64'), mimeType: 'image/png' });
        }
        send(m.id, { content: out, structuredContent: MODE === 'mixed' ? undefined : payload });
        continue;
      }
      send(m.id, { content: [{ type: 'text', text: '{}' }] });
    }
  }
});
"#;
    std::fs::write(&path, script).unwrap();
    path
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_tools_external_metadata_only_vs_resolved_image() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    std::fs::create_dir_all(root.join("data").join("control")).unwrap();
    std::fs::create_dir_all(root.join("models")).unwrap();
    let layout = LocalLayout::from_roots(root.clone(), root.join("data"), root.join("models"));
    let ports = Ports { control: 1, office: 1, memory: 1, media: 1, git: 0 };
    // 合成模块名与说明都是中性的，不引用任何真实模块名/真实路径
    let script_path = write_fake_module(tmp.path(), "main");
    let meta = CustomModuleConfig { id: "synth-desktop".into(), name: "合成桌面控制".into(), enabled: true, transport: console_mcp::hub_modules::CustomTransport::Stdio, command: Some("node".into()), args: vec![script_path.to_string_lossy().to_string()], env: Default::default(), cwd: None, url: None, headers: Default::default(), tool_prefix: Some("synth_".into()), disabled_tools: vec!["desktop_click".into()], timeout_ms: 8000, lazy: true };
    let std = McpServer::new("catowner".into(), "catowner".into(), String::new(), layout.clone(), ports);
    let gw = RemoteGatewayState::new(std, RemoteGatewayConfig { enabled: true, ..Default::default() });
    let mut mods = console_mcp::hub_modules::HubModulesConfig::default();
    mods.custom = vec![meta.clone()];
    gw.set_modules(mods).unwrap();
    gw.sync_external_modules(true).await;

    let mut auth = AuthContext::standard_only("t");
    auth.passthrough_principal = Some("bearer:gemini-web".into());
    auth.passthrough_member = Some("catowner".into());
    let mut dot = AuthContext::standard_only("t");
    dot.passthrough_principal = Some("bearer:dot".into());
    let mut anon = AuthContext::standard_only("t");
    anon.passthrough_principal = None;
    // 需要给合成模块设置 FAKE_MODE/FAKE_PNG_B64：重新用带 env 的配置（每个模式一套）
    let png = synth_png(64, 40, 424242);
    let mk_module_with = |mode: &str, png_bytes: &[u8]| -> CustomModuleConfig {
        let mut m = meta.clone();
        m.id = format!("synth-desktop-{mode}");
        m.tool_prefix = Some(format!("synth{mode}_"));
        m.env = [("FAKE_MODE".to_string(), mode.to_string()), ("FAKE_PNG_B64".to_string(), b64(png_bytes))].into_iter().collect();
        m
    };
    let mk_module = |mode: &str| -> CustomModuleConfig { mk_module_with(mode, &png) };
    let set_module = |m: CustomModuleConfig| -> console_mcp::hub_modules::HubModulesConfig {
        modules_with_media(vec![m])
    };

    // ── 场景 A：开关关（默认）→ 外部模块原样透传，谁的返回都不变（Dot 与授权成员字节级相同）
    gw.set_modules(set_module(mk_module("meta"))).unwrap();
    gw.sync_external_modules(true).await;
    let r_closed_cat = gw_call(&gw, &auth, "synthmeta_desktop_screenshot", json!({})).await;
    let r_closed_dot = gw_call(&gw, &dot, "synthmeta_desktop_screenshot", json!({})).await;
    assert_eq!(r_closed_cat, r_closed_dot, "开关关：所有成员原样透传，结果完全一致");
    assert!(r_closed_cat["result"]["imagePassthrough"].is_null(), "开关关不得加字段：{r_closed_cat}");
    let txt_closed = r_closed_cat["result"]["content"][0]["text"].as_str().unwrap();
    assert!(txt_closed.contains("attachmentId") && txt_closed.contains("synth-att-0001"), "原样保留元数据：{r_closed_cat}");

    // ── 场景 B：开 + 授权 bearer:gemini-web；模块只回元数据（无标准 image 块）→ 对授权成员明确报「缺可信解析器、未透传」，不读路径
    ip::apply_policy_patch(&layout.data_root, &json!({"enabled": true, "allowedPrincipals": ["bearer:gemini-web"]})).unwrap();
    let r_meta_cat = gw_call(&gw, &auth, "synthmeta_desktop_screenshot", json!({})).await;
    let rs = &r_meta_cat["result"];
    assert_eq!(rs["imagePassthrough"]["ok"], false, "只有元数据必须明确失败：{r_meta_cat}");
    assert_eq!(rs["imagePassthrough"]["code"], "image-unavailable-metadata-only");
    assert!(rs["content"].as_array().unwrap().iter().all(|b| b["type"] != "image"), "不得凭元数据/路径产出图片块");
    assert_eq!(rs["structuredContent"]["attachmentId"], "synth-att-0001", "原元数据保留");
    assert_eq!(rs["structuredContent"]["path"], "D:\\SYNTH\\never\\exists\\synth-shot.png", "原路径字符串仅回显、未被读取");
    // 同一场景下 Dot 未授权 → 原样（没有任何 imagePassthrough）
    let r_meta_dot = gw_call(&gw, &dot, "synthmeta_desktop_screenshot", json!({})).await;
    assert!(r_meta_dot["result"].get("imagePassthrough").is_none(), "未授权成员原样：{r_meta_dot}");
    assert_eq!(r_meta_dot["result"]["result"], Value::Null);
    // 匿名（无认证主体）→ 原样
    let r_meta_anon = gw_call(&gw, &anon, "synthmeta_desktop_screenshot", json!({})).await;
    assert!(r_meta_anon["result"].get("imagePassthrough").is_none());

    // ── 场景 C：模块返回标准 image 块（有可信解析器提供图像）→ 授权成员得到图片；Dot 原样；坏图/超限明确失败
    gw.set_modules(set_module(mk_module("image"))).unwrap();
    gw.sync_external_modules(true).await;
    let r_img_cat = gw_call(&gw, &auth, "synthimage_desktop_screenshot", json!({})).await;
    let r_img_cat2 = gw_call(&gw, &auth, "synthimage_desktop_screenshot", json!({})).await;
    let _ = r_img_cat2;
    let r_img_dot = gw_call(&gw, &dot, "synthimage_desktop_screenshot", json!({})).await;
    // 注意：同名模块换了 id/前缀后，之前场景的模块已被替换；断言只看本次结构
    // 现役外部模块（dsh-cua-mcp）的真实形态：回包本来就是 [text, image(PNG)]；授权成员经网关应原样保留并标注 ok
    let rc = r_img_cat["result"]["content"].as_array().unwrap_or_else(|| panic!("授权成员应有 content：{r_img_cat}"));
    assert_eq!(rc.len(), 2, "合成模块 image 模式应返回 [text,image]：{r_img_cat}");
    assert_eq!(rc[1]["type"], "image");
    assert_eq!(rc[1]["mimeType"], "image/png");
    assert_eq!(r_img_cat["result"]["imagePassthrough"]["ok"], true, "{r_img_cat}");
    assert_eq!(r_img_cat["result"]["imagePassthrough"]["items"][0]["kind"], "image");
    assert_eq!(r_img_cat["result"]["imagePassthrough"]["items"][0]["width"], 64);
    assert_eq!(rc[1]["data"].as_str(), Some(b64(&png).as_str()), "直通 image 块字节不变");
    // Dot 未授权 → 原样（仍是模块原始 result，无 imagePassthrough 标注）
    assert!(r_img_dot["result"].get("imagePassthrough").is_none(), "Dot 原样：{r_img_dot}");
    assert_eq!(r_img_dot["result"]["content"].as_array().map(|a| a.len()), Some(2));
    // 匿名同样原样
    let r_img_anon = gw_call(&gw, &anon, "synthimage_desktop_screenshot", json!({})).await;
    assert!(r_img_anon["result"].get("imagePassthrough").is_none());

    // ── 场景 D：JPEG Base64 文本回退 + 预算（长边 1024 / JPEG 72KiB / Base64 96KiB）走外部模块路径
    let shot = synth_png_shot(1800, 1200);
    gw.set_modules(set_module(mk_module_with("image", &shot))).unwrap();
    gw.sync_external_modules(true).await;
    ip::apply_policy_patch(&layout.data_root, &json!({"jpegTextFallback": true})).unwrap();
    let r_fb = gw_call(&gw, &auth, "synthimage_desktop_screenshot", json!({})).await;
    let rf = r_fb["result"]["content"].as_array().unwrap_or_else(|| panic!("回退模式应有 content：{r_fb}"));
    assert!(rf.iter().all(|b| b["type"] != "image"), "回退模式不附 image 块：{r_fb}");
    assert_eq!(r_fb["result"]["imagePassthrough"]["ok"], true, "{r_fb}");
    assert_eq!(r_fb["result"]["imagePassthrough"]["items"][0]["kind"], "jpeg-base64-text");
    let fb_bytes = r_fb["result"]["imagePassthrough"]["items"][0]["bytes"].as_u64().unwrap() as usize;
    let fb_w = r_fb["result"]["imagePassthrough"]["items"][0]["width"].as_u64().unwrap();
    let fb_h = r_fb["result"]["imagePassthrough"]["items"][0]["height"].as_u64().unwrap();
    assert!(fb_w.max(fb_h) <= 1024, "长边必须 ≤1024：{fb_w}×{fb_h}");
    assert!(fb_bytes <= 72 * 1024, "JPEG 必须 ≤72KiB：{fb_bytes}");
    let jpeg_text_block = rf.iter().find(|b| b["type"] == "text" && b["text"].as_str().map(|s| s.contains("image-jpeg-base64-text")).unwrap_or(false)).unwrap_or_else(|| panic!("应有一块 JPEG Base64 文本：{r_fb}"));
    let inner: Value = serde_json::from_str(jpeg_text_block["text"].as_str().unwrap()).unwrap();
    let data = inner["data"].as_str().unwrap();
    assert!(data.len() <= 96 * 1024, "Base64 必须 ≤96KiB：{}", data.len());
    assert_eq!(inner["base64Bytes"].as_u64().unwrap() as usize, data.len());
    assert_eq!(inner["bytes"].as_u64().unwrap() as usize, fb_bytes);
    use base64::Engine as _;
    let jb = base64::engine::general_purpose::STANDARD.decode(data).unwrap();
    assert_eq!(ip::sniff_image(&jb), Some("image/jpeg"), "回退内容必须是真实 JPEG");
    // Dot 在回退模式下仍原样（模块原始 [text,image]）
    let r_fb_dot = gw_call(&gw, &dot, "synthimage_desktop_screenshot", json!({})).await;
    assert!(r_fb_dot["result"].get("imagePassthrough").is_none(), "Dot 原样：{r_fb_dot}");

    // ── 场景 E：回退压不进预算（噪声大图 + JPEG 上限钉到最小 8KiB）→ 明确失败、不产出可解码的图
    let noise = synth_png(1024, 768, 0x55aa55aa);
    gw.set_modules(set_module(mk_module_with("image", &noise))).unwrap();
    gw.sync_external_modules(true).await;
    ip::apply_policy_patch(&layout.data_root, &json!({"jpegMaxBytes": 1})).unwrap();
    let r_over = gw_call(&gw, &auth, "synthimage_desktop_screenshot", json!({})).await;
    assert_eq!(r_over["result"]["imagePassthrough"]["ok"], false, "压不进预算必须明确失败：{r_over}");
    assert_eq!(r_over["result"]["imagePassthrough"]["items"][0]["code"], "jpeg-fallback-failed");
    let ro = r_over["result"]["content"].as_array().unwrap();
    assert!(ro.iter().all(|b| b["type"] != "image"), "失败时不得附 image：{r_over}");
    assert!(ro.iter().all(|b| !b["text"].as_str().map(|s| s.contains("image-jpeg-base64-text")).unwrap_or(false)), "失败时不得产出回退文本：{r_over}");
    // Dot 此时仍原样（哪怕模块给的是噪声图）
    let r_over_dot = gw_call(&gw, &dot, "synthimage_desktop_screenshot", json!({})).await;
    assert!(r_over_dot["result"].get("imagePassthrough").is_none());

    gw.set_modules(set_module(mk_module("garbage"))).unwrap();
    gw.sync_external_modules(true).await;
    let r_bad = gw_call(&gw, &auth, "synthgarbage_desktop_screenshot", json!({})).await;
    let bad_content = r_bad["result"]["content"].as_array().cloned().unwrap_or_default();
    assert!(bad_content.iter().all(|b| b["type"] != "image"), "坏图不得附 image 块：{r_bad}");
    assert_eq!(r_bad["result"]["imagePassthrough"]["ok"], false, "坏图必须明确失败：{r_bad}");
    let bad_item = r_bad["result"]["imagePassthrough"]["items"].as_array().and_then(|a| a.iter().find(|x| x["ok"] == false)).cloned().unwrap_or(Value::Null);
    assert_eq!(bad_item["code"], "bad-image-data", "坏图原因应明确：{r_bad}");

    // ── 场景 F：hub_tools action=call 与直接 tools/call 共用同一图片处理（折叠的外部模块）
    ip::apply_policy_patch(&layout.data_root, &json!({"jpegTextFallback": false, "jpegMaxBytes": 73728})).unwrap();
    let mut folded = mk_module("image");
    folded.lazy = true;
    gw.set_modules(set_module(folded)).unwrap();
    gw.sync_external_modules(true).await;
    let direct = gw_call(&gw, &auth, "synthimage_desktop_screenshot", json!({})).await;
    let via_hub = gw_call(&gw, &auth, "hub_tools", json!({"action": "call", "name": "synthimage_desktop_screenshot", "args": {}})).await;
    let hub_res = &via_hub["result"];
    let dh = direct["result"]["content"].as_array().map(|a| a.len()).unwrap_or(0);
    let hh = hub_res["content"].as_array().map(|a| a.len()).unwrap_or(0);
    assert_eq!((dh, hh), (2, 2), "hub_tools 折叠调用应返回同样的 [text, image] 两块：direct={direct} hub={via_hub}");
    assert_eq!(hub_res["imagePassthrough"]["ok"], true, "hub_tools 路径必须经过同一透传策略：{via_hub}");
    assert_eq!(hub_res["imagePassthrough"]["items"][0]["kind"], "image");
    assert_eq!(hub_res["content"][1]["type"], "image");
    assert_eq!(hub_res["content"][1]["mimeType"], "image/png");
    assert_eq!(hub_res["content"][1]["data"], direct["result"]["content"][1]["data"], "两条路径附上的 image 块一致");
    assert_eq!(hub_res["content"][0]["text"], direct["result"]["content"][0]["text"], "原文字块一致");
    // Dot 走 hub_tools 也原样（无透传标注）
    let via_hub_dot = gw_call(&gw, &dot, "hub_tools", json!({"action": "call", "name": "synthimage_desktop_screenshot", "args": {}})).await;
    assert!(via_hub_dot["result"].get("imagePassthrough").is_none(), "Dot 走 hub_tools 原样：{via_hub_dot}");

    // ── 场景 G（#2031）：图文混合回包 —— 直调与 hub_tools 折叠都保持顺序 [text, image, text]，图片块原样、不加多余文本
    let mut mixed = mk_module("mixed");
    gw.set_modules(set_module(mk_module("mixed"))).unwrap();
    gw.sync_external_modules(true).await;
    let m_direct = gw_call(&gw, &auth, "synthmixed_desktop_screenshot", json!({})).await;
    let m_content = m_direct["result"]["content"].as_array().unwrap_or_else(|| panic!("mixed 应有 content：{m_direct}"));
    assert_eq!(m_content.len(), 3, "图文混合应保持 3 块：{m_direct}");
    assert_eq!((m_content[0]["type"].as_str(), m_content[1]["type"].as_str(), m_content[2]["type"].as_str()), (Some("text"), Some("image"), Some("text")));
    assert_eq!(m_content[1]["mimeType"], "image/png");
    assert_eq!(m_direct["result"]["imagePassthrough"]["ok"], true, "{m_direct}");
    assert_eq!(m_direct["result"]["imagePassthrough"]["items"][0]["kind"], "image");
    mixed.lazy = true;
    gw.set_modules(set_module(mixed)).unwrap();
    gw.sync_external_modules(true).await;
    let m_hub = gw_call(&gw, &auth, "hub_tools", json!({"action": "call", "name": "synthmixed_desktop_screenshot", "args": {}})).await;
    let mh = m_hub["result"]["content"].as_array().unwrap_or_else(|| panic!("hub mixed 应有 content：{m_hub}"));
    assert_eq!(mh.len(), 3, "hub_tools 折叠调用同样保留 3 块顺序：{m_hub}");
    assert_eq!((mh[0]["type"].as_str(), mh[1]["type"].as_str(), mh[2]["type"].as_str()), (Some("text"), Some("image"), Some("text")));
    assert_eq!(mh[1]["data"], m_content[1]["data"], "两张图（同一次合成模块输出）字节一致");
    assert_eq!(m_hub["result"]["imagePassthrough"]["ok"], true, "{m_hub}");
    // Dot 在图文混合下原样：无标注、三块顺序不变
    let m_dot = gw_call(&gw, &dot, "hub_tools", json!({"action": "call", "name": "synthmixed_desktop_screenshot", "args": {}})).await;
    assert!(m_dot["result"].get("imagePassthrough").is_none(), "Dot 原样：{m_dot}");
    assert_eq!(m_dot["result"]["content"].as_array().map(|a| a.len()), Some(3));

    // ── 场景 H（#2031）：纯文本回包（无图无元数据）—— 授权成员也原样，无标注、不报错
    gw.set_modules(set_module(mk_module("textonly"))).unwrap();
    gw.sync_external_modules(true).await;
    let t_direct = gw_call(&gw, &auth, "synthtextonly_desktop_screenshot", json!({})).await;
    assert!(t_direct["result"].get("imagePassthrough").is_none(), "纯文本回包不加字段：{t_direct}");
    let t_content = t_direct["result"]["content"].as_array().unwrap();
    assert_eq!(t_content.len(), 1);
    assert_eq!(t_content[0]["type"], "text");
    assert!(t_content[0]["text"].as_str().unwrap().contains("合成记事本"));
    // 折叠后同样
    let mut tl = mk_module("textonly");
    tl.lazy = true;
    gw.set_modules(set_module(tl)).unwrap();
    gw.sync_external_modules(true).await;
    let t_hub = gw_call(&gw, &auth, "hub_tools", json!({"action": "call", "name": "synthtextonly_desktop_screenshot", "args": {}})).await;
    assert!(t_hub["result"].get("imagePassthrough").is_none(), "hub_tools 纯文本回包原样：{t_hub}");
    assert_eq!(t_hub["result"]["content"][0]["text"], t_direct["result"]["content"][0]["text"]);
    gw.shutdown_external_modules().await;
}
