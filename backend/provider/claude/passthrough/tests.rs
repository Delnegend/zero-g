use super::*;
use crate::database::Database;
use crate::server::settings::SettingsStore;
use crate::storage::{ProviderCredential, ProviderRecord, Secret};
use axum::{Router, body::to_bytes, routing::post};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// Requests seen by the fake Anthropic upstream.
type Seen = Arc<Mutex<Vec<(HeaderMap, Bytes)>>>;

/// Start a fake Anthropic upstream that refuses the listed tokens with 429.
async fn upstream(refused: &'static [&'static str]) -> (String, Seen) {
    let seen: Seen = Arc::default();
    let record = seen.clone();
    let app = Router::new().route(
        "/v1/messages",
        post(move |headers: HeaderMap, body: Bytes| {
            let record = record.clone();
            async move {
                let token = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_owned();
                record.lock().unwrap().push((headers, body));
                if refused
                    .iter()
                    .any(|refused| token == format!("Bearer {refused}"))
                {
                    return (
                        StatusCode::TOO_MANY_REQUESTS,
                        [(header::RETRY_AFTER, "60"), (header::HeaderName::from_static("anthropic-ratelimit-unified-status"), "rejected")],
                        r#"{"type":"error","error":{"type":"rate_limit_error","message":"slow down"}}"#,
                    )
                        .into_response();
                }
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
                )
                    .into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (root, seen)
}

/// A gateway state with a Claude provider and two connected accounts, `a` almost always first.
async fn state() -> AppState {
    let database = Database::open(":memory:").await.unwrap();
    let settings = SettingsStore::new(
        database.clone(),
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    )
    .await
    .unwrap();
    let mut db = (*database.db).clone();
    toasty::create!(ProviderRecord {
        id: "claude".to_string(),
        name: "Claude Code".to_string(),
        kind: "claude".to_string(),
        base_url: String::new(),
        keyless: false,
        deleted: false
    })
    .exec(&mut db)
    .await
    .unwrap();
    for (id, weight) in [("a", 1_000_000_000), ("b", 1)] {
        toasty::create!(ProviderCredential {
            id: id.to_string(),
            provider_id: "claude".to_string(),
            name: format!("account {id}"),
            weight,
            enabled: true
        })
        .exec(&mut db)
        .await
        .unwrap();
        let name = format!("credential.{id}.credential");
        let credential = json!({
            "access_token": format!("token-{id}"),
            "refresh_token": "refresh",
            "expires_at": i64::MAX,
            "account_id": "acct"
        });
        Secret::upsert_by_name(name.as_str())
            .value(settings.encrypt(&name, &credential.to_string()).unwrap())
            .exec(&mut db)
            .await
            .unwrap();
    }
    AppState {
        providers: crate::provider::Providers::new(),
        settings,
        database,
        dashboard_auth: crate::server::dashboard_auth_config::test_auth().await,
    }
}

/// Unrestricted virtual key permissions.
fn unrestricted() -> Permissions {
    Permissions {
        providers: vec![],
        models: vec![],
    }
}

/// Send one request through the pass-through to `root`.
async fn send(
    state: &AppState,
    permissions: &Permissions,
    identity: &RequestIdentity,
    root: &str,
    headers: HeaderMap,
    body: &str,
) -> Response {
    forward(
        state,
        permissions,
        Some(identity),
        &headers,
        &format!("{root}/v1/messages?beta=true"),
        Bytes::from(body.to_owned()),
    )
    .await
}

/// Bodies arrive upstream byte for byte; only the credential and betas change.
#[tokio::test]
async fn claude_code_body_is_forwarded_byte_for_byte() {
    let (root, seen) = upstream(&[]).await;
    let state = state().await;
    let identity = RequestIdentity::default();
    let body = r#"{"model":"claude-sonnet-4-6",  "system":[{"type":"text","text":"x-anthropic-billing-header: cc_version=2.1.323.abc; cc_entrypoint=cli; cch=1a2b3;"},{"type":"text","text":"You are Claude Code"}],"messages":[{"role":"user","content":"hi"}],"metadata":{"user_id":"client"},"stream":true}"#;
    let mut headers = HeaderMap::new();
    headers.insert("x-api-key", HeaderValue::from_static("virtual-key"));
    headers.insert(
        "anthropic-beta",
        HeaderValue::from_static("fine-grained-tool-streaming-2025-05-14"),
    );
    headers.insert(
        header::USER_AGENT,
        HeaderValue::from_static("claude-cli/2.1.323 (external, cli)"),
    );
    headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
    let response = send(&state, &unrestricted(), &identity, &root, headers, body).await;
    assert_eq!(response.status(), StatusCode::OK);
    let reply = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(String::from_utf8_lossy(&reply).contains("message_stop"));
    let (headers, received) = seen.lock().unwrap()[0].clone();
    assert_eq!(received.as_ref(), body.as_bytes());
    assert_eq!(headers[header::AUTHORIZATION], "Bearer token-a");
    assert!(headers.get("x-api-key").is_none());
    assert!(headers.get(header::ACCEPT_ENCODING).is_none());
    assert_eq!(
        headers[header::USER_AGENT],
        "claude-cli/2.1.323 (external, cli)"
    );
    assert_eq!(
        headers["anthropic-beta"],
        "fine-grained-tool-streaming-2025-05-14,claude-code-20250219,oauth-2025-04-20"
    );
    assert_eq!(identity.snapshot().credential_id.as_deref(), Some("a"));
}

/// A refused account falls through to the next; when all refuse, the refusal is returned.
#[tokio::test]
async fn refused_accounts_fail_over() {
    let state = state().await;
    let body =
        json!({"model": "claude-haiku-4-5", "messages": [{"role": "user", "content": "hi"}]})
            .to_string();
    let (root, seen) = upstream(&["token-a"]).await;
    let identity = RequestIdentity::default();
    let response = send(
        &state,
        &unrestricted(),
        &identity,
        &root,
        HeaderMap::new(),
        &body,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let tokens: Vec<_> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|(headers, _)| headers[header::AUTHORIZATION].clone())
        .collect();
    assert_eq!(tokens, ["Bearer token-a", "Bearer token-b"]);
    assert_eq!(identity.snapshot().credential_id.as_deref(), Some("b"));

    let (root, _) = upstream(&["token-a", "token-b"]).await;
    let response = send(
        &state,
        &unrestricted(),
        &RequestIdentity::default(),
        &root,
        HeaderMap::new(),
        &body,
    )
    .await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let reply: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(reply["error"]["message"], "slow down");
}

/// Upstream limits are forwarded, cached per model, and exposed locally with Retry-After.
#[tokio::test]
async fn cooldown_is_model_specific_and_preserves_rate_limit_headers() {
    let state = state().await;
    let (root, seen) = upstream(&["token-a", "token-b"]).await;
    let body = json!({"model": "cooldown-test-model", "messages": []}).to_string();
    let first = send(
        &state,
        &unrestricted(),
        &RequestIdentity::default(),
        &root,
        HeaderMap::new(),
        &body,
    )
    .await;
    assert_eq!(first.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(first.headers()[header::RETRY_AFTER], "60");
    assert_eq!(
        first.headers()["anthropic-ratelimit-unified-status"],
        "rejected"
    );
    let count = seen.lock().unwrap().len();
    assert_eq!(count, 2);
    let second = send(
        &state,
        &unrestricted(),
        &RequestIdentity::default(),
        &root,
        HeaderMap::new(),
        &body,
    )
    .await;
    assert_eq!(second.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(
        second.headers()[header::RETRY_AFTER]
            .to_str()
            .unwrap()
            .parse::<u64>()
            .unwrap()
            > 0
    );
    let reply: Value =
        serde_json::from_slice(&to_bytes(second.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(reply["error"]["type"], "rate_limit_error");
    assert_eq!(seen.lock().unwrap().len(), count);
    let other = json!({"model": "cooldown-test-other-model", "messages": []}).to_string();
    let response = send(
        &state,
        &unrestricted(),
        &RequestIdentity::default(),
        &root,
        HeaderMap::new(),
        &other,
    )
    .await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(seen.lock().unwrap().len(), count + 2);
}

/// A cached limit must not hide a different upstream refusal.
#[tokio::test]
async fn mixed_cooldown_and_refusal_reports_refusal() {
    let state = state().await;
    let model = "mixed-outcome-model";
    crate::provider::common::cooldown::start(
        &format!("claude:1:a:{model}"),
        std::time::Duration::from_secs(60),
    );
    let app = Router::new().route("/v1/messages", post(|| async { StatusCode::UNAUTHORIZED }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let body = json!({"model": model, "messages": []}).to_string();
    let response = send(
        &state,
        &unrestricted(),
        &RequestIdentity::default(),
        &root,
        HeaderMap::new(),
        &body,
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

/// A bare upstream 429 gets the same fallback delay used for its cooldown.
#[tokio::test]
async fn upstream_without_retry_after_gets_fallback() {
    let state = state().await;
    let app = Router::new().route(
        "/v1/messages",
        post(|| async {
            (
                StatusCode::TOO_MANY_REQUESTS,
                [("x-should-retry", "true")],
                "limited",
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let body = json!({"model": "fallback-delay-model", "messages": []}).to_string();
    let response = send(
        &state,
        &unrestricted(),
        &RequestIdentity::default(),
        &root,
        HeaderMap::new(),
        &body,
    )
    .await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers()[header::RETRY_AFTER], "30");
    assert_eq!(response.headers()["x-should-retry"], "true");
}

/// Key restrictions are enforced before anything is sent upstream.
#[tokio::test]
async fn key_restrictions_are_enforced_before_sending() {
    let (root, seen) = upstream(&[]).await;
    let state = state().await;
    let body = json!({"model": "claude-opus-4-8", "messages": []}).to_string();
    for permissions in [
        Permissions {
            providers: vec![],
            models: vec!["claude-haiku-4-5".into()],
        },
        Permissions {
            providers: vec!["codex".into()],
            models: vec![],
        },
    ] {
        let response = send(
            &state,
            &permissions,
            &RequestIdentity::default(),
            &root,
            HeaderMap::new(),
            &body,
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let reply: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(reply["type"], "error");
        assert_eq!(reply["error"]["type"], "permission_error");
    }
    assert!(seen.lock().unwrap().is_empty());
}

/// A reply that arrives after `delay`.
async fn delayed(delay: Duration, reply: Response) -> Response {
    tokio::time::sleep(delay).await;
    reply
}

/// A reply inside the grace period keeps its real status and headers.
#[tokio::test]
async fn quick_reply_is_returned_unchanged() {
    let mut refusal = error(StatusCode::TOO_MANY_REQUESTS, "slow down");
    refusal
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
    let response = keep_alive(
        delayed(Duration::ZERO, refusal),
        Duration::from_secs(5),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers()[header::RETRY_AFTER], "60");
}

/// A slow stream starts at once with comments, then relays Anthropic's events unchanged.
#[tokio::test]
async fn slow_stream_is_kept_alive_then_relayed() {
    let events = "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
    let upstream = ([(header::CONTENT_TYPE, "text/event-stream")], events).into_response();
    let response = tokio::time::timeout(
        Duration::from_millis(200),
        keep_alive(
            delayed(Duration::from_millis(400), upstream),
            Duration::from_millis(50),
            Duration::from_millis(100),
        ),
    )
    .await
    .expect("headers must go out once the grace period ends");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    let body = String::from_utf8(
        to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    let rest = body.strip_suffix(events).unwrap();
    assert!(rest.len() >= 2 * KEEPALIVE.len(), "{body:?}");
    assert!(
        rest.split_inclusive("\n\n")
            .all(|part| part.as_bytes() == KEEPALIVE)
    );
}

/// A refusal after the stream started arrives as Anthropic's `error` event with its delay.
#[tokio::test]
async fn late_refusal_becomes_error_event() {
    let mut refusal = error(StatusCode::TOO_MANY_REQUESTS, "slow down");
    refusal
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
    let response = keep_alive(
        delayed(Duration::from_millis(100), refusal),
        Duration::from_millis(20),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = String::from_utf8(
        to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    let event = body.strip_prefix(": keep-alive\n\n").unwrap();
    let data = event
        .strip_prefix("event: error\ndata: ")
        .and_then(|rest| rest.strip_suffix("\n\n"))
        .unwrap();
    let value: Value = serde_json::from_str(data).unwrap();
    assert_eq!(value["error"]["type"], "rate_limit_error");
    assert_eq!(value["error"]["message"], "slow down (retry after 60 s)");
}

/// A non-Anthropic error body still produces a well-formed error event.
#[tokio::test]
async fn late_plain_failure_becomes_error_event() {
    let failure = (StatusCode::BAD_GATEWAY, "upstream\nbroke").into_response();
    let response = keep_alive(
        delayed(Duration::from_millis(100), failure),
        Duration::from_millis(20),
        Duration::from_secs(5),
    )
    .await;
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body = std::str::from_utf8(&body).unwrap();
    let data = body
        .lines()
        .find_map(|line| line.strip_prefix("data: "))
        .unwrap();
    let value: Value = serde_json::from_str(data).unwrap();
    assert_eq!(value["error"]["type"], "api_error");
    assert_eq!(
        value["error"]["message"],
        "Anthropic returned HTTP 502 Bad Gateway"
    );
}
