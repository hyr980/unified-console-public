use crate::v2_dispatch::RemoteDispatchOutcome as Outcome;
use console_shared::identity::is_valid_agent_id;
use serde::Deserialize;
use serde_json::json;
use std::path::Path;
use std::time::{Duration, SystemTime};

#[derive(Deserialize)]
struct Card {
    host: String,
}

#[derive(Deserialize)]
struct Listener {
    port: u16,
    key: String,
    updated: u64,
}

pub fn registered(root: &Path, id: &str) -> bool {
    is_valid_agent_id(id)
        && root
            .join("control/codex-dots")
            .join(format!("{id}.json"))
            .is_file()
}

fn listener(root: &Path, id: &str) -> Option<Listener> {
    let dir = root.join("control/codex-dots");
    let card: Card =
        serde_json::from_slice(&std::fs::read(dir.join(format!("{id}.json"))).ok()?).ok()?;
    if !is_valid_agent_id(&card.host) {
        return None;
    }
    let path = dir.join(format!("{}.listener", card.host));
    let endpoint: Listener = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?
        .as_millis();
    if now.abs_diff(endpoint.updated as u128) > 125_000
        || endpoint.port == 0
        || endpoint.key.len() != 64
        || !endpoint.key.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    Some(endpoint)
}

// Called from the remote adapter's spawn_blocking task. Only the host contacts Dot.
pub fn dispatch(root: &Path, id: &str, delivery: &str, text: &str) -> Outcome {
    let Some(endpoint) = listener(root, id) else {
        return Outcome::Offline("codex-dot:offline".into());
    };
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(36))
        .build()
    else {
        return Outcome::Failed("codex-dot:client".into());
    };
    let url = format!("http://127.0.0.1:{}/console/dot/wake", endpoint.port);
    let result = tokio::runtime::Handle::current().block_on(async {
        client
            .post(url)
            .bearer_auth(endpoint.key)
            .json(&json!({"agentId":id,"deliveryId":delivery,"text":text}))
            .send()
            .await?
            .error_for_status()?
            .json::<serde_json::Value>()
            .await
    });
    let detail = result.as_ref().ok().and_then(|v| v["detail"].as_str())
        .filter(|s| safe_detail(s));
    let describe = |base: &str| match detail {
        Some(d) => format!("{base}:{d}"),
        None => base.to_string(),
    };
    match result.as_ref().ok().and_then(|v| v["status"].as_str()) {
        Some("accepted") => Outcome::Accepted(describe("codex-dot:accepted")),
        Some("offline") => Outcome::Offline(describe("codex-dot:offline")),
        _ => {
            let reason = result.as_ref().err().map(|e| {
                if let Some(status) = e.status() { format!("callback-http-{}", status.as_u16()) }
                else if e.is_timeout() { "callback-timeout".into() }
                else { "callback-transport-error".into() }
            });
            Outcome::Uncertain(reason.map(|r| format!("codex-dot:unconfirmed:{r}"))
                .unwrap_or_else(|| describe("codex-dot:unconfirmed")))
        }
    }
}

/// A registered host can be unavailable before dispatch, or the upstream can
/// explicitly reject an unprocessable request. In either case the independent
/// configured mail notification may be used. Do not retry direct, and never
/// convert ambiguous transport failures, authentication/identity rejection,
/// receipt mismatch or successful acceptance into fallback.
pub fn mail_fallback_allowed(outcome: &Outcome) -> bool {
    match outcome {
        Outcome::Offline(detail) => detail == "codex-dot:offline",
        Outcome::Uncertain(detail) => detail ==
            "codex-dot:unconfirmed:post-http-422;read-receipt-not-found",
        _ => false,
    }
}

// Only recognize the bounded diagnostic vocabulary. Do not propagate arbitrary
// remote strings into the persisted Office ledger.
fn safe_detail(s: &str) -> bool {
    if matches!(s, "invalid-request" | "preflight-failed" | "auth-check-failed" | "client-init-failed" | "card-unavailable" |
        "host-mismatch" | "primary-unavailable" | "identity-mismatch" |
        "card-recheck-failed" | "identity-changed" | "post-confirmed" | "readback-confirmed") {
        return true;
    }
    let Some((post, read)) = s.split_once(';') else { return false; };
    fn failure(s: &str) -> bool {
        matches!(s, "receipt-mismatch" | "receipt-not-found" | "invalid-json" | "transport-error") ||
        s.strip_prefix("http-").is_some_and(|n| n.len() == 3 && n.parse::<u16>().is_ok_and(|n| (100..=599).contains(&n)))
    }
    post.strip_prefix("post-").is_some_and(failure) && read.strip_prefix("read-").is_some_and(failure)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::HeaderMap, routing::post, Json, Router};
    use serde_json::Value;

    #[test]
    fn callback_diagnostic_allowlist_is_bounded() {
        assert!(safe_detail("post-http-403;read-receipt-not-found"));
        assert!(!safe_detail("post-http-403;read-private-token"));
        assert!(!safe_detail("post-http-403;read-http-999"));
    }

    #[test]
    fn fallback_is_narrow_and_never_retries_ambiguous_submission() {
        assert!(mail_fallback_allowed(&Outcome::Offline("codex-dot:offline".into())));
        assert!(mail_fallback_allowed(&Outcome::Uncertain(
            "codex-dot:unconfirmed:post-http-422;read-receipt-not-found".into())));
        for outcome in [
            Outcome::Accepted("codex-dot:accepted".into()),
            Outcome::Offline("codex-dot:offline:identity-mismatch".into()),
            Outcome::Uncertain("codex-dot:unconfirmed:callback-timeout".into()),
            Outcome::Uncertain("codex-dot:unconfirmed:post-http-422;read-transport-error".into()),
            Outcome::Uncertain("codex-dot:unconfirmed:post-http-403;read-receipt-not-found".into()),
            Outcome::Uncertain("codex-dot:unconfirmed:post-transport-error;read-receipt-not-found".into()),
        ] { assert!(!mail_fallback_allowed(&outcome)); }
    }

    #[tokio::test]
    async fn personal_dot_callback_only_confirms_acceptance() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_owned();
        let dir = root.join("control/codex-dots");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("demo.json"), r#"{"host":"test"}"#).unwrap();
        assert!(registered(&root, "demo"));
        assert!(!registered(&root, "../demo"));
        assert!(matches!(
            dispatch(&root, "demo", "d1", "hello"),
            Outcome::Offline(_)
        ));
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = socket.local_addr().unwrap().port();
        let updated = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        std::fs::write(
            dir.join("test.listener"),
            json!({
                "port":port, "key":"a".repeat(64), "updated":updated
            })
            .to_string(),
        )
        .unwrap();
        let app = Router::new().route(
            "/console/dot/wake",
            post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                assert_eq!(
                    headers["authorization"],
                    format!("Bearer {}", "a".repeat(64))
                );
                assert_eq!(
                    body,
                    json!({"agentId":"demo","deliveryId":"d1","text":"hello"})
                );
                Json(json!({"status":"accepted"}))
            }),
        );
        let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        let outcome = tokio::task::spawn_blocking(move || dispatch(&root, "demo", "d1", "hello"))
            .await
            .unwrap();
        server.abort();
        assert!(matches!(outcome, Outcome::Accepted(_)));
    }
}
