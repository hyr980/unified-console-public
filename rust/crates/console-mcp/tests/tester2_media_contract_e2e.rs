//! tester2 增量验证：MCP 媒体工具契约 + 跨层身份转发（真实 McpServer + 真实 console-media）。
//! 全部使用临时目录、随机端口、隔离实例与合成数据；无真实外发/投稿/点赞/唤醒。
//! 运行：`cargo test -p console-mcp --test tester2_media_contract_e2e`。

use console_mcp::server::McpServer;
use console_shared::env::{LocalLayout, Ports};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const INTERNAL_TOKEN: &str = "tester2-media-internal-token-0123456789";
const DESKTOP_TOKEN: &str = "tester2-desktop-token-0123456789";
const ROSTER: &[&str] = &["alpha", "beta", "gamma", "delta"];

/// 定位同 target 配置下已构建的 console-media.exe（供跨层真实隔离实例使用）。
fn exe_path() -> String {
    let target = std::env::var("CARGO_TARGET_DIR").unwrap_or_else(|_| {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target").to_string_lossy().into_owned()
    });
    let candidate = std::path::PathBuf::from(&target).join("debug").join("console-media.exe");
    assert!(candidate.is_file(), "请先构建 console-media 二进制：cargo build -p console-media --bin console-media（期望 {}）", candidate.display());
    candidate.to_string_lossy().into_owned()
}

fn find_bytes(h: &[u8], n: &[u8]) -> Option<usize> {
    h.windows(n.len()).position(|w| w == n)
}

/// 极简本地 HTTP 桩：返回 (status, json_body)，记录收到的 (method, path, headers, body)。
async fn serve_http<F>(f: F) -> (u16, Arc<Mutex<Vec<(String, String, HashMap<String, String>, Vec<u8>)>>>)
where
    F: Fn(&str, &str, &HashMap<String, String>, &[u8]) -> (u16, Value) + Send + Sync + 'static,
{
    let f = Arc::new(f);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { break };
            let f = f.clone();
            let seen = seen2.clone();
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
                    if let Some((k, v)) = l.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                    }
                }
                let body = buf[pos + 4..].to_vec();
                seen.lock().unwrap().push((method.clone(), path.clone(), headers.clone(), body.clone()));
                let (status, out) = f(&method, &path, &headers, &body);
                let bytes = out.to_string().into_bytes();
                let head = format!("HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len());
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&bytes).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    (port, seen)
}

struct MediaProc {
    child: Child,
    base: String,
}

impl Drop for MediaProc {
    fn drop(&mut self) { let _ = self.child.kill(); let _ = self.child.wait(); }
}

/// 启动真实隔离 console-media + 假桌面（只回合成结果，不触碰真实平台）。
async fn start_isolated_media(tmp: &TempDir, desktop_port: u16) -> MediaProc {
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(data_dir.join("control")).unwrap();
    std::fs::write(data_dir.join("control").join("internal.token"), INTERNAL_TOKEN).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let exe = exe_path();
    let child = Command::new(exe)
        .env("MEDIA_PORT", port.to_string())
        .env("MEDIA_DATA_DIR", &data_dir)
        .env("CONSOLE_DATA_ROOT", &data_dir)
        .env("MEDIA_P4_SYNTHETIC_QUERIES", "")
        .stdout(Stdio::null()).stderr(Stdio::null())
        .spawn().unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{port}");
    let mut up = false;
    for _ in 0..100 {
        if let Ok(r) = client.get(format!("{base}/health")).send().await {
            if r.status().is_success() { up = true; break; }
        }
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    }
    assert!(up, "隔离 console-media 没有在 {base} 起来");
    let reg = client.post(format!("{base}/api/desktop/register"))
        .header("x-console-internal", INTERNAL_TOKEN)
        .json(&json!({"url": format!("http://127.0.0.1:{desktop_port}"), "token": DESKTOP_TOKEN}))
        .send().await.unwrap();
    assert!(reg.status().is_success(), "desktop register 失败");
    let hb = client.post(format!("{base}/internal/heartbeat"))
        .header("x-console-internal", INTERNAL_TOKEN)
        .json(&json!({"roster": ROSTER}))
        .send().await.unwrap();
    assert!(hb.status().is_success(), "heartbeat 失败");
    MediaProc { child, base }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn media_tool_contract_and_cross_layer_identity_enforcement() {
    let tmp = TempDir::new().unwrap();
    let empty_ext_root = tmp.path().join("no-extensions-here");
    std::fs::create_dir_all(&empty_ext_root).unwrap();
    std::env::set_var("UC_EXTENSIONS_DIR", &empty_ext_root);
    let ws = tmp.path().join("office-ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::env::set_var("CONSOLE_WORKSPACE", &ws);
    std::env::set_var("CONSOLE_AGENT_ID", "alpha");
    let data_root = tmp.path().join("local").join("data");
    let layout = LocalLayout::from_roots(tmp.path().to_path_buf(), data_root.clone(), tmp.path().join("local").join("models"));
    layout.ensure_dirs().unwrap();
    std::fs::create_dir_all(layout.control_dir()).unwrap();
    std::fs::write(layout.control_dir().join("internal.token"), INTERNAL_TOKEN).unwrap();

    // ── 1. MCP 工具契约：折叠 + tool_schema + 枚举 + 禁语/边界提醒 ──
    let ports = Ports { control: 0, office: 0, memory: 0, media: 0, git: 0 };
    let mcp = McpServer::new("alpha".into(), "alpha".into(), String::new(), layout.clone(), ports);

    let list = mcp.handle_rpc(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).await.unwrap();
    let tools = list["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    for folded in ["media_call", "media_ops", "browser_control"] {
        assert!(!names.contains(&folded), "{folded} 应被折叠，不出现在 tools/list");
    }
    assert_eq!(names.len(), console_mcp::tools::ORDINARY_RESIDENT.len(), "tools/list 应匹配普通常驻表：{names:?}");

    async fn tool_def(mcp: &McpServer, name: &str) -> Value {
        let r = mcp.handle_rpc(&json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": "tool_schema", "arguments": {"name": name}}
        })).await.unwrap();
        let sc = &r["result"]["structuredContent"];
        assert_eq!(sc["ok"], true, "tool_schema({name}) 应查到 {name}: {sc}");
        assert_eq!(sc["resident"], false, "{name} 应是非驻留工具");
        assert_eq!(sc["tool"]["name"], name);
        sc["tool"].clone()
    }

    let mc = tool_def(&mcp, "media_call").await;
    let mo = tool_def(&mcp, "media_ops").await;
    let bc = tool_def(&mcp, "browser_control").await;
    let ops: Vec<&str> = mc["inputSchema"]["properties"]["op"]["enum"].as_array().unwrap()
        .iter().map(|v| v.as_str().unwrap()).collect();
    for required in ["assigned_tasks","dm_read","dm_reply","follow","unfollow","block_user","remove_follower","chat_attachment","current_audio_text","comment_post","comment_reply","dm_send","group_send","interact_share","interact_coin","interact_like","interact_favorite","creation_submit","user_videos", "comments_replies", "video_seek", "p4:messages_list", "p4:group_list", "p4:danmaku"] {
        assert!(ops.contains(&required), "media_call.op 枚举缺 {required}: {ops:?}");
    }
    let actions: Vec<&str> = bc["inputSchema"]["properties"]["action"]["enum"].as_array().unwrap()
        .iter().map(|v| v.as_str().unwrap()).collect();
    for required in ["wait", "navigate", "upload"] {
        assert!(actions.contains(&required), "browser_control.action 枚举缺 {required}: {actions:?}");
    }
    let mc_desc = mc["description"].as_str().unwrap();
    for word in ["涉政", "色情", "仇恨", "骚扰辱骂", "隐私", "存疑"] {
        assert!(mc_desc.contains(word), "media_call 描述缺禁语/边界词 {word}: {mc_desc}");
    }
    let mo_desc = mo["description"].as_str().unwrap();
    let bc_desc = bc["description"].as_str().unwrap();
    assert!(mo_desc.contains("未在真实站点验证") && mo_desc.contains("不可用"), "media_ops 描述缺能力边界提醒");
    assert!(
        bc_desc.contains("不得绕过发送/发布权限")
            && bc_desc.contains("不提供脚本、任意网络请求或凭据导出")
            && bc_desc.contains("发送/发布/私信不在通用点击里"),
        "browser_control 描述缺边界提醒"
    );
    assert!(bc["inputSchema"]["properties"]["action"]["description"].as_str().unwrap().contains("upload-unavailable"),
        "browser_control.upload 参数说明应含 upload-unavailable 边界提醒");

    // ── 2. 跨层：MCP 转发 header/body 形状 + CONSOLE_AGENT_ID 注入 ──
    let (fake_port, seen) = serve_http(|_m, path, _h, _b| {
        if path == "/api/media_call" {
            (200, json!({"ok": true, "code": "synthetic-fake-media", "source": "fake-http"}))
        } else {
            (404, json!({"ok": false, "error": "unknown path"}))
        }
    }).await;
    let fake_ports = Ports { control: 0, office: 0, memory: 0, media: fake_port, git: 0 };
    let mcp_fake = McpServer::new("alpha".into(), "alpha".into(), String::new(), layout.clone(), fake_ports);
    let r = mcp_fake.handle_rpc(&json!({
        "jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": {"name": "media_call", "arguments": {
            "platform": "bili", "op": "p4:messages_list",
            "memberId": "delta", "args": {"limit": 5}
        }}
    })).await.unwrap();
    assert_eq!(r["result"]["structuredContent"]["ok"], true, "{r}");
    let captured = seen.lock().unwrap().clone();
    assert_eq!(captured.len(), 1, "应只收到一次转发请求");
    let (method, path, headers, body) = &captured[0];
    assert_eq!(method, "POST");
    assert_eq!(path, "/api/media_call");
    assert_eq!(headers.get("x-console-member").map(String::as_str), Some("alpha"),
        "成员身份必须由 CONSOLE_AGENT_ID 注入，不得被 body 自报 memberId 影响");
    assert_eq!(headers.get("x-console-internal").map(String::as_str), Some(INTERNAL_TOKEN));
    let forwarded: Value = serde_json::from_slice(body).unwrap();
    assert_eq!(forwarded["platform"], "bili");
    assert_eq!(forwarded["op"], "p4:messages_list");
    assert_eq!(forwarded["args"]["limit"], 5);
    assert!(forwarded.get("memberId").is_none() && forwarded.get("agentId").is_none(),
        "body 不得夹带自报身份：{forwarded}");

    // ── 3. 跨层到真实隔离 console-media：无权限→policy-deny，未验证→capability-unverified ──
    // 假桌面：仅响应 instances/eval；所有 eval 返回合成结果（本用例只触达闸门前的拒绝路径）。
    let (desktop_port, desktop_calls) = serve_http(|_m, path, _h, body| {
        if path != "/cmd" { return (404, json!({"ok": false})); }
        let b: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        if b["token"].as_str() != Some(DESKTOP_TOKEN) { return (401, json!({"ok": false})); }
        match b["cmd"].as_str().unwrap_or("") {
            "instances" => (200, json!({"ok": true, "data": {"bili": {"alive": true, "url": "http://127.0.0.1:18421/bili/", "zone": "public", "accountId": "10001"}}})),
            // account_identity 固定只读脚本（owner/bind 的服务端核验）：返回当前登录的稳定账号 10001；
            // 其它脚本返回合成 {}（本用例只触达闸门前的拒绝路径）。
            "eval" => {
                let script = b["args"]["script"].as_str().unwrap_or("");
                let v = if script.contains("/x/web-interface/nav") {
                    json!({"ok": true, "data": {"accountId": "10001", "name": "合成B站号", "avatar": ""}})
                } else {
                    json!({"ok": true, "data": {}})
                };
                (200, json!({"ok": true, "data": {"result": serde_json::to_string(&v.to_string()).unwrap()}}))
            }
            _ => (200, json!({"ok": false, "code": "unknown-cmd"})),
        }
    }).await;
    let media = start_isolated_media(&tmp, desktop_port).await;
    let mcp_real = McpServer::new(
        "alpha".into(), "alpha".into(), String::new(), layout.clone(),
        Ports { control: 0, office: 0, memory: 0, media: media.base.trim_start_matches("http://127.0.0.1:").parse().unwrap(), git: 0 },
    );

    // 默认配置所有成员所有权限点 deny → 即使调用方尝试自报 memberId=alpha，也必须按真实身份裁决
    let deny = mcp_real.handle_rpc(&json!({
        "jsonrpc": "2.0", "id": 4, "method": "tools/call",
        "params": {"name": "media_call", "arguments": {
            "platform": "bili", "op": "p4:messages_list", "memberId": "alpha", "args": {}
        }}
    })).await.unwrap();
    let sc = &deny["result"]["structuredContent"];
    assert_eq!(sc["ok"], false, "默认拒绝不得假成功：{sc}");
    assert_eq!(sc["code"], "policy-deny", "应因默认 deny 被拒：{sc}");

    // 通过内部配置给 alpha 授予 private_content=allow，但 P4 能力仍未验证 → capability-unverified
    let cfg = reqwest::Client::new()
        .post(format!("{}/api/config", media.base))
        .header("x-console-internal", INTERNAL_TOKEN)
        .json(&json!({"platforms": {"bili": {"enabled": true,
            "members": {"alpha": {"permissions": {"public_browse": "allow", "private_content": "allow"}}}}}}))
        .send().await.unwrap();
    assert!(cfg.status().is_success(), "配置注入失败");
    // 本人账号经服务端核验后绑定（假桌面登录 10001）；通用 config 不再接受直接写 ownerUids。
    let owner = reqwest::Client::new()
        .post(format!("{}/api/owner/bind", media.base))
        .header("x-console-internal", INTERNAL_TOKEN)
        .json(&json!({"platform": "bili", "ownerUids": ["10001"]}))
        .send().await.unwrap();
    assert!(owner.status().is_success(), "本人账号核验绑定失败");
    let unverified = mcp_real.handle_rpc(&json!({
        "jsonrpc": "2.0", "id": 5, "method": "tools/call",
        "params": {"name": "media_call", "arguments": {"platform": "bili", "op": "p4:messages_list", "args": {}}}
    })).await.unwrap();
    let sc = &unverified["result"]["structuredContent"];
    assert_eq!(sc["ok"], false, "未验证能力不得假成功：{sc}");
    assert_eq!(sc["code"], "capability-unverified", "应返回 capability-unverified：{sc}");
    assert_eq!(sc["verification"], "unverified", "{sc}");
    // P4 闸门拒绝前不得发起上游 eval：owner/bind 的账号核验（account_identity）是合法的一次只读身份核验，不计入；
    // 除它之外不应出现任何 eval（尤其 p4 只读模板脚本）。
    let eval_scripts: Vec<String> = desktop_calls.lock().unwrap().iter().filter_map(|(_, _, _, b)| {
        let v: Value = serde_json::from_slice(b).unwrap_or(Value::Null);
        if v["cmd"].as_str() == Some("eval") { Some(v["args"]["script"].as_str().unwrap_or("").to_string()) } else { None }
    }).collect();
    assert!(eval_scripts.iter().all(|s| s.contains("/x/web-interface/nav")), "P4 闸门拒绝前不得发起上游查询 eval（仅允许 owner/bind 的 account_identity 核验）：{eval_scripts:?}");

    // 无 CONSOLE_AGENT_ID 的 MCP 实例必须直接 no-identity（不代填身份）
    let no_id = McpServer::new(String::new(), String::new(), String::new(), layout,
        Ports { control: 0, office: 0, memory: 0, media: fake_port, git: 0 });
    let r = no_id.handle_rpc(&json!({
        "jsonrpc": "2.0", "id": 6, "method": "tools/call",
        "params": {"name": "media_call", "arguments": {"platform": "bili", "op": "p4:messages_list"}}
    })).await.unwrap();
    assert_eq!(r["result"]["structuredContent"]["code"], "no-identity", "{r}");
    assert_eq!(seen.lock().unwrap().len(), 1, "无身份时不得向媒体服务发请求");
}
