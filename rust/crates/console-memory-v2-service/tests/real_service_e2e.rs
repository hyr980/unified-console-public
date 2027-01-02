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

fn spawn_http_server(
    data_dir: &Path,
    anchor_dir: &Path,
    extra_args: &[&str],
) -> (ChildGuard, String) {
    let ready_file = data_dir.join("server-ready.txt");
    let _ = std::fs::remove_file(&ready_file);

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_console-memory-v2-http"));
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

#[test]
fn loopback_bind_guard_rejects_external_and_daily_ports() {
    assert!(parse_loopback_bind("127.0.0.1:0").is_ok());
    assert!(parse_loopback_bind("127.0.0.1:19421").is_ok());
    assert!(parse_loopback_bind("localhost:19422").is_ok());
    assert!(parse_loopback_bind("0.0.0.0:19421").is_err());
    assert!(parse_loopback_bind("192.168.1.10:19421").is_err());
    assert!(parse_loopback_bind("127.0.0.1:19395").is_err());
    assert!(parse_loopback_bind("127.0.0.1:8787").is_err());
}

#[test]
fn http_health_and_v2_prefix() {
    let tmp = TempDir::new().unwrap();
    let (_srv, addr) =
        spawn_http_server(&tmp.path().join("data"), &tmp.path().join("anchors"), &[]);

    let r1 = send_http(&addr, "GET", "/health", &[], "");
    assert_eq!(r1.status, 200);
    assert_eq!(r1.json()["ok"], true);

    let r2 = send_http(&addr, "GET", "/v2/health", &[], "");
    assert_eq!(r2.status, 200);
    assert_eq!(r2.json()["ok"], true);
}

#[test]
fn http_full_memory_lifecycle_string_ids() {
    let tmp = TempDir::new().unwrap();
    let (_srv, addr) = spawn_http_server(
        &tmp.path().join("data"),
        &tmp.path().join("anchors"),
        &["--allow-write", "--allow-forget"],
    );

    // 1. Remember (creates ST-... string ID)
    let rem = send_http(
        &addr,
        "POST",
        "/v2/remember",
        &[],
        &json!({ "body": "initial synthetic memory alpha" }).to_string(),
    );
    assert_eq!(rem.status, 200, "remember body: {}", rem.body);
    let rem_j = rem.json();
    assert_eq!(rem_j["ok"], true);
    let st_id = rem_j["item"]["id"]
        .as_str()
        .expect("remember must return string id")
        .to_string();
    assert!(st_id.starts_with("ST-"), "expected ST- prefix, got {st_id}");

    // 2. Get and Card via string ID
    let got = send_http(&addr, "GET", &format!("/v2/get?id={st_id}"), &[], "");
    assert_eq!(got.status, 200);
    let got_j = got.json();
    assert_eq!(got_j["id"], st_id);
    assert_eq!(got_j["body"], "initial synthetic memory alpha");

    let card = send_http(&addr, "GET", &format!("/card?id={st_id}"), &[], "");
    assert_eq!(card.status, 200);
    assert_eq!(card.json()["id"], st_id);

    // 3. List & Recall
    let list = send_http(&addr, "GET", "/v2/list", &[], "");
    assert_eq!(list.status, 200);
    assert!(list.json()["items"].as_array().unwrap().len() >= 1);

    let recall = send_http(
        &addr,
        "POST",
        "/v2/recall",
        &[],
        &json!({ "query": "alpha" }).to_string(),
    );
    assert_eq!(recall.status, 200);
    assert_eq!(recall.json()["ok"], true);

    // 4. Edit (creates new version)
    let edited = send_http(
        &addr,
        "POST",
        "/v2/edit",
        &[],
        &json!({ "id": st_id, "body": "edited synthetic memory alpha v2" }).to_string(),
    );
    assert_eq!(edited.status, 200, "edit body: {}", edited.body);
    let edited_j = edited.json();
    assert_eq!(edited_j["item"]["version"], 2);

    // 5. Heat (does NOT bump version)
    let out_of_range = send_http(
        &addr,
        "POST",
        "/v2/heat",
        &[],
        &json!({ "id": st_id, "heat": 88.5 }).to_string(),
    );
    assert_eq!(out_of_range.status, 400, "old raw heat must be rejected: {}", out_of_range.body);
    let heat = send_http(
        &addr,
        "POST",
        "/v2/heat",
        &[],
        &json!({ "id": st_id, "heat": 0.885 }).to_string(),
    );
    assert_eq!(heat.status, 200, "heat body: {}", heat.body);
    let after_heat = send_http(&addr, "GET", &format!("/v2/get?id={st_id}"), &[], "");
    assert_eq!(after_heat.json()["version"], 2);

    // 6. Promote ST -> LT; old ST-... remains resolvable as alias
    let promoted = send_http(
        &addr,
        "POST",
        "/v2/promote",
        &[],
        &json!({ "id": st_id, "prefix": "LT" }).to_string(),
    );
    assert_eq!(promoted.status, 200, "promote body: {}", promoted.body);
    let lt_id = promoted.json()["item"]["id"]
        .as_str()
        .expect("promote must return string id")
        .to_string();
    assert!(lt_id.starts_with("LT-"), "expected LT- prefix, got {lt_id}");

    let alias_get = send_http(&addr, "GET", &format!("/v2/get?id={st_id}"), &[], "");
    assert_eq!(alias_get.status, 200);
    assert_eq!(alias_get.json()["id"], lt_id);

    // 7. History & Restore using string VR-... historyId
    let hist = send_http(&addr, "GET", &format!("/v2/items/{lt_id}/history"), &[], "");
    assert_eq!(hist.status, 200, "history body: {}", hist.body);
    let versions = hist.json()["items"].as_array().unwrap().clone();
    assert!(versions.len() >= 2);
    let v1_entry = versions
        .iter()
        .find(|v| v["version"] == 1)
        .expect("expected version 1 in history");
    let v1_hist_id = v1_entry["historyId"]
        .as_str()
        .expect("historyId must be string")
        .to_string();
    assert!(
        v1_hist_id.starts_with("VR-"),
        "expected VR- historyId, got {v1_hist_id}"
    );

    let restored = send_http(
        &addr,
        "POST",
        &format!("/v2/items/{lt_id}/history/restore"),
        &[],
        &json!({ "historyId": v1_hist_id }).to_string(),
    );
    assert_eq!(restored.status, 200, "restore body: {}", restored.body);
    let restored_j = restored.json();
    assert_eq!(restored_j["item"]["body"], "initial synthetic memory alpha");
    let restore_commit_id = restored_j["commitId"]
        .as_str()
        .expect("restore should return commitId")
        .to_string();
    assert!(restore_commit_id.starts_with("CM-"));

    // 8. Undo commit
    let undone = send_http(
        &addr,
        "POST",
        "/v2/commits/undo",
        &[],
        &json!({ "commitId": restore_commit_id }).to_string(),
    );
    assert_eq!(undone.status, 200, "undo body: {}", undone.body);

    // 9. Export
    let exported = send_http(&addr, "POST", "/v2/export", &[], "{}");
    assert_eq!(exported.status, 200, "export body: {}", exported.body);
    assert_eq!(exported.json()["ok"], true);

    // 10. Forget requires explicit: true
    let forget_denied = send_http(
        &addr,
        "POST",
        "/v2/forget",
        &[],
        &json!({ "id": lt_id, "explicit": false }).to_string(),
    );
    assert_ne!(forget_denied.status, 200);

    let forget_ok = send_http(
        &addr,
        "POST",
        "/v2/forget",
        &[],
        &json!({ "id": lt_id, "explicit": true }).to_string(),
    );
    assert_eq!(forget_ok.status, 200, "forget body: {}", forget_ok.body);

    let after_forget = send_http(&addr, "GET", &format!("/v2/get?id={lt_id}"), &[], "");
    assert_eq!(after_forget.status, 410);
    assert_eq!(after_forget.json()["code"], "forgotten");
}

#[test]
fn http_rejects_legacy_numeric_ids_bad_routes_and_wrong_methods() {
    let tmp = TempDir::new().unwrap();
    let (_srv, addr) =
        spawn_http_server(&tmp.path().join("data"), &tmp.path().join("anchors"), &[]);

    let num1 = send_http(&addr, "GET", "/v2/get?id=123", &[], "");
    assert_eq!(num1.status, 400);
    assert_eq!(num1.json()["ok"], false);

    let num_million = send_http(&addr, "GET", "/v2/get?id=1000001", &[], "");
    assert_eq!(num_million.status, 400);
    assert_eq!(num_million.json()["ok"], false);

    let num_path = send_http(&addr, "GET", "/items/42/history", &[], "");
    assert_eq!(num_path.status, 400);

    let bad_route = send_http(&addr, "GET", "/legacy-old-endpoint", &[], "");
    assert_eq!(bad_route.status, 404);
    assert_eq!(bad_route.json()["code"], "unsupported-route");

    let wrong_method = send_http(&addr, "DELETE", "/v2/get", &[], "");
    assert_eq!(wrong_method.status, 405);
    assert_eq!(
        wrong_method.headers.get("allow").map(String::as_str),
        Some("GET")
    );

    let wrong_health = send_http(&addr, "POST", "/v2/health", &[], "{}");
    assert_eq!(wrong_health.status, 405);
    assert_eq!(
        wrong_health.headers.get("allow").map(String::as_str),
        Some("GET")
    );

    let cors = send_http(
        &addr,
        "OPTIONS",
        "/v2/health",
        &[
            ("Origin", "http://127.0.0.1:1420"),
            ("Access-Control-Request-Method", "GET"),
        ],
        "",
    );
    assert_eq!(cors.status, 204);
    assert_eq!(
        cors.headers
            .get("access-control-allow-origin")
            .map(String::as_str),
        Some("http://127.0.0.1:1420")
    );
}

#[test]
fn http_auth_token_and_cross_member_workspace_isolation() {
    let tmp = TempDir::new().unwrap();
    let (_srv, addr) = spawn_http_server(
        &tmp.path().join("data"),
        &tmp.path().join("anchors"),
        &[
            "--allow-write",
            "--auth-token",
            "test-secret-token",
            "--allow-header-scope",
        ],
    );

    // Unauthenticated rejected
    let no_auth = send_http(&addr, "GET", "/v2/health", &[], "");
    assert_eq!(no_auth.status, 401);

    let bad_auth = send_http(
        &addr,
        "GET",
        "/v2/health",
        &[("Authorization", "Bearer wrong")],
        "",
    );
    assert_eq!(bad_auth.status, 401);

    let auth = [("Authorization", "Bearer test-secret-token")];
    let created = send_http(
        &addr,
        "POST",
        "/v2/remember",
        &auth,
        &json!({ "body": "alice secret in ws-alpha" }).to_string(),
    );
    assert_eq!(created.status, 200);
    let id = created.json()["item"]["id"].as_str().unwrap().to_string();

    // Different member in same workspace cannot see alice's memory
    let bob_headers = [
        ("Authorization", "Bearer test-secret-token"),
        ("X-UC-Member", "bob"),
        ("X-UC-Workspace", "ws-alpha"),
    ];
    let bob_get = send_http(&addr, "GET", &format!("/v2/get?id={id}"), &bob_headers, "");
    assert_eq!(bob_get.status, 404);
    let bob_list = send_http(&addr, "GET", "/v2/list", &bob_headers, "");
    assert_eq!(bob_list.status, 200);
    assert_eq!(bob_list.json()["items"].as_array().unwrap().len(), 0);

    // Same member in different workspace cannot see ws-alpha memory
    let ws_b_headers = [
        ("Authorization", "Bearer test-secret-token"),
        ("X-UC-Member", "alice"),
        ("X-UC-Workspace", "ws-beta"),
    ];
    let ws_b_get = send_http(&addr, "GET", &format!("/v2/get?id={id}"), &ws_b_headers, "");
    assert_eq!(ws_b_get.status, 404);
}

#[test]
fn http_mcp_jsonrpc_over_tcp() {
    let tmp = TempDir::new().unwrap();
    let (_srv, addr) = spawn_http_server(
        &tmp.path().join("data"),
        &tmp.path().join("anchors"),
        &["--allow-write"],
    );

    let init = send_http(
        &addr,
        "POST",
        "/v2/mcp",
        &[],
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }).to_string(),
    );
    assert_eq!(init.status, 200);
    assert!(init.json()["result"]["protocolVersion"].is_string());

    let notif = send_http(
        &addr,
        "POST",
        "/v2/mcp",
        &[],
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }).to_string(),
    );
    assert_eq!(notif.status, 204);

    let call = send_http(
        &addr,
        "POST",
        "/v2/mcp",
        &[],
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "remember", "arguments": { "body": "via http mcp" } }
        })
        .to_string(),
    );
    assert_eq!(call.status, 200);
    let call_j = call.json();
    assert_eq!(call_j["result"]["isError"], false);
}

#[test]
fn http_offline_id_map_requires_explicit_permission() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    let anchor_dir = tmp.path().join("anchors");

    // First start server briefly to initialize schema and create a memory
    let new_id = {
        let (_srv, addr) = spawn_http_server(&data_dir, &anchor_dir, &["--allow-write"]);
        let rem = send_http(
            &addr,
            "POST",
            "/v2/remember",
            &[],
            &json!({ "body": "migrated target" }).to_string(),
        );
        assert_eq!(rem.status, 200);
        rem.json()["item"]["id"].as_str().unwrap().to_string()
    };

    // Seed synthetic offline_id_map row in the isolated temp core.db
    {
        let conn = rusqlite::Connection::open(data_dir.join("core.db")).unwrap();
        let internal_id: i64 = conn
            .query_row(
                "SELECT internal_id FROM content_objects WHERE display_id = ?1",
                [&new_id],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO offline_id_map (source_db, item_type, member, workspace, old_id, new_internal_id, new_display_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![
                "legacy_memory.db",
                "memory",
                "alice",
                "ws-alpha",
                "999001",
                internal_id,
                &new_id
            ],
        )
        .unwrap();
    }

    // Without --allow-offline-map -> 403
    {
        let (_srv, addr) = spawn_http_server(&data_dir, &anchor_dir, &[]);
        let denied = send_http(
            &addr,
            "POST",
            "/v2/offline-id-map",
            &[],
            &json!({
                "sourceDb": "legacy_memory.db",
                "itemType": "memory",
                "oldId": "999001"
            })
            .to_string(),
        );
        assert_eq!(denied.status, 403, "expected 403, got: {}", denied.body);
    }

    // With --allow-offline-map -> 200 and returns new_id
    {
        let (_srv, addr) = spawn_http_server(&data_dir, &anchor_dir, &["--allow-offline-map"]);
        let ok = send_http(
            &addr,
            "POST",
            "/v2/offline-id-map",
            &[],
            &json!({
                "sourceDb": "legacy_memory.db",
                "itemType": "memory",
                "oldId": "999001"
            })
            .to_string(),
        );
        assert_eq!(ok.status, 200, "expected 200, got: {}", ok.body);
        assert_eq!(ok.json()["id"], new_id);
    }
}

fn send_mcp_line(stdin: &mut impl Write, stdout: &mut impl BufRead, req: &Value) -> Value {
    writeln!(stdin, "{}", req).unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    let n = stdout.read_line(&mut line).unwrap();
    assert!(n > 0, "MCP server closed stdout unexpectedly");
    serde_json::from_str(line.trim())
        .unwrap_or_else(|e| panic!("invalid JSON-RPC line ({e}): {line}"))
}

#[test]
fn mcp_stdio_full_protocol_and_lifecycle() {
    let tmp = TempDir::new().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_console-memory-v2-mcp"))
        .arg("--data-dir")
        .arg(tmp.path().join("data"))
        .arg("--anchor-dir")
        .arg(tmp.path().join("anchors"))
        .arg("--member")
        .arg("alice")
        .arg("--workspace")
        .arg("ws-alpha")
        .arg("--allow-write")
        .arg("--allow-forget")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn console-memory-v2-mcp");

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    // 1. initialize
    let init = send_mcp_line(
        &mut stdin,
        &mut stdout,
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }),
    );
    assert_eq!(init["id"], 1);
    assert!(init["result"]["protocolVersion"].is_string());

    // 2. notifications/initialized must emit NO stdout line; verify by sending ping immediately
    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
    )
    .unwrap();
    let ping = send_mcp_line(
        &mut stdin,
        &mut stdout,
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }),
    );
    assert_eq!(ping["id"], 2);
    assert!(ping["error"].is_null());

    // 3. tools/list advertises string ID schema
    let tools = send_mcp_line(
        &mut stdin,
        &mut stdout,
        &json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }),
    );
    let tool_arr = tools["result"]["tools"].as_array().unwrap();
    let get_tool = tool_arr
        .iter()
        .find(|t| t["name"] == "memory_get")
        .expect("memory_get tool missing");
    assert_eq!(
        get_tool["inputSchema"]["properties"]["id"]["type"],
        "string"
    );

    // 4. remember -> string ID
    let rem = send_mcp_line(
        &mut stdin,
        &mut stdout,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "remember", "arguments": { "body": "stdio mcp memory" } }
        }),
    );
    assert_eq!(rem["result"]["isError"], false);
    let st_id = rem["result"]["structuredContent"]["item"]["id"]
        .as_str()
        .expect("expected string id")
        .to_string();
    assert!(st_id.starts_with("ST-"));

    // 5. memory_get with legacy numeric ID -> rejected
    let bad_num = send_mcp_line(
        &mut stdin,
        &mut stdout,
        &json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": { "name": "memory_get", "arguments": { "id": "1000001" } }
        }),
    );
    assert_eq!(bad_num["result"]["isError"], true);

    // 6. memory_promote -> LT-... and alias lookup via memory_call
    let prom = send_mcp_line(
        &mut stdin,
        &mut stdout,
        &json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": { "name": "memory_promote", "arguments": { "id": st_id, "prefix": "LT" } }
        }),
    );
    assert_eq!(prom["result"]["isError"], false);
    let lt_id = prom["result"]["structuredContent"]["item"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(lt_id.starts_with("LT-"));

    let alias_via_call = send_mcp_line(
        &mut stdin,
        &mut stdout,
        &json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "memory_call",
                "arguments": { "tool": "memory_get", "args": { "id": st_id } }
            }
        }),
    );
    assert_eq!(alias_via_call["result"]["isError"], false);
    assert_eq!(alias_via_call["result"]["structuredContent"]["id"], lt_id);

    // 7. nested memory_call rejected
    let nested = send_mcp_line(
        &mut stdin,
        &mut stdout,
        &json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": {
                "name": "memory_call",
                "arguments": { "tool": "memory_call", "args": {} }
            }
        }),
    );
    assert_eq!(nested["error"]["code"], -32602);

    // 8. memory_forget explicit: false vs true
    let f_no = send_mcp_line(
        &mut stdin,
        &mut stdout,
        &json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": { "name": "memory_forget", "arguments": { "id": lt_id, "explicit": false } }
        }),
    );
    assert_eq!(f_no["result"]["isError"], true);

    let f_yes = send_mcp_line(
        &mut stdin,
        &mut stdout,
        &json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": { "name": "memory_forget", "arguments": { "id": lt_id, "explicit": true } }
        }),
    );
    assert_eq!(f_yes["result"]["isError"], false);

    // Close stdin -> clean EOF exit with code 0
    drop(stdin);
    let status = child.wait().expect("failed to wait on mcp child");
    assert!(status.success(), "expected clean exit 0, got {status}");
}

#[test]
fn mcp_stdio_readonly_permission_boundary() {
    let tmp = TempDir::new().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_console-memory-v2-mcp"))
        .arg("--data-dir")
        .arg(tmp.path().join("data"))
        .arg("--anchor-dir")
        .arg(tmp.path().join("anchors"))
        .arg("--member")
        .arg("alice")
        .arg("--workspace")
        .arg("ws-alpha")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn console-memory-v2-mcp");

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let tools = send_mcp_line(
        &mut stdin,
        &mut stdout,
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
    );
    let tool_names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(tool_names.contains(&"memory_get"));
    assert!(!tool_names.contains(&"remember"));
    assert!(!tool_names.contains(&"memory_write"));

    let denied = send_mcp_line(
        &mut stdin,
        &mut stdout,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "remember", "arguments": { "body": "should be denied" } }
        }),
    );
    assert_eq!(denied["result"]["isError"], true);

    drop(stdin);
    let status = child.wait().expect("failed to wait on mcp child");
    assert!(status.success(), "expected clean exit 0, got {status}");
}

#[test]
fn http_registry_separates_actual_principals_and_supervisor(){
    use console_memory_v2::lane_onnx::artifact_sha256;
    let tmp=TempDir::new().unwrap();
    let data=tmp.path().join("data");let anchor=tmp.path().join("anchors");
    let ready=tmp.path().join("ready");let registry=tmp.path().join("registry.json");
    let alice="synthetic-alice-credential-000000001";
    let bob="synthetic-bob-credential-00000000002";
    let sup="synthetic-supervisor-credential-00003";
    let desktop="synthetic-desktop-credential-00000004";
    let principals=json!({"schemaVersion":1,"desktopTokenSha256":artifact_sha256(desktop.as_bytes()),"principals":[
        {"id":"a","tokenSha256":artifact_sha256(alice.as_bytes()),"member":"alice","workspace":"ws-alpha","workspaceSelectors":["ws-alpha","D:/中文/测试"],"kind":"ordinary","allowWrite":true,"captureHost":"codex"},
        {"id":"b","tokenSha256":artifact_sha256(bob.as_bytes()),"member":"bob","workspace":"ws-beta","kind":"ordinary"}]});
    std::fs::write(&registry,principals.to_string()).unwrap();
    let mut child=ChildGuard::new(Command::new(env!("CARGO_BIN_EXE_console-memory-v2-http"))
        .args(["--bind","127.0.0.1:0","--data-dir"]).arg(&data).arg("--anchor-dir").arg(&anchor).arg("--ready-file").arg(&ready)
        .env("UC_MEMORY_V2_PRINCIPALS_FILE",&registry).env("UC_MEMORY_V2_SUPERVISOR_TOKEN",sup)
        .env_remove("UC_MEMORY_V2_SUPERVISOR_TOKEN_FILE")
        .stdout(Stdio::null()).spawn().unwrap());
    let deadline=Instant::now()+Duration::from_secs(15);
    let addr=loop{assert!(Instant::now()<deadline,"startup timeout");if let Ok(s)=std::fs::read_to_string(&ready){if let Some(a)=s.trim().strip_prefix("http://"){break a.to_string()}}
        if child.child.try_wait().unwrap().is_some(){panic!("service quit before readiness")}
        std::thread::sleep(Duration::from_millis(25));};
    let aa=format!("Bearer {alice}");let bb=format!("Bearer {bob}");let ss=format!("Bearer {sup}");
    let a=[("Authorization",aa.as_str())];let b=[("Authorization",bb.as_str())];let sup=[("Authorization",ss.as_str())];
    assert_eq!(send_http(&addr,"GET","/v2/graph",&sup,"").status,401);
    assert_eq!(send_http(&addr,"GET","/v2/graph",&a,"").status,409);
    let dd=format!("Bearer {desktop}");let d=[("Authorization",dd.as_str())];
    assert_eq!(send_http(&addr,"GET","/v2/desktop/runtime",&a,"").status,401);
    let runtime=send_http(&addr,"GET","/v2/desktop/runtime",&d,"").json();
    assert!(runtime["totalMs"].is_number() && runtime["effectiveHours"].is_number(),"{runtime}");
    assert_eq!(send_http(&addr,"GET","/v2/desktop/graph",&[d[0],("X-UC-Graph-Authorization",ss.as_str())],"").status,401);
    let all=send_http(&addr,"GET","/v2/desktop/graph",&d,"").json();
    assert!(all["items"].is_array(),"{all}");
    assert_eq!(send_http(&addr,"GET","/v2/list",&d,"").status,401);
    let spaces=send_http(&addr,"POST","/v2/maintenance/workspace_list",&a,"{}").json();
    assert_eq!(spaces["result"]["canInspect"],false,"{spaces}");
    assert_eq!(send_http(&addr,"GET","/v2/health",&a,"").status,200);
    assert_eq!(send_http(&addr,"GET","/v2/health",&b,"").status,200);
    assert_eq!(send_http(&addr,"GET","/v2/health",&sup,"").status,401);
    assert_eq!(send_http(&addr,"GET","/internal/supervisor/health",&a,"").status,401);
    assert_eq!(send_http(&addr,"GET","/v2/health",&[a[0],("X-UC-Member","bob")],"").status,403);
    assert_eq!(send_http(&addr,"GET","/v2/health",&[a[0],("X-UC-Workspace","ws-beta")],"").status,403);
    use base64::Engine;
    let encoded=base64::engine::general_purpose::URL_SAFE_NO_PAD.encode("ws-alpha");
    assert_eq!(send_http(&addr,"GET","/v2/health",&[a[0],("X-UC-Workspace-B64",&encoded)],"").status,200);
    assert_eq!(send_http(&addr,"GET","/v2/health",&[a[0],("X-UC-Workspace","ws-alpha"),("X-UC-Workspace-B64",&encoded)],"").status,403);
    assert_eq!(send_http(&addr,"GET","/v2/health",&[a[0],("Origin","http://localhost.evil")],"").status,403);
    assert_ne!(send_http(&addr,"POST","/v2/remember",&b,&json!({"body":"must be rejected"}).to_string()).status,200);
    let list=send_http(&addr,"POST","/v2/mcp",&a,&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}).to_string());
    assert_eq!(list.status,200);
    assert!(!list.body.contains("maintenance_lease_acquire"));
    assert_ne!(send_http(&addr,"POST","/v2/maintenance/maintenance_lease_acquire",&a,"{}").status,200);
    let health=send_http(&addr,"GET","/internal/supervisor/health",&sup,"");
    assert_eq!(health.status,200);assert_eq!(health.json()["pid"],child.child.id());
    assert_eq!(health.json()["service"],"memory-v2");assert_eq!(health.json()["maintenanceActive"],false);
    assert!(health.json()["vectorBackend"]["kind"].is_string());
    assert_eq!(send_http(&addr,"POST","/internal/supervisor/shutdown",&sup,"").status,200);
    let deadline=Instant::now()+Duration::from_secs(10);
    while Instant::now()<deadline{if let Some(status)=child.child.try_wait().unwrap(){assert!(status.success());return}std::thread::sleep(Duration::from_millis(25));}
    panic!("graceful shutdown did not exit");
}

#[test]
fn actual_desktop_runtime_continues_proven_baseline_without_downtime_or_heat_writes() {
    use console_memory_v2::{MemoryStore,SystemClock,lane_onnx::artifact_sha256};
    use std::sync::Arc;
    let tmp=TempDir::new().unwrap();
    let data=tmp.path().join("data");let anchor=tmp.path().join("anchors");
    let ready=tmp.path().join("ready");let registry=tmp.path().join("registry.json");
    let ordinary="synthetic-ordinary-credential-000001";
    let desktop="synthetic-desktop-credential-0000002";
    let supervisor="synthetic-supervisor-credential-0003";
    let principals=json!({"schemaVersion":1,"desktopTokenSha256":artifact_sha256(desktop.as_bytes()),"principals":[
        {"id":"ordinary","tokenSha256":artifact_sha256(ordinary.as_bytes()),"member":"alice","workspace":"ws-alpha","kind":"ordinary"}]});
    std::fs::write(&registry,principals.to_string()).unwrap();
    let cutoff=1_700_000_000_000_i64;
    {
        let store=MemoryStore::open_with_anchor(&data,&anchor,Arc::new(SystemClock)).unwrap();
        for t in [cutoff,cutoff+3_600_000] {
            store.core().execute("INSERT OR IGNORE INTO effective_activity_hours(hour_start_ms) VALUES (?1)",[t]).unwrap();
        }
        for t in [cutoff,cutoff+3_600_000,cutoff+7_200_000] {
            store.transcript().execute("INSERT OR IGNORE INTO effective_activity_hours(hour_start_ms) VALUES (?1)",[t]).unwrap();
        }
    }
    let file=data.join("runtime-total-ms");
    let baseline=json!({"legacyTotalMs":500000,"legacyEffectiveHours":12,"lastLegacyBeatMs":cutoff-3600000,
        "excludeEffectiveThroughMs":cutoff,"sourceSha256":"a".repeat(64)});
    std::fs::write(&file,json!({"schemaVersion":1,"totalMs":500000,"legacyBaseline":baseline}).to_string()).unwrap();
    let launch=||{
        if ready.exists(){std::fs::remove_file(&ready).unwrap();}
        let mut c=ChildGuard::new(Command::new(env!("CARGO_BIN_EXE_console-memory-v2-http"))
            .args(["--bind","127.0.0.1:0","--data-dir"]).arg(&data).arg("--anchor-dir").arg(&anchor).arg("--ready-file").arg(&ready)
            .env("UC_MEMORY_V2_PRINCIPALS_FILE",&registry).env("UC_MEMORY_V2_SUPERVISOR_TOKEN",supervisor)
            .env_remove("UC_MEMORY_V2_SUPERVISOR_TOKEN_FILE").stdout(Stdio::null()).spawn().unwrap());
        let deadline=Instant::now()+Duration::from_secs(15);
        let addr=loop{
            assert!(Instant::now()<deadline,"startup timeout");
            if let Ok(s)=std::fs::read_to_string(&ready){if let Some(a)=s.trim().strip_prefix("http://"){break a.to_string()}}
            assert!(c.child.try_wait().unwrap().is_none(),"early service quit");
            std::thread::sleep(Duration::from_millis(25));
        };
        (c,addr)
    };
    let ordinary_header=format!("Bearer {ordinary}");let desktop_header=format!("Bearer {desktop}");let sup_header=format!("Bearer {supervisor}");
    let o=[("Authorization",ordinary_header.as_str())];let d=[("Authorization",desktop_header.as_str())];let sup=[("Authorization",sup_header.as_str())];
    let stop=|mut c:ChildGuard,addr:&str|{
        assert_eq!(send_http(addr,"POST","/internal/supervisor/shutdown",&sup,"").status,200);
        let deadline=Instant::now()+Duration::from_secs(10);
        loop{
            if let Some(status)=c.child.try_wait().unwrap(){assert!(status.success());break;}
            assert!(Instant::now()<deadline,"shutdown timeout");std::thread::sleep(Duration::from_millis(20));
        }
    };
    let path="/v2/desktop/runtime";
    let (child,addr)=launch();
    assert_eq!(send_http(&addr,"GET",path,&[],"").status,401);
    assert_eq!(send_http(&addr,"GET",path,&o,"").status,401);
    let first=send_http(&addr,"GET",path,&d,"").json();
    assert_eq!(first["effectiveHours"],14,"{first}");
    assert!(first["totalMs"].as_u64().unwrap()>=500000,"{first}");
    std::thread::sleep(Duration::from_millis(180));
    let later=send_http(&addr,"GET",path,&d,"").json();
    assert!(later["totalMs"].as_u64().unwrap()>first["totalMs"].as_u64().unwrap());
    assert!(later["sessionMs"].as_u64().unwrap()>first["sessionMs"].as_u64().unwrap());
    stop(child,&addr);
    let saved:Value=serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(saved["legacyBaseline"],baseline);
    assert!(saved["totalMs"].as_u64().unwrap()>=later["totalMs"].as_u64().unwrap());
    std::thread::sleep(Duration::from_millis(350));
    let (child,addr)=launch();
    let resumed=send_http(&addr,"GET",path,&d,"").json();
    assert_eq!(resumed["effectiveHours"],14);
    let delta=resumed["totalMs"].as_u64().unwrap()-saved["totalMs"].as_u64().unwrap();
    assert_eq!(delta,resumed["sessionMs"].as_u64().unwrap(),"restart used offline time: {resumed}");
    stop(child,&addr);
    let store=MemoryStore::open_with_anchor(&data,&anchor,Arc::new(SystemClock)).unwrap();
    assert_eq!(store.effective_hours_since(cutoff).unwrap(),2);
}

