//! Personal Dot discovery, enrollment, disable, and direct wake
//! (mirrors `host/codex/lib/dot-client.mjs`, `dot-member.mjs`, and `dot.mjs`).

use super::config::CodexConfig;
use super::crypto::{constant_time_eq, deterministic_uuid_from_sha256, sha256_hex};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use console_shared::identity::is_valid_agent_id;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DotCard {
    identity: String,
    host: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ClaimIndex {
    id: String,
}

#[derive(Debug, Clone)]
pub struct PrimaryDot {
    pub identity: String,
    pub name: String,
    room_id: String,
    account_id: String,
    token: String,
}

impl PrimaryDot {
    pub async fn send(&self, text: &str, request_id: &str) -> &'static str {
        let Ok(client) = build_proxy_client(8) else {
            return "unknown";
        };
        self.send_with_client(&client, "https://chatgpt.com/backend-api", text, request_id)
            .await
    }

    pub async fn send_with_client(
        &self,
        client: &reqwest::Client,
        base_url: &str,
        text: &str,
        request_id: &str,
    ) -> &'static str {
        self.send_detailed(client, base_url, text, request_id).await.0
    }

    async fn send_detailed(
        &self,
        client: &reqwest::Client,
        base_url: &str,
        text: &str,
        request_id: &str,
    ) -> (&'static str, String) {
        let path = format!("/messaging/rooms/{}/messages", self.room_id);
        let payload = json!({
            "content": { "text": text, "attachments": [] },
            "request_id": request_id,
            "idempotency_token": request_id
        });
        let post_detail = match dot_api_at(
            client,
            base_url,
            &self.token,
            &self.account_id,
            &path,
            Some(&payload),
        )
        .await
        {
            Ok(reply) if reply.get("request_id").and_then(Value::as_str) == Some(request_id) => {
                return ("accepted", "post-confirmed".into());
            }
            Ok(_) => "receipt-mismatch".into(),
            Err(error) => safe_api_failure(&error),
        };
        // Ambiguous response: check recent messages once without re-submitting.
        let read_detail = match dot_api_at(
            client,
            base_url,
            &self.token,
            &self.account_id,
            &format!("{path}?limit=20"),
            None,
        )
        .await
        {
            Ok(page) => {
                if let Some(items) = page.get("items").and_then(Value::as_array) {
                    if items.iter().any(|m| m.get("request_id").and_then(Value::as_str) == Some(request_id)) {
                        return ("accepted", "readback-confirmed".into());
                    }
                }
                "receipt-not-found".into()
            }
            Err(error) => safe_api_failure(&error),
        };
        ("unknown", format!("post-{post_detail};read-{read_detail}"))
    }
}

// Preserve only fixed categories and a numeric HTTP status, never upstream body,
// URL, request text, account identity or credentials.
fn safe_api_failure(error: &str) -> String {
    if let Some(code) = error.strip_prefix("Dot HTTP ").and_then(|s| s.parse::<u16>().ok()) {
        if (100..=599).contains(&code) { return format!("http-{code}"); }
    }
    if error.starts_with("Dot JSON error:") { return "invalid-json".into(); }
    "transport-error".into()
}

/// Build an HTTP client that honors system/env proxies (`HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY`)
/// and refuses redirects to avoid leaking Bearer tokens.
fn build_proxy_client(timeout_secs: u64) -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(timeout_secs))
        .build()
}

async fn dot_api_at(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    account_id: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<Value, String> {
    let url = format!("{}{path}", base_url.trim_end_matches('/'));
    let req = match body {
        Some(b) => client.post(&url).json(b),
        None => client.get(&url),
    };
    let resp = req
        .bearer_auth(token)
        .header("ChatGPT-Account-Id", account_id)
        .header("Content-Type", "application/json")
        .send()
        .await
        .map_err(|e| format!("Dot request failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("Dot HTTP {}", status.as_u16()));
    }
    resp.json::<Value>()
        .await
        .map_err(|e| format!("Dot JSON error: {e}"))
}

fn is_valid_room_id(room: &str) -> bool {
    if room.len() == 32 && room.bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    let parts: Vec<&str> = room.split('-').collect();
    parts.len() == 5
        && parts[0].len() == 8
        && parts[1].len() == 4
        && parts[2].len() == 4
        && parts[3].len() == 4
        && parts[4].len() == 12
        && parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub fn decode_jwt_identity(token: &str) -> Result<(String, String), String> {
    let payload_b64 = token
        .split('.')
        .nth(1)
        .ok_or_else(|| "Missing JWT payload".to_string())?;
    let padded = payload_b64.trim_end_matches('=');
    let raw = URL_SAFE_NO_PAD
        .decode(padded)
        .map_err(|_| "Invalid JWT base64url payload".to_string())?;
    let claims: Value =
        serde_json::from_slice(&raw).map_err(|_| "Invalid JWT claims JSON".to_string())?;
    let auth = claims
        .get("https://api.openai.com/auth")
        .ok_or_else(|| "Missing ChatGPT identity".to_string())?;
    let account = auth
        .get("chatgpt_account_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Missing ChatGPT identity".to_string())?;
    let user = auth
        .get("chatgpt_user_id")
        .or_else(|| auth.get("user_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Missing ChatGPT identity".to_string())?;
    Ok((account.to_string(), user.to_string()))
}

async fn cli_login_token(cfg: &CodexConfig) -> Result<String, String> {
    if cfg.codex_exe.as_os_str().is_empty() || !cfg.codex_exe.is_file() {
        return Err("Dot requires a local Codex CLI".into());
    }
    let mut cmd = Command::new(&cfg.codex_exe);
    cmd.args(["app-server", "--listen", "stdio://"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_remove("CODEX_CLI_PATH")
        .kill_on_drop(true);
    if !cfg.codex_home.as_os_str().is_empty() {
        cmd.env("CODEX_HOME", &cfg.codex_home);
    }
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    let fut = async {
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn Codex app-server: {e}"))?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Missing stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Missing stdout".to_string())?;
        let init = json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"uc_dot","version":"1.0"}}});
        stdin
            .write_all(format!("{init}\n").as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        stdin.flush().await.ok();

        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(resp) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if resp.get("id").and_then(Value::as_i64) == Some(1) && resp.get("result").is_some() {
                let initialized = json!({"method":"initialized"});
                let auth_req = json!({"id":2,"method":"getAuthStatus","params":{"includeToken":true,"refreshToken":false}});
                let _ = stdin
                    .write_all(format!("{initialized}\n{auth_req}\n").as_bytes())
                    .await;
                let _ = stdin.flush().await;
            } else if resp.get("id").and_then(Value::as_i64) == Some(2) {
                let status = resp.get("result").unwrap_or(&Value::Null);
                let method = status.get("authMethod").and_then(Value::as_str);
                let token = status
                    .get("authToken")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                if method == Some("chatgpt") {
                    if let Some(tok) = token {
                        let _ = child.kill().await;
                        return Ok(tok.to_string());
                    }
                }
                break;
            } else if resp.get("error").is_some() {
                break;
            }
        }
        let _ = child.kill().await;
        Err("Dot requires a local ChatGPT login".to_string())
    };
    timeout(Duration::from_secs(8), fut)
        .await
        .map_err(|_| "Dot auth check timeout".to_string())?
}

pub async fn open_primary(cfg: &CodexConfig) -> Result<PrimaryDot, String> {
    let token = cli_login_token(cfg).await?;
    let client = build_proxy_client(8).map_err(|e| e.to_string())?;
    open_primary_with_client(&client, "https://chatgpt.com/backend-api", &token).await
}

pub async fn open_primary_with_client(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
) -> Result<PrimaryDot, String> {
    let (account, user) = decode_jwt_identity(token)?;
    let data = dot_api_at(client, base_url, token, &account, "/tbo/primary", None).await?;
    let profile = data
        .get("profile")
        .ok_or_else(|| "Personal Dot unavailable".to_string())?;
    let pid = profile
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Personal Dot unavailable".to_string())?;
    let room = profile
        .get("messaging_room_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let paused = profile
        .get("is_paused")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let scope = profile.get("scope").and_then(Value::as_str).unwrap_or("");
    let is_primary = profile
        .get("is_primary")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if paused || scope == "shared" || !is_primary || !is_valid_room_id(room) {
        return Err("Personal Dot unavailable".into());
    }
    let identity_input = json!([account, user, pid]).to_string();
    let identity = sha256_hex(identity_input.as_bytes());
    let name = profile
        .get("display_name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("Dot")
        .to_string();
    Ok(PrimaryDot {
        identity,
        name,
        room_id: room.to_string(),
        account_id: account,
        token: token.to_string(),
    })
}

fn dots_dir(cfg: &CodexConfig) -> PathBuf {
    cfg.data_root.join("control").join("codex-dots")
}

fn card_path(cfg: &CodexConfig, id: &str) -> PathBuf {
    dots_dir(cfg).join(format!("{id}.json"))
}

fn read_json_optional<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>, String> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| format!("Invalid JSON {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

fn write_exclusive(path: &Path, content: &[u8]) -> Result<(), String> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| format!("Cannot create {}: {e}", path.display()))?;
    f.write_all(content).map_err(|e| e.to_string())
}

pub async fn wake_dot(
    cfg: &CodexConfig,
    body: &Value,
    authorization: &str,
    expected_key: &str,
) -> &'static str {
    wake_dot_detailed(cfg, body, authorization, expected_key).await.0
}

pub async fn wake_dot_detailed(
    cfg: &CodexConfig,
    body: &Value,
    authorization: &str,
    expected_key: &str,
) -> (&'static str, String) {
    let expected_header = format!("Bearer {expected_key}");
    if !constant_time_eq(authorization.as_bytes(), expected_header.as_bytes()) {
        return ("rejected", "invalid-request".into());
    }
    let agent_id = body.get("agentId").and_then(Value::as_str).unwrap_or("");
    let delivery_id = body.get("deliveryId").and_then(Value::as_str).unwrap_or("");
    let text = body.get("text").and_then(Value::as_str).unwrap_or("");
    if !is_valid_agent_id(agent_id) || delivery_id.is_empty() || text.is_empty() || text.chars().count() > 1600 {
        return ("rejected", "invalid-request".into());
    }
    // Reject unregistered/misrouted cards before even touching the login client.
    let Ok(Some(card)) = read_json_optional::<DotCard>(&card_path(cfg, agent_id)) else {
        return ("offline", "card-unavailable".into());
    };
    if card.host != cfg.agent_id {
        return ("offline", "host-mismatch".into());
    }
    let Ok(token) = cli_login_token(cfg).await else {
        return ("offline", "auth-check-failed".into());
    };
    let Ok(client) = build_proxy_client(8) else {
        return ("offline", "client-init-failed".into());
    };
    wake_dot_with_client_detailed(
        cfg,
        body,
        authorization,
        expected_key,
        &client,
        "https://chatgpt.com/backend-api",
        &token,
    )
    .await
}

pub async fn wake_dot_with_client(
    cfg: &CodexConfig,
    body: &Value,
    authorization: &str,
    expected_key: &str,
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
) -> &'static str {
    wake_dot_with_client_detailed(cfg, body, authorization, expected_key, client, base_url, token).await.0
}

async fn wake_dot_with_client_detailed(
    cfg: &CodexConfig,
    body: &Value,
    authorization: &str,
    expected_key: &str,
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
) -> (&'static str, String) {
    let expected_header = format!("Bearer {expected_key}");
    if !constant_time_eq(authorization.as_bytes(), expected_header.as_bytes()) {
        return ("rejected", "invalid-request".into());
    }
    let agent_id = body.get("agentId").and_then(Value::as_str).unwrap_or("");
    let delivery_id = body.get("deliveryId").and_then(Value::as_str).unwrap_or("");
    let text = body.get("text").and_then(Value::as_str).unwrap_or("");
    if !is_valid_agent_id(agent_id) || delivery_id.is_empty() || text.is_empty() || text.chars().count() > 1600 {
        return ("rejected", "invalid-request".into());
    }
    let path = card_path(cfg, agent_id);
    let Ok(Some(card)) = read_json_optional::<DotCard>(&path) else {
        return ("offline", "card-unavailable".into());
    };
    if card.host != cfg.agent_id {
        return ("offline", "host-mismatch".into());
    }
    let Ok(dot) = open_primary_with_client(client, base_url, token).await else {
        return ("offline", "primary-unavailable".into());
    };
    if dot.identity != card.identity {
        return ("offline", "identity-mismatch".into());
    }
    let Ok(Some(recheck)) = read_json_optional::<DotCard>(&path) else {
        return ("offline", "card-recheck-failed".into());
    };
    if recheck.identity != dot.identity {
        return ("offline", "identity-changed".into());
    }
    let key_input = json!([card.identity, delivery_id]).to_string();
    let request_id = deterministic_uuid_from_sha256(key_input.as_bytes());
    dot.send_detailed(client, base_url, text, &request_id).await
}

async fn local_uc_json(
    client: &reqwest::Client,
    url: &str,
    body: Option<&Value>,
    internal_token: Option<&str>,
) -> Result<Value, String> {
    let mut req = match body {
        Some(b) => client.post(url).json(b),
        None => client.get(url),
    };
    req = req.header("Content-Type", "application/json");
    if let Some(tok) = internal_token {
        req = req.header("X-Console-Internal", tok);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("UC request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("UC HTTP {}", resp.status().as_u16()));
    }
    resp.json::<Value>().await.map_err(|e| e.to_string())
}

pub async fn enroll_dot(cfg: &CodexConfig, existing_id: Option<&str>) -> Result<String, String> {
    if !is_valid_agent_id(&cfg.agent_id) || cfg.data_root.as_os_str().is_empty() {
        return Err("Invalid Codex plugin configuration".into());
    }
    let dot = open_primary(cfg).await?;
    let dir = dots_dir(cfg);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let index_path = dir.join(format!("{}.claim", dot.identity));
    let prior: Option<ClaimIndex> = read_json_optional(&index_path)?;
    let default_id = format!("dot-{}", &dot.identity[..20.min(dot.identity.len())]);
    let id = existing_id
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| prior.as_ref().map(|p| p.id.clone()))
        .unwrap_or(default_id);
    if !is_valid_agent_id(&id)
        || id == cfg.agent_id
        || prior.as_ref().is_some_and(|p| p.id != id)
    {
        return Err("Invalid or conflicting member ID".into());
    }
    let file = card_path(cfg, &id);
    let card: Option<DotCard> = read_json_optional(&file)?;
    if let Some(ref c) = card {
        if c.identity != dot.identity || c.host != cfg.agent_id {
            return Err("Member belongs to another Dot or host".into());
        }
    }

    let token_path = cfg.data_root.join("control").join("internal.token");
    let internal_token = fs::read_to_string(&token_path)
        .map(|s| s.trim().to_string())
        .map_err(|_| "Missing internal.token".to_string())?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| e.to_string())?;

    let agents_url = format!("{}/agents", cfg.console_url);
    let members_url = format!("http://127.0.0.1:{}/api/v2/rooms/room_lobby/members", cfg.office_port);
    let agents_doc = local_uc_json(&client, &agents_url, None, None).await?;
    let members_doc = local_uc_json(&client, &members_url, None, Some(&internal_token)).await?;

    let agent = agents_doc
        .get("agents")
        .and_then(Value::as_array)
        .and_then(|arr| arr.iter().find(|a| a.get("id").and_then(Value::as_str) == Some(&id)));
    let member = members_doc
        .get("members")
        .and_then(Value::as_array)
        .and_then(|arr| arr.iter().find(|m| m.get("agent_id").and_then(Value::as_str) == Some(&id)));

    let has_hosts = agent
        .and_then(|a| a.get("hosts"))
        .and_then(Value::as_object)
        .is_some_and(|h| !h.is_empty());
    let is_non_remote = member
        .and_then(|m| m.get("kind"))
        .and_then(Value::as_str)
        .is_some_and(|k| k != "remote");
    if has_hosts || is_non_remote {
        return Err("Cannot claim a local member".into());
    }
    if prior.is_none() && card.is_none() {
        let existing_given = existing_id.is_some_and(|s| !s.is_empty());
        if existing_given && agent.is_none() {
            return Err("Check the existing card ID before linking".into());
        }
        if !existing_given && (agent.is_some() || member.is_some()) {
            return Err("Check the existing card ID before linking".into());
        }
    }
    if prior.is_none() {
        let idx_bytes = serde_json::to_vec(&ClaimIndex { id: id.clone() }).map_err(|e| e.to_string())?;
        write_exclusive(&index_path, &idx_bytes)?;
    }
    let pending = dir.join(format!("{id}.json.pending"));
    if card.is_none() {
        let claim: Option<DotCard> = read_json_optional(&pending)?;
        match claim {
            None => {
                let bytes = serde_json::to_vec(&DotCard {
                    identity: dot.identity.clone(),
                    host: cfg.agent_id.clone(),
                })
                .map_err(|e| e.to_string())?;
                write_exclusive(&pending, &bytes)?;
            }
            Some(c) if c.identity != dot.identity || c.host != cfg.agent_id => {
                return Err("Card already claimed".into());
            }
            Some(_) => {}
        }
    }
    if agent.is_none() {
        local_uc_json(
            &client,
            &agents_url,
            Some(&json!({"id": id, "nick": dot.name})),
            None,
        )
        .await?;
    }
    if member.is_none() {
        local_uc_json(
            &client,
            &members_url,
            Some(&json!({"agentId": id, "kind": "remote"})),
            Some(&internal_token),
        )
        .await?;
    }
    if card.is_none() {
        fs::hard_link(&pending, &file).map_err(|e| format!("Failed to finalize card: {e}"))?;
        let _ = fs::remove_file(&pending);
    }
    Ok(id)
}

pub fn disable_dot(cfg: &CodexConfig, id: &str) -> Result<(), String> {
    if !is_valid_agent_id(id) {
        return Err("Expected a member ID".into());
    }
    let file = card_path(cfg, id);
    let card: Option<DotCard> = read_json_optional(&file)?;
    match card {
        Some(c) if c.host == cfg.agent_id => {
            let pending = dots_dir(cfg).join(format!("{id}.json.pending"));
            fs::rename(&file, &pending).map_err(|e| e.to_string())
        }
        _ => Err("No matching Dot binding".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_diagnostics_never_echo_upstream_error() {
        assert_eq!(safe_api_failure("Dot HTTP 403"), "http-403");
        assert_eq!(safe_api_failure("Dot JSON error: private body"), "invalid-json");
        assert_eq!(safe_api_failure("Dot request failed: confidential"), "transport-error");
    }

    #[test]
    fn validates_room_id_and_jwt_identity() {
        assert!(is_valid_room_id("0123456789abcdef0123456789abcdef"));
        assert!(is_valid_room_id("01a2c957-75bd-7b01-b454-4649eb9b48e7"));
        assert!(!is_valid_room_id("not-a-room"));
        let claims = json!({
            "https://api.openai.com/auth": {
                "chatgpt_account_id": "acc_1",
                "chatgpt_user_id": "usr_1"
            }
        });
        let tok = format!(
            "hdr.{}.sig",
            URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes())
        );
        assert_eq!(
            decode_jwt_identity(&tok).unwrap(),
            ("acc_1".to_string(), "usr_1".to_string())
        );
    }

    #[tokio::test]
    async fn disable_dot_keeps_pending_reservation_and_rejects_mismatch() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("control").join("codex-dots");
        fs::create_dir_all(&dir).unwrap();
        let mut cfg = CodexConfig::load();
        cfg.agent_id = "codex".into();
        cfg.data_root = tmp.path().to_path_buf();
        fs::write(
            dir.join("dot-abc.json"),
            r#"{"identity":"id1","host":"codex"}"#,
        )
        .unwrap();
        // Wrong bearer key -> rejected
        let rej = wake_dot(
            &cfg,
            &json!({"agentId":"dot-abc","deliveryId":"d1","text":"hi"}),
            "Bearer wrong",
            "right",
        )
        .await;
        assert_eq!(rej, "rejected");
        // Disable moves card to .pending (keeps reservation)
        disable_dot(&cfg, "dot-abc").unwrap();
        assert!(!dir.join("dot-abc.json").exists());
        assert!(dir.join("dot-abc.json.pending").exists());
        assert!(disable_dot(&cfg, "dot-abc").is_err());
        // Host mismatch rejected
        fs::write(
            dir.join("dot-other.json"),
            r#"{"identity":"id2","host":"other"}"#,
        )
        .unwrap();
        assert!(disable_dot(&cfg, "dot-other").is_err());
        let off = wake_dot(
            &cfg,
            &json!({"agentId":"dot-other","deliveryId":"d2","text":"hi"}),
            "Bearer right",
            "right",
        )
        .await;
        assert_eq!(off, "offline");
    }

    #[tokio::test]
    async fn direct_rejection_has_safe_detail_without_resubmit() {
        use axum::{routing::get, Router, http::StatusCode};
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        let post_hits = Arc::new(AtomicUsize::new(0));
        let read_hits = Arc::new(AtomicUsize::new(0));
        let p = post_hits.clone();
        let r = read_hits.clone();
        let app = Router::new().route("/messaging/rooms/room/messages",
            get(move || { let r = r.clone(); async move {
                r.fetch_add(1, Ordering::SeqCst);
                axum::Json(json!({"items":[]}))
            }}).post(move || { let p = p.clone(); async move {
                p.fetch_add(1, Ordering::SeqCst);
                (StatusCode::FORBIDDEN, "private upstream body")
            }}));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let dot = PrimaryDot { identity:"synthetic".into(), name:"test".into(), room_id:"room".into(),
            account_id:"fake".into(), token:"synthetic-not-a-real-token".into() };
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let out = dot.send_detailed(&client, &format!("http://{addr}"), "test", "request").await;
        assert_eq!(out, ("unknown", "post-http-403;read-receipt-not-found".into()));
        assert_eq!(post_hits.load(Ordering::SeqCst), 1);
        assert_eq!(read_hits.load(Ordering::SeqCst), 1);
        server.abort();
    }

    #[tokio::test]
    async fn dot_send_handles_ambiguous_response_without_resubmit_and_rejects_rotated_account() {
        use axum::{routing::get, Router};
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let post_hits = Arc::new(AtomicUsize::new(0));
        let last_req_id = Arc::new(tokio::sync::Mutex::new(String::new()));
        let ph = post_hits.clone();
        let lr = last_req_id.clone();
        let room_id = "0123456789abcdef0123456789abcdef";
        let app = Router::new()
            .route(
                "/tbo/primary",
                get(move || async move {
                    axum::Json(json!({
                        "profile": {
                            "id": "prof_1",
                            "display_name": "Dot Synth",
                            "messaging_room_id": room_id,
                            "is_paused": false,
                            "is_primary": true,
                            "scope": "personal"
                        }
                    }))
                }),
            )
            .route(
                &format!("/messaging/rooms/{room_id}/messages"),
                get({
                    let lr = lr.clone();
                    move || {
                        let lr = lr.clone();
                        async move {
                            let id = lr.lock().await.clone();
                            axum::Json(json!({"items": [{"request_id": id}]}))
                        }
                    }
                })
                .post({
                    let ph = ph.clone();
                    let lr = lr.clone();
                    move |axum::Json(body): axum::Json<Value>| {
                        let ph = ph.clone();
                        let lr = lr.clone();
                        async move {
                            ph.fetch_add(1, Ordering::SeqCst);
                            let id = body["request_id"].as_str().unwrap_or("").to_string();
                            *lr.lock().await = id;
                            // Simulate ambiguous/partial response (missing matching request_id)
                            axum::Json(json!({"ok": true}))
                        }
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let base_url = format!("http://{addr}");

        let make_token = |acc: &str, usr: &str| {
            let claims = json!({
                "https://api.openai.com/auth": {
                    "chatgpt_account_id": acc,
                    "chatgpt_user_id": usr
                }
            });
            format!(
                "h.{}.s",
                URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes())
            )
        };
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();

        let dot = open_primary_with_client(&client, &base_url, &make_token("acc_a", "usr_a"))
            .await
            .unwrap();
        let req_id = deterministic_uuid_from_sha256(format!("[{},\"dlv-1\"]", json!(dot.identity)).as_bytes());
        let outcome = dot.send_with_client(&client, &base_url, "hello", &req_id).await;
        assert_eq!(outcome, "accepted");
        // Must NOT re-submit POST after ambiguous response; confirmed via GET ?limit=20
        assert_eq!(post_hits.load(Ordering::SeqCst), 1);

        // Rotated account through real wake_dot_with_client delivery path: must refuse and issue ZERO POSTs
        let card_tmp = tempfile::tempdir().unwrap();
        let dots_dir = card_tmp.path().join("control").join("codex-dots");
        fs::create_dir_all(&dots_dir).unwrap();
        fs::write(
            dots_dir.join("dot-a.json"),
            json!({"identity": dot.identity, "host": "codex"}).to_string(),
        )
        .unwrap();
        let mut wake_cfg = CodexConfig::load();
        wake_cfg.agent_id = "codex".into();
        wake_cfg.data_root = card_tmp.path().to_path_buf();
        let hits_before = post_hits.load(Ordering::SeqCst);
        let rotated_outcome = wake_dot_with_client(
            &wake_cfg,
            &json!({"agentId":"dot-a","deliveryId":"dlv-rot","text":"must-not-send"}),
            "Bearer key123",
            "key123",
            &client,
            &base_url,
            &make_token("acc_b", "usr_b"),
        )
        .await;
        assert_eq!(rotated_outcome, "offline");
        assert_eq!(post_hits.load(Ordering::SeqCst), hits_before);

        // Proxy routing check: client configured with a local proxy hits the proxy listener
        let proxy_hits = Arc::new(AtomicUsize::new(0));
        let p_hits = proxy_hits.clone();
        let proxy_app = Router::new().fallback(move || {
            let p_hits = p_hits.clone();
            async move {
                p_hits.fetch_add(1, Ordering::SeqCst);
                axum::Json(json!({
                    "profile": {
                        "id": "prof_1",
                        "display_name": "Dot Proxy",
                        "messaging_room_id": room_id,
                        "is_paused": false,
                        "is_primary": true,
                        "scope": "personal"
                    }
                }))
            }
        });
        let p_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p_addr = p_listener.local_addr().unwrap();
        let p_srv = tokio::spawn(async move { axum::serve(p_listener, proxy_app).await.unwrap() });
        let proxied_client = reqwest::Client::builder()
            .proxy(reqwest::Proxy::all(format!("http://{p_addr}")).unwrap())
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let dot_proxied = open_primary_with_client(
            &proxied_client,
            "http://example.invalid/backend-api",
            &make_token("acc_a", "usr_a"),
        )
        .await
        .unwrap();
        assert_eq!(dot_proxied.name, "Dot Proxy");
        assert!(proxy_hits.load(Ordering::SeqCst) >= 1);

        srv.abort();
        p_srv.abort();
    }

}
