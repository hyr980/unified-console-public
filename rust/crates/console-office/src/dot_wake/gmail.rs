//! Gmail transport for the office's opt-in, sequence-only Dot wake queue.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use reqwest::{redirect::Policy, Client, Proxy};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const SEND_URL: &str = "https://gmail.googleapis.com/gmail/v1/users/me/messages/send";

#[derive(PartialEq, Eq)]
pub(super) struct GmailConfig {
    client_id: String,
    client_secret: String,
    refresh_token: String,
    from: String,
    to: String,
    proxy: String,
}

impl GmailConfig {
    pub(super) fn parse(file: &Value, env: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let read = |env_key: &str, key: &str, oauth: bool| {
            let normalized = |s: &str| (!s.trim().is_empty()).then(|| s.trim().to_owned());
            env(env_key)
                .as_deref()
                .and_then(normalized)
                .or_else(|| {
                    oauth
                        .then(|| file["oauth"][key].as_str())
                        .flatten()
                        .and_then(normalized)
                })
                .or_else(|| file[key].as_str().and_then(normalized))
                .unwrap_or_default()
        };
        let cfg = Self {
            client_id: read("DOT_WAKE_GMAIL_CLIENT_ID", "clientId", true),
            client_secret: read("DOT_WAKE_GMAIL_CLIENT_SECRET", "clientSecret", true),
            refresh_token: read("DOT_WAKE_GMAIL_REFRESH_TOKEN", "refreshToken", true),
            from: read("DOT_WAKE_GMAIL_FROM", "from", false),
            to: read("DOT_WAKE_GMAIL_TO", "to", false),
            proxy: read("DOT_WAKE_GMAIL_PROXY", "proxy", false),
        };
        let mailbox = |s: &str| {
            let Some((local, domain)) = s.split_once('@') else {
                return false;
            };
            !local.is_empty()
                && !domain.is_empty()
                && local
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".!#$%&'*+-/=?^_\x60{|}~".contains(&b))
                && domain
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
        };
        (!cfg.client_id.is_empty()
            && !cfg.client_secret.is_empty()
            && !cfg.refresh_token.is_empty()
            && mailbox(&cfg.to)
            && (cfg.from.is_empty() || mailbox(&cfg.from)))
        .then_some(cfg)
    }
}

pub(super) struct GmailSender {
    cfg: GmailConfig,
    client: Client,
    token: Option<(String, Instant)>,
    token_url: String,
    send_url: String,
}

const MAX_ERROR_CODE_LEN: usize = 48;

fn sanitize_error_code(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ERROR_CODE_LEN {
        return None;
    }
    trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        .then_some(trimmed)
}

fn format_http_error(prefix: &str, status: u16, code: Option<&str>) -> String {
    match code.and_then(sanitize_error_code) {
        Some(c) => format!("{prefix}-{status}:{c}"),
        None => format!("{prefix}-{status}"),
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: Option<u64>,
}

#[derive(Debug, Clone)]
pub(super) struct V2MailMeta {
    pub msg_id: String,
    pub room_id: String,
    pub from_session: String,
    pub reply_policy: String,
}

fn sanitize_header_token(raw: &str, max_len: usize) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control() && !c.is_whitespace())
        .take(max_len)
        .collect()
}

impl GmailSender {
    pub(super) fn matches(&self, cfg: &GmailConfig) -> bool {
        &self.cfg == cfg
    }

    pub(super) fn new(cfg: GmailConfig) -> Result<Self, String> {
        Self::with_endpoints(cfg, TOKEN_URL, SEND_URL)
    }

    fn with_endpoints(cfg: GmailConfig, token_url: &str, send_url: &str) -> Result<Self, String> {
        let mut builder = Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(Policy::none());
        if !cfg.proxy.is_empty() {
            builder = builder.proxy(Proxy::all(&cfg.proxy).map_err(|_| "gmail-invalid-proxy")?);
        }
        Ok(Self {
            cfg,
            client: builder.build().map_err(|_| "gmail-client")?,
            token: None,
            token_url: token_url.into(),
            send_url: send_url.into(),
        })
    }

    async fn access_token(&mut self) -> Result<&str, String> {
        if !matches!(&self.token, Some((_, expires)) if Instant::now() < *expires) {
            let response = self
                .client
                .post(&self.token_url)
                .form(&[
                    ("grant_type", "refresh_token"),
                    ("client_id", self.cfg.client_id.as_str()),
                    ("client_secret", self.cfg.client_secret.as_str()),
                    ("refresh_token", self.cfg.refresh_token.as_str()),
                ])
                .send()
                .await
                .map_err(|_| "oauth-network")?;
            if !response.status().is_success() {
                let status = response.status().as_u16();
                let code = response
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_owned));
                return Err(format_http_error("oauth-http", status, code.as_deref()));
            }
            let reply: TokenResponse = response
                .json()
                .await
                .map_err(|_| "oauth-invalid-response")?;
            if reply.access_token.is_empty() {
                return Err("oauth-invalid-response".into());
            }
            let lifetime = reply.expires_in.unwrap_or(0).min(86400).saturating_sub(60);
            self.token = Some((
                reply.access_token,
                Instant::now() + Duration::from_secs(lifetime),
            ));
        }
        Ok(&self.token.as_ref().unwrap().0)
    }

    #[allow(dead_code)]
    pub(super) async fn send(&mut self, seq: u64) -> Result<(), String> {
        self.send_for(seq, "[Dot Office Wake]", "Dot").await
    }

    /// Send one sequence-only wake mail for a target.
    ///
    /// `subject_prefix` is e.g. `[Gemini Office Wake]`; `target_label` is the human label used in
    /// the fixed body template (never contains message text).
    pub(super) async fn send_for(
        &mut self,
        seq: u64,
        subject_prefix: &str,
        target_id: &str,
    ) -> Result<(), String> {
        self.send_for_ref(seq, subject_prefix, target_id, None).await
    }

    #[allow(dead_code)]
    pub(super) async fn send_for_ref(
        &mut self,
        seq: u64,
        subject_prefix: &str,
        target_id: &str,
        msg_id: Option<&str>,
    ) -> Result<(), String> {
        let meta = msg_id.map(|id| V2MailMeta {
            msg_id: id.to_string(),
            room_id: String::new(),
            from_session: String::new(),
            reply_policy: String::new(),
        });
        self.send_for_v2(seq, subject_prefix, target_id, meta.as_ref())
            .await
    }

    pub(super) async fn send_for_v2(
        &mut self,
        seq: u64,
        subject_prefix: &str,
        _target_id: &str,
        v2_meta: Option<&V2MailMeta>,
    ) -> Result<(), String> {
        if let Some(meta) = v2_meta {
            if !crate::ulid::is_valid_prefixed_ulid("msg", &meta.msg_id) {
                return Err("bad-v2-msg-id".into());
            }
        }
        let from = if self.cfg.from.is_empty() {
            String::new()
        } else {
            format!("From: {}\r\n", self.cfg.from)
        };
        let clean_prefix = super::sanitize_subject_prefix(subject_prefix);
        let subject = format!("{clean_prefix} #{seq}");
        // Keep the historical Dot wording for Dot mails (existing tests/docs depend on it);
        // other targets get a neutral wording. Neither contains any message text.
        let body_label = if clean_prefix == "[Dot Office Wake]" {
            "Dot office wake signal"
        } else {
            "Office wake signal"
        };
        let body_line = match v2_meta {
            Some(meta) => {
                let id = &meta.msg_id;
                let room = sanitize_header_token(&meta.room_id, 64);
                let from_sid = sanitize_header_token(&meta.from_session, 128);
                // Legacy/old queue items may lack `replyPolicy`; omit the field rather than
                // hard-writing a fabricated `needed`. Remote readers must read the message
                // (readback is authoritative) instead of trusting an inferred policy.
                let policy = match meta.reply_policy.trim() {
                    "none" => Some("none"),
                    "on_done" => Some("on_done"),
                    "needed" => Some("needed"),
                    _ => None,
                };
                let mut extras = Vec::new();
                if !room.is_empty() {
                    extras.push(format!("roomId={room}"));
                }
                if !from_sid.is_empty() {
                    extras.push(format!("fromSession={from_sid}"));
                }
                if let Some(policy) = policy {
                    extras.push(format!("replyPolicy={policy}"));
                }
                format!(
                    "{body_label} #{seq}. Office v2 message ID: {id}. {}. Read using office_call(tool=read_message, args={{msgId: {id}}}).\r\n",
                    extras.join(" ")
                )
            }
            None => format!("{body_label} #{seq}. Read details from unified console office.\r\n"),
        };
        let raw = URL_SAFE_NO_PAD.encode(format!(
            "{from}To: {}\r\nSubject: {subject}\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body_line}",
            self.cfg.to
        ));
        let token = self.access_token().await?.to_owned();
        let response = self
            .client
            .post(&self.send_url)
            .bearer_auth(token)
            .json(&json!({ "raw": raw }))
            .send()
            .await
            .map_err(|_| "gmail-network")?;
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            self.token = None;
        }
        if !status.is_success() {
            let code = response.json::<Value>().await.ok().and_then(|v| {
                v["error"]["errors"]
                    .as_array()
                    .and_then(|arr| arr.first())
                    .and_then(|e| e.get("reason"))
                    .and_then(|r| r.as_str())
                    .or_else(|| v["error"]["status"].as_str())
                    .map(str::to_owned)
            });
            return Err(format_http_error(
                "gmail-http",
                status.as_u16(),
                code.as_deref(),
            ));
        }
        // Gmail's successful response indicates acceptance, not inbox delivery.
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::Form,
        http::{HeaderMap, StatusCode},
        routing::post,
        Json, Router,
    };
    use std::{
        collections::HashMap,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        },
    };

    fn cfg() -> Value {
        json!({"to":"dot@example.test","from":"sender@example.test",
            "oauth":{"clientId":"fake-client","clientSecret":"fake-secret","refreshToken":"fake-refresh"}})
    }

    #[test]
    fn accepts_legacy_nested_flat_and_environment_and_rejects_copied_headers() {
        let mut raw = cfg();
        assert!(GmailConfig::parse(&raw, |_| None).is_some());
        raw["oauth"] = Value::Null;
        raw["clientId"] = json!("flat-client");
        raw["clientSecret"] = json!("flat-secret");
        raw["refreshToken"] = json!("flat-refresh");
        let parsed = GmailConfig::parse(&raw, |k| {
            (k == "DOT_WAKE_GMAIL_CLIENT_ID").then(|| "env-client".into())
        })
        .unwrap();
        assert_eq!(parsed.client_id, "env-client");
        raw["to"] = json!("dot@example.test\r\nBcc: other@example.test");
        assert!(GmailConfig::parse(&raw, |_| None).is_none());
    }

    #[tokio::test]
    async fn loopback_refresh_and_send_body_and_401_invalidation() {
        let tokens = Arc::new(AtomicUsize::new(0));
        let sends = Arc::new(AtomicUsize::new(0));
        let t = tokens.clone();
        let s = sends.clone();
        let router = Router::new()
            .route(
                "/token",
                post(move |Form(f): Form<HashMap<String, String>>| async move {
                    assert_eq!(f["client_id"], "fake-client");
                    assert_eq!(f["client_secret"], "fake-secret");
                    assert_eq!(f["refresh_token"], "fake-refresh");
                    assert_eq!(f["grant_type"], "refresh_token");
                    let n = t.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"access_token":format!("fake-{n}"),"expires_in":3600}))
                }),
            )
            .route(
                "/send",
                post(move |h: HeaderMap, Json(body): Json<Value>| async move {
                    let n = s.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(
                        h["authorization"],
                        if n <= 1 {
                            "Bearer fake-0"
                        } else {
                            "Bearer fake-1"
                        }
                    );
                    let decoded = String::from_utf8(
                        URL_SAFE_NO_PAD
                            .decode(body["raw"].as_str().unwrap())
                            .unwrap(),
                    )
                    .unwrap();
                    assert!(decoded.contains(
                        "\r\nTo: dot@example.test\r\nSubject: [Dot Office Wake] #42\r\n"
                    ));
                    assert!(decoded.ends_with("Read details from unified console office.\r\n"));
                    if n == 1 {
                        StatusCode::UNAUTHORIZED
                    } else {
                        StatusCode::OK
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let mut sender = GmailSender::with_endpoints(
            GmailConfig::parse(&cfg(), |_| None).unwrap(),
            &format!("{base}/token"),
            &format!("{base}/send"),
        )
        .unwrap();
        sender.client = Client::builder().no_proxy().build().unwrap();
        assert_eq!(sender.send(42).await, Ok(()));
        assert_eq!(sender.send(42).await, Err("gmail-http-401".into()));
        assert_eq!(sender.send(42).await, Ok(()));
        assert_eq!(tokens.load(Ordering::SeqCst), 2);
        assert_eq!(sends.load(Ordering::SeqCst), 3);
        server.abort();
    }

    /// 2026-12-15: multi-target subject prefix (Gemini) and neutral body wording.
    #[tokio::test]
    async fn send_for_uses_given_subject_prefix_and_no_message_body() {
        let captured = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let cap = captured.clone();
        let router = Router::new()
            .route(
                "/token",
                post(|| async { Json(json!({"access_token":"fake","expires_in":3600})) }),
            )
            .route(
                "/send",
                post(move |Json(body): Json<Value>| {
                    let cap = cap.clone();
                    async move {
                        let decoded = String::from_utf8(
                            URL_SAFE_NO_PAD.decode(body["raw"].as_str().unwrap()).unwrap(),
                        )
                        .unwrap();
                        cap.lock().unwrap().push(decoded);
                        StatusCode::OK
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let mut sender = GmailSender::with_endpoints(
            GmailConfig::parse(&cfg(), |_| None).unwrap(),
            &format!("{base}/token"),
            &format!("{base}/send"),
        )
        .unwrap();
        sender.client = Client::builder().no_proxy().build().unwrap();
        assert_eq!(sender.send_for(99, "[Gemini Office Wake]", "gemini").await, Ok(()));
        let decoded = captured.lock().unwrap()[0].clone();
        assert!(
            decoded.contains("Subject: [Gemini Office Wake] #99\r\n"),
            "gemini subject prefix: {decoded}"
        );
        assert!(!decoded.contains("[Dot Office Wake]"), "must not leak dot prefix: {decoded}");
        assert!(decoded.contains("Office wake signal #99"));
        assert!(decoded.ends_with("Read details from unified console office.\r\n"));
        let msg_id=crate::ulid::new_msg_id();
        let wake_id=crate::dot_wake::v2_wake_seq(99).unwrap();
        assert_eq!(sender.send_for_ref(wake_id,"[Gemini Office Wake]","gemini",Some(&msg_id)).await,Ok(()));
        let decoded=captured.lock().unwrap()[1].clone();
        assert!(decoded.contains(&format!("Subject: [Gemini Office Wake] #{wake_id}\r\n")));
        assert!(decoded.contains(&format!("Office v2 message ID: {msg_id}")));
        assert!(decoded.contains("office_call(tool=read_message"));
        server.abort();
    }

    #[tokio::test]
    async fn worker_resumes_disk_queue_without_sending_history_or_message_body() {
        use super::super::DotWakeQueue;
        use console_shared::store::write_json_atomic;

        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let mut config = cfg();
        config["enabled"] = json!(true);
        write_json_atomic(&dir.join("dot-wake-config.json"), &config).unwrap();
        write_json_atomic(
            &dir.join("dot-wake-queue.json"),
            &json!({"version": 1, "items": [
                {"seq": 3, "kind": "direct", "status": "sent"},
                {"seq": 7, "kind": "direct", "status": "pending", "source": "private-body-marker"}
            ]}),
        )
        .unwrap();
        let sends = Arc::new(AtomicUsize::new(0));
        let s = sends.clone();
        let router = Router::new()
            .route(
                "/token",
                post(|| async { Json(json!({"access_token":"fake","expires_in":3600})) }),
            )
            .route(
                "/send",
                post(move |Json(body): Json<Value>| async move {
                    let decoded = String::from_utf8(
                        URL_SAFE_NO_PAD
                            .decode(body["raw"].as_str().unwrap())
                            .unwrap(),
                    )
                    .unwrap();
                    assert!(decoded.contains("Subject: [Dot Office Wake] #7\r\n"));
                    assert!(!decoded.contains("private-body-marker"));
                    s.fetch_add(1, Ordering::SeqCst);
                    StatusCode::OK
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let queue = DotWakeQueue::new(dir.to_owned());
        let worker = queue.start_worker_with(move |cfg| {
            let mut sender = GmailSender::with_endpoints(
                cfg,
                &format!("{base}/token"),
                &format!("{base}/send"),
            )?;
            sender.client = Client::builder().no_proxy().build().unwrap();
            Ok(sender)
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if DotWakeQueue::new(dir.to_owned()).get_status()["sentCount"] == 2 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("worker persisted pending -> sent");
        assert_eq!(sends.load(Ordering::SeqCst), 1);
        worker.abort();
        server.abort();
    }

    #[tokio::test]
    async fn error_responses_surface_sanitized_machine_code_without_leaking_body() {
        let token_calls = Arc::new(AtomicUsize::new(0));
        let tc = token_calls.clone();
        let router = Router::new()
            .route(
                "/token",
                post(move || {
                    let tc = tc.clone();
                    async move {
                        match tc.fetch_add(1, Ordering::SeqCst) {
                            0 => (
                                StatusCode::BAD_REQUEST,
                                Json(json!({
                                    "error": "invalid_grant",
                                    "error_description": "Token has been expired or revoked."
                                })),
                            )
                                .into_response(),
                            1 => (
                                StatusCode::BAD_REQUEST,
                                Json(json!({
                                    "error": "contains spaces / secret",
                                })),
                            )
                                .into_response(),
                            2 => (StatusCode::BAD_REQUEST, "plain-text error").into_response(),
                            _ => Json(json!({"access_token":"ok-token","expires_in":3600}))
                                .into_response(),
                        }
                    }
                }),
            )
            .route(
                "/send",
                post(|| async {
                    (
                        StatusCode::FORBIDDEN,
                        Json(json!({
                            "error": {
                                "code": 403,
                                "status": "PERMISSION_DENIED",
                                "errors": [{ "reason": "insufficientPermissions" }]
                            }
                        })),
                    )
                }),
            );
        use axum::response::IntoResponse;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let mut sender = GmailSender::with_endpoints(
            GmailConfig::parse(&cfg(), |_| None).unwrap(),
            &format!("{base}/token"),
            &format!("{base}/send"),
        )
        .unwrap();
        sender.client = Client::builder().no_proxy().build().unwrap();

        assert_eq!(
            sender.send(1).await,
            Err("oauth-http-400:invalid_grant".into())
        );
        assert_eq!(sender.send(2).await, Err("oauth-http-400".into()));
        assert_eq!(sender.send(3).await, Err("oauth-http-400".into()));
        assert_eq!(
            sender.send(4).await,
            Err("gmail-http-403:insufficientPermissions".into())
        );
        server.abort();
    }

    /// S3: an old/legacy queue entry without `replyPolicy` must NOT be stamped with a
    /// fabricated `needed` in the v2 wake mail. Readback is authoritative; the field is
    /// simply omitted (and `fromSession` omitted when unknown too).
    #[tokio::test]
    async fn v2_mail_omits_missing_reply_policy_instead_of_forcing_needed() {
        let captured = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let cap = captured.clone();
        let router = Router::new()
            .route(
                "/token",
                post(|| async { Json(json!({"access_token":"fake","expires_in":3600})) }),
            )
            .route(
                "/send",
                post(move |Json(body): Json<Value>| {
                    let cap = cap.clone();
                    async move {
                        let decoded = String::from_utf8(
                            URL_SAFE_NO_PAD.decode(body["raw"].as_str().unwrap()).unwrap(),
                        )
                        .unwrap();
                        cap.lock().unwrap().push(decoded);
                        StatusCode::OK
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let mut sender = GmailSender::with_endpoints(
            GmailConfig::parse(&cfg(), |_| None).unwrap(),
            &format!("{base}/token"),
            &format!("{base}/send"),
        )
        .unwrap();
        sender.client = Client::builder().no_proxy().build().unwrap();
        let msg_id = crate::ulid::new_msg_id();
        let wake_id = crate::dot_wake::v2_wake_seq(77).unwrap();
        let meta = V2MailMeta {
            msg_id: msg_id.clone(),
            room_id: "room_legacy_missing_fields".into(),
            from_session: String::new(),
            reply_policy: String::new(),
        };
        assert_eq!(
            sender.send_for_v2(wake_id, "[Gemini Office Wake]", "gemini", Some(&meta)).await,
            Ok(())
        );
        let decoded = captured.lock().unwrap()[0].clone();
        assert!(decoded.contains(&format!("Subject: [Gemini Office Wake] #{wake_id}\r\n")));
        assert!(decoded.contains(&format!("Office v2 message ID: {msg_id}")));
        assert!(decoded.contains("roomId=room_legacy_missing_fields"), "{decoded}");
        assert!(!decoded.contains("replyPolicy="), "must not fabricate replyPolicy: {decoded}");
        assert!(!decoded.contains("fromSession="), "must not fabricate fromSession: {decoded}");
        assert!(!decoded.contains("needed"), "must not force needed: {decoded}");
        // Explicit policy still carried through when present.
        let meta2 = V2MailMeta {
            reply_policy: "on_done".into(),
            from_session: "remote:gemini".into(),
            ..meta
        };
        assert_eq!(
            sender.send_for_v2(wake_id, "[Gemini Office Wake]", "gemini", Some(&meta2)).await,
            Ok(())
        );
        let decoded2 = captured.lock().unwrap()[1].clone();
        assert!(decoded2.contains("replyPolicy=on_done"), "{decoded2}");
        assert!(decoded2.contains("fromSession=remote:gemini"), "{decoded2}");
        server.abort();
    }
}
